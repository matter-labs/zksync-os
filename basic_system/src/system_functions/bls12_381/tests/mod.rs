use super::*;
use std::alloc::Global;
use zk_ee::{
    reference_implementations::{BaseResources, DecreasingNative},
    system::{errors::subsystem::SubsystemError, Resource, SystemFunctionExt},
};

type TestResources = BaseResources<DecreasingNative>;

fn assert_invalid_input_size_and_preserves_resources<F>(input: Vec<u8>)
where
    F: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
{
    let mut output = Vec::new();
    let mut resources = TestResources::FORMAL_INFINITE;
    let initial_resources = resources.clone();

    let err = F::execute(
        &input,
        &mut output,
        &mut resources,
        &mut Unqueried,
        &mut zk_ee::system::logger::NullLogger,
        Global,
    )
    .expect_err("malformed input must be rejected");

    assert_eq!(resources, initial_resources);
    assert!(output.is_empty());
    assert!(matches!(
        err,
        SubsystemError::LeafUsage(err)
            if err.0 == Bls12PrecompileInterfaceError::InvalidInputSize
    ));
}

#[test]
fn malformed_g1_addition_input_is_free() {
    assert_invalid_input_size_and_preserves_resources::<Bls12381G1AdditionPrecompile<true>>(vec![
        0u8;
        G1_SERIALIZATION_LEN * 2 - 1
    ]);
}

#[test]
fn malformed_g2_addition_input_is_free() {
    assert_invalid_input_size_and_preserves_resources::<Bls12381G2AdditionPrecompile<true>>(vec![
        0u8;
        G2_SERIALIZATION_LEN * 2 + 1
    ]);
}

#[test]
fn malformed_g1_mapping_input_is_free() {
    assert_invalid_input_size_and_preserves_resources::<Bls12381G1MappingPrecompile<true>>(vec![
        0u8;
        FIELD_ELEMENT_SERIALIZATION_LEN - 1
    ]);
}

#[test]
fn malformed_g2_mapping_input_is_free() {
    assert_invalid_input_size_and_preserves_resources::<Bls12381G2MappingPrecompile<true>>(vec![
        0u8;
        FIELD_EXT_ELEMENT_SERIALIZATION_LEN + 1
    ]);
}

#[test]
fn malformed_g1_msm_input_is_free() {
    assert_invalid_input_size_and_preserves_resources::<Bls12381G1MSMPrecompile<true>>(vec![
        0u8;
        G1_MSM_PAIR_LEN
            + 1
    ]);
}

#[test]
fn malformed_g2_msm_input_is_free() {
    assert_invalid_input_size_and_preserves_resources::<Bls12381G2MSMPrecompile<true>>(vec![
        0u8;
        G2_MSM_PAIR_LEN
            + 1
    ]);
}

#[test]
fn malformed_pairing_input_is_free() {
    assert_invalid_input_size_and_preserves_resources::<Bls12381PairingCheckPrecompile<true>>(
        vec![0u8; BLS12_381_PAIR_LEN + 1],
    );
}

/// A call with `pairs` all-zero pairs (points at infinity, zero scalars) of `pair_len` bytes
fn execute_zero_pairs<F>(
    pair_len: usize,
    pairs: usize,
) -> (
    Result<(), SubsystemError<Bls12PrecompileErrors>>,
    TestResources,
)
where
    F: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
{
    let mut output = Vec::new();
    let mut resources = TestResources::FORMAL_INFINITE;
    let result = F::execute(
        &vec![0u8; pair_len * pairs],
        &mut output,
        &mut resources,
        &mut Unqueried,
        &mut zk_ee::system::logger::NullLogger,
        Global,
    );
    (result, resources)
}

/// One pair over the endpoint's bound is charged, then rejected as an input size error before
/// any parsing or oracle query; the bound itself is accepted.
fn assert_pair_bound<Advised, Plain>(pair_len: usize, bound: usize)
where
    Advised: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
    Plain: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
{
    let (result, resources) = execute_zero_pairs::<Advised>(pair_len, bound + 1);
    assert!(matches!(
        result,
        Err(SubsystemError::LeafUsage(err))
            if err.0 == Bls12PrecompileInterfaceError::InvalidInputSize
    ));
    assert_ne!(resources, TestResources::FORMAL_INFINITE);

    let (result, _) = execute_zero_pairs::<Plain>(pair_len, bound);
    assert!(result.is_ok());
}

#[test]
fn g1_msm_over_the_pair_bound_fails() {
    assert_pair_bound::<Bls12381G1MSMPrecompile<true>, Bls12381G1MSMPrecompile<false>>(
        G1_MSM_PAIR_LEN,
        crypto::precompiles::MAX_BLS12_381_G1_MSM_PAIRS,
    );
}

#[test]
fn g2_msm_over_the_pair_bound_fails() {
    assert_pair_bound::<Bls12381G2MSMPrecompile<true>, Bls12381G2MSMPrecompile<false>>(
        G2_MSM_PAIR_LEN,
        crypto::precompiles::MAX_BLS12_381_G2_MSM_PAIRS,
    );
}

#[test]
fn pairing_over_the_pair_bound_fails() {
    assert_pair_bound::<Bls12381PairingCheckPrecompile<true>, Bls12381PairingCheckPrecompile<false>>(
        BLS12_381_PAIR_LEN,
        crypto::precompiles::MAX_BLS12_381_PAIRS,
    );
}

/// An oracle used to verify that early errors and the non-advised path make no queries.
pub(super) struct Unqueried;

impl zk_ee::oracle::memory_io::MemoryOracle for Unqueried {
    type Error = zk_ee::system::errors::internal::InternalError;

    unsafe fn send_query(
        &mut self,
        query_id: u32,
        _: usize,
    ) -> Result<(), zk_ee::system::errors::internal::InternalError> {
        panic!("unexpected query {query_id}")
    }
}

impl zk_ee::oracle::IOOracle for Unqueried {
    type RawIterator<'a> = core::iter::Empty<usize>;
    fn raw_query<
        'a,
        I: zk_ee::oracle::usize_serialization::UsizeSerializable
            + zk_ee::oracle::usize_serialization::UsizeDeserializable,
    >(
        &'a mut self,
        query_id: u32,
        _: &I,
    ) -> Result<Self::RawIterator<'a>, zk_ee::system::errors::internal::InternalError> {
        panic!("unexpected query {query_id}")
    }
}

pub(super) fn honest_oracle() -> oracle_provider::ZkEENonDeterminismSource {
    let mut oracle = oracle_provider::ZkEENonDeterminismSource::default();
    oracle.add_external_processor(callable_oracles::field_hints::NativeFieldOpsQuery);
    oracle
}

pub(super) fn compare<
    F: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
    H: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
>(
    input: &[u8],
) -> Vec<u8> {
    let mut output = Vec::new();
    let mut hinted_output = Vec::new();
    let mut resources = TestResources::FORMAL_INFINITE;
    let mut hinted_resources = resources.clone();
    let result = F::execute(
        input,
        &mut output,
        &mut resources,
        &mut Unqueried,
        &mut zk_ee::system::logger::NullLogger,
        Global,
    );
    let hinted = H::execute(
        input,
        &mut hinted_output,
        &mut hinted_resources,
        &mut honest_oracle(),
        &mut zk_ee::system::logger::NullLogger,
        Global,
    );
    assert_eq!(format!("{result:?}"), format!("{hinted:?}"));
    assert_eq!(output, hinted_output);
    assert_eq!(resources, hinted_resources);
    result.expect("valid input");
    output
}
