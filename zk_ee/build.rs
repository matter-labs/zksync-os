//! Sets `cfg(proving_target)`: the build is a guest of a proving machine, with no tracer to
//! serve. That is every `riscv32` build, and a `riscv64` build with the `binbender-guest`
//! feature (a `riscv64` build without it is a host like any other).

fn main() {
    println!("cargo::rustc-check-cfg=cfg(proving_target)");
    println!("cargo::rerun-if-changed=build.rs");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let binbender_guest = std::env::var_os("CARGO_FEATURE_BINBENDER_GUEST").is_some();
    if arch == "riscv32" || (arch == "riscv64" && binbender_guest) {
        println!("cargo::rustc-cfg=proving_target");
    }
}
