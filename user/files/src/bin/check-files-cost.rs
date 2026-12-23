//! Limits what a fixed amount of work with files may cost.
//!
//! The work never changes, so two stores or two versions of one can be
//! compared. Its scenario uses a counted clock, where the time that passes is
//! the number of instructions that the only CPU executes. So a cost does not
//! depend on the host. It includes the client, the store, the disk and the
//! kernel.
#![no_std]
#![no_main]

use kest::files::{self, Failure, File, Files, Kind};
use kest::object::Channel;
use kest::testing::{Broken, Report, ensure};
use kest::{PAGE, now, println, startup};

kest::main!(main);

const MEMORY_PAGES: u64 = 4;
const SMALL_FILES: usize = 48;
const LARGE: u64 = 1 << 20;

/// Measures one piece of work after another.
struct Meter {
    report: Report,
    last: u64,
}

impl Meter {
    /// What happened since the last call may cost this much at most.
    fn limit(&mut self, promise: &str, most: u64) -> Result<(), Broken> {
        let cost = now() - self.last;
        println!("measured files: {promise}: {cost} of {most}");
        let within = ensure(cost <= most, "it costs too much");
        self.report.holds(promise, within)?;
        self.last = now();
        Ok(())
    }
}

fn main() -> u64 {
    let mut meter = Meter {
        report: Report::new("files", 0),
        last: 0,
    };
    let result = run(&mut meter);
    if result.is_ok() {
        meter.report.finish();
    }
    result.is_err().into()
}

fn run(meter: &mut Meter) -> Result<(), Broken> {
    let space = startup::space();
    let memory = startup::budget().memory(MEMORY_PAGES).unwrap();
    let channel = Channel::from_raw(startup::require(files::NAME));
    let store = Files::new(channel, &space, &memory).unwrap();
    let part = store.memory.len();
    let name = |at: usize| [b'0' + (at / 10) as u8, b'0' + (at % 10) as u8];
    meter.last = now();

    for at in 0..SMALL_FILES {
        let (file, _) = store.find(File::ROOT, &name(at), Some(Kind::File)).unwrap();
        store.write(file, 0, 100).unwrap();
    }
    store.sync().unwrap();
    meter.limit("creating 48 small files is cheap", 1_900_000)?;

    for at in (0..SMALL_FILES).cycle().take(10 * SMALL_FILES) {
        let (file, _) = store.find(File::ROOT, &name(at), None).unwrap();
        assert_eq!(store.read(file, 0, part), Ok(100));
    }
    meter.limit("reading 480 small files is cheap", 13_900_000)?;

    let (large, _) = store.find(File::ROOT, b"large", Some(Kind::File)).unwrap();
    for position in (0..LARGE).step_by(part) {
        store.write(large, position, part).unwrap();
    }
    store.sync().unwrap();
    meter.limit("writing 1 MiB is cheap", 8_500_000)?;

    for position in (0..LARGE).step_by(part) {
        assert_eq!(store.read(large, position, part), Ok(part));
    }
    meter.limit("reading 1 MiB is cheap", 7_500_000)?;

    // A store may notice that a write changes nothing. These all do.
    let page_of_ones = [1; PAGE as usize];
    store.memory.copy_in(0, &page_of_ones);
    let mut page = 0;
    for _ in 0..16 {
        for _ in 0..8 {
            // Far from the last one, and reaches every page.
            page = (page + 73) % (LARGE / PAGE);
            store.write(large, page * PAGE, PAGE as usize).unwrap();
        }
        store.sync().unwrap();
    }
    meter.limit("changing 8 pages and syncing 16 times is cheap", 7_300_000)?;

    for _ in 0..=SMALL_FILES {
        let (file, _, _) = store.list(File::ROOT, None).unwrap();
        store.remove(file).unwrap();
    }
    assert_eq!(store.list(File::ROOT, None), Err(Failure::NotFound));
    store.sync().unwrap();
    meter.limit("removing everything is cheap", 510_000)
}
