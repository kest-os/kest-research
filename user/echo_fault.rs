#![no_std]

mod input;
mod output;

extern "C" fn main() -> u32 {
    let (count, words) = input::read(0);
    if count != 1 || output::write(&[words[0] as u8]).is_err() {
        return 1;
    }
    // SAFETY: UD2 has no operands. Kest ends this user command on
    // vector 6, so execution cannot return past the instruction.
    unsafe { core::arch::asm!("ud2", options(noreturn)) }
}
