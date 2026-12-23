//! Several CPUs do whatever programs could do, in any order.
//!
//! Set `KEST_SEED` to replay a failure and `KEST_EVENTS` to run for longer.

use super::audit::audit;
use super::machine::{self, Mode, TestKernel, enter, resume};
use crate::context::{ARGUMENTS, R10, R12, R13, RAX, RDI, RDX, RSI, WORDS};
use crate::kernel::slots::{Index, NONE, Node, Ref};
use crate::kernel::{Device, Event, LINES, Next, SLICE, SOURCES, State};
use kest_abi::{Call, Error, FOREVER, MESSAGE, Message, PAGE, rights};
use std::collections::HashMap;
use std::vec::Vec;

pub(super) struct Random(u64);

impl Random {
    /// Seeds that are close to each other give unrelated numbers.
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, limit: u64) -> u64 {
        (self.next() >> 16) % limit
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> Option<T> {
        (!items.is_empty()).then(|| items[self.below(items.len() as u64) as usize])
    }
}

/// What the simulation expects a waiting thread to find.
#[derive(Clone, Copy, Debug)]
enum Waiting {
    Call(u64),
    Receive,
    Memory,
}

#[derive(Debug)]
struct Sent {
    badge: u64,
    words: [u64; 4],
    /// Seen waiting for an answer, so some receiver has it.
    taken: bool,
    received: bool,
    answer: Option<[u64; 4]>,
}

struct World {
    kernel: TestKernel,
    random: Random,
    waiting: HashMap<(Index, u64), Waiting>,
    sent: HashMap<u64, Sent>,
    /// Reply tokens that some receiver has seen, spent or not.
    tokens: Vec<u64>,
    /// Handle values that have been seen anywhere.
    handles: Vec<u64>,
    /// The call each stopped CPU was making when it was stopped.
    pending: HashMap<usize, Event>,
    tally: HashMap<(u64, u64), u64>,
    delivered: u64,
    answered: u64,
    lost: u64,
}

const ADDRESSES: u64 = 24;

impl World {
    fn new(seed: u64, cpus: usize) -> Self {
        Self {
            kernel: machine::boot(cpus, 220, 160),
            random: Random::new(seed),
            waiting: HashMap::new(),
            sent: HashMap::new(),
            tokens: Vec::new(),
            handles: Vec::new(),
            pending: HashMap::new(),
            tally: HashMap::new(),
            delivered: 0,
            answered: 0,
            lost: 0,
        }
    }

    /// The first program sets up a few others that share channels, so that
    /// they have something to talk about.
    fn populate(&mut self) {
        resume(&mut self.kernel, 0);
        let init = self.kernel.cpus[0].current;
        let budget = self.kernel.register(init, RSI);
        let machine = self.kernel.register(init, RDX);
        let mut make = |call: Call, arguments: &[u64]| {
            assert_eq!(self.kernel.cpus[0].current, init);
            self.kernel.set_register(init, RAX, call as u64);
            for (index, place) in ARGUMENTS.into_iter().enumerate() {
                let value = arguments.get(index).copied().unwrap_or(0);
                self.kernel.set_register(init, place, value);
            }
            enter(&mut self.kernel, 0, Event::Call);
            assert_eq!(self.kernel.register(init, RAX), 0, "{call:?}");
            resume(&mut self.kernel, 0);
            self.kernel.register(init, RDI)
        };
        let channels = [0; 3].map(|_| make(Call::ChannelCreate, &[budget]));
        let spaces: Vec<u64> = (0..4)
            .map(|child| {
                let share = make(Call::BudgetCreate, &[budget, 40, 28, 100]);
                let supervisor = make(Call::Duplicate, &[channels[0], rights::ALL, 50 + child]);
                // The last one never reaches the kernel by itself.
                let foreign = u64::from(child == 3);
                let space = make(Call::SpaceCreate, &[share, supervisor, foreign]);
                for (object, rights, badge) in [
                    (share, rights::ALL, 0),
                    (space, rights::ALL, 0),
                    (channels[1], rights::ALL, 0),
                    (channels[2], rights::CALL | rights::DUPLICATE, 1 + child),
                    (machine, rights::ALL, 0),
                ] {
                    let copy = make(Call::Duplicate, &[object, rights, badge]);
                    make(Call::Grant, &[space, copy]);
                }
                space
            })
            .collect();
        for space in spaces {
            make(Call::ThreadCreate, &[space, 0x1000, 0x2000, 0]);
        }
    }

    fn name(&self, thread: Index) -> (Index, u64) {
        let Ref { index, generation } = self.kernel.slots.reference(thread);
        (index, generation)
    }

    /// Usually a handle of the right kind that this thread could use.
    fn handle(&mut self, thread: Index, wanted: impl Fn(&Node) -> bool, needed: u64) -> u64 {
        if self.random.chance(4) {
            let old = self.random.pick(&self.handles).unwrap_or(0);
            return if self.random.chance(50) {
                old
            } else {
                self.random.next()
            };
        }
        let slots = &self.kernel.slots;
        let space = slots.thread(thread).space;
        let found: Vec<u64> = slots
            .iter(
                slots.space(space).handles,
                crate::kernel::slots::Role::Member,
            )
            .filter(|&index| {
                let handle = slots.handle(index);
                handle.rights & needed == needed
                    && slots
                        .resolve(handle.object)
                        .is_some_and(|object| wanted(&slots[object].node))
            })
            .map(|index| self.kernel.handle_value(index))
            .collect();
        self.random.pick(&found).unwrap_or(0)
    }

    fn address(&mut self) -> u64 {
        // A few pages on both sides of a table boundary.
        let base = if self.random.chance(50) {
            0x5000_0000
        } else {
            0x7fff_ffff_e000 - 40 * PAGE
        };
        base + (self.random.below(ADDRESSES) + 500) * PAGE % (520 * PAGE)
    }

    fn access(&mut self) -> u64 {
        let choices = [
            rights::READ,
            rights::READ | rights::WRITE,
            rights::READ | rights::EXECUTE,
            rights::READ | rights::WRITE | rights::EXECUTE,
            0,
        ];
        self.random.pick(&choices).unwrap()
    }

    fn arguments(&mut self, thread: Index, call: Call) -> [u64; 6] {
        let any = |_: &Node| true;
        let budget = |node: &Node| matches!(node, Node::Budget(_));
        let space = |node: &Node| matches!(node, Node::Space(_));
        let channel = |node: &Node| matches!(node, Node::Channel(_));
        let memory = |node: &Node| matches!(node, Node::Memory(_));
        let machine = |node: &Node| matches!(node, Node::Device(Device::Machine));
        let ports = |node: &Node| matches!(node, Node::Device(Device::Ports { .. }));
        let interrupt = |node: &Node| matches!(node, Node::Device(Device::Interrupt { .. }));
        let id = self.random.next();
        match call {
            Call::ThreadPointer => [id % (2 * kest_abi::USER_END), 0, 0, 0, 0, 0],
            Call::Exit | Call::Yield | Call::Clock | Call::Shutdown => {
                [id, self.random.below(2), 0, 0, 0, 0]
            }
            Call::Close | Call::Inspect => [self.handle(thread, any, 0), 0, 0, 0, 0, 0],
            Call::Duplicate => {
                let rights = if self.random.chance(60) {
                    rights::ALL
                } else {
                    self.random.next() & rights::ALL
                };
                let badge = self.random.below(4);
                [
                    self.handle(thread, any, rights::DUPLICATE),
                    rights,
                    badge,
                    0,
                    0,
                    0,
                ]
            }
            Call::Destroy => {
                let wanted = |node: &Node| {
                    matches!(node, Node::Budget(_) | Node::Space(_) | Node::Thread(_))
                };
                [self.handle(thread, wanted, rights::DESTROY), 0, 0, 0, 0, 0]
            }
            Call::BudgetCreate => {
                let (frames, objects) = (self.random.below(70), self.random.below(60));
                [
                    self.handle(thread, budget, rights::USE),
                    frames,
                    objects,
                    self.random.below(3) * self.random.below(60),
                    0,
                    0,
                ]
            }
            Call::MemoryCreate => {
                let pages = if self.random.chance(95) {
                    self.random.below(14)
                } else {
                    self.random.next()
                };
                [self.handle(thread, budget, rights::USE), pages, 0, 0, 0, 0]
            }
            Call::SpaceCreate => {
                let supervisor = if self.random.chance(70) {
                    self.handle(thread, channel, rights::CALL)
                } else {
                    0
                };
                [
                    self.handle(thread, budget, rights::USE),
                    supervisor,
                    self.random.below(2),
                    0,
                    0,
                    0,
                ]
            }
            Call::Map => {
                let access = self.access();
                [
                    self.handle(thread, space, rights::USE),
                    self.handle(thread, memory, access),
                    self.address(),
                    self.random.below(3),
                    self.random.below(4),
                    access,
                ]
            }
            Call::Unmap => {
                let target = self.handle(thread, space, rights::USE);
                let mut address = self.address();
                // Usually aim at something that is there.
                let slots = &self.kernel.slots;
                let mapped: Vec<u64> = (1..=slots.capacity() as Index)
                    .filter_map(|i| match &slots[i].node {
                        Node::Mapping(mapping) => Some(mapping.address),
                        _ => None,
                    })
                    .collect();
                if self.random.chance(80) {
                    address = self.random.pick(&mapped).unwrap_or(address);
                }
                [target, address, 0, 0, 0, 0]
            }
            Call::Grant => [
                self.handle(thread, space, rights::USE),
                self.handle(thread, any, 0),
                0,
                0,
                0,
                0,
            ],
            Call::ThreadCreate => {
                let stack = if self.random.chance(95) {
                    0x2000
                } else {
                    self.random.next()
                };
                [
                    self.handle(thread, space, rights::USE),
                    0x1000,
                    stack,
                    0,
                    id,
                    0,
                ]
            }
            Call::ChannelCreate => [self.handle(thread, budget, rights::USE), 0, 0, 0, 0, 0],
            Call::Call => {
                let carried = if self.random.chance(40) {
                    self.handle(thread, any, 0)
                } else {
                    0
                };
                let to = self.handle(thread, channel, rights::CALL);
                [
                    to,
                    carried,
                    id,
                    self.random.next(),
                    self.random.next(),
                    self.random.next(),
                ]
            }
            Call::Receive => {
                let deadline = match self.random.below(12) {
                    0 => 0,
                    1..=10 => self.kernel.hardware.time + self.random.below(4 * SLICE),
                    _ => FOREVER,
                };
                [
                    self.handle(thread, channel, rights::RECEIVE),
                    deadline,
                    0,
                    0,
                    0,
                    0,
                ]
            }
            Call::Reply => {
                let token = self.token(thread);
                let carried = if self.random.chance(30) {
                    self.handle(thread, any, 0)
                } else {
                    0
                };
                let first = self.random.below(3);
                [
                    token,
                    carried,
                    first,
                    id,
                    self.random.next(),
                    self.random.next(),
                ]
            }
            Call::Signal => [
                self.handle(thread, channel, rights::SIGNAL),
                1 << (id % 64),
                0,
                0,
                0,
                0,
            ],
            Call::PortsCreate => [self.handle(thread, machine, rights::USE), 0x3f8, 8, 0, 0, 0],
            Call::PortRead | Call::PortWrite => {
                [self.handle(thread, ports, 0), id % 9, 1, id, 0, 0]
            }
            Call::InterruptCreate => {
                let line = if self.random.chance(50) {
                    MESSAGE
                } else {
                    self.random.below(LINES as u64 + 1)
                };
                let to = self.handle(thread, channel, rights::SIGNAL);
                [self.handle(thread, machine, rights::USE), line, to, 1, 0, 0]
            }
            Call::InterruptAcknowledge => {
                [self.handle(thread, interrupt, rights::USE), 0, 0, 0, 0, 0]
            }
            Call::MemoryAddress => {
                let access = rights::READ | rights::WRITE;
                let target = self.handle(thread, memory, access);
                let page = self.random.below(4);
                [
                    self.handle(thread, machine, rights::USE),
                    target,
                    page,
                    0,
                    0,
                    0,
                ]
            }
            Call::MemoryCopy => {
                let to = self.handle(thread, memory, rights::WRITE);
                let from = self.handle(thread, memory, rights::READ);
                let mut offset = || self.random.below(3 * PAGE);
                let (a, b, bytes) = (offset(), offset(), offset());
                [to, a, from, b, bytes, 0]
            }
            Call::RegistersRead | Call::RegistersWrite => {
                let token = self.token(thread);
                let memory = self.handle(thread, memory, rights::READ | rights::WRITE);
                let offset = self.random.below(2 * PAGE / 8) * 8 + self.random.below(20) / 19;
                [token, memory, offset, 0, 0, 0]
            }
            Call::DeviceMemoryCreate => {
                let physical = (0xf_fff8 + self.random.below(16)) * PAGE;
                [
                    self.handle(thread, machine, rights::USE),
                    physical,
                    1 + self.random.below(3),
                    0,
                    0,
                    0,
                ]
            }
        }
    }

    /// Usually one that this thread's space can use, or one of the newest.
    /// Old ones must be refused.
    fn token(&mut self, thread: Index) -> u64 {
        let slots = &self.kernel.slots;
        let owed = slots.space(slots.thread(thread).space).owed;
        let owed: Vec<u64> = slots
            .iter(owed, crate::kernel::slots::Role::Queue)
            // Calls are followed from the thread that received them.
            .filter(|&index| slots.thread(index).outgoing.stopped())
            .map(|index| crate::kernel::slots::pack(index, slots[index].sequence))
            .collect();
        if self.random.chance(50)
            && let Some(token) = self.random.pick(&owed)
        {
            return token;
        }
        let recent = self.tokens.len().saturating_sub(6);
        let token = if self.random.chance(85) {
            self.random.pick(&self.tokens[recent..])
        } else {
            self.random.pick(&self.tokens)
        };
        token.unwrap_or_else(|| self.random.next())
    }

    fn choose(&mut self) -> Call {
        loop {
            let call = Call::ALL[self.random.below(Call::ALL.len() as u64) as usize];
            // Let populations grow, and keep the machine running.
            let rarely = match call {
                Call::Shutdown => 0,
                Call::Destroy => 8,
                Call::Call => 25,
                Call::Exit => 3,
                Call::Close => 30,
                Call::Inspect | Call::Clock | Call::Yield | Call::ThreadPointer => 20,
                Call::PortsCreate => 60,
                _ => 100,
            };
            if self.random.chance(rarely) {
                return call;
            }
        }
    }

    /// Everything that a refused call must leave alone.
    fn ledger(&self) -> Vec<(Index, [u64; 5])> {
        let slots = &self.kernel.slots;
        (1..=slots.capacity() as Index)
            .filter_map(|index| match &slots[index].node {
                Node::Budget(b) => Some((
                    index,
                    [b.frame_limit, b.frames, b.object_limit, b.objects, b.given],
                )),
                Node::Free => None,
                _ => Some((index, [slots[index].references.into(), 0, 0, 0, 0])),
            })
            .collect()
    }

    /// The running thread makes a call.
    fn call(&mut self, cpu: usize, thread: Index) {
        let mut call = self.choose();
        // A program that has taken a call usually answers it.
        let owes = self
            .kernel
            .slots
            .space(self.kernel.slots.thread(thread).space)
            .owed;
        if owes.first != NONE && self.random.chance(25) {
            call = match self.random.below(4) {
                0 => Call::RegistersRead,
                1 => Call::RegistersWrite,
                _ => Call::Reply,
            };
        } else if self.random.chance(25) {
            // Too many callers and nobody is left to listen.
            call = if self.random.chance(20) {
                Call::Call
            } else {
                Call::Receive
            };
        }
        let arguments = self.arguments(thread, call);
        self.kernel.set_register(thread, RAX, call as u64);
        for (register, value) in ARGUMENTS.into_iter().zip(arguments) {
            self.kernel.set_register(thread, register, value);
        }
        self.submit(cpu, thread, call, arguments);
    }

    /// Follow one call into the kernel and check what came of it.
    fn submit(&mut self, cpu: usize, thread: Index, call: Call, arguments: [u64; 6]) {
        let slots = &self.kernel.slots;
        if slots.space(slots.thread(thread).space).foreign {
            // The kernel must not act on this itself.
            let before = self.ledger();
            enter(&mut self.kernel, cpu, Event::Call);
            self.collect(cpu);
            // At most the thread itself is gone, for want of a supervisor.
            let after = self.ledger();
            assert!(after.len() <= before.len(), "a foreign call made something");
            return;
        }
        let name = self.name(thread);
        let before = self.ledger();
        let badge = self
            .kernel
            .find_handle(self.kernel.slots.thread(thread).space, arguments[0]);
        let badge = badge.map_or(0, |index| self.kernel.slots.handle(index).badge);
        let waiting = match call {
            Call::Call => {
                let words = [arguments[2], arguments[3], arguments[4], arguments[5]];
                let sent = Sent {
                    badge,
                    words,
                    taken: false,
                    received: false,
                    answer: None,
                };
                self.sent.insert(arguments[2], sent);
                Some(Waiting::Call(arguments[2]))
            }
            Call::Receive => Some(Waiting::Receive),
            Call::MemoryCreate => Some(Waiting::Memory),
            _ => None,
        };
        if let Some(waiting) = waiting {
            self.waiting.insert(name, waiting);
        }
        // Record an answer before the caller can see it.
        let answered = (call == Call::Reply).then(|| {
            let caller = crate::kernel::slots::unpack(arguments[0]);
            self.kernel
                .slots
                .get(caller)
                .map(|slot| matches!(&slot.node, Node::Thread(_)))?;
            let key = self.kernel.slots.reference(caller);
            Some((key.index, key.generation))
        });
        enter(&mut self.kernel, cpu, Event::Call);
        self.collect(cpu);

        let running = self.kernel.cpus[cpu].current == thread && self.name(thread) == name;
        if !running {
            return;
        }
        if self.kernel.slots.thread(thread).making != Ref::default() {
            // Others may do as they like before it is finished.
            return;
        }
        let status = self.kernel.register(thread, RAX);
        *self.tally.entry((call as u64, status)).or_default() += 1;
        if status != 0 {
            assert!(Error::from_raw(status).is_some());
            assert_eq!(
                self.ledger(),
                before,
                "{call:?} was refused but changed something"
            );
            self.waiting.remove(&name);
            return;
        }
        if let Some(Some(caller)) = answered
            && let Some(Waiting::Call(id)) = self.waiting.get(&caller).copied()
        {
            let words = [arguments[2], arguments[3], arguments[4], arguments[5]];
            let sent = self.sent.get_mut(&id).unwrap();
            assert!(sent.taken && sent.answer.is_none(), "answered twice");
            sent.answer = Some(words);
        }
        let value = self.kernel.register(thread, RDI);
        self.handles.push(value);
    }

    /// CPUs that the kernel stopped still owe it their event.
    fn collect(&mut self, active: usize) {
        for cpu in 0..self.kernel.hardware.cpus.len() {
            if cpu != active
                && self.kernel.hardware.cpus[cpu].mode == Mode::Kernel
                && !self.pending.contains_key(&cpu)
                && self.kernel.cpus[cpu].current != NONE
            {
                let event = if self.kernel.hardware.in_flight.contains_key(&cpu) {
                    Event::Call
                } else {
                    Event::Tick
                };
                self.pending.insert(cpu, event);
            }
        }
    }

    /// A thread is about to continue. Whatever it waited for must have an
    /// outcome that fits what really happened.
    fn arrive(&mut self, thread: Index) {
        let name = self.name(thread);
        let Some(waiting) = self.waiting.remove(&name) else {
            return;
        };
        let status = self.kernel.register(thread, RAX);
        let words = WORDS.map(|register| self.kernel.register(thread, register));
        match waiting {
            Waiting::Call(id) => {
                let sent = self.sent.remove(&id).unwrap();
                match Error::from_raw(status) {
                    None => {
                        assert_eq!(status, 0);
                        assert_eq!(sent.answer, Some(words), "not the answer that was given");
                        self.answered += 1;
                    }
                    Some(Error::Lost) => {
                        assert!(sent.taken && sent.answer.is_none());
                        self.lost += 1;
                    }
                    Some(Error::Gone | Error::Limit | Error::BadHandle) => {
                        assert!(!sent.taken, "a delivered call was reported as undelivered");
                    }
                    Some(other) => panic!("a call cannot end with {other:?}"),
                }
            }
            Waiting::Receive => match Error::from_raw(status) {
                None if self.kernel.register(thread, R13) == Message::Call as u64 => {
                    let sent = self.sent.get_mut(&words[0]).expect("nobody sent this");
                    assert!(sent.taken && !sent.received, "delivered twice");
                    assert_eq!(sent.words, words);
                    assert_eq!(sent.badge, self.kernel.register(thread, RDI));
                    sent.received = true;
                    self.delivered += 1;
                    self.tokens.push(self.kernel.register(thread, R12));
                    self.handles.push(self.kernel.register(thread, RSI));
                }
                None if self.kernel.register(thread, R13) == Message::Fault as u64 => {
                    assert_eq!(self.kernel.register(thread, RDX), 14);
                    assert_eq!(self.kernel.register(thread, R10), 0xbad0);
                    self.tokens.push(self.kernel.register(thread, R12));
                }
                None if self.kernel.register(thread, R13) == Message::Foreign as u64 => {
                    assert!(Call::from_raw(words[0]).is_some(), "{words:x?}");
                    self.tokens.push(self.kernel.register(thread, R12));
                }
                None | Some(Error::TimedOut | Error::Gone) => {}
                Some(other) => panic!("a receive cannot end with {other:?}"),
            },
            Waiting::Memory => {
                let call = Call::MemoryCreate as u64;
                *self.tally.entry((call, status)).or_default() += 1;
                match Error::from_raw(status) {
                    None => self.handles.push(self.kernel.register(thread, RDI)),
                    Some(Error::Gone | Error::Limit) => {}
                    Some(other) => panic!("memory cannot end with {other:?}"),
                }
            }
        }
    }

    /// Mark deliveries as they happen. The receiver may end before it runs.
    fn observe_deliveries(&mut self) {
        let slots = &self.kernel.slots;
        for (&(index, generation), waiting) in &self.waiting {
            if let Waiting::Call(id) = waiting
                && let Some(thread) = slots.resolve(Ref { index, generation })
                && matches!(slots.thread(thread).state, State::Awaiting(_))
            {
                self.sent.get_mut(id).unwrap().taken = true;
            }
        }
    }

    /// Another CPU may be entering the kernel with a call of its own when
    /// this one makes it stop.
    fn prepare_others(&mut self, active: usize) {
        self.kernel.hardware.in_flight.clear();
        for cpu in 0..self.kernel.hardware.cpus.len() {
            if cpu != active
                && matches!(self.kernel.hardware.cpus[cpu].mode, Mode::User { .. })
                && self.random.chance(60)
            {
                let call = self.choose();
                let [a, b, c, d, e, f] = self.arguments(self.kernel.cpus[cpu].current, call);
                let registers = [call as u64, a, b, c, d, e, f];
                self.kernel.hardware.in_flight.insert(cpu, registers);
            }
        }
    }

    fn touch_memory(&mut self, cpu: usize) {
        for _ in 0..self.random.below(6) {
            let address = self.address();
            let (write, execute) = (self.random.chance(30), self.random.chance(20));
            self.kernel.hardware.access(cpu, address, write, execute);
        }
    }

    fn step(&mut self) {
        let cpus = self.kernel.hardware.cpus.len();
        let cpu = self.random.below(cpus as u64) as usize;
        self.kernel.hardware.time += self.random.below(SLICE / 8);
        self.prepare_others(cpu);
        let current = self.kernel.cpus[cpu].current;
        match (
            self.pending.remove(&cpu),
            self.kernel.hardware.cpus[cpu].mode,
        ) {
            // The thread may have ended while this CPU was stopped.
            (Some(event), _) if current == NONE => enter(&mut self.kernel, cpu, event),
            (Some(Event::Call), _) => {
                let call = self.kernel.register(current, RAX);
                let arguments = ARGUMENTS.map(|place| self.kernel.register(current, place));
                self.submit(cpu, current, Call::from_raw(call).unwrap(), arguments);
            }
            (Some(event), _) => enter(&mut self.kernel, cpu, event),
            (None, Mode::User { .. }) => {
                self.touch_memory(cpu);
                match self.random.below(20) {
                    0 | 1 => enter(&mut self.kernel, cpu, Event::Tick),
                    2 => {
                        let line = self.random.below(SOURCES as u64) as u32;
                        if self.kernel.hardware.enabled[line as usize] {
                            enter(&mut self.kernel, cpu, Event::Line(line));
                        } else {
                            enter(&mut self.kernel, cpu, Event::Tick);
                        }
                    }
                    3 if self.random.chance(30) => {
                        let fault = Event::Fault {
                            vector: 14,
                            address: 0xbad0,
                            error: 4,
                        };
                        enter(&mut self.kernel, cpu, fault);
                    }
                    _ => self.call(cpu, current),
                }
            }
            (None, _) => enter(&mut self.kernel, cpu, Event::Tick),
        }
        self.observe_deliveries();
        self.collect(cpu);
        audit(&self.kernel);
        match resume(&mut self.kernel, cpu) {
            Next::Run { .. } => self.arrive(self.kernel.cpus[cpu].current),
            Next::Idle { deadline } => {
                if deadline != FOREVER {
                    self.kernel.hardware.time = self.kernel.hardware.time.max(deadline);
                }
            }
            Next::Stop { .. } => {}
        }
        audit(&self.kernel);
    }
}

pub(super) fn variable(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |value| value.parse().unwrap())
}

/// Simulate worlds until enough events have passed. Returns how often each
/// call ended in each way.
fn simulate(cpus: usize) -> HashMap<(u64, u64), u64> {
    let seed = variable("KEST_SEED", 1);
    let events = variable("KEST_EVENTS", 20_000);
    let mut tally: HashMap<(u64, u64), u64> = HashMap::new();
    let (mut delivered, mut answered, mut lost) = (0, 0, 0);
    let (mut done, mut worlds) = (0, 0);
    while done < events {
        let mut world = World::new(seed + worlds, cpus);
        world.populate();
        std::println!("KEST_SEED={}", seed + worlds);
        for _ in 0..1500 {
            // Stop once every thread waits for something that cannot come.
            let hopeless = world.kernel.ring.first == NONE
                && world.kernel.timers.first == NONE
                && world.kernel.cpus.iter().all(|cpu| cpu.current == NONE)
                && world.pending.is_empty();
            if world.kernel.threads == 0 || hopeless {
                break;
            }
            world.step();
            done += 1;
        }
        world.kernel.hardware.in_flight.clear();
        for cpu in &mut world.kernel.hardware.cpus {
            if cpu.mode != Mode::Idle {
                cpu.mode = Mode::Kernel;
            }
        }
        assert_eq!(
            world.kernel.finish(),
            (0, 0),
            "something was not given back"
        );
        for (key, count) in world.tally {
            *tally.entry(key).or_default() += count;
        }
        delivered += world.delivered;
        answered += world.answered;
        lost += world.lost;
        worlds += 1;
    }
    std::println!("{worlds} worlds, {delivered} delivered, {answered} answered, {lost} lost");
    // A simulation that never gets anywhere would also pass.
    assert!(delivered > 100 && answered > 50);
    tally
}

#[test]
fn one_cpu_never_breaks_an_invariant() {
    let tally = simulate(1);
    let mut never = Vec::new();
    for &call in Call::ALL {
        let waits = matches!(
            call,
            Call::Exit | Call::Yield | Call::Call | Call::Receive | Call::Shutdown
        );
        let worked = tally.get(&(call as u64, 0)).copied().unwrap_or(0);
        if !waits && worked == 0 {
            never.push(call);
        }
    }
    assert_eq!(never, [], "these calls never succeeded");
}

#[test]
fn two_cpus_never_break_an_invariant() {
    simulate(2);
}

#[test]
fn three_cpus_never_break_an_invariant() {
    simulate(3);
}

#[test]
fn five_cpus_never_break_an_invariant() {
    simulate(5);
}
