//! Stop a Linux job during an append. The supervisor starts TreeFS itself
//! so it can hold a disk reply and measure charges while the store runs.
//! As in the shell, each job and its view of the store share one budget.
#![no_std]
#![no_main]

mod disk;

use kest::files::{self, Failure, File, Files, Kind};
use kest::launch::Launch;
use kest::object::{Budget, Channel, Memory, Message, Space};
use kest::startup::{self, BUNDLE, LISTEN};
use kest::testing::{Outcome, Report, ensure};
use kest::{FOREVER, block, bundle, console, now, println, random, rights, system};

kest::main!(main);

const STOPS: usize = 40;
const PROMISE: &str = "stopping a writer leaves the reader and store working";
const READER: u64 = system::FIRST_BADGE;
const DATA: &[u8] = b"data";
const NOTE: &[u8] = b"reader\n";
const FIRST: &[u8] = b"writer\n";
const SCRIPT: &[u8] = br#"read name < data || exit 1
[ "$name" = writer ] || exit 2
[ -f data ] && [ ! -f ../reader/data ] || exit 3
echo "$1" >> data
"#;

fn main() -> u64 {
    if let Some(listen) = startup::grant(LISTEN) {
        return read(Channel::from_raw(listen));
    }
    let mut report = Report::new("files", 0);
    if report.holds(PROMISE, run(&startup::space())).is_err() {
        return 1;
    }
    report.finish();
    0
}

/// Read continuously between two calls. The second call requires another
/// read after the stop, then leaves the reader idle for the budget check.
fn read(listen: Channel) -> u64 {
    let space = startup::space();
    let memory = startup::budget().memory(1).unwrap();
    let view = Channel::from_raw(startup::require(files::NAME));
    let store = Files::new(view, &space, &memory).unwrap();
    loop {
        let Ok(Message::Call { words, token, .. }) = listen.receive(FOREVER) else {
            return 1;
        };
        if words[1] != 0 {
            store.attach(&memory).unwrap();
        }
        let (own, _) = store.find(File::ROOT, DATA, None).unwrap();
        token.reply([0; 4]).unwrap();
        let mut reads = 0;
        loop {
            let stop = listen.receive(0);
            let mut bytes = [0; NOTE.len()];
            if store.read(own, 0, bytes.len() + 1) != Ok(bytes.len()) {
                return 2;
            }
            store.memory.copy_out(0, &mut bytes);
            if bytes != NOTE || store.read(File(words[0]), 0, 1) != Err(Failure::NotFound) {
                return 3;
            }
            reads += 1;
            if let Ok(Message::Call { token, .. }) = stop {
                token.reply([reads, 0, 0, 0]).unwrap();
                break;
            }
        }
    }
}

struct Jobs<'a> {
    space: &'a Space,
    bundle: Memory,
    programs: &'static [u8],
    disk: Channel,
    store: Channel,
    events: Channel,
}

impl Jobs<'_> {
    fn program(&self, name: &str) -> &'static [u8] {
        bundle::files(self.programs)
            .find(|file| file.name == name)
            .unwrap()
            .bytes
    }

    fn launch<const N: usize>(
        &self,
        name: &str,
        budget: &Budget,
        arguments: &[u8],
        supervisor: Option<&Channel>,
        grants: [(&str, u64); N],
    ) {
        let launch = Launch {
            space: self.space,
            budget,
            supervisor,
            arguments,
        };
        launch.start(self.program(name), grants).unwrap();
    }

    fn start_store(&self) -> Budget {
        let budget = startup::budget().create_with_share(4096, 512, 50).unwrap();
        let listen = self.store.duplicate(rights::RECEIVE).unwrap();
        let disk = self.disk.duplicate(rights::CALL).unwrap();
        self.launch(
            "treefs",
            &budget,
            b"",
            None,
            [(LISTEN, listen.into_raw()), (block::NAME, disk.into_raw())],
        );
        budget
    }

    fn within(&self, budget: &Budget, badge: u64, path: &[u8]) -> Channel {
        let view = budget.channel().unwrap();
        let listen = view.duplicate(rights::RECEIVE).unwrap();
        let store = self.store.badged(rights::CALL, badge).unwrap();
        self.launch(
            "within",
            budget,
            path,
            None,
            [(LISTEN, listen.into_raw()), ("store", store.into_raw())],
        );
        view.badged(rights::CALL, badge).unwrap()
    }

    fn reader(&self, budget: &Budget) -> Channel {
        let view = self.within(budget, READER, b"reader");
        let control = budget.channel().unwrap();
        let listen = control.duplicate(rights::RECEIVE).unwrap();
        self.launch(
            "check-files-stop",
            budget,
            b"",
            None,
            [(LISTEN, listen.into_raw()), (files::NAME, view.into_raw())],
        );
        control.duplicate(rights::CALL).unwrap()
    }

    fn stop_writer(&self, round: usize) -> Outcome {
        let badge = READER + round as u64;
        let own = startup::budget();
        let before = charges(&own);
        let budget = own.create_with_share(8192, 512, 100).unwrap();
        let reserved = charges(&own);
        let view = self.within(&budget, badge, b"writer");
        let supervisor = self.events.client(badge).unwrap();
        let mut command = *b"busybox sh run 00";
        command
            .last_chunk_mut::<2>()
            .unwrap()
            .copy_from_slice(&number(round));
        let programs = self.bundle.duplicate(rights::READ).unwrap();
        let give = |name| {
            startup::channel(name)
                .badged(rights::CALL, badge)
                .unwrap()
                .into_raw()
        };
        disk::hold(&self.events);
        self.launch(
            "linux",
            &budget,
            &command,
            Some(&supervisor),
            [
                (files::NAME, view.into_raw()),
                (BUNDLE, programs.into_raw()),
                (random::NAME, give(random::NAME)),
                (console::NAME, give(console::NAME)),
            ],
        );
        let event = self.events.receive(now() + 5_000_000_000);
        let Ok(Message::Call {
            token,
            words: [block::WRITE, ..],
            ..
        }) = event
        else {
            println!("writer {round}: {event:?}");
            return Err("the writer did not reach the disk");
        };
        let usage = budget.usage().unwrap();
        ensure(
            usage.frames > 0 && usage.objects > 0,
            "the writer has no live charges",
        )?;
        // The parent also pays for the budget itself and its handle.
        let [frames, objects, shares] = before;
        ensure(
            reserved
                == [
                    frames + usage.frame_limit,
                    objects + usage.object_limit + 2,
                    shares + usage.share,
                ],
            "the writer's reservation does not match its limits",
        )?;
        budget.destroy().unwrap();
        token.reply([0; 4]).unwrap();
        Ok(())
    }
}

/// Compare live resources. CPU time accumulates even after a job ends.
fn charges(budget: &Budget) -> [u64; 3] {
    let usage = budget.usage().unwrap();
    [usage.frames, usage.objects, usage.shares_given]
}

fn put(store: &Files<'_>, directory: File, name: &[u8], bytes: &[u8]) -> File {
    let file = store.create_new(directory, name).unwrap();
    store.memory.copy_in(0, bytes);
    store.write(file, 0, bytes.len()).unwrap();
    file
}

/// Each append must be distinguishable from every earlier one, even
/// when two calls write the same number of bytes.
fn number(round: usize) -> [u8; 2] {
    const { assert!(STOPS < 100 && STOPS > files::CLIENTS) };
    [b'0' + (round / 10) as u8, b'0' + (round % 10) as u8]
}

fn verify(store: &Files<'_>, file: File, appends: usize) -> Outcome {
    let mut bytes = [0; FIRST.len() + 3 * STOPS + 1];
    let end = FIRST.len() + 3 * appends;
    ensure(
        store.read(file, 0, bytes.len()) == Ok(end),
        "the writer's file has the wrong size",
    )?;
    store.memory.copy_out(0, &mut bytes);
    ensure(
        bytes.starts_with(FIRST)
            && bytes[FIRST.len()..end]
                .as_chunks::<3>()
                .0
                .iter()
                .enumerate()
                .all(|(index, &[a, b, end])| [a, b] == number(index + 1) && end == b'\n'),
        "the writer's file has the wrong bytes",
    )
}

fn run(space: &Space) -> Outcome {
    let own = startup::budget();
    let bundle = Memory::from_raw(startup::require(BUNDLE));
    let copy = bundle.duplicate(rights::READ).unwrap();
    // SAFETY: init gives the main program the immutable bundle under this name.
    let programs = unsafe { kest::map::immutable(space, copy) }.unwrap();
    let jobs = Jobs {
        space,
        bundle,
        programs,
        disk: disk::start(),
        store: own.channel().unwrap(),
        events: own.channel().unwrap(),
    };
    let provider = jobs.start_store();
    let memory = own.memory(1).unwrap();
    let store = Files::new(jobs.store.client(0).unwrap(), space, &memory).unwrap();
    let directory = |name| {
        store
            .find(File::ROOT, name, Some(Kind::Directory))
            .unwrap()
            .0
    };
    put(&store, directory(b"reader"), DATA, NOTE);
    let writer = directory(b"writer");
    put(&store, writer, b"run", SCRIPT);
    let file = put(&store, writer, DATA, FIRST);
    let reader = own.create_with_share(1024, 128, 100).unwrap();
    let control = jobs.reader(&reader);
    let start = |file: File, restart: bool| {
        control
            .call([file.0, restart.into(), 0, 0])
            .map_err(|_| "the reader could not start")
    };
    let pause = || {
        let [reads, ..] = control.call([0; 4]).map_err(|_| "the reader stopped")?;
        ensure(reads > 0, "the reader made no progress")?;
        Ok(reads)
    };
    start(file, false)?;
    pause()?;
    let before = [charges(&own), charges(&reader), charges(&provider)];
    let mut reads = 0;
    for round in 1..=STOPS {
        store.sync().unwrap();
        start(file, false)?;
        jobs.stop_writer(round)?;
        reads += pause()?;
        verify(&store, file, round)?;
        ensure(charges(&own) == before[0], "the writer left charges behind")?;
        ensure(
            charges(&reader) == before[1],
            "the reader's charges changed",
        )?;
        // The store holds one handle to the revoked buffer until it
        // reuses the slot. The next writer must take its place.
        let [frames, objects, shares] = before[2];
        ensure(
            charges(&provider) == [frames, objects + 1, shares],
            "the store kept extra charges",
        )?;
    }
    // Each pause requires a final read. Those alone do not show that
    // the reader also made progress between calls.
    ensure(reads > STOPS as u64, "the reader only ran at the pauses")?;
    println!("{STOPS} writers stopped during an append, {reads} reads");

    // Only the last append was never synced. Look up both names again
    // because file numbers do not survive a restart.
    provider.destroy().unwrap();
    let replacement = jobs.start_store();
    store.attach(&memory).unwrap();
    let (writer, _) = store.find(File::ROOT, b"writer", None).unwrap();
    let (file, _) = store.find(writer, DATA, None).unwrap();
    verify(&store, file, STOPS - 1)?;
    start(file, true)?;
    pause()?;
    ensure(
        [charges(&own), charges(&reader), charges(&replacement)] == before,
        "charges changed after the restart",
    )
}
