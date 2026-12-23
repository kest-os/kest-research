//! Asks a web server for a page, over HTTP.
//!
//! [RFC 9112](https://www.rfc-editor.org/rfc/rfc9112) describes the format. An
//! answer consists of lines that say something about the page, an empty line,
//! and the page. It can be wrong, by accident or on purpose. In particular, it
//! has several ways to say where the page ends. If they disagree, the answer is
//! refused, because whoever guesses may take something else for the page.

use core::fmt::{self, Write};
use kest::inet;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// This is not an address of a page.
    NotAnAddress,
    /// An address that begins with `https`.
    NeedsEncryption,
    /// The answer breaks the rules.
    Damaged,
    /// The answer ended before the page did.
    CutShort,
    /// The page has a form that nobody asked for. For example, it is compressed, or
    /// only a part of it was sent.
    Unknown,
    /// The connection failed.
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
            Self::NotAnAddress => f.write_str("this is not an address such as http://NAME/PAGE"),
            Self::NeedsEncryption => f.write_str("https needs encryption, which Kest lacks"),
            Self::Damaged => f.write_str("the answer of the web server makes no sense"),
            Self::CutShort => f.write_str("the connection ended before the page did"),
            Self::Unknown => f.write_str("the web server sent the page in an unknown form"),
            Self::Inet(failure) => write!(f, "the connection failed: {failure:?}"),
        }
    }
}

pub type Result<T> = core::result::Result<T, Failure>;

/// Where a page is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Address<'a> {
    pub host: &'a str,
    pub port: u16,
    /// Begins with `/` or `?`, or is empty.
    page: &'a str,
}

impl<'a> Address<'a> {
    /// The port of a web server, unless the address names another one.
    const PORT: u16 = 80;

    pub fn new(text: &'a str) -> Result<Self> {
        // Anything else could end a line of the request and begin another one.
        let is_plain = text.bytes().all(|byte| byte.is_ascii_graphic());
        let parts = text.split_once("://").filter(|_| is_plain);
        let (kind, rest) = parts.ok_or(Failure::NotAnAddress)?;
        if kind.eq_ignore_ascii_case("https") {
            return Err(Failure::NeedsEncryption);
        }
        if !kind.eq_ignore_ascii_case("http") {
            return Err(Failure::NotAnAddress);
        }
        // What follows is for whoever shows the page.
        let rest = rest.split('#').next().unwrap_or(rest);
        let (server, page) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (host, port) = server.split_once(':').unwrap_or((server, ""));
        let port = match port {
            "" => Self::PORT,
            digits => digits.parse().map_err(|_| Failure::NotAnAddress)?,
        };
        let fits = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
        if host.is_empty() || !host.bytes().all(fits) || port == 0 {
            return Err(Failure::NotAnAddress);
        }
        Ok(Self { host, port, page })
    }
}

/// What to send to the server.
pub struct Request {
    bytes: [u8; Self::LONGEST],
    length: usize,
}

impl Request {
    /// Most servers refuse longer addresses.
    const LONGEST: usize = 4096;

    pub fn new(address: &Address<'_>) -> Result<Self> {
        let mut request = Self {
            bytes: [0; Self::LONGEST],
            length: 0,
        };
        let written = request.write(address);
        written.map_err(|_| Failure::NotAnAddress)?;
        Ok(request)
    }

    fn write(&mut self, address: &Address<'_>) -> fmt::Result {
        let Address { host, port, page } = address;
        let root = if page.starts_with('/') { "" } else { "/" };
        write!(self, "GET {root}{page} HTTP/1.1\r\nHost: {host}")?;
        if *port != Address::PORT {
            write!(self, ":{port}")?;
        }
        // Some servers refuse to answer a program that does not say its name.
        self.write_str("\r\nUser-Agent: Kest\r\nAccept-Encoding: identity\r\n")?;
        self.write_str("Connection: close\r\n\r\n")
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

impl fmt::Write for Request {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let places = self.bytes[self.length..].get_mut(..text.len());
        places.ok_or(fmt::Error)?.copy_from_slice(text.as_bytes());
        self.length += text.len();
        Ok(())
    }
}

/// Where the bytes of an answer come from.
pub trait Source {
    /// Returns how many bytes there were, or zero at the end.
    fn read(&mut self, room: &mut [u8]) -> inet::Result<usize>;
}

/// The most bytes before a page.
const LONGEST_HEAD: usize = 1 << 16;

/// Bytes that have arrived and that nobody has used yet.
struct Reader<S> {
    source: S,
    bytes: [u8; 1024],
    start: usize,
    end: usize,
}

impl<S: Source> Reader<S> {
    /// There is at least one, except at the end.
    fn rest(&mut self) -> Result<&[u8]> {
        if self.start == self.end {
            self.end = self.source.read(&mut self.bytes)?;
            self.start = 0;
        }
        Ok(&self.bytes[self.start..self.end])
    }

    /// Take up to so many bytes.
    fn take(&mut self, room: &mut [u8]) -> Result<usize> {
        let rest = self.rest()?;
        let count = rest.len().min(room.len());
        room[..count].copy_from_slice(&rest[..count]);
        self.start += count;
        Ok(count)
    }

    /// Take a line. `left` counts down how much may still come.
    fn line(&mut self, left: &mut usize) -> Result<Line> {
        let mut line = Line {
            bytes: [0; Line::KEPT],
            length: 0,
        };
        loop {
            let mut byte = [0];
            if self.take(&mut byte)? == 0 {
                return Err(Failure::CutShort);
            }
            *left = left.checked_sub(1).ok_or(Failure::Damaged)?;
            if byte == *b"\n" {
                return Ok(line);
            }
            if let Some(place) = line.bytes.get_mut(line.length) {
                *place = byte[0];
            }
            line.length += 1;
        }
    }
}

/// The start of a line. Some lines are long, but none of those matters here.
struct Line {
    bytes: [u8; Self::KEPT],
    /// The length of the whole line, without its end.
    length: usize,
}

impl Line {
    const KEPT: usize = 512;

    fn kept(&self) -> &[u8] {
        &self.bytes[..self.length.min(Self::KEPT)]
    }

    /// Returns `None` if the line was too long to keep it.
    fn whole(&self) -> Option<&[u8]> {
        let line = self.bytes.get(..self.length)?;
        Some(line.strip_suffix(b"\r").unwrap_or(line))
    }

    /// What a line of the form `name: value` says. Of a long line, only the name
    /// is known.
    fn field(&self) -> Result<(&[u8], Option<&[u8]>)> {
        let kept = self.kept();
        let colon = kept.iter().position(|&byte| byte == b':');
        let name = &kept[..colon.ok_or(Failure::Damaged)?];
        // Others may read a name with a space in another way.
        if name.is_empty() || !name.iter().all(u8::is_ascii_graphic) {
            return Err(Failure::Damaged);
        }
        let value = self.whole().map(|line| line[name.len() + 1..].trim_ascii());
        Ok((name, value))
    }
}

/// Where the page ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Rest {
    /// After so many bytes.
    Bytes(u64),
    /// This piece of the page ends after so many bytes, and another one follows.
    Piece(u64),
    /// With the answer.
    All,
}

impl Rest {
    /// Read how long the next piece is. An empty one is the last.
    fn next_piece(reader: &mut Reader<impl Source>) -> Result<Self> {
        let mut left = LONGEST_HEAD;
        let line = reader.line(&mut left)?;
        let line = line.whole().ok_or(Failure::Damaged)?;
        // Something that nobody has to understand can follow the length.
        let mut parts = line.split(|byte| b"; \t".contains(byte));
        let length = parts.next().and_then(|digits| number(digits, 16));
        let length = length.ok_or(Failure::Damaged)?;
        if length > 0 {
            return Ok(Self::Piece(length));
        }
        while reader.line(&mut left)?.whole() != Some(b"") {}
        Ok(Self::Bytes(0))
    }
}

/// Read a number without a sign.
fn number(digits: &[u8], base: u32) -> Option<u64> {
    if digits.starts_with(b"+") {
        return None;
    }
    u64::from_str_radix(core::str::from_utf8(digits).ok()?, base).ok()
}

/// What matters of the lines before the page.
struct Head {
    length: Option<u64>,
    is_in_pieces: bool,
    moved: Option<Line>,
}

impl Head {
    /// `left` counts down how much may still come.
    fn read(reader: &mut Reader<impl Source>, left: &mut usize) -> Result<Self> {
        let mut head = Self {
            length: None,
            is_in_pieces: false,
            moved: None,
        };
        loop {
            let line = reader.line(left)?;
            if line.whole() == Some(b"") {
                return Ok(head);
            }
            let (name, value) = line.field()?;
            let is = |known: &str| name.eq_ignore_ascii_case(known.as_bytes());
            let says =
                |known: &str| value.is_some_and(|it| it.eq_ignore_ascii_case(known.as_bytes()));
            if is("Content-Length") {
                let length = value.and_then(|digits| number(digits, 10));
                let length = length.ok_or(Failure::Damaged)?;
                if head.length.is_some_and(|before| before != length) {
                    return Err(Failure::Damaged);
                }
                head.length = Some(length);
            } else if is("Transfer-Encoding") {
                if head.is_in_pieces || !says("chunked") {
                    return Err(Failure::Unknown);
                }
                head.is_in_pieces = true;
            } else if is("Content-Encoding") && !says("identity") && !says("") {
                return Err(Failure::Unknown);
            } else if is("Location") {
                head.moved = Some(line);
            }
        }
    }
}

/// The answer of a web server.
pub struct Answer<S> {
    reader: Reader<S>,
    code: u16,
    moved: Option<Line>,
    rest: Rest,
}

impl<S: Source> Answer<S> {
    /// Read everything before the page.
    pub fn new(source: S) -> Result<Self> {
        let mut reader = Reader {
            source,
            bytes: [0; 1024],
            start: 0,
            end: 0,
        };
        let mut left = LONGEST_HEAD;
        let (code, head) = loop {
            let code = read_code(&reader.line(&mut left)?)?;
            let head = Head::read(&mut reader, &mut left)?;
            // A smaller code only says that the answer will come.
            if code >= 200 {
                break (code, head);
            }
        };
        let rest = match (code, head.length, head.is_in_pieces) {
            // Only a part of the page.
            (206, ..) => return Err(Failure::Unknown),
            // These have no page, whatever they say.
            (204 | 304, ..) => Rest::Bytes(0),
            (_, Some(_), true) => return Err(Failure::Damaged),
            (_, None, true) => Rest::next_piece(&mut reader)?,
            (_, Some(length), false) => Rest::Bytes(length),
            (_, None, false) => Rest::All,
        };
        Ok(Self {
            reader,
            code,
            moved: head.moved,
            rest,
        })
    }

    /// From 200 to 299 if this is the page, and otherwise why it is not.
    pub fn code(&self) -> u16 {
        self.code
    }

    /// The new address of the page, if it has moved.
    pub fn moved_to(&self) -> Option<&[u8]> {
        let (_, address) = self.moved.as_ref()?.field().ok()?;
        address.filter(|_| (300..400).contains(&self.code))
    }

    /// Read more of the page. Returns how many bytes there were, or zero at its
    /// end. There must be room for something.
    pub fn read(&mut self, room: &mut [u8]) -> Result<usize> {
        if self.rest == Rest::Piece(0) {
            if self.reader.line(&mut 2)?.whole() != Some(b"") {
                return Err(Failure::Damaged);
            }
            self.rest = Rest::next_piece(&mut self.reader)?;
        }
        let left = match &mut self.rest {
            Rest::All => return self.reader.take(room),
            Rest::Bytes(0) => return Ok(0),
            Rest::Bytes(left) | Rest::Piece(left) => left,
        };
        let most = room.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
        let count = self.reader.take(&mut room[..most])?;
        if count == 0 {
            return Err(Failure::CutShort);
        }
        *left -= count as u64;
        Ok(count)
    }
}

/// Read the code in the first line of an answer, such as `HTTP/1.1 200 OK`.
fn read_code(line: &Line) -> Result<u16> {
    let line = line.kept().trim_ascii_end().strip_prefix(b"HTTP/1.");
    let code = match line {
        Some([b'0'..=b'9', b' ', code @ ..]) => code.split(|&byte| byte == b' ').next(),
        _ => None,
    };
    let code = code.filter(|code| code.len() == 3);
    let code = code.and_then(|digits| number(digits, 10));
    let code = code.filter(|code| (100..600).contains(code));
    code.map(|code| code as u16).ok_or(Failure::Damaged)
}

#[cfg(test)]
mod tests;
