//! Print the body of an HTTP response. A numeric IPv4 host skips DNS.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{self, Connection, Inet, NAME};
use kest::object::Channel;
use kest::{now, print, println, startup};
use kest_names::lookup;
use kest_web::http::{self, Address, Answer, Request, Source};
use kest_web::text;

kest::main!(main);

/// Give DNS and each read a separate ten-second timeout.
const PATIENCE: u64 = 10_000_000_000;

const NO_PAGE: u64 = 1;
const CANNOT_RUN: u64 = 2;

/// The caller only needs an exit code because `failed!` printed the error.
struct Failed;

macro_rules! failed {
    ($($reason:tt)*) => {{
        println!("get: {}", format_args!($($reason)*));
        Failed
    }};
}

/// A connection that ends if the server is silent for too long.
struct Server<'i, 'a>(Connection<'i, 'a>);

impl Source for Server<'_, '_> {
    fn read(&mut self, room: &mut [u8]) -> inet::Result<usize> {
        self.0.deadline = now() + PATIENCE;
        self.0.read(room)
    }
}

fn main() -> u64 {
    let arguments = core::str::from_utf8(startup::arguments()).unwrap_or("");
    match get(arguments) {
        Ok(200..=299) => 0,
        Ok(_) => NO_PAGE,
        Err(Failed) => CANNOT_RUN,
    }
}

/// Print the body even on error so the user can see the server's explanation.
fn get(arguments: &str) -> Result<u16, Failed> {
    let mut words = arguments.split_whitespace();
    let (Some(url), server, None) = (words.next(), words.next(), words.next()) else {
        println!("usage: with inet get http://HOST/PATH [DNS_IP]");
        return Err(Failed);
    };
    let address = Address::new(url).map_err(|failure| failed!("{failure}"))?;
    let Some(service) = startup::grant(NAME) else {
        return Err(failed!(
            "no network access. Try `with inet get {arguments}`"
        ));
    };
    let (space, budget) = (startup::space(), startup::budget());
    let inet = budget.memory(1).map_err(Into::into);
    let inet = inet.and_then(|memory| Inet::new(Channel::from_raw(service), &space, memory));
    let mut inet =
        inet.map_err(|failure| failed!("cannot open the network service ({failure})"))?;
    let host = find(&mut inet, address.host, server)?;
    let answer = ask(&mut inet, host, &address).and_then(|mut answer| {
        text::copy(|room| answer.read(room), |text| print!("{text}"))?;
        Ok(answer)
    });
    let answer = answer.map_err(|failure| failed!("{}: {failure}", address.host))?;
    match (answer.code(), answer.moved_to()) {
        (200..=299, _) => {}
        (_, Some(place)) => {
            print!("get: redirect to ");
            text::show(place, |text| print!("{text}"));
            println!();
        }
        (code, None) => println!("get: HTTP status {code}"),
    }
    Ok(answer.code())
}

fn find(inet: &mut Inet<'_>, host: &str, server: Option<&str>) -> Result<Ipv4Addr, Failed> {
    if let Ok(address) = host.parse() {
        return Ok(address);
    }
    let server = server
        .ok_or_else(|| failed!("{host}: supply the DNS server's IPv4 address after the URL"))?;
    let server = server
        .parse()
        .map_err(|_| failed!("expected an IPv4 address for the DNS server, got '{server}'"))?;
    let addresses = lookup(inet, server, host, now() + PATIENCE);
    let addresses = addresses.map_err(|failure| failed!("{host}: {failure}"))?;
    addresses.first().copied().ok_or(Failed)
}

/// Send the request and read the headers. The caller streams the body.
fn ask<'i, 'a>(
    inet: &'i mut Inet<'a>,
    host: Ipv4Addr,
    address: &Address<'_>,
) -> http::Result<Answer<Server<'i, 'a>>> {
    let request = Request::new(address)?;
    let host = SocketAddrV4::new(host, address.port);
    let mut connection = Connection::new(inet, host, now() + PATIENCE)?;
    connection.write_all(request.bytes())?;
    Answer::new(Server(connection))
}
