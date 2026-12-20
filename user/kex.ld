/* KEX1 and the little-endian byte count precede the code. */
SECTIONS {
    .header : {
        BYTE(0x4b) BYTE(0x45) BYTE(0x58) BYTE(0x31)
        LONG(SIZEOF(.text))
    }
    /* Only the code is mapped. Include Rust's per-function sections in its length. */
    .text 0x1000 : AT(SIZEOF(.header)) {
        *(.text .text.*)
        *(.rodata .rodata.*)
        arguments = .;
    }
    ASSERT(_start == ADDR(.text), "entry must follow the KEX1 header")
    ASSERT(SIZEOF(.text) > 0 && SIZEOF(.header) + SIZEOF(.text) <= 4096,
           "program must fit in one page")
    /* The assembler emits these sections even when they are empty. */
    .data : { *(.data .bss) }
    ASSERT(SIZEOF(.data) == 0, "program cannot have writable data")
    /DISCARD/ : { *(.note*) *(.comment) }
}
