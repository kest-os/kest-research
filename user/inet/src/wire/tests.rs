use super::*;
use std::vec::Vec;

const A: Hardware = Hardware([2, 0, 0, 0, 0, 1]);
const B: Hardware = Hardware([2, 0, 0, 0, 0, 2]);
const FROM: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
const TO: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);

/// These frames were not made by this code, but by a few lines of Python
/// that follow RFC 768, 791, 792, 826 and 9293.
const PING: &str = "020000000002020000000001080045000021000040004001\
    26da0a0000010a000002080005eb123400074b6573742100000000000000000000000000";
const UDP: &str = "020000000002020000000001080045000021000040004011\
    26ca0a0000010a00000212340007000df9bc4b6573742100000000000000000000000000";
/// Its checksum is zero, which is sent as all ones.
const UDP_ZERO: &str = "02000000000202000000000108004500001e000040004011\
    26cd0a0000010a00000212340007000affffd99c00000000000000000000000000000000";
/// It carries five bytes and the end of the connection.
const SEGMENT: &str = "02000000000202000000000108004500002d000040004006\
    26c90a0000010a00000212340007fffffffe010203045019200085aa00004b6573742100";
const REFUSAL: &str = "020000000001020000000002080045000028000040004006\
    26ce0a0000020a00000100071234010203040000000050040000859d0000000000000000";
/// The beginning of a connection, with options.
const SYN: &str = "020000000002020000000001080045000030000040004006\
    26c60a0000010a00000212340007ffffffff000000007002faf062f20000020405b404020000";
const REFUSAL_OF_SYN: &str = "020000000001020000000002080045000028000040004006\
    26ce0a0000020a0000010007123400000000000000005014000089930000000000000000";
const QUESTION: &str = "ffffffffffff020000000001080600010800060400010200\
    000000010a0000010000000000000a000002000000000000000000000000000000000000";

fn bytes(hex: &str) -> Vec<u8> {
    let digits: Vec<u32> = hex
        .chars()
        .map(|digit| digit.to_digit(16).unwrap())
        .collect();
    digits
        .chunks(2)
        .map(|pair| (pair[0] * 16 + pair[1]) as u8)
        .collect()
}

fn ethernet(to: Hardware, kind: u16) -> Ethernet {
    Ethernet { to, from: A, kind }
}

fn ping(data: &[u8]) -> Frame {
    let echo = Echo {
        answer: false,
        sender: 0x1234,
        number: 7,
        data,
    };
    let mut frame = Frame::new(&ethernet(B, Ethernet::IPV4));
    Message::Echo(echo).write(FROM, TO, &mut frame);
    frame
}

fn udp(data: &[u8]) -> Frame {
    let mut frame = Frame::new(&ethernet(B, Ethernet::IPV4));
    let message = Udp {
        from: 0x1234,
        to: 7,
        data,
    };
    Message::Udp(message).write(FROM, TO, &mut frame);
    frame
}

const SENT: Segment<'_> = Segment {
    from: 0x1234,
    to: 7,
    sequence: 0xffff_fffe,
    ack: Some(0x0102_0304),
    syn: false,
    fin: true,
    reset: false,
    window: 0x2000,
    longest: None,
    data: b"Kest!",
};

fn read_segment(frame: &[u8]) -> Option<Segment<'_>> {
    match read_message(frame)? {
        Message::Tcp(segment) => Some(segment),
        other => panic!("{other:?}"),
    }
}

/// Take a frame apart down to its message, as a host does.
fn read_message(frame: &[u8]) -> Option<Message<'_>> {
    let (packet, message) = Ipv4::read(Ethernet::read(frame)?.1)?;
    Message::read(&packet, message)
}

/// Take a frame apart down to the ping in it.
fn read(frame: &[u8]) -> Option<(Ethernet, Ipv4, Echo<'_>)> {
    let (ethernet, packet) = Ethernet::read(frame)?;
    let (ipv4, message) = Ipv4::read(packet)?;
    Some((ethernet, ipv4, Echo::read(message)?))
}

#[test]
fn frames_look_as_the_standards_say() {
    assert_eq!(ping(b"Kest!").bytes(), bytes(PING));
    let question = Arp {
        answer: false,
        from: (A, FROM),
        to: (Hardware([0; 6]), TO),
    };
    let mut frame = Frame::new(&ethernet(Hardware::EVERYONE, Ethernet::ARP));
    question.write(&mut frame);
    assert_eq!(frame.bytes(), bytes(QUESTION));

    let frame = bytes(PING);
    let (_, ipv4, echo) = read(&frame).unwrap();
    assert_eq!((ipv4.from, ipv4.to), (FROM, TO));
    assert_eq!((echo.sender, echo.number), (0x1234, 7));
    // Without the zeroes that fill the frame up.
    assert_eq!(echo.data, b"Kest!");
    let frame = bytes(QUESTION);
    let (_, packet) = Ethernet::read(&frame).unwrap();
    assert_eq!(Arp::read(packet), Some(question));
}

#[test]
fn a_datagram_looks_as_the_standard_says() {
    for (frame, data) in [(UDP, &b"Kest!"[..]), (UDP_ZERO, &[0xd9, 0x9c])] {
        let expected = Udp {
            from: 0x1234,
            to: 7,
            data,
        };
        assert_eq!(udp(data).bytes(), bytes(frame));
        assert_eq!(read_message(&bytes(frame)), Some(Message::Udp(expected)));
    }
}

#[test]
fn a_datagram_of_any_length_arrives_as_it_was_sent() {
    let data: Vec<u8> = (0..Udp::LONGEST).map(|at| (at * 7) as u8).collect();
    for length in 0..=Udp::LONGEST {
        let frame = udp(&data[..length]);
        let Some(Message::Udp(udp)) = read_message(frame.bytes()) else {
            panic!("{length} bytes")
        };
        assert_eq!(udp.data, &data[..length]);
    }
    assert_eq!(udp(&data).bytes().len(), LONGEST);
}

#[test]
fn a_damaged_datagram_is_dropped() {
    let good = bytes(UDP);
    let end = 14 + 20 + 8 + 5;
    for bit in 14 * 8..end * 8 {
        let mut damaged = good.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        assert_eq!(read_message(&damaged), None, "bit {bit}");
    }

    let (packet, message) = Ipv4::read(&good[14..]).unwrap();
    for length in 0..message.len() {
        assert_eq!(Udp::read(&packet, &message[..length]), None, "{length}");
    }
    // It has arrived at another host than the one that it was sent to.
    let other = Ipv4 { to: FROM, ..packet };
    assert_eq!(Udp::read(&other, message), None);

    // Without a checksum, only its own length can be checked.
    let mut unchecked = message.to_vec();
    unchecked[6..8].fill(0);
    let read = Udp::read(&other, &unchecked).unwrap();
    assert_eq!(read.data, b"Kest!");
    for (length, data) in [
        (8, Some(&b""[..])),
        (12, Some(b"Kest")),
        (7, None),
        (14, None),
    ] {
        unchecked[5] = length;
        let read = Udp::read(&packet, &unchecked).map(|udp| udp.data);
        assert_eq!(read, data, "{length}");
    }
}

#[test]
fn a_segment_looks_as_the_standard_says() {
    let mut frame = Frame::new(&ethernet(B, Ethernet::IPV4));
    Message::Tcp(SENT).write(FROM, TO, &mut frame);
    assert_eq!(frame.bytes(), bytes(SEGMENT));
    assert_eq!(read_segment(&bytes(SEGMENT)), Some(SENT));
    let beginning = Segment {
        sequence: u32::MAX,
        ack: None,
        syn: true,
        fin: false,
        window: 64240,
        longest: Some(1460),
        // The options are no data.
        data: b"",
        ..SENT
    };
    assert_eq!(read_segment(&bytes(SYN)), Some(beginning));
}

#[test]
fn a_segment_without_a_connection_is_refused() {
    for (arrived, answer) in [(SEGMENT, REFUSAL), (SYN, REFUSAL_OF_SYN)] {
        let refusal = read_segment(&bytes(arrived)).unwrap().refusal().unwrap();
        let mut frame = Frame::new(&Ethernet {
            to: A,
            from: B,
            kind: Ethernet::IPV4,
        });
        Message::Tcp(refusal).write(TO, FROM, &mut frame);
        assert_eq!(frame.bytes(), bytes(answer));
        assert_eq!(read_segment(&bytes(answer)).unwrap().refusal(), None);
    }
    // What it confirms counts the data, the beginning and the end.
    let whole = Segment {
        ack: None,
        syn: true,
        ..SENT
    };
    assert_eq!(whole.refusal().unwrap().ack, Some(5));
    let zero = Segment {
        ack: Some(0),
        ..SENT
    };
    let refusal = zero.refusal().unwrap();
    assert_eq!((refusal.sequence, refusal.ack), (0, None));
    // A reset can say in its data why it was sent.
    let reset = Segment {
        reset: true,
        ..SENT
    };
    assert_eq!(reset.refusal(), None);
}

#[test]
fn a_damaged_segment_is_dropped() {
    let good = bytes(SEGMENT);
    let end = 14 + 20 + 20 + 5;
    for bit in 14 * 8..end * 8 {
        let mut damaged = good.clone();
        damaged[bit / 8] ^= 1 << (bit % 8);
        assert_eq!(read_message(&damaged), None, "bit {bit}");
    }
    let (packet, message) = Ipv4::read(&good[14..]).unwrap();
    // Unlike in UDP, no checksum may be missing.
    let mut unchecked = message.to_vec();
    unchecked[16..18].fill(0);
    assert_eq!(Segment::read(&packet, &unchecked), None);
    for length in 0..message.len() {
        assert_eq!(Segment::read(&packet, &message[..length]), None, "{length}");
    }
    // The checksum is right, but the header is not as long as it says. With 6
    // words, the data would be an option that is longer than the header.
    for (words, data) in [(5, Some(&b"Kest!"[..])), (4, None), (6, None), (7, None)] {
        let mut other = message.to_vec();
        other[12] = words << 4;
        other[16..18].fill(0);
        let sum = checksum(&[&packet.cover(other.len()), &other]);
        other[16..18].copy_from_slice(&sum.to_be_bytes());
        let read = Segment::read(&packet, &other).map(|segment| segment.data);
        assert_eq!(read, data, "{words} words");
    }
}

#[test]
fn a_segment_of_any_length_arrives_as_it_was_sent() {
    let data: Vec<u8> = (0..Segment::LONGEST).map(|at| (at * 7) as u8).collect();
    for (syn, longest) in [(false, None), (true, None), (true, Some(0x1234))] {
        let room = data.len() - longest.map_or(0, |_| 4);
        for length in [0, 1, 2, room - 1, room] {
            let segment = Segment {
                syn,
                longest,
                data: &data[..length],
                ..SENT
            };
            assert!(Message::Tcp(segment).fits());
            let mut frame = Frame::new(&ethernet(B, Ethernet::IPV4));
            Message::Tcp(segment).write(FROM, TO, &mut frame);
            assert_eq!(read_segment(frame.bytes()), Some(segment));
        }
    }
}

#[test]
fn options_of_tcp_are_skipped_or_their_segment_is_dropped() {
    for (options, expected) in [
        (&[][..], Some(None)),
        (&[2, 4, 5, 0xb4], Some(Some(1460))),
        // Others before it, which this host does not know.
        (&[1, 3, 3, 7, 2, 4, 2, 0], Some(Some(512))),
        // What follows the end means nothing.
        (&[0, 2, 4, 5], Some(None)),
        // A longest segment with another length than it has to have.
        (&[2, 3, 5, 0], Some(None)),
        // These do not say how long they are, or not correctly.
        (&[1, 1, 1, 8], None),
        (&[8, 0, 0, 0], None),
        (&[8, 1, 0, 0], None),
        (&[8, 5, 0, 0], None),
    ] {
        assert_eq!(longest(options), expected, "{options:?}");
    }
}

#[test]
fn a_ping_of_any_length_arrives_as_it_was_sent() {
    let data: Vec<u8> = (0..Echo::LONGEST)
        .map(|at| (at * 7 + at / 256) as u8)
        .collect();
    for length in 0..=Echo::LONGEST {
        let frame = ping(&data[..length]);
        assert_eq!(read(frame.bytes()).unwrap().2.data, &data[..length]);
    }
    assert_eq!(ping(&data).bytes().len(), LONGEST);
}

#[test]
fn a_damaged_packet_is_dropped() {
    let frame = ping(b"damage");
    // Every bit of the IPv4 packet is covered by a checksum.
    let end = 14 + 20 + 8 + 6;
    for bit in 14 * 8..end * 8 {
        let mut damaged = frame.bytes().to_vec();
        damaged[bit / 8] ^= 1 << (bit % 8);
        assert_eq!(read(&damaged), None, "bit {bit}");
    }
    for length in 0..end {
        assert_eq!(read(&frame.bytes()[..length]), None, "{length} bytes");
    }
}

#[test]
fn what_cannot_be_handled_is_dropped() {
    let change = |at: usize, value: u8| {
        let mut packet = bytes(PING)[14..14 + 33].to_vec();
        packet[at] = value;
        // The header is right except for this change.
        packet[10..12].fill(0);
        let header = usize::from(packet[0] & 0xf) * 4;
        let sum = checksum(&[&packet[..header.min(packet.len())]]);
        packet[10..12].copy_from_slice(&sum.to_be_bytes());
        packet
    };
    assert!(Ipv4::read(&change(8, 1)).is_some(), "only the last hop");
    for (at, value, what) in [
        (0, 0x65, "version 6"),
        (0, 0x44, "a header that is too short"),
        (0, 0x4f, "a header that is longer than the packet"),
        (3, 19, "a length that ends within the header"),
        (6, 0x20, "the first part of a split packet"),
        (7, 1, "a later part of a split packet"),
    ] {
        assert_eq!(Ipv4::read(&change(at, value)), None, "{what}");
    }

    // A message that is no echo but has the same length and a right checksum.
    for (kind, code) in [(3, 0), (8, 1), (0, 1)] {
        let mut message = bytes(PING)[34..34 + 13].to_vec();
        message[..4].copy_from_slice(&[kind, code, 0, 0]);
        let sum = checksum(&[&message]);
        message[2..4].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(Echo::read(&message), None, "type {kind}, code {code}");
    }

    let arp = &bytes(QUESTION)[14..];
    for at in 0..8 {
        let mut other = arp.to_vec();
        other[at] ^= 0x40;
        assert_eq!(Arp::read(&other), None, "byte {at}");
    }
    let from_a_group = [B.0, Hardware::EVERYONE.0].concat();
    assert_eq!(Ethernet::read(&[&from_a_group[..], &[8, 0]].concat()), None);
}

/// The reference ping with options in its header.
fn with_options(options: &[u8]) -> Vec<u8> {
    let mut packet = bytes(PING)[14..14 + 33].to_vec();
    packet.splice(20..20, options.iter().copied());
    packet[0] += (options.len() / 4) as u8;
    packet[3] += options.len() as u8;
    packet[10..12].fill(0);
    let sum = checksum(&[&packet[..20 + options.len()]]);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
    packet
}

#[test]
fn options_are_skipped_unless_they_name_the_way_back() {
    for skipped in [
        &[1, 1, 1, 0][..],
        // Asks each router to look at the packet.
        &[148, 4, 0, 0],
        // What follows the end means nothing.
        &[0, 131, 3, 4],
    ] {
        let packet = with_options(skipped);
        let (_, message) = Ipv4::read(&packet).unwrap();
        assert_eq!(Echo::read(message).unwrap().data, b"Kest!");
    }
    for refused in [
        &[131, 3, 4, 0][..],
        &[1, 137, 3, 4],
        // These do not say how long they are, or not correctly.
        &[1, 1, 1, 148],
        &[148, 0, 0, 0],
        &[148, 1, 0, 0],
        &[148, 5, 0, 0],
    ] {
        assert_eq!(Ipv4::read(&with_options(refused)), None, "{refused:?}");
    }
}

/// No packet is that long, but these functions take any slice.
#[test]
fn a_checksum_does_not_overflow() {
    let ones = std::vec![0xff; 1 << 20];
    assert_eq!(checksum(&[&ones]), 0);
    assert_eq!(Echo::read(&ones), None);
}
