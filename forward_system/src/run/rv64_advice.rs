use std::{
    collections::{HashMap, VecDeque},
    num::NonZeroUsize,
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use alloy::{consensus::TxEnvelope, eips::eip2718::Decodable2718};
use basic_bootloader::bootloader::{
    block_flow::ZKBatchDataKeeper, config::BasicBootloaderProvingExecutionConfig,
    errors::BootloaderSubsystemError,
};
use basic_system::system_functions::{
    ecrecover::recovery_request, field_ops::FIELD_OPS_ADVISE_QUERY_ID,
};
use callable_oracles::{
    blob_kzg_commitment::blob_kzg_rv64_advice, field_hints::recovery_rv64_advice,
};
use zk_ee::{
    common_structs::ProofData,
    internal_error,
    oracle::{
        basic_queries::DisconnectOracleQuery,
        simple_oracle_query::SimpleOracleQuery,
        usize_serialization::{UsizeDeserializable, UsizeSerializable},
        IOOracle,
    },
    system::{
        errors::internal::InternalError, logger::NullLogger, metadata::chain_config::ChainConfig,
        tracer::NopTracer, validator::NopTxValidator,
    },
    wrap_error,
};

use super::{
    errors::ForwardSubsystemError, result_keeper::ProverInputResultKeeper,
    test_impl::NoopTxCallback, BatchProverInputBootloader, BlockOutput, ForwardRunningResultKeeper,
    StorageCommitment,
};

type Request = [u64; 13];
type Packet = Result<Vec<u64>, &'static str>;
type PendingPacket = Arc<OnceLock<Packet>>;

#[derive(Default)]
struct Queue {
    ready: Condvar,
    state: Mutex<Work>,
}

#[derive(Default)]
struct Work {
    discovered: VecDeque<(Request, PendingPacket)>,
    speculative: VecDeque<(Request, PendingPacket)>,
    stopped: bool,
}

struct RecoveryWorkers {
    queue: Arc<Queue>,
    workers: Vec<JoinHandle<()>>,
    packets: HashMap<Request, PendingPacket>,
}

impl RecoveryWorkers {
    fn new(cores: NonZeroUsize) -> Self {
        let mut pool = Self {
            queue: Arc::default(),
            workers: Vec::with_capacity(cores.get()),
            packets: HashMap::new(),
        };
        for _ in 0..cores.get() {
            let queue = pool.queue.clone();
            pool.workers.push(thread::spawn(move || {
                while let Some((request, packet)) = queue.next() {
                    let result = std::panic::catch_unwind(|| recovery_rv64_advice(&request, true))
                        .unwrap_or(Err("recovery packet constructor panicked"));
                    let _ = packet.set(result);
                }
            }));
        }
        pool
    }

    fn request(&mut self, request: Request, discovered: bool) -> PendingPacket {
        self.packets
            .entry(request)
            .or_insert_with(|| {
                let packet = Arc::new(OnceLock::new());
                let mut work = self.queue.state.lock().unwrap();
                if discovered {
                    work.discovered.push_back((request, packet.clone()));
                } else {
                    work.speculative.push_back((request, packet.clone()));
                }
                self.queue.ready.notify_one();
                packet
            })
            .clone()
    }
}

impl Queue {
    fn next(&self) -> Option<(Request, PendingPacket)> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.stopped {
                return None;
            }
            if let Some(job) = state
                .discovered
                .pop_front()
                .or_else(|| state.speculative.pop_front())
            {
                return Some(job);
            }
            state = self.ready.wait(state).unwrap();
        }
    }
}

impl Drop for RecoveryWorkers {
    fn drop(&mut self) {
        self.queue.state.lock().unwrap().stopped = true;
        self.queue.ready.notify_all();
        for worker in self.workers.drain(..) {
            worker.join().expect("recovery worker failed");
        }
    }
}

struct PendingRecovery {
    packet: PendingPacket,
    ordinary: Vec<u64>,
}

enum Frame {
    Words(Vec<u64>),
    Recovery(PendingRecovery),
}

struct Recorder<O, S> {
    oracle: O,
    sink: S,
    workers: RecoveryWorkers,
    current: Option<PendingRecovery>,
    pending: VecDeque<Frame>,
    error: Option<&'static str>,
    words: usize,
    sink_wall: Duration,
    recoveries: usize,
    prewarmed: usize,
    fallbacks: usize,
}

impl<O: IOOracle, S: FnMut(&[u64]) + 'static> Recorder<O, S> {
    fn publish(&mut self, words: &[u64]) {
        let started = Instant::now();
        (self.sink)(words);
        self.sink_wall += started.elapsed();
        self.words += words.len();
    }

    fn flush(&mut self, finish: bool) {
        if self.error.is_some() {
            return;
        }
        while let Some(frame) = self.pending.pop_front() {
            match frame {
                Frame::Words(words) => self.publish(&words),
                Frame::Recovery(recovery) => {
                    let ready = if finish {
                        Some(recovery.packet.wait())
                    } else {
                        recovery.packet.get()
                    };
                    let Some(ready) = ready else {
                        self.pending.push_front(Frame::Recovery(recovery));
                        return;
                    };
                    match ready {
                        Ok(words) => {
                            self.publish(words);
                            if words[0] == 0 {
                                self.fallbacks += 1;
                                self.publish(&recovery.ordinary);
                            }
                        }
                        Err(error) => {
                            self.error = Some(error);
                            self.pending.push_front(Frame::Recovery(recovery));
                            return;
                        }
                    }
                }
            }
        }
    }

    fn record(&mut self, words: Vec<u64>) {
        if self.pending.is_empty() {
            self.publish(&words);
        } else {
            self.pending.push_back(Frame::Words(words));
            self.flush(false);
        }
    }
}

impl<O: IOOracle, S: FnMut(&[u64]) + 'static> IOOracle for Recorder<O, S> {
    type RawIterator<'a> = std::vec::IntoIter<usize>;

    fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
        &'a mut self,
        id: u32,
        input: &I,
    ) -> Result<Self::RawIterator<'a>, InternalError> {
        if let Some(error) = self.error {
            return Err(internal_error!(error));
        }
        let response = self.oracle.raw_query(id, input)?.collect::<Vec<_>>();
        let count = u32::try_from(response.len().saturating_mul(2))
            .map_err(|_| internal_error!("RV64 response too long"))?;
        let words =
            std::iter::once(u64::from(count)).chain(response.iter().map(|&word| word as u64));
        if let Some(recovery) = &mut self.current {
            debug_assert_eq!(id, FIELD_OPS_ADVISE_QUERY_ID);
            recovery.ordinary.extend(words);
        } else {
            self.record(words.collect());
        }
        Ok(response.into_iter())
    }

    fn record_recovery<R>(&mut self, request: Request, recover: impl FnOnce(&mut Self) -> R) -> R {
        self.recoveries += 1;
        self.current = Some(PendingRecovery {
            packet: self.workers.request(request, true),
            ordinary: Vec::new(),
        });
        let result = recover(self);
        self.pending
            .push_back(Frame::Recovery(self.current.take().unwrap()));
        self.flush(false);
        result
    }

    fn record_blob(&mut self, data: &[u8]) -> Option<([u8; 48], [u8; 48])> {
        let words = blob_kzg_rv64_advice(data, true);
        let mut opening = [0; 96];
        for (bytes, word) in opening.as_chunks_mut::<8>().0.iter_mut().zip(&words[1..13]) {
            *bytes = word.to_le_bytes();
        }
        let (commitment, proof) = opening.split_at(48);
        let result = (
            *commitment.first_chunk().unwrap(),
            *proof.first_chunk().unwrap(),
        );
        if let Some(expected) = self.oracle.record_blob(data) {
            assert_eq!(
                result, expected,
                "native blob opening differs from the source"
            );
        }
        self.record(words);
        Some(result)
    }
}

/// Timing and counters for one native execution and its packed RV64 advice.
#[derive(Debug)]
pub struct PackedBatch {
    pub output: [u32; 8],
    pub words: usize,
    pub native_wall: Duration,
    /// Time spent calling the advice sink inside the native execution bracket.
    pub native_sink_wall: Duration,
    pub recoveries: usize,
    pub prewarmed: usize,
    pub fallbacks: usize,
}

/// Construct the packed RV64 advice while the regular prover-input STF runs.
/// The caller supplies raw signed transactions to seed recovery workers and a sink for
/// contiguous advice words. A successful return supplies the exact count and public output.
pub fn generate_packed_batch_advice<BS: super::BatchState, TS: super::TxSource>(
    initial_proof_data: ProofData<StorageCommitment>,
    batch_state: BS,
    blocks: Vec<super::BatchBlockInput<TS>>,
    da_commitment_scheme: zk_ee::common_structs::da_commitment_scheme::DACommitmentScheme,
    chain_config: ChainConfig,
    recovery: RecoveryConfig<impl IntoIterator<Item = impl AsRef<[u8]>>>,
    sink: impl FnMut(&[u64]) + 'static,
) -> Result<PackedBatch, ForwardSubsystemError> {
    let count = NonZeroUsize::new(blocks.len()).ok_or_else(|| {
        wrap_error!(BootloaderSubsystemError::from(internal_error!(
            "empty RV64 batch"
        )))
    })?;
    let (oracle, source) = super::prepare_batch_oracle(
        initial_proof_data,
        batch_state,
        blocks,
        da_commitment_scheme,
        chain_config,
    );
    run_packed_batch(oracle, count, recovery, sink, |index, block, proof_data| {
        if index + 1 < count.get() {
            source.advance(block, proof_data);
        }
    })
}

/// Recovery jobs that can start before native execution discovers its first query.
pub struct RecoveryConfig<T> {
    pub signed_transactions: T,
    pub workers: NonZeroUsize,
}

/// Execute a regular multiblock batch against a native oracle, emitting RV64 advice in order.
/// The oracle supplies one chain config, then the active block's metadata, transactions and state.
/// `on_block` can advance the state behind the oracle before the next block starts.
pub fn run_packed_batch<O: IOOracle, S: FnMut(&[u64]) + 'static>(
    oracle: O,
    count: NonZeroUsize,
    recovery: RecoveryConfig<impl IntoIterator<Item = impl AsRef<[u8]>>>,
    sink: S,
    mut on_block: impl FnMut(usize, &BlockOutput, Option<ProofData<StorageCommitment>>),
) -> Result<PackedBatch, ForwardSubsystemError> {
    let mut workers = RecoveryWorkers::new(recovery.workers);
    for raw in recovery.signed_transactions {
        // Non-Ethereum envelopes are still handled by native execution.
        if let Ok(tx) = TxEnvelope::decode_2718_exact(raw.as_ref()) {
            let signature = tx.signature();
            workers.request(
                recovery_request(
                    tx.signature_hash().as_ref(),
                    &signature.r().to_be_bytes(),
                    &signature.s().to_be_bytes(),
                    u8::from(signature.v()),
                ),
                false,
            );
        }
    }
    let prewarmed = workers.packets.len();
    let mut oracle = Recorder {
        oracle,
        sink,
        workers,
        prewarmed,
        current: None,
        pending: VecDeque::new(),
        error: None,
        words: 0,
        sink_wall: Duration::ZERO,
        recoveries: 0,
        fallbacks: 0,
    };
    let count_word = u32::try_from(count.get()).map_err(|_| {
        wrap_error!(BootloaderSubsystemError::from(internal_error!(
            "RV64 block count too large"
        )))
    })?;
    oracle.publish(&[u64::from(count_word)]);
    let native_started = Instant::now();
    let sink_before_native = oracle.sink_wall;
    let chain_config = ChainConfig::read_from_oracle(&mut oracle)
        .map_err(BootloaderSubsystemError::from)
        .map_err(wrap_error!())?;
    let mut tracer = NopTracer::default();
    let mut validator = NopTxValidator;
    let mut keeper = ProverInputResultKeeper::new(NoopTxCallback);
    let mut batch = ZKBatchDataKeeper::new();
    for index in 0..count.get() {
        oracle =
            BatchProverInputBootloader::<_>::run_prepared::<BasicBootloaderProvingExecutionConfig>(
                oracle,
                &mut batch,
                &mut keeper,
                &mut tracer,
                &mut validator,
                chain_config,
            )
            .map_err(wrap_error!())?;
        let block = std::mem::replace(
            &mut keeper.forward_running_rk,
            ForwardRunningResultKeeper::new(NoopTxCallback),
        )
        .into();
        on_block(index, &block, batch.current_proof_data());
    }
    let hash = batch.into_public_input(NullLogger, &mut oracle).hash();
    <DisconnectOracleQuery as SimpleOracleQuery>::get(&mut oracle, &())
        .map_err(BootloaderSubsystemError::from)
        .map_err(wrap_error!())?;
    let native_wall = native_started.elapsed();
    let native_sink_wall = oracle.sink_wall - sink_before_native;
    oracle.flush(true);
    if let Some(error) = oracle.error {
        return Err(wrap_error!(BootloaderSubsystemError::from(
            internal_error!(error)
        )));
    }
    Ok(PackedBatch {
        output: std::array::from_fn(|i| u32::from_le_bytes(hash.as_chunks::<4>().0[i])),
        words: oracle.words,
        native_wall,
        native_sink_wall,
        recoveries: oracle.recoveries,
        prewarmed: oracle.prewarmed,
        fallbacks: oracle.fallbacks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    struct FieldOracle;

    impl IOOracle for FieldOracle {
        type RawIterator<'a> = std::array::IntoIter<usize, 1>;

        fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
            &'a mut self,
            _: u32,
            _: &I,
        ) -> Result<Self::RawIterator<'a>, InternalError> {
            Ok([7].into_iter())
        }
    }

    #[test]
    fn completed_packets_preserve_order_and_fallback_fields() {
        let captured = Rc::new(RefCell::new(Vec::new()));
        let tape = captured.clone();
        let mut recorder = Recorder {
            oracle: FieldOracle,
            sink: move |words: &[u64]| tape.borrow_mut().extend_from_slice(words),
            workers: RecoveryWorkers::new(NonZeroUsize::MIN),
            current: None,
            pending: VecDeque::new(),
            error: None,
            words: 0,
            sink_wall: Duration::ZERO,
            recoveries: 0,
            prewarmed: 0,
            fallbacks: 0,
        };

        // This valid scalar tuple cannot be decompressed to a recovery point.
        let mut fallback = [0; 13];
        fallback[7] = 5 << 56;
        fallback[11] = 1 << 56;
        assert_eq!(recovery_rv64_advice(&fallback, true), Ok(vec![0]));
        let mut valid = fallback;
        valid[7] = 1 << 56;
        let packet = recovery_rv64_advice(&valid, true).unwrap();
        assert_ne!(packet[0], 0);

        for request in [fallback, valid] {
            recorder.record_recovery(request, |oracle| {
                assert_eq!(
                    oracle
                        .raw_query(FIELD_OPS_ADVISE_QUERY_ID, &())
                        .unwrap()
                        .next(),
                    Some(7)
                );
            });
            assert_eq!(oracle_response(&mut recorder), Some(7));
        }
        recorder.flush(true);

        let expected = [0, 2, 7, 2, 7]
            .into_iter()
            .chain(packet)
            .chain([2, 7])
            .collect::<Vec<_>>();
        assert_eq!(*captured.borrow(), expected);
        assert_eq!(recorder.fallbacks, 1);

        for (request, expected) in [
            ([0; 13], "invalid recovery signature"),
            (
                {
                    let mut request = valid;
                    request[12] = 2;
                    request
                },
                "invalid recovery id",
            ),
        ] {
            assert_eq!(
                *recorder.workers.request(request, true).wait(),
                Err(expected)
            );
        }

        let published = recorder.words;
        recorder.record_recovery([0; 13], |_| {});
        recorder.flush(true);
        assert_eq!(recorder.error, Some("invalid recovery signature"));
        recorder.record(vec![0]);
        assert_eq!(recorder.words, published);
    }

    fn oracle_response<O: IOOracle>(oracle: &mut O) -> Option<usize> {
        oracle.raw_query(1, &()).unwrap().next()
    }
}
