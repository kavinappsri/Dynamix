//! Model-specific registers.

use core::arch::asm;

/// Reads `msr`.
///
/// # Safety
/// The CPU must implement `msr`; an unknown one faults.
#[inline]
pub unsafe fn read(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: the caller guarantees the register exists.
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    (u64::from(high) << 32) | u64::from(low)
}

/// Writes `value` to `msr`.
///
/// # Safety
/// The CPU must implement `msr` and accept `value`, and the change in
/// behavior it asks for must not break what the running code relies on.
#[inline]
pub unsafe fn write(msr: u32, value: u64) {
    // SAFETY: the caller guarantees the write is valid. Not `nomem`: some
    // registers change how memory is accessed.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32,
            options(nostack, preserves_flags))
    };
}
