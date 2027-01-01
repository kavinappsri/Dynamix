//! The QEMU command line.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::{Args, ValueEnum};

use crate::arch::Arch;
use crate::util::{self, Result};

/// Attached when it exists and no other disk is asked for.
const DEFAULT_DISK: &str = "fat32.img";

#[derive(Clone, Copy, ValueEnum)]
enum DiskType {
    Virtio,
    Ahci,
    Nvme,
}

#[derive(Args)]
pub struct QemuOptions {
    /// Number of CPUs
    #[arg(long, default_value_t = 4)]
    cpus: u32,
    /// Raw disk image to attach [default: fat32.img, if it exists]
    #[arg(long)]
    disk: Option<PathBuf>,
    /// Do not attach a disk
    #[arg(long, conflicts_with = "disk")]
    no_disk: bool,
    /// Controller the disk sits behind
    #[arg(long, value_enum, default_value = "virtio")]
    disk_type: DiskType,
    /// Pause at start and wait for a debugger
    #[arg(long)]
    gdb: bool,
    /// Port for --gdb
    #[arg(long, default_value_t = 1234)]
    gdb_port: u16,
    /// What QEMU logs (its `-d` option)
    #[arg(long)]
    qemu_log: Option<String>,
    /// ARM: GIC version [default: 2]
    #[arg(long, value_parser = clap::value_parser!(u8).range(2..=4))]
    gic: Option<u8>,
    /// ARM: whether to start at EL2 / HYP [default: on for aarch64, off for armv7]
    #[arg(long, value_parser = ["on", "off"])]
    el2: Option<String>,
    /// ARM: CPU model [default: cortex-a72 or cortex-a7]
    #[arg(long)]
    cpu: Option<String>,
    /// ARM: put virtio devices behind PCI instead of virtio-mmio
    #[arg(long)]
    virtio_pci: bool,
    /// ARM: no keyboard, so the shell reads the serial port
    #[arg(long)]
    no_keyboard: bool,
    /// Passed to QEMU unchanged
    #[arg(last = true)]
    extra: Vec<OsString>,
}

impl QemuOptions {
    /// The defaults with no window and no disk, for boot tests.
    pub fn headless() -> Self {
        Self {
            cpus: 4,
            disk: None,
            no_disk: true,
            disk_type: DiskType::Virtio,
            gdb: false,
            gdb_port: 1234,
            qemu_log: None,
            gic: None,
            el2: None,
            cpu: None,
            virtio_pci: false,
            no_keyboard: false,
            extra: vec!["-display".into(), "none".into()],
        }
    }

    /// Refuses options that would silently do nothing on `arch`.
    pub fn check(&self, arch: Arch) -> Result {
        if !arch.is_arm() {
            let arm_only = [
                (self.gic.is_some(), "--gic"),
                (self.el2.is_some(), "--el2"),
                (self.cpu.is_some(), "--cpu"),
                (self.virtio_pci, "--virtio-pci"),
                (self.no_keyboard, "--no-keyboard"),
            ];
            if let Some((_, flag)) = arm_only.iter().find(|(given, _)| *given) {
                return Err(format!("{flag} only applies to the ARM targets"));
            }
        }
        if let Some(disk) = &self.disk
            && !disk.is_file()
        {
            return Err(format!("no disk image at {}", disk.display()));
        }
        Ok(())
    }

    fn disk_image(&self) -> Option<PathBuf> {
        if self.no_disk {
            return None;
        }
        match &self.disk {
            Some(disk) => Some(util::absolute(disk)),
            None => Some(util::root().join(DEFAULT_DISK)).filter(|disk| disk.is_file()),
        }
    }
}

/// Boots `image`, as returned by the build, until QEMU exits.
pub fn run(arch: Arch, image: &Path, options: &QemuOptions) -> Result {
    util::run(&mut command(arch, image, options))
}

/// The QEMU invocation, not yet started.
pub fn command(arch: Arch, image: &Path, options: &QemuOptions) -> Command {
    let mut qemu = util::command(arch.qemu());

    if options.gdb {
        let port = options.gdb_port;
        qemu.arg("-gdb").arg(format!("tcp:127.0.0.1:{port}")).arg("-S");
        eprintln!(">>> QEMU is paused, waiting for a debugger on 127.0.0.1:{port}");
    }

    match arch {
        Arch::Aarch64 | Arch::Armv7 => arm_machine(&mut qemu, arch, options),
        Arch::X64 => x64_machine(&mut qemu),
    }

    qemu.args(["-smp", &options.cpus.to_string()]);
    if let Some(disk) = options.disk_image() {
        attach_disk(&mut qemu, arch, options, disk.into_os_string());
    }

    let default_log = if arch.is_arm() { "int,guest_errors" } else { "int,cpu_reset,guest_errors" };
    qemu.args(["-serial", "stdio", "-monitor", "none"])
        .args(["-d", options.qemu_log.as_deref().unwrap_or(default_log)])
        .args(["-D", arch.qemu_log()]);

    if arch.is_arm() {
        qemu.arg("-kernel").arg(image);
    } else {
        let mut drive = OsString::from("format=raw,file=fat:rw:");
        drive.push(image);
        qemu.arg("-drive").arg(drive);
    }
    qemu.args(&options.extra);
    qemu
}

fn arm_machine(qemu: &mut Command, arch: Arch, options: &QemuOptions) {
    let (default_el2, default_cpu, highmem) = match arch {
        Arch::Aarch64 => ("on", "cortex-a72", ""),
        _ => ("off", "cortex-a7", ",highmem=off"),
    };
    let gic = options.gic.unwrap_or(2);
    let el2 = options.el2.as_deref().unwrap_or(default_el2);

    qemu.arg("-machine")
        .arg(format!("virt,gic-version={gic},virtualization={el2}{highmem}"))
        .args(["-cpu", options.cpu.as_deref().unwrap_or(default_cpu)])
        .args(["-device", "ramfb"]);

    if !options.no_keyboard {
        let keyboard = if options.virtio_pci { "virtio-keyboard-pci" } else { "virtio-keyboard-device" };
        qemu.args(["-device", keyboard]);
    }
}

fn x64_machine(qemu: &mut Command) {
    qemu.args(["-machine", "q35,smm=off", "-cpu", "qemu64", "-m", "256M"])
        .args(["-drive", "if=pflash,format=raw,readonly=on,file=ovmf/OVMF_CODE.fd"])
        .args(["-drive", "if=pflash,format=raw,file=ovmf/OVMF_VARS.fd"])
        .args(["-net", "none", "-no-reboot"])
        .args(["-acpitable", "file=scripts/spcr.aml"]);
}

fn attach_disk(qemu: &mut Command, arch: Arch, options: &QemuOptions, image: OsString) {
    let mut drive = OsString::from("format=raw,if=none,id=disk0,file=");
    // QEMU reads `,,` as a literal comma.
    drive.push(image.to_str().map_or(image.clone(), |path| path.replace(',', ",,").into()));
    qemu.arg("-drive").arg(drive);

    let devices: &[&str] = match options.disk_type {
        DiskType::Virtio if arch.is_arm() && !options.virtio_pci => &["virtio-blk-device,drive=disk0"],
        DiskType::Virtio => &["virtio-blk-pci,drive=disk0"],
        // q35 has an AHCI adapter built in; the boot disk is on its first port.
        DiskType::Ahci if !arch.is_arm() => &["ide-hd,drive=disk0,bus=ide.2"],
        DiskType::Ahci => &["ahci,id=ahci0", "ide-hd,drive=disk0,bus=ahci0.0"],
        DiskType::Nvme => &["nvme,drive=disk0,serial=dynamix0"],
    };
    for device in devices {
        qemu.args(["-device", device]);
    }
}
