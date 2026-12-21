#![no_std]

mod input;
mod output;

use core::num::Wrapping;
use output::write;

// Keep one block per position in the immutable snapshot. Names and literals
// can span any number of reads without having to fit on the stack.
#[derive(Clone, Copy)]
struct Block {
    start: usize,
    count: usize,
    data: [[u8; 8]; 8],
}

impl Block {
    fn read(start: usize) -> Self {
        let (count, words) = input::read(start);
        Self {
            start,
            count,
            data: words.map(u64::to_le_bytes),
        }
    }

    fn byte(&mut self, offset: usize) -> Option<u8> {
        let index = offset % size_of_val(&self.data);
        if self.start != offset - index {
            *self = Self::read(offset - index);
        }
        self.data
            .as_flattened()
            .get(..self.count)?
            .get(index)
            .copied()
    }

    fn print_name(&mut self, start: usize, end: usize) -> Option<()> {
        for i in start..end {
            write(&[self.byte(i)?]).ok()?;
        }
        Some(())
    }
}

// Rabin-Karp filters out repeated near-matches without rereading the whole
// literal at every byte. A matching hash still requires an exact comparison.
const BASE: Wrapping<u64> = Wrapping(257);

struct Literal {
    len: usize,
    hash: Wrapping<u64>,
    power: Wrapping<u64>,
}

impl Literal {
    fn read(input: &mut Block) -> Option<Self> {
        let mut len = 0;
        let mut hash = Wrapping(0);
        let mut power = Wrapping(1);
        loop {
            match input.byte(len)? {
                0 => return (len > 0).then_some(Self { len, hash, power }),
                b'\n' => return None,
                byte => hash = hash * BASE + Wrapping(u64::from(byte)),
            }
            len += 1;
            power *= BASE;
        }
    }

    fn matches(&self, file: &mut Block, start: usize) -> Option<bool> {
        let mut literal = Block::read(0);
        for i in 0..self.len {
            if file.byte(start + i)? != literal.byte(i)? {
                return Some(false);
            }
        }
        Some(true)
    }

    fn scan(&self, input: &mut Block, pos: &mut usize) -> Option<bool> {
        let mut tail = *input;
        let mut hash = Wrapping(0);
        let first = *pos;
        let mut found = false;
        loop {
            let byte = input.byte(*pos)?;
            *pos += 1;
            if byte == 0 {
                return Some(found);
            }
            if found {
                continue;
            }
            hash = hash * BASE + Wrapping(u64::from(byte));
            if *pos - first < self.len {
                continue;
            }
            let start = *pos - self.len;
            if start > first {
                hash -= self.power * Wrapping(u64::from(tail.byte(start - 1)?));
            }
            found = hash == self.hash && self.matches(&mut tail, start)?;
        }
    }
}

fn search() -> Option<u32> {
    let mut input = Block::read(0);
    let literal = Literal::read(&mut input)?;
    let mut pos = literal.len + 1;
    let mut status = 1;
    loop {
        let name = pos;
        while !matches!(input.byte(pos)?, 0 | b'\n') {
            pos += 1;
        }
        if pos == name {
            return None;
        }
        let end = pos;
        let missing = input.byte(pos)? == 0;
        pos += 1;
        if missing {
            // NUL cannot begin a path. Tag each diagnostic in the single buffer.
            write(b"\0grep: ").ok()?;
            input.print_name(name, end)?;
            write(b": No such file or directory\n").ok()?;
            status = 2;
        } else if literal.scan(&mut input, &mut pos)? {
            input.print_name(name, end)?;
            write(b"\n").ok()?;
            if status != 2 {
                status = 0;
            }
        }
        // Only an empty field at EOF terminates the operand list.
        if input.byte(pos)? == 0 {
            return input.byte(pos + 1).is_none().then_some(status);
        }
    }
}

extern "C" fn main() -> u32 {
    search().unwrap_or(2)
}
