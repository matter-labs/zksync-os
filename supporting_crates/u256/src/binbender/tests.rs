//! The integer against the `ruint` one (`crate::naive`), operation by operation.
//!
//! On a host the limb arithmetic under both is `ruint`'s (see `limbs`), so for the sums and
//! products this checks the wiring, and for everything written here on the limbs (comparisons,
//! predicates, byte order, conversions) the code itself. The carry instructions run on the
//! guest only.

use proptest::prelude::*;

/// Limbs with the edges often, so that equal limbs, carries and borrows run through
fn limb() -> impl Strategy<Value = u64> {
    prop_oneof![Just(0u64), Just(1u64), Just(u64::MAX), any::<u64>()]
}

fn value() -> impl Strategy<Value = [u64; 4]> {
    [limb(), limb(), limb(), limb()]
}

/// Evaluates `$body` once for each type, named `T` in it, with the arguments made of the same
/// limbs, and requires the two results (which must not be of type `T`) to be equal
macro_rules! same {
    (|| $body:expr) => {
        same!(| | $body)
    };
    (|$($arg:ident),*| $body:expr) => {{
        let ours = {
            #[allow(dead_code)]
            type T = super::U256;
            $(#[allow(unused_mut)] let mut $arg = T::from_limbs($arg);)*
            $body
        };
        let reference = {
            #[allow(dead_code)]
            type T = crate::naive::U256;
            $(#[allow(unused_mut)] let mut $arg = T::from_limbs($arg);)*
            $body
        };
        prop_assert_eq!(ours, reference);
    }};
}

#[test]
fn constants() {
    assert_eq!(
        super::U256::ZERO.as_limbs(),
        crate::naive::U256::ZERO.as_limbs()
    );
    assert_eq!(
        super::U256::ONE.as_limbs(),
        crate::naive::U256::ONE.as_limbs()
    );
    assert_eq!(super::U256::BYTES, crate::naive::U256::BYTES);
    assert_eq!(
        core::mem::size_of::<super::U256>(),
        core::mem::size_of::<crate::naive::U256>()
    );
    assert_eq!(
        core::mem::align_of::<super::U256>(),
        core::mem::align_of::<crate::naive::U256>()
    );
    assert!(super::U256::zero().is_zero() && super::U256::one().is_one());
    assert!(super::U256::default().is_zero());
}

proptest! {
    #[test]
    fn sums_and_differences(x in value(), y in value(), flag: bool) {
        same!(|x, y| { let of = x.overflowing_add_assign(&y); (*x.as_limbs(), of) });
        same!(|x, y| { let (r, of) = x.overflowing_add(y); (*r.as_limbs(), of) });
        same!(|x, y| { let of = x.overflowing_sub_assign(&y); (*x.as_limbs(), of) });
        same!(|x, y| { let (r, of) = x.overflowing_sub(y); (*r.as_limbs(), of) });
        same!(|x, y| { let of = x.overflowing_sub_assign_reversed(&y); (*x.as_limbs(), of) });
        same!(|x, y| {
            let of = x.overflowing_add_assign_with_carry_propagation(&y, flag);
            (*x.as_limbs(), of)
        });
        same!(|x, y| {
            let of = x.overflowing_sub_assign_with_borrow_propagation(&y, flag);
            (*x.as_limbs(), of)
        });
        same!(|x, y| x.checked_add(&y).map(|r| *r.as_limbs()));
        same!(|x, y| x.checked_sub(&y).map(|r| *r.as_limbs()));
        same!(|x, y| { x += &y; *x.as_limbs() });
        same!(|x, y| { x -= &y; *x.as_limbs() });
    }

    #[test]
    fn products(x in value(), y in value()) {
        same!(|x, y| { x.wrapping_mul_assign(&y); *x.as_limbs() });
        same!(|x, y| { x.high_mul_assign(&y); *x.as_limbs() });
        same!(|x, y| {
            let mut high = T::ZERO;
            x.widening_mul_assign_into(&mut high, &y);
            (*x.as_limbs(), *high.as_limbs())
        });
        same!(|x, y| { let of = x.mul_low_assign_overflows(&y); (*x.as_limbs(), of) });
        same!(|x, y| { let high = x.widening_mul_assign(&y); (*x.as_limbs(), *high.as_limbs()) });
        same!(|x, y| x.checked_mul(&y).map(|r| *r.as_limbs()));
    }

    #[test]
    fn divisions_and_modular(x in value(), y in value(), m in value()) {
        if y != [0; 4] {
            same!(|x, y| { T::div_rem(&mut x, &mut y); (*x.as_limbs(), *y.as_limbs()) });
            same!(|x, y| { T::div_ceil(&mut x, &y); *x.as_limbs() });
        }
        same!(|x, y, m| { T::add_mod(&mut x, &mut y, &mut m); *m.as_limbs() });
        same!(|x, y, m| { T::mul_mod(&mut x, &mut y, &mut m); *m.as_limbs() });
        same!(|x, y| { let mut r = T::ZERO; T::pow(&x, &y, &mut r); *r.as_limbs() });
    }

    #[test]
    fn comparisons(x in value(), y in value()) {
        same!(|x, y| (x == y, x != y, x < y, x > y, x <= y, x >= y, x.cmp(&y), x.partial_cmp(&y)));
        // equal operands, and operands that differ in one limb only
        same!(|x| {
            let y = x.clone();
            (x == y, x < y, x > y, x <= y, x >= y, x.cmp(&y))
        });
        for i in 0..4 {
            let mut z = x;
            z[i] = y[i];
            same!(|x, z| (x == z, x < z, x > z, x <= z, x >= z, x.cmp(&z)));
        }
        same!(|x| (x.is_zero(), x.is_one(), x.is_max()));
    }

    #[test]
    fn predicates_at_the_edges(i in 0usize..4, limb in limb()) {
        for base in [[0u64; 4], [1, 0, 0, 0], [u64::MAX; 4]] {
            let mut x = base;
            x[i] = limb;
            same!(|x| (x.is_zero(), x.is_one(), x.is_max()));
        }
    }

    #[test]
    fn bitwise_and_shifts(x in value(), y in value(), s: u32, small in 0u32..300) {
        same!(|x, y| { x ^= &y; *x.as_limbs() });
        same!(|x, y| { x &= &y; *x.as_limbs() });
        same!(|x, y| { x |= &y; *x.as_limbs() });
        same!(|x| { x.not_mut(); *x.as_limbs() });
        for shift in [s, small] {
            same!(|x| { x >>= shift; *x.as_limbs() });
            same!(|x| { x <<= shift; *x.as_limbs() });
            same!(|x| { x.arithmetic_shr_assign(shift as usize); *x.as_limbs() });
        }
    }

    #[test]
    fn bytes(bytes: [u8; 32], x in value(), bit_idx in 0usize..300) {
        same!(|| *T::from_be_bytes(&bytes).as_limbs());
        same!(|| *T::from_le_bytes(&bytes).as_limbs());
        same!(|| T::try_from_be_slice(&bytes).map(|r| *r.as_limbs()));
        same!(|| T::try_from_be_slice(&bytes[1..]).map(|r| *r.as_limbs()));
        same!(|x| (x.to_be_bytes(), x.to_le_bytes(), *x.as_le_bytes_ref()));
        same!(|x| { x.bytereverse(); *x.as_limbs() });
        same!(|x| { let mut out = [0u8; 32]; x.write_be_bytes_into(&mut out); out });
        same!(|x| {
            let mut out = [0u8; 32];
            x.bytereverse_and_write_le(&mut out);
            (out, *x.as_limbs())
        });
        same!(|x| (x.bit_len(), x.leading_zeros(), x.byte_len(), x.bit(bit_idx)));
        for byte_idx in 0..32 {
            same!(|x| x.byte(byte_idx));
        }
        same!(|x| format!("{x} {x:?} {x:x}"));
    }

    /// The functions on slots and byte strings, at every alignment of the byte string
    #[test]
    fn slots(bytes: [u8; 32], x in value(), garbage in value()) {
        #[repr(align(32))]
        struct Scratch([u8; 64]);

        for offset in 0..8 {
            let mut buffer = Scratch([0x5A; 64]);
            buffer.0[offset..][..32].copy_from_slice(&bytes);
            let input: &[u8; 32] = buffer.0[offset..][..32].try_into().unwrap();

            same!(|garbage| { garbage.assign_from_be_bytes(input); *garbage.as_limbs() });
            same!(|garbage| {
                // SAFETY: 32 readable bytes and an aligned slot, which do not overlap
                unsafe { T::write_be_bytes_into_slot(input.as_ptr(), &mut garbage) };
                *garbage.as_limbs()
            });
            same!(|garbage| {
                // SAFETY: 32 readable bytes and an aligned slot
                unsafe { T::copy_bytes_into_slot(input.as_ptr(), &mut garbage) };
                *garbage.as_limbs()
            });
            same!(|x| {
                let mut out = Scratch([0x5A; 64]);
                // SAFETY: an aligned slot and 32 writable bytes, which do not overlap
                unsafe { T::write_slot_as_be_bytes(&mut x, out.0[offset..].as_mut_ptr()) };
                (out.0, *x.as_limbs())
            });
            same!(|x| {
                let mut out = Scratch([0x5A; 64]);
                // SAFETY: an aligned slot and 32 writable bytes
                unsafe { T::copy_slot_to_bytes(&x, out.0[offset..].as_mut_ptr()) };
                out.0
            });
            same!(|x| {
                let mut out = Scratch([0x5A; 64]);
                let window: &mut [u8; 32] = (&mut out.0[offset..][..32]).try_into().unwrap();
                x.write_be_bytes_into(window);
                out.0
            });
        }
    }

    #[test]
    fn widening_product_in_its_own_slot(x in value(), y in value()) {
        same!(|x, y| {
            let mut product = core::mem::MaybeUninit::uninit();
            let [low, high] = T::widening_mul_into(&x, &y, &mut product);
            let mut expected_high = x.clone();
            let mut expected_low = x.clone();
            expected_low.widening_mul_assign_into(&mut expected_high, &y);
            assert_eq!((low.as_limbs(), high.as_limbs()), (expected_low.as_limbs(), expected_high.as_limbs()));
            (*low.as_limbs(), *high.as_limbs(), *x.as_limbs(), *y.as_limbs())
        });
    }

    #[test]
    fn widening_product_over_its_factors(x in value(), y in value()) {
        same!(|x, y| {
            let mut expected_high = x.clone();
            let mut expected_low = x.clone();
            expected_low.widening_mul_assign_into(&mut expected_high, &y);
            let mut pair = [x, y];
            T::widening_mul_in_place(&mut pair);
            assert_eq!(
                (pair[0].as_limbs(), pair[1].as_limbs()),
                (expected_low.as_limbs(), expected_high.as_limbs())
            );
            (*pair[0].as_limbs(), *pair[1].as_limbs())
        });
    }

    #[test]
    fn pointers(x in value(), y in value(), word: u64) {
        same!(|x, y| {
            // SAFETY: valid, aligned and initialized
            unsafe { T::write_into_ptr(&mut y, &x) };
            *y.as_limbs()
        });
        same!(|x, y| {
            // SAFETY: valid, aligned and initialized
            unsafe { T::write_into_ptr_unchecked(&mut y, &x) };
            *y.as_limbs()
        });
        same!(|x, y| {
            // SAFETY: valid, aligned and initialized
            unsafe { T::swap_in_place(&mut x, &mut y) };
            (*x.as_limbs(), *y.as_limbs())
        });
        same!(|x| {
            // SAFETY: valid, aligned and initialized
            unsafe { T::bytereverse_in_place(&mut x) };
            *x.as_limbs()
        });
        same!(|x, y| {
            // SAFETY: valid and aligned
            unsafe {
                T::write_zero_into_ptr(&mut x);
                T::write_one_into_ptr(&mut y);
            }
            (*x.as_limbs(), *y.as_limbs())
        });
        same!(|x, y| {
            T::write_zero(&mut x);
            T::write_one(&mut y);
            (*x.as_limbs(), *y.as_limbs())
        });
        same!(|x| {
            // SAFETY: valid and aligned
            unsafe { T::write_u64_into_ptr(&mut x, word) };
            *x.as_limbs()
        });
        same!(|x| {
            let mut y = T::ONE;
            y.clone_from(&x);
            (*x.clone().as_limbs(), *y.as_limbs())
        });
    }

    #[test]
    fn conversions(x in value(), word: u64, wide: u128) {
        same!(|| (*T::from(word).as_limbs(), *T::from(word as u32).as_limbs(), *T::from(wide).as_limbs()));
        same!(|x| {
            let as_ruint: ruint::aliases::U256 = x.clone().into();
            (as_ruint, *T::from(as_ruint).as_limbs())
        });
        same!(|x| (
            TryInto::<usize>::try_into(x.clone()).ok(),
            TryInto::<u64>::try_into(x.clone()).ok(),
            x.try_to_u32(),
            x.try_to_u64(),
            x.try_to_usize(),
            x.try_to_usize_capped::<1000>(),
            x.to_u64_saturated(),
            x.to_usize_saturated(),
            *x.to_b160().as_limbs(),
            *T::from_b160(x.to_b160()).as_limbs(),
        ));
        // small values, which the conversions accept
        let small = [word, 0, 0, 0];
        same!(|small| (
            TryInto::<usize>::try_into(small.clone()).ok(),
            TryInto::<u64>::try_into(small.clone()).ok(),
            small.try_to_u32(),
            small.try_to_usize_capped::<1000>(),
        ));
    }

    #[test]
    fn hashes_follow_equality(x in value(), y in value()) {
        use core::hash::{Hash, Hasher};
        let hash = |limbs: [u64; 4]| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            super::U256::from_limbs(limbs).hash(&mut hasher);
            hasher.finish()
        };
        prop_assert_eq!(hash(x), hash(x));
        prop_assert_eq!(x == y, hash(x) == hash(y));
    }
}

#[test]
#[should_panic]
fn div_rem_by_zero_panics() {
    let mut x = super::U256::one();
    let mut y = super::U256::zero();

    super::U256::div_rem(&mut x, &mut y);
}

#[test]
#[should_panic]
fn div_ceil_by_zero_panics() {
    let mut x = super::U256::one();
    let y = super::U256::zero();

    super::U256::div_ceil(&mut x, &y);
}

#[test]
#[should_panic]
fn byte_panics_out_of_bounds() {
    let _ = super::U256::one().byte(32);
}
