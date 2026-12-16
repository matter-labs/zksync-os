use basic_system::system_functions::point_evaluation::parse_g1_compressed;
use crypto::ark_ec::{pairing::Pairing, AffineRepr, CurveGroup};
use crypto::ark_ff::{Field, One, PrimeField, Zero};
use crypto::bls12_381::{
    consts::{G2_BY_TAU_POINT, PREPARED_G2_GENERATOR},
    curves::{Bls12_381, G2PreparedNoAlloc},
    Fr, G1Affine,
};
use zk_ee::oracle::usize_serialization::UsizeSerializable;

use super::blob_opening;

// (p - x)^(-1) mod ((p^6 + 1) / r), where x is the signed BLS12-381 parameter.
const RESIDUE_EXPONENT: [u64; 32] = [
    0x1ba96721a10e4d5f,
    0x732cfababee60e50,
    0xbdd382e8d10c85f3,
    0x3ad2c08fd8d487b5,
    0x32cd1a9f539e5654,
    0xa1d10b54c7fa4151,
    0xf2b2661599a7b021,
    0x7cfeb6f018759e1c,
    0x814e2ceb52ea497e,
    0x2598d536041be736,
    0x7736a9a3fa8ffb37,
    0xdc21b689f37b2396,
    0x1999647efe3a0249,
    0x71d5c7facac636b8,
    0x713bd57860d74f33,
    0x25b42a62d02a82d3,
    0x9ba4847878b95145,
    0xce86f219fc321dd0,
    0xacfb0221fcc08d23,
    0xeb32e161e0854134,
    0x905cc4e59e52c088,
    0x09988d27ec2763fb,
    0xc49ff71d4e9ffbe0,
    0x80efe4cdbe5624a6,
    0xcb879e3f1dbb053e,
    0x7c22530dda513f95,
    0x9d095c31c7b3a952,
    0xfdac0485dea4bfc5,
    0xcc46be756a2e3c7f,
    0x1d27d7f099639182,
    0x202469229a585939,
    0x0000263d361bf6a5,
];

/// Builds the two RV64 oracle responses for one blob, including their u32 word counts.
/// With packed payloads, each u64 holds two consecutive u32s, low word first.
pub fn blob_kzg_rv64_advice(data: &[u8], packed: bool) -> Vec<u64> {
    const { assert!(usize::BITS == 64) };
    let (opening, challenge, value) = blob_opening(data);
    let z = Fr::from_be_bytes_mod_order(&challenge);
    let y = Fr::from_be_bytes_mod_order(&value);
    let commitment = parse_g1_compressed(&opening.commitment).expect("c-kzg commitment");
    let proof = parse_g1_compressed(&opening.proof).expect("c-kzg proof");
    let a = G1Affine::generator() * y - commitment - proof * z;
    let tau: G2PreparedNoAlloc = G2_BY_TAU_POINT.into();
    let f = Bls12_381::multi_miller_loop([a.into_affine(), proof], [PREPARED_G2_GENERATOR, tau]);
    assert!(Bls12_381::final_exponentiation(f).is_some_and(|result| result.0.is_one()));

    // The native Miller loop conjugates the product for negative x.
    // Conjugation inverts the Miller product modulo Fq6*. Raising c
    // to p - x cancels the raw product in that quotient.
    let c = f.0.pow(RESIDUE_EXPONENT);
    let mut check = c.frobenius_map(1);
    check *= c.pow([0xd201000000010000u64]);
    check *= f.0.frobenius_map(6);
    assert!(check.c1.is_zero() && !check.c0.is_zero());

    let mut tape = Vec::with_capacity(if packed { 86 } else { 170 });
    let mut response = |length, payload: &mut dyn Iterator<Item = u64>| {
        tape.push(length);
        for word in payload {
            if packed {
                tape.push(word);
            } else {
                tape.extend([word & u64::from(u32::MAX), word >> 32]);
            }
        }
    };
    response(24, &mut opening.iter().map(|word| word as u64));
    let coefficients = [c.c0, c.c1]
        .into_iter()
        .flat_map(|v| [v.c0, v.c1, v.c2])
        .flat_map(|v| [v.c0, v.c1])
        .flat_map(|v| v.into_bigint().0);
    response(144, &mut coefficients.into_iter());
    tape
}
