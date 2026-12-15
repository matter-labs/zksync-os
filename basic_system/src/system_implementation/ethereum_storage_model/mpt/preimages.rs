use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use zk_ee::utils::Bytes32;

use super::*;

// We can consider to extend this trait to hasher support, but so far MPT is only defined
// for hashes with 32 bytes output

// we want some implementation that can give un preimages for keys that we need
pub trait PreimagesOracle {
    fn preimage_and_digest<'a, I: Interner<'a> + 'a>(
        &mut self,
        key: &Bytes32,
        interner: &mut I,
        hasher: &mut impl MiniDigest<HashOutput: core::ops::Deref<Target = [u8; 32]>>,
        #[cfg(all(target_arch = "riscv64", feature = "keccak-call"))] _prefix: Option<
            &mut DensePrefix,
        >,
    ) -> Result<(&'a [u8], Bytes32), ()> {
        let raw = self.provide_preimage(key.as_u8_array_ref(), interner)?;
        hasher.update(raw);
        Ok((raw, Bytes32::from_array_ref(&hasher.finalize_reset())))
    }

    fn provide_preimage<'a, I: Interner<'a> + 'a>(
        &mut self,
        key: &[u8; 32],
        interner: &'_ mut I,
    ) -> Result<&'a [u8], ()>;
}

// we will make a simple one as example and for test purposes

impl PreimagesOracle for () {
    fn provide_preimage<'a, I: Interner<'a> + 'a>(
        &mut self,
        _key: &[u8; 32],
        _interner: &'_ mut I,
    ) -> Result<&'a [u8], ()> {
        Err(())
    }
}

impl<A: Allocator + Clone> PreimagesOracle for BTreeMap<Bytes32, Vec<u8, A>, A> {
    fn provide_preimage<'a, I: Interner<'a> + 'a>(
        &mut self,
        key: &[u8; 32],
        interner: &'_ mut I,
    ) -> Result<&'a [u8], ()> {
        // we do not benefit from word-level writes here
        let key = Bytes32::from_array(*key);
        if let Some(known) = self.get(&key) {
            let mut buffer = interner.get_buffer(known.len())?;
            buffer.write_slice(known);

            Ok(buffer.flush())
        } else {
            // panic!("Failed to get preimage for key {:?}", &key);
            Err(())
        }
    }
}

#[cfg(all(target_arch = "riscv64", feature = "keccak-call"))]
pub struct DensePrefix {
    states: [[u64; 25]; 3],
    pub(super) valid: bool,
}

#[cfg(all(target_arch = "riscv64", feature = "keccak-call"))]
impl DensePrefix {
    pub(super) const EMPTY: Self = Self {
        states: [[0; 25]; 3],
        valid: false,
    };

    #[inline(always)]
    pub(crate) fn read(
        &mut self,
        buffer: &mut [core::mem::MaybeUninit<usize>],
        mut read: impl FnMut() -> Result<u64, ()>,
        mut permute: impl FnMut(&mut [u64; 25]),
    ) -> Result<[u8; 32], ()> {
        let buffer: &mut [_; 67] = buffer.try_into().map_err(|_| ())?;
        let [first, second, third] = &mut self.states;
        for i in 0..17 {
            let word = read()?;
            buffer[i].write(word as usize);
            first[i] = word;
        }
        first[17..].fill(0);
        permute(first);
        for i in 0..17 {
            let word = read()?;
            buffer[17 + i].write(word as usize);
            second[i] = first[i] ^ word;
        }
        second[17..].copy_from_slice(&first[17..]);
        permute(second);
        for i in 0..17 {
            let word = read()?;
            buffer[34 + i].write(word as usize);
            third[i] = second[i] ^ word;
        }
        third[17..].copy_from_slice(&second[17..]);
        permute(third);
        let mut last = [0; 25];
        for i in 0..15 {
            let word = read()?;
            buffer[51 + i].write(word as usize);
            last[i] = third[i] ^ word;
        }
        let word = read()?;
        buffer[66].write(word as usize);
        last[15] = third[15] ^ (word & 0xffff_ffff) ^ (1 << 32);
        last[16] = third[16] ^ (1 << 63);
        last[17..].copy_from_slice(&third[17..]);
        permute(&mut last);
        self.valid = true;
        Ok(Self::digest(&last))
    }

    #[inline(always)]
    fn digest(state: &[u64; 25]) -> [u8; 32] {
        let [a, b, c, d, ..] = *state;
        *[a, b, c, d]
            .map(u64::to_le_bytes)
            .as_flattened()
            .first_chunk()
            .unwrap()
    }

    pub(super) fn resume(
        &mut self,
        changed: u16,
        encoding: &[u8],
        mut permute: impl FnMut(&mut [u64; 25]),
    ) -> Option<[u8; 32]> {
        // With the header and every 0xa0 tag unchanged, slot i can first
        // differ at byte 4 + 33*i. Only complete 136-byte rates are reusable.
        if !self.valid || changed & 0xf != 0 || encoding.len() != 532 {
            return None;
        }
        // SAFETY: u64 accepts every bit pattern. Only aligned full words are read.
        let (head, words, tail) = unsafe { encoding.align_to::<u64>() };
        if !head.is_empty() {
            return None;
        }
        let words: &[u64; 66] = words.try_into().ok()?;
        let end = u32::from_le_bytes(tail.try_into().ok()?);
        self.valid = false;
        let rates = if changed & 0x1ff != 0 {
            1
        } else if changed & 0x1fff != 0 {
            2
        } else {
            3
        };
        let state = &mut self.states[rates - 1];
        for block in rates..3 {
            for i in 0..17 {
                state[i] ^= words[17 * block + i];
            }
            permute(state);
        }
        for i in 0..15 {
            state[i] ^= words[51 + i];
        }
        state[15] ^= u64::from(end) | (1 << 32);
        state[16] ^= 1 << 63;
        permute(state);
        Some(Self::digest(state))
    }
}
