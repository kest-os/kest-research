/* KEX1 and the little-endian byte count precede the code. */
SECTIONS {
    .header : {
        BYTE(0x4b) BYTE(0x45) BYTE(0x58) BYTE(0x31)
        LONG(SIZEOF(.text))
    }
    .text : { *(.text) }
    ASSERT(_start == 8, "entry must follow the KEX1 header")
    ASSERT(SIZEOF(.text) > 0 && . <= 4096, "program must fit in one page")
    /DISCARD/ : { *(.note*) *(.comment) }
}
