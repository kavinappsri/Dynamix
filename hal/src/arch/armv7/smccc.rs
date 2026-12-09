//! Arm SMC Calling Convention (SMCCC).

use core::arch::asm;

/// Calls `function` through the hypervisor conduit; returns `r0`.
///
/// # Safety
/// `function` must be a call the firmware implements, with no arguments.
pub unsafe fn hvc(function: u32) -> usize {
    let result: usize;
    // SAFETY: upheld by the caller.
    unsafe {
        asm!(
        ".arch_extension virt",
        "hvc #0",
        inlateout("r0") function as usize => result,
        lateout("r1") _,
        lateout("r2") _,
        lateout("r3") _,
        lateout("r12") _,
        options(nostack),
        );
    }
    result
}

/// Calls `function` through the secure monitor conduit; returns `r0`.
///
/// # Safety
/// `function` must be a call the firmware implements, with no arguments.
pub unsafe fn smc(function: u32) -> usize {
    let result: usize;
    // SAFETY: upheld by the caller.
    unsafe {
        asm!(
        ".arch_extension sec",
        "smc #0",
        inlateout("r0") function as usize => result,
        lateout("r1") _,
        lateout("r2") _,
        lateout("r3") _,
        lateout("r12") _,
        options(nostack),
        );
    }
    result
}
