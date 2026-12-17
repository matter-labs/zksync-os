#[cfg(all(target_arch = "riscv64", target_os = "none"))]
use super::{Allocator, EvmStack, STACK_SIZE, U256};

#[cfg(all(target_arch = "riscv64", target_os = "none"))]
impl<A: Allocator> EvmStack<A> {
    #[inline(always)]
    pub(crate) fn threaded<R: zk_ee::system::Resources>(
        &mut self,
        resources: &mut R,
        code: &[u8],
        pc: &mut usize,
        analysis: &crate::BytecodePreprocessingData<'_, A>,
        heap: &mut [u8],
    ) -> u8 {
        use crate::native_resource_constants::*;
        use zk_ee::system::{Computational, Ergs};
        const {
            assert!(core::mem::size_of::<U256>() == 32 && core::mem::align_of::<U256>() >= 8);
        }
        if *pc >= code.len() {
            return crate::opcodes::STOP;
        }
        let base = self.buffer.as_mut_ptr();
        let mut top = base.wrapping_add(self.len);
        let mut ip = code.as_ptr().wrapping_add(*pc);
        let bitmap = match analysis.jumpdest_bitmap.as_ref() {
            either::Either::Left(b) => b.as_words(),
            either::Either::Right(b) => b.as_words(),
        };
        let limit = code
            .len()
            .min(analysis.original_bytecode_len)
            .min(bitmap.len().saturating_mul(64));
        let mut gas = resources.ergs().0;
        let mut native = resources.native().as_u64();
        let op: usize;
        // SAFETY: the dispatcher checks fetch bounds, stack depth and capacity
        // before any access. Only the initialized stack prefix is read. Jumps
        // index the bitmap after checking the common code and bitmap limit.
        // Word loads and stores require the entire 32 bytes to fit in the
        // initialized heap within the EVM cap. The only other writable region
        // is the exclusive stack. The dispatch byte indexes a fixed 256-entry
        // table and the asm declares every changed register.
        // On exit top points just past the live stack, ip to the unpaid opcode.
        unsafe {
            core::arch::asm!(
                include_str!("threaded.S"),
                ip = inout(reg) ip,
                top = inout(reg) top,
                gas = inout(reg) gas,
                native = inout(reg) native,
                code = in(reg) code.as_ptr(),
                end = in(reg) code.as_ptr().wrapping_add(code.len()),
                bottom = in(reg) base,
                cap = in(reg) base.wrapping_add(STACK_SIZE),
                bits = in(reg) bitmap.as_ptr(),
                limit = in(reg) limit,
                heap = in(reg) heap.as_mut_ptr(),
                covered = in(reg) (heap.len().min(crate::utils::MEMORY_LIMIT as usize) & !31usize).saturating_sub(31),
                op = out(reg) op,
                table = out(reg) _,
                x = out(reg) _,
                y = out(reg) _,
                z = out(reg) _,
                w = out(reg) _,
                t = out(reg) _,
                step = const STEP_NATIVE_COST,
                ergs = const crate::ERGS_PER_GAS,
                options(nostack),
            );
        }
        self.len = (top as usize - base as usize) / 32;
        *pc = ip as usize - code.as_ptr() as usize;
        *resources = R::from_ergs_and_native(Ergs(gas), Computational::from_computational(native));
        op as u8
    }
}

#[cfg(test)]
mod tests {
    use crate::{gas_constants::*, native_resource_constants::*, opcodes as op};

    const SOURCE: &str = include_str!("threaded.S");

    #[test]
    fn opcode_table_covers_all_bytes_and_falls_back_on_other_handlers() {
        let entries = SOURCE
            .lines()
            .filter_map(|line| line.trim().strip_prefix(".dword "))
            .flat_map(|line| line.split(", "))
            .map(|s| s.strip_suffix('f').unwrap().parse::<usize>().unwrap())
            .collect::<std::vec::Vec<_>>();
        assert_eq!(entries.len(), 256);
        for byte in 0..=u8::MAX {
            let handler = match byte {
                op::DUP1..=op::SWAP16 => 200 + usize::from(byte - op::DUP1),
                op::POP => 35,
                op::PUSH0 => 36,
                op::PUSH1 => 37,
                op::PUSH2 => 38,
                op::JUMPDEST => 39,
                op::JUMP => 40,
                op::JUMPI => 41,
                op::ADD => 43,
                op::ISZERO => 44,
                op::EQ => 45,
                op::LT | op::GT => 48,
                op::AND => 50,
                op::OR => 71,
                op::XOR => 72,
                op::NOT => 73,
                op::SUB => 60,
                op::PUSH4 => 61,
                op::MLOAD => 62,
                op::MSTORE => 63,
                op::PUSH32 => 64,
                op::PUSH20 => 65,
                _ => 99,
            };
            assert_eq!(entries[usize::from(byte)], handler);
        }
    }

    #[test]
    fn each_fee_matches_the_interpreter_including_intermediate_steps() {
        assert_eq!(LT_NATIVE_COST, GT_NATIVE_COST);
        assert_eq!(AND_NATIVE_COST, OR_NATIVE_COST);
        assert_eq!(AND_NATIVE_COST, XOR_NATIVE_COST);
        let fees = SOURCE
            .lines()
            .filter_map(|l| l.trim().strip_prefix("fee "))
            .map(|l| {
                let (gas, native) = l.split_once(',').unwrap();
                (gas.parse::<u64>().unwrap(), native.parse::<u64>().unwrap())
            });
        // The macro adds the initial step to the native component.
        let expected = [
            (BASE, POP_NATIVE_COST),
            (BASE, PUSH_NATIVE_COSTS[0]),
            (
                5 * VERYLOW,
                3 * PUSH_NATIVE_COSTS[1] + SHL_NATIVE_COST + SUB_NATIVE_COST + 4 * STEP_NATIVE_COST,
            ),
            (
                3 * VERYLOW,
                PUSH_NATIVE_COSTS[1] + DUP_NATIVE_COST + ADD_NATIVE_COST + 2 * STEP_NATIVE_COST,
            ),
            (
                2 * VERYLOW,
                PUSH_NATIVE_COSTS[1] + ADD_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (
                2 * VERYLOW,
                PUSH_NATIVE_COSTS[1] + MSTORE_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (
                2 * VERYLOW,
                PUSH_NATIVE_COSTS[1] + MLOAD_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (VERYLOW, PUSH_NATIVE_COSTS[1]),
            (
                2 * VERYLOW,
                PUSH_NATIVE_COSTS[1] + SHL_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (
                2 * VERYLOW,
                PUSH_NATIVE_COSTS[1] + SHR_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (
                VERYLOW + MID + JUMPDEST,
                PUSH_NATIVE_COSTS[2]
                    + JUMP_NATIVE_COST
                    + JUMPDEST_NATIVE_COST
                    + 2 * STEP_NATIVE_COST,
            ),
            (
                VERYLOW + HIGH + JUMPDEST,
                PUSH_NATIVE_COSTS[2]
                    + JUMPI_NATIVE_COST
                    + JUMPDEST_NATIVE_COST
                    + 2 * STEP_NATIVE_COST,
            ),
            (
                VERYLOW + HIGH,
                PUSH_NATIVE_COSTS[2] + JUMPI_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (VERYLOW, PUSH_NATIVE_COSTS[2]),
            (JUMPDEST, JUMPDEST_NATIVE_COST),
            (
                MID + JUMPDEST,
                JUMP_NATIVE_COST + JUMPDEST_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (
                HIGH + JUMPDEST,
                JUMPI_NATIVE_COST + JUMPDEST_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (HIGH, JUMPI_NATIVE_COST),
            (VERYLOW, ADD_NATIVE_COST),
            (
                2 * VERYLOW + HIGH,
                ISZERO_NATIVE_COST
                    + PUSH_NATIVE_COSTS[2]
                    + JUMPI_NATIVE_COST
                    + 2 * STEP_NATIVE_COST,
            ),
            (VERYLOW, ISZERO_NATIVE_COST),
            (VERYLOW, EQ_NATIVE_COST),
            (VERYLOW, LT_NATIVE_COST),
            (VERYLOW, AND_NATIVE_COST),
            (VERYLOW, NOT_NATIVE_COST),
            (VERYLOW, SUB_NATIVE_COST),
            (
                2 * VERYLOW,
                PUSH_NATIVE_COSTS[4] + EQ_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (
                2 * VERYLOW,
                PUSH_NATIVE_COSTS[4] + GT_NATIVE_COST + STEP_NATIVE_COST,
            ),
            (VERYLOW, PUSH_NATIVE_COSTS[4]),
            (VERYLOW, MLOAD_NATIVE_COST),
            (VERYLOW, PUSH_NATIVE_COSTS[32]),
            (VERYLOW, PUSH_NATIVE_COSTS[20]),
            (VERYLOW, MSTORE_NATIVE_COST),
            (VERYLOW, DUP_NATIVE_COST),
            (VERYLOW, SWAP_NATIVE_COST),
        ];
        assert!(fees.eq(expected));
    }
}
