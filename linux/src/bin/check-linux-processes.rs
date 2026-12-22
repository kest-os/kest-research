//! Checks that a Linux program can start others. Runs on Linux and on Kest.
//!
//! Every child is this program again, with a role as its first argument.
#![expect(
    clippy::zombie_processes,
    reason = "some children are waited for by number, and some by nobody"
)]

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::panic::catch_unwind;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const CHECKS: &[(&str, fn())] = &[
    ("exit codes arrive", exit_codes),
    (
        "arguments and environment arrive",
        arguments_and_environment,
    ),
    ("a program without a path is searched for", search),
    ("what cannot start is reported", refused_programs),
    ("too many arguments are refused", too_many_arguments),
    ("output is read until its end", much_output),
    ("input is written until its end", much_input),
    ("one program feeds another", pipeline),
    ("a wait names one child or any", waits),
    ("a wait can only look", looks),
    ("nobody waits for a child twice", ended_once),
    ("signals end a child", killed),
    ("a crash ends only the child", crashes),
    ("a signal reaches another program", signals_between),
    ("a handler learns who sent the signal", sender),
    ("the end of a child is a signal", child_signal),
    ("ignored children leave nothing", ignored_children),
    ("a program replaces itself", replaced),
    ("a failed replacement changes nothing", not_replaced),
    ("signals are reset for a new program", reset_signals),
    (
        "descriptors are closed for a new program",
        closed_descriptors,
    ),
    ("orphans go on", orphans),
    ("a pipe has two ends", pipe_ends),
    ("a pipe can be impatient", impatient_pipe),
    ("small writes stay whole", whole_writes),
    ("a poll watches pipes", polled_pipes),
    ("a signal does not cut a pipe short", interrupted_pipe),
    ("a pipe stays open while it is used", closed_while_used),
    ("a signal does not end a wait", interrupted_wait),
    ("a signal stays with its program", held_signal),
    ("a program waits for a signal", awaited_signals),
    ("programs do not wake each other", separate_sleepers),
    ("many children come and go", many_children),
    ("careless parents leave nothing", careless_parents),
    ("a program replaces itself many times", many_replacements),
    ("threads start children at once", children_of_threads),
];

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    if let Some(role) = arguments.get(1) {
        play(role, &arguments[2..]);
    }
    std::panic::set_hook(Box::new(|_| {}));
    let mut failed = 0;
    for (name, check) in CHECKS {
        match catch_unwind(check) {
            Ok(()) => println!("check {name} ok"),
            Err(reason) => {
                let text = reason.downcast_ref::<String>().cloned();
                let text = text.or_else(|| reason.downcast_ref::<&str>().map(|s| s.to_string()));
                println!("check {name} failed: {}", text.unwrap_or_default());
                failed += 1;
            }
        }
    }
    let passed = CHECKS.len() - failed;
    println!("linux processes: passed={passed} failed={failed}");
    std::process::exit(failed as i32);
}

const PIPE_BYTES: usize = 1 << 16;
/// What `poll` says of a pipe that nobody reads.
const BROKEN: i16 = 8;
/// Small enough that writes are never mixed with others. It does not divide
/// the size of a pipe.
const RECORD: usize = 3000;
const DEFAULT: usize = 0;
const IGNORE: usize = 1;
/// An option of `waitpid`.
const ONLY_LOOK: i32 = 1;
const KILL: i32 = 9;
/// The code of a program that a thread of the one before has ended.
const OUTLIVED: i32 = 77;
const USER: i32 = 10;
const PIPE: i32 = 13;
const TERMINATE: i32 = 15;
const CHILD: i32 = 17;
const NO_PROCESS: i32 = 3;
const TOO_BIG: i32 = 7;
const NO_CHILD: i32 = 10;

unsafe extern "C" {
    fn signal(number: i32, handler: usize) -> usize;
    fn sigaction(number: i32, new: *const Action, old: *mut Action) -> i32;
    fn kill(process: i32, number: i32) -> i32;
    fn waitpid(process: i32, status: *mut i32, options: i32) -> i32;
    fn getppid() -> i32;
    fn sigsuspend(set: *const [u64; 16]) -> i32;
    fn fcntl(file: i32, command: i32, ...) -> i32;
    fn pthread_self() -> usize;
    fn pthread_kill(thread: usize, number: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const [u64; 16], old: *mut [u64; 16]) -> i32;
    fn syscall(number: i64, ...) -> i64;
    fn close(file: i32) -> i32;
    fn _exit(code: i32) -> !;
    fn poll(list: *mut Watch, count: u64, time: i32) -> i32;
}

/// `struct sigaction` of the C library.
#[repr(C)]
struct Action {
    handler: usize,
    mask: [u64; 16],
    flags: i32,
    back: usize,
}

/// `struct pollfd`.
#[repr(C)]
struct Watch {
    file: i32,
    wanted: i16,
    found: i16,
}

/// The parts of `siginfo_t` that tell where a signal came from.
#[repr(C)]
struct Origin {
    number: i32,
    error: i32,
    code: i32,
    padding: i32,
    process: i32,
    user: u32,
    status: i32,
}

static HANDLED: AtomicU64 = AtomicU64::new(0);
static SENDER: AtomicU64 = AtomicU64::new(0);
static CODE: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU64 = AtomicU64::new(0);

extern "C" fn count(_: i32) {
    HANDLED.fetch_add(1, Ordering::SeqCst);
}

extern "C" fn note_origin(_: i32, origin: *const Origin, _: usize) {
    // SAFETY: The system passes a valid pointer for as long as this runs.
    let origin = unsafe { &*origin };
    SENDER.store(origin.process as u64, Ordering::SeqCst);
    CODE.store(origin.code as u64, Ordering::SeqCst);
    STATUS.store(origin.status as u64, Ordering::SeqCst);
    HANDLED.fetch_add(1, Ordering::SeqCst);
}

/// Choose what happens when a signal arrives. Calls go on after a handler.
fn on_signal(number: i32, handler: usize) -> usize {
    // SAFETY: Both handlers only store numbers, which one may always do.
    unsafe { signal(number, handler) }
}

fn on_signal_with_origin(number: i32) {
    const WITH_ORIGIN: i32 = 4;
    const RESTART: i32 = 0x1000_0000;
    let action = Action {
        handler: note_origin as extern "C" fn(i32, *const Origin, usize) as usize,
        mask: [0; 16],
        flags: WITH_ORIGIN | RESTART,
        back: 0,
    };
    // SAFETY: The structure is the library's, and the handler only stores.
    let result = unsafe { sigaction(number, &action, std::ptr::null_mut()) };
    assert_eq!(result, 0);
}

fn counting() -> usize {
    count as extern "C" fn(i32) as usize
}

fn send(process: u32, number: i32) -> io::Result<()> {
    // SAFETY: It does not touch memory.
    match unsafe { kill(process as i32, number) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Returns the child and its status.
fn wait_for(process: i32, options: i32) -> io::Result<(i32, i32)> {
    let mut status = -1;
    // SAFETY: It points to a number.
    match unsafe { waitpid(process, &mut status, options) } {
        -1 => Err(io::Error::last_os_error()),
        found => Ok((found, status)),
    }
}

fn parent() -> u32 {
    // SAFETY: It cannot fail.
    unsafe { getppid() as u32 }
}

/// Where this program is. It may have been started by its name alone.
fn own_path() -> String {
    let name = std::env::args().next().unwrap();
    if name.contains('/') {
        return name;
    }
    let path = std::env::var("PATH").unwrap();
    let mut places = path.split(':').map(|place| format!("{place}/{name}"));
    places.find(|path| Path::new(path).exists()).unwrap()
}

fn child(role: &str) -> Command {
    let mut command = Command::new(own_path());
    command.arg(role);
    command
}

fn start(role: &str) -> Child {
    let mut command = child(role);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.spawn().unwrap()
}

fn first_line(child: &mut Child) -> String {
    let mut line = Vec::new();
    let output = child.stdout.as_mut().unwrap();
    let mut byte = [0];
    while output.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    String::from_utf8(line).unwrap()
}

/// A child may still run a moment after the condition was caused.
fn eventually(condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(20), "took too long");
        thread::sleep(Duration::from_millis(1));
    }
}

fn pattern(bytes: usize) -> Vec<u8> {
    (0..bytes).map(|at| (at * 7 + at / 251) as u8).collect()
}

/// What a child does.
fn play(role: &str, arguments: &[String]) -> ! {
    let number = |index: usize| arguments[index].parse::<i32>().unwrap();
    let say = |text: String| {
        let mut output = io::stdout();
        output.write_all(text.as_bytes()).unwrap();
        output.flush().unwrap();
    };
    let forever = || -> ! {
        loop {
            thread::sleep(Duration::from_secs(100));
        }
    };
    let mut code = 0;
    match role {
        "exit" => code = number(0),
        "show" => {
            for argument in arguments {
                say(format!("[{argument}]"));
            }
            let mut names: Vec<_> = std::env::vars().collect();
            names.sort();
            say(format!("{names:?}"));
        }
        "write" => {
            let text = pattern(number(0) as usize);
            io::stdout().write_all(&text).unwrap();
            io::stderr().write_all(&text[..text.len() / 2]).unwrap();
        }
        "copy" => {
            io::copy(&mut io::stdin(), &mut io::stdout()).unwrap();
        }
        "add" => {
            let mut text = Vec::new();
            io::stdin().read_to_end(&mut text).unwrap();
            let sum: u64 = text.iter().map(|&byte| u64::from(byte)).sum();
            say(format!("{} {sum}", text.len()));
        }
        "close-pipes" => {
            let reading = begin(|| read_borrowed(0));
            say("ready\n".into());
            for file in [0, 1] {
                // SAFETY: The program does not use them again.
                assert_eq!(unsafe { close(file) }, 0);
            }
            reading.join().unwrap().unwrap();
        }
        "parent" => say(format!("{}", parent())),
        "wait" => {
            say("ready\n".into());
            forever();
        }
        "spin" => {
            say("ready\n".into());
            loop {
                std::hint::spin_loop();
            }
        }
        "abort" => std::process::abort(),
        "crash" => {
            // SAFETY: None. The program is meant to end here.
            unsafe { std::ptr::without_provenance_mut::<u8>(8).write_volatile(1) };
        }
        "origin" => {
            on_signal_with_origin(USER);
            say("ready\n".into());
            eventually(|| HANDLED.load(Ordering::SeqCst) == 1);
            assert_eq!(CODE.load(Ordering::SeqCst), 0);
            say(format!("{}", SENDER.load(Ordering::SeqCst)));
        }
        "replace" => {
            on_signal(USER, IGNORE);
            on_signal(TERMINATE, counting());
            // The others must not go on in the new program.
            for _ in 0..3 {
                thread::spawn(|| {
                    loop {
                        std::hint::spin_loop();
                    }
                });
            }
            // Input comes only once the new program runs. If this thread is
            // still there, it takes some and ends that program, which needs
            // none of the memory that is gone.
            begin(|| {
                if !matches!(borrowed(0).read(&mut [0]), Ok(0)) {
                    // SAFETY: It ends the program at once.
                    unsafe { _exit(OUTLIVED) };
                }
            });
            say(format!("{}\n", std::process::id()));
            let error = match arguments {
                [] => child("replaced").exec(),
                _ => {
                    let thread = thread::spawn(|| child("replaced").exec());
                    thread.join().unwrap()
                }
            };
            panic!("{error}");
        }
        "replaced" => {
            assert_eq!(std::process::id(), first_number());
            say(format!("{}\n", std::process::id()));
            while borrowed(0).read(&mut [0]).unwrap() == 1 {
                say("replaced\n".into());
            }
            say(format!("{}\n", on_signal(USER, DEFAULT)));
            say(format!("{}\n", on_signal(TERMINATE, DEFAULT)));
        }
        "again" if number(0) > 0 => {
            let left = (number(0) - 1).to_string();
            panic!("{}", child("again").arg(left).exec());
        }
        "again" => code = 3,
        "careless" => {
            let mut child = start("exit-quietly");
            let mut nothing = String::new();
            let output = child.stdout.as_mut().unwrap();
            output.read_to_string(&mut nothing).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        "exit-quietly" => {}
        "hold" => {
            on_signal(USER, counting());
            block(USER, true);
            send(std::process::id(), USER).unwrap();
            say("ready\n".into());
            // Be the one that is served as often as possible.
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(100) {
                thread::yield_now();
            }
            assert_eq!(HANDLED.load(Ordering::SeqCst), 0);
            block(USER, false);
            assert_eq!(HANDLED.load(Ordering::SeqCst), 1);
        }
        "doze" => {
            say("ready\n".into());
            doze(Duration::from_secs(20));
        }
        "flags" => {
            const GET: i32 = 1;
            // SAFETY: It does not touch memory.
            let flags = arguments.iter().map(|file| unsafe {
                let file = file.parse::<i32>().unwrap();
                fcntl(file, GET)
            });
            say(format!("{:?}", flags.collect::<Vec<_>>()));
        }
        "orphan" => {
            // Leave a child behind that holds the output.
            let own = std::process::id();
            child("late").arg(own.to_string()).spawn().unwrap();
        }
        "late" => {
            eventually(|| parent() != number(0) as u32);
            say("late".into());
        }
        "broken" => {
            on_signal(PIPE, number(0) as usize);
            let mut byte = [0];
            io::stdin().read_exact(&mut byte).unwrap();
            let error = io::stdout().write_all(b"x").and(io::stdout().flush());
            assert_eq!(error.unwrap_err().kind(), ErrorKind::BrokenPipe);
            code = 5;
        }
        "records" => {
            let letter = arguments[0].as_bytes()[0];
            // Without the library's buffer.
            let mut output = file_of(&io::stdout());
            for _ in 0..100 {
                assert_eq!(output.write(&[letter; RECORD]).unwrap(), RECORD);
            }
        }
        _ => panic!("no role {role}"),
    }
    std::process::exit(code);
}

/// Of the only thread, which has the number of the program.
fn first_number() -> u32 {
    const THREAD_NUMBER: i64 = 186;
    // SAFETY: It does not touch memory.
    unsafe { syscall(THREAD_NUMBER) as u32 }
}

fn block(number: i32, on: bool) {
    let mut set = [0; 16];
    set[0] = 1 << (number - 1);
    // SAFETY: The set is as large as the library expects.
    let result = unsafe { pthread_sigmask((!on).into(), &set, std::ptr::null_mut()) };
    assert_eq!(result, 0);
}

/// Every copy of this program has it at the same place if addresses are not
/// random.
static BED: AtomicU64 = AtomicU64::new(0);
const FUTEX: i64 = 202;

fn doze(limit: Duration) {
    const WAIT: i32 = 128;
    let time = [limit.as_secs(), 0];
    // SAFETY: Both live until the call ends.
    unsafe { syscall(FUTEX, BED.as_ptr(), WAIT, 0, time.as_ptr()) };
}

/// Send a signal to a thread that waits in `work`. `after` runs once it was
/// handled, and has to end the wait.
fn interrupted<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    after: impl FnOnce(),
) -> T {
    on_signal(USER, counting());
    let before = HANDLED.load(Ordering::SeqCst);
    let (tell, told) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        // SAFETY: It only reads the thread's own pointer.
        tell.send(unsafe { pthread_self() }).unwrap();
        work()
    });
    let thread = told.recv().unwrap();
    // It waits by now, or gets the signal a little early.
    thread::sleep(Duration::from_millis(50));
    // SAFETY: The thread runs until `after` ends its wait.
    assert_eq!(unsafe { pthread_kill(thread, USER) }, 0);
    eventually(|| HANDLED.load(Ordering::SeqCst) == before + 1);
    after();
    let result = worker.join().unwrap();
    on_signal(USER, DEFAULT);
    result
}

fn file_of(other: &impl AsFd) -> File {
    other.as_fd().try_clone_to_owned().unwrap().into()
}

fn exit_codes() {
    for code in [0, 1, 7, 255] {
        let status = child("exit").arg(code.to_string()).status().unwrap();
        assert_eq!((status.code(), status.signal()), (Some(code), None));
    }
}

fn arguments_and_environment() {
    let mut command = child("show");
    command.args(["", "two words", "Grüße", "a=b"]);
    command.env_clear().env("SECOND", "").env("FIRST", "x y");
    let output = command.output().unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "[][two words][Grüße][a=b][(\"FIRST\", \"x y\"), (\"SECOND\", \"\")]"
    );
    let output = child("show").env("ADDED", "1").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"HOME\"") && text.contains("(\"ADDED\", \"1\")"));
}

/// A name without a slash is looked up in the directories of `PATH`.
fn search() {
    let path = own_path();
    let (place, name) = path.rsplit_once('/').unwrap();
    let before = std::env::var("PATH").unwrap();
    // SAFETY: No other thread runs, so none looks at the environment.
    unsafe { std::env::set_var("PATH", format!("/nowhere:{place}")) };
    let status = Command::new(name).args(["exit", "3"]).status();
    // SAFETY: As above.
    unsafe { std::env::set_var("PATH", before) };
    assert_eq!(status.unwrap().code(), Some(3));
}

fn refused_programs() {
    for (path, kind) in [
        ("/nowhere", ErrorKind::NotFound),
        ("nowhere-at-all", ErrorKind::NotFound),
        ("/dev/null", ErrorKind::PermissionDenied),
        ("/dev", ErrorKind::PermissionDenied),
        ("/dev/null/x", ErrorKind::NotADirectory),
    ] {
        let error = Command::new(path).spawn().unwrap_err();
        assert_eq!(error.kind(), kind, "{path}");
    }
    let error = wait_for(-1, 0).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(NO_CHILD), "left something");
}

fn too_many_arguments() {
    let long = "x".repeat(100_000);
    let output = child("show").arg(&long).output().unwrap();
    assert!(output.stdout.len() > long.len());
    let error = child("show").arg(long.repeat(3)).spawn().unwrap_err();
    assert_eq!(error.raw_os_error(), Some(TOO_BIG));
}

fn much_output() {
    const BYTES: usize = 5 * PIPE_BYTES + 123;
    let output = child("write").arg(BYTES.to_string()).output().unwrap();
    assert!(output.status.success());
    let expected = pattern(BYTES);
    assert!(output.stdout == expected, "{}", output.stdout.len());
    assert!(output.stderr == expected[..BYTES / 2]);
}

fn much_input() {
    let text = pattern(3 * PIPE_BYTES + 77);
    let mut child = start("copy");
    let mut input = child.stdin.take().unwrap();
    let expected = text.clone();
    let writer = thread::spawn(move || input.write_all(&text).unwrap());
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(output.stdout == expected, "{}", output.stdout.len());
}

fn pipeline() {
    const BYTES: usize = 4 * PIPE_BYTES;
    let mut first = child("write");
    first.arg(BYTES.to_string());
    let mut first = first
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut second = child("copy");
    second.stdin(first.stdout.take().unwrap());
    let mut second = second.stdout(Stdio::piped()).spawn().unwrap();
    let mut third = child("add");
    third.stdin(second.stdout.take().unwrap());
    let output = third.output().unwrap();
    assert!(first.wait().unwrap().success() && second.wait().unwrap().success());
    let sum: u64 = pattern(BYTES).iter().map(|&byte| u64::from(byte)).sum();
    assert_eq!(output.stdout, format!("{BYTES} {sum}").as_bytes());
}

fn waits() {
    let output = child("parent").output().unwrap();
    assert_eq!(output.stdout, std::process::id().to_string().as_bytes());

    let mut slow = start("copy");
    let ended = child("exit").arg("4").spawn().unwrap();
    assert_ne!(slow.id(), ended.id());
    assert_eq!(wait_for(-1, 0).unwrap(), (ended.id() as i32, 4 << 8));
    let quick = child("exit").arg("5").spawn().unwrap();
    // The other one may have ended, but nobody asks for it here.
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(2));
        assert_eq!(wait_for(slow.id() as i32, ONLY_LOOK).unwrap().0, 0);
    }
    drop(slow.stdin.take());
    assert_eq!(slow.wait().unwrap().code(), Some(0));
    assert_eq!(
        wait_for(quick.id() as i32, 0).unwrap(),
        (quick.id() as i32, 5 << 8)
    );
}

fn looks() {
    let mut child = start("copy");
    assert!(child.try_wait().unwrap().is_none());
    assert_eq!(wait_for(-1, ONLY_LOOK).unwrap().0, 0);
    drop(child.stdin.take());
    let mut status = None;
    while status.is_none() {
        status = child.try_wait().unwrap();
    }
    assert_eq!(status.unwrap().code(), Some(0));
}

fn ended_once() {
    let mut child = start("copy");
    drop(child.stdin.take());
    let process = child.id();
    assert_eq!(wait_for(process as i32, 0).unwrap().0, process as i32);
    for wanted in [process as i32, -1, 1] {
        let error = wait_for(wanted, 0).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(NO_CHILD));
    }
    let error = send(process, 0).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(NO_PROCESS));
}

fn killed() {
    for (role, number) in [("wait", KILL), ("spin", KILL), ("wait", TERMINATE)] {
        let mut child = start(role);
        assert_eq!(first_line(&mut child), "ready");
        send(child.id(), 0).unwrap();
        send(child.id(), number).unwrap();
        let status = child.wait().unwrap();
        assert_eq!((status.code(), status.signal()), (None, Some(number)));
    }
    // It has ended, but nobody has waited for it.
    let mut child = child("exit").arg("6").spawn().unwrap();
    thread::sleep(Duration::from_millis(50));
    send(child.id(), KILL).unwrap();
    assert!(matches!(child.wait().unwrap().into_raw(), 0x600 | KILL));
}

fn crashes() {
    for (role, number) in [("abort", 6), ("crash", 11)] {
        let status = child(role).stderr(Stdio::null()).status().unwrap();
        assert_eq!(status.signal(), Some(number), "{role}");
    }
}

fn signals_between() {
    let mut child = start("origin");
    assert_eq!(first_line(&mut child), "ready");
    send(child.id(), USER).unwrap();
    assert_eq!(first_line(&mut child), std::process::id().to_string());
    assert!(child.wait().unwrap().success());
}

fn sender() {
    on_signal_with_origin(USER);
    let before = HANDLED.load(Ordering::SeqCst);
    send(std::process::id(), USER).unwrap();
    eventually(|| HANDLED.load(Ordering::SeqCst) == before + 1);
    assert_eq!(SENDER.load(Ordering::SeqCst), std::process::id().into());
    on_signal(USER, DEFAULT);
}

fn child_signal() {
    const EXITED: u64 = 1;
    const ENDED: u64 = 2;
    on_signal_with_origin(CHILD);
    for (role, code, status) in [("exit", EXITED, 8), ("wait", ENDED, KILL)] {
        let before = HANDLED.load(Ordering::SeqCst);
        let mut command = child(role);
        command.arg("8").stdout(Stdio::null());
        let mut child = command.spawn().unwrap();
        if code == ENDED {
            child.kill().unwrap();
        }
        child.wait().unwrap();
        eventually(|| HANDLED.load(Ordering::SeqCst) == before + 1);
        assert_eq!(SENDER.load(Ordering::SeqCst), child.id().into());
        assert_eq!(CODE.load(Ordering::SeqCst), code);
        assert_eq!(STATUS.load(Ordering::SeqCst), status as u64);
    }
    on_signal(CHILD, DEFAULT);
}

fn ignored_children() {
    on_signal(CHILD, IGNORE);
    let child = child("exit").arg("0").spawn().unwrap();
    // The wait lasts until the child has ended, and then finds none.
    let error = wait_for(child.id() as i32, 0).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(NO_CHILD));
    // Linux ends the wait shortly before it gives up the number.
    eventually(|| send(child.id(), 0).is_err());
    on_signal(CHILD, DEFAULT);
}

fn replaced() {
    for by_thread in [false, true] {
        let mut command = child("replace");
        if by_thread {
            command.arg("thread");
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let old = first_line(&mut child);
        // From here on the new program runs, however long that took.
        assert_eq!(first_line(&mut child), old, "the number stays");
        // An old thread already waits, so it would soon be the one that reads.
        for _ in 0..20 {
            child.stdin.as_mut().unwrap().write_all(b"x").unwrap();
            assert_eq!(first_line(&mut child), "replaced");
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.split(|&byte| byte == b'\n').count(), 3);
    }
}

fn reset_signals() {
    let output = child("replace").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    // Ignoring lasts, but there is no handler in the new program.
    assert!(
        text.ends_with(&format!("\n{IGNORE}\n{DEFAULT}\n")),
        "{text}"
    );
}

fn not_replaced() {
    let kept = thread::spawn(|| thread::sleep(Duration::from_millis(50)));
    for path in ["/nowhere", "/dev/null"] {
        assert!(matches!(
            Command::new(path).exec().kind(),
            ErrorKind::NotFound | ErrorKind::PermissionDenied
        ));
    }
    let error = child("show").arg("x".repeat(300_000)).exec();
    assert_eq!(error.raw_os_error(), Some(TOO_BIG));
    kept.join().unwrap();
    exit_codes();
}

fn closed_descriptors() {
    const SET: i32 = 2;
    const DUPLICATE: i32 = 0;
    const DUPLICATE_CLOSED: i32 = 1030;
    const GET: i32 = 1;
    let file = File::open("/dev/null").unwrap();
    let closed = file.as_raw_fd();
    // SAFETY: These calls do not touch memory, and nobody else uses the new
    // descriptors.
    let (open, again, set) = unsafe {
        let open = fcntl(closed, DUPLICATE, 0);
        let again = fcntl(closed, DUPLICATE_CLOSED, 0);
        let set = fcntl(closed, DUPLICATE, 0);
        assert_eq!(fcntl(set, SET, 1), 0);
        assert_eq!(fcntl(again, SET, 0), 0);
        assert_eq!(
            [closed, open, again, set].map(|file| fcntl(file, GET)),
            [1, 0, 0, 1]
        );
        assert_eq!(fcntl(again, SET, 1), 0);
        (open, again, set)
    };
    let mut command = child("flags");
    command.args([closed, open, again, set].map(|file| file.to_string()));
    let output = command.output().unwrap();
    assert_eq!(output.stdout, b"[-1, 0, -1, -1]");
    drop(file);
    for file in [open, again, set] {
        // SAFETY: Nobody else closes them.
        drop(unsafe { OwnedFd::from_raw_fd(file) });
    }
}

fn orphans() {
    let output = child("orphan").output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"late", "the output ends with its last user");
}

fn pipe_ends() {
    // The library stops ignoring it when it tries to replace the program.
    on_signal(PIPE, IGNORE);
    let (mut reader, mut writer) = io::pipe().unwrap();
    writer.write_all(b"text").unwrap();
    let mut second = writer.try_clone().unwrap();
    drop(writer);
    second.write_all(b" and more").unwrap();
    drop(second);
    let mut text = String::new();
    reader.read_to_string(&mut text).unwrap();
    assert_eq!(text, "text and more");

    let (reader, mut writer) = io::pipe().unwrap();
    assert!(file_of(&reader).write(b"x").is_err(), "the wrong end");
    assert!(file_of(&writer).read(&mut [0]).is_err(), "the wrong end");
    drop(reader);
    let error = writer.write(b"x").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::BrokenPipe);

    // Whoever does not ignore the signal ends with it.
    for (choice, code, number) in [(DEFAULT, None, Some(PIPE)), (IGNORE, Some(5), None)] {
        let mut command = child("broken");
        command.arg(choice.to_string());
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        drop(child.stdout.take());
        child.stdin.take().unwrap().write_all(b"x").unwrap();
        let status = child.wait().unwrap();
        assert_eq!((status.code(), status.signal()), (code, number));
    }
}

fn be_impatient(file: &impl AsRawFd) {
    const SET_STATUS: i32 = 4;
    const IMPATIENT: i32 = 0x800;
    // SAFETY: It does not touch memory.
    let result = unsafe { fcntl(file.as_raw_fd(), SET_STATUS, IMPATIENT) };
    assert_eq!(result, 0);
}

fn impatient_pipe() {
    let (mut reader, mut writer) = io::pipe().unwrap();
    be_impatient(&reader);
    be_impatient(&writer);
    let mut buffer = vec![0; 2 * PIPE_BYTES];
    let error = reader.read(&mut buffer).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WouldBlock);
    let text = pattern(2 * PIPE_BYTES);
    assert_eq!(writer.write(&text).unwrap(), PIPE_BYTES);
    let error = writer.write(b"x").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WouldBlock);
    assert_eq!(reader.read(&mut buffer).unwrap(), PIPE_BYTES);
    assert!(buffer[..PIPE_BYTES] == text[..PIPE_BYTES]);
    // A small write is not cut to what there is room for.
    assert_eq!(writer.write(&text).unwrap(), PIPE_BYTES);
    reader.read_exact(&mut buffer[..4096]).unwrap();
    assert_eq!(writer.write(&[0; RECORD]).unwrap(), RECORD);
    let error = writer.write(&[0; RECORD]).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::WouldBlock);
    while reader.read(&mut buffer).is_ok() {}
    writer.write_all(b"again").unwrap();
    assert_eq!(reader.read(&mut buffer[..2]).unwrap(), 2);
    assert_eq!(reader.read(&mut buffer).unwrap(), 3);
    assert!(buffer.starts_with(b"ain"));
    drop(writer);
    assert_eq!(reader.read(&mut buffer).unwrap(), 0);
}

fn whole_writes() {
    let (mut reader, writer) = io::pipe().unwrap();
    let mut children: Vec<_> = ["a", "b", "c"]
        .map(|letter| {
            let output = writer.try_clone().unwrap();
            let mut command = child("records");
            command.arg(letter).stdout(output).spawn().unwrap()
        })
        .into();
    drop(writer);
    let mut text = Vec::new();
    reader.read_to_end(&mut text).unwrap();
    assert_eq!(text.len(), 300 * RECORD);
    for record in text.chunks(RECORD) {
        assert!(record.iter().all(|&byte| byte == record[0]), "mixed");
    }
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }

    // Several parts that do not fit at once arrive in order.
    let (mut reader, mut writer) = io::pipe().unwrap();
    let text = pattern(3 * PIPE_BYTES);
    let expected = text.clone();
    let sender = thread::spawn(move || {
        let (first, rest) = text.split_at(10);
        let (second, third) = rest.split_at(PIPE_BYTES);
        let parts = [first, &[], second, third].map(io::IoSlice::new);
        assert_eq!(writer.write_vectored(&parts).unwrap(), text.len());
    });
    let mut text = Vec::new();
    reader.read_to_end(&mut text).unwrap();
    assert!(text == expected, "{}", text.len());
    sender.join().unwrap();
}

fn look_at(file: &impl AsRawFd, wanted: i16, time: i32) -> (i32, i16) {
    let mut watch = Watch {
        file: file.as_raw_fd(),
        wanted,
        found: 0,
    };
    // SAFETY: It points to one entry.
    let count = unsafe { poll(&mut watch, 1, time) };
    (count, watch.found)
}

fn polled_pipes() {
    const READABLE: i16 = 1;
    const WRITABLE: i16 = 4;
    const ENDED: i16 = 0x10;
    let (mut reader, mut writer) = io::pipe().unwrap();
    assert_eq!(look_at(&reader, READABLE, 5), (0, 0));
    assert_eq!(look_at(&writer, WRITABLE, 0), (1, WRITABLE));
    writer.write_all(&pattern(PIPE_BYTES)).unwrap();
    assert_eq!(look_at(&writer, WRITABLE, 0), (0, 0));
    assert_eq!(look_at(&reader, READABLE, -1), (1, READABLE));
    let mut text = vec![0; PIPE_BYTES];
    reader.read_exact(&mut text).unwrap();
    let late = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        writer.write_all(b"x").unwrap();
        thread::sleep(Duration::from_millis(20));
        drop(writer);
    });
    assert_eq!(look_at(&reader, READABLE, -1), (1, READABLE));
    late.join().unwrap();
    assert_eq!(look_at(&reader, READABLE, -1), (1, READABLE | ENDED));
    reader.read_exact(&mut text[..1]).unwrap();
    assert_eq!(look_at(&reader, READABLE, -1), (1, ENDED));
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    assert_eq!(look_at(&writer, 0, -1), (1, BROKEN));
}

fn interrupted_pipe() {
    let (mut reader, mut writer) = io::pipe().unwrap();
    let read = move || {
        let mut text = [0; 8];
        // The library would hide an error by trying again.
        let count = reader.read(&mut text).unwrap();
        text[..count].to_vec()
    };
    let text = interrupted(read, || writer.write_all(b"late").unwrap());
    assert_eq!(text, b"late");

    // What is already in the pipe counts, and the signal ends the call.
    let (reader, mut writer) = io::pipe().unwrap();
    let write = move || writer.write(&pattern(2 * PIPE_BYTES)).unwrap();
    assert_eq!(interrupted(write, || {}), PIPE_BYTES);
    drop(reader);
}

/// A descriptor that another thread closes.
fn borrowed(file: i32) -> ManuallyDrop<File> {
    // SAFETY: No other file gets this number while the test uses it.
    ManuallyDrop::new(unsafe { File::from_raw_fd(file) })
}

fn read_borrowed(file: i32) -> io::Result<Vec<u8>> {
    let mut text = vec![0; 8];
    let count = borrowed(file).read(&mut text)?;
    text.truncate(count);
    Ok(text)
}

/// Start a thread that waits in `work` when this returns.
fn begin<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> thread::JoinHandle<T> {
    let (tell, told) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        tell.send(()).unwrap();
        work()
    });
    told.recv().unwrap();
    thread::sleep(Duration::from_millis(50));
    worker
}

fn closed_while_used() {
    const LIMIT: i32 = 5000;
    let (reader, mut writer) = io::pipe().unwrap();
    let file = reader.as_raw_fd();
    let reading = begin(move || read_borrowed(file));
    drop(reader);
    assert_eq!(look_at(&writer, 0, 0), (0, 0));
    writer.write_all(b"late").unwrap();
    assert_eq!(reading.join().unwrap().unwrap(), b"late");
    let error = writer.write(b"x").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::BrokenPipe);

    let (mut reader, writer) = io::pipe().unwrap();
    let file = writer.as_raw_fd();
    let writing = begin(move || borrowed(file).write(&pattern(2 * PIPE_BYTES)));
    drop(writer);
    let mut text = Vec::new();
    reader.read_to_end(&mut text).unwrap();
    assert!(text == pattern(2 * PIPE_BYTES), "{}", text.len());
    assert_eq!(writing.join().unwrap().unwrap(), text.len());

    // It closes when a signal ends the call.
    let (reader, writer) = io::pipe().unwrap();
    let file = reader.as_raw_fd();
    let watching = thread::spawn(move || look_at(&writer, 0, LIMIT));
    let closing = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        drop(reader);
    });
    let read = interrupted(move || read_borrowed(file), || {});
    assert!(read.is_err(), "the call began again");
    closing.join().unwrap();
    assert_eq!(watching.join().unwrap(), (1, BROKEN));

    // And when the program ends, even if that closes no other pipe.
    let mut child = start("close-pipes");
    let writer = child.stdin.take().unwrap();
    assert_eq!(first_line(&mut child), "ready");
    let watching = begin(move || look_at(&writer, 0, LIMIT));
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(watching.join().unwrap(), (1, BROKEN));
}

fn interrupted_wait() {
    let mut child = start("copy");
    let (process, input) = (child.id() as i32, child.stdin.take());
    let found = interrupted(move || wait_for(process, 0), || drop(input));
    assert_eq!(found.unwrap(), (process, 0));
}

fn held_signal() {
    let mut child = start("hold");
    assert_eq!(first_line(&mut child), "ready");
    for _ in 0..40 {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

fn awaited_signals() {
    const INTERRUPTED: i32 = 4;
    let handled = || HANDLED.load(Ordering::SeqCst);
    // Wait with these signals blocked, whatever is blocked otherwise.
    let suspend = |blocked: u64| {
        let mut set = [0; 16];
        set[0] = blocked;
        // SAFETY: The set is as large as the library expects.
        let result = unsafe { sigsuspend(&set) };
        let error = io::Error::last_os_error().raw_os_error();
        assert_eq!((result, error), (-1, Some(INTERRUPTED)));
    };
    on_signal(USER, counting());
    on_signal(TERMINATE, counting());
    block(USER, true);
    let before = handled();

    // One that waits already is enough.
    let own = std::process::id();
    send(own, USER).unwrap();
    assert_eq!(handled(), before);
    suspend(0);
    assert_eq!(handled(), before + 1);
    // It is blocked again.
    send(own, USER).unwrap();
    assert_eq!(handled(), before + 1);
    // A blocked one does not end the wait, but another one does.
    let sender = thread::spawn(move || {
        block(TERMINATE, true);
        thread::sleep(Duration::from_millis(30));
        send(own, TERMINATE).unwrap();
    });
    suspend(1 << (USER - 1));
    assert_eq!(handled(), before + 2);
    sender.join().unwrap();
    block(USER, false);
    assert_eq!(handled(), before + 3);
    // Nothing of the wait is left.
    send(own, USER).unwrap();
    assert_eq!(handled(), before + 4);

    // This is how a shell waits for what it started.
    on_signal(CHILD, counting());
    block(CHILD, true);
    let mut children = [1, 2].map(|code| child("exit").arg(code.to_string()).spawn().unwrap());
    let mut codes = Vec::new();
    while codes.len() < children.len() {
        match wait_for(-1, ONLY_LOOK).unwrap() {
            (0, _) => suspend(0),
            (_, status) => codes.push(status >> 8),
        }
    }
    codes.sort();
    assert_eq!(codes, [1, 2]);
    assert!(children[0].try_wait().is_err());
    block(CHILD, false);
    for number in [USER, TERMINATE, CHILD] {
        on_signal(number, DEFAULT);
    }
}

fn separate_sleepers() {
    const WAKE: i32 = 129;
    let mut child = start("doze");
    assert_eq!(first_line(&mut child), "ready");
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(2));
        // SAFETY: The value lives forever.
        let woken = unsafe { syscall(FUTEX, BED.as_ptr(), WAKE, i32::MAX) };
        assert_eq!(woken, 0, "nobody sleeps in this program");
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

/// More than there is room for at once.
const MANY: i32 = 40;

fn careless_parents() {
    for _ in 0..MANY {
        assert!(child("careless").status().unwrap().success());
    }
}

fn many_replacements() {
    let status = child("again").arg(MANY.to_string()).status().unwrap();
    assert_eq!(status.code(), Some(3));
}

fn many_children() {
    for round in 0..60 {
        let status = child("exit").arg(round.to_string()).status().unwrap();
        assert_eq!(status.code(), Some(round));
    }
    let mut children: Vec<_> = (0..25).map(|_| start("copy")).collect();
    for (index, child) in children.iter_mut().enumerate() {
        let mut input = child.stdin.take().unwrap();
        input.write_all(&[index as u8; 100]).unwrap();
    }
    for (index, child) in children.into_iter().enumerate() {
        assert_eq!(child.wait_with_output().unwrap().stdout, [index as u8; 100]);
    }
}

fn children_of_threads() {
    let threads: Vec<_> = (0..4)
        .map(|index| {
            thread::spawn(move || {
                for round in 0..8 {
                    let text = format!("{index} {round}");
                    let output = child("show").arg(&text).env_clear().output().unwrap();
                    assert_eq!(output.stdout, format!("[{text}][]").as_bytes());
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
}
