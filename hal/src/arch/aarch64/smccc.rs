//! Arm SMC Calling Convention (SMCCC).

use core::arch::asm;

macro_rules! smccc_call {
    ($instruction:literal, $function:expr) => {{
        let result: usize;
        asm!(
            $instruction,
            inlateout("x0") $function as usize => result,
            lateout("x1") _, lateout("x2") _, lateout("x3") _, lateout("x4") _,
            lateout("x5") _, lateout("x6") _, lateout("x7") _, lateout("x8") _,
            lateout("x9") _, lateout("x10") _, lateout("x11") _, lateout("x12") _,
            lateout("x13") _, lateout("x14") _, lateout("x15") _, lateout("x16") _,
            lateout("x17") _,
            options(nostack),
        );
        result
    }};
}

/// Calls `function` through the hypervisor conduit; returns `x0`.
///
/// # Safety
/// `function` must be a call the firmware implements, with no arguments.
pub unsafe fn hvc(function: u32) -> usize {
    // SAFETY: upheld by the caller.
    unsafe { smccc_call!("hvc #0", function) }
}

/// Calls `function` through the secure monitor conduit; returns `x0`.
///
/// # Safety
/// `function` must be a call the firmware implements, with no arguments.
pub unsafe fn smc(function: u32) -> usize {
    // SAFETY: upheld by the caller.
    unsafe { smccc_call!("smc #0", function) }
}
