//! Loader entry point

use core::fmt::Write;
use core::arch::global_asm;
use bootproto::{BootHandoff, PixelFormat as WireFormat};
use super::handoff::paging;
use super::handoff::stack::{BOOT_STACK, BOOT_STACK_TOP};
use crate::arch::cpu;
use dx_base::firmware::boot_info::{AcpiRoot, BootInfo, HardwareDescription, RegionList};
use dx_base::framebuffer::{FirmwareFramebuffer, PixelFormat};
use dx_base::mem::addr::{PhysAddr, PhysRange};


// The ELF entry point
global_asm!(
    r#"
    .section .text.boot,"ax",@progbits
    .global _start
    _start:
        cli
        cld
        lea rsp, [rip + {stack} + {stack_size}]
        xor ebp, ebp
        call {entry}
    2:
        hlt
        jmp 2b
    "#,
    stack = sym BOOT_STACK,
    stack_size = const BOOT_STACK_TOP,
    entry = sym x86_entry,
);

/// Prints to COM1 with no setup
struct EarlySerial;

impl Write for EarlySerial {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                super::fault::emergency_putc(b'\r');
            }
            super::fault::emergency_putc(byte);
        }
        Ok(())
    }
}

fn early_failure(message: core::fmt::Arguments<'_>) -> ! {
    let _ = writeln!(EarlySerial, "[!] boot failed: {message}");
    cpu::hlt_frvr()
}

/// Rust side of `_start`.
///
/// # Safety
/// Only `_start` calls this, with `handoff` as the loader passed it.
unsafe extern "C" fn x86_entry(handoff: *const BootHandoff) -> ! {
    // SAFETY: the loader's contract
    let handoff = unsafe { handoff.read() };

    if let Err(error) = handoff.validate() {
        early_failure(format_args!("{error}"));
    }
    // The loader linked against a different kernel layout: refuse.
    if let Err(error) = check_image(&handoff) {
        early_failure(format_args!("{error}"));
    }

    let boot = boot_info(&handoff);
    let memory_regions = boot.memory_regions;

    // SAFETY: first and only call
    crate::boot::store(boot);

    // SAFETY: first and only call
    match unsafe { paging::prepare(&handoff.kernel) } {
        Ok(prepared) => {
            // SAFETY: `prepared` was just built for this image.
            unsafe { paging::activate(prepared) };
            if let Err(error) = crate::arch::mmu::init(memory_regions.as_slice()) {
                early_failure(format_args!("cannot map memory: {error:?}"));
            }
            // SAFETY: stored above; the boot info is complete.
            unsafe { crate::boot::enter_kernel() }
        }
        Err(error) => {
            let fb = handoff.framebuffer;
            if fb.is_present() {
                paint(&fb, 0x00_FF_00_00);
            }
            early_failure(format_args!("cannot set up paging: {error}"))
        }
    }
}

#[derive(Debug)]
struct ImageMismatch;

impl core::fmt::Display for ImageMismatch {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("the loader's kernel image does not match the one running (link address)")
    }
}

fn check_image(handoff: &BootHandoff) -> Result<(), ImageMismatch> {
    unsafe extern "C" {
        safe static __kernel_start: u8;
    }
    let start = &raw const __kernel_start  as u64;
    if start == handoff.kernel.virt_base { Ok(()) } else { Err(ImageMismatch) }
}

/// The arch-neutral view of the handoff.
fn boot_info(handoff: &BootHandoff) -> BootInfo<'static> {
    let mut boot = BootInfo::empty();
    // Secondary CPUs start from here, so the allocator must not hand it out.
    boot.hardware_reserved_range = Some(super::smp::TRAMPOLINE_PAGE);

    boot.memory_regions = RegionList::from_fill(|out| {
        let mut written = 0;
        for (slot, region) in out.iter_mut().zip(handoff.memory_regions()) {
            *slot = PhysRange::new(PhysAddr::new(region.start as usize), region.len as usize);
            written += 1;
        }
        written
    });

    let fb = &handoff.framebuffer;
    let format = match fb.format {
        WireFormat::Rgbx8 => Some(PixelFormat::Rgbx8),
        WireFormat::Bgrx8 => Some(PixelFormat::Bgrx8),
        WireFormat::None => None,
    };
    if let Some(format) = format {
        boot.framebuffer = FirmwareFramebuffer::new(fb.base as usize, fb.size as usize, fb.width, fb.height, fb.stride, format);
    }

    if handoff.rsdp != 0 {
        boot.hardware = Some(HardwareDescription::Acpi(AcpiRoot::new(PhysAddr::new(handoff.rsdp as usize))));
    }
    boot
}

/// Fills the framebuffer, wherever the loader's tables have it (its physical address).
fn paint(fb: &bootproto::Framebuffer, color: u32) {
    let format = match fb.format {
        WireFormat::Rgbx8 => PixelFormat::Rgbx8,
        WireFormat::Bgrx8 => PixelFormat::Bgrx8,
        WireFormat::None => return,
    };
    if let Some(fb) = FirmwareFramebuffer::new(fb.base as usize, fb.size as usize, fb.width, fb.height, fb.stride, format) {
        fb.fill(color);
    }
}
