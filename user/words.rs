#![no_std]

mod count;

extern "C" fn main() -> u32 {
    let mut in_word = false;
    count::bytes(|byte| {
        // The C locale includes vertical tab among its six separators.
        let word = !matches!(byte, b' ' | b'\t'..=b'\r');
        let start = word && !in_word;
        in_word = word;
        start
    })
}
