use super::*;
use std::alloc::Global;
use zk_ee::{
    reference_implementations::{BaseResources, DecreasingNative},
    system::{errors::subsystem::SubsystemError, Resource, Resources, SystemFunctionExt},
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

/// A call with `pairs` pairs of `pair_len` bytes, every byte `byte` (zero: points at infinity
/// and zero scalars; `0xff`: no valid encoding)
fn execute_pairs<F>(
    byte: u8,
    pair_len: usize,
    pairs: usize,
) -> (
    Result<(), SubsystemError<Bls12PrecompileErrors>>,
    TestResources,
    Vec<u8>,
)
where
    F: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
{
    let mut output = Vec::new();
    let mut resources = TestResources::FORMAL_INFINITE;
    let result = F::execute(
        &vec![byte; pair_len * pairs],
        &mut output,
        &mut resources,
        &mut Unqueried,
        &mut zk_ee::system::logger::NullLogger,
        Global,
    );
    (result, resources, output)
}

/// One pair over the endpoint's bound is charged `(gas, native)`, then rejected as an input size
/// error before any oracle query, and before parsing: the pairs are no valid encoding, which
/// parsing would reject as a point or field error. The bound itself is accepted.
fn assert_pair_bound<Advised, Plain>(pair_len: usize, bound: usize, (gas, native): (u64, u64))
where
    Advised: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
    Plain: SystemFunctionExt<TestResources, Bls12PrecompileErrors>,
{
    let (result, resources, output) = execute_pairs::<Advised>(0xff, pair_len, bound + 1);
    assert!(matches!(
        result,
        Err(SubsystemError::LeafUsage(err))
            if err.0 == Bls12PrecompileInterfaceError::InvalidInputSize
    ));
    let mut charged = TestResources::FORMAL_INFINITE;
    charged.charge_legacy_gas_and_native(gas, native).unwrap();
    assert_eq!(resources, charged);
    assert!(output.is_empty());

    let (result, _, output) = execute_pairs::<Plain>(0, pair_len, bound);
    assert!(result.is_ok());
    assert!(!output.is_empty());
}

/// The charge of an MSM of `pairs` pairs, as the precompile computes it
fn msm_cost(
    pair_len: usize,
    pairs: usize,
    gas: u64,
    native: u64,
    table: &[u16; 128],
) -> (u64, u64) {
    let len = pair_len * pairs;
    (
        msm::compute_cost(len, pair_len, gas, table),
        msm::compute_cost(len, pair_len, native, table),
    )
}

#[test]
fn g1_msm_over_the_pair_bound_fails() {
    let bound = crypto::precompiles::MAX_BLS12_381_G1_MSM_PAIRS;
    let cost = msm_cost(
        G1_MSM_PAIR_LEN,
        bound + 1,
        msm::BLS12_381_G1_MSM_PER_POINT_GAS,
        crate::cost_constants::BLS12_381_G1MSM_PER_POINT_NATIVE_COST,
        &msm::DISCOUNT_TABLE_G1_MSM,
    );
    assert_pair_bound::<Bls12381G1MSMPrecompile<true>, Bls12381G1MSMPrecompile<false>>(
        G1_MSM_PAIR_LEN,
        bound,
        cost,
    );
}

#[test]
fn g2_msm_over_the_pair_bound_fails() {
    let bound = crypto::precompiles::MAX_BLS12_381_G2_MSM_PAIRS;
    let cost = msm_cost(
        G2_MSM_PAIR_LEN,
        bound + 1,
        msm::BLS12_381_G2_MSM_PER_POINT_GAS,
        crate::cost_constants::BLS12_381_G2MSM_PER_POINT_NATIVE_COST,
        &msm::DISCOUNT_TABLE_G2_MSM,
    );
    assert_pair_bound::<Bls12381G2MSMPrecompile<true>, Bls12381G2MSMPrecompile<false>>(
        G2_MSM_PAIR_LEN,
        bound,
        cost,
    );
}

#[test]
fn pairing_over_the_pair_bound_fails() {
    let bound = crypto::precompiles::MAX_BLS12_381_PAIRS;
    let pairs = (bound + 1) as u64;
    let cost = (
        pairing::BLS12_381_PAIRING_FIXED_GAS + pairing::BLS12_381_PAIRING_PER_PAIR_GAS * pairs,
        crate::cost_constants::BLS12_381_PAIRING_NATIVE_COST
            + crate::cost_constants::BLS12_381_PAIRING_PER_PAIR_NATIVE_COST * pairs,
    );
    assert_pair_bound::<Bls12381PairingCheckPrecompile<true>, Bls12381PairingCheckPrecompile<false>>(
        BLS12_381_PAIR_LEN,
        bound,
        cost,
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
