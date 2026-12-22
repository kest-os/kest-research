//! Tests whichever block provider it was started with.
#![no_std]
#![no_main]

use kest::block::{
    ATTACH, Block, DESCRIBE, Description, FLUSH, Failure, NAME, READ, Result, SECTOR, WRITE,
};
use kest::object::{Budget, Channel, Memory, Space};
use kest::testing::{Outcome, Random, crowd, ensure};
use kest::{now, println, rights, startup, system};

kest::main!(main);

/// Sectors the test uses, if the disk has that many.
const SECTORS: usize = 256;
const PAGES: u64 = 8;
const ROUNDS: usize = 600;

fn main() -> u64 {
    let service = startup::channel(NAME);
    let client = |badge| service.badged(rights::CALL, badge);
    let (Ok(first), Ok(second)) = (client(1), client(2)) else {
        return 1;
    };
    if !startup::arguments().is_empty() {
        check_device(first, startup::arguments());
        return 0;
    }
    let seed = now();
    match run(
        &service,
        [first, second],
        &startup::space(),
        &startup::budget(),
        seed,
    ) {
        Ok(()) => {
            println!("block: every promise held");
            0
        }
        Err(promise) => {
            println!("block: {promise} (seed {seed})");
            1
        }
    }
}

/// The scenario supplies the expected behaviour independently of the driver.
fn check_device(service: Channel, case: &[u8]) {
    if case == b"unsupported" {
        assert_eq!(service.call([DESCRIBE, 0, 0, 0]), Err(kest::Error::Gone));
        println!("block: no provider");
        return;
    }

    let space = startup::space();
    let memory = startup::budget().memory(1).unwrap();
    let block = Block::new(service, &space, &memory).unwrap();
    let disk = block.describe().unwrap();
    assert!(!disk.volatile);
    assert_eq!(disk.read_only, case == b"read-only");
    let client = Client { block, memory };
    client.fill(0, 1, 1);
    match case {
        b"read-only" => {
            assert_eq!(client.raw(WRITE, 1, 1, 0), Err(Failure::ReadOnly));
            assert!(client.holds(0, 1, 1));
            client.raw(READ, 1, 1, 0).unwrap();
            assert!(client.holds(0, 1, 0));
            println!("block: read-only disk unchanged");
        }
        b"flush-error" => {
            client.raw(WRITE, 1, 1, 0).unwrap();
            assert_eq!(client.block.flush(), Err(Failure::Device));
            client.fill(0, 1, 0);
            client.raw(READ, 1, 1, 0).unwrap();
            assert!(client.holds(0, 1, 1));
            println!("block: flush failed as expected");
        }
        _ => panic!("unknown disk test"),
    }
}

/// What a sector must contain after its `version`th write. Every byte
/// depends on the sector, the version and its own place.
fn pattern(sector: usize, version: u32, byte: usize) -> u8 {
    if version == 0 {
        return 0;
    }
    let mixed = (sector as u64 + 1)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(u64::from(version).wrapping_mul(0xc2b2_ae3d_27d4_eb4f))
        .wrapping_add((byte as u64 / 8).wrapping_mul(0x1656_67b1_9e37_79f9));
    (mixed ^ (mixed >> 29)).to_le_bytes()[byte % 8]
}

struct Client<'a> {
    block: Block<'a>,
    memory: Memory,
}

impl Client<'_> {
    fn fill(&self, offset: usize, sector: usize, version: u32) {
        for byte in 0..SECTOR {
            let value = pattern(sector, version, byte);
            self.block.memory.write(offset + byte, value);
        }
    }

    fn holds(&self, offset: usize, sector: usize, version: u32) -> bool {
        (0..SECTOR).all(|byte| {
            self.block.memory.read::<u8>(offset + byte) == pattern(sector, version, byte)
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

/// Overwrite the first sectors and report the first promise that did not
/// hold. The clients have different badges.
fn run(
    service: &Channel,
    clients: [Channel; 2],
    space: &Space,
    budget: &Budget,
    seed: u64,
) -> Outcome {
    // A request before any memory is attached has nowhere to go.
    for request in [READ, FLUSH] {
        let early = clients[0].call([request, 0, 1, 0]);
        ensure(
            matches!(early, Ok([status, ..]) if status == Failure::NotAttached as u64),
            "a client without memory was served",
        )?;
    }
    let mut attached = [const { None }; 2];
    for (slot, service) in attached.iter_mut().zip(clients) {
        let memory = budget.memory(PAGES).map_err(|_| "no memory for the test")?;
        let block = Block::new(service, space, &memory).map_err(|_| "attaching memory failed")?;
        *slot = Some(Client { block, memory });
    }
    let [Some(first), Some(second)] = attached else {
        return Err("attaching memory failed");
    };
    let clients = [first, second];
    let disk = clients[0].block.describe().map_err(|_| "no description")?;
    ensure(
        clients[1].block.describe() == Ok(disk),
        "two clients see different disks",
    )?;
    ensure(disk.sectors >= 8, "the disk is too small to test")?;
    ensure(!disk.read_only, "the disk cannot be written")?;
    let sectors = usize::try_from(disk.sectors).map_or(SECTORS, |s| s.min(SECTORS));

    hostile_memory(&clients[1], budget)?;

    // Start from known contents, in the largest pieces that fit.
    let mut versions = [1_u32; SECTORS];
    let most = clients[0].block.capacity() / SECTOR;
    for start in (0..sectors).step_by(most) {
        let count = most.min(sectors - start);
        for index in 0..count {
            clients[0].fill(index * SECTOR, start + index, 1);
        }
        clients[0]
            .raw(WRITE, start as u64, count as u64, 0)
            .map_err(|_| "a write failed")?;
    }

    let mut random = Random(seed | 1);
    for _ in 0..ROUNDS {
        let client = &clients[random.below(2)];
        let start = random.below(sectors);
        let count = 1 + random.below(most.min(sectors - start));
        let place = random.below(most - count + 1);
        let offset = place * SECTOR;
        if random.below(100) < 45 {
            for index in 0..count {
                versions[start + index] += 1;
                let version = versions[start + index];
                client.fill(offset + index * SECTOR, start + index, version);
            }
            client
                .raw(WRITE, start as u64, count as u64, offset as u64)
                .map_err(|_| "a write failed")?;
        } else {
            // The bytes around the target must stay as they are.
            let marker = random.number();
            for word in (0..client.block.capacity()).step_by(8) {
                client.block.memory.write(word, marker);
            }
            client
                .raw(READ, start as u64, count as u64, offset as u64)
                .map_err(|_| "a read failed")?;
            for index in 0..count {
                let sector = start + index;
                ensure(
                    client.holds(offset + index * SECTOR, sector, versions[sector]),
                    "a read did not return the last write",
                )?;
            }
            let end = offset + count * SECTOR;
            for word in (0..client.block.capacity()).step_by(8) {
                if !(offset..end).contains(&word) {
                    ensure(
                        client.block.memory.read::<u64>(word) == marker,
                        "a read wrote outside its place",
                    )?;
                }
            }
        }
        if random.below(40) == 0 {
            client.block.flush().map_err(|_| "a flush failed")?;
        }
    }

    refusals(&clients[0], disk, &versions)?;

    // Attaching again replaces the memory of this client only.
    let memory = budget.memory(1).map_err(|_| "no memory for the test")?;
    clients[1]
        .block
        .attach(&memory)
        .map_err(|_| "attaching again failed")?;
    ensure(
        clients[1].raw(READ, 0, 9, 0) == Err(Failure::Invalid),
        "the old memory is still attached",
    )?;
    clients[0]
        .raw(READ, 0, 1, 0)
        .map_err(|_| "another client lost its memory")?;
    ensure(
        clients[0].holds(0, 0, versions[0]),
        "another client lost its memory",
    )?;
    clients[1]
        .block
        .attach(&clients[1].memory)
        .map_err(|_| "attaching again failed")?;
    everything(&clients[1], &versions[..sectors])?;

    // Whoever attached before still reads after others were refused.
    crowd(service, &memory, 2, ATTACH, Failure::Busy as u64)?;
    for client in &clients {
        everything(client, &versions[..sectors])?;
    }

    // What was flushed must still be there for the next provider.
    if disk.volatile {
        return Ok(());
    }
    let system = startup::channel(system::NAME);
    for round in 0..3 {
        for sector in (round..sectors).step_by(7) {
            versions[sector] += 1;
            clients[0].fill(0, sector, versions[sector]);
            clients[0]
                .raw(WRITE, sector as u64, 1, 0)
                .map_err(|_| "a write failed")?;
        }
        clients[0].block.flush().map_err(|_| "a flush failed")?;
        system::restart(&system, NAME).map_err(|_| "the provider could not be restarted")?;
        for client in &clients {
            client.attach_again()?;
        }
        ensure(
            clients[0].block.describe() == Ok(disk),
            "the next provider describes another disk",
        )?;
        everything(&clients[round % 2], &versions[..sectors])
            .map_err(|_| "flushed sectors did not survive a restart")?;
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
fn refusals(client: &Client<'_>, disk: Description, versions: &[u32]) -> Outcome {
    let end = disk.sectors;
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
    ensure(
        client.raw(999, 0, 1, 0).is_err(),
        "an unknown request was accepted",
    )?;
    client
        .raw(READ, 0, 1, 0)
        .map_err(|_| "a refusal broke later reads")?;
    ensure(
        client.holds(0, 0, versions[0]),
        "a refused write changed a sector",
    )?;
    // The very last sector is usable.
    client
        .raw(READ, end - 1, 1, 0)
        .map_err(|_| "the last sector cannot be read")
}

fn everything(client: &Client<'_>, versions: &[u32]) -> Outcome {
    for (sector, &version) in versions.iter().enumerate() {
        client
            .raw(READ, sector as u64, 1, 0)
            .map_err(|_| "a read failed")?;
        ensure(client.holds(0, sector, version), "a sector lost its value")?;
    }
    Ok(())
}
