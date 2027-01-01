//! What differs between the supported targets.

use clap::ValueEnum;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Arch {
    Aarch64,
    Armv7,
    X64,
}

impl Arch {
    pub fn target(self) -> &'static str {
        match self {
            Arch::Aarch64 => "aarch64-unknown-none",
            Arch::Armv7 => "armv7a-none-eabi",
            Arch::X64 => "x86_64-unknown-none",
        }
    }

    pub fn qemu(self) -> &'static str {
        match self {
            Arch::Aarch64 => "qemu-system-aarch64",
            Arch::Armv7 => "qemu-system-arm",
            Arch::X64 => "qemu-system-x86_64",
        }
    }

    /// Where QEMU writes its `-d` output.
    pub fn qemu_log(self) -> &'static str {
        match self {
            Arch::Aarch64 => "dynamix_asm.log",
            Arch::Armv7 => "dynamix_asm_v7.log",
            Arch::X64 => "dynamix64.log",
        }
    }

    pub fn is_arm(self) -> bool {
        self != Arch::X64
    }
}
