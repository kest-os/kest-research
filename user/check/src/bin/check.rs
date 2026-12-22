//! Checks the kernel's promises from inside a program.
//!
//! The simulator covers the kernel's decisions. This covers what only a
//! real CPU can show: that protection is enforced, that registers survive
//! interruption and that time passes. Each check prints one line. The exit
//! code is the number of failures.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};
use kest::bundle;
use kest::console::NAME;
use kest::launch::Launch;
use kest::map::Mapping;
use kest::object::{Budget, Channel, Memory, Message, Space, sleep};
use kest::{Error, FOREVER, PAGE, Result, now, println, rights, startup};

kest::main!(main);

type Check = fn(&World) -> core::result::Result<(), Failure>;

const CHECKS: &[(&str, Check)] = &[
    ("forbidden-actions-fault", forbidden_actions_fault),
    ("strange-state-is-harmless", strange_state_is_harmless),
    ("memory-is-cleared-before-reuse", memory_is_cleared),
    ("a-limit-holds-at-the-last-frame", a_limit_holds),
    ("shared-memory-is-shared", shared_memory),
    ("a-revoked-mapping-is-gone", a_revoked_mapping_is_gone),
    ("registers-survive-interruption", registers_survive),
    (
        "a-busy-program-can-be-stopped",
        a_busy_program_can_be_stopped,
    ),
    ("a-lost-call-is-reported", a_lost_call_is_reported),
    ("sleep-lasts-as-long-as-asked", sleep_lasts),
    ("a-thread-has-its-own-pointer", a_thread_has_its_own_pointer),
    ("everything-is-returned", everything_is_returned),
];

/// Why a check failed, and a number that helps to find out more.
struct Failure(&'static str, u64);

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self("a call was refused", error as u64)
    }
}

fn ensure(condition: bool, reason: &'static str, detail: u64) -> core::result::Result<(), Failure> {
    if condition {
        Ok(())
    } else {
        Err(Failure(reason, detail))
    }
}

struct World {
    space: Space,
    budget: Budget,
    probe: &'static [u8],
}

fn main() -> u64 {
    let space = startup::space();
    let memory = Memory::from_raw(startup::require("bundle"));
    // SAFETY: This name is only ever given to the bundle.
    let Ok(files) = (unsafe { kest::map::immutable(&space, memory) }) else {
        return 1;
    };
    let Some(probe) = bundle::files(files).find(|file| file.name == "probe") else {
        println!("check: the bundle has no probe");
        return 1;
    };
    let world = World {
        space,
        budget: startup::budget(),
        probe: probe.bytes,
    };
    let mut failed = 0;
    for (name, check) in CHECKS {
        match check(&world) {
            Ok(()) => println!("check {name} ok"),
            Err(Failure(reason, detail)) => {
                println!("check {name} failed: {reason} ({detail:#x})");
                failed += 1;
            }
        }
    }
    measure(&world);
    println!(
        "checks passed={} failed={failed}",
        CHECKS.len() as u64 - failed
    );
    failed
}

/// How a probe ended.
#[derive(Debug, Eq, PartialEq)]
enum End {
    Exit(u64),
    Fault {
        vector: u64,
        address: u64,
        error: u64,
    },
}

impl World {
    /// Run a probe in a budget of its own and wait for its end.
    fn probe(&self, action: &str) -> Result<End> {
        let budget = self.budget.create(256, 64)?;
        let events = self.budget.channel()?;
        self.launch(&budget, &events, action, None)?;
        let end = loop {
            match events.receive(FOREVER)? {
                Message::Exit { code, .. } => break End::Exit(code),
                Message::Fault {
                    vector,
                    address,
                    error,
                    ..
                } => {
                    break End::Fault {
                        vector,
                        address,
                        error,
                    };
                }
                _ => {}
            }
        };
        budget.destroy()?;
        Ok(end)
    }

    fn launch(
        &self,
        budget: &Budget,
        events: &Channel,
        action: &str,
        listen: Option<Channel>,
    ) -> Result<()> {
        let supervisor = events.client(1)?;
        let launch = Launch {
            space: &self.space,
            budget,
            supervisor: Some(&supervisor),
            arguments: action.as_bytes(),
        };
        let console = Channel::from_raw(startup::require(NAME));
        let output = console.duplicate(rights::CALL);
        // The console handle stays open for this program's own output.
        console.into_raw();
        let output = (NAME, output?.into_raw());
        match listen {
            Some(listen) => launch.start(self.probe, [output, ("listen", listen.into_raw())])?,
            None => launch.start(self.probe, [output])?,
        };
        Ok(())
    }
}

fn forbidden_actions_fault(world: &World) -> core::result::Result<(), Failure> {
    // Page-fault error bits: present, write, user, instruction fetch.
    const READ_ABSENT: u64 = 0b0_0100;
    const READ_PRESENT: u64 = 0b0_0101;
    const WRITE_PRESENT: u64 = 0b0_0111;
    const FETCH_PRESENT: u64 = 0b1_0101;
    let paging = [
        ("read-null", READ_ABSENT),
        ("read-kernel-image", READ_PRESENT),
        ("read-direct-map", READ_PRESENT),
        ("read-interrupt-controller", READ_PRESENT),
        ("read-below-stack", READ_ABSENT),
        ("write-code", WRITE_PRESENT),
        ("write-constant", WRITE_PRESENT),
        ("write-startup", WRITE_PRESENT),
        ("execute-data", FETCH_PRESENT),
        ("execute-stack", FETCH_PRESENT),
    ];
    for (action, expected) in paging {
        match world.probe(action)? {
            End::Fault {
                vector: 14, error, ..
            } => ensure(error == expected, action, error)?,
            End::Fault { vector, .. } => return Err(Failure(action, vector)),
            End::Exit(code) => return Err(Failure(action, code)),
        }
    }
    for (action, expected) in [
        ("halt", 13),
        ("mask-interrupts", 13),
        ("port", 13),
        ("load-root", 13),
        ("software-interrupt", 13),
        ("kernel-selector", 13),
        ("invalid-instruction", 6),
        ("breakpoint", 3),
        ("divide", 0),
        ("single-step", 1),
    ] {
        match world.probe(action)? {
            End::Fault { vector, .. } => ensure(vector == expected, action, vector)?,
            End::Exit(code) => return Err(Failure(action, code)),
        }
    }
    Ok(())
}

fn strange_state_is_harmless(world: &World) -> core::result::Result<(), Failure> {
    ensure(
        world.probe("strange-flags")? == End::Exit(0),
        "flags changed",
        0,
    )?;
    ensure(
        world.probe("no-stack")? == End::Exit(5),
        "the stack mattered",
        0,
    )
}

fn memory_is_cleared(world: &World) -> core::result::Result<(), Failure> {
    const PAGES: u64 = 64;
    // The second budget can only be paid from what the first returned.
    for round in 0..3 {
        let budget = world.budget.create(PAGES + 1, 4)?;
        let memory = budget.memory(PAGES)?;
        let mapping = Mapping::new(&world.space, &memory, true)?;
        for offset in (0..mapping.len()).step_by(8) {
            let found: u64 = mapping.read(offset);
            ensure(found == 0, "old contents", found)?;
            mapping.write(offset, 0xa5a5_0000_u64 + round);
        }
    }
    Ok(())
}

fn a_limit_holds(world: &World) -> core::result::Result<(), Failure> {
    let budget = world.budget.create(3, 8)?;
    let one = budget.memory(1)?;
    ensure(
        matches!(budget.memory(2), Err(Error::Limit)),
        "two pages need an index frame as well",
        0,
    )?;
    let _two = budget.memory(1)?;
    let _three = budget.memory(1)?;
    ensure(
        matches!(budget.memory(1), Err(Error::Limit)),
        "went past the limit",
        0,
    )?;
    drop(one);
    budget.memory(1)?;
    Ok(())
}

fn shared_memory(world: &World) -> core::result::Result<(), Failure> {
    let memory = world.budget.memory(3)?;
    let writer = Mapping::new(&world.space, &memory, true)?;
    let reader = Mapping::new(&world.space, &memory, false)?;
    for page in 0..3 {
        let offset = page * PAGE as usize + 24;
        writer.write(offset, 0x1234_u64 + page as u64);
        let found: u64 = reader.read(offset);
        ensure(found == 0x1234 + page as u64, "another page", found)?;
    }
    Ok(())
}

fn a_revoked_mapping_is_gone(world: &World) -> core::result::Result<(), Failure> {
    const ADDRESS: u64 = 0x7000_0000;
    // Use a mapping, so that the CPU remembers it, and end its budget. The
    // same address must then be free for a new object.
    for value in 1..20 {
        let budget = world.budget.create(4, 4)?;
        let memory = budget.memory(1)?;
        world
            .space
            .map(&memory, ADDRESS, 0, 1, rights::READ | rights::WRITE)?;
        let pointer = core::ptr::with_exposed_provenance_mut::<u64>(ADDRESS as usize);
        // SAFETY: The page is mapped writable and nothing else uses it.
        let found = unsafe {
            let found = pointer.read_volatile();
            pointer.write_volatile(value);
            found
        };
        ensure(found == 0, "reached the old page", found)?;
        budget.destroy()?;
    }
    Ok(())
}

static ROUNDS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static DAMAGE: AtomicU64 = AtomicU64::new(0);

/// Keep distinct values in every register for as long as another thread
/// does the same, and count how often they were all still there.
extern "C" fn hold_registers(seed: u64) -> ! {
    let end = now() + 60_000_000;
    while now() < end {
        let damaged: u64;
        // SAFETY: Every register the block changes is declared. RBX and RBP
        // are restored before it ends.
        unsafe {
            asm!(
                "push rbx",
                "push rbp",
                "mov rbx, {seed}",
                "lea rbp, [rbx + 1]",
                "lea r8, [rbx + 2]",
                "lea r9, [rbx + 3]",
                "lea r10, [rbx + 4]",
                "lea r12, [rbx + 5]",
                "lea r15, [rbx + 6]",
                "movq xmm0, rbx",
                "movq xmm15, r15",
                "mov ecx, 200000",
                "2:",
                "dec ecx",
                "jnz 2b",
                "xor eax, eax",
                "movq rdx, xmm0",
                "sub rdx, rbx",
                "or rax, rdx",
                "movq rdx, xmm15",
                "sub rdx, r15",
                "or rax, rdx",
                "lea rdx, [rbx + 1]",
                "sub rdx, rbp",
                "or rax, rdx",
                "lea rdx, [rbx + 2]",
                "sub rdx, r8",
                "or rax, rdx",
                "lea rdx, [rbx + 3]",
                "sub rdx, r9",
                "or rax, rdx",
                "lea rdx, [rbx + 4]",
                "sub rdx, r10",
                "or rax, rdx",
                "lea rdx, [rbx + 5]",
                "sub rdx, r12",
                "or rax, rdx",
                "lea rdx, [rbx + 6]",
                "sub rdx, r15",
                "or rax, rdx",
                "pop rbp",
                "pop rbx",
                seed = in(reg) seed,
                out("rax") damaged, out("rcx") _, out("rdx") _,
                out("r8") _, out("r9") _, out("r10") _, out("r12") _, out("r15") _,
            );
        }
        DAMAGE.fetch_or(damaged, Ordering::Relaxed);
        ROUNDS[(seed >> 32) as usize - 1].fetch_add(1, Ordering::Relaxed);
    }
    kest::end_thread()
}

fn start_thread(world: &World, function: extern "C" fn(u64) -> !, argument: u64) -> Result<()> {
    let stack = world.budget.memory(4)?;
    let mapping = Mapping::new(&world.space, &stack, true)?;
    let end = mapping.end();
    // The stack must outlive the thread, which only ends with the check.
    core::mem::forget(mapping);
    // SAFETY: The function never returns, so the missing return address
    // only matters for alignment: a function expects RSP to be eight below
    // a 16-byte boundary.
    unsafe {
        world
            .space
            .start(function as *const () as u64, end - 8, argument)?
    };
    Ok(())
}

fn registers_survive(world: &World) -> core::result::Result<(), Failure> {
    start_thread(world, hold_registers, 1 << 32)?;
    start_thread(world, hold_registers, 2 << 32)?;
    let timer = world.budget.channel()?;
    sleep(&timer, 150_000_000);
    let rounds = ROUNDS.each_ref().map(|count| count.load(Ordering::Relaxed));
    ensure(
        rounds[0] > 0 && rounds[1] > 0,
        "a thread never ran",
        rounds[0],
    )?;
    let damage = DAMAGE.load(Ordering::Relaxed);
    ensure(damage == 0, "a register changed", damage)
}

fn a_busy_program_can_be_stopped(world: &World) -> core::result::Result<(), Failure> {
    let budget = world.budget.create(256, 64)?;
    let events = world.budget.channel()?;
    world.launch(&budget, &events, "spin", None)?;
    let start = now();
    sleep(&events, 30_000_000);
    let late = now() - start;
    ensure(late < 200_000_000, "the busy program kept the CPU", late)?;
    let time = budget.usage()?.cpu_time;
    ensure(time > 5_000_000, "the program did not run", time)?;
    budget.destroy()?;
    Ok(())
}

fn a_lost_call_is_reported(world: &World) -> core::result::Result<(), Failure> {
    let budget = world.budget.create(256, 64)?;
    let events = world.budget.channel()?;
    let service = world.budget.channel()?;
    let listen = service.duplicate(rights::RECEIVE)?;
    world.launch(&budget, &events, "serve", Some(listen))?;
    // The probe takes the call and ends. Its space goes with it.
    let answer = service.call([1, 2, 3, 4]);
    ensure(
        matches!(answer, Err(Error::Lost)),
        "no loss was reported",
        0,
    )
}

fn sleep_lasts(world: &World) -> core::result::Result<(), Failure> {
    let timer = world.budget.channel()?;
    for wait in [0, 1_000, 100_000, 5_000_000, 40_000_000] {
        let deadline = now() + wait;
        let result = timer.receive(deadline);
        let woke = now();
        ensure(matches!(result, Err(Error::TimedOut)), "no timeout", wait)?;
        ensure(
            woke >= deadline,
            "woke early",
            deadline - woke.min(deadline),
        )?;
        ensure(woke - deadline < 50_000_000, "woke late", woke - deadline)?;
    }
    Ok(())
}

static POINTERS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

extern "C" fn use_pointer(index: u64) -> ! {
    let value = [0x1111 * (index + 1)];
    let address = value.as_ptr().addr() as u64;
    let _ = kest::sys::call(kest::Call::ThreadPointer, [address, 0, 0, 0, 0, 0]);
    let end = now() + 30_000_000;
    let mut found = 0;
    while now() < end {
        // SAFETY: FS now points at `value`, which lives until the end.
        unsafe { asm!("mov {}, fs:[0]", out(reg) found, options(nostack, readonly)) };
        if found != value[0] {
            break;
        }
    }
    POINTERS[index as usize].store(found, Ordering::Relaxed);
    kest::end_thread()
}

fn a_thread_has_its_own_pointer(world: &World) -> core::result::Result<(), Failure> {
    start_thread(world, use_pointer, 0)?;
    start_thread(world, use_pointer, 1)?;
    let timer = world.budget.channel()?;
    sleep(&timer, 90_000_000);
    let found = POINTERS
        .each_ref()
        .map(|value| value.load(Ordering::Relaxed));
    ensure(
        found == [0x1111, 0x2222],
        "another thread's value",
        found[0],
    )
}

fn everything_is_returned(world: &World) -> core::result::Result<(), Failure> {
    // The first round leaves page tables that later rounds use again.
    world.probe("halt")?;
    let before = world.budget.usage()?;
    for action in ["read-null", "halt", "strange-flags"]
        .iter()
        .cycle()
        .take(30)
    {
        world.probe(action)?;
    }
    let after = world.budget.usage()?;
    // Each launch maps new addresses, which can add a page table or two.
    ensure(
        after.objects == before.objects,
        "objects",
        after.objects - before.objects,
    )?;
    let frames = after.frames - before.frames;
    ensure(frames <= 2, "frames", frames)
}

extern "C" fn answer(listen: u64) -> ! {
    let listen = Channel::from_raw(listen);
    while let Ok(Message::Call { token, words, .. }) = listen.receive(FOREVER) {
        let _ = token.reply(words);
    }
    kest::end_thread()
}

/// Not a check: how long common operations take on this machine.
fn measure(world: &World) {
    const TIMES: u64 = 2000;
    let start = now();
    for _ in 0..TIMES {
        kest::sys::yield_now();
    }
    let call = (now() - start) / TIMES;
    let Ok(service) = world.budget.channel() else {
        return;
    };
    let Ok(listen) = service.duplicate(rights::RECEIVE) else {
        return;
    };
    if start_thread(world, answer, listen.into_raw()).is_err() {
        return;
    }
    let start = now();
    for value in 0..TIMES {
        if service.call([value, 0, 0, 0]) != Ok([value, 0, 0, 0]) {
            println!("measure: wrong answer");
            return;
        }
    }
    let exchange = (now() - start) / TIMES;
    println!("measured yield={call} ns, call and answer={exchange} ns");
}
