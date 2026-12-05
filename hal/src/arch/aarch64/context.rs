//! AArch64 kernel-stack switching

use core::arch::global_asm;

/// What a freshly made task starts running; it must never return.
pub type Entry = extern "C" fn() -> !;

/// 12 general registers (`x19`-`x30`) and 8 SIMD ones (`d8`-`d15`), 8 bytes each.
const FRAME_BYTES: usize = (12 + 8) * 8;
/// Offset of `x30` (the resume address) in the frame.
const LR_OFFSET: usize = 11 * 8;

global_asm!(
    r#"
.section .text.sched_switch,"ax"
.global dynamix_aarch64_switch
.type dynamix_aarch64_switch, %function
dynamix_aarch64_switch:
    // x0 = where to store the outgoing stack pointer, x1 = incoming one
    sub sp, sp, #160
    stp x19, x20, [sp, #0]
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
    stp d8, d9, [sp, #96]
    stp d10, d11, [sp, #112]
    stp d12, d13, [sp, #128]
    stp d14, d15, [sp, #144]
    mov x9, sp
    str x9, [x0]
    mov sp, x1
    ldp x19, x20, [sp, #0]
    ldp x21, x22, [sp, #16]
    ldp x23, x24, [sp, #32]
    ldp x25, x26, [sp, #48]
    ldp x27, x28, [sp, #64]
    ldp x29, x30, [sp, #80]
    ldp d8, d9, [sp, #96]
    ldp d10, d11, [sp, #112]
    ldp d12, d13, [sp, #128]
    ldp d14, d15, [sp, #144]
    add sp, sp, #160
    ret
"#
);

unsafe extern "C" {
    fn dynamix_aarch64_switch(prev_sp: *mut usize, next_sp: usize);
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
    unsafe { dynamix_aarch64_switch(prev_sp, next_sp) }
}

/// Lays out a stack so the first [`switch`] to it starts `entry`. `stack_top`
/// is the end of the stack memory. Returns the stack pointer to hand to
/// [`switch`].
///
/// # Safety
/// `stack_top` must be the end of a writable region large enough for the
/// initial frame (160 bytes) plus whatever `entry` uses
pub unsafe fn init_stack(stack_top: usize, entry: Entry) -> usize {
    let sp = (stack_top & !0xF) - FRAME_BYTES;
    for i in 0..FRAME_BYTES / 8 {
        // SAFETY: inside the region the caller vouched for; zeroes every
        // saved register, so `x29` is 0 (the end of the frame chain).
        unsafe { (sp as *mut usize).add(i).write(0) };
    }
    // SAFETY: as above.
    unsafe { ((sp + LR_OFFSET) as *mut usize).write(entry as usize) };
    sp
}
