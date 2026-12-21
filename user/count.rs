#[path = "input.rs"]
mod input;

pub fn bytes(mut matches: impl FnMut(u8) -> bool) -> u32 {
    let mut total = 0;
    let mut offset = 0;
    loop {
        let (count, words) = input::read(offset);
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
