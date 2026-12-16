use crate::gas::gas_utils;

use super::*;
use native_resource_constants::*;
use zk_ee::system::System;

#[inline(always)]
fn load_heap_word(bytes: &[u8; 32]) -> U256 {
    if cfg!(any(test, target_arch = "riscv64")) {
        // Assemble bytes in big-endian order to avoid an unaligned load followed
        // by a software byte swap on each limb.
        let (words, _) = bytes.as_chunks::<8>();
        U256::from_limbs(core::array::from_fn(|i| {
            words[3 - i]
                .iter()
                .fold(0u64, |acc, &b| (acc << 8) | u64::from(b))
        }))
    } else {
        U256::from_be_bytes(bytes)
    }
}

impl<S: EthereumLikeTypes> Interpreter<'_, S> {
    pub fn mload(&mut self, system: &mut System<S>) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, MLOAD_NATIVE_COST)?;
        let stack_top = self.stack.top_mut()?;
        let index = Self::cast_to_usize(stack_top, EvmError::InvalidOperandOOG.into())?;
        Self::resize_heap_implementation(&mut self.heap, &mut self.gas, index, 32)?;
        let bytes = self.heap[index..index + 32].first_chunk::<32>().unwrap();
        let value = load_heap_word(bytes);

        if Self::PRINT_OPCODES {
            use core::fmt::Write;
            use zk_ee::system_log;
            system_log!(system, " offset: {index}, read value: 0x{value:0x}");
        }

        *stack_top = value;
        Ok(())
    }

    pub fn mstore(&mut self, system: &mut System<S>) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, MSTORE_NATIVE_COST)?;
        let (index, value) = self.stack.pop_2()?;
        let mut le_value = value.clone();
        let index = Self::cast_to_usize(index, EvmError::InvalidOperandOOG.into())?;

        self.resize_heap(index, 32)?;

        unsafe {
            le_value.bytereverse();
            let src = le_value.as_le_bytes_ref().as_ptr();
            let dst = self.heap().as_mut_ptr().add(index);
            core::ptr::copy_nonoverlapping(src, dst, 32);
        }

        if Self::PRINT_OPCODES {
            use core::fmt::Write;
            use zk_ee::system_log;
            system_log!(system, " offset: {index}, stored value: 0x{le_value:0x}");
        }

        Ok(())
    }

    pub fn mstore8(&mut self, system: &mut System<S>) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, MSTORE8_NATIVE_COST)?;
        let (index, value) = self.stack.pop_2()?;
        let index = Self::cast_to_usize(&index, EvmError::InvalidOperandOOG.into())?;
        let value = value.byte(0);
        self.resize_heap(index, 1)?;

        self.heap()[index] = value;

        if Self::PRINT_OPCODES {
            use core::fmt::Write;
            use zk_ee::system_log;
            system_log!(system, " offset: {index}, stored byte: 0x{value:0x}");
        }

        Ok(())
    }

    pub fn msize(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::BASE, MSIZE_NATIVE_COST)?;
        let len = self.memory_len();
        debug_assert!(len.next_multiple_of(32) == len);
        self.stack.push_u64(len as u64)
    }

    pub fn mcopy(&mut self) -> InstructionResult {
        let (dst_offset, src_offset, len) = self.stack.pop_3()?;

        let len_u64 = Self::cast_to_u64(&len, EvmError::InvalidOperandOOG.into())?;
        let (gas_cost, native_cost) = gas_utils::copy_cost_plus_very_low_gas(len_u64)?;
        let native_cost = native_cost
            .checked_add(MCOPY_NATIVE_COST)
            .ok_or(EvmError::OutOfGas)?;
        self.gas.spend_gas_and_native(gas_cost, native_cost)?;
        let len = Self::cast_to_usize(&len, EvmError::InvalidOperandOOG.into())?;

        if len == 0 {
            return Ok(());
        }

        let dst_offset = Self::cast_to_usize(&dst_offset, EvmError::InvalidOperandOOG.into())?;
        let src_offset = Self::cast_to_usize(&src_offset, EvmError::InvalidOperandOOG.into())?;
        self.resize_heap(core::cmp::max(dst_offset, src_offset), len)?;
        unsafe {
            let src_ptr = self.heap().as_ptr().add(src_offset);
            let dst_ptr = self.heap().as_mut_ptr().add(dst_offset);
            // Potentially overlapping
            core::ptr::copy(src_ptr, dst_ptr, len);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_word_loads_match_big_endian_at_every_alignment() {
        let bytes: [u8; 40] = core::array::from_fn(|i| (i as u8).wrapping_mul(175));
        for offset in 0..8 {
            let word = bytes[offset..].first_chunk::<32>().unwrap();
            assert_eq!(load_heap_word(word), U256::from_be_bytes(word));
        }
        for i in 0..256 {
            let mut word = [0; 32];
            word[i / 8] = 1 << (i % 8);
            assert_eq!(load_heap_word(&word), U256::from_be_bytes(&word));
        }
    }
}
