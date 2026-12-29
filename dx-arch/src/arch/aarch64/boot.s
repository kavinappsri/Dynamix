.section .text.boot, "ax"
.global _start

_start:
    /* ARM64 boot header. */
    b _execution_entry    /* 0x00: branch over header */
    .word 0               /* 0x04: Reserved */
    .quad 0               /* 0x08: text_offset */
    .quad _image_size     /* 0x10: image size */
    .quad 0x2             /* 0x18: little-endian, 4 KiB pages */
    .quad 0               /* 0x20: Reserved */
    .quad 0               /* 0x28: Reserved */
    .quad 0               /* 0x30: Reserved */
    .ascii "ARM\x64"      /* 0x38: magic */
    .word 0               /* 0x3C: Reserved (PE header offset if EFI) */

_execution_entry:
    /* Preserve the DTB pointer. */
    mov x19, x0

    bl _leave_el2

    /* Get the physical address of _start. */
    adrp x20, _start
    add x20, x20, #:lo12:_start

    /* Get _kernel_vma_start. */
    movz x21, #:abs_g3:_kernel_vma_start
    movk x21, #:abs_g2_nc:_kernel_vma_start
    movk x21, #:abs_g1_nc:_kernel_vma_start
    movk x21, #:abs_g0_nc:_kernel_vma_start

    /* Get the physical address of .boottables. */
    movz x22, #:abs_g3:_boottables_start
    movk x22, #:abs_g2_nc:_boottables_start
    movk x22, #:abs_g1_nc:_boottables_start
    movk x22, #:abs_g0_nc:_boottables_start

    sub x22, x22, x21
    add x22, x22, x20

    /* Clear the six boot-table pages. */
    mov x0, x22
    mov x1, #(6 * 4096)
    add x1, x0, x1                   /* end address */

_zero_boottables:
    cmp  x0, x1
    b.hs _zero_boottables_done
    stp  xzr, xzr, [x0], #16
    b    _zero_boottables

_zero_boottables_done:
    movz x23, #:abs_g3:_stack_top
    movk x23, #:abs_g2_nc:_stack_top
    movk x23, #:abs_g1_nc:_stack_top
    movk x23, #:abs_g0_nc:_stack_top

    /* Set the stack pointer. */
    sub x23, x23, x21
    add x23, x23, x20
    mov sp, x23

    /* .boottables layout: TTBR0 L0/L1/L2, then TTBR1 L0/L1/L2. */
    mov x28, x22                  /* x28 = TTBR0 L0 base */
    add x24, x22, #4096           /* x24 = TTBR0 L1 base */
    add x25, x22, #8192           /* x25 = TTBR0 L2 base */
    add x9,  x22, #12288          /* x9  = TTBR1 L0 base */
    add x26, x22, #16384          /* x26 = TTBR1 L1 base */
    add x27, x22, #20480          /* x27 = TTBR1 L2 base */

    /* Level 0 entries. */
    lsr x1, x20, #39
    and x1, x1, #0x1FF
    orr x4, x24, #0b11
    str x4, [x28, x1, lsl #3]
    lsr x1, x21, #39
    and x1, x1, #0x1FF
    orr x4, x26, #0b11
    str x4, [x9, x1, lsl #3]

    /* L2 block descriptor for normal RAM. */
    mov x0, #0x701

    /* Assumes x20 is 2 MiB aligned. */

    /* TTBR0 identity map */
    lsr x1, x20, #21              /* x1 = phys_load_addr >> 21 */
    and x1, x1, #0x1FF            /* x1 = starting L2 index */
    mov x2, #16                   /* x2 = remaining entries to write */
    mov x3, x20                   /* x3 = running physical address */

ttbr0_l2_loop:
    orr x4, x3, x0                /* x4 = block descriptor for this 2MB */
    str x4, [x25, x1, lsl #3]
    add x1, x1, #1
    add x3, x3, #0x200000         /* += 2MB */
    subs x2, x2, #1
    b.ne ttbr0_l2_loop

    /* Map the DTB if it shares the TTBR0 L1 entry. */
    lsr x5, x19, #30
    lsr x6, x20, #30
    cmp x5, x6
    b.ne skip_dtb_map
    lsr x5, x19, #21              /* x5 = DTB 2MB block number */
    and x1, x5, #0x1FF            /* x1 = L2 index */
    lsl x3, x5, #21               /* x3 = block's physical address */
    orr x4, x3, x0
    str x4, [x25, x1, lsl #3]
    add x1, x1, #1
    cmp x1, #0x200
    b.hs skip_dtb_map             /* next block would leave this L2 table */
    add x3, x3, #0x200000
    orr x4, x3, x0
    str x4, [x25, x1, lsl #3]
skip_dtb_map:

    /* Install the TTBR0 L1 table descriptor. */
    lsr x1, x20, #30
    and x1, x1, #0x1FF
    orr x4, x25, #0b11            /* valid(bit0) | table(bit1) */
    str x4, [x24, x1, lsl #3]

    /* Build the TTBR1 higher-half map. */
    lsr x1, x21, #21
    and x1, x1, #0x1FF
    mov x2, #16
    mov x3, x20

ttbr1_l2_loop:
    orr x4, x3, x0
    str x4, [x27, x1, lsl #3]
    add x1, x1, #1
    add x3, x3, #0x200000
    subs x2, x2, #1
    b.ne ttbr1_l2_loop

    lsr x1, x21, #30
    and x1, x1, #0x1FF
    orr x4, x27, #0b11
    str x4, [x26, x1, lsl #3]

    /* Configure MAIR, TCR, and both translation-table roots. */
    /* MAIR: index 0 normal, 1 nGnRnE device, 2 non-cacheable normal. */
    movz x0, #0x00ff
    movk x0, #0x0044, lsl #16
    msr mair_el1, x0

    /* 48-bit addresses in both halves (T0SZ = T1SZ = 16). */
    movz x0, #0x3510
    movk x0, #0xb510, lsl #16
    /* IPS: physical addresses as wide as this core has, up to 48 bits. */
    mrs x1, id_aa64mmfr0_el1
    and x1, x1, #0xf              /* PARange, in the same encoding */
    mov x2, #5
    cmp x1, x2
    csel x1, x1, x2, lo
    bfi x0, x1, #32, #3
    msr tcr_el1, x0

    msr ttbr0_el1, x28
    msr ttbr1_el1, x9

    dsb ish
    isb

    tlbi vmalle1
    dsb ish
    isb

    /* Enable the MMU and instruction/data caches. */
    mrs x0, sctlr_el1
    orr x0, x0, #(1 << 0)
    orr x0, x0, #(1 << 2)
    orr x0, x0, #(1 << 12)
    msr sctlr_el1, x0
    isb

    /* Continue at the higher-half entry. */
    movz x0, #:abs_g3:_hh_entry
    movk x0, #:abs_g2_nc:_hh_entry
    movk x0, #:abs_g1_nc:_hh_entry
    movk x0, #:abs_g0_nc:_hh_entry
    br   x0

_hang_boot:
    wfe
    b _hang_boot

.section .text._hh_entry, "ax"
.global _hh_entry

_hh_entry:
    /* Initialize the aligned stack pointer. */
    ldr x0, =_stack_top
    and x0, x0, #~0xF
    mov sp, x0

    /* Enable SIMD and FP access. */
    mrs x0, cpacr_el1
    orr x0, x0, #(3 << 20)
    msr cpacr_el1, x0
    isb

    /* Clear .bss. */
    ldr x0, =_bss_start
    ldr x1, =_bss_end

bss_loop:
    cmp x0, x1
    b.hs bss_done
    str xzr, [x0], #8
    b bss_loop

bss_done:
    /* Restore the DTB argument. */
    mov x0, x19
    bl fdt_entry

hang:
    wfe
    b hang

.section .text.boot, "ax"
.global _secondary_entry

/* Entry Point for secondary CPU's */
_secondary_entry:
    bl _leave_el2

    /* the register is undefined out of reset. */
    msr tpidr_el1, xzr

    ldp x1, x2, [x0, #0]          /* ttbr0, ttbr1 */
    ldp x3, x4, [x0, #16]         /* mair, tcr */
    ldr x5, [x0, #32]             /* sctlr, with MMU and caches enabled */
    ldp x6, x7, [x0, #40]         /* stack_top, entry */
    ldr x0, [x0, #56]             /* cpu_index, entry's argument */

    msr mair_el1, x3
    msr tcr_el1, x4
    msr ttbr0_el1, x1
    msr ttbr1_el1, x2
    dsb ish
    isb

    tlbi vmalle1
    dsb ish
    isb

    /* Enable SIMD and FP access. */
    mrs x8, cpacr_el1
    orr x8, x8, #(3 << 20)
    msr cpacr_el1, x8
    isb

    /* This code is identity-mapped, so it keeps running; the stack is higher up. */
    msr sctlr_el1, x5
    isb

    mov sp, x6
    br x7

.section .text.boot, "ax"
.global dynamix_replace_ttbr1
dynamix_replace_ttbr1:
    msr ttbr1_el1, x1
    isb
    tlbi vmalle1
    dsb nsh
    isb
    msr ttbr1_el1, x0
    isb
    ret

.section .text.boot, "ax"
_leave_el2:
    mrs x9, CurrentEL
    cmp x9, #(2 << 2)
    b.ne 2f

    mov x9, #(1 << 31)            /* HCR_EL2.RW: EL1 is AArch64, nothing traps */
    msr hcr_el2, x9

    /* Physical timer and counter, with no virtual offset. */
    mrs x9, cnthctl_el2
    orr x9, x9, #3
    msr cnthctl_el2, x9
    msr cntvoff_el2, xzr

    /* No FP/SIMD or CP15 traps. */
    mov x9, #0x33ff
    msr cptr_el2, x9
    msr hstr_el2, xzr

    /* EL1 reads these as its own ID registers. */
    mrs x9, midr_el1
    msr vpidr_el2, x9
    mrs x9, mpidr_el1
    msr vmpidr_el2, x9
    msr vttbr_el2, xzr

    /* Let EL1 use the GIC system registers, if the core has them. */
    mrs x9, id_aa64pfr0_el1
    ubfx x9, x9, #24, #4
    cbz x9, 1f
    mrs x9, S3_4_C12_C9_5         /* ICC_SRE_EL2 */
    orr x9, x9, #(1 << 0)         /* SRE */
    orr x9, x9, #(1 << 3)         /* Enable EL1 access */
    msr S3_4_C12_C9_5, x9
    isb
    msr S3_4_C12_C11_0, xzr       /* ICH_HCR_EL2 */

1:
    /* EL1 starts with its MMU and caches off (only the reserved ones are set). */
    movz x9, #0x0800
    movk x9, #0x30d0, lsl #16
    msr sctlr_el1, x9

    mov x10, #0x3c5               /* EL1h, DAIF masked */
    msr spsr_el2, x10
    msr elr_el2, x30
    eret
2:
    ret
