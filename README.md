# Dynamix

Hello, whatever soul who dove into the depths of GitHub to come look at this project.
For your information, this project (`Dynamix`) is a kernel. Or at least intends to be. currently
it's just a bunch of code that does shenanigans on bare metal. 

If you came here to _actually_ find a decent kernel, your better off somewhere else. That's
(if that happens) is several years into the future. I'm not really sure
why you haven't used Linux yet, but that's what you should be doing. 

To those of you who are still here, welcome to the club! It currently only consists of me, me and me again
(Unless I have stalkers). I don't know why you're here, but as long as you are, which won't be very long, we might
as well learn how this thing works

## Perquisites

To properly run this, you'll need a few things, mainly
1. QEMU (or) An actual device
2. Rust 2024 or newer
3. Patience

A few extra things, 
* For any `uefi` target (which is currently only x64), you will need OVMF on QEMU 
* For x64, you will need any ASL (ACPI source language) compiler. I used `iasl`, so no guarantees anything works other 
than that.

## Running the kernel

To run it in QEMU, 

1. Set up OVMF on QEMU (the `ovmf` folder) if your targeting `uefi`. If your targeting x64, compile the `spcr.asl` file
, found in the scripts folder, and drop the resulting aml in the scripts folder.
2. Now it should be as simple as `cargo run --release --target <YOUR_TARGET>`. Note that the only targets currently supported
are `aarch64-unknown-none`, `armv7a-none-eabi` and `x86_64-unknown-uefi`.

If you see any errors about `zsh` scripts, the all the scripts here are also `bash` compatible. So you can simply run them
as bash scripts. 

For running it on actual hardware, please note first that __I ABSOLUTELY CANNOT GUARANTEE THE SAFETY OF THE DEVICE YOU'RE
RUNNING IT ON__. This kernel is mainly for my educational purposes, and may have bugs that can brick your device. __You're 
doing this at your own risk!!__

If you want to continue, for x64 laptops with UEFI, you can boot it from the UEFI boot menu, with a formatted usb stick. 
For ARM targets, you will need some way to flash the kernel into your device's RAM. Once you do that, simply run the kernel, 
with the linux boot standard. (dtb pointer in the register). However, you will need a serial cable to communicate with the kernel.
Unless you can write drivers for the screen your device uses.


