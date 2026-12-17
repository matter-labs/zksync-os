use std::{fs, path::Path};

use alloy::consensus::{Header, Transaction as _};
use alloy::primitives::Signature;
use alloy_rlp::Encodable;
use alloy_rpc_types_debug::ExecutionWitness;
use basic_bootloader::bootloader::{
    block_flow::ethereum::PectraForkHeader, config::BasicBootloaderForwardETHLikeConfig,
    transaction_flow::ethereum::EthereumTransactionFlow, BasicBootloader,
};
use callable_oracles::field_hints::recovery_prefetch::PreparedRecovery;
use forward_system::{
    run::{result_keeper::ForwardRunningResultKeeper, test_impl::NoopTxCallback},
    system::system_types::ethereum::EthereumStorageSystemTypesWithPostOps,
};
use oracle_provider::{Bn254Advice, ReadWitnessSource, RunMode};
use serde::Deserialize;
use zk_ee::system::{
    metadata::chain_config::ChainConfig, tracer::NopTracer, validator::NopTxValidator,
};
use zksync_os_tests_common::zksync_tx::encoding::encode_alloy_rpc_tx;

#[derive(Deserialize)]
struct RpcResult<T> {
    result: T,
}

type Block = alloy::rpc::types::Block<alloy::rpc::types::Transaction, alloy::rpc::types::Header>;
type AdvicePublisher = Box<dyn FnMut(&[u64])>;

type RpcTx = alloy::rpc::types::Transaction;

struct RecoveryWork {
    cpus: Vec<usize>,
    txs: Vec<RpcTx>,
}

pub struct Input {
    recovery: Option<RecoveryWork>,
    header: Header,
    transactions: Vec<zksync_os_interface::traits::EncodedTx>,
    witness: ExecutionWitness,
    withdrawals: Vec<u8>,
}

pub fn stage(
    fixture: &Path,
    expected_block: u64,
    expected_transactions: usize,
) -> anyhow::Result<Input> {
    let block: RpcResult<Block> = serde_json::from_slice(&fs::read(fixture.join("block.json"))?)?;
    let witness: RpcResult<ExecutionWitness> =
        serde_json::from_slice(&fs::read(fixture.join("witness.json"))?)?;
    let block = block.result;
    let header: Header = block.header.into();
    anyhow::ensure!(header.number == expected_block, "native input block number");
    let txs: Vec<_> = block.transactions.into_transactions().collect();
    let recovery = std::env::var("BP_RECOVERY_CPUS")
        .ok()
        .map(|cpus| RecoveryWork {
            cpus: cpus
                .split(',')
                .map(|cpu| cpu.parse().expect("recovery CPU"))
                .collect(),
            txs: txs.clone(),
        });
    let transactions: Vec<_> = txs.into_iter().map(encode_alloy_rpc_tx).collect();
    anyhow::ensure!(
        transactions.len() == expected_transactions,
        "native input transaction count"
    );
    let mut withdrawals = Vec::new();
    if let Some(values) = block.withdrawals {
        values.encode(&mut withdrawals);
    }
    Ok(Input {
        recovery,
        header,
        transactions,
        witness: witness.result,
        withdrawals,
    })
}

pub fn construct(mut input: Input, publish: AdvicePublisher) -> anyhow::Result<([u64; 8], usize)> {
    let recovery = input.recovery.take();
    if let Some(work) = &recovery {
        anyhow::ensure!(
            !work.cpus.is_empty() && work.cpus.len() <= 8,
            "one to eight advice worker CPUs"
        );
    }
    let pairing_cpu = recovery.as_ref().and_then(|work| work.cpus.last()).copied();
    std::thread::scope(|scope| {
        let (pairing, requests) = std::sync::mpsc::sync_channel::<PairingRequest>(1);
        scope.spawn(move || {
            if let Some(cpu) = pairing_cpu {
                pin_helper(cpu);
            }
            while let Ok((input, reply)) = requests.recv() {
                let result = record_bn254(input, reply.clone());
                if reply.send(Bn254Advice::Finished(result)).is_err() {
                    return;
                }
            }
        });
        let Some(RecoveryWork { cpus, txs }) = &recovery else {
            return run(input, publish, None, pairing);
        };
        let cpus = if cpus.len() > 1 {
            &cpus[..cpus.len() - 1]
        } else {
            cpus
        };
        let (send, receive) = std::sync::mpsc::channel();
        let stride = cpus.len();
        for (index, &cpu) in cpus.iter().enumerate() {
            let send = send.clone();
            scope.spawn(move || {
                pin_helper(cpu);
                for tx in txs.iter().skip(index).step_by(stride) {
                    let recovered = tx.as_recovered();
                    let envelope = recovered.inner();
                    let prepare = |digest: [u8; 32], sig: &Signature| {
                        if let Some(answer) = PreparedRecovery::compute(
                            digest,
                            sig.r().to_be_bytes(),
                            sig.s().to_be_bytes(),
                            sig.v(),
                        ) {
                            return send.send(answer).is_ok();
                        }
                        true
                    };
                    if !prepare(envelope.signature_hash().0, envelope.signature()) {
                        return;
                    }
                    for auth in tx.authorization_list().into_iter().flatten() {
                        if let Ok(sig) = auth.signature() {
                            if !prepare(auth.inner().signature_hash().0, &sig) {
                                return;
                            }
                        }
                    }
                }
            });
        }
        drop(send);
        run(input, publish, Some(receive), pairing)
    })
}

fn pin_helper(cpu: usize) {
    assert!(cpu < libc::CPU_SETSIZE as usize);
    // SAFETY: cpu_set_t is a C bit set; the zero value denotes no CPUs.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: CPU_SET bounds are checked above. PID zero applies to this worker only.
    let result = unsafe {
        libc::CPU_SET(cpu, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set)
    };
    assert_eq!(
        result,
        0,
        "pin advice worker to CPU {cpu}: {}",
        std::io::Error::last_os_error()
    );
}

type PairingRequest = (Vec<u8>, std::sync::mpsc::SyncSender<Bn254Advice>);

fn record_bn254(
    input: Vec<u8>,
    reply: std::sync::mpsc::SyncSender<Bn254Advice>,
) -> Result<bool, ()> {
    use basic_system::system_functions::bn254_pairing_check::record_bn254_pairing;
    use oracle_provider::ZkEENonDeterminismSource;

    let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
    oracle.add_external_processor(callable_oracles::field_hints::NativeFieldOpsQuery);
    let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
    source.stream_packed_pairing(reply);
    let result = record_bn254_pairing(&input, std::alloc::Global, &mut source);
    source.finish_packed_stream();
    result
}

fn run(
    input: Input,
    publish: AdvicePublisher,
    recoveries: Option<std::sync::mpsc::Receiver<PreparedRecovery>>,
    pairing: std::sync::mpsc::SyncSender<PairingRequest>,
) -> anyhow::Result<([u64; 8], usize)> {
    let Input {
        recovery: _,
        header,
        transactions,
        witness,
        withdrawals,
    } = input;
    let expected_transactions = transactions.len();
    let oracle = super::oracle::make_eth_block_oracle(
        transactions,
        witness,
        header.clone(),
        withdrawals,
        RunMode::NativeRunSavingForRiscV,
        recoveries,
    );
    let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
    source.stream_packed_words(publish);
    source.defer_packed_bn254(Box::new(move |input| {
        let (reply, answer) = std::sync::mpsc::sync_channel(4);
        pairing
            .send((input.to_vec(), reply))
            .expect("pairing advice worker");
        answer
    }));
    let chain_config = ChainConfig::read_from_oracle(&mut source).expect("native chain config");
    let mut keeper: ForwardRunningResultKeeper<_, PectraForkHeader> =
        ForwardRunningResultKeeper::new(NoopTxCallback);
    let (mut source, public_output, _) = BasicBootloader::<
        EthereumStorageSystemTypesWithPostOps<_>,
        EthereumTransactionFlow<EthereumStorageSystemTypesWithPostOps<_>>,
    >::run_prepared::<BasicBootloaderForwardETHLikeConfig>(
        source,
        &mut (),
        &mut keeper,
        &mut NopTracer::default(),
        &mut NopTxValidator,
        chain_config,
    )
    .map_err(|err| anyhow::anyhow!("native STF failed: {err:?}"))?;
    anyhow::ensure!(
        keeper.tx_results.len() == expected_transactions,
        "native execution transaction count"
    );
    let gas: u64 = keeper
        .tx_results
        .iter()
        .map(|tx| tx.as_ref().expect("valid transaction").gas_used)
        .sum();
    anyhow::ensure!(header.gas_used == gas, "native STF gas used");
    let bytes = public_output.as_u8_ref();
    anyhow::ensure!(
        bytes == header.hash_slow().as_slice(),
        "native STF public hash"
    );
    let outputs = std::array::from_fn(|i| {
        u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()).into()
    });
    let count = source.finish_packed_stream().expect("native advice sink");
    Ok((outputs, count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oracle_provider::ZkEENonDeterminismSource;
    use std::{cell::RefCell, rc::Rc};
    use zk_ee::oracle::{memory_io::MemoryOracle, IOOracle};

    #[test]
    fn deferred_pairing_preserves_batched_advice_order() {
        let oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
        let frames = Rc::new(RefCell::new(Vec::new()));
        source.stream_packed_words(Box::new({
            let frames = frames.clone();
            move |words| frames.borrow_mut().push(words.to_vec())
        }));
        let (reply, answer) = std::sync::mpsc::channel();
        let mut answer = Some(answer);
        source.defer_packed_bn254(Box::new(move |input| {
            assert_eq!(input, [7; 192]);
            answer.take().unwrap()
        }));
        for _ in 0..1023 {
            source.record_trie_index(1);
        }
        assert!(source.defer_bn254_pairing(&[7; 192]));
        source.finish_bn254_pairing(Ok(true));
        source.record_trie_index(4);
        source.record_trie_index(5);
        assert!(frames.borrow().is_empty());
        reply.send(Bn254Advice::Words(vec![2])).unwrap();
        source.record_trie_index(6);
        assert_eq!(
            *frames.borrow(),
            [vec![1; 1023].into_iter().chain([2]).collect::<Vec<_>>()]
        );
        reply.send(Bn254Advice::Words(vec![3])).unwrap();
        reply.send(Bn254Advice::Finished(Ok(true))).unwrap();
        assert_eq!(source.finish_packed_stream(), Some(1028));
        let frames = frames.borrow();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], [vec![1; 1023], vec![2]].concat());
        assert_eq!(frames[1], [3, 4, 5, 6]);
    }

    #[test]
    fn pairing_worker_emits_partial_batch_at_query_end() {
        let oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        source.stream_packed_pairing(reply);
        source.record_trie_index(42);
        assert!(answer.try_recv().is_err());
        source.finish_query().unwrap();
        let Bn254Advice::Words(words) = answer.try_recv().unwrap() else {
            panic!("expected pairing words");
        };
        assert_eq!(words, [42]);
        assert_eq!(source.finish_packed_stream(), Some(1));
    }

    #[test]
    #[should_panic(expected = "native and hinted pairing disagree")]
    fn deferred_pairing_rejects_a_mismatched_result() {
        let oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
        source.stream_packed_words(Box::new(|_| panic!("published mismatched advice")));
        let (reply, answer) = std::sync::mpsc::channel();
        let mut answer = Some(answer);
        source.defer_packed_bn254(Box::new(move |_| answer.take().unwrap()));
        assert!(source.defer_bn254_pairing(&[7; 192]));
        reply.send(Bn254Advice::Words(vec![2, 3])).unwrap();
        reply.send(Bn254Advice::Finished(Ok(false))).unwrap();
        source.finish_bn254_pairing(Ok(true));
    }
}
