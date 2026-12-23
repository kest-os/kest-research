use super::*;
use crate::wire::{LONGEST, Segment, Udp};
use std::boxed::Box;
use std::collections::VecDeque;
use std::vec::Vec;

const SECOND: u64 = 1_000_000_000;
const HERE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
const THERE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
const ROUTER: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 254);
const FAR: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

/// Each address in these tests has its own card.
fn card(address: Ipv4Addr) -> Hardware {
    let [a, b, c, d] = address.octets();
    Hardware([2, 0, a, b, c, d])
}

fn settings(address: Ipv4Addr) -> Settings {
    Settings {
        address,
        prefix: 24,
        router: Some(ROUTER),
    }
}

fn host(address: Ipv4Addr) -> Host<'static> {
    let neighbours = Box::leak(Box::new(Neighbours::EMPTY));
    Host::new(card(address), settings(address), neighbours).unwrap()
}

fn echo(number: u16, data: &[u8]) -> Echo<'_> {
    Echo {
        answer: false,
        sender: 1,
        number,
        data,
    }
}

fn echo_message(number: u16, data: &[u8]) -> Message<'_> {
    Message::Echo(echo(number, data))
}

type Frames = Vec<Vec<u8>>;

/// Collect what a host sends.
fn sent(run: impl FnOnce(&mut dyn FnMut(&Frame))) -> Frames {
    let mut frames = Vec::new();
    run(&mut |frame| frames.push(frame.bytes().to_vec()));
    frames
}

/// What is due at this time. After that nothing else is, or the program would
/// never rest.
fn tick(host: &mut Host, now: u64) -> Frames {
    sent(|mut send| {
        let next = host.tick(now, &mut send);
        assert!(next.is_none_or(|next| next > now), "it is due already");
    })
}

/// What a ping causes. That is nothing if there is no room for it now.
fn ping(host: &mut Host, to: Ipv4Addr, number: u16, now: u64) -> Frames {
    ping_as(0, host, to, number, now)
}

fn ping_as(owner: u64, host: &mut Host, to: Ipv4Addr, number: u16, now: u64) -> Frames {
    sent(|mut send| {
        let result = host.send(owner, to, &echo_message(number, b"data"), now, &mut send);
        assert!([Ok(()), Err(Failure::Again)].contains(&result));
    })
}

/// What a host sends when a frame arrives. No program has a connection, so all of
/// them are refused.
fn receive(host: &mut Host, frame: &[u8], now: u64) -> Frames {
    sent(|mut send| {
        if let Some(arrived) = host.receive(frame, now, &mut send)
            && let Message::Tcp(segment) = arrived.message
            && let Some(refusal) = segment.refusal()
        {
            host.answer(&arrived, &Message::Tcp(refusal), now, &mut send);
        }
    })
}

fn arp(answer: bool, from: (Hardware, Ipv4Addr), to: (Hardware, Ipv4Addr)) -> Vec<u8> {
    let mut frame = Vec::new();
    Arp { answer, from, to }.send(&mut |sent: &Frame| frame = sent.bytes().to_vec());
    frame
}

/// The answer that tells `HERE` about the card of another host.
fn answer(from: Ipv4Addr) -> Vec<u8> {
    arp(true, (card(from), from), (card(HERE), HERE))
}

fn read_arp(frame: &[u8]) -> Arp {
    let (header, packet) = Ethernet::read(frame).unwrap();
    assert_eq!(header.kind, Ethernet::ARP);
    Arp::read(packet).unwrap()
}

/// Where a ping goes, and its number.
fn read_ping(frame: &[u8]) -> (Hardware, Ipv4Addr, u16) {
    let (header, packet) = Ethernet::read(frame).unwrap();
    let (ipv4, message) = Ipv4::read(packet).unwrap();
    (header.to, ipv4.to, Echo::read(message).unwrap().number)
}

#[test]
fn a_ping_waits_until_the_card_is_known() {
    let mut host = host(HERE);
    let [question] = &ping(&mut host, THERE, 1, 0)[..] else {
        panic!("one question")
    };
    let question = read_arp(question);
    assert_eq!((question.answer, question.to.1), (false, THERE));
    assert_eq!(question.from, (card(HERE), HERE));
    // Only one waits.
    assert!(ping(&mut host, THERE, 2, 0).is_empty());
    let [waited] = &receive(&mut host, &answer(THERE), 10)[..] else {
        panic!("one ping")
    };
    assert_eq!(read_ping(waited), (card(THERE), THERE, 1));
    let [next] = &ping(&mut host, THERE, 3, 20)[..] else {
        panic!("one ping")
    };
    assert_eq!(read_ping(next), (card(THERE), THERE, 3));
}

#[test]
fn what_is_far_away_goes_to_the_router() {
    let mut host = host(HERE);
    let question = &ping(&mut host, FAR, 1, 0)[0];
    assert_eq!(read_arp(question).to.1, ROUTER);
    let waited = &receive(&mut host, &answer(ROUTER), 0)[0];
    assert_eq!(read_ping(waited), (card(ROUTER), FAR, 1));

    host.settings.router = None;
    let refused = host.send(0, FAR, &echo_message(2, &[]), 0, &mut |_| {
        panic!("it was sent")
    });
    assert_eq!(refused, Err(Failure::Unreachable));
    let long = [0; Echo::LONGEST + 1];
    let refused = host.send(0, THERE, &echo_message(2, &long), 0, &mut |_| {
        panic!("it was sent")
    });
    assert_eq!(refused, Err(Failure::TooLong));
}

#[test]
fn a_silent_neighbour_is_asked_three_times() {
    let mut host = host(HERE);
    assert_eq!(ping(&mut host, THERE, 1, 0).len(), 1);
    for asked in 1..3 {
        let due = asked * SECOND;
        assert_eq!(host.tick(due - 1, &mut |_| panic!("too early")), Some(due));
        let questions = tick(&mut host, due);
        assert_eq!(read_arp(&questions[0]).to.1, THERE);
        assert_eq!(questions.len(), 1);
    }
    // Then its ping is dropped, and a new one asks again.
    assert_eq!(host.tick(3 * SECOND, &mut |_| panic!("asked again")), None);
    assert!(receive(&mut host, &answer(THERE), 3 * SECOND).is_empty());
    assert_eq!(
        read_arp(&ping(&mut host, THERE, 2, 3 * SECOND)[0]).to.1,
        THERE
    );
}

#[test]
fn a_card_is_only_learned_from_the_first_answer_and_not_for_ever() {
    let mut host = host(HERE);
    let thief = card(FAR);
    let lie = arp(true, (thief, THERE), (card(HERE), HERE));
    // Nobody asked yet.
    receive(&mut host, &lie, 0);
    assert_eq!(read_arp(&ping(&mut host, THERE, 1, 0)[0]).to.1, THERE);
    // This answer reaches every card, but says that it is for another.
    let mut other = arp(true, (thief, THERE), (card(FAR), HERE));
    other[..6].fill(0xff);
    assert!(receive(&mut host, &other, 0).is_empty());
    receive(&mut host, &answer(THERE), 0);
    receive(&mut host, &lie, 1);
    // Neither does a question from the thief change anything.
    receive(
        &mut host,
        &arp(false, (thief, THERE), (card(HERE), HERE)),
        1,
    );
    assert_eq!(read_ping(&ping(&mut host, THERE, 2, 2)[0]).0, card(THERE));

    let later = 60 * SECOND;
    assert_eq!(read_ping(&ping(&mut host, THERE, 3, later - 1)[0]).2, 3);
    assert_eq!(read_arp(&ping(&mut host, THERE, 4, later)[0]).to.1, THERE);
}

#[test]
fn only_questions_for_this_host_are_answered() {
    let mut here = host(HERE);
    let nobody = Hardware([0; 6]);
    let asker = (card(THERE), THERE);
    let answers = receive(&mut here, &arp(false, asker, (nobody, HERE)), 0);
    let answer = read_arp(&answers[0]);
    assert_eq!((answer.from, answer.to), ((card(HERE), HERE), asker));
    assert_eq!(answers[0][..6], card(THERE).0, "it goes only to the asker");
    // Another host may want to know whether it can take this address.
    let new = (card(THERE), Ipv4Addr::UNSPECIFIED);
    assert_eq!(
        receive(&mut here, &arp(false, new, (nobody, HERE)), 0).len(),
        1
    );

    for frame in [
        arp(false, asker, (nobody, FAR)),
        arp(false, (Hardware::EVERYONE, THERE), (nobody, HERE)),
        arp(false, (card(THERE), HERE), (nobody, HERE)),
        arp(true, new, (card(HERE), HERE)),
        {
            // The frame itself comes from a single card.
            let mut frame = arp(false, (Hardware::EVERYONE, THERE), (nobody, HERE));
            frame[6..12].copy_from_slice(&card(THERE).0);
            frame
        },
    ] {
        assert!(receive(&mut here, &frame, 0).is_empty());
    }
}

/// A ping as it arrives at `HERE`, with any addresses.
fn arriving(card_to: Hardware, from: Ipv4Addr, to: Ipv4Addr) -> Vec<u8> {
    arriving_as(card_to, from, to, Ethernet::IPV4, Ipv4::ICMP)
}

fn arriving_as(
    card_to: Hardware,
    from: Ipv4Addr,
    to: Ipv4Addr,
    kind: u16,
    protocol: u8,
) -> Vec<u8> {
    let mut frame = Frame::new(&Ethernet {
        to: card_to,
        from: card(THERE),
        kind,
    });
    let echo = echo(5, b"answer me");
    Ipv4 { from, to, protocol }.write(&mut frame, echo.length());
    echo.write(&mut frame);
    frame.bytes().to_vec()
}

const DATAGRAM: Message<'_> = Message::Udp(Udp {
    from: 53,
    to: 1234,
    data: b"data",
});

/// Someone wants to connect to this host.
const SYN: Segment<'_> = Segment {
    from: 1234,
    to: 80,
    sequence: 6,
    ack: None,
    syn: true,
    fin: false,
    reset: false,
    window: 1000,
    longest: None,
    data: b"",
};

fn arriving_message(message: &Message, card_to: Hardware, from: Ipv4Addr, to: Ipv4Addr) -> Vec<u8> {
    let mut frame = Frame::new(&Ethernet {
        to: card_to,
        from: card(THERE),
        kind: Ethernet::IPV4,
    });
    message.write(from, to, &mut frame);
    frame.bytes().to_vec()
}

/// Ways to `HERE` that no packet between two hosts takes: the card that a frame
/// goes to, and the addresses that the packet comes from and goes to.
fn strange_ways() -> [(Hardware, Ipv4Addr, Ipv4Addr); 12] {
    let everyone = Ipv4Addr::new(10, 0, 0, 255);
    [
        (card(FAR), THERE, HERE),
        (Hardware::EVERYONE, THERE, HERE),
        (card(HERE), THERE, FAR),
        (Hardware::EVERYONE, THERE, everyone),
        (Hardware::EVERYONE, THERE, Ipv4Addr::BROADCAST),
        (card(HERE), HERE, HERE),
        (card(HERE), everyone, HERE),
        (card(HERE), Ipv4Addr::new(10, 0, 0, 0), HERE),
        (card(HERE), Ipv4Addr::BROADCAST, HERE),
        (card(HERE), Ipv4Addr::UNSPECIFIED, HERE),
        (card(HERE), Ipv4Addr::LOCALHOST, HERE),
        (card(HERE), Ipv4Addr::new(224, 0, 0, 1), HERE),
    ]
}

/// Datagrams are taken in the same way as pings, but cause no answer.
#[test]
fn a_datagram_arrives_only_from_a_single_other_host() {
    let mut here = host(HERE);
    let mut arrive = |card_to, from, to| {
        let frame = arriving_message(&DATAGRAM, card_to, from, to);
        let arrived = here.receive(&frame, 0, &mut |_| panic!("it was answered"));
        arrived.map(|arrived| (arrived.from, arrived.message == DATAGRAM))
    };
    for from in [THERE, FAR] {
        assert_eq!(arrive(card(HERE), from, HERE), Some((from, true)));
    }
    for (card_to, from, to) in strange_ways() {
        assert_eq!(arrive(card_to, from, to), None, "{from} to {to}");
    }
}

#[test]
fn a_ping_is_answered_only_to_a_single_other_host() {
    let mut here = host(HERE);
    // A ping from the same network is answered to the card that it came from,
    // unless the right card is known.
    let near = arriving(card(ROUTER), THERE, HERE);
    assert!(receive(&mut here, &near, 0).is_empty(), "it is for another");
    let stranger = {
        let mut frame = arriving(card(HERE), THERE, HERE);
        frame[6..12].copy_from_slice(&card(FAR).0);
        frame
    };
    let to = |here: &mut Host| read_ping(&receive(here, &stranger, 0)[0]);
    assert_eq!(to(&mut here), (card(FAR), THERE, 5));
    ping(&mut here, THERE, 1, 0);
    receive(&mut here, &answer(THERE), 0);
    assert_eq!(to(&mut here), (card(THERE), THERE, 5));

    // Another router may have passed on a ping from far away. The answer still
    // goes to the router of this host.
    let far = arriving(card(HERE), FAR, HERE);
    assert_eq!(read_arp(&receive(&mut here, &far, 0)[0]).to.1, ROUTER);
    assert!(receive(&mut here, &far, 0).is_empty(), "one waits already");
    let answers = receive(&mut here, &answer(ROUTER), 0);
    assert_eq!(read_ping(&answers[0]), (card(ROUTER), FAR, 5));
    assert_eq!(receive(&mut here, &far, 0), answers, "now at once");

    // A router outside of the network counts as far away, even for its own
    // pings.
    let mut alone = host(HERE);
    alone.settings.prefix = 32;
    let own = arriving(card(HERE), ROUTER, HERE);
    assert_eq!(read_arp(&receive(&mut alone, &own, 0)[0]).to.1, ROUTER);
    let answers = receive(&mut here, &arriving(card(HERE), THERE, HERE), 0);
    let (_, packet) = Ethernet::read(&answers[0]).unwrap();
    let (ipv4, message) = Ipv4::read(packet).unwrap();
    assert_eq!((ipv4.from, ipv4.to), (HERE, THERE));
    let expected = Echo {
        answer: true,
        ..echo(5, b"answer me")
    };
    assert_eq!(Echo::read(message), Some(expected));

    // Otherwise one packet could make many hosts send, or this one send to
    // itself or to a whole network.
    for (card_to, from, to) in strange_ways() {
        let frame = arriving(card_to, from, to);
        assert!(receive(&mut here, &frame, 0).is_empty(), "{from} to {to}");
    }
    // The same bytes mean something else in another frame or packet.
    for (kind, protocol) in [
        (0x86dd, Ipv4::ICMP),
        (Ethernet::IPV4, Ipv4::TCP),
        (Ethernet::IPV4, Ipv4::UDP),
        // This one is reserved for experiments.
        (Ethernet::IPV4, 253),
    ] {
        let frame = arriving_as(card(HERE), THERE, HERE, kind, protocol);
        assert!(receive(&mut here, &frame, 0).is_empty());
    }
}

#[test]
fn a_connection_is_refused_only_to_a_single_other_host() {
    let mut here = host(HERE);
    let mut answers = |segment, card_to, from, to| {
        let frame = arriving_message(&Message::Tcp(segment), card_to, from, to);
        receive(&mut here, &frame, 0)
    };
    // Someone may also go on with a connection from before a restart. Zero is a
    // number like any other.
    let later = Segment {
        syn: false,
        ack: Some(0),
        ..SYN
    };
    for segment in [SYN, later] {
        let refused = answers(segment, card(HERE), THERE, HERE);
        assert_eq!(refused.len(), 1);
        let (header, packet) = Ethernet::read(&refused[0]).unwrap();
        let (packet, message) = Ipv4::read(packet).unwrap();
        assert_eq!(header.to, card(THERE));
        assert_eq!((packet.from, packet.to), (HERE, THERE));
        let answer = Segment::read(&packet, message);
        assert_eq!(answer, segment.refusal());
    }
    let refusal = SYN.refusal().unwrap();
    // Two hosts that refuse each other's refusals would never stop.
    assert!(answers(refusal, card(HERE), THERE, HERE).is_empty());
    for (card_to, from, to) in strange_ways() {
        let answers = answers(SYN, card_to, from, to);
        assert!(answers.is_empty(), "{from} to {to}");
    }
}

/// Nobody may send longer frames on this network than this host can send.
#[test]
fn a_frame_that_is_too_long_is_dropped() {
    let checksum = |bytes: &[u8]| {
        let pairs = bytes
            .chunks(2)
            .map(|pair| u32::from(pair[0]) << 8 | u32::from(pair[1]));
        let sum: u32 = pairs.sum();
        (!((sum & 0xffff) + (sum >> 16)) as u16).to_be_bytes()
    };
    let longer = |more: usize| {
        let mut frame = arriving(card(HERE), THERE, HERE);
        frame.resize(LONGEST + more, 0);
        let length = (LONGEST + more - 14) as u16;
        frame[16..18].copy_from_slice(&length.to_be_bytes());
        for (sum, covered) in [(24, 14..34), (36, 34..frame.len())] {
            frame[sum..sum + 2].fill(0);
            let value = checksum(&frame[covered]);
            frame[sum..sum + 2].copy_from_slice(&value);
        }
        frame
    };
    let mut here = host(HERE);
    assert_eq!(receive(&mut here, &longer(0), 0)[0].len(), LONGEST);
    assert!(receive(&mut here, &longer(2), 0).is_empty());
}

#[test]
fn no_packet_goes_to_an_address_that_is_no_other_host() {
    let mut here = host(HERE);
    for to in [
        HERE,
        Ipv4Addr::new(10, 0, 0, 0),
        Ipv4Addr::new(10, 0, 0, 255),
        Ipv4Addr::BROADCAST,
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::new(0, 1, 2, 3),
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(224, 0, 0, 1),
        Ipv4Addr::new(240, 0, 0, 1),
        // This is an address on the same network, but not for this code.
        Ipv4Addr::new(169, 254, 12, 34),
    ] {
        let refused = here.send(0, to, &echo_message(1, &[]), 0, &mut |_| {
            panic!("it was sent")
        });
        assert_eq!(refused, Err(Failure::Unreachable), "{to}");
    }
}

#[test]
fn a_host_needs_an_address_of_its_own() {
    let with = |address, prefix, router| {
        let settings = Settings {
            address,
            prefix,
            router,
        };
        let mut neighbours = Neighbours::EMPTY;
        Host::new(card(HERE), settings, &mut neighbours).is_some()
    };
    let [first, last] = [0, 255].map(|end| Ipv4Addr::new(10, 0, 0, end));
    assert!(with(HERE, 24, None));
    assert!(
        with(last, 23, None),
        "in a larger network it is one of many"
    );
    assert!(
        with(first, 31, Some(HERE)),
        "two hosts need no address for all"
    );
    assert!(with(HERE, 32, Some(ROUTER)), "as some networks have it");
    for (address, prefix, router) in [
        (HERE, 33, None),
        (first, 24, None),
        (last, 24, None),
        (Ipv4Addr::BROADCAST, 24, None),
        (Ipv4Addr::LOCALHOST, 24, None),
        (Ipv4Addr::new(224, 0, 0, 1), 24, None),
        (Ipv4Addr::new(169, 254, 5, 6), 16, None),
        (HERE, 24, Some(HERE)),
        (HERE, 24, Some(last)),
        (HERE, 24, Some(Ipv4Addr::BROADCAST)),
    ] {
        assert!(
            !with(address, prefix, router),
            "{address}/{prefix} {router:?}"
        );
    }
}

/// An address on the network of `HERE`.
fn near(number: usize) -> Ipv4Addr {
    Ipv4Addr::new(10, 0, 0, 100 + number as u8)
}

/// Ping this address for a client that has few others.
fn ping_near(host: &mut Host, number: usize, now: u64) -> Frames {
    ping_as((number / EACH) as u64, host, near(number), 1, now)
}

/// As many as the host remembers if it does not know the router.
const OTHERS: usize = NEIGHBOURS - 1;

#[test]
fn a_new_neighbour_takes_the_place_of_the_oldest() {
    let mut here = host(HERE);
    for number in 0..=OTHERS {
        let now = number as u64 * SECOND;
        ping(&mut here, near(number), 0, now);
        receive(&mut here, &answer(near(number)), now);
    }
    let now = 50 * SECOND;
    for number in 1..=OTHERS {
        let frames = ping(&mut here, near(number), 1, now);
        assert_eq!(read_ping(&frames[0]).0, card(near(number)));
    }
    assert_eq!(read_arp(&ping(&mut here, near(0), 1, now)[0]).to.1, near(0));
}

/// A client that sends to many addresses only hurts itself, whether or not
/// they answer.
#[test]
fn a_client_waits_for_few_neighbours_at_a_time() {
    for answered in [false, true] {
        let mut here = host(HERE);
        let mut asks = |owner, number, now| {
            let asked = !ping_as(owner, &mut here, near(number), 1, now).is_empty();
            if asked && answered {
                receive(&mut here, &answer(near(number)), now);
            }
            asked
        };
        for number in 0..20 {
            assert_eq!(asks(7, number, number as u64), number < EACH);
        }
        for number in 20..20 + EACH {
            assert!(asks(8, number, SECOND - 1));
        }
        // A place that is in use for a second can be given to someone else. Those
        // who are silent are asked twice more.
        let later = if answered { SECOND } else { 3 * SECOND };
        let mut frames = 0;
        for now in [SECOND, 2 * SECOND] {
            frames += tick(&mut here, now).len();
        }
        assert_eq!(frames > 0, !answered);
        assert!(!ping_as(7, &mut here, near(10), 1, later).is_empty());
    }
}

/// Whoever was refused because of its own limit hears when to try again.
#[test]
fn a_client_hears_when_it_may_ask_for_more_neighbours() {
    let mut here = host(HERE);
    for number in 0..EACH {
        let now = 10 * number as u64;
        assert_eq!(ping(&mut here, near(number), 1, now).len(), 1);
        receive(&mut here, &answer(near(number)), now);
    }
    here.has_room();
    let first = near(EACH);
    assert!(ping(&mut here, first, 1, 100).is_empty());
    let due = here.tick(100, &mut |_| {}).unwrap();
    assert_eq!(due, SECOND);
    assert!(!here.has_room());
    tick(&mut here, due);
    assert!(here.has_room());
    assert_eq!(ping(&mut here, first, 1, due).len(), 1);
}

/// Without the router nobody reaches anything outside of the network.
#[test]
fn there_is_always_a_place_for_the_router() {
    let mut here = host(HERE);
    let fill = |here: &mut Host, now| {
        let asked = (0..NEIGHBOURS + 5).filter(|number| !ping_near(here, *number, now).is_empty());
        asked.count()
    };
    assert_eq!(fill(&mut here, 0), OTHERS);
    assert_eq!(read_arp(&ping_as(99, &mut here, FAR, 1, 0)[0]).to.1, ROUTER);
    receive(&mut here, &answer(ROUTER), 0);
    // It keeps its place, however many others want one.
    for second in 0..50 {
        let now = second * SECOND;
        fill(&mut here, now);
        tick(&mut here, now);
        assert_eq!(
            read_ping(&ping_as(99, &mut here, FAR, 2, now)[0]).0,
            card(ROUTER)
        );
    }
}

/// More hosts than this one can remember must not make it ask any of them more
/// often than once a second, whether they answer or not.
#[test]
fn nobody_is_asked_twice_within_a_second() {
    for answers in [false, true] {
        let mut here = host(HERE);
        let mut last = [None; NEIGHBOURS + 5];
        let last_length = last.len();
        let mut count = |frame: &[u8], now| {
            let (_, packet) = Ethernet::read(frame)?;
            let asked = Arp::read(packet)?;
            let number = usize::from(asked.to.1.octets()[3] - 100);
            let before = last[number].replace(now);
            assert!(before.is_none_or(|before| before + SECOND <= now));
            Some(number)
        };
        for step in 0..5000 {
            let now = step * SECOND / 100;
            let number = step as usize % last_length;
            for frame in ping_near(&mut here, number, now) {
                if count(&frame, now).is_some() && answers {
                    receive(&mut here, &answer(near(number)), now);
                }
            }
            for frame in tick(&mut here, now) {
                count(&frame, now);
            }
        }
        assert!(last.iter().all(Option::is_some), "everyone gets a turn");
    }
}

/// What is due is sent by `tick` alone, however much it is.
#[test]
fn an_arriving_frame_causes_at_most_one_other() {
    let mut here = host(HERE);
    for number in 0..OTHERS {
        ping_near(&mut here, number, 0);
    }
    let later = 2 * SECOND;
    let question = arp(false, (card(THERE), THERE), (Hardware([0; 6]), HERE));
    for frame in [
        question,
        arriving(card(HERE), near(0), HERE),
        answer(near(0)),
    ] {
        assert!(receive(&mut here, &frame, later).len() <= 1);
    }
    assert_eq!(tick(&mut here, later).len(), OTHERS - 1);
}

/// While one packet waits, no other takes its place. The next one after that
/// begins with a question of its own.
#[test]
fn a_packet_after_the_last_question_asks_anew() {
    let mut here = host(HERE);
    let mut questions = 0;
    for tenth in 0..95 {
        // A program looks at its clock again before each step, so what was not
        // yet due at the first step can be due at the second.
        let now = tenth * SECOND / 10;
        let mut frames = ping(&mut here, THERE, tenth as u16, now.saturating_sub(100));
        frames.extend(tick(&mut here, now));
        questions += frames.len();
        assert!(frames.len() <= 1);
    }
    assert_eq!(questions, 10, "one each second");
    // A packet waits for three questions, and the next one is sent a tenth of a
    // second after that. So 0, 31 and 62 were given up.
    let waited = receive(&mut here, &answer(THERE), 95 * SECOND / 10);
    assert_eq!(read_ping(&waited[0]).2, 93);
}

/// Whoever is silent keeps its place for three questions, and then others can
/// have it.
#[test]
fn a_silent_neighbour_leaves_when_nobody_wants_it() {
    let mut here = host(HERE);
    for number in 0..OTHERS {
        assert_eq!(ping_near(&mut here, number, 0).len(), 1);
    }
    let next = |here: &mut Host, now| ping_as(99, here, near(OTHERS), 1, now);
    for now in [0, SECOND, 2 * SECOND, 3 * SECOND - 1] {
        tick(&mut here, now);
        assert!(next(&mut here, now).is_empty());
    }
    assert_eq!(next(&mut here, 3 * SECOND).len(), 1);
}

/// Whoever was refused hears when to try again, whatever makes the room.
#[test]
fn a_refused_packet_is_taken_once_there_is_room() {
    let send_as = |owner, here: &mut Host, to, now| {
        here.send(owner, to, &echo_message(1, &[]), now, &mut |_| {})
    };
    let send = |here: &mut Host, to, now| send_as(0, here, to, now);
    // The card gets known.
    let mut here = host(HERE);
    assert_eq!(send(&mut here, THERE, 0), Ok(()));
    assert_eq!(send(&mut here, THERE, 0), Err(Failure::Again));
    assert!(!here.has_room());
    receive(&mut here, &answer(THERE), 0);
    assert!(here.has_room() && !here.has_room());
    assert_eq!(send(&mut here, THERE, 0), Ok(()));

    // The neighbour never answers. The last question gets as long as the
    // others before the packet that waits is dropped.
    let mut here = host(HERE);
    assert_eq!(send(&mut here, THERE, 0), Ok(()));
    for tenth in 1..30 {
        tick(&mut here, tenth * SECOND / 10);
        assert!(!here.has_room());
        assert_eq!(
            send(&mut here, THERE, tenth * SECOND / 10),
            Err(Failure::Again)
        );
    }
    assert!(tick(&mut here, 3 * SECOND).is_empty());
    assert!(here.has_room());
    assert_eq!(send(&mut here, THERE, 3 * SECOND), Ok(()));

    // It does not matter whether a packet or the timer finds out that a place
    // is free.
    let mut here = host(HERE);
    assert_eq!(send(&mut here, THERE, 0), Ok(()));
    for asked in 1..3 {
        tick(&mut here, asked * SECOND);
    }
    assert_eq!(send(&mut here, THERE, 3 * SECOND - 1), Err(Failure::Again));
    assert!(!here.has_room());
    assert_eq!(send(&mut here, near(1), 3 * SECOND), Ok(()));
    assert!(here.has_room());

    // All places are taken by neighbours that have just answered. One of them
    // can go long before it would be forgotten.
    let mut here = host(HERE);
    for number in 0..OTHERS {
        let sent = send_as(
            (number / EACH) as u64,
            &mut here,
            near(number),
            number as u64,
        );
        assert_eq!(sent, Ok(()));
        receive(&mut here, &answer(near(number)), number as u64);
    }
    here.has_room();
    let last = near(OTHERS);
    assert_eq!(send_as(99, &mut here, last, 100), Err(Failure::Again));
    let due = here.tick(100, &mut |_| {}).unwrap();
    assert!(!here.has_room());
    assert_eq!(due, SECOND, "when the first of them can go");
    tick(&mut here, due);
    assert!(here.has_room());
    assert_eq!(send_as(99, &mut here, last, due), Ok(()));
}

/// It must not matter whether the answer or the timer is handled first.
#[test]
fn an_answer_after_the_host_has_given_up_does_not_count() {
    for tick_first in [false, true] {
        for (late, frames) in [(0, 1), (1, 0)] {
            let mut here = host(HERE);
            ping(&mut here, THERE, 1, 0);
            for asked in 1..3 {
                tick(&mut here, asked * SECOND);
            }
            let now = 3 * SECOND - 1 + late;
            if tick_first {
                assert!(tick(&mut here, now).is_empty());
            }
            assert_eq!(receive(&mut here, &answer(THERE), now).len(), frames);
        }
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % limit
    }
}

/// Two hosts on a network that loses, repeats, delays and damages frames.
#[test]
fn pings_get_through_a_bad_network() {
    let mut random = Random(0x4b65_7374);
    let mut hosts = [host(HERE), host(THERE)];
    let mut cable: VecDeque<(usize, Vec<u8>)> = VecDeque::new();
    let data: Vec<u8> = (0..1000).map(|at| at as u8).collect();
    let (mut now, mut answered) = (0, 0);
    for number in 0..2000_u16 {
        let data = &data[..random.below(1000) as usize];
        let mut tries = 0;
        'answered: loop {
            tries += 1;
            assert!(tries < 100, "ping {number} never got through");
            let mut arrive =
                |to: usize, frame: &Frame| cable.push_back((to, frame.bytes().to_vec()));
            let ping = echo_message(number, data);
            // Another one may still wait for the card.
            let _ = hosts[0].send(0, THERE, &ping, now, &mut |frame| arrive(1, frame));
            while let Some((to, mut frame)) = cable.pop_front() {
                match random.below(10) {
                    0 | 1 => continue,
                    2 => cable.push_back((to, frame.clone())),
                    3 => {
                        cable.push_back((to, frame));
                        continue;
                    }
                    4 => {
                        // Only what a checksum covers. ARP has none.
                        if frame[12..14] == Ethernet::IPV4.to_be_bytes() {
                            let end = 14 + usize::from(u16::from_be_bytes([frame[16], frame[17]]));
                            let bit = 14 * 8 + random.below((end as u64 - 14) * 8) as usize;
                            frame[bit / 8] ^= 1 << (bit % 8);
                        }
                    }
                    _ => {}
                }
                now += 1000;
                let mut replies = Vec::new();
                let answer = hosts[to].receive(&frame, now, &mut |frame: &Frame| {
                    replies.push(frame.bytes().to_vec());
                });
                assert!(replies.len() <= 1, "one frame causes at most one");
                cable.extend(replies.into_iter().map(|frame| (1 - to, frame)));
                if let Some(Arrived { from, message, .. }) = answer {
                    assert_eq!((to, from), (0, THERE));
                    let Message::Echo(echo) = message else {
                        panic!("only pings were sent")
                    };
                    // An older answer can still arrive.
                    if echo.number == number {
                        assert_eq!(echo.data, data);
                        answered += 1;
                        break 'answered;
                    }
                }
            }
            now += SECOND;
            for (from, host) in hosts.iter_mut().enumerate() {
                cable.extend(tick(host, now).into_iter().map(|frame| (1 - from, frame)));
            }
        }
    }
    assert_eq!(answered, 2000);
}

/// Whoever pings from addresses that nobody has must not use up the places for
/// neighbours, nor push out a packet that waits for the router.
#[test]
fn strangers_cannot_fill_the_table() {
    let mut here = host(HERE);
    ping(&mut here, FAR, 1, 0);
    for number in 0..100 {
        let frame = arriving(card(HERE), near(number), HERE);
        assert_eq!(receive(&mut here, &frame, 0).len(), 1);
        let far = Ipv4Addr::new(192, 0, 2, number as u8 + 10);
        assert!(receive(&mut here, &arriving(card(HERE), far, HERE), 0).is_empty());
    }
    assert_eq!(here.neighbours.iter().flatten().count(), 1);
    let waited = receive(&mut here, &answer(ROUTER), 0);
    assert_eq!(read_ping(&waited[0]), (card(ROUTER), FAR, 1));
}

/// Whatever arrives, a host neither fails nor sends more than it received.
#[test]
fn hostile_frames_do_no_harm() {
    let mut random = Random(0x6b65_7374);
    let mut here = host(HERE);
    let good = [
        arriving(card(HERE), THERE, HERE),
        answer(THERE),
        arp(false, (card(THERE), THERE), (card(HERE), HERE)),
        arriving_message(&DATAGRAM, card(HERE), THERE, HERE),
        arriving_message(&Message::Tcp(SYN), card(HERE), THERE, HERE),
    ];
    for now in 0..200_000 {
        let mut frame = good[random.below(5) as usize].clone();
        for _ in 0..random.below(4) {
            let at = random.below(frame.len() as u64) as usize;
            frame[at] = random.below(256) as u8;
        }
        match random.below(4) {
            0 => frame.truncate(random.below(frame.len() as u64 + 1) as usize),
            1 => frame.resize(random.below(3000) as usize, 0xff),
            _ => {}
        }
        assert!(receive(&mut here, &frame, now * 1_000_000).len() <= 1);
    }
}
