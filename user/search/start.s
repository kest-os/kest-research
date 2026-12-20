# Run on a zeroed stack. Clear the work area and return addresses so
# the runner can check the whole page without knowing the C compiler.
.global _start, fetch, emit
_start:
    call search
    mov %eax, %edx
    xor %eax, %eax
    mov $0x3000, %edi
    mov $512, %ecx
    rep stosq
    mov %edx, %eax
    int $0x80

# fetch(key, destination) keeps all addresses in user mode. The request
# reads only the key. Copy data only after a successful register reply.
fetch:
    push %r12
    push %r13
    push %r14
    push %r15
    mov %rsi, %rdx
    mov %rdi, %rsi
    mov $11, %edi
    int $0x82
    cmp $64, %rax
    jne 1f
    mov %r8, 0(%rdx)
    mov %r9, 8(%rdx)
    mov %r10, 16(%rdx)
    mov %r11, 24(%rdx)
    mov %r12, 32(%rdx)
    mov %r13, 40(%rdx)
    mov %r14, 48(%rdx)
    mov %r15, 56(%rdx)
1:  pop %r15
    pop %r14
    pop %r13
    pop %r12
    ret

emit:
    mov %edi, %esi
    mov $1, %edi
    int $0x81
    test %rax, %rax
    jnz 1f
    ret
1:  ud2
