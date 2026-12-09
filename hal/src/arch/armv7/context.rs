//! ARMv7 task switching saves the AAPCS callee-saved registers.
//! IRQ frames use the active task's stack.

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

/// Saves the current context to its stack and resumes `next_sp`.
/// Returns when this context resumes.
///
/// # Safety
/// `next_sp` must come from [`init_stack`] or a saved, non-running context.
/// `prev_sp` must remain valid until this context resumes. Interrupts must be masked.
#[inline(never)]
pub unsafe fn switch(prev_sp: *mut usize, next_sp: usize) {
    // SAFETY: forwarded to the caller.
    unsafe { dynamix_armv7_switch(prev_sp, next_sp) }
}

/// Prepares a stack so the first [`switch`] to it starts `entry` and returns
/// the stack pointer to pass to [`switch`].
///
/// # Safety
/// `stack_top` must end a writable region large enough for the initial frame
/// (40 bytes) and `entry`'s stack use.
pub unsafe fn init_stack(stack_top: usize, entry: Entry) -> usize {
    let sp = (stack_top & !0x7) - FRAME_BYTES;
    for i in 0..FRAME_BYTES / 4 {
        // SAFETY: inside the caller-provided region; zeroing makes r11 end the frame chain.
        unsafe { (sp as *mut usize).add(i).write(0) };
    }
    // SAFETY: inside the caller-provided region.
    unsafe { ((sp + LR_OFFSET) as *mut usize).write(entry as usize) };
    sp
}
