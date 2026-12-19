// Exception entry. Hardware arrives with IF (interrupt flag) clear, and the
// interrupted context is abandoned. The error-code flags below match the CPU
// model of the reference machine. Never issue software INT n to a vector that
// expects a hardware error code.

.pushsection .rodata.kest.vectors,"a",@progbits
.p2align 3
.global KEST_VECTORS
.type KEST_VECTORS,@object
KEST_VECTORS:
.popsection

.pushsection .text.kest.exceptions,"ax",@progbits

// RDI and RSI point to packed 10-byte table pointers (limit + base). Pushing
// CS and a return address then running RETFQ reloads CS and restores RSP.
// Only caller-saved RAX is clobbered. LIDT runs last, once every segment
// selector and both interrupt stacks are live.
.global kest_load_tables
.type kest_load_tables,@function
kest_load_tables:
    lgdt [rdi]
    push {code}
    lea rax, [rip + .Lsegments]
    push rax
    retfq
.Lsegments:
    mov ax, {data}
    mov ss, ax
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ax, {task}
    ltr ax
    lidt [rsi]
    ret
.size kest_load_tables, . - kest_load_tables

.macro kest_vector number, error=0
    .pushsection .rodata.kest.vectors,"a",@progbits
    .quad kest_vector_\number
    .popsection
    .global kest_vector_\number
    .type kest_vector_\number,@function
kest_vector_\number:
    mov edi, \number
    mov esi, \error
    jmp kest_exception_entry
    .size kest_vector_\number, . - kest_vector_\number
.endm

kest_vector 0
kest_vector 1
kest_vector 2
kest_vector 3
kest_vector 4
kest_vector 5
kest_vector 6
kest_vector 7
kest_vector 8, 1
kest_vector 9
kest_vector 10, 1
kest_vector 11, 1
kest_vector 12, 1
kest_vector 13, 1
kest_vector 14, 1
kest_vector 15
kest_vector 16
kest_vector 17, 1
kest_vector 18
kest_vector 19
kest_vector 20
kest_vector 21
kest_vector 22
kest_vector 23
kest_vector 24
kest_vector 25
kest_vector 26
kest_vector 27
kest_vector 28
kest_vector 29
kest_vector 30
kest_vector 31
.purgem kest_vector

.pushsection .rodata.kest.vectors,"a",@progbits
.size KEST_VECTORS, . - KEST_VECTORS
.popsection

.global kest_exception_entry
.type kest_exception_entry,@function
kest_exception_entry:
    cld
    mov r8, cr2
    // A suspended launch alone cannot identify the failing code. The CPU
    // saved CS just above RIP, past the optional hardware error code.
    cmp qword ptr [rip + .Lkernel_stack], 0
    je .Lfatal
    cmp byte ptr [rip + {phase}], {reporting}
    jae .Lreentered
    mov eax, {program_faults}
    bt eax, edi
    jnc .Lfatal
    cmp word ptr [rsp + rsi * 8 + 8], {user_code}
    jne .Lfatal
    mov eax, edi
    bts rax, 32
    jmp .Lreturn_to_kernel

.Lfatal:
    // Atomically claim the reporter unless a panic or exception owns it.
    mov eax, {reporting}
    xchg byte ptr [rip + {phase}], al
    cmp al, {reporting}
    jae .Lreentered
    mov r9d, eax

    // On entry, RSP points to [error code], RIP, CS, RFLAGS, old RSP, SS (each
    // 8 bytes). Double fault and machine check save no valid RIP, so skip it.
    xor edx, edx
    test esi, esi
    jz .Lsaved_ip
    mov edx, dword ptr [rsp]
.Lsaved_ip:
    xor ecx, ecx
    cmp edi, {double_fault}
    je .Lreport
    cmp edi, {machine_check}
    je .Lreport
    mov rcx, qword ptr [rsp + rsi * 8]
.Lreport:
    and rsp, -16
    call {report}
    ud2

.Lreentered:
    // A fatal report is already in progress. Halt without touching any
    // stack and without writing a second report.
    jmp {halt}
.size kest_exception_entry, . - kest_exception_entry
.popsection
