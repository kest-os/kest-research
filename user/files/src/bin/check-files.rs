//! Tests a file store, whose program is named in the argument.
//!
//! This program starts the store itself, on the block service it was given,
//! so that it can stop it at any moment and start it again. It compares the
//! store with a simple model that is kept in memory twice: as it is now and
//! as it was at the last sync.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU64, Ordering};
use kest::console;
use kest::files::{
    ATTACH, FIND, Failure, File, Files, LIST, NAME_BYTES, Name, READ, REMOVE, RENAME, RESIZE, SYNC,
    WRITE,
};
use kest::launch::Launch;
use kest::map::Mapping;
use kest::object::{Budget, Channel, Memory, Message, Space, sleep};
use kest::testing::{Outcome, Random, crowd, ensure};
use kest::{block, bundle, now, println, rights, startup, thread};

kest::main!(main);

const FILES: usize = 10;
/// The model keeps this many bytes of each file. No file grows further.
const MOST: usize = 48 * 1024;
/// The model's files and one of a quarter of the disk must fit into the
/// third that every store can fill.
const SMALLEST_DISK: u64 = 12 * (FILES * MOST) as u64;
const MEMORY_PAGES: u64 = 4;
const STEPS: usize = 1500;
const CRASHES: usize = 24;
/// Nanoseconds that a sync may run before the store is stopped.
const LONGEST_WAIT: usize = 4_000_000;

/// One of the two states the model remembers.
#[derive(Clone, Copy)]
struct State {
    names: [Option<Name>; FILES],
    sizes: [usize; FILES],
}

const EMPTY: State = State {
    names: [None; FILES],
    sizes: [0; FILES],
};

struct Model<'a> {
    now: State,
    synced: State,
    /// The contents of every file now, then those at the last sync.
    contents: Mapping<'a>,
}

const NOW: usize = 0;
const SYNCED: usize = FILES * MOST;

impl Model<'_> {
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
    }

    fn crash(&mut self) {
        self.copy(NOW, SYNCED);
        self.now = self.synced;
    }
}

/// A running store and a client of it.
struct Running {
    budget: Budget,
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
    events: Channel,
    timer: Channel,
    memory: Memory,
    random: Random,
}

fn main() -> u64 {
    let seed = now() | 1;
    match run(seed) {
        Ok(()) => {
            println!("files: every promise held");
            0
        }
        Err(promise) => {
            println!("files: {promise} (seed {seed})");
            1
        }
    }
}

fn run(seed: u64) -> Outcome {
    let space = startup::space();
    let budget = startup::budget();
    let bundle = Memory::from_raw(startup::require(startup::BUNDLE));
    // SAFETY: This name is only ever given to the bundle.
    let files = unsafe { kest::map::immutable(&space, bundle) }.map_err(|_| "no bundle")?;
    let wanted = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let program = bundle::files(files)
        .find(|file| file.name == wanted.trim())
        .ok_or("the argument must name a store")?;
    let resource = |_| "no memory for the test";
    let mut tester = Tester {
        space: &space,
        program: program.bytes,
        disk: Channel::from_raw(startup::require(block::NAME)),
        events: budget.channel().map_err(resource)?,
        timer: budget.channel().map_err(resource)?,
        memory: budget.memory(MEMORY_PAGES).map_err(resource)?,
        random: Random(seed),
    };
    let pages = (2 * FILES * MOST) as u64 / kest::PAGE;
    let contents = budget.memory(pages).map_err(resource)?;
    let mut model = Model {
        now: EMPTY,
        synced: EMPTY,
        contents: Mapping::new(&space, &contents, true).map_err(resource)?,
    };

    ensure(
        tester.disk_bytes()? >= SMALLEST_DISK,
        "the disk is too small for this test",
    )?;
    let mut store = tester.start()?;
    let files = tester.connect(&store)?;
    ensure(
        files.list(None) == Err(Failure::NotFound),
        "a new store is not empty",
    )?;
    tester.refusals(&files)?;
    tester.listing(&files)?;
    tester.strangers(&files, &store.other)?;
    let busy = Failure::Busy as u64;
    crowd(&store.any, &tester.memory, 2, ATTACH, busy)?;
    ensure(
        files.list(None) == Err(Failure::NotFound),
        "a crowd took the place of a client",
    )?;
    drop(files);

    for crash in 0..CRASHES {
        let files = tester.connect(&store)?;
        let mut numbers = tester.compare(&files, &model)?;
        for _ in 0..tester.random.below(2 * STEPS / CRASHES) {
            tester.step(&files, &mut model, &mut numbers)?;
        }
        tester.compare(&files, &model)?;
        drop(files);
        if crash % 2 == 0 {
            // Between two requests.
            store
                .budget
                .destroy()
                .map_err(|_| "cannot stop the store")?;
            model.crash();
        } else {
            store = tester.interrupt_a_sync(store, &mut model)?;
            continue;
        }
        store = tester.start()?;
    }
    let files = tester.connect(&store)?;
    tester.compare(&files, &model)?;
    tester.capacity(&files, &model)
}

/// What the second thread asks for, and how it ended.
static SERVICE: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU64 = AtomicU64::new(PENDING);
const PENDING: u64 = u64::MAX;
const LOST: u64 = u64::MAX - 1;

extern "C" fn sync_elsewhere(_: u64) -> ! {
    let service = Channel::from_raw(SERVICE.load(Ordering::Acquire));
    let status = service
        .call([SYNC, 0, 0, 0])
        .map_or(LOST, |[status, ..]| status);
    STATUS.store(status, Ordering::Release);
    kest::end_thread()
}

impl<'a> Tester<'a> {
    fn disk_bytes(&self) -> Result<u64, &'static str> {
        let disk = self.disk.client(8).map_err(|_| "no handle")?;
        let description = disk.call([block::DESCRIBE, 0, 0, 0]);
        let [_, sectors, ..] = description.map_err(|_| "no description")?;
        Ok(sectors * block::SECTOR as u64)
    }

    fn start(&self) -> Result<Running, &'static str> {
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
            (block::NAME, self.disk.client(7).map_err(failed)?.into_raw()),
        ];
        let launch = Launch {
            space: self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: b"",
        };
        launch.start(self.program, grants).map_err(failed)?;
        // Close the receiving end here, so that callers hear at once if the
        // store ends.
        Ok(Running {
            budget,
            other: service.client(2).map_err(failed)?,
            any: service
                .duplicate(rights::CALL | rights::DUPLICATE)
                .map_err(failed)?,
            service: service.client(1).map_err(failed)?,
        })
    }

    fn connect(&self, store: &Running) -> Result<Files<'a>, &'static str> {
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

    /// Require exactly the files of the model, and learn their numbers.
    fn compare(
        &self,
        files: &Files<'_>,
        model: &Model<'_>,
    ) -> Result<[Option<File>; FILES], &'static str> {
        let state = &model.now;
        let mut numbers = [None; FILES];
        let expected = state.names.iter().flatten().count();
        let mut last = None;
        for index in 0..=expected {
            match files.list(last) {
                Ok((number, size, name)) => {
                    let at = state.names.iter().position(|known| *known == Some(name));
                    let at = at.ok_or("a file exists that should not")?;
                    ensure(numbers[at].is_none(), "a file was listed twice")?;
                    ensure(size == state.sizes[at] as u64, "a file has the wrong size")?;
                    numbers[at] = Some(number);
                    last = Some(number);
                }
                Err(Failure::NotFound) => {
                    ensure(index == expected, "a file is missing")?;
                }
                Err(_) => return Err("listing failed"),
            }
        }
        for (at, number) in numbers.iter().enumerate() {
            if let Some(number) = number {
                self.holds(files, model, at, *number, 0, state.sizes[at])?;
            }
        }
        Ok(numbers)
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

    /// One random request, on the store and on the model.
    fn step(
        &mut self,
        files: &Files<'_>,
        model: &mut Model<'_>,
        numbers: &mut [Option<File>; FILES],
    ) -> Outcome {
        let at = self.random.below(FILES);
        let size = model.now.sizes[at];
        let Some(number) = numbers[at] else {
            // Create a file in this free place, or find it elsewhere.
            let name = self.name();
            let known = model.now.names.iter().position(|n| *n == Some(name));
            let create = self.random.below(4) > 0;
            let found = files.find(name.as_bytes(), create);
            match (known, found) {
                (Some(known), Ok((file, size))) => {
                    ensure(Some(file) == numbers[known], "a file changed its number")?;
                    ensure(size == model.now.sizes[known] as u64, "a wrong size")?;
                }
                (None, Ok((file, 0))) if create => {
                    ensure(!numbers.contains(&Some(file)), "a number was used twice")?;
                    numbers[at] = Some(file);
                    model.now.names[at] = Some(name);
                    model.now.sizes[at] = 0;
                }
                (None, Err(Failure::NotFound)) if !create => {}
                _ => return Err("finding a file went wrong"),
            }
            return Ok(());
        };
        match self.random.below(100) {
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
                let past = files.read(number, size as u64, 100);
                ensure(past == Ok(0), "there is something past the end")
            }
            70..80 => {
                let new = self.random.below(MOST + 1);
                model.zero(at, size.min(new), new);
                model.now.sizes[at] = new;
                files
                    .resize(number, new as u64)
                    .map_err(|_| "resizing failed")
            }
            80..88 => {
                let name = self.name();
                let known = model.now.names.iter().position(|n| *n == Some(name));
                files
                    .rename(number, name.as_bytes())
                    .map_err(|_| "renaming failed")?;
                if let Some(other) = known.filter(|&other| other != at) {
                    let old = numbers[other].take().ok_or("a number is missing")?;
                    model.now.names[other] = None;
                    model.now.sizes[other] = 0;
                    ensure(
                        files.read(old, 0, 1) == Err(Failure::NotFound),
                        "a replaced file is still there",
                    )?;
                }
                model.now.names[at] = Some(name);
                Ok(())
            }
            88..94 => {
                files.remove(number).map_err(|_| "removing failed")?;
                numbers[at] = None;
                model.now.names[at] = None;
                model.now.sizes[at] = 0;
                ensure(
                    files.read(number, 0, 1) == Err(Failure::NotFound),
                    "a removed file is still there",
                )
            }
            _ => {
                files.sync().map_err(|_| "a sync failed")?;
                model.sync();
                Ok(())
            }
        }
    }

    /// Stop the store while another thread waits for a sync. The next store
    /// must find one of the two states, whole.
    fn interrupt_a_sync(
        &mut self,
        store: Running,
        model: &mut Model<'_>,
    ) -> Result<Running, &'static str> {
        let service = store.service.duplicate(rights::CALL);
        let service = service.map_err(|_| "no handle")?;
        STATUS.store(PENDING, Ordering::Relaxed);
        SERVICE.store(service.into_raw(), Ordering::Release);
        let own = startup::budget();
        thread::spawn(self.space, &own, sync_elsewhere, 0).map_err(|_| "no thread")?;
        // How long a sync takes depends on the store and the disk. Trying
        // several magnitudes stops many of them half-way.
        let longest = LONGEST_WAIT >> self.random.below(7);
        sleep(&self.timer, self.random.below(longest) as u64);
        store
            .budget
            .destroy()
            .map_err(|_| "cannot stop the store")?;
        while STATUS.load(Ordering::Acquire) == PENDING {
            kest::sys::yield_now();
        }
        let store = self.start()?;
        let files = self.connect(&store)?;
        match STATUS.load(Ordering::Acquire) {
            0 => {
                model.sync();
                self.compare(&files, model)?;
            }
            LOST => {
                if self.compare(&files, model).is_ok() {
                    model.sync();
                } else {
                    model.crash();
                    self.compare(&files, model)
                        .map_err(|_| "a crash during a sync left a mixture")?;
                }
            }
            _ => return Err("a sync failed"),
        }
        drop(files);
        Ok(store)
    }

    fn refusals(&self, files: &Files<'_>) -> Outcome {
        let (file, _) = files.find(b"rules", true).map_err(|_| "no file")?;
        let room = files.memory.len() as u64;
        for (words, failure) in [
            ([FIND, 0, 1, 0], Failure::Invalid),
            ([FIND, NAME_BYTES as u64 + 1, 1, 0], Failure::Invalid),
            ([FIND, u64::MAX, 1, 0], Failure::Invalid),
            ([READ, file.0, 0, room + 1], Failure::Invalid),
            ([READ, file.0, u64::MAX, 2], Failure::Invalid),
            ([WRITE, file.0, 0, 0], Failure::Invalid),
            ([WRITE, file.0, 0, room + 1], Failure::Invalid),
            ([WRITE, file.0, u64::MAX, 2], Failure::Invalid),
            ([WRITE, file.0, 1 << 50, 1], Failure::NoSpace),
            ([RESIZE, file.0, 1 << 50, 0], Failure::NoSpace),
            ([RESIZE, file.0, u64::MAX, 0], Failure::NoSpace),
            ([RENAME, file.0, 0, 0], Failure::Invalid),
            ([READ, !file.0, 0, 1], Failure::NotFound),
            ([WRITE, !file.0, 0, 1], Failure::NotFound),
            ([RESIZE, !file.0, 0, 0], Failure::NotFound),
            ([REMOVE, !file.0, 0, 0], Failure::NotFound),
            ([LIST, file.0, 0, 0], Failure::NotFound),
            ([99, 0, 0, 0], Failure::Invalid),
        ] {
            files.memory.copy_in(0, b"a name");
            if files.ask(words) != Err(failure) {
                println!("files: {words:?} was not refused with {failure:?}");
                return Err("a request that breaks a rule was not refused");
            }
        }
        let listed = files.list(None).map_err(|_| "listing failed")?;
        ensure(
            listed.0 == file && listed.1 == 0 && listed.2.as_bytes() == b"rules",
            "a refused request changed something",
        )?;
        files.remove(file).map_err(|_| "removing failed")
    }

    /// Another client needs memory of its own. It takes that away again, and
    /// only its own requests may fail.
    fn strangers(&self, files: &Files<'_>, other: &Channel) -> Outcome {
        let (file, _) = files.find(b"mine", true).map_err(|_| "no file")?;
        files.memory.write(0, 7_u8);
        files.write(file, 0, 1).map_err(|_| "a write failed")?;
        let refused = || -> Outcome {
            for words in [
                [FIND, 1, 1, 0],
                [READ, file.0, 0, 1],
                [WRITE, file.0, 0, 1],
                [RENAME, file.0, 1, 0],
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
            listed == Ok([0, file.0, 1, 4]),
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

    /// Remove files while they are being listed. The others must all appear,
    /// each of them once.
    fn listing(&self, files: &Files<'_>) -> Outcome {
        const COUNT: usize = 40;
        let name = |at: usize| [b'0' + (at / 10) as u8, b'0' + (at % 10) as u8];
        let mut numbers = [File(0); COUNT];
        for (at, number) in numbers.iter_mut().enumerate() {
            (*number, _) = files.find(&name(at), true).map_err(|_| "no file")?;
            ensure(number.0 != 0, "a file has the number zero")?;
        }
        let mut left = COUNT;
        let mut seen = [false; COUNT];
        let mut last = None;
        while let Ok((file, _, found)) = files.list(last) {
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
        ensure(files.list(None) == Err(Failure::NotFound), "a file is left")
    }

    /// Create a file and write the memory to it until nothing more fits.
    fn fill(&self, files: &Files<'_>, name: &[u8]) -> Result<(File, u64), &'static str> {
        let (file, _) = files.find(name, true).map_err(|_| "no file")?;
        let mut length = files.memory.len();
        let mut written = 0;
        while length > 0 {
            match files.write(file, written, length) {
                Ok(()) => written += length as u64,
                Err(Failure::NoSpace) => length /= 2,
                Err(_) => return Err("a write failed"),
            }
        }
        Ok((file, written))
    }

    /// Many files and a full disk, without harm to what is there.
    fn capacity(&self, files: &Files<'_>, model: &Model<'_>) -> Outcome {
        // With the two below and those of the model there are never more
        // than the 64 files that every store must hold.
        let mut made = [None; 64 - FILES - 2];
        for (index, slot) in made.iter_mut().enumerate() {
            let name = [b'z', b'0' + (index / 10) as u8, b'0' + (index % 10) as u8];
            let (file, _) = files
                .find(&name, true)
                .map_err(|_| "too few files are possible")?;
            files.memory.write(0, index as u8);
            files.write(file, 0, 1).map_err(|_| "a write failed")?;
            *slot = Some(file);
        }
        let bytes = self.disk_bytes()?;
        for index in 0..files.memory.len() {
            files.memory.write(index, 0x5a_u8);
        }
        // The first may end at the largest size of a file, the second only
        // when the disk is full.
        let (big, first) = self.fill(files, b"big")?;
        ensure(
            first >= bytes / 4,
            "a file cannot fill a quarter of the disk",
        )?;
        let (rest, second) = self.fill(files, b"rest")?;
        let small = made.len() + model.now.sizes.iter().sum::<usize>();
        ensure(
            first + second + small as u64 >= bytes / 3,
            "the files cannot fill a third of the disk",
        )?;
        files.sync().map_err(|_| "a full store cannot sync")?;
        for (index, file) in made.into_iter().flatten().enumerate() {
            ensure(files.read(file, 0, 2) == Ok(1), "a small file changed")?;
            ensure(
                files.memory.read::<u8>(0) == index as u8,
                "a small file changed",
            )?;
            files.remove(file).map_err(|_| "removing failed")?;
        }
        for file in [big, rest] {
            files.remove(file).map_err(|_| "removing failed")?;
        }
        self.compare(files, model).map(|_| ())
    }
}
