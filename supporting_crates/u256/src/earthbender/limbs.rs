//! The limb arithmetic under [`super::U256`].
//!
//! With `cfg(earthbender_carry_ops)` (the RV64 machine of Earthbender) a limb of a sum or of a
//! difference is one instruction and the 512-bit product is a routine on them: both are
//! airbender-crypto's (`limb_carry`), which has the instructions under its fields too. Without
//! the cfg the same functions are `ruint`'s, so that the type builds and is tested on a host;
//! the instructions themselves run on the guest only.

#[cfg(earthbender_carry_ops)]
use crypto::limb_carry;
#[cfg(not(earthbender_carry_ops))]
use ruint::aliases::U256 as Ruint;

/// `a + b` modulo `2^256`, and whether it carried
#[inline(always)]
pub(super) fn add(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
    #[cfg(earthbender_carry_ops)]
    {
        limb_carry::add(*a, b)
    }
    #[cfg(not(earthbender_carry_ops))]
    {
        let (sum, carry) = Ruint::from_limbs(*a).overflowing_add(Ruint::from_limbs(*b));
        (sum.into_limbs(), carry)
    }
}

/// `a - b` modulo `2^256`, and whether it borrowed
#[inline(always)]
pub(super) fn sub(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
    #[cfg(earthbender_carry_ops)]
    {
        limb_carry::sub(*a, b)
    }
    #[cfg(not(earthbender_carry_ops))]
    {
        let (difference, borrow) = Ruint::from_limbs(*a).overflowing_sub(Ruint::from_limbs(*b));
        (difference.into_limbs(), borrow)
    }
}

/// `a + b` modulo `2^256`
#[inline(always)]
pub(super) fn wrapping_add(a: &[u64; 4], b: &[u64; 4]) -> [u64; 4] {
    #[cfg(earthbender_carry_ops)]
    {
        limb_carry::wrapping_add(*a, b)
    }
    #[cfg(not(earthbender_carry_ops))]
    {
        Ruint::from_limbs(*a)
            .wrapping_add(Ruint::from_limbs(*b))
            .into_limbs()
    }
}

/// `a - b` modulo `2^256`
#[inline(always)]
pub(super) fn wrapping_sub(a: &[u64; 4], b: &[u64; 4]) -> [u64; 4] {
    #[cfg(earthbender_carry_ops)]
    {
        limb_carry::wrapping_sub(*a, b)
    }
    #[cfg(not(earthbender_carry_ops))]
    {
        Ruint::from_limbs(*a)
            .wrapping_sub(Ruint::from_limbs(*b))
            .into_limbs()
    }
}

/// Whether `a < b`: the borrow of `a - b`
#[inline(always)]
pub(super) fn lt(a: &[u64; 4], b: &[u64; 4]) -> bool {
    sub(a, b).1
}

/// Low four limbs of a × b. Each low half starts at i+j, each high half at i+j+1.
#[inline(always)]
pub(super) fn wrapping_mul(a: &[u64; 4], b: &[u64; 4]) -> [u64; 4] {
    #[cfg(earthbender_carry_ops)]
    {
        let (z0, z1, z2, z3): (u64, u64, u64, u64);
        // SAFETY: register only. Each shifted row starts a fresh carry chain and
        // discards overflow past limb three. MUL and MULHU preserve the carry.
        unsafe {
            core::arch::asm!(
                "mul {z1}, {a0}, {b1}",
                "mul {z2}, {a0}, {b2}",
                "mul {z3}, {a0}, {z3}",
                "mulhu {t}, {a0}, {b0}",
                ".insn r 0x2b, 2, 0, {z1}, {z1}, {t}",
                "mulhu {t}, {a0}, {b1}",
                ".insn r 0x2b, 2, 1, {z2}, {z2}, {t}",
                "mulhu {t}, {a0}, {b2}",
                ".insn r 0x2b, 2, 1, {z3}, {z3}, {t}",
                "mul {a0}, {a0}, {b0}",

                "mul {t}, {a1}, {b0}",
                ".insn r 0x2b, 2, 0, {z1}, {z1}, {t}",
                "mul {t}, {a1}, {b1}",
                ".insn r 0x2b, 2, 1, {z2}, {z2}, {t}",
                "mul {t}, {a1}, {b2}",
                ".insn r 0x2b, 2, 1, {z3}, {z3}, {t}",
                "mulhu {t}, {a1}, {b0}",
                ".insn r 0x2b, 2, 0, {z2}, {z2}, {t}",
                "mulhu {t}, {a1}, {b1}",
                ".insn r 0x2b, 2, 1, {z3}, {z3}, {t}",

                "mul {t}, {a2}, {b0}",
                ".insn r 0x2b, 2, 0, {z2}, {z2}, {t}",
                "mul {t}, {a2}, {b1}",
                ".insn r 0x2b, 2, 1, {z3}, {z3}, {t}",
                "mulhu {t}, {a2}, {b0}",
                "add {z3}, {z3}, {t}",
                "mul {t}, {a3}, {b0}",
                "add {z3}, {z3}, {t}",
                a0 = inout(reg) a[0] => z0,
                a1 = in(reg) a[1], a2 = in(reg) a[2], a3 = in(reg) a[3],
                b0 = in(reg) b[0], b1 = in(reg) b[1], b2 = in(reg) b[2],
                z3 = inout(reg) b[3] => z3,
                z1 = out(reg) z1, z2 = out(reg) z2, t = out(reg) _,
                options(pure, nomem, nostack)
            );
        }
        [z0, z1, z2, z3]
    }
    #[cfg(not(earthbender_carry_ops))]
    {
        Ruint::from_limbs(*a)
            .wrapping_mul(Ruint::from_limbs(*b))
            .into_limbs()
    }
}

/// `a b` written to `product`, the low half first
#[inline(always)]
pub(super) fn widening_mul_into(
    product: &mut core::mem::MaybeUninit<[u64; 8]>,
    a: &[u64; 4],
    b: &[u64; 4],
) {
    #[cfg(earthbender_carry_ops)]
    // SAFETY: the routine reads four limbs at each operand and writes all eight limbs of the
    // product, which is exclusively borrowed and so outside both operands
    unsafe {
        limb_carry::bp_limb_product4(product.as_mut_ptr().cast(), a.as_ptr(), b.as_ptr());
    }
    #[cfg(not(earthbender_carry_ops))]
    {
        let wide: ruint::aliases::U512 = Ruint::from_limbs(*a).widening_mul(Ruint::from_limbs(*b));
        product.write(wide.into_limbs());
    }
}

/// The product of the two halves of `pair`, written over them, the low half first
#[inline(always)]
pub(super) fn widening_mul_in_place(pair: &mut [u64; 8]) {
    #[cfg(earthbender_carry_ops)]
    // SAFETY: eight readable and writable limbs. The routine allows the product over its
    // factors when they are adjacent like this (see its declaration): it reads the second
    // factor whole before it writes anything, and a limb of the first before it writes the
    // limb of the product at that index.
    unsafe {
        let limbs = pair.as_mut_ptr();
        limb_carry::bp_limb_product4(limbs, limbs, limbs.add(4));
    }
    #[cfg(not(earthbender_carry_ops))]
    {
        let a: [u64; 4] = core::array::from_fn(|i| pair[i]);
        let b: [u64; 4] = core::array::from_fn(|i| pair[4 + i]);
        *pair = widening_mul(&a, &b);
    }
}

/// `a b`, the low half first
#[inline(always)]
pub(super) fn widening_mul(a: &[u64; 4], b: &[u64; 4]) -> [u64; 8] {
    let mut product = core::mem::MaybeUninit::<[u64; 8]>::uninit();
    widening_mul_into(&mut product, a, b);
    // SAFETY: `widening_mul_into` wrote all eight limbs
    unsafe { product.assume_init() }
}
