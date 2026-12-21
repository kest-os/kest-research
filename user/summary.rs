#![no_std]

mod count;
mod output;
mod word;

use output::write;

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
