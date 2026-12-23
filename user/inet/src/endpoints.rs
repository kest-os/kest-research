//! Where datagrams wait until a program takes them.
//!
//! Each endpoint keeps a few. If more arrive, they are dropped, because the
//! network cannot be told to wait.

use crate::host::Answer;
use core::net::SocketAddrV4;
use kest::inet::{Failure, LONGEST, Result};

/// All endpoints together, and those of one owner.
const ENDPOINTS: usize = 64;
const EACH: usize = 8;
/// Datagrams that an endpoint keeps.
const KEPT: usize = 4;

/// Too large for a stack.
pub struct Endpoints {
    places: [Endpoint; ENDPOINTS],
    /// The number of the last endpoint that was opened.
    last: u64,
}

struct Endpoint {
    /// Zero if this place is free.
    owner: u64,
    number: u64,
    /// Tells its pings from those of others on the network.
    sender: u16,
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

impl Endpoints {
    pub const EMPTY: Self = {
        const NOTHING: Datagram = Datagram {
            from: SocketAddrV4::new(core::net::Ipv4Addr::UNSPECIFIED, 0),
            length: 0,
            data: [0; LONGEST],
        };
        const FREE: Endpoint = Endpoint {
            owner: 0,
            number: 0,
            sender: 0,
            first: 0,
            count: 0,
            kept: [NOTHING; KEPT],
        };
        Self {
            places: [FREE; ENDPOINTS],
            last: 0,
        }
    };

    /// Begin to count the endpoints here. They take their names on the network
    /// from this number. So if it differs each time, answers to an earlier run
    /// of this program do not reach the endpoints of this one.
    pub fn count_from(&mut self, number: u64) {
        self.last = number;
    }

    /// Open an endpoint. The owner is never zero.
    pub fn open(&mut self, owner: u64) -> Result<u64> {
        let own = self.places.iter().filter(|it| it.owner == owner).count();
        // Skip the names of others that are still open. There are far more
        // names than places.
        let mut last = self.last;
        let sender = loop {
            last += 1;
            let used = |it: &Endpoint| it.owner != 0 && it.sender == last as u16;
            if !self.places.iter().any(used) {
                break last as u16;
            }
        };
        let mut places = self.places.iter_mut();
        let free = places.find(|it| it.owner == 0 && own < EACH);
        let endpoint = free.ok_or(Failure::Busy)?;
        self.last = last;
        endpoint.owner = owner;
        endpoint.number = last;
        endpoint.sender = sender;
        endpoint.count = 0;
        Ok(last)
    }

    pub fn close(&mut self, owner: u64, number: u64) -> Result<()> {
        let place = self.place(owner, number)?;
        self.places[place].owner = 0;
        Ok(())
    }

    pub fn close_all(&mut self, owner: u64) {
        for endpoint in self.places.iter_mut().filter(|it| it.owner == owner) {
            endpoint.owner = 0;
        }
    }

    /// What pings from this endpoint are called on the network.
    pub fn sender(&self, owner: u64, number: u64) -> Result<u16> {
        self.place(owner, number)
            .map(|place| self.places[place].sender)
    }

    /// Keep the answer to a ping. Returns the owner of its endpoint, if there
    /// is one with room.
    pub fn arrive(&mut self, answer: &Answer) -> Option<u64> {
        let data = answer.echo.data;
        let mut open = self.places.iter_mut().filter(|it| it.owner != 0);
        let endpoint = open.find(|it| it.sender == answer.echo.sender)?;
        if endpoint.count == KEPT || data.len() > LONGEST {
            return None;
        }
        let kept = &mut endpoint.kept[(endpoint.first + endpoint.count) % KEPT];
        kept.from = SocketAddrV4::new(answer.from, answer.echo.number);
        kept.length = data.len();
        kept.data[..data.len()].copy_from_slice(data);
        endpoint.count += 1;
        Some(endpoint.owner)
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
        let place = places.position(|it| it.owner == owner && it.owner != 0 && it.number == number);
        place.ok_or(Failure::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Echo;
    use core::net::Ipv4Addr;
    use std::boxed::Box;
    use std::vec::Vec;

    const THERE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);

    fn arrive(endpoints: &mut Endpoints, sender: u16, number: u16, data: &[u8]) -> Option<u64> {
        let echo = Echo {
            answer: true,
            sender,
            number,
            data,
        };
        endpoints.arrive(&Answer { from: THERE, echo })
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
        let endpoint = endpoints.open(1).unwrap();
        let sender = endpoints.sender(1, endpoint).unwrap();
        assert_eq!(endpoints.first(1, endpoint), Err(Failure::Again));
        // More than once around the places.
        for round in 0..3 {
            let first = round * 10;
            for number in first..first + 6 {
                let kept = arrive(&mut endpoints, sender, number, b"data");
                assert_eq!(kept, (number < first + 4).then_some(1));
            }
            let expected: Vec<_> = (first..first + 4).collect();
            assert_eq!(numbers(&mut endpoints, 1, endpoint), expected);
        }
        arrive(&mut endpoints, sender, 7, &[]);
        let (from, data) = endpoints.first(1, endpoint).unwrap();
        assert_eq!((from, data), (SocketAddrV4::new(THERE, 7), &b""[..]));
    }

    #[test]
    fn nobody_reaches_the_endpoint_of_another() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let [one, two] = [1, 2].map(|owner| endpoints.open(owner).unwrap());
        let sender = endpoints.sender(1, one).unwrap();
        assert_ne!(sender, endpoints.sender(2, two).unwrap());
        assert_eq!(arrive(&mut endpoints, sender, 5, b"one"), Some(1));
        assert_eq!(endpoints.first(2, two), Err(Failure::Again));
        for (owner, number) in [(2, one), (0, one), (1, 0), (1, two)] {
            assert_eq!(endpoints.first(owner, number), Err(Failure::NotFound));
            assert_eq!(endpoints.close(owner, number), Err(Failure::NotFound));
            assert_eq!(endpoints.sender(owner, number), Err(Failure::NotFound));
            endpoints.remove_first(owner, number);
        }
        assert_eq!(numbers(&mut endpoints, 1, one), [5]);

        // What was closed is gone, and its number and its name stay unused.
        endpoints.close(1, one).unwrap();
        assert_eq!(endpoints.first(1, one), Err(Failure::NotFound));
        assert_eq!(arrive(&mut endpoints, sender, 6, b"late"), None);
        let next = endpoints.open(1).unwrap();
        assert!(![one, two].contains(&next));
        assert_eq!(arrive(&mut endpoints, sender, 6, b"late"), None);
        assert_eq!(endpoints.first(1, next), Err(Failure::Again));
    }

    #[test]
    fn nobody_can_take_all_places() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        for owner in 1..=(ENDPOINTS / EACH) as u64 {
            let opened = (0..EACH + 3).map(|_| endpoints.open(owner));
            let opened: Vec<_> = opened.collect();
            assert!(opened[..EACH].iter().all(Result::is_ok));
            assert!(opened[EACH..].iter().all(|it| *it == Err(Failure::Busy)));
        }
        assert_eq!(endpoints.open(99), Err(Failure::Busy));
        endpoints.close_all(3);
        assert_eq!(endpoints.open(3).map(|_| ()), Err(Failure::Busy).or(Ok(())));
        assert!((1..EACH).all(|_| endpoints.open(99).is_ok()));
        assert_eq!(endpoints.open(99), Err(Failure::Busy));
    }

    /// Names on the network have 16 bits, so they come back after a while.
    #[test]
    fn an_open_endpoint_keeps_its_name_to_itself() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        endpoints.count_from(0xfff0);
        let old = endpoints.open(1).unwrap();
        let sender = endpoints.sender(1, old).unwrap();
        for _ in 0..0x1_0010 {
            let next = endpoints.open(2).unwrap();
            assert_ne!(endpoints.sender(2, next).unwrap(), sender);
            endpoints.close(2, next).unwrap();
        }
    }
}
