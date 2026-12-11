use core::ops::*;

#[derive(PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(transparent)]
pub struct U256(ruint::aliases::U256);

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
    pub const ZERO: Self = Self(ruint::aliases::U256::ZERO);
    pub const ONE: Self = Self(ruint::aliases::U256::ONE);

    pub const BYTES: usize = 32;

    pub const fn from_limbs(limbs: [u64; 4]) -> Self {
        Self(ruint::aliases::U256::from_limbs(limbs))
    }

    /// # Safety
    /// `dst` must by 32 byte aligned and point to 32 bytes of accessible memory.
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

    pub fn bytereverse(&mut self) {
        unsafe {
            let limbs = self.as_limbs_mut();
            core::ptr::swap(&mut limbs[0] as *mut u64, &mut limbs[3] as *mut u64);
            core::ptr::swap(&mut limbs[1] as *mut u64, &mut limbs[2] as *mut u64);
            for limb in limbs.iter_mut() {
                *limb = limb.swap_bytes();
            }
        }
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
    /// `src` must be readable for 32 bytes, `dst` must be aligned and writable.
    #[inline(always)]
    pub unsafe fn write_be_bytes_into_slot(src: *const u8, dst: *mut Self) {
        unsafe { dst.write(Self::from_be_bytes(&*src.cast::<[u8; 32]>())) }
    }

    /// Copies 32 bytes at `src` (any alignment) into the slot `dst` as they are.
    ///
    /// # Safety
    /// `src` must be readable for 32 bytes, `dst` must be aligned and writable.
    #[inline(always)]
    pub unsafe fn copy_bytes_into_slot(src: *const u8, dst: *mut Self) {
        unsafe { core::ptr::copy_nonoverlapping(src, dst.cast::<u8>(), 32) }
    }

    /// Writes the slot `src` as 32 big-endian bytes at `dst`; the slot may be mangled.
    ///
    /// # Safety
    /// `src` must be aligned and initialized, `dst` must be writable for 32 bytes.
    #[inline(always)]
    pub unsafe fn write_slot_as_be_bytes(src: *mut Self, dst: *mut u8) {
        unsafe {
            let bytes = (*src).to_be_bytes();
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, 32)
        }
    }

    /// Copies the slot `src` to 32 bytes at `dst` (any alignment).
    ///
    /// # Safety
    /// `src` must be aligned and initialized, `dst` must be writable for 32 bytes.
    #[inline(always)]
    pub unsafe fn copy_slot_to_bytes(src: *const Self, dst: *mut u8) {
        unsafe { core::ptr::copy_nonoverlapping(src.cast::<u8>(), dst, 32) }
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
        self.0.as_limbs()
    }

    /// The low 32 bits if the value fits into them.
    #[inline(always)]
    pub fn try_to_u32(&self) -> Option<u32> {
        self.try_to_u32_portable()
    }

    pub fn as_limbs_mut(&mut self) -> &mut [u64; 4] {
        unsafe { self.0.as_limbs_mut() }
    }

    #[inline(always)]
    pub fn is_zero(&self) -> bool {
        self.0.is_zero()
    }

    #[inline(always)]
    pub fn is_one(&self) -> bool {
        self.0 == ruint::aliases::U256::ONE
    }

    /// `self == 2^256 - 1`
    #[inline(always)]
    pub fn is_max(&self) -> bool {
        self.0 == ruint::aliases::U256::MAX
    }

    #[inline(always)]
    pub fn overflowing_add_assign(&mut self, rhs: &Self) -> bool {
        let (t, of) = self.0.overflowing_add(rhs.0);
        self.0 = t;

        of
    }

    #[inline(always)]
    pub fn overflowing_add(self, rhs: Self) -> (Self, bool) {
        let (t, of) = self.0.overflowing_add(rhs.0);
        (Self(t), of)
    }

    #[inline(always)]
    pub fn overflowing_sub_assign(&mut self, rhs: &Self) -> bool {
        let (t, of) = self.0.overflowing_sub(rhs.0);
        self.0 = t;

        of
    }

    #[inline(always)]
    pub fn overflowing_sub(self, rhs: Self) -> (Self, bool) {
        let (t, of) = self.0.overflowing_sub(rhs.0);
        (Self(t), of)
    }

    #[inline(always)]
    pub fn overflowing_sub_assign_reversed(&mut self, rhs: &Self) -> bool {
        let (t, of) = rhs.0.overflowing_sub(self.0);
        self.0 = t;

        of
    }

    #[inline(always)]
    pub fn wrapping_mul_assign(&mut self, rhs: &Self) {
        self.0 = self.0.wrapping_mul(rhs.0);
    }

    #[inline(always)]
    pub fn high_mul_assign(&mut self, rhs: &Self) {
        let t: ruint::aliases::U512 = self.0.widening_mul(rhs.0);
        self.as_limbs_mut().copy_from_slice(&t.as_limbs()[4..8]);
    }

    #[inline(always)]
    pub fn widening_mul_assign_into(&mut self, high: &mut Self, rhs: &Self) {
        let t: ruint::aliases::U512 = self.0.widening_mul(rhs.0);
        self.as_limbs_mut().copy_from_slice(&t.as_limbs()[0..4]);
        high.as_limbs_mut().copy_from_slice(&t.as_limbs()[4..8]);
    }

    /// `a * b` written to `product`, the low half first
    #[inline(always)]
    pub fn widening_mul_into<'a>(
        a: &Self,
        b: &Self,
        product: &'a mut core::mem::MaybeUninit<[Self; 2]>,
    ) -> &'a mut [Self; 2] {
        let product = product.write([a.clone(), a.clone()]);
        let (low, high) = product.split_at_mut(1);
        low[0].widening_mul_assign_into(&mut high[0], b);
        product
    }

    /// `pair[0] * pair[1]` written over the two factors, the low half first
    #[inline(always)]
    pub fn widening_mul_in_place(pair: &mut [Self; 2]) {
        let rhs = pair[1].clone();
        let (low, high) = pair.split_at_mut(1);
        low[0].widening_mul_assign_into(&mut high[0], &rhs);
    }

    /// `self = (self * rhs) mod 2^256`; returns whether the full product did not fit
    /// (the high half is non-zero).
    #[inline(always)]
    pub fn mul_low_assign_overflows(&mut self, rhs: &Self) -> bool {
        let t: ruint::aliases::U512 = self.0.widening_mul(rhs.0);
        self.as_limbs_mut().copy_from_slice(&t.as_limbs()[0..4]);
        t.as_limbs()[4..8].iter().any(|limb| *limb != 0)
    }

    #[inline(always)]
    pub fn widening_mul_assign(&mut self, rhs: &Self) -> Self {
        let t: ruint::aliases::U512 = self.0.widening_mul(rhs.0);
        self.as_limbs_mut().copy_from_slice(&t.as_limbs()[0..4]);
        let mut high = Self::ZERO;
        high.as_limbs_mut().copy_from_slice(&t.as_limbs()[4..8]);
        high
    }

    #[inline(always)]
    pub fn overflowing_add_assign_with_carry_propagation(
        &mut self,
        rhs: &Self,
        carry: bool,
    ) -> bool {
        let (t, of1) = self.0.overflowing_add(rhs.0);
        let (t, of2) = t.overflowing_add(ruint::aliases::U256::from(carry as u64));
        self.0 = t;
        of1 | of2
    }

    #[inline(always)]
    pub fn overflowing_sub_assign_with_borrow_propagation(
        &mut self,
        rhs: &Self,
        borrow: bool,
    ) -> bool {
        let (t, of1) = self.0.overflowing_sub(rhs.0);
        let (t, of2) = t.overflowing_sub(ruint::aliases::U256::from(borrow as u64));
        self.0 = t;
        of1 | of2
    }

    #[inline(always)]
    /// Panics if divisor is 0
    pub fn div_rem(dividend_or_quotient: &mut Self, divisor_or_remainder: &mut Self) {
        let (q, r) = dividend_or_quotient.0.div_rem(divisor_or_remainder.0);
        dividend_or_quotient.0 = q;
        divisor_or_remainder.0 = r;
    }

    #[inline(always)]
    /// Panics if divisor is 0
    pub fn div_ceil(dividend_or_quotient: &mut Self, divisor: &Self) {
        let result = dividend_or_quotient.0.div_ceil(divisor.0);
        dividend_or_quotient.0 = result;
    }

    #[inline(always)]
    pub fn not_mut(&mut self) {
        self.0 = !self.0;
    }

    pub fn try_from_be_slice(input: &[u8]) -> Option<Self> {
        match input.try_into() {
            Ok(bytes) => Some(Self::from_be_bytes(bytes)),
            Err(_) => None,
        }
    }

    pub fn from_be_bytes(input: &[u8; 32]) -> Self {
        Self(ruint::aliases::U256::from_be_bytes::<32>(*input))
    }

    /// Overwrites `self` with the big-endian integer
    #[inline(always)]
    pub fn assign_from_be_bytes(&mut self, input: &[u8; 32]) {
        *self = Self::from_be_bytes(input);
    }

    pub fn from_le_bytes(input: &[u8; 32]) -> Self {
        Self(ruint::aliases::U256::from_le_bytes::<32>(*input))
    }

    pub fn to_le_bytes(&self) -> [u8; 32] {
        self.0.to_le_bytes()
    }

    pub fn to_be_bytes(&self) -> [u8; 32] {
        self.0.to_be_bytes()
    }

    /// Writes the big-endian bytes of the value into `dst`; `self` is left byte-reversed.
    #[inline(always)]
    pub fn bytereverse_and_write_le(&mut self, dst: &mut [u8; 32]) {
        self.bytereverse();
        dst.copy_from_slice(&self.to_le_bytes());
    }

    pub fn write_be_bytes_into(&self, dst: &mut [u8; 32]) {
        let limbs = self.0.as_limbs();
        let (chunk0, rest) = dst.split_at_mut(8);
        let (chunk1, rest) = rest.split_at_mut(8);
        let (chunk2, chunk3) = rest.split_at_mut(8);
        chunk0.copy_from_slice(&limbs[3].to_be_bytes());
        chunk1.copy_from_slice(&limbs[2].to_be_bytes());
        chunk2.copy_from_slice(&limbs[1].to_be_bytes());
        chunk3.copy_from_slice(&limbs[0].to_be_bytes());
    }

    pub fn bit_len(&self) -> usize {
        self.0.bit_len()
    }

    pub fn leading_zeros(&self) -> usize {
        self.0.leading_zeros()
    }

    #[inline(always)]
    /// # Safety
    /// `into` must be 32 byte aligned and point to 32 bytes of accessible memory
    pub unsafe fn write_zero_into_ptr(into: *mut Self) {
        unsafe {
            into.write(Self::ZERO);
        }
    }

    #[inline(always)]
    /// # Safety
    /// `into` must be 32 byte aligned and point to 32 bytes of accessible memory
    pub unsafe fn write_one_into_ptr(into: *mut Self) {
        unsafe {
            into.write(Self::ONE);
        }
    }

    #[inline(always)]
    /// # Safety
    /// `into` must be 32 byte aligned and point to 32 bytes of accessible memory
    pub unsafe fn write_u64_into_ptr(into: *mut Self, value: u64) {
        unsafe {
            into.write(Self(ruint::aliases::U256::from(value)));
        }
    }

    pub fn byte(&self, byte_idx: usize) -> u8 {
        self.0.byte(byte_idx)
    }

    pub fn bit(&self, bit_idx: usize) -> bool {
        self.0.bit(bit_idx)
    }

    pub fn as_le_bytes_ref(&self) -> &[u8; 32] {
        unsafe { core::mem::transmute(self.0.as_limbs()) }
    }

    pub fn add_mod(a: &mut Self, b: &mut Self, modulus_or_result: &mut Self) {
        modulus_or_result.0 = ruint::aliases::U256::add_mod(a.0, b.0, modulus_or_result.0);
    }

    pub fn mul_mod(a: &mut Self, b: &mut Self, modulus_or_result: &mut Self) {
        if modulus_or_result.is_zero() {
            return;
        }

        let mut product = [0u64; 8];
        let _ = ruint::algorithms::addmul(&mut product, a.as_limbs(), b.as_limbs());

        // `ruint::algorithms::div` divides `product` by the divisor in-place:
        // it writes the quotient into `product` and the remainder into the
        // divisor (`modulus_or_result`). The remainder is the MULMOD result.
        ruint::algorithms::div(&mut product, modulus_or_result.as_limbs_mut());
    }

    pub fn pow(base: &Self, exp: &Self, dst: &mut Self) {
        dst.0 = base.0.pow(exp.0);
    }

    pub fn byte_len(&self) -> usize {
        self.0.byte_len()
    }

    pub fn checked_add(&self, rhs: &Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }

    pub fn checked_sub(&self, rhs: &Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }

    pub fn checked_mul(&self, rhs: &Self) -> Option<Self> {
        self.0.checked_mul(rhs.0).map(Self)
    }

    #[inline(always)]
    pub fn arithmetic_shr_assign(&mut self, shift: usize) {
        self.0 = self.0.arithmetic_shr(shift);
    }
}

crate::conversions::impl_conversions!(U256);

impl From<ruint::aliases::U256> for U256 {
    #[inline(always)]
    fn from(value: ruint::aliases::U256) -> Self {
        Self(value)
    }
}

impl From<u64> for U256 {
    #[inline(always)]
    fn from(value: u64) -> Self {
        let mut result = Self::zero();
        result.as_limbs_mut()[0] = value;

        result
    }
}

impl From<u32> for U256 {
    #[inline(always)]
    fn from(value: u32) -> Self {
        let mut result = Self::zero();
        result.as_limbs_mut()[0] = value as u64;

        result
    }
}

impl From<u128> for U256 {
    #[inline(always)]
    fn from(value: u128) -> Self {
        let mut result = Self::zero();
        result.as_limbs_mut()[0] = value as u64;
        result.as_limbs_mut()[1] = (value >> 64) as u64;

        result
    }
}

impl From<U256> for ruint::aliases::U256 {
    fn from(value: U256) -> Self {
        value.0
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
        self.0.add_assign(&rhs.0);
    }
}

impl<'a> SubAssign<&'a U256> for U256 {
    #[inline(always)]
    fn sub_assign(&mut self, rhs: &'a U256) {
        self.0.sub_assign(&rhs.0);
    }
}

impl<'a> BitXorAssign<&'a U256> for U256 {
    #[inline(always)]
    fn bitxor_assign(&mut self, rhs: &'a U256) {
        self.0.bitxor_assign(&rhs.0);
    }
}

impl<'a> BitAndAssign<&'a U256> for U256 {
    #[inline(always)]
    fn bitand_assign(&mut self, rhs: &'a U256) {
        self.0.bitand_assign(&rhs.0);
    }
}

impl<'a> BitOrAssign<&'a U256> for U256 {
    #[inline(always)]
    fn bitor_assign(&mut self, rhs: &'a U256) {
        self.0.bitor_assign(&rhs.0);
    }
}

impl ShrAssign<u32> for U256 {
    #[inline(always)]
    fn shr_assign(&mut self, rhs: u32) {
        self.0.shr_assign(rhs);
    }
}

impl ShlAssign<u32> for U256 {
    #[inline(always)]
    fn shl_assign(&mut self, rhs: u32) {
        self.0.shl_assign(rhs);
    }
}
