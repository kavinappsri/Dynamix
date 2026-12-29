//! The Dynamix UEFI loader

#![no_std]
#![no_main]
#![cfg(target_arch = "x86_64")]


pub mod uefi;
pub mod paging;
pub mod elf;

use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use bootproto::{BootHandoff, KernelImage};
use uefi::config_table::{self, RsdpError};
use uefi::console::ConOut;
use uefi::exit::{self, ExitBootServicesError};
use uefi::file;
use uefi::gop;
use uefi::memory_map::{MemoryMap, MemoryMapError};
use uefi::pages::{self, PAGE_SIZE};
use uefi::types::{self, EfiBootServices, EfiHandle, EfiStatus, EfiSystemTable};

const KERNEL_PATH: &str = "\\EFI\\BOOT\\dynamix_kernel.elf";
const KERNEL_ALIGN: u64 = 2 * 1024 * 1024;
const ERROR_STALL_US: usize = 10_000_000;

static CON_OUT: AtomicPtr<types::EfiSimpleTextOutputProtocol> = AtomicPtr::new(core::ptr::null_mut());
static BOOT_SERVICES_ACTIVE: AtomicBool = AtomicBool::new(false);

struct HandoffSlot(UnsafeCell<BootHandoff>);

// SAFETY: written once, by the one core, just before the jump.
unsafe impl Sync for HandoffSlot {}

static HANDOFF: HandoffSlot = HandoffSlot(UnsafeCell::new(BootHandoff::empty()));

/// Marker that an error was already reported to the console.
struct Reported;

fn report(out: &mut ConOut, message: fmt::Arguments<'_>) -> Reported {
    let _ = writeln!(out, "[!] {message}");
    Reported
}

/// Loader Entry point
///
/// # Safety
/// Called by firmware with the image handle and a valid system table.
#[unsafe(no_mangle)]
pub unsafe extern "efiapi" fn efi_main(image_handle: EfiHandle, system_table: *mut EfiSystemTable) -> EfiStatus {
    // SAFETY: firmware hands `efi_main` a valid system table.
    let table = unsafe { &*system_table };
    CON_OUT.store(table.con_out, Ordering::Release);
    BOOT_SERVICES_ACTIVE.store(true, Ordering::Release);

    // SAFETY: valid until boot services exit
    let mut out = unsafe { ConOut::new(table.con_out) };

    // SAFETY: arguments are what firmware gave us.
    let Err(Reported) = unsafe { load_and_boot(image_handle, system_table, &mut out) };

    // When load fails
    unsafe { ((*table.boot_services).stall)(ERROR_STALL_US) };
    types::EFI_LOAD_ERROR
}

/// # Safety
/// `image_handle` and `system_table` are what `efi_main` was given.
unsafe fn load_and_boot(
    image_handle: EfiHandle,
    system_table: *mut EfiSystemTable,
    out: &mut ConOut
) -> Result<!, Reported> {
    // SAFETY: firmware hands `efi_main` a valid system table.
    let boot_services: *mut EfiBootServices = unsafe { (*system_table).boot_services };

    let _ = writeln!(out, "Dynamix UEFI loader");
    let mut handoff = BootHandoff::empty();

    // SAFETY: still inside Boot Services
    match unsafe { gop::locate_gop(boot_services) } {
        Ok(fb) => {
            let _ = writeln!(out, "[+] GOP found; base = {:#x}", fb.base);
            handoff.framebuffer = fb;
        }
        Err(e) => {
            let _ = writeln!(out, "[ ] {}", e);
        }
    }

    // --- ACPI ---
    // SAFETY: `system_table` is valid
    match unsafe { config_table::locate_rsdp(system_table) } {
        Ok(rsdp) => {
            // SAFETY: firmware identity-maps RSDP
            match unsafe { config_table::check_rsdp(rsdp) } {
                Ok(revision) => {
                    let _ = writeln!(out, "[+] RSDP found (addr={:#x}, revision={})", rsdp as usize, revision);
                    handoff.rsdp = rsdp as u64;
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

    // --- The kernel ---
    // SAFETY: boot services are valid
    let kernel_file = unsafe { file::read_file(image_handle, boot_services, KERNEL_PATH) }
        .map_err(|e| report(out, format_args!("cannot read {KERNEL_PATH}: {e}")))?;
    let _ = writeln!(out, "[+] Read {KERNEL_PATH} ({} bytes)", kernel_file.bytes().len());

    let plan = elf::parse(kernel_file.bytes()).map_err(|e| report(out, format_args!("{e}")))?;

    let image_pages = (plan.span / PAGE_SIZE) as usize;
    let slack_pages = (KERNEL_ALIGN / PAGE_SIZE) as usize;
    // SAFETY: inside boot services.
    let raw = unsafe { pages::allocate(boot_services, types::EFI_LOADER_DATA, image_pages + slack_pages) }
        .map_err(|e| report(out, format_args!("no memory for the kernel: {e}")))?;
    let phys_base = raw.next_multiple_of(KERNEL_ALIGN);
    let head_pages = ((phys_base - raw) / PAGE_SIZE) as usize;
    let tail_pages = slack_pages - head_pages;
    // SAFETY: allocated just above
    unsafe {
        pages::free(boot_services, raw, head_pages);
        pages::free(boot_services, phys_base + plan.span, tail_pages);
    }

    // SAFETY: `[phys_base, phys_base + span)` is ours and identity mapped
    unsafe {
        core::ptr::write_bytes(phys_base as *mut u8, 0, plan.span as usize);
        for segment in plan.segments() {
            let destination = (phys_base + (segment.vaddr - plan.virt_base)) as *mut u8;
            let source = kernel_file.bytes().as_ptr().add(segment.file_offset);
            core::ptr::copy_nonoverlapping(source, destination, segment.file_size);
        }
        kernel_file.release(boot_services);
    }

    handoff.kernel = KernelImage { phys_base, virt_base: plan.virt_base, size: plan.span };
    let _ = writeln!(
        out,
        "[+] Kernel loaded: {:#x} bytes at {:#x}, linked at {:#x}, entry {:#x}",
        plan.span, phys_base, plan.virt_base, plan.entry
    );

    // SAFETY: boot services are valid.
    let own_image = unsafe { file::own_image_range(image_handle, boot_services) };

    // --- Leave Boot Services ---
    let _ = writeln!(out, "[+] Exiting boot services, jumping to the kernel");

    let Some(mut memory_map) = MemoryMap::take() else {
        return Err(report(out, format_args!("memory map buffer already in use")));
    };

    // SAFETY: boot services are still valid.
    if let Err(e) = unsafe { exit::exit_boot_services(image_handle, boot_services, &mut memory_map) } {
        // Boot services survive a failed exit, so report it and hand the
        // failure back to firmware instead of jumping into the kernel.
        return Err(match e {
            ExitBootServicesError::MemoryMap(MemoryMapError::GetMemoryMapFailed(status)) | ExitBootServicesError::Exit(status) => {
                report(out, format_args!("{e} (status {status:#x})"))
            }
            ExitBootServicesError::MemoryMap(_) => report(out, format_args!("{e}")),
        });
    }

    // --- Boot services exited ---
    BOOT_SERVICES_ACTIVE.store(false, Ordering::Release);

    // SAFETY: only masks interrupts
    unsafe { asm!("cli", options(nomem, nostack)) };

    handoff.memory_region_count = memory_map.fill_usable_regions(&mut handoff.memory_regions, own_image) as u32;

    // SAFETY: loader's image is identity mapped by firmware's tables
    let root = match unsafe { paging::build(&memory_map, plan.virt_base, phys_base, plan.span) } {
        Ok(root) => root,
        Err(_) => fatal(),
    };

    // SAFETY: single core, nothing else touches the slot.
    let handoff_address = unsafe {
        HANDOFF.0.get().write(handoff);
        HANDOFF.0.get() as u64
    };

    // SAFETY: `root` maps this code and the kernel image
    unsafe { paging::enter(root, plan.entry, handoff_address) }
}

fn fatal() -> ! {
    loop {
        // SAFETY: idles the core; interrupts are masked.
        unsafe { asm!("hlt", options(nomem, nostack)) };
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    if BOOT_SERVICES_ACTIVE.load(Ordering::Acquire) {
        // SAFETY: Boot Services are still alive.
        let mut out = unsafe { ConOut::new(CON_OUT.load(Ordering::Acquire)) };
        let _ = writeln!(out, "[!] loader panic: {info}");
    }
    loop {
        // SAFETY: idles the core.
        unsafe { asm!("hlt", options(nomem, nostack)) };
    }
}
