use super::*;
use std::string::String;

/// Print a text that arrives in parts of this length.
fn printed(text: &[u8], length: usize) -> String {
    let (mut printed, mut parts) = (String::new(), text.chunks(length));
    let read = |room: &mut [u8]| {
        let part = parts.next().unwrap_or(&[]);
        room[..part.len()].copy_from_slice(part);
        Ok::<_, ()>(part.len())
    };
    copy(read, |text| printed.push_str(text)).unwrap();
    printed
}

#[test]
fn a_text_arrives_unchanged_in_parts_of_any_length() {
    let text = "Aé€😀\n\tz\n";
    for length in 1..=text.len() {
        assert_eq!(printed(text.as_bytes(), length), text, "{length}");
    }
}

#[test]
fn what_a_terminal_obeys_is_not_printed() {
    let cases: [(&[u8], &str); 5] = [
        (b"a\x1b[2Jb\n", "a\u{fffd}[2Jb\n"),
        (b"a\x07\x08\x7fb\n", "a\u{fffd}\u{fffd}\u{fffd}b\n"),
        // It means the same as the one above, but takes two bytes.
        ("a\u{9b}2Jb\n".as_bytes(), "a\u{fffd}2Jb\n"),
        (b"one\r\ntwo\r\n", "one\ntwo\n"),
        (b"\r\x1b\r\n", "\u{fffd}\n"),
    ];
    for (text, expected) in cases {
        for length in 1..=text.len() {
            assert_eq!(printed(text, length), expected, "{text:?} {length}");
        }
    }
}

#[test]
fn what_is_not_utf_8_is_replaced() {
    for length in 1..=5 {
        assert_eq!(
            printed(b"a\xffb\xe2\x82c\n", length),
            "a\u{fffd}b\u{fffd}c\n"
        );
    }
}

#[test]
fn what_is_printed_next_begins_on_its_own_line() {
    let cases: [(&[u8], &str); 5] = [
        (b"", ""),
        (b"a", "a\n"),
        (b"a\n", "a\n"),
        (b"a\n\r", "a\n"),
        // Half a character.
        (b"a\n\xc3", "a\n\u{fffd}\n"),
    ];
    for (text, expected) in cases {
        for length in 1..=3 {
            assert_eq!(printed(text, length), expected, "{text:?} {length}");
        }
    }
    let mut printed = String::new();
    let mut parts = [Ok(1), Err("gone")].into_iter();
    let read = |room: &mut [u8]| {
        room[0] = b'a';
        parts.next().unwrap()
    };
    assert_eq!(copy(read, |text| printed.push_str(text)), Err("gone"));
    assert_eq!(printed, "a\n");
}
