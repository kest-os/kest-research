pub fn write(bytes: &[u8]) -> Result<(), u32> {
    for &byte in bytes {
        let status: u32;
        // SAFETY: The append gate takes a handle and a byte by value.
        // It preserves the user stack and all registers except RAX.
        unsafe {
            core::arch::asm!(
                "int 0x81",
                in("rdi") 1usize,
                in("rsi") usize::from(byte),
                lateout("eax") status,
                options(nostack),
            );
        }
        if status != 0 {
            return Err(status);
        }
    }
    Ok(())
}
