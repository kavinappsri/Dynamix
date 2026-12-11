use std::env;

fn main() {
    for script in ["asm/aarch64/aarch64_linker.ld", "asm/armv7/armv7_linker.ld", "asm/x86_64/x86_64_linker.ld"] {
        println!("cargo::rerun-if-changed={script}");
    }
    println!("cargo::rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") {
        println!("cargo::rustc-link-arg-bins=-zmax-page-size=4096");
        println!("cargo::rustc-link-arg-bins=-no-pie");
        println!("cargo::rustc-link-arg-bins=-znorelro");
    }
}
