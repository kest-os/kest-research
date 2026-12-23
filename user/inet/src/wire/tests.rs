use super::*;
use std::vec::Vec;

const A: Hardware = Hardware([2, 0, 0, 0, 0, 1]);
const B: Hardware = Hardware([2, 0, 0, 0, 0, 2]);
const FROM: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
const TO: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);

/// These two frames were not made by this code, but by a few lines of Python
/// that follow RFC 826, 791 and 792.
const PING: &str = "020000000002020000000001080045000021000040004001\
    26da0a0000010a000002080005eb123400074b6573742100000000000000000000000000";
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
    let header = Ipv4 {
        from: FROM,
        to: TO,
        protocol: Ipv4::ICMP,
    };
    header.write(&mut frame, echo.length());
    echo.write(&mut frame);
    frame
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
