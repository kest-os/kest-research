//! Copies itself in every way that programs do and checks that the copies
//! are apart. An ordinary Linux program.
//!
//! Every check must hold on Linux as well, where `cargo xtask test host`
//! runs it. That way Kest is compared with Linux and not with itself.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

const CHECKS: &[(&str, fn())] = &[
    ("both copies go on", both_go_on),
    ("memory is apart", apart),
    ("large memory is apart", large),
    ("what calls store stays apart", stored_by_calls),
    ("a copy can use memory differently", other_uses),
    ("code can differ", code),
    ("a file in memory is copied", mapped_file),
    ("both can get more memory", more_memory),
    ("a copy can overflow its stack", overflow),
    ("only the calling thread goes on", threads),
    ("a copy shows one moment", moment),
    ("copies make copies", generations),
    ("many copies come and go", many),
    ("open files are shared", files),
    ("a pipe connects copies", pipes),
    ("signals start afresh", signals),
    ("a copy ends alone", ends),
    ("a copy learns its number", numbers),
    ("a copy can borrow memory", borrowed),
    ("a copy becomes another program", replaced),
];

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("double") => {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text).unwrap();
            print!("{text}{text}");
            return;
        }
        Some("say") => {
            print!("{}", std::env::args().nth(2).unwrap());
            return;
        }
        _ => {}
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
    println!("linux fork: passed={passed} failed={failed}");
    std::process::exit(failed as i32);
}

const PAGE: usize = 4096;
/// More than Kest brings into memory at once.
const LARGE: usize = 1 << 20;

const READ: i32 = 1;
const WRITE: i32 = 2;
const EXECUTE: i32 = 4;

const KILL: i32 = 9;
const USER: i32 = 10;
const CHILD: i32 = 17;
/// The code of a copy whose check failed.
const WRONG: i32 = 99;

unsafe extern "C" {
    fn fork() -> i32;
    fn _exit(code: i32) -> !;
    fn waitpid(process: i32, status: *mut i32, options: i32) -> i32;
    fn getppid() -> i32;
    fn kill(process: i32, number: i32) -> i32;
    fn signal(number: i32, handler: usize) -> usize;
    fn pthread_sigmask(how: i32, set: *const [u64; 16], old: *mut [u64; 16]) -> i32;
    fn syscall(number: i64, ...) -> i64;
    fn dup2(file: i32, target: i32) -> i32;
    fn mmap(at: *mut u8, bytes: usize, access: i32, flags: i32, file: i32, from: i64) -> *mut u8;
    fn mprotect(at: *mut u8, bytes: usize, access: i32) -> i32;
    fn munmap(at: *mut u8, bytes: usize) -> i32;
}

/// Run `work` in a copy of this program, which then ends with its result.
fn copy(work: impl FnOnce() -> i32) -> i32 {
    // SAFETY: No other thread of these checks holds a lock that the copy
    // needs. It never returns into the caller.
    match unsafe { fork() } {
        0 => {
            let code = catch_unwind(AssertUnwindSafe(work)).unwrap_or(WRONG);
            // SAFETY: Nothing has to be cleaned up.
            unsafe { _exit(code) }
        }
        process => {
            assert!(process > 0, "{}", io::Error::last_os_error());
            process
        }
    }
}

/// Wait for a copy. Returns its status.
fn wait(process: i32) -> i32 {
    let mut status = -1;
    // SAFETY: It points to a number.
    let found = unsafe { waitpid(process, &mut status, 0) };
    assert_eq!(found, process, "{}", io::Error::last_os_error());
    status
}

/// Wait for a copy that has to end with this code.
fn expect(process: i32, code: i32) {
    assert_eq!(wait(process), code << 8);
}

/// Lets one copy wait for another.
struct Turn(PipeReader, PipeWriter);

impl Turn {
    fn new() -> Self {
        let (reader, writer) = io::pipe().unwrap();
        Self(reader, writer)
    }

    fn give(&self) {
        (&self.1).write_all(b"x").unwrap();
    }

    fn take(&self) {
        (&self.0).read_exact(&mut [0]).unwrap();
    }
}

/// Memory of its own mapping.
struct Pages(*mut u8, usize);

impl Pages {
    fn new(bytes: usize, access: i32) -> Self {
        const PRIVATE: i32 = 0x22;
        // SAFETY: The system chooses the place.
        let start = unsafe { mmap(ptr::null_mut(), bytes, access, PRIVATE, -1, 0) };
        assert_ne!(start.addr(), usize::MAX);
        Self(start, bytes)
    }

    fn get(&self, at: usize) -> u8 {
        assert!(at < self.1);
        // SAFETY: It is inside. The checks only read what is readable.
        unsafe { self.0.add(at).read_volatile() }
    }

    fn set(&self, at: usize, value: u8) {
        assert!(at < self.1);
        // SAFETY: As above.
        unsafe { self.0.add(at).write_volatile(value) }
    }

    fn protect(&self, access: i32) {
        // SAFETY: Nothing but these methods uses the memory.
        assert_eq!(unsafe { mprotect(self.0, self.1, access) }, 0);
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: Nobody uses it any more.
        unsafe { munmap(self.0, self.1) };
    }
}

fn both_go_on() {
    let before = std::process::id() as i32;
    let process = copy(|| {
        // SAFETY: It cannot fail.
        assert_eq!(unsafe { getppid() }, before);
        assert_ne!(std::process::id() as i32, before);
        7
    });
    assert_ne!(process, before);
    assert_eq!(std::process::id() as i32, before);
    expect(process, 7);
}

fn apart() {
    static GLOBAL: AtomicU64 = AtomicU64::new(1);
    thread_local!(static LOCAL: Cell<u64> = const { Cell::new(1) });
    let (first, second) = (Turn::new(), Turn::new());
    GLOBAL.store(2, Ordering::SeqCst);
    LOCAL.set(2);
    let mut heap = Box::new(2_u64);
    let stack = Cell::new(2_u64);
    let process = copy(|| {
        // The other one has written meanwhile.
        first.take();
        let found = [
            GLOBAL.load(Ordering::SeqCst),
            LOCAL.get(),
            *heap,
            stack.get(),
        ];
        assert_eq!(found, [2; 4]);
        GLOBAL.store(4, Ordering::SeqCst);
        LOCAL.set(4);
        *heap = 4;
        stack.set(4);
        second.give();
        first.take();
        0
    });
    GLOBAL.store(3, Ordering::SeqCst);
    LOCAL.set(3);
    *heap = 3;
    stack.set(3);
    first.give();
    second.take();
    let found = [
        GLOBAL.load(Ordering::SeqCst),
        LOCAL.get(),
        *heap,
        stack.get(),
    ];
    assert_eq!(found, [3; 4]);
    first.give();
    expect(process, 0);
}

fn large() {
    let memory = Pages::new(3 * LARGE, READ | WRITE);
    let value = |page: usize| (page % 251) as u8;
    // The rest is never touched before.
    let used = 2 * LARGE / PAGE;
    for page in 0..used {
        memory.set(page * PAGE, value(page));
    }
    let turn = Turn::new();
    let look = |changed: usize, new: u8| {
        for page in 0..used {
            let expected = if page % 7 == changed {
                new
            } else {
                value(page)
            };
            assert_eq!(memory.get(page * PAGE), expected, "page {page}");
        }
        assert_eq!(memory.get(3 * LARGE - PAGE), new);
    };
    let change = |changed: usize, new: u8| {
        for page in (changed..used).step_by(7) {
            memory.set(page * PAGE, new);
        }
        memory.set(3 * LARGE - PAGE, new);
    };
    let process = copy(|| {
        turn.take();
        assert_eq!(memory.get(3 * LARGE - PAGE), 0);
        change(2, 252);
        look(2, 252);
        0
    });
    change(5, 253);
    turn.give();
    expect(process, 0);
    look(5, 253);
}

fn stored_by_calls() {
    let (mut reader, mut writer) = io::pipe().unwrap();
    let mut text = [b'-'; 8];
    let (first, second) = (Turn::new(), Turn::new());
    writer.write_all(b"onetwo").unwrap();
    // Nobody but the system writes to it.
    let process = copy(|| {
        reader.read_exact(&mut text[..3]).unwrap();
        first.give();
        second.take();
        assert_eq!(&text, b"one-----");
        0
    });
    first.take();
    assert_eq!(&text, b"--------");
    reader.read_exact(&mut text[..3]).unwrap();
    second.give();
    expect(process, 0);
    assert_eq!(&text, b"two-----");
}

fn other_uses() {
    let memory = Pages::new(4 * PAGE, READ | WRITE);
    memory.set(0, 1);
    memory.set(PAGE, 2);
    memory.protect(READ);
    let process = copy(|| {
        memory.protect(READ | WRITE);
        memory.set(0, 3);
        assert_eq!((memory.get(0), memory.get(PAGE)), (3, 2));
        // SAFETY: Nobody uses this page any more.
        assert_eq!(unsafe { munmap(memory.0.add(PAGE), PAGE) }, 0);
        0
    });
    expect(process, 0);
    assert_eq!((memory.get(0), memory.get(PAGE)), (1, 2));

    // What a copy may not do to its memory ends only the copy.
    let process = copy(|| {
        memory.set(0, 4);
        0
    });
    const SEGMENT: i32 = 11;
    assert_eq!(wait(process) & 0x7f, SEGMENT);
    memory.protect(READ | WRITE);
    memory.set(0, 5);
    assert_eq!(memory.get(0), 5);
}

fn code() {
    let memory = Pages::new(PAGE, READ | WRITE);
    let place = |number: u8| {
        // mov eax, number; ret
        for (at, byte) in [0xb8, number, 0, 0, 0, 0xc3].into_iter().enumerate() {
            memory.set(at, byte);
        }
        memory.protect(READ | EXECUTE);
    };
    let run = || {
        // SAFETY: `place` wrote a whole function.
        let run = unsafe { std::mem::transmute::<*mut u8, extern "C" fn() -> i32>(memory.0) };
        run()
    };
    place(1);
    let turn = Turn::new();
    let process = copy(|| {
        assert_eq!(run(), 1);
        memory.protect(READ | WRITE);
        place(2);
        assert_eq!(run(), 2);
        turn.take();
        run()
    });
    assert_eq!(run(), 1);
    memory.protect(READ | WRITE);
    place(3);
    turn.give();
    expect(process, 2);
    assert_eq!(run(), 3);
}

fn mapped_file() {
    const PRIVATE: i32 = 2;
    let mut file = File::open(own_path()).unwrap();
    let mut start = [0; 4];
    file.read_exact(&mut start).unwrap();
    // SAFETY: The system chooses the place.
    let at = unsafe {
        mmap(
            ptr::null_mut(),
            PAGE,
            READ | WRITE,
            PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(at.addr(), usize::MAX);
    let memory = Pages(at, PAGE);
    let process = copy(|| {
        assert_eq!(memory.get(1), b'E');
        memory.set(1, 1);
        i32::from(memory.get(1))
    });
    expect(process, 1);
    assert_eq!([0, 1, 2, 3].map(|at| memory.get(at)), start);
}

fn more_memory() {
    let grow = |value: u8| {
        let small: Vec<_> = (0..2000).map(|at| vec![value; at % 90 + 1]).collect();
        let large = vec![value; 3 * LARGE];
        small.iter().flatten().chain(&large).all(|&v| v == value)
    };
    let process = copy(|| i32::from(grow(1)));
    assert!(grow(2));
    expect(process, 1);

    // The library asks for the end of the heap only once.
    const SET_HEAP_END: i64 = 12;
    // SAFETY: Growing the heap takes nothing away from anyone.
    let heap_end = |end: i64| unsafe { syscall(SET_HEAP_END, end) };
    let end = heap_end(0);
    let process = copy(|| {
        assert_eq!(heap_end(0), end);
        assert_eq!(heap_end(end + PAGE as i64), end + PAGE as i64);
        0
    });
    expect(process, 0);
    assert_eq!(heap_end(0), end);
}

fn overflow() {
    #[expect(unconditional_recursion, reason = "it is meant to overflow")]
    fn fall(depth: u64) -> u64 {
        fall(std::hint::black_box(depth) + 1) + 1
    }
    const ABORT: i32 = 6;
    // The library tells this apart from other faults of its threads, in a
    // handler with a stack of its own.
    let copied = thread::spawn(|| copy(|| fall(0) as i32));
    assert_eq!(wait(copied.join().unwrap()) & 0x7f, ABORT);
}

fn threads() {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    static STOP: AtomicU64 = AtomicU64::new(0);
    let counter = thread::spawn(|| {
        while STOP.load(Ordering::SeqCst) == 0 {
            COUNT.fetch_add(1, Ordering::SeqCst);
        }
    });
    let advances = || {
        let before = COUNT.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(20));
        COUNT.load(Ordering::SeqCst) != before
    };
    while COUNT.load(Ordering::SeqCst) == 0 {
        thread::yield_now();
    }
    let process = copy(|| i32::from(advances()));
    expect(process, 0);
    assert!(advances(), "the thread goes on in the first one");

    // Any thread can make a copy. There it is the first one.
    let copied = thread::spawn(|| {
        const THREAD_NUMBER: i64 = 186;
        copy(|| {
            // SAFETY: It does not touch memory.
            let own = unsafe { syscall(THREAD_NUMBER) };
            i32::from(own == i64::from(std::process::id()))
        })
    });
    expect(copied.join().unwrap(), 1);
    STOP.store(1, Ordering::SeqCst);
    counter.join().unwrap();
}

/// A thread writes a number to one place and then to another, over and over.
/// No copy may have the second without the first.
fn moment() {
    static STOP: AtomicU64 = AtomicU64::new(0);
    // Far apart, so that they are copied one after the other.
    static PLACES: [Spread; 3] = [const { Spread([const { AtomicU64::new(0) }; LARGE / 8]) }; 3];
    struct Spread([AtomicU64; LARGE / 8]);
    let all = || [0, 1, 2].map(|at: usize| PLACES[at].0[0].load(Ordering::SeqCst));
    for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0]] {
        STOP.store(0, Ordering::SeqCst);
        for place in &PLACES {
            place.0[0].store(0, Ordering::SeqCst);
        }
        let writer = thread::spawn(move || {
            for number in 1.. {
                for at in order {
                    PLACES[at].0[0].store(number, Ordering::SeqCst);
                }
                if STOP.load(Ordering::SeqCst) == 1 {
                    break;
                }
            }
        });
        while all().contains(&0) {
            thread::yield_now();
        }
        for _ in 0..10 {
            let process = copy(|| {
                let found = all();
                let [first, second, third] = order.map(|at| found[at]);
                assert!(third <= second && second <= first && first <= third + 1);
                0
            });
            expect(process, 0);
        }
        STOP.store(1, Ordering::SeqCst);
        writer.join().unwrap();
    }
}

fn generations() {
    fn go_on(left: i32, sum: &Cell<i32>) -> i32 {
        if left == 0 {
            return sum.get();
        }
        sum.set(sum.get() + left);
        let status = wait(copy(|| go_on(left - 1, sum)));
        // The copies added more, but not here.
        assert_eq!(sum.get(), (left..=8).sum());
        status >> 8
    }
    let sum = Cell::new(0);
    expect(copy(|| go_on(8, &sum)), 36);
    assert_eq!(sum.get(), 0);
}

fn many() {
    let memory = Pages::new(LARGE, READ | WRITE);
    for round in 0..60 {
        memory.set(0, round);
        let both = [1, 2].map(|which| {
            copy(|| {
                memory.set(PAGE, which);
                i32::from(memory.get(0) + memory.get(PAGE))
            })
        });
        expect(both[1], i32::from(round) + 2);
        expect(both[0], i32::from(round) + 1);
    }
}

fn files() {
    let mut file = File::open(own_path()).unwrap();
    let process = copy(|| {
        file.seek(SeekFrom::Start(123)).unwrap();
        0
    });
    expect(process, 0);
    assert_eq!(file.stream_position().unwrap(), 123);
    let process = copy(|| {
        drop(file.try_clone().unwrap());
        // SAFETY: The copy does not use it again.
        drop(unsafe { ptr::read(&file) });
        0
    });
    expect(process, 0);
    assert_eq!(file.stream_position().unwrap(), 123);
}

fn pipes() {
    let (mut reader, writer) = io::pipe().unwrap();
    let text = "0123456789".repeat(LARGE / 10);
    let process = copy(|| {
        (&writer).write_all(text.as_bytes()).unwrap();
        0
    });
    drop(writer);
    let mut found = String::new();
    reader.read_to_string(&mut found).unwrap();
    assert!(found == text, "{}", found.len());
    expect(process, 0);
}

static HANDLED: AtomicU64 = AtomicU64::new(0);

extern "C" fn count(_: i32) {
    HANDLED.fetch_add(1, Ordering::SeqCst);
}

fn send(process: i32, number: i32) {
    // SAFETY: It does not touch memory.
    assert_eq!(unsafe { kill(process, number) }, 0);
}

fn block(on: bool) {
    let mut set = [0; 16];
    set[0] = 1 << (USER - 1);
    // SAFETY: The set is as large as the library expects.
    let result = unsafe { pthread_sigmask((!on).into(), &set, ptr::null_mut()) };
    assert_eq!(result, 0);
}

fn signals() {
    // SAFETY: The handler only counts.
    unsafe { signal(USER, count as extern "C" fn(i32) as usize) };
    let handled = || HANDLED.load(Ordering::SeqCst) as i32;
    block(true);
    send(std::process::id() as i32, USER);
    let process = copy(|| {
        block(false);
        handled()
    });
    expect(process, 0);
    let process = copy(|| {
        send(std::process::id() as i32, USER);
        assert_eq!(handled(), 0, "blocked as before");
        block(false);
        handled()
    });
    expect(process, 1);
    assert_eq!(handled(), 0);
    block(false);
    assert_eq!(handled(), 1);
}

fn ends() {
    let turn = Turn::new();
    let process = copy(|| {
        turn.take();
        0
    });
    send(process, KILL);
    assert_eq!(wait(process), KILL);
    // One that ends leaves its own copies as they are.
    let (first, second) = (Turn::new(), Turn::new());
    let process = copy(|| {
        copy(|| {
            first.take();
            second.give();
            0
        });
        4
    });
    expect(process, 4);
    first.give();
    second.take();
}

fn numbers() {
    const CLONE: i64 = 56;
    const STORE_FOR_PARENT: i64 = 0x10_0000;
    const CLEAR_AT_END: i64 = 0x20_0000;
    const STORE_FOR_COPY: i64 = 0x100_0000;
    let flags = STORE_FOR_PARENT | CLEAR_AT_END | STORE_FOR_COPY | i64::from(CHILD);
    let (parent, own) = (AtomicU64::new(0), AtomicU64::new(0));
    // SAFETY: The handler only counts.
    unsafe { signal(USER, count as extern "C" fn(i32) as usize) };
    let before = HANDLED.load(Ordering::SeqCst);
    block(true);
    // This is how other C libraries make a copy. This one would also block
    // signals again by itself.
    // SAFETY: Both numbers fit. The copy calls nothing that needs to know
    // about threads.
    let process = unsafe { syscall(CLONE, flags, 0_i64, parent.as_ptr(), own.as_ptr(), 0_i64) };
    if process == 0 {
        let number = std::process::id();
        send(number as i32, USER);
        let right = own.load(Ordering::SeqCst) == u64::from(number)
            && HANDLED.load(Ordering::SeqCst) == before;
        // SAFETY: Nothing has to be cleaned up.
        unsafe { _exit(i32::from(right)) }
    }
    block(false);
    expect(process as i32, 1);
    assert_eq!(parent.load(Ordering::SeqCst), process as u64);
    assert_eq!(own.load(Ordering::SeqCst), 0, "only the copy gets it");
}

fn borrowed() {
    const VFORK: i64 = 58;
    const EXIT: i64 = 60;
    let mut shared = 1_u32;
    let mut process = VFORK;
    // Both use the same stack, so the copy may not even return from here.
    // SAFETY: The copy writes to `shared` and ends. This one waits until
    // then.
    unsafe {
        std::arch::asm!(
            "syscall",
            "test rax, rax",
            "jnz 2f",
            "mov dword ptr [{shared}], 2",
            "mov edi, 7",
            "mov eax, {exit}",
            "syscall",
            "2:",
            shared = in(reg) &mut shared,
            exit = const EXIT,
            inout("rax") process,
            out("rdi") _,
            out("rcx") _,
            out("r11") _,
        );
    }
    assert_eq!(shared, 2);
    expect(process as i32, 7);
}

fn own_path() -> String {
    let name = std::env::args().next().unwrap();
    if name.contains('/') {
        name
    } else {
        format!("/bin/{name}")
    }
}

/// What a shell does for `say text | double`.
fn replaced() {
    let (between, from_first) = io::pipe().unwrap();
    let (mut result, from_second) = io::pipe().unwrap();
    let become_program = |input: Option<&PipeReader>, output: &PipeWriter, arguments: &[&str]| {
        // SAFETY: The copy uses neither its input nor its output before.
        unsafe {
            if let Some(input) = input {
                assert_eq!(dup2(input.as_raw_fd(), 0), 0);
            }
            assert_eq!(dup2(output.as_raw_fd(), 1), 1);
        }
        let error = Command::new(own_path()).args(arguments).exec();
        panic!("{error}");
    };
    let first = copy(|| become_program(None, &from_first, &["say", "text"]));
    let second = copy(|| become_program(Some(&between), &from_second, &["double"]));
    drop((between, from_first, from_second));
    let mut text = String::new();
    result.read_to_string(&mut text).unwrap();
    assert_eq!(text, "texttext");
    expect(first, 0);
    expect(second, 0);
}
