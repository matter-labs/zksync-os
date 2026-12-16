#![no_std]
#![no_main]
mod bp_runtime;
use proof_running_system::system::bootloader::{
    init_allocator, run_proving_with_oracle, OptionalGlobalAllocator,
};

#[global_allocator]
static GLOBAL_ALLOC: OptionalGlobalAllocator = OptionalGlobalAllocator;

#[derive(Clone, Copy, Debug)]
struct Advice;

impl proof_running_system::io_oracle::NonDeterminismCSRSourceImplementation for Advice {
    const PACKED_RESPONSES: bool = cfg!(feature = "rv64-packed-advice");

    #[inline(always)]
    fn csr_read_impl() -> usize {
        let word = bp_runtime::read_word();
        if Self::PACKED_RESPONSES {
            word
        } else {
            u32::try_from(word).expect("advice word exceeds u32") as usize
        }
    }
    #[inline(always)]
    fn csr_write_impl(value: usize) {
        bp_runtime::write_word(u32::try_from(value).unwrap());
    }
}

fn main(heap_start: *mut usize, heap_end: *mut usize) -> [u32; 8] {
    // SAFETY: the linker supplies the guest's exclusive allocator range.
    unsafe { init_allocator(heap_start, heap_end) };
    let oracle = proof_running_system::io_oracle::CsrBasedIOOracle::<Advice>::init();
    #[cfg(feature = "multiblock-batch")]
    let oracle = {
        use proof_running_system::zk_ee::oracle::verified_code::VerifiedCode;
        static mut CODE: VerifiedCode = VerifiedCode::empty();
        // SAFETY: single-threaded startup enters main exactly once. Only the
        // batch oracle owns this reference, and no block can keep a borrow.
        oracle.with_verified_code(unsafe { &mut *(&raw mut CODE) })
    };
    run_proving_with_oracle::<Advice, proof_running_system::zk_ee::system::NullLogger>(oracle)
}
