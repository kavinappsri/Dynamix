//! Type-checks everything, on every target.

use clap::ValueEnum;

use crate::arch::Arch;
use crate::build::LOADER_TARGET;
use crate::util::{self, Result};

pub fn check() -> Result {
    for arch in Arch::value_variants() {
        // With the self-tests, so that they cannot rot unnoticed.
        cargo_check(&["--package", "kernel", "--features", "kernel/selftest"], arch.target())?;
    }
    cargo_check(&["--package", "loader"], LOADER_TARGET)?;
    let host = util::host()?;
    cargo_check(&["--package", "xtask"], &host)?;
    cargo_check(
        &["--package", "dynamix-hosttests", "--features", "host-tests", "--all-targets"],
        &host,
    )
}

fn cargo_check(what: &[&str], target: &str) -> Result {
    util::run(util::cargo().arg("check").args(what).args(["--target", target]))
}
