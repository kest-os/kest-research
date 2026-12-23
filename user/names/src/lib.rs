//! Finds the addresses of names, such as those of web sites.
//!
//! [`lookup`] asks a name server. The user or the program chooses which one, and
//! has to trust it: nothing proves that an answer is true. [`message`] writes the
//! question and reads the answer without any system call.
//!
//! The question goes over TCP, which every name server
//! [must accept](https://www.rfc-editor.org/rfc/rfc7766#section-5). Most other
//! systems ask over UDP first. That takes less time, but then a program has to
//! ask again when a packet is lost, and over TCP when the answer is long.
//! It would also have to make forged answers unlikely, which `inet` does for
//! every connection.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod message;

use core::fmt;
use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{self, Connection, Inet};
use message::{Addresses, Name, Question};

/// Where name servers wait for questions.
const PORT: u16 = 53;
/// The longest answer that is read. This is enough for 200 addresses.
const LONGEST: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// No machine can have such a name.
    NotAName,
    NoSuchName,
    /// The name exists, but has no IPv4 address.
    NoAddress,
    /// The server knows no address and does not ask others, so there may be one.
    Unknown,
    /// The answer breaks the rules, or belongs to another question.
    Damaged,
    TooLong,
    /// The server says with this code that it has no answer.
    Server(u8),
    /// The server cannot be reached.
    Inet(inet::Failure),
}

impl From<inet::Failure> for Failure {
    fn from(failure: inet::Failure) -> Self {
        Self::Inet(failure)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAName => f.write_str("this is not a name"),
            Self::NoSuchName => f.write_str("there is no such name"),
            Self::NoAddress => f.write_str("the name has no IPv4 address"),
            Self::Unknown => f.write_str("the name server knows no address and asks no others"),
            Self::Damaged => f.write_str("the answer of the name server makes no sense"),
            Self::TooLong => f.write_str("the answer of the name server is too long"),
            Self::Server(code) => write!(f, "the name server has no answer: error {code}"),
            Self::Inet(failure) => write!(f, "cannot ask the name server: {failure:?}"),
        }
    }
}

pub type Result<T> = core::result::Result<T, Failure>;

/// Ask the name server for the IPv4 addresses of a name. There is at least one,
/// and the server decides about their order.
pub fn lookup(
    inet: &mut Inet<'_>,
    server: Ipv4Addr,
    name: &str,
    deadline: u64,
) -> Result<Addresses> {
    let name = Name::new(name).ok_or(Failure::NotAName)?;
    let mut server = Connection::new(inet, SocketAddrV4::new(server, PORT), deadline)?;
    server.write_all(Question::new(&name).bytes())?;
    // Over TCP, the length comes before each message.
    let mut length = [0; 2];
    fill(&mut server, &mut length)?;
    let mut answer = [0; LONGEST];
    let length = usize::from(u16::from_be_bytes(length));
    let answer = answer.get_mut(..length).ok_or(Failure::TooLong)?;
    fill(&mut server, answer)?;
    message::read_answer(&name, answer)
}

/// Read as many bytes as there is room for.
fn fill(server: &mut Connection<'_, '_>, mut room: &mut [u8]) -> Result<()> {
    while !room.is_empty() {
        let count = server.read(room)?;
        if count == 0 {
            return Err(Failure::Damaged);
        }
        room = &mut room[count..];
    }
    Ok(())
}
