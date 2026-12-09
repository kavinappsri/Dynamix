// Normalize exception frames to [vector][error][rip][cs][rflags][rsp][ss].
// `isr_common` saves GPRs and calls Rust using the Win64 ABI.

.section .text.x86_isr,"xr"
.balign 16

.macro ISR_NOERR vec
.balign 16
isr_stub_\vec:
    push 0
    push \vec
    jmp isr_common
.endm

.macro ISR_ERR vec
.balign 16
isr_stub_\vec:
    push \vec
    jmp isr_common
.endm

.irp v,0,1,2,3,4,5,6,7,9,15,16,18,19,20,22,23,24,25,26,27,28,31
    ISR_NOERR \v
.endr
.irp v,8,10,11,12,13,14,17,21,29,30
    ISR_ERR \v
.endr

.balign 16
isr_common:
    cld
    push rax
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    // Interrupts can arrive anywhere, so preserve FPU/SSE state around Rust.
    mov rbp, rsp
    and rsp, -16
    sub rsp, 512
    fxsave [rsp]
    mov rcx, rbp
    sub rsp, 32
    call x86_exception_handler
    add rsp, 32
    fxrstor [rsp]
    mov rsp, rbp

    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    add rsp, 16
    iretq

// Vectors 32-255 share 224 fixed-size stubs; `irq_common` derives the vector
// from the return address, and Rust computes each gate from the 16-byte stride.
.balign 16
.global irq_stub_first
irq_stub_first:
.rept 224
    push 0
    call irq_common
    .balign 16
.endr

// Recover the vector from the call return address, preserving the normalized frame.
irq_common:
    push rax
    push rcx
    mov rax, [rsp + 16]
    lea rcx, [rip + irq_stub_first]
    sub rax, rcx
    shr rax, 4
    add rax, 32
    mov [rsp + 16], rax
    pop rcx
    pop rax
    jmp isr_common

.section .rdata,"dr"
.balign 8
.global isr_stub_table
isr_stub_table:
.irp v,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    .quad isr_stub_\v
.endr
