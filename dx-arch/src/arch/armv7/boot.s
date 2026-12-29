.section .text.boot, "ax"
.global _start

_start:
    /* ARM32 zImage boot header. */
    b _execution_entry   /* 0x00: branch over header */
    .word 0x016f2818     /* 0x04: magic */
    .word _start         /* 0x08: start address */
    .word _image_size    /* image size */

_execution_entry:
    /* Preserve the DTB pointer. */
    mov r9, r2

    bl _leave_hyp

    /* Enter supervisor mode with IRQ/FIQ masked. */
    cpsid if, #0x13

    /* Get the physical load address and linked VMA. */
    adr r10, _start
    ldr r11, =_kernel_vma_start

    /* Get the physical address of .boottables. */
    ldr r12, =_boottables_start
    sub r12, r12, r11
    add r12, r12, r10

    /* Clear the .boottables region. */
    mov r0, r12
    mov r1, #(4 * 16 * 1024)
    add r1, r0, r1                 /* end address */
    mov r2, #0
    mov r3, #0
    mov r4, #0
    mov r5, #0

_zero_boottables:
    cmp r0, r1
    bhs _zero_boottables_done
    stmia r0!, {{r2, r3, r4, r5}}
    b _zero_boottables

_zero_boottables_done:

    /* .boottables: TTBR0 L1, TTBR1 L1, then TTBR1 L2 tables. */
    mov r4, r12                    /* r4 = TTBR0 L1 base (physical) */
    add r5, r12, #0x4000           /* r5 = TTBR1 L1 base (physical) */

    /* Normal, write-back, shareable section attributes, kernel RW. */
    ldr r0, =0x0001140e

    /* Align the physical load address to a section. */
    lsr r7, r10, #20
    lsl r7, r7, #20

    /* Identity-map 32 sections from the physical load address. */
    lsr r1, r7, #20               /* r1 = starting L1 section index */
    mov r2, #32                    /* r2 = remaining sections to write */
    mov r3, r7                    /* r3 = running physical address */

_ttbr0_section_loop:
    orr r6, r3, r0                  /* r6 = section descriptor for this 1MB */
    str r6, [r4, r1, lsl #2]
    add r1, r1, #1
    add r3, r3, #0x00100000         /* += 1MB */
    subs r2, r2, #1
    bne _ttbr0_section_loop

    /* Map the DTB when it is in TTBR0's range. */
    cmp r9, #0
    beq _skip_dtb_map
    lsr r1, r9, #20               /* r1 = DTB section index */
    cmp r1, #0x800
    bhs _skip_dtb_map             /* outside TTBR0's range */
    lsl r3, r1, #20               /* r3 = section's physical address */
    orr r6, r3, r0
    str r6, [r4, r1, lsl #2]
    add r1, r1, #1
    cmp r1, #0x800
    bhs _skip_dtb_map             /* next section would leave TTBR0's range */
    add r3, r3, #0x00100000
    orr r6, r3, r0
    str r6, [r4, r1, lsl #2]
_skip_dtb_map:

    /* Use small pages for the higher-half map to preserve the load offset. */
    lsr r1, r11, #20
    mov r2, #32
    mov r3, r10                    /* Actual physical address of _start. */
    add r8, r5, #0x4000            /* First 1 KiB TTBR1 L2 table. */
    ldr r0, =0x0000045e            /* Normal WB/WA, shareable, kernel RW. */

_ttbr1_l1_loop:
    /* L1 coarse-table descriptor, domain 0. */
    orr r6, r8, #0x01
    str r6, [r5, r1, lsl #2]

    mov r6, #256
_ttbr1_l2_loop:
    /* VA = _kernel_vma_start + offset, PA = runtime physical base + offset. */
    orr r12, r3, r0
    str r12, [r8], #4
    add r3, r3, #0x1000
    subs r6, r6, #1
    bne _ttbr1_l2_loop

    add r1, r1, #1
    subs r2, r2, #1
    bne _ttbr1_l1_loop

    /* Configure domain 0 as client. */
    ldr r0, =0x00000001
    mcr p15, 0, r0, c3, c0, 0      /* DACR */

    /* TTBR0 covers the lower 2 GiB, TTBR1 covers the upper range. */
    mov r0, #1
    mcr p15, 0, r0, c2, c0, 2      /* TTBCR */

    /* Install the L1 roots with walk attributes. */
    orr r1, r4, #0x0B
    mcr p15, 0, r1, c2, c0, 0      /* TTBR0 */
    orr r1, r5, #0x0B
    mcr p15, 0, r1, c2, c0, 1      /* TTBR1 */

    /* Invalidate the TLB and instruction cache. */
    mov r0, #0
    mcr p15, 0, r0, c8, c7, 0      /* TLBIALL */
    mcr p15, 0, r0, c7, c5, 0      /* ICIALLU (invalidate icache) */
    dsb
    isb

    // Join the coherency domain
    mrc p15, 0, r0, c1, c0, 1      // ACTLR
    orr r0, r0, #(1 << 6)          // SMP
    mcr p15, 0, r0, c1, c0, 1

    /* Enable the MMU and instruction/data caches. */
    mrc p15, 0, r0, c1, c0, 0      /* SCTLR */
    orr r0, r0, #(1 << 0)          /* M: MMU enable */
    orr r0, r0, #(1 << 2)          /* C: data cache enable */
    orr r0, r0, #(1 << 12)         /* I: instruction cache enable */
    mcr p15, 0, r0, c1, c0, 0
    isb

    /* Continue at the higher-half entry. */
    ldr r0, =_hh_entry
    bx r0

_hang_boot:
    wfe
    b _hang_boot

.section .text._hh_entry, "ax"
.global _hh_entry
.arm

_hh_entry:
    /* Initialize the aligned stack pointer. */
    ldr r0, =_stack_top
    bic r0, r0, #7
    mov sp, r0

    /* Enable SIMD and FP access. */
    mrc p15, 0, r0, c1, c0, 2
    orr r0, r0, #(0xF << 20)
    mcr p15, 0, r0, c1, c0, 2
    isb

    /* Enable VFP/NEON. */
    mov r0, #(1 << 30)
    vmsr fpexc, r0

    /* Clear .bss. */
    ldr r0, =_bss_start
    ldr r1, =_bss_end
    mov r2, #0

bss_loop:
    cmp r0, r1
    bhs bss_done
    str r2, [r0], #4
    b bss_loop

bss_done:
    /* Restore the DTB argument. */
    mov r0, r9
    bl fdt_entry

hang:
    wfe
    b hang


.section .text.boot, "ax"
.arm
.global _secondary_entry

// Entry for CPU's started by firmware
_secondary_entry:
    bl _leave_hyp

    // Supervisor mode with IRQ/FIQ masked.
    cpsid if, #0x13

    // No per-CPU header yet, the register is undefined out of reset.
    mov r4, r0
    mov r0, #0
    mcr p15, 0, r0, c13, c0, 4     // TPIDRPRW

    // Join the coherency domain
    mrc p15, 0, r0, c1, c0, 1      // ACTLR
    orr r0, r0, #(1 << 6)          // SMP
    mcr p15, 0, r0, c1, c0, 1

    ldmia r4, {{r5-r12}}           // ttbr0, ttbr1, ttbcr, dacr, sctlr, stack_top, entry, cpu_index

    mcr p15, 0, r7, c2, c0, 2      // TTBCR
    mcr p15, 0, r8, c3, c0, 0      // DACR
    mcr p15, 0, r5, c2, c0, 0      // TTBR0
    mcr p15, 0, r6, c2, c0, 1      // TTBR1

    mov r0, #0
    mcr p15, 0, r0, c8, c7, 0      // TLBIALL
    mcr p15, 0, r0, c7, c5, 0      // ICIALLU
    mcr p15, 0, r0, c7, c5, 6      // BPIALL
    dsb
    isb

    // Turn the MMU and caches on
    mcr p15, 0, r9, c1, c0, 0      // SCTLR
    isb

    mov r0, r10
    bic r0, r0, #7
    mov sp, r0

    // Enable SIMD and FP
    mrc p15, 0, r0, c1, c0, 2
    orr r0, r0, #(0xF << 20)
    mcr p15, 0, r0, c1, c0, 2
    isb
    mov r0, #(1 << 30)
    vmsr fpexc, r0

    mov r0, r12                    // cpu_index
    bx r11
.ltorg

.section .text.boot, "ax"
.arm
.global dynamix_replace_ttbr1
dynamix_replace_ttbr1:
    mcr p15, 0, r1, c2, c0, 1       /* TTBR1 = empty */
    isb
    mov r2, #0
    mcr p15, 0, r2, c8, c7, 0       /* TLBIALL */
    dsb
    isb
    mcr p15, 0, r0, c2, c0, 1       /* TTBR1 = new */
    isb
    bx lr

/*
 * Firmware may start a core in HYP mode. The kernel runs in supervisor mode and
 * keeps nothing in HYP, so give supervisor mode what it uses and drop down.
 * Returns to the caller, in supervisor mode. Uses r1 only, and no stack.
 */
.section .text.boot, "ax"
.arm
.arch_extension virt
_leave_hyp:
    mrs r1, cpsr
    and r1, r1, #0x1f
    cmp r1, #0x1a                  // HYP
    bxne lr

    // Physical timer and counter, with no virtual offset.
    mrc p15, 4, r1, c14, c1, 0     // CNTHCTL
    orr r1, r1, #3
    mcr p15, 4, r1, c14, c1, 0
    mov r1, #0
    mcrr p15, 4, r1, r1, c14       // CNTVOFF

    // Nothing traps.
    mcr p15, 4, r1, c1, c1, 0      // HCR
    mcr p15, 4, r1, c1, c1, 3      // HSTR
    ldr r1, =0x33ff
    mcr p15, 4, r1, c1, c1, 2      // HCPTR

    // Supervisor mode reads these as its own ID registers.
    mrc p15, 0, r1, c0, c0, 0
    mcr p15, 4, r1, c0, c0, 0      // VPIDR
    mrc p15, 0, r1, c0, c0, 5
    mcr p15, 4, r1, c0, c0, 5      // VMPIDR

    // Let supervisor mode use the GIC system registers, if the core has them.
    mrc p15, 0, r1, c0, c1, 1      // ID_PFR1
    tst r1, #0xf0000000
    beq 1f
    mrc p15, 4, r1, c12, c9, 5     // ICC_HSRE
    orr r1, r1, #(1 << 0)          // SRE
    orr r1, r1, #(1 << 3)          // Enable EL1 access
    mcr p15, 4, r1, c12, c9, 5
    isb

1:
    // Supervisor mode starts with its MMU and caches off.
    ldr r1, =0x00c50078
    mcr p15, 0, r1, c1, c0, 0      // SCTLR

    mov r1, #0x1d3                 // Supervisor, A/I/F masked
    msr spsr_cxsf, r1
    msr elr_hyp, lr
    eret
.ltorg
