// Exit with the unsigned result in EAX. No runtime or imports.
.intel_syntax noprefix
.text
.global _start
_start:
    mov eax, 42
    int 0x80
