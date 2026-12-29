.section .rodata.x86_trampoline,"a",@progbits
.balign 16
.global x86_trampoline_start
.global x86_trampoline_end

x86_trampoline_start:
    .code16
    cli
    cld
    mov ax, cs
    mov ds, ax
    /* lgdt [x86_trampoline_gdt_pointer - x86_trampoline_start] */
    .byte 0x0F, 0x01, 0x16
    .word x86_trampoline_gdt_pointer - x86_trampoline_start
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    /* jmp far ptr 0x08 : (x86_trampoline_protected - x86_trampoline_start + {base}) */
    .byte 0x66, 0xEA
    .long x86_trampoline_protected - x86_trampoline_start + {base}
    .word 0x08

    .balign 16

x86_trampoline_protected:
    .code32
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    xor eax, eax
    mov fs, ax
    mov gs, ax

    mov eax, dword ptr [{data_cr4}]
    mov cr4, eax
    mov eax, dword ptr [{data_cr3}]
    mov cr3, eax

    /* Long mode enable*/
    mov ecx, 0xC0000080
    mov eax, dword ptr [{data_efer}]
    mov edx, dword ptr [{data_efer} + 4]
    or eax, 0x100
    wrmsr

    mov eax, dword ptr [{data_cr0}]
    mov cr0, eax
    /* jmp far ptr 0x18 : (x86_trampoline_long - x86_trampoline_start + {base}) */
    .byte 0xEA
    .long x86_trampoline_long - x86_trampoline_start + {base}
    .word 0x18

    .balign 16

x86_trampoline_long:
    .code64
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax

    xor eax, eax
    xor edx, edx
    mov ecx, 0xC0000101
    wrmsr
    mov ecx, 0xC0000102
    wrmsr

    mov rsp, qword ptr [{data_stack_top}]
    mov rdi, qword ptr [{data_cpu_index}]
    mov rax, qword ptr [{data_entry}]
    xor ebp, ebp
    call rax

2:
    hlt
    jmp 2b
    .balign 8

x86_trampoline_gdt:
    .quad 0
    .quad 0x00CF9A000000FFFF   /* 0x08: 32-bit code */
    .quad 0x00CF92000000FFFF   /* 0x10: data */
    .quad 0x00AF9A000000FFFF   /* 0x18: 64-bit code */
x86_trampoline_gdt_pointer:
    .word x86_trampoline_gdt_pointer - x86_trampoline_gdt - 1
    .long x86_trampoline_gdt - x86_trampoline_start + {base}
x86_trampoline_end:
    .code64