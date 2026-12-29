//! Arm SMC Calling Convention (SMCCC).

use core::arch::asm;

macro_rules! smccc_call {
    ($instruction:literal, $function:expr, $args:expr) => {{
        let result: usize;
        let args: [usize; 3] = $args;
        asm!(
            $instruction,
            inlateout("x0") $function as usize => result,
            inlateout("x1") args[0] => _, inlateout("x2") args[1] => _, inlateout("x3") args[2] => _,
            lateout("x4") _,
            lateout("x5") _, lateout("x6") _, lateout("x7") _, lateout("x8") _,
            lateout("x9") _, lateout("x10") _, lateout("x11") _, lateout("x12") _,
            lateout("x13") _, lateout("x14") _, lateout("x15") _, lateout("x16") _,
            lateout("x17") _,
            options(nostack),
        );
        result
    }};
}

/// Calls `function` with `args` (`x1` to `x3`) through the hypervisor conduit;
/// returns `x0`.
///
/// # Safety
/// `function` must be a call the firmware implements, and `args` must be what
/// it expects
pub unsafe fn hvc(function: u32, args: [usize; 3]) -> usize {
    // SAFETY: upheld by the caller.
    unsafe { smccc_call!("hvc #0", function, args) }
}

/// Calls `function` with `args` (`x1` to `x3`) through the secure monitor
/// conduit; returns `x0`.
///
/// # Safety
/// `function` must be a call the firmware implements, and `args` must be what
/// it expects
pub unsafe fn smc(function: u32, args: [usize; 3]) -> usize {
    // SAFETY: upheld by the caller.
    unsafe { smccc_call!("smc #0", function, args) }
}
