//! Works with files while the storage below them is lost again and again. An
//! ordinary Linux program.
//!
//! Each round reads a file, replaces its contents, writes the number of the
//! new version to another file and syncs. When the storage is lost, the call
//! that was under way and the files that were open must say so. What is
//! there afterwards must be what was synced last.

use std::fmt::Debug;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::thread;
use std::time::Duration;

const CONTENTS: &str = "contents";
const NUMBER: &str = "number";
/// Enough for many requests to the disk.
const WORDS: usize = STEPS * 8 * 1024;
const STEPS: usize = 8;
/// `EIO`
const IO: i32 = 5;

/// Where a round is when the storage is lost.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Step {
    /// Everything has been synced.
    Read,
    /// There are changes that nobody has synced.
    Change,
    /// The changes may already be lasting.
    Sync,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Version {
    number: u32,
    words: usize,
}

struct Lost {
    step: Step,
    /// The call that was under way had moved some bytes before.
    part: bool,
}

fn main() -> io::Result<()> {
    let mut kept = Version {
        number: 0,
        words: WORDS,
    };
    fs::write(CONTENTS, contents(kept))?;
    fs::write(NUMBER, kept.number.to_le_bytes())?;
    File::open(NUMBER)?.sync_all()?;
    let mut number = 0;
    // A transfer has to stop part way. A sync has no parts.
    let losses = [
        (Step::Read, true),
        (Step::Change, true),
        (Step::Sync, false),
    ];
    for (wanted, part) in losses {
        loop {
            number += 1;
            // With little to write, most of the time goes to the sync.
            // Otherwise the length changes a lot, because losses that always
            // come after equally many requests would all hit one place.
            let words = match wanted {
                Step::Sync => 1 + number as usize % STEPS * 1024,
                _ => WORDS - number as usize % STEPS * WORDS / STEPS,
            };
            let next = Version { number, words };
            let Lost { step, part: some } = round(&mut kept, next, wanted)?;
            let found = find()?;
            assert!(
                found == kept || step == Step::Sync && found == next,
                "{step:?} of {next:?} left {found:?}, not {kept:?}"
            );
            kept = found;
            if (step, some) == (wanted, part) {
                break;
            }
        }
        println!("Lost the storage in the step {wanted:?}.");
    }
    println!("Everything that was synced is still there.");
    Ok(())
}

fn contents(version: Version) -> Vec<u8> {
    let words = 0..version.words as u64;
    words
        .flat_map(|word| (u64::from(version.number) << 32 | word).to_le_bytes())
        .collect()
}

/// Replace the version that is kept with the next, and repeat one step until
/// the storage is lost.
fn round(kept: &mut Version, next: Version, wanted: Step) -> io::Result<Lost> {
    let [file, other, number] = open_all()?;
    file.lock()?;
    let waiter = thread::spawn(move || other.lock());
    // It should wait by the time that the storage is lost.
    thread::sleep(Duration::from_millis(1));
    let loss = replace([&file, &number], kept, next, wanted);
    lost(&waiter.join().unwrap());
    // An open file stays lost, even though its name leads to one that works.
    lost(&file.read_at(&mut [0], 0));
    lost(&file.write_at(&[0], 0));
    lost(&file.metadata());
    lost(&file.sync_all());
    lost(&file.lock());
    // Whoever syncs hears about lost changes, unless someone has before.
    let again = File::open(CONTENTS)?;
    if loss.step == Step::Change {
        lost(&again.sync_all());
    }
    again.sync_all()?;
    Ok(loss)
}

/// Open the first file for two threads, and the other one. The storage may be
/// lost in between, and then those that were open before do not work.
fn open_all() -> io::Result<[File; 3]> {
    let open = |name| OpenOptions::new().read(true).write(true).open(name);
    loop {
        let files = [open(CONTENTS)?, open(CONTENTS)?, open(NUMBER)?];
        if files[0].metadata().is_ok() {
            return Ok(files);
        }
    }
}

fn replace([file, number]: [&File; 2], kept: &mut Version, next: Version, wanted: Step) -> Lost {
    let old = contents(*kept);
    // Not all of it, so that this has another length each time as well.
    let bytes = old.len().min(next.words * 8);
    loop {
        let mut found = vec![0; bytes];
        let result = file.read_at(&mut found, 0);
        let lost = cut_short(result, bytes, || file.read_at(&mut [0], 0));
        let done = lost.unwrap_or(bytes);
        assert!(found[..done] == old[..done], "{kept:?} has changed");
        if lost.is_some() {
            return Lost {
                step: Step::Read,
                part: done > 0,
            };
        }
        if wanted != Step::Read {
            break;
        }
    }
    let new = contents(next);
    let sized = file.set_len(new.len() as u64);
    let counted = sized.and_then(|()| number.write_at(&next.number.to_le_bytes(), 0));
    if counted.is_err() {
        lost(&counted);
        return Lost {
            step: Step::Change,
            part: false,
        };
    }
    loop {
        let result = file.write_at(&new, 0);
        if let Some(done) = cut_short(result, new.len(), || file.write_at(&[0], 0)) {
            return Lost {
                step: Step::Change,
                part: done > 0,
            };
        }
        if wanted == Step::Change {
            continue;
        }
        let synced = file.sync_all();
        if synced.is_err() {
            lost(&synced);
            return Lost {
                step: Step::Sync,
                part: false,
            };
        }
        *kept = next;
    }
}

/// How many bytes a transfer moved if the storage was lost meanwhile. One
/// that is too short does not say why, but the `next` does.
fn cut_short(
    result: io::Result<usize>,
    bytes: usize,
    next: impl Fn() -> io::Result<usize>,
) -> Option<usize> {
    let done = match result {
        Ok(done) if done == bytes => return None,
        Ok(done) => done,
        failed => {
            lost(&failed);
            0
        }
    };
    lost(&next());
    Some(done)
}

#[track_caller]
fn lost<T: Debug>(result: &io::Result<T>) {
    let code = result.as_ref().map_err(io::Error::raw_os_error);
    assert!(matches!(code, Err(Some(IO))), "{result:?} is no loss");
}

/// The version that is there now. Both files must come from the same sync.
fn find() -> io::Result<Version> {
    let found = fs::read(CONTENTS)?;
    let version = Version {
        number: u32::from_le_bytes(found[4..8].try_into().unwrap()),
        words: found.len() / 8,
    };
    assert!(found == contents(version), "a mixture of versions");
    let number = fs::read(NUMBER)?;
    assert_eq!(number, version.number.to_le_bytes(), "the files differ");
    Ok(version)
}
