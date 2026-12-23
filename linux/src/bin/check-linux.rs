//! Checks what Rust's standard library needs from Linux.
//!
//! It is an ordinary Linux program. The suite also runs it on the host, so
//! it describes what Linux does and not what Kest makes of it. The exit code
//! is the number of failures.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

type Check = fn();

const CHECKS: &[(&str, Check)] = &[
    ("arguments-arrive", arguments_arrive),
    ("memory-grows-and-shrinks", memory_grows_and_shrinks),
    ("large-memory-costs-nothing-until-used", large_memory),
    ("numbers-are-random", numbers_are_random),
    ("threads-share-memory", threads_share_memory),
    ("threads-wait-for-each-other", threads_wait_for_each_other),
    ("messages-arrive-in-order", messages_arrive_in_order),
    ("waiting-can-time-out", waiting_can_time_out),
    ("many-threads-come-and-go", many_threads_come_and_go),
    ("a-thread-starts-without-telling-its-number", untold_number),
    ("sleep-lasts-as-long-as-asked", sleep_lasts),
    ("every-sleeper-wakes-in-its-turn", sleepers_wake),
    ("any-thread-can-take-a-signal", any_thread_can_take),
    ("a-signal-ends-a-sleep-early", interrupted_sleep),
    ("a-signal-is-not-slept-through", signal_before_sleep),
    ("an-ignored-signal-changes-nothing", ignored_signal),
    ("a-wait-goes-on-after-a-signal", wait_goes_on),
    ("memory-can-grow-by-single-pages", growing_memory),
    ("writable-memory-can-be-read", write_only_memory),
    ("a-refused-writev-writes-nothing", refused_writev),
    ("sleeping-takes-no-cpu-time", sleeping_is_free),
    ("each-thread-has-its-own-values", own_values),
    ("a-panic-can-be-caught", a_panic_can_be_caught),
    ("floating-point-survives-switching", floating_point_survives),
];

fn main() {
    // The panics below are part of a check.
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
    println!("linux: passed={} failed={failed}", CHECKS.len() - failed);
    std::process::exit(failed as i32);
}

fn arguments_arrive() {
    let arguments: Vec<String> = std::env::args().collect();
    assert_eq!(arguments.len(), 1);
    assert!(arguments[0].ends_with("check-linux"));
    assert!(std::env::var_os("HOME").is_some());
    assert!(std::env::var_os("MISSING").is_none());
}

fn memory_grows_and_shrinks() {
    let mut numbers = Vec::new();
    for number in 0..1_000_000_u64 {
        numbers.push(number);
    }
    assert_eq!(numbers.iter().sum::<u64>(), 499_999_500_000);
    numbers.truncate(10);
    numbers.shrink_to_fit();
    assert_eq!(numbers, (0..10).collect::<Vec<_>>());
    let mut boxes: Vec<Option<Box<[u8]>>> = Vec::new();
    for round in 0..2000_usize {
        boxes.push(Some(vec![round as u8; round * 7 % 5000].into()));
        if round % 3 == 0 {
            boxes[round / 2] = None;
        }
    }
    for (round, part) in boxes.iter().enumerate() {
        let same = |part: &[u8]| part.iter().all(|&byte| byte == round as u8);
        assert!(part.as_deref().is_none_or(same));
    }
}

fn large_memory() {
    const BYTES: usize = 8 << 30;
    let mut large = vec![0_u8; BYTES];
    for at in (0..BYTES).step_by(BYTES / 8) {
        large[at] += 1;
    }
    assert_eq!(large[BYTES / 2], 1);
    assert_eq!(large[BYTES - 1], 0);
}

fn numbers_are_random() {
    let seen: HashSet<u64> = (0..100)
        .map(|_| {
            thread::spawn(|| RandomState::new().hash_one(1))
                .join()
                .unwrap()
        })
        .collect();
    assert_eq!(seen.len(), 100);
}

fn threads_share_memory() {
    let total = Arc::new(Mutex::new(0_u64));
    let table = Arc::new(RwLock::new(HashMap::new()));
    let count = Arc::new(AtomicU64::new(0));
    let threads: Vec<_> = (0..8)
        .map(|index| {
            let (total, table, count) = (total.clone(), table.clone(), count.clone());
            thread::spawn(move || {
                for step in 0..5000 {
                    *total.lock().unwrap() += step;
                    count.fetch_add(1, Ordering::Relaxed);
                    if step % 1000 == 0 {
                        table.write().unwrap().insert((index, step), step);
                    }
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(*total.lock().unwrap(), 8 * 12_497_500);
    assert_eq!(count.load(Ordering::Relaxed), 40_000);
    assert_eq!(table.read().unwrap().len(), 40);
}

fn threads_wait_for_each_other() {
    let barrier = Arc::new(Barrier::new(6));
    let turn = Arc::new((Mutex::new(0), Condvar::new()));
    let threads: Vec<_> = (0..6)
        .map(|index| {
            let (barrier, turn) = (barrier.clone(), turn.clone());
            thread::spawn(move || {
                for round in 0..50 {
                    barrier.wait();
                    let (number, changed) = &*turn;
                    let mine = round * 6 + index;
                    let mut number = changed
                        .wait_while(number.lock().unwrap(), |number| *number != mine)
                        .unwrap();
                    *number += 1;
                    changed.notify_all();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(*turn.0.lock().unwrap(), 300);
}

fn messages_arrive_in_order() {
    let (send, receive) = mpsc::sync_channel(4);
    let sender = thread::spawn(move || (0..5000).for_each(|n| send.send(n).unwrap()));
    assert!(receive.iter().eq(0..5000));
    sender.join().unwrap();
}

fn waiting_can_time_out() {
    let never = (Mutex::new(()), Condvar::new());
    let start = Instant::now();
    let limit = Duration::from_millis(20);
    let (_guard, result) = never
        .1
        .wait_timeout_while(never.0.lock().unwrap(), limit, |()| true)
        .unwrap();
    assert!(result.timed_out() && start.elapsed() >= limit);
}

fn many_threads_come_and_go() {
    for round in 0..300_u64 {
        let result = thread::spawn(move || round * 2).join().unwrap();
        assert_eq!(result, round * 2);
    }
}

/// Start a thread that only sets `ran`, and have its number written to
/// `told`. Returns the number, or an error below zero.
fn start_bare(told: *mut u32, ran: &'static AtomicU64) -> i64 {
    // Share everything, and tell both threads the number.
    const FLAGS: u64 = 0x15_0f00 | 0x100_0000;
    let result: i64;
    // SAFETY: The new thread shares the stack but never touches it. It writes
    // to `ran`, which lives forever, and ends. Linux checks `told` itself.
    unsafe {
        std::arch::asm!(
            "syscall",
            "test rax, rax",
            "jnz 2f",
            "mov qword ptr [{ran}], 1",
            "xor edi, edi",
            "mov eax, 60",
            "syscall",
            "2:",
            ran = in(reg) ran.as_ptr(),
            inlateout("rax") 56_i64 => result,
            in("rdi") FLAGS,
            in("rsi") 0,
            in("rdx") told,
            in("r10") told,
            in("r8") 0,
            out("rcx") _,
            out("r11") _,
        );
    }
    result
}

fn untold_number() {
    static RAN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let mut told = 0;
    let nowhere = std::ptr::without_provenance_mut(8);
    for (told, ran) in [&raw mut told, nowhere].into_iter().zip(&RAN) {
        let number = start_bare(told, ran);
        assert!(number > 0, "refused with {number}");
        if told != nowhere {
            // SAFETY: It points to the variable above.
            assert_eq!(i64::from(unsafe { told.read_volatile() }), number);
        }
        while ran.load(Ordering::Acquire) == 0 {
            thread::yield_now();
        }
    }
}

fn sleep_lasts() {
    for wait in [0, 1, 1000, 30_000] {
        let wait = Duration::from_micros(wait);
        let start = Instant::now();
        thread::sleep(wait);
        assert!(start.elapsed() >= wait, "{wait:?}");
    }
}

fn sleepers_wake() {
    let sleepers: Vec<_> = [90, 10, 50, 30, 70]
        .map(|wait| {
            thread::spawn(move || {
                let wait = Duration::from_millis(wait);
                let start = Instant::now();
                thread::sleep(wait);
                (wait, start.elapsed())
            })
        })
        .into();
    // Nothing else happens meanwhile that could wake them.
    for sleeper in sleepers {
        let (wait, slept) = sleeper.join().unwrap();
        assert!(slept >= wait, "{wait:?} took {slept:?}");
    }
}

/// Counts the signals that [`count_signal`] has handled.
static HANDLED: AtomicU64 = AtomicU64::new(0);
const USER: i32 = 10;

extern "C" fn count_signal(_: i32) {
    HANDLED.fetch_add(1, Ordering::SeqCst);
}

unsafe extern "C" {
    fn signal(number: i32, handler: usize) -> usize;
    fn pthread_self() -> usize;
    fn pthread_kill(thread: usize, number: i32) -> i32;
    fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
    fn syscall(number: i64, ...) -> i64;
    fn mmap(at: usize, bytes: usize, access: i32, flags: i32, file: i32, offset: i64) -> usize;
    fn mremap(at: usize, old: usize, new: usize, flags: i32) -> usize;
    fn munmap(at: usize, bytes: usize) -> i32;
    fn pthread_sigmask(how: i32, set: *const [u64; 16], old: *mut [u64; 16]) -> i32;
    fn kill(process: i32, number: i32) -> i32;
    fn nanosleep(time: *const [i64; 2], left: *mut [i64; 2]) -> i32;
}

/// Let this thread take the signal, or not. New threads inherit it.
fn take_signals(open: bool) {
    let mut set = [0; 16];
    set[0] = 1 << (USER - 1);
    // SAFETY: The set is as large as the library expects, and `count_signal`
    // only does what a handler may do.
    unsafe {
        signal(USER, (count_signal as extern "C" fn(i32)) as usize);
        assert_eq!(pthread_sigmask(open.into(), &set, std::ptr::null_mut()), 0);
    }
}

/// Send the signal to the program and not to one of its threads.
fn signal_program() {
    // SAFETY: It does not touch memory.
    assert_eq!(unsafe { kill(std::process::id() as i32, USER) }, 0);
}

fn any_thread_can_take() {
    take_signals(false);
    let before = HANDLED.load(Ordering::SeqCst);
    let (send, sent) = mpsc::channel();
    let worker = thread::spawn(move || {
        sent.recv().unwrap();
        assert_eq!(HANDLED.load(Ordering::SeqCst), before, "nobody took it");
        take_signals(true);
        assert_eq!(HANDLED.load(Ordering::SeqCst), before + 1);
    });
    signal_program();
    send.send(()).unwrap();
    worker.join().unwrap();
    take_signals(true);
    assert_eq!(HANDLED.load(Ordering::SeqCst), before + 1, "only once");
}

fn interrupted_sleep() {
    const SECONDS: i64 = 20;
    take_signals(false);
    let worker = thread::spawn(|| {
        take_signals(true);
        let start = Instant::now();
        let mut left = [0; 2];
        // SAFETY: Both point to a time.
        let result = unsafe { nanosleep(&[SECONDS, 0], &mut left) };
        let error = std::io::Error::last_os_error();
        assert_eq!((result, error.raw_os_error()), (-1, Some(4)));
        assert!((0..SECONDS).contains(&left[0]), "{left:?}");
        let left = Duration::new(left[0] as u64, left[1] as u32);
        assert!(start.elapsed() + left >= Duration::from_secs(SECONDS as u64));
    });
    while !worker.is_finished() {
        thread::sleep(Duration::from_millis(20));
        signal_program();
    }
    take_signals(true);
    worker.join().unwrap();
}

/// Start a thread that computes until a signal was sent to it. It then does
/// `work`.
fn signal_busy_thread(prepare: impl FnOnce(), work: impl FnOnce() + Send + 'static) {
    static BUSY: AtomicU64 = AtomicU64::new(0);
    static SENT: AtomicU64 = AtomicU64::new(0);
    take_signals(true);
    BUSY.store(0, Ordering::SeqCst);
    SENT.store(0, Ordering::SeqCst);
    let worker = thread::spawn(|| {
        // SAFETY: It only reads the thread's own pointer.
        BUSY.store(unsafe { pthread_self() } as u64, Ordering::SeqCst);
        while SENT.load(Ordering::SeqCst) == 0 {
            std::hint::spin_loop();
        }
        work();
    });
    while BUSY.load(Ordering::SeqCst) == 0 {
        thread::yield_now();
    }
    // SAFETY: The thread runs until `SENT` changes.
    let result = unsafe { pthread_kill(BUSY.load(Ordering::SeqCst) as usize, USER) };
    assert_eq!(result, 0);
    prepare();
    SENT.store(1, Ordering::SeqCst);
    worker.join().unwrap();
}

fn signal_before_sleep() {
    let before = HANDLED.load(Ordering::SeqCst);
    let start = Instant::now();
    signal_busy_thread(
        || {},
        move || {
            // No other call may come first, because it could end with the
            // signal.
            if HANDLED.load(Ordering::SeqCst) == before {
                // SAFETY: It points to a time.
                unsafe { nanosleep(&[20, 0], std::ptr::null_mut()) };
            }
            assert_eq!(HANDLED.load(Ordering::SeqCst), before + 1);
            assert!(start.elapsed() < Duration::from_secs(10));
        },
    );
}

fn ignored_signal() {
    const IGNORE: usize = 1;
    let expected = std::process::id();
    signal_busy_thread(
        || {
            // SAFETY: Nothing runs for this signal any more.
            unsafe { signal(USER, IGNORE) };
        },
        move || assert_eq!(std::process::id(), expected),
    );
    take_signals(true);
}

fn wait_goes_on() {
    const FUTEX: i64 = 202;
    const WAIT: i32 = 128;
    const WAKE: i32 = 129;
    static VALUE: AtomicU64 = AtomicU64::new(0);
    static THREAD: AtomicU64 = AtomicU64::new(0);
    take_signals(true);
    let before = HANDLED.load(Ordering::SeqCst);
    let worker = thread::spawn(|| {
        // SAFETY: It only reads the thread's own pointer.
        THREAD.store(unsafe { pthread_self() } as u64, Ordering::SeqCst);
        // SAFETY: The value lives forever, and no time is given.
        let result = unsafe { syscall(FUTEX, VALUE.as_ptr(), WAIT, 0, 0_usize) };
        assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
    });
    while THREAD.load(Ordering::SeqCst) == 0 {
        thread::yield_now();
    }
    // It waits by now, or gets the signal a little early.
    thread::sleep(Duration::from_millis(50));
    let thread = THREAD.load(Ordering::SeqCst) as usize;
    // SAFETY: The thread runs until it is woken below.
    assert_eq!(unsafe { pthread_kill(thread, USER) }, 0);
    while HANDLED.load(Ordering::SeqCst) == before {
        thread::yield_now();
    }
    while !worker.is_finished() {
        // SAFETY: The value lives forever.
        unsafe { syscall(FUTEX, VALUE.as_ptr(), WAKE, 1) };
        thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap();
}

fn growing_memory() {
    const PAGE: usize = 4096;
    const PAGES: usize = 5000;
    const MAY_MOVE: i32 = 1;
    // SAFETY: The memory belongs to this function alone. Each page is
    // written after it was added.
    unsafe {
        let mut start = mmap(0, PAGE, 3, 0x22, -1, 0);
        for page in 0..PAGES {
            if page > 0 {
                start = mremap(start, page * PAGE, (page + 1) * PAGE, MAY_MOVE);
            }
            assert!(start as isize > 0, "page {page}");
            let at = std::ptr::with_exposed_provenance_mut::<usize>(start + page * PAGE);
            assert_eq!(at.read_volatile(), 0);
            at.write_volatile(page);
        }
        for page in 0..PAGES {
            let at = std::ptr::with_exposed_provenance::<usize>(start + page * PAGE);
            assert_eq!(at.read_volatile(), page);
        }
        assert_eq!(munmap(start, PAGES * PAGE), 0);
    }
}

fn write_only_memory() {
    const PAGE: usize = 4096;
    // SAFETY: Nobody else uses the memory.
    unsafe {
        let start = mmap(0, PAGE, 2, 0x22, -1, 0);
        let at = std::ptr::with_exposed_provenance::<u8>(start);
        assert_eq!(at.read_volatile(), 0);
        assert_eq!(munmap(start, PAGE), 0);
    }
}

fn refused_writev() {
    const PAGE: usize = 4096;
    const WRITEV: i64 = 20;
    const NO_ACCESS: Option<i32> = Some(14);
    let text = "this must not appear\n";
    // SAFETY: Nobody else uses the memory. Only the first vector is there.
    let result = unsafe {
        let start = mmap(0, 2 * PAGE, 3, 0x22, -1, 0);
        assert_eq!(munmap(start + PAGE, PAGE), 0);
        let vector = std::ptr::with_exposed_provenance_mut::<[usize; 2]>(start + PAGE - 16);
        vector.write([text.as_ptr().addr(), text.len()]);
        let result = syscall(WRITEV, 1, vector, 2);
        let error = std::io::Error::last_os_error();
        assert_eq!(munmap(start, PAGE), 0);
        (result, error.raw_os_error())
    };
    assert_eq!(result, (-1, NO_ACCESS));
}

fn sleeping_is_free() {
    let used = |clock| {
        let mut time = [0; 2];
        // SAFETY: It points to a time.
        assert_eq!(unsafe { clock_gettime(clock, &mut time) }, 0);
        Duration::new(time[0] as u64, time[1] as u32)
    };
    // The program's clock and the thread's.
    for clock in [2, 3] {
        let before = used(clock);
        thread::sleep(Duration::from_millis(200));
        let used = used(clock) - before;
        assert!(used < Duration::from_millis(100), "clock {clock}: {used:?}");
    }
}

fn own_values() {
    static DROPPED: AtomicU64 = AtomicU64::new(0);
    struct Mine(u64);
    impl Drop for Mine {
        fn drop(&mut self) {
            DROPPED.fetch_add(self.0, Ordering::Relaxed);
        }
    }
    thread_local!(static MINE: std::cell::RefCell<Mine> = const { std::cell::RefCell::new(Mine(0)) });
    let threads: Vec<_> = (1..=4)
        .map(|index| {
            thread::spawn(move || {
                for _ in 0..100 {
                    MINE.with_borrow_mut(|mine| mine.0 += index);
                    thread::yield_now();
                }
                MINE.with_borrow(|mine| assert_eq!(mine.0, index * 100));
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(DROPPED.load(Ordering::Relaxed), 1000);
}

fn a_panic_can_be_caught() {
    let mut value = 0;
    let result = catch_unwind(AssertUnwindSafe(|| {
        value = 1;
        if value == 1 {
            panic!("on purpose");
        }
        value = 2;
    }));
    assert_eq!(value, 1);
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"on purpose")
    );
    let ended = thread::spawn(|| panic!("in a thread")).join();
    assert!(ended.is_err());
}

fn floating_point_survives() {
    let threads: Vec<_> = (1..=6)
        .map(|index| {
            thread::spawn(move || {
                let mut sum = 0.0_f64;
                for step in 1..=200_000 {
                    sum += f64::from(index) / f64::from(step);
                    if step % 5000 == 0 {
                        thread::sleep(Duration::from_micros(50));
                    }
                }
                sum / f64::from(index)
            })
        })
        .collect();
    for thread in threads {
        let sum = thread.join().unwrap();
        assert!((sum - 12.783_290_310_429).abs() < 1e-6, "{sum}");
    }
}
