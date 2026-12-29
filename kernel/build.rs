use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    // The architecture crate owns the memory layout, so it supplies the linker
    // script and any extra link arguments its target needs.
    let script = env::var("DEP_DX_ARCH_LINKER_SCRIPT")
        .expect("dx-arch publishes no linker script for this target");
    println!("cargo::rerun-if-changed={script}");
    println!("cargo::rustc-link-arg-bins=-T{script}");

    let args = env::var("DEP_DX_ARCH_LINK_ARGS").unwrap_or_default();
    for arg in args.split(';').filter(|arg| !arg.is_empty()) {
        println!("cargo::rustc-link-arg-bins={arg}");
    }
}
