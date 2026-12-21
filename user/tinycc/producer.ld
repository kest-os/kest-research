/* Only file bytes are packed. Each segment begins on a new user page. */
ENTRY(_start)
SECTIONS {
    .header 0 : {
        BYTE(0x4b) BYTE(0x45) BYTE(0x58) BYTE(0x32)
        LONG(SIZEOF(.text))
        LONG(SIZEOF(.rodata))
        LONG(SIZEOF(.data))
        LONG(ADDR(.bss) + SIZEOF(.bss) - ADDR(.data))
        LONG(8)
    }
    .text 0x1000 : AT(24) {
        *(.text.entry)
        /* Keep the entry and all gate continuations in the traced page. */
        . = ALIGN(4096);
        *(.text .text.*)
    }
    .rodata ALIGN(4096) : AT(LOADADDR(.text) + SIZEOF(.text)) {
        *(.rodata .rodata.*)
    }
    .data ALIGN(4096) : AT(LOADADDR(.rodata) + SIZEOF(.rodata)) {
        *(.data .data.*)
    }
    .bss (NOLOAD) : { *(.bss .bss.* COMMON) }
    /DISCARD/ : { *(.note*) *(.comment) }
}
