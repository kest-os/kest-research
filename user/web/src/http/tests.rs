use super::*;
use std::string::String;
use std::vec::Vec;
use std::{format, vec};

/// Python 3.14 gave this answer to the request of this code.
const PYTHON: &str = "HTTP/1.1 200 OK\r\nServer: BaseHTTP/0.6 Python/3.14.10\r\n\
    Date: Wed, 23 Dec 2026 13:48:22 GMT\r\nContent-Type: text/html\r\n\
    Content-Length: 17\r\nConnection: close\r\n\r\n<h1>Hi Kest</h1>\n";

/// An answer that arrives in parts of this length. After it, the connection ends.
struct Parts<'a> {
    rest: &'a [u8],
    length: usize,
}

impl Source for Parts<'_> {
    fn read(&mut self, room: &mut [u8]) -> inet::Result<usize> {
        let count = self.rest.len().min(self.length).min(room.len());
        let (part, rest) = self.rest.split_at(count);
        room[..count].copy_from_slice(part);
        self.rest = rest;
        Ok(count)
    }
}

/// Read a whole page. Returns the code, the new address and the page.
fn fetch_in(answer: &[u8], length: usize) -> Result<(u16, Option<String>, String)> {
    let mut answer = Answer::new(Parts {
        rest: answer,
        length,
    })?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let moved = answer.moved_to().map(text);
    let mut page = Vec::new();
    loop {
        // More and less than what arrives.
        let mut room = [0; 7];
        match answer.read(&mut room)? {
            0 => return Ok((answer.code(), moved, text(&page))),
            count => page.extend(&room[..count]),
        }
    }
}

/// Read the page of an answer, whose parts must not matter.
fn fetch(answer: &str) -> Result<String> {
    let whole = fetch_in(answer.as_bytes(), usize::MAX);
    for length in [1, 2, 3, 10] {
        assert_eq!(fetch_in(answer.as_bytes(), length), whole, "{length}");
    }
    whole.map(|(_, _, page)| page)
}

fn page(text: &str) -> Result<String> {
    Ok(text.into())
}

#[test]
fn an_address_names_a_server_and_a_page() {
    let address = |host, port, page| Ok(Address { host, port, page });
    let cases = [
        ("http://a.test", address("a.test", 80, "")),
        ("http://a.test/", address("a.test", 80, "/")),
        (
            "http://a.test:/b/c?d=/#e",
            address("a.test", 80, "/b/c?d=/"),
        ),
        ("http://10.0.2.2:8080?q", address("10.0.2.2", 8080, "?q")),
        ("http://a.test#/b", address("a.test", 80, "")),
        ("HTTP://A.test/B", address("A.test", 80, "/B")),
        ("https://a.test/", Err(Failure::NeedsEncryption)),
        ("Https://a.test/", Err(Failure::NeedsEncryption)),
    ];
    for (text, expected) in cases {
        assert_eq!(Address::new(text), expected, "{text}");
    }
}

#[test]
fn an_address_cannot_change_the_request() {
    let bad = [
        "",
        "a.test",
        "ftp://a.test/",
        "http://",
        "http:///a",
        "http://:80/",
        "http://a.test:0/",
        "http://a.test:65536/",
        "http://a.test:b/",
        "http://me@a.test/",
        "http://a.test\\b/",
        "http://a.test/b c",
        "http://a.test/b\r\nHost:c",
        "http://a.test/ä",
    ];
    for text in bad {
        assert_eq!(Address::new(text), Err(Failure::NotAnAddress), "{text:?}");
    }
}

#[test]
fn a_request_has_the_format_that_servers_know() {
    let cases = [
        ("http://a.test", "GET / HTTP/1.1\r\nHost: a.test\r\n"),
        ("http://a.test:80/b", "GET /b HTTP/1.1\r\nHost: a.test\r\n"),
        (
            "http://a.test:81?b",
            "GET /?b HTTP/1.1\r\nHost: a.test:81\r\n",
        ),
    ];
    for (address, begin) in cases {
        let request = Request::new(&Address::new(address).unwrap()).unwrap();
        let rest = "User-Agent: Kest\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n";
        let request = std::str::from_utf8(request.bytes()).unwrap();
        assert_eq!(request, format!("{begin}{rest}"));
    }
    let long = format!("http://a.test/{}", "b".repeat(Request::LONGEST));
    let request = Request::new(&Address::new(&long).unwrap());
    assert!(request.is_err_and(|failure| failure == Failure::NotAnAddress));
}

#[test]
fn the_answer_of_another_server_is_understood() {
    assert_eq!(fetch(PYTHON), page("<h1>Hi Kest</h1>\n"));
}

#[test]
fn a_page_ends_where_the_answer_says() {
    let cases = [
        // What follows is not part of the page.
        ("Content-Length: 3\r\n\r\nabcd", page("abc")),
        (
            "content-length:3\r\nContent-Length: 3 \r\n\r\nabc",
            page("abc"),
        ),
        ("Content-Length: 0\r\n\r\nabc", page("")),
        ("\r\nabc", page("abc")),
        // Lines may end like this too.
        ("Content-Length: 3\n\nabc", page("abc")),
        ("Content-Length: 3\r\n\r\nab", Err(Failure::CutShort)),
        // 4 GiB more.
        (
            "Content-Length: 4294967299\r\n\r\nabc",
            Err(Failure::CutShort),
        ),
        // Only one of two different lengths can be true.
        (
            "Content-Length: 3\r\nContent-Length: 4\r\n\r\nabcd",
            Err(Failure::Damaged),
        ),
        ("Content-Length: 3, 3\r\n\r\nabc", Err(Failure::Damaged)),
        ("Content-Length: +3\r\n\r\nabc", Err(Failure::Damaged)),
        ("Content-Length: -3\r\n\r\nabc", Err(Failure::Damaged)),
        ("Content-Length:\r\n\r\nabc", Err(Failure::Damaged)),
        (
            "Content-Length: 18446744073709551616\r\n\r\nabc",
            Err(Failure::Damaged),
        ),
        (
            "Content-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            Err(Failure::Damaged),
        ),
    ];
    for (rest, expected) in cases {
        let answer = format!("HTTP/1.1 200 OK\r\n{rest}");
        assert_eq!(fetch(&answer), expected, "{rest:?}");
    }
}

#[test]
fn a_page_can_come_in_pieces() {
    let cases = [
        ("3\r\nabc\r\n0\r\n\r\n", page("abc")),
        (
            "3\r\nabc\r\n00a;x=\"y\"\r\n0123456789\r\n0 \r\nx: y\r\n\r\nz",
            page("abc0123456789"),
        ),
        ("0\r\n\r\n", page("")),
        ("3\r\nab", Err(Failure::CutShort)),
        ("100000003\r\nabc\r\n0\r\n\r\n", Err(Failure::CutShort)),
        ("3\r\nabc", Err(Failure::CutShort)),
        ("3\r\nabc\r\n", Err(Failure::CutShort)),
        ("3\r\nabc\r\n0\r\n", Err(Failure::CutShort)),
        // The piece is longer than its length.
        ("3\r\nabcd\r\n0\r\n\r\n", Err(Failure::Damaged)),
        ("\r\n0\r\n\r\n", Err(Failure::Damaged)),
        ("+3\r\nabc\r\n0\r\n\r\n", Err(Failure::Damaged)),
        ("0x3\r\nabc\r\n0\r\n\r\n", Err(Failure::Damaged)),
        ("10000000000000000\r\nabc", Err(Failure::Damaged)),
    ];
    for (rest, expected) in cases {
        let answer = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\n\r\n{rest}");
        assert_eq!(fetch(&answer), expected, "{rest:?}");
    }
}

#[test]
fn a_page_can_be_long() {
    let long = "0123456789".repeat(1000);
    let length = long.len();
    let answers = [
        format!("Content-Length: {length}\r\n\r\n{long}"),
        format!("Transfer-Encoding: chunked\r\n\r\n{length:x}\r\n{long}\r\n0\r\n\r\n"),
        format!("\r\n{long}"),
    ];
    for answer in answers {
        let answer = format!("HTTP/1.1 200 OK\r\n{answer}");
        assert_eq!(fetch(&answer), page(&long));
    }
}

#[test]
fn a_form_that_nobody_asked_for_is_refused() {
    let twice = "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked";
    let bad = [
        "Content-Encoding: gzip",
        "Transfer-Encoding: gzip, chunked",
        twice,
    ];
    for line in bad {
        let answer = format!("HTTP/1.1 200 OK\r\n{line}\r\n\r\n0\r\n\r\n");
        assert_eq!(fetch(&answer), Err(Failure::Unknown), "{line}");
    }
    for plain in ["identity", ""] {
        let answer = format!("HTTP/1.1 200 OK\r\nContent-Encoding: {plain}\r\n\r\nabc");
        assert_eq!(fetch(&answer), page("abc"), "{plain}");
    }
    // Only a part of the page.
    let part = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-2/9\r\n\r\nabc";
    assert_eq!(fetch(part), Err(Failure::Unknown));
}

#[test]
fn some_answers_have_no_page() {
    for code in [204, 304] {
        let answer = format!("HTTP/1.1 {code} \r\nContent-Length: 3\r\n\r\n");
        assert_eq!(fetch(&answer), page(""), "{code}");
    }
}

#[test]
fn an_answer_can_be_announced() {
    let answer = format!("HTTP/1.1 103 Early Hints\r\nContent-Length: 9\r\n\r\n{PYTHON}");
    let early = "HTTP/1.1 100 Continue\r\n\r\n";
    let answer = format!("{early}{answer}");
    assert_eq!(fetch(&answer), page("<h1>Hi Kest</h1>\n"));
}

#[test]
fn a_page_can_have_moved() {
    let cases = [
        (
            "301 Moved\r\nlocation: http://b.test/",
            Some("http://b.test/"),
        ),
        ("308 Moved\r\nLocation: /b", Some("/b")),
        ("302 Found", None),
        // The page is here after all.
        ("200 OK\r\nLocation: http://b.test/", None),
    ];
    for (begin, expected) in cases {
        let answer = format!("HTTP/1.1 {begin}\r\n\r\nabc");
        let (code, moved, page) = fetch_in(answer.as_bytes(), 5).unwrap();
        assert_eq!(format!("{code}"), begin[..3]);
        assert_eq!((moved.as_deref(), &*page), (expected, "abc"));
    }
}

#[test]
fn an_answer_begins_with_a_code() {
    for good in ["HTTP/1.0 200 OK", "HTTP/1.1 200", "HTTP/1.1 299 "] {
        assert_eq!(fetch(&format!("{good}\r\n\r\nabc")), page("abc"), "{good}");
    }
    let bad = [
        "",
        "HTTP/2 200 OK",
        "HTTP/1.1  200 OK",
        "HTTP/1.1 20 OK",
        "HTTP/1.1 0200 OK",
        "HTTP/1.1 600 OK",
        "HTTP/1.1 +20 OK",
        "SSH-2.0-OpenSSH_10.0",
    ];
    for bad in bad {
        let read = fetch(&format!("{bad}\r\n\r\nabc"));
        assert_eq!(read, Err(Failure::Damaged), "{bad}");
    }
}

#[test]
fn a_line_that_others_may_read_in_another_way_is_refused() {
    for line in ["a", ": b", "a : b", " a: b", "Content-Length : 3", "a\0: b"] {
        let answer = format!("HTTP/1.1 200 OK\r\n{line}\r\n\r\nabc");
        assert_eq!(fetch(&answer), Err(Failure::Damaged), "{line:?}");
    }
}

#[test]
fn a_long_line_is_only_a_problem_if_it_matters() {
    let long = "9".repeat(Line::KEPT);
    for (name, expected) in [
        ("Cookie", page("abc")),
        ("Content-Length", Err(Failure::Damaged)),
    ] {
        let answer = format!("HTTP/1.1 200 OK\r\n{name}: {long}\r\n\r\nabc");
        assert_eq!(fetch(&answer), expected, "{name}");
    }
    // Nobody can tell whether this is the whole length of a piece.
    let zeros = "0".repeat(Line::KEPT);
    let begin = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    let answer = format!("{begin}{zeros}3\r\nabc\r\n0\r\n\r\n");
    assert_eq!(fetch(&answer), Err(Failure::Damaged));
    let answer = format!("HTTP/1.1 301 Moved\r\nLocation: {long}\r\n\r\nabc");
    assert_eq!(
        fetch_in(answer.as_bytes(), 9),
        Ok((301, None, "abc".into()))
    );
}

#[test]
fn what_comes_before_a_page_ends() {
    let begin = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n";
    let line = "a: b\r\n";
    for begin in [begin.into(), format!("{begin}\r\n0\r\n")] {
        let lines = LONGEST_HEAD / line.len();
        let few = format!("{begin}{}\r\n0\r\n\r\n", line.repeat(lines - 20));
        assert_eq!(fetch_in(few.as_bytes(), 999).map(|it| it.2), page(""));
        let many = format!("{begin}{}\r\n0\r\n\r\n", line.repeat(lines + 1));
        assert_eq!(fetch_in(many.as_bytes(), 999), Err(Failure::Damaged));
    }
}

/// Whatever arrives, reading it ends, and without a panic.
#[test]
fn hostile_answers_do_no_harm() {
    let mut random = kest::testing::Random(0x4b657374);
    let pieces = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabcde\r\n0\r\n\r\n";
    let mut whole = 0;
    for _ in 0..100_000 {
        let mut answer = vec![pieces, PYTHON][random.below(2)].as_bytes().to_vec();
        for _ in 0..random.below(4) {
            let place = random.below(answer.len());
            answer[place] = [random.number() as u8, b'\r', b'\n', b'0', b':'][random.below(5)];
        }
        answer.truncate(random.below(4 * answer.len()));
        whole += u32::from(fetch_in(&answer, 1 + random.below(50)).is_ok());
    }
    assert!(whole > 1000, "{whole}");
}
