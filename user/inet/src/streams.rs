//! Manage TCP connections and local ports for this host.

use crate::tcp::Stream;
use crate::wire::Segment;
use core::net::{Ipv4Addr, SocketAddrV4};
use kest::inet::{Failure, Result};

/// All connections together, and those of one owner.
const STREAMS: usize = 64;
const EACH: usize = 8;

/// Too large for a stack.
pub struct Streams {
    places: [Option<Place>; STREAMS],
    /// Which one is served first. It changes, so nobody is always the last one to
    /// get room.
    first: usize,
}

struct Place {
    owner: u64,
    number: u64,
    stream: Stream,
}

impl Place {
    /// Whether it is this endpoint, and not closed.
    fn is(&self, owner: u64, number: u64) -> bool {
        (self.owner, self.number) == (owner, number) && !self.stream.is_closed()
    }
}

impl Streams {
    pub const EMPTY: Self = Self {
        places: [const { None }; STREAMS],
        first: 0,
    };

    /// Whether a connection has this port, or had it until a short time ago.
    pub fn is_in_use(&self, port: u16) -> bool {
        let mut places = self.places.iter().flatten();
        places.any(|place| place.stream.port() == port)
    }

    /// Open an endpoint with this port. No other one may ever have had its number.
    pub fn open(&mut self, owner: u64, number: u64, port: u16) -> Result<()> {
        if self.is_in_use(port) {
            return Err(Failure::InUse);
        }
        // What only rests does not count.
        let own = self.places.iter().flatten();
        let own = own.filter(|it| it.owner == owner && it.stream.rests_until().is_none());
        if own.count() >= EACH {
            return Err(Failure::Busy);
        }
        // If there is no free place, take the one that has rested longest. The other
        // side has already received everything. If it still asks for the last
        // confirmation, it is told that there is no such connection.
        let places = self.places.iter().enumerate();
        let free = places.filter_map(|(at, place)| match place {
            None => Some((0, at)),
            Some(place) => Some((place.stream.rests_until()?, at)),
        });
        let (_, at) = free.min().ok_or(Failure::Busy)?;
        self.places[at] = Some(Place {
            owner,
            number,
            stream: Stream::new(port),
        });
        Ok(())
    }

    /// The connection of an endpoint that is not closed.
    pub fn find(&self, owner: u64, number: u64) -> Result<&Stream> {
        let mut places = self.places.iter().flatten();
        let place = places.find(|place| place.is(owner, number));
        place.map(|it| &it.stream).ok_or(Failure::NotFound)
    }

    pub fn find_mut(&mut self, owner: u64, number: u64) -> Result<&mut Stream> {
        let mut places = self.places.iter_mut().flatten();
        let place = places.find(|place| place.is(owner, number));
        place.map(|it| &mut it.stream).ok_or(Failure::NotFound)
    }

    pub fn close(&mut self, owner: u64, number: u64, now: u64) -> Result<()> {
        self.find_mut(owner, number)?.close(now);
        Ok(())
    }

    pub fn close_all(&mut self, owner: u64, now: u64) {
        let own = self.places.iter_mut().flatten();
        let own = own.filter(|it| it.owner == owner && !it.stream.is_closed());
        own.for_each(|place| place.stream.close(now));
    }

    /// Take a segment. Returns the owner of its connection, if there is one, and
    /// the answer to a segment that belongs to none.
    pub fn arrive(
        &mut self,
        from: Ipv4Addr,
        segment: &Segment,
        now: u64,
    ) -> (Option<u64>, Option<Segment<'static>>) {
        let there = SocketAddrV4::new(from, segment.from);
        let mut places = self.places.iter_mut().flatten();
        let place = places.find(|it| it.stream.port() == segment.to && it.stream.is_with(there));
        match place {
            Some(place) => (Some(place.owner), place.stream.receive(segment, now)),
            None => (None, segment.refusal()),
        }
    }

    /// The host may have room again for segments that it refused.
    pub fn release(&mut self) {
        let places = self.places.iter_mut().flatten();
        places.for_each(|place| place.stream.release());
    }

    /// Do what is due, and send whatever can be sent, for an owner to an address.
    /// Tells which owners get other answers now. Returns when to call this again,
    /// if ever.
    pub fn work(
        &mut self,
        now: u64,
        mut send: impl FnMut(u64, Ipv4Addr, Segment) -> Result<()>,
        mut changed: impl FnMut(u64),
    ) -> Option<u64> {
        self.first = (self.first + 1) % STREAMS;
        let (before, after) = self.places.split_at_mut(self.first);
        let mut next: Option<u64> = None;
        for slot in after.iter_mut().chain(before) {
            let Some(Place { owner, stream, .. }) = slot else {
                continue;
            };
            if stream.tick(now) {
                changed(*owner);
            }
            while let Some((to, segment)) = stream.next(now) {
                let count = segment.count();
                match send(*owner, *to.ip(), segment) {
                    Ok(()) => stream.sent(count, now),
                    Err(_) => stream.hold(),
                }
            }
            let rests = stream.rests_until();
            let due = [next, stream.due(), rests].into_iter().flatten().min();
            if rests.is_some_and(|until| until <= now) {
                *slot = None;
            } else {
                next = due;
            }
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::boxed::Box;
    use std::vec::Vec;

    const SECOND: u64 = 1_000_000_000;
    const THERE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 80);
    /// The number of the beginning, on both sides.
    const FIRST: u32 = 1000;

    fn segment(to: u16, sequence: u32, ack: u32) -> Segment<'static> {
        Segment {
            from: THERE.port(),
            to,
            sequence,
            ack: Some(ack),
            syn: false,
            fin: false,
            reset: false,
            window: 1000,
            longest: None,
            data: b"",
        }
    }

    /// Everything that is sent at this time, and by whom.
    fn work(streams: &mut Streams, now: u64) -> Vec<(u64, u16, bool)> {
        let mut sent = Vec::new();
        let send = |owner, to, segment: Segment| {
            assert_eq!(to, *THERE.ip());
            sent.push((owner, segment.from, segment.fin));
            Ok(())
        };
        let next = streams.work(now, send, |_| {});
        assert!(next.is_none_or(|next| next > now), "it is due already");
        sent
    }

    fn arrive(streams: &mut Streams, segment: &Segment, now: u64) -> Option<u64> {
        let (owner, answer) = streams.arrive(*THERE.ip(), segment, now);
        assert_eq!(answer, None);
        owner
    }

    /// Open an endpoint and connect it. Its number is its port.
    fn connect(streams: &mut Streams, owner: u64, port: u16, now: u64) {
        streams.open(owner, port.into(), port).unwrap();
        let stream = streams.find_mut(owner, port.into()).unwrap();
        stream.connect(THERE, FIRST).unwrap();
        work(streams, now);
        let taken = Segment {
            syn: true,
            ..segment(port, FIRST, FIRST + 1)
        };
        assert_eq!(arrive(streams, &taken, now), Some(owner));
        assert_eq!(work(streams, now), [(owner, port, false)]);
    }

    /// Close it, and let the other side end its direction too.
    fn complete(streams: &mut Streams, owner: u64, port: u16, now: u64) {
        streams.close(owner, port.into(), now).unwrap();
        assert_eq!(work(streams, now), [(owner, port, true)]);
        let end = Segment {
            fin: true,
            ..segment(port, FIRST + 1, FIRST + 2)
        };
        assert_eq!(arrive(streams, &end, now), Some(owner));
        assert_eq!(work(streams, now), [(owner, port, false)]);
    }

    #[test]
    fn a_segment_finds_only_its_own_connection() {
        let mut streams = Box::new(Streams::EMPTY);
        connect(&mut streams, 1, 5000, 0);
        connect(&mut streams, 2, 5001, 0);
        let good = segment(5001, FIRST + 1, FIRST + 1);
        assert_eq!(arrive(&mut streams, &good, 0), Some(2));
        let elsewhere = Ipv4Addr::new(10, 0, 0, 3);
        for (from, other) in [
            (elsewhere, good),
            (*THERE.ip(), Segment { from: 81, ..good }),
            (*THERE.ip(), Segment { to: 5002, ..good }),
        ] {
            let (owner, answer) = streams.arrive(from, &other, 0);
            assert_eq!((owner, answer), (None, other.refusal()));
            assert!(answer.is_some());
        }
        // Once it has failed, nobody has it any more.
        let reset = Segment {
            reset: true,
            ..good
        };
        assert_eq!(arrive(&mut streams, &reset, 0), Some(2));
        let (owner, answer) = streams.arrive(*THERE.ip(), &good, 0);
        assert_eq!((owner, answer), (None, good.refusal()));
    }

    #[test]
    fn nobody_reaches_the_connection_of_another() {
        let mut streams = Box::new(Streams::EMPTY);
        connect(&mut streams, 1, 5000, 0);
        for (owner, number) in [(2, 5000), (1, 5001)] {
            assert_eq!(streams.find(owner, number).err(), Some(Failure::NotFound));
            assert_eq!(streams.close(owner, number, 0), Err(Failure::NotFound));
        }
        streams.close_all(2, 0);
        assert!(streams.find(1, 5000).is_ok());
        streams.close_all(1, 0);
        assert_eq!(streams.find(1, 5000).err(), Some(Failure::NotFound));
    }

    #[test]
    fn a_connection_counts_until_both_sides_know_its_end() {
        let mut streams = Box::new(Streams::EMPTY);
        for port in 0..8 {
            connect(&mut streams, 1, 5000 + port, 0);
        }
        assert_eq!(streams.open(1, 1, 1), Err(Failure::Busy));
        streams.close(1, 5000, 0).unwrap();
        work(&mut streams, 0);
        assert_eq!(streams.open(1, 1, 1), Err(Failure::Busy));
        complete(&mut streams, 1, 5001, 0);
        assert_eq!(streams.open(1, 1, 1), Ok(()));
        // Its port is still in use, but not for ever.
        assert_eq!(streams.open(2, 2, 5001), Err(Failure::InUse));
        work(&mut streams, 59 * SECOND);
        assert!(streams.is_in_use(5001));
        work(&mut streams, 60 * SECOND);
        assert_eq!(streams.open(2, 2, 5001), Ok(()));
        // This one never had a connection, so nothing is left of it.
        streams.close(2, 2, 0).unwrap();
        assert_eq!(streams.open(2, 3, 5001), Err(Failure::InUse));
        work(&mut streams, 60 * SECOND);
        assert_eq!(streams.open(2, 3, 5001), Ok(()));
    }

    #[test]
    fn a_new_connection_takes_the_place_that_has_rested_longest() {
        let mut streams = Box::new(Streams::EMPTY);
        // The contract promises as many.
        for at in 0..64 {
            let (owner, port) = (u64::from(at) / 8, 5000 + at);
            connect(&mut streams, owner, port, 0);
        }
        assert_eq!(streams.open(99, 1, 1), Err(Failure::Busy));
        for (port, now) in [(5009, 1), (5003, 2), (5020, 3)] {
            complete(&mut streams, (u64::from(port) - 5000) / 8, port, now);
        }
        for (number, gone) in [(1, 5009), (2, 5003), (3, 5020)] {
            assert!(streams.is_in_use(gone));
            assert_eq!(streams.open(99, number, number as u16), Ok(()));
            assert!(!streams.is_in_use(gone));
        }
        assert_eq!(streams.open(99, 4, 4), Err(Failure::Busy));
    }

    #[test]
    fn what_was_refused_is_sent_once_there_is_room() {
        let mut streams = Box::new(Streams::EMPTY);
        connect(&mut streams, 1, 5000, 0);
        streams.find_mut(1, 5000).unwrap().write(b"x").unwrap();
        streams.work(0, |_, _, _| Err(Failure::Again), |_| {});
        assert_eq!(work(&mut streams, 0), []);
        streams.release();
        assert_eq!(work(&mut streams, 0), [(1, 5000, false)]);
    }

    /// If there is room for only one segment, everyone gets it at some time.
    #[test]
    fn everyone_gets_room_at_some_time() {
        let mut streams = Box::new(Streams::EMPTY);
        for owner in 0..4 {
            connect(&mut streams, owner, 5000 + owner as u16, 0);
        }
        let mut served = [false; 4];
        for _ in 0..STREAMS {
            for owner in 0..4 {
                let stream = streams.find_mut(owner, 5000 + owner).unwrap();
                let _ = stream.write(b"x");
            }
            streams.release();
            let mut room = true;
            let send = |owner: u64, _, _: Segment| {
                if !core::mem::take(&mut room) {
                    return Err(Failure::Again);
                }
                served[owner as usize] = true;
                Ok(())
            };
            streams.work(0, send, |_| {});
        }
        assert_eq!(served, [true; 4]);
    }
}
