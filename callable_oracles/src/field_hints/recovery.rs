use crypto::k256::{
    ecdsa::{RecoveryId, Signature},
    elliptic_curve::ops::Reduce,
    Scalar, U256,
};

/// Answer RECOVERY_WITNESS_QUERY_ID. The 13 request words contain the
/// original digest, r and s bytes in memory order followed by the ID.
/// The response length counts u32s even when packed. A zero length asks
/// for the original recovery algorithm and its usual field queries.
pub fn recovery_rv64_advice(request: &[u64; 13], packed: bool) -> Result<Vec<u64>, &'static str> {
    let bytes = |index: usize| {
        let mut out = [0; 32];
        for (dst, word) in out
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .zip(&request[index * 4..])
        {
            *dst = word.to_le_bytes();
        }
        out
    };
    let message = <Scalar as Reduce<U256>>::reduce_bytes(&bytes(0).into());
    let signature =
        Signature::from_scalars(bytes(1), bytes(2)).map_err(|_| "invalid recovery signature")?;
    if request[12] > 1 {
        return Err("invalid recovery id");
    }
    let id = RecoveryId::new(request[12] == 1, false);
    let Some(payload) = crypto::secp256k1::witness::construct(&message, &signature, id) else {
        return Ok(vec![0]);
    };
    let mut words = vec![2 * payload.len() as u64];
    if packed {
        words.extend(payload);
    } else {
        words.extend(
            payload
                .into_iter()
                .flat_map(|w| [w & u64::from(u32::MAX), w >> 32]),
        );
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_frames_round_trip() {
        let mut request = [0; 13];
        request[7] = 1 << 56;
        request[11] = 1 << 56;
        let packed = recovery_rv64_advice(&request, true).unwrap();
        let unpacked = recovery_rv64_advice(&request, false).unwrap();
        assert!(packed.len() > 24);
        assert_eq!(packed[0], unpacked[0]);
        assert_eq!(packed[0] as usize, unpacked.len() - 1);
        assert!(packed[1..]
            .iter()
            .copied()
            .eq(unpacked[1..].chunks_exact(2).map(|p| p[0] | p[1] << 32)));
        request[12] = 2;
        assert_eq!(
            recovery_rv64_advice(&request, true),
            Err("invalid recovery id")
        );
        request[7] = 0;
        assert_eq!(
            recovery_rv64_advice(&request, true),
            Err("invalid recovery signature")
        );
    }
}
