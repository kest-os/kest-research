//! Tests whichever internet service it was started with.
//!
//! The other side is the router that QEMU simulates at 10.0.2.2. It answers
//! every ping, and it refuses every request for a file over TFTP. This protocol
//! uses UDP, so these requests and refusals test that. Another host at 10.0.2.100
//! sends back what it gets over TCP on port 7, and refuses all other connections.
#![no_std]
#![no_main]

use core::net::{Ipv4Addr, SocketAddrV4};
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};
use kest::inet::{
    ADDRESS, ATTACH, CLOSE, CONNECT, Endpoint, FINISH, FIRST_PICKED, Failure, Inet, Kind, LONGEST,
    LONGEST_ECHO, NAME, OPEN, READ, RECEIVE, SEND, WAIT, WRITE,
};
use kest::object::{Budget, Channel, Space, sleep};
use kest::testing::{Broken, Outcome, Report, VISITORS, crowd, ensure, visitors};
use kest::{Error, FOREVER, now, println, rights, startup, system, thread};

kest::main!(main);

const ROUTER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const ECHO: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 100), 7);
/// Longer than any answer from the router takes, in nanoseconds.
const PATIENCE: u64 = 5_000_000_000;
/// Time for several answers to arrive, in nanoseconds.
const MOMENT: u64 = 100_000_000;

/// Everything that a client can ask for once it is attached.
const REQUESTS: [u64; 9] = [
    OPEN, SEND, RECEIVE, WAIT, CLOSE, CONNECT, WRITE, READ, FINISH,
];

const READY: &str = "the test can run";
const EARLY: &str = "a client without memory is refused";
const WHOLE: &str = "datagrams of every length arrive whole";
const CUT: &str = "a datagram that does not fit is cut short";
const KEPT: &str = "4 datagrams are kept in order";
const ROOM: &str = "a sender hears of room, and leaves some to others";
const RULES: &str = "a request that breaks a rule changes nothing";
const WAITING: &str = "a wait ends in time and never too late";
const APART: &str = "clients cannot reach each other's endpoints";
const OLD: &str = "nothing reaches the endpoints of an old attachment";
const UDP: &str = "a datagram reaches the port that it was sent to";
const PORTS: &str = "a port of UDP belongs to one endpoint until that is closed";
const PICKED: &str = "a port that was picked is free and hard to predict";
const CONNECTS: &str = "a connection stands, or its failure is told";
const STREAM: &str = "a connection carries every byte once and in order";
const ENDS: &str = "each direction of a connection ends on its own";
const GONE: &str = "connections are closed soon after their client has ended";
const PLACES: &str = "a client can have 8 endpoints, and gives them back";
const CROWD: &str = "there is room for 32 clients";
const TAKEN: &str = "a client that takes its memory away harms only itself";
const RESTARTED: &str = "the next provider knows nothing of the client";

type Result<T> = core::result::Result<T, &'static str>;

/// A client under test, and what is needed to ask what no library would.
struct Client<'a> {
    inet: Inet<'a>,
    raw: Channel,
    budget: &'a Budget,
}

fn main() -> u64 {
    let mut report = Report::new("inet", 0);
    match run(&mut report) {
        Ok(()) => {
            report.finish();
            0
        }
        Err(Broken) => 1,
    }
}

fn run(report: &mut Report) -> core::result::Result<(), Broken> {
    let (space, budget) = (startup::space(), startup::budget());
    let service = startup::channel(NAME);
    report.holds(EARLY, early(&service))?;
    report.still(READY, start_watch(&space, &budget))?;
    let mut one = report.still(READY, Client::new(&service, 1, &space, &budget))?;
    let mut two = report.still(READY, Client::new(&service, 2, &space, &budget))?;
    let first = (one.inet.attachment(), report.still(READY, one.open())?);
    // All other tests rely on this.
    report.holds(WAITING, one.waiting(&space))?;
    report.holds(WHOLE, one.lengths())?;
    report.holds(CUT, one.cut())?;
    report.holds(KEPT, one.kept())?;
    report.holds(RULES, one.rules())?;
    report.holds(OLD, one.old_attachment())?;
    report.holds(APART, one.apart(&mut two))?;
    // What the next one sends to nobody would wake the service during these.
    report.holds(CONNECTS, one.connects(&two))?;
    report.holds(STREAM, one.stream(&two))?;
    report.holds(ENDS, one.ends())?;
    report.holds(GONE, one.gone(&service, &space))?;
    report.holds(ROOM, one.room(&mut two, &service, &space))?;
    report.holds(UDP, one.udp(&mut two))?;
    report.holds(PLACES, one.places(&mut two, &service, &space))?;
    report.holds(PORTS, one.ports(&mut two, &service, &space))?;
    report.holds(PICKED, one.picked(&two))?;
    report.holds(TAKEN, taken(&service, &space, &budget, &mut one))?;
    report.holds(VISITORS, visitors(&service, &budget, ATTACH))?;
    // The memory of three clients of this test still exists.
    let shared = report.still(READY, budget.memory(1).map_err(|_| "no memory"))?;
    let crowded = crowd(&service, &shared, 3, ATTACH, Failure::Busy as u64);
    report.holds(CROWD, crowded.and_then(|()| one.exchange(1, b"still here")))?;
    report.holds(RESTARTED, one.restarted(first))
}

fn start_watch(space: &Space, budget: &Budget) -> Outcome {
    let timer = budget.channel().map_err(|_| "no timer")?;
    let watcher = thread::spawn(space, budget, watch, timer.into_raw());
    watcher.map(|_| ()).map_err(|_| "no thread")
}

/// When a wait must have ended at the latest, if there is one.
static DEADLINE: AtomicU64 = AtomicU64::new(FOREVER);

/// End the program if a wait does not end, because this test would never know.
extern "C" fn watch(timer: u64) -> ! {
    let timer = Channel::from_raw(timer);
    loop {
        sleep(&timer, MOMENT);
        if now() > DEADLINE.load(Ordering::Relaxed) {
            println!("check inet: {WAITING}: it never ended");
            kest::exit(1);
        }
    }
}

fn refused(answer: core::result::Result<u64, u64>, failure: Failure) -> Outcome {
    let refused = answer == Err(failure as u64);
    ensure(refused, "a wrong answer to a wrong request")
}

fn early(service: &Channel) -> Outcome {
    for request in REQUESTS {
        for attachment in [0, 1, u64::MAX] {
            let answer = service.call([request, attachment, 1, ADDRESS as u64]);
            let refused = answer.map(|[status, ..]| status) == Ok(Failure::NotAttached as u64);
            ensure(refused, "it was served")?;
        }
    }
    Ok(())
}

impl<'a> Client<'a> {
    fn new(service: &Channel, badge: u64, space: &'a Space, budget: &'a Budget) -> Result<Self> {
        let failed = |_| "attaching memory failed";
        let handle = || service.badged(rights::CALL | rights::DUPLICATE, badge);
        let memory = budget.memory(1).map_err(failed)?;
        let inet = Inet::new(handle().map_err(failed)?, space, memory);
        Ok(Self {
            inet: inet.map_err(|_| "attaching memory failed")?,
            raw: handle().map_err(failed)?,
            budget,
        })
    }

    /// Send any request, valid or not.
    fn ask(&self, request: u64, a: u64, b: u64) -> core::result::Result<u64, u64> {
        let words = [request, self.inet.attachment(), a, b];
        match self.raw.call(words) {
            Ok([0, answer, ..]) => Ok(answer),
            Ok([status, ..]) => Err(status),
            Err(_) => Err(u64::MAX),
        }
    }

    fn open(&self) -> Result<Endpoint> {
        self.inet.open_echo().map_err(|_| "no endpoint")
    }

    fn close(&self, endpoint: Endpoint) -> Outcome {
        self.inet.close(endpoint).map_err(|_| "closing failed")
    }

    fn send(&mut self, endpoint: Endpoint, number: u16, data: &[u8]) -> Outcome {
        self.send_to(endpoint, SocketAddrV4::new(ROUTER, number), data)
    }

    /// Send, however long it takes until there is room.
    fn send_to(&mut self, endpoint: Endpoint, to: SocketAddrV4, data: &[u8]) -> Outcome {
        let end = now() + PATIENCE;
        loop {
            match self.inet.send(endpoint, to, data) {
                Ok(()) => return Ok(()),
                Err(Failure::Again) => self.pause(end)?,
                Err(_) => return Err("a send failed"),
            }
        }
    }

    fn wait(&mut self, deadline: u64) -> Result<bool> {
        DEADLINE.store(deadline + PATIENCE, Ordering::Relaxed);
        let changed = self.inet.wait(deadline).map_err(|_| "a wait failed");
        DEADLINE.store(FOREVER, Ordering::Relaxed);
        changed
    }

    fn pause(&mut self, end: u64) -> Outcome {
        self.wait(end)?;
        ensure(now() < end, "it takes too long")
    }

    /// Wait for the next answer. Returns its number and the length of its data.
    fn receive(&mut self, endpoint: Endpoint, data: &mut [u8]) -> Result<(u16, usize)> {
        let end = now() + PATIENCE;
        loop {
            match self.inet.receive(endpoint, data) {
                Ok((from, length)) => {
                    ensure(*from.ip() == ROUTER, "someone else has answered")?;
                    return Ok((from.port(), length));
                }
                Err(Failure::Again) => self.pause(end)?,
                Err(_) => return Err("a receive failed"),
            }
        }
    }

    /// Send a ping from an endpoint of its own, and get its answer.
    fn exchange(&mut self, number: u16, data: &[u8]) -> Outcome {
        let endpoint = self.open()?;
        self.send(endpoint, number, data)?;
        self.answered(endpoint, number, data)?;
        self.close(endpoint)
    }

    fn answered(&mut self, endpoint: Endpoint, number: u16, data: &[u8]) -> Outcome {
        let mut answer = [0; LONGEST_ECHO];
        let (found, length) = self.receive(endpoint, &mut answer)?;
        ensure(found == number, "another ping was answered")?;
        ensure(&answer[..length] == data, "the data has changed")
    }

    fn is_empty(&self, endpoint: Endpoint) -> bool {
        self.inet.receive(endpoint, &mut []) == Err(Failure::Again)
    }

    fn sleep(&self) -> Outcome {
        let timer = self.budget.channel().map_err(|_| "no timer")?;
        sleep(&timer, MOMENT);
        Ok(())
    }

    fn lengths(&mut self) -> Outcome {
        let mut data = [0; LONGEST_ECHO];
        for (at, byte) in data.iter_mut().enumerate() {
            *byte = (at * 7 + at / 256) as u8;
        }
        let endpoint = self.open()?;
        ensure(self.is_empty(endpoint), "a new endpoint is not empty")?;
        let lengths = (0..40).chain((40..LONGEST_ECHO).step_by(97));
        for (number, length) in lengths.chain([LONGEST_ECHO - 1, LONGEST_ECHO]).enumerate() {
            self.send(endpoint, number as u16, &data[..length])?;
            // It has been taken, so this must not change it.
            self.inet.memory().copy_in(ADDRESS, &[0xee; 64]);
            self.answered(endpoint, number as u16, &data[..length])?;
        }
        ensure(self.is_empty(endpoint), "an answer came twice")?;
        self.close(endpoint)
    }

    fn cut(&mut self) -> Outcome {
        let endpoint = self.open()?;
        for room in [0, 1, 9] {
            self.send(endpoint, 1, b"a long answer")?;
            let mut data = [0; 9];
            let (_, length) = self.receive(endpoint, &mut data[..room])?;
            ensure(length == 13, "its whole length is not told")?;
            ensure(
                data[..room] == b"a long answer"[..room],
                "the data is wrong",
            )?;
            ensure(self.is_empty(endpoint), "the rest came later")?;
        }
        self.close(endpoint)
    }

    fn kept(&mut self) -> Outcome {
        let endpoint = self.open()?;
        // The first answer shows that the way is known, so that none has to
        // wait for that.
        self.send(endpoint, 0, &[])?;
        self.answered(endpoint, 0, &[])?;
        for number in 1..=20 {
            self.send(endpoint, number, &[number as u8])?;
        }
        self.sleep()?;
        for number in 1..=4 {
            ensure(!self.is_empty_after(endpoint, number)?, "one is missing")?;
        }
        while !self.is_empty(endpoint) {}
        // An endpoint that was full works again.
        self.send(endpoint, 21, b"again")?;
        self.answered(endpoint, 21, b"again")?;
        self.close(endpoint)
    }

    /// Take one answer that has arrived, without a wait. Returns whether there
    /// was none.
    fn is_empty_after(&self, endpoint: Endpoint, number: u16) -> Result<bool> {
        let mut data = [0; 1];
        match self.inet.receive(endpoint, &mut data) {
            Ok((from, 1)) if from.port() == number && data[0] == number as u8 => Ok(false),
            Err(Failure::Again) => Ok(true),
            _ => Err("they are out of order"),
        }
    }

    fn rules(&mut self) -> Outcome {
        let endpoint = self.open()?;
        let number = endpoint.0;
        let good = (ADDRESS + 1) as u64;
        refused(self.ask(0, 0, 0), Failure::Invalid)?;
        refused(self.ask(FINISH + 1, 0, 0), Failure::Invalid)?;
        let (echo, udp) = (Kind::Echo as u64, Kind::Udp as u64);
        for (kind, port) in [
            (0, 0),
            (99, 0),
            (u64::MAX, 0),
            (echo, 1),
            (echo, 1 << 16),
            (udp, 1 << 16),
            (udp, u64::MAX),
        ] {
            refused(self.ask(OPEN, kind, port), Failure::Invalid)?;
        }
        for request in [SEND, RECEIVE] {
            for span in [
                0,
                ADDRESS as u64 - 1,
                kest::PAGE + 1,
                kest::PAGE << 32 | good,
                (kest::PAGE - good + 1) << 32 | good,
                u64::MAX,
            ] {
                refused(self.ask(request, number, span), Failure::Invalid)?;
            }
            refused(self.ask(request, number + 1, good), Failure::NotFound)?;
            refused(self.ask(request, 0, good), Failure::NotFound)?;
        }
        refused(self.ask(CLOSE, number + 1, 0), Failure::NotFound)?;
        refused(
            self.ask(SEND, number, (ADDRESS + LONGEST_ECHO + 1) as u64),
            Failure::TooLong,
        )?;
        // An address that stands for no IPv4 address.
        self.inet.memory().copy_in(0, &[0x20; ADDRESS]);
        refused(self.ask(SEND, number, good), Failure::Unreachable)?;
        for address in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(10, 0, 2, 255),
            Ipv4Addr::new(224, 0, 0, 1),
        ] {
            let sent = self
                .inet
                .send(endpoint, SocketAddrV4::new(address, 1), b"x");
            ensure(sent == Err(Failure::Unreachable), "it was sent to nobody")?;
        }
        ensure(self.is_empty(endpoint), "something has arrived")?;
        self.close(endpoint)?;
        refused(self.ask(CLOSE, number, 0), Failure::NotFound)?;
        self.exchange(2, b"it still works")
    }

    fn waiting(&mut self, space: &Space) -> Outcome {
        let failed = |_| "a wait failed";
        let endpoint = self.open()?;
        // Whatever happened before no longer counts after this.
        while self.wait(now())? {}
        let start = now();
        let changed = self.wait(start + MOMENT)?;
        ensure(!changed, "a wait ended although nothing happened")?;
        ensure(now() >= start + MOMENT, "a wait ended too early")?;
        ensure(now() < start + PATIENCE, "a wait ended much too late")?;

        // An answer that arrives before the wait begins must end it at once.
        self.send(endpoint, 1, &[])?;
        self.sleep()?;
        let start = now();
        let changed = self.wait(start + PATIENCE)?;
        let late = now() - start > PATIENCE / 2;
        ensure(changed && !late, "a wait missed what came before it")?;
        self.answered(endpoint, 1, &[])?;

        // Another thread waits meanwhile. Neither this one nor another client
        // has to wait for that, and only one wait is open at a time.
        static ENDED: AtomicU64 = AtomicU64::new(0);
        extern "C" fn wait(raw: u64) -> ! {
            let raw = Channel::from_raw(raw);
            let [attachment, revision] = WORDS.each_ref().map(|word| word.load(Ordering::Relaxed));
            let answer = raw.call([WAIT, attachment, revision, FOREVER]);
            ENDED.store(
                1 + answer.map_or(u64::MAX - 1, |[status, ..]| status),
                Ordering::Release,
            );
            kest::end_thread()
        }
        static WORDS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
        while self.wait(now())? {}
        let revision = self.ask(WAIT, u64::MAX, 0).map_err(|_| "a wait failed")?;
        for (word, value) in WORDS.iter().zip([self.inet.attachment(), revision]) {
            word.store(value, Ordering::Relaxed);
        }
        let copy = self.raw.duplicate(rights::CALL).map_err(|_| "no handle")?;
        let spawned = thread::spawn(space, self.budget, wait, copy.into_raw());
        spawned.map_err(|_: Error| "no thread")?;
        self.sleep()?;
        ensure(
            ENDED.load(Ordering::Acquire) == 0,
            "a wait ended for no reason",
        )?;
        let second = self.ask(WAIT, revision, now() + MOMENT);
        ensure(second == Err(Failure::Busy as u64), "two waits are open")?;
        ensure(self.is_empty(endpoint), "something has arrived")?;
        // Attaching again ends it.
        self.inet.attach_again().map_err(failed)?;
        self.sleep()?;
        let ended = ENDED.load(Ordering::Acquire);
        ensure(ended == 1 + Failure::Replaced as u64, "an old wait goes on")
    }

    fn apart(&mut self, other: &mut Self) -> Outcome {
        let [mine, theirs] = [self.open()?, other.open()?];
        for endpoint in [mine, theirs] {
            // Each tries that of the other.
            let me = if endpoint == mine {
                &mut *other
            } else {
                &mut *self
            };
            let sent = me.inet.send(endpoint, SocketAddrV4::new(ROUTER, 1), b"x");
            ensure(sent == Err(Failure::NotFound), "one sent for the other")?;
            let received = me.inet.receive(endpoint, &mut []);
            ensure(
                received == Err(Failure::NotFound),
                "one received for the other",
            )?;
            let closed = me.inet.close(endpoint);
            ensure(closed == Err(Failure::NotFound), "one closed for the other")?;
        }
        // An attachment is no more than a name, and the badge counts.
        let words = [CLOSE, other.inet.attachment(), theirs.0, 0];
        let answer = self.raw.call(words).map(|[status, ..]| status);
        ensure(
            answer == Ok(Failure::NotAttached as u64),
            "a name was enough",
        )?;

        // Both ping with the same number at the same time.
        for number in 0..50 {
            self.send(mine, number, b"mine")?;
            other.send(theirs, number, b"theirs")?;
            other.answered(theirs, number, b"theirs")?;
            self.answered(mine, number, b"mine")?;
        }
        self.close(mine)?;
        other.send(theirs, 60, b"alone")?;
        other.answered(theirs, 60, b"alone")?;
        other.close(theirs)
    }

    /// Send to addresses that nobody has, until there is no more room. A
    /// provider may keep what is sent there until it gives up. Returns where the
    /// refused datagram should have gone, if one was.
    fn fill(&mut self, endpoint: Endpoint, hosts: Range<u8>) -> Result<Option<SocketAddrV4>> {
        for host in hosts {
            let to = SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, host), 1);
            match self.inet.send(endpoint, to, b"to nobody") {
                Ok(()) => {}
                Err(Failure::Again) => return Ok(Some(to)),
                Err(_) => return Err("a send failed"),
            }
        }
        Ok(None)
    }

    fn room(&mut self, other: &mut Self, service: &Channel, space: &Space) -> Outcome {
        let budget = self.budget.create(4, 8).map_err(|_| "no budget")?;
        let mut short = Client::new(service, 4, space, &budget)?;
        let endpoint = short.open()?;
        short.fill(endpoint, 50..100)?;
        drop(short);
        budget.destroy().map_err(|_| "no budget")?;
        // The next client may be kept in the same place as that one.
        let budget = self.budget.create(4, 8).map_err(|_| "no budget")?;
        let next = Client::new(service, 5, space, &budget)?;
        let to = SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 200), 1);
        let sent = next.inet.send(next.open()?, to, b"to nobody");
        ensure(sent.is_ok(), "it pays for a client that has ended")?;
        drop(next);
        budget.destroy().map_err(|_| "no budget")?;

        let endpoint = self.open()?;
        if let Some(to) = self.fill(endpoint, 101..200)? {
            other.exchange(7, b"not in the way")?;
            // Nothing arrives here that could end the wait.
            self.send_to(endpoint, to, b"to nobody")?;
        }
        self.close(endpoint)
    }

    fn open_udp(&self, port: u16) -> Result<Endpoint> {
        let opened = self.inet.open_udp(port);
        let (endpoint, found) = opened.map_err(|_| "the port cannot be opened")?;
        ensure(port == found, "it has another port")?;
        Ok(endpoint)
    }

    /// Ask the router for a file, and get its refusal.
    fn ask_for_file(&mut self, endpoint: Endpoint) -> Outcome {
        self.ask_with(endpoint, b"\x00\x01no-such-file\x00octet\x00")
    }

    /// Send a request to read a file, as RFC 1350 defines it.
    fn ask_with(&mut self, endpoint: Endpoint, request: &[u8]) -> Outcome {
        const TFTP: u16 = 69;
        const REFUSAL: &[u8] = b"\x00\x05\x00\x02Access violation\x00";
        self.send(endpoint, TFTP, request)?;
        let mut answer = [0; 64];
        let (from, length) = self.receive(endpoint, &mut answer)?;
        let whole = answer.get(..length) == Some(REFUSAL);
        ensure(from == TFTP && whole, "another answer has arrived")
    }

    fn udp(&mut self, other: &mut Self) -> Outcome {
        let [mine, theirs] = [self.open_udp(1000)?, other.open_udp(1001)?];
        let echo = self.open()?;
        for _ in 0..20 {
            self.ask_for_file(mine)?;
            ensure(other.is_empty(theirs), "the other one got the answer")?;
            other.ask_for_file(theirs)?;
            ensure(self.is_empty(mine), "the other one got the answer")?;
        }
        ensure(self.is_empty(echo), "something came as a ping")?;
        // The router does not say how long the request was. Only the tests on the
        // host compare that.
        let mut longest = [b'x'; LONGEST];
        longest[..2].copy_from_slice(&[0, 1]);
        longest[LONGEST - 7..].copy_from_slice(b"\x00octet\x00");
        self.ask_with(mine, &longest)?;
        let to = SocketAddrV4::new(ROUTER, 69);
        let sent = self.inet.send(mine, to, &[0; LONGEST + 1]);
        ensure(sent == Err(Failure::TooLong), "it sends too much")?;
        let nowhere = SocketAddrV4::new(ROUTER, 0);
        let sent = self.inet.send(mine, nowhere, b"to no port");
        ensure(sent == Err(Failure::Unreachable), "it was sent to port 0")?;
        [mine, echo].iter().try_for_each(|it| self.close(*it))?;
        other.close(theirs)
    }

    fn ports(&mut self, other: &mut Self, service: &Channel, space: &Space) -> Outcome {
        let mine = self.open_udp(1000)?;
        for client in [&*self, &*other] {
            let second = client.inet.open_udp(1000);
            ensure(second == Err(Failure::InUse), "two have the same port")?;
        }
        self.close(mine)?;
        // Each time the one before has gone in another way.
        let theirs = other.open_udp(1000)?;
        other.ask_for_file(theirs)?;
        other.inet.attach_again().map_err(|_| "attaching failed")?;
        let budget = self.budget.create(4, 8).map_err(|_| "no budget")?;
        Client::new(service, 4, space, &budget)?.open_udp(1000)?;
        budget.destroy().map_err(|_| "no budget")?;
        let mine = self.open_udp(1000)?;
        self.ask_for_file(mine)?;
        self.close(mine)
    }

    fn picked(&mut self, other: &Self) -> Outcome {
        let mut open = [None; 8];
        for place in &mut open {
            *place = Some(self.inet.open_udp(0).map_err(|_| "no port was picked")?);
        }
        let open = open.map(|it| it.expect("each place was filled"));
        for (index, (endpoint, port)) in open.into_iter().enumerate() {
            ensure(port >= FIRST_PICKED, "it has a meaning of its own")?;
            let mut others = open[..index].iter();
            ensure(others.all(|(_, other)| *other != port), "one came twice")?;
            let second = other.inet.open_udp(port);
            ensure(second == Err(Failure::InUse), "it has another port")?;
            self.ask_for_file(endpoint)?;
            // The port is free now, unless it belonged to another endpoint.
            self.close(endpoint)?;
            other.close(other.open_udp(port)?)?;
        }
        let steps = open.windows(2).map(|it| it[1].1.wrapping_sub(it[0].1));
        let same = steps.clone().zip(steps.skip(1)).all(|(a, b)| a == b);
        ensure(!same, "they follow each other")
    }

    /// Open an endpoint and begin to connect it.
    fn connect(&self, to: SocketAddrV4) -> Result<Endpoint> {
        let endpoint = self.inet.open_tcp().map_err(|_| "no endpoint")?;
        let connected = self.inet.connect(endpoint, to);
        connected.map_err(|_| "it does not connect")?;
        Ok(endpoint)
    }

    /// Wait until a connection stands. Returns why it does not.
    fn outcome(&mut self, endpoint: Endpoint) -> Result<core::result::Result<usize, Failure>> {
        let end = now() + PATIENCE;
        loop {
            match self.inet.write(endpoint, b"") {
                Err(Failure::Again) => self.pause(end)?,
                outcome => return Ok(outcome),
            }
        }
    }

    /// Read what arrives next. Returns how much that is.
    fn read(&mut self, endpoint: Endpoint, data: &mut [u8]) -> Result<usize> {
        let end = now() + PATIENCE;
        loop {
            match self.inet.read(endpoint, data) {
                Err(Failure::Again) => self.pause(end)?,
                read => return read.map_err(|_| "a read failed"),
            }
        }
    }

    fn connects(&mut self, other: &Self) -> Outcome {
        let mut byte = [0];
        // The ports of TCP are others than those of UDP.
        let udp = other.open_udp(1000)?;
        let kind = Kind::Tcp as u64;
        let tcp = self.ask(OPEN, kind, 1000);
        let tcp = tcp.map_err(|_| "a port of UDP stands in the way")?;
        for client in [&*self, other] {
            refused(client.ask(OPEN, kind, 1000), Failure::InUse)?;
        }
        self.close(Endpoint(tcp))?;
        other.close(udp)?;

        let endpoint = self.inet.open_tcp().map_err(|_| "no endpoint")?;
        let early = self.inet.write(endpoint, b"");
        ensure(early == Err(Failure::Invalid), "it writes to nobody")?;
        let whole = ADDRESS as u64;
        for span in [0, whole - 1, whole + 1, kest::PAGE << 32 | whole, u64::MAX] {
            refused(self.ask(CONNECT, endpoint.0, span), Failure::Invalid)?;
        }
        for (address, port) in [([10, 0, 2, 15], 7), ([0; 4], 7), ([10, 0, 2, 100], 0)] {
            let to = SocketAddrV4::new(address.into(), port);
            let refused = self.inet.connect(endpoint, to);
            ensure(
                refused == Err(Failure::Unreachable),
                "it connects to nobody",
            )?;
        }
        // None of these has changed anything.
        let connected = self.inet.connect(endpoint, ECHO);
        ensure(connected == Ok(()), "it does not connect")?;
        ensure(self.outcome(endpoint)? == Ok(0), "it does not stand")?;
        let empty = self.inet.read(endpoint, &mut byte);
        ensure(empty == Err(Failure::Again), "something has arrived")?;
        let twice = self.inet.connect(endpoint, ECHO);
        ensure(twice == Err(Failure::Invalid), "it connects twice")?;
        // Neither another client nor a request for datagrams finds it.
        let hidden = [
            other.inet.write(endpoint, b"x").err(),
            other.inet.read(endpoint, &mut byte).err(),
            other.inet.finish(endpoint).err(),
            other.inet.close(endpoint).err(),
            self.inet.send(endpoint, ECHO, b"x").err(),
        ];
        let hidden = hidden.iter().all(|it| *it == Some(Failure::NotFound));
        ensure(hidden, "someone else uses it")?;
        refused(self.ask(READ, endpoint.0, 0), Failure::Invalid)?;
        for request in [WRITE, READ] {
            for span in [kest::PAGE + 1, kest::PAGE << 32 | 1, u64::MAX] {
                refused(self.ask(request, endpoint.0, span), Failure::Invalid)?;
            }
        }
        // Nothing has happened to it. The answer ends a wait, however soon it comes.
        while self.wait(now())? {}
        let wrote = self.inet.write(endpoint, b"x");
        ensure(wrote == Ok(1), "it takes no bytes")?;
        self.pause(now() + PATIENCE)?;
        let read = self.read(endpoint, &mut byte)?;
        ensure((read, byte) == (1, *b"x"), "it got another answer")?;
        self.close(endpoint)?;
        let closed = self.inet.write(endpoint, b"");
        ensure(closed == Err(Failure::NotFound), "it is still open")?;

        let endpoint = self.connect(SocketAddrV4::new(*ECHO.ip(), 9))?;
        for _ in 0..2 {
            let wrote = self.outcome(endpoint)?;
            ensure(wrote == Err(Failure::Refused), "it hides the refusal")?;
            let read = self.inet.read(endpoint, &mut byte);
            ensure(read == Err(Failure::Refused), "a read tells another")?;
        }
        self.close(endpoint)
    }

    /// Two clients send different streams at the same time, in pieces of many
    /// lengths.
    fn stream(&self, other: &Self) -> Outcome {
        const BYTES: usize = 100_000;
        let byte = |client: usize, at: usize| (at + at / 251 + client * 100) as u8;
        let clients = [self, other];
        let endpoints = [self.connect(ECHO)?, other.connect(ECHO)?];
        let [mut written, mut read] = [[0; 2]; 2];
        let mut data = [0; 4096];
        let end = now() + 2 * PATIENCE;
        while read != [BYTES; 2] {
            ensure(now() < end, "it takes too long")?;
            for number in 0..2 {
                let (client, endpoint) = (&clients[number].inet, endpoints[number]);
                let at = written[number];
                let length = (at * 7 % 4096 + 1).min(BYTES - at);
                for (index, place) in data[..length].iter_mut().enumerate() {
                    *place = byte(number, at + index);
                }
                match client.write(endpoint, &data[..length]) {
                    Ok(count) => written[number] += count,
                    Err(Failure::Again) => {}
                    Err(_) => return Err("a write failed"),
                }
                let at = read[number];
                let length = at * 5 % 4096 + 1;
                match client.read(endpoint, &mut data[..length]) {
                    Ok(0) => return Err("it has ended"),
                    Ok(count) => {
                        let mut bytes = data[..count].iter().enumerate();
                        let right = bytes.all(|(index, it)| *it == byte(number, at + index));
                        ensure(right, "other bytes have arrived")?;
                        read[number] += count;
                    }
                    Err(Failure::Again) => {}
                    Err(_) => return Err("a read failed"),
                }
            }
        }
        for (client, endpoint) in clients.iter().zip(endpoints) {
            client.close(endpoint)?;
        }
        Ok(())
    }

    fn ends(&mut self) -> Outcome {
        let endpoint = self.connect(ECHO)?;
        ensure(self.outcome(endpoint)? == Ok(0), "it does not stand")?;
        let wrote = self.inet.write(endpoint, b"the last bytes");
        ensure(wrote == Ok(14), "it takes no bytes")?;
        ensure(self.inet.finish(endpoint) == Ok(()), "it does not end")?;
        let more = self.inet.write(endpoint, b"more");
        ensure(more == Err(Failure::Invalid), "it writes after the end")?;
        // The other side sends everything back, and then ends too.
        let (mut data, mut length) = ([0; 20], 0);
        loop {
            match self.read(endpoint, &mut data[length..])? {
                0 => break,
                count => length += count,
            }
        }
        ensure(&data[..length] == b"the last bytes", "other bytes came")?;
        let again = self.inet.read(endpoint, &mut data);
        ensure(again == Ok(0), "it has not ended for ever")?;
        self.close(endpoint)
    }

    /// A closed connection keeps its place until the other side has answered. So a
    /// client that finds all places free at once had them closed before it came.
    fn gone(&self, service: &Channel, space: &Space) -> Outcome {
        let connect_and_end = || {
            let budget = self.budget.create(4, 8).map_err(|_| "no budget")?;
            let mut client = Client::new(service, 5, space, &budget)?;
            for _ in 0..8 {
                let endpoint = client.connect(ECHO)?;
                ensure(client.outcome(endpoint)? == Ok(0), "it does not stand")?;
            }
            drop(client);
            budget.destroy().map_err(|_| "no budget")
        };
        connect_and_end()?;
        (0..15).try_for_each(|_| self.sleep())?;
        connect_and_end()
    }

    fn old_attachment(&mut self) -> Outcome {
        let old = self.open()?;
        let before = self.inet.attachment();
        self.send(old, 1, b"old")?;
        self.inet.attach_again().map_err(|_| "attaching failed")?;
        let new = self.open()?;
        ensure(self.inet.attachment() != before, "two have the same number")?;
        // A thread may still hold requests that were meant for before.
        for endpoint in [old, new] {
            for request in REQUESTS {
                let words = [request, before, endpoint.0, ADDRESS as u64];
                let answer = self.raw.call(words).map(|[status, ..]| status);
                let refused = answer == Ok(Failure::NotAttached as u64);
                ensure(refused, "an old request was carried out")?;
            }
        }
        let gone = self.inet.receive(old, &mut []);
        ensure(gone == Err(Failure::NotFound), "an endpoint is still open")?;
        self.sleep()?;
        ensure(self.is_empty(new), "it got the answer of another")?;
        self.send(new, 1, b"new")?;
        self.answered(new, 1, b"new")?;
        self.close(new)
    }

    fn places(&mut self, last: &mut Self, service: &Channel, space: &Space) -> Outcome {
        // Others open everything that is left, end without a word, and leave it
        // to a client that was there before.
        for kind in [Kind::Echo, Kind::Udp, Kind::Tcp].map(|kind| kind as u64) {
            let mut open = [Endpoint(0); 8];
            for place in &mut open {
                let opened = self.ask(OPEN, kind, 0);
                *place = Endpoint(opened.map_err(|_| "it cannot have 8")?);
            }
            let budget = self.budget.create(64, 128).map_err(|_| "no budget")?;
            let mut others = [const { None }; 28];
            let mut count = open.len();
            let mut full = false;
            for (badge, place) in (100..).zip(&mut others) {
                let other = place.insert(Client::new(service, badge, space, &budget)?);
                let opened = (0..8).filter(|_| other.ask(OPEN, kind, 0).is_ok());
                let opened = opened.count();
                count += opened;
                full = opened < 8;
                if full {
                    break;
                }
            }
            ensure(!full || count >= 64, "there is no room for 64")?;
            if full {
                refused(last.ask(OPEN, kind, 0), Failure::Busy)?;
            }
            drop(others);
            budget.destroy().map_err(|_| "no budget")?;
            let opened = last.ask(OPEN, kind, 0);
            last.close(Endpoint(opened.map_err(|_| "there is no room again")?))?;
            last.exchange(6, b"there is room again")?;
            for (number, endpoint) in (0..).zip(open) {
                if kind == Kind::Echo as u64 {
                    self.send(endpoint, number, b"mine")?;
                    self.answered(endpoint, number, b"mine")?;
                }
                self.close(endpoint)?;
            }
        }
        Ok(())
    }

    /// `first` is the first attachment of this client and its first endpoint.
    fn restarted(&mut self, first: (u64, Endpoint)) -> Outcome {
        let endpoint = self.open()?;
        let before = self.inet.attachment();
        let system = startup::channel(system::NAME);
        system::restart(&system, NAME).map_err(|_| "it cannot be restarted")?;
        let refused = self.inet.receive(endpoint, &mut []);
        ensure(refused == Err(Failure::NotAttached), "it was served")?;
        self.inet.attach_again().map_err(|_| "attaching failed")?;
        ensure(self.inet.attachment() != before, "a number came twice")?;
        let gone = self.inet.receive(endpoint, &mut []);
        ensure(gone == Err(Failure::NotFound), "an endpoint is still open")?;
        // A provider that only counts would give the same numbers again.
        let (attachment, endpoint) = first;
        ensure(self.open()? != endpoint, "an endpoint has an old number")?;
        let words = [OPEN, attachment, Kind::Echo as u64, 0];
        let answer = self.raw.call(words).map(|[status, ..]| status);
        let refused = answer == Ok(Failure::NotAttached as u64);
        ensure(refused, "an attachment has an old number")?;
        self.exchange(3, b"after a restart")
    }
}

/// Lend memory and take it away while an answer waits.
fn taken(service: &Channel, space: &Space, budget: &Budget, other: &mut Client<'_>) -> Outcome {
    let failed = |_| "the test cannot run";
    let short = budget.create(2, 4).map_err(failed)?;
    let (raw, attachment, endpoint) = {
        let mut client = Client::new(service, 3, space, &short)?;
        let mut endpoint = client.open()?;
        for _ in 1..8 {
            endpoint = client.open()?;
        }
        client.send(endpoint, 1, b"an answer waits")?;
        client.sleep()?;
        (client.raw, client.inet.attachment(), endpoint)
    };
    short.destroy().map_err(failed)?;
    let ask = |request, a, b| {
        let answer = raw.call([request, attachment, a, b]);
        answer.map_or(0, |[status, ..]| status)
    };
    for request in [SEND, RECEIVE] {
        let status = ask(request, endpoint.0, ADDRESS as u64);
        let refused = status == Failure::NotAttached as u64;
        ensure(refused, "memory that is gone was used")?;
    }
    other.exchange(4, b"unharmed")?;
    // When a provider looks for room, it may find that this very client has
    // ended.
    let status = ask(OPEN, Kind::Echo as u64, 0);
    let refused = [Failure::NotAttached, Failure::Busy].map(|failure| failure as u64);
    ensure(refused.contains(&status), "it got a ninth endpoint")?;
    Client::new(service, 3, space, budget)?.exchange(5, b"back again")
}
