//! Where datagrams wait until a program takes them.
//!
//! Each endpoint keeps a few. If more arrive, they are dropped, because the
//! network cannot be told to wait.

use crate::wire::{Echo, Message, Udp};
use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{FIRST_PICKED, Failure, LONGEST, LONGEST_ECHO, Result};

/// All endpoints together, and those of one owner.
const ENDPOINTS: usize = 64;
const EACH: usize = 8;
/// Datagrams that an endpoint keeps.
const KEPT: usize = 4;
/// Bytes at the start of each ping that hold the number of its endpoint.
const NUMBER: usize = 8;

/// What a ping carries: the number of its endpoint and the data of the client.
pub type Carried = [u8; NUMBER + LONGEST_ECHO];

/// Too large for a stack.
pub struct Endpoints {
    places: [Endpoint; ENDPOINTS],
    /// The number of the last endpoint that was opened.
    last: u64,
}

struct Endpoint {
    /// Nobody if this place is free.
    owner: Option<u64>,
    /// Never that of another one, not even after a restart.
    number: u64,
    /// The port of UDP. Without one, this is an endpoint for pings.
    port: Option<u16>,
    /// The oldest datagram, and how many there are.
    first: usize,
    count: usize,
    kept: [Datagram; KEPT],
}

struct Datagram {
    from: SocketAddrV4,
    length: usize,
    data: [u8; LONGEST],
}

/// Pick a port that is not in use. `random` decides where the search begins.
pub fn pick(random: u64, is_in_use: impl Fn(u16) -> bool) -> Result<u16> {
    let count = u64::from(u16::MAX - FIRST_PICKED) + 1;
    let begin = random % count;
    let mut ports = (begin..begin + count).map(|at| FIRST_PICKED + (at % count) as u16);
    ports.find(|port| !is_in_use(*port)).ok_or(Failure::Busy)
}

impl Endpoints {
    pub const EMPTY: Self = {
        const NOTHING: Datagram = Datagram {
            from: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
            length: 0,
            data: [0; LONGEST],
        };
        const FREE: Endpoint = Endpoint {
            owner: None,
            number: 0,
            port: None,
            first: 0,
            count: 0,
            kept: [NOTHING; KEPT],
        };
        Self {
            places: [FREE; ENDPOINTS],
            last: 0,
        }
    };

    /// Begin to count the endpoints here. If the number is larger than all that
    /// an earlier run of this program has used, no answer to a ping from then
    /// reaches an endpoint of now.
    pub fn count_from(&mut self, number: u64) {
        self.last = number;
    }

    /// A number for an endpoint that is kept elsewhere.
    pub fn next_number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Open an endpoint for UDP at this port, or one for pings.
    pub fn open(&mut self, owner: u64, port: Option<u16>) -> Result<u64> {
        if port.is_some_and(|port| self.is_in_use(port)) {
            return Err(Failure::InUse);
        }
        let own = self.places.iter().filter(|it| it.owner == Some(owner));
        if own.count() == EACH {
            return Err(Failure::Busy);
        }
        let free = self.places.iter_mut().find(|it| it.owner.is_none());
        let endpoint = free.ok_or(Failure::Busy)?;
        self.last += 1;
        endpoint.owner = Some(owner);
        endpoint.number = self.last;
        endpoint.port = port;
        endpoint.count = 0;
        Ok(self.last)
    }

    /// Whether an endpoint for UDP has this port.
    pub fn is_in_use(&self, port: u16) -> bool {
        let mut open = self.places.iter().filter(|it| it.owner.is_some());
        open.any(|it| it.port == Some(port))
    }

    pub fn close(&mut self, owner: u64, number: u64) -> Result<()> {
        let place = self.place(owner, number)?;
        self.places[place].owner = None;
        Ok(())
    }

    pub fn close_all(&mut self, owner: u64) {
        let own = self.places.iter_mut().filter(|it| it.owner == Some(owner));
        own.for_each(|endpoint| endpoint.owner = None);
    }

    /// The message that takes this data from an endpoint to a port. A ping also
    /// carries the number of its endpoint, and is put together in `space`.
    pub fn message<'a>(
        &self,
        owner: u64,
        number: u64,
        to: u16,
        data: &'a [u8],
        space: &'a mut Carried,
    ) -> Result<Message<'a>> {
        let endpoint = &self.places[self.place(owner, number)?];
        if let Some(from) = endpoint.port {
            // Nobody has this port. It stands for having none.
            let to = (to != 0).then_some(to).ok_or(Failure::Unreachable)?;
            return Ok(Message::Udp(Udp { from, to, data }));
        }
        let carried = space.get_mut(..NUMBER + data.len());
        let carried = carried.ok_or(Failure::TooLong)?;
        carried[..NUMBER].copy_from_slice(&number.to_be_bytes());
        carried[NUMBER..].copy_from_slice(data);
        Ok(Message::Echo(Echo {
            answer: false,
            // Only the whole number counts.
            sender: number as u16,
            number: to,
            data: carried,
        }))
    }

    /// Keep what has arrived. Returns the owner of its endpoint, if there is one
    /// with room.
    pub fn arrive(&mut self, from: Ipv4Addr, message: &Message) -> Option<u64> {
        let mut open = self.places.iter_mut().filter(|it| it.owner.is_some());
        let (endpoint, port, data) = match message {
            Message::Udp(udp) => (open.find(|it| it.port == Some(udp.to)), udp.from, udp.data),
            Message::Echo(echo) => {
                let (number, data) = echo.data.split_first_chunk::<NUMBER>()?;
                let number = u64::from_be_bytes(*number);
                let endpoint = open.find(|it| it.port.is_none() && it.number == number);
                (endpoint, echo.number, data)
            }
            Message::Tcp(_) => return None,
        };
        let endpoint = endpoint.filter(|it| it.count < KEPT)?;
        let kept = &mut endpoint.kept[(endpoint.first + endpoint.count) % KEPT];
        kept.data.get_mut(..data.len())?.copy_from_slice(data);
        kept.length = data.len();
        kept.from = SocketAddrV4::new(from, port);
        endpoint.count += 1;
        endpoint.owner
    }

    /// The oldest datagram at an endpoint.
    pub fn first(&self, owner: u64, number: u64) -> Result<(SocketAddrV4, &[u8])> {
        let endpoint = &self.places[self.place(owner, number)?];
        if endpoint.count == 0 {
            return Err(Failure::Again);
        }
        let kept = &endpoint.kept[endpoint.first];
        Ok((kept.from, &kept.data[..kept.length]))
    }

    pub fn remove_first(&mut self, owner: u64, number: u64) {
        if let Ok(place) = self.place(owner, number) {
            let endpoint = &mut self.places[place];
            endpoint.first = (endpoint.first + 1) % KEPT;
            endpoint.count = endpoint.count.saturating_sub(1);
        }
    }

    fn place(&self, owner: u64, number: u64) -> Result<usize> {
        let mut places = self.places.iter();
        let place = places.position(|it| it.owner == Some(owner) && it.number == number);
        place.ok_or(Failure::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::boxed::Box;
    use std::vec::Vec;

    const THERE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);

    /// Let the answer to a ping of this endpoint arrive.
    fn arrive(endpoints: &mut Endpoints, endpoint: u64, number: u16, data: &[u8]) -> Option<u64> {
        let data = [&endpoint.to_be_bytes(), data].concat();
        let echo = Echo {
            answer: true,
            sender: 0,
            number,
            data: &data,
        };
        let message = Message::Echo(echo);
        endpoints.arrive(THERE, &message)
    }

    /// Take all that waits at an endpoint. Returns the numbers of the pings.
    fn numbers(endpoints: &mut Endpoints, owner: u64, number: u64) -> Vec<u16> {
        let mut numbers = Vec::new();
        while let Ok((from, _)) = endpoints.first(owner, number) {
            numbers.push(from.port());
            endpoints.remove_first(owner, number);
        }
        numbers
    }

    #[test]
    fn datagrams_wait_in_order_until_there_is_no_room() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let endpoint = endpoints.open(1, None).unwrap();
        assert_eq!(endpoints.first(1, endpoint), Err(Failure::Again));
        // More than once around the places.
        for round in 0..3 {
            let first = round * 10;
            for number in first..first + 6 {
                let kept = arrive(&mut endpoints, endpoint, number, b"data");
                assert_eq!(kept, (number < first + 4).then_some(1));
            }
            let expected: Vec<_> = (first..first + 4).collect();
            assert_eq!(numbers(&mut endpoints, 1, endpoint), expected);
        }
        arrive(&mut endpoints, endpoint, 7, &[]);
        let (from, data) = endpoints.first(1, endpoint).unwrap();
        assert_eq!((from, data), (SocketAddrV4::new(THERE, 7), &b""[..]));
    }

    #[test]
    fn nobody_reaches_the_endpoint_of_another() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let [one, two] = [1, 2].map(|owner| endpoints.open(owner, None).unwrap());
        assert_eq!(arrive(&mut endpoints, one, 5, b"one"), Some(1));
        assert_eq!(endpoints.first(2, two), Err(Failure::Again));
        for (owner, number) in [(2, one), (0, one), (1, 0), (1, two)] {
            assert_eq!(endpoints.first(owner, number), Err(Failure::NotFound));
            assert_eq!(endpoints.close(owner, number), Err(Failure::NotFound));
            let mut space = [0; _];
            let message = endpoints.message(owner, number, 1, b"x", &mut space);
            assert_eq!(message, Err(Failure::NotFound));
            endpoints.remove_first(owner, number);
        }
        assert_eq!(numbers(&mut endpoints, 1, one), [5]);
    }

    /// An answer can take very long. By then many others were opened and closed,
    /// maybe even by another run of this program.
    #[test]
    fn a_late_answer_reaches_nobody_else() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let old = endpoints.open(1, None).unwrap();
        endpoints.close(1, old).unwrap();
        assert_eq!(arrive(&mut endpoints, old, 6, b"late"), None);
        for _ in 0..0x2_0000 {
            let next = endpoints.open(2, None).unwrap();
            assert_eq!(arrive(&mut endpoints, old, 6, b"late"), None);
            endpoints.close(2, next).unwrap();
        }
        let mut later = Box::new(Endpoints::EMPTY);
        later.count_from(endpoints.last);
        let next = later.open(1, None).unwrap();
        assert_eq!(arrive(&mut later, old, 6, b"late"), None);
        assert_eq!(later.first(1, next), Err(Failure::Again));
    }

    #[test]
    fn what_a_ping_carries_comes_back_as_it_was() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let endpoint = endpoints.open(1, None).unwrap();
        let data = [7; LONGEST_ECHO + 1];
        let mut space = [0; _];
        for length in [0, 1, 100, LONGEST_ECHO] {
            let data = &data[..length];
            let message = endpoints.message(1, endpoint, 7, data, &mut space);
            let (message, from) = (message.unwrap(), THERE);
            assert_eq!(endpoints.arrive(from, &message), Some(1));
            assert_eq!(endpoints.first(1, endpoint).unwrap().1, data);
            endpoints.remove_first(1, endpoint);
        }
        let long = endpoints.message(1, endpoint, 7, &data, &mut space);
        assert_eq!(long, Err(Failure::TooLong));
    }

    /// Let a UDP datagram arrive.
    fn arrive_udp(endpoints: &mut Endpoints, to: u16, data: &[u8]) -> Option<u64> {
        let message = Message::Udp(Udp { from: 53, to, data });
        endpoints.arrive(THERE, &message)
    }

    #[test]
    fn a_datagram_goes_to_the_endpoint_with_its_port() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let ping = endpoints.open(1, None).unwrap();
        let [one, two] = [1, 2].map(|owner| endpoints.open(owner, Some(owner as u16)).unwrap());
        let data = [7; LONGEST];
        assert_eq!(arrive_udp(&mut endpoints, 2, &data), Some(2));
        assert_eq!(arrive_udp(&mut endpoints, 3, b"to nobody"), None);
        assert_eq!(arrive_udp(&mut endpoints, 0, b"to no port"), None);
        // The answer to a ping can carry any number, but none of UDP.
        assert_eq!(arrive(&mut endpoints, one, 5, b"no ping"), None);
        for (owner, number) in [(1, ping), (1, one)] {
            assert_eq!(endpoints.first(owner, number), Err(Failure::Again));
        }
        let expected = (SocketAddrV4::new(THERE, 53), &data[..]);
        assert_eq!(endpoints.first(2, two), Ok(expected));

        let (mut space, mut other) = ([0; _], [0; _]);
        let sent = endpoints.message(2, two, 53, &data, &mut space);
        let expected = Udp {
            from: 2,
            to: 53,
            data: &data,
        };
        assert_eq!(sent, Ok(Message::Udp(expected)));
        let nowhere = endpoints.message(2, two, 0, b"question", &mut other);
        assert_eq!(nowhere, Err(Failure::Unreachable));
    }

    #[test]
    fn a_port_belongs_to_one_endpoint() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let first = endpoints.open(1, Some(53)).unwrap();
        for owner in [1, 2] {
            assert_eq!(endpoints.open(owner, Some(53)), Err(Failure::InUse));
        }
        arrive_udp(&mut endpoints, 53, b"for the first");
        endpoints.close(1, first).unwrap();
        assert_eq!(arrive_udp(&mut endpoints, 53, b"for nobody"), None);
        let next = endpoints.open(2, Some(53)).unwrap();
        assert_eq!(endpoints.first(2, next), Err(Failure::Again));
    }

    #[test]
    fn a_picked_port_is_always_free() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        // The search begins at the last port, and goes on at the first.
        let last = u64::from(u16::MAX - FIRST_PICKED);
        let mut picked = Vec::new();
        for owner in 0..ENDPOINTS as u64 {
            let port = pick(last, |port| endpoints.is_in_use(port)).unwrap();
            endpoints.open(owner, Some(port)).unwrap();
            picked.push(port);
        }
        let expected = (0..ENDPOINTS as u16 - 1).map(|at| FIRST_PICKED + at);
        let expected: Vec<_> = [u16::MAX].into_iter().chain(expected).collect();
        assert_eq!(picked, expected);
        endpoints.close_all(0);
        let port = pick(u64::MAX, |port| endpoints.is_in_use(port));
        assert_eq!(port, Ok(u16::MAX));
    }

    #[test]
    fn nobody_can_take_all_places() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        for owner in 0..(ENDPOINTS / EACH) as u64 {
            for _ in 0..EACH {
                endpoints.open(owner, None).unwrap();
            }
            assert_eq!(endpoints.open(owner, None), Err(Failure::Busy));
        }
        assert_eq!(endpoints.open(99, None), Err(Failure::Busy));
        endpoints.close_all(3);
        assert!((0..EACH).all(|_| endpoints.open(99, None).is_ok()));
        assert_eq!(endpoints.open(3, None), Err(Failure::Busy));
    }
}
