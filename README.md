# Dynamix

Hello, whatever soul who dove into the depths of GitHub to come look at this project. For your information, this project (`Dynamix`) is a kernel. Or at least intends to be. currently it's just a bunch of code that does shenanigans on bare metal. 

If you came here to _actually_ find a decent kernel, you're better off somewhere else. That's (if that happens) is several years into the future. I'm not really sure why you haven't used Linux yet, but that's what you should be doing. 

To those of you who are still here, welcome to the club! It currently only consists of me, me and me again (Unless I have stalkers). I don't know why you're here, but as long as you are, which won't be very long, we might as well learn how this thing works

## Prerequisites

To properly run this, you'll need a few things, mainly
1. QEMU (or) An actual device
2. Rust 1.100 or newer, with the targets you want: `rustup target add <TARGET>` (x64 also needs `x86_64-unknown-uefi`
   for the loader)
3. `clang` and `llvm-ar`, to compile ACPICA
4. Patience

A few extra things,
* The ARM targets need `llvm-objcopy`: `rustup component add llvm-tools`
* For x64, you will need OVMF. Put `OVMF_CODE.fd` and `OVMF_VARS.fd` in an `ovmf` folder at the repository root
* For x64, you will need an ASL (ACPI source language) compiler to build `spcr.aml` once: `iasl scripts/spcr.asl`.
  I used `iasl`, so no guarantees anything works other than that.

## Running the kernel

To run it in QEMU,

```
cargo xtask run <ARCH> --release
```

`<ARCH>` is `aarch64`, `armv7` or `x64`. `cargo xtask build <ARCH>` only builds. For x64, both also build the UEFI
loader and fill the `esp` folder.

On ARM, QEMU emulates a GICv2 by default. Use `--gic 3` to get a GICv3 instead, `--el2 on` to start armv7 in HYP
(aarch64 starts at EL2 unless you pass `--el2 off`), `--virtio-pci` to put the virtio devices behind PCI, and
`--no-keyboard` to use the shell over the serial port.

`fat32.img` is attached if it exists. Pick another raw image with `--disk <image>`, or none with `--no-disk`, and use
`--disk-type ahci` or `nvme` to attach it as something other than virtio.

`--gdb` pauses QEMU until a debugger connects. `cargo xtask run --help` lists everything, and whatever follows `--` is
passed to QEMU as it is.

### Tests

The host tests run on your own machine:

```
cargo xtask test
```

The kernel also has self-tests that run during boot. This boots each target in QEMU without a window, and fails if a
self-test fails, the kernel faults, or the boot does not finish:

```
cargo xtask test --boot [ARCH]...
```

To watch them instead, use `cargo xtask run <ARCH> --selftest`. `cargo xtask check` type-checks every target.

### Disk images

`cargo xtask disk make` makes `fat32.img` with a few sample files, or with the contents of a folder given by
`--from <folder>`. In the shell, `mount disk0 /mnt` mounts it (`lsblk` shows the number it was given).

`cargo xtask disk check` repairs an image that was not unmounted, so that Dynamix mounts it writable again. It uses
`fsck.fat` (from `dosfstools`), or `fsck_msdos` on macOS without it.

### Fault reports

Save the serial output of a fault to a file, and `cargo xtask symbolize <ARCH> <file>` names the functions in it.

For running it on actual hardware, please note first that __I ABSOLUTELY CANNOT GUARANTEE THE SAFETY OF THE DEVICE YOU'RE
RUNNING IT ON__. This kernel is mainly for my educational purposes, and may have bugs that can brick your device. __You're 
doing this at your own risk!!__

If you want to continue, for x64 laptops with UEFI, you can boot it from the UEFI boot menu, with a formatted USB stick. Copy the loader to `EFI/BOOT/BOOTX64.EFI` and the kernel to `EFI/BOOT/dynamix_kernel.elf`. If you ran it once on your computer, you would have a generated `EFI/BOOT/..` folder that would have been used by OVMF, so you can just copy that over to your USB stick

For ARM targets, you will need some way to flash the kernel into your device's RAM (I currently don't have any bootloader setup like U-Boot working, and support for that might never come). Once you do that, simply run the kernel, with the linux boot standard. (dtb pointer in the register). However, you will need a serial cable to communicate with the kernel. Unless you can write drivers for the screen your device uses.


