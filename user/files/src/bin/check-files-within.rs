//! Tests that a program can be limited to one directory of the file store.
//!
//! This program has two ways to the same files: `store` reaches all of them,
//! and `files` is `within`, which should only reach what is in `a/b`.
#![no_std]
#![no_main]

use kest::files::{
    self, APPEND, ATTACH, CLOSE, CREATE_NEW, DESCRIBE, FIND, Facts, Failure, File, Files, Kind,
    LIST, LOCK, Lock, OPEN, OPEN_NEW, OPEN_OR_CREATE, Opening, READ, READ_OPEN, REMOVE, RENAME,
    RESIZE, Result, WRITE,
};
use kest::object::{Channel, Memory, Space};
use kest::testing::{Broken, Outcome, Report, ensure};
use kest::{rights, startup, system};

kest::main!(main);

const STORE: &str = "store";
const TEXT: &[u8] = b"text";
/// One more than the highest number of a request.
const LAST_REQUEST: u64 = CLOSE + 1;
/// How far from each known number to guess others.
const GUESSES: u64 = 2048;

const READY: &str = "this program can use both";
const EARLY: &str = "nothing can be reached before memory is attached";
const ROOT: &str = "the directory looks like a root";
const OUTSIDE: &str = "nothing outside of the directory can be reached";
const MOVED: &str = "a file can be reached while it is in the directory";
const REPLACED: &str = "the directory is found again after the store was replaced";
const REMOVED: &str = "a directory that was removed is empty when it comes back";

struct Both<'a> {
    whole: Files<'a>,
    view: Files<'a>,
    whole_memory: Memory,
    view_memory: Memory,
}

fn main() -> u64 {
    let space = startup::space();
    let mut report = Report::new("files within", 0);
    match run(&space, &mut report) {
        Ok(()) => {
            report.finish();
            0
        }
        Err(Broken) => 1,
    }
}

fn run(space: &Space, report: &mut Report) -> core::result::Result<(), Broken> {
    report.still(EARLY, early())?;
    let both = Both::new(space).map_err(|_| "attaching failed");
    let both = report.still(READY, both)?;
    report.holds(EARLY, early_stranger())?;
    report.holds(ROOT, both.looks_like_a_root())?;
    report.holds(OUTSIDE, both.nothing_outside())?;
    report.holds(MOVED, both.moved())?;
    report.holds(REPLACED, both.replaced())?;
    report.holds(REMOVED, both.removed())
}

/// Send every request without memory, and again after an attempt to attach
/// something that is no memory.
fn early() -> Outcome {
    let failed = |_| "a call failed";
    let view = startup::channel(files::NAME);
    for attempt in 0..2 {
        for request in 0..LAST_REQUEST {
            for file in 0..GUESSES {
                let [status, ..] = view.call([request, file, 0, 0]).map_err(failed)?;
                let refused =
                    [Failure::NotAttached, Failure::Invalid].map(|failure| failure as u64);
                ensure(refused.contains(&status), "a request was carried out")?;
            }
        }
        if attempt == 0 {
            let other = startup::budget().channel().map_err(failed)?;
            let answer = view.call_with(other.into_raw(), [ATTACH, 0, 0, 0]);
            let ([status, ..], _) = answer.map_err(failed)?;
            ensure(status == Failure::Invalid as u64, "a channel was attached")?;
        }
    }
    Ok(())
}

/// Someone else has attached memory, but this client has not.
fn early_stranger() -> Outcome {
    let failed = |_| "a call failed";
    let view = startup::channel(files::NAME);
    let stranger = view.badged(rights::CALL, 1).map_err(failed)?;
    let [status, ..] = stranger.call([DESCRIBE, 0, 0, 0]).map_err(failed)?;
    let refused = status == Failure::NotAttached as u64;
    ensure(refused, "a request used the memory of another client")
}

impl<'a> Both<'a> {
    fn new(space: &'a Space) -> Result<Self> {
        let connect = |name| -> Result<_> {
            let memory = startup::budget().memory(1)?;
            let service = Channel::from_raw(startup::require(name));
            Ok((Files::new(service, space, &memory)?, memory))
        };
        let (whole, whole_memory) = connect(STORE)?;
        let (view, view_memory) = connect(files::NAME)?;
        Ok(Self {
            whole,
            view,
            whole_memory,
            view_memory,
        })
    }

    /// The directory `a/b` and the one that it is in.
    fn directory(&self) -> Result<(File, File)> {
        let (above, _) = self.whole.find(File::ROOT, b"a", None)?;
        let (directory, _) = self.whole.find(above, b"b", None)?;
        Ok((above, directory))
    }

    fn looks_like_a_root(&self) -> Outcome {
        let failed = |_| "a request failed";
        let Self { whole, view, .. } = self;
        let (_, directory) = self.directory().map_err(failed)?;
        let nothing = view.list(File::ROOT, None).is_err();
        ensure(nothing, "it is not empty at first")?;

        // What one side creates, the other finds.
        let (one, _) = create(whole, directory, b"one", Kind::File).map_err(failed)?;
        let (two, _) = create(view, File::ROOT, b"two", Kind::Directory).map_err(failed)?;
        let (three, _) = create(view, two, b"three", Kind::File).map_err(failed)?;
        let taken = view.create_new(File::ROOT, b"one");
        ensure(
            taken == Err(Failure::Exists),
            "an existing name was accepted",
        )?;
        let four = view.create_new(two, b"four").map_err(failed)?;
        let found = whole.find(two, b"four", None).map_err(failed)?;
        ensure(found.0 == four, "the new file is in the wrong directory")?;
        view.remove(four).map_err(failed)?;
        let found = view.find(File::ROOT, b"one", None).map_err(failed)?;
        ensure(found.0 == one, "a file has two numbers")?;
        let found = whole.find(directory, b"two", None).map_err(failed)?;
        ensure(found.0 == two, "a directory was created elsewhere")?;

        // The way up ends at the directory.
        let up = |file| view.describe(file).map(|facts| facts.directory);
        ensure(up(three) == Ok(two), "the way up is wrong")?;
        ensure(up(two) == Ok(File::ROOT), "the way up leads past the root")?;
        let root = view.describe(File::ROOT);
        ensure(root == Ok(Facts::ROOT), "the root is not one")?;
        let refused = [
            view.remove(File::ROOT),
            view.resize(File::ROOT, 0),
            view.rename(File::ROOT, two, b"root"),
        ];
        let refused = refused == [Err(Failure::Invalid); 3];
        ensure(refused, "the root can be changed")?;

        // A list names both entries and nothing else.
        let (first, ..) = view.list(File::ROOT, None).map_err(failed)?;
        let (second, ..) = view.list(File::ROOT, Some(first)).map_err(failed)?;
        let end = view.list(File::ROOT, Some(second)).err();
        ensure(end == Some(Failure::NotFound), "it lists too much")?;
        let both = [first, second];
        ensure(
            both.contains(&one) && both.contains(&two),
            "it lists others",
        )
    }

    fn nothing_outside(&self) -> Outcome {
        let failed = |_| "a request failed";
        let Self { whole, view, .. } = self;
        let (above, directory) = self.directory().map_err(failed)?;
        let (secret, _) = create(whole, File::ROOT, b"secret", Kind::File).map_err(failed)?;
        let (beside, _) = create(whole, above, b"beside", Kind::File).map_err(failed)?;
        let (inside, _) = view.find(File::ROOT, b"one", None).map_err(failed)?;
        for file in [secret, beside, above, directory] {
            for request in [DESCRIBE, READ, WRITE, APPEND, RESIZE, REMOVE, LIST, LOCK] {
                let answer = view.ask([request, file.0, 0, 1]);
                ensure(answer == Err(Failure::NotFound), "it was reached")?;
            }
            let found = view.find(file, b"beside", None);
            ensure(found.is_err(), "a name was found in it")?;
            view.memory.copy_in(0, b"new");
            for words in [
                [FIND, file.0, 3, Kind::File as u64],
                [CREATE_NEW, file.0, 3, 0],
                [OPEN, file.0, 3, 0],
                [OPEN_NEW, file.0, 3, 0],
                [OPEN_OR_CREATE, file.0, 3, 0],
                [READ_OPEN, file.0, 0, 1],
                [RENAME, file.0, 0, 3],
                [RENAME, inside.0, file.0, 3],
            ] {
                let refused = view.ask(words) == Err(Failure::NotFound);
                ensure(refused, "something was moved or created")?;
            }
        }
        // Every number that works must be that of something inside.
        let mut found = 0;
        for known in [secret, beside, above, directory, inside] {
            let first = known.0.saturating_sub(GUESSES).max(1);
            for guess in first..first + 2 * GUESSES {
                if view.describe(File(guess)).is_ok() {
                    let inside = inside_of(whole, File(guess), directory);
                    ensure(inside == Ok(true), "a guess found something")?;
                    found += 1;
                }
            }
        }
        ensure(found > 0, "no guess found anything, even inside")?;
        for file in [secret, beside] {
            let same = holds_text(whole, file);
            ensure(same == Ok(true), "a file outside was changed")?;
        }
        Ok(())
    }

    fn moved(&self) -> Outcome {
        let failed = |_| "a request failed";
        let Self { whole, view, .. } = self;
        let (_, directory) = self.directory().map_err(failed)?;
        let (file, _) = view.find(File::ROOT, b"one", None).map_err(failed)?;
        let same = holds_text(view, file);
        ensure(same == Ok(true), "it cannot be read inside")?;
        let (held, _) = view
            .open(File::ROOT, b"held", Opening::New)
            .map_err(failed)?;
        whole.rename(held, File::ROOT, b"held").map_err(failed)?;
        whole.memory.copy_in(0, TEXT);
        whole.write(held, 0, TEXT.len()).map_err(failed)?;
        ensure(
            view.read_open(held, 0, 1) == Err(Failure::NotFound),
            "a reader followed a file outside",
        )?;
        whole.remove(held).map_err(failed)?;
        ensure(
            view.read_open(held, 0, 1) == Err(Failure::NotFound),
            "removal exposed an outside write",
        )?;
        view.close(held).map_err(failed)?;
        let exclusive = Some(Lock::Exclusive);
        ensure(
            view.try_lock(file, 1, exclusive) == Ok(true),
            "no lock inside",
        )?;
        whole.rename(file, File::ROOT, b"one").map_err(failed)?;
        ensure(
            whole.try_lock(file, 1, exclusive) == Ok(false),
            "moving lost a lock",
        )?;
        ensure(
            view.try_lock(file, 1, None) == Ok(true),
            "the owner could not release its lock",
        )?;
        ensure(
            whole.try_lock(file, 1, exclusive) == Ok(true),
            "the file stayed locked",
        )?;
        whole.try_lock(file, 1, None).map_err(failed)?;
        let gone = view.read(file, 0, 1) == Err(Failure::NotFound);
        ensure(gone, "it can be read outside")?;
        whole.rename(file, directory, b"one").map_err(failed)?;
        let same = holds_text(view, file);
        ensure(same == Ok(true), "it cannot be read once it is back")
    }

    fn replaced(&self) -> Outcome {
        let failed = |_| "a request failed";
        let Self { whole, view, .. } = self;
        // Another directory takes the place of the one that the client uses.
        let (above, directory) = self.directory().map_err(failed)?;
        whole.rename(directory, above, b"old").map_err(failed)?;
        let (next, _) = create(whole, above, b"b", Kind::Directory).map_err(failed)?;
        create(whole, next, b"next", Kind::File).map_err(failed)?;
        let still = view.find(File::ROOT, b"one", None);
        ensure(still.is_ok(), "the client lost its directory")?;
        whole.sync().map_err(failed)?;

        let system = startup::channel(system::NAME);
        system::restart(&system, STORE).map_err(|_| "the store cannot be replaced")?;
        let told = view.find(File::ROOT, b"one", None).err();
        let told = matches!(told, Some(Failure::Lost | Failure::NotAttached));
        ensure(told, "the client was not told")?;
        whole.attach(&self.whole_memory).map_err(failed)?;
        view.attach(&self.view_memory).map_err(failed)?;
        let (file, _) = view.find(File::ROOT, b"next", None).map_err(failed)?;
        let same = holds_text(view, file);
        ensure(same == Ok(true), "a file has changed")?;
        let old = view.find(File::ROOT, b"one", None).err();
        ensure(old == Some(Failure::NotFound), "it shows another directory")
    }

    fn removed(&self) -> Outcome {
        let failed = |_| "a request failed";
        let Self { whole, view, .. } = self;
        let (_, directory) = self.directory().map_err(failed)?;
        let (file, _) = view.find(File::ROOT, b"next", None).map_err(failed)?;
        view.remove(file).map_err(failed)?;
        whole.remove(directory).map_err(failed)?;
        let gone = create(view, File::ROOT, b"next", Kind::File).err();
        ensure(
            gone == Some(Failure::NotFound),
            "the directory is still used",
        )?;
        view.attach(&self.view_memory).map_err(failed)?;
        let nothing = view.list(File::ROOT, None).err();
        ensure(nothing == Some(Failure::NotFound), "it is not empty")
    }
}

/// Create something, and write to it if it is a file.
fn create(files: &Files<'_>, directory: File, name: &[u8], kind: Kind) -> Result<(File, Facts)> {
    let created = files.find(directory, name, Some(kind))?;
    if kind == Kind::File {
        files.memory.copy_in(0, TEXT);
        files.write(created.0, 0, TEXT.len())?;
    }
    Ok(created)
}

fn holds_text(files: &Files<'_>, file: File) -> Result<bool> {
    let mut text = [0; TEXT.len()];
    files.memory.copy_in(0, &text);
    let length = files.read(file, 0, text.len())?;
    files.memory.copy_out(0, &mut text);
    Ok(length == text.len() && text == *TEXT)
}

/// Whether a file or directory is below another.
fn inside_of(files: &Files<'_>, mut file: File, directory: File) -> Result<bool> {
    while file != File::ROOT {
        file = files.describe(file)?.directory;
        if file == directory {
            return Ok(true);
        }
    }
    Ok(false)
}
