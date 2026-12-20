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
    push rsi                         // exclusive Context pointer
    push rdi
    mov [rip + .Lkernel_stack], rsp

    mov eax, {user_cr0}
    mov cr0, rax
    mov cr3, rdi
    // Copy to the boot stack so RSP stays on a kernel stack until
    // IRETQ. Fresh and interrupted programs use exactly the same path.
    sub rsp, {context_words} * 8
    mov rdi, rsp
    mov ecx, {context_words}
    rep movsq
    mov ds, word ptr [rsp]
    mov es, word ptr [rsp + 2]
    mov fs, word ptr [rsp + 4]
    mov gs, word ptr [rsp + 6]
    add rsp, 8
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
    iretq
.size kest_run_program, . - kest_run_program

// These gates can resume at the CPU's saved RIP. Save the user's RAX
// before selecting the return tag so no register can supply it.
.global kest_session
.type kest_session,@function
kest_session:
    push rax
    mov rax, {session_return}
    jmp .Lsave_context
.size kest_session, . - kest_session

.global kest_append
.type kest_append,@function
kest_append:
    push rax
    mov rax, {append_return}
    jmp .Lsave_context
.size kest_append, . - kest_append

.global kest_timer
.type kest_timer,@function
kest_timer:
    push rax
    mov rax, {timer_return}
.Lsave_context:
    cmp word ptr [rsp + 16], {user_code}
    jne .Linvalid_exit
    cmp word ptr [rsp + 40], {user_data}
    jne .Linvalid_exit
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
    sub rsp, 8
    mov word ptr [rsp], ds
    mov word ptr [rsp + 2], es
    mov word ptr [rsp + 4], fs
    mov word ptr [rsp + 6], gs

    // Only the suspended kernel call supplies the destination. Clear
    // the user's direction flag before copying the entire Context.
    cld
    mov rdx, [rip + .Lkernel_stack]
    test rdx, rdx
    jz .Linvalid_exit
    mov rdi, [rdx + 8]
    mov rsi, rsp
    mov ecx, {context_words}
    rep movsq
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
    add rsp, 8                       // discard the Context pointer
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
