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

## Actually understanding what the hell is going on inside the code

Now, here you're a bit on your own. there is a lot of things that go on inside these folders, but the least I can do is
give you a brief overview

The code is split into 2 crates, `kernel` and `hal`. If you want to change what the program can do with its existing resources, 
you go to `kernel`, but if you want to change / give the kernel more resources, you go to `hal`. currently, since the 
program only really has a simple shell and framebuffer, the `hal` crate is the bigger one. 

The sequence is like this  - there is an entrypoint in the code for each architecture it supports (`aarch64-unknown-none`,
`armv7-none-eabi`, `x86_64-unknown-uefi`), but they mainly can be categorized into 2 types - FDT entry, and ACPI entry. 
Each entry must do a few things - turn on the mmu, enable some required hardware such as the one for FP, etc..., and 
most importantly, construct and pass to the kernel a `BootInfo` struct, which contains information like a Device tree,
reserved memory regions, etc... The kernel can then take that and do what it wants, i.e. make a shell. (ik this isn't
a kernel is supposed to do, but trust me, I've been working on the `hal` for a bit of time, so the kernel is lacking)

I try to keep a `docs` folder with some useful information about how the code works. Now don't get you're hopes up, 
because it isn't very likely you will find useful information there. If you're lost, however, something is better than 
nothing

Beyond that, you're gonna have to look at the source code yourself. Good Luck!
