//! 32-bit Arm CPU control: interrupt masking, idling and the per-CPU base register.

use core::arch::asm;

/// The `I` (IRQ mask) bit of CPSR.
const CPSR_I: usize = 1 << 7;

/// Masks interrupts and idles this core forever.
pub fn hlt_frvr() -> ! {
    irq_disable();
    loop {
        // SAFETY: only idles the core until the next event.
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}

/// Saved interrupt-enable state; see [`irq_save`] / [`irq_restore`].
#[derive(Clone, Copy, Debug)]
pub struct IrqState(usize);

/// Masks interrupts and returns their previous state.
#[inline]
pub fn irq_save() -> IrqState {
    let cpsr: usize;
    // SAFETY: reads CPSR and sets the I bit; no other side effects.
    unsafe { asm!("mrs {}, cpsr", "cpsid i", out(reg) cpsr, options(nostack)) };
    IrqState(cpsr)
}

/// Restores the state returned by [`irq_save`] on the same core.
#[inline]
pub fn irq_restore(state: IrqState) {
    // SAFETY: writes back only the CPSR control field read by `irq_save`.
    unsafe { asm!("msr cpsr_c, {}", in(reg) state.0, options(nostack)) };
}

/// Unmasks interrupts on the current core.
#[inline]
pub fn irq_enable() {
    // SAFETY: only changes the interrupt mask.
    unsafe { asm!("cpsie i", options(nostack)) };
}

/// Masks interrupts on the current core.
#[inline]
pub fn irq_disable() {
    // SAFETY: only changes the interrupt mask.
    unsafe { asm!("cpsid i", options(nostack)) };
}

/// Whether interrupts are currently unmasked on this core.
#[inline]
pub fn irqs_enabled() -> bool {
    let state = irq_save();
    irq_restore(state);
    state.0 & CPSR_I == 0
}

/// Unmasks interrupts and idles the core until one arrives.
#[inline]
pub fn irq_enable_and_wait() {
    // SAFETY: idles the core and unmasks interrupts, nothing else. `wfi`
    // wakes on a pending interrupt even while it is masked.
    unsafe { asm!("wfi", "cpsie i", options(nomem, nostack)) };
}

/// Idles the core until the next interrupt (or event) arrives.
#[inline]
pub fn wait_for_interrupt() {
    // SAFETY: idles the core only.
    unsafe { asm!("wfi", options(nomem, nostack)) };
}

/// Sets this core's per-CPU block in `TPIDRPRW`.
///
/// # Safety
/// `base` must stay valid for as long as this core runs, and nothing else may
/// use `TPIDRPRW`.
pub unsafe fn set_percpu_base(base: usize) {
    // SAFETY: writes a register nothing else in the kernel uses.
    unsafe { asm!("mcr p15, 0, {}, c13, c0, 4", in(reg) base, options(nomem, nostack, preserves_flags)) };
}

/// The value passed to [`set_percpu_base`] on this core.
///
/// Not pure: a context switch may move the caller to another core.
#[inline]
pub fn percpu_base() -> usize {
    let base: usize;
    // SAFETY: reads a register only `set_percpu_base` writes.
    unsafe { asm!("mrc p15, 0, {}, c13, c0, 4", out(reg) base, options(nostack, preserves_flags)) };
    base
}

/// Makes earlier stores visible to other cores and devices before any later
/// store, such as the device write that interrupts them.
#[inline]
pub fn write_barrier() {
    // SAFETY: a barrier.
    unsafe { core::arch::asm!("dsb ishst", options(nostack, preserves_flags)) };
}
