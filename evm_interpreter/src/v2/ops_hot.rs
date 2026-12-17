//! Instructions that run on the hot state (and the cold part read through its pointer):
//! inlined into the dispatch loop.

use u256::U256;
use zk_ee::system::evm::EvmError;
use zk_ee::system::{EthereumLikeTypes, Resource};

use super::hot::{
    charge_step, read_be_word, spend_gas_and_native, spend_native, write_be_word, Hot,
};
use super::ops_cold::resize_heap_by_value;
use super::{cast_to_usize, ColdFrameParts};
use crate::i256::i256_cmp;
use crate::instructions::bitwise::apply_sar;
use crate::native_resource_constants::*;
use crate::{gas_constants, opcodes};
use crate::{ExitCode, InstructionResult};

/// JUMP / JUMPI charge the destination JUMPDEST and skip its dispatch on the proving target
/// only, so that host tracers keep seeing a JUMPDEST step (see `crate::instructions::control_flow`).
const INLINE_JUMPDEST: bool = cfg!(target_arch = "riscv32");

// Keep the host tracer and per-opcode profiling on the single-step path.
const FUSE_JUMPS: bool = cfg!(all(
    any(test, all(proving_target, target_arch = "riscv64")),
    not(feature = "cycle_marker"),
    not(opcode_profile)
));

/// Reads an immediate of `N <= 8` bytes that runs past the end of the code (zero padded)
#[cold]
#[inline(never)]
unsafe fn read_immediate_truncated<const N: usize>(ip: *const u8, end: *const u8) -> u64 {
    let mut acc = 0u64;
    for i in 0..N {
        let byte = if ip.wrapping_add(i) < end {
            ip.add(i).read()
        } else {
            0
        };
        acc = (acc << 8) | byte as u64;
    }
    acc
}

/// Zeroes the uninitialized slot `dst`, then writes the truncated immediate into it as
/// [`write_immediate_truncated`] does
#[cold]
#[inline(never)]
unsafe fn zero_and_write_immediate_truncated<const N: usize>(
    ip: *const u8,
    end: *const u8,
    dst: *mut u8,
) {
    U256::write_zero_into_ptr(dst.cast());
    write_immediate_truncated::<N>(ip, end, dst);
}

/// Writes the `N`-byte immediate at `ip`, which runs past the end of the code, into the
/// zeroed slot `dst` (little-endian, i.e. reversed)
#[cold]
#[inline(never)]
unsafe fn write_immediate_truncated<const N: usize>(ip: *const u8, end: *const u8, dst: *mut u8) {
    for i in 0..N {
        if ip.wrapping_add(i) < end {
            dst.add(N - 1 - i).write(ip.add(i).read());
        }
    }
}

impl<'h, S: EthereumLikeTypes> Hot<'h, S> {
    // --- stack ---------------------------------------------------------------------------

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn pop(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::BASE, POP_NATIVE_COST)?;
        self.stack.pop_and_ignore()
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn push0(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::BASE, PUSH0_NATIVE_COST)?;
        self.stack.push_zero()
    }

    /// Fold masks, shifts and immediate addition only when every
    /// intermediate push fits and the entire sequence can be charged.
    #[inline(always)]
    pub fn push1(&mut self) -> InstructionResult {
        use core::any::TypeId;
        use zk_ee::reference_implementations::GasOnlyResources;
        if FUSE_JUMPS && S::CODE_IS_PADDED
            && TypeId::of::<S::Resources>() == TypeId::of::<GasOnlyResources>()
        {
            const { assert!(crate::CODE_PADDING_BYTES >= 7) }
            const MASK_GAS: u64 = 5 * gas_constants::VERYLOW;
            const PAIR_GAS: u64 = 2 * gas_constants::VERYLOW;
            // SAFETY: the next seven bytes are in the code or its STOP padding.
            let p = unsafe { &*self.ip.cast::<[u8; 7]>() };
            if matches!(p[1], opcodes::ADD | opcodes::SHL..=opcodes::SAR)
                && self.stack.depth.wrapping_sub(1) < crate::STACK_SIZE - 1
                && self.gas_left() >= PAIR_GAS
            {
                super::hot::spend_gas(&mut self.resources, PAIR_GAS)?;
                self.ip = self.ip.wrapping_add(2);
                let top = self.stack.top_mut()?;
                let immediate = u32::from(p[0]);
                match p[1] {
                    opcodes::ADD => *top += &U256::from_limbs([u64::from(immediate), 0, 0, 0]),
                    opcodes::SHL => *top <<= immediate,
                    opcodes::SHR => *top >>= immediate,
                    _ => Self::sar_immediate(top, p[0]),
                }
                return Ok(());
            }

            if p[1] == opcodes::PUSH1
                && p[0] == 1
                && p[2] == 1
                && p[3] == opcodes::PUSH1
                && p[5] == opcodes::SHL
                && p[6] == opcodes::SUB
                && self.stack.depth <= crate::STACK_SIZE - 3
                && self.gas_left() >= MASK_GAS
            {
                super::hot::spend_gas(&mut self.resources, MASK_GAS)?;
                self.ip = self.ip.wrapping_add(7);
                let width = p[4];
                let partial = (1u64 << (width & 63)) - 1;
                let full = u64::MAX;
                let limbs = match width >> 6 {
                    0 => [partial, 0, 0, 0],
                    1 => [full, partial, 0, 0],
                    2 => [full, full, partial, 0],
                    _ => [full, full, full, partial],
                };
                return self.stack.push(&U256::from_limbs(limbs));
            }

            // In PUSH1 k DUPn ADD, k occupies the first slot when DUPn
            // executes. The source is therefore n - 1 slots below the old sp.
            if (opcodes::DUP2..=opcodes::DUP16).contains(&p[1]) && p[2] == opcodes::ADD {
                let depth = usize::from(p[1] - opcodes::DUP1);
                const COST: u64 = 3 * gas_constants::VERYLOW;
                if self.stack.depth >= depth
                    && self.stack.depth <= crate::STACK_SIZE - 2
                    && self.gas_left() >= COST
                {
                    super::hot::spend_gas(&mut self.resources, COST)?;
                    self.ip = self.ip.wrapping_add(3);
                    // SAFETY: depth is in 1..=self.stack.depth, within the initialized stack.
                    let mut sum = unsafe { self.stack.sp.sub(depth).read() };
                    sum += &U256::from_limbs([u64::from(p[0]), 0, 0, 0]);
                    return self.stack.push(&sum);
                }
            }
        }
        self.push_small::<1>()
    }

    #[inline(always)]
    fn sar_immediate(top: &mut U256, shift: u8) {
        if shift >= 192 {
            let high = top.as_limbs()[3] as i64;
            let fill = (high >> 63) as u64;
            *top.as_limbs_mut() = [(high >> (shift - 192)) as u64, fill, fill, fill];
        } else if (1..64).contains(&shift) {
            let [a, b, c, d] = *top.as_limbs();
            let back = 64 - shift;
            *top.as_limbs_mut() = [
                (a >> shift) | (b << back),
                (b >> shift) | (c << back),
                (c >> shift) | (d << back),
                ((d as i64) >> shift) as u64,
            ];
        } else if shift != 0 {
            top.arithmetic_shr_assign(shift as usize);
        }
    }

    /// PUSH1..=PUSH8: the immediate is assembled into a `u64`. The pointer is advanced first
    /// and the bytes are read behind it, so only one code register is live. (Storing the
    /// bytes straight into a zeroed slot measured the same; the cost is the zeroing
    /// delegation, the stack bookkeeping and the charge, not the assembly.)
    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn push_small<const N: usize>(&mut self) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            PUSH_NATIVE_COSTS[N],
        )?;
        self.ip = self.ip.wrapping_add(N);
        let value = if S::CODE_IS_PADDED || self.ip <= self.code_end {
            // SAFETY: the whole immediate is in the code, or in its zero padding
            let immediate = unsafe { &*self.ip.sub(N).cast::<[u8; N]>() };
            // packed in pairs on the proving target, where shifting the bytes in costs more
            crypto::byte_order64::read_be_uint::<N>(immediate)
        } else {
            // SAFETY: bounds checked per byte
            unsafe { read_immediate_truncated::<N>(self.ip.wrapping_sub(N), self.code_end) }
        };
        self.stack.push_u64(value)
    }

    /// Multiply a PUSH32 constant by a duplicated operand, optionally adding
    /// the product into the original top. Leave exceptional prefixes to dispatch.
    #[inline(always)]
    pub fn push32(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        use core::any::TypeId;
        use zk_ee::reference_implementations::GasOnlyResources;
        if FUSE_JUMPS && S::CODE_IS_PADDED
            && TypeId::of::<S::Resources>() == TypeId::of::<GasOnlyResources>()
        {
            const { assert!(crate::CODE_PADDING_BYTES >= 36) }
            // SAFETY: the immediate and three successors fit in the code and STOP padding.
            let [immediate @ .., dup, mul, next] = unsafe { &*self.ip.cast::<[u8; 35]>() };
            if *mul == opcodes::MUL && (opcodes::DUP2..=opcodes::DUP16).contains(dup) {
                // DUPn counts the constant as its first word. Both pushes must fit.
                let depth = usize::from(*dup - opcodes::DUP1);
                let add = *next == opcodes::ADD;
                let gas = (2 + u64::from(add)) * gas_constants::VERYLOW + gas_constants::LOW;
                if self.stack.depth >= depth
                    && self.stack.depth <= crate::STACK_SIZE - 2
                    && self.gas_left() >= gas
                {
                    super::hot::spend_gas(&mut self.resources, gas)?;
                    self.ip = self.ip.wrapping_add(34 + usize::from(add));
                    let pc = immediate.as_ptr().addr() - cold.code_buffer.as_ptr().addr() - 1;
                    let products = crate::products::lookup(
                        cold.code_buffer,
                        cold.bytecode_preprocessing.original_bytecode_len,
                        pc,
                    );
                    let mut product = match products.first_chunk::<5>() {
                        Some(&[_, a, b, c, d]) => {
                            U256::from_limbs([a as u64, b as u64, c as u64, d as u64])
                        }
                        None => U256::from_be_bytes(immediate),
                    };
                    // SAFETY: the checked depth selects an initialized word. Read it
                    // before overwriting the top, which is also the source for DUP2.
                    product.wrapping_mul_assign(unsafe { &*self.stack.sp.sub(depth) });
                    if add {
                        *self.stack.top_mut()? += &product;
                        return Ok(());
                    }
                    // The running top is still local. A later DUP2 would read
                    // that top, so leave it to the next dispatch.
                    if self.stack.depth <= crate::STACK_SIZE - 3 {
                        const COST: u64 = 3 * gas_constants::VERYLOW + gas_constants::LOW;
                        if let Some((_, mut rest)) = products.split_first_chunk::<5>() {
                            while let Some((&[depth, a, b, c, d], tail)) =
                                rest.split_first_chunk::<5>()
                            {
                                rest = tail;
                                if self.gas_left() < COST {
                                    break;
                                }
                                let term =
                                    U256::from_limbs([a as u64, b as u64, c as u64, d as u64]);
                                if depth == 0 || depth > self.stack.depth {
                                    break;
                                }
                                self.accumulate_product(depth, term, &mut product)?;
                            }
                        } else {
                            while self.gas_left() >= COST {
                                // SAFETY: the previous MUL or ADD is nonzero and hence
                                // inside the code. The next 36 bytes fit with padding.
                                let [push, bytes @ .., dup, mul, add] =
                                    unsafe { &*self.ip.cast::<[u8; 36]>() };
                                if *push != opcodes::PUSH32
                                    || *mul != opcodes::MUL
                                    || *add != opcodes::ADD
                                    || !(opcodes::DUP3..=opcodes::DUP16).contains(dup)
                                {
                                    break;
                                }
                                let depth = usize::from(*dup - opcodes::DUP2);
                                let term = U256::from_be_bytes(bytes);
                                if depth == 0 || depth > self.stack.depth {
                                    break;
                                }
                                self.accumulate_product(depth, term, &mut product)?;
                            }
                        }
                    }
                    return self.stack.push(&product);
                }
            }
        }
        self.push_wide::<32>()
    }

    #[inline(always)]
    fn accumulate_product(
        &mut self,
        depth: usize,
        mut term: U256,
        product: &mut U256,
    ) -> InstructionResult {
        const COST: u64 = 3 * gas_constants::VERYLOW + gas_constants::LOW;
        super::hot::spend_gas(&mut self.resources, COST)?;
        self.ip = self.ip.wrapping_add(36);
        // SAFETY: the caller checked the depth below the two pending pushes.
        term.wrapping_mul_assign(unsafe { &*self.stack.sp.sub(depth) });
        *product += &term;
        Ok(())
    }

    /// PUSH9..=PUSH32: the immediate is written straight into the slot, reversed
    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn push_wide<const N: usize>(&mut self) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            PUSH_NATIVE_COSTS[N],
        )?;
        // On the proving target PUSH20 and PUSH32 assemble the immediate with `rev8`: they
        // carry almost all of the measured saving, other sizes save under a cycle per
        // push. Misaligned immediates take the helper's shift/glue path; the byte loop
        // below handles the other PUSH sizes. Their slot is not zeroed up front:
        // every byte is written below. The RV64 guest reads 64-bit words, the RV32 one
        // 32-bit words.
        let use_rev8 = const { cfg!(proving_target) && (N == 20 || N == 32) };
        let slot = if use_rev8 {
            self.stack.push_slot_uninit()?
        } else {
            self.stack.push_slot_zeroed()?
        };
        let dst = slot.cast::<u8>();
        self.ip = self.ip.wrapping_add(N);
        if S::CODE_IS_PADDED || self.ip <= self.code_end {
            if use_rev8 {
                // SAFETY: the whole immediate is readable, and `slot` is a 32-byte-aligned
                // stack slot that does not overlap the code. PUSH20 zeroes the high 12 bytes,
                // the helper writes the low N (a multiple of four, so no partial word).
                unsafe {
                    #[cfg(target_pointer_width = "64")]
                    {
                        // three words for PUSH20 (the third zero-padded), four for PUSH32
                        crypto::byte_order64::read_be_into_u64_words::<N>(
                            self.ip.sub(N),
                            slot.cast(),
                        );
                        if N == 20 {
                            slot.cast::<u64>().add(3).write(0);
                        }
                    }
                    #[cfg(not(target_pointer_width = "64"))]
                    {
                        u256::byte_order::read_be_into_words::<N>(self.ip.sub(N), slot.cast());
                        if N == 20 {
                            for i in 5..8 {
                                slot.cast::<u32>().add(i).write(0);
                            }
                        }
                    }
                };
            } else {
                for i in 0..N {
                    // SAFETY: the whole immediate is in the code or in its zero padding, `dst`
                    // is a 32-byte slot
                    unsafe { dst.add(N - 1 - i).write(self.ip.sub(N - i).read()) };
                }
            }
        } else {
            // SAFETY: bounds checked per byte
            unsafe {
                if use_rev8 {
                    zero_and_write_immediate_truncated::<N>(
                        self.ip.wrapping_sub(N),
                        self.code_end,
                        dst,
                    )
                } else {
                    write_immediate_truncated::<N>(self.ip.wrapping_sub(N), self.code_end, dst)
                }
            };
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn dup_op<const N: usize>(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, DUP_NATIVE_COST)?;
        self.stack.dup::<N>()
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn swap_op<const N: usize>(&mut self) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            SWAP_NATIVE_COST,
        )?;
        self.stack.swap::<N>()
    }

    // A one-result return leaves the original top in the destination
    // slot. The two swaps move the destination above the surviving value
    // before the intervening words are popped.
    #[inline(always)]
    pub fn return_jump<const N: usize>(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        use core::any::TypeId;
        use zk_ee::reference_implementations::GasOnlyResources;
        if FUSE_JUMPS && S::CODE_IS_PADDED
            && TypeId::of::<S::Resources>() == TypeId::of::<GasOnlyResources>()
        {
            const { assert!(N >= 1 && N <= 16 && crate::CODE_PADDING_BYTES >= 17) }
            // SAFETY: the next 17 bytes are in the code or its STOP padding.
            let p = unsafe { &*self.ip.cast::<[u8; 17]>() };
            let (matches, skip, cost) = if N == 1 {
                (p[0] == opcodes::JUMP, 1, gas_constants::VERYLOW + gas_constants::MID)
            } else {
                (
                    p[0] == opcodes::SWAP1 + N as u8 - 2
                        && p[N] == opcodes::JUMP
                        && p[1..N].iter().all(|&op| op == opcodes::POP),
                    N + 1,
                    2 * gas_constants::VERYLOW + (N as u64 - 1) * gas_constants::BASE + gas_constants::MID,
                )
            };
            // Only gas is metered here. Leave partial execution and stack
            // underflow to the original handlers. Group the two frame checks
            // so RV64 can reject ordinary SWAP1 on the opcode alone.
            if matches && ((self.stack.depth > N) & (self.gas_left() >= cost)) {
                super::hot::spend_gas(&mut self.resources, cost)?;
                self.ip = self.ip.wrapping_add(skip);
                let top = self.stack.sp.wrapping_sub(1);
                self.stack.sp = self.stack.sp.wrapping_sub(N);
                self.stack.depth -= N;
                let slot = self.stack.top_mut()?;
                let dest = cast_to_usize(slot, EvmError::InvalidJump.into());
                // SAFETY: the stack had N+1 initialized words. The previous
                // top is still initialized and disjoint from the destination.
                unsafe { U256::write_into_ptr_unchecked(slot, &*top) };
                return self.jump_to(cold, dest?);
            }
        }
        self.swap_op::<N>()
    }

    // --- arithmetic without the oracle ---------------------------------------------------

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn add(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, ADD_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        core::ops::AddAssign::add_assign(op2, op1);
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn mul(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::LOW, MUL_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        #[cfg(all(proving_target, target_arch = "riscv64"))]
        {
            let [a, a1, a2, a3] = *op1.as_limbs();
            let [b, b1, b2, b3] = *op2.as_limbs();
            let a_narrow = a1 | a2 | a3 == 0;
            let b_narrow = b1 | b2 | b3 == 0;
            if a_narrow && b_narrow {
                let product = u128::from(a) * u128::from(b);
                *op2 = U256::from_limbs([product as u64, (product >> 64) as u64, 0, 0]);
                return Ok(());
            }
            if a_narrow {
                Self::mul_by_word(op2.as_limbs_mut(), a);
                return Ok(());
            }
            if b_narrow {
                *op2.as_limbs_mut() = *op1.as_limbs();
                Self::mul_by_word(op2.as_limbs_mut(), b);
                return Ok(());
            }
        }
        op2.wrapping_mul_assign(op1);
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn sub(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, SUB_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        // op1 - op2, stored in op2
        op2.overflowing_sub_assign_reversed(op1);
        Ok(())
    }

    #[inline(always)]
    fn write_bool(slot: &mut U256, value: bool) {
        if value {
            U256::write_one(slot);
        } else {
            U256::write_zero(slot);
        }
    }

    #[inline(always)]
    fn finish_comparison(
        &mut self,
        cold: &ColdFrameParts<'_, S>,
        mut value: bool,
    ) -> InstructionResult {
        if FUSE_JUMPS && S::CODE_IS_PADDED {
            // SAFETY: immediately after a real comparison, at least CODE_PADDING_BYTES
            // are readable. STOP padding cannot create a matching suffix.
            let next = unsafe { &*self.ip.cast::<[u8; 5]>() };
            let rest = if next[0] == opcodes::ISZERO {
                self.ip = self.ip.wrapping_add(1);
                if let Err(code) = charge_step(
                    &mut self.resources,
                    gas_constants::VERYLOW,
                    ISZERO_NATIVE_COST,
                ) {
                    Self::write_bool(self.stack.top_mut()?, value);
                    return Err(code);
                }
                value = !value;
                &next[1..]
            } else {
                &next[..4]
            };
            if rest[0] == opcodes::PUSH2 && rest[3] == opcodes::JUMPI {
                self.ip = self.ip.wrapping_add(1);
                let dest = u16::from_be_bytes([rest[1], rest[2]]);
                return self.push_jump(cold, dest, opcodes::JUMPI, Some(value));
            }
        }
        Self::write_bool(self.stack.top_mut()?, value);
        Ok(())
    }

    /// Check the constant comparison and jump as a unit. The gas and
    /// transient stack checks leave every exceptional prefix to single stepping.
    #[inline(always)]
    pub fn selector_jump(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        use core::any::TypeId;
        use zk_ee::reference_implementations::GasOnlyResources;
        if FUSE_JUMPS && S::CODE_IS_PADDED
            && TypeId::of::<S::Resources>() == TypeId::of::<GasOnlyResources>()
        {
            const { assert!(crate::CODE_PADDING_BYTES >= 10) }
            const GAS: u64 = 4 * gas_constants::VERYLOW + gas_constants::HIGH;
            // SAFETY: the next 10 bytes are in the code or its STOP padding.
            let p = unsafe { &*self.ip.cast::<[u8; 10]>() };
            if p[0] == opcodes::PUSH4 && p[5] == opcodes::EQ && p[6] == opcodes::PUSH2 && p[9] == opcodes::JUMPI
                && self.stack.depth.wrapping_sub(1) < crate::STACK_SIZE - 2
                && self.gas_left() >= GAS
            {
                super::hot::spend_gas(&mut self.resources, GAS)?;
                self.ip = self.ip.wrapping_add(10);
                let operand = self.stack.top_mut()?;
                let expected = u32::from_be_bytes([p[1], p[2], p[3], p[4]]);
                if operand.try_to_u32() == Some(expected) {
                    return self.jump_to(cold, u16::from_be_bytes([p[7], p[8]]) as usize);
                }
                return Ok(());
            }
        }
        self.dup_op::<1>()
    }

    // --- comparison and bitwise ----------------------------------------------------------

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn lt(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, LT_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        let value = op1.lt(op2);
        self.finish_comparison(cold, value)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn gt(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, GT_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        let value = op1.gt(op2);
        self.finish_comparison(cold, value)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn slt(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, SLT_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        let value = i256_cmp(op1, op2) == core::cmp::Ordering::Less;
        self.finish_comparison(cold, value)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn sgt(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, SGT_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        let value = i256_cmp(op1, op2) == core::cmp::Ordering::Greater;
        self.finish_comparison(cold, value)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn eq(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, EQ_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        let value = op1.eq(op2);
        self.finish_comparison(cold, value)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn iszero(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            ISZERO_NATIVE_COST,
        )?;
        let top = self.stack.top_mut()?;
        let value = top.is_zero();
        self.finish_comparison(cold, value)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn bitand(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, AND_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        core::ops::BitAndAssign::bitand_assign(op2, op1);
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn bitor(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, OR_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        core::ops::BitOrAssign::bitor_assign(op2, op1);
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn bitxor(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, XOR_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        core::ops::BitXorAssign::bitxor_assign(op2, op1);
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn not(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, NOT_NATIVE_COST)?;
        let top = self.stack.top_mut()?;
        top.not_mut();
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn byte(&mut self) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            BYTE_NATIVE_COST,
        )?;
        let (offset, src) = self.stack.pop_1_and_peek_mut()?;
        if let Some(offset) = offset.try_to_usize_capped::<32>() {
            let ret = src.byte(31 - offset);
            U256::write_zero(src);
            src.as_limbs_mut()[0] = ret as u64;
        } else {
            U256::write_zero(src);
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn shl(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, SHL_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        match op1.try_to_usize() {
            Some(shift) if shift < 256 => *op2 <<= shift as u32,
            _ => U256::write_zero(op2),
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn shr(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, SHR_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        match op1.try_to_usize() {
            Some(shift) if shift < 256 => *op2 >>= shift as u32,
            _ => U256::write_zero(op2),
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn sar(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::VERYLOW, SAR_NATIVE_COST)?;
        let (op1, op2) = self.stack.pop_1_and_peek_mut()?;
        apply_sar(op1, op2);
        Ok(())
    }

    // --- control flow --------------------------------------------------------------------

    #[inline(always)]
    fn jump_to(&mut self, cold: &ColdFrameParts<'_, S>, dest: usize) -> InstructionResult {
        if cold.is_valid_jumpdest(dest) {
            self.land_on_jumpdest(cold, dest)
        } else {
            Err(EvmError::InvalidJump.into())
        }
    }

    /// The opcode is already fetched. A partial immediate still goes through PUSH2's
    /// usual zero padding, and a trailing immediate cannot be followed by a jump.
    #[inline(always)]
    pub fn push2(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        if FUSE_JUMPS && S::CODE_IS_PADDED {
            // SAFETY: the two immediate bytes and successor are covered by
            // CODE_PADDING_BYTES even at the last opcode. Padding is STOP.
            let [hi, lo, next] = unsafe { self.ip.cast::<[u8; 3]>().read() };
            if next == opcodes::MUL {
                use core::any::TypeId;
                use zk_ee::reference_implementations::GasOnlyResources;
                const GAS: u64 = gas_constants::VERYLOW + gas_constants::LOW;
                if TypeId::of::<S::Resources>() == TypeId::of::<GasOnlyResources>()
                    && self.stack.depth.wrapping_sub(1) < crate::STACK_SIZE - 1
                    && self.gas_left() >= GAS
                {
                    super::hot::spend_gas(&mut self.resources, GAS)?;
                    self.ip = self.ip.wrapping_add(3);
                    Self::mul_by_word(
                        self.stack.top_mut()?.as_limbs_mut(),
                        u64::from(u16::from_be_bytes([hi, lo])),
                    );
                    return Ok(());
                }
            }
            if matches!(next, opcodes::JUMP | opcodes::JUMPI) {
                return self.push_jump(cold, u16::from_be_bytes([hi, lo]), next, None);
            }
        }
        self.push_small::<2>()
    }

    #[inline(always)]
    fn mul_by_word(limbs: &mut [u64; 4], factor: u64) {
        let factor = u128::from(factor);
        let mut carry = 0;
        // The incoming carry is at most the factor, so the sum fits in u128.
        for limb in limbs {
            let product = u128::from(*limb) * factor + carry;
            *limb = product as u64;
            carry = product >> 64;
        }
    }

    /// Leave the condition in its stack slot until JUMPI succeeds. On an exceptional
    /// exit the frame must contain the same initialized prefix as single stepping.
    #[inline(always)]
    fn push_jump(
        &mut self,
        cold: &ColdFrameParts<'_, S>,
        dest: u16,
        jump: u8,
        condition: Option<bool>,
    ) -> InstructionResult {
        let conditional = jump == opcodes::JUMPI;
        if self.stack.depth >= crate::STACK_SIZE || (conditional && self.stack.depth == 0) {
            if let Some(value) = condition {
                Self::write_bool(self.stack.top_mut()?, value);
            }
            return self.push_small::<2>();
        }
        if let Err(code) = charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            PUSH_NATIVE_COSTS[2],
        ) {
            if let Some(value) = condition {
                Self::write_bool(self.stack.top_mut()?, value);
            }
            return Err(code);
        }

        self.ip = self.ip.wrapping_add(3);
        let charge = if conditional {
            charge_step(&mut self.resources, gas_constants::HIGH, JUMPI_NATIVE_COST)
        } else {
            charge_step(&mut self.resources, gas_constants::MID, JUMP_NATIVE_COST)
        };
        if let Err(code) = charge {
            if let Some(value) = condition {
                Self::write_bool(self.stack.top_mut()?, value);
            }
            self.stack.push_u64(dest.into())?;
            return Err(code);
        }
        if conditional {
            let operand = self.stack.pop_1()?;
            if !condition.unwrap_or_else(|| !operand.is_zero()) {
                return Ok(());
            }
        }
        self.jump_to(cold, dest.into())
    }

    /// The jump is taken to the valid `dest`
    #[inline(always)]
    fn land_on_jumpdest(&mut self, cold: &ColdFrameParts<'_, S>, dest: usize) -> InstructionResult {
        let start = cold.code_buffer.as_ptr();
        if FUSE_JUMPS {
            self.ip = start.wrapping_add(dest + 1);
            self.jumpdest()?;
        } else if INLINE_JUMPDEST {
            // Charged separately from the JUMP / JUMPI base, so an invalid destination or the
            // not-taken branch doesn't pay JUMPDEST gas/native.
            spend_gas_and_native(
                &mut self.resources,
                gas_constants::JUMPDEST,
                JUMPDEST_NATIVE_COST,
            )?;
            self.ip = start.wrapping_add(dest + 1);
            // Synthetic cycle_marker pair, so the proving-side marker count balances the
            // host-side one, where JUMPDEST is still dispatched.
            cycle_marker::opcode_start!();
            cycle_marker::opcode_end!("JUMPDEST");
        } else {
            self.ip = start.wrapping_add(dest);
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn jump(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::MID, JUMP_NATIVE_COST)?;
        let dest = self.stack.pop_1()?;
        let dest = cast_to_usize(dest, EvmError::InvalidJump.into())?;
        self.jump_to(cold, dest)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn jumpi(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::HIGH, JUMPI_NATIVE_COST)?;
        let (dest, value) = self.stack.pop_2()?;
        if value.is_zero() {
            return Ok(());
        }
        let dest = cast_to_usize(dest, EvmError::InvalidJump.into())?;
        self.jump_to(cold, dest)
    }

    /// Dispatched on the host for every jump target, and on the proving target only when
    /// execution falls through onto a JUMPDEST byte
    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn jumpdest(&mut self) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::JUMPDEST,
            JUMPDEST_NATIVE_COST,
        )
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn pc(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::BASE, PC_NATIVE_COST)?;
        let pc = self.ip.addr() - cold.code_buffer.as_ptr().addr() - 1;
        self.stack.push_u64(pc as u64)
    }

    #[inline(never)]
    unsafe fn read_unaligned_word(src: *const u8, top: *mut U256) {
        // SAFETY: the caller checked that the heap covers the full input word.
        unsafe { read_be_word(src, top) }
    }

    /// The caller supplies an initialized stack word and a disjoint,
    /// eight-byte-aligned destination writable for 32 bytes.
    #[inline(always)]
    unsafe fn write_aligned_word(value: *const U256, dst: *mut u8) {
        let ptr = dst.cast::<u64>();
        for i in 0..4 {
            // SAFETY: the two disjoint words cover all four aligned lanes.
            unsafe { ptr.add(i).write(value.cast::<u64>().add(3 - i).read().to_be()) };
        }
    }

    #[inline(never)]
    unsafe fn write_unaligned_word(value: *mut U256, dst: *mut u8) {
        // SAFETY: the popped value is scratch and the heap covers the full output word.
        unsafe { write_be_word(value, dst) }
    }

    // --- memory --------------------------------------------------------------------------

    /// Makes sure the heap covers `..max_offset` (the end of the accessed range, computed
    /// once with a saturating add), growing (and charging) if needed
    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn ensure_heap(
        &mut self,
        cold: &mut ColdFrameParts<'_, S>,
        max_offset: usize,
    ) -> InstructionResult {
        // the heap length is a multiple of 32, so this is the same test as after rounding up
        if max_offset > cold.heap.len() {
            let len = cold.heap.len();
            if FUSE_JUMPS && len <= u32::MAX as usize - 63 && max_offset <= len + 32 {
                let new_len = len + 32;
                super::hot::pay_for_memory_growth(
                    &mut self.resources, &mut cold.gas_paid_for_heap_growth, len, new_len,
                )?;
                if new_len >= cold.heap.capacity() {
                    return Err(ExitCode::EvmError(EvmError::OutOfGas));
                }
                let base = cold.heap.memory_mut().as_mut_ptr().cast::<u8>();
                // SAFETY: the aligned heap has a whole free slot after the initialized prefix.
                unsafe {
                    U256::write_zero_into_ptr(base.add(len).cast::<U256>());
                    cold.heap.set_len(new_len);
                }
                return Ok(());
            }
            // the resources go by value and come back: nothing of the hot state is
            // addressed, so the call spills nothing of it
            let resources = core::mem::replace(&mut self.resources, S::Resources::empty());
            let (resources, result) = resize_heap_by_value(cold, resources, max_offset);
            self.resources = resources;
            result
        } else {
            Ok(())
        }
    }

    #[inline(always)]
    fn word_end(index: usize) -> usize {
        if FUSE_JUMPS {
            // The proving path rejects indices above u32::MAX before expansion.
            index + 32
        } else {
            index.saturating_add(32)
        }
    }

    #[inline(always)]
    fn heap_index(value: &U256) -> Result<usize, ExitCode> {
        if FUSE_JUMPS {
            let &[lo, b, c, d] = value.as_limbs();
            if ((lo >> 32) | b | c | d) == 0 {
                return Ok(lo as usize);
            }
            return Err(EvmError::InvalidOperandOOG.into());
        }
        cast_to_usize(value, EvmError::InvalidOperandOOG.into())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn mload(&mut self, cold: &mut ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            MLOAD_NATIVE_COST,
        )?;
        let top = self.stack.top_ptr()?;
        // SAFETY: an initialized slot of the stack
        let index = Self::heap_index(unsafe { &*top })?;
        self.ensure_heap(cold, Self::word_end(index))?;
        // SAFETY: the heap covers `index..index + 32`
        unsafe {
            let src = cold.heap.as_ptr().add(index);
            if FUSE_JUMPS && src.cast::<u64>().is_aligned() {
                let ptr = src.cast::<u64>();
                for i in 0..4 {
                    top.cast::<u64>().add(3 - i).write(ptr.add(i).read().to_be());
                }
            } else {
                Self::read_unaligned_word(src, top);
            }
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn mstore(&mut self, cold: &mut ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            MSTORE_NATIVE_COST,
        )?;
        let (index, value) = self.stack.pop_2_ptr()?;
        // SAFETY: initialized slots of the stack, still valid after the pop
        let index = Self::heap_index(unsafe { &*index })?;
        let end = Self::word_end(index);
        if FUSE_JUMPS && end <= cold.heap.len() && index.is_multiple_of(8) {
            // SAFETY: the initialized heap covers the destination and its
            // base is word-aligned. The popped slot remains readable.
            unsafe {
                Self::write_aligned_word(value, cold.heap.as_mut_ptr().add(index));
            }
            return Ok(());
        }
        self.ensure_heap(cold, end)?;
        // SAFETY: the heap covers `index..index + 32`; the popped value slot is scratch
        unsafe {
            let dst = cold.heap.as_mut_ptr().add(index);
            if FUSE_JUMPS && dst.cast::<u64>().is_aligned() {
                Self::write_aligned_word(value, dst);
            } else {
                Self::write_unaligned_word(value.cast_mut(), dst);
            }
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn mstore8(&mut self, cold: &mut ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            MSTORE8_NATIVE_COST,
        )?;
        let (index, value) = self.stack.pop_2()?;
        let index = cast_to_usize(index, EvmError::InvalidOperandOOG.into())?;
        let value = value.byte(0);
        self.ensure_heap(cold, index.saturating_add(1))?;
        // SAFETY: the heap covers `index`
        unsafe { cold.heap.as_mut_ptr().add(index).write(value) };
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn msize(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::BASE, MSIZE_NATIVE_COST)?;
        let len = cold.heap.len();
        debug_assert!(len.next_multiple_of(32) == len);
        self.stack.push_u64(len as u64)
    }

    // --- frame environment ---------------------------------------------------------------

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn address(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::BASE,
            ADDRESS_NATIVE_COST,
        )?;
        self.stack.push_b160(cold.address)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn caller(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::BASE, CALLER_NATIVE_COST)?;
        self.stack.push_b160(cold.caller)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn callvalue(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::BASE,
            CALLVALUE_NATIVE_COST,
        )?;
        self.stack.push(&cold.call_value)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn calldatasize(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::BASE,
            CALLDATASIZE_NATIVE_COST,
        )?;
        self.stack.push_u64(cold.calldata.len() as u64)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn calldataload(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::VERYLOW,
            CALLDATALOAD_NATIVE_COST,
        )?;
        let top = self.stack.top_ptr()?;
        let calldata = cold.calldata;
        // SAFETY: an initialized slot of the stack
        let index = unsafe { &*top }.try_to_usize();
        match index {
            Some(index) if index < calldata.len() => {
                let have = 32.min(calldata.len() - index);
                if have == 32 {
                    // SAFETY: 32 bytes of calldata from `index`
                    unsafe { read_be_word(calldata.as_ptr().add(index), top) };
                } else {
                    // SAFETY: the slot is zeroed, then `have` bytes of calldata are written
                    // reversed at the top of the value
                    unsafe {
                        U256::write_zero_into_ptr(top);
                        let src = calldata.as_ptr().add(index);
                        let dst = top.cast::<u8>();
                        for i in 0..have {
                            dst.add(31 - i).write(src.add(i).read());
                        }
                    }
                }
            }
            // virtual zero-pad
            _ => unsafe { U256::write_zero_into_ptr(top) },
        }
        Ok(())
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn codesize(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::BASE,
            CODESIZE_NATIVE_COST,
        )?;
        self.stack
            .push_u64(cold.bytecode_preprocessing.original_bytecode_len as u64)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn returndatasize(&mut self, cold: &ColdFrameParts<'_, S>) -> InstructionResult {
        charge_step(
            &mut self.resources,
            gas_constants::BASE,
            RETURNDATASIZE_NATIVE_COST,
        )?;
        self.stack.push_u64(cold.returndata.len() as u64)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn gas(&mut self) -> InstructionResult {
        charge_step(&mut self.resources, gas_constants::BASE, GAS_NATIVE_COST)?;
        let gas_left = self.gas_left();
        self.stack.push_u64(gas_left)
    }

    #[cfg_attr(not(opcode_profile), inline(always))]
    #[cfg_attr(opcode_profile, inline(never))]
    pub fn stop(&mut self) -> InstructionResult {
        spend_native(&mut self.resources, STEP_NATIVE_COST)?;
        Err(ExitCode::Stop)
    }
}
