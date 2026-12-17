//! `cfg(earthbender_carry_ops)`: the `earthbender_carry_ops` feature on `riscv64`, where `U256` is
//! the integer on the carry-flag instructions of the RV64 machine of Earthbender
//! (`src/earthbender`). The same feature name selects those instructions in airbender-crypto.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(earthbender_carry_ops)");
    println!("cargo::rerun-if-changed=build.rs");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let carry_ops = std::env::var_os("CARGO_FEATURE_EARTHBENDER_CARRY_OPS").is_some();
    if arch == "riscv64" && carry_ops {
        println!("cargo::rustc-cfg=earthbender_carry_ops");
    }
}
