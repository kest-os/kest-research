//! Look up IPv4 addresses with DNS. The caller chooses the server and must
//! trust it because the reply is unauthenticated.
//!
//! [`lookup`] uses TCP so it can read long replies without first trying UDP
//! and retrying over TCP. TCP also handles lost packets. DNS servers
//! [must support TCP](https://www.rfc-editor.org/rfc/rfc7766#section-5).
//! [`message`] encodes queries and checks replies without making system calls.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod message;

use core::fmt;
use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{self, Connection, Inet};
use message::{Addresses, Name, Question};

const PORT: u16 = 53;
/// Limit the stack space used for a DNS reply.
const LONGEST: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    NotAName,
    NoSuchName,
    /// The name exists, but has no IPv4 address.
    NoAddress,
    /// The reply leaves open whether another server could supply an address.
    Unknown,
    /// Malformed reply or a reply to another query.
    Damaged,
    TooLong,
    /// DNS response code.
    Server(u8),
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
            Self::NotAName => f.write_str("invalid host name"),
            Self::NoSuchName => f.write_str("name not found"),
            Self::NoAddress => f.write_str("no IPv4 address"),
            Self::Unknown => f.write_str("DNS lookup inconclusive"),
            Self::Damaged => f.write_str("invalid DNS response"),
            Self::TooLong => f.write_str("DNS response too long"),
            Self::Server(code) => write!(f, "DNS error {code}"),
            Self::Inet(failure) => write!(f, "DNS query failed ({failure})"),
        }
    }
}

pub type Result<T> = core::result::Result<T, Failure>;

/// Return one or more IPv4 addresses in the order supplied by the DNS server.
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

/// A short TCP read can split either the length or the reply.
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
