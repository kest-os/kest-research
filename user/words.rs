#![no_std]

mod count;
mod word;

extern "C" fn main() -> u32 {
    count::bytes(word::starts())
}
