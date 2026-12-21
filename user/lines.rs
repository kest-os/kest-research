#![no_std]

mod count;

extern "C" fn main() -> u32 {
    count::bytes(|byte| byte == b'\n')
}
