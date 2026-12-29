//! The GICv3 CPU interface, which is reached through system registers.

use core::arch::asm;

macro_rules! read_icc {
    ($name:literal) => {{
        let value: u64;
        // SAFETY: the caller's register has no memory side effects.
        unsafe { asm!(concat!("mrs {}, ", $name), out(reg) value, options(nostack, preserves_flags)) };
        value
    }};
}

macro_rules! write_icc {
    ($name:literal, $value:expr) => {{
        // SAFETY: the registers written here only configure interrupt delivery.
        unsafe { asm!(concat!("msr ", $name, ", {}"), "isb", in(reg) $value as u64, options(nostack, preserves_flags)) };
    }};
}

/// Switches this core to the system register interface. Returns false if the
/// core, or the level above it, does not allow that.
pub fn enable_system_registers() -> bool {
    let sre = read_icc!("icc_sre_el1");
    write_icc!("icc_sre_el1", sre | 1);
    read_icc!("icc_sre_el1") & 1 != 0
}

/// Unmasks group 1 interrupts more urgent than `priority_mask` on this core.
/// An end-of-interrupt both drops the priority and deactivates.
pub fn enable_cpu_interface(priority_mask: u8) {
    write_icc!("icc_pmr_el1", priority_mask);
    write_icc!("icc_bpr1_el1", 0u64);
    let control = read_icc!("icc_ctlr_el1");
    write_icc!("icc_ctlr_el1", control & !(1 << 1));
    write_icc!("icc_igrpen1_el1", 1u64);
}

/// Acknowledges the most urgent pending interrupt and returns `ICC_IAR1`.
pub fn acknowledge() -> u32 {
    let iar = read_icc!("icc_iar1_el1") as u32;
    // SAFETY: a barrier. The acknowledge must complete before the handler runs.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
    iar
}

pub fn end_of_interrupt(iar: u32) {
    write_icc!("icc_eoir1_el1", iar);
}

/// Sends a software interrupt; `value` is in the `ICC_SGI1R` format. Stores
/// made before this are visible to the cores that take it.
pub fn send_sgi(value: u64) {
    // SAFETY: a barrier.
    unsafe { asm!("dsb ishst", options(nostack, preserves_flags)) };
    write_icc!("icc_sgi1r_el1", value);
}
