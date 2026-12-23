//! Checks what Rust's standard library needs from Linux to work with files.
//!
//! It works in the current directory, which must be empty and writable. The
//! suite also runs it on the host, like `check-linux`.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::panic::catch_unwind;
use std::process::Command;
use std::time::Duration;

type Check = fn() -> io::Result<()>;

const CHECKS: &[(&str, Check)] = &[
    ("contents-come-back", contents_come_back),
    ("positions-move", positions_move),
    ("appending-goes-to-the-end", appending),
    ("files-shrink-and-grow", files_shrink_and_grow),
    ("a-new-file-replaces-an-old-one", replace),
    ("missing-files-are-reported", missing_files),
    ("a-directory-lists-its-files", listing),
    ("files-can-go-while-they-are-listed", shrinking_listing),
    ("a-refused-open-changes-nothing", too_many_open),
    ("a-reader-keeps-its-file", readers_keep_files),
    ("a-slash-does-not-name-a-file", slashes),
    ("nothing-leads-through-a-file", through_files),
    ("odd-ways-to-open", odd_opens),
    ("a-path-is-not-an-open-file", path_only),
    ("unknown-options-change-nothing", unknown_options),
    ("a-short-write-ends-there", short_writes),
    ("a-hole-in-memory-ends-a-transfer", holes),
    ("a-terminal-is-opened-for-a-purpose", terminal_access),
    ("a-descriptor-tells-about-its-file", facts_by_descriptor),
    ("a-mapped-file-keeps-its-contents", mapped),
    ("a-shared-mapping-follows-its-file", shared_mapping),
    ("a-mapping-can-replace-memory", replacing_mapping),
    ("a-mapping-grows-with-its-file", growing_mapping),
    ("a-lock-keeps-others-out", locks),
    ("waiting-for-a-lock-ends", waiting_for_locks),
    ("a-lock-stays-with-its-file", closed_while_waiting),
    ("descriptors-can-share-a-position", shared_position),
    ("programs-can-share-a-position", child_position),
    ("large-files-work", large_files),
    ("a-thread-can-write-while-another-reads", threads),
    ("directories-hold-files", directories),
    ("a-directory-moves-with-its-files", moving_directory),
    ("a-directory-is-not-a-file", kinds),
    ("a-program-is-in-a-directory", current_directory),
];

fn main() {
    if let Some(text) = std::env::args().nth(1) {
        match text.strip_prefix("read ") {
            Some(path) => print!("{}", fs::read_to_string(path).unwrap_or_default()),
            None => print!("{text}"),
        }
        return;
    }
    let mut failed = 0;
    for (name, check) in CHECKS {
        match catch_unwind(check) {
            Ok(Ok(())) => println!("check {name} ok"),
            Ok(Err(error)) => {
                println!("check {name} failed: {error}");
                failed += 1;
            }
            Err(_) => failed += 1,
        }
    }
    println!(
        "linux files: passed={} failed={failed}",
        CHECKS.len() - failed
    );
    std::process::exit(failed as i32);
}

fn contents_come_back() -> io::Result<()> {
    fs::write("first", "one\ntwo\n")?;
    assert_eq!(fs::read_to_string("first")?, "one\ntwo\n");
    let mut out = BufWriter::new(File::create("lines")?);
    for number in 0..3000 {
        writeln!(out, "line {number}")?;
    }
    out.into_inner()?.sync_all()?;
    let lines = BufReader::new(File::open("lines")?).lines();
    for (number, line) in lines.enumerate() {
        assert_eq!(line?, format!("line {number}"));
    }
    assert_eq!(fs::copy("first", "copy")?, 8);
    assert_eq!(fs::read("copy")?, b"one\ntwo\n");
    fs::remove_file("first")?;
    fs::remove_file("copy")?;
    fs::remove_file("lines")
}

fn positions_move() -> io::Result<()> {
    let mut options = OpenOptions::new();
    let mut file = options
        .read(true)
        .write(true)
        .create_new(true)
        .open("seek")?;
    file.write_all(b"0123456789")?;
    assert_eq!(file.stream_position()?, 10);
    assert_eq!(file.seek(SeekFrom::End(-4))?, 6);
    let mut part = [0; 3];
    file.read_exact(&mut part)?;
    assert_eq!(&part, b"678");
    assert_eq!(file.seek(SeekFrom::Current(-2))?, 7);
    file.write_all(b"X")?;
    let error = file.seek(SeekFrom::Current(-100)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    file.write_all_at(b"YZ", 1)?;
    file.read_exact_at(&mut part, 0)?;
    assert_eq!(&part, b"0YZ");
    assert_eq!(file.stream_position()?, 8, "it stays where it was");
    // Past the end there is nothing, and a gap reads as zero.
    file.seek(SeekFrom::Start(20))?;
    assert_eq!(file.read(&mut part)?, 0);
    file.write_all(b"!")?;
    drop(file);
    assert_eq!(fs::read("seek")?, b"0YZ3456X89\0\0\0\0\0\0\0\0\0\0!");
    fs::remove_file("seek")
}

fn appending() -> io::Result<()> {
    fs::write("log", "a")?;
    let mut first = OpenOptions::new().append(true).open("log")?;
    let mut second = OpenOptions::new().append(true).open("log")?;
    first.write_all(b"b")?;
    second.write_all(b"c")?;
    first.write_all(b"d")?;
    assert_eq!(first.stream_position()?, 4);
    assert_eq!(second.stream_position()?, 3);
    assert_eq!(second.write_at(b"e", 0)?, 1);
    assert_eq!(second.stream_position()?, 3);
    assert_eq!(first.write(b"")?, 0);
    assert_eq!(first.stream_position()?, 4);
    drop((first, second));
    assert_eq!(fs::read("log")?, b"abcde");
    let error = File::open("log")?.write(b"x").unwrap_err();
    assert_eq!(error.raw_os_error(), Some(9), "opened to read");
    fs::remove_file("log")
}

fn files_shrink_and_grow() -> io::Result<()> {
    let file = File::create("size")?;
    file.write_all_at(&[7; 5000], 0)?;
    file.set_len(4)?;
    file.set_len(6)?;
    assert_eq!(file.metadata()?.len(), 6);
    drop(file);
    assert_eq!(fs::read("size")?, [7, 7, 7, 7, 0, 0]);
    let facts = fs::metadata("size")?;
    assert!(facts.is_file() && !facts.is_dir());
    assert_eq!((facts.len(), facts.nlink()), (6, 1));
    assert!(!facts.permissions().readonly());
    File::create("size")?;
    assert_eq!(fs::metadata("size")?.len(), 0, "opened to start again");
    fs::remove_file("size")
}

fn replace() -> io::Result<()> {
    fs::write("settings", "old")?;
    let mut new = File::create("settings.new")?;
    new.write_all(b"new")?;
    new.sync_all()?;
    fs::rename("settings.new", "settings")?;
    // The open file keeps working under its new name.
    new.write_all(b"er")?;
    drop(new);
    assert_eq!(fs::read("settings")?, b"newer");
    assert!(!fs::exists("settings.new")?);
    fs::remove_file("settings")
}

fn missing_files() -> io::Result<()> {
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    assert_eq!(kind(File::open("none").map(drop)), ErrorKind::NotFound);
    assert_eq!(kind(File::open("none/x").map(drop)), ErrorKind::NotFound);
    assert_eq!(kind(File::open("").map(drop)), ErrorKind::NotFound);
    assert_eq!(kind(fs::remove_file("none")), ErrorKind::NotFound);
    assert_eq!(kind(fs::rename("none", "other")), ErrorKind::NotFound);
    let anyone = fs::Permissions::from_mode(0o777);
    assert_eq!(
        kind(fs::set_permissions("none", anyone)),
        ErrorKind::NotFound
    );
    assert!(!fs::exists("none")?);
    fs::write("taken", "")?;
    assert_eq!(
        kind(File::create_new("taken").map(drop)),
        ErrorKind::AlreadyExists
    );
    assert_eq!(kind(File::create(".").map(drop)), ErrorKind::IsADirectory);
    let long = "n".repeat(300);
    assert_eq!(
        kind(File::create(long).map(drop)),
        ErrorKind::InvalidFilename
    );
    fs::remove_file("taken")
}

fn listing() -> io::Result<()> {
    let names: BTreeSet<String> = (0..40).map(|n| format!("entry-{n}")).collect();
    for name in &names {
        fs::write(name, name)?;
    }
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(".")? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            let name = entry.file_name().into_string().unwrap();
            assert_eq!(entry.metadata()?.len(), name.len() as u64);
            assert!(found.insert(name), "listed twice");
        }
    }
    assert_eq!(found, names);
    for name in &names {
        fs::remove_file(name)?;
    }
    Ok(())
}

fn shrinking_listing() -> io::Result<()> {
    const COUNT: usize = 50;
    for number in 0..COUNT {
        fs::write(format!("going-{number}"), "")?;
    }
    let mut found = 0;
    for entry in fs::read_dir(".")? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            fs::remove_file(entry.file_name())?;
            found += 1;
        }
    }
    assert_eq!(found, COUNT);
    let mut left = fs::read_dir(".")?.filter_map(Result::ok);
    assert!(!left.any(|entry| entry.file_type().unwrap().is_file()));
    Ok(())
}

fn too_many_open() -> io::Result<()> {
    const FILES: i32 = 7;
    const TOO_MANY: Option<i32> = Some(24);
    let mut limits = [0_u64; 2];
    // SAFETY: Both point to two numbers. A system may refuse to lower the
    // limit, and then has one that is low enough.
    unsafe {
        getrlimit(FILES, &mut limits);
        limits[0] = limits[0].min(200);
        setrlimit(FILES, &limits);
    }
    fs::write("keep", "contents")?;
    let mut open = Vec::new();
    let error = loop {
        match File::open("keep") {
            Ok(file) => open.push(file),
            Err(error) => break error,
        }
    };
    assert_eq!(error.raw_os_error(), TOO_MANY);
    for name in ["keep", "new"] {
        let error = File::create(name).unwrap_err();
        assert_eq!(error.raw_os_error(), TOO_MANY);
    }
    drop(open);
    assert_eq!(fs::read("keep")?, b"contents");
    assert!(!fs::exists("new")?);
    fs::remove_file("keep")
}

/// Linux keeps a file for those who have it open. A system that cannot do
/// that must refuse to take it away.
fn readers_keep_files() -> io::Result<()> {
    fs::write("keep", "old")?;
    fs::write("new", "new")?;
    let mut reader = File::open("keep")?;
    let expected = match fs::rename("new", "keep") {
        Ok(()) => "new",
        Err(error) => {
            assert_eq!(error.kind(), ErrorKind::ResourceBusy);
            fs::remove_file("new")?;
            "old"
        }
    };
    assert_eq!(fs::read_to_string("keep")?, expected);
    let mut found = String::new();
    reader.read_to_string(&mut found)?;
    assert_eq!(found, "old");
    assert_eq!(reader.metadata()?.len(), 3);
    drop(reader);
    fs::remove_file("keep")
}

fn slashes() -> io::Result<()> {
    fs::write("keep", "old")?;
    fs::write("new", "new")?;
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    assert_eq!(
        kind(fs::metadata("keep/").map(drop)),
        ErrorKind::NotADirectory
    );
    assert_eq!(kind(fs::rename("new", "keep/")), ErrorKind::NotADirectory);
    assert_eq!(kind(fs::rename("new/", "keep")), ErrorKind::NotADirectory);
    assert_eq!(kind(fs::remove_file("keep/")), ErrorKind::NotADirectory);
    assert!(File::create("keep/").is_err());
    assert!(File::create("none/").is_err());
    assert_eq!(fs::read("keep")?, b"old");
    assert_eq!(fs::read("new")?, b"new");
    assert!(!fs::exists("none")?);
    fs::remove_file("new")?;
    fs::remove_file("keep")
}

fn through_files() -> io::Result<()> {
    fs::write("notes", "")?;
    fs::write("other", "kept")?;
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    for (path, expected) in [
        ("notes/../other", ErrorKind::NotADirectory),
        ("notes/./../other", ErrorKind::NotADirectory),
        ("none/../other", ErrorKind::NotFound),
        ("/dev/null/../null", ErrorKind::NotADirectory),
        ("/dev/none/../null", ErrorKind::NotFound),
    ] {
        assert_eq!(kind(fs::remove_file(path)), expected, "{path}");
        assert_eq!(kind(fs::metadata(path).map(drop)), expected, "{path}");
    }
    assert!(fs::exists("/dev/../dev/null")?);
    assert_eq!(fs::read("./other")?, b"kept");
    fs::remove_file("notes")?;
    fs::remove_file("other")
}

/// Opening only the path ignores every request to change the file. A system
/// may refuse to do it.
fn path_only() -> io::Result<()> {
    const OPEN: i64 = 2;
    // The standard library drops the first of these flags.
    const FLAGS: i64 = 0x20_0000 | 0x200 | 2;
    fs::write("path", "kept")?;
    // SAFETY: The name ends with a zero, and nobody else has the descriptor.
    let file = unsafe { syscall(OPEN, c"path".as_ptr(), FLAGS, 0) };
    if file != -1 {
        // SAFETY: As above.
        let mut file = unsafe { File::from_raw_fd(file as i32) };
        assert!(file.write_all(b"lost").is_err());
    }
    assert_eq!(fs::read("path")?, b"kept");
    fs::remove_file("path")
}

fn unknown_options() -> io::Result<()> {
    const HERE: i64 = -100;
    const UNKNOWN: i64 = 0x4000_0000;
    const READ: i64 = 1;
    const PRIVATE: i64 = 2;
    const NEW_USERS: i64 = 0x1000_0000;
    const THREAD: i64 = 0x1_0f00;
    fs::write("options", "kept")?;
    let file = File::open("options")?;
    let writer = OpenOptions::new().append(true).open("options")?;
    let (reads, writes) = (i64::from(file.as_raw_fd()), i64::from(writer.as_raw_fd()));
    let name = c"options".as_ptr().expose_provenance() as i64;
    let mut facts = [0_u64; 32];
    let facts = facts.as_mut_ptr().expose_provenance() as i64;
    for (what, number, arguments, error) in [
        ("dup3", 292, [reads, 50, UNKNOWN, 0, 0, 0], 22),
        ("unlinkat", 263, [HERE, name, UNKNOWN, 0, 0, 0], 22),
        ("fstatat", 262, [HERE, name, facts, UNKNOWN, 0, 0], 22),
        ("statx", 332, [HERE, name, UNKNOWN, 0xfff, facts, 0], 22),
        ("faccessat2", 439, [HERE, name, 0, UNKNOWN, 0, 0], 22),
        ("access", 21, [name, 8, 0, 0, 0, 0], 22),
        ("mmap, no kind", 9, [0, 4096, READ, 0, reads, 0], 22),
        ("mmap, offset", 9, [0, 4096, READ, PRIVATE, reads, 1], 22),
        ("mmap, writer", 9, [0, 4096, READ, PRIVATE, writes, 0], 13),
        ("clone", 56, [THREAD | NEW_USERS, 0, 0, 0, 0, 0], 22),
    ] {
        let [a, b, c, d, e, f] = arguments;
        // SAFETY: Every call has to fail. The memory is there in any case.
        let result = unsafe { syscall(number, a, b, c, d, e, f) };
        let found = io::Error::last_os_error().raw_os_error();
        assert_eq!((result, found), (-1, Some(error)), "{what}");
    }
    drop((file, writer));
    assert_eq!(fs::read("options")?, b"kept");
    fs::remove_file("options")
}

/// Memory stays as it is if it cannot be replaced. A system that copies the
/// file has too little memory for all of the times.
fn replacing_mapping() -> io::Result<()> {
    const PAGE: usize = 4096;
    const SIZE: usize = 4 << 20;
    const TIMES: usize = 128;
    fs::write("mapped", vec![107; SIZE])?;
    let file = File::open("mapped")?;
    // SAFETY: Nobody else uses the memory.
    unsafe {
        let start = mmap(0, TIMES * SIZE, 3, 0x22, -1, 0);
        assert!(start as isize > 0);
        let first = |part| std::ptr::with_exposed_provenance_mut::<u8>(start + part * SIZE);
        let last = |part| first(part).add(SIZE - PAGE);
        for part in 0..TIMES {
            let there = first(part).addr();
            first(part).write_volatile(1);
            last(part).write_volatile(2);
            let result = mmap(there, SIZE, 1, 0x12, file.as_raw_fd(), 0);
            let found = [first(part).read_volatile(), last(part).read_volatile()];
            if result != there {
                assert_eq!(found, [1, 2], "refused, but gone");
                break;
            }
            assert_eq!(found, [107; 2]);
            if part > 0 {
                assert_eq!(last(part - 1).read_volatile(), 107);
            }
        }
        assert_eq!(munmap(start, TIMES * SIZE), 0);
    }
    drop(file);
    fs::remove_file("mapped")
}

/// A system that cannot do this must refuse.
fn growing_mapping() -> io::Result<()> {
    const PAGE: usize = 4096;
    const MREMAP: i64 = 25;
    const MAY_MOVE: i64 = 1;
    const ADVICE: i32 = 1234;
    fs::write("growing", [107; 2 * PAGE])?;
    let file = File::open("growing")?;
    // SAFETY: Nobody else uses the memory.
    unsafe {
        let start = mmap(0, PAGE, 1, 2, file.as_raw_fd(), 0);
        assert!(start as isize > 0);
        assert_eq!(madvise(start, PAGE, ADVICE), -1, "nobody knows this advice");
        let (page, start) = (PAGE as i64, start as i64);
        let grown = syscall(MREMAP, start, page, 2 * page, MAY_MOVE, 0, 0);
        if grown == -1 {
            assert_eq!(munmap(start as usize, PAGE), 0);
        } else {
            let last = grown as usize + 2 * PAGE - 1;
            let last = std::ptr::with_exposed_provenance::<u8>(last);
            assert_eq!(last.read_volatile(), 107);
            assert_eq!(munmap(grown as usize, 2 * PAGE), 0);
        }
    }
    drop(file);
    fs::remove_file("growing")
}

fn odd_opens() -> io::Result<()> {
    const DIRECTORY: i32 = 0x1_0000;
    const SYNC: i32 = 0x10_1000;
    const GET_STATUS: i32 = 3;
    let mut options = OpenOptions::new();
    options.write(true).create(true);
    let refused = options.clone().custom_flags(DIRECTORY).open("odd");
    assert_eq!(refused.unwrap_err().kind(), ErrorKind::InvalidInput);
    assert!(!fs::exists("odd")?);
    let mut file = options.custom_flags(SYNC).open("odd")?;
    // SAFETY: It only asks for flags.
    let flags = unsafe { fcntl(file.as_raw_fd(), GET_STATUS) };
    assert_eq!(flags & SYNC, SYNC, "writes last at once");
    file.write_all(b"text")?;
    drop(file);
    assert_eq!(fs::read("odd")?, b"text");
    fs::remove_file("odd")
}

unsafe extern "C" {
    fn fcntl(file: i32, command: i32, ...) -> i32;
    fn flock(file: i32, request: i32) -> i32;
    fn syscall(number: i64, ...) -> i64;
    fn getrlimit(kind: i32, limits: *mut [u64; 2]) -> i32;
    fn setrlimit(kind: i32, limits: *const [u64; 2]) -> i32;
    fn writev(file: i32, vectors: *const [usize; 2], count: i32) -> isize;
    fn mmap(at: usize, bytes: usize, access: i32, flags: i32, file: i32, offset: i64) -> usize;
    fn mprotect(at: usize, bytes: usize, access: i32) -> i32;
    fn munmap(at: usize, bytes: usize) -> i32;
    fn madvise(at: usize, bytes: usize, advice: i32) -> i32;
}

fn short_writes() -> io::Result<()> {
    const HALF: usize = 1 << 16;
    let file = File::create("vectors")?;
    let tail = *b"tail";
    // SAFETY: Nobody else uses the memory. Its second half is gone when
    // `writev` looks, which Linux reports instead of faulting.
    let written = unsafe {
        let start = mmap(0, 2 * HALF, 3, 0x22, -1, 0);
        assert_eq!(munmap(start + HALF, HALF), 0);
        let vectors = [[start, 2 * HALF], [tail.as_ptr().addr(), tail.len()]];
        let written = writev(file.as_raw_fd(), vectors.as_ptr(), 2);
        assert_eq!(munmap(start, HALF), 0);
        written
    };
    drop(file);
    assert_eq!(written, HALF as isize, "only what comes before the hole");
    assert!(fs::read("vectors")? == [0; HALF]);
    fs::remove_file("vectors")
}

fn holes() -> io::Result<()> {
    const PAGE: usize = 4096;
    const READ: i64 = 0;
    const WRITE: i64 = 1;
    const NO_ACCESS: Option<i32> = Some(14);
    fs::write("holes", [107; 2 * PAGE])?;
    let mut source = File::open("holes")?;
    let mut target = File::create("filled")?;
    // SAFETY: Nobody else uses the memory, whose second page is gone.
    let (read, written, refused, error) = unsafe {
        let start = mmap(0, 2 * PAGE, 3, 0x22, -1, 0);
        assert_eq!(munmap(start + PAGE, PAGE), 0);
        let read = syscall(READ, source.as_raw_fd(), start, 2 * PAGE);
        let written = syscall(WRITE, target.as_raw_fd(), start, 2 * PAGE);
        assert_eq!(munmap(start, PAGE), 0);
        let fixed = mmap(0, PAGE, 1, 0x22, -1, 0);
        let refused = syscall(READ, source.as_raw_fd(), fixed, PAGE);
        let error = io::Error::last_os_error().raw_os_error();
        assert_eq!(munmap(fixed, PAGE), 0);
        (read, written, refused, error)
    };
    let page = PAGE as i64;
    assert_eq!((read, written), (page, page), "what comes before the hole");
    assert_eq!(source.stream_position()?, PAGE as u64);
    assert_eq!(target.stream_position()?, PAGE as u64);
    assert_eq!((refused, error), (-1, NO_ACCESS), "memory to read only");
    drop((source, target));
    assert!(fs::read("filled")? == [107; PAGE]);
    fs::remove_file("filled")?;
    fs::remove_file("holes")
}

fn terminal_access() -> io::Result<()> {
    const DO_NOT_WAIT: i32 = 0x800;
    const NOT_OPEN_FOR_THAT: Option<i32> = Some(9);
    let mut options = OpenOptions::new();
    options.custom_flags(DO_NOT_WAIT);
    // Linux may run this without a terminal.
    if let Ok(mut terminal) = options.clone().write(true).open("/dev/tty") {
        let error = terminal.read(&mut [0; 8]).unwrap_err();
        assert_eq!(error.raw_os_error(), NOT_OPEN_FOR_THAT);
    }
    if let Ok(mut terminal) = options.read(true).open("/dev/tty") {
        let error = terminal.write(b"no").unwrap_err();
        assert_eq!(error.raw_os_error(), NOT_OPEN_FOR_THAT);
    }
    Ok(())
}

fn facts_by_descriptor() -> io::Result<()> {
    const NEWFSTATAT: i64 = 262;
    const EMPTY_PATH: i32 = 0x1000;
    fs::write("sized", "12345")?;
    let file = File::open("sized")?;
    let mut facts = [0_u64; 18];
    // SAFETY: The path is empty, and there is room for the facts.
    let result = unsafe {
        syscall(
            NEWFSTATAT,
            file.as_raw_fd(),
            c"".as_ptr(),
            facts.as_mut_ptr(),
            EMPTY_PATH,
        )
    };
    assert_eq!(result, 0, "{}", io::Error::last_os_error());
    assert_eq!(facts[6], 5, "its size");
    drop(file);
    fs::remove_file("sized")
}

#[repr(align(4096))]
struct Page([u8; 4096]);
static OWN: Page = Page([107; 4096]);

fn mapped() -> io::Result<()> {
    const PAGE: usize = 4096;
    const NOT_NEEDED: i32 = 4;
    fs::write("mapped", [107; 2 * PAGE])?;
    let file = File::open("mapped")?;
    // SAFETY: The file does not change, and nobody else uses the memory.
    unsafe {
        let start = mmap(0, 2 * PAGE, 1, 2, file.as_raw_fd(), 0);
        assert!(start as isize > 0);
        let last = std::ptr::with_exposed_provenance::<u8>(start + 2 * PAGE - 1);
        assert_eq!(last.read_volatile(), 107);
        madvise(start, 2 * PAGE, NOT_NEEDED);
        assert_eq!(last.read_volatile(), 107);
        assert_eq!(munmap(start, 2 * PAGE), 0);

        // Pages are mapped as a whole.
        let start = mmap(0, 1, 1, 2, file.as_raw_fd(), 0);
        let last = std::ptr::with_exposed_provenance::<u8>(start + PAGE - 1);
        assert_eq!(last.read_volatile(), 107);
        assert_eq!(munmap(start, 1), 0);

        // Nothing is there after the page with the end of the file.
        let sink = File::create("sink")?;
        for (offset, there) in [(PAGE, 1), (2 * PAGE, 0)] {
            let start = mmap(0, 3 * PAGE, 1, 2, file.as_raw_fd(), offset as i64);
            assert!(start as isize > 0);
            // Asking for access does not change that.
            assert_eq!(mprotect(start, 3 * PAGE, 3), 0);
            for page in 0..3 {
                let one = [[start + page * PAGE, 1]];
                let written = writev(sink.as_raw_fd(), one.as_ptr(), 1);
                assert_eq!(written, if page < there { 1 } else { -1 });
            }
            assert_eq!(munmap(start, 3 * PAGE), 0);
        }
        drop(sink);
        fs::remove_file("sink")?;

        // Forgetting a change brings the file back, or is refused.
        let start = mmap(0, 2 * PAGE, 3, 2, file.as_raw_fd(), 0);
        assert!(start as isize > 0);
        let first = std::ptr::with_exposed_provenance_mut::<u8>(start);
        first.write_volatile(1);
        let forgotten = madvise(start, 2 * PAGE, NOT_NEEDED) == 0;
        assert_eq!(first.read_volatile(), if forgotten { 107 } else { 1 });
        assert_eq!(munmap(start, 2 * PAGE), 0);

        // The program is a file as well.
        let own = &raw const OWN.0;
        madvise(own.expose_provenance(), PAGE, NOT_NEEDED);
        assert_eq!(own.cast::<u8>().read_volatile(), 107);
    }
    drop(file);
    fs::remove_file("mapped")
}

/// A system that cannot do this must refuse.
fn shared_mapping() -> io::Result<()> {
    fs::write("shared", "old")?;
    let file = File::open("shared")?;
    // SAFETY: Nobody else uses the memory.
    unsafe {
        let start = mmap(0, 4096, 1, 1, file.as_raw_fd(), 0);
        if start as isize != -1 {
            fs::write("shared", "new")?;
            let at = std::ptr::with_exposed_provenance::<[u8; 3]>(start);
            assert_eq!(&at.read_volatile(), b"new");
            assert_eq!(munmap(start, 4096), 0);
        }
    }
    drop(file);
    fs::remove_file("shared")
}

fn locks() -> io::Result<()> {
    let refused = |result| matches!(result, Err(TryLockError::WouldBlock));
    fs::write("locked", "")?;
    fs::write("free", "")?;
    let (first, second) = (File::open("locked")?, File::open("locked")?);
    first.lock()?;
    assert!(refused(second.try_lock()));
    assert!(refused(second.try_lock_shared()));
    let free = File::open("free")?;
    free.try_lock().expect("another file");
    // A copy of the descriptor has the same lock.
    let copy = first.try_clone()?;
    copy.try_lock().expect("the same lock");
    drop(first);
    assert!(refused(second.try_lock()), "the copy still has it");
    copy.try_lock_shared().expect("a weaker lock");
    second.try_lock_shared().expect("both only share it");
    assert!(refused(copy.try_lock()));
    drop(copy);
    second.try_lock().expect("nobody else is left");
    second.unlock()?;
    File::open("locked")?.try_lock().expect("it was given back");
    drop((second, free));
    fs::remove_file("free")?;
    fs::remove_file("locked")
}

/// Another file may get the descriptor's number while a thread waits.
fn closed_while_waiting() -> io::Result<()> {
    const EXCLUSIVE: i32 = 2;
    fs::write("locked", "")?;
    fs::write("free", "")?;
    let holder = File::open("locked")?;
    holder.lock()?;
    let waiting = File::open("locked")?.into_raw_fd();
    let (sender, receiver) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        sender.send(()).unwrap();
        // SAFETY: It changes no memory.
        unsafe { flock(waiting, EXCLUSIVE) }
    });
    receiver.recv().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    // SAFETY: Only the thread above still uses the number.
    drop(unsafe { File::from_raw_fd(waiting) });
    let other = File::open("free")?;
    assert_eq!(other.as_raw_fd(), waiting);
    holder.unlock()?;
    // A system may let the thread have the lock for a moment, or fail.
    thread.join().unwrap();
    File::open("free")?.try_lock().expect("nobody asked for it");
    holder.try_lock().expect("nobody has it any more");
    drop((holder, other));
    fs::remove_file("free")?;
    fs::remove_file("locked")
}

fn waiting_for_locks() -> io::Result<()> {
    const THREADS: usize = 4;
    const ROUNDS: usize = 25;
    fs::write("count", "0")?;
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            scope.spawn(move || {
                for _ in 0..ROUNDS {
                    let mut file = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open("count")
                        .unwrap();
                    file.lock().unwrap();
                    let mut text = String::new();
                    file.read_to_string(&mut text).unwrap();
                    std::thread::yield_now();
                    let next = text.parse::<usize>().unwrap() + 1;
                    file.write_all_at(next.to_string().as_bytes(), 0).unwrap();
                    if thread % 2 == 0 {
                        // Otherwise closing the file gives it back.
                        file.unlock().unwrap();
                    }
                }
            });
        }
    });
    let expected = (THREADS * ROUNDS).to_string();
    assert_eq!(fs::read_to_string("count")?, expected);
    fs::remove_file("count")
}

fn shared_position() -> io::Result<()> {
    fs::write("shared", "abcdef")?;
    let mut first = File::open("shared")?;
    let mut second = first.try_clone()?;
    let mut alone = File::open("shared")?;
    let mut part = [0; 2];
    for (file, expected) in [
        (&mut first, b"ab"),
        (&mut second, b"cd"),
        (&mut alone, b"ab"),
    ] {
        file.read_exact(&mut part)?;
        assert_eq!(&part, expected);
    }
    drop(first);
    second.read_exact(&mut part)?;
    assert_eq!(&part, b"ef");
    drop((second, alone));
    fs::remove_file("shared")
}

fn child_position() -> io::Result<()> {
    let mut file = File::create("shared-by-programs")?;
    file.write_all(b"one, ")?;
    let child = Command::new(std::env::args().next().unwrap())
        .arg("two, ")
        .stdout(file.try_clone()?)
        .status()?;
    assert!(child.success());
    file.write_all(b"three")?;
    drop(file);
    assert_eq!(fs::read("shared-by-programs")?, b"one, two, three");
    fs::remove_file("shared-by-programs")
}

fn large_files() -> io::Result<()> {
    let content: Vec<u8> = (0..1_500_000_u32).map(|n| (n % 251) as u8).collect();
    fs::write("large", &content)?;
    assert!(fs::read("large")? == content);
    let file = File::open("large")?;
    let mut part = [0; 1000];
    file.read_exact_at(&mut part, 1_234_567)?;
    assert_eq!(part[..], content[1_234_567..][..1000]);
    drop(file);
    fs::remove_file("large")
}

fn threads() -> io::Result<()> {
    let file = File::create("ring")?;
    std::thread::scope(|scope| {
        for index in 0..4_u64 {
            let file = &file;
            scope.spawn(move || {
                for round in 0..50 {
                    let block = [index as u8 + 1; 512];
                    file.write_all_at(&block, (round * 4 + index) * 512)
                        .unwrap();
                }
            });
        }
    });
    drop(file);
    let content = fs::read("ring")?;
    assert_eq!(content.len(), 200 * 512);
    for (number, block) in content.chunks(512).enumerate() {
        assert!(block.iter().all(|&byte| byte as usize == number % 4 + 1));
    }
    fs::remove_file("ring")
}

/// The names in a directory, in order.
fn names(path: &str) -> io::Result<Vec<String>> {
    let entries = fs::read_dir(path)?;
    let names = entries.map(|entry| Ok(entry?.file_name().into_string().unwrap()));
    let mut names: Vec<_> = names.collect::<io::Result<_>>()?;
    names.sort();
    Ok(names)
}

fn directories() -> io::Result<()> {
    fs::create_dir("up")?;
    fs::create_dir_all("up/a/b/c")?;
    for (path, text) in [("up/note", "1"), ("up/a/note", "2"), ("up/a/b/note", "3")] {
        fs::write(path, text)?;
    }
    assert_eq!(fs::read("up/a/note")?, b"2", "names are apart");
    assert_eq!(fs::read("up/a/b/../../note")?, b"1");
    assert_eq!(fs::read("up//a/./b/note")?, b"3");
    assert_eq!(names("up")?, ["a", "note"]);
    assert_eq!(names("up/a/")?, ["b", "note"]);
    assert_eq!(names("up/a/b/c")?, [""; 0]);
    assert!(fs::metadata("up/a")?.is_dir());
    assert!(fs::metadata("up/a/")?.is_dir());
    // A listing agrees with what is found by name.
    for entry in fs::read_dir("up")? {
        let entry = entry?;
        assert_eq!(entry.metadata()?.ino(), fs::metadata(entry.path())?.ino());
        let is_directory = entry.file_name() == "a";
        assert_eq!(entry.file_type()?.is_dir(), is_directory);
    }
    assert_eq!(fs::metadata("up/a/..")?.ino(), fs::metadata("up")?.ino());

    let error = fs::remove_dir("up/a/b").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DirectoryNotEmpty);
    fs::remove_file("up/a/b/note")?;
    fs::remove_dir("up/a/b/c")?;
    fs::remove_dir("up/a/b/")?;
    assert_eq!(names("up/a")?, ["note"]);
    assert_eq!(
        fs::File::open("up")?.sync_all().err().map(|e| e.kind()),
        None
    );
    fs::remove_dir_all("up")?;
    assert!(!fs::exists("up")?);
    Ok(())
}

fn moving_directory() -> io::Result<()> {
    fs::create_dir_all("one/inner")?;
    fs::create_dir("two")?;
    fs::write("one/inner/note", "kept")?;
    let mut open = File::open("one/inner/note")?;
    fs::rename("one/inner", "two/moved")?;
    assert_eq!(names("one")?, [""; 0]);
    assert_eq!(fs::read("two/moved/note")?, b"kept");
    let mut text = String::new();
    open.read_to_string(&mut text)?;
    assert_eq!(text, "kept");
    drop(open);

    // Into itself, over a full one and over an empty one.
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    assert_eq!(
        kind(fs::rename("two", "two/moved/two")),
        ErrorKind::InvalidInput
    );
    assert_eq!(kind(fs::rename("one", "two")), ErrorKind::DirectoryNotEmpty);
    fs::rename("two/", "one/")?;
    assert!(!fs::exists("two")?);
    fs::rename("one", "one")?;
    // A file can leave and replace another one.
    fs::write("note", "old")?;
    fs::rename("one/moved/note", "note")?;
    assert_eq!(fs::read("note")?, b"kept");
    assert_eq!(names("one/moved")?, [""; 0]);
    fs::remove_file("note")?;
    fs::remove_dir_all("one")
}

fn kinds() -> io::Result<()> {
    fs::create_dir("place")?;
    fs::write("note", "kept")?;
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    for path in ["place", "place/", "note", "."] {
        assert_eq!(
            kind(fs::create_dir(path)),
            ErrorKind::AlreadyExists,
            "{path}"
        );
    }
    assert_eq!(kind(fs::create_dir("none/new")), ErrorKind::NotFound);
    assert_eq!(kind(fs::create_dir("note/new")), ErrorKind::NotADirectory);
    assert_eq!(kind(fs::remove_dir("none")), ErrorKind::NotFound);
    assert_eq!(kind(fs::remove_dir("note")), ErrorKind::NotADirectory);
    assert_eq!(kind(fs::remove_dir("place/.")), ErrorKind::InvalidInput);
    assert_eq!(kind(fs::remove_file("place")), ErrorKind::IsADirectory);
    assert_eq!(kind(fs::rename("note", "place")), ErrorKind::IsADirectory);
    assert_eq!(kind(fs::rename("place", "note")), ErrorKind::NotADirectory);
    assert_eq!(kind(fs::rename("note", "new/")), ErrorKind::NotADirectory);
    assert_eq!(
        kind(File::create("place").map(drop)),
        ErrorKind::IsADirectory
    );
    assert_eq!(
        kind(File::create("new/").map(drop)),
        ErrorKind::IsADirectory
    );
    assert_eq!(
        kind(File::create("none/new").map(drop)),
        ErrorKind::NotFound
    );
    let mut bytes = [0; 4];
    let read = File::open("place")?.read(&mut bytes).map(drop);
    assert_eq!(kind(read), ErrorKind::IsADirectory);
    assert_eq!(
        kind(fs::read_dir("note").map(drop)),
        ErrorKind::NotADirectory
    );
    assert_eq!(fs::read("note")?, b"kept");
    fs::remove_file("note")?;
    fs::remove_dir("place")
}

fn current_directory() -> io::Result<()> {
    unsafe extern "C" {
        fn fchdir(directory: i32) -> i32;
        fn getcwd(buffer: *mut u8, size: usize) -> *mut u8;
    }
    let start = std::env::current_dir()?;
    let before = File::open(".")?;
    fs::create_dir_all("work/deep")?;
    std::env::set_current_dir("work/deep")?;
    assert_eq!(std::env::current_dir()?, start.join("work/deep"));
    fs::write("note", "here")?;
    fs::write("../note", "above")?;
    let program = "/bin/check-linux-files";
    if fs::exists(program)? {
        // Another program starts where this one is.
        let output = Command::new(program).arg("read note").output()?;
        assert_eq!(output.stdout, b"here");
    }
    // Whoever moves the directory takes along those who are in it.
    fs::rename("../../work", start.join("moved"))?;
    assert_eq!(std::env::current_dir()?, start.join("moved/deep"));
    assert_eq!(fs::read("../note")?, b"above");
    let mut small = [0; 2];
    // SAFETY: The buffer has the length that is given.
    let path = unsafe { getcwd(small.as_mut_ptr(), small.len()) };
    assert!(path.is_null());
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(34));

    fs::remove_file("note")?;
    fs::remove_dir(start.join("moved/deep"))?;
    let kind = |result: io::Result<()>| result.unwrap_err().kind();
    assert_eq!(kind(fs::write("new", "")), ErrorKind::NotFound);
    assert_eq!(kind(std::env::current_dir().map(drop)), ErrorKind::NotFound);
    // SAFETY: The descriptor is open.
    assert_eq!(unsafe { fchdir(before.as_raw_fd()) }, 0);
    assert_eq!(std::env::current_dir()?, start);
    let error = std::env::set_current_dir("moved/note").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotADirectory);
    fs::remove_dir_all("moved")
}
