INCLUDE user/kex.ld

/* Keep static zeroes at the bottom of the one zeroed user stack.
 * At least three quarters of the page remain for calls. */
SECTIONS {
    .workspace 0x3000 (NOLOAD) : { *(.bss.*) }
    ASSERT(SIZEOF(.workspace) <= 1024, "search workspace too large")
}

/* Trap calls outside the selected modes. wc supplies its own printf. */
abort = unsupported;
enprintf = unsupported;
enregcomp = unsupported;
eprintf = unsupported;
exit = unsupported;
PROVIDE(printf = unsupported);
regexec = unsupported;
snprintf = unsupported;
sprintf = unsupported;
strcasecmp = unsupported;
xstrcasestr = unsupported;
__printf_chk = unsupported;
__snprintf_chk = unsupported;
__sprintf_chk = unsupported;
