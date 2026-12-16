//! Binbender entry, advice and exit for the isolated RV64 port.
use core::arch::{asm, global_asm};
use core::ffi::c_void;

// SAFETY: the linker supplies disjoint code, data, stack and heap ranges.
// Startup runs once, with an aligned stack, and clears BSS before Rust.
global_asm!(
    ".section .text.entry,\"ax\"",
    ".global _start",
    "_start:",
    ".option push",
    ".option norelax",
    "la sp, __stack_top",
    "la gp, __global_pointer$",
    ".option pop",
    "la a0, __bss_start",
    "li a1, 0",
    "la a2, __bss_end",
    "sub a2, a2, a0",
    "call memset",
    "call bp_entry",
);

pub fn read_word() -> usize {
    let value: usize;
    // SAFETY: CSR 0x7c0 with rs1=x0 reads one private advice word.
    unsafe {
        asm!("csrrw {value}, 0x7c0, zero", value = out(reg) value,
             options(nomem, nostack));
    }
    value
}

pub fn write_word(value: u32) {
    // SAFETY: CSR 0x7c0 with rd=x0 sends a diagnostic/query word to the host.
    unsafe {
        asm!("csrrw zero, 0x7c0, {value}", value = in(reg) value as usize,
             options(nomem, nostack));
    }
}

#[no_mangle]
extern "C" fn bp_entry() -> ! {
    unsafe extern "C" {
        static mut __heap_start: usize;
        static mut __heap_end: usize;
    }
    // The linker reserves this heap exclusively for the OS allocator.
    let output = crate::main(&raw mut __heap_start, &raw mut __heap_end);
    // SAFETY: output is eight initialized u32s; t0 retains the pointer while
    // the output registers are loaded. The fixed success PC is outside code.
    unsafe {
        asm!(
            "lwu a0, 0(t0)", "lwu a1, 4(t0)",
            "lwu a2, 8(t0)", "lwu a3, 12(t0)",
            "lwu a4, 16(t0)", "lwu a5, 20(t0)",
            "lwu a6, 24(t0)", "lwu a7, 28(t0)",
            "li t1, 0x1ffffc", "jr t1",
            in("t0") output.as_ptr(), options(noreturn)
        );
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    struct Diagnostic;
    impl core::fmt::Write for Diagnostic {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            for byte in text.bytes() {
                write_word(u32::from(byte));
            }
            Ok(())
        }
    }
    use core::fmt::Write;
    write_word(0xffff_fffe);
    let _ = write!(Diagnostic, "{info}");
    // SAFETY: the failure PC is an unmapped instruction, distinct from the
    // success exit. A failed STF cannot be mistaken for a halted proof.
    unsafe {
        asm!("li t0, 0x1ffff8", "jr t0", options(noreturn));
    }
}
/// `memcmp` that compares word-aligned operands by words; the one of
/// compiler-builtins compares every byte. Equality tests of limbs and hashes
/// are 32 or more aligned bytes.
///
/// # Safety
/// Both pointers must be valid for reads of `len` bytes.
#[no_mangle]
unsafe extern "C" fn memcmp(left: *const c_void, right: *const c_void, len: usize) -> i32 {
    let left = left.cast::<u8>();
    let right = right.cast::<u8>();
    let mut offset = 0;
    if (left as usize | right as usize) & 7 == 0 {
        while len - offset >= 64 {
            let mut equal = true;
            for limb in 0..8 {
                let pos = offset + limb * 8;
                // SAFETY: the aligned 64-byte group is inside both inputs.
                let (a, b) = unsafe {
                    (
                        left.add(pos).cast::<u64>().read(),
                        right.add(pos).cast::<u64>().read(),
                    )
                };
                if a != b {
                    equal = false;
                    break;
                }
            }
            if !equal {
                break;
            }
            offset += 64;
        }
        while offset + 8 <= len {
            // SAFETY: both addresses are aligned for `u64`, and the eight bytes
            // from `offset` are inside the `len` the caller made readable.
            let (a, b) = unsafe {
                (
                    left.add(offset).cast::<u64>().read(),
                    right.add(offset).cast::<u64>().read(),
                )
            };
            if a != b {
                // The bytes below find the first difference in this word.
                break;
            }
            offset += 8;
        }
    }
    while offset < len {
        // SAFETY: `offset < len`.
        let (a, b) = unsafe { (*left.add(offset), *right.add(offset)) };
        if a != b {
            return i32::from(a) - i32::from(b);
        }
        offset += 1;
    }
    0
}

/// # Safety
/// As `memcmp`.
#[no_mangle]
unsafe extern "C" fn bcmp(left: *const c_void, right: *const c_void, len: usize) -> i32 {
    // SAFETY: the caller's contract is the one of `memcmp`.
    unsafe { memcmp(left, right, len) }
}
global_asm!(include_str!("memcpy.S"));
