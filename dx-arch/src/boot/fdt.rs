//! Device-tree boot path (aarch64 and armv7).

use dx_base::firmware::boot_info::{BootInfo, HardwareDescription, RegionList};
use dx_base::firmware::dtb::Dtb;
use dx_base::mem::addr::{PhysAddr, PhysRange};

use crate::arch::mmu;

/// Parses the DTB at `address`.
fn parse(address: usize) -> Dtb<'static> {
    // SAFETY: the bootloader placed a DTB in RAM, and `address` reaches it.
    unsafe { Dtb::from_ptr(address) }.unwrap_or_else(|_| panic!("invalid DTB"))
}

#[unsafe(no_mangle)]
pub extern "C" fn fdt_entry(dtb_ptr: usize) -> ! {
    let dtb_phys = PhysAddr::new(dtb_ptr);

    // First read it where the boot tables have it, at its physical address, to
    // learn where RAM is. That mapping does not survive `mmu::init`.
    let early = parse(dtb_ptr);
    let dtb_range = PhysRange::new(dtb_phys, early.size());
    let memory_regions = RegionList::from_fill(|out| early.memory_regions(out));
    mmu::init(memory_regions.as_slice()).expect("MMU init failed");
    let address = mmu::map_normal(dtb_range).expect("the DTB is outside the direct map");

    let mut boot = BootInfo::empty();
    boot.memory_regions = memory_regions;
    boot.hardware_reserved_range = Some(dtb_range);
    boot.hardware = Some(HardwareDescription::Fdt(parse(address.as_usize())));

    super::store(boot);
    // SAFETY: just stored, and complete.
    unsafe { super::enter_kernel() }
}
