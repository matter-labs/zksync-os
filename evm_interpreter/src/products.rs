//! Optional decoded PUSH32 products in the local executable code cache.
//!
//! The opcode walk advances 33 bytes on PUSH32, so at most one fits in
//! each 32-byte bucket. The first word tags the exact immediate offset
//! (zero is absent). Its low byte gives the depth below a pending product
//! for a DUP3..DUP16 MUL ADD continuation, zero for all other products.
//! The remaining words are the constant in least-significant-limb order.

use crate::{opcodes::*, U256};

#[cfg(target_pointer_width = "64")]
pub const fn words(code_len: usize) -> usize {
    code_len.div_ceil(32) * 5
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
/// boundaries. Even the last, incomplete PUSH may contain opcode bytes.
#[cfg(target_pointer_width = "64")]
pub fn decode(code: &[u8], table: &mut [usize]) {
    let mut pc = 0;
    while let Some(&op) = code.get(pc) {
        if op == PUSH32 {
            if let Some([_, bytes @ .., dup, MUL]) = code[pc..].first_chunk::<35>() {
                if (DUP2..=DUP16).contains(dup) {
                    let depth = if code.get(pc + 35) == Some(&ADD) {
                        usize::from(*dup - DUP2)
                    } else {
                        0
                    };
                    let i = (pc >> 5) * 5;
                    table[i] = ((pc + 1) << 8) | depth;
                    let limbs = *U256::from_be_bytes(bytes).as_limbs();
                    table[i + 1..i + 5].copy_from_slice(&limbs.map(|x| x as usize));
                }
            }
        }
        pc += 1 + if (PUSH1..=PUSH32).contains(&op) {
            usize::from(op - PUSH1 + 1)
        } else {
            0
        };
    }
}

/// The local cache adds the table between STOP padding and the jump bitmap.
#[cfg(target_pointer_width = "64")]
#[inline(always)]
pub fn table(bytes: &[u8], code_len: usize, bitmap_len: usize) -> &[[usize; 5]] {
    let start = (code_len + crate::CODE_PADDING_BYTES).next_multiple_of(16);
    let end = bytes.len() - bitmap_len;
    if end <= start || end - start != 8 * words(code_len) {
        return &[];
    }
    // SAFETY: every input bit pattern is a valid array of usize.
    match unsafe { bytes[start..end].align_to::<[usize; 5]>() } {
        ([], entries, []) => entries,
        _ => &[],
    }
}

#[inline(always)]
pub(crate) fn lookup(table: &[[usize; 5]], pc: usize) -> Option<(usize, U256)> {
    let &[tag, a, b, c, d] = table.get(pc >> 5)?;
    if tag >> 8 != pc + 1 {
        return None;
    }
    Some((
        tag & 255,
        U256::from_limbs([a as u64, b as u64, c as u64, d as u64]),
    ))
}
