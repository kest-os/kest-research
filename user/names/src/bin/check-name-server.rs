//! Takes the place of the internet service, for the tests of name lookup.
//!
//! It plays a name server at 10.0.2.3, and there is nobody else. The name that a
//! client asks for decides what goes wrong.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use kest::testing::partner::{Bytes, Then, play};

kest::main!(main);

const SERVER: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 3), 53);

/// The number and the flags of an answer, one question, one record.
const FOUND: [u8; 12] = [0, 0, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
/// The same without a record.
const NO_SUCH_NAME: [u8; 12] = [0, 0, 0x81, 0x83, 0, 1, 0, 0, 0, 0, 0, 0];
/// The name in the question has the address 10.0.2.100.
const RECORD: [u8; 16] = [0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 0, 2, 100];

fn main() -> u64 {
    play(|to, asked, answer| {
        if to != SERVER {
            return Then::Refuse;
        }
        reply(asked, answer).unwrap_or(Then::Listen)
    })
}

/// Returns `None` until the whole question is there. Over TCP, the length comes
/// before each message.
fn reply(asked: &[u8], answer: &mut Bytes) -> Option<Then> {
    let (length, message) = asked.split_first_chunk()?;
    let message = message.get(..u16::from_be_bytes(*length).into())?;
    // The question begins with the length of the first part of the name.
    let question = message.get(FOUND.len()..)?;
    let (length, name) = question.split_first()?;
    let name = name.get(..usize::from(*length))?;
    let (header, record): (_, &[u8]) = match name {
        b"nobody" => (NO_SUCH_NAME, &[]),
        _ => (FOUND, &RECORD),
    };
    let whole = header.len() + question.len() + record.len();
    let length = if name == b"long" {
        u16::MAX
    } else {
        whole as u16
    };
    for part in [&length.to_be_bytes()[..], &header, question, record] {
        answer.push(part);
    }
    // One byte is missing. The first two bytes are the length.
    let most = whole + 1;
    Some(match name {
        b"silent" => Then::Stay,
        b"short" => {
            answer.truncate(most);
            Then::Finish
        }
        b"reset" => {
            answer.truncate(most);
            Then::Reset
        }
        _ => Then::Finish,
    })
}
