#![no_std]

mod count;

extern "C" fn main() -> u32 {
    let mut in_word = false;
    count::bytes(|byte| {
        // Match the six C separators and GNU wc’s no-break space byte.
        let word = !matches!(byte, b' ' | b'\t'..=b'\r' | 0xa0);
        let start = word && !in_word;
        in_word = word;
        start
    })
}
