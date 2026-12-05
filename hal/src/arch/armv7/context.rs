//! 32-bit Arm kernel-stack switching, the architecture half of `runtime::sched`.
//!
//! A task that is not running is just a stack pointer. At it sit the AAPCS
//! callee-saved registers `r4`-`r11`, plus `r12` (scratch, saved only to keep
//! the frame 8-byte sized) and `lr`, the resume address. The target is
//! soft-float, so there is no FP state to carry. Interrupts push all of their
//! own state onto the stack of whatever was running (see `vectors.s`).

use core::arch::global_asm;

/// What a freshly made task starts running; it must never return.
pub type Entry = extern "C" fn() -> !;

/// `r4`-`r12` and `lr`, 4 bytes each.
const FRAME_BYTES: usize = 10 * 4;
/// Offset of `lr` (the resume address) in the frame.
const LR_OFFSET: usize = 9 * 4;

global_asm!(
    r#"
.section .text.sched_switch,"ax"
.arm
.global dynamix_armv7_switch
.type dynamix_armv7_switch, %function
dynamix_armv7_switch:
    /* r0 = where to store the outgoing stack pointer, r1 = incoming one */
    stmfd sp!, {{r4-r12, lr}}
    str sp, [r0]
    mov sp, r1
    ldmfd sp!, {{r4-r12, lr}}
    bx lr
"#
);

unsafe extern "C" {
    fn dynamix_armv7_switch(prev_sp: *mut usize, next_sp: usize);
}

/// Saves the running task's context on its stack, stores the resulting stack
/// pointer in `*prev_sp`, and resumes the context whose stack pointer is
/// `next_sp`. Returns when something switches back to the saved context.
///
/// # Safety
/// `next_sp` must come from [`init_stack`] or from an earlier `*prev_sp` of a
/// context that is not running anywhere, and `prev_sp` must stay valid until
/// then. Interrupts must be masked.
#[inline(never)]
pub unsafe fn switch(prev_sp: *mut usize, next_sp: usize) {
    // SAFETY: forwarded to the caller.
    unsafe { dynamix_armv7_switch(prev_sp, next_sp) }
}

/// Lays out a stack so the first [`switch`] to it starts `entry`. `stack_top`
/// is the end of the stack memory. Returns the stack pointer to hand to
/// [`switch`].
///
/// # Safety
/// `stack_top` must be the end of a writable region large enough for the
/// initial frame (40 bytes) plus whatever `entry` uses.
pub unsafe fn init_stack(stack_top: usize, entry: Entry) -> usize {
    let sp = (stack_top & !0x7) - FRAME_BYTES;
    for i in 0..FRAME_BYTES / 4 {
        // SAFETY: inside the region the caller vouched for; zeroes every
        // saved register, so `r11` is 0 (the end of the frame chain).
        unsafe { (sp as *mut usize).add(i).write(0) };
    }
    // SAFETY: as above.
    unsafe { ((sp + LR_OFFSET) as *mut usize).write(entry as usize) };
    sp
}
