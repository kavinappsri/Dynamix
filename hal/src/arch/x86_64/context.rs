//! x86_64 task-context switching.

use core::arch::global_asm;

/// What a freshly made task starts running; it must never return.
pub type Entry = extern "C" fn() -> !;

/// `rbp rbx r12 r13 r14 r15`.
const GPR_COUNT: usize = 6;

// System V ABI
global_asm!(
    r#"
.section .text.sched_switch,"ax",@progbits
.global dynamix_x86_switch
dynamix_x86_switch:
    // rdi = where to store the outgoing stack pointer, rsi = incoming one
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
"#
);

unsafe extern "C" {
    fn dynamix_x86_switch(prev_sp: *mut usize, next_sp: usize);
}

/// Saves the current context to its stack and resumes `next_sp`.
/// Returns when context resumes.
///
/// # Safety
/// `next_sp` must come from [`init_stack`] or a saved, non-running context.
/// `prev_sp` must remain valid until this context resumes. Interrupts must be masked.
#[inline(never)]
pub unsafe fn switch(prev_sp: *mut usize, next_sp: usize) {
    // SAFETY: forwarded to the caller.
    unsafe { dynamix_x86_switch(prev_sp, next_sp) }
}

/// Prepares a stack so the first [`switch`] starts `entry` with the current
/// interrupt state, and returns the stack pointer to pass to [`switch`].
///
/// # Safety
/// `stack_top` must end a writable region large enough for the initial frame
/// (about 300 bytes) and `entry`'s stack use.
pub unsafe fn init_stack(stack_top: usize, entry: Entry) -> usize {
    let top = stack_top & !0xF;
    // call leaves stack off 16 byte align
    let entry_slot = top - 16;
    let sp = entry_slot - GPR_COUNT * 8;

    let words = (top - sp) / 8;
    for i in 0..words {
        // SAFETY: inside the caller-provided region; zeroes saved registers and the return address.
        unsafe { (sp as *mut usize).add(i).write(0) };
    }
    // SAFETY: inside the caller-provided region.
    unsafe { (entry_slot as *mut usize).write(entry as usize) };
    sp
}
