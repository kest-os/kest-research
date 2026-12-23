use super::*;
use std::vec::Vec;
use std::{format, vec};

/// The name server BIND 9.20 gave these answers to the questions of this code.
const PAGE: &str = "000085800001000400010001047061676504746573740000010001c00c0005\
    00010000003c000b037777770473697465c011c027000500010000003c000704686f7374c02bc0\
    3e000100010000003c00040a000265c03e000100010000003c00040a000264c011000200010000\
    003c0005026e73c011c071000100010000003c00040a000203";
/// Asked for as `PLAIN.test`.
const PLAIN: &str = "00008580000100010001000105504c41494e0474657374000001000105706c\
    61696ec012000100010000003c00040a000207c012000200010000003c0005026e73c012c03e00\
    0100010000003c00040a000203";
/// It only has an IPv6 address.
const SIX: &str = "0000858000010000000100000373697804746573740000010001c0100006000\
    10000003c0020026e73c01004726f6f74c010000000010000003c0000003c0000003c0000003c";
const MANY: &str = "000085800001000a00010001046d616e7904746573740000010001c00c00010\
    0010000003c00040a00030ac00c000100010000003c00040a000309c00c000100010000003c000\
    40a000306c00c000100010000003c00040a000304c00c000100010000003c00040a000303c00c0\
    00100010000003c00040a000301c00c000100010000003c00040a000305c00c000100010000003\
    c00040a000302c00c000100010000003c00040a000307c00c000100010000003c00040a000308c\
    011000200010000003c0005026e73c011c0c7000100010000003c00040a000203";
/// It stands for a name that does not exist.
const LOST: &str = "000085830001000100010000046c6f737404746573740000010001c00c00050\
    0010000003c0009066e6f626f6479c011c011000600010000003c0020026e73c01104726f6f74c\
    011000000010000003c0000003c0000003c0000003c";
/// It stands for a name that stands for it.
const ROUND: &str = "00008582000100020000000005726f756e6404746573740000010001c00c00\
    0500010000003c00070474726970c012c028000500010000003c0002c00c";
/// This server cannot reach any other.
const OUTSIDE: &str = "000081820001000000000000076f757473696465076578616d706c65000\
    0010001";

fn bytes(hex: &str) -> Vec<u8> {
    let digit = |byte: &u8| (*byte as char).to_digit(16).unwrap() as u8;
    let pairs = hex.as_bytes().chunks(2);
    pairs.map(|it| digit(&it[0]) << 4 | digit(&it[1])).collect()
}

fn name(text: &str) -> Name {
    Name::new(text).unwrap()
}

fn read(asked: &str, answer: &[u8]) -> Result<Vec<Ipv4Addr>> {
    read_answer(&name(asked), answer).map(|addresses| addresses.to_vec())
}

fn host(last: u8) -> Ipv4Addr {
    Ipv4Addr::new(10, 0, 2, last)
}

/// An answer to the question for `page.test` with these records. Each has a name,
/// what it says and its data.
fn answer(records: &[(&[u8], [u8; 4], &[u8])]) -> Vec<u8> {
    let mut answer = vec![0, 0, 0x81, 0x80, 0, 1, 0, records.len() as u8, 0, 0, 0, 0];
    answer.extend(b"\x04page\x04test\0\0\x01\0\x01");
    for (name, says, data) in records {
        answer.extend(*name);
        answer.extend(says);
        answer.extend([0, 0, 0, 60, 0, data.len() as u8]);
        answer.extend(*data);
    }
    answer
}

/// The place of the question.
const ASKED: &[u8] = &[0xc0, 12];
/// 10.0.2.9
const NINE: &[u8] = &[10, 0, 2, 9];

#[test]
fn a_question_has_the_format_that_servers_know() {
    let expected = b"\0\x1b\0\0\x01\0\0\x01\0\0\0\0\0\0\x04page\x04test\0\0\x01\0\x01";
    assert_eq!(Question::new(&name("Page.Test.")).bytes(), expected);
}

#[test]
fn only_names_that_a_machine_can_have_are_asked_for() {
    for good in ["a", "a.b", "a.", "x_1-y.example", "10.0.2.3"] {
        assert!(Name::new(good).is_some(), "{good}");
    }
    for bad in ["", ".", "a..b", ".a", "a b", "a/b", "ä.example", "a\0"] {
        assert!(Name::new(bad).is_none(), "{bad}");
    }
}

#[test]
fn a_name_is_no_longer_than_its_format_allows() {
    let long = "a".repeat(63);
    assert!(Name::new(&long).is_some());
    assert!(Name::new(&format!("{long}a")).is_none());
    // With the length of each part and the end, these are 255 bytes.
    let longest = format!("{long}.{long}.{long}.{}", "a".repeat(61));
    assert_eq!(Question::new(&name(&longest)).bytes().len(), 273);
    assert!(Name::new(&format!("{longest}a")).is_none());
}

#[test]
fn the_answers_of_another_server_are_understood() {
    assert_eq!(
        read("page.test", &bytes(PAGE)),
        Ok(vec![host(101), host(100)])
    );
    assert_eq!(read("plain.test", &bytes(PLAIN)), Ok(vec![host(7)]));
    assert_eq!(read("six.test", &bytes(SIX)), Err(Failure::NoAddress));
    assert_eq!(read("lost.test", &bytes(LOST)), Err(Failure::NoSuchName));
    assert_eq!(read("round.test", &bytes(ROUND)), Err(Failure::Server(2)));
    let refused = read("outside.example", &bytes(OUTSIDE));
    assert_eq!(refused, Err(Failure::Server(2)));
}

#[test]
fn the_first_of_many_addresses_are_kept() {
    let expected = [10, 9, 6, 4, 3, 1, 5, 2].map(|last| Ipv4Addr::new(10, 0, 3, last));
    assert_eq!(read("many.test", &bytes(MANY)), Ok(expected.to_vec()));
}

#[test]
fn an_answer_to_something_else_is_refused() {
    let good = bytes(PLAIN);
    // Its number, the question again, another purpose, two questions, another
    // name, another type and another class.
    let changes = [
        (1, 1),
        (2, 0x05),
        (2, 0x8d),
        (5, 2),
        (13, b'q'),
        (25, 28),
        (27, 3),
    ];
    for (place, value) in changes {
        let mut answer = good.clone();
        answer[place] = value;
        let read = read("plain.test", &answer);
        assert_eq!(read, Err(Failure::Damaged), "{place}");
    }
}

#[test]
fn a_server_can_refuse_without_the_question() {
    let refusal = [0, 0, 0x80, 0x05, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(read("a", &refusal), Err(Failure::Server(5)));
    // But not deny that a name exists.
    let denial = [0, 0, 0x80, 0x03, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(read("a", &denial), Err(Failure::Damaged));
}

#[test]
fn an_answer_that_was_cut_is_refused() {
    let mut answer = bytes(PLAIN);
    answer[2] |= 0x02;
    assert_eq!(read("plain.test", &answer), Err(Failure::TooLong));
    // Without saying so.
    for (asked, whole) in [("page.test", PAGE), ("plain.test", PLAIN)] {
        let whole = bytes(whole);
        // The records after the answer are not read.
        let end = whole.len() - 33;
        assert!(read(asked, &whole[..end]).is_ok());
        for end in 0..end {
            assert_eq!(read(asked, &whole[..end]), Err(Failure::Damaged), "{end}");
        }
    }
}

#[test]
fn aliases_are_followed_in_any_order() {
    let answer = answer(&[
        (b"\x01b\0", ADDRESS, NINE),
        (b"\x01a\0", ALIAS, b"\x01B\0"),
        (ASKED, ALIAS, b"\x01A\0"),
    ]);
    assert_eq!(read("page.test", &answer), Ok(vec![host(9)]));
}

#[test]
fn what_an_answer_says_about_other_names_does_not_count() {
    let other = (&b"\x01b\0"[..], ADDRESS, NINE);
    let text = (ASKED, [0, 16, 0, 1], NINE);
    let other_class = (ASKED, [0, 1, 0, 3], NINE);
    let nothing = read("page.test", &answer(&[other, text, other_class]));
    assert_eq!(nothing, Err(Failure::NoAddress));
}

/// The flags are those of BIND, with and without recursion.
#[test]
fn only_a_server_that_can_know_denies_an_address() {
    let alias = [(ASKED, ALIAS, &b"\x01a\0"[..])];
    let cases = [
        // It asks others.
        ([0x81, 0x80], &[][..], Failure::NoAddress),
        ([0x81, 0x80], &alias, Failure::NoAddress),
        // It decides about the name itself, but not about the one that it leads to.
        ([0x85, 0], &[], Failure::NoAddress),
        ([0x85, 0], &alias, Failure::Unknown),
        // Others decide, and it does not ask them.
        ([0x81, 0], &[], Failure::Unknown),
    ];
    for (flags, records, expected) in cases {
        let mut answer = answer(records);
        answer[2..4].copy_from_slice(&flags);
        assert_eq!(read("page.test", &answer), Err(expected), "{flags:?}");
    }
}

#[test]
fn a_circle_of_aliases_ends() {
    let circle = [(ASKED, ALIAS, ASKED)];
    assert_eq!(read("page.test", &answer(&circle)), Err(Failure::Damaged));
    // Names that stand for the next one, and the last one has the address.
    for (aliases, result) in [(16, Ok(vec![host(9)])), (17, Err(Failure::Damaged))] {
        let names: Vec<_> = (0..=aliases).map(|it| [1, b'a' + it as u8, 0]).collect();
        let mut records = vec![(ASKED, ALIAS, &names[1][..])];
        for pair in names[1..].windows(2) {
            records.push((&pair[0], ALIAS, &pair[1]));
        }
        records.push((&names[aliases], ADDRESS, NINE));
        assert_eq!(read("page.test", &answer(&records)), result, "{aliases}");
    }
}

#[test]
fn records_with_the_wrong_length_are_refused() {
    let records: [(&[u8], [u8; 4], &[u8]); 5] = [
        (ASKED, ADDRESS, &[10, 0, 2]),
        (ASKED, ADDRESS, &[10, 0, 2, 9, 9]),
        (ASKED, ALIAS, b"\x01a\0\0"),
        // It ends in the next record.
        (ASKED, ALIAS, b"\x01"),
        (ASKED, ALIAS, b""),
    ];
    for (number, record) in records.into_iter().enumerate() {
        let answer = answer(&[record, (ASKED, ADDRESS, NINE)]);
        assert_eq!(
            read("page.test", &answer),
            Err(Failure::Damaged),
            "{number}"
        );
    }
}

#[test]
fn a_name_that_leads_nowhere_is_refused() {
    // The first record begins at 27, so these lead to themselves, forward, behind
    // the end, and to themselves after a part. The last two begin with something
    // that is neither a part nor a place.
    let names: [&[u8]; 6] = [
        &[0xc0, 27],
        &[0xc0, 40],
        &[0xff, 0xff],
        &[1, b'a', 0xc0, 27],
        &[0x40, 0],
        &[0x80, 0],
    ];
    for name in names {
        let answer = answer(&[(name, ADDRESS, NINE)]);
        assert_eq!(
            read("page.test", &answer),
            Err(Failure::Damaged),
            "{name:?}"
        );
    }
}

#[test]
fn a_name_that_grows_with_every_place_is_refused() {
    // Each place adds a part and leads to the place before, up to 300 bytes.
    let part = [&[59][..], &[b'a'; 59]].concat();
    let mut message = [&part[..], &[0]].concat();
    let mut before = 0;
    for _ in 0..4 {
        let place = message.len();
        message.extend(&part);
        message.extend([0xc0 | (before >> 8) as u8, before as u8]);
        before = place;
    }
    let read = |place| {
        let mut reader = Reader {
            message: &message,
            place,
        };
        reader.name().map(|name| (name.length, reader.place))
    };
    assert_eq!(read(before - 62), Ok((241, before)));
    assert_eq!(read(before), Err(Failure::Damaged));
}

/// Whatever arrives, reading it ends, and without a panic.
#[test]
fn hostile_answers_do_no_harm() {
    let mut random = kest::testing::Random(0x4b657374);
    let mut found = 0;
    for _ in 0..200_000 {
        let mut answer = bytes([PAGE, PLAIN, ROUND, MANY][random.below(4)]);
        for _ in 0..random.below(4) {
            let place = random.below(answer.len());
            // Small numbers and places are the most interesting ones.
            answer[place] = [random.number() as u8, 0xc0, 12, 0, 1][random.below(5)];
        }
        answer.truncate(random.below(4 * answer.len()));
        found += u32::from(read("page.test", &answer).is_ok());
    }
    assert!(found > 1000, "{found}");
}
