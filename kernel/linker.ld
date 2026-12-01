/* Links the kernel to run in the top 2 GiB of the address space. Code,
   read-only data and writable data each start on a new page, so each can
   get its own page permissions. */

ENTRY(_start)

SECTIONS
{
    . = 0xFFFFFFFF80000000;

    .text : { *(.text .text.*) }

    . = ALIGN(4K);
    .rodata : { *(.rodata .rodata.*) }
    .dynsym : { *(.dynsym) }
    .gnu.hash : { *(.gnu.hash) }
    .hash : { *(.hash) }
    .dynstr : { *(.dynstr) }
    .rela.dyn : { *(.rela.dyn) }
    .eh_frame_hdr : { *(.eh_frame_hdr) }
    .eh_frame : { *(.eh_frame) }

    . = ALIGN(4K);
    .data : { *(.data .data.*) }
    .dynamic : { *(.dynamic) }
    .got : { *(.got .got.*) }
    .bss : { *(.bss .bss.*) *(COMMON) }
}
