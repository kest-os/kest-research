/* Memory layout of the kernel image.

   Three load segments separate code, constants and writable data at page
   boundaries, so no page is ever both writable and executable.

   The KEST_* symbols defined here mark addresses. Rust declares them in
   arch/x86_64/image.rs. */

OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

PHDRS
{
    text   PT_LOAD FLAGS(5); /* R X */
    rodata PT_LOAD FLAGS(4); /* R   */
    data   PT_LOAD FLAGS(6); /* RW  */
}

SECTIONS
{
    . = 0xffffffff80000000;
    KEST_IMAGE_START = .;
    .text : {
        KEEP(*(.text.entry))
        *(.text .text.*)
    } :text

    . = ALIGN(4096);
    KEST_RODATA_START = .;
    .note.gnu.build-id : {
        /* The 8-byte build ID follows three 4-byte note words and "GNU\0". */
        KEST_BUILD_ID = . + 16;
        *(.note.gnu.build-id)
    } :rodata
    ASSERT(SIZEOF(.note.gnu.build-id) == 24, "expected eight build ID bytes")
    .rodata : {
        KEEP(*(.rodata.kest.vectors))
        ASSERT(. - KEST_VECTORS == 32 * 8, "expected 32 exception vectors")
        *(.rodata .rodata.*)
    } :rodata
    .got : { *(.got .got.*) } :rodata
    .eh_frame_hdr : { *(.eh_frame_hdr) } :rodata
    .eh_frame : { *(.eh_frame .eh_frame.*) } :rodata

    /* The loader writes its responses here before entering the kernel. */
    . = ALIGN(4096);
    KEST_DATA_START = .;
    .limine_requests : { KEEP(*(.limine_requests)) } :data
    .data : { *(.data .data.*) } :data
    .bss (NOLOAD) : {
        *(.bss .bss.*) *(COMMON)

        /* The tail has a fixed order. `paging::tail` in
           kest-kernel-core describes the same layout, and the kernel checks
           at boot that the two agree. The loader maps every page. The
           kernel's own page tables leave the guards unmapped. */
        . = ALIGN(4096);
        KEST_STATE = .;
        KEEP(*(.kest.state))
        ASSERT(. == KEST_STATE + 4096, "kernel memory state must fill one page")
        KEST_WINDOW_TABLE = .;        . += 4096;
                                      . += 4096;        /* guard */
        KEST_BOOT_STACK = .;          . += 16 * 4096;
                                      . += 2 * 4096;    /* guards */
        KEST_DOUBLE_FAULT_STACK = .;  . += 4 * 4096;
                                      . += 2 * 4096;    /* guards */
        KEST_NMI_STACK = .;           . += 4 * 4096;
                                      . += 2 * 4096;    /* guards */
        KEST_ENTRY_STACK = .;         . += 4 * 4096;
                                      . += 4096;        /* guard */
    } :data

    KEST_IMAGE_END = .;

    ASSERT(_start == ADDR(.text), "entry must start the text segment")
    ASSERT(SIZEOF(.limine_requests) > 0, "missing Limine requests")
    ASSERT(KEST_IMAGE_END == KEST_STATE + 38 * 4096, "the tail must be 38 pages")
    ASSERT(KEST_IMAGE_END - KEST_IMAGE_START <= 0x200000, "kernel exceeds one page table")
    /DISCARD/ : { *(.comment .note.GNU-stack) }
}
