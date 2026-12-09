fn main() {
    for script in ["asm/aarch64/aarch64_linker.ld", "asm/armv7/armv7_linker.ld"] {
        println!("cargo::rerun-if-changed={script}");
    }
    println!("cargo::rerun-if-changed=build.rs");
}
