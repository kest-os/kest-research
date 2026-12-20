// The single boot CPU can have one suspended kernel call. Its stack
// pointer lives in the supervisor-only part of both address spaces.
.pushsection .bss.kest.user,"aw",@nobits
.p2align 3
.Lkernel_stack:
    .zero 8
.popsection

.pushsection .text.kest.user,"ax",@progbits
.global kest_run_program
.type kest_run_program,@function
kest_run_program:
    cmp qword ptr [rip + .Lkernel_stack], 0
    jne .Linvalid_exit

    // Keep the System V return address, preserved registers and controls
    // on the boot stack. RDI is the checked private root.
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov rax, cr0
    push rax
    mov rax, cr3
    push rax
    push rdi
    mov [rip + .Lkernel_stack], rsp

    mov eax, {user_cr0}
    mov cr0, rax
    mov cr3, rdi
    mov ax, {user_data}
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax

    // IRETQ supplies SS, RSP, flags (IF set, IOPL zero),
    // CS and RIP. No general register carries kernel state across it.
    push {user_data}
    push {stack}
    push 0x202
    push {user_code}
    push {entry}
    xor eax, eax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor esi, esi
    xor edi, edi
    xor ebp, ebp
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq
.size kest_run_program, . - kest_run_program

// Only the privileged interrupt gate enters here. Discard the interrupted
// context, even if the program has no stack. The shared path also checks
// the suspended call and the private root before restoring the kernel.
.global kest_timer
.type kest_timer,@function
kest_timer:
    cmp word ptr [rsp + 8], {user_code}
    jne .Linvalid_exit
    mov rax, {timer_return}
    jmp .Lreturn_to_kernel
.size kest_timer, . - kest_timer

.global kest_user_exit
.type kest_user_exit,@function
kest_user_exit:
    // The CPU saved RIP, CS, flags, RSP and SS on the entry stack.
    cmp word ptr [rsp + 8], {user_code}
    jne .Linvalid_exit
    // Only the kernel may set the upper bits of the result.
    mov eax, eax
.Lreturn_to_kernel:
    // Discard user flags (including DF) and consume the saved call once.
    push 2
    popfq
    xor edx, edx
    xchg [rip + .Lkernel_stack], rdx
    test rdx, rdx
    jz .Linvalid_exit
    mov rsp, rdx
    pop rcx
    mov rdx, cr3
    cmp rdx, rcx
    jne .Linvalid_exit

    // Never follow a user address. Restore the caller on the boot stack.
    pop rdx
    mov cr3, rdx
    pop rdx
    mov cr0, rdx
    mov dx, {data}
    mov ss, dx
    mov ds, dx
    mov es, dx
    mov fs, dx
    mov gs, dx
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
.Linvalid_exit:
    ud2
.size kest_user_exit, . - kest_user_exit
.popsection
