//! Where datagrams wait until a program takes them.
//!
//! Each endpoint keeps a few. If more arrive, they are dropped, because the
//! network cannot be told to wait.

use crate::host::Answer;
use core::net::SocketAddrV4;
use kest::inet::{Failure, LONGEST_ECHO, Result};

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
    owner: Option<usize>,
    /// Never that of another one, not even after a restart.
    number: u64,
    /// The oldest datagram, and how many there are.
    first: usize,
    count: usize,
    kept: [Datagram; KEPT],
}

struct Datagram {
    from: SocketAddrV4,
    length: usize,
    data: [u8; LONGEST_ECHO],
}

impl Endpoints {
    pub const EMPTY: Self = {
        const NOTHING: Datagram = Datagram {
            from: SocketAddrV4::new(core::net::Ipv4Addr::UNSPECIFIED, 0),
            length: 0,
            data: [0; LONGEST_ECHO],
        };
        const FREE: Endpoint = Endpoint {
            owner: None,
            number: 0,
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

    pub fn open(&mut self, owner: usize) -> Result<u64> {
        let own = self.places.iter().filter(|it| it.owner == Some(owner));
        if own.count() == EACH {
            return Err(Failure::Busy);
        }
        let free = self.places.iter_mut().find(|it| it.owner.is_none());
        let endpoint = free.ok_or(Failure::Busy)?;
        self.last += 1;
        endpoint.owner = Some(owner);
        endpoint.number = self.last;
        endpoint.count = 0;
        Ok(self.last)
    }

    pub fn close(&mut self, owner: usize, number: u64) -> Result<()> {
        let place = self.place(owner, number)?;
        self.places[place].owner = None;
        Ok(())
    }

    pub fn close_all(&mut self, owner: usize) {
        let own = self.places.iter_mut().filter(|it| it.owner == Some(owner));
        own.for_each(|endpoint| endpoint.owner = None);
    }

    /// Put together what a ping carries. Returns the part of `carried` that it
    /// uses.
    pub fn carry<'a>(
        &self,
        owner: usize,
        number: u64,
        data: &[u8],
        carried: &'a mut Carried,
    ) -> Result<&'a [u8]> {
        self.place(owner, number)?;
        let length = NUMBER + data.len();
        let used = carried.get_mut(..length).ok_or(Failure::TooLong)?;
        used[..NUMBER].copy_from_slice(&number.to_be_bytes());
        used[NUMBER..].copy_from_slice(data);
        Ok(used)
    }

    /// Keep the answer to a ping. Returns the owner of its endpoint, if there
    /// is one with room.
    pub fn arrive(&mut self, answer: &Answer) -> Option<usize> {
        let (number, data) = answer.echo.data.split_first_chunk::<NUMBER>()?;
        let number = u64::from_be_bytes(*number);
        let mut open = self.places.iter_mut().filter(|it| it.owner.is_some());
        let endpoint = open.find(|it| it.number == number)?;
        if endpoint.count == KEPT || data.len() > LONGEST_ECHO {
            return None;
        }
        let kept = &mut endpoint.kept[(endpoint.first + endpoint.count) % KEPT];
        kept.from = SocketAddrV4::new(answer.from, answer.echo.number);
        kept.length = data.len();
        kept.data[..data.len()].copy_from_slice(data);
        endpoint.count += 1;
        endpoint.owner
    }

    /// The oldest datagram at an endpoint.
    pub fn first(&self, owner: usize, number: u64) -> Result<(SocketAddrV4, &[u8])> {
        let endpoint = &self.places[self.place(owner, number)?];
        if endpoint.count == 0 {
            return Err(Failure::Again);
        }
        let kept = &endpoint.kept[endpoint.first];
        Ok((kept.from, &kept.data[..kept.length]))
    }

    pub fn remove_first(&mut self, owner: usize, number: u64) {
        if let Ok(place) = self.place(owner, number) {
            let endpoint = &mut self.places[place];
            endpoint.first = (endpoint.first + 1) % KEPT;
            endpoint.count = endpoint.count.saturating_sub(1);
        }
    }

    fn place(&self, owner: usize, number: u64) -> Result<usize> {
        let mut places = self.places.iter();
        let place = places.position(|it| it.owner == Some(owner) && it.number == number);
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

    /// Let the answer to a ping of this endpoint arrive.
    fn arrive(endpoints: &mut Endpoints, endpoint: u64, number: u16, data: &[u8]) -> Option<usize> {
        let data = [&endpoint.to_be_bytes(), data].concat();
        let echo = Echo {
            answer: true,
            sender: 0,
            number,
            data: &data,
        };
        endpoints.arrive(&Answer { from: THERE, echo })
    }

    /// Take all that waits at an endpoint. Returns the numbers of the pings.
    fn numbers(endpoints: &mut Endpoints, owner: usize, number: u64) -> Vec<u16> {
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
        let [one, two] = [1, 2].map(|owner| endpoints.open(owner).unwrap());
        assert_eq!(arrive(&mut endpoints, one, 5, b"one"), Some(1));
        assert_eq!(endpoints.first(2, two), Err(Failure::Again));
        for (owner, number) in [(2, one), (0, one), (1, 0), (1, two)] {
            assert_eq!(endpoints.first(owner, number), Err(Failure::NotFound));
            assert_eq!(endpoints.close(owner, number), Err(Failure::NotFound));
            let mut space = [0; _];
            let carried = endpoints.carry(owner, number, b"x", &mut space);
            assert_eq!(carried, Err(Failure::NotFound));
            endpoints.remove_first(owner, number);
        }
        assert_eq!(numbers(&mut endpoints, 1, one), [5]);
    }

    /// An answer can take very long. By then many others were opened and closed,
    /// maybe even by another run of this program.
    #[test]
    fn a_late_answer_reaches_nobody_else() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let old = endpoints.open(1).unwrap();
        endpoints.close(1, old).unwrap();
        assert_eq!(arrive(&mut endpoints, old, 6, b"late"), None);
        for _ in 0..0x2_0000 {
            let next = endpoints.open(2).unwrap();
            assert_eq!(arrive(&mut endpoints, old, 6, b"late"), None);
            endpoints.close(2, next).unwrap();
        }
        let mut later = Box::new(Endpoints::EMPTY);
        later.count_from(endpoints.last);
        let next = later.open(1).unwrap();
        assert_eq!(arrive(&mut later, old, 6, b"late"), None);
        assert_eq!(later.first(1, next), Err(Failure::Again));
    }

    #[test]
    fn what_a_ping_carries_comes_back_as_it_was() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        let endpoint = endpoints.open(1).unwrap();
        let data = [7; LONGEST_ECHO + 1];
        let mut space = [0; _];
        for length in [0, 1, 100, LONGEST_ECHO] {
            let data = &data[..length];
            let echo = Echo {
                answer: true,
                sender: 0,
                number: 1,
                data: endpoints.carry(1, endpoint, data, &mut space).unwrap(),
            };
            assert_eq!(endpoints.arrive(&Answer { from: THERE, echo }), Some(1));
            assert_eq!(endpoints.first(1, endpoint).unwrap().1, data);
            endpoints.remove_first(1, endpoint);
        }
        let long = endpoints.carry(1, endpoint, &data, &mut space);
        assert_eq!(long, Err(Failure::TooLong));
    }

    #[test]
    fn nobody_can_take_all_places() {
        let mut endpoints = Box::new(Endpoints::EMPTY);
        for owner in 0..ENDPOINTS / EACH {
            for _ in 0..EACH {
                endpoints.open(owner).unwrap();
            }
            assert_eq!(endpoints.open(owner), Err(Failure::Busy));
        }
        assert_eq!(endpoints.open(99), Err(Failure::Busy));
        endpoints.close_all(3);
        assert!((0..EACH).all(|_| endpoints.open(99).is_ok()));
        assert_eq!(endpoints.open(3), Err(Failure::Busy));
    }
}
