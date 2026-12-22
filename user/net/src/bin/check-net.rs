//! Tests whichever network service it was started with.
//!
//! The other end is the router that QEMU simulates at 10.0.2.2. It answers
//! ARP and ping without any network behind it.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU64, Ordering};
use kest::net::{Failure, HEADER, NAME, Net, RECEIVE};
use kest::object::{Budget, Channel, Memory, Space, sleep};
use kest::testing::{Outcome, ensure};
use kest::{Error, PAGE, now, println, rights, startup, system, thread};

kest::main!(main);

const HERE: [u8; 4] = [10, 0, 2, 15];
const ROUTER: [u8; 4] = [10, 0, 2, 2];
const BROADCAST: [u8; 6] = [0xff; 6];
const ARP: [u8; 2] = [0x08, 0x06];
const IP: [u8; 2] = [0x08, 0x00];

/// The memory has one page to send from and one to receive into.
const SENDING: usize = 0;
const RECEIVING: usize = PAGE as usize;
/// Longer than any answer from the router takes.
const PATIENCE: u64 = 5_000_000_000;

fn main() -> u64 {
    match run() {
        Ok(()) => {
            println!("net: every promise held");
            0
        }
        Err(promise) => {
            println!("net: {promise}");
            1
        }
    }
}

/// End the program if nothing arrives, because a receive waits forever.
static DEADLINE: AtomicU64 = AtomicU64::new(u64::MAX);

extern "C" fn watch(timer: u64) -> ! {
    let timer = Channel::from_raw(timer);
    loop {
        sleep(&timer, 100_000_000);
        if now() > DEADLINE.load(Ordering::Relaxed) {
            println!("net: a frame never arrived");
            kest::exit(1);
        }
    }
}

struct Tester<'a> {
    space: &'a Space,
    budget: &'a Budget,
    net: Net<'a>,
    here: [u8; 6],
    router: [u8; 6],
}

fn run() -> Outcome {
    let space = startup::space();
    let budget = startup::budget();
    let service = Channel::from_raw(startup::require(NAME));
    let timer = budget.channel().map_err(|_| "no timer")?;
    thread::spawn(&space, &budget, watch, timer.into_raw()).map_err(|_| "no thread")?;

    let early = service.call([RECEIVE, 0, 1, 0]);
    ensure(
        matches!(early, Ok([status, ..]) if status == Failure::NotAttached as u64),
        "a client without memory was served",
    )?;
    let memory = budget.memory(2).map_err(|_| "no memory")?;
    let net = Net::new(service, &space, &memory).map_err(|_| "attaching memory failed")?;
    let card = net.describe().map_err(|_| "no description")?;
    ensure(card.address[0] & 1 == 0, "the card has a group address")?;
    ensure(card.address != [0; 6], "the card has no address")?;
    ensure(
        (1514..=9018).contains(&card.largest),
        "a strange largest frame",
    )?;
    let mut tester = Tester {
        space: &space,
        budget: &budget,
        net,
        here: card.address,
        router: [0; 6],
    };

    tester.router = tester.resolve()?;
    ensure(tester.router[0] & 1 == 0, "the router has a group address")?;
    for _ in 0..200 {
        let again = tester.resolve()?;
        ensure(again == tester.router, "the router changed its address")?;
    }
    // Every length that fits a whole frame, with contents that depend on it.
    for (number, length) in [0, 1, 2, 17, 18, 19, 500, 1001, 1471, 1472]
        .into_iter()
        .cycle()
        .take(120)
        .enumerate()
    {
        tester.ping(number as u16, length)?;
    }
    tester.keeps_frames()?;
    tester.sends_while_receiving()?;
    tester.refusals(card.largest)?;
    // Attaching again ends a receive that still waits, and all goes on.
    tester.replacement(&memory)?;
    tester.hostile_memory(&memory)?;
    tester.restart(&memory)?;
    tester.ping(999, 64)
}

fn checksum(bytes: &[u8]) -> u16 {
    let mut sum = 0_u32;
    for pair in bytes.chunks(2) {
        sum += u32::from(pair[0]) << 8 | u32::from(*pair.get(1).unwrap_or(&0));
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

impl Tester<'_> {
    fn send(&self, to: [u8; 6], kind: [u8; 2], payload: &[u8]) -> Outcome {
        let mut frame = [0; 1514];
        frame[..6].copy_from_slice(&to);
        frame[6..12].copy_from_slice(&self.here);
        frame[12..14].copy_from_slice(&kind);
        frame[HEADER..][..payload.len()].copy_from_slice(payload);
        // The shortest frame on a real network, without its checksum.
        let length = (HEADER + payload.len()).max(60);
        self.net.memory.copy_in(SENDING, &frame[..length]);
        for _ in 0..1000 {
            match self.net.send(SENDING, length) {
                Err(Failure::Busy) => kest::sys::yield_now(),
                result => return result.map_err(|_| "a send failed"),
            }
        }
        Err("the card never had room again")
    }

    /// Wait for the next frame of a kind that is meant for this card.
    fn receive(&self, kind: [u8; 2], frame: &mut [u8; 1514]) -> Result<usize, &'static str> {
        DEADLINE.store(now() + PATIENCE, Ordering::Relaxed);
        loop {
            let length = self
                .net
                .receive(RECEIVING, frame.len())
                .map_err(|_| "a receive failed")?;
            if length < HEADER {
                return Err("a frame has no header");
            }
            self.net.memory.copy_out(RECEIVING, &mut frame[..length]);
            if frame[..6] == self.here && frame[12..14] == kind {
                DEADLINE.store(u64::MAX, Ordering::Relaxed);
                return Ok(length);
            }
        }
    }

    /// Ask for the router's address.
    fn ask(&self) -> Outcome {
        let mut request = [0; 28];
        request[..8].copy_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]);
        request[8..14].copy_from_slice(&self.here);
        request[14..18].copy_from_slice(&HERE);
        request[24..].copy_from_slice(&ROUTER);
        self.send(BROADCAST, ARP, &request)
    }

    fn answer(&self) -> Result<[u8; 6], &'static str> {
        let mut frame = [0; 1514];
        let length = self.receive(ARP, &mut frame)?;
        let answer = &frame[HEADER..];
        ensure(length >= HEADER + 28, "an answer was cut short")?;
        ensure(
            answer[..8] == [0, 1, 8, 0, 6, 4, 0, 2] && answer[14..18] == ROUTER,
            "an answer was damaged",
        )?;
        ensure(
            answer[18..24] == self.here && answer[24..28] == HERE,
            "an answer was damaged",
        )?;
        let mut address = [0; 6];
        address.copy_from_slice(&answer[8..14]);
        Ok(address)
    }

    fn resolve(&self) -> Result<[u8; 6], &'static str> {
        self.ask()?;
        self.answer()
    }

    fn echo(&self, number: u16, length: usize) -> Outcome {
        let mut packet = [0; 1500];
        let total = 28 + length;
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        packet[4..6].copy_from_slice(&number.to_be_bytes());
        packet[8] = 64;
        packet[9] = 1;
        packet[12..16].copy_from_slice(&HERE);
        packet[16..20].copy_from_slice(&ROUTER);
        let sum = checksum(&packet[..20]);
        packet[10..12].copy_from_slice(&sum.to_be_bytes());
        packet[20] = 8;
        packet[24..26].copy_from_slice(&0x4b45_u16.to_be_bytes());
        packet[26..28].copy_from_slice(&number.to_be_bytes());
        for (index, byte) in packet[28..total].iter_mut().enumerate() {
            *byte = contents(number, index);
        }
        let sum = checksum(&packet[20..total]);
        packet[22..24].copy_from_slice(&sum.to_be_bytes());
        self.send(self.router, IP, &packet[..total])
    }

    /// Require the answer to the ping with this number and length.
    fn echoed(&self, number: u16, length: usize) -> Outcome {
        let mut frame = [0; 1514];
        let received = self.receive(IP, &mut frame)?;
        let packet = &frame[HEADER..];
        let total = 28 + length;
        ensure(received >= HEADER + total, "a frame was cut short")?;
        ensure(received <= (HEADER + total).max(60), "a frame grew")?;
        ensure(
            packet[9] == 1 && packet[20] == 0 && packet[12..16] == ROUTER,
            "an unexpected packet arrived",
        )?;
        ensure(
            packet[26..28] == number.to_be_bytes(),
            "frames arrived out of order, twice or not at all",
        )?;
        let same = (0..length).all(|index| packet[28 + index] == contents(number, index));
        ensure(same, "a frame changed on the way")
    }

    fn ping(&self, number: u16, length: usize) -> Outcome {
        self.echo(number, length)?;
        self.echoed(number, length)
    }

    /// Answers pile up while nobody receives.
    fn keeps_frames(&self) -> Outcome {
        for number in 2000..2032 {
            self.echo(number, 300)?;
        }
        let timer = self.budget.channel().map_err(|_| "no timer")?;
        sleep(&timer, 200_000_000);
        for number in 2000..2032 {
            self.echoed(number, 300)?;
        }
        Ok(())
    }

    fn sends_while_receiving(&self) -> Outcome {
        // The receive starts first and can only end if the send, which
        // another thread makes, gets through meanwhile.
        static NET: AtomicU64 = AtomicU64::new(0);
        extern "C" fn ask_later(tester: u64) -> ! {
            // SAFETY: The first thread waits in `answer` until this one has
            // sent, and only reads the value meanwhile.
            let tester =
                unsafe { &*core::ptr::with_exposed_provenance::<Tester<'_>>(tester as usize) };
            if let Ok(timer) = tester.budget.channel() {
                sleep(&timer, 20_000_000);
            }
            NET.store(u64::from(tester.ask().is_ok()), Ordering::Release);
            kest::end_thread()
        }
        let tester = core::ptr::from_ref(self).expose_provenance() as u64;
        thread::spawn(self.space, self.budget, ask_later, tester).map_err(|_| "no thread")?;
        self.answer()?;
        while NET.load(Ordering::Acquire) == 0 {
            kest::sys::yield_now();
        }
        Ok(())
    }

    fn refusals(&self, largest: usize) -> Outcome {
        let room = self.net.memory.len();
        for (offset, length) in [
            (0, 0),
            (0, HEADER - 1),
            (0, largest + 1),
            (room - 59, 60),
            (room, 60),
            (usize::MAX, 60),
            (0, usize::MAX),
        ] {
            ensure(
                self.net.send(offset, length) == Err(Failure::Invalid),
                "a send that breaks a rule was not refused",
            )?;
        }
        for (offset, length) in [(0, 0), (room, 1), (0, room + 1), (usize::MAX, 2)] {
            ensure(
                self.net.receive(offset, length) == Err(Failure::Invalid),
                "a receive that breaks a rule was not refused",
            )?;
        }
        // A frame without enough room is dropped, and the next one is whole.
        self.echo(3000, 200)?;
        ensure(
            self.net.receive(RECEIVING, 100) == Err(Failure::Invalid),
            "a frame was squeezed into too little room",
        )?;
        self.ping(3001, 200)
    }

    /// Lend memory and take it away before a frame arrives. Only the
    /// requests may fail.
    fn hostile_memory(&self, memory: &Memory) -> Outcome {
        const REQUEST: usize = 60;
        // Leaves the bytes of a request where frames are sent from.
        self.resolve()?;
        let short = self.budget.create(2, 4).map_err(|_| "no memory")?;
        let lent = short.memory(1).map_err(|_| "no memory")?;
        lent.copy_from(0, memory, SENDING, REQUEST)
            .map_err(|_| "a copy failed")?;
        self.net
            .attach(&lent)
            .map_err(|_| "attaching again failed")?;
        self.net.send(0, REQUEST).map_err(|_| "a send failed")?;
        short.destroy().map_err(|_| "no memory")?;
        DEADLINE.store(now() + PATIENCE, Ordering::Relaxed);
        for result in [
            self.net.receive(0, PAGE as usize).map(|_| ()),
            self.net.send(0, REQUEST),
        ] {
            ensure(
                result != Err(Failure::Lost),
                "taking memory away ended the provider",
            )?;
            ensure(
                result == Err(Failure::NotAttached),
                "memory that is gone was used",
            )?;
        }
        DEADLINE.store(u64::MAX, Ordering::Relaxed);
        self.net
            .attach(memory)
            .map_err(|_| "attaching again failed")
    }

    /// The next provider knows nothing about the memory of this client.
    fn restart(&self, memory: &Memory) -> Outcome {
        let system = startup::channel(system::NAME);
        system::restart(&system, NAME).map_err(|_| "the provider could not be restarted")?;
        ensure(
            self.net.send(SENDING, HEADER) == Err(Failure::NotAttached),
            "the next provider uses memory that it was not lent",
        )?;
        let same = self.net.describe().map(|card| card.address);
        ensure(
            same == Ok(self.here),
            "the next provider describes another card",
        )?;
        self.net
            .attach(memory)
            .map_err(|_| "attaching again failed")
    }

    fn replacement(&self, memory: &Memory) -> Outcome {
        static RESULT: AtomicU64 = AtomicU64::new(0);
        extern "C" fn wait(service: u64) -> ! {
            let service = Channel::from_raw(service);
            let answer = service.call([RECEIVE, RECEIVING as u64, PAGE, 0]);
            let status = answer.map_or(u64::MAX, |[status, ..]| status);
            RESULT.store(status, Ordering::Release);
            kest::end_thread()
        }
        let copy = startup::channel(NAME).duplicate(rights::CALL);
        let copy = copy.map_err(|_| "no copy")?.into_raw();
        thread::spawn(self.space, self.budget, wait, copy).map_err(|_: Error| "no thread")?;
        let timer = self.budget.channel().map_err(|_| "no timer")?;
        sleep(&timer, 20_000_000);
        ensure(
            self.net.receive(RECEIVING, 100) == Err(Failure::Busy),
            "two receives waited at the same time",
        )?;
        self.net
            .attach(memory)
            .map_err(|_| "attaching again failed")?;
        sleep(&timer, 20_000_000);
        ensure(
            RESULT.load(Ordering::Acquire) == Failure::Replaced as u64,
            "a receive still waits for memory that was replaced",
        )
    }
}

fn contents(number: u16, index: usize) -> u8 {
    (usize::from(number) * 31 + index * 7 + index / 256) as u8
}
