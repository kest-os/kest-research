#![no_std]

mod count;
mod word;

fn write(bytes: &[u8]) -> Result<(), u32> {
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

fn decimal(value: u32) -> Result<(), u32> {
    if value >= 10 {
        decimal(value / 10)?;
    }
    write(&[b'0' + (value % 10) as u8])
}

fn summary() -> Result<(), u32> {
    let mut starts = word::starts();
    let mut lines = 0;
    let words = count::bytes(|byte| {
        lines += u32::from(byte == b'\n');
        starts(byte)
    });
    if words == u32::MAX {
        return Err(words);
    }
    write(b"lines=")?;
    decimal(lines)?;
    write(b" words=")?;
    decimal(words)
}

extern "C" fn main() -> u32 {
    summary().err().unwrap_or(0)
}
