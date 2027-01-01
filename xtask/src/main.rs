//! Host-side build tasks, run as `cargo xtask <command>`.

mod arch;
mod build;
mod check;
mod disk;
mod qemu;
mod symbolize;
mod test;
mod util;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use arch::Arch;

#[derive(Parser)]
#[command(name = "cargo xtask", about = "Builds, runs and tests Dynamix")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build the kernel (and, for x64, the loader and the `esp` folder)
    Build {
        arch: Arch,
        #[command(flatten)]
        options: build::BuildOptions,
    },
    /// Build, then boot in QEMU
    Run {
        arch: Arch,
        #[command(flatten)]
        options: build::BuildOptions,
        #[command(flatten)]
        machine: qemu::QemuOptions,
    },
    /// Run the host tests, or boot tests with --boot
    Test(test::TestOptions),
    /// Type-check every target
    Check,
    /// Make and check FAT32 disk images
    Disk {
        #[command(subcommand)]
        command: disk::DiskCommand,
    },
    /// Resolve the addresses in a fault report
    Symbolize(symbolize::SymbolizeOptions),
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Build { arch, options } => build::build(arch, &options).map(drop),
        Command::Run { arch, options, machine } => {
            // Reject bad options before spending time on a build.
            machine
                .check(arch)
                .and_then(|()| build::build(arch, &options))
                .and_then(|image| qemu::run(arch, &image, &machine))
        }
        Command::Test(options) => test::test(&options),
        Command::Check => check::check(),
        Command::Disk { command } => disk::disk(&command),
        Command::Symbolize(options) => symbolize::symbolize(&options),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}
