//! The `U256` of the RV64 guest of Binbender: four little-endian 64-bit limbs.
//!
//! What the EVM does often is written on the limbs: sums, differences and comparisons are carry
//! chains and the 512-bit product is a routine on them (`limbs`), and a big-endian word is read
//! and written as aligned machine words with `rev8` (`crypto::byte_order64`), as the target has
//! no unaligned access. The rest (division, exponentiation and the truncated product) is
//! `ruint`'s on the same limbs.
//!
//! It is selected by `cfg(binbender_carry_ops)`. Nothing in the type itself is specific to that
//! machine, so it builds on a host too, where the tests hold it to the `ruint` one.

use core::mem::MaybeUninit;
use core::ops::*;

use crypto::byte_order64::{bswap64, read_be_into_u64_words, write_u64_words_as_be_32};

mod limbs;

type Ruint = ruint::aliases::U256;

// The limbs are read and written as bytes below
const _: () = assert!(cfg!(target_endian = "little"));

#[allow(clippy::derived_hash_with_manual_eq)]
#[derive(Hash, Default)]
#[repr(transparent)]
pub struct U256([u64; 4]);

#[cfg(feature = "serde")]
impl serde::Serialize for U256 {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.ruint().serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for U256 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        <Ruint as serde::Deserialize>::deserialize(deserializer).map(Self::from)
    }
}

impl Clone for U256 {
    #[inline(always)]
    fn clone(&self) -> Self {
        // copy
        Self(self.0)
    }

    #[inline(always)]
    fn clone_from(&mut self, source: &Self) {
        self.0 = source.0;
    }
}

// Limb by limb: the derived comparison of the array is a `bcmp` of 32 bytes
impl PartialEq for U256 {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        let [a0, a1, a2, a3] = self.0;
        let [b0, b1, b2, b3] = other.0;
        ((a0 ^ b0) | (a1 ^ b1) | (a2 ^ b2) | (a3 ^ b3)) == 0
    }
}

impl Eq for U256 {}

impl Ord for U256 {
    #[inline(always)]
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        for i in (0..4).rev() {
            if self.0[i] != other.0[i] {
                return self.0[i].cmp(&other.0[i]);
            }
        }
        core::cmp::Ordering::Equal
    }
}

// The strict comparisons are the borrow of a difference
impl PartialOrd for U256 {
    #[inline(always)]
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }

    #[inline(always)]
    fn lt(&self, other: &Self) -> bool {
        limbs::lt(&self.0, &other.0)
    }

    #[inline(always)]
    fn gt(&self, other: &Self) -> bool {
        limbs::lt(&other.0, &self.0)
    }

    #[inline(always)]
    fn le(&self, other: &Self) -> bool {
        !limbs::lt(&other.0, &self.0)
    }

    #[inline(always)]
    fn ge(&self, other: &Self) -> bool {
        !limbs::lt(&self.0, &other.0)
    }
}

impl core::fmt::Display for U256 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::LowerHex::fmt(self, f)
    }
}

impl core::fmt::Debug for U256 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::LowerHex::fmt(self, f)
    }
}

impl core::fmt::LowerHex for U256 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for word in self.as_limbs().iter().rev() {
            write!(f, "{word:016x}")?;
        }

        core::fmt::Result::Ok(())
    }
}

impl U256 {
    pub const ZERO: Self = Self([0; 4]);
    pub const ONE: Self = Self([1, 0, 0, 0]);

    pub const BYTES: usize = 32;

    pub const fn from_limbs(limbs: [u64; 4]) -> Self {
        Self(limbs)
    }

    /// The value as `ruint`'s integer, for the operations that are left to it
    #[inline(always)]
    const fn ruint(&self) -> Ruint {
        Ruint::from_limbs(self.0)
    }

    /// # Safety
    /// `dst` must be valid for a write of `Self`.
    pub unsafe fn write_into_ptr(dst: *mut Self, source: &Self) {
        unsafe {
            dst.write(Self(source.0));
        }
    }

    /// Same as `write_into_ptr`; the source location does not matter on this backend.
    ///
    /// # Safety
    /// `dst` must be valid for a write of `Self`.
    pub unsafe fn write_into_ptr_unchecked(dst: *mut Self, source: &Self) {
        unsafe {
            dst.write(Self(source.0));
        }
    }

    /// # Safety
    /// `a` and `b` must be valid, properly aligned pointers to initialized `Self` values.
    pub unsafe fn swap_in_place(a: *mut Self, b: *mut Self) {
        unsafe {
            core::ptr::swap(a, b);
        }
    }

    #[inline(always)]
    pub fn zero() -> Self {
        Self::ZERO
    }

    #[inline(always)]
    pub fn one() -> Self {
        Self::ONE
    }

    #[inline(always)]
    pub fn bytereverse(&mut self) {
        let [l0, l1, l2, l3] = self.0;
        self.0 = [bswap64(l3), bswap64(l2), bswap64(l1), bswap64(l0)];
    }

    /// Reverses the 32 bytes of the slot `ptr`.
    ///
    /// # Safety
    /// `ptr` must be aligned and initialized.
    #[inline(always)]
    pub unsafe fn bytereverse_in_place(ptr: *mut Self) {
        unsafe { (*ptr).bytereverse() }
    }

    /// Writes the big-endian integer at `src` into the slot `dst`.
    ///
    /// # Safety
    /// `src` must be readable for 32 bytes, `dst` must be aligned and writable; source and
    /// destination must not overlap.
    #[inline(always)]
    pub unsafe fn write_be_bytes_into_slot(src: *const u8, dst: *mut Self) {
        // SAFETY: the caller's contract; a slot is four aligned words
        unsafe { read_be_into_u64_words::<32>(src, dst.cast()) }
    }

    /// Copies 32 bytes at `src` (any alignment) into the slot `dst` as they are.
    ///
    /// # Safety
    /// `src` must be readable for 32 bytes, `dst` must be aligned and writable.
    #[inline(always)]
    pub unsafe fn copy_bytes_into_slot(src: *const u8, dst: *mut Self) {
        // SAFETY: the caller's contract; an 8-aligned source is four words, as the slot is
        unsafe {
            if src.addr() % 8 == 0 {
                // the common case (the bytes of a `Bytes32`): four loads and four stores, where
                // a copy of bytes at an unknown alignment is a call
                dst.write(src.cast::<Self>().read());
            } else {
                core::ptr::copy_nonoverlapping(src, dst.cast::<u8>(), 32)
            }
        }
    }

    /// Writes the slot `src` as 32 big-endian bytes at `dst`; the slot is left as it was.
    ///
    /// # Safety
    /// `src` must be aligned and initialized, `dst` must be writable for 32 bytes; source and
    /// destination must not overlap.
    #[inline(always)]
    pub unsafe fn write_slot_as_be_bytes(src: *mut Self, dst: *mut u8) {
        // SAFETY: the caller's contract; a slot is four aligned words
        unsafe { write_u64_words_as_be_32(src.cast_const().cast(), dst) }
    }

    /// Copies the slot `src` to 32 bytes at `dst` (any alignment).
    ///
    /// # Safety
    /// `src` must be aligned and initialized, `dst` must be writable for 32 bytes.
    #[inline(always)]
    pub unsafe fn copy_slot_to_bytes(src: *const Self, dst: *mut u8) {
        // SAFETY: the caller's contract; an 8-aligned destination is four words, as the slot is
        unsafe {
            if dst.addr() % 8 == 0 {
                dst.cast::<Self>().write(src.read());
            } else {
                core::ptr::copy_nonoverlapping(src.cast::<u8>(), dst, 32)
            }
        }
    }

    #[inline(always)]
    pub fn write_zero(into: &mut Self) {
        *into = Self::ZERO;
    }

    #[inline(always)]
    pub fn write_one(into: &mut Self) {
        *into = Self::ONE;
    }

    #[inline(always)]
    pub const fn as_limbs(&self) -> &[u64; 4] {
        &self.0
    }

    /// The low 32 bits if the value fits into them.
    #[inline(always)]
    pub fn try_to_u32(&self) -> Option<u32> {
        self.try_to_u32_portable()
    }

    #[inline(always)]
    pub fn as_limbs_mut(&mut self) -> &mut [u64; 4] {
        &mut self.0
    }

    #[inline(always)]
    pub fn is_zero(&self) -> bool {
        let [l0, l1, l2, l3] = self.0;
        (l0 | l1 | l2 | l3) == 0
    }

    #[inline(always)]
    pub fn is_one(&self) -> bool {
        let [l0, l1, l2, l3] = self.0;
        ((l0 ^ 1) | l1 | l2 | l3) == 0
    }

    /// `self == 2^256 - 1`
    #[inline(always)]
    pub fn is_max(&self) -> bool {
        let [l0, l1, l2, l3] = self.0;
        (l0 & l1 & l2 & l3) == u64::MAX
    }

    #[inline(always)]
    pub fn overflowing_add_assign(&mut self, rhs: &Self) -> bool {
        let (t, of) = limbs::add(&self.0, &rhs.0);
        self.0 = t;

        of
    }

    #[inline(always)]
    pub fn overflowing_add(self, rhs: Self) -> (Self, bool) {
        let (t, of) = limbs::add(&self.0, &rhs.0);
        (Self(t), of)
    }

    #[inline(always)]
    pub fn overflowing_sub_assign(&mut self, rhs: &Self) -> bool {
        let (t, of) = limbs::sub(&self.0, &rhs.0);
        self.0 = t;

        of
    }

    #[inline(always)]
    pub fn overflowing_sub(self, rhs: Self) -> (Self, bool) {
        let (t, of) = limbs::sub(&self.0, &rhs.0);
        (Self(t), of)
    }

    #[inline(always)]
    pub fn overflowing_sub_assign_reversed(&mut self, rhs: &Self) -> bool {
        let (t, of) = limbs::sub(&rhs.0, &self.0);
        self.0 = t;

        of
    }

    // The truncated product is ten limb products without a carry chain to keep: `ruint`'s
    #[inline(always)]
    pub fn wrapping_mul_assign(&mut self, rhs: &Self) {
        self.0 = self.ruint().wrapping_mul(rhs.ruint()).into_limbs();
    }

    #[inline(always)]
    pub fn high_mul_assign(&mut self, rhs: &Self) {
        let t = limbs::widening_mul(&self.0, &rhs.0);
        self.0.copy_from_slice(&t[4..8]);
    }

    #[inline(always)]
    pub fn widening_mul_assign_into(&mut self, high: &mut Self, rhs: &Self) {
        let t = limbs::widening_mul(&self.0, &rhs.0);
        self.0.copy_from_slice(&t[0..4]);
        high.0.copy_from_slice(&t[4..8]);
    }

    /// `a * b` written to `product`, the low half first. No operand is overwritten, so nothing
    /// is copied: the product routine writes into `product` itself.
    #[inline(always)]
    pub fn widening_mul_into<'a>(
        a: &Self,
        b: &Self,
        product: &'a mut MaybeUninit<[Self; 2]>,
    ) -> &'a mut [Self; 2] {
        // SAFETY: `Self` is transparent over four limbs, so two of them are eight limbs of the
        // same alignment
        let limbs = unsafe { &mut *product.as_mut_ptr().cast::<MaybeUninit<[u64; 8]>>() };
        limbs::widening_mul_into(limbs, &a.0, &b.0);
        // SAFETY: all eight limbs were written
        unsafe { product.assume_init_mut() }
    }

    /// `pair[0] * pair[1]` written over the two factors, the low half first: for factors that are
    /// adjacent in memory (two slots of the EVM stack), where the product needs no scratch
    #[inline(always)]
    pub fn widening_mul_in_place(pair: &mut [Self; 2]) {
        // SAFETY: `Self` is transparent over four limbs, so two of them are eight limbs of the
        // same alignment
        let limbs = unsafe { &mut *(pair as *mut [Self; 2]).cast::<[u64; 8]>() };
        limbs::widening_mul_in_place(limbs);
    }

    /// `self = (self * rhs) mod 2^256`; returns whether the full product did not fit
    /// (the high half is non-zero).
    #[inline(always)]
    pub fn mul_low_assign_overflows(&mut self, rhs: &Self) -> bool {
        let t = limbs::widening_mul(&self.0, &rhs.0);
        self.0.copy_from_slice(&t[0..4]);
        (t[4] | t[5] | t[6] | t[7]) != 0
    }

    #[inline(always)]
    pub fn widening_mul_assign(&mut self, rhs: &Self) -> Self {
        let t = limbs::widening_mul(&self.0, &rhs.0);
        self.0.copy_from_slice(&t[0..4]);
        Self([t[4], t[5], t[6], t[7]])
    }

    #[inline(always)]
    pub fn overflowing_add_assign_with_carry_propagation(
        &mut self,
        rhs: &Self,
        carry: bool,
    ) -> bool {
        let (t, of1) = limbs::add(&self.0, &rhs.0);
        let (t, of2) = limbs::add(&t, &[u64::from(carry), 0, 0, 0]);
        self.0 = t;
        of1 | of2
    }

    #[inline(always)]
    pub fn overflowing_sub_assign_with_borrow_propagation(
        &mut self,
        rhs: &Self,
        borrow: bool,
    ) -> bool {
        let (t, of1) = limbs::sub(&self.0, &rhs.0);
        let (t, of2) = limbs::sub(&t, &[u64::from(borrow), 0, 0, 0]);
        self.0 = t;
        of1 | of2
    }

    #[inline(always)]
    /// Panics if divisor is 0
    pub fn div_rem(dividend_or_quotient: &mut Self, divisor_or_remainder: &mut Self) {
        let (q, r) = dividend_or_quotient
            .ruint()
            .div_rem(divisor_or_remainder.ruint());
        dividend_or_quotient.0 = q.into_limbs();
        divisor_or_remainder.0 = r.into_limbs();
    }

    #[inline(always)]
    /// Panics if divisor is 0
    pub fn div_ceil(dividend_or_quotient: &mut Self, divisor: &Self) {
        dividend_or_quotient.0 = dividend_or_quotient
            .ruint()
            .div_ceil(divisor.ruint())
            .into_limbs();
    }

    #[inline(always)]
    pub fn not_mut(&mut self) {
        for limb in self.0.iter_mut() {
            *limb = !*limb;
        }
    }

    pub fn try_from_be_slice(input: &[u8]) -> Option<Self> {
        match input.try_into() {
            Ok(bytes) => Some(Self::from_be_bytes(bytes)),
            Err(_) => None,
        }
    }

    #[inline(always)]
    pub fn from_be_bytes(input: &[u8; 32]) -> Self {
        let mut result = MaybeUninit::<Self>::uninit();
        // SAFETY: 32 readable bytes, and an aligned local of four words that they are not in,
        // every word of which the reader writes
        unsafe {
            read_be_into_u64_words::<32>(input.as_ptr(), result.as_mut_ptr().cast());
            result.assume_init()
        }
    }

    /// Overwrites `self` with the big-endian integer
    #[inline(always)]
    pub fn assign_from_be_bytes(&mut self, input: &[u8; 32]) {
        // SAFETY: 32 readable bytes behind a shared reference, so outside `self`, which is
        // four aligned words
        unsafe { read_be_into_u64_words::<32>(input.as_ptr(), self.0.as_mut_ptr()) }
    }

    pub fn from_le_bytes(input: &[u8; 32]) -> Self {
        let mut result = Self::ZERO;
        // SAFETY: both are 32 bytes, and `result` is a local
        unsafe {
            core::ptr::copy_nonoverlapping(input.as_ptr(), result.0.as_mut_ptr().cast::<u8>(), 32)
        };
        result
    }

    pub fn to_le_bytes(&self) -> [u8; 32] {
        *self.as_le_bytes_ref()
    }

    #[inline(always)]
    pub fn to_be_bytes(&self) -> [u8; 32] {
        let [l0, l1, l2, l3] = self.0;
        let reversed = [bswap64(l3), bswap64(l2), bswap64(l1), bswap64(l0)];
        // SAFETY: four words are 32 bytes, and any bytes are an array of bytes
        unsafe { core::mem::transmute::<[u64; 4], [u8; 32]>(reversed) }
    }

    /// Writes the big-endian bytes of the value into `dst`; `self` is left byte-reversed.
    #[inline(always)]
    pub fn bytereverse_and_write_le(&mut self, dst: &mut [u8; 32]) {
        self.write_be_bytes_into(dst);
        self.bytereverse();
    }

    #[inline(always)]
    pub fn write_be_bytes_into(&self, dst: &mut [u8; 32]) {
        // SAFETY: four aligned words, and 32 writable bytes behind an exclusive reference, so
        // outside `self`
        unsafe { write_u64_words_as_be_32(self.0.as_ptr(), dst.as_mut_ptr()) }
    }

    pub fn bit_len(&self) -> usize {
        self.ruint().bit_len()
    }

    pub fn leading_zeros(&self) -> usize {
        self.ruint().leading_zeros()
    }

    #[inline(always)]
    /// # Safety
    /// `into` must be valid for a write of `Self`
    pub unsafe fn write_zero_into_ptr(into: *mut Self) {
        unsafe {
            into.write(Self::ZERO);
        }
    }

    #[inline(always)]
    /// # Safety
    /// `into` must be valid for a write of `Self`
    pub unsafe fn write_one_into_ptr(into: *mut Self) {
        unsafe {
            into.write(Self::ONE);
        }
    }

    #[inline(always)]
    /// # Safety
    /// `into` must be valid for a write of `Self`
    pub unsafe fn write_u64_into_ptr(into: *mut Self, value: u64) {
        unsafe {
            into.write(Self([value, 0, 0, 0]));
        }
    }

    pub fn byte(&self, byte_idx: usize) -> u8 {
        self.ruint().byte(byte_idx)
    }

    pub fn bit(&self, bit_idx: usize) -> bool {
        self.ruint().bit(bit_idx)
    }

    pub fn as_le_bytes_ref(&self) -> &[u8; 32] {
        // SAFETY: four words are 32 bytes, of alignment one
        unsafe { core::mem::transmute::<&[u64; 4], &[u8; 32]>(&self.0) }
    }

    pub fn add_mod(a: &mut Self, b: &mut Self, modulus_or_result: &mut Self) {
        modulus_or_result.0 =
            Ruint::add_mod(a.ruint(), b.ruint(), modulus_or_result.ruint()).into_limbs();
    }

    pub fn mul_mod(a: &mut Self, b: &mut Self, modulus_or_result: &mut Self) {
        if modulus_or_result.is_zero() {
            return;
        }

        let mut product = limbs::widening_mul(&a.0, &b.0);

        // `ruint::algorithms::div` divides `product` by the divisor in-place:
        // it writes the quotient into `product` and the remainder into the
        // divisor (`modulus_or_result`). The remainder is the MULMOD result.
        ruint::algorithms::div(&mut product, &mut modulus_or_result.0);
    }

    pub fn pow(base: &Self, exp: &Self, dst: &mut Self) {
        dst.0 = base.ruint().pow(exp.ruint()).into_limbs();
    }

    pub fn byte_len(&self) -> usize {
        self.ruint().byte_len()
    }

    pub fn checked_add(&self, rhs: &Self) -> Option<Self> {
        let (t, of) = limbs::add(&self.0, &rhs.0);
        (!of).then_some(Self(t))
    }

    pub fn checked_sub(&self, rhs: &Self) -> Option<Self> {
        let (t, of) = limbs::sub(&self.0, &rhs.0);
        (!of).then_some(Self(t))
    }

    pub fn checked_mul(&self, rhs: &Self) -> Option<Self> {
        let t = limbs::widening_mul(&self.0, &rhs.0);
        ((t[4] | t[5] | t[6] | t[7]) == 0).then_some(Self([t[0], t[1], t[2], t[3]]))
    }

    #[inline(always)]
    pub fn arithmetic_shr_assign(&mut self, shift: usize) {
        let sign = (self.0[3] as i64 >> 63) as u64;
        self.shift_right(shift, sign);
    }

    /// Fill with zero for SHR or copies of the original sign bit for SAR.
    #[inline(always)]
    fn shift_right(&mut self, shift: usize, fill: u64) {
        let [a, b, c, d] = self.0;
        let words = match shift / 64 {
            0 => [a, b, c, d],
            1 => [b, c, d, fill],
            2 => [c, d, fill, fill],
            3 => [d, fill, fill, fill],
            _ => [fill; 4],
        };
        let bits = shift % 64;
        self.0 = if bits == 0 {
            words
        } else {
            let [a, b, c, d] = words;
            let back = 64 - bits;
            [
                a >> bits | b << back,
                b >> bits | c << back,
                c >> bits | d << back,
                d >> bits | fill << back,
            ]
        };
    }
}

crate::conversions::impl_conversions!(U256);

impl From<Ruint> for U256 {
    #[inline(always)]
    fn from(value: Ruint) -> Self {
        Self(value.into_limbs())
    }
}

impl From<u64> for U256 {
    #[inline(always)]
    fn from(value: u64) -> Self {
        Self([value, 0, 0, 0])
    }
}

impl From<u32> for U256 {
    #[inline(always)]
    fn from(value: u32) -> Self {
        Self([u64::from(value), 0, 0, 0])
    }
}

impl From<u128> for U256 {
    #[inline(always)]
    fn from(value: u128) -> Self {
        Self([value as u64, (value >> 64) as u64, 0, 0])
    }
}

impl From<U256> for Ruint {
    fn from(value: U256) -> Self {
        value.ruint()
    }
}

impl TryInto<usize> for U256 {
    type Error = ruint::FromUintError<()>;

    fn try_into(self) -> Result<usize, Self::Error> {
        if self.as_limbs()[3] != 0
            || self.as_limbs()[2] != 0
            || self.as_limbs()[1] != 0
            || self.as_limbs()[0] > usize::MAX as u64
        {
            Err(ruint::FromUintError::Overflow(usize::BITS as usize, (), ()))
        } else {
            Ok(self.as_limbs()[0] as usize)
        }
    }
}

impl TryInto<u64> for U256 {
    type Error = ruint::FromUintError<()>;

    fn try_into(self) -> Result<u64, Self::Error> {
        if self.as_limbs()[3] != 0 || self.as_limbs()[2] != 0 || self.as_limbs()[1] != 0 {
            Err(ruint::FromUintError::Overflow(usize::BITS as usize, (), ()))
        } else {
            Ok(self.as_limbs()[0])
        }
    }
}

// we only provide a small set of operations in the mutable form to avoid excessive copies

impl<'a> AddAssign<&'a U256> for U256 {
    #[inline(always)]
    fn add_assign(&mut self, rhs: &'a U256) {
        self.0 = limbs::wrapping_add(&self.0, &rhs.0);
    }
}

impl<'a> SubAssign<&'a U256> for U256 {
    #[inline(always)]
    fn sub_assign(&mut self, rhs: &'a U256) {
        self.0 = limbs::wrapping_sub(&self.0, &rhs.0);
    }
}

impl<'a> BitXorAssign<&'a U256> for U256 {
    #[inline(always)]
    fn bitxor_assign(&mut self, rhs: &'a U256) {
        for (limb, other) in self.0.iter_mut().zip(&rhs.0) {
            *limb ^= other;
        }
    }
}

impl<'a> BitAndAssign<&'a U256> for U256 {
    #[inline(always)]
    fn bitand_assign(&mut self, rhs: &'a U256) {
        for (limb, other) in self.0.iter_mut().zip(&rhs.0) {
            *limb &= other;
        }
    }
}

impl<'a> BitOrAssign<&'a U256> for U256 {
    #[inline(always)]
    fn bitor_assign(&mut self, rhs: &'a U256) {
        for (limb, other) in self.0.iter_mut().zip(&rhs.0) {
            *limb |= other;
        }
    }
}

impl ShrAssign<u32> for U256 {
    #[inline(always)]
    fn shr_assign(&mut self, rhs: u32) {
        self.shift_right(rhs as usize, 0);
    }
}

impl ShlAssign<u32> for U256 {
    #[inline(always)]
    fn shl_assign(&mut self, rhs: u32) {
        let [a, b, c, d] = self.0;
        let words = match rhs / 64 {
            0 => [a, b, c, d],
            1 => [0, a, b, c],
            2 => [0, 0, a, b],
            3 => [0, 0, 0, a],
            _ => [0; 4],
        };
        let bits = rhs % 64;
        self.0 = if bits == 0 {
            words
        } else {
            let [a, b, c, d] = words;
            let back = 64 - bits;
            [
                a << bits,
                b << bits | a >> back,
                c << bits | b >> back,
                d << bits | c >> back,
            ]
        };
    }
}

#[cfg(test)]
mod tests;
