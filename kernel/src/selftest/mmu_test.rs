//! Edits the live direct map under a block of frames that only this test uses.

use core::sync::atomic::AtomicU32;

use dx_arch::arch::mmu;
use dx_base::mem::addr::{PhysRange, VirtAddr};
use dx_kcore::mem::pmm;

/// 2 MiB of frames: at least one whole block on every architecture.
const ORDER: usize = 9;

/// The image must not be both writable and executable anywhere.
fn check_image_permissions() -> Result<(), &'static str> {
    static CONSTANT: u32 = 7;
    static VARIABLE: AtomicU32 = AtomicU32::new(0);

    let protection = |address: VirtAddr| mmu::translate(address).map(|t| t.attributes.protection);
    let code = VirtAddr::from_ptr(run as *const ());
    let allows = |address, write, execute| {
        protection(address).is_some_and(|p| p.write == write && p.execute == execute)
    };

    if !allows(code, false, true) {
        return Err("code must be read-only and executable");
    }
    if !allows(VirtAddr::from_ptr(&raw const CONSTANT), false, false) {
        return Err("constants must be read-only and not executable");
    }
    if !allows(VirtAddr::from_ptr(&raw const VARIABLE), true, false) {
        return Err("variables must be writable and not executable");
    }
    // The direct map need not cover the image at all: firmware may not list it
    // as usable RAM.
    let alias = mmu::phys_to_virt(mmu::virt_to_phys(code));
    if protection(alias).is_some_and(|p| p.write || p.execute) {
        return Err("the direct map must not offer a writable view of the code");
    }
    Ok(())
}

pub fn run() -> Result<(), &'static str> {
    check_image_permissions()?;
    let frame = pmm::alloc_frames(ORDER).map_err(|_| "no frames to test with")?;
    let result = exercise(PhysRange::new(frame.addr(), pmm::FRAME_SIZE << ORDER));
    // Only hand the block back once it is known to be mapped as normal memory.
    if result.is_ok() {
        pmm::free_frames(frame, ORDER).map_err(|_| "could not free the test frames")?;
    }
    result
}

fn exercise(block: PhysRange) -> Result<(), &'static str> {
    let base = mmu::phys_to_virt(block.start());
    let page = PhysRange::new(block.start(), pmm::FRAME_SIZE);
    let word: *mut u32 = base.as_mut_ptr();

    // SAFETY: the frames are ours and direct-mapped.
    unsafe { word.write_volatile(0x5AFE_C0DE) };

    let before = mmu::translate(base).ok_or("RAM is not mapped")?;
    mmu::protect(base, pmm::FRAME_SIZE, mmu::NORMAL).map_err(|_| "reapplying protection failed")?;
    if mmu::translate(base) != Some(before) {
        return Err("a change that changes nothing split a block");
    }

    mmu::unmap(base, pmm::FRAME_SIZE).map_err(|_| "unmap failed")?;
    if mmu::translate(base).is_some() {
        return Err("page still mapped after unmap");
    }
    if mmu::translate(base.add(pmm::FRAME_SIZE)).is_none() {
        return Err("unmap took the neighbouring page with it");
    }
    mmu::map_normal(page).map_err(|_| "map after unmap failed")?;

    let read_only = mmu::Attributes::new(mmu::MemoryType::Normal, mmu::Protection::READ);
    mmu::protect(base, pmm::FRAME_SIZE, read_only).map_err(|_| "protect failed")?;
    if mmu::translate(base).is_none_or(|t| t.attributes.protection.write) {
        return Err("page still writable after protect");
    }
    mmu::protect(base, pmm::FRAME_SIZE, mmu::NORMAL).map_err(|_| "restoring protection failed")?;

    let identity = VirtAddr::new(block.start().as_usize());
    if mmu::translate(identity).is_some() {
        return Err("RAM is still reachable at its physical address");
    }

    // SAFETY: as above, and mapped writable again.
    if unsafe { word.read_volatile() } != 0x5AFE_C0DE {
        return Err("contents changed across remapping");
    }
    Ok(())
}
