//! Arm SMC Calling Convention (SMCCC).

use core::arch::asm;

/// Calls `function` with `args` (`r1` to `r3`) through the hypervisor
/// conduit; returns `r0`.
///
/// # Safety
/// `function` must be a call the firmware implements, and `args` must be what
/// it expects 
pub unsafe fn hvc(function: u32, args: [usize; 3]) -> usize {
    let result: usize;
    // SAFETY: upheld by the caller.
    unsafe {
        asm!(
        ".arch_extension virt",
        "hvc #0",
        inlateout("r0") function as usize => result,
        inlateout("r1") args[0] => _,
        inlateout("r2") args[1] => _,
        inlateout("r3") args[2] => _,
        lateout("r12") _,
        options(nostack),
        );
    }
    result
}

/// Calls `function` with `args` (`r1` to `r3`) through the secure monitor
/// conduit; returns `r0`.
///
/// # Safety
/// `function` must be a call the firmware implements, and `args` must be what
/// it expects 
pub unsafe fn smc(function: u32, args: [usize; 3]) -> usize {
    let result: usize;
    // SAFETY: upheld by the caller.
    unsafe {
        asm!(
        ".arch_extension sec",
        "smc #0",
        inlateout("r0") function as usize => result,
        inlateout("r1") args[0] => _,
        inlateout("r2") args[1] => _,
        inlateout("r3") args[2] => _,
        lateout("r12") _,
        options(nostack),
        );
    }
    result
}
