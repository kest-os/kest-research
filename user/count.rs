//! Shared KEX1 entry and input loop for the two counters.

fn read(offset: usize) -> (usize, [u64; 8]) {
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

pub fn bytes(mut matches: impl FnMut(u8) -> bool) -> u32 {
    let mut total = 0;
    let mut offset = 0;
    loop {
        let (count, words) = read(offset);
        let data = words.map(u64::to_le_bytes);
        let Some(bytes) = data.as_flattened().get(..count) else {
            return u32::MAX;
        };
        for &byte in bytes {
            total += u32::from(matches(byte));
        }
        if count < size_of_val(&data) {
            return total;
        }
        offset += count;
    }
}

core::arch::global_asm!(
    ".global _start",
    "_start:",
    "call {main}",
    "int 0x80",
    main = sym crate::main,
);
