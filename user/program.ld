/* Memory layout of every user program.

   Code and constants are read-only. Data starts at a fixed address so that
   the kernel can start the first program without a loader. The values match
   `bundle` in kest-abi. */

OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

PHDRS
{
    code PT_LOAD FLAGS(5); /* R X */
    data PT_LOAD FLAGS(6); /* RW  */
}

SECTIONS
{
    . = 0x400000;
    .text : {
        KEEP(*(.text.start))
        *(.text .text.*)
    } :code
    .rodata : { *(.rodata .rodata.*) } :code
    .eh_frame_hdr : { *(.eh_frame_hdr) } :code
    .eh_frame : { *(.eh_frame .eh_frame.*) } :code
    ASSERT(. <= 0x800000, "code and constants exceed 4 MiB")

    . = 0x800000;
    .data : { *(.data .data.*) *(.got .got.*) } :data
    .bss (NOLOAD) : { *(.bss .bss.*) *(COMMON) } :data

    ASSERT(_start == 0x400000, "entry must start the code")
    /DISCARD/ : { *(.comment .note .note.*) }
}
