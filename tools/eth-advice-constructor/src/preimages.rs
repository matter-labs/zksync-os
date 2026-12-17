use crypto::{sha3::Keccak256, MiniDigest};

type Digest = [u8; 32];

pub(super) fn hash<'a>(inputs: impl Iterator<Item = &'a [u8]>) -> Vec<Digest> {
    hash_with_simd(inputs, true)
}

fn hash_with_simd<'a>(inputs: impl Iterator<Item = &'a [u8]>, allow_simd: bool) -> Vec<Digest> {
    #[cfg(target_arch = "x86_64")]
    if allow_simd && std::is_x86_feature_detected!("avx512f") {
        let inputs = inputs.collect::<Vec<_>>();
        // SAFETY: runtime detection checks AVX-512F and OS support for its registers.
        return unsafe { avx512::hash(&inputs) };
    }
    let _ = allow_simd;
    #[cfg(test)]
    tests::USED_AVX512.set(Some(false));
    let mut hasher = Keccak256::new();
    inputs
        .map(|input| {
            hasher.update(input);
            *hasher.finalize_reset()
        })
        .collect()
}

#[cfg(target_arch = "x86_64")]
mod avx512 {
    use super::Digest;
    use std::{arch::x86_64::*, array, cmp::Reverse, simd::u64x8};

    const WIDTH: usize = 8;
    const RATE: usize = 136;
    const ROUND_CONSTANTS: [i64; 24] = [
        0x0000000000000001,
        0x0000000000008082,
        0x800000000000808a_u64 as i64,
        0x8000000080008000_u64 as i64,
        0x000000000000808b,
        0x0000000080000001,
        0x8000000080008081_u64 as i64,
        0x8000000000008009_u64 as i64,
        0x000000000000008a,
        0x0000000000000088,
        0x0000000080008009,
        0x000000008000000a,
        0x000000008000808b,
        0x800000000000008b_u64 as i64,
        0x8000000000008089_u64 as i64,
        0x8000000000008003_u64 as i64,
        0x8000000000008002_u64 as i64,
        0x8000000000000080_u64 as i64,
        0x000000000000800a,
        0x800000008000000a_u64 as i64,
        0x8000000080008081_u64 as i64,
        0x8000000000008080_u64 as i64,
        0x0000000080000001,
        0x8000000080008008_u64 as i64,
    ];

    #[target_feature(enable = "avx512f")]
    fn permute(state: &mut [[__m512i; 5]; 5]) {
        for constant in ROUND_CONSTANTS {
            let parity = array::from_fn::<_, 5, _>(|x| {
                let top = _mm512_ternarylogic_epi64::<0x96>(state[0][x], state[1][x], state[2][x]);
                _mm512_ternarylogic_epi64::<0x96>(top, state[3][x], state[4][x])
            });
            let delta = array::from_fn::<_, 5, _>(|x| {
                _mm512_xor_si512(
                    parity[(x + 4) % 5],
                    _mm512_rol_epi64::<1>(parity[(x + 1) % 5]),
                )
            });
            // Apply theta's column deltas, then rotate and move to the pi destinations.
            let rows = [
                [
                    _mm512_xor_si512(state[0][0], delta[0]),
                    _mm512_rol_epi64::<44>(_mm512_xor_si512(state[1][1], delta[1])),
                    _mm512_rol_epi64::<43>(_mm512_xor_si512(state[2][2], delta[2])),
                    _mm512_rol_epi64::<21>(_mm512_xor_si512(state[3][3], delta[3])),
                    _mm512_rol_epi64::<14>(_mm512_xor_si512(state[4][4], delta[4])),
                ],
                [
                    _mm512_rol_epi64::<28>(_mm512_xor_si512(state[0][3], delta[3])),
                    _mm512_rol_epi64::<20>(_mm512_xor_si512(state[1][4], delta[4])),
                    _mm512_rol_epi64::<3>(_mm512_xor_si512(state[2][0], delta[0])),
                    _mm512_rol_epi64::<45>(_mm512_xor_si512(state[3][1], delta[1])),
                    _mm512_rol_epi64::<61>(_mm512_xor_si512(state[4][2], delta[2])),
                ],
                [
                    _mm512_rol_epi64::<1>(_mm512_xor_si512(state[0][1], delta[1])),
                    _mm512_rol_epi64::<6>(_mm512_xor_si512(state[1][2], delta[2])),
                    _mm512_rol_epi64::<25>(_mm512_xor_si512(state[2][3], delta[3])),
                    _mm512_rol_epi64::<8>(_mm512_xor_si512(state[3][4], delta[4])),
                    _mm512_rol_epi64::<18>(_mm512_xor_si512(state[4][0], delta[0])),
                ],
                [
                    _mm512_rol_epi64::<27>(_mm512_xor_si512(state[0][4], delta[4])),
                    _mm512_rol_epi64::<36>(_mm512_xor_si512(state[1][0], delta[0])),
                    _mm512_rol_epi64::<10>(_mm512_xor_si512(state[2][1], delta[1])),
                    _mm512_rol_epi64::<15>(_mm512_xor_si512(state[3][2], delta[2])),
                    _mm512_rol_epi64::<56>(_mm512_xor_si512(state[4][3], delta[3])),
                ],
                [
                    _mm512_rol_epi64::<62>(_mm512_xor_si512(state[0][2], delta[2])),
                    _mm512_rol_epi64::<55>(_mm512_xor_si512(state[1][3], delta[3])),
                    _mm512_rol_epi64::<39>(_mm512_xor_si512(state[2][4], delta[4])),
                    _mm512_rol_epi64::<41>(_mm512_xor_si512(state[3][0], delta[0])),
                    _mm512_rol_epi64::<2>(_mm512_xor_si512(state[4][1], delta[1])),
                ],
            ];
            for (dst, row) in state.iter_mut().zip(rows) {
                for x in 0..5 {
                    dst[x] = _mm512_ternarylogic_epi64::<0xd2>(
                        row[x],
                        row[(x + 1) % 5],
                        row[(x + 2) % 5],
                    );
                }
            }
            state[0][0] = _mm512_xor_si512(state[0][0], _mm512_set1_epi64(constant));
        }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) fn hash(inputs: &[&[u8]]) -> Vec<Digest> {
        #[cfg(test)]
        super::tests::USED_AVX512.set(Some(true));
        let mut order = (0..inputs.len()).collect::<Vec<_>>();
        // Group by padded block count to minimize permutations spent on completed hashes.
        order.sort_unstable_by_key(|&i| Reverse(inputs[i].len() / RATE));
        let mut result = vec![[0; 32]; inputs.len()];
        for group in order.chunks(WIDTH) {
            let inputs =
                array::from_fn::<_, WIDTH, _>(|i| group.get(i).map_or(&[][..], |&j| inputs[j]));
            let full = inputs.map(|input| input.len() / RATE);
            let pad = array::from_fn::<_, WIDTH, _>(|i| {
                let tail = &inputs[i][full[i] * RATE..];
                let mut block = [0; RATE];
                block[..tail.len()].copy_from_slice(tail);
                block[tail.len()] = 1;
                block[RATE - 1] |= 0x80;
                block
            });
            let mut state = [[_mm512_setzero_si512(); 5]; 5];
            for round in 0..=full[0] {
                let blocks = array::from_fn::<_, WIDTH, _>(|i| {
                    if round < full[i] {
                        &inputs[i][round * RATE..][..RATE]
                    } else {
                        &pad[i][..]
                    }
                });
                for (j, word) in state.as_flattened_mut()[..RATE / 8].iter_mut().enumerate() {
                    let lanes = array::from_fn(|i| {
                        u64::from_le_bytes(blocks[i][j * 8..][..8].try_into().unwrap())
                    });
                    *word = _mm512_xor_si512(*word, u64x8::from_array(lanes).into());
                }
                permute(&mut state);
                for (i, &index) in group.iter().enumerate() {
                    if full[i] == round {
                        for (dst, &word) in result[index]
                            .as_chunks_mut::<8>()
                            .0
                            .iter_mut()
                            .zip(&state[0])
                        {
                            *dst = u64x8::from(word).to_array()[i].to_le_bytes();
                        }
                    }
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    std::thread_local! {
        pub(super) static USED_AVX512: Cell<Option<bool>> = const { Cell::new(None) };
    }

    #[test]
    fn runtime_dispatch() {
        #[cfg(target_arch = "x86_64")]
        let expected = std::is_x86_feature_detected!("avx512f");
        #[cfg(not(target_arch = "x86_64"))]
        let expected = false;
        assert_eq!(hash(std::iter::once(&b"preimage"[..])).len(), 1);
        assert_eq!(USED_AVX512.get(), Some(expected));
    }

    fn check(inputs: &[&[u8]], allow_simd: bool) {
        let results = hash_with_simd(inputs.iter().copied(), allow_simd);
        assert_eq!(results.len(), inputs.len());
        for (result, input) in results.into_iter().zip(inputs) {
            let mut reference = Keccak256::new();
            reference.update(input);
            assert_eq!(
                result,
                *reference.finalize_reset(),
                "length {}",
                input.len()
            );
        }
    }

    fn equality(allow_simd: bool) {
        let mut lengths = vec![0, 1, 135, 136, 137, 271, 272, 273];
        lengths.extend((0..57).map(|i| (3571 * i) % 24601));
        let data = lengths
            .into_iter()
            .enumerate()
            .map(|(i, len)| {
                (0..len)
                    .map(|j| ((j * 179) ^ (j >> 8) ^ (i * 13)) as u8)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut inputs = data.iter().map(Vec::as_slice).collect::<Vec<_>>();
        inputs.extend_from_within(1..5);
        for count in 0..=8 {
            check(&inputs[..count], allow_simd);
        }
        check(&inputs, allow_simd);
    }

    #[test]
    fn scalar() {
        equality(false);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx512() {
        if std::is_x86_feature_detected!("avx512f") {
            equality(true);
        }
    }
}
