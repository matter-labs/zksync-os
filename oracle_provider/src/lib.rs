#![allow(clippy::bool_comparison)]
#![allow(clippy::precedence)]
#![allow(clippy::len_zero)]

#[cfg(all(
    not(target_arch = "riscv32"),
    not(all(target_pointer_width = "64", target_endian = "little"))
))]
compile_error!("ReadWitnessSource host recording requires a 64-bit little-endian host target");

// Hook zk_ee IOOracle to be NonDeterminismCSRSource

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use zk_ee::oracle::memory_io::host::{NativeQuerierMemory, QuerierMemory};
use zk_ee::oracle::memory_io::MemoryOracle;
use zk_ee::oracle::query_ids::{DISCONNECT_ORACLE_QUERY_ID, UART_QUERY_ID};
use zk_ee::oracle::usize_serialization::{UsizeDeserializable, UsizeSerializable};
use zk_ee::system::errors::internal::InternalError;
use zk_ee::{internal_error, oracle::IOOracle};

use riscv_transpiler::vm::NonDeterminismCSRSource;
pub use riscv_transpiler::vm::RamPeek;

pub struct DummyMemorySource;

impl RamPeek for DummyMemorySource {
    fn peek_word(&self, _address: u32) -> u32 {
        unreachable!("DummyMemorySource should not be read from")
    }
}

/// The memory of the RISC-V guest, for the processors of memory-based queries (see
/// [`OracleQueryProcessor::process_memory_query`]).
pub struct GuestMemory<'a, R: RamPeek + ?Sized>(pub &'a R);

impl<R: RamPeek + ?Sized> QuerierMemory for GuestMemory<'_, R> {
    fn word_size(&self) -> usize {
        size_of::<u32>()
    }

    fn read_u32(&self, address: usize) -> Result<u32, InternalError> {
        let address = u32::try_from(address)
            .map_err(|_| internal_error!("guest address does not fit into u32"))?;
        if !address.is_multiple_of(4) {
            return Err(internal_error!("unaligned guest address"));
        }
        Ok(self.0.peek_word(address))
    }
}

/// Sized adapter so unsized peekers (`[u32]`, generic `R: ?Sized`) can be
/// passed to the `&dyn RamPeek` based query processors.
struct PeekRef<'a, R: RamPeek + ?Sized>(&'a R);

impl<R: RamPeek + ?Sized> RamPeek for PeekRef<'_, R> {
    #[inline(always)]
    fn peek_word(&self, address: u32) -> u32 {
        self.0.peek_word(address)
    }
}

/// The run an oracle serves: where the queries come from, and which responses its processors produce
/// (see [`OracleQueryProcessor::process_memory_query`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunMode {
    /// A native run: the queries come from a querier in this process, and are answered for it only.
    #[default]
    NativeRunOnly,
    /// A native run that records the prover input: the queries come from a querier in this process, and
    /// are also answered for the RISC-V guest, whose responses are saved for its replay (see
    /// [`ReadWitnessSource`]).
    NativeRunSavingForRiscV,
    /// A run of the RISC-V guest in the simulator: the queries, and the memory pointers in them, come from
    /// the guest, and are answered for it only.
    RiscVRun,
}

impl RunMode {
    /// Whether the queries come from a querier in this process, which the responses of the native run are
    /// produced for
    pub const fn produces_native_run_responses(self) -> bool {
        match self {
            Self::NativeRunOnly | Self::NativeRunSavingForRiscV => true,
            Self::RiscVRun => false,
        }
    }

    /// Whether the responses of the RISC-V guest run are produced: to serve the guest, or to save them for
    /// its replay
    pub const fn produces_guest_run_responses(self) -> bool {
        match self {
            Self::NativeRunOnly => false,
            Self::NativeRunSavingForRiscV | Self::RiscVRun => true,
        }
    }
}

///
/// Structure that is responsible for buffering incoming queries till the end,
/// and then dispatching them to various responders. When constructed it checks
/// that responders do not try to serve the same query ID.
#[derive(Default)]
pub struct ZkEENonDeterminismSource {
    /// The run the oracle serves, which the processors of memory-based queries respond for.
    mode: RunMode,
    query_buffer: Option<QueryBuffer>,
    current_query_id: Option<u32>,
    current_iterator: Option<Box<dyn ExactSizeIterator<Item = usize> + 'static>>,
    iterator_len_to_indicate: Option<u32>,
    high_half: Option<u32>,
    is_connected_to_external_oracle: bool,
    /// Vector of different processors that are responsible for handling queries.
    processors: Vec<Box<dyn OracleQueryProcessor + 'static>>,
    /// Mapping from query_id to processor that is handling it (represented as index in processors vector above).
    ranges: BTreeMap<u32, usize>,
    /// The same for the queries served with the memory-based protocol.
    memory_query_ranges: BTreeMap<u32, usize>,
    /// Words of the response to the current memory-based query that the querier did not read yet.
    memory_response: VecDeque<u32>,
    /// The response of the RISC-V guest run to the current memory-based query of a querier in this process:
    /// the words the guest reads in place of the querier, for a native run that records them (see
    /// [`ReadWitnessSource`]).
    guest_run_response: Vec<u32>,
    /// The memory-based query whose input word the guest sends next, when running as the CSR source.
    memory_query_awaiting_input: Option<u32>,
}

impl ZkEENonDeterminismSource {
    /// An oracle without processors for the run `mode` (the default is a native run only).
    pub fn new(mode: RunMode) -> Self {
        let mut source = Self::default();
        source.mode = mode;
        source
    }

    /// Sets the run the oracle serves, before it serves queries.
    pub fn set_run_mode(&mut self, mode: RunMode) {
        self.mode = mode;
    }

    #[track_caller]
    pub fn add_external_processor<P: OracleQueryProcessor + 'static>(&mut self, processor: P) {
        let processor_id = self.processors.len();
        for id in processor.supported_query_ids() {
            let existing = self.ranges.insert(id, processor_id);
            assert!(
                existing.is_none() && !self.memory_query_ranges.contains_key(&id),
                "more than one processor for query id 0x{id:08x}"
            );
        }
        for id in processor.supported_memory_query_ids() {
            let existing = self.memory_query_ranges.insert(id, processor_id);
            assert!(
                existing.is_none() && !self.ranges.contains_key(&id),
                "more than one processor for query id 0x{id:08x}"
            );
        }
        self.processors.push(Box::new(processor));
        self.is_connected_to_external_oracle = true;
    }

    /// Serves a memory-based query of the querier of the run, and keeps the response for it to read, and in
    /// a native run that records the prover input the response of the RISC-V guest run.
    fn process_memory_query(
        &mut self,
        query_id: u32,
        input_word: usize,
        memory: &dyn QuerierMemory,
    ) -> Result<(), InternalError> {
        let Some(processor_id) = self.memory_query_ranges.get(&query_id).copied() else {
            return Err(internal_error!("invalid query ID"));
        };
        let mode = self.mode;
        let mut native_run_responses = Vec::new();
        let mut guest_run_responses = Vec::new();
        let started = query_timing::start();
        self.processors[processor_id].process_memory_query(
            query_id,
            input_word,
            memory,
            mode,
            &mut native_run_responses,
            &mut guest_run_responses,
        );
        query_timing::record(query_id, None, started);
        // the responses of the runs of the mode, and only those
        let responds_for_mode = match mode {
            RunMode::NativeRunOnly => guest_run_responses.is_empty(),
            RunMode::NativeRunSavingForRiscV => {
                native_run_responses.is_empty() == guest_run_responses.is_empty()
            }
            RunMode::RiscVRun => native_run_responses.is_empty(),
        };
        if !responds_for_mode {
            return Err(internal_error!(
                "the query processor does not respond for the run mode"
            ));
        }
        match mode {
            RunMode::NativeRunOnly => self.memory_response = native_run_responses.into(),
            RunMode::NativeRunSavingForRiscV => {
                self.memory_response = native_run_responses.into();
                self.guest_run_response = guest_run_responses;
            }
            RunMode::RiscVRun => self.memory_response = guest_run_responses.into(),
        }
        Ok(())
    }

    fn process_buffered_query(&mut self, memory: &dyn RamPeek) {
        assert!(self.current_iterator.is_none());
        assert!(self.current_query_id.is_none());

        let buffer = self.query_buffer.take().expect("must exist");
        let query_id = buffer.query_type;
        let buffer = buffer.buffer;
        let Some(processor_id) = self.ranges.get(&query_id).copied() else {
            panic!("Can not process query with ID = 0x{query_id:08x}");
        };
        let processor = &mut self.processors[processor_id];
        let started = query_timing::start();
        let new_iterator = processor.process_buffered_query(query_id, buffer, memory);
        query_timing::record(query_id, None, started);

        let result_len = new_iterator.len() * 2; // NOTE for mismatch of 32/64-bit archs
        self.iterator_len_to_indicate = Some(result_len as u32);
        if result_len > 0 {
            self.current_query_id = Some(query_id);
            self.current_iterator = Some(new_iterator);
        }
    }

    /// Reads the next 32bits.
    /// Our iterators and queues hold usize elements (u64), so we have to do some splitting and caching.
    fn read_impl(&mut self) -> u32 {
        // We mocked reads, so it's filtered out before
        if self.is_connected_to_external_oracle == false {
            return 0;
        }

        if let Some(word) = self.memory_response.pop_front() {
            return word;
        }

        if let Some(iterator_len_to_indicate) = self.iterator_len_to_indicate.take() {
            return iterator_len_to_indicate;
        }

        // This is the 32 bits remaining from the previous item - return them now.
        if let Some(high) = self.high_half.take() {
            return high;
        }
        // If we didn't have any partial data left, we should fetch another element from the iterator.
        let Some(current_iterator) = self.current_iterator.as_mut() else {
            panic!("trying to read, but data is not prepared");
        };
        let next = current_iterator.next().expect("must contain next element");
        if current_iterator.len() == 0 {
            // we are done - there are no more elements left after this one.
            self.current_query_id = None;
            self.current_iterator = None;
        }
        // Split the 64 bits into 2 pieces - one is put into 'high' field, to be returned later
        // and the other one is returned immediately.
        let high = (next >> 32) as u32;
        let low = next as u32;
        self.high_half = Some(high);

        low
    }

    fn write_impl(&mut self, memory: &dyn RamPeek, value: u32) {
        if self.current_query_id.is_some() {
            println!(
                "Current query ID = 0x{:08x} iterator is not consumed in full, but received value 0x{:08x}",
                self.current_query_id.unwrap(),
                value
            );
            self.current_query_id = None;
        }

        // may have something from remains
        if self.current_iterator.is_some() {
            if self.current_iterator.as_ref().unwrap().len() != 0 {
                println!(
                    "Current iterator is not consumed in full, but received value 0x{value:08x}"
                );
            }
            self.current_iterator = None;
        }
        if self.iterator_len_to_indicate.is_some() {
            self.iterator_len_to_indicate = None;
        }
        if self.high_half.is_some() {
            self.high_half = None;
        }
        if !self.memory_response.is_empty() {
            println!(
                "Response to a memory-based query is not consumed in full, but received value 0x{value:08x}"
            );
            self.memory_response.clear();
        }

        if let Some(query_id) = self.memory_query_awaiting_input.take() {
            // a memory-based query is two words: the ID and the input word, which may be a guest
            // address that the processor reads through while the guest waits
            if query_id == DISCONNECT_ORACLE_QUERY_ID {
                self.is_connected_to_external_oracle = false;
            } else {
                assert_eq!(
                    self.mode,
                    RunMode::RiscVRun,
                    "the oracle serves a native run, not the RISC-V guest"
                );
                self.process_memory_query(query_id, value as usize, &GuestMemory(memory))
                    .expect("must serve the memory-based query");
            }
        } else if let Some(query_buffer) = self.query_buffer.as_mut() {
            let complete = query_buffer.write(value);
            if complete {
                self.process_buffered_query(memory);
            }
        } else {
            if self.is_connected_to_external_oracle == false && value != UART_QUERY_ID {
                // we are not interested in general to start another query
                return;
            }

            if self.memory_query_ranges.contains_key(&value) || value == DISCONNECT_ORACLE_QUERY_ID
            {
                self.memory_query_awaiting_input = Some(value);
                return;
            }

            let new_buffer = QueryBuffer::empty_for_query_type(value);
            self.query_buffer = Some(new_buffer);
        }
    }
}

impl IOOracle for ZkEENonDeterminismSource {
    type RawIterator<'a> = Box<dyn ExactSizeIterator<Item = usize> + 'static>;

    fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
        &'a mut self,
        query_type: u32,
        input: &I,
    ) -> Result<Self::RawIterator<'a>, InternalError> {
        if self.is_connected_to_external_oracle == false {
            return Ok(Box::new([].into_iter()));
        }
        let Some(processor) = self.ranges.get(&query_type).copied() else {
            return Err(internal_error!("invalid query ID"));
        };
        let processor = &mut self.processors[processor];
        let response = processor.process_buffered_query(
            query_type,
            UsizeSerializable::iter(input).collect::<Vec<usize>>(),
            &DummyMemorySource,
        );

        Ok(response)
    }
}

/// The querier runs in this process (forward mode, and the native run that records the prover input).
impl MemoryOracle for ZkEENonDeterminismSource {
    fn send_query(&mut self, query_id: u32, input_word: usize) -> Result<(), InternalError> {
        if !self.mode.produces_native_run_responses() {
            return Err(internal_error!(
                "the oracle serves the RISC-V guest, not a querier in this process"
            ));
        }
        self.guest_run_response.clear();
        if !self.memory_response.is_empty() {
            self.memory_response.clear();
            return Err(internal_error!(
                "previous oracle response was not consumed in full"
            ));
        }
        if query_id == DISCONNECT_ORACLE_QUERY_ID {
            self.is_connected_to_external_oracle = false;
        }
        if self.is_connected_to_external_oracle == false {
            // as when running as the CSR source, reads return zeroes
            return Ok(());
        }
        // SAFETY: the querier of this process exposes the memory the input word refers to while it sends
        // the query, i.e. during this call
        let memory = unsafe { NativeQuerierMemory::new() };
        self.process_memory_query(query_id, input_word, &memory)
    }

    fn read_word(&mut self) -> Result<u32, InternalError> {
        match self.memory_response.pop_front() {
            Some(word) => Ok(word),
            None if self.is_connected_to_external_oracle == false => Ok(0),
            None => Err(internal_error!("oracle response is shorter than expected")),
        }
    }

    unsafe fn write_words(&mut self, dst: *mut u32, num_words: usize) -> Result<(), InternalError> {
        if self.memory_response.len() < num_words {
            if self.is_connected_to_external_oracle == false {
                // SAFETY: guaranteed by the caller
                unsafe { dst.write_bytes(0, num_words) };
                return Ok(());
            }
            return Err(internal_error!("oracle response is shorter than expected"));
        }
        for (i, word) in self.memory_response.drain(..num_words).enumerate() {
            // SAFETY: `i < num_words`, and the caller guarantees `dst` is valid for `num_words` words
            unsafe { dst.add(i).write(word) };
        }
        Ok(())
    }

    fn finish_query(&mut self) -> Result<(), InternalError> {
        if self.memory_response.is_empty() {
            Ok(())
        } else {
            self.memory_response.clear();
            Err(internal_error!("oracle response contains excess data"))
        }
    }
}

pub trait OracleQueryProcessor {
    /// IDs of the queries served with the iterator-based protocol (for example BlockLevelMetadataIterator).
    fn supported_query_ids(&self) -> Vec<u32> {
        Vec::new()
    }
    fn supports_query_id(&self, query_id: u32) -> bool {
        self.supported_query_ids().contains(&query_id)
    }

    fn process_buffered_query(
        &mut self,
        query_id: u32,
        _query: Vec<usize>,
        _memory: &dyn RamPeek,
    ) -> Box<dyn ExactSizeIterator<Item = usize> + 'static + Send + Sync> {
        panic!("query ID 0x{query_id:08x} is not served with the iterator-based protocol")
    }

    /// IDs of the queries served with the memory-based protocol (`zk_ee::oracle::memory_io`).
    fn supported_memory_query_ids(&self) -> Vec<u32> {
        Vec::new()
    }

    /// Serves a query of the memory-based protocol. `input_word` is the input word the querier sent, and
    /// `memory` reads the memory of the querier it may refer to (see `zk_ee::oracle::memory_io::host`).
    /// `mode` tells the querier apart: a querier in this process (a native run), or the RISC-V guest in the
    /// simulator, which the memory pointers of the query then belong to.
    ///
    /// Appends the response words, exactly as the querier reads them, for the runs of `mode`: to
    /// `native_run_responses` as a querier in this process reads them, to `guest_run_responses` as the
    /// RISC-V guest reads them. The oracle serves the responses of its querier, and a native run that
    /// records the prover input saves the responses of the guest run, which the guest reads in place of
    /// the native querier on replay (see [`ReadWitnessSource`]); a run on the RISC-V guest has no
    /// responses of a native run. A response that is the same on every target goes through
    /// [`respond_to_every_target`]; the field hints, for example, follow the representation of field
    /// elements on each target.
    fn process_memory_query(
        &mut self,
        query_id: u32,
        _input_word: usize,
        _memory: &dyn QuerierMemory,
        _mode: RunMode,
        _native_run_responses: &mut Vec<u32>,
        _guest_run_responses: &mut Vec<u32>,
    ) {
        panic!("query ID 0x{query_id:08x} is not served with the memory-based protocol")
    }
}

/// Appends a response that is the same on every target to the responses of the runs of `mode` (see
/// [`OracleQueryProcessor::process_memory_query`]).
pub fn respond_to_every_target(
    mode: RunMode,
    mut response: Vec<u32>,
    native_run_responses: &mut Vec<u32>,
    guest_run_responses: &mut Vec<u32>,
) {
    match mode {
        RunMode::NativeRunOnly => native_run_responses.append(&mut response),
        RunMode::NativeRunSavingForRiscV => {
            guest_run_responses.extend_from_slice(&response);
            native_run_responses.append(&mut response);
        }
        RunMode::RiscVRun => guest_run_responses.append(&mut response),
    }
}

struct QueryBuffer {
    query_type: u32,
    remaining_len: Option<usize>,
    write_low: bool,
    buffer: Vec<usize>,
}

impl QueryBuffer {
    fn empty_for_query_type(query_type: u32) -> Self {
        Self {
            query_type,
            remaining_len: None,
            write_low: true,
            buffer: Vec::new(),
        }
    }

    fn write(&mut self, value: u32) -> bool {
        // NOTE: we have to match between 32 bit inner env and 64 bit outer env
        if let Some(remaining_len) = self.remaining_len.as_mut() {
            // println!("Writing word 0x{:08x} for query ID = 0x{:08x}", value, self.query_type);
            if self.write_low {
                self.buffer.push(value as usize);
                self.write_low = false;
            } else {
                let last = self.buffer.last_mut().unwrap();
                *last |= (value as usize) << 32;
                self.write_low = true;
            }
            *remaining_len -= 1;

            *remaining_len == 0
        } else {
            // println!("Expecting {} words for query ID = 0x{:08x}", value, self.query_type);
            self.remaining_len = Some(value as usize);
            if value == 0 {
                // nothing else to expect
                true
            } else {
                false
            }
        }
    }
}

impl Drop for ZkEENonDeterminismSource {
    fn drop(&mut self) {
        query_timing::report_and_reset();
    }
}

/// Opt-in accounting of the host time spent answering oracle queries, per query ID and, for
/// processors that report it, per operation inside the query. Enabled by the environment
/// variable `ORACLE_QUERY_TIMING`; the table is printed to stderr when an oracle is dropped.
pub mod query_timing {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type Key = (u32, Option<u32>);
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static STATS: Mutex<BTreeMap<Key, (u64, Duration)>> = Mutex::new(BTreeMap::new());

    pub fn enabled() -> bool {
        *ENABLED.get_or_init(|| std::env::var_os("ORACLE_QUERY_TIMING").is_some())
    }

    /// The start of a timed section, `None` when the accounting is off
    pub fn start() -> Option<Instant> {
        enabled().then(Instant::now)
    }

    /// Adds the time since `started` to the query `query_id` (`operation` = a kind inside it)
    pub fn record(query_id: u32, operation: Option<u32>, started: Option<Instant>) {
        let Some(started) = started else { return };
        let elapsed = started.elapsed();
        let mut stats = STATS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = stats.entry((query_id, operation)).or_default();
        entry.0 += 1;
        entry.1 += elapsed;
    }

    pub fn report_and_reset() {
        if !enabled() {
            return;
        }
        let stats = core::mem::take(
            &mut *STATS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        if stats.is_empty() {
            return;
        }
        let mut rows: Vec<_> = stats.into_iter().collect();
        rows.sort_by_key(|(_, (_, time))| core::cmp::Reverse(*time));
        let total: Duration = rows
            .iter()
            .filter(|((_, operation), _)| operation.is_none())
            .map(|(_, (_, time))| *time)
            .sum();
        eprintln!("oracle query timing, {total:?} in total:");
        for ((query_id, operation), (count, time)) in rows {
            let kind = match operation {
                Some(operation) => format!("0x{query_id:08x} op {operation}"),
                None => format!("0x{query_id:08x}"),
            };
            eprintln!(
                "  {kind:<22} {count:>9} queries {:>12.3} ms {:>10.2} us/query",
                time.as_secs_f64() * 1e3,
                time.as_secs_f64() * 1e6 / count as f64
            );
        }
    }
}

// Now we hook an access
impl NonDeterminismCSRSource for ZkEENonDeterminismSource {
    #[allow(clippy::let_and_return)]
    fn read(&mut self) -> u32 {
        let value = self.read_impl();
        // println!("`NonDeterminismCSRSource` returned 0x{:08x}", value);
        value
    }

    fn write_with_memory_access<R: RamPeek + ?Sized>(&mut self, ram: &R, value: u32) {
        // println!("`NonDeterminismCSRSource` received 0x{:08x}", value);
        self.write_impl(&PeekRef(ram), value);
    }

    fn write_with_memory_access_raw(&mut self, ram: &[u32], value: u32) {
        self.write_impl(&PeekRef(ram), value);
    }

    fn write_with_memory_access_dyn(&mut self, ram: &dyn RamPeek, value: u32) {
        self.write_impl(ram, value);
    }
}

type PackedStream = Rc<RefCell<StreamSink>>;

pub enum Bn254Advice {
    Words(Vec<u64>),
    Finished(Result<bool, ()>),
}

type DeferBn254 = Box<dyn FnMut(&[u8]) -> Receiver<Bn254Advice>>;

struct PendingBn254 {
    answer: Receiver<Bn254Advice>,
    expected: Option<Result<bool, ()>>,
    suffix: Vec<u64>,
}

struct StreamSink {
    pending: Vec<u64>,
    pairing: Option<PendingBn254>,
    publish: Box<dyn FnMut(&[u64])>,
    words: usize,
}

impl StreamSink {
    fn append(&mut self, words: impl IntoIterator<Item = u64>) {
        for word in words {
            self.pending.push(word);
            self.words += 1;
            if self.pending.len() == 1024 {
                self.flush();
            }
        }
    }

    fn drain_pairing(&mut self, wait: bool) {
        while let Some(pairing) = &self.pairing {
            let answer = if wait {
                pairing.answer.recv().expect("pairing advice worker failed")
            } else {
                match pairing.answer.try_recv() {
                    Ok(answer) => answer,
                    Err(TryRecvError::Empty) => return,
                    Err(TryRecvError::Disconnected) => panic!("pairing advice worker failed"),
                }
            };
            match answer {
                // The worker can release the prefix now. Completion must agree before the
                // suffix can be released or the stream sealed.
                Bn254Advice::Words(words) => self.append(words),
                Bn254Advice::Finished(result) => {
                    let pairing = self.pairing.take().unwrap();
                    assert_eq!(
                        result,
                        pairing.expected.expect("native pairing result"),
                        "native and hinted pairing disagree"
                    );
                    self.append(pairing.suffix);
                }
            }
        }
    }

    fn record(&mut self, mut words: impl Iterator<Item = u64>) {
        self.drain_pairing(false);
        if let Some(pairing) = &mut self.pairing {
            const MAX_SUFFIX_WORDS: usize = 1 << 16;
            let remaining = MAX_SUFFIX_WORDS - pairing.suffix.len();
            pairing.suffix.extend(words.by_ref().take(remaining));
            if pairing.suffix.len() < MAX_SUFFIX_WORDS {
                return;
            }
            self.drain_pairing(true);
        }
        self.append(words);
    }

    fn flush(&mut self) {
        if !self.pending.is_empty() {
            (self.publish)(&self.pending);
            self.pending.clear();
        }
    }
}

fn record_packed(
    packed: &Rc<RefCell<Vec<u64>>>,
    stream: Option<&PackedStream>,
    words: impl IntoIterator<Item = u64>,
) {
    if let Some(stream) = stream {
        stream.borrow_mut().record(words.into_iter());
        return;
    }
    packed.borrow_mut().extend(words);
}

/// Wraps the original source and remembers all the read accesses.
pub struct ReadWitnessSource {
    original_source: ZkEENonDeterminismSource,
    read_items: Rc<RefCell<Vec<u32>>>,
    /// Whether the guest reads the responses of the memory-based protocol as the querier of
    /// this process does (see [`Self::new_for_native_layout_guest`])
    guest_reads_native_responses: bool,
    /// The advice words of such a guest, which carry 64 bits each
    packed_read_items: Rc<RefCell<Vec<u64>>>,
    query_word_offsets: Vec<(u32, usize)>,
    packed_stream: Option<PackedStream>,
    flush_on_query: bool,
    defer_bn254: Option<DeferBn254>,
}

impl ReadWitnessSource {
    /// Records the input of the RV32 guest, which reads the responses of the memory-based
    /// protocol in its own representation (the bigint delegation's).
    pub fn new(original_source: ZkEENonDeterminismSource) -> Self {
        Self {
            original_source,
            read_items: Rc::new(RefCell::new(vec![])),
            guest_reads_native_responses: false,
            packed_read_items: Rc::new(RefCell::new(vec![])),
            query_word_offsets: Vec::new(),
            packed_stream: None,
            flush_on_query: false,
            defer_bn254: None,
        }
    }

    /// Records the input of a guest that runs the code of this process on a 64-bit target
    /// without the bigint delegation (RV64): it sends the same queries and reads the same
    /// words, so the words the querier of this process reads are recorded, and the responses
    /// in the representation of the RV32 guest are dropped.
    ///
    /// Each scalar, payload limb and native-word length occupies one u64.
    /// Partial payload limbs are zero-extended. The iterator protocol also
    /// counts native words. The RV32 recording remains in `read_items`.
    pub fn new_for_native_layout_guest(original_source: ZkEENonDeterminismSource) -> Self {
        Self {
            guest_reads_native_responses: true,
            ..Self::new(original_source)
        }
    }

    /// Query ID and first tape word for each query in the RV64 recording.
    pub fn query_word_offsets(&self) -> &[(u32, usize)] {
        &self.query_word_offsets
    }

    /// The advice words of a guest of [`Self::new_for_native_layout_guest`]
    pub fn get_packed_read_items(&self) -> Rc<RefCell<Vec<u64>>> {
        self.packed_read_items.clone()
    }

    /// Publish packed RV64 advice in batches of at most 1024 words.
    pub fn stream_packed_words(&mut self, publish: Box<dyn FnMut(&[u64])>) {
        assert!(self.guest_reads_native_responses && self.packed_stream.is_none());
        assert!(self.packed_read_items.borrow().is_empty());
        self.packed_stream = Some(Rc::new(RefCell::new(StreamSink {
            pending: Vec::with_capacity(1024),
            pairing: None,
            publish,
            words: 0,
        })));
    }

    /// Produce the words for one deferred pairing. Flush each query's partial batch
    /// before the next query so a slow hint cannot delay completed replies.
    pub fn stream_packed_pairing(&mut self, reply: std::sync::mpsc::SyncSender<Bn254Advice>) {
        self.stream_packed_words(Box::new(move |words| {
            let _ = reply.send(Bn254Advice::Words(words.to_vec()));
        }));
        self.flush_on_query = true;
    }

    /// Defer BN254 advice while retaining its position in a live packed stream.
    pub fn defer_packed_bn254(&mut self, defer: DeferBn254) {
        assert!(self.packed_stream.is_some() && self.defer_bn254.is_none());
        self.defer_bn254 = Some(defer);
    }

    /// Flush the last batch after the native STF succeeds.
    pub fn finish_packed_stream(&mut self) -> Option<usize> {
        self.flush_on_query = false;
        self.packed_stream.take().map(|stream| {
            let mut stream = stream.borrow_mut();
            stream.drain_pairing(true);
            stream.flush();
            stream.words
        })
    }

    fn packed(&mut self, words: impl IntoIterator<Item = u64>) {
        record_packed(&self.packed_read_items, self.packed_stream.as_ref(), words);
    }

    pub fn get_read_items(&self) -> Rc<RefCell<Vec<u32>>> {
        self.read_items.clone()
    }
}

impl NonDeterminismCSRSource for ReadWitnessSource {
    fn read(&mut self) -> u32 {
        let item = self.original_source.read();
        // On read - remember the items.
        self.read_items.borrow_mut().push(item);
        item
    }

    fn write_with_memory_access<R: RamPeek + ?Sized>(&mut self, ram: &R, value: u32) {
        self.original_source.write_with_memory_access(ram, value);
    }

    fn write_with_memory_access_raw(&mut self, ram: &[u32], value: u32) {
        self.original_source
            .write_with_memory_access_raw(ram, value);
    }

    fn write_with_memory_access_dyn(&mut self, ram: &dyn RamPeek, value: u32) {
        self.original_source
            .write_with_memory_access_dyn(ram, value);
    }
}

impl IOOracle for ReadWitnessSource {
    fn defer_bn254_pairing(&mut self, input: &[u8]) -> bool {
        let Some(defer) = &mut self.defer_bn254 else {
            return false;
        };
        let mut stream = self.packed_stream.as_ref().unwrap().borrow_mut();
        stream.drain_pairing(true);
        stream.pairing = Some(PendingBn254 {
            answer: defer(input),
            expected: None,
            suffix: Vec::new(),
        });
        true
    }

    fn finish_bn254_pairing(&mut self, result: Result<bool, ()>) {
        let mut stream = self.packed_stream.as_ref().unwrap().borrow_mut();
        let pairing = stream.pairing.as_mut().expect("deferred pairing");
        assert!(pairing.expected.replace(result).is_none());
        stream.drain_pairing(false);
    }

    fn record_trie_index(&mut self, index: usize) {
        if self.guest_reads_native_responses {
            self.packed([index as u64]);
        }
    }

    type RawIterator<'a> = <ZkEENonDeterminismSource as IOOracle>::RawIterator<'a>;

    fn raw_query<'a, I>(
        &'a mut self,
        query_type: u32,
        input: &I,
    ) -> Result<Self::RawIterator<'a>, InternalError>
    where
        I: UsizeSerializable + UsizeDeserializable,
    {
        let inner = self.original_source.raw_query(query_type, input)?;
        // First add the length of the iterator.
        let len = inner.len();
        if self.guest_reads_native_responses {
            if self.packed_stream.is_none() {
                self.query_word_offsets
                    .push((query_type, self.packed_read_items.borrow().len()));
            }
            self.packed([len as u64]);
            let packed_read_items = Rc::clone(&self.packed_read_items);
            let stream = self.packed_stream.clone();
            return Ok(Box::new(inner.inspect(move |v| {
                record_packed(&packed_read_items, stream.as_ref(), [*v as u64]);
            })));
        }
        // Len is multiplied by 2 to account for 32/64-bit mismatch
        let len_u32 = u32::try_from(len.checked_mul(2).expect("response length overflow"))
            .expect("iterator length does not fit into u32");
        self.read_items.borrow_mut().push(len_u32);
        let read_items = Rc::clone(&self.read_items);
        let wrapped: Self::RawIterator<'a> = Box::new(inner.inspect(move |v| {
            record_usize_as_u32_words(&mut read_items.borrow_mut(), *v);
        }));

        Ok(wrapped)
    }
}

/// Records the responses of the RISC-V guest run, the words the guest reads in place of the querier of this
/// process, which the processors produce along with the responses they serve in the
/// [`RunMode::NativeRunSavingForRiscV`] mode (see [`OracleQueryProcessor::process_memory_query`]). A
/// disconnected oracle does not respond, and the zeroes the querier reads then are recorded as read: the
/// guest reads zeroes then too.
impl MemoryOracle for ReadWitnessSource {
    fn send_query(&mut self, query_id: u32, input_word: usize) -> Result<(), InternalError> {
        if self.original_source.mode != RunMode::NativeRunSavingForRiscV {
            return Err(internal_error!(
                "recording the prover input needs the run mode that saves the responses for the RISC-V guest"
            ));
        }
        self.original_source.send_query(query_id, input_word)?;
        if self.guest_reads_native_responses && self.packed_stream.is_none() {
            self.query_word_offsets
                .push((query_id, self.packed_read_items.borrow().len()));
        }
        let guest_run_response = core::mem::take(&mut self.original_source.guest_run_response);
        if !self.guest_reads_native_responses {
            self.read_items.borrow_mut().extend(guest_run_response);
        }
        Ok(())
    }

    fn read_word(&mut self) -> Result<u32, InternalError> {
        let word = self.original_source.read_word()?;
        if self.guest_reads_native_responses {
            self.packed([word.into()]);
        } else if self.records_reads() {
            self.read_items.borrow_mut().push(word);
        }
        Ok(word)
    }

    fn read_response_len(&mut self) -> Result<usize, InternalError> {
        if self.guest_reads_native_responses {
            let len = self.original_source.read_response_len()?;
            self.packed([len as u64]);
            Ok(len)
        } else {
            let count = self.read_word()? as usize;
            let scale = core::mem::size_of::<usize>() / 4;
            if !count.is_multiple_of(scale) {
                return Err(internal_error!("invalid native response length"));
            }
            Ok(count / scale)
        }
    }

    fn read_modexp_lengths(&mut self) -> Result<(usize, usize), InternalError> {
        let (q, r) = self.original_source.read_modexp_lengths()?;
        if self.guest_reads_native_responses {
            if (q | r) & 1 != 0 {
                return Err(internal_error!(
                    "native ModExp responder returned a partial limb"
                ));
            }
            self.packed([(q / 2) as u64, (r / 2) as u64]);
        } else if self.records_reads() {
            self.read_items.borrow_mut().extend([q as u32, r as u32]);
        }
        Ok((q, r))
    }

    fn read_u64(&mut self) -> Result<u64, InternalError> {
        if !self.guest_reads_native_responses {
            // two words to the guest of the other layout
            let low = self.read_word()?;
            let high = self.read_word()?;
            return Ok(u64::from(low) | u64::from(high) << 32);
        }
        let value = self.original_source.read_u64()?;
        self.packed([value]);
        Ok(value)
    }

    unsafe fn write_words(&mut self, dst: *mut u32, num_words: usize) -> Result<(), InternalError> {
        // SAFETY: guaranteed by the caller
        unsafe { self.original_source.write_words(dst, num_words)? };
        if self.guest_reads_native_responses {
            // SAFETY: the words were just written
            let words = unsafe { core::slice::from_raw_parts(dst, num_words) };
            let (pairs, last) = words.as_chunks::<2>();
            self.packed(
                pairs
                    .iter()
                    .map(|[low, high]| u64::from(*low) | u64::from(*high) << 32)
                    .chain(last.iter().map(|word| u64::from(*word))),
            );
        } else if self.records_reads() {
            // SAFETY: the words were just written
            let words = unsafe { core::slice::from_raw_parts(dst, num_words) };
            self.read_items.borrow_mut().extend_from_slice(words);
        }
        Ok(())
    }

    fn finish_query(&mut self) -> Result<(), InternalError> {
        self.original_source.finish_query()?;
        if self.flush_on_query {
            self.packed_stream.as_ref().unwrap().borrow_mut().flush();
        }
        Ok(())
    }
}

impl ReadWitnessSource {
    /// Whether the words the querier of this process reads are the ones the guest reads: always
    /// for a guest with the layout of this process, and for the zeroes of a disconnected oracle
    fn records_reads(&self) -> bool {
        self.guest_reads_native_responses || !self.original_source.is_connected_to_external_oracle
    }
}

fn record_usize_as_u32_words(dst: &mut Vec<u32>, value: usize) {
    {
        let v = value as u64;
        // LE
        dst.push((v & 0xFFFF_FFFF) as u32);
        dst.push((v >> 32) as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;



    const TEST_QUERY_ID: u32 = 0x1234_5678;

    struct FixedResponseProcessor;

    impl OracleQueryProcessor for FixedResponseProcessor {
        fn supported_query_ids(&self) -> Vec<u32> {
            vec![TEST_QUERY_ID]
        }

        fn process_buffered_query(
            &mut self,
            query_id: u32,
            query: Vec<usize>,
            _memory: &dyn RamPeek,
        ) -> Box<dyn ExactSizeIterator<Item = usize> + 'static + Send + Sync> {
            assert_eq!(query_id, TEST_QUERY_ID);
            assert_eq!(query, vec![7usize]);
            Box::new(vec![0x1122_3344_5566_7788usize, 0x99aa_bbcc_ddee_ff00usize].into_iter())
        }
    }

    #[test]
    fn read_witness_source_records_length_and_words() {
        let mut oracle = ZkEENonDeterminismSource::default();
        oracle.add_external_processor(FixedResponseProcessor);

        let mut source = ReadWitnessSource::new(oracle);
        let response: Vec<usize> = source.raw_query(TEST_QUERY_ID, &7u64).unwrap().collect();
        assert_eq!(
            response,
            vec![0x1122_3344_5566_7788usize, 0x99aa_bbcc_ddee_ff00usize]
        );
        assert_eq!(
            *source.get_read_items().borrow(),
            vec![4, 0x5566_7788, 0x1122_3344, 0xddee_ff00, 0x99aa_bbcc,]
        );
    }

    use zk_ee::oracle::memory_io::host::{write_dynamic_bytes, ReadQueryInput, WriteQueryOutput};
    use zk_ee::oracle::memory_io::{DynamicOracleQuery, OracleQuery};
    use zk_ee::utils::Bytes32;

    const SWAP_QUERY_ID: u32 = 0x1234_0001;
    const BYTES_QUERY_ID: u32 = 0x1234_0002;

    /// A composite input, and a composite output.
    struct SwapQuery;

    impl OracleQuery for SwapQuery {
        const QUERY_ID: u32 = SWAP_QUERY_ID;
        type Input = (Bytes32, Bytes32);
        type Output = (Bytes32, Bytes32);
    }

    /// An input passed by address, and a dynamically sized output of the first 13 bytes of it.
    struct BytesQuery;

    impl DynamicOracleQuery for BytesQuery {
        const QUERY_ID: u32 = BYTES_QUERY_ID;
        type Input = Bytes32;
    }

    struct MemoryProcessor;

    impl OracleQueryProcessor for MemoryProcessor {
        fn supported_query_ids(&self) -> Vec<u32> {
            vec![]
        }

        fn process_buffered_query(
            &mut self,
            _query_id: u32,
            _query: Vec<usize>,
            _memory: &dyn RamPeek,
        ) -> Box<dyn ExactSizeIterator<Item = usize> + 'static + Send + Sync> {
            unreachable!()
        }

        fn supported_memory_query_ids(&self) -> Vec<u32> {
            vec![SWAP_QUERY_ID, BYTES_QUERY_ID]
        }

        fn process_memory_query(
            &mut self,
            query_id: u32,
            input_word: usize,
            memory: &dyn QuerierMemory,
            mode: RunMode,
            native_run_responses: &mut Vec<u32>,
            guest_run_responses: &mut Vec<u32>,
        ) {
            let mut response = vec![];
            match query_id {
                SWAP_QUERY_ID => {
                    let (a, b) = <(Bytes32, Bytes32)>::read_input(memory, input_word).unwrap();
                    (b, a).write_output(&mut response);
                }
                BYTES_QUERY_ID => {
                    let value = Bytes32::read_input(memory, input_word).unwrap();
                    write_dynamic_bytes(&value.as_u8_array_ref()[..13], &mut response);
                }
                _ => unreachable!(),
            }
            respond_to_every_target(mode, response, native_run_responses, guest_run_responses);
        }
    }

    const REPRESENTATION_QUERY_ID: u32 = 0x1234_0003;

    /// Echoes a value, in a representation that depends on the target: as is for a querier in this
    /// process, with the words in reverse order for the guest.
    struct RepresentationQuery;

    impl OracleQuery for RepresentationQuery {
        const QUERY_ID: u32 = REPRESENTATION_QUERY_ID;
        type Input = Bytes32;
        type Output = Bytes32;
    }

    /// Serves [`RepresentationQuery`] for the runs of the mode, or, when it does not follow the mode,
    /// for a native run only.
    struct RepresentationProcessor {
        follows_mode: bool,
    }

    impl OracleQueryProcessor for RepresentationProcessor {
        fn supported_memory_query_ids(&self) -> Vec<u32> {
            vec![REPRESENTATION_QUERY_ID]
        }

        fn process_memory_query(
            &mut self,
            query_id: u32,
            input_word: usize,
            memory: &dyn QuerierMemory,
            mode: RunMode,
            native_run_responses: &mut Vec<u32>,
            guest_run_responses: &mut Vec<u32>,
        ) {
            assert_eq!(query_id, REPRESENTATION_QUERY_ID);
            let value = Bytes32::read_input(memory, input_word).unwrap();
            let words = words(value.as_u8_array_ref());
            if !self.follows_mode || mode.produces_native_run_responses() {
                native_run_responses.extend_from_slice(&words);
            }
            if self.follows_mode && mode.produces_guest_run_responses() {
                guest_run_responses.extend(words.iter().rev());
            }
        }
    }

    const REPRESENTATION: RepresentationProcessor = RepresentationProcessor { follows_mode: true };

    fn bytes32(seed: u8) -> Bytes32 {
        Bytes32::from_array(core::array::from_fn(|i| seed.wrapping_add(i as u8)))
    }

    fn words(bytes: &[u8]) -> Vec<u32> {
        bytes
            .chunks(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()))
            .collect()
    }

    #[test]
    fn memory_queries_in_process_record_the_words_the_guest_reads() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        oracle.add_external_processor(MemoryProcessor);
        let mut source = ReadWitnessSource::new(oracle);
        let (a, b) = (bytes32(1), bytes32(100));

        assert_eq!(SwapQuery::get(&mut source, (&a, &b)).unwrap(), (b, a));

        let mut vector = Vec::with_capacity(4);
        assert_eq!(
            BytesQuery::get_into(&mut source, &a, &mut vector).unwrap(),
            2
        );
        let bytes: Vec<u8> = vector.iter().flat_map(|word| word.to_le_bytes()).collect();
        assert_eq!(bytes[..13], a.as_u8_array_ref()[..13]);
        assert_eq!(bytes[13..], [0, 0, 0]);

        // no length prefix for the fixed-size output; the claim of the dynamic one counts u32 words
        let mut padded = a.as_u8_array_ref()[..16].to_vec();
        padded[13..].fill(0);
        let expected = [
            words(b.as_u8_array_ref()),
            words(a.as_u8_array_ref()),
            vec![4],
            words(&padded),
        ]
        .concat();
        assert_eq!(*source.get_read_items().borrow(), expected);
    }

    #[test]
    fn memory_queries_as_the_csr_source_of_the_guest() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::RiscVRun);
        oracle.add_external_processor(FixedResponseProcessor);
        oracle.add_external_processor(MemoryProcessor);
        let (a, b) = (bytes32(1), bytes32(100));
        // guest memory: `a` at 0x100, `b` at 0x200, and the address array of the composite at 0x300
        let mut ram = [0u32; 256];
        ram[0x40..0x48].copy_from_slice(&words(a.as_u8_array_ref()));
        ram[0x80..0x88].copy_from_slice(&words(b.as_u8_array_ref()));
        ram[0xc0] = 0x100;
        ram[0xc1] = 0x200;

        for _ in 0..2 {
            // a memory-based query: the ID and the input word, then exactly the response words
            oracle.write_with_memory_access(&ram, SWAP_QUERY_ID);
            oracle.write_with_memory_access(&ram, 0x300);
            let response: Vec<u32> = (0..16).map(|_| oracle.read()).collect();
            assert_eq!(
                response,
                [words(b.as_u8_array_ref()), words(a.as_u8_array_ref())].concat()
            );

            // an iterator-based query in between keeps its framing
            for word in [TEST_QUERY_ID, 2, 7, 0] {
                oracle.write_with_memory_access(&ram, word);
            }
            let response: Vec<u32> = (0..5).map(|_| oracle.read()).collect();
            assert_eq!(
                response,
                [4, 0x5566_7788, 0x1122_3344, 0xddee_ff00, 0x99aa_bbcc]
            );
        }
    }

    fn reversed_words(value: &Bytes32) -> Vec<u32> {
        let mut words = words(value.as_u8_array_ref());
        words.reverse();
        words
    }

    #[test]
    fn a_native_run_is_served_its_responses_and_records_those_of_the_guest_run() {
        let (a, b) = (bytes32(1), bytes32(100));

        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunOnly);
        oracle.add_external_processor(REPRESENTATION);
        assert_eq!(RepresentationQuery::get(&mut oracle, &a).unwrap(), a);

        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        oracle.add_external_processor(REPRESENTATION);
        oracle.add_external_processor(MemoryProcessor);
        let mut source = ReadWitnessSource::new(oracle);
        assert_eq!(RepresentationQuery::get(&mut source, &a).unwrap(), a);
        // a response that is the same on every target
        assert_eq!(SwapQuery::get(&mut source, (&a, &b)).unwrap(), (b, a));
        let expected = [
            reversed_words(&a),
            words(b.as_u8_array_ref()),
            words(a.as_u8_array_ref()),
        ]
        .concat();
        assert_eq!(*source.get_read_items().borrow(), expected);
    }

    #[test]
    fn a_guest_with_the_layout_of_this_process_reads_the_native_responses() {
        let (a, b) = (bytes32(1), bytes32(2));
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        oracle.add_external_processor(REPRESENTATION);
        oracle.add_external_processor(MemoryProcessor);
        let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
        // a response whose representation differs between the targets: the words this querier
        // reads are recorded, not the ones of the RV32 guest
        assert_eq!(RepresentationQuery::get(&mut source, &a).unwrap(), a);
        assert_eq!(SwapQuery::get(&mut source, (&a, &b)).unwrap(), (b, a));
        // two response words to an advice word
        let mut expected: Vec<u64> = [a, b, a]
            .as_slice()
            .iter()
            .flat_map(|value| value.as_u8_array_ref().chunks(8))
            .map(|chunk| u64::from_le_bytes(chunk.try_into().unwrap()))
            .collect();
        assert_eq!(*source.get_packed_read_items().borrow(), expected);
        assert!(source.get_read_items().borrow().is_empty());

        // by the primitives: a word alone takes an advice word, as does a `read_u64`, and the
        // last of an odd number of words
        let a_words = words(a.as_u8_array_ref());
        let pair = |i: usize| u64::from(a_words[i]) | u64::from(a_words[i + 1]) << 32;
        source
            .send_query(REPRESENTATION_QUERY_ID, &a as *const Bytes32 as usize)
            .unwrap();
        assert_eq!(source.read_word().unwrap(), a_words[0]);
        assert_eq!(source.read_u64().unwrap(), pair(1));
        let mut dst = [0u32; 5];
        // SAFETY: `dst` is five words
        unsafe { source.write_words(dst.as_mut_ptr(), 5) }.unwrap();
        assert_eq!(dst, a_words[3..]);
        source.finish_query().unwrap();
        expected.extend([
            a_words[0].into(),
            pair(1),
            pair(3),
            pair(5),
            a_words[7].into(),
        ]);
        assert_eq!(*source.get_packed_read_items().borrow(), expected);
    }

    #[test]
    fn a_guest_with_the_layout_of_this_process_reads_a_usize_from_an_advice_word() {
        let mut oracle = ZkEENonDeterminismSource::default();
        oracle.add_external_processor(FixedResponseProcessor);
        let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
        let response: Vec<usize> = source.raw_query(TEST_QUERY_ID, &7u64).unwrap().collect();
        assert_eq!(response.len(), 2);
        assert_eq!(
            *source.get_packed_read_items().borrow(),
            vec![2, 0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00]
        );
    }

    #[test]
    fn rv64_modexp_records_each_limb_count_in_one_word() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        oracle.add_external_processor(REPRESENTATION);
        let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
        let mut words = [0u8; 32];
        words[..4].copy_from_slice(&2u32.to_le_bytes());
        words[4..8].copy_from_slice(&4u32.to_le_bytes());
        let response = Bytes32::from_array(words);
        source
            .send_query(REPRESENTATION_QUERY_ID, &response as *const _ as usize)
            .unwrap();
        assert_eq!(source.read_modexp_lengths().unwrap(), (2, 4));
        for _ in 0..3 {
            assert_eq!(source.read_u64().unwrap(), 0);
        }
        source.finish_query().unwrap();
        assert_eq!(&*source.get_packed_read_items().borrow(), &[1, 2, 0, 0, 0]);
    }

    #[test]
    fn the_guest_is_served_the_responses_of_the_guest_run() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::RiscVRun);
        oracle.add_external_processor(REPRESENTATION);
        let a = bytes32(1);
        // guest memory: `a` at 0x100
        let mut ram = [0u32; 128];
        ram[0x40..0x48].copy_from_slice(&words(a.as_u8_array_ref()));
        oracle.write_with_memory_access(&ram, REPRESENTATION_QUERY_ID);
        oracle.write_with_memory_access(&ram, 0x100);
        let response: Vec<u32> = (0..8).map(|_| oracle.read()).collect();
        assert_eq!(response, reversed_words(&a));
    }

    #[test]
    fn recording_needs_the_mode_that_saves_the_responses_of_the_guest_run() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunOnly);
        oracle.add_external_processor(MemoryProcessor);
        let mut source = ReadWitnessSource::new(oracle);
        let a = bytes32(1);
        assert!(SwapQuery::get(&mut source, (&a, &a)).is_err());
        assert!(source.get_read_items().borrow().is_empty());
    }

    #[test]
    fn a_processor_that_does_not_respond_for_the_mode_is_rejected() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        oracle.add_external_processor(RepresentationProcessor {
            follows_mode: false,
        });
        oracle.add_external_processor(MemoryProcessor);
        let mut source = ReadWitnessSource::new(oracle);
        let a = bytes32(1);
        assert!(RepresentationQuery::get(&mut source, &a).is_err());
        // the failed query is over
        assert_eq!(SwapQuery::get(&mut source, (&a, &a)).unwrap(), (a, a));
        assert_eq!(
            *source.get_read_items().borrow(),
            [words(a.as_u8_array_ref()), words(a.as_u8_array_ref())].concat()
        );
    }

    #[test]
    fn a_querier_in_this_process_is_not_served_in_a_risc_v_run() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::RiscVRun);
        oracle.add_external_processor(REPRESENTATION);
        assert!(RepresentationQuery::get(&mut oracle, &bytes32(1)).is_err());
    }

    #[test]
    #[should_panic(expected = "not the RISC-V guest")]
    fn the_guest_is_not_served_in_a_native_run() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        oracle.add_external_processor(REPRESENTATION);
        let ram = [0u32; 128];
        oracle.write_with_memory_access(&ram, REPRESENTATION_QUERY_ID);
        oracle.write_with_memory_access(&ram, 0x100);
    }

    #[test]
    fn a_disconnected_oracle_records_the_zeroes_read() {
        let mut oracle = ZkEENonDeterminismSource::new(RunMode::NativeRunSavingForRiscV);
        oracle.add_external_processor(REPRESENTATION);
        let mut source = ReadWitnessSource::new(oracle);
        <zk_ee::oracle::basic_queries::DisconnectOracleQuery as OracleQuery>::get(&mut source, ())
            .unwrap();
        assert_eq!(
            RepresentationQuery::get(&mut source, &bytes32(1)).unwrap(),
            Bytes32::ZERO
        );
        assert_eq!(*source.get_read_items().borrow(), vec![0; 8]);
    }

    #[test]
    #[should_panic(expected = "more than one processor")]
    fn a_query_id_is_served_with_one_protocol() {
        struct IteratorSwap;

        impl OracleQueryProcessor for IteratorSwap {
            fn supported_query_ids(&self) -> Vec<u32> {
                vec![SWAP_QUERY_ID]
            }

            fn process_buffered_query(
                &mut self,
                _query_id: u32,
                _query: Vec<usize>,
                _memory: &dyn RamPeek,
            ) -> Box<dyn ExactSizeIterator<Item = usize> + 'static + Send + Sync> {
                unreachable!()
            }
        }

        let mut oracle = ZkEENonDeterminismSource::default();
        oracle.add_external_processor(MemoryProcessor);
        oracle.add_external_processor(IteratorSwap);
    }
}
