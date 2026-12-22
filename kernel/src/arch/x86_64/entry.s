// The only ways into and out of the kernel.
//
// While a program runs, RSP0 and GS:[{context_top}] point just past the
// saved registers in the thread's context frame. The CPU and the pushes
// below therefore write straight into that frame. The kernel then continues
// on its own stack, as if `kest_enter` had returned.
//
// The kernel runs with interrupts masked. Only `kest_idle` enables them.

.macro save_registers
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
.endm

.macro push_preserved
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov gs:[{kernel_stack}], rsp
.endm

.pushsection .text.kest.entry,"ax",@progbits

// RDI holds the address of a context. Every register comes from it.
.global kest_enter
.type kest_enter,@function
kest_enter:
    push_preserved
    lea rax, [rdi + {saved_bytes}]
    mov gs:[{context_top}], rax
    mov rsp, rdi
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 16             // vector and error code
    swapgs
    iretq
.size kest_enter, . - kest_enter

// Wait for one interrupt and return its vector.
.global kest_idle
.type kest_idle,@function
kest_idle:
    push_preserved
    sti                     // takes effect after the next instruction
2:  hlt
    jmp 2b
.size kest_idle, . - kest_idle

// SYSCALL keeps the program's stack pointer, masks interrupts and leaves
// the return address in RCX and the flags in R11. Build the same frame that
// an interrupt would.
.global kest_call
.type kest_call,@function
kest_call:
    swapgs
    mov gs:[{scratch}], rsp
    mov rsp, gs:[{context_top}]
    push {user_data}
    push gs:[{scratch}]
    push r11
    push {user_code}
    push rcx
    push 0
    push {call_vector}
    save_registers
.Lleave_program:
    xor eax, eax
.Lreturn_to_kernel:
    mov rsp, gs:[{kernel_stack}]
    push 2                  // no flag of the program survives
    popfq
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
.size kest_call, . - kest_call

// Each stub has pushed an error code and its vector.
.type kest_interrupt,@function
kest_interrupt:
    cmp qword ptr [rsp], {nmi}
    je .Lfatal
    cmp qword ptr [rsp], {double_fault}
    je .Lfatal
    cmp qword ptr [rsp], {machine_check}
    je .Lfatal
    test byte ptr [rsp + 24], 3     // the privilege in the saved CS
    jz .Lfrom_kernel
    save_registers
    swapgs
    jmp .Lleave_program

.Lfrom_kernel:
    cmp qword ptr [rsp], {vectors}
    jb .Lfatal
    pop rax                 // an interrupt ended the wait in kest_idle
    jmp .Lreturn_to_kernel

.Lfatal:
    cld
    // Claim the report unless a panic or another exception owns it.
    mov eax, {reporting}
    xchg byte ptr [rip + {phase}], al
    cmp al, {reporting}
    jae 3f
    movzx r8d, al
    mov rcx, cr2
    mov rdi, [rsp]
    mov rsi, [rsp + 8]
    mov rdx, [rsp + 16]
    and rsp, -16
    call {report}
    ud2
3:  jmp {halt}
.size kest_interrupt, . - kest_interrupt
.popsection

// One stub and one table entry per vector.
.pushsection .rodata.kest.vectors,"a",@progbits
.p2align 3
.global KEST_VECTORS
KEST_VECTORS:
.popsection

.macro vector_stub number
    .pushsection .text.kest.entry,"ax",@progbits
    .p2align 3
4:
    .if (\number == 8) || ((\number >= 10) && (\number <= 14)) || (\number == 17)
    .else
    push 0                  // the CPU pushed no error code
    .endif
    push \number
    jmp kest_interrupt
    .popsection
    .pushsection .rodata.kest.vectors,"a",@progbits
    .quad 4b
    .popsection
.endm

.irp number, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140, 141, 142, 143
vector_stub \number
.endr
