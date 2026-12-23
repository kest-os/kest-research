//! Takes the place of the internet service, for the test of `get`.
//!
//! It plays a name server at 10.0.2.3, which knows only `page.test`, and a web
//! server at 10.0.2.100. That one answers only a request without mistakes.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use kest::testing::partner::{Bytes, Then, play};

kest::main!(main);

const NAMES: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 3), 53);
const WEB: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 100), 80);

/// Without this line, the server would not know which of its pages is meant.
const HOST: &[u8] = b"\r\nHost: page.test\r\n";

/// Over TCP, the length comes before each message.
const QUESTION: &[u8] = b"\0\x1b\0\0\x01\0\0\x01\0\0\0\0\0\0\x04page\x04test\0\0\x01\0\x01";
const FOUND: &[u8] = b"\0\x2b\0\0\x81\x80\0\x01\0\x01\0\0\0\0\x04page\x04test\0\0\x01\0\x01\
    \xc0\x0c\0\x01\0\x01\0\0\0\x3c\0\x04\x0a\0\x02\x64";

fn main() -> u64 {
    play(|to, asked, answer| match to {
        NAMES if asked == QUESTION => {
            answer.push(FOUND);
            Then::Finish
        }
        WEB if asked.ends_with(b"\r\n\r\n") => serve(asked, answer),
        NAMES | WEB => Then::Listen,
        _ => Then::Refuse,
    })
}

fn serve(asked: &[u8], answer: &mut Bytes) -> Then {
    let page = |name: &str| {
        let rest = asked
            .strip_prefix(b"GET /")
            .and_then(|it| it.strip_prefix(name.as_bytes()));
        rest.is_some_and(|rest| rest.starts_with(b" HTTP/1.1\r\n"))
    };
    let named = asked.windows(HOST.len()).any(|it| it == HOST);
    let (text, then): (&[u8], _) = if !named {
        (
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n",
            Then::Finish,
        )
    } else if page("") {
        // The sign after `for` has two bytes.
        (
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
           d\r\nThis is for \xc3\r\n9\r\n\xa9\r\n\x1b[2Jok\r\n0\r\n\r\n",
            Then::Finish,
        )
    } else if page("old") {
        (
            b"HTTP/1.1 301 Moved\r\nLocation: http://page.test/\x1b\r\nContent-Length: 0\r\n\r\n",
            Then::Finish,
        )
    } else if page("short") {
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf\xc3",
            Then::Finish,
        )
    } else if page("reset") {
        (b"HTTP/1.1 200 OK\r\n\r\nhalf", Then::Reset)
    } else {
        (
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 6\r\n\r\nSorry\n",
            Then::Finish,
        )
    };
    answer.push(text);
    then
}
