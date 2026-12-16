use super::*;
use native_resource_constants::*;

#[inline(always)]
fn load_immediate(bytes: &[u8]) -> U256 {
    match bytes.len() {
        32 => load_word(bytes.first_chunk().unwrap()),
        20 => U256::from_limbs([
            load_limb(&bytes[12..20]),
            load_limb(&bytes[4..12]),
            load_limb(&bytes[..4]),
            0,
        ]),
        _ => unreachable!(),
    }
}

impl<S: EthereumLikeTypes> Interpreter<'_, S> {
    pub fn pop(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::BASE, POP_NATIVE_COST)?;
        self.stack.pop_and_ignore()
    }

    /// Introduce a new instruction which pushes the constant value 0 onto the stack
    pub fn push0(&mut self) -> InstructionResult {
        // EIP-3855: PUSH0 instruction
        self.gas
            .spend_gas_and_native(gas_constants::BASE, PUSH0_NATIVE_COST)?;
        self.stack.push_zero()
    }

    /// Specialized PUSH1 that avoids the bytereverse+shift overhead of the generic path.
    /// For a single byte, bytereverse+shift is a no-op round-trip.
    pub fn push1(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, PUSH_NATIVE_COSTS[1])?;
        let start = self.instruction_pointer;

        let byte_val = self.bytecode.get(start).copied().unwrap_or(0);

        self.instruction_pointer += 1;
        self.stack.push_u64(byte_val as u64)
    }

    /// Specialized PUSH2: assemble a u64 from up to 2 big-endian bytes and push directly,
    /// skipping the generic path's U256 copy + bytereverse + shift. Missing bytes at the
    /// end of the bytecode are treated as zero (matching the generic path's right-padding).
    pub fn push2(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, PUSH_NATIVE_COSTS[2])?;
        let start = self.instruction_pointer;

        let b0 = self.bytecode.get(start).copied().unwrap_or(0);
        let b1 = self.bytecode.get(start + 1).copied().unwrap_or(0);
        let val = ((b0 as u64) << 8) | (b1 as u64);

        self.instruction_pointer += 2;
        self.stack.push_u64(val)
    }

    /// Specialized PUSH<N> for `N` in `3..=8`: assemble a u64 from up to N big-endian
    /// bytes and push it directly, skipping the generic path's U256 copy +
    /// bytereverse + shift. Missing bytes at the end of the bytecode are treated as
    /// zero (matching the generic path's right-padding).
    pub fn push_small<const N: usize>(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, PUSH_NATIVE_COSTS[N])?;
        let start = self.instruction_pointer;

        let val: u64 = if let Some(chunk) = self.bytecode.get(start..start + N) {
            // Common case: all N bytes are in bounds. Place them in the high end of
            // an 8-byte buffer so that from_be_bytes reads them as a big-endian
            // integer with zero padding in the unused low slots.
            let mut bytes = [0u8; 8];
            bytes[8 - N..].copy_from_slice(chunk);
            u64::from_be_bytes(bytes)
        } else {
            // Truncated bytecode: pad missing trailing bytes with zero.
            let mut acc: u64 = 0;
            for i in 0..N {
                let b = self.bytecode.get(start + i).copied().unwrap_or(0);
                acc = (acc << 8) | (b as u64);
            }
            acc
        };

        self.instruction_pointer += N;
        self.stack.push_u64(val)
    }

    pub fn push<const N: usize>(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, PUSH_NATIVE_COSTS[N])?;
        let start = self.instruction_pointer;

        if cfg!(target_arch = "riscv64") && (N == 20 || N == 32) {
            if let Some(bytes) = self.bytecode.get(start..start + N) {
                let value = load_immediate(bytes);
                self.instruction_pointer += N;
                return self.stack.push(&value);
            }
        }

        let mut value = U256::zero();

        match self.bytecode.get(start) {
            Some(src) => {
                // we read is as LE, and then bytereverse
                let to_copy = core::cmp::min(N, self.bytecode.len() - self.instruction_pointer);
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        src as *const u8,
                        value.as_limbs_mut().as_mut_ptr().cast::<u8>(),
                        to_copy,
                    );
                }
                crate::utils::bytereverse_u256(&mut value);
                value >>= ((32 - N) * 8) as u32;
            }
            None => {
                // start is out of bounds of the bytecode buffer,
                // 0 will be pushed
            }
        }

        self.instruction_pointer += N;
        self.stack.push(&value)
    }

    pub fn dup<const N: usize>(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, DUP_NATIVE_COST)?;
        self.stack.dup(N)
    }

    pub fn swap<const N: usize>(&mut self) -> InstructionResult {
        self.gas
            .spend_gas_and_native(gas_constants::VERYLOW, SWAP_NATIVE_COST)?;
        self.stack.swap(N)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_and_word_pushes_are_left_zero_extended() {
        for len in [20, 32] {
            for bit in 0..8 * len {
                let mut padded = [0; 32];
                padded[32 - len + bit / 8] = 1 << (bit % 8);
                assert_eq!(
                    load_immediate(&padded[32 - len..]),
                    U256::from_be_bytes(&padded)
                );
            }
        }
    }
}
