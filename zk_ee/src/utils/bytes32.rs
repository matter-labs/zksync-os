use crate::oracle::usize_serialization::UsizeDeserializable;
use crate::system::errors::internal::InternalError;
use crate::{internal_error, oracle::usize_serialization::UsizeSerializable};
use core::mem::MaybeUninit;
use ruint::aliases::{B160, U256};

#[cfg(target_pointer_width = "32")]
pub const BYTES32_USIZE_SIZE: usize = 8;

#[cfg(target_pointer_width = "64")]
pub const BYTES32_USIZE_SIZE: usize = 4;

#[repr(align(8))]
#[derive(Clone, Copy, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
// the manual `PartialEq` below is word-wise equality, the same relation the derived `Hash` is
// consistent with
#[allow(clippy::derived_hash_with_manual_eq)]
pub struct Bytes32 {
    inner: [usize; BYTES32_USIZE_SIZE],
}

impl PartialEq for Bytes32 {
    /// Word-wise, branch-free compare. The derived version compares the words as a
    /// slice, which lowers to a `memcmp` call: on the proving target that is a call
    /// plus a byte loop for every storage value or hash compare.
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        let mut diff = 0usize;
        let mut i = 0;
        while i < BYTES32_USIZE_SIZE {
            diff |= self.inner[i] ^ other.inner[i];
            i += 1;
        }
        diff == 0
    }
}

const _: () = const {
    assert!(core::mem::size_of::<Bytes32>() == 32);
    assert!(core::mem::align_of::<Bytes32>() >= core::mem::align_of::<usize>());
};

// Comparison: byte-lexicographic on the underlying 32-byte view.
//
// On the RISC-V proving target, `<[u8]>::cmp` lowers to `compiler-builtins`'
// generic byte-by-byte `memcmp` — a hot path through `find_key_index` on
// BTreeMap lookups. We replace it with a word-by-word equality scan over the
// storage `usize`s (`cmp_word_chunked` below); on the first differing word
// we resolve byte-lex order by walking the bytes of just that word. The walk
// is cheaper than `swap_bytes()`, which LLVM lowers to a shift-and-mask
// sequence because Zbb is not enabled for the target. Airbender does execute
// Zbb `rev8`, available as `u256::byte_order::bswap32`, so comparing the two
// `bswap32`-reversed words is likely cheaper still; this code does not do so yet.
//
// The RV64 guest's machine runs `rev8`, which `crypto::byte_order64::bswap64` emits (the target
// does not enable Zbkb, so `swap_bytes()` is a shift-and-mask sequence there too): it compares
// the two differing words as big-endian integers (`cmp_word_reversed`).
//
// On the host (forward mode), libc's `memcmp` is already SIMD-vectorized
// (SSE2/AVX/NEON), so the byte path beats a word loop in pure Rust. The
// `Ord` impl picks the right strategy via `#[cfg]`. The chunked helper is
// always compiled so its correctness is testable on the host as well.

impl Bytes32 {
    /// Word-chunked byte-lex compare. Used as the `Ord` impl on RV32 where
    /// the alternative is `compiler-builtins`' generic byte-by-byte `memcmp`.
    /// Observable ordering is identical to `as_u8_array_ref().cmp(...)` on
    /// either endianness.
    // Compiled on every target so the equivalence tests can validate it on the
    // host, but only wired into `Ord` on RV32 — non-test host builds see no
    // callers, hence the `dead_code` allow.
    #[cfg_attr(
        not(all(proving_target, not(target_pointer_width = "64"))),
        allow(dead_code)
    )]
    #[inline]
    fn cmp_word_chunked(&self, other: &Self) -> core::cmp::Ordering {
        for i in 0..BYTES32_USIZE_SIZE {
            let a = self.inner[i];
            let b = other.inner[i];
            if a != b {
                // `to_ne_bytes()` returns the bytes of the word in their in-memory
                // order — identical to the slice produced by `as_u8_array_ref()`
                // for the same offsets, on either endianness.
                let a_bytes = a.to_ne_bytes();
                let b_bytes = b.to_ne_bytes();
                let mut j = 0;
                while j < core::mem::size_of::<usize>() {
                    if a_bytes[j] != b_bytes[j] {
                        return a_bytes[j].cmp(&b_bytes[j]);
                    }
                    j += 1;
                }
                // a != b guarantees at least one byte differs; this branch
                // is dead. Fall through to keep the function panic-free.
                return core::cmp::Ordering::Equal;
            }
        }
        core::cmp::Ordering::Equal
    }
}

impl Bytes32 {
    /// [`Self::cmp_word_chunked`] with the differing words compared as big-endian integers:
    /// byte-lexicographic order of the in-memory bytes. Used as the `Ord` impl of the RV64
    /// guest, where the reversal is one `rev8` per word.
    // Compiled on every target for the equivalence tests, as `cmp_word_chunked` is.
    #[cfg_attr(
        not(all(proving_target, target_pointer_width = "64")),
        allow(dead_code)
    )]
    #[inline]
    fn cmp_word_reversed(&self, other: &Self) -> core::cmp::Ordering {
        for i in 0..BYTES32_USIZE_SIZE {
            let a = self.inner[i];
            let b = other.inner[i];
            if a != b {
                #[cfg(target_pointer_width = "64")]
                return crypto::byte_order64::bswap64(a as u64)
                    .cmp(&crypto::byte_order64::bswap64(b as u64));
                #[cfg(not(target_pointer_width = "64"))]
                return usize::from_be(a).cmp(&usize::from_be(b));
            }
        }
        core::cmp::Ordering::Equal
    }
}

#[cfg(all(proving_target, not(target_pointer_width = "64")))]
impl Ord for Bytes32 {
    #[inline]
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.cmp_word_chunked(other)
    }
}

#[cfg(all(proving_target, target_pointer_width = "64"))]
impl Ord for Bytes32 {
    #[inline]
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.cmp_word_reversed(other)
    }
}

#[cfg(not(proving_target))]
impl Ord for Bytes32 {
    #[inline]
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.as_u8_array_ref().cmp(other.as_u8_array_ref())
    }
}

impl PartialOrd for Bytes32 {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl core::fmt::Debug for Bytes32 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "0x")?;
        for word in self.inner.iter() {
            #[cfg(target_pointer_width = "32")]
            write!(f, "{:08x}", word.to_be())?;

            #[cfg(target_pointer_width = "64")]
            write!(f, "{:016x}", word.to_be())?;
        }

        Ok(())
    }
}

impl Bytes32 {
    pub const ZERO: Self = Self {
        inner: [0usize; BYTES32_USIZE_SIZE],
    };

    pub const MAX: Self = Self {
        inner: [usize::MAX; BYTES32_USIZE_SIZE],
    };

    #[inline(always)]
    pub fn uninit() -> MaybeUninit<Self> {
        MaybeUninit::uninit()
    }

    pub fn from_byte_fill(byte: u8) -> Self {
        let mut buffer = 0usize.to_ne_bytes();
        buffer.fill(byte);
        let init_value = usize::from_ne_bytes(buffer);
        Self {
            inner: [init_value; BYTES32_USIZE_SIZE],
        }
    }

    #[inline(always)]
    pub const fn zero() -> Self {
        Self {
            inner: [0usize; BYTES32_USIZE_SIZE],
        }
    }

    #[inline(always)]
    pub fn from_array(array: [u8; 32]) -> Self {
        unsafe { core::mem::transmute_copy(&array) }
    }

    /// [`Self::from_array`] of bytes that stay where they are (inside an encoding, at any
    /// address). On the 64-bit proving target, which has no unaligned loads, they are read as
    /// the aligned words inside them, where the copy of the array assembles four words from 32
    /// byte loads.
    #[inline(always)]
    pub fn from_array_ref(array: &[u8; 32]) -> Self {
        #[cfg(all(proving_target, target_pointer_width = "64"))]
        {
            Self {
                inner: crypto::byte_order64::le_bytes_to_le_words::<4, 32>(array)
                    .map(|word| word as usize),
            }
        }

        #[cfg(not(all(proving_target, target_pointer_width = "64")))]
        {
            Self::from_array(*array)
        }
    }

    #[inline]
    pub const fn num_trailing_nonzero_bytes(&self) -> usize {
        #[cfg(target_endian = "big")]
        compile_error!("unsupported architecture: big endian arch is not supported");

        let mut result = 32;
        let mut i = 0;
        while i < BYTES32_USIZE_SIZE {
            let word = self.inner[i];
            if word == 0 {
                result -= core::mem::size_of::<usize>() as u32;
            } else {
                // NOTE - we should BE it, so it's TRAILING
                result -= word.trailing_zeros() / 8;
                break;
            }

            i += 1;
        }

        result as usize
    }

    #[allow(clippy::needless_as_bytes)]
    pub const fn from_hex(input: &str) -> Self {
        const fn hex_to_digit(c: u8) -> u8 {
            match c {
                b'A'..=b'F' => c - b'A' + 10,
                b'a'..=b'f' => c - b'a' + 10,
                b'0'..=b'9' => c - b'0',
                _ => {
                    unreachable!()
                }
            }
        }

        assert!(input.len() == 64);
        assert!(input.as_bytes().len() == 64); // ASCII check in essence
        let mut result = Self::ZERO;
        let mut idx = 0;
        let dst = result.as_u8_array_mut();
        let src = input.as_bytes().as_chunks::<2>().0;
        while idx < 32 {
            let dst = &mut dst[idx];
            let [high, low] = src[idx];
            let high = hex_to_digit(high);
            let low = hex_to_digit(low);
            *dst = (high << 4) | low;

            idx += 1;
        }

        result
    }

    pub fn is_zero(&self) -> bool {
        self.inner.iter().all(|el| *el == 0)
    }

    fn as_usize_array_mut(&mut self) -> &mut [usize; BYTES32_USIZE_SIZE] {
        &mut self.inner
    }

    /// The machine words of the value, in memory order
    pub fn as_usize_array_ref(&self) -> &[usize; BYTES32_USIZE_SIZE] {
        &self.inner
    }

    #[cfg(target_pointer_width = "32")]
    fn as_u32_array_ref(&self) -> &[u32; 8] {
        unsafe { &*(&self.inner as *const usize).cast::<[u32; 8]>() }
    }

    #[cfg(target_pointer_width = "64")]
    pub fn as_u64_array_ref(&self) -> &[u64; 4] {
        unsafe { &*(&self.inner as *const usize).cast::<[u64; 4]>() }
    }

    pub fn as_u8_ref(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts((&self.inner as *const usize).cast::<u8>(), 32) }
    }

    pub fn as_u8_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut((&mut self.inner as *mut usize).cast::<u8>(), 32) }
    }

    pub const fn as_u8_array(self) -> [u8; 32] {
        unsafe { core::mem::transmute(self) }
    }

    pub const fn as_u8_array_ref(&self) -> &[u8; 32] {
        unsafe { &*(&self.inner as *const usize).cast::<[u8; 32]>() }
    }

    pub const fn as_u8_array_mut(&mut self) -> &mut [u8; 32] {
        unsafe { &mut *(&mut self.inner as *mut usize).cast::<[u8; 32]>() }
    }

    /// Reverses all 32 bytes in place. RISC-V reverses aligned words with
    /// `rev8`; other targets retain their machine-word reversal paths.
    pub fn bytereverse(&mut self) {
        #[cfg(target_arch = "riscv32")]
        {
            // `inner` is exactly the eight 4-byte words reversed below.
            const { assert!(BYTES32_USIZE_SIZE == 8) };
            // SAFETY: `inner` is initialized, writable, and at least 4-aligned.
            unsafe {
                u256::byte_order::bytereverse_words_in_place::<8>(self.inner.as_mut_ptr().cast());
            }
        }

        #[cfg(not(target_arch = "riscv32"))]
        cfg_if::cfg_if!(
            if #[cfg(target_endian = "big")] {
                compile_error!("unsupported architecture: big endian arch is not supported")
            } else if #[cfg(target_pointer_width = "32")] {
                self.inner.swap(0, 7);
                self.inner.swap(1, 6);
                self.inner.swap(2, 5);
                self.inner.swap(3, 4);
                for el in self.inner.iter_mut() {
                    *el = el.to_be();
                }
                return;
            } else if #[cfg(target_pointer_width = "64")] {
                self.inner.swap(0, 3);
                self.inner.swap(1, 2);
                for el in self.inner.iter_mut() {
                    // NOTE: we are on LE
                    *el = crypto::byte_order64::bswap64(*el as u64) as usize;
                }
                return;
            } else {
                compile_error!("unsupported architecture")
            }
        );
    }

    pub fn into_u256_le(self) -> U256 {
        cfg_if::cfg_if!(
            if #[cfg(target_endian = "big")] {
                compile_error!("unsupported architecture: big endian arch is not supported")
            } else {
                unsafe {
                    #[allow(clippy::missing_transmute_annotations)]
                    return core::mem::transmute(self);
                }
            }
        );
    }

    pub fn into_u256_be(self) -> U256 {
        U256::from_be_bytes(self.as_u8_array())
    }

    pub fn from_u256_le(value: &U256) -> Self {
        cfg_if::cfg_if!(
            if #[cfg(target_endian = "big")] {
                compile_error!("unsupported architecture: big endian arch is not supported")
            } else {
                unsafe {
                    #[allow(clippy::missing_transmute_annotations)]
                    return core::mem::transmute_copy(value);
                }
            }
        );
    }

    pub fn from_u256_be(value: &U256) -> Self {
        Self::from_array(value.to_be_bytes())
    }
}

// here we assume left-padding of zeroes for future
#[allow(clippy::from_over_into)]
impl Into<B160> for Bytes32 {
    fn into(self) -> B160 {
        // let's hope compiler optimizes it out
        let mut bytes = [0u8; 20];
        bytes.copy_from_slice(&self.as_u8_array_ref()[12..]);
        B160::from_be_bytes(bytes)
    }
}

impl From<B160> for Bytes32 {
    fn from(value: B160) -> Self {
        let mut new = Bytes32::zero();
        new.as_u8_array_mut()[12..].copy_from_slice(&value.to_be_bytes::<{ B160::BYTES }>()[..]);

        new
    }
}

impl From<crypto::Bytes32> for Bytes32 {
    #[inline(always)]
    fn from(value: crypto::Bytes32) -> Self {
        // both are word aligned: copied by words
        unsafe { core::mem::transmute(value) }
    }
}

impl From<[u8; 32]> for Bytes32 {
    fn from(value: [u8; 32]) -> Self {
        Self::from_array(value)
    }
}

impl UsizeSerializable for Bytes32 {
    const USIZE_LEN: usize = const {
        cfg_if::cfg_if!(
            if #[cfg(target_endian = "big")] {
                compile_error!("unsupported architecture: big endian arch is not supported")
            } else if #[cfg(target_pointer_width = "32")] {
                let size = 8;
            } else if #[cfg(target_pointer_width = "64")] {
                let size = 4;
            } else {
                compile_error!("unsupported architecture")
            }
        );
        #[allow(clippy::let_and_return)]
        size
    };

    fn iter(&self) -> impl ExactSizeIterator<Item = usize> {
        cfg_if::cfg_if!(
            if #[cfg(target_endian = "big")] {
                compile_error!("unsupported architecture: big endian arch is not supported")
            } else if #[cfg(target_pointer_width = "32")] {
                return self.as_u32_array_ref().into_iter().map(|el| *el as usize);
            } else if #[cfg(target_pointer_width = "64")] {
                return self.as_u64_array_ref().map(|el| el as usize).into_iter();
            } else {
                compile_error!("unsupported architecture")
            }
        );
    }
}

impl UsizeDeserializable for Bytes32 {
    const USIZE_LEN: usize = <Bytes32 as UsizeSerializable>::USIZE_LEN;

    fn from_iter(src: &mut impl ExactSizeIterator<Item = usize>) -> Result<Self, InternalError> {
        if src.len() < <Self as UsizeDeserializable>::USIZE_LEN {
            return Err(internal_error!("Bytes32 deserialization failed: too short"));
        }
        let mut new = Bytes32::ZERO;
        for dst in new.as_usize_array_mut().iter_mut() {
            *dst = unsafe { src.next().unwrap_unchecked() };
        }

        Ok(new)
    }

    unsafe fn init_from_iter(
        this: &mut MaybeUninit<Self>,
        src: &mut impl ExactSizeIterator<Item = usize>,
    ) -> Result<(), InternalError> {
        if src.len() < <Self as UsizeDeserializable>::USIZE_LEN {
            return Err(internal_error!("Bytes32 deserialization failed: too short"));
        }
        // Initialize
        let value: &mut Self = this.write(Self::ZERO);
        for dst in value.as_usize_array_mut().iter_mut() {
            *dst = src.next().unwrap_unchecked()
        }

        Ok(())
    }
}

#[cfg(test)]
mod cmp_tests {
    use super::Bytes32;
    use core::cmp::Ordering;

    fn reference_cmp(a: &Bytes32, b: &Bytes32) -> Ordering {
        a.as_u8_array_ref().cmp(b.as_u8_array_ref())
    }

    #[test]
    fn bytereverse_matches_byte_reversal_and_round_trips() {
        let original = core::array::from_fn::<_, 32, _>(|i| (i * 37 + 11) as u8);
        let mut value = Bytes32::from_array(original);
        value.bytereverse();
        let mut reversed = original;
        reversed.reverse();
        assert_eq!(value.as_u8_array_ref(), &reversed);
        value.bytereverse();
        assert_eq!(value.as_u8_array_ref(), &original);
    }

    #[test]
    fn cmp_matches_byte_lex_on_handcrafted_pairs() {
        let cases: &[([u8; 32], [u8; 32])] = &[
            ([0; 32], [0; 32]),
            ([0; 32], [1; 32]),
            ([0xFF; 32], [0; 32]),
            ([0xFF; 32], [0xFF; 32]),
            (
                [
                    1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0, 0,
                ],
                [
                    2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0, 0,
                ],
            ),
            (
                [
                    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0, 1,
                ],
                [
                    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0, 2,
                ],
            ),
            (
                [
                    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0xAA, 14, 15, 16, 17, 18, 19, 20, 21,
                    22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32,
                ],
                [
                    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0xBB, 14, 15, 16, 17, 18, 19, 20, 21,
                    22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32,
                ],
            ),
        ];

        for (a, b) in cases {
            let lhs = Bytes32::from_array(*a);
            let rhs = Bytes32::from_array(*b);
            // Exercise the chunked helper directly so this test validates the
            // RV32 codepath even when the host build's `Ord` uses libc memcmp.
            assert_eq!(
                lhs.cmp_word_chunked(&rhs),
                reference_cmp(&lhs, &rhs),
                "mismatch on {:?} vs {:?}",
                a,
                b
            );
            assert_eq!(
                rhs.cmp_word_chunked(&lhs),
                reference_cmp(&rhs, &lhs),
                "reverse mismatch on {:?} vs {:?}",
                a,
                b
            );
            // and the word-reversing one of the RV64 guest
            assert_eq!(lhs.cmp_word_reversed(&rhs), reference_cmp(&lhs, &rhs));
            assert_eq!(rhs.cmp_word_reversed(&lhs), reference_cmp(&rhs, &lhs));
        }
    }

    #[test]
    fn cmp_matches_byte_lex_on_pseudorandom_pairs() {
        // Deterministic LCG; exercises diff at every byte position.
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        fn step(seed: &mut u64) -> u64 {
            *seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *seed
        }

        for _ in 0..4096 {
            let mut a = [0u8; 32];
            let mut b = [0u8; 32];
            for chunk in a.chunks_exact_mut(8) {
                chunk.copy_from_slice(&step(&mut seed).to_le_bytes());
            }
            for chunk in b.chunks_exact_mut(8) {
                chunk.copy_from_slice(&step(&mut seed).to_le_bytes());
            }

            // Sometimes share a prefix so we hit varying mismatch positions.
            let prefix_len = (step(&mut seed) as usize) % 33;
            b[..prefix_len].copy_from_slice(&a[..prefix_len]);

            let lhs = Bytes32::from_array(a);
            let rhs = Bytes32::from_array(b);
            assert_eq!(
                lhs.cmp_word_chunked(&rhs),
                reference_cmp(&lhs, &rhs),
                "mismatch on {:?} vs {:?}",
                a,
                b
            );
            assert_eq!(lhs.cmp_word_reversed(&rhs), reference_cmp(&lhs, &rhs));
        }
    }
}
