//! Tests a file store. The arguments are the name of its program and, to
//! repeat a test, the seed that it printed.
//!
//! This program starts the store itself, on a [disk] of its own in front of
//! the block service. So it can stop the store after any request to the disk,
//! take away what was not flushed and start the store again. It compares the
//! store with a simple model that is kept in memory twice: as it is now and
//! as it was at the last sync.
#![no_std]
#![no_main]

mod disk;

use disk::Fate;
use kest::block::{self, Block, SECTOR};
use kest::console;
use kest::files::{
    APPEND, ATTACH, CREATE_NEW, DESCRIBE, FIND, Facts, Failure, File, Files, Kind, LIST, LOCK,
    Lock, NAME_BYTES, Name, Opening, READ, REMOVE, RENAME, RESIZE, WRITE,
};
use kest::launch::Launch;
use kest::map::{Mapping, table};
use kest::object::{Channel, Memory, Message, Space};
use kest::testing::{
    Broken, Outcome, Random, Report, TAKEN, THEFTS, Thief, VISITORS, crowd, ensure, visitors,
};
use kest::{bundle, now, println, rights, startup};

kest::main!(main);

const FILES: usize = 10;
/// Files and directories of the model. The files come first.
const ENTRIES: usize = FILES + 4;
/// Stands for the root where another number would name a directory.
const TOP: usize = ENTRIES;
/// The model keeps this many bytes of each file. No file of it grows
/// further.
const MOST: usize = 48 * 1024;
/// The model's files and one of a quarter of the disk must fit into the
/// third that every store can fill.
const SMALLEST_DISK: u64 = 12 * (FILES * MOST) as u64;
/// A disk is blank if this much of its start is zero.
const BLANK: usize = 1 << 20;
const MEMORY_PAGES: u64 = 4;
const PAGE: usize = kest::PAGE as usize;
/// Random requests between two crashes.
const STEPS: usize = 60;
const CRASHES: usize = 15;
/// Every store has room for this many files.
const ROOM: usize = 64;
/// Files that this test creates beside those of the model and two large
/// ones, to use that room.
const SMALL: usize = ROOM - ENTRIES - 2;
/// A store that takes this many files need not refuse one.
const CROWDED: usize = 2000;
/// More files than one run of a store numbers here.
const NUMBERS: usize = 4096;

const READY: &str = "the test can run";
const FOREIGN: &str = "a disk that holds something else is left alone";
const EMPTY_STORE: &str = "a blank disk becomes an empty store";
const OWN_NUMBER: &str = "each store has a number of its own";
const EXCLUSIVE: &str = "only one client can create a file under a new name";
const READERS: &str = "only open readers keep a removed file";
const LOCKS: &str = "only one owner can hold an exclusive lock";
const APPENDS: &str = "each append starts at the current end of the file";
const RULES: &str = "a request that breaks a rule changes nothing";
const LISTING: &str = "a listing names every file once";
const TREE: &str = "a directory keeps its files apart";
const STRANGERS: &str = "clients cannot reach each other's memory";
const CROWD: &str = "there is room for 32 clients";
const CONTENTS: &str = "a file holds what was written last";
const STOPPED: &str = "a store that stops keeps the last sync";
const INTERRUPTED: &str = "an interrupted sync leaves one whole state";
const REFUSED: &str = "a write that does not fit changes nothing";
const CAPACITY: &str = "64 files and a third of the disk fit";
const FULL: &str = "a full store loses nothing";

/// One of the two states the model remembers.
#[derive(Clone, Copy)]
struct State {
    /// The directory that something is in, and its name there.
    places: [Option<(usize, Name)>; ENTRIES],
    /// Directories have none.
    sizes: [usize; ENTRIES],
}

const EMPTY: State = State {
    places: [None; ENTRIES],
    sizes: [0; ENTRIES],
};

impl State {
    fn at(&self, directory: usize, name: Name) -> Option<usize> {
        let place = Some((directory, name));
        self.places.iter().position(|known| *known == place)
    }

    /// How many are in a directory.
    fn members(&self, directory: usize) -> usize {
        let places = self.places.iter().flatten();
        places.filter(|(above, _)| *above == directory).count()
    }

    /// Whether a directory is the one at `other` or below it.
    fn is_within(&self, mut directory: usize, other: usize) -> bool {
        while directory != other
            && directory != TOP
            && let Some((above, _)) = self.places[directory]
        {
            directory = above;
        }
        directory == other
    }
}

const fn kind(at: usize) -> Kind {
    if at < FILES {
        Kind::File
    } else {
        Kind::Directory
    }
}

/// The numbers of everything in the model while a store runs. The last one
/// is the root.
type Numbers = [Option<File>; ENTRIES + 1];

struct Model<'a> {
    now: State,
    synced: State,
    /// Whether anything has happened since the last sync.
    changed: bool,
    /// The contents of every file now, then those at the last sync.
    contents: Mapping<'a>,
}

const NOW: usize = 0;
const SYNCED: usize = FILES * MOST;

impl<'a> Model<'a> {
    fn new(space: &'a Space) -> Outcome<Self> {
        let resource = |_| "no memory for the test";
        let pages = (2 * FILES * MOST) as u64 / kest::PAGE;
        let contents = startup::budget().memory(pages).map_err(resource)?;
        Ok(Self {
            now: EMPTY,
            synced: EMPTY,
            changed: false,
            contents: Mapping::new(space, &contents, true).map_err(resource)?,
        })
    }

    fn at(half: usize, file: usize, position: usize) -> usize {
        half + file * MOST + position
    }

    fn zero(&self, file: usize, from: usize, to: usize) {
        for position in from..to {
            self.contents.write(Self::at(NOW, file, position), 0_u8);
        }
    }

    fn copy(&self, to: usize, from: usize) {
        for at in (0..FILES * MOST).step_by(8) {
            self.contents
                .write(to + at, self.contents.read::<u64>(from + at));
        }
    }

    fn sync(&mut self) {
        self.copy(SYNCED, NOW);
        self.synced = self.now;
        self.changed = false;
    }

    fn crash(&mut self) {
        self.copy(NOW, SYNCED);
        self.now = self.synced;
        self.changed = false;
    }
}

/// Channels to a running store.
struct Running {
    service: Channel,
    /// The same store, for another client.
    other: Channel,
    /// Makes handles for more clients.
    any: Channel,
}

struct Tester<'a> {
    space: &'a Space,
    program: &'static [u8],
    disk: Channel,
    /// This program's own way to the disk.
    sectors: Block<'a>,
    events: Channel,
    memory: Memory,
    random: Random,
    /// The numbers of all files since the store was started.
    numbers: &'static mut [u64],
    numbered: usize,
    /// Requests to the disk that the longest sync took.
    longest: usize,
    interrupted: usize,
    /// Writes that were refused and changed the file all the same.
    parts: usize,
}

fn main() -> u64 {
    let arguments = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let mut arguments = arguments.split_whitespace();
    let store = arguments.next().unwrap_or("");
    let seed = arguments.next().and_then(|word| word.parse().ok());
    let seed = seed.unwrap_or_else(now) | 1;
    let mut report = Report::new("files", seed);
    match run(store, seed, &mut report) {
        Ok(()) => {
            report.finish();
            0
        }
        Err(Broken) => 1,
    }
}

fn run(store: &str, seed: u64, report: &mut Report) -> Result<(), Broken> {
    let space = startup::space();
    let mut tester = report.still(READY, Tester::new(&space, store, seed))?;
    let mut model = report.still(READY, Model::new(&space))?;
    let (tester, model) = (&mut tester, &mut model);

    report.holds(FOREIGN, tester.foreign())?;
    let mut store = report.still(EMPTY_STORE, tester.start())?;
    report.holds(EMPTY_STORE, tester.is_empty(&store))?;
    store = report.holds(OWN_NUMBER, tester.next_store(&store))?;
    report.holds(EXCLUSIVE, tester.exclusive(&store))?;
    report.holds(APPENDS, tester.appends(&store))?;
    report.holds(RULES, tester.refusals(&store))?;
    report.holds(LISTING, tester.listing(&store))?;
    report.holds(TREE, tester.tree(&store))?;
    report.holds(STRANGERS, tester.strangers(&store))?;
    report.holds(LOCKS, tester.locks(&store))?;
    report.holds(READERS, tester.readers(&store))?;
    report.holds(TAKEN, tester.thefts(&store))?;
    report.holds(VISITORS, visitors(&store.any, &startup::budget(), ATTACH))?;
    let busy = Failure::Busy as u64;
    let room = crowd(&store.any, &tester.memory, 2, ATTACH, busy);
    report.holds(CROWD, room.and_then(|()| tester.is_empty(&store)))?;

    for fate in Fate::ALL.into_iter().cycle().take(CRASHES) {
        report.still(CONTENTS, tester.steps(&store, model, STEPS))?;
        report.still(STOPPED, tester.sync(&store, model))?;
        report.still(CONTENTS, tester.steps(&store, model, STEPS / 10))?;
        store = report.still(STOPPED, tester.stop(model, fate))?;

        // Many changes wait for the first sync. Then change something small
        // and cut the power after each request of a sync, until one gets
        // through.
        report.still(CONTENTS, tester.steps(&store, model, STEPS))?;
        let first = 1 + tester.random.below(tester.longest);
        let interrupted = tester.interrupt_a_sync(&store, model, first, fate);
        store = report.still(INTERRUPTED, interrupted)?.unwrap_or(store);
        for requests in 1.. {
            report.still(CONTENTS, tester.change(&store, model))?;
            let interrupted = tester.interrupt_a_sync(&store, model, requests, fate);
            match report.still(INTERRUPTED, interrupted)? {
                Some(next) => store = next,
                None => break,
            }
            if let Fate::Cached = fate {
                // What the store found may still be lost by the disk, but
                // from now on it counts as synced.
                report.still(CONTENTS, tester.steps(&store, model, STEPS / 10))?;
                let power = [Fate::Lost, Fate::Reordered, Fate::Mixed][requests % 3];
                store = report.still(INTERRUPTED, tester.stop(model, power))?;
            }
        }
    }
    report.holds(CONTENTS, Ok(()))?;
    report.holds(STOPPED, Ok(()))?;
    let interrupted = ensure(tester.interrupted > 0, "no sync used the disk");
    report.holds(INTERRUPTED, interrupted)?;

    let sizes = report.holds(CAPACITY, tester.fill(&store, model))?;
    let whole = ensure(tester.parts == 0, "a part of it was written");
    report.holds(REFUSED, whole)?;
    report.holds(FULL, tester.empty(&store, model, sizes))
}

impl<'a> Tester<'a> {
    fn new(space: &'a Space, store: &str, seed: u64) -> Outcome<Self> {
        let budget = startup::budget();
        let bundle = Memory::from_raw(startup::require(startup::BUNDLE));
        // SAFETY: This name is only ever given to the bundle.
        let files = unsafe { kest::map::immutable(space, bundle) }.map_err(|_| "no bundle")?;
        let program = bundle::files(files)
            .find(|file| file.name == store)
            .ok_or("the first argument must name a store")?;
        let resource = |_| "no memory";
        let real = Channel::from_raw(startup::require(block::NAME));
        let disk = disk::start(space, real, seed).map_err(resource)?;
        let own = disk.client(OWN).map_err(resource)?;
        let page = budget.memory(1).map_err(resource)?;
        let sectors = Block::new(own, space, &page).map_err(|_| "no disk")?;
        let tester = Self {
            space,
            program: program.bytes,
            disk,
            sectors,
            events: budget.channel().map_err(resource)?,
            memory: budget.memory(MEMORY_PAGES).map_err(resource)?,
            random: Random(seed),
            numbers: table(space, &budget, NUMBERS, || 0).map_err(resource)?,
            numbered: 0,
            longest: 1,
            interrupted: 0,
            parts: 0,
        };
        let large = tester.disk_bytes()? >= SMALLEST_DISK;
        ensure(large, "the disk is too small")?;
        Ok(tester)
    }

    fn disk_bytes(&self) -> Outcome<u64> {
        let disk = self.sectors.describe().map_err(|_| "no description")?;
        Ok(disk.sectors * SECTOR as u64)
    }

    /// Start the store. Whatever ran before must have stopped.
    fn start(&mut self) -> Outcome<Running> {
        let own = startup::budget();
        let failed = |_| "cannot start the store";
        let budget = own.create(4096, 256).map_err(failed)?;
        let service = own.channel().map_err(failed)?;
        let supervisor = self.events.client(1).map_err(failed)?;
        let output = startup::channel(console::NAME).duplicate(rights::CALL);
        let listen = rights::RECEIVE | rights::SIGNAL | rights::DUPLICATE;
        let grants = [
            (console::NAME, output.map_err(failed)?.into_raw()),
            (
                startup::LISTEN,
                service.duplicate(listen).map_err(failed)?.into_raw(),
            ),
            (
                block::NAME,
                self.disk.client(STORE).map_err(failed)?.into_raw(),
            ),
        ];
        let launch = Launch {
            space: self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: b"",
        };
        launch.start(self.program, grants).map_err(failed)?;
        disk::power(budget);
        self.numbered = 0;
        // Close the receiving end here, so that callers hear at once if the
        // store ends.
        Ok(Running {
            other: service.client(2).map_err(failed)?,
            any: service
                .duplicate(rights::CALL | rights::DUPLICATE)
                .map_err(failed)?,
            service: service.client(1).map_err(failed)?,
        })
    }

    fn connect(&self, store: &Running) -> Outcome<Files<'a>> {
        let service = store.service.duplicate(rights::CALL);
        let service = service.map_err(|_| "no handle")?;
        Files::new(service, self.space, &self.memory).map_err(|failure| {
            if let Ok(Message::Fault { vector, .. }) = self.events.receive(0) {
                println!("files: the store faulted with vector {vector}");
            }
            println!("files: {failure:?}");
            "attaching memory failed"
        })
    }

    /// Remember the number of a file that did not exist before.
    fn is_new(&mut self, file: File) -> Outcome {
        ensure(file.0 != 0, "a file has the number zero")?;
        let known = &self.numbers[..self.numbered];
        ensure(!known.contains(&file.0), "a number was used twice")?;
        let place = self.numbers.get_mut(self.numbered);
        *place.ok_or("this test creates too many files")? = file.0;
        self.numbered += 1;
        Ok(())
    }

    /// Leave a single sector that is not zero where a blank disk has none.
    fn foreign(&mut self) -> Outcome {
        let sector = self.random.below(BLANK / SECTOR) as u64;
        let mut bytes = [0; SECTOR];
        bytes[self.random.below(SECTOR)] = 1 + self.random.below(255) as u8;
        let written = |_| "the test cannot write to the disk";
        self.sectors.write(sector, &bytes).map_err(written)?;
        let before = disk::writes();
        let store = self.start()?;
        let service = store.service.duplicate(rights::CALL);
        let service = service.map_err(|_| "no handle")?;
        let used = Files::new(service, self.space, &self.memory);
        ensure(used.is_err(), "it was used as a store")?;
        ensure(disk::writes() == before, "it was written to")?;
        self.sectors.write(sector, &[0; SECTOR]).map_err(written)?;
        self.sectors.flush().map_err(written)
    }

    fn is_empty(&self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        ensure(
            files.list(File::ROOT, None) == Err(Failure::NotFound),
            "there is a file",
        )
    }

    /// Require exactly the files of the model, and learn their numbers.
    fn compare(&mut self, files: &Files<'_>, model: &Model<'_>) -> Outcome<Numbers> {
        let state = &model.now;
        let mut numbers = [None; ENTRIES + 1];
        numbers[TOP] = Some(File::ROOT);
        let mut listed = [false; ENTRIES + 1];
        // Every directory is reached, because each one is in another.
        while let Some(at) = (FILES..=TOP).find(|&at| numbers[at].is_some() && !listed[at]) {
            listed[at] = true;
            self.compare_directory(files, model, at, &mut numbers)?;
        }
        for at in 0..FILES {
            if let Some(number) = numbers[at] {
                self.holds(files, model, at, number, 0, state.sizes[at])?;
            }
        }
        Ok(numbers)
    }

    /// Require exactly the members of the directory at `above`.
    fn compare_directory(
        &mut self,
        files: &Files<'_>,
        model: &Model<'_>,
        above: usize,
        numbers: &mut Numbers,
    ) -> Outcome {
        let state = &model.now;
        let directory = numbers[above].ok_or("a number is missing")?;
        let expected = state.members(above);
        let mut last = None;
        for index in 0..=expected {
            match files.list(directory, last) {
                Ok((number, found, name)) => {
                    let at = state.at(above, name);
                    let at = at.ok_or("a file exists that should not")?;
                    ensure(numbers[at].is_none(), "a file was listed twice")?;
                    let facts = Facts {
                        kind: kind(at),
                        size: state.sizes[at] as u64,
                        directory,
                    };
                    ensure(found == facts.kind, "a file is of another kind")?;
                    let same = files.describe(number) == Ok(facts);
                    ensure(same, "a file has the wrong size or directory")?;
                    numbers[at] = Some(number);
                    last = Some(number);
                    // Every number changes when the store is started.
                    if !self.numbers[..self.numbered].contains(&number.0) {
                        self.is_new(number)?;
                    }
                }
                Err(Failure::NotFound) => {
                    ensure(index == expected, "a file is missing")?;
                }
                Err(_) => return Err("listing failed"),
            }
        }
        Ok(())
    }

    /// Read a range and compare it with the model.
    fn holds(
        &self,
        files: &Files<'_>,
        model: &Model<'_>,
        at: usize,
        number: File,
        from: usize,
        to: usize,
    ) -> Outcome {
        let mut position = from;
        while position < to {
            let length = files.memory.len().min(to - position);
            let read = files.read(number, position as u64, length);
            ensure(read == Ok(length), "a read was cut short or failed")?;
            for index in 0..length {
                let place = Model::at(NOW, at, position + index);
                ensure(
                    files.memory.read::<u8>(index) == model.contents.read::<u8>(place),
                    "a file has the wrong contents",
                )?;
            }
            position += length;
        }
        Ok(())
    }

    fn name(&mut self) -> Name {
        // Few names, so that they collide, and some of the longest.
        let which = self.random.below(FILES + 4);
        let mut bytes = [b'x'; NAME_BYTES];
        let length = if which % 5 == 4 {
            NAME_BYTES
        } else {
            1 + which
        };
        bytes[0] = b'a' + which as u8;
        Name::new(&bytes[..length]).expect("a valid name")
    }

    /// Random requests between two comparisons of everything.
    fn steps(&mut self, store: &Running, model: &mut Model<'_>, most: usize) -> Outcome {
        let files = self.connect(store)?;
        let mut numbers = self.compare(&files, model)?;
        for _ in 0..most / 5 + self.random.below(most) {
            self.step(&files, model, &mut numbers)?;
        }
        self.compare(&files, model).map(|_| ())
    }

    /// The root or another directory of the model.
    fn directory(&mut self, state: &State) -> usize {
        let at = FILES + self.random.below(ENTRIES - FILES + 3);
        match state.places.get(at) {
            Some(Some(_)) => at,
            _ => TOP,
        }
    }

    /// One random request, on the store and on the model.
    fn step(&mut self, files: &Files<'_>, model: &mut Model<'_>, numbers: &mut Numbers) -> Outcome {
        let at = self.random.below(ENTRIES);
        let size = model.now.sizes[at];
        let Some(number) = numbers[at] else {
            // Create a file in this free place, or find it elsewhere.
            let above = self.directory(&model.now);
            let directory = numbers[above].ok_or("a number is missing")?;
            let name = self.name();
            let known = model.now.at(above, name);
            let create = (self.random.below(4) > 0).then_some(kind(at));
            let found = files.find(directory, name.as_bytes(), create);
            let facts = |at, size: usize| Facts {
                kind: kind(at),
                size: size as u64,
                directory,
            };
            match (known, found) {
                (Some(known), Ok((file, found))) => {
                    ensure(Some(file) == numbers[known], "a file changed its number")?;
                    let same = found == facts(known, model.now.sizes[known]);
                    ensure(same, "a file was found with a wrong size or kind")?;
                }
                (None, Ok((file, found))) if create.is_some() => {
                    ensure(found == facts(at, 0), "a new file has a wrong size or kind")?;
                    self.is_new(file)?;
                    model.changed = true;
                    numbers[at] = Some(file);
                    model.now.places[at] = Some((above, name));
                    model.now.sizes[at] = 0;
                }
                (None, Err(Failure::NotFound)) if create.is_none() => {}
                _ => return Err("finding a file went wrong"),
            }
            return Ok(());
        };
        // Directories have only the requests that change where they are.
        let request = match kind(at) {
            Kind::File => self.random.below(100),
            Kind::Directory => 80 + self.random.below(14),
        };
        match request {
            0..45 => {
                let position = if self.random.below(4) == 0 {
                    self.random.below(MOST)
                } else {
                    self.random.below(size + 1)
                };
                let room = files.memory.len().min(MOST - position);
                if room == 0 {
                    return Ok(());
                }
                let most = if self.random.below(2) == 0 {
                    700.min(room)
                } else {
                    room
                };
                let length = 1 + self.random.below(most);
                let salt = self.random.number();
                model.changed = true;
                model.zero(at, size, position.max(size));
                for index in 0..length {
                    let byte = (salt.wrapping_mul(index as u64 | 1) >> 32) as u8;
                    files.memory.write(index, byte);
                    let place = Model::at(NOW, at, position + index);
                    model.contents.write(place, byte);
                }
                model.now.sizes[at] = size.max(position + length);
                files
                    .write(number, position as u64, length)
                    .map_err(|_| "a write failed")
            }
            45..70 => {
                let from = self.random.below(size + 1);
                let to = from + self.random.below(size - from + 1);
                self.holds(files, model, at, number, from, to)?;
                for past in [size as u64, size as u64 + 1, 1 << 40] {
                    let read = files.read(number, past, 100);
                    ensure(read == Ok(0), "there is something past the end")?;
                }
                Ok(())
            }
            70..80 => {
                let new = self.random.below(MOST + 1);
                model.changed = true;
                model.zero(at, size.min(new), new);
                model.now.sizes[at] = new;
                files
                    .resize(number, new as u64)
                    .map_err(|_| "resizing failed")
            }
            80..88 => {
                let above = self.directory(&model.now);
                let directory = numbers[above].ok_or("a number is missing")?;
                let name = self.name();
                let known = model.now.at(above, name).filter(|&other| other != at);
                let refusal = match known {
                    _ if model.now.is_within(above, at) => Some(Failure::Invalid),
                    Some(other) if kind(other) != kind(at) => Some(Failure::Invalid),
                    Some(other) if model.now.members(other) > 0 => Some(Failure::NotEmpty),
                    _ => None,
                };
                let renamed = files.rename(number, directory, name.as_bytes());
                ensure(renamed.err() == refusal, "renaming went wrong")?;
                if refusal.is_some() {
                    return Ok(());
                }
                if let Some(other) = known {
                    let old = numbers[other].take().ok_or("a number is missing")?;
                    model.now.places[other] = None;
                    model.now.sizes[other] = 0;
                    let gone = files.describe(old) == Err(Failure::NotFound);
                    ensure(gone, "a replaced file is still there")?;
                }
                model.now.places[at] = Some((above, name));
                model.changed = true;
                Ok(())
            }
            88..94 => {
                let removed = files.remove(number);
                if model.now.members(at) > 0 {
                    let refused = removed == Err(Failure::NotEmpty);
                    return ensure(refused, "a directory was removed with its files");
                }
                removed.map_err(|_| "removing failed")?;
                model.changed = true;
                numbers[at] = None;
                model.now.places[at] = None;
                model.now.sizes[at] = 0;
                let gone = files.describe(number) == Err(Failure::NotFound);
                ensure(gone, "a removed file is still there")
            }
            _ => {
                files.sync().map_err(|_| "a sync failed")?;
                model.sync();
                Ok(())
            }
        }
    }

    /// Replace the store. Whoever attaches must be able to tell.
    fn next_store(&mut self, store: &Running) -> Outcome<Running> {
        let first = self.number(store)?;
        ensure(self.number(store)? == first, "it changed its number")?;
        let next = self.cut(Fate::Lost)?;
        let same = self.number(&next)? == first;
        ensure(!same, "the next store has the same number")?;
        Ok(next)
    }

    fn number(&self, store: &Running) -> Outcome<u64> {
        let attached = self.connect(store)?.attach(&self.memory);
        let attached = attached.map_err(|_| "attaching again failed")?;
        Ok(attached.provider)
    }

    /// Cut the power while the store waits, and start the next one.
    fn cut(&mut self, fate: Fate) -> Outcome<Running> {
        disk::stop_after(1, fate);
        let read = self.sectors.read(0, &mut [0; SECTOR]);
        read.map_err(|_| "the disk failed")?;
        self.start()
    }

    fn sync(&self, store: &Running, model: &mut Model<'_>) -> Outcome {
        let synced = self.connect(store)?.sync();
        model.sync();
        synced.map_err(|_| "a sync failed")
    }

    /// Whatever happened since the last sync is gone after a power cut, and
    /// nothing else.
    fn stop(&mut self, model: &mut Model<'_>, fate: Fate) -> Outcome<Running> {
        let store = self.cut(fate)?;
        model.crash();
        self.compare(&self.connect(&store)?, model)?;
        Ok(store)
    }

    /// Make random requests until one of them changes something.
    fn change(&mut self, store: &Running, model: &mut Model<'_>) -> Outcome {
        let files = self.connect(store)?;
        let mut numbers = self.compare(&files, model)?;
        while !model.changed {
            self.step(&files, model, &mut numbers)?;
        }
        self.compare(&files, model).map(|_| ())
    }

    /// Sync, and cut the power after so many of the requests that this makes
    /// to the disk. The next store, which this returns, must find one of the
    /// two states, whole. If the sync needs fewer it must succeed.
    fn interrupt_a_sync(
        &mut self,
        store: &Running,
        model: &mut Model<'_>,
        requests: usize,
        fate: Fate,
    ) -> Outcome<Option<Running>> {
        let files = self.connect(store)?;
        let before = disk::requests();
        disk::stop_after(requests as u64, fate);
        let synced = files.sync();
        disk::go_on();
        match synced {
            Ok(()) => {
                let requests = (disk::requests() - before) as usize;
                self.longest = self.longest.max(requests);
                model.sync();
                self.compare(&files, model)?;
                Ok(None)
            }
            Err(Failure::Lost) => {
                self.interrupted += 1;
                self.longest = self.longest.max(requests + 1);
                let store = self.start()?;
                let files = self.connect(&store)?;
                if self.compare(&files, model).is_ok() {
                    model.sync();
                } else {
                    model.crash();
                    let old = self.compare(&files, model);
                    old.map_err(|_| "it left a mixture")?;
                }
                Ok(Some(store))
            }
            Err(_) => Err("a sync failed"),
        }
    }

    fn exclusive(&mut self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        let file = files
            .create_new(File::ROOT, b"new")
            .map_err(|_| "creation failed")?;
        self.is_new(file)?;
        let facts = files.describe(file).map_err(|_| "no description")?;
        ensure(
            facts.kind == Kind::File && facts.size == 0,
            "the new file was not empty",
        )?;
        files.memory.copy_in(0, b"kept");
        files.write(file, 0, 4).map_err(|_| "a write failed")?;
        let again = files.create_new(File::ROOT, b"new");
        ensure(
            again == Err(Failure::Exists),
            "an existing name was accepted",
        )?;
        let found = files.find(File::ROOT, b"new", Some(Kind::File));
        let same = matches!(found, Ok((id, facts)) if id == file && facts.size == 4);
        ensure(same, "the original file was replaced")?;
        let mut bytes = [0; 4];
        let read = files.read(file, 0, 4);
        files.memory.copy_out(0, &mut bytes);
        ensure(read == Ok(4) && &bytes == b"kept", "the contents changed")?;
        files.remove(file).map_err(|_| "removing failed")?;
        let next = files
            .create_new(File::ROOT, b"new")
            .map_err(|_| "the name stayed taken")?;
        self.is_new(next)?;
        files.remove(next).map_err(|_| "removing failed")
    }

    fn appends(&mut self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        let (file, _) = files
            .find(File::ROOT, b"log", Some(Kind::File))
            .map_err(|_| "no file")?;
        self.is_new(file)?;
        files.memory.copy_in(0, b"abc");
        ensure(
            files.append(file, 3) == Ok(3),
            "wrong end after the first append",
        )?;
        files.resize(file, 2).map_err(|_| "shortening failed")?;
        files.memory.copy_in(0, b"de");
        ensure(files.append(file, 2) == Ok(4), "wrong end after shortening")?;
        let mut bytes = [0; 4];
        let read = files.read(file, 0, 5);
        files.memory.copy_out(0, &mut bytes);
        ensure(read == Ok(4) && &bytes == b"abde", "an append lost bytes")?;
        files.remove(file).map_err(|_| "removing failed")
    }

    fn refusals(&mut self, store: &Running) -> Outcome {
        const ROOT: u64 = File::ROOT.0;
        const NEW: u64 = Kind::File as u64;
        let files = self.connect(store)?;
        let make = |name, kind| files.find(File::ROOT, name, Some(kind));
        let (file, _) = make(b"rules", Kind::File).map_err(|_| "no file")?;
        self.is_new(file)?;
        let (directory, _) = make(b"above", Kind::Directory).map_err(|_| "no directory")?;
        self.is_new(directory)?;
        let below = files.find(directory, b"below", Some(Kind::Directory));
        let (below, _) = below.map_err(|_| "no directory")?;
        self.is_new(below)?;
        let missing = !file.0;
        let room = files.memory.len() as u64;
        for (words, failure) in [
            ([FIND, ROOT, 0, NEW], Failure::Invalid),
            ([FIND, ROOT, NAME_BYTES as u64 + 1, NEW], Failure::Invalid),
            ([FIND, ROOT, u64::MAX, NEW], Failure::Invalid),
            ([FIND, ROOT, 6, 3], Failure::Invalid),
            ([FIND, file.0, 6, NEW], Failure::Invalid),
            ([FIND, missing, 6, NEW], Failure::NotFound),
            ([CREATE_NEW, ROOT, 0, 0], Failure::Invalid),
            (
                [CREATE_NEW, ROOT, NAME_BYTES as u64 + 1, 0],
                Failure::Invalid,
            ),
            ([CREATE_NEW, ROOT, 6, 1], Failure::Invalid),
            ([CREATE_NEW, file.0, 6, 0], Failure::Invalid),
            ([CREATE_NEW, missing, 6, 0], Failure::NotFound),
            ([LOCK, ROOT, 0, 1], Failure::Invalid),
            ([LOCK, directory.0, 0, 1], Failure::Invalid),
            ([LOCK, missing, 0, 1], Failure::NotFound),
            ([DESCRIBE, missing, 0, 0], Failure::NotFound),
            ([READ, file.0, 0, room + 1], Failure::Invalid),
            ([READ, file.0, u64::MAX, 2], Failure::Invalid),
            ([READ, directory.0, 0, 1], Failure::Invalid),
            ([READ, ROOT, 0, 1], Failure::Invalid),
            ([WRITE, file.0, 0, 0], Failure::Invalid),
            ([WRITE, file.0, 0, room + 1], Failure::Invalid),
            ([WRITE, file.0, u64::MAX, 2], Failure::Invalid),
            ([WRITE, file.0, 1 << 50, 1], Failure::NoSpace),
            ([WRITE, directory.0, 0, 1], Failure::Invalid),
            ([WRITE, ROOT, 0, 1], Failure::Invalid),
            ([APPEND, file.0, 0, 0], Failure::Invalid),
            ([APPEND, file.0, 0, room + 1], Failure::Invalid),
            ([APPEND, file.0, 1, 1], Failure::Invalid),
            ([APPEND, directory.0, 0, 1], Failure::Invalid),
            ([APPEND, ROOT, 0, 1], Failure::Invalid),
            ([APPEND, missing, 0, 1], Failure::NotFound),
            ([RESIZE, file.0, 1 << 50, 0], Failure::NoSpace),
            ([RESIZE, file.0, u64::MAX, 0], Failure::NoSpace),
            ([RESIZE, directory.0, 1, 0], Failure::Invalid),
            ([RENAME, file.0, ROOT, 0], Failure::Invalid),
            ([RENAME, file.0, file.0, 6], Failure::Invalid),
            ([RENAME, file.0, missing, 6], Failure::NotFound),
            ([RENAME, directory.0, directory.0, 6], Failure::Invalid),
            ([RENAME, directory.0, below.0, 6], Failure::Invalid),
            ([RENAME, ROOT, directory.0, 6], Failure::Invalid),
            ([REMOVE, ROOT, 0, 0], Failure::Invalid),
            ([REMOVE, directory.0, 0, 0], Failure::NotEmpty),
            ([READ, missing, 0, 1], Failure::NotFound),
            ([WRITE, missing, 0, 1], Failure::NotFound),
            ([RESIZE, missing, 0, 0], Failure::NotFound),
            ([RENAME, missing, ROOT, 6], Failure::NotFound),
            ([REMOVE, missing, 0, 0], Failure::NotFound),
            ([LIST, below.0, 0, 0], Failure::NotFound),
            ([LIST, file.0, 0, 0], Failure::Invalid),
            ([LIST, missing, 0, 0], Failure::NotFound),
            ([99, 0, 0, 0], Failure::Invalid),
        ] {
            files.memory.copy_in(0, b"a name");
            if files.ask(words) != Err(failure) {
                println!("files: {words:?} was not refused with {failure:?}");
                return Err("a request that breaks a rule was not refused");
            }
        }
        let taken = files.create_new(File::ROOT, b"above");
        ensure(taken == Err(Failure::Exists), "a directory name was taken")?;
        let describe = |file| files.describe(file).ok();
        let facts = |kind, directory| {
            Some(Facts {
                kind,
                size: 0,
                directory,
            })
        };
        let same = describe(File::ROOT) == Some(Facts::ROOT)
            && describe(file) == facts(Kind::File, File::ROOT)
            && describe(directory) == facts(Kind::Directory, File::ROOT)
            && describe(below) == facts(Kind::Directory, directory)
            && self.names(&files, File::ROOT)? == 2
            && self.names(&files, directory)? == 1;
        ensure(same, "a refused request changed something")?;
        let all = [below, directory, file].into_iter();
        let removed = all.map(|file| files.remove(file)).find(Result::is_err);
        ensure(removed.is_none(), "removing failed")
    }

    /// How many files a directory has.
    fn names(&self, files: &Files<'_>, directory: File) -> Outcome<usize> {
        let mut last = None;
        for count in 0..NUMBERS {
            match files.list(directory, last) {
                Ok((file, ..)) => last = Some(file),
                Err(Failure::NotFound) => return Ok(count),
                Err(_) => break,
            }
        }
        Err("listing failed")
    }

    /// The same name can be in several directories, and what is in one moves
    /// with it.
    fn tree(&mut self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        let mut make = |directory, name: &[u8], kind| {
            let (file, _) = files
                .find(directory, name, Some(kind))
                .map_err(|_| "no file")?;
            self.is_new(file).map(|()| file)
        };
        let one = make(File::ROOT, b"one", Kind::Directory)?;
        let two = make(File::ROOT, b"two", Kind::Directory)?;
        let inner = make(one, b"inner", Kind::Directory)?;
        let mut all = [File::ROOT; 4];
        for (value, (file, directory)) in all
            .iter_mut()
            .zip([File::ROOT, one, two, inner])
            .enumerate()
        {
            *file = make(directory, b"same", Kind::File)?;
            files.memory.write(0, value as u8);
            files.write(*file, 0, 1).map_err(|_| "a write failed")?;
        }
        let holds = |directory, value: usize| {
            let found = files.find(directory, b"same", None);
            let (file, facts) = found.map_err(|_| "a file is missing")?;
            let read = files.read(file, 0, 2) == Ok(1);
            let right = read && files.memory.read::<u8>(0) == value as u8;
            let same = right && file == all[value] && facts.directory == directory;
            ensure(same, "a name leads to a file of another directory")
        };
        for (value, directory) in [File::ROOT, one, two, inner].into_iter().enumerate() {
            holds(directory, value)?;
        }
        // Now `one/inner` becomes `two/moved`, and its file goes along.
        let moved = files.rename(inner, two, b"moved");
        moved.map_err(|_| "renaming failed")?;
        let gone = files.find(one, b"inner", None) == Err(Failure::NotFound);
        ensure(gone, "a directory is still where it was")?;
        let (found, _) = files
            .find(two, b"moved", None)
            .map_err(|_| "no directory")?;
        ensure(found == inner, "a directory changed its number")?;
        holds(inner, 3)?;
        // A file moves out and replaces the one of the same name.
        files
            .rename(all[3], File::ROOT, b"same")
            .map_err(|_| "renaming failed")?;
        let replaced = files.describe(all[0]) == Err(Failure::NotFound);
        ensure(replaced, "a replaced file is still there")?;
        holds(File::ROOT, 3)?;
        let mut all = [all[3], all[1], all[2], inner, one, two].into_iter();
        ensure(
            all.all(|file| files.remove(file).is_ok()),
            "removing failed",
        )
    }

    /// Another client needs memory of its own. It takes that away again, and
    /// only its own requests may fail.
    fn strangers(&mut self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        let other = &store.other;
        let (file, _) = files
            .find(File::ROOT, b"mine", Some(Kind::File))
            .map_err(|_| "no file")?;
        self.is_new(file)?;
        files.memory.write(0, 7_u8);
        files.write(file, 0, 1).map_err(|_| "a write failed")?;
        let refused = || -> Outcome {
            for words in [
                [FIND, 0, 1, 0],
                [CREATE_NEW, 0, 1, 0],
                [LOCK, file.0, 1, Lock::Exclusive as u64],
                [READ, file.0, 0, 1],
                [WRITE, file.0, 0, 1],
                [APPEND, file.0, 0, 1],
                [WRITE, file.0, 2 * PAGE as u64, 1],
                [RENAME, file.0, 0, 1],
                [LIST, 0, 0, 0],
            ] {
                let answer = other.call(words).map_err(|_| "a client ended the store")?;
                ensure(
                    answer[0] == Failure::NotAttached as u64,
                    "a client without memory was served",
                )?;
            }
            Ok(())
        };
        refused()?;
        let resource = |_| "no memory for the test";
        let short = startup::budget().create(2, 4).map_err(resource)?;
        let memory = short.memory(1).map_err(resource)?;
        let lent = memory.duplicate(rights::READ | rights::WRITE);
        let lent = lent.map_err(resource)?.into_raw();
        let answer = other.call_with(lent, [ATTACH, 0, 0, 0]);
        ensure(
            matches!(answer, Ok(([0, ..], _))),
            "a second client was refused",
        )?;
        files.memory.write(0, 9_u8);
        let listed = other.call([LIST, 0, 0, 0]);
        ensure(
            listed == Ok([0, file.0, Kind::File as u64, 4]),
            "two clients see different files",
        )?;
        ensure(
            files.memory.read::<u8>(0) == 9,
            "an answer reached another client's memory",
        )?;
        short.destroy().map_err(resource)?;
        refused()?;
        ensure(
            files.read(file, 0, 2) == Ok(1) && files.memory.read::<u8>(0) == 7,
            "a refused request changed something",
        )?;
        files.remove(file).map_err(|_| "removing failed")
    }

    fn readers(&mut self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        let failed = |_| "a file request failed";
        let service = store
            .other
            .duplicate(rights::CALL)
            .map_err(|_| "no client")?;
        let other = Files::new(service, self.space, &self.memory).map_err(failed)?;
        let (old, _) = files
            .open(File::ROOT, b"note", Opening::New)
            .map_err(failed)?;
        self.is_new(old)?;
        let taken = other.open(File::ROOT, b"note", Opening::New);
        ensure(taken == Err(Failure::Exists), "a second creator succeeded")?;
        files.memory.copy_in(0, b"old");
        files.write(old, 0, 3).map_err(failed)?;
        let (new, _) = other
            .open(File::ROOT, b"new", Opening::OrCreate)
            .map_err(failed)?;
        self.is_new(new)?;
        let same = files.open(File::ROOT, b"new", Opening::Existing);
        ensure(
            same == Ok((new, Kind::File)),
            "two readers saw different files",
        )?;
        other.rename(new, File::ROOT, b"note").map_err(failed)?;
        other.remove(new).map_err(failed)?;
        other.sync().map_err(failed)?;
        ensure(
            files.list(File::ROOT, None) == Err(Failure::NotFound),
            "a removed name remained",
        )?;
        ensure(
            other.read_open(old, 0, 1) == Err(Failure::NotFound),
            "a stranger read the old file",
        )?;
        ensure(
            files.read(old, 0, 1) == Err(Failure::NotFound),
            "a stale number worked",
        )?;
        ensure(
            files.write(old, 0, 1) == Err(Failure::NotFound),
            "a removed file changed",
        )?;
        let read = files.read_open(old, 1, 8);
        let mut bytes = [0; 2];
        files.memory.copy_out(0, &mut bytes);
        ensure(
            read == Ok((2, 3)) && &bytes == b"ld",
            "the old contents changed",
        )?;
        files.close(old).map_err(failed)?;
        ensure(
            files.read_open(old, 0, 1) == Err(Failure::NotFound),
            "a closed reader worked",
        )?;
        other.close(new).map_err(failed)?;
        ensure(
            files.read_open(new, 0, 1) == Ok((0, 0)),
            "another client closed our file",
        )?;
        files.attach(&self.memory).map_err(failed)?;
        ensure(
            files.read_open(new, 0, 1) == Err(Failure::NotFound),
            "a reader survived reattachment",
        )
    }

    fn locks(&mut self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        let failed = |_| "no second client";
        let short = startup::budget().create(2, 4).map_err(failed)?;
        let memory = short.memory(1).map_err(failed)?;
        let service = store.other.duplicate(rights::CALL).map_err(failed)?;
        let other = Files::new(service, self.space, &memory).map_err(|_| "attaching failed")?;
        let file = files
            .create_new(File::ROOT, b"locked")
            .map_err(|_| "no file")?;
        self.is_new(file)?;
        let exclusive = Some(Lock::Exclusive);
        let shared = Some(Lock::Shared);
        let first = |mode| files.try_lock(file, 1, mode);
        let second = |mode| other.try_lock(file, 1, mode);
        ensure(first(exclusive) == Ok(true), "no lock")?;
        let invalid = files.ask([LOCK, file.0, 1, 3]);
        ensure(
            invalid == Err(Failure::Invalid),
            "an unknown lock was accepted",
        )?;
        ensure(second(None) == Ok(true), "giving up an absent lock failed")?;
        ensure(
            second(shared) == Ok(false),
            "another client shared an exclusive lock",
        )?;
        ensure(
            files.try_lock(file, 2, exclusive) == Ok(false),
            "a second owner got the lock",
        )?;
        ensure(
            first(shared) == Ok(true),
            "the owner could not share its lock",
        )?;
        ensure(second(shared) == Ok(true), "two clients could not share")?;
        ensure(
            first(exclusive) == Ok(false),
            "the other reader was ignored",
        )?;
        ensure(
            second(exclusive) == Ok(true),
            "a failed upgrade kept a lock",
        )?;
        for owner in 1..=256 {
            let lock = other.try_lock(file, owner, shared);
            ensure(lock == Ok(true), "too few locks fit")?;
        }
        let full = other.try_lock(file, 257, shared);
        ensure(
            full == Err(Failure::NoSpace),
            "the client exceeded its limit",
        )?;
        ensure(first(shared) == Ok(true), "one client used another's share")?;
        ensure(first(exclusive) == Ok(false), "a full set lost its locks")?;
        other.attach(&memory).map_err(|_| "reattaching failed")?;
        ensure(first(exclusive) == Ok(true), "a lock survived reattachment")?;
        ensure(first(None) == Ok(true), "release failed")?;
        ensure(second(exclusive) == Ok(true), "the lock stayed taken")?;
        drop(other);
        short.destroy().map_err(failed)?;
        ensure(first(exclusive) == Ok(true), "a lock outlived its memory")?;
        files.remove(file).map_err(|_| "a lock prevented removal")?;
        ensure(first(None) == Ok(true), "the removed file kept its lock")
    }

    /// Take the memory of a client away at any moment of a large write.
    fn thefts(&mut self, store: &Running) -> Outcome {
        const PAGES: u64 = 64;
        const LENGTH: u64 = PAGES * PAGE as u64;
        let files = self.connect(store)?;
        let resource = |_| "no memory for the test";
        let budget = startup::budget();
        let thief = Thief::new(self.space, &budget).map_err(resource)?;
        let (file, _) = files
            .find(File::ROOT, b"mine", Some(Kind::File))
            .map_err(|_| "no file")?;
        self.is_new(file)?;
        let mut time = 0;
        for round in 0..THEFTS {
            // The file is one page of sevens, and new memory is zero.
            for word in 0..PAGE / 8 {
                files.memory.write(word * 8, u64::from_ne_bytes([7; 8]));
            }
            let set = files.resize(file, 0);
            let set = set.and_then(|()| files.write(file, 0, PAGE));
            set.map_err(|_| "a write failed")?;

            let short = budget.create(PAGES + 1, 4).map_err(resource)?;
            let memory = short.memory(PAGES).map_err(resource)?.into_raw();
            let attached = store.other.call_with(memory, [ATTACH, 0, 0, 0]);
            attached.map_err(|_| "a client ended the store")?;
            if round > 0 {
                let moment = self.random.below(time as usize) as u64;
                thief.take(short, moment).map_err(resource)?;
            }
            let start = now();
            let answer = store.other.call([WRITE, file.0, 0, LENGTH]);
            let [status, ..] = answer.map_err(|_| "a client ended the store")?;
            time = time.max(now() - start);

            let size = files.describe(file).map_err(|_| "no description")?.size;
            files.read(file, 0, 8).map_err(|_| "a read failed")?;
            let old = files.memory.read::<u8>(0) == 7 && size == PAGE as u64;
            let new = files.memory.read::<u8>(0) == 0 && size == LENGTH;
            if status == 0 {
                ensure(new, "a write was cut short")?;
            } else if status == Failure::NotAttached as u64 {
                ensure(old, "a refused write changed something")?;
            } else {
                ensure(status == Failure::Device as u64, "a write failed")?;
            }
        }
        files.remove(file).map_err(|_| "removing failed")
    }

    /// Remove files while they are being listed. The others must all appear,
    /// each of them once.
    fn listing(&mut self, store: &Running) -> Outcome {
        let files = self.connect(store)?;
        const COUNT: usize = 40;
        let name = |at: usize| [b'0' + (at / 10) as u8, b'0' + (at % 10) as u8];
        let mut numbers = [File(0); COUNT];
        for (at, number) in numbers.iter_mut().enumerate() {
            (*number, _) = files
                .find(File::ROOT, &name(at), Some(Kind::File))
                .map_err(|_| "no file")?;
            self.is_new(*number)?;
        }
        let mut left = COUNT;
        let mut seen = [false; COUNT];
        let mut last = None;
        while let Ok((file, _, found)) = files.list(File::ROOT, last) {
            let at = numbers.iter().position(|&number| number == file);
            let at = at.ok_or("an unknown file was listed")?;
            ensure(!seen[at], "a file was listed twice")?;
            ensure(found.as_bytes() == name(at), "a file has the wrong name")?;
            seen[at] = true;
            last = Some(file);
            // The one just listed, and now and then one that is yet to come.
            let other = (0..COUNT).find(|&other| !seen[other] && other % 5 == 0);
            for at in [Some(at), other].into_iter().flatten() {
                files.remove(numbers[at]).map_err(|_| "removing failed")?;
                seen[at] = true;
                left -= 1;
            }
        }
        ensure(left == 0, "a file was not listed")?;
        ensure(
            files.list(File::ROOT, None) == Err(Failure::NotFound),
            "a file is left",
        )
    }

    /// Create a file and write to it until nothing more fits. Each page of
    /// it begins with its position.
    fn pour(&mut self, files: &Files<'_>, name: &[u8]) -> Outcome<u64> {
        let (file, _) = files
            .find(File::ROOT, name, Some(Kind::File))
            .map_err(|_| "no file")?;
        self.is_new(file)?;
        for index in 0..files.memory.len() {
            files.memory.write(index, name[0]);
        }
        let mut written = 0;
        for pages in 0..MEMORY_PAGES {
            // Unless the file is new, there is now room for a part of the
            // next write, but not for all of it.
            let less = (written / PAGE as u64).saturating_sub(pages) * PAGE as u64;
            match files.resize(file, less) {
                Ok(()) => written = less,
                Err(Failure::NoSpace) => {}
                Err(_) => return Err("resizing failed"),
            }
            let mut length = files.memory.len();
            while length >= SECTOR {
                if written % PAGE as u64 == 0 {
                    for at in (0..length).step_by(PAGE) {
                        files.memory.write(at, written + at as u64);
                    }
                }
                match files.write(file, written, length) {
                    Ok(()) => written += length as u64,
                    Err(Failure::NoSpace) => {
                        let now = files.describe(file).map(|facts| facts.size);
                        if now != Ok(written) {
                            self.parts += 1;
                        }
                        length /= 2;
                    }
                    Err(_) => return Err("a write failed"),
                }
            }
        }
        Ok(written)
    }

    /// Many files and a full disk. Returns the sizes of the two large ones.
    fn fill(&mut self, store: &Running, model: &Model<'_>) -> Outcome<[u64; 2]> {
        let files = self.connect(store)?;
        for index in 0..SMALL {
            let found = files.find(File::ROOT, &small(index), Some(Kind::File));
            let (file, _) = found.map_err(|_| "too few files are possible")?;
            self.is_new(file)?;
            files.memory.write(0, index as u8);
            files.write(file, 0, 1).map_err(|_| "a write failed")?;
        }
        let bytes = self.disk_bytes()?;
        // The first may end at the largest size of a file, the second only
        // when the disk is full.
        let first = self.pour(&files, LARGE[0])?;
        ensure(first >= bytes / 4, "a file cannot fill a quarter of it")?;
        let second = self.pour(&files, LARGE[1])?;
        let others = SMALL + model.now.sizes.iter().sum::<usize>();
        let all = first + second + others as u64;
        ensure(all >= bytes / 3, "the files cannot fill a third of it")?;
        files.sync().map_err(|_| "a full store cannot sync")?;
        Ok([first, second])
    }

    /// The files that [`Self::fill`] made are all there, also after a power
    /// cut. Without them there is room again.
    fn empty(&mut self, store: &Running, model: &mut Model<'_>, sizes: [u64; 2]) -> Outcome {
        model.sync();
        self.has_all(&self.connect(store)?, sizes)?;
        let store = self.cut(Fate::Lost)?;
        let files = self.connect(&store)?;
        self.has_all(&files, sizes)?;
        let made = (0..SMALL).map(small);
        for name in made.chain([*LARGE[0], *LARGE[1]]) {
            let (file, _) = files.find(File::ROOT, &name, None).map_err(|_| "no file")?;
            files.remove(file).map_err(|_| "removing failed")?;
        }
        self.compare(&files, model)?;
        self.crowd(&files)?;
        files.sync().map_err(|_| "a crowded store cannot sync")
    }

    /// Compare what [`Self::fill`] wrote.
    fn has_all(&self, files: &Files<'_>, sizes: [u64; 2]) -> Outcome {
        for index in 0..SMALL {
            let found = files.find(File::ROOT, &small(index), None);
            let (file, Facts { size, .. }) = found.map_err(|_| "no file")?;
            let read = files.read(file, 0, 2);
            let same = files.memory.read::<u8>(0) == index as u8;
            ensure(size == 1 && read == Ok(1) && same, "a small file changed")?;
        }
        for (name, expected) in LARGE.into_iter().zip(sizes) {
            let found = files.find(File::ROOT, name, None);
            let (file, Facts { size, .. }) = found.map_err(|_| "no file")?;
            ensure(size == expected, "a refused write changed the size")?;
            let length = files.memory.len();
            for position in (0..size).step_by(length) {
                let read = files.read(file, position, length);
                let expected = length.min((size - position) as usize);
                ensure(read == Ok(expected), "a read was cut short or failed")?;
                for at in (0..expected / PAGE).map(|page| page * PAGE) {
                    let begin = files.memory.read::<u64>(at);
                    let end = files.memory.read::<u8>(at + PAGE - 1);
                    let same = begin == position + at as u64 && end == name[0];
                    ensure(same, "a large file has the wrong contents")?;
                }
            }
        }
        Ok(())
    }

    /// Create files until the store has no room for more.
    fn crowd(&mut self, files: &Files<'_>) -> Outcome {
        for index in 0..CROWDED {
            let name = [b'c', b'0' + (index % 50) as u8, b'0' + (index / 50) as u8];
            match files.find(File::ROOT, &name, Some(Kind::File)) {
                Ok((file, _)) => self.is_new(file)?,
                Err(Failure::NoSpace) => {
                    let missing = files.find(File::ROOT, &name, None) == Err(Failure::NotFound);
                    return ensure(missing, "a refused file exists");
                }
                Err(_) => return Err("a file too many was not refused for lack of room"),
            }
        }
        Ok(())
    }
}

/// The badges of the clients of the disk.
const STORE: u64 = 7;
const OWN: u64 = 8;

const LARGE: [&[u8; 3]; 2] = [b"big", b"end"];

fn small(index: usize) -> [u8; 3] {
    [b'z', b'0' + (index / 10) as u8, b'0' + (index % 10) as u8]
}
