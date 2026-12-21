//! KEX1 entry and read gate for commands with an input snapshot.

pub fn read(offset: usize) -> (usize, [u64; 8]) {
    let count;
    let mut words = [0; 8];
    // SAFETY: The command input gate takes only a handle and byte offset.
    // It preserves the user stack and all registers except the outputs.
    unsafe {
        core::arch::asm!(
            "int 0x82",
            in("rdi") 11usize,
            in("rsi") offset,
            lateout("rax") count,
            lateout("r8") words[0],
            lateout("r9") words[1],
            lateout("r10") words[2],
            lateout("r11") words[3],
            lateout("r12") words[4],
            lateout("r13") words[5],
            lateout("r14") words[6],
            lateout("r15") words[7],
            options(nostack),
        );
    }
    (count, words)
}

core::arch::global_asm!(
    ".global _start",
    "_start:",
    "call {main}",
    "int 0x80",
    main = sym crate::main,
);
