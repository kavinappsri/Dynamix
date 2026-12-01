//! `efi_main`: the first Rust code to run, called by firmware.
//!
//! Discovers what the kernel needs (framebuffer, ACPI, memory map), leaves
//! Boot Services, and hands over to [`super::handoff`].

use core::fmt::Write;

use crate::firmware::uefi::config_table::{self, RsdpError};
use crate::firmware::uefi::console::ConOut;
use crate::firmware::uefi::exit::{self, ExitBootServicesError};
use crate::firmware::uefi::gop;
use crate::firmware::uefi::memory_map::{MemoryMap, MemoryMapError};
use crate::firmware::uefi::types::{self, EfiHandle, EfiStatus, EfiSystemTable};
use crate::firmware::acpi::AcpiRoot;
use crate::mem::addr::PhysAddr;
use crate::firmware::boot_info::{BootInfo, HardwareDescription, RegionList};
use super::handoff;

/// Color used to prove the GOP framebuffer works before the kernel runs.
const GOP_SANITY_COLOR: u32 = 0x00_1E_90_FF;

/// Entry point
///
/// # Safety
/// Firmware gives us a valid ptr to EfiSystemTable, and will live until Boot Services exit
#[unsafe(no_mangle)]
pub unsafe extern "efiapi" fn efi_main(image_handle: EfiHandle, system_table: *mut EfiSystemTable) -> EfiStatus {
    // SAFETY: firmware hands `efi_main` a valid system table.
    let system_table_ref = unsafe { &*system_table };
    let boot_services = system_table_ref.boot_services;
    // SAFETY: valid until Boot Services exit, which happens below; `out` is
    // not used afterward.
    let mut out = unsafe { ConOut::new(system_table_ref.con_out) };

    let _ = writeln!(out, "Dynamix UEFI boot stage reached.");

    let mut boot = BootInfo::empty();

    // --- Framebuffer: GOP, if present. ---
    // SAFETY: still inside Boot Services.
    match unsafe { gop::locate_gop(boot_services) } {
        Ok(fb) => {
            fb.fill(GOP_SANITY_COLOR);
            let _ = writeln!(out, "[+] GOP found, framebuffer filled (base={:#x})", fb.base());
            boot.framebuffer = Some(fb);
        }
        Err(e) => {
            let _ = writeln!(out, "[ ] {}", e.describe());
        }
    }


    // SAFETY: `system_table` is the valid table firmware gave us.
    match unsafe { config_table::locate_rsdp(system_table) } {
        Ok(rsdp) => {
            // SAFETY: firmware identity-maps the RSDP while Boot Services are alive.
            match unsafe { config_table::check_rsdp(rsdp) } {
                Ok(revision) => {
                    let _ = writeln!(out, "[+] RSDP found (addr={:#x}, revision={})", rsdp as usize, revision);
                    boot.hardware = Some(HardwareDescription::Acpi(AcpiRoot::new(PhysAddr::new(rsdp as usize))));
                }
                Err(_) => {
                    let _ = writeln!(out, "[ ] RSDP at {:#x} is not valid", rsdp as usize);
                }
            }
        }
        Err(RsdpError::NotFound | RsdpError::Invalid) => {
            let _ = writeln!(out, "[ ] RSDP not found in configuration table");
        }
    }

    let _ = writeln!(out, "[+] Exiting boot services, falling into the kernel entry point");

    let Some(mut memory_map) = MemoryMap::take() else {
        let _ = writeln!(out, "[ ] Memory map buffer already in use");
        return types::EFI_LOAD_ERROR;
    };

    // SAFETY: `image_handle` is what firmware gave us; Boot Services are still valid.
    if let Err(e) = unsafe { exit::exit_boot_services(image_handle, boot_services, &mut memory_map) } {
        // Boot services survive a failed exit, so report and hand the failure
        // back to firmware instead of falling into the kernel.
        let status = match e {
            ExitBootServicesError::MemoryMap(MemoryMapError::GetMemoryMapFailed(status)) | ExitBootServicesError::Exit(status) => {
                let _ = writeln!(out, "[ ] {} (status {:#x})", describe_exit_error(e), status);
                status
            }
            ExitBootServicesError::MemoryMap(_) => {
                let _ = writeln!(out, "[ ] {}", describe_exit_error(e));
                types::EFI_LOAD_ERROR
            }
        };
        return status;
    }

    // --- From here on there is no firmware console and no boot services. ---

    boot.memory_regions = RegionList::from_fill(|regions| memory_map.fill_usable_regions(regions));

    // SAFETY: interrupts stay masked until the kernel installs its own IDT.
    unsafe { core::arch::asm!("cli", options(nomem, nostack)) };

    // SAFETY: Boot Services have exited and `boot` is complete.
    unsafe { handoff::enter_kernel(&mut boot) }
}

fn describe_exit_error(error: ExitBootServicesError) -> &'static str {
    match error {
        ExitBootServicesError::MemoryMap(MemoryMapError::BufferTooSmall { .. }) => "Memory map buffer too small",
        ExitBootServicesError::MemoryMap(MemoryMapError::DescriptorSizeTooSmall { .. }) => "Memory map descriptor size too small",
        ExitBootServicesError::MemoryMap(MemoryMapError::GetMemoryMapFailed(_)) => "GetMemoryMap failed",
        ExitBootServicesError::Exit(_) => "ExitBootServices failed",
    }
}
