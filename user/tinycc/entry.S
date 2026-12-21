// The initial RDI carries the producer tag. KEX1 starts with no grants
// in registers. Both stacks start aligned to 16 bytes.
.section .text.entry,"ax"
.global _start
_start:
#ifdef INSPECT
    call inspect
    mov %eax, %edx
    // Drop the inspector's copy before returning to the kernel.
    xor %eax, %eax
    mov $0x3000, %edi
    mov $512, %ecx
    rep stosq
    mov %edx, %eax
#elif defined(STALL_FIRST)
    // Preserve the tag across the C call. Only attempt one with a
    // successful finish must wait for the timer instead of exiting.
    mov %rdi, %rbx
    call compile
    test %eax, %eax
    jne .Lexit
    shr $32, %rbx
    cmp $1, %ebx
    je .Lstall
.Lexit:
#else
    call compile
#endif
    int $0x80

// long snapshot(void *dest, unsigned long offset)
.global snapshot
snapshot:
    push %r12
    push %r13
    push %r14
    push %r15
    mov %rdi, %rdx
    mov $11, %edi
    int $0x82
    mov %r8, 0(%rdx)
    mov %r9, 8(%rdx)
    mov %r10, 16(%rdx)
    mov %r11, 24(%rdx)
    mov %r12, 32(%rdx)
    mov %r13, 40(%rdx)
    mov %r14, 48(%rdx)
    mov %r15, 56(%rdx)
    pop %r15
    pop %r14
    pop %r13
    pop %r12
    ret

#ifndef INSPECT
// long send(unsigned long handle, unsigned long argument, const void *chunk)
.global send
send:
    push %r12
    push %r13
    push %r14
    push %r15
    mov 0(%rdx), %r8
    mov 8(%rdx), %r9
    mov 16(%rdx), %r10
    mov 24(%rdx), %r11
    mov 32(%rdx), %r12
    mov 40(%rdx), %r13
    mov 48(%rdx), %r14
    mov 56(%rdx), %r15
    int $0x82
    pop %r15
    pop %r14
    pop %r13
    pop %r12
    ret

.global append
append:
    int $0x81
    ret
#endif

#ifdef STALL_FIRST
// Give the observer a fixed instruction to check on every timed turn.
.org 0x100
.Lstall:
    jmp .Lstall
#endif
.section .note.GNU-stack,"",@progbits
