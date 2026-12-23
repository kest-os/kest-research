//! The formats of Ethernet, ARP, IPv4, UDP, TCP and ping.
//!
//! Everything that arrives can be wrong, by accident or on purpose. So each
//! `read` checks all that its format promises. For a packet that is cut short,
//! damaged or needs something that this code cannot do, it returns `None`, and
//! the packet is dropped as if the network had lost it.

use core::net::Ipv4Addr;

/// Bytes in the shortest and the longest frame. The card adds a checksum.
const SHORTEST: usize = 60;
pub const LONGEST: usize = 1514;

/// The address of a network card.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hardware(pub [u8; 6]);

impl Hardware {
    /// Every card on the same network takes frames with this address.
    pub const EVERYONE: Self = Self([0xff; 6]);

    /// Whether it stands for several cards. Nobody sends from such an address.
    pub fn is_group(self) -> bool {
        self.0[0] & 1 != 0
    }
}

/// A frame to send, put together from the front to the back.
#[derive(Clone)]
pub struct Frame {
    bytes: [u8; LONGEST],
    length: usize,
}

impl Frame {
    /// Begin with the header. Whoever adds the payload has checked that it fits.
    pub(crate) fn new(header: &Ethernet) -> Self {
        let mut frame = Self {
            bytes: [0; LONGEST],
            length: 0,
        };
        frame.push(&header.to.0);
        frame.push(&header.from.0);
        frame.push(&header.kind.to_be_bytes());
        frame
    }

    fn push(&mut self, bytes: &[u8]) {
        self.bytes[self.length..][..bytes.len()].copy_from_slice(bytes);
        self.length += bytes.len();
    }

    /// Change where the frame goes.
    pub(crate) fn send_to(&mut self, to: Hardware) {
        self.bytes[..6].copy_from_slice(&to.0);
    }

    /// The whole frame. A short one ends with zeroes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length.max(SHORTEST)]
    }
}

/// The header of a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ethernet {
    pub to: Hardware,
    pub from: Hardware,
    /// What the frame carries.
    pub kind: u16,
}

impl Ethernet {
    pub const ARP: u16 = 0x0806;
    pub const IPV4: u16 = 0x0800;

    /// The header, and what follows it. That can be longer than what was sent,
    /// because a short frame is filled up.
    pub fn read(frame: &[u8]) -> Option<(Self, &[u8])> {
        let (to, rest) = frame.split_first_chunk()?;
        let (from, rest) = rest.split_first_chunk()?;
        let (kind, payload) = rest.split_first_chunk()?;
        let header = Self {
            to: Hardware(*to),
            from: Hardware(*from),
            kind: u16::from_be_bytes(*kind),
        };
        (!header.from.is_group()).then_some((header, payload))
    }
}

/// A question for the card that has an IPv4 address, or the answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Arp {
    pub answer: bool,
    pub from: (Hardware, Ipv4Addr),
    /// In a question, the card is not known and means nothing.
    pub to: (Hardware, Ipv4Addr),
}

impl Arp {
    const BYTES: usize = 28;
    /// Ethernet and IPv4, with addresses of 6 and 4 bytes.
    const FORMAT: [u8; 6] = [0, 1, 8, 0, 6, 4];
    const QUESTION: [u8; 2] = [0, 1];
    const ANSWER: [u8; 2] = [0, 2];

    pub fn read(packet: &[u8]) -> Option<Self> {
        let packet: &[u8; Self::BYTES] = packet.first_chunk()?;
        let (head, addresses) = packet.split_at(8);
        let kind = head.strip_prefix(&Self::FORMAT)?;
        let answer = kind == Self::ANSWER;
        if !answer && kind != Self::QUESTION {
            return None;
        }
        let pair = |at: usize| {
            let card = addresses[at..].first_chunk()?;
            let address: &[u8; 4] = addresses[at + 6..].first_chunk()?;
            Some((Hardware(*card), Ipv4Addr::from(*address)))
        };
        Some(Self {
            answer,
            from: pair(0)?,
            to: pair(10)?,
        })
    }

    pub(crate) fn write(&self, frame: &mut Frame) {
        frame.push(&Self::FORMAT);
        frame.push(if self.answer {
            &Self::ANSWER
        } else {
            &Self::QUESTION
        });
        for (card, address) in [self.from, self.to] {
            frame.push(&card.0);
            frame.push(&address.octets());
        }
    }
}

/// The header of an IPv4 packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ipv4 {
    pub from: Ipv4Addr,
    pub to: Ipv4Addr,
    /// What the packet carries.
    pub protocol: u8,
}

impl Ipv4 {
    pub const ICMP: u8 = 1;
    pub const TCP: u8 = 6;
    pub const UDP: u8 = 17;
    /// Without options, which this code never sends.
    const BYTES: usize = 20;
    /// The most that a packet can carry in one frame.
    pub const PAYLOAD: usize = LONGEST - 14 - Self::BYTES;
    /// How many routers may pass a packet on.
    const HOPS: u8 = 64;
    const DO_NOT_SPLIT: u16 = 0x4000;
    /// The bits that are set in a part of a split packet: more parts follow,
    /// or this is not the first one.
    const SPLIT: u16 = 0x3fff;

    /// The header, and what the packet carries. A packet that was split on the
    /// way is dropped.
    pub fn read(packet: &[u8]) -> Option<(Self, &[u8])> {
        let start: &[u8; Self::BYTES] = packet.first_chunk()?;
        let word = |at: usize| u16::from_be_bytes([start[at], start[at + 1]]);
        let address =
            |at: usize| Ipv4Addr::new(start[at], start[at + 1], start[at + 2], start[at + 3]);
        let header = usize::from(start[0] & 0xf) * 4;
        let packet = packet.get(..usize::from(word(2)))?;
        let (header, payload) = packet.split_at_checked(header)?;
        let good = start[0] >> 4 == 4
            && header.len() >= Self::BYTES
            && word(6) & Self::SPLIT == 0
            && checksum(&[header]) == 0
            && are_harmless(&header[Self::BYTES..]);
        let read = Self {
            from: address(12),
            to: address(16),
            protocol: start[9],
        };
        good.then_some((read, payload))
    }

    /// Write the header of a packet that carries `length` bytes.
    pub(crate) fn write(&self, frame: &mut Frame, length: usize) {
        let mut header = [0; Self::BYTES];
        header[0] = 0x45;
        header[2..4].copy_from_slice(&((Self::BYTES + length) as u16).to_be_bytes());
        header[6..8].copy_from_slice(&Self::DO_NOT_SPLIT.to_be_bytes());
        header[8] = Self::HOPS;
        header[9] = self.protocol;
        header[12..16].copy_from_slice(&self.from.octets());
        header[16..20].copy_from_slice(&self.to.octets());
        let sum = checksum(&[&header]);
        header[10..12].copy_from_slice(&sum.to_be_bytes());
        frame.push(&header);
    }

    /// What the checksums of UDP and TCP cover besides the message of this length.
    /// So a message is noticed that belongs to another host.
    fn cover(&self, length: usize) -> [u8; 12] {
        let mut cover = [0; 12];
        cover[..4].copy_from_slice(&self.from.octets());
        cover[4..8].copy_from_slice(&self.to.octets());
        cover[9] = self.protocol;
        cover[10..].copy_from_slice(&(length as u16).to_be_bytes());
        cover
    }
}

/// Whether options can be ignored, as a host should do with those that it does
/// not know. Two of them name the routers that the answer has to pass. This
/// code cannot do that, so it must not take such a packet.
fn are_harmless(mut options: &[u8]) -> bool {
    const END: u8 = 0;
    const NOTHING: u8 = 1;
    const ROUTERS: [u8; 2] = [131, 137];
    loop {
        options = match *options {
            [] | [END, ..] => return true,
            [NOTHING, ref rest @ ..] => rest,
            [kind, length, ..] if length >= 2 && !ROUTERS.contains(&kind) => {
                match options.get(usize::from(length)..) {
                    Some(rest) => rest,
                    None => return false,
                }
            }
            _ => return false,
        };
    }
}

/// A ping, or the answer to one. ICMP calls it an echo.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Echo<'a> {
    pub answer: bool,
    /// Tells the pings of one program from those of others.
    pub sender: u16,
    /// Counts the pings of this sender.
    pub number: u16,
    /// An answer brings back the same bytes.
    pub data: &'a [u8],
}

impl<'a> Echo<'a> {
    const HEADER: usize = 8;
    /// The most data that fits.
    pub const LONGEST: usize = Ipv4::PAYLOAD - Self::HEADER;
    const PING: [u8; 2] = [8, 0];
    const ANSWER: [u8; 2] = [0, 0];

    pub fn read(message: &'a [u8]) -> Option<Self> {
        let (header, data) = message.split_at_checked(Self::HEADER)?;
        let answer = header[..2] == Self::ANSWER;
        let echo = answer || header[..2] == Self::PING;
        (echo && checksum(&[message]) == 0).then_some(Self {
            answer,
            sender: u16::from_be_bytes([header[4], header[5]]),
            number: u16::from_be_bytes([header[6], header[7]]),
            data,
        })
    }

    pub(crate) fn length(&self) -> usize {
        Self::HEADER + self.data.len()
    }

    pub(crate) fn write(&self, frame: &mut Frame) {
        let mut header = [0; Self::HEADER];
        header[..2].copy_from_slice(if self.answer {
            &Self::ANSWER
        } else {
            &Self::PING
        });
        header[4..6].copy_from_slice(&self.sender.to_be_bytes());
        header[6..8].copy_from_slice(&self.number.to_be_bytes());
        let sum = checksum(&[&header, self.data]);
        header[2..4].copy_from_slice(&sum.to_be_bytes());
        frame.push(&header);
        frame.push(self.data);
    }
}

/// A message from a port of one host to a port of another.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Udp<'a> {
    /// Zero if the sender expects no answer.
    pub from: u16,
    pub to: u16,
    pub data: &'a [u8],
}

impl<'a> Udp<'a> {
    const HEADER: usize = 8;
    /// The most data that fits.
    pub const LONGEST: usize = Ipv4::PAYLOAD - Self::HEADER;

    pub fn read(packet: &Ipv4, message: &'a [u8]) -> Option<Self> {
        let header: &[u8; Udp::HEADER] = message.first_chunk()?;
        let word = |at: usize| u16::from_be_bytes([header[at], header[at + 1]]);
        // The message can be shorter than what the packet carries.
        let message = message.get(..usize::from(word(4)))?;
        let (_, data) = message.split_at_checked(Self::HEADER)?;
        // Zero means that the sender has not computed the checksum.
        let good = word(6) == 0 || checksum(&[&packet.cover(message.len()), message]) == 0;
        good.then_some(Self {
            from: word(0),
            to: word(2),
            data,
        })
    }

    fn length(&self) -> usize {
        Self::HEADER + self.data.len()
    }

    fn write(&self, packet: &Ipv4, frame: &mut Frame) {
        let mut header = [0; Self::HEADER];
        header[..2].copy_from_slice(&self.from.to_be_bytes());
        header[2..4].copy_from_slice(&self.to.to_be_bytes());
        header[4..6].copy_from_slice(&(self.length() as u16).to_be_bytes());
        // Zero would mean that there is no checksum. In this kind of sum, all
        // ones have the same value.
        let sum = match checksum(&[&packet.cover(self.length()), &header, self.data]) {
            0 => 0xffff,
            sum => sum,
        };
        header[6..].copy_from_slice(&sum.to_be_bytes());
        frame.push(&header);
        frame.push(self.data);
    }
}

/// A part of a TCP connection. The names are those of RFC 9293.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Segment<'a> {
    pub from: u16,
    pub to: u16,
    /// Every byte of a connection has a number. This is the one of the first
    /// byte here. The beginning and the end of a connection count as a byte each.
    pub sequence: u32,
    /// The number of the byte that the sender expects next. So all bytes before
    /// it have arrived.
    pub ack: Option<u32>,
    /// The connection begins with this segment.
    pub syn: bool,
    /// The sender ends its direction after this segment.
    pub fin: bool,
    /// There is no such connection, or no longer.
    pub reset: bool,
    /// How many more bytes the sender has room for.
    pub window: u16,
    /// The most data that the sender takes in one segment. Only the first segment
    /// in each direction can say it.
    pub longest: Option<u16>,
    pub data: &'a [u8],
}

impl<'a> Segment<'a> {
    /// Without options.
    const HEADER: usize = 20;
    /// The most data that fits.
    pub const LONGEST: usize = Ipv4::PAYLOAD - Self::HEADER;
    /// The option that tells the longest segment: its kind and its length. The
    /// number follows.
    const TELL_LONGEST: [u8; 2] = [2, 4];
    const FIN: u8 = 1;
    const SYN: u8 = 2;
    const RESET: u8 = 4;
    /// Whoever gets this data should not wait for more of it.
    const PUSH: u8 = 8;
    const ACK: u8 = 16;

    pub fn read(packet: &Ipv4, message: &'a [u8]) -> Option<Self> {
        let start: &[u8; Segment::HEADER] = message.first_chunk()?;
        let half = |at: usize| u16::from_be_bytes([start[at], start[at + 1]]);
        let word = |at: usize| u32::from(half(at)) << 16 | u32::from(half(at + 2));
        let header = usize::from(start[12] >> 4) * 4;
        let (header, data) = message.split_at_checked(header)?;
        let options = header.get(Self::HEADER..)?;
        let longest = longest(options)?;
        let good = checksum(&[&packet.cover(message.len()), message]) == 0;
        let is = |flag: u8| start[13] & flag != 0;
        good.then_some(Self {
            from: half(0),
            to: half(2),
            sequence: word(4),
            ack: is(Self::ACK).then_some(word(8)),
            syn: is(Self::SYN),
            fin: is(Self::FIN),
            reset: is(Self::RESET),
            window: half(14),
            longest: longest.filter(|_| is(Self::SYN)),
            data,
        })
    }

    /// How many numbers it takes up.
    pub fn count(&self) -> u32 {
        self.data.len() as u32 + u32::from(self.syn) + u32::from(self.fin)
    }

    /// The reset that answers a segment for which there is no connection. A reset
    /// is never answered, or two hosts could go on for ever.
    pub fn refusal(&self) -> Option<Segment<'static>> {
        if self.reset {
            return None;
        }
        // The other side only believes a reset that has the number it expects or
        // confirms exactly what it sent.
        let (sequence, ack) = match self.ack {
            Some(expected) => (expected, None),
            None => (0, Some(self.sequence.wrapping_add(self.count()))),
        };
        Some(Segment {
            from: self.to,
            to: self.from,
            sequence,
            ack,
            syn: false,
            fin: false,
            reset: true,
            window: 0,
            longest: None,
            data: &[],
        })
    }

    fn header(&self) -> usize {
        Self::HEADER + self.longest.map_or(0, |_| 4)
    }

    fn length(&self) -> usize {
        self.header() + self.data.len()
    }

    fn write(&self, packet: &Ipv4, frame: &mut Frame) {
        let flags = [
            (self.fin, Self::FIN),
            (self.syn, Self::SYN),
            (self.reset, Self::RESET),
            // Nobody here can say that more data follows at once.
            (!self.data.is_empty(), Self::PUSH),
            (self.ack.is_some(), Self::ACK),
        ];
        let flags = flags.iter().filter(|(set, _)| *set);
        let mut header = [0; Self::HEADER + 4];
        header[..2].copy_from_slice(&self.from.to_be_bytes());
        header[2..4].copy_from_slice(&self.to.to_be_bytes());
        header[4..8].copy_from_slice(&self.sequence.to_be_bytes());
        header[8..12].copy_from_slice(&self.ack.unwrap_or(0).to_be_bytes());
        header[12] = ((self.header() / 4) << 4) as u8;
        header[13] = flags.map(|(_, flag)| flag).sum();
        header[14..16].copy_from_slice(&self.window.to_be_bytes());
        if let Some(longest) = self.longest {
            header[20..22].copy_from_slice(&Self::TELL_LONGEST);
            header[22..].copy_from_slice(&longest.to_be_bytes());
        }
        let header = &mut header[..self.header()];
        let sum = checksum(&[&packet.cover(self.length()), header, self.data]);
        header[16..18].copy_from_slice(&sum.to_be_bytes());
        frame.push(header);
        frame.push(self.data);
    }
}

/// The longest segment that these options of TCP tell, if they do. Returns
/// `None` if they do not say correctly how long they are.
fn longest(mut options: &[u8]) -> Option<Option<u16>> {
    const END: u8 = 0;
    const NOTHING: u8 = 1;
    let mut found = None;
    loop {
        options = match *options {
            [] | [END, ..] => return Some(found),
            [NOTHING, ref rest @ ..] => rest,
            [kind, length, ..] if length >= 2 => {
                let (option, rest) = options.split_at_checked(length.into())?;
                if let [high, low] = option[2..]
                    && [kind, length] == Segment::TELL_LONGEST
                {
                    found = Some(u16::from_be_bytes([high, low]));
                }
                rest
            }
            _ => return None,
        };
    }
}

/// What an IPv4 packet can carry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Message<'a> {
    Echo(Echo<'a>),
    Udp(Udp<'a>),
    Tcp(Segment<'a>),
}

impl<'a> Message<'a> {
    /// Read what a packet carries.
    pub fn read(packet: &Ipv4, message: &'a [u8]) -> Option<Self> {
        match packet.protocol {
            Ipv4::ICMP => Echo::read(message).map(Self::Echo),
            Ipv4::UDP => Udp::read(packet, message).map(Self::Udp),
            Ipv4::TCP => Segment::read(packet, message).map(Self::Tcp),
            _ => None,
        }
    }

    pub fn fits(&self) -> bool {
        self.length() <= Ipv4::PAYLOAD
    }

    fn length(&self) -> usize {
        match self {
            Self::Echo(echo) => echo.length(),
            Self::Udp(udp) => udp.length(),
            Self::Tcp(segment) => segment.length(),
        }
    }

    /// Write the whole packet. Whoever calls this has checked that it fits.
    pub(crate) fn write(&self, from: Ipv4Addr, to: Ipv4Addr, frame: &mut Frame) {
        let protocol = match self {
            Self::Echo(_) => Ipv4::ICMP,
            Self::Udp(_) => Ipv4::UDP,
            Self::Tcp(_) => Ipv4::TCP,
        };
        let packet = Ipv4 { from, to, protocol };
        packet.write(frame, self.length());
        match self {
            Self::Echo(echo) => echo.write(frame),
            Self::Udp(udp) => udp.write(&packet, frame),
            Self::Tcp(segment) => segment.write(&packet, frame),
        }
    }
}

/// The checksum of IPv4 and the protocols above it. Over bytes that already
/// contain their checksum the result is zero. Only the last part may have an
/// odd length.
fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum = 0_u64;
    for part in parts {
        for pair in part.chunks(2) {
            let low = pair.get(1).copied().unwrap_or(0);
            sum += u64::from(u16::from_be_bytes([pair[0], low]));
        }
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests;
