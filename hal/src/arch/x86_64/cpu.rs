//! x86_64 CPU control: interrupt masking and idling.

use core::arch::asm;

/// The interrupt-enable bit of RFLAGS.
const FLAGS_IF: usize = 1 << 9;

/// Masks interrupts and idles this core forever.
pub fn hlt_frvr() -> ! {
    // SAFETY: masking interrupts has no memory effects, and nothing here
    // depends on them being enabled.
    unsafe { asm!("cli", options(nomem, nostack)) };
    loop {
        // SAFETY: only idles the core until the next event.
        unsafe { asm!("hlt", options(nomem, nostack)) };
    }
}

/// Saved interrupt-enable state; see [`irq_save`] / [`irq_restore`].
#[derive(Clone, Copy, Debug)]
pub struct IrqState(usize);

/// Masks interrupts on the current core and returns what the state was
/// before.
#[inline]
pub fn irq_save() -> IrqState {
    let flags: usize;
    // SAFETY: push/pop are balanced; `cli` only masks interrupts. Memory is
    // deliberately not declared untouched so this acts as a compiler barrier.
    unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) };
    IrqState(flags)
}

/// Restores the state returned by [`irq_save`] on the same core.
#[inline]
pub fn irq_restore(state: IrqState) {
    if state.0 & FLAGS_IF != 0 {
        // SAFETY: interrupts were enabled when the matching `irq_save` ran.
        unsafe { asm!("sti") };
    }
}

/// Unmasks interrupts on the current core.
#[inline]
pub fn irq_enable() {
    // SAFETY: only changes the interrupt mask.
    unsafe { asm!("sti") };
}

/// Masks interrupts on the current core.
#[inline]
pub fn irq_disable() {
    // SAFETY: only changes the interrupt mask.
    unsafe { asm!("cli") };
}

/// Whether interrupts are currently unmasked on this core.
#[inline]
pub fn irqs_enabled() -> bool {
    let state = irq_save();
    irq_restore(state);
    state.0 & FLAGS_IF != 0
}

/// Unmasks interrupts and idles the core until one arrives.
#[inline]
pub fn irq_enable_and_wait() {
    // SAFETY: idles the core and unmasks interrupts, nothing else. The
    // instruction after `sti` runs before any interrupt is taken, so `hlt` is
    // reached with the wake-up still pending.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

/// Idles the core until the next interrupt (or event) arrives.
#[inline]
pub fn wait_for_interrupt() {
    // SAFETY: idles the core only.
    unsafe { asm!("hlt", options(nomem, nostack)) };
}
