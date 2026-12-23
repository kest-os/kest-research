//! What a computer on an IPv4 network does between its card and its programs.
//!
//! To reach an address on the same network, a host needs to know which card has
//! it. It asks everyone, and the owner answers. Whatever is further away goes
//! to a router on the same network, which passes it on.
//!
//! Packets can get lost, and nobody says so. A packet for a neighbour that never
//! answers is therefore dropped without a word. Whoever sent it notices that no
//! answer comes, and can try again.

use crate::wire::{Arp, Echo, Ethernet, Frame, Hardware, Ipv4, LONGEST, Message};
use core::net::Ipv4Addr;
use kest::inet::{Failure, Result};

/// How many neighbours the host remembers.
const NEIGHBOURS: usize = 32;
/// How many places a single client can hold that nobody else may take yet.
/// Otherwise a client that sends to many addresses would leave no room for
/// others.
const EACH: usize = 4;
/// How often it asks a neighbour for its card before it gives up.
const QUESTIONS: u32 = 3;
/// How long it waits for each answer, in nanoseconds. It never asks the same
/// neighbour more often than that.
const PATIENCE: u64 = 1_000_000_000;
/// How long it believes an answer, in nanoseconds. After that it asks again,
/// because another card may have the address by then.
const BELIEVED: u64 = 60_000_000_000;

/// The place of a host in its network.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub address: Ipv4Addr,
    /// How many bits at the start of the address are the same for all hosts on
    /// this network.
    pub prefix: u8,
    /// Who passes on packets to other networks.
    pub router: Option<Ipv4Addr>,
}

impl Settings {
    /// Whether a host can work with them.
    pub fn are_usable(&self) -> bool {
        // A router can have an address outside of the network, because some
        // networks give each host a prefix of 32 bits.
        let router = self.router.is_none_or(|router| self.is_other(router));
        self.prefix <= 32 && self.is_host(self.address) && router
    }

    /// The host on the same network that a packet goes to first. There is none
    /// if the address is not that of another host or no router leads there.
    pub fn next_hop(&self, to: Ipv4Addr) -> Option<Ipv4Addr> {
        if !self.is_other(to) {
            None
        } else if self.is_near(to) {
            Some(to)
        } else {
            self.router
        }
    }

    /// Whether an address begins like all addresses of this network.
    fn is_near(&self, address: Ipv4Addr) -> bool {
        (address.to_bits() ^ self.address.to_bits()) & self.mask() == 0
    }

    fn is_other(&self, address: Ipv4Addr) -> bool {
        address != self.address && self.is_host(address)
    }

    /// Whether a single host can have an address, as seen from this network.
    fn is_host(&self, address: Ipv4Addr) -> bool {
        // Addresses from 224 on are for groups or reserved, and those that
        // begin with 0 or 127 never leave a host. Link-local addresses have
        // rules of their own, which this code does not know.
        let single = !matches!(address.octets()[0], 0 | 127 | 224..);
        let single = single && !address.is_link_local();
        // The last address of a network stands for all of its hosts, and the
        // first one for the network. A network of two hosts has neither.
        let rest = address.to_bits() & !self.mask();
        let whole = self.is_near(address) && (rest == 0 || rest == !self.mask());
        single && !(whole && self.prefix < 31)
    }

    /// The bits that are the same for all hosts on this network.
    fn mask(&self) -> u32 {
        let rest = 32_u32.saturating_sub(self.prefix.into());
        u32::MAX.checked_shl(rest).unwrap_or(0)
    }
}

/// All neighbours, which are too large for a stack.
pub struct Neighbours([Option<Neighbour>; NEIGHBOURS]);

impl Neighbours {
    pub const EMPTY: Self = Self([const { None }; NEIGHBOURS]);
}

/// Another host on the same network.
struct Neighbour {
    address: Ipv4Addr,
    /// The client whose packet made this host ask for the card, or nobody if the
    /// host itself wanted to send one.
    owner: Option<u64>,
    /// Not known until it answers.
    card: Option<Hardware>,
    /// A packet for it that waits until the card is known.
    waiting: Option<Frame>,
    /// How often it was asked.
    asked: u32,
    /// When it was last asked.
    asked_at: u64,
}

impl Neighbour {
    /// When to ask again or, if the card is known, to forget it.
    fn due(&self) -> u64 {
        let known = self.card.is_some();
        self.asked_at + if known { BELIEVED } else { PATIENCE }
    }

    /// Whether its card must no longer be used, or it never answered.
    fn is_over(&self, now: u64) -> bool {
        self.due() <= now && (self.card.is_some() || self.asked == QUESTIONS)
    }

    /// Whether another may take its place, if its card is known. If this host
    /// forgot someone whom it has just asked, it could ask again too soon.
    fn can_go(&self, now: u64) -> bool {
        self.card.is_some() && self.can_go_at() <= now
    }

    fn can_go_at(&self) -> u64 {
        self.asked_at + PATIENCE
    }
}

/// What a host knows and does. It never waits and never looks at a clock:
/// `now` is the time in nanoseconds, and frames go out through `send`.
pub struct Host<'a> {
    card: Hardware,
    settings: Settings,
    neighbours: &'a mut [Option<Neighbour>; NEIGHBOURS],
    /// Since when someone waits for a place for a neighbour.
    crowded: Option<u64>,
    /// A packet that was refused with [`Failure::Again`] may be taken now.
    room: bool,
}

/// What has arrived for a program.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Arrived<'a> {
    pub from: Ipv4Addr,
    /// The card that sent the frame. It belongs to a router if the packet comes
    /// from further away.
    card: Hardware,
    pub message: Message<'a>,
}

impl<'a> Host<'a> {
    /// Returns `None` if the settings are not usable.
    pub fn new(card: Hardware, settings: Settings, neighbours: &'a mut Neighbours) -> Option<Self> {
        settings.are_usable().then_some(Self {
            card,
            settings,
            neighbours: &mut neighbours.0,
            crowded: None,
            room: false,
        })
    }

    /// Whether a packet that was refused with [`Failure::Again`] before the last
    /// call of this may be taken now.
    pub fn has_room(&mut self) -> bool {
        core::mem::take(&mut self.room)
    }

    /// Whether a way leads to this address.
    pub fn is_reachable(&self, to: Ipv4Addr) -> bool {
        self.settings.next_hop(to).is_some()
    }

    /// Send a message for a client. It is refused with [`Failure::Again`] if
    /// there is no room to wait until the card of a neighbour is known. Only one
    /// packet waits for each of them.
    pub fn send(
        &mut self,
        owner: u64,
        to: Ipv4Addr,
        message: &Message,
        now: u64,
        send: &mut impl FnMut(&Frame),
    ) -> Result<()> {
        if !message.fits() {
            return Err(Failure::TooLong);
        }
        let next = self.settings.next_hop(to).ok_or(Failure::Unreachable)?;
        // The right card is filled in once it is known.
        let frame = self.frame(Hardware::EVERYONE, to, message);
        self.deliver(Some(owner), next, frame, now, send)
    }

    /// The frame with a message, which must fit.
    fn frame(&self, card: Hardware, to: Ipv4Addr, message: &Message) -> Frame {
        let mut frame = Frame::new(&Ethernet {
            to: card,
            from: self.card,
            kind: Ethernet::IPV4,
        });
        message.write(self.settings.address, to, &mut frame);
        frame
    }

    /// Take a frame that has arrived. Returns what it brings for a program. This
    /// host answers the pings of others itself. It sends at most one frame.
    ///
    /// Longer frames than [`LONGEST`] do not belong on this network.
    pub fn receive<'b>(
        &mut self,
        frame: &'b [u8],
        now: u64,
        send: &mut impl FnMut(&Frame),
    ) -> Option<Arrived<'b>> {
        self.expire(now);
        if frame.len() > LONGEST {
            return None;
        }
        let (header, payload) = Ethernet::read(frame)?;
        let own = header.to == self.card;
        if header.kind == Ethernet::ARP && (own || header.to == Hardware::EVERYONE) {
            self.receive_arp(&Arp::read(payload)?, send);
            return None;
        }
        // Nobody sends a packet for a single host to all cards.
        if header.kind != Ethernet::IPV4 || !own {
            return None;
        }
        let (packet, message) = Ipv4::read(payload)?;
        if packet.to != self.settings.address || !self.settings.is_other(packet.from) {
            return None;
        }
        let arrived = Arrived {
            from: packet.from,
            card: header.from,
            message: Message::read(&packet, message)?,
        };
        let Message::Echo(echo @ Echo { answer: false, .. }) = arrived.message else {
            return Some(arrived);
        };
        let answer = Message::Echo(Echo {
            answer: true,
            ..echo
        });
        self.answer(&arrived, &answer, now, send);
        None
    }

    /// Answer something that nobody here has asked for.
    ///
    /// The answer takes the same way as any other packet. But a stranger must not
    /// make this host ask for the cards of addresses that nobody has. A sender on
    /// the same network is therefore not asked, because the frame came from its
    /// card. For all others only the router is asked. If a packet waits for it
    /// already, this one gets no answer.
    pub fn answer(
        &mut self,
        arrived: &Arrived,
        answer: &Message,
        now: u64,
        send: &mut impl FnMut(&Frame),
    ) {
        let to = arrived.from;
        let Some(next) = self.settings.next_hop(to) else {
            return;
        };
        let mut neighbours = self.neighbours.iter().flatten();
        let neighbour = neighbours.find(|it| it.address == next);
        let near = self.settings.is_near(to);
        let near = near.then_some(arrived.card);
        let card = neighbour.and_then(|it| it.card).or(near);
        let frame = self.frame(card.unwrap_or(Hardware::EVERYONE), to, answer);
        if card.is_some() {
            send(&frame);
        } else {
            let _ = self.deliver(None, next, frame, now, send);
        }
    }

    /// Do what is due. Returns when to call this again, if ever.
    pub fn tick(&mut self, now: u64, send: &mut impl FnMut(&Frame)) -> Option<u64> {
        self.expire(now);
        for neighbour in self.neighbours.iter_mut().flatten() {
            if neighbour.due() <= now {
                neighbour.asked += 1;
                neighbour.asked_at = now;
                question(self.card, &self.settings, neighbour.address).send(send);
            }
        }
        let neighbours = self.neighbours.iter().flatten();
        let due = neighbours.map(|neighbour| {
            // Someone may wait until this neighbour can go.
            if self.crowded.is_some() && neighbour.can_go_at() > now {
                neighbour.can_go_at()
            } else {
                neighbour.due()
            }
        });
        due.min()
    }

    /// Forget whoever is over. This comes before everything else that looks at
    /// the neighbours, so none of it has to think of them.
    fn expire(&mut self, now: u64) {
        for slot in self.neighbours.iter_mut() {
            if slot.take_if(|neighbour| neighbour.is_over(now)).is_some() {
                self.room = true;
            }
        }
        if let Some(since) = self.crowded {
            let mut neighbours = self.neighbours.iter().flatten();
            if neighbours.any(|it| it.can_go(now) && !it.can_go(since)) {
                self.crowded = None;
                self.room = true;
            }
        }
    }

    fn receive_arp(&mut self, arp: &Arp, send: &mut impl FnMut(&Frame)) {
        let (card, address) = arp.from;
        let own = (self.card, self.settings.address);
        // A host that wants to know whether an address is free has none yet.
        let new = address.is_unspecified() && !arp.answer;
        let mine = arp.to.1 == own.1 && (arp.to.0 == own.0 || !arp.answer);
        if !mine || card.is_group() || !(new || self.settings.is_other(address)) {
            return;
        }
        if !arp.answer {
            let answer = Arp {
                answer: true,
                from: own,
                to: arp.from,
            };
            answer.send(send);
            return;
        }
        // Only the first answer to a question of this host counts. Otherwise
        // anyone on the network could take over an address at any time.
        let mut neighbours = self.neighbours.iter_mut().flatten();
        let asked = neighbours.find(|neighbour| neighbour.address == address);
        if let Some(neighbour) = asked.filter(|it| it.card.is_none()) {
            neighbour.card = Some(card);
            self.room = true;
            if let Some(mut frame) = neighbour.waiting.take() {
                frame.send_to(card);
                send(&frame);
            }
        }
    }

    /// Send a packet to a host on the same network, or let it wait until its
    /// card is known.
    fn deliver(
        &mut self,
        owner: Option<u64>,
        to: Ipv4Addr,
        mut frame: Frame,
        now: u64,
        send: &mut impl FnMut(&Frame),
    ) -> Result<()> {
        self.expire(now);
        let mut neighbours = self.neighbours.iter().flatten();
        if let Some(neighbour) = neighbours.find(|it| it.address == to) {
            frame.send_to(neighbour.card.ok_or(Failure::Again)?);
            send(&frame);
            return Ok(());
        }
        let Some(place) = self.free_place(owner, to, now) else {
            self.crowded.get_or_insert(now);
            return Err(Failure::Again);
        };
        self.neighbours[place] = Some(Neighbour {
            address: to,
            owner,
            card: None,
            waiting: Some(frame),
            asked: 1,
            asked_at: now,
        });
        question(self.card, &self.settings, to).send(send);
        Ok(())
    }

    /// A place for a new neighbour: a free one or, if there is none, that of the
    /// one that would be forgotten first. If there is a router, the first place
    /// is only for it, because everybody needs it.
    fn free_place(&self, owner: Option<u64>, to: Ipv4Addr, now: u64) -> Option<usize> {
        if self.settings.router == Some(to) {
            return Some(0);
        }
        let first = usize::from(self.settings.router.is_some());
        let others = &self.neighbours[first..];
        let own = others.iter().flatten().filter(|it| it.owner == owner);
        if own.filter(|it| !it.can_go(now)).count() >= EACH {
            return None;
        }
        let free = (first..)
            .zip(others)
            .filter_map(|(place, slot)| match slot {
                None => Some((0, place)),
                Some(neighbour) => neighbour.can_go(now).then_some((neighbour.asked_at, place)),
            });
        free.min().map(|(_, place)| place)
    }
}

/// What asks for the card that has an address.
fn question(card: Hardware, settings: &Settings, address: Ipv4Addr) -> Arp {
    Arp {
        answer: false,
        from: (card, settings.address),
        to: (Hardware([0; 6]), address),
    }
}

impl Arp {
    /// Send an answer to whoever asked, and a question to everyone.
    fn send(&self, send: &mut impl FnMut(&Frame)) {
        let to = if self.answer {
            self.to.0
        } else {
            Hardware::EVERYONE
        };
        let mut frame = Frame::new(&Ethernet {
            to,
            from: self.from.0,
            kind: Ethernet::ARP,
        });
        self.write(&mut frame);
        send(&frame);
    }
}

#[cfg(test)]
mod tests;
