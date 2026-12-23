//! The kernel as a state machine.
//!
//! The image reports what happened on a CPU with [`Kernel::event`] and asks
//! what to do next with [`Kernel::next`]. One event runs at a time across
//! all CPUs. Everything a program can cause goes through these two calls,
//! so the host tests can drive the same code with simulated CPUs.
//!
//! | Module | Decides |
//! | --- | --- |
//! | `slots` | Which object a name refers to |
//! | `budgets` | Who pays, and what ends together |
//! | `handles` | What a program can name |
//! | `spaces` | What a program can reach |
//! | `channels` | Who hears a message and who may answer |
//! | `schedule` | Which thread runs |
//! | `calls` | What each call checks before it acts |
//! | `registers` | What a supervisor may see and set in a thread |
//! | `start` | What the first program receives |

mod budgets;
mod calls;
mod channels;
mod handles;
mod registers;
mod schedule;
mod slots;
mod spaces;
mod start;
#[cfg(test)]
mod tests;

use crate::context;
use crate::frames::{Frame, Pool};
use crate::hardware::Hardware;
use kest_abi::{Kind, Message, SHARES};
use slots::{Index, List, NONE, Node, Ref, Role, Slots};
pub use slots::{MAX_SLOTS, Slot};

/// CPUs the kernel can track.
pub const CPUS: usize = 32;
/// Interrupt lines a program can claim.
pub const LINES: usize = 24;
/// Interrupts that devices raise by writing to memory.
pub const MESSAGES: usize = 64;
/// Lines come first, then messages.
pub const SOURCES: usize = LINES + MESSAGES;
/// How long one share of the CPU lasts. If all of them are used, everyone
/// has had a turn after 20 ms.
pub const SHARE_TIME: u64 = 20_000;
/// How long one thread runs before another of the same turn goes on.
pub const SLICE: u64 = 5_000_000;
/// How many pages one event clears at most. Every other CPU that needs the
/// kernel waits for that long. The simulator interrupts smaller steps.
pub const STEP: u64 = if cfg!(test) { 4 } else { 64 };
/// How long a thread that was just woken waits for the CPU that woke it,
/// before an idle CPU takes it. The thread that woke it usually stops soon to
/// wait for an answer, and moving to another CPU takes longer than a call and
/// its answer.
pub const PATIENCE: u64 = 20_000;

/// Frames, objects and CPU time that were set aside from a parent. Nobody else
/// can use them, so a charge that is within the limit always succeeds.
pub struct Budget {
    frame_limit: u64,
    frames: u64,
    object_limit: u64,
    objects: u64,
    /// Nanoseconds that its threads have run, and those of its children that
    /// have ended.
    cpu_time: u64,
    /// Shares of the CPU, and how many of them children have.
    share: u64,
    given: u64,
    /// The budget on whose turns its threads run: this one if it has a share.
    /// It lives at least as long, because this one is taken from it.
    runs_on: Index,
    /// The lap in which this budget last began a turn, and what is left of
    /// that turn.
    lap: u64,
    left: u64,
    /// Every slot charged here.
    owned: List,
    /// Threads that run on its turns.
    runnable: List,
}

/// An address space and the handles valid in it.
pub struct Space {
    root: Frame,
    /// Page tables, including the root.
    tables: u64,
    handles: List,
    mappings: List,
    threads: List,
    /// Threads waiting for an answer from this space.
    owed: List,
    supervisor: Ref,
    supervisor_badge: u64,
    /// Its calls go to the supervisor instead of the kernel.
    foreign: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Ready,
    Running(usize),
    Receiving(Index),
    Sending(Index),
    /// Waiting for an answer from a space.
    Awaiting(Index),
}

/// A message its sender holds until it is delivered.
#[derive(Clone, Copy)]
struct Outgoing {
    kind: Message,
    badge: u64,
    handle: u64,
    words: [u64; 4],
}

impl Outgoing {
    /// Whether the thread stopped where it was, and only a supervisor can
    /// let it go on.
    fn stopped(&self) -> bool {
        matches!(self.kind, Message::Fault | Message::Foreign)
    }
}

pub struct Thread {
    space: Index,
    /// Tells the supervisor which thread stopped.
    badge: u64,
    context: Frame,
    state: State,
    outgoing: Outgoing,
    /// When a receive gives up. Only meaningful while on the timer list.
    deadline: u64,
    timed: bool,
    /// The budget whose turn an interrupt took this thread from, and what it
    /// had left of its slice.
    turn: Ref,
    slice: u64,
    /// The memory that its last call is still creating. This reference keeps
    /// the memory from being freed meanwhile.
    making: Ref,
}

/// Callers and signals on one side, receivers on the other. At most one
/// side ever waits.
#[derive(Default)]
pub struct Channel {
    callers: List,
    receivers: List,
    signals: u64,
    /// Whether the last message was a signal. Then a caller goes next.
    signalled: bool,
}

#[derive(Clone, Copy)]
enum Backing {
    /// Frames from the pool, found through `depth` levels of index frames.
    Pool { root: Frame, depth: u32 },
    /// A fixed physical range the pool never owned.
    Fixed { first: Frame, device: bool },
}

pub struct Memory {
    pages: u64,
    /// How many pages have been cleared. Programs get a handle only when all
    /// of them have been, because the others may hold data of another program.
    ready: u64,
    backing: Backing,
    mappings: List,
    /// How many mappings can write and how many can execute. One of the
    /// two is always zero.
    writable: u32,
    executable: u32,
}

pub struct Mapping {
    space: Index,
    memory: Index,
    address: u64,
    pages: u64,
    access: u64,
}

#[derive(Clone, Copy)]
pub struct Handle {
    space: Index,
    object: Ref,
    rights: u64,
    badge: u64,
}

pub enum Device {
    Machine,
    Ports { base: u16, count: u32 },
    Interrupt { line: u32, channel: Ref, bits: u64 },
}

#[derive(Clone, Copy, Default)]
struct Cpu {
    current: Index,
    /// A thread that should run next if time remains in this turn.
    hint: Ref,
    /// Whether that thread goes on with this turn instead of its own.
    lent: bool,
    /// Until when an idle CPU leaves that thread to this one.
    patience: u64,
    /// The budget whose turn it is, and when that turn ends. The thread
    /// makes room for others of that turn at the end of its slice.
    turn: Ref,
    turn_end: u64,
    slice_end: u64,
    /// When the current thread was last given the CPU.
    since: u64,
    idle: bool,
}

/// What happened on a CPU.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// The CPU entered the kernel for the first time, was woken or its
    /// timer expired.
    Tick,
    /// The running thread executed `syscall`.
    Call,
    /// The running thread caused an exception.
    Fault {
        vector: u64,
        address: u64,
        error: u64,
    },
    /// An interrupt line fired, or a message after the last line.
    Line(u32),
}

/// What a CPU should do now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Next {
    /// Run a thread until something happens or the deadline passes.
    Run {
        context: Frame,
        root: Frame,
        deadline: u64,
    },
    /// Wait for an interrupt or the deadline.
    Idle { deadline: u64 },
    /// Nothing will ever run again.
    Stop { code: u64 },
}

pub struct Kernel<'a, H> {
    pub hardware: H,
    slots: Slots<'a>,
    pool: Pool<'a>,
    /// Supplies the upper half of every space.
    kernel_root: Frame,
    root_budget: Index,
    /// Budgets with runnable threads, in the order they get the CPU.
    ring: List,
    /// How often everyone in the ring has had a turn.
    lap: u64,
    timers: List,
    /// Objects that nothing refers to any more.
    doomed: List,
    threads: u64,
    lines: [Index; SOURCES],
    cpus: [Cpu; CPUS],
    /// The CPU whose event is being handled.
    cpu: usize,
    /// Every CPU has stopped using the page tables of programs until this
    /// event ends, so they need not be asked again.
    quiet: bool,
    /// Threads that wake up now were waiting for an interrupt or a deadline,
    /// and not for a program.
    interrupting: bool,
    stopped: Option<u64>,
}

/// Apply a list operation to a list stored inside a slot.
macro_rules! on_list {
    ($slots:expr, $get:ident($index:expr).$field:ident, $operation:ident($($argument:expr),*)) => {{
        let owner = $index;
        let mut list = $slots.$get(owner).$field;
        let result = $slots.$operation(&mut list, $($argument),*);
        paste_mut!($slots, $get, owner).$field = list;
        result
    }};
}
macro_rules! paste_mut {
    ($slots:expr, budget, $index:expr) => {
        $slots.budget_mut($index)
    };
    ($slots:expr, space, $index:expr) => {
        $slots.space_mut($index)
    };
    ($slots:expr, channel, $index:expr) => {
        $slots.channel_mut($index)
    };
    ($slots:expr, memory, $index:expr) => {
        $slots.memory_mut($index)
    };
}
use {on_list, paste_mut};

impl<'a, H: Hardware> Kernel<'a, H> {
    /// Take over every free frame of `pool`. Entries of `kernel_root` in
    /// the upper half must never change again.
    pub fn new(hardware: H, slots: &'a mut [Slot], pool: Pool<'a>, kernel_root: Frame) -> Self {
        let mut slots = Slots::new(slots);
        let budget = Budget {
            frame_limit: pool.free(),
            frames: 0,
            object_limit: slots.capacity() as u64 - 1,
            objects: 0,
            cpu_time: 0,
            share: SHARES,
            given: 0,
            runs_on: NONE,
            lap: 0,
            left: 0,
            owned: List::default(),
            runnable: List::default(),
        };
        let root_budget = slots.insert(Node::Budget(budget), NONE);
        slots.budget_mut(root_budget).runs_on = root_budget;
        Self {
            hardware,
            slots,
            pool,
            kernel_root,
            root_budget,
            ring: List::default(),
            lap: 0,
            timers: List::default(),
            doomed: List::default(),
            threads: 0,
            lines: [NONE; SOURCES],
            cpus: [Cpu::default(); CPUS],
            cpu: 0,
            quiet: false,
            interrupting: false,
            stopped: None,
        }
    }

    /// Account for whatever ended the last [`Next`] on this CPU.
    pub fn event(&mut self, cpu: usize, event: Event) {
        self.begin(cpu);
        self.charge_time(cpu);
        let current = self.cpus[cpu].current;
        match event {
            Event::Line(line) => {
                if current != NONE {
                    self.pause(current, self.hardware.now());
                }
                self.interrupting = true;
                self.interrupt(line);
                self.interrupting = false;
            }
            // Another CPU may have ended this thread while it was entering
            // the kernel. Its request ends with it.
            _ if current == NONE => {}
            Event::Tick => {}
            Event::Call => self.call(current),
            Event::Fault {
                vector,
                address,
                error,
            } => {
                let context = self.slots.thread(current).context;
                let instruction = self.hardware.load(context, context::RIP);
                self.report(
                    current,
                    Message::Fault,
                    [vector, address, instruction, error],
                );
            }
        }
        self.reap();
    }

    fn begin(&mut self, cpu: usize) {
        self.cpu = cpu;
        self.quiet = false;
        self.cpus[cpu].idle = false;
    }

    /// End everything and count what was not given back. Used when the
    /// machine stops. Zero means that every frame and object is free.
    pub fn finish(&mut self) -> (u64, u64) {
        self.begin(self.cpu);
        // The first program may have ended the whole machine itself.
        if !matches!(self.slots[self.root_budget].node, Node::Free) {
            self.destroy(self.root_budget);
        }
        self.reap();
        (
            self.pool.managed() - self.pool.free(),
            self.slots.capacity() as u64 - self.free_slots(),
        )
    }

    fn free_slots(&self) -> u64 {
        (1..=self.slots.capacity() as Index)
            .filter(|&index| matches!(self.slots[index].node, Node::Free))
            .count() as u64
    }

    fn quiesce(&mut self) {
        if !self.quiet {
            self.hardware.quiesce();
            self.quiet = true;
        }
    }

    fn register(&self, thread: Index, register: usize) -> u64 {
        self.hardware
            .load(self.slots.thread(thread).context, register)
    }

    fn set_register(&mut self, thread: Index, register: usize, value: u64) {
        let context = self.slots.thread(thread).context;
        self.hardware.store(context, register, value);
    }

    fn kind(&self, index: Index) -> Option<Kind> {
        Some(match &self.slots[index].node {
            Node::Budget(_) => Kind::Budget,
            Node::Space(_) => Kind::Space,
            Node::Thread(_) => Kind::Thread,
            Node::Channel(_) => Kind::Channel,
            Node::Memory(_) => Kind::Memory,
            Node::Device(Device::Machine) => Kind::Machine,
            Node::Device(Device::Ports { .. }) => Kind::Ports,
            Node::Device(Device::Interrupt { .. }) => Kind::Interrupt,
            Node::Free | Node::Mapping(_) | Node::Handle(_) => return None,
        })
    }
}
