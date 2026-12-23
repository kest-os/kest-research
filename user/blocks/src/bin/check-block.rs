//! Tests whichever block provider it was started with. The first argument is
//! the number of sectors that its disk has, or a special case of the disk.
//! The second is the seed that a failed test printed, to repeat it.
#![no_std]
#![no_main]

use kest::block::{
    ATTACH, Block, DESCRIBE, Description, FLUSH, Failure, NAME, READ, Result, SECTOR, WRITE,
};
use kest::map::table;
use kest::object::{Budget, Channel, Memory, Space};
use kest::testing::{
    Broken, Outcome, Random, Report, TAKEN, THEFTS, Thief, VISITORS, crowd, ensure, visitors,
};
use kest::{PAGE, now, println, rights, startup, system};

kest::main!(main);

const PAGES: u64 = 8;
/// The most sectors that one request can name.
const MOST: usize = (PAGES * PAGE) as usize / SECTOR;
const ROUNDS: usize = 600;

const READY: &str = "the test can run";
const UNATTACHED: &str = "a client without memory is refused";
const DESCRIBED: &str = "the description fits the disk";
const HOSTILE: &str = "a client that takes its memory away harms only itself";
const CONTENTS: &str = "a read returns the last write and nothing else";
const RULES: &str = "a request that breaks a rule changes nothing";
const REPLACED: &str = "attaching again replaces the memory of one client";
const CROWD: &str = "there is room for 32 clients";
const FLUSHED: &str = "flushed sectors survive the provider";
const READ_ONLY: &str = "a read-only disk is never written";
const FAILED_FLUSH: &str = "a flush that fails is not hidden";

fn main() -> u64 {
    let arguments = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let mut arguments = arguments.split_whitespace();
    let case = arguments.next().unwrap_or("");
    let service = startup::channel(NAME);
    if case == "unsupported" {
        let answer = service.call([DESCRIBE, 0, 0, 0]);
        assert_eq!(answer, Err(kest::Error::Gone));
        println!("block: no provider");
        return 0;
    }
    let seed = arguments.next().and_then(|word| word.parse().ok());
    let seed = seed.unwrap_or_else(now) | 1;
    let mut report = Report::new("block", seed);
    let result = match case.parse() {
        Ok(sectors) => run(&service, sectors, seed, &mut report),
        Err(_) => special(&service, case, &mut report),
    };
    match result {
        Ok(()) => {
            report.finish();
            0
        }
        Err(Broken) => 1,
    }
}

/// Disks that refuse a part of what others do.
fn special(service: &Channel, case: &str, report: &mut Report) -> core::result::Result<(), Broken> {
    let space = startup::space();
    let budget = startup::budget();
    let client = report.still(READY, Client::new(service, 1, &space, &budget))?;
    let disk = client.block.describe().map_err(|_| "no description");
    let disk = report.still(DESCRIBED, disk)?;
    match case {
        "read-only" => {
            let fits = ensure(disk.read_only, "it does not say that it is read-only");
            report.holds(DESCRIBED, fits)?;
            report.holds(READ_ONLY, client.cannot_write())
        }
        "flush-error" => {
            let fits = ensure(
                !disk.read_only && !disk.volatile,
                "it loses or refuses writes",
            );
            report.holds(DESCRIBED, fits)?;
            report.holds(FAILED_FLUSH, client.cannot_flush())
        }
        _ => report.still(READY, Err("the first argument must describe the disk")),
    }
}

/// What a sector must contain after its `version`th write. Every word of
/// eight bytes depends on the sector, the version and its own place.
fn pattern(sector: usize, version: u32, word: usize) -> u64 {
    if version == 0 {
        return 0;
    }
    let mixed = (sector as u64 + 1)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(u64::from(version).wrapping_mul(0xc2b2_ae3d_27d4_eb4f))
        .wrapping_add((word as u64).wrapping_mul(0x1656_67b1_9e37_79f9));
    mixed ^ (mixed >> 29)
}

struct Client<'a> {
    block: Block<'a>,
    memory: Memory,
}

impl<'a> Client<'a> {
    fn new(service: &Channel, badge: u64, space: &'a Space, budget: &Budget) -> Outcome<Self> {
        let service = service.badged(rights::CALL, badge);
        let service = service.map_err(|_| "no handle")?;
        let memory = budget.memory(PAGES).map_err(|_| "no memory for the test")?;
        let block = Block::new(service, space, &memory).map_err(|_| "attaching memory failed")?;
        Ok(Self { block, memory })
    }

    fn cannot_write(&self) -> Outcome {
        self.fill(0, 1, 1);
        let refused = self.raw(WRITE, 1, 1, 0) == Err(Failure::ReadOnly);
        ensure(refused, "a write was not refused")?;
        ensure(self.holds(0, 1, 1), "a refused write changed the memory")?;
        self.raw(READ, 1, 1, 0).map_err(|_| "a read failed")?;
        ensure(self.holds(0, 1, 0), "a refused write changed the disk")
    }

    fn cannot_flush(&self) -> Outcome {
        self.fill(0, 1, 1);
        self.raw(WRITE, 1, 1, 0).map_err(|_| "a write failed")?;
        let failed = self.block.flush() == Err(Failure::Device);
        ensure(failed, "nobody was told")?;
        self.fill(0, 1, 0);
        self.raw(READ, 1, 1, 0).map_err(|_| "a read failed")?;
        ensure(self.holds(0, 1, 1), "the write is gone")
    }

    fn fill(&self, offset: usize, sector: usize, version: u32) {
        for word in 0..SECTOR / 8 {
            let value = pattern(sector, version, word);
            self.block.memory.write(offset + word * 8, value);
        }
    }

    fn holds(&self, offset: usize, sector: usize, version: u32) -> bool {
        (0..SECTOR / 8).all(|word| {
            let value: u64 = self.block.memory.read(offset + word * 8);
            value == pattern(sector, version, word)
        })
    }

    /// The old provider may still have taken the first attempt.
    fn attach_again(&self) -> Outcome {
        loop {
            match self.block.attach(&self.memory) {
                Ok(()) => return Ok(()),
                Err(Failure::Lost) => {}
                Err(_) => return Err("attaching after a restart failed"),
            }
        }
    }

    fn raw(&self, request: u64, sector: u64, count: u64, offset: u64) -> Result<()> {
        self.block.ask([request, sector, count, offset]).map(|_| ())
    }
}

/// Overwrite the disk and test each promise.
fn run(
    service: &Channel,
    expected: u64,
    seed: u64,
    report: &mut Report,
) -> core::result::Result<(), Broken> {
    let (space, budget) = (startup::space(), startup::budget());
    report.holds(UNATTACHED, unattached(service))?;
    let first = report.still(READY, Client::new(service, 1, &space, &budget))?;
    let second = report.still(READY, Client::new(service, 2, &space, &budget))?;
    let clients = [first, second];
    let disk = report.holds(DESCRIBED, described(&clients, expected))?;
    report.holds(HOSTILE, hostile_memory(&clients[1], &budget))?;

    let versions = table(&space, &budget, disk.sectors as usize, || 0);
    let versions = report.still(READY, versions.map_err(|_| "no memory for the test"))?;
    let mut model = Model {
        versions,
        disk,
        random: Random(seed),
    };
    report.holds(CONTENTS, model.requests(&clients))?;
    report.holds(TAKEN, model.thefts(&clients, &space, &budget))?;
    report.holds(RULES, refusals(&clients[0], &model))?;
    report.holds(REPLACED, attach_again(&clients, &model, &budget))?;
    report.holds(VISITORS, visitors(service, &budget, ATTACH))?;
    report.holds(CROWD, full(service, &clients, &model))?;
    if !disk.volatile {
        report.holds(FLUSHED, model.restarts(&clients))?;
    }
    Ok(())
}

/// A request before any memory is attached has nowhere to go.
fn unattached(service: &Channel) -> Outcome {
    let client = service.badged(rights::CALL, 1).map_err(|_| "no handle")?;
    for request in [READ, WRITE, FLUSH] {
        let early = client.call([request, 0, 1, 0]);
        let refused = matches!(early, Ok([status, ..]) if status == Failure::NotAttached as u64);
        ensure(refused, "it was served")?;
    }
    Ok(())
}

fn described(clients: &[Client<'_>; 2], sectors: u64) -> Outcome<Description> {
    let disk = clients[0].block.describe().map_err(|_| "no answer")?;
    let other = clients[1].block.describe();
    ensure(other == Ok(disk), "two clients see different disks")?;
    ensure(disk.sectors == sectors, "it has another number of sectors")?;
    ensure(!disk.read_only, "it cannot be written")?;
    ensure(sectors >= 4 * MOST as u64, "it is too small for this test")?;
    Ok(disk)
}

struct Model {
    /// How often the test has written each sector of the disk.
    versions: &'static mut [u32],
    disk: Description,
    random: Random,
}

impl Model {
    fn write(&mut self, client: &Client<'_>, at: usize, count: usize, offset: usize) -> Outcome {
        for index in 0..count {
            let version = &mut self.versions[at + index];
            *version += 1;
            client.fill(offset + index * SECTOR, at + index, *version);
        }
        client
            .raw(WRITE, at as u64, count as u64, offset as u64)
            .map_err(|_| "a write failed")
    }

    fn read(&self, client: &Client<'_>, at: usize, count: usize, offset: usize) -> Outcome {
        client
            .raw(READ, at as u64, count as u64, offset as u64)
            .map_err(|_| "a read failed")?;
        for index in 0..count {
            let version = self.versions[at + index];
            ensure(
                client.holds(offset + index * SECTOR, at + index, version),
                "a sector has another value",
            )?;
        }
        Ok(())
    }

    /// Every sector of the disk, so that none can be lost unnoticed.
    fn everything(&self, client: &Client<'_>) -> Outcome {
        for at in (0..self.versions.len()).step_by(MOST) {
            self.read(client, at, MOST.min(self.versions.len() - at), 0)?;
        }
        Ok(())
    }

    /// Where a request begins. Half of them are at the start of the disk, on
    /// both sides of its middle or at its end.
    fn place(&mut self) -> usize {
        let sectors = self.versions.len();
        let edges = [0, sectors / 2 - MOST, sectors / 2, sectors - MOST];
        match self.random.below(2) {
            0 => self.random.below(sectors),
            _ => edges[self.random.below(edges.len())] + self.random.below(MOST),
        }
    }

    /// Random requests of both clients.
    fn requests(&mut self, clients: &[Client<'_>; 2]) -> Outcome {
        // Start from known contents.
        let sectors = self.versions.len();
        for at in (0..sectors).step_by(MOST) {
            self.write(&clients[0], at, MOST.min(sectors - at), 0)?;
        }
        for _ in 0..ROUNDS {
            let client = &clients[self.random.below(2)];
            let at = self.place();
            let count = 1 + self.random.below(MOST.min(sectors - at));
            let offset = self.random.below(MOST - count + 1) * SECTOR;
            if self.random.below(100) < 45 {
                self.write(client, at, count, offset)?;
            } else {
                // The bytes around the target must stay as they are.
                let marker = self.random.number();
                let words = (0..client.block.capacity()).step_by(8);
                for word in words.clone() {
                    client.block.memory.write(word, marker);
                }
                self.read(client, at, count, offset)?;
                let target = offset..offset + count * SECTOR;
                for word in words.filter(|word| !target.contains(word)) {
                    let same = client.block.memory.read::<u64>(word) == marker;
                    ensure(same, "a read wrote outside its place")?;
                }
            }
            if self.random.below(40) == 0 {
                client.block.flush().map_err(|_| "a flush failed")?;
            }
        }
        self.everything(&clients[0])
    }

    /// Take the memory of a client away at any moment of a large write.
    fn thefts(&mut self, clients: &[Client<'_>; 2], space: &Space, budget: &Budget) -> Outcome {
        let resource = |_| "no memory for the test";
        let thief = Thief::new(space, budget).map_err(resource)?;
        let mut time = 0;
        for round in 0..THEFTS {
            let at = self.random.below(self.versions.len() - MOST);
            let short = budget.create(PAGES + 1, 4).map_err(resource)?;
            let memory = short.memory(PAGES).map_err(resource)?;
            let attached = clients[1].block.attach(&memory);
            attached.map_err(|_| "attaching again failed")?;
            if round > 0 {
                let moment = self.random.below(time as usize) as u64;
                thief.take(short, moment).map_err(resource)?;
            }
            let start = now();
            let written = clients[1].raw(WRITE, at as u64, MOST as u64, 0);
            time = time.max(now() - start);
            match written {
                // New memory is zero, like a sector that was never written.
                Ok(()) => self.versions[at..at + MOST].fill(0),
                Err(Failure::NotAttached) => {}
                Err(Failure::Device) => self.write(&clients[0], at, MOST, 0)?,
                Err(_) => return Err("a write failed"),
            }
            self.read(&clients[0], at, MOST, 0)?;
        }
        let attached = clients[1].block.attach(&clients[1].memory);
        attached.map_err(|_| "attaching again failed")
    }

    /// What was flushed, by whichever client, must still be there for the
    /// next provider.
    fn restarts(&mut self, clients: &[Client<'_>; 2]) -> Outcome {
        let system = startup::channel(system::NAME);
        for round in 0..3 {
            for at in (round..self.versions.len()).step_by(7) {
                self.write(&clients[at % 2], at, 1, 0)?;
            }
            let flushed = clients[round % 2].block.flush();
            flushed.map_err(|_| "a flush failed")?;
            system::restart(&system, NAME).map_err(|_| "it could not be restarted")?;
            for client in clients {
                client.attach_again()?;
            }
            let same = clients[0].block.describe() == Ok(self.disk);
            ensure(same, "the next provider describes another disk")?;
            self.everything(&clients[round % 2])?;
        }
        Ok(())
    }
}

/// Attaching again replaces the memory of this client only.
fn attach_again(clients: &[Client<'_>; 2], model: &Model, budget: &Budget) -> Outcome {
    let failed = |_| "attaching again failed";
    let memory = budget.memory(1).map_err(|_| "no memory for the test")?;
    clients[1].block.attach(&memory).map_err(failed)?;
    let old = clients[1].raw(READ, 0, 9, 0) != Err(Failure::Invalid);
    ensure(!old, "the old memory is still attached")?;
    model.read(&clients[0], 0, 1, 0)?;
    clients[1]
        .block
        .attach(&clients[1].memory)
        .map_err(failed)?;
    model.everything(&clients[1])
}

/// Whoever attached before still reads after others were refused.
fn full(service: &Channel, clients: &[Client<'_>; 2], model: &Model) -> Outcome {
    crowd(service, &clients[0].memory, 2, ATTACH, Failure::Busy as u64)?;
    for client in clients {
        model.everything(client)?;
    }
    Ok(())
}

/// Lend memory and take it away. Only the requests may fail.
fn hostile_memory(client: &Client<'_>, budget: &Budget) -> Outcome {
    let short = budget.create(2, 4).map_err(|_| "no memory for the test")?;
    let memory = short.memory(1).map_err(|_| "no memory for the test")?;
    client
        .block
        .attach(&memory)
        .map_err(|_| "attaching memory failed")?;
    short.destroy().map_err(|_| "no memory for the test")?;
    for request in [READ, WRITE] {
        let result = client.raw(request, 0, 1, 0);
        ensure(
            result != Err(Failure::Lost),
            "taking memory away ended the provider",
        )?;
        ensure(
            result == Err(Failure::NotAttached),
            "memory that is gone was used",
        )?;
    }
    client
        .block
        .attach(&client.memory)
        .map_err(|_| "attaching again failed")
}

/// Requests that break a rule, and proof that they changed nothing.
fn refusals(client: &Client<'_>, model: &Model) -> Outcome {
    let end = model.disk.sectors;
    let room = (client.block.capacity() / SECTOR) as u64;
    let bytes = client.block.capacity() as u64;
    // This is what a refused write must not store.
    client.fill(0, 7777, 7777);
    for request in [READ, WRITE] {
        for (sector, count, offset, failure) in [
            (0, 0, 0, Failure::Invalid),
            (0, room + 1, 0, Failure::Invalid),
            (0, 1, bytes, Failure::Invalid),
            (0, 1, 8, Failure::Invalid),
            (0, room, 512, Failure::Invalid),
            (0, u64::MAX, 0, Failure::Invalid),
            (0, 1, u64::MAX - 511, Failure::Invalid),
            (end, 1, 0, Failure::OutOfRange),
            (end - 1, 2, 0, Failure::OutOfRange),
            (u64::MAX, 1, 0, Failure::OutOfRange),
        ] {
            ensure(
                client.raw(request, sector, count, offset) == Err(failure),
                "a request that breaks a rule was not refused",
            )?;
        }
    }
    ensure(client.holds(0, 7777, 7777), "a refused read changed memory")?;
    let unknown = client.raw(999, 0, 1, 0);
    ensure(unknown.is_err(), "an unknown request was accepted")?;
    model.everything(client)
}
