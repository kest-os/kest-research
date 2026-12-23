//! Prints a page of a web server: `get http://NAME/PAGE NAME-SERVER`.
//!
//! The name server is only needed if the address begins with a name.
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

/// How long to wait for the name server, and for each part of a page, in
/// nanoseconds.
const PATIENCE: u64 = 10_000_000_000;

const NO_PAGE: u64 = 1;
const CANNOT_RUN: u64 = 2;

/// Whoever sees this has already said what went wrong.
struct Failed;

/// Says what went wrong.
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
    let mut words = arguments.split_whitespace();
    let (Some(address), server, None) = (words.next(), words.next(), words.next()) else {
        println!("get http://NAME/PAGE NAME-SERVER");
        return CANNOT_RUN;
    };
    match get(address, server) {
        Ok(200..=299) => 0,
        Ok(_) => NO_PAGE,
        Err(Failed) => CANNOT_RUN,
    }
}

/// Print a page. Returns the code of the answer.
fn get(address: &str, server: Option<&str>) -> Result<u16, Failed> {
    let address = Address::new(address).map_err(|failure| failed!("{failure}"))?;
    let Some(service) = startup::grant(NAME) else {
        return Err(failed!("it needs the network, as in `with inet get`"));
    };
    let (space, budget) = (startup::space(), startup::budget());
    let inet = budget.memory(1).map_err(Into::into);
    let inet = inet.and_then(|memory| Inet::new(Channel::from_raw(service), &space, memory));
    let mut inet = inet.map_err(|failure| failed!("the network does not work: {failure:?}"))?;
    let host = find(&mut inet, address.host, server)?;
    let answer = ask(&mut inet, host, &address).and_then(|mut answer| {
        text::copy(|room| answer.read(room), |text| print!("{text}"))?;
        Ok(answer)
    });
    let answer = answer.map_err(|failure| failed!("{}: {failure}", address.host))?;
    match (answer.code(), answer.moved_to()) {
        (200..=299, _) => {}
        (_, Some(place)) => {
            print!("get: the page is now at ");
            text::show(place, |text| print!("{text}"));
            println!();
        }
        (code, None) => println!("get: the web server answered with error {code}"),
    }
    Ok(answer.code())
}

/// Find the address of the web server.
fn find(inet: &mut Inet<'_>, host: &str, server: Option<&str>) -> Result<Ipv4Addr, Failed> {
    if let Ok(address) = host.parse() {
        return Ok(address);
    }
    let server = server.and_then(|server| server.parse().ok());
    let server = server
        .ok_or_else(|| failed!("{host}: to find it, get needs the address of a name server"))?;
    let addresses = lookup(inet, server, host, now() + PATIENCE);
    let addresses = addresses.map_err(|failure| failed!("{host}: {failure}"))?;
    addresses.first().copied().ok_or(Failed)
}

/// Ask for a page, and read what comes before it.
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
