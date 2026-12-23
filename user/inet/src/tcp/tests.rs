use super::*;
use core::net::Ipv4Addr;
use std::boxed::Box;
use std::vec;
use std::vec::Vec;

const PORT: u16 = 50_000;
const THERE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 80);
/// The numbers of both sides start again soon after the beginning.
const OURS: u32 = u32::MAX - 700;
const THEIRS: u32 = u32::MAX - 300;

/// A segment from the other side, which these tests write by hand.
fn segment(sequence: u32, ack: u32, data: &[u8]) -> Segment<'_> {
    Segment {
        from: THERE.port(),
        to: PORT,
        sequence,
        ack: Some(ack),
        syn: false,
        fin: false,
        reset: false,
        window: 60_000,
        longest: None,
        data,
    }
}

/// What one segment says. The rest is the same in all of them.
#[derive(Debug, Eq, PartialEq)]
struct Sent {
    /// Its number and the one that it expects, both counted from the beginning.
    sequence: u32,
    ack: Option<u32>,
    flags: &'static str,
    window: u16,
    data: Vec<u8>,
}

/// Everything that a connection wants to send now.
fn sent(stream: &mut Stream, now: u64) -> Vec<Sent> {
    let mut all = Vec::new();
    while let Some((to, segment)) = stream.next(now) {
        assert_eq!((to, segment.from, segment.to), (THERE, PORT, THERE.port()));
        assert_eq!(segment.longest, segment.syn.then_some(1460));
        all.push(Sent {
            sequence: segment.sequence.wrapping_sub(OURS),
            ack: segment.ack.map(|ack| ack.wrapping_sub(THEIRS)),
            flags: match (segment.syn, segment.fin, segment.reset) {
                (false, false, false) => "",
                (true, false, false) => "syn",
                (false, true, false) => "fin",
                (false, false, true) => "reset",
                _ => panic!("{segment:?}"),
            },
            window: segment.window,
            data: segment.data.to_vec(),
        });
        let count = segment.count();
        stream.sent(count, now);
        assert!(all.len() < 100, "it never stops");
    }
    let next = stream.due();
    assert!(next.is_none_or(|next| next > now), "it is due already");
    all
}

fn say(sequence: u32, ack: u32, flags: &'static str, data: &[u8]) -> Sent {
    Sent {
        sequence,
        ack: Some(ack),
        flags,
        window: ROOM as u16,
        data: data.to_vec(),
    }
}

/// Let a segment arrive that needs no answer to anybody else.
fn arrive(stream: &mut Stream, segment: &Segment, now: u64) {
    assert_eq!(stream.receive(segment, now), None);
}

/// A connection whose first segment was sent at time 0.
fn connecting() -> Box<Stream> {
    let mut stream = Box::new(Stream::new(PORT));
    stream.connect(THERE, OURS).unwrap();
    let first = Sent {
        ack: None,
        ..say(0, 0, "syn", b"")
    };
    assert_eq!(sent(&mut stream, 0), [first]);
    stream
}

/// The other side takes the connection.
fn taken() -> Segment<'static> {
    Segment {
        syn: true,
        longest: Some(1460),
        ..segment(THEIRS, OURS.wrapping_add(1), b"")
    }
}

/// A connection that stands since time 0.
fn connected() -> Box<Stream> {
    let mut stream = connecting();
    assert_eq!(stream.write(b""), Err(Failure::Again));
    arrive(&mut stream, &taken(), 0);
    assert_eq!(stream.write(b""), Ok(0));
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "", b"")]);
    stream
}

/// Numbers counted from the beginning, as the other side writes them.
fn from_there(sequence: u32, ack: u32, data: &[u8]) -> Segment<'_> {
    segment(THEIRS.wrapping_add(sequence), OURS.wrapping_add(ack), data)
}

fn read(stream: &mut Stream) -> Vec<u8> {
    let data = stream.received().unwrap().to_vec();
    stream.remove(data.len());
    data
}

#[test]
fn a_beginning_is_repeated_until_someone_answers() {
    let mut stream = connecting();
    let mut times = Vec::new();
    while let Some(due) = stream.due() {
        let failed = stream.tick(due);
        assert_eq!(
            failed,
            !sent(&mut stream, due).iter().any(|it| it.flags == "syn")
        );
        times.push(due / SECOND);
        assert!(due < 2 * GIVE_UP, "it never gives up");
    }
    // It waits twice as long each time, but never longer than a minute. After three
    // minutes, it gives up.
    assert_eq!(times, [1, 3, 7, 15, 31, 63, 123, 180]);
    for _ in 0..2 {
        assert_eq!(stream.write(b"x"), Err(Failure::TimedOut));
        assert_eq!(stream.received(), Err(Failure::TimedOut));
    }
}

#[test]
fn only_the_right_answer_refuses_a_connection() {
    let refusal = |sequence, ack| Segment {
        reset: true,
        syn: false,
        ..segment(sequence, ack, b"")
    };
    let mut stream = connecting();
    for other in [
        refusal(0, OURS),
        refusal(0, OURS.wrapping_add(2)),
        Segment {
            ack: None,
            ..refusal(0, 0)
        },
    ] {
        arrive(&mut stream, &other, 0);
        assert_eq!(stream.write(b""), Err(Failure::Again));
    }
    arrive(&mut stream, &refusal(0, OURS.wrapping_add(1)), 0);
    assert_eq!(stream.write(b""), Err(Failure::Refused));
    assert_eq!(stream.received(), Err(Failure::Refused));
    assert_eq!(sent(&mut stream, 0), []);
}

/// Someone there may still believe in an earlier connection.
#[test]
fn an_answer_to_something_else_is_refused() {
    let mut stream = connecting();
    for ack in [OURS, OURS.wrapping_add(2)] {
        for syn in [true, false] {
            let old = Segment {
                syn,
                ..segment(THEIRS, ack, b"")
            };
            let refusal = stream.receive(&old, 0).unwrap();
            assert_eq!((refusal.sequence, refusal.reset), (ack, true));
        }
    }
    arrive(&mut stream, &taken(), 0);
    assert_eq!(stream.write(b""), Ok(0));
}

#[test]
fn the_first_answer_can_carry_bytes() {
    let mut stream = connecting();
    let data = b"hello";
    arrive(&mut stream, &Segment { data, ..taken() }, 0);
    assert_eq!(sent(&mut stream, 0)[0].ack, Some(6));
    assert_eq!(read(&mut stream), b"hello");
}

#[test]
fn both_sides_can_begin_at_the_same_time() {
    let mut stream = connecting();
    let theirs = Segment {
        ack: None,
        ..taken()
    };
    arrive(&mut stream, &theirs, 0);
    assert_eq!(stream.write(b""), Err(Failure::Again));
    assert_eq!(sent(&mut stream, 0), [say(0, 1, "syn", b"")]);
    // The other side has said the same, so its beginning comes again.
    arrive(&mut stream, &taken(), 0);
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "", b"")]);
    arrive(&mut stream, &from_there(1, 1, b""), 0);
    assert_eq!(stream.write(b"hello"), Ok(5));
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "", b"hello")]);
}

#[test]
fn what_is_not_confirmed_is_sent_again() {
    let mut stream = connected();
    assert_eq!(stream.write(b"one"), Ok(3));
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "", b"one")]);
    assert_eq!(stream.write(b"two"), Ok(3));
    assert_eq!(sent(&mut stream, SECOND / 2), [say(4, 1, "", b"two")]);
    assert!(!stream.tick(SECOND - 1));
    assert_eq!(sent(&mut stream, SECOND - 1), []);
    assert_eq!(stream.due(), Some(SECOND));
    assert!(!stream.tick(SECOND));
    assert_eq!(sent(&mut stream, SECOND), [say(1, 1, "", b"onetwo")]);
    // It waits longer now. Everything up to the second one was confirmed.
    assert_eq!(stream.due(), Some(3 * SECOND));
    arrive(&mut stream, &from_there(1, 4, b""), 2 * SECOND);
    assert_eq!(sent(&mut stream, 2 * SECOND), []);
    assert_eq!(stream.due(), Some(4 * SECOND));
    arrive(&mut stream, &from_there(1, 7, b""), 2 * SECOND);
    assert_eq!(stream.due(), None);
    // An old confirmation changes nothing.
    arrive(&mut stream, &from_there(1, 4, b""), 2 * SECOND);
    assert_eq!(sent(&mut stream, 2 * SECOND), []);
}

/// RFC 5681: a connection may begin with this much, and has to begin again with
/// one segment after a loss.
#[test]
fn two_segments_are_on_their_way_and_one_after_a_loss() {
    let data: Vec<u8> = (0..3 * 1460).map(|at| (at / 7) as u8).collect();
    let part = |number: usize| &data[number * 1460..][..1460];
    let mut stream = connected();
    assert_eq!(stream.write(&data), Ok(ROOM));
    assert_eq!(stream.write(&data[ROOM..]), Err(Failure::Again));
    let both = [say(1, 1, "", part(0)), say(1461, 1, "", part(1))];
    assert_eq!(sent(&mut stream, 0), both);
    // Once there is room, the next one can go.
    arrive(&mut stream, &from_there(1, 1461, b""), 0);
    assert_eq!(stream.write(&data[ROOM..]), Ok(1460));
    assert_eq!(sent(&mut stream, 0), [say(2921, 1, "", part(2))]);

    let due = stream.due().unwrap();
    assert!(!stream.tick(due));
    assert_eq!(sent(&mut stream, due), [say(1461, 1, "", part(1))]);
    let due = stream.due().unwrap();
    assert!(!stream.tick(due));
    assert_eq!(sent(&mut stream, due), [say(1461, 1, "", part(1))]);
    arrive(&mut stream, &from_there(1, 2921, b""), due);
    assert_eq!(sent(&mut stream, due), [say(2921, 1, "", part(2))]);
    assert_eq!(stream.write(&data), Ok(1460));
    assert_eq!(sent(&mut stream, due), [say(4381, 1, "", part(0))]);
}

/// The other side may take only short segments. Then no more of them are on their
/// way than of long ones, although there would be room.
#[test]
fn the_other_side_decides_how_long_a_segment_is() {
    for (longest, length) in [
        (Some(100), 100),
        (Some(9000), 1460),
        (Some(28), 28),
        // No network is that bad.
        (Some(0), 28),
        // Who says nothing takes what every host has to take.
        (None, 536),
    ] {
        let mut stream = connecting();
        let taken = Segment { longest, ..taken() };
        arrive(&mut stream, &taken, 0);
        assert_eq!(stream.write(&[7; ROOM]), Ok(ROOM));
        let lengths: Vec<_> = sent(&mut stream, 0)
            .iter()
            .map(|it| it.data.len())
            .collect();
        assert_eq!(lengths, [length, length], "{longest:?}");
    }
}

/// If the beginning was lost, the standard asks for more care: one segment, and
/// three seconds until it is sent again.
#[test]
fn after_a_lost_beginning_one_segment_is_sent() {
    let mut stream = connecting();
    stream.tick(SECOND);
    assert_eq!(sent(&mut stream, SECOND).len(), 1);
    arrive(&mut stream, &taken(), 2 * SECOND);
    assert_eq!(stream.write(&[7; ROOM]), Ok(ROOM));
    let first = sent(&mut stream, 2 * SECOND);
    assert_eq!(first, [say(1, 1, "", &[7; 1460])]);
    assert_eq!(stream.due(), Some(5 * SECOND));
    arrive(&mut stream, &from_there(1, 1461, b""), 2 * SECOND);
    assert_eq!(stream.write(&[8; ROOM]), Ok(1460));
    assert_eq!(sent(&mut stream, 2 * SECOND).len(), 2);
}

/// RFC 6298, with an answer after 800 ms and then one after 1600 ms.
#[test]
fn it_waits_longer_if_answers_usually_take_longer() {
    const MS: u64 = 1_000_000;
    let mut stream = connecting();
    arrive(&mut stream, &taken(), 800 * MS);
    stream.write(b"a").unwrap();
    sent(&mut stream, 1000 * MS);
    assert_eq!(stream.due(), Some((1000 + 800 + 4 * 400) * MS));
    arrive(&mut stream, &from_there(1, 2, b""), 2600 * MS);
    stream.write(b"b").unwrap();
    sent(&mut stream, 3000 * MS);
    let expected = (7 * 800 + 1600) / 8 + 4 * ((3 * 400 + 800) / 4);
    assert_eq!(stream.due(), Some((3000 + expected) * MS));
    // Nobody knows which of two copies was confirmed, so this one teaches nothing.
    let due = stream.due().unwrap();
    stream.tick(due);
    sent(&mut stream, due);
    arrive(&mut stream, &from_there(1, 3, b""), due + 1);
    stream.write(b"c").unwrap();
    sent(&mut stream, due + 2);
    assert_eq!(stream.due(), Some(due + 2 + 2 * expected * MS));
}

#[test]
fn nothing_goes_beyond_the_room_of_the_other_side() {
    let permit = |window, ack| Segment {
        window,
        ..from_there(1, ack, b"")
    };
    let mut stream = connecting();
    let small = Segment {
        window: 1000,
        ..taken()
    };
    arrive(&mut stream, &small, 0);
    stream.write(&[7; 1500]).unwrap();
    // This is part of what waits, but much for this other side.
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "", &[7; 1000])]);
    arrive(&mut stream, &permit(0, 1001), 0);
    assert_eq!(sent(&mut stream, 0), []);
    // It asks from time to time, and goes on for as long as someone answers.
    let mut now = 0;
    for _ in 0..20 {
        now = stream.due().unwrap();
        assert!(!stream.tick(now), "it gave up");
        assert_eq!(sent(&mut stream, now), [say(1001, 1, "", &[7])]);
        arrive(&mut stream, &permit(0, 1001), now);
        assert_eq!(sent(&mut stream, now), []);
    }
    assert!(now > 2 * GIVE_UP);
    arrive(&mut stream, &permit(1000, 1001), now);
    assert_eq!(sent(&mut stream, now), [say(1001, 1, "", &[7; 500])]);
    assert_eq!(stream.due(), Some(now + SECOND), "as long as usual");
    // This is an older one that has arrived late.
    arrive(&mut stream, &permit(0, 1001), now);
    stream.write(b"more").unwrap();
    assert_eq!(sent(&mut stream, now), [say(1501, 1, "", b"more")]);
}

#[test]
fn nobody_waits_for_ever_for_someone_who_is_gone() {
    // A long time ago, it said how much room it had.
    for (window, count) in [(0, 0), (60_000, 1)] {
        let mut stream = connected();
        let there = Segment {
            window,
            ..from_there(1, 1, b"")
        };
        arrive(&mut stream, &there, 0);
        assert_eq!(sent(&mut stream, 0), []);
        let begin = 1000 * SECOND;
        stream.write(b"hello").unwrap();
        assert_eq!(sent(&mut stream, begin).len(), count);
        let mut end = 0;
        while let Some(due) = stream.due() {
            stream.tick(due);
            sent(&mut stream, due);
            end = due;
            assert!(end < begin + 2 * GIVE_UP, "it never gives up");
        }
        assert_eq!(stream.write(b""), Err(Failure::TimedOut));
        // The time counts from the first segment that was sent.
        let first = begin + if count == 0 { SECOND } else { 0 };
        assert_eq!(end, first + GIVE_UP);
    }
}

/// The end needs room like a byte. The other side drops whatever goes beyond, even
/// what it confirms.
#[test]
fn the_end_waits_until_there_is_room() {
    let permit = |window, sequence, ack, data| Segment {
        window,
        ..from_there(sequence, ack, data)
    };
    let mut stream = connected();
    arrive(&mut stream, &permit(5, 1, 1, b""), 0);
    stream.write(b"hello").unwrap();
    stream.finish().unwrap();
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "", b"hello")]);
    arrive(&mut stream, &permit(0, 1, 6, b""), 0);
    assert_eq!(sent(&mut stream, 0), []);
    // It asks for room, but does not count on it.
    let due = stream.due().unwrap();
    stream.tick(due);
    assert_eq!(sent(&mut stream, due), [say(6, 1, "fin", b"")]);
    arrive(&mut stream, &permit(0, 1, 6, b"hi"), due);
    let answer = sent(&mut stream, due);
    assert_eq!((answer[0].sequence, answer[0].ack), (6, Some(3)));
    arrive(&mut stream, &permit(1, 3, 6, b""), due);
    assert_eq!(sent(&mut stream, due)[0].flags, "fin");
}

/// The other side can take back room that it has told. Then it drops what is on its
/// way, and segments beyond the room that is left.
#[test]
fn a_confirmation_lies_within_the_room_that_is_left() {
    let mut stream = connected();
    stream.write(b"abcdef").unwrap();
    sent(&mut stream, 0);
    for (window, number) in [(0, 2), (3, 5)] {
        let less = Segment {
            window,
            ..from_there(1, 2, b"")
        };
        arrive(&mut stream, &less, 0);
        stream.input.confirm = true;
        let answer = sent(&mut stream, 0);
        assert_eq!(answer, [say(number, 1, "", b"")], "{window}");
    }
}

/// Small pieces of room would lead to many short segments.
#[test]
fn room_is_only_told_and_used_in_large_pieces() {
    let mut stream = connected();
    let full = [1; 1460];
    arrive(&mut stream, &from_there(1, 1, &full), 0);
    arrive(&mut stream, &from_there(1461, 1, &full), 0);
    let mut expected = say(1, 2921, "", b"");
    expected.window = 0;
    assert_eq!(sent(&mut stream, 0), [expected]);
    stream.remove(1459);
    assert_eq!(sent(&mut stream, 0), []);
    stream.remove(1);
    let mut expected = say(1, 2921, "", b"");
    expected.window = 1460;
    assert_eq!(sent(&mut stream, 0), [expected]);

    // The other side has less room than for a usual segment.
    let mut stream = connected();
    let little = Segment {
        window: 20,
        ..from_there(1, 1, b"")
    };
    arrive(&mut stream, &little, 0);
    stream.write(&[7; 100]).unwrap();
    assert_eq!(sent(&mut stream, 0), []);
    let due = stream.due().unwrap();
    stream.tick(due);
    assert_eq!(sent(&mut stream, due), [say(1, 1, "", &[7; 20])]);
}

#[test]
fn bytes_are_taken_once_and_in_order() {
    let mut stream = connected();
    // The second part comes first and is not kept.
    arrive(&mut stream, &from_there(4, 1, b"def"), 0);
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "", b"")]);
    assert_eq!(stream.received(), Err(Failure::Again));
    let mut said = |segment: Segment, expected: u32| {
        arrive(&mut stream, &segment, 0);
        let answer = sent(&mut stream, 0);
        assert_eq!(answer.len(), 1);
        assert_eq!(answer[0].ack, Some(expected));
    };
    said(from_there(1, 1, b"abc"), 4);
    said(from_there(1, 1, b"abc"), 4);
    said(from_there(2, 1, b"bcdef"), 7);
    said(from_there(0, 1, b""), 7);
    assert_eq!(read(&mut stream), b"abcdef");
    // No more than what this host has promised room for. The end comes after the
    // rest, so it does not count yet.
    let long = [9; ROOM + 1];
    arrive(&mut stream, &end(7, 1, &long), 0);
    assert_eq!(read(&mut stream).len(), ROOM - 6);
    assert_eq!(stream.received(), Err(Failure::Again));
}

/// Someone who does not see the connection must not be able to end it.
#[test]
fn only_the_exact_number_ends_a_connection() {
    let reset = |sequence| Segment {
        reset: true,
        ..from_there(sequence, 1, b"")
    };
    let mut stream = connected();
    arrive(&mut stream, &from_there(1, 1, b"last words"), 0);
    sent(&mut stream, 0);
    for (sequence, answers) in [(10, 0), (12, 1), (ROOM as u32, 1), (ROOM as u32 + 1, 0)] {
        arrive(&mut stream, &reset(sequence), 0);
        assert_eq!(sent(&mut stream, 0).len(), answers, "{sequence}");
        assert_eq!(stream.write(b""), Ok(0));
    }
    // The other side has forgotten the connection and begins another one. If that
    // is true, it answers this with a reset that has the right number.
    let again = Segment {
        syn: true,
        ack: None,
        ..from_there(500, 0, b"")
    };
    arrive(&mut stream, &again, 0);
    assert_eq!(sent(&mut stream, 0).len(), 1);
    // Nobody can confirm these.
    for ack in [2, 1_u32.wrapping_sub(0x1_0000)] {
        arrive(&mut stream, &from_there(11, ack, b"forged"), 0);
        assert_eq!(sent(&mut stream, 0).len(), 1);
    }
    arrive(&mut stream, &reset(11), 0);
    assert_eq!(stream.write(b""), Err(Failure::Reset));
    assert_eq!(read(&mut stream), b"last words");
    assert_eq!(stream.received(), Err(Failure::Reset));
    assert_eq!(sent(&mut stream, 0), []);
}

fn end(sequence: u32, ack: u32, data: &[u8]) -> Segment<'_> {
    Segment {
        fin: true,
        ..from_there(sequence, ack, data)
    }
}

#[test]
fn each_direction_ends_on_its_own() {
    let mut stream = connected();
    stream.write(b"question").unwrap();
    stream.finish().unwrap();
    assert_eq!(stream.write(b"more"), Err(Failure::Invalid));
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "fin", b"question")]);
    // The end is repeated like everything else.
    stream.tick(SECOND);
    assert_eq!(sent(&mut stream, SECOND), [say(1, 1, "fin", b"question")]);
    arrive(&mut stream, &from_there(1, 9, b""), SECOND);
    assert_eq!(sent(&mut stream, SECOND), []);
    stream.tick(stream.due().unwrap());
    assert_eq!(sent(&mut stream, 5 * SECOND), [say(9, 1, "fin", b"")]);
    arrive(&mut stream, &from_there(1, 10, b"ans"), 5 * SECOND);
    assert_eq!(stream.due(), None);
    assert_eq!(sent(&mut stream, 5 * SECOND).len(), 1);
    // This end comes too early.
    arrive(&mut stream, &end(6, 10, b"r"), 5 * SECOND);
    assert_eq!(read(&mut stream), b"ans");
    assert_eq!(stream.received(), Err(Failure::Again));
    arrive(&mut stream, &end(4, 10, b"wer"), 5 * SECOND);
    let answer = sent(&mut stream, 5 * SECOND);
    assert_eq!((answer[0].sequence, answer[0].ack), (10, Some(8)));
    assert_eq!(read(&mut stream), b"wer");
    assert_eq!(stream.received(), Ok(&b""[..]));
    assert_eq!(stream.received(), Ok(&b""[..]));
    // Nothing follows the end.
    arrive(&mut stream, &from_there(8, 10, b"!"), 5 * SECOND);
    assert_eq!(stream.received(), Ok(&b""[..]));
}

/// If the other side has sent everything, this stays true whatever happens then.
#[test]
fn a_stream_that_has_ended_stays_whole() {
    let mut stream = connected();
    arrive(&mut stream, &end(1, 1, b"all"), 0);
    let reset = Segment {
        reset: true,
        ..from_there(5, 1, b"")
    };
    arrive(&mut stream, &reset, 0);
    assert_eq!(stream.write(b"x"), Err(Failure::Reset));
    assert_eq!(read(&mut stream), b"all");
    assert_eq!(stream.received(), Ok(&b""[..]));
}

/// The other side does not know yet whether its end has arrived. If it asks again,
/// it needs an answer.
#[test]
fn whoever_ends_first_stays_for_a_while() {
    let mut stream = connected();
    stream.close(0);
    assert_eq!(sent(&mut stream, 0), [say(1, 1, "fin", b"")]);
    arrive(&mut stream, &from_there(1, 2, b""), 0);
    assert_eq!(stream.rests_until(), None);
    arrive(&mut stream, &end(1, 2, b""), 5 * SECOND);
    assert_eq!(sent(&mut stream, 5 * SECOND), [say(2, 2, "", b"")]);
    assert_eq!(stream.rests_until(), Some(65 * SECOND));
    arrive(&mut stream, &end(1, 2, b""), 20 * SECOND);
    assert_eq!(sent(&mut stream, 20 * SECOND), [say(2, 2, "", b"")]);
    assert_eq!(stream.rests_until(), Some(80 * SECOND));
    // Anything else that comes late does not mean that it has not arrived.
    for other in [from_there(0, 1, b"x"), end(0, 1, b""), end(9000, 1, b"")] {
        arrive(&mut stream, &other, 25 * SECOND);
        assert_eq!(sent(&mut stream, 25 * SECOND).len(), 1);
        assert_eq!(stream.rests_until(), Some(80 * SECOND));
    }
    // An old reset must not make room for a new connection too early (RFC 1337).
    let reset = Segment {
        reset: true,
        ..from_there(2, 2, b"")
    };
    arrive(&mut stream, &reset, 30 * SECOND);
    assert_eq!(stream.rests_until(), Some(80 * SECOND));
    assert_eq!(stream.due(), None);
}

#[test]
fn whoever_ends_last_leaves_at_once() {
    let mut stream = connected();
    arrive(&mut stream, &end(1, 1, b"bye"), 0);
    assert_eq!(sent(&mut stream, 0).len(), 1);
    assert_eq!(read(&mut stream), b"bye");
    // This direction still works.
    stream.write(b"bye").unwrap();
    stream.close(SECOND);
    let answer = sent(&mut stream, SECOND);
    assert_eq!((answer[0].flags, &answer[0].data[..]), ("fin", &b"bye"[..]));
    assert_eq!(stream.rests_until(), None);
    arrive(&mut stream, &from_there(5, 5, b""), 2 * SECOND);
    assert_eq!(stream.rests_until(), Some(2 * SECOND));
}

#[test]
fn both_sides_can_end_at_the_same_time() {
    let mut stream = connected();
    stream.close(0);
    sent(&mut stream, 0);
    arrive(&mut stream, &end(1, 1, b""), 0);
    assert_eq!(sent(&mut stream, 0), [say(2, 2, "", b"")]);
    assert_eq!(stream.rests_until(), None);
    arrive(&mut stream, &from_there(2, 2, b""), SECOND);
    assert_eq!(stream.rests_until(), Some(61 * SECOND));
}

/// The other side must not believe that someone has read what nobody will.
#[test]
fn unread_bytes_end_a_closed_connection_early() {
    let mut stream = connected();
    arrive(&mut stream, &from_there(1, 1, b"unread"), 0);
    stream.close(0);
    assert_eq!(
        stream.rests_until(),
        None,
        "the other side knows nothing yet"
    );
    let answer = sent(&mut stream, 0);
    assert_eq!((answer.len(), answer[0].flags), (1, "reset"));
    assert_eq!((answer[0].sequence, answer[0].ack), (1, Some(7)));
    assert_eq!(stream.rests_until(), Some(0));

    let mut stream = connected();
    stream.close(0);
    sent(&mut stream, 0);
    arrive(&mut stream, &from_there(1, 2, b"too late"), 0);
    let answer = sent(&mut stream, 0);
    assert_eq!((answer.len(), answer[0].flags), (1, "reset"));
    assert_eq!(stream.rests_until(), Some(0));

    // Before the connection stands, there is nothing to end.
    let mut stream = connecting();
    stream.close(0);
    assert_eq!(sent(&mut stream, 0), []);
    assert_eq!(stream.rests_until(), Some(0));
}

/// Nobody can keep the place of a closed connection for ever.
#[test]
fn a_closed_connection_ends_in_any_case() {
    for answers in [false, true] {
        let mut stream = connected();
        stream.write(b"last words").unwrap();
        stream.close(0);
        assert_eq!(sent(&mut stream, 0), [say(1, 1, "fin", b"last words")]);
        if answers {
            // But it never sends its own end.
            arrive(&mut stream, &from_there(1, 12, b""), 0);
        }
        let mut now = 0;
        while stream.rests_until().is_none() {
            now = stream.due().unwrap();
            stream.tick(now);
            let answer = sent(&mut stream, now);
            assert_eq!(answer[0].flags == "reset", now == 120 * SECOND);
        }
        assert_eq!(now, 120 * SECOND);
    }
}

#[test]
fn a_segment_that_could_not_be_sent_is_not_forgotten() {
    let mut stream = connected();
    stream.write(b"hello").unwrap();
    assert!(stream.next(0).is_some());
    stream.hold();
    assert_eq!(sent(&mut stream, 0), []);
    stream.release();
    assert_eq!(sent(&mut stream, 1), [say(1, 1, "", b"hello")]);
    stream.release();
    assert_eq!(sent(&mut stream, 2), [], "nothing was refused");

    // What has found a way before is not sent again.
    let mut stream = connected();
    stream.write(&[7; ROOM]).unwrap();
    assert!(stream.next(0).is_some());
    stream.sent(1460, 0);
    assert!(stream.next(0).is_some());
    stream.hold();
    stream.release();
    assert_eq!(sent(&mut stream, 1), [say(1461, 1, "", &[7; 1460])]);
}

/// If a segment has waited for a way, the other side still gets all the time to
/// confirm it.
#[test]
fn the_time_to_confirm_begins_when_a_segment_goes() {
    let mut stream = connected();
    stream.write(b"hello").unwrap();
    assert!(stream.next(0).is_some());
    stream.hold();
    stream.release();
    assert_eq!(sent(&mut stream, SECOND - 1).len(), 1);
    assert_eq!(stream.due(), Some(2 * SECOND - 1));

    let mut stream = connected();
    stream.write(b"hello").unwrap();
    let mut now = 0;
    while now < GIVE_UP - SECOND {
        assert!(stream.next(now).is_some());
        stream.hold();
        now += SECOND;
        assert!(!stream.tick(now));
        stream.release();
    }
    assert_eq!(sent(&mut stream, now).len(), 1);
    let begin = now;
    while let Some(due) = stream.due() {
        stream.tick(due);
        sent(&mut stream, due);
        now = due;
    }
    assert_eq!(now, begin + GIVE_UP);

    // But sending it again gives nobody more time, even if that had to wait.
    let mut stream = connected();
    stream.write(b"hello").unwrap();
    sent(&mut stream, 0);
    for now in 1..180 {
        assert!(!stream.tick(now * SECOND));
        if now % 50 == 0 {
            stream.release();
            sent(&mut stream, now * SECOND);
        } else if stream.next(now * SECOND).is_some() {
            stream.hold();
        }
    }
    assert!(stream.tick(GIVE_UP));
}

/// Otherwise closed connections would keep their places while nobody answers.
#[test]
fn a_reset_is_tried_only_once() {
    let mut stream = connected();
    stream.write(b"hello").unwrap();
    assert!(stream.next(0).is_some());
    stream.hold();
    arrive(&mut stream, &from_there(1, 1, b"unread"), 0);
    stream.close(0);
    // It does not wait until there is room for the other segment.
    assert!(stream.next(0).is_some_and(|(_, segment)| segment.reset));
    assert_eq!(stream.rests_until(), None);
    stream.hold();
    assert_eq!(stream.rests_until(), Some(0));
    stream.release();
    assert_eq!(sent(&mut stream, 0), []);
}

/// A packet can wait for the card of a neighbour who never answers. Then there is
/// room again every few seconds, although nothing arrives.
#[test]
fn room_alone_does_not_keep_a_connection() {
    for ways in [0, 1] {
        let mut stream = connected();
        stream.write(&[7; ROOM]).unwrap();
        let mut now = 0;
        while !stream.tick(now) {
            stream.release();
            for _ in 0..ways {
                let segment = stream.next(now).map(|(_, segment)| segment.count());
                if let Some(count) = segment {
                    stream.sent(count, now);
                }
            }
            if stream.next(now).is_some() {
                stream.hold();
            }
            now += SECOND / 2;
            assert!(now < 2 * GIVE_UP, "it goes on with {ways} ways");
        }
        assert_eq!(now, GIVE_UP);
    }
}

#[test]
fn a_request_needs_a_connection() {
    let mut stream = Box::new(Stream::new(PORT));
    assert_eq!(stream.write(b""), Err(Failure::Invalid));
    assert_eq!(stream.received(), Err(Failure::Invalid));
    assert_eq!(stream.finish(), Err(Failure::Invalid));
    assert_eq!(sent(&mut stream, 0), []);
    let mut stream = connected();
    assert_eq!(stream.connect(THERE, 0), Err(Failure::Invalid));
    let mut stream = Box::new(Stream::new(PORT));
    stream.close(0);
    assert_eq!(stream.rests_until(), Some(0));
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        // SplitMix64, whose results look random for any seed.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % limit
    }
}

/// A segment on its way, with its own copy of the data.
struct Flying {
    at: u64,
    to: usize,
    segment: Segment<'static>,
    data: Vec<u8>,
}

/// One side of a connection, and its client.
struct Side {
    stream: Box<Stream>,
    first: u32,
    text: Vec<u8>,
    written: usize,
    read: Vec<u8>,
    ended: bool,
    /// Up to which number the other side has permitted to send.
    edge: Option<u32>,
    /// The highest number that this side was told to be confirmed.
    confirmed: u32,
}

const PORTS: [u16; 2] = [1111, 2222];

fn side(number: usize, random: &mut Random) -> Side {
    let mut stream = Box::new(Stream::new(PORTS[number]));
    let there = SocketAddrV4::new(Ipv4Addr::LOCALHOST, PORTS[1 - number]);
    let first = random.below(1 << 32) as u32;
    stream.connect(there, first).unwrap();
    let length = random.below(30_000) as usize;
    Side {
        stream,
        first,
        text: (0..length).map(|_| random.below(256) as u8).collect(),
        written: 0,
        read: Vec::new(),
        ended: false,
        edge: None,
        confirmed: first,
    }
}

impl Side {
    /// Read and write a little, as a client does that is sometimes busy.
    fn act(&mut self, random: &mut Random) {
        if random.below(3) == 0 {
            return;
        }
        let rest = &self.text[self.written..];
        let piece = &rest[..rest.len().min(random.below(4000) as usize)];
        match self.stream.write(piece) {
            Ok(count) => self.written += count,
            Err(Failure::Again) => {}
            Err(Failure::Invalid) if self.written == self.text.len() => {}
            Err(failure) => panic!("{failure:?}"),
        }
        if self.written == self.text.len() {
            self.stream.finish().unwrap();
        }
        match self.stream.received() {
            Ok([]) => self.ended = true,
            Ok(bytes) => {
                let count = 1 + random.below(bytes.len() as u64) as usize;
                self.read.extend(&bytes[..count]);
                self.stream.remove(count);
            }
            Err(Failure::Again) => {}
            Err(failure) => panic!("{failure:?}"),
        }
    }

    /// Whether a segment that this side sends is right, whatever was lost.
    fn check(&self, segment: &Segment) {
        assert!(!segment.reset);
        let offset = segment.sequence.wrapping_sub(self.first);
        if segment.syn {
            assert_eq!(offset, 0);
            return;
        }
        // A number always stands for the same byte.
        let begin = offset as usize - 1;
        let end = begin + segment.data.len();
        if !segment.data.is_empty() {
            assert_eq!(segment.data, &self.text[begin..end]);
        }
        assert!(!segment.fin || end == self.text.len());
        // One byte or the end may go beyond, to ask whether there is room.
        let last = segment.sequence.wrapping_add(segment.data.len() as u32);
        let beyond = last.wrapping_sub(self.edge.unwrap()) as i32;
        assert!(beyond <= i32::from(segment.data.len() == 1), "{beyond}");
        let flight = last.wrapping_sub(self.confirmed) as i32;
        assert!(flight <= ROOM as i32, "{flight} bytes are on their way");
    }
}

/// Two copies of this code can agree on the same mistake. But they notice a
/// stream that does not arrive as it was written, whatever the network does.
#[test]
fn streams_arrive_whole_over_a_bad_network() {
    for seed in 0..300 {
        let mut random = Random(seed);
        let random = &mut random;
        let mut sides = [side(0, random), side(1, random)];
        let mut flying: Vec<Flying> = Vec::new();
        // In percent. With more, eight losses in a row would happen, and it gives up.
        let bad = 1 + random.below(10);
        let mut now = 0;
        for step in 0.. {
            assert!(step < 200_000, "seed {seed} never ends");
            for (number, side) in sides.iter_mut().enumerate() {
                side.act(random);
                assert!(!side.stream.tick(now), "seed {seed} gave up");
                let mut out = Vec::new();
                side.stream.release();
                while let Some((_, segment)) = side.stream.next(now) {
                    if random.below(50) == 0 {
                        side.stream.hold();
                        continue;
                    }
                    let count = segment.count();
                    let data = segment.data.to_vec();
                    out.push((
                        Segment {
                            data: &[],
                            ..segment
                        },
                        data,
                    ));
                    side.stream.sent(count, now);
                }
                for (segment, data) in out {
                    side.check(&Segment {
                        data: &data,
                        ..segment
                    });
                    // Lost, delivered once or more than once, late and in any order.
                    let copies = match random.below(100) {
                        lost if lost < bad => 0,
                        twice if twice < 2 * bad => 2,
                        _ => 1,
                    };
                    for _ in 0..copies {
                        let late = random.below(bad) * random.below(100_000_000);
                        flying.push(Flying {
                            at: now + 1_000_000 + late,
                            to: 1 - number,
                            segment,
                            data: data.clone(),
                        });
                    }
                }
            }
            let done = |side: &Side| side.ended && side.stream.rest.is_some();
            if sides.iter().all(done) {
                break;
            }
            now += random.below(20_000_000);
            let mut at = 0;
            while at < flying.len() {
                if flying[at].at > now {
                    at += 1;
                    continue;
                }
                let Flying {
                    to, segment, data, ..
                } = flying.swap_remove(at);
                let side = &mut sides[to];
                let ack = segment.ack.unwrap_or(side.first.wrapping_add(1));
                let edge = ack.wrapping_add(segment.window.into());
                if side.edge.is_none_or(|before| is_before(before, edge)) {
                    side.edge = Some(edge);
                }
                if is_before(side.confirmed, ack) {
                    side.confirmed = ack;
                }
                let segment = Segment {
                    data: &data,
                    ..segment
                };
                assert_eq!(side.stream.receive(&segment, now), None);
            }
        }
        let [one, two] = &sides;
        assert!(one.read == two.text && two.read == one.text, "seed {seed}");
        assert!(one.stream.last || two.stream.last);
    }
}

/// Whatever arrives, a connection neither fails to work nor sends more than one
/// segment for each that it got, besides its own data.
#[test]
fn hostile_segments_do_no_harm() {
    let mut random = Random(0x7463_7021);
    let random = &mut random;
    for _ in 0..3000 {
        let mut stream = if random.below(4) == 0 {
            connecting()
        } else {
            connected()
        };
        let mut now = 0;
        for _ in 0..60 {
            let near = |random: &mut Random| {
                let near = [0, 1, 2, 1460, 2920, 2921, 0x7fff_ffff, 0x8000_0000];
                let near = near[random.below(8) as usize];
                near + random.below(3) as u32
            };
            let data = vec![0; random.below(2000) as usize];
            let mut segment = from_there(near(random), near(random), &data);
            segment.syn = random.below(20) == 0;
            segment.fin = random.below(10) == 0;
            segment.reset = random.below(100) == 0;
            segment.window = near(random) as u16;
            segment.longest = segment.syn.then_some(near(random) as u16);
            if random.below(20) == 0 {
                segment.ack = None;
            }
            stream.receive(&segment, now);
            let _ = stream.write(&data);
            if random.below(3) == 0 {
                let count = stream.received().map_or(0, <[u8]>::len);
                stream.remove(count);
            }
            match random.below(40) {
                0 => stream.close(now),
                1 => drop(stream.finish()),
                2 => stream.hold(),
                _ => stream.release(),
            }
            now += random.below(3 * SECOND);
            stream.tick(now);
            sent(&mut stream, now);
        }
    }
}
