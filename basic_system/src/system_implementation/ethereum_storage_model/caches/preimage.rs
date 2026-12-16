use alloc::{alloc::Global, collections::BTreeMap};
use core::{alloc::Allocator, marker::PhantomData, mem::MaybeUninit};
use storage_models::common_structs::{snapshottable_io::SnapshottableIo, PreimageCacheModel};
use zk_ee::common_structs::history_map::NopSnapshotId;
use zk_ee::oracle::memory_io::{DynamicOracleQuery, OracleQuery};
use zk_ee::oracle::query_ids::PREIMAGE_SUBSPACE_MASK;
use zk_ee::oracle::IOOracle;
use zk_ee::{
    common_structs::PreimageType,
    execution_environment_type::ExecutionEnvironmentType,
    internal_error,
    system::{
        errors::{internal::InternalError, system::SystemError},
        Resources,
    },
    utils::{Bytes32, UsizeAlignedByteBox, USIZE_SIZE},
};

use super::super::cost_constants::PREIMAGE_CACHE_GET_NATIVE_COST;
use crate::system_functions::keccak256::keccak256_native_cost;
use crate::system_implementation::ethereum_storage_model::ETHEREUM_STORAGE_SUBSPACE_MASK;

pub struct PreimageLengthQuery;

#[allow(clippy::identity_op)]
pub const ETHEREUM_BYTECODE_LENGTH_FROM_PREIMAGE_QUERY_ID: u32 =
    PREIMAGE_SUBSPACE_MASK | ETHEREUM_STORAGE_SUBSPACE_MASK | 0x00;
pub const ETHEREUM_BYTECODE_PREIMAGE_QUERY_ID: u32 =
    PREIMAGE_SUBSPACE_MASK | ETHEREUM_STORAGE_SUBSPACE_MASK | 0x01;

impl OracleQuery for PreimageLengthQuery {
    const QUERY_ID: u32 = ETHEREUM_BYTECODE_LENGTH_FROM_PREIMAGE_QUERY_ID;
    type Input = Bytes32;
    type Output = u32;
}

/// The bytecode with the given hash.
pub struct BytecodePreimageQuery;

impl DynamicOracleQuery for BytecodePreimageQuery {
    const QUERY_ID: u32 = ETHEREUM_BYTECODE_PREIMAGE_QUERY_ID;
    type Input = Bytes32;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PreimageRequestForUnknownLength {
    pub hash: Bytes32,
    pub preimage_type: PreimageType,
}

/// Bytecode with the place for its jumpdest artifacts, in the layout that EVM interpreter takes
/// for the code with cached artifacts: `code || STOP padding || optional products || jump bitmap`.
///
/// The artifacts only depend on the code, and the same code is usually executed many times over
/// a block (every call frame needs the artifacts), so they are computed at most once, on the
/// first request that needs them, and live as long as the code does. A request that does not
/// execute the code (`EXTCODESIZE`, `EXTCODECOPY`, delegation checks) does not compute them:
/// `artifacts_ready` marks whether the artifacts part holds them or is still zeroed.
pub struct BytecodeWithArtifacts<A: Allocator> {
    buffer: UsizeAlignedByteBox<A>,
    code_len: usize,
    artifacts_len: usize,
    /// Whether the artifacts were computed into the buffer (the preprocessing marker)
    artifacts_ready: bool,
}

impl<A: Allocator + Clone> BytecodeWithArtifacts<A> {
    /// Allocates `code || padding || zeroed artifacts space` for the code of `code_len` bytes.
    /// `write_code` fills the code words (the first `code_words` of the buffer) and returns how
    /// many of them it wrote; the rest of the buffer is zeroed here.
    fn allocate_in(
        code_len: usize,
        write_code: impl FnOnce(&mut [MaybeUninit<usize>]) -> usize,
        allocator: A,
    ) -> Self {
        // The code is followed by at least `CODE_PADDING_BYTES` zero bytes, which lets the
        // interpreter fetch past its end without a bounds check (`CODE_IS_PADDED`).
        // NOTE: we leave some slack for 64/32 bit arch mismatches
        let code_words = (code_len + evm_interpreter::CODE_PADDING_BYTES)
            .next_multiple_of(USIZE_SIZE)
            / USIZE_SIZE;
        let code_words = code_words.next_multiple_of(2);
        let artifacts_len = evm_interpreter::artifacts_byte_len(code_len);
        debug_assert_eq!(artifacts_len % USIZE_SIZE, 0);
        let artifacts_words = artifacts_len / USIZE_SIZE;
        let buffer = UsizeAlignedByteBox::from_init_fn_in(
            code_words + artifacts_words,
            |dst| {
                let (code_dst, artifacts_dst) = dst.split_at_mut(code_words);
                let written = write_code(code_dst);
                // whatever comes after the code in its last words is the padding
                for word in code_dst.iter_mut().skip(written) {
                    word.write(0);
                }
                for word in artifacts_dst.iter_mut() {
                    word.write(0);
                }

                code_words + artifacts_words
            },
            allocator,
        );

        Self {
            buffer,
            code_len,
            artifacts_len,
            artifacts_ready: false,
        }
    }

    /// Code known in pieces (a deployment), without the artifacts
    fn new_in(code: &[&[u8]], allocator: A) -> Self {
        let code_len: usize = code.iter().map(|el| el.len()).sum();
        Self::allocate_in(
            code_len,
            |code_dst| {
                // the pieces may end inside a word: zero the words first, so the padding
                // after the code is in place
                for word in code_dst.iter_mut() {
                    word.write(0);
                }
                let mut dst = code_dst.as_mut_ptr().cast::<u8>();
                for piece in code {
                    // SAFETY: the pieces sum up to `code_len` bytes, and the buffer has at
                    // least that many
                    unsafe {
                        core::ptr::copy_nonoverlapping(piece.as_ptr(), dst, piece.len());
                        dst = dst.add(piece.len());
                    }
                }
                code_dst.len()
            },
            allocator,
        )
    }

    pub fn code(&self) -> &[u8] {
        &self.buffer.as_slice()[..self.code_len]
    }

    /// Whether the artifacts were computed (the preprocessing marker)
    pub fn artifacts_ready(&self) -> bool {
        self.artifacts_ready
    }

    /// Computes the artifacts into their (zeroed) part of the buffer, once
    fn ensure_artifacts(&mut self) {
        if self.artifacts_ready {
            return;
        }
        // The buffer is the code with its padding followed by `artifacts_len` bytes of zeroed
        // artifacts space. The artifacts part is written only here, before any reference to it
        // is handed out (`as_executable` exposes the code only until the artifacts are ready).
        let code_words = (self.buffer.len() - self.artifacts_len) / USIZE_SIZE;
        let (code, artifacts) = self.buffer.as_mut_words().split_at_mut(code_words);
        // SAFETY: the code is the first `code_len` bytes of its words
        let code =
            unsafe { core::slice::from_raw_parts(code.as_ptr().cast::<u8>(), self.code_len) };
        evm_interpreter::analyze_into(code, artifacts);
        self.artifacts_ready = true;
    }

    /// NOTE: it is the buffer on the heap that lives as long as the cache does, not `self`:
    /// the map is free to move its values around when other ones are inserted.
    ///
    /// Safety: IO implementer that will use it is expected to live beoynd any frame (as it's part
    /// of the OS), the entries are never removed from the cache, and their buffers are never
    /// reallocated, so we can extend the lifetime. The artifacts part of the buffer is exposed
    /// only once it is written (`ensure_artifacts`), so it is never written under a reference.
    fn as_executable(&self) -> ExecutableBytecode {
        let (bytecode, artifacts_len) = if self.artifacts_ready {
            (self.buffer.as_slice(), self.artifacts_len)
        } else {
            (self.code(), 0)
        };
        let bytecode: &'static [u8] = unsafe { core::mem::transmute(bytecode) };

        ExecutableBytecode {
            bytecode,
            code_len: self.code_len as u32,
            artifacts_len: artifacts_len as u32,
        }
    }
}

/// Bytecode in the form the execution environment takes it
#[derive(Clone, Copy)]
pub struct ExecutableBytecode {
    /// `code || padding || artifacts` when the artifacts were requested, just the code otherwise
    pub bytecode: &'static [u8],
    pub code_len: u32,
    /// 0 when the artifacts were not requested
    pub artifacts_len: u32,
}

impl ExecutableBytecode {
    pub fn code(&self) -> &'static [u8] {
        &self.bytecode[..self.code_len as usize]
    }
}

#[cfg(any(test, all(target_arch = "riscv64", feature = "proving")))]
const PREPARED_SLOTS: usize = 1024;

#[cfg(any(test, all(target_arch = "riscv64", feature = "proving")))]
const PRODUCT_REUSE_THRESHOLD: u8 = 4;
#[cfg(any(test, all(target_arch = "riscv64", feature = "proving")))]
const MIN_PRODUCT_CODE_SIZE: usize = 4096;

pub struct BytecodeKeccakPreimagesStorage<R: Resources, A: Allocator + Clone = Global> {
    #[cfg(any(
        all(test, target_pointer_width = "64"),
        all(target_arch = "riscv64", feature = "proving")
    ))]
    // Bound the total size of replacement buffers, including code copies.
    product_budget: usize,
    #[cfg(any(
        all(test, target_pointer_width = "64"),
        all(target_arch = "riscv64", feature = "proving")
    ))]
    // Upgrades are separate allocations. The first view may still be executing.
    products: alloc::vec::Vec<BytecodeWithArtifacts<A>, A>,
    // A prepared view borrows its buffer from the map or the append-only
    // products list. The countdown tracks execution requests, not observations.
    #[cfg(any(test, all(target_arch = "riscv64", feature = "proving")))]
    prepared: alloc::vec::Vec<Option<(Bytes32, ExecutableBytecode, u8)>, A>,
    #[cfg(not(any(test, all(target_arch = "riscv64", feature = "proving"))))]
    pub storage: BTreeMap<Bytes32, BytecodeWithArtifacts<A>, A>,
    #[cfg(any(test, all(target_arch = "riscv64", feature = "proving")))]
    pub(in super::super) storage: BTreeMap<Bytes32, BytecodeWithArtifacts<A>, A>,
    pub(crate) allocator: A,
    /// Every preimage is hashed to be verified. The hasher (its state is big and aligned for
    /// the delegation) is kept here and reset after every use instead of being created, and then
    /// moved into `finalize`, every time.
    hasher: crypto::sha3::Keccak256,
    _marker: PhantomData<R>,
}

impl<R: Resources, A: Allocator + Clone> BytecodeKeccakPreimagesStorage<R, A> {
    pub fn new_from_parts(allocator: A) -> Self {
        use crypto::MiniDigest;

        Self {
            #[cfg(any(test, all(target_arch = "riscv64", feature = "proving")))]
            prepared: {
                let mut slots =
                    alloc::vec::Vec::with_capacity_in(PREPARED_SLOTS, allocator.clone());
                slots.resize(PREPARED_SLOTS, None);
                slots
            },
            #[cfg(any(
                all(test, target_pointer_width = "64"),
                all(target_arch = "riscv64", feature = "proving")
            ))]
            product_budget: 2 * 1024 * 1024,
            #[cfg(any(
                all(test, target_pointer_width = "64"),
                all(target_arch = "riscv64", feature = "proving")
            ))]
            products: alloc::vec::Vec::new_in(allocator.clone()),
            storage: BTreeMap::new_in(allocator.clone()),
            allocator,
            hasher: crypto::sha3::Keccak256::new(),
            _marker: PhantomData,
        }
    }

    fn keccak256(&mut self, input: &[u8]) -> Bytes32 {
        use crypto::MiniDigest;

        self.hasher.update(input);
        Bytes32::from_array(*self.hasher.finalize_reset())
    }

    /// Same as `get_preimage`, but gives the code in the form for execution. With
    /// `needs_artifacts` the jumpdest artifacts come with it (computed on the first such
    /// request for the code); a request that only observes the code (its length, its bytes)
    /// passes `false` and skips the preprocessing.
    pub fn get_executable_bytecode<const PROOF_ENV: bool>(
        &mut self,
        ee_type: ExecutionEnvironmentType,
        hash: &Bytes32,
        resources: &mut R,
        oracle: &mut impl IOOracle,
        needs_artifacts: bool,
    ) -> Result<ExecutableBytecode, SystemError> {
        self.expose_preimage::<PROOF_ENV>(ee_type, hash, resources, oracle, needs_artifacts)
    }

    #[must_use]
    fn expose_preimage<const PROOF_ENV: bool>(
        &mut self,
        _ee_type: ExecutionEnvironmentType,
        hash: &Bytes32,
        resources: &mut R,
        oracle: &mut impl IOOracle,
        needs_artifacts: bool,
    ) -> Result<ExecutableBytecode, SystemError> {
        use zk_ee::system::Computational;
        resources.charge(&R::from_native(R::Native::from_computational(
            PREIMAGE_CACHE_GET_NATIVE_COST,
        )))?;
        #[cfg(any(test, all(target_arch = "riscv64", feature = "proving")))]
        {
            let slot = hash.as_usize_array_ref()[0] % PREPARED_SLOTS;
            if let Some((key, code, remaining)) = &mut self.prepared[slot] {
                if key == hash {
                    #[cfg(target_pointer_width = "64")]
                    if needs_artifacts && *remaining != 0 {
                        *remaining -= 1;
                        if *remaining == 0 {
                            Self::cache_products(
                                code,
                                &mut self.product_budget,
                                &mut self.products,
                                self.allocator.clone(),
                            );
                        }
                    }
                    return Ok(*code);
                }
            }
            let code = self.load_code::<PROOF_ENV>(hash, resources, oracle, needs_artifacts)?;
            // A later execution can extend the visible slice of an observed-only
            // preimage. Only remember views after artifact construction.
            if needs_artifacts {
                self.prepared[slot] = Some((
                    *hash,
                    code,
                    if (MIN_PRODUCT_CODE_SIZE..=evm_interpreter::MAX_CODE_SIZE)
                        .contains(&(code.code_len as usize))
                    {
                        PRODUCT_REUSE_THRESHOLD - 1
                    } else {
                        0
                    },
                ));
            }
            Ok(code)
        }
        #[cfg(not(any(test, all(target_arch = "riscv64", feature = "proving"))))]
        self.load_code::<PROOF_ENV>(hash, resources, oracle, needs_artifacts)
    }

    #[cfg(any(
        all(test, target_pointer_width = "64"),
        all(target_arch = "riscv64", feature = "proving")
    ))]
    #[inline(never)]
    fn cache_products(
        code: &mut ExecutableBytecode,
        budget: &mut usize,
        products: &mut alloc::vec::Vec<BytecodeWithArtifacts<A>, A>,
        allocator: A,
    ) {
        use evm_interpreter::products;
        let size = code.bytecode.len() + products::words(code.code_len as usize) * USIZE_SIZE;
        if size > *budget || !products::worth_decoding(code.code()) {
            return;
        }
        let count = products::words(code.code_len as usize);
        // SAFETY: all bit patterns are valid words. Cached preimages are word aligned.
        let ([], old, []) = (unsafe { code.bytecode.align_to::<usize>() }) else {
            return;
        };
        let offset = old.len() - code.artifacts_len as usize / USIZE_SIZE;
        let mut buffer = UsizeAlignedByteBox::from_init_fn_in(
            size / USIZE_SIZE,
            |dst| {
                dst[..offset].write_copy_of_slice(&old[..offset]);
                dst[offset + count..].write_copy_of_slice(&old[offset..]);
                dst[offset..offset + count].fill(MaybeUninit::new(0));
                dst.len()
            },
            allocator,
        );
        *budget -= size;
        if !products::decode(
            code.code(),
            &mut buffer.as_mut_words()[offset..offset + count],
        ) {
            return;
        }
        // The guest allocator cannot grow a Vec. Every entry consumes at
        // least twice the minimum code size from the budget.
        if products.capacity() == 0 {
            products.reserve_exact(256);
        }
        if products.len() < products.capacity() {
            let upgraded = BytecodeWithArtifacts {
                buffer,
                code_len: code.code_len as usize,
                artifacts_len: code.artifacts_len as usize,
                artifacts_ready: true,
            };
            *code = upgraded.as_executable();
            products.push(upgraded);
        }
    }

    #[cfg_attr(
        any(test, all(target_arch = "riscv64", feature = "proving")),
        inline(never)
    )]
    fn load_code<const PROOF_ENV: bool>(
        &mut self,
        hash: &Bytes32,
        resources: &mut R,
        oracle: &mut impl IOOracle,
        needs_artifacts: bool,
    ) -> Result<ExecutableBytecode, SystemError> {
        if let Some(cached) = self.storage.get_mut(hash) {
            if needs_artifacts {
                cached.ensure_artifacts();
            }
            Ok(cached.as_executable())
        } else {
            // We do not charge for gas in this concrete implementation and
            // expect higher-level model todo so.
            // We charge for native.
            let expected_length_in_bytes =
                PreimageLengthQuery::get(oracle, hash).expect("must get preimage length") as usize;
            // The code is read right into the buffer that has the place for its artifacts
            // after it
            #[cfg(all(target_arch = "riscv64", feature = "keccak-call"))]
            let mut digest = None;
            let mut buffered = BytecodeWithArtifacts::allocate_in(
                expected_length_in_bytes,
                |code_dst| {
                    #[cfg(all(target_arch = "riscv64", feature = "keccak-call"))]
                    if PROOF_ENV {
                        use super::super::persist_changes::read_and_hash;
                        use crypto::sha3::{Assembly, KeccakF1600};

                        const { assert!(crypto::sha3::COMPLEMENTED_LANES == 0) };
                        oracle
                            .send_continuous(BytecodePreimageQuery::QUERY_ID, hash)
                            .expect("must request bytecode");
                        let words = oracle.read_response_len().expect("must get word count");
                        assert_eq!(words, expected_length_in_bytes.div_ceil(8));
                        // Instruction fetches may read into the zero padding past the code.
                        let bytes = read_and_hash::<true>(
                            &mut code_dst[..words],
                            expected_length_in_bytes,
                            || oracle.read_scalar().map_err(|_| ()),
                            Assembly::permute,
                        )
                        .expect("must get bytecode");
                        oracle.finish_query().expect("must finish bytecode query");
                        digest = Some(Bytes32::from_array(bytes));
                        return words;
                    }
                    BytecodePreimageQuery::get_into(oracle, hash, code_dst)
                        .expect("must get preimage")
                },
                self.allocator.clone(),
            );

            let native_cost = keccak256_native_cost::<R>(expected_length_in_bytes);
            resources.charge(&R::from_native(native_cost))?;

            if PROOF_ENV {
                #[cfg(all(target_arch = "riscv64", feature = "keccak-call"))]
                let recomputed_hash = digest.expect("proof reads hash the bytecode");
                #[cfg(not(all(target_arch = "riscv64", feature = "keccak-call")))]
                let recomputed_hash = self.keccak256(buffered.code());

                if recomputed_hash != *hash {
                    return Err(internal_error!("Account hash mismatch").into());
                }
            } else {
                debug_assert!(self.keccak256(buffered.code()) == *hash);
            }

            if needs_artifacts {
                buffered.ensure_artifacts();
            }

            Ok(self
                .storage
                .entry(*hash)
                .or_insert(buffered)
                .as_executable())
        }
    }

    fn insert_verified_preimage(
        &mut self,
        hash: &Bytes32,
        preimage: &[&[u8]],
    ) -> Result<&'static [u8], SystemError> {
        let allocator = self.allocator.clone();
        let inserted = self
            .storage
            .entry(*hash)
            .or_insert_with(|| BytecodeWithArtifacts::new_in(preimage, allocator));

        Ok(inserted.as_executable().code())
    }
}

impl<R: Resources, A: Allocator + Clone> SnapshottableIo for BytecodeKeccakPreimagesStorage<R, A> {
    type StateSnapshot = NopSnapshotId;

    fn begin_new_tx(&mut self) {}

    fn finish_tx(&mut self) -> Result<(), InternalError> {
        Ok(())
    }

    fn start_frame(&mut self) -> Self::StateSnapshot {
        NopSnapshotId::new()
    }

    fn finish_frame(
        &mut self,
        _rollback_handle: Option<&Self::StateSnapshot>,
    ) -> Result<(), InternalError> {
        Ok(())
    }
}

impl<R: Resources, A: Allocator + Clone> PreimageCacheModel
    for BytecodeKeccakPreimagesStorage<R, A>
{
    type Resources = R;
    type PreimageRequest = PreimageRequestForUnknownLength;

    fn get_preimage<const PROOF_ENV: bool>(
        &mut self,
        ee_type: ExecutionEnvironmentType,
        preimage_type: &Self::PreimageRequest,
        resources: &mut Self::Resources,
        oracle: &mut impl IOOracle,
    ) -> Result<&'static [u8], SystemError> {
        // we will NOT charge for preimages in here, but instead higher-level model should do it

        let PreimageRequestForUnknownLength { hash, .. } = preimage_type;

        // preimage type is not important in our case, we do not version them yet
        let cached = self.expose_preimage::<PROOF_ENV>(ee_type, hash, resources, oracle, false)?;

        Ok(cached.code())
    }

    fn record_preimage<const PROOF_ENV: bool>(
        &mut self,
        _ee_type: ExecutionEnvironmentType,
        preimage_type: &Self::PreimageRequest,
        resources: &mut Self::Resources,
        preimage: &[&[u8]],
    ) -> Result<&'static [u8], SystemError> {
        use crate::system_implementation::flat_storage_model::cost_constants::PREIMAGE_CACHE_SET_NATIVE_COST;
        use zk_ee::system::Computational;
        // we will NOT charge ergs for preimages in here, but instead higher-level model should do it
        resources.charge(&R::from_native(R::Native::from_computational(
            PREIMAGE_CACHE_SET_NATIVE_COST,
        )))?;

        let PreimageRequestForUnknownLength { hash, .. } = preimage_type;

        self.insert_verified_preimage(hash, preimage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zk_ee::oracle::memory_io::host::{
        write_dynamic_bytes, NativeQuerierMemory, ReadQueryInput, ResponseBuffer, WriteQueryOutput,
    };
    use zk_ee::oracle::memory_io::MemoryOracle;
    use zk_ee::oracle::usize_serialization::{UsizeDeserializable, UsizeSerializable};
    use zk_ee::reference_implementations::{BaseResources, DecreasingNative};
    use zk_ee::system::Resource;

    type TestResources = BaseResources<DecreasingNative>;
    type TestPreimages = BytecodeKeccakPreimagesStorage<TestResources, Global>;

    /// Serves one bytecode: its length and its words. Counts the preimage queries.
    struct OneCodeOracle {
        code: Vec<u8>,
        hash: Bytes32,
        preimage_queries: usize,
        response: ResponseBuffer,
    }

    impl OneCodeOracle {
        fn new(code: Vec<u8>) -> Self {
            use crypto::MiniDigest;
            let hash = Bytes32::from_array(*crypto::sha3::Keccak256::digest(&code));
            Self {
                code,
                hash,
                preimage_queries: 0,
                response: ResponseBuffer::default(),
            }
        }
    }

    impl MemoryOracle for OneCodeOracle {
        fn send_query(&mut self, query_id: u32, input_word: usize) -> Result<(), InternalError> {
            // SAFETY: the test sends the queries from this process
            let memory = unsafe { NativeQuerierMemory::new() };
            assert_eq!(Bytes32::read_input(&memory, input_word)?, self.hash);
            let mut response = vec![];
            match query_id {
                ETHEREUM_BYTECODE_LENGTH_FROM_PREIMAGE_QUERY_ID => {
                    (self.code.len() as u32).write_output(&mut response)
                }
                ETHEREUM_BYTECODE_PREIMAGE_QUERY_ID => {
                    self.preimage_queries += 1;
                    write_dynamic_bytes(&self.code, &mut response);
                }
                _ => panic!("unexpected query {query_id:#x}"),
            }
            self.response.set(response)
        }

        zk_ee::memory_oracle_response_methods!(response);
    }

    impl IOOracle for OneCodeOracle {
        type RawIterator<'a> = core::iter::Empty<usize>;

        fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
            &'a mut self,
            query_type: u32,
            _input: &I,
        ) -> Result<Self::RawIterator<'a>, InternalError> {
            panic!("unexpected query {query_type:#x}")
        }
    }

    /// JUMPDEST at 0 and 4 (the one at 2 is a PUSH immediate), 9 bytes so the
    /// last word is a partial one
    const CODE: [u8; 9] = [0x5b, 0x60, 0x5b, 0x00, 0x5b, 0x00, 0x00, 0x00, 0x5b];

    fn expected_artifacts() -> Vec<u8> {
        let mut bitmap = vec![0usize; evm_interpreter::artifacts_byte_len(CODE.len()) / USIZE_SIZE];
        evm_interpreter::analyze_into(&CODE, &mut bitmap);
        bitmap.iter().flat_map(|w| w.to_ne_bytes()).collect()
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn only_repeated_execution_upgrades_code_and_preserves_earlier_views() {
        use evm_interpreter::{opcodes::*, CODE_PADDING_BYTES};
        for (size, budget, chain) in [
            (4096, 32768, true),
            (4096, 0, true),
            (4095, 32768, true),
            (4096, 32768, false),
        ] {
            let mut code = vec![PUSH32];
            code.extend([JUMPDEST; 32]);
            code.extend([DUP3, MUL, if chain { ADD } else { STOP }]);
            code.push(PUSH32);
            code.extend([0x33; 32]);
            code.extend([DUP3, MUL, ADD, JUMPDEST]);
            code.resize(size, STOP);
            let mut bitmap = vec![0; evm_interpreter::artifacts_byte_len(code.len()) / USIZE_SIZE];
            evm_interpreter::analyze_into(&code, &mut bitmap);
            let expected: Vec<_> = bitmap.into_iter().flat_map(usize::to_ne_bytes).collect();
            let mut preimages = TestPreimages::new_from_parts(Global);
            preimages.product_budget = budget;
            let mut oracle = OneCodeOracle::new(code.clone());
            let hash = oracle.hash;
            let mut resources = TestResources::FORMAL_INFINITE;
            let mut get = |execute| {
                preimages
                    .get_executable_bytecode::<true>(
                        ExecutionEnvironmentType::EVM,
                        &hash,
                        &mut resources,
                        &mut oracle,
                        execute,
                    )
                    .unwrap()
            };
            let observed = get(false);
            let first = get(true);
            assert_eq!(observed.bytecode.as_ptr(), first.bytecode.as_ptr());
            for _ in 1..PRODUCT_REUSE_THRESHOLD {
                assert_eq!(get(false).bytecode.as_ptr(), first.bytecode.as_ptr());
            }
            for _ in 1..PRODUCT_REUSE_THRESHOLD - 1 {
                assert_eq!(get(true).bytecode.as_ptr(), first.bytecode.as_ptr());
            }
            let view = get(true);
            assert_eq!(get(true).bytecode.as_ptr(), view.bytecode.as_ptr());
            let upgraded = budget > 0 && size >= MIN_PRODUCT_CODE_SIZE && chain;
            let slot = hash.as_usize_array_ref()[0] % PREPARED_SLOTS;
            preimages.prepared[slot] = None;
            assert_eq!(preimages.products.len(), usize::from(upgraded));
            assert_eq!(preimages.products.capacity() > 0, upgraded);
            assert_eq!(view.bytecode.as_ptr() != first.bytecode.as_ptr(), upgraded);
            assert_eq!(observed.bytecode, code);
            for item in [first, view] {
                assert_eq!(item.code(), code);
                assert_eq!(item.artifacts_len as usize, expected.len());
                let bytes = item.bytecode;
                assert_eq!(&bytes[bytes.len() - expected.len()..], expected);
                assert_eq!(
                    &bytes[code.len()..code.len() + CODE_PADDING_BYTES],
                    &[0; CODE_PADDING_BYTES]
                );
            }
            assert_eq!(oracle.preimage_queries, 1);
        }
    }

    /// A request that only observes the code (`EXTCODESIZE`) loads and verifies it but does not
    /// preprocess it; the first request that runs the code computes the artifacts in place, once.
    #[test]
    fn artifacts_are_computed_on_the_first_request_that_needs_them() {
        let mut preimages = TestPreimages::new_from_parts(Global);
        let mut oracle = OneCodeOracle::new(CODE.to_vec());
        let hash = oracle.hash;
        let mut resources = TestResources::FORMAL_INFINITE;

        let observed = preimages
            .get_executable_bytecode::<true>(
                ExecutionEnvironmentType::EVM,
                &hash,
                &mut resources,
                &mut oracle,
                false,
            )
            .expect("observing the code");
        assert_eq!(observed.bytecode, &CODE[..]);
        assert_eq!(observed.code_len as usize, CODE.len());
        assert_eq!(observed.artifacts_len, 0);
        assert!(!preimages.storage.get(&hash).unwrap().artifacts_ready());
        assert_eq!(oracle.preimage_queries, 1);

        let executable = preimages
            .get_executable_bytecode::<true>(
                ExecutionEnvironmentType::EVM,
                &hash,
                &mut resources,
                &mut oracle,
                true,
            )
            .expect("running the code");
        assert_eq!(oracle.preimage_queries, 1, "the code is loaded once");
        assert!(preimages.storage.get(&hash).unwrap().artifacts_ready());
        assert_eq!(executable.code(), &CODE[..]);
        let artifacts = expected_artifacts();
        assert_eq!(executable.artifacts_len as usize, artifacts.len());
        assert_eq!(
            &executable.bytecode[executable.bytecode.len() - artifacts.len()..],
            &artifacts[..]
        );
        let padding = executable.bytecode.len() - CODE.len() - artifacts.len();
        assert!(executable.bytecode[CODE.len()..CODE.len() + padding]
            .iter()
            .all(|b| *b == 0));

        // observing again keeps giving the artifacts, they are not recomputed
        let observed_again = preimages
            .get_executable_bytecode::<true>(
                ExecutionEnvironmentType::EVM,
                &hash,
                &mut resources,
                &mut oracle,
                false,
            )
            .expect("observing again");
        assert_eq!(observed_again.artifacts_len as usize, artifacts.len());
        assert_eq!(observed_again.bytecode, executable.bytecode);
    }

    /// Deployed code is recorded without the artifacts; a later run of it computes them
    #[test]
    fn recorded_code_gets_its_artifacts_when_run() {
        let mut preimages = TestPreimages::new_from_parts(Global);
        let mut oracle = OneCodeOracle::new(CODE.to_vec());
        let hash = oracle.hash;
        let mut resources = TestResources::FORMAL_INFINITE;

        let (head, tail) = CODE.split_at(5);
        let recorded = preimages
            .insert_verified_preimage(&hash, &[head, tail])
            .expect("recording");
        assert_eq!(recorded, &CODE[..]);
        assert!(!preimages.storage.get(&hash).unwrap().artifacts_ready());

        let executable = preimages
            .get_executable_bytecode::<true>(
                ExecutionEnvironmentType::EVM,
                &hash,
                &mut resources,
                &mut oracle,
                true,
            )
            .expect("running the recorded code");
        assert_eq!(oracle.preimage_queries, 0, "recorded code is not loaded");
        assert_eq!(executable.code(), &CODE[..]);
        let artifacts = expected_artifacts();
        assert_eq!(executable.artifacts_len as usize, artifacts.len());
        assert_eq!(
            &executable.bytecode[executable.bytecode.len() - artifacts.len()..],
            &artifacts[..]
        );
    }
}
