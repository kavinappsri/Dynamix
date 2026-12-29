//! Publishes the linker script for the target architecture.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=link");

    let (script, link_args): (&str, &[&str]) = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => ("link/aarch64.ld", &[]),
        Ok("arm") => ("link/armv7.ld", &[]),
        Ok("x86_64") => ("link/x86_64.ld", &["-zmax-page-size=4096", "-no-pie", "-znorelro"]),
        _ => return,
    };

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo::metadata=linker_script={}", manifest.join(script).display());
    println!("cargo::metadata=link_args={}", link_args.join(";"));
}
