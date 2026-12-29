//! The GICv3 CPU interface, which is reached through CP15 registers.

use core::arch::asm;

macro_rules! read_icc {
    ($($operands:literal),+) => {{
        let value: u32;
        // SAFETY: the caller's register has no memory side effects.
        unsafe { asm!(concat!("mrc p15, ", $($operands),+), out(reg) value, options(nostack, preserves_flags)) };
        value
    }};
}

macro_rules! write_icc {
    ($instruction:literal, $value:expr) => {{
        // SAFETY: the registers written here only configure interrupt delivery.
        unsafe { asm!($instruction, "isb", in(reg) $value as u32, options(nostack, preserves_flags)) };
    }};
}

/// Switches this core to the system register interface. Returns false if the
/// core, or the level above it, does not allow that.
pub fn enable_system_registers() -> bool {
    let sre = read_icc!("0, {}, c12, c12, 5");
    write_icc!("mcr p15, 0, {}, c12, c12, 5", sre | 1);
    read_icc!("0, {}, c12, c12, 5") & 1 != 0
}

/// Unmasks group 1 interrupts more urgent than `priority_mask` on this core.
/// An end-of-interrupt both drops the priority and deactivates.
pub fn enable_cpu_interface(priority_mask: u8) {
    write_icc!("mcr p15, 0, {}, c4, c6, 0", priority_mask); // ICC_PMR
    write_icc!("mcr p15, 0, {}, c12, c12, 3", 0u32); // ICC_BPR1
    let control = read_icc!("0, {}, c12, c12, 4");
    write_icc!("mcr p15, 0, {}, c12, c12, 4", control & !(1 << 1)); // ICC_CTLR
    write_icc!("mcr p15, 0, {}, c12, c12, 7", 1u32); // ICC_IGRPEN1
}

/// Acknowledges the most urgent pending interrupt and returns `ICC_IAR1`.
pub fn acknowledge() -> u32 {
    let iar = read_icc!("0, {}, c12, c12, 0");
    // SAFETY: a barrier. The acknowledge must complete before the handler runs.
    unsafe { asm!("dsb", options(nostack, preserves_flags)) };
    iar
}

pub fn end_of_interrupt(iar: u32) {
    write_icc!("mcr p15, 0, {}, c12, c12, 1", iar);
}

/// Sends a software interrupt; `value` is in the `ICC_SGI1R` format. Stores
/// made before this are visible to the cores that take it.
pub fn send_sgi(value: u64) {
    // SAFETY: a barrier, then a write that only raises an interrupt.
    unsafe {
        asm!(
            "dsb ishst",
            "mcrr p15, 0, {low}, {high}, c12",
            "isb",
            low = in(reg) value as u32,
            high = in(reg) (value >> 32) as u32,
            options(nostack, preserves_flags),
        );
    }
}
