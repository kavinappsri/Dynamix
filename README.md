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
* The ARM run scripts need `rust-objcopy`. You can get them with `cargo install cargo-binutils` and `rustup component add llvm-tools`
* For x64, you will need OVMF. Put `OVMF_CODE.fd` and `OVMF_VARS.fd` in an `ovmf` folder at the repository root
* For x64, you will need an ASL (ACPI source language) compiler to build `spcr.aml` once: `iasl scripts/spcr.asl`.
  I used `iasl`, so no guarantees anything works other than that.

## Running the kernel

To run it in QEMU,

```
cargo run --release --target <YOUR_TARGET>
```

The supported targets are `aarch64-unknown-none` (the default), `armv7a-none-eabi` and `x86_64-unknown-none`. For x64,
the run script also builds the UEFI loader, which boots the kernel.

On ARM, QEMU emulates a GICv2 by default. Set `DYNAMIX_GIC=3` to get a GICv3 instead,
`DYNAMIX_EL2=on` to start the kernel at EL2 (HYP on 32-bit), `DYNAMIX_VIRTIO=pci` for a PCI keyboard, and `DYNAMIX_NO_KEYBOARD=1` to use the shell over the
serial port.

Set `DYNAMIX_DISK=<image>` to attach a raw disk image, and `DYNAMIX_DISK_TYPE=ahci` or `nvme` to attach it as something
other than virtio.

The run scripts are `zsh` scripts, so you'll need `zsh` installed.

### Tests

The host tests run on your own machine, so name its target (i.e. `aarch64-apple-darwin` on an Apple Silicon Mac). Without
the `host-tests` feature, none of them are run.

```
cargo test -p dynamix-hosttests --features host-tests --target <YOUR_HOST_TARGET>
```

The self-tests run inside the kernel during boot, and print whether each passed:

```
cargo run --release --target <YOUR_TARGET> --features kernel/selftest
```

For running it on actual hardware, please note first that __I ABSOLUTELY CANNOT GUARANTEE THE SAFETY OF THE DEVICE YOU'RE
RUNNING IT ON__. This kernel is mainly for my educational purposes, and may have bugs that can brick your device. __You're 
doing this at your own risk!!__

If you want to continue, for x64 laptops with UEFI, you can boot it from the UEFI boot menu, with a formatted USB stick. Copy the loader to `EFI/BOOT/BOOTX64.EFI` and the kernel to `EFI/BOOT/dynamix_kernel.elf`. If you ran it once on your computer, you would have a generated `EFI/BOOT/..` folder that would have been used by OVMF, so you can just copy that over to your USB stick

For ARM targets, you will need some way to flash the kernel into your device's RAM (I currently don't have any bootloader setup like U-Boot working, and support for that might never come). Once you do that, simply run the kernel, with the linux boot standard. (dtb pointer in the register). However, you will need a serial cable to communicate with the kernel. Unless you can write drivers for the screen your device uses.


