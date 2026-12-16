//! Optional decoded PUSH32 products in the local executable code cache.
//!
//! Each 32-byte bucket has at most one PUSH32. The index tags the exact
//! immediate offset (zero means absent) and stores a 16-bit word offset
//! into the packed records. A record holds a continuation depth and four
//! limbs. Gaps, new heads and DUP2 have depth zero and stop accumulation.

use crate::opcodes::*;
#[cfg(target_pointer_width = "64")]
use crate::U256;

#[cfg(target_pointer_width = "64")]
pub const fn words(code_len: usize) -> usize {
    code_len.div_ceil(32) * 6
}

// A sparse sample gates the second pass. A false hit costs space and
// decoding time only, since the table walk checks actual opcode boundaries.
pub fn worth_decoding(mut code: &[u8]) -> bool {
    // A continuation takes 36 bytes. A stride of two terms plus one
    // visits each possible alignment in a long chain.
    while let Some((chunk, rest)) = code.split_first_chunk::<{ 8 * 73 }>() {
        for i in 0..8 {
            let at = i * 73;
            if chunk[at] == PUSH32
                && (DUP3..=DUP16).contains(&chunk[at + 33])
                && chunk[at + 34] == MUL
                && chunk[at + 35] == ADD
            {
                return true;
            }
        }
        code = rest;
    }
    false
}

/// Populate zeroed storage of `words(code.len())` words, walking only opcode
/// boundaries. Return whether there is an adjacent product continuation.
#[cfg(target_pointer_width = "64")]
pub fn decode(code: &[u8], table: &mut [usize]) -> bool {
    const { assert!(words(crate::MAX_CODE_SIZE) <= u16::MAX as usize) }
    if code.len() > crate::MAX_CODE_SIZE {
        return false;
    }
    let mut linked = false;
    let (index, entries) = table.split_at_mut(code.len().div_ceil(32));
    let mut cursor = 0;
    let mut next = None;
    let mut pc = 0;
    while let Some(&op) = code.get(pc) {
        if op == PUSH32 {
            if let Some([_, bytes @ .., dup, MUL]) = code[pc..].first_chunk::<35>() {
                if (DUP2..=DUP16).contains(dup) {
                    let add = code.get(pc + 35) == Some(&ADD);
                    let depth = if add && next == Some(pc) {
                        usize::from(*dup - DUP2)
                    } else {
                        0
                    };
                    linked |= depth != 0;
                    index[pc >> 5] = ((pc + 1) << 16) | cursor;
                    entries[cursor] = depth;
                    let limbs = *U256::from_be_bytes(bytes).as_limbs();
                    entries[cursor + 1..cursor + 5].copy_from_slice(&limbs.map(|x| x as usize));
                    cursor += 5;
                    next = Some(pc + 35 + usize::from(add));
                }
            }
        }
        pc += 1 + if (PUSH1..=PUSH32).contains(&op) {
            usize::from(op - PUSH1 + 1)
        } else {
            0
        };
    }
    linked
}

// Only locally prepared buffers can extend beyond code, padding and bitmap.
// An ordinary bitmap is one word per 64 bytes, smaller than the table alone.
#[inline(always)]
pub(crate) fn lookup(bytes: &[u8], code_len: usize, pc: usize) -> &[usize] {
    #[cfg(target_pointer_width = "64")]
    {
        let start = (code_len + crate::CODE_PADDING_BYTES).next_multiple_of(16);
        let end = start + 8 * words(code_len);
        if bytes.len() < end {
            return &[];
        }
        // SAFETY: all bit patterns are valid words.
        let ([], table, []) = (unsafe { bytes[start..end].align_to::<usize>() }) else {
            return &[];
        };
        let (index, entries) = table.split_at(code_len.div_ceil(32));
        let tag = index[pc >> 5];
        if tag >> 16 == pc + 1 {
            return &entries[tag & 65535..];
        }
    }
    &[]
}
