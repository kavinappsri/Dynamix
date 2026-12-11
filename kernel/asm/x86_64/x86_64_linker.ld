ENTRY(_start)

KERNEL_VMA = 0xFFFFFFFF80000000;

PHDRS
{
    image PT_LOAD FLAGS(7);
}

SECTIONS
{
    . = KERNEL_VMA;
    __kernel_start = .;

    .text : ALIGN(4096)
    {
        KEEP(*(.text.boot))
        *(.text .text.*)
    } :image

    .rodata : ALIGN(4096)
    {
        *(.rodata .rodata.*)
    } :image

    .drivers : ALIGN(16)
    {
        __start_drivers = .;
        KEEP(*(.drivers))
        __stop_drivers = .;
    } :image

    .data : ALIGN(4096)
    {
        *(.data .data.*)
        *(.got .got.*)
    } :image

    .bss : ALIGN(4096)
    {
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(4096);
    } :image

    __kernel_end = .;

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
        *(.note .note.*)
    }
}
