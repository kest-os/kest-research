//! What a program finds on its stack when it starts: its arguments, its
//! environment and facts about the system.

/// Tags of the facts.
pub mod fact {
    pub const TABLE: u64 = 3;
    pub const TABLE_ENTRY: u64 = 4;
    pub const TABLE_COUNT: u64 = 5;
    pub const PAGE_BYTES: u64 = 6;
    pub const ENTRY: u64 = 9;
    pub const USER: u64 = 11;
    pub const EFFECTIVE_USER: u64 = 12;
    pub const GROUP: u64 = 13;
    pub const EFFECTIVE_GROUP: u64 = 14;
    pub const TICKS: u64 = 17;
    pub const SECURE: u64 = 23;
    /// The address of 16 random bytes.
    pub const RANDOM: u64 = 25;
    /// The address of the program's name.
    pub const NAME: u64 = 31;
}

/// Fills a buffer from its end, which will lie at the address `top`.
struct Filler<'a> {
    buffer: &'a mut [u8],
    free: usize,
    top: u64,
}

impl Filler<'_> {
    fn address(&self) -> u64 {
        self.top - (self.buffer.len() - self.free) as u64
    }

    fn push(&mut self, bytes: &[u8]) -> Option<u64> {
        let end = self.free;
        self.free = end.checked_sub(bytes.len())?;
        self.buffer[self.free..end].copy_from_slice(bytes);
        Some(self.address())
    }

    fn text(&mut self, text: &[u8]) -> Option<u64> {
        self.push(&[0])?;
        self.push(text)
    }
}

/// Lay out the stack in `buffer`, whose end is at `top`. Returns how many
/// bytes were used. The stack pointer belongs at the first of them.
pub fn build<'a>(
    buffer: &mut [u8],
    top: u64,
    arguments: impl Iterator<Item = &'a [u8]> + Clone,
    environment: impl Iterator<Item = &'a [u8]> + Clone,
    random: [u8; 16],
    facts: &[(u64, u64)],
) -> Option<usize> {
    let free = buffer.len();
    let mut filler = Filler { buffer, free, top };
    let count = arguments.clone().count();
    let name = filler.text(arguments.clone().next()?)?;
    let random = filler.push(&random)?;
    // The strings go first, in order, so that their addresses can be found
    // again by adding up lengths.
    let strings = |list: &mut dyn Iterator<Item = &'a [u8]>| -> usize {
        list.map(|text| text.len() + 1).sum()
    };
    let bytes = strings(&mut arguments.clone()) + strings(&mut environment.clone());
    let start = filler.free.checked_sub(bytes)?;
    let mut at = start;
    for text in arguments.clone().chain(environment.clone()) {
        filler.buffer[at..at + text.len()].copy_from_slice(text);
        filler.buffer[at + text.len()] = 0;
        at += text.len() + 1;
    }
    filler.free = start;
    let mut next = filler.address();

    // The count, two lists that end with zero, the facts and their end.
    let words = 1 + count + 1 + environment.clone().count() + 1 + 2 * (facts.len() + 3);
    let lowest = filler.address().checked_sub(words as u64 * 8)? & !15;
    let used = (top - lowest) as usize;
    let mut at = filler.buffer.len().checked_sub(used)?;
    let mut put = |word: u64| {
        filler.buffer[at..at + 8].copy_from_slice(&word.to_le_bytes());
        at += 8;
    };
    put(count as u64);
    for text in arguments {
        put(next);
        next += text.len() as u64 + 1;
    }
    put(0);
    for text in environment {
        put(next);
        next += text.len() as u64 + 1;
    }
    put(0);
    let more = [(fact::RANDOM, random), (fact::NAME, name), (0, 0)];
    for &(tag, value) in facts.iter().chain(&more) {
        put(tag);
        put(value);
    }
    Some(used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn a_program_finds_everything_by_walking_up_from_its_stack_pointer() {
        const TOP: u64 = 0x7000_0000;
        let arguments: [&[u8]; 3] = [b"name", b"", b"last one"];
        let environment: [&[u8]; 2] = [b"A=1", b"LONG=xyz"];
        let facts = [(fact::PAGE_BYTES, 4096), (fact::ENTRY, 77)];
        for shift in 0..16 {
            let mut buffer = [0xcc; 1024];
            let random = [shift; 16];
            let mut arguments = arguments;
            let padding = [b'x'; 16];
            arguments[1] = &padding[..shift as usize];
            let list = arguments.iter().copied();
            let used = build(
                &mut buffer,
                TOP,
                list,
                environment.iter().copied(),
                random,
                &facts,
            )
            .unwrap();
            let pointer = TOP - used as u64;
            assert!(pointer.is_multiple_of(16));
            let at = |address: u64| 1024 - (TOP - address) as usize;
            let word = |index: usize| {
                let at = at(pointer) + index * 8;
                u64::from_le_bytes(buffer[at..at + 8].try_into().unwrap())
            };
            let text = |address: u64| -> Vec<u8> {
                let bytes = buffer[at(address)..].iter().copied();
                bytes.take_while(|&byte| byte != 0).collect()
            };
            assert_eq!(word(0), 3);
            for (index, argument) in arguments.iter().enumerate() {
                assert_eq!(text(word(1 + index)), *argument);
            }
            assert_eq!((word(4), word(7)), (0, 0));
            assert_eq!(text(word(5)), b"A=1");
            assert_eq!(text(word(6)), b"LONG=xyz");
            let facts: Vec<_> = (0..5).map(|i| (word(8 + i * 2), word(9 + i * 2))).collect();
            assert_eq!(facts[..2], [(6, 4096), (9, 77)]);
            assert_eq!(facts[2].0, fact::RANDOM);
            assert_eq!(buffer[at(facts[2].1)..][..16], random);
            assert_eq!(facts[3].0, fact::NAME);
            assert_eq!(text(facts[3].1), b"name");
            assert_eq!(facts[4], (0, 0));
        }
    }

    #[test]
    fn too_many_arguments_are_refused() {
        let list = || core::iter::repeat_n(&b"argument"[..], 10);
        let mut buffer = [0; 512];
        let mut build = |bytes: usize| {
            let buffer = &mut buffer[..bytes];
            super::build(buffer, 1 << 20, list(), core::iter::empty(), [0; 16], &[])
        };
        let used = build(512).unwrap();
        assert!(build(used).is_some());
        for bytes in 0..used {
            assert_eq!(build(bytes), None, "{bytes}");
        }
    }
}
