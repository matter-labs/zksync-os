use core::mem::MaybeUninit;
use u256::U256;
use zk_ee::oracle::memory_io::{MemoryOracle, OracleQuery};
use zk_ee::oracle::query_ids::{
    U256_DIV_REM_ADVICE_QUERY_ID, U256_WIDE_DIV_REM_ADVICE_QUERY_ID,
    U256_WIDE_DIV_REM_SIZED_ADVICE_QUERY_ID,
};
use zk_ee::oracle::IOOracle;
use zk_ee::system::base_system_functions::{
    AddModNonZeroModulusExt, DivNonZeroDivisorExt, DivRemExt, MulModNonZeroModulusExt,
    RemNonZeroDivisorExt, WideDivRemExt,
};

/// Lives in memory (not in a register) so its address can be handed to the oracle
/// as the high half of a 257-bit dividend.
static ONE: U256 = U256::ONE;
static ZERO: U256 = U256::ZERO;

/// Advice for `dividend / divisor` (256-bit operands, passed by address): the quotient.
pub struct U256DivRemAdviceQuery;

impl OracleQuery for U256DivRemAdviceQuery {
    const QUERY_ID: u32 = U256_DIV_REM_ADVICE_QUERY_ID;
    /// `(dividend, divisor)`
    type Input = (U256, U256);
    type Output = U256;
}

/// Advice for `(dividend_hi * 2^256 + dividend_lo) / divisor` (operands passed by address): the low and
/// the high halves of the quotient.
pub struct U256WideDivRemAdviceQuery;

impl OracleQuery for U256WideDivRemAdviceQuery {
    const QUERY_ID: u32 = U256_WIDE_DIV_REM_ADVICE_QUERY_ID;
    /// `(dividend_lo, dividend_hi, divisor)`
    type Input = (U256, U256, U256);
    type Output = (U256, U256);
}

/// Advice for `(dividend_hi * 2^256 + dividend_lo) / divisor` in as many words as the quotient
/// has. The answer starts with one word for the length: zero, then the quotient as one `U256`; or
/// anything else, then its low and its high halves. The quotient has one word exactly when
/// `dividend_hi < divisor`.
///
/// The operands are one block at one address, the divisor first: the layout of MULMOD's operands
/// on the EVM stack once the product is formed over the two factors.
///
/// The length of the answer is not known before its first word, so this is not an
/// [`OracleQuery`]: the querier sends the block and reads that word with [`Self::ask`], then
/// reads the one or two words it announces, and ends the query.
pub struct U256WideDivRemSizedAdviceQuery;

impl U256WideDivRemSizedAdviceQuery {
    pub const QUERY_ID: u32 = U256_WIDE_DIV_REM_SIZED_ADVICE_QUERY_ID;

    /// Sends the query for the block `[divisor, dividend_lo, dividend_hi]` and reads the first word
    /// of the answer: whether the quotient that follows has two words.
    #[inline(always)]
    pub fn ask<O: MemoryOracle>(oracle: &mut O, block: &[U256; 3]) -> bool {
        oracle
            .send_continuous(Self::QUERY_ID, block)
            .and_then(|()| oracle.read_short::<bool>())
            .expect("sized wide_div_rem oracle query failed")
    }

    /// Reads a quotient of one word and ends the query.
    #[inline(always)]
    pub fn one_word<'a, O: MemoryOracle>(
        oracle: &mut O,
        quotient: &'a mut MaybeUninit<U256>,
    ) -> &'a mut U256 {
        let quotient = oracle.init(quotient);
        let finished = oracle.finish_query();
        finished
            .and(quotient)
            .expect("sized wide_div_rem oracle query failed")
    }

    /// Reads a quotient of two words, the low one first, and ends the query.
    #[inline(always)]
    pub fn two_words<O: MemoryOracle>(oracle: &mut O) -> (U256, U256) {
        let mut low = MaybeUninit::<U256>::uninit();
        let mut high = MaybeUninit::<U256>::uninit();
        let quotient = oracle
            .init_composite((&mut low, &mut high))
            .map(|(low, high)| (low.clone(), high.clone()));
        let finished = oracle.finish_query();
        finished
            .and(quotient)
            .expect("sized wide_div_rem oracle query failed")
    }
}

/// Verifies a div_rem hint. On success, `dividend` is modified in-place to
/// hold the remainder. Caller must save q_limbs before calling.
#[must_use]
pub fn verify_div_rem_hint(dividend: &mut U256, divisor: &U256, q: &U256) -> bool {
    // q * divisor must fit in 256 bits
    let mut qd = q.clone();
    if qd.mul_low_assign_overflows(divisor) {
        return false;
    }

    // r = dividend - q * divisor (in-place, avoids clone)
    let borrow = dividend.overflowing_sub_assign(&qd);
    if borrow {
        return false;
    }

    is_less_than(dividend, divisor)
}

/// `a < b` as one subtraction on a scratch copy (a full `Ord::cmp` also tests for
/// equality).
#[inline(always)]
fn is_less_than(a: &U256, b: &U256) -> bool {
    let mut scratch = a.clone();
    scratch.overflowing_sub_assign(b)
}

/// Verifies a wide div_rem hint. On success, `dividend_lo` is modified in-place
/// to hold the remainder. `dividend_hi` is also modified.
#[must_use]
pub fn verify_wide_div_rem_hint(
    dividend_lo: &mut U256,
    dividend_hi: &mut U256,
    divisor: &U256,
    q_lo: &U256,
    q_hi: &U256,
) -> bool {
    // Compute q * divisor as 512-bit
    let mut qd_lo = q_lo.clone();
    let mut qd_mid = q_lo.clone();
    qd_lo.widening_mul_assign_into(&mut qd_mid, divisor);

    let mut qd_hi_lo = q_hi.clone();
    let mut qd_hi_hi = q_hi.clone();
    qd_hi_lo.widening_mul_assign_into(&mut qd_hi_hi, divisor);

    // Accumulate into (qd_lo, qd_mid) — the 512-bit product q*d
    let c1 = qd_mid.overflowing_add_assign(&qd_hi_lo);
    if c1 || !qd_hi_hi.is_zero() {
        return false;
    }

    // Compute r = dividend - q*d in-place (512-bit subtraction)
    let borrow_lo = dividend_lo.overflowing_sub_assign(&qd_lo);
    let borrow_mid = dividend_hi.overflowing_sub_assign(&qd_mid);
    let borrow_final = if borrow_lo {
        dividend_hi.overflowing_sub_assign(&U256::one())
    } else {
        false
    };

    // r must be non-negative (no borrow) and fit in 256 bits (r_hi == 0)
    if (borrow_mid | borrow_final) || !dividend_hi.is_zero() {
        return false;
    }

    *dividend_lo < *divisor
}

/// Asks the oracle for `dividend / divisor` (256-bit operands).
#[inline(always)]
fn query_div_rem_hint<O: IOOracle>(dividend: &U256, divisor: &U256, oracle: &mut O) -> U256 {
    U256DivRemAdviceQuery::get(oracle, (dividend, divisor)).expect("div_rem oracle query failed")
}

/// Asks the oracle for `(dividend_hi * 2^256 + dividend_lo) / divisor`; the answer is the quotient, low
/// half first.
#[inline(always)]
pub(crate) fn query_wide_div_rem_hint<O: IOOracle>(
    dividend_lo: &U256,
    dividend_hi: &U256,
    divisor: &U256,
    oracle: &mut O,
) -> (U256, U256) {
    U256WideDivRemAdviceQuery::get(oracle, (dividend_lo, dividend_hi, divisor))
        .expect("wide_div_rem oracle query failed")
}

/// Reduces `dividend` to `dividend mod divisor` in place with an advised quotient
/// and returns the verified quotient. The caller has ruled out a zero divisor.
#[inline(always)]
fn reduce_with_advice<O: IOOracle>(dividend: &mut U256, divisor: &U256, oracle: &mut O) -> U256 {
    debug_assert!(!divisor.is_zero());
    let q = query_div_rem_hint(dividend, divisor, oracle);
    assert!(
        verify_div_rem_hint(dividend, divisor, &q),
        "div_rem hint: wrong quotient"
    );
    q
}

pub struct DivNonZeroDivisorImpl<const USE_ADVICE: bool>;
pub struct RemNonZeroDivisorImpl<const USE_ADVICE: bool>;
pub struct AddModNonZeroModulusImpl<const USE_ADVICE: bool>;

impl<const USE_ADVICE: bool> DivNonZeroDivisorExt for DivNonZeroDivisorImpl<USE_ADVICE> {
    fn execute<O: IOOracle>(dividend: &mut U256, divisor: &mut U256, oracle: &mut O) {
        debug_assert!(!divisor.is_zero());
        if USE_ADVICE {
            let q = reduce_with_advice(dividend, divisor, oracle);
            // SAFETY: the divisor slot is a distinct, aligned, initialized U256
            unsafe { U256::write_into_ptr_unchecked(divisor as *mut U256, &q) };
        } else {
            U256::div_rem(dividend, divisor);
            // SAFETY: the two slots are distinct, aligned, initialized U256s
            unsafe { U256::write_into_ptr_unchecked(divisor as *mut U256, dividend) };
        }
    }
}

impl<const USE_ADVICE: bool> RemNonZeroDivisorExt for RemNonZeroDivisorImpl<USE_ADVICE> {
    fn execute<O: IOOracle>(dividend: &mut U256, divisor: &mut U256, oracle: &mut O) {
        debug_assert!(!divisor.is_zero());
        if USE_ADVICE {
            let _q = reduce_with_advice(dividend, divisor, oracle);
            // SAFETY: the two slots are distinct, aligned, initialized U256s
            unsafe { U256::write_into_ptr_unchecked(divisor as *mut U256, dividend) };
        } else {
            U256::div_rem(dividend, divisor);
        }
    }
}

impl<const USE_ADVICE: bool> AddModNonZeroModulusExt for AddModNonZeroModulusImpl<USE_ADVICE> {
    fn execute<O: IOOracle>(a: &mut U256, b: &U256, modulus: &mut U256, oracle: &mut O) {
        debug_assert!(!modulus.is_zero());
        if USE_ADVICE {
            u256_addmod_nonzero_modulus_with_advice(a, b, modulus, oracle)
        } else {
            let carry = a.overflowing_add_assign(b);
            let mut hi = if carry { U256::one() } else { U256::zero() };
            u256_wide_div_rem_naive(a, &mut hi, modulus)
        }
    }
}

/// `modulus = (a + b) mod modulus`; the caller has ruled out a zero modulus. The sum
/// is formed in `a`. Reduced operands (the common case) need at most one subtraction
/// and no oracle; otherwise the quotient is advised: of the 256-bit sum when the
/// addition did not carry, of the 257-bit sum `2^256 + a` when it did.
#[inline]
fn u256_addmod_nonzero_modulus_with_advice<O: IOOracle>(
    a: &mut U256,
    b: &U256,
    modulus: &mut U256,
    oracle: &mut O,
) {
    debug_assert!(!modulus.is_zero());
    let carry = a.overflowing_add_assign(b);
    // t = sum - modulus (wrapping); a borrow means the low 256 bits of the sum are
    // below the modulus
    let mut t = a.clone();
    let borrow = t.overflowing_sub_assign(modulus);

    let result: &U256 = if !carry {
        if borrow {
            // sum < modulus
            a
        } else if is_less_than(&t, modulus) {
            // modulus <= sum < 2 * modulus
            &t
        } else {
            let _q = reduce_with_advice(a, modulus, oracle);
            a
        }
    } else if borrow && is_less_than(&t, modulus) {
        // 2^256 + a - modulus, exact since a < modulus, and already reduced
        &t
    } else if modulus.is_one() {
        // the only modulus whose 257-bit quotient does not fit in 256 bits
        &ZERO
    } else {
        // 257-bit dividend (a, 1): the quotient fits in 256 bits since modulus >= 2
        let (q_lo, q_hi) = query_wide_div_rem_hint(a, &ONE, modulus, oracle);
        assert!(q_hi.is_zero(), "addmod hint: quotient too large");
        // q * modulus = (qd_lo, qd_hi); remainder = (a, 1) - (qd_lo, qd_hi)
        let mut qd_lo = q_lo.clone();
        let mut qd_hi = q_lo;
        qd_lo.widening_mul_assign_into(&mut qd_hi, modulus);
        let borrow_lo = a.overflowing_sub_assign(&qd_lo);
        // the high word of the remainder, 1 - qd_hi - borrow_lo, must be zero
        let high_ok = if borrow_lo {
            qd_hi.is_zero()
        } else {
            qd_hi.is_one()
        };
        assert!(
            high_ok && is_less_than(a, modulus),
            "addmod hint: remainder out of range"
        );
        a
    };
    // SAFETY: the modulus slot is a distinct, aligned, initialized U256
    unsafe { U256::write_into_ptr_unchecked(modulus as *mut U256, result) };
}

pub struct DivRemImpl<const USE_ADVICE: bool>;
pub struct WideDivRemImpl<const USE_ADVICE: bool>;
pub struct MulModNonZeroModulusImpl<const USE_ADVICE: bool>;

impl<const USE_ADVICE: bool> MulModNonZeroModulusExt for MulModNonZeroModulusImpl<USE_ADVICE> {
    fn execute<O: IOOracle>(a: &mut U256, b: &U256, modulus: &mut U256, oracle: &mut O) {
        debug_assert!(!modulus.is_zero());
        if USE_ADVICE {
            // the advised routine works in one block of the three operands
            let mut slots = [modulus.clone(), b.clone(), a.clone()];
            u256_mulmod_nonzero_modulus_with_advice(&mut slots, oracle);
            // SAFETY: the modulus slot is a distinct, aligned, initialized U256
            unsafe { U256::write_into_ptr_unchecked(modulus as *mut U256, &slots[0]) };
        } else {
            // the product lands in (a, hi)
            let mut hi = a.clone();
            a.widening_mul_assign_into(&mut hi, b);
            u256_wide_div_rem_naive(a, &mut hi, modulus)
        }
    }

    fn execute_in_slots<O: IOOracle>(slots: &mut [U256; 3], oracle: &mut O) {
        debug_assert!(!slots[0].is_zero());
        if USE_ADVICE {
            u256_mulmod_nonzero_modulus_with_advice(slots, oracle)
        } else {
            let [modulus, b, a] = slots;
            Self::execute(a, b, modulus, oracle)
        }
    }
}

impl<const USE_ADVICE: bool> DivRemExt for DivRemImpl<USE_ADVICE> {
    fn execute<O: IOOracle>(
        dividend_or_quotient: &mut U256,
        divisor_or_remainder: &mut U256,
        oracle: &mut O,
    ) {
        if USE_ADVICE {
            u256_div_rem_with_advice(dividend_or_quotient, divisor_or_remainder, oracle)
        } else {
            U256::div_rem(dividend_or_quotient, divisor_or_remainder)
        }
    }
}

impl<const USE_ADVICE: bool> WideDivRemExt for WideDivRemImpl<USE_ADVICE> {
    fn execute<O: IOOracle>(
        dividend_lo: &mut U256,
        dividend_hi: &mut U256,
        divisor: &mut U256,
        oracle: &mut O,
    ) {
        if USE_ADVICE {
            u256_wide_div_rem_with_advice(dividend_lo, dividend_hi, divisor, oracle)
        } else {
            u256_wide_div_rem_naive(dividend_lo, dividend_hi, divisor)
        }
    }
}

#[inline]
pub fn u256_div_rem_with_advice<O: IOOracle>(
    dividend_or_quotient: &mut U256,
    divisor_or_remainder: &mut U256,
    oracle: &mut O,
) {
    assert!(!divisor_or_remainder.is_zero());
    let q = reduce_with_advice(dividend_or_quotient, divisor_or_remainder, oracle);
    // SAFETY: the two slots are distinct, aligned, initialized U256s
    unsafe {
        U256::write_into_ptr_unchecked(divisor_or_remainder as *mut U256, dividend_or_quotient);
        U256::write_into_ptr_unchecked(dividend_or_quotient as *mut U256, &q);
    }
}

fn u256_wide_div_rem_naive(dividend_lo: &mut U256, dividend_hi: &mut U256, divisor: &mut U256) {
    assert!(!divisor.is_zero());
    let mut dividend = [0u64; 8];
    dividend[..4].copy_from_slice(dividend_lo.as_limbs());
    dividend[4..].copy_from_slice(dividend_hi.as_limbs());
    let mut d = *divisor.as_limbs();
    ruint::algorithms::div(&mut dividend, &mut d);
    *divisor = U256::from_limbs(d);
}

#[inline]
fn u256_wide_div_rem_with_advice<O: IOOracle>(
    dividend_lo: &mut U256,
    dividend_hi: &mut U256,
    divisor: &mut U256,
    oracle: &mut O,
) {
    assert!(!divisor.is_zero());

    let (q_lo, q_hi) = query_wide_div_rem_hint(dividend_lo, dividend_hi, divisor, oracle);

    // verify modifies dividend_lo in-place to hold the remainder
    assert!(verify_wide_div_rem_hint(
        dividend_lo,
        dividend_hi,
        divisor,
        &q_lo,
        &q_hi
    ));

    core::mem::swap(dividend_lo, divisor);
}

/// `slots[0] = slots[2] * slots[1] mod slots[0]` with the quotient of the 512-bit product advised
/// by the oracle, for the operands in one block `[modulus, b, a]`: the three adjacent slots that
/// MULMOD finds on the EVM stack. The caller has already ruled out a zero modulus.
///
/// The product is formed over the two factors, so that the block is
/// `[modulus, product_lo, product_hi]` without a copy, and then, by what the product is:
/// - below the modulus: it is the result, and nothing is asked;
/// - otherwise the quotient is asked for once ([`U256WideDivRemSizedAdviceQuery`]), with the
///   address of the block as the whole input, and the answer starts with its length:
///   - one word, as it is whenever one of the factors is reduced: checked with one 512-bit product
///     ([`remainder_with_one_word_quotient`]);
///   - two words: checked with two ([`reduce_product_with_quotient`]).
///
/// Either check accepts only the quotient and the remainder of the division (they are unique) and
/// panics otherwise. A true quotient of one word announced as two is accepted, at the cost of the
/// longer check; one of two words announced as one is not, whatever its low half.
#[inline]
fn u256_mulmod_nonzero_modulus_with_advice<O: IOOracle>(slots: &mut [U256; 3], oracle: &mut O) {
    debug_assert!(!slots[0].is_zero());

    let (_, factors) = slots.split_at_mut(1);
    let factors: &mut [U256; 2] = factors.try_into().expect("two of the three slots");
    U256::widening_mul_in_place(factors);

    if slots[2].is_zero() && is_less_than(&slots[1], &slots[0]) {
        let [modulus, product_lo, _] = slots;
        // SAFETY: the modulus slot is a distinct, aligned, initialized U256
        unsafe { U256::write_into_ptr_unchecked(modulus as *mut U256, product_lo) };
        return;
    }

    if U256WideDivRemSizedAdviceQuery::ask(oracle, &*slots) {
        return reduce_product_with_two_word_quotient(slots, oracle);
    }
    let mut quotient = MaybeUninit::uninit();
    let quotient = U256WideDivRemSizedAdviceQuery::one_word(oracle, &mut quotient);
    let [modulus, product_lo, product_hi] = slots;
    let remainder = remainder_with_one_word_quotient(product_lo, product_hi, modulus, quotient);

    // SAFETY: the modulus slot is a distinct, aligned, initialized U256
    unsafe { U256::write_into_ptr_unchecked(modulus as *mut U256, &remainder) };
}

/// The rest of [`u256_mulmod_nonzero_modulus_with_advice`] for a quotient announced as two words,
/// which the product of two factors that are both above the modulus may have. Out of line: the
/// common MULMOD has a reduced factor.
#[cold]
#[inline(never)]
fn reduce_product_with_two_word_quotient<O: IOOracle>(slots: &mut [U256; 3], oracle: &mut O) {
    let (q_lo, q_hi) = U256WideDivRemSizedAdviceQuery::two_words(oracle);
    let [modulus, product_lo, product_hi] = slots;
    reduce_product_with_quotient(product_lo, product_hi, modulus, q_lo, q_hi);
    // SAFETY: the modulus slot is a distinct, aligned, initialized U256
    unsafe { U256::write_into_ptr_unchecked(modulus as *mut U256, product_lo) };
}

/// The remainder of the 512-bit product `(product_lo, product_hi)` modulo `modulus` from an
/// advised one-word `quotient`. Panics if `product - quotient * modulus` is not in `[0, modulus)`:
/// the quotient is not the one of the division.
///
/// `quotient * modulus = (qd_lo, qd_hi)` is one 512-bit product. The difference is
/// `product_lo - qd_lo` in the low half, and its high half `product_hi - qd_hi - borrow` must be
/// zero. The differences are values, which stay in registers; the product is left as it was.
#[inline(always)]
fn remainder_with_one_word_quotient(
    product_lo: &U256,
    product_hi: &U256,
    modulus: &U256,
    quotient: &U256,
) -> U256 {
    let mut scratch = MaybeUninit::uninit();
    let [qd_lo, qd_hi] = U256::widening_mul_into(quotient, modulus, &mut scratch);
    let (remainder, borrow) = product_lo.clone().overflowing_sub(qd_lo.clone());
    // product_hi - qd_hi must be that borrow
    let (high, negative) = product_hi.clone().overflowing_sub(qd_hi.clone());
    let high_is_the_borrow = if borrow {
        high.is_one()
    } else {
        high.is_zero()
    };
    let (_, reduced) = remainder.clone().overflowing_sub(modulus.clone());
    assert!(
        !negative && high_is_the_borrow && reduced,
        "mulmod hint: wrong one-word quotient"
    );
    remainder
}

/// Reduces the 512-bit product `(product_lo, product_hi)` modulo `modulus` with its advised
/// quotient `(q_lo, q_hi)`: the remainder `product - q * modulus` is formed in `product_lo`
/// and checked to be in `[0, modulus)`. Panics on a wrong quotient. `product_hi` is
/// consumed as scratch.
#[inline]
pub(crate) fn reduce_product_with_quotient(
    product_lo: &mut U256,
    product_hi: &mut U256,
    modulus: &U256,
    mut q_lo: U256,
    mut q_hi: U256,
) {
    // q * modulus as 512 bits: q_lo * m = (qd_lo, qd_mid), q_hi * m must fit in 256 bits
    let qd_lo = &mut q_lo;
    let mut qd_mid = qd_lo.clone();
    qd_lo.widening_mul_assign_into(&mut qd_mid, modulus);
    let qd_hi_lo = &mut q_hi;
    let mut qd_hi_hi = qd_hi_lo.clone();
    qd_hi_lo.widening_mul_assign_into(&mut qd_hi_hi, modulus);
    let carry = qd_mid.overflowing_add_assign(qd_hi_lo);
    assert!(
        !carry && qd_hi_hi.is_zero(),
        "mulmod hint: quotient too large"
    );

    // remainder = product - q * modulus, formed in the low half; must not borrow and
    // must fit in 256 bits
    let borrow_lo = product_lo.overflowing_sub_assign(qd_lo);
    let borrow_mid = product_hi.overflowing_sub_assign_with_borrow_propagation(&qd_mid, borrow_lo);
    assert!(
        !borrow_mid && product_hi.is_zero(),
        "mulmod hint: remainder out of range"
    );

    // remainder < modulus: a subtraction on scratch must borrow
    let mut check = product_lo.clone();
    let borrow = check.overflowing_sub_assign(modulus);
    assert!(borrow, "mulmod hint: remainder not reduced");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruint::aliases::{U256 as HostU256, U512};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use zk_ee::oracle::memory_io::host::{
        InProcessMemoryOracle, QuerierMemory, ReadQueryInput, WriteQueryOutput,
    };
    use zk_ee::oracle::memory_io::MemoryOracle;
    use zk_ee::oracle::usize_serialization::{UsizeDeserializable, UsizeSerializable};
    use zk_ee::system::base_system_functions::{
        AddModNonZeroModulusExt, DivNonZeroDivisorExt, MulModNonZeroModulusExt,
        RemNonZeroDivisorExt,
    };
    use zk_ee::system::errors::internal::InternalError;

    /// The paths without advice never query the oracle.
    struct NoOracle;

    impl MemoryOracle for NoOracle {
        fn send_query(&mut self, _query_id: u32, _input_word: usize) -> Result<(), InternalError> {
            panic!("the path without advice must not query the oracle")
        }
    }

    impl IOOracle for NoOracle {
        type RawIterator<'a> = core::iter::Empty<usize>;

        fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
            &'a mut self,
            _query_type: u32,
            _input: &I,
        ) -> Result<Self::RawIterator<'a>, InternalError> {
            panic!("the path without advice must not query the oracle")
        }
    }

    fn host(value: &U256) -> HostU256 {
        value.clone().into()
    }

    /// Answers the division queries the way the host does: reads the operands through the input word
    /// and returns the quotient.
    fn host_division(query_id: u32, input_word: usize, memory: &dyn QuerierMemory) -> Vec<u32> {
        let mut response = vec![];
        if query_id == U256_DIV_REM_ADVICE_QUERY_ID {
            let (dividend, divisor) = <(U256, U256)>::read_input(memory, input_word).unwrap();
            let q: U256 = (host(&dividend) / host(&divisor)).into();
            q.write_output(&mut response);
        } else if query_id == U256_WIDE_DIV_REM_ADVICE_QUERY_ID {
            let (lo, hi, divisor) = <(U256, U256, U256)>::read_input(memory, input_word).unwrap();
            wide_quotient(&lo, &hi, &divisor).write_output(&mut response);
        } else if query_id == U256_WIDE_DIV_REM_SIZED_ADVICE_QUERY_ID {
            let [divisor, lo, hi] = <[U256; 3]>::read_input(memory, input_word).unwrap();
            let (q_lo, q_hi) = wide_quotient(&lo, &hi, &divisor);
            sized_answer(q_lo, (!q_hi.is_zero()).then_some(q_hi), &mut response);
        } else {
            panic!("unexpected query {query_id:#x}")
        }
        response
    }

    /// The two halves of `(hi * 2^256 + lo) / divisor`
    fn wide_quotient(lo: &U256, hi: &U256, divisor: &U256) -> (U256, U256) {
        let dividend = U512::from(host(lo)) + (U512::from(host(hi)) << 256);
        let q: U512 = dividend / U512::from(host(divisor));
        let limbs = q.as_limbs();
        (
            HostU256::from_limbs(limbs[..4].try_into().unwrap()).into(),
            HostU256::from_limbs(limbs[4..].try_into().unwrap()).into(),
        )
    }

    /// An answer to the sized query: the length word, then a quotient of one word, or of two with
    /// a high half
    fn sized_answer(q_lo: U256, q_hi: Option<U256>, response: &mut Vec<u32>) {
        q_hi.is_some().write_output(response);
        q_lo.write_output(response);
        if let Some(q_hi) = q_hi {
            q_hi.write_output(response);
        }
    }

    /// An answer to the sized query with the quotient `q_lo`, announced as one word, or as two
    /// with the high half `q_hi`
    fn answer_sized_with(
        q_lo: HostU256,
        q_hi: Option<HostU256>,
    ) -> impl FnMut(u32, usize, &dyn QuerierMemory) -> Vec<u32> + 'static {
        move |query_id, _, _| {
            assert_eq!(query_id, U256_WIDE_DIV_REM_SIZED_ADVICE_QUERY_ID);
            let mut response = vec![];
            sized_answer(q_lo.into(), q_hi.map(Into::into), &mut response);
            response
        }
    }

    fn samples() -> [HostU256; 12] {
        [
            HostU256::ZERO,
            HostU256::from(1u64),
            HostU256::from(2u64),
            HostU256::from(7u64),
            HostU256::from(1u64) << 128,
            HostU256::from_limbs([u64::MAX, u64::MAX, 0, 0]),
            HostU256::from_limbs([0, 0, 0, 0xdead_beef_cafe_babe]),
            HostU256::from_limbs([
                0x0123_4567_89ab_cdef,
                0xfedc_ba98_7654_3210,
                0x0011_2233_4455_6677,
                0x7f00_0000_0000_0000,
            ]),
            HostU256::from_limbs([3, 0, 0, 1u64 << 63]),
            HostU256::MAX >> 1,
            HostU256::MAX - HostU256::from(1u64),
            HostU256::MAX,
        ]
    }

    fn reference_mulmod(a: HostU256, b: HostU256, m: HostU256) -> HostU256 {
        let r = a.widening_mul(b) % U512::from(m);
        HostU256::from_limbs(r.as_limbs()[..4].try_into().unwrap())
    }

    fn reference_addmod(a: HostU256, b: HostU256, m: HostU256) -> HostU256 {
        let r = (U512::from(a) + U512::from(b)) % U512::from(m);
        HostU256::from_limbs(r.as_limbs()[..4].try_into().unwrap())
    }

    fn check_all<const USE_ADVICE: bool, O: IOOracle>(oracle: &mut O) {
        for a in samples() {
            for b in samples() {
                if !b.is_zero() {
                    let mut a_u: U256 = a.into();
                    let mut b_u: U256 = b.into();
                    DivNonZeroDivisorImpl::<USE_ADVICE>::execute(&mut a_u, &mut b_u, oracle);
                    assert_eq!(host(&b_u), a / b, "{a} / {b}");

                    let mut a_u: U256 = a.into();
                    let mut b_u: U256 = b.into();
                    RemNonZeroDivisorImpl::<USE_ADVICE>::execute(&mut a_u, &mut b_u, oracle);
                    assert_eq!(host(&b_u), a % b, "{a} % {b}");
                }
                for m in samples() {
                    if m.is_zero() {
                        continue;
                    }
                    let mut a_u: U256 = a.into();
                    let b_u: U256 = b.into();
                    let mut m_u: U256 = m.into();
                    MulModNonZeroModulusImpl::<USE_ADVICE>::execute(
                        &mut a_u, &b_u, &mut m_u, oracle,
                    );
                    assert_eq!(host(&m_u), reference_mulmod(a, b, m), "{a} * {b} mod {m}");

                    let mut slots: [U256; 3] = [m.into(), b.into(), a.into()];
                    MulModNonZeroModulusImpl::<USE_ADVICE>::execute_in_slots(&mut slots, oracle);
                    assert_eq!(
                        host(&slots[0]),
                        reference_mulmod(a, b, m),
                        "{a} * {b} mod {m}"
                    );

                    let mut a_u: U256 = a.into();
                    let mut m_u: U256 = m.into();
                    AddModNonZeroModulusImpl::<USE_ADVICE>::execute(
                        &mut a_u, &b_u, &mut m_u, oracle,
                    );
                    assert_eq!(host(&m_u), reference_addmod(a, b, m), "{a} + {b} mod {m}");
                }
            }
        }
    }

    #[test]
    fn arithmetic_without_advice_matches_reference() {
        check_all::<false, _>(&mut NoOracle);
    }

    #[test]
    fn arithmetic_with_advice_matches_reference() {
        let queries = Rc::new(Cell::new(0));
        let counter = Rc::clone(&queries);
        let mut oracle = InProcessMemoryOracle::new(
            move |query_id: u32, input_word: usize, memory: &dyn QuerierMemory| {
                counter.set(counter.get() + 1);
                host_division(query_id, input_word, memory)
            },
        );
        check_all::<true, _>(&mut oracle);
        assert!(queries.get() > 0);
    }

    #[test]
    fn reduced_addmod_operands_need_no_advice() {
        // a, b < m: at most one subtraction, never a query
        let m = HostU256::from_limbs([0, 0, 0, 1u64 << 62]);
        for a in samples() {
            for b in samples() {
                if a >= m || b >= m {
                    continue;
                }
                let mut a_u: U256 = a.into();
                let b_u: U256 = b.into();
                let mut m_u: U256 = m.into();
                AddModNonZeroModulusImpl::<true>::execute(&mut a_u, &b_u, &mut m_u, &mut NoOracle);
                assert_eq!(host(&m_u), reference_addmod(a, b, m));
            }
        }
    }

    /// Runs `a * b mod m` with advice and returns the result with the ids of the queries it made
    fn mulmod_with(
        a: HostU256,
        b: HostU256,
        m: HostU256,
        mut answer: impl FnMut(u32, usize, &dyn QuerierMemory) -> Vec<u32> + 'static,
    ) -> (HostU256, Vec<u32>) {
        let queries = Rc::new(RefCell::new(vec![]));
        let seen = Rc::clone(&queries);
        let mut oracle = InProcessMemoryOracle::new(
            move |query_id: u32, input_word: usize, memory: &dyn QuerierMemory| {
                seen.borrow_mut().push(query_id);
                answer(query_id, input_word, memory)
            },
        );
        let mut slots: [U256; 3] = [m.into(), b.into(), a.into()];
        MulModNonZeroModulusImpl::<true>::execute_in_slots(&mut slots, &mut oracle);
        let in_slots = queries.borrow().clone();

        // the same from three operands apart, with the same questions
        let (mut a_u, b_u, mut m_u): (U256, U256, U256) = (a.into(), b.into(), m.into());
        MulModNonZeroModulusImpl::<true>::execute(&mut a_u, &b_u, &mut m_u, &mut oracle);
        assert_eq!(host(&m_u), host(&slots[0]), "{a} * {b} mod {m}");
        assert_eq!(queries.borrow()[in_slots.len()..], in_slots[..]);
        (host(&slots[0]), in_slots)
    }

    /// `a * b mod m` asks nothing for a product below the modulus and once otherwise, whatever the
    /// length of the quotient
    #[test]
    fn mulmod_asks_for_the_quotient_once() {
        let sized = U256_WIDE_DIV_REM_SIZED_ADVICE_QUERY_ID;
        let (mut none, mut one, mut two) = (0, 0, 0);
        for a in samples() {
            for b in samples() {
                for m in samples() {
                    if m.is_zero() {
                        continue;
                    }
                    let (result, queries) = mulmod_with(a, b, m, host_division);
                    assert_eq!(result, reference_mulmod(a, b, m), "{a} * {b} mod {m}");
                    let product = a.widening_mul(b);
                    let expected: &[u32] = if product < U512::from(m) {
                        none += 1;
                        &[]
                    } else {
                        if (product >> 256) < U512::from(m) {
                            one += 1;
                        } else {
                            two += 1;
                        }
                        &[sized]
                    };
                    assert_eq!(queries, expected, "{a} * {b} mod {m}");
                }
            }
        }
        assert!(none > 0 && one > 0 && two > 0);
    }

    /// The edges of the one-word check: the largest product and quotient, a remainder of zero and
    /// of `m - 1`, with a borrow from the high half and without one
    #[test]
    fn mulmod_with_a_one_word_quotient_at_its_edges() {
        let max = HostU256::MAX;
        let one = HostU256::from(1u64);
        let top = one << 255;
        for (a, b, m) in [
            (max, max - one, max),
            (max - one, max - one, max),
            (max, top, top + one),
            (top, top, top + one),
            (max, HostU256::from(2u64), HostU256::from(3u64)),
            (top, HostU256::from(2u64), HostU256::from(2u64)),
            (max, one, max),
            (max, one, max - one),
            (max - one, max, max),
            (top + one, top + one, max),
        ] {
            let quotient = a.widening_mul(b) / U512::from(m);
            assert!(
                quotient >> 256 == U512::ZERO,
                "{a} * {b} / {m} has one word"
            );
            let (result, queries) = mulmod_with(a, b, m, host_division);
            assert_eq!(result, reference_mulmod(a, b, m), "{a} * {b} mod {m}");
            assert!(queries.len() <= 1, "{a} * {b} mod {m}: {queries:?}");
        }
    }

    /// Reduced factors modulo the scalar field of bn254, the common MULMOD, with the quotient of
    /// their product
    fn reduced_factors() -> (HostU256, HostU256, HostU256, HostU256) {
        let m = HostU256::from_limbs([
            0x43e1_f593_f000_0001,
            0x2833_e848_79b9_7091,
            0xb850_45b6_8181_585d,
            0x3064_4e72_e131_a029,
        ]);
        let a = m - HostU256::from(5u64);
        let b = m - HostU256::from(11u64);
        let quotient = HostU256::from_limbs(
            (a.widening_mul(b) / U512::from(m)).as_limbs()[..4]
                .try_into()
                .unwrap(),
        );
        (a, b, m, quotient)
    }

    /// A quotient of one word announced as two is accepted by the longer check
    #[test]
    fn one_word_quotient_announced_as_two_is_accepted() {
        let (a, b, m, quotient) = reduced_factors();
        let (result, queries) =
            mulmod_with(a, b, m, answer_sized_with(quotient, Some(HostU256::ZERO)));
        assert_eq!(result, reference_mulmod(a, b, m));
        assert_eq!(queries, [U256_WIDE_DIV_REM_SIZED_ADVICE_QUERY_ID]);
    }

    /// A one-word quotient that is not the one of the division stops the routine, whatever it is:
    /// one more and one less (the remainder leaves the range on either side), the remainder
    /// itself, zero, the largest word, and a quotient whose product with the modulus has the
    /// right low half only
    #[test]
    fn wrong_one_word_quotients_are_rejected() {
        let (a, b, m, quotient) = reduced_factors();
        let wrong = [
            quotient + HostU256::from(1u64),
            quotient - HostU256::from(1u64),
            reference_mulmod(a, b, m),
            HostU256::ZERO,
            HostU256::MAX,
            quotient ^ (HostU256::from(1u64) << 255),
        ];
        for wrong_quotient in wrong {
            let panic = std::panic::catch_unwind(move || {
                mulmod_with(a, b, m, answer_sized_with(wrong_quotient, None))
            })
            .expect_err("a wrong quotient must not be accepted");
            let message = panic
                .downcast_ref::<&str>()
                .expect("the message of the check");
            assert_eq!(
                *message, "mulmod hint: wrong one-word quotient",
                "{wrong_quotient}"
            );
        }
    }

    /// The low half of a quotient of two words, announced as the whole of it, is rejected: there
    /// is no second question
    #[test]
    #[should_panic(expected = "mulmod hint: wrong one-word quotient")]
    fn two_word_quotient_announced_as_one_is_rejected() {
        let m = HostU256::from(7u64);
        let a = HostU256::MAX;
        let b = HostU256::MAX - HostU256::from(1u64);
        let quotient = a.widening_mul(b) / U512::from(m);
        assert!(quotient >> 256 != U512::ZERO);
        let low = HostU256::from_limbs(quotient.as_limbs()[..4].try_into().unwrap());
        let _ = mulmod_with(a, b, m, answer_sized_with(low, None));
    }

    /// A wrong quotient announced as two words is rejected by the longer check
    #[test]
    #[should_panic(expected = "mulmod hint: remainder out of range")]
    fn wrong_two_word_quotient_is_rejected() {
        let m = HostU256::MAX - HostU256::from(58u64);
        let a = m - HostU256::from(5u64);
        let b = m - HostU256::from(11u64);
        let _ = mulmod_with(
            a,
            b,
            m,
            answer_sized_with(HostU256::from(7u64), Some(HostU256::ZERO)),
        );
    }

    /// An answer longer than the length it announces is refused when the query ends
    #[test]
    #[should_panic(expected = "sized wide_div_rem oracle query failed")]
    fn sized_answer_with_excess_words_is_rejected() {
        let (a, b, m, quotient) = reduced_factors();
        let _ = mulmod_with(a, b, m, move |_, _, _| {
            let mut response = vec![];
            false.write_output(&mut response);
            (U256::from(quotient), U256::zero()).write_output(&mut response);
            response
        });
    }

    #[test]
    #[should_panic(expected = "div_rem hint: wrong quotient")]
    fn wrong_quotient_is_rejected() {
        let mut wrong_oracle =
            InProcessMemoryOracle::new(|_: u32, _: usize, _: &dyn QuerierMemory| {
                let mut response = vec![];
                let wrong_quotient: U256 = HostU256::from(3u64).into();
                wrong_quotient.write_output(&mut response);
                response
            });
        let mut a: U256 = HostU256::from(35u64).into();
        let mut b: U256 = HostU256::from(6u64).into();
        DivNonZeroDivisorImpl::<true>::execute(&mut a, &mut b, &mut wrong_oracle);
    }
}
