//! x86_64 CPU control: interrupt masking, idling and the per-CPU base register.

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

/// `IA32_GS_BASE`: the base address `gs:`-relative accesses use.
const IA32_GS_BASE: u32 = 0xC000_0101;

/// Makes `base` this core's per-CPU block.
///
/// The first machine word at `base` is reserved for the architecture: this
/// stores `base` itself there, so that [`percpu_base`] is a single `gs:[0]`
/// load. Call it once per core, after the GDT is loaded (reloading a segment
/// register is what could clobber the base on some CPUs; the kernel only
/// reloads `ds`, `es` and `ss`).
///
/// # Safety
/// `base` must be a valid, 8-byte aligned, writable address that stays valid
/// for as long as this core runs.
pub unsafe fn set_percpu_base(base: usize) {
    // SAFETY: the caller guarantees `base` is writable and aligned.
    unsafe { (base as *mut usize).write(base) };
    // SAFETY: `wrmsr` to `IA32_GS_BASE` only changes what `gs:` resolves to,
    // which nothing else in the kernel uses; `base` is canonical (it is a
    // kernel address).
    unsafe {
        asm!(
        "wrmsr",
        in("ecx") IA32_GS_BASE,
        in("eax") base as u32,
        in("edx") (base as u64 >> 32) as u32,
        options(nomem, nostack, preserves_flags)
        )
    };
}

/// The value passed to [`set_percpu_base`] on this core, or garbage if it was
/// never called (the caller keeps track of that).
///
/// Not `pure`: after a context switch the same code can run on another core
/// and must read that core's value, so the compiler may not reuse an earlier
/// result across anything that can reschedule.
#[inline]
pub fn percpu_base() -> usize {
    let base: usize;
    // SAFETY: reads the self pointer `set_percpu_base` stored at `gs:[0]`.
    unsafe { asm!("mov {}, gs:[0]", out(reg) base, options(nostack, preserves_flags)) };
    base
}
