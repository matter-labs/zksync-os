use crate::i256::*;
use crate::*;

pub mod arithmetic;
pub mod bitwise;
pub mod control_flow;
pub mod environment;
pub mod heap;
pub mod host;
pub mod stack;
pub mod system;

#[inline(always)]
fn load_word(bytes: &[u8; 32]) -> U256 {
    if cfg!(any(test, target_arch = "riscv64")) {
        // Assemble bytes in big-endian order to avoid an unaligned load followed
        // by a software byte swap on each limb.
        let (words, _) = bytes.as_chunks::<8>();
        U256::from_limbs(core::array::from_fn(|i| load_limb(&words[3 - i])))
    } else {
        U256::from_be_bytes(bytes)
    }
}

#[inline(always)]
fn load_limb(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b))
}
