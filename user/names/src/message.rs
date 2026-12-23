//! The messages of name servers.
//!
//! [RFC 1035](https://www.rfc-editor.org/rfc/rfc1035#section-4) describes them.
//! An answer can be wrong, by accident or on purpose, so everything in it is
//! checked before it is used.

use crate::{Failure, Result};
use core::net::Ipv4Addr;
use core::ops::Deref;

/// The bytes before the question.
const HEADER: usize = 12;
/// The number that an answer repeats. It tells apart several questions on one
/// connection, but there is only one.
const NUMBER: u16 = 0;

/// Bits of the second word.
const IS_ANSWER: u16 = 1 << 15;
/// Zero for a normal question.
const PURPOSE: u16 = 0xf << 11;
/// The server itself decides what is true of the name in the question.
const IS_OWNER: u16 = 1 << 10;
/// A part of the answer is missing.
const CUT: u16 = 1 << 9;
/// The server shall ask others if it does not know the answer.
const ASK_OTHERS: u16 = 1 << 8;
/// The server does that.
const ASKS_OTHERS: u16 = 1 << 7;
const CODE: u16 = 0xf;
const NO_SUCH_NAME: u16 = 3;

/// What a record says about its name: a type, and `IN` for the internet.
const ADDRESS: [u8; 4] = [0, 1, 0, 1];
/// The name stands for another one.
const ALIAS: [u8; 4] = [0, 5, 0, 1];
/// How many names may stand for the next one, so that a circle of them ends.
const ALIASES: usize = 16;

/// A name as it is in a message: the length of each part and then its letters,
/// and a zero at the end. All letters are small, because their size means
/// nothing.
#[derive(Clone, Eq, PartialEq)]
pub struct Name {
    bytes: [u8; Self::LONGEST],
    length: usize,
}

impl Name {
    const LONGEST: usize = 255;
    const LONGEST_PART: usize = 63;
    const EMPTY: Self = Self {
        bytes: [0; Self::LONGEST],
        length: 0,
    };

    /// Returns `None` if no machine can have this name. A dot at the end changes
    /// nothing.
    pub fn new(text: &str) -> Option<Self> {
        let text = text.strip_suffix('.').unwrap_or(text);
        let mut name = Self::EMPTY;
        for part in text.split('.') {
            let fits = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
            if part.is_empty() || !part.bytes().all(fits) {
                return None;
            }
            name.push(part.as_bytes())?;
        }
        name.push(&[])?;
        Some(name)
    }

    /// An empty part ends the name.
    fn push(&mut self, part: &[u8]) -> Option<()> {
        if part.len() > Self::LONGEST_PART {
            return None;
        }
        let end = self.length + 1 + part.len();
        let (length, letters) = self.bytes.get_mut(self.length..end)?.split_first_mut()?;
        *length = part.len() as u8;
        letters.copy_from_slice(part);
        letters.make_ascii_lowercase();
        self.length = end;
        Some(())
    }

    fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

/// A question for the IPv4 addresses of a name.
pub struct Question {
    bytes: [u8; Self::LONGEST],
    length: usize,
}

impl Question {
    const LONGEST: usize = 2 + HEADER + Name::LONGEST + ADDRESS.len();

    pub fn new(name: &Name) -> Self {
        let mut question = Self {
            bytes: [0; Self::LONGEST],
            length: 0,
        };
        let length = HEADER + name.length + ADDRESS.len();
        // There is one question, and no records follow.
        for word in [length as u16, NUMBER, ASK_OTHERS, 1, 0, 0, 0] {
            question.push(&word.to_be_bytes());
        }
        question.push(name.bytes());
        question.push(&ADDRESS);
        question
    }

    fn push(&mut self, bytes: &[u8]) {
        self.bytes[self.length..][..bytes.len()].copy_from_slice(bytes);
        self.length += bytes.len();
    }

    /// What to send over TCP: the length of the message, and then the message.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

/// The first addresses in an answer. There is no need for more.
#[derive(Clone, Copy, Debug)]
pub struct Addresses {
    places: [Ipv4Addr; Self::MOST],
    count: usize,
}

impl Addresses {
    pub const MOST: usize = 8;
    const NONE: Self = Self {
        places: [Ipv4Addr::UNSPECIFIED; Self::MOST],
        count: 0,
    };

    fn push(&mut self, address: Ipv4Addr) {
        if let Some(place) = self.places.get_mut(self.count) {
            *place = address;
            self.count += 1;
        }
    }
}

impl Deref for Addresses {
    type Target = [Ipv4Addr];

    fn deref(&self) -> &[Ipv4Addr] {
        &self.places[..self.count]
    }
}

/// Find the addresses of `name` in the answer to the question for them.
pub fn read_answer(name: &Name, message: &[u8]) -> Result<Addresses> {
    let mut reader = Reader { message, place: 0 };
    let number = reader.number()?;
    let flags = reader.number()?;
    let questions = reader.number()?;
    let records = reader.number()?;
    // The other records only explain the answer.
    reader.take(4)?;
    if number != NUMBER || flags & (IS_ANSWER | PURPOSE) != IS_ANSWER {
        return Err(Failure::Damaged);
    }
    let code = flags & CODE;
    // Some servers do not repeat the question that they refuse.
    if code != 0 && code != NO_SUCH_NAME {
        return Err(Failure::Server(code as u8));
    }
    if questions != 1 || reader.name()? != *name || reader.take(4)? != ADDRESS {
        return Err(Failure::Damaged);
    }
    if flags & CUT != 0 {
        return Err(Failure::TooLong);
    }
    if code == NO_SUCH_NAME {
        return Err(Failure::NoSuchName);
    }
    // The records can have any order, so begin again for each alias.
    let mut name = name.clone();
    for aliases in 0..=ALIASES {
        let (addresses, alias) = find(&name, reader.clone(), records)?;
        if !addresses.is_empty() {
            return Ok(addresses);
        }
        name = match alias {
            Some(alias) => alias,
            None if flags & ASKS_OTHERS != 0 => return Err(Failure::NoAddress),
            None if flags & IS_OWNER != 0 && aliases == 0 => return Err(Failure::NoAddress),
            None => return Err(Failure::Unknown),
        };
    }
    Err(Failure::Damaged)
}

/// Find what so many records say about a name: its addresses, or for which other
/// name it stands.
fn find(name: &Name, mut reader: Reader<'_>, records: u16) -> Result<(Addresses, Option<Name>)> {
    let (mut addresses, mut alias) = (Addresses::NONE, None);
    for _ in 0..records {
        let is_same = reader.name()? == *name;
        let says = reader.take(4)?;
        // How long the answer stays true.
        reader.take(4)?;
        let length = reader.number()?.into();
        let mut data = reader.clone();
        let bytes = reader.take(length)?;
        if is_same && says == ADDRESS {
            let address: [u8; 4] = bytes.try_into().map_err(|_| Failure::Damaged)?;
            addresses.push(address.into());
        } else if is_same && says == ALIAS {
            alias = Some(data.name()?);
            if data.place != reader.place {
                return Err(Failure::Damaged);
            }
        }
    }
    Ok((addresses, alias))
}

/// Reads a message from the front to the back.
#[derive(Clone)]
struct Reader<'a> {
    message: &'a [u8],
    place: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let rest = self.message.get(self.place..);
        let bytes = rest.and_then(|rest| rest.get(..count));
        self.place += count;
        bytes.ok_or(Failure::Damaged)
    }

    fn byte(&mut self) -> Result<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn number(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes([self.byte()?, self.byte()?]))
    }

    /// To save space, a name can end with the place of another one that has the
    /// same end.
    fn name(&mut self) -> Result<Name> {
        let mut name = Name::EMPTY;
        let mut reader = self.clone();
        // Where the parts begin that are being read.
        let mut start = self.place;
        let mut end = None;
        loop {
            let length = reader.byte()?;
            match length >> 6 {
                0 => {
                    let part = reader.take(length.into())?;
                    name.push(part).ok_or(Failure::Damaged)?;
                    if length == 0 {
                        self.place = end.unwrap_or(reader.place);
                        return Ok(name);
                    }
                }
                0b11 => {
                    let place = u16::from_be_bytes([length & 0x3f, reader.byte()?]);
                    end.get_or_insert(reader.place);
                    // Each place is before the last one, so there is an end.
                    if usize::from(place) >= start {
                        return Err(Failure::Damaged);
                    }
                    start = place.into();
                    reader.place = start;
                }
                _ => return Err(Failure::Damaged),
            }
        }
    }
}

#[cfg(test)]
mod tests;
