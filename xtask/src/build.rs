//! Compiles the kernel and turns it into something QEMU can boot.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Args;

use crate::arch::Arch;
use crate::util::{self, Result};

pub const LOADER_TARGET: &str = "x86_64-unknown-uefi";

#[derive(Args)]
pub struct BuildOptions {
    /// Build with optimizations
    #[arg(long)]
    release: bool,
    /// Run the kernel's self-tests during boot
    #[arg(long)]
    selftest: bool,
}

impl BuildOptions {
    /// What the boot tests build.
    pub fn selftest() -> Self {
        Self { release: true, selftest: true }
    }

    fn profile(&self) -> &'static str {
        if self.release { "release" } else { "debug" }
    }
}

/// Builds for `arch` and returns what QEMU boots: a flat binary on ARM, the
/// EFI system partition folder on x64.
pub fn build(arch: Arch, options: &BuildOptions) -> Result<PathBuf> {
    let mut kernel = cargo_build("kernel", arch.target(), options);
    if options.selftest {
        kernel.args(["--features", "kernel/selftest"]);
    }
    util::run(&mut kernel)?;
    let elf = artifact(arch.target(), options, "dynamix_kernel");

    if arch.is_arm() {
        let binary = elf.with_extension("bin");
        util::run(util::command(objcopy()?).args(["-O", "binary"]).arg(&elf).arg(&binary))?;
        return Ok(binary);
    }

    util::run(&mut cargo_build("loader", LOADER_TARGET, options))?;
    let esp = util::root().join("esp");
    let boot = esp.join("EFI/BOOT");
    fs::create_dir_all(&boot).map_err(|error| format!("cannot create {}: {error}", boot.display()))?;
    copy(&artifact(LOADER_TARGET, options, "dynamix_loader.efi"), &boot.join("BOOTX64.EFI"))?;
    copy(&elf, &boot.join("dynamix_kernel.elf"))?;
    Ok(esp)
}

fn cargo_build(package: &str, target: &str, options: &BuildOptions) -> Command {
    let mut command = util::cargo();
    command
        .args(["build", "--package", package, "--target", target])
        .arg("--target-dir")
        .arg(util::target_dir());
    if options.release {
        command.arg("--release");
    }
    command
}

fn artifact(target: &str, options: &BuildOptions, name: &str) -> PathBuf {
    util::target_dir().join(target).join(options.profile()).join(name)
}

fn copy(from: &Path, to: &Path) -> Result {
    fs::copy(from, to)
        .map(drop)
        .map_err(|error| format!("cannot copy {} to {}: {error}", from.display(), to.display()))
}

/// The `llvm-objcopy` that ships with the toolchain's `llvm-tools` component.
fn objcopy() -> Result<PathBuf> {
    let sysroot = util::output(util::command("rustc").args(["--print", "sysroot"]))?;
    let host = util::host()?;

    let path = Path::new(&sysroot)
        .join("lib/rustlib")
        .join(host)
        .join("bin")
        .join(format!("llvm-objcopy{}", std::env::consts::EXE_SUFFIX));
    if path.is_file() {
        Ok(path)
    } else {
        Err("llvm-objcopy not found; run `rustup component add llvm-tools`".into())
    }
}
