//! x86_64 kernel-stack switching

use core::arch::global_asm;

/// What a freshly made task starts running; it must never return.
pub type Entry = extern "C" fn() -> !;

/// Bytes of the `xmm6`-`xmm15` area.
const XMM_BYTES: usize = 10 * 16;
/// `rbp rbx rdi rsi r12 r13 r14 r15`.
const GPR_COUNT: usize = 8;
/// The Windows x64 ABI's shadow space, which a callee may use above its return address.
const SHADOW_BYTES: usize = 32;

global_asm!(
    r#"
.section .text.sched_switch,"xr"
.global dynamix_x86_switch
dynamix_x86_switch:
    // rcx = where to store the outgoing stack pointer, rdx = incoming one
    push rbp
    push rbx
    push rdi
    push rsi
    push r12
    push r13
    push r14
    push r15
    sub rsp, 160
    movups [rsp + 0], xmm6
    movups [rsp + 16], xmm7
    movups [rsp + 32], xmm8
    movups [rsp + 48], xmm9
    movups [rsp + 64], xmm10
    movups [rsp + 80], xmm11
    movups [rsp + 96], xmm12
    movups [rsp + 112], xmm13
    movups [rsp + 128], xmm14
    movups [rsp + 144], xmm15
    mov [rcx], rsp
    mov rsp, rdx
    movups xmm6, [rsp + 0]
    movups xmm7, [rsp + 16]
    movups xmm8, [rsp + 32]
    movups xmm9, [rsp + 48]
    movups xmm10, [rsp + 64]
    movups xmm11, [rsp + 80]
    movups xmm12, [rsp + 96]
    movups xmm13, [rsp + 112]
    movups xmm14, [rsp + 128]
    movups xmm15, [rsp + 144]
    add rsp, 160
    pop r15
    pop r14
    pop r13
    pop r12
    pop rsi
    pop rdi
    pop rbx
    pop rbp
    ret
"#
);

unsafe extern "win64" {
    fn dynamix_x86_switch(prev_sp: *mut usize, next_sp: usize);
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
    unsafe { dynamix_x86_switch(prev_sp, next_sp) }
}

/// Lays out a stack so the first [`switch`] to it starts `entry` with
/// interrupts as they were at the switch. `stack_top` is the end of the stack
/// memory. Returns the stack pointer to hand to [`switch`].
///
/// # Safety
/// `stack_top` must be the end of a writable region large enough for the
/// initial frame (about 300 bytes) plus whatever `entry` uses.
pub unsafe fn init_stack(stack_top: usize, entry: Entry) -> usize {
    let top = stack_top & !0xF;
    // `entry` is "called" by the final `ret` of `switch`. A real call leaves
    // the stack 8 bytes off 16-byte alignment (the return address), with the
    // caller's shadow space above that return address. The return address
    // `entry` sees is 0, which also ends any backtrace.
    let entry_slot = top - SHADOW_BYTES - 16;
    let sp = entry_slot - GPR_COUNT * 8 - XMM_BYTES;

    let words = (top - sp) / 8;
    for i in 0..words {
        // SAFETY: inside the region the caller vouched for; zeroes the saved
        // registers (so `rbp` is 0, the end of the frame chain) and the
        // fake return address.
        unsafe { (sp as *mut usize).add(i).write(0) };
    }
    // SAFETY: as above.
    unsafe { (entry_slot as *mut usize).write(entry as usize) };
    sp
}
