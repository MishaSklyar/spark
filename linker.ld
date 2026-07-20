ENTRY(_start)

SECTIONS
{
    /* The kernel will be loaded at 1MB physical address */
    . = 1M;

    .boot :
    {
        /* Ensure the multiboot header is at the very beginning */
        KEEP(*(.multiboot_header))
    }

    .text :
    {
        *(.text .text.*)
    }

    .rodata :
    {
        *(.rodata .rodata.*)
    }

    .data :
    {
        *(.data .data.*)
    }

    .bss :
    {
        *(.bss .bss.*)
    }
}
