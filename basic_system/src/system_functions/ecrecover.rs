use super::*;
use crate::cost_constants::{ECRECOVER_COST_ERGS, ECRECOVER_NATIVE_COST};
use field_ops::Secp256k1HooksWithOracle;
use zk_ee::common_traits::TryExtend;
use zk_ee::oracle::IOOracle;
use zk_ee::out_of_return_memory;
use zk_ee::system::base_system_functions::Secp256k1ECRecoverErrors;
use zk_ee::system::errors::{subsystem::SubsystemError, system::SystemError};
use zk_ee::system::{Computational, SystemFunctionExt};

///
/// ecrecover system function implementation.
///
pub struct EcRecoverImpl<const USE_ADVICE: bool>;

impl<R: Resources, const USE_ADVICE: bool> SystemFunctionExt<R, Secp256k1ECRecoverErrors>
    for EcRecoverImpl<USE_ADVICE>
{
    /// If the input size is less than expected - it will be padded with zeroes.
    /// If the input size is greater - redundant bytes will be ignored.
    /// If the input is invalid(v != 27|28 or failed to recover signer) returns `Ok(0)`.
    ///
    /// Returns `OutOfGas` if not enough resources provided.
    fn execute<O: IOOracle, L, D: TryExtend<u8> + ?Sized, A: core::alloc::Allocator + Clone>(
        input: &[u8],
        output: &mut D,
        resources: &mut R,
        oracle: &mut O,
        _logger: &mut L,
        _allocator: A,
    ) -> Result<(), SubsystemError<Secp256k1ECRecoverErrors>> {
        Ok(cycle_marker::wrap_with_resources!(
            "ecrecover",
            resources,
            {
                ecrecover_as_system_function_inner::<_, _, _, _, USE_ADVICE>(
                    input,
                    output,
                    resources,
                    Some(oracle),
                )
            }
        )?)
    }
}

// if the oracle is provided, it will be used for field operations
fn ecrecover_as_system_function_inner<
    O: IOOracle,
    S: ?Sized + MinimalByteAddressableSlice,
    D: ?Sized + TryExtend<u8>,
    R: Resources,
    const USE_ADVICE: bool,
>(
    src: &S,
    dst: &mut D,
    resources: &mut R,
    oracle: Option<&mut O>,
) -> Result<(), SystemError> {
    resources.charge(&R::from_ergs_and_native(
        ECRECOVER_COST_ERGS,
        R::Native::from_computational(ECRECOVER_NATIVE_COST),
    ))?;
    // digest, v, r, s in ABI
    let mut buffer = [0u8; 128];
    for (dst, src) in buffer.iter_mut().zip(src.iter()) {
        *dst = *src;
    }

    // follow https://github.com/ethereum/go-ethereum/blob/aadcb886753079d419f966a3bc990f708f8d1c3b/core/vm/contracts.go#L188

    let mut it = buffer.as_chunks::<32>().0.iter();
    let recovered_pubkey_bytes = unsafe {
        let digest = it.next().unwrap_unchecked();
        let v = it.next().unwrap_unchecked();
        let r = it.next().unwrap_unchecked();
        let s = it.next().unwrap_unchecked();

        if v[..31].iter().all(|el| *el == 0) == false {
            return Ok(());
        }

        let rec_id = v[31].wrapping_sub(27);
        if (rec_id == 0 || rec_id == 1) == false {
            return Ok(());
        }

        let oracle = if USE_ADVICE { oracle } else { None };

        let Ok(pk_bytes) = ecrecover_inner(digest, r, s, rec_id, oracle) else {
            return Ok(());
        };

        pk_bytes
    };
    let bytes_ref = recovered_pubkey_bytes.as_ref();

    use crypto::sha3::Keccak256;
    use crypto::MiniDigest;
    let address_hash = Keccak256::digest(&bytes_ref[1..]);

    dst.try_extend(core::iter::repeat_n(0, 12).chain(address_hash.into_iter().skip(12)))
        .map_err(|_| out_of_return_memory!())?;

    Ok(())
}

pub fn ecrecover_inner<O: IOOracle>(
    digest: &[u8; 32],
    r: &[u8; 32],
    s: &[u8; 32],
    rec_id: u8,
    oracle: Option<&mut O>,
) -> Result<crypto::k256::EncodedPoint, ()> {
    use crypto::k256::{
        ecdsa::{hazmat::bits2field, RecoveryId, Signature},
        elliptic_curve::ops::Reduce,
        Scalar,
    };

    let signature = Signature::from_scalars(*r, *s).map_err(|_| ())?;
    let recovery_id = RecoveryId::try_from(rec_id).map_err(|_| ())?;

    let message = <Scalar as Reduce<crypto::k256::U256>>::reduce_bytes(
        &bits2field::<crypto::k256::Secp256k1>(digest).map_err(|_| ())?,
    );

    #[cfg(all(feature = "rv64-recovery-witness", target_arch = "riscv64"))]
    let mut oracle = oracle;
    #[cfg(all(feature = "rv64-recovery-witness", target_arch = "riscv64"))]
    if let Some(oracle) = oracle.as_deref_mut() {
        if !recovery_id.is_x_reduced() {
            let request = recovery_request(digest, r, s, rec_id);
            let words = oracle
                .raw_query(
                    zk_ee::oracle::query_ids::RECOVERY_WITNESS_QUERY_ID,
                    &request,
                )
                .expect("recovery witness framing");
            // Empty requests ordinary recovery. A malformed witness must
            // abort proving, never turn a valid signature into a failure.
            if words.len() != 0 {
                let key = crypto::secp256k1::witness::verify(
                    &message,
                    &signature,
                    recovery_id,
                    words.map(|w| w as u64),
                )
                .expect("invalid recovery witness");
                return Ok(key);
            }
        }
    }

    let res = match oracle {
        Some(oracle) => {
            let recover = |oracle: &mut O| {
                crypto::secp256k1::recover_with_hooks(
                    &message,
                    &signature,
                    &recovery_id,
                    &mut Secp256k1HooksWithOracle::new(oracle),
                )
            };
            #[cfg(all(
                feature = "rv64-recovery-witness",
                not(target_arch = "riscv64"),
                target_pointer_width = "64"
            ))]
            let result = if recovery_id.is_x_reduced() {
                recover(oracle)
            } else {
                oracle.record_recovery(recovery_request(digest, r, s, rec_id), recover)
            };
            #[cfg(not(all(
                feature = "rv64-recovery-witness",
                not(target_arch = "riscv64"),
                target_pointer_width = "64"
            )))]
            let result = recover(oracle);
            result
        }
        None => crypto::secp256k1::recover(&message, &signature, &recovery_id),
    };

    let Ok(pk) = res else {
        return Err(());
    };

    // represent as bytes, and we do not need compression
    let encoded = pk.to_encoded_point(false);

    Ok(encoded)
}

/// Encode the original digest and both scalars in the RV64 query's word order.
#[cfg(all(feature = "rv64-recovery-witness", target_pointer_width = "64"))]
pub fn recovery_request(digest: &[u8; 32], r: &[u8; 32], s: &[u8; 32], id: u8) -> [u64; 13] {
    let mut request = [0; 13];
    for (dst, src) in request[..12].chunks_exact_mut(4).zip([digest, r, s]) {
        for (word, bytes) in dst.iter_mut().zip(src.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*bytes);
        }
    }
    request[12] = u64::from(id);
    request
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::system_implementation::flat_storage_model::TestingTree;
    use hex;
    use zk_ee::reference_implementations::BaseResources;
    use zk_ee::reference_implementations::DecreasingNative;
    use zk_ee::system::Resource;

    #[test]
    fn test_geth_ecrecover() {
        let input: [u8; 128] =
            hex::decode("38d18acb67d25c8bb9942764b62f18e17054f66a817bd4295423adf9ed98873e000000000000000000000000000000000000000000000000000000000000001b38d18acb67d25c8bb9942764b62f18e17054f66a817bd4295423adf9ed98873e789d1dd423d25f0772d2748d60f7e4b81bb14d086eba8e8e8efb6dcff8a4ae02")
                .expect("should decode hex")
                .try_into()
                .unwrap();

        let expected_pubkey: [u8; 32] =
            hex::decode("000000000000000000000000ceaccac640adf55b2028469bd36ba501f28b699d")
                .expect("should decode pubkey")
                .try_into()
                .unwrap();

        let mut pubkey = vec![];

        let mut resources = <BaseResources<DecreasingNative> as Resource>::FORMAL_INFINITE;

        ecrecover_as_system_function_inner::<TestingTree<false>, _, _, _, false>(
            input.as_slice(),
            &mut pubkey,
            &mut resources,
            None,
        )
        .expect("ecrecover");
        assert_eq!(pubkey.len(), 32, "Size should be 32");
        assert_eq!(
            pubkey, expected_pubkey,
            "pubkey should be equal to reference"
        )
    }

    #[test]
    fn test_empty_input() {
        let input = [0u8; 128];
        let mut pubkey = vec![];

        let mut resources = <BaseResources<DecreasingNative> as Resource>::FORMAL_INFINITE;

        ecrecover_as_system_function_inner::<TestingTree<false>, _, _, _, false>(
            input.as_slice(),
            &mut pubkey,
            &mut resources,
            None,
        )
        .expect("ecrecover");
        assert_eq!(pubkey.len(), 0, "Size should be 0");
    }

    #[test]
    fn test_point_of_infinity_in_result() {
        let input: [u8; 128] =
            hex::decode("6b8d2c81b11b2d699528dde488dbdf2f94293d0d33c32e347f255fa4a6c1f0a9000000000000000000000000000000000000000000000000000000000000001b79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f817986b8d2c81b11b2d699528dde488dbdf2f94293d0d33c32e347f255fa4a6c1f0a9")
                .expect("should decode hex")
                .try_into()
                .unwrap();

        let mut pubkey = vec![];

        let mut resources = <BaseResources<DecreasingNative> as Resource>::FORMAL_INFINITE;

        ecrecover_as_system_function_inner::<TestingTree<false>, _, _, _, false>(
            input.as_slice(),
            &mut pubkey,
            &mut resources,
            None,
        )
        .expect("ecrecover");
        assert_eq!(pubkey.len(), 0, "Size should be 0 in case of error");
    }

    #[test]
    fn test_affine_point_decompression_regression() {
        let input: [u8; 128] =
            hex::decode("00c547e4f7b0f325ad1e56f57e26c745b09a3e503d86e00e5255ff7f715d3d1c000000000000000000000000000000000000000000000000000000000000001c00b1693892219d736caba55bdb67216e485557ea6b6af75f37096c9aa6a5a75f00b940b1d03b21e36b0e47e79769f095fe2ab855bd91e3a38756b7d75a9c4549")
                .expect("should decode hex")
                .try_into()
                .unwrap();

        let mut pubkey = vec![];

        let mut resources = <BaseResources<DecreasingNative> as Resource>::FORMAL_INFINITE;

        ecrecover_as_system_function_inner::<TestingTree<false>, _, _, _, false>(
            input.as_slice(),
            &mut pubkey,
            &mut resources,
            None,
        )
        .expect("ecrecover");
        assert_eq!(pubkey.len(), 0, "Size should be 0 in case of error");
    }

    #[test]
    fn test_regressions() {
        let input: [u8; 128] = [
            34, 189, 7, 49, 212, 191, 250, 136, 64, 38, 37, 181, 186, 57, 224, 78, 233, 173, 214,
            83, 76, 49, 218, 108, 17, 157, 130, 90, 57, 130, 43, 41, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 28, 102, 102, 116, 99,
            212, 10, 196, 65, 102, 33, 136, 237, 62, 102, 50, 156, 33, 172, 161, 101, 19, 51, 146,
            204, 26, 20, 184, 68, 133, 96, 10, 135, 80, 135, 255, 193, 105, 5, 204, 108, 234, 239,
            23, 70, 48, 206, 157, 208, 196, 11, 63, 78, 148, 255, 0, 238, 54, 88, 166, 166, 127,
            236, 38, 19,
        ];
        let mut pubkey = vec![];
        let mut resources = <BaseResources<DecreasingNative> as Resource>::FORMAL_INFINITE;

        let expected_pubkey: [u8; 32] = [
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 99, 249, 114, 95, 16, 115, 88, 201, 17, 91, 201,
            216, 108, 114, 221, 88, 35, 233, 177, 230,
        ];
        ecrecover_as_system_function_inner::<TestingTree<false>, _, _, _, false>(
            input.as_slice(),
            &mut pubkey,
            &mut resources,
            None,
        )
        .expect("ecrecover");
        assert_eq!(pubkey.len(), 32, "Size should be 32");
        assert_eq!(
            pubkey, expected_pubkey,
            "pubkey should be equal to reference"
        )
    }
}
