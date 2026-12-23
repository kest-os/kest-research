//! One behaviour at a time, on one CPU unless it needs another.

use super::audit::audit;
use super::machine::{self, BUNDLE, INIT, Mode, TestKernel, enter, resume};
use crate::context::{self, ARGUMENTS, R8, R9, R10, R12, R13, RAX, RDI, RDX, RSI};
use crate::frames::Frame;
use crate::hardware::Hardware;
use crate::kernel::slots::{Index, Node, Ref, Role};
use crate::kernel::{Event, LINES, MESSAGES, Next, PATIENCE, SHARE_TIME, STEP, State};
use kest_abi::bundle::{INIT_CODE, INIT_DATA, INIT_STACK_TOP};
use kest_abi::{Call, Error, FOREVER, Kind, MESSAGE, Message, PAGE, rights};
use std::vec::Vec;

/// What each child has, and how long its turns are.
pub(super) const CHILD_SHARE: u64 = 100;
pub(super) const TURN: u64 = CHILD_SHARE * SHARE_TIME;

pub(super) struct Rig {
    pub kernel: TestKernel,
    pub init: Index,
    space: u64,
    pub budget: u64,
    pub machine: u64,
    bundle: u64,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            audit(&self.kernel);
            self.kernel.hardware.cpus[0].mode = Mode::Kernel;
            assert_eq!(self.kernel.finish(), (0, 0), "something was not given back");
        }
    }
}

/// What a thread sees after its last call.
pub(super) type Registers = [u64; crate::tables::ENTRIES];

impl Rig {
    pub fn new() -> Self {
        Self::with(400, 200)
    }

    pub fn with(frames: u64, objects: usize) -> Self {
        Self::on(1, frames, objects)
    }

    fn on(cpus: usize, frames: u64, objects: usize) -> Self {
        let mut kernel = machine::boot(cpus, frames, objects);
        assert!(matches!(resume(&mut kernel, 0), Next::Run { .. }));
        let init = kernel.cpus[0].current;
        let handles = [RDI, RSI, RDX, R10].map(|register| kernel.register(init, register));
        let [space, budget, machine, bundle] = handles;
        Self {
            kernel,
            init,
            space,
            budget,
            machine,
            bundle,
        }
    }

    /// Give the CPU to `thread`. Any other thread yields.
    pub fn schedule(&mut self, thread: Index) {
        for _ in 0..1000 {
            if !matches!(resume(&mut self.kernel, 0), Next::Run { .. }) {
                break;
            }
            let current = self.kernel.cpus[0].current;
            if current == thread {
                return;
            }
            self.kernel.set_register(current, RAX, Call::Yield as u64);
            enter(&mut self.kernel, 0, Event::Call);
        }
        panic!("thread {thread} cannot run");
    }

    /// Make a call and leave its results in the thread's registers.
    pub fn start(&mut self, thread: Index, call: Call, arguments: &[u64]) {
        self.schedule(thread);
        self.kernel.set_register(thread, RAX, call as u64);
        for (index, register) in ARGUMENTS.into_iter().enumerate() {
            let value = arguments.get(index).copied().unwrap_or(0);
            self.kernel.set_register(thread, register, value);
        }
        enter(&mut self.kernel, 0, Event::Call);
        audit(&self.kernel);
        // Large memory takes several events. The last one answers the call.
        while self.is_making(thread) {
            let rests = matches!(resume(&mut self.kernel, 0), Next::Idle { .. });
            assert_eq!(rests, self.is_making(thread));
            enter(&mut self.kernel, 0, Event::Tick);
            audit(&self.kernel);
        }
    }

    fn is_making(&self, thread: Index) -> bool {
        self.kernel.slots.get(thread).is_some_and(
            |slot| matches!(&slot.node, Node::Thread(thread) if thread.making != Ref::default()),
        )
    }

    /// The result of a call that has finished.
    pub fn result(&self, thread: Index) -> Result<Registers, Error> {
        let state = self.kernel.slots.thread(thread).state;
        assert!(
            matches!(state, State::Ready | State::Running(_)),
            "{state:?}"
        );
        match self.kernel.register(thread, RAX) {
            0 => Ok(std::array::from_fn(|i| self.kernel.register(thread, i))),
            error => Err(Error::from_raw(error).unwrap()),
        }
    }

    pub fn call(
        &mut self,
        thread: Index,
        call: Call,
        arguments: &[u64],
    ) -> Result<Registers, Error> {
        self.start(thread, call, arguments);
        self.result(thread)
    }

    /// A call by the first program that returns a handle.
    pub fn make(&mut self, call: Call, arguments: &[u64]) -> u64 {
        self.call(self.init, call, arguments).unwrap()[RDI]
    }

    fn numbers(&mut self, handle: u64) -> [u64; 5] {
        let r = self.call(self.init, Call::Inspect, &[handle]).unwrap();
        [r[RSI], r[RDX], r[R10], r[R8], r[R9]]
    }

    /// A program with one thread in a budget of its own.
    pub fn child(&mut self, supervisor: u64) -> Child {
        self.child_with(supervisor, CHILD_SHARE)
    }

    pub fn child_with(&mut self, supervisor: u64, share: u64) -> Child {
        self.child_of([40, 40, share], supervisor)
    }

    /// The same with a budget of so many frames, objects and shares.
    pub fn child_of(&mut self, [frames, objects, share]: [u64; 3], supervisor: u64) -> Child {
        let budget = self.make(Call::BudgetCreate, &[self.budget, frames, objects, share]);
        let space = self.make(Call::SpaceCreate, &[budget, supervisor]);
        let thread = self.make(Call::ThreadCreate, &[space, 0x1000, 0x2000, 7]);
        let index = crate::kernel::slots::unpack(thread);
        let Node::Handle(handle) = self.kernel.slots[index].node else {
            panic!();
        };
        Child {
            budget,
            space,
            thread: handle.object.index,
        }
    }

    /// Copy a handle into a child with chosen rights and badge.
    pub fn give(&mut self, child: &Child, handle: u64, rights: u64, badge: u64) -> u64 {
        let copy = self.make(Call::Duplicate, &[handle, rights, badge]);
        self.make(Call::Grant, &[child.space, copy])
    }
}

pub(super) struct Child {
    pub budget: u64,
    pub space: u64,
    pub thread: Index,
}

#[test]
fn the_first_program_receives_the_whole_machine() {
    let mut rig = Rig::new();
    let kernel = &mut rig.kernel;
    let registers = [context::RIP, context::RSP, R8].map(|r| kernel.register(rig.init, r));
    assert_eq!(registers, [INIT_CODE, INIT_STACK_TOP, 3]);
    // Code comes straight from the bundle. Data is a private copy.
    let code = kernel.hardware.access(0, INIT_CODE, false, true).unwrap();
    assert_eq!(code, (BUNDLE + INIT.code) * PAGE);
    assert_eq!(kernel.hardware.access(0, INIT_CODE, true, false), None);
    let data = kernel
        .hardware
        .access(0, INIT_DATA + 8, true, false)
        .unwrap();
    assert_ne!(data / PAGE, BUNDLE + INIT.data);
    assert_eq!(kernel.hardware.load(Frame::numbered(data / PAGE), 1), 2001);
    let zero = kernel
        .hardware
        .access(0, INIT_DATA + PAGE, true, false)
        .unwrap();
    assert_eq!(kernel.hardware.load(Frame::numbered(zero / PAGE), 0), 0);
    assert_eq!(kernel.hardware.access(0, INIT_DATA, false, true), None);

    for (handle, kind) in [
        (rig.space, Kind::Space),
        (rig.budget, Kind::Budget),
        (rig.machine, Kind::Machine),
        (rig.bundle, Kind::Memory),
    ] {
        let found = rig.call(rig.init, Call::Inspect, &[handle]).unwrap()[RDI];
        assert_eq!(found, kind as u64);
    }
    let writable = [
        rig.space,
        rig.bundle,
        0x9000_0000,
        0,
        1,
        rights::READ | rights::WRITE,
    ];
    assert_eq!(rig.call(rig.init, Call::Map, &writable), Err(Error::Denied));
}

#[test]
fn a_call_reaches_the_receiver_and_its_answer_returns() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let child = rig.child(0);
    let port = rig.give(&child, channel, rights::CALL, 77);

    rig.start(rig.init, Call::Receive, &[channel, FOREVER]);
    rig.start(child.thread, Call::Call, &[port, 0, 1, 2, 3, 4]);
    let r = rig.result(rig.init).unwrap();
    assert_eq!(r[R13], Message::Call as u64);
    assert_eq!((r[RDI], r[RSI]), (77, 0));
    assert_eq!([r[RDX], r[R10], r[R8], r[R9]], [1, 2, 3, 4]);
    // The receiver got the CPU directly, on the caller's time.
    resume(&mut rig.kernel, 0);
    assert_eq!(rig.kernel.cpus[0].current, rig.init);

    let token = r[R12];
    let answer = [token, 0, 5, 6, 7, 8];
    assert!(rig.call(rig.init, Call::Reply, &answer).is_ok());
    let r = rig.result(child.thread).unwrap();
    assert_eq!([r[RDX], r[R10], r[R8], r[R9], r[RSI]], [5, 6, 7, 8, 0]);
    // The token was spent. It stays spent when the same thread calls again.
    assert_eq!(
        rig.call(rig.init, Call::Reply, &answer),
        Err(Error::BadHandle)
    );
    rig.start(child.thread, Call::Call, &[port]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!(
        rig.call(rig.init, Call::Reply, &answer),
        Err(Error::BadHandle)
    );
    assert!(rig.call(rig.init, Call::Reply, &[r[R12]]).is_ok());
}

#[test]
fn only_the_space_that_took_a_call_can_answer_it() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let (client, thief) = (rig.child(0), rig.child(0));
    let port = rig.give(&client, channel, rights::CALL, 1);
    rig.start(client.thread, Call::Call, &[port, 0, 9]);
    let token = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap()[R12];
    assert_eq!(
        rig.call(thief.thread, Call::Reply, &[token]),
        Err(Error::BadHandle)
    );
    assert!(rig.call(rig.init, Call::Reply, &[token, 0, 3]).is_ok());
    assert_eq!(rig.result(client.thread).unwrap()[RDX], 3);
}

#[test]
fn a_caller_learns_whether_its_message_was_ever_taken() {
    let mut rig = Rig::new();
    let (server, client, other) = (rig.child(0), rig.child(0), rig.child(0));
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let listen = rig.give(&server, channel, rights::RECEIVE, 0);
    let ports = [&client, &other].map(|child| rig.give(child, channel, rights::CALL, 1));
    rig.make(Call::Duplicate, &[channel, rights::SIGNAL, 0]);
    rig.call(rig.init, Call::Close, &[channel]).unwrap();

    rig.start(client.thread, Call::Call, &[ports[0]]);
    rig.start(other.thread, Call::Call, &[ports[1]]);
    rig.call(server.thread, Call::Receive, &[listen, 0])
        .unwrap();
    rig.call(rig.init, Call::Destroy, &[server.budget]).unwrap();
    // One call was taken and may have had an effect. The other was not.
    assert_eq!(rig.result(client.thread), Err(Error::Lost));
    assert_eq!(rig.result(other.thread), Err(Error::Gone));
    let again = rig.call(client.thread, Call::Call, &[ports[0]]);
    assert_eq!(again, Err(Error::Gone));
}

#[test]
fn a_handle_travels_with_a_message_and_leaves_its_sender() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let child = rig.child(0);
    let port = rig.give(&child, channel, rights::CALL, 5);
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 1]);

    rig.start(child.thread, Call::Call, &[port]);
    let token = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap()[R12];
    rig.call(rig.init, Call::Reply, &[token, memory]).unwrap();
    assert_eq!(
        rig.call(rig.init, Call::Inspect, &[memory]),
        Err(Error::BadHandle)
    );
    let received = rig.result(child.thread).unwrap()[RSI];
    let kind = rig.call(child.thread, Call::Inspect, &[received]).unwrap()[RDI];
    assert_eq!(kind, Kind::Memory as u64);

    // And back again. The first program still pays for the pages.
    rig.start(child.thread, Call::Call, &[port, received]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!(rig.numbers(r[RSI])[0], 1);
}

#[test]
fn a_receiver_that_cannot_pay_for_a_handle_leaves_it_with_the_caller() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    // The space, its thread and one handle use up the whole budget.
    let budget = rig.make(Call::BudgetCreate, &[rig.budget, 10, 3]);
    let space = rig.make(Call::SpaceCreate, &[budget, 0]);
    let listen = rig.make(Call::Duplicate, &[channel, rights::RECEIVE, 0]);
    let listen = rig.make(Call::Grant, &[space, listen]);
    let thread = rig.make(Call::ThreadCreate, &[space, 0x1000, 0x1000, 0]);
    let index = crate::kernel::slots::unpack(thread);
    let thread = rig.kernel.slots.handle(index).object.index;

    rig.start(thread, Call::Receive, &[listen, FOREVER]);
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 1]);
    let sent = rig.call(rig.init, Call::Call, &[channel, memory]);
    assert_eq!(sent, Err(Error::Limit));
    assert_eq!(rig.numbers(memory)[0], 1);
    let state = rig.kernel.slots.thread(thread).state;
    assert!(matches!(state, State::Receiving(_)), "it still waits");
}

#[test]
fn signals_accumulate_until_someone_receives_them() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    for bits in [1, 4, 4] {
        rig.call(rig.init, Call::Signal, &[channel, bits]).unwrap();
    }
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!((r[R13], r[RDX]), (Message::Signal as u64, 5));
    let empty = rig.call(rig.init, Call::Receive, &[channel, 0]);
    assert_eq!(empty, Err(Error::TimedOut));
}

/// The kinds of the next messages when a signal is always there again before
/// each receive, and `callers` programs wait for an answer.
fn kinds(callers: usize, receives: usize) -> Vec<u64> {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    for _ in 0..callers {
        let client = rig.child(0);
        let port = rig.give(&client, channel, rights::CALL, 1);
        rig.start(client.thread, Call::Call, &[port]);
    }
    let mut next = || {
        rig.call(rig.init, Call::Signal, &[channel, 1]).unwrap();
        rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap()[R13]
    };
    (0..receives).map(|_| next()).collect()
}

#[test]
fn signals_and_calls_take_turns() {
    const SIGNAL: u64 = Message::Signal as u64;
    const CALL: u64 = Message::Call as u64;
    // Whoever keeps signalling cannot hold up a caller, and many callers
    // cannot hold up an interrupt.
    assert_eq!(kinds(1, 4), [SIGNAL, CALL, SIGNAL, SIGNAL]);
    assert_eq!(kinds(3, 6), [SIGNAL, CALL, SIGNAL, CALL, SIGNAL, CALL]);
}

#[test]
fn a_receive_gives_up_exactly_at_its_deadline() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let deadline = rig.kernel.hardware.time + 1000;
    rig.start(rig.init, Call::Receive, &[channel, deadline]);
    assert_eq!(resume(&mut rig.kernel, 0), Next::Idle { deadline });
    rig.kernel.hardware.time = deadline - 1;
    enter(&mut rig.kernel, 0, Event::Tick);
    assert_eq!(resume(&mut rig.kernel, 0), Next::Idle { deadline });
    rig.kernel.hardware.time = deadline;
    enter(&mut rig.kernel, 0, Event::Tick);
    assert!(matches!(resume(&mut rig.kernel, 0), Next::Run { .. }));
    assert_eq!(rig.result(rig.init), Err(Error::TimedOut));
}

#[test]
fn a_supervisor_hears_how_each_thread_ended() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let supervisor = rig.make(Call::Duplicate, &[channel, rights::CALL, 11]);
    let child = rig.child(supervisor);
    rig.start(child.thread, Call::Exit, &[42]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!((r[R13], r[RDI], r[RDX]), (Message::Exit as u64, 11, 42));
    assert_eq!(r[R12], 0, "an exit needs no answer");
    assert_eq!(rig.numbers(child.space)[0], 0);

    let child = rig.child(supervisor);
    rig.schedule(child.thread);
    let fault = Event::Fault {
        vector: 14,
        address: 0xdead_b000,
        error: 4,
    };
    enter(&mut rig.kernel, 0, fault);
    audit(&rig.kernel);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!((r[R13], r[RDI]), (Message::Fault as u64, 11));
    assert_eq!([r[RDX], r[R10], r[R8], r[R9]], [14, 0xdead_b000, 0x1000, 4]);
    // Retry the instruction, fault again and give up.
    rig.call(rig.init, Call::Reply, &[r[R12], 0, 1]).unwrap();
    rig.schedule(child.thread);
    enter(&mut rig.kernel, 0, fault);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    rig.call(rig.init, Call::Reply, &[r[R12], 0, 0]).unwrap();
    assert_eq!(rig.numbers(child.space)[0], 0);
}

/// A foreign space with one thread, and the channel of its supervisor.
fn foreign(rig: &mut Rig) -> (u64, Index) {
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let client = rig.make(Call::Duplicate, &[channel, rights::ALL, 11]);
    let space = rig.make(Call::SpaceCreate, &[rig.budget, client, 1]);
    let thread = rig.make(Call::ThreadCreate, &[space, 0x1000, 0x2000, 7, 33]);
    let handle = crate::kernel::slots::unpack(thread);
    (channel, rig.kernel.slots.handle(handle).object.index)
}

#[test]
fn a_foreign_call_reaches_the_supervisor_and_nobody_else() {
    let mut rig = Rig::new();
    let alone = [rig.budget, 0, 1];
    let refused = rig.call(rig.init, Call::SpaceCreate, &alone);
    assert_eq!(refused, Err(Error::Invalid));
    let (channel, thread) = foreign(&mut rig);
    // To the kernel this would be the end of the whole space.
    rig.start(thread, Call::Exit, &[21, 1, 23]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!((r[R13], r[RDI]), (Message::Foreign as u64, 11));
    assert_eq!(r[RSI], 33, "which thread it was");
    assert_eq!([r[RDX], r[R10], r[R8], r[R9]], [0, 21, 1, 23]);

    rig.call(rig.init, Call::Reply, &[r[R12], 0, 1, 99])
        .unwrap();
    rig.schedule(thread);
    assert_eq!(rig.kernel.register(thread, RAX), 99);
    assert_eq!(rig.kernel.register(thread, RDI), 21, "nothing else changes");

    rig.start(thread, Call::Yield, &[]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    rig.call(rig.init, Call::Reply, &[r[R12], 0, 0]).unwrap();
    assert!(
        rig.kernel
            .slots
            .get(thread)
            .is_none_or(|slot| { !matches!(slot.node, Node::Thread(_)) })
    );
}

#[test]
fn a_supervisor_reads_and_sets_the_registers_of_a_stopped_thread() {
    use kest_abi::registers::{BYTES, FLAGS, FLOAT, FS_BASE, RAX as FIRST, RIP, RSP, WORDS};
    let mut rig = Rig::new();
    let (channel, thread) = foreign(&mut rig);
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 2]);
    let object = {
        let handle = crate::kernel::slots::unpack(memory);
        rig.kernel.slots.handle(handle).object.index
    };
    // The registers cross into the second page.
    let offset = PAGE - 80;
    let word = |rig: &Rig, index: usize| {
        let at = offset + index as u64 * 8;
        let frame = rig.kernel.page(object, at / PAGE);
        (frame, (at % PAGE / 8) as usize)
    };
    rig.schedule(thread);
    let context = rig.kernel.slots.thread(thread).context;
    for (index, place) in context::PUBLISHED.into_iter().enumerate() {
        if ![context::RIP, context::FLAGS].contains(&place) {
            let value = 0x100 + index as u64;
            rig.kernel.hardware.store(context, place, value);
        }
    }
    enter(&mut rig.kernel, 0, Event::Call);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    let token = r[R12];
    let read = [token, memory, offset];
    rig.call(rig.init, Call::RegistersRead, &read).unwrap();
    for index in 0..FLOAT {
        let (frame, at) = word(&rig, index);
        let expected = match index {
            RIP => 0x1000,
            FLAGS => 0x202,
            _ => 0x100 + index as u64,
        };
        assert_eq!(rig.kernel.hardware.load(frame, at), expected, "{index}");
    }

    // Whatever would stop the kernel when it loads it is cleared.
    for index in 0..WORDS {
        let (frame, at) = word(&rig, index);
        let value = match index {
            RIP | FS_BASE => 0x7000,
            _ => u64::MAX,
        };
        rig.kernel.hardware.store(frame, at, value);
    }
    let write = |rig: &mut Rig| rig.call(rig.init, Call::RegistersWrite, &read);
    write(&mut rig).unwrap();
    let load = |rig: &Rig, place| rig.kernel.hardware.load(context, place);
    assert_eq!(load(&rig, context::FLAGS), 0x24_0fd7);
    assert_eq!(load(&rig, context::FLOAT + 3), 0xffbf);
    assert_eq!(load(&rig, context::FLOAT + 63), u64::MAX);
    assert_eq!(load(&rig, context::RSP), u64::MAX);
    assert_eq!(
        load(&rig, context::CS),
        crate::descriptors::USER_CODE.into()
    );

    for index in [RIP, FS_BASE] {
        let (frame, at) = word(&rig, index);
        rig.kernel.hardware.store(frame, at, kest_abi::USER_END);
        assert_eq!(write(&mut rig), Err(Error::Invalid));
        rig.kernel.hardware.store(frame, at, 0x7000);
    }
    let (frame, at) = word(&rig, FIRST);
    rig.kernel.hardware.store(frame, at, 5);
    let (frame, at) = word(&rig, RSP);
    rig.kernel.hardware.store(frame, at, 0x3000);

    let read_only = rig.make(Call::Duplicate, &[memory, rights::READ, 0]);
    let last = 2 * PAGE - BYTES as u64;
    for (call, arguments, error) in [
        (Call::RegistersRead, [token, read_only, 0], Error::Denied),
        (
            Call::RegistersRead,
            [token, memory, last + 8],
            Error::Invalid,
        ),
        (Call::RegistersRead, [token, memory, 4], Error::Invalid),
        (
            Call::RegistersRead,
            [token, memory, u64::MAX - 7],
            Error::Invalid,
        ),
        (
            Call::RegistersRead,
            [token, rig.budget, 0],
            Error::WrongKind,
        ),
        (
            Call::RegistersRead,
            [token + 1, memory, 0],
            Error::BadHandle,
        ),
        (
            Call::RegistersWrite,
            [token, memory, last + 8],
            Error::Invalid,
        ),
        (
            Call::RegistersWrite,
            [token + 1, memory, 0],
            Error::BadHandle,
        ),
    ] {
        let result = rig.call(rig.init, call, &arguments);
        assert_eq!(result, Err(error), "{call:?} {arguments:?}");
    }
    write(&mut rig).unwrap();
    let last = [token, memory, last];
    rig.call(rig.init, Call::RegistersRead, &last).unwrap();

    // The thread continues with the new registers, and its token is spent.
    rig.call(rig.init, Call::Reply, &[token, 0, 1, 6]).unwrap();
    assert_eq!(write(&mut rig), Err(Error::BadHandle));
    rig.schedule(thread);
    assert_eq!(rig.kernel.register(thread, RAX), 6);
    assert_eq!(rig.kernel.register(thread, context::RSP), 0x3000);
}

/// Begin to make memory that takes many events, and let one of them pass.
fn begin_large_memory(rig: &mut Rig, thread: Index, budget: u64) {
    rig.schedule(thread);
    for (register, value) in [
        (RAX, Call::MemoryCreate as u64),
        (RDI, budget),
        (RSI, 20 * STEP),
    ] {
        rig.kernel.set_register(thread, register, value);
    }
    enter(&mut rig.kernel, 0, Event::Call);
    audit(&rig.kernel);
    let now = rig.kernel.hardware.time;
    let next = resume(&mut rig.kernel, 0);
    assert_eq!(next, Next::Idle { deadline: now });
    audit(&rig.kernel);
}

#[test]
fn others_use_the_kernel_while_large_memory_is_made() {
    let mut rig = Rig::on(2, 1000, 200);
    let child = rig.child(0);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&child, channel, rights::SIGNAL, 0);
    rig.schedule(rig.init);
    assert!(matches!(resume(&mut rig.kernel, 1), Next::Run { .. }));
    assert_eq!(rig.kernel.cpus[1].current, child.thread);

    let (init, budget) = (rig.init, rig.budget);
    begin_large_memory(&mut rig, init, budget);
    let mut events = 1;
    while rig.is_making(rig.init) {
        // The other CPU gets an answer between any two steps.
        rig.kernel
            .set_register(child.thread, RAX, Call::Signal as u64);
        rig.kernel.set_register(child.thread, RDI, port);
        rig.kernel.set_register(child.thread, RSI, 1);
        enter(&mut rig.kernel, 1, Event::Call);
        assert_eq!(rig.kernel.register(child.thread, RAX), 0);
        resume(&mut rig.kernel, 1);
        enter(&mut rig.kernel, 0, Event::Tick);
        resume(&mut rig.kernel, 0);
        audit(&rig.kernel);
        events += 1;
    }
    // The kernel was free after every step, and not after two.
    assert_eq!(events, 20);
    let memory = rig.result(rig.init).unwrap()[RDI];
    assert_eq!(rig.numbers(memory)[0], 20 * STEP);
    enter(&mut rig.kernel, 1, Event::Tick);
}

#[test]
fn large_memory_gives_back_every_page() {
    let mut rig = Rig::with(1000, 200);
    // There is room for it twice, but not three times.
    let large = rig.make(Call::BudgetCreate, &[rig.budget, 50 * STEP, 5]);
    for _ in 0..3 {
        let memory = rig.make(Call::MemoryCreate, &[large, 20 * STEP]);
        assert_eq!(rig.numbers(memory)[0], 20 * STEP);
        rig.call(rig.init, Call::Close, &[memory]).unwrap();
    }
}

#[test]
fn unfinished_memory_ends_with_whoever_makes_it() {
    let mut rig = Rig::with(1000, 200);
    let child = rig.child(0);
    let large = rig.make(Call::BudgetCreate, &[rig.budget, 200, 5]);
    let own = rig.make(Call::Grant, &[child.space, large]);
    let free = rig.kernel.pool.free();
    begin_large_memory(&mut rig, child.thread, own);
    assert!(rig.kernel.pool.free() < free);
    rig.kernel.kill(child.thread);
    rig.kernel.reap();
    audit(&rig.kernel);
    // The thread's own frame came back as well.
    assert!(rig.kernel.pool.free() > free);
}

#[test]
fn unfinished_memory_ends_with_its_budget() {
    let mut rig = Rig::with(1000, 200);
    let child = rig.child(0);
    let large = rig.make(Call::BudgetCreate, &[rig.budget, 200, 5]);
    let copy = rig.make(Call::Duplicate, &[large, rights::USE, 0]);
    let own = rig.make(Call::Grant, &[child.space, copy]);
    begin_large_memory(&mut rig, child.thread, own);
    let handle = crate::kernel::slots::unpack(large);
    let budget = rig.kernel.slots.handle(handle).object.index;
    rig.kernel.destroy(budget);
    rig.kernel.reap();
    audit(&rig.kernel);
    enter(&mut rig.kernel, 0, Event::Tick);
    assert!(matches!(resume(&mut rig.kernel, 0), Next::Run { .. }));
    rig.schedule(child.thread);
    assert_eq!(rig.result(child.thread), Err(Error::Gone));
}

#[test]
fn whoever_makes_large_memory_shares_the_cpu() {
    let mut rig = Rig::with(1000, 200);
    let (maker, other) = (rig.child(0), rig.child(0));
    let large = rig.make(Call::BudgetCreate, &[rig.budget, 200, 5]);
    let own = rig.make(Call::Grant, &[maker.space, large]);
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.schedule(maker.thread);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    begin_large_memory(&mut rig, maker.thread, own);
    // Each step takes a third of a turn, so the other one runs in between.
    let mut turns = 0;
    while rig.is_making(maker.thread) {
        let making = rig.kernel.cpus[0].current == maker.thread;
        turns += u32::from(!making);
        rig.kernel.hardware.time += if making { TURN / 3 } else { TURN };
        enter(&mut rig.kernel, 0, Event::Tick);
        resume(&mut rig.kernel, 0);
        audit(&rig.kernel);
    }
    assert!(turns >= 4, "the other one had {turns} turns");
    rig.schedule(maker.thread);
    rig.result(maker.thread).unwrap();
    rig.schedule(other.thread);
}

#[test]
fn a_program_takes_back_what_it_lent() {
    let mut rig = Rig::new();
    let service = rig.child(0);
    let client = rig.make(Call::BudgetCreate, &[rig.budget, 100, 10]);
    let memory = rig.make(Call::MemoryCreate, &[client, 50]);
    let lent = rig.give(&service, memory, rights::READ | rights::WRITE, 0);
    let own = rig.make(Call::MemoryCreate, &[rig.budget, 1]);
    let target = rig.give(&service, own, rights::WRITE, 0);
    let copy = [target, 0, lent, 0, 8];
    rig.call(service.thread, Call::MemoryCopy, &copy).unwrap();

    // Whoever only borrows it cannot end it.
    let refused = rig.call(service.thread, Call::Destroy, &[lent]);
    assert_eq!(refused, Err(Error::Denied));
    let used = rig.numbers(client)[1];
    rig.call(rig.init, Call::Destroy, &[memory]).unwrap();
    assert!(rig.numbers(client)[1] + 50 <= used, "the frames are free");
    let gone = rig.call(service.thread, Call::MemoryCopy, &copy);
    assert_eq!(gone, Err(Error::Gone));
    // The rest of the budget goes on.
    rig.make(Call::MemoryCreate, &[client, 50]);
}

#[test]
fn a_channel_can_end_while_others_use_it() {
    let mut rig = Rig::new();
    let (caller, taken) = (rig.child(0), rig.child(0));
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&caller, channel, rights::CALL, 1);
    let other = rig.give(&taken, channel, rights::CALL, 2);
    // One call has been taken, and one still waits.
    rig.start(taken.thread, Call::Call, &[other, 0]);
    let token = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap()[R12];
    rig.start(caller.thread, Call::Call, &[port, 0]);
    rig.call(rig.init, Call::Destroy, &[channel]).unwrap();
    assert_eq!(rig.result(caller.thread), Err(Error::Gone));
    let again = rig.call(caller.thread, Call::Call, &[port, 0]);
    assert_eq!(again, Err(Error::Gone));
    rig.call(rig.init, Call::Reply, &[token, 0, 7]).unwrap();
    assert_eq!(rig.result(taken.thread).unwrap()[RDX], 7);
}

#[test]
fn only_a_stopped_thread_shows_its_registers() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let child = rig.child(0);
    let port = rig.give(&child, channel, rights::CALL, 1);
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 1]);
    rig.start(child.thread, Call::Call, &[port, 0, 1, 2, 3, 4]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    for call in [Call::RegistersRead, Call::RegistersWrite] {
        let result = rig.call(rig.init, call, &[r[R12], memory, 0]);
        assert_eq!(result, Err(Error::WrongKind));
    }
    rig.call(rig.init, Call::Reply, &[r[R12]]).unwrap();
}

#[test]
fn a_thread_never_returns_to_an_address_outside_the_user_half() {
    for address in [0x8000_0000_0000, 1 << 63, u64::MAX, kest_abi::USER_END] {
        let mut rig = Rig::new();
        let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
        let child = rig.child(channel);
        rig.schedule(child.thread);
        let context = rig.kernel.slots.thread(child.thread).context;
        rig.kernel.hardware.store(context, context::RIP, address);
        let fault = Event::Fault {
            vector: 13,
            address: 0,
            error: 0,
        };
        enter(&mut rig.kernel, 0, fault);
        let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
        rig.call(rig.init, Call::Reply, &[r[R12], 0, 1]).unwrap();
        assert_eq!(rig.numbers(child.space)[0], 0, "{address:#x}");
    }
}

#[test]
fn only_the_last_thread_of_a_program_reports_an_exit() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let child = rig.child(channel);
    let mut others = Vec::new();
    for _ in 0..3 {
        let thread = rig.make(Call::ThreadCreate, &[child.space, 0x1000, 0x1000, 0]);
        let index = crate::kernel::slots::unpack(thread);
        others.push(rig.kernel.slots.handle(index).object.index);
    }
    rig.start(others[1], Call::Exit, &[1, 0]);
    let nothing = rig.call(rig.init, Call::Receive, &[channel, 0]);
    assert_eq!(nothing, Err(Error::TimedOut));
    assert_eq!(rig.numbers(child.space)[0], 3);
    // One thread speaks for all that are left.
    rig.start(others[0], Call::Exit, &[2, 1]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!((r[R13], r[RDX]), (Message::Exit as u64, 2));
    assert_eq!(rig.numbers(child.space)[0], 0);
}

#[test]
fn callers_do_not_wait_for_a_supervisor_that_is_not_listening() {
    let mut rig = Rig::new();
    let (events, service) = (
        rig.make(Call::ChannelCreate, &[rig.budget]),
        rig.make(Call::ChannelCreate, &[rig.budget]),
    );
    let (server, client) = (rig.child(events), rig.child(0));
    let listen = rig.give(&server, service, rights::RECEIVE, 0);
    let port = rig.give(&client, service, rights::CALL, 1);
    rig.start(client.thread, Call::Call, &[port]);
    rig.call(server.thread, Call::Receive, &[listen, 0])
        .unwrap();
    rig.start(server.thread, Call::Exit, &[0]);
    assert_eq!(rig.result(client.thread), Err(Error::Lost));
    let r = rig.call(rig.init, Call::Receive, &[events, 0]).unwrap();
    assert_eq!(r[R13], Message::Exit as u64);
}

#[test]
fn an_unsupervised_thread_that_faults_just_ends() {
    let mut rig = Rig::new();
    let child = rig.child(0);
    rig.schedule(child.thread);
    enter(
        &mut rig.kernel,
        0,
        Event::Fault {
            vector: 6,
            address: 0,
            error: 0,
        },
    );
    assert_eq!(rig.numbers(child.space)[0], 0);
}

#[test]
fn destroying_a_budget_ends_everything_it_paid_for() {
    let mut rig = Rig::new();
    let before = rig.numbers(rig.budget);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let child = rig.child(0);
    // Nest budgets, and share memory paid for by the child with its parent.
    let own = rig.give(&child, child.budget, rights::ALL, 0);
    let mut parent = own;
    for limit in [30, 20, 10] {
        parent = rig
            .call(child.thread, Call::BudgetCreate, &[parent, limit, limit])
            .unwrap()[RDI];
    }
    let shared = rig.make(Call::MemoryCreate, &[child.budget, 2]);
    let map = [
        rig.space,
        shared,
        0x9000_0000,
        0,
        2,
        rights::READ | rights::WRITE,
    ];
    rig.call(rig.init, Call::Map, &map).unwrap();
    rig.schedule(rig.init);
    assert!(
        rig.kernel
            .hardware
            .access(0, 0x9000_0000, true, false)
            .is_some()
    );

    rig.call(rig.init, Call::Destroy, &[child.budget]).unwrap();
    rig.schedule(rig.init);
    assert_eq!(
        rig.kernel.hardware.access(0, 0x9000_0000, false, false),
        None
    );
    assert_eq!(
        rig.call(rig.init, Call::Inspect, &[shared]),
        Err(Error::Gone)
    );
    for handle in [shared, child.budget, child.space, channel] {
        rig.call(rig.init, Call::Close, &[handle]).unwrap();
    }
    // Only the page tables added for the mapping and one thread handle
    // are left. Both belong to the first program.
    let after = rig.numbers(rig.budget);
    assert_eq!((after[1] - before[1], after[3] - before[3]), (2, 1));
}

#[test]
fn a_program_that_knows_its_own_space_still_goes_away() {
    let mut rig = Rig::new();
    let child = rig.child(0);
    rig.give(&child, child.space, rights::ALL, 0);
    rig.call(rig.init, Call::Close, &[child.space]).unwrap();
    assert_ne!(rig.numbers(child.budget)[1], 0);
    rig.start(child.thread, Call::Exit, &[0]);
    let [_, frames, _, objects, _] = rig.numbers(child.budget);
    assert_eq!((frames, objects), (0, 0));
}

#[test]
fn a_program_can_destroy_the_budget_it_runs_in() {
    let mut rig = Rig::new();
    let child = rig.child(0);
    let own = rig.give(&child, child.budget, rights::DESTROY, 0);
    rig.start(child.thread, Call::Destroy, &[own]);
    assert_eq!(
        rig.call(rig.init, Call::Inspect, &[child.budget]),
        Err(Error::Gone)
    );
}

#[test]
fn a_limit_holds_and_a_refused_call_changes_nothing() {
    let mut rig = Rig::new();
    let budget = rig.make(Call::BudgetCreate, &[rig.budget, 5, 2]);
    let before = (rig.numbers(budget), rig.numbers(rig.budget));
    let refused = [
        (Call::MemoryCreate, [budget, 5, 0], Error::Limit),
        (Call::MemoryCreate, [budget, 0, 0], Error::Invalid),
        (Call::MemoryCreate, [budget, u64::MAX, 0], Error::Invalid),
        (Call::BudgetCreate, [budget, 6, 0], Error::Limit),
        (Call::BudgetCreate, [budget, 1, 2], Error::Limit),
        (
            Call::BudgetCreate,
            [budget, u64::MAX, u64::MAX],
            Error::Limit,
        ),
    ];
    for (call, arguments, error) in refused {
        assert_eq!(rig.call(rig.init, call, &arguments), Err(error));
        let after = (rig.numbers(budget), rig.numbers(rig.budget));
        assert_eq!(after.0, before.0, "{call:?}");
        assert_eq!(after.1[..4], before.1[..4], "{call:?}");
    }
    // Four pages and their index frame fit exactly.
    rig.make(Call::MemoryCreate, &[budget, 4]);
    assert_eq!(rig.numbers(budget)[1], 5);
}

#[test]
fn rights_only_shrink_and_a_badge_never_changes() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let call = rights::CALL | rights::DUPLICATE;
    let badged = rig.make(Call::Duplicate, &[channel, call, 9]);
    for (rights, badge) in [(rights::ALL, 9), (call | rights::RECEIVE, 0), (call, 10)] {
        let copy = rig.call(rig.init, Call::Duplicate, &[badged, rights, badge]);
        assert_eq!(copy, Err(Error::Denied));
    }
    let plain = rig.make(Call::Duplicate, &[badged, rights::CALL, 0]);
    let copy = rig.call(rig.init, Call::Duplicate, &[plain, rights::CALL, 0]);
    assert_eq!(copy, Err(Error::Denied));
    let listen = rig.call(rig.init, Call::Receive, &[badged, 0]);
    assert_eq!(listen, Err(Error::Denied));

    let child = rig.child(0);
    let port = rig.make(Call::Grant, &[child.space, plain]);
    rig.start(child.thread, Call::Call, &[port]);
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!(r[RDI], 9, "a copy without a badge keeps the original");
}

#[test]
fn a_handle_means_nothing_in_another_space() {
    let mut rig = Rig::new();
    let child = rig.child(0);
    for handle in [rig.budget, rig.machine, child.space, 0, 1, u64::MAX] {
        for call in [Call::Inspect, Call::Close, Call::Destroy, Call::Duplicate] {
            let result = rig.call(child.thread, call, &[handle, 0, 0]);
            assert_eq!(result, Err(Error::BadHandle), "{call:?}");
        }
    }
    // Nor does an old value, once its slot has been used again.
    let old = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.call(rig.init, Call::Close, &[old]).unwrap();
    for _ in 0..500 {
        let new = rig.make(Call::ChannelCreate, &[rig.budget]);
        assert_ne!(new, old);
        assert_eq!(
            rig.call(rig.init, Call::Inspect, &[old]),
            Err(Error::BadHandle)
        );
        rig.call(rig.init, Call::Close, &[new]).unwrap();
    }
}

#[test]
fn memory_is_never_writable_and_executable_at_the_same_time() {
    let mut rig = Rig::new();
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 1]);
    let child = rig.child(0);
    let (read, write, execute) = (rights::READ, rights::WRITE, rights::EXECUTE);
    let map = |space, address, access| [space, memory, address, 0, 1, access];
    let both = map(rig.space, 0x9000_0000, read | write | execute);
    assert_eq!(rig.call(rig.init, Call::Map, &both), Err(Error::Invalid));

    let writable = map(rig.space, 0x9000_0000, read | write);
    let code = map(child.space, 0x40_0000, read | execute);
    rig.call(rig.init, Call::Map, &writable).unwrap();
    assert_eq!(rig.call(rig.init, Call::Map, &code), Err(Error::Occupied));
    rig.call(rig.init, Call::Unmap, &[rig.space, 0x9000_0000])
        .unwrap();
    rig.call(rig.init, Call::Map, &code).unwrap();
    assert_eq!(
        rig.call(rig.init, Call::Map, &writable),
        Err(Error::Occupied)
    );
}

#[test]
fn a_mapping_must_fit_the_object_and_the_user_half() {
    let mut rig = Rig::new();
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 4]);
    let top = kest_abi::USER_END;
    for (address, offset, pages) in [
        (0, 0, 1),
        (0x1001, 0, 1),
        (0x1000, 0, 0),
        (0x1000, 0, 5),
        (0x1000, 4, 1),
        (0x1000, u64::MAX, 1),
        (0x1000, 0, u64::MAX),
        (0x1000, 0, 1 << 52),
        (top, 0, 1),
        (top - PAGE, 0, 2),
        (0xffff_8000_0000_0000, 0, 1),
        (u64::MAX - PAGE + 1, 0, 1),
    ] {
        let arguments = [rig.space, memory, address, offset, pages, rights::READ];
        let result = rig.call(rig.init, Call::Map, &arguments);
        assert_eq!(result, Err(Error::Invalid), "{address:#x} {offset} {pages}");
    }
    // A range that crosses into another table, right below the end.
    for address in [0x3f_f000, top - 2 * PAGE] {
        let arguments = [rig.space, memory, address, 1, 2, rights::READ];
        rig.call(rig.init, Call::Map, &arguments)
            .unwrap_or_else(|e| {
                assert_eq!((address, e), (0x3f_f000, Error::Occupied));
                [0; 512]
            });
    }
}

#[test]
fn a_copy_moves_exactly_the_bytes_asked_for() {
    let mut rig = Rig::new();
    let to = rig.make(Call::MemoryCreate, &[rig.budget, 3]);
    // The bundle holds a different value in every word.
    let copy = [to, 4090, rig.bundle, 4093, 4100];
    rig.call(rig.init, Call::MemoryCopy, &copy).unwrap();
    let byte = |rig: &Rig, handle: u64, at: u64| {
        let handle = rig
            .kernel
            .slots
            .handle(crate::kernel::slots::unpack(handle));
        let frame = rig.kernel.page(handle.object.index, at / PAGE);
        let word = rig.kernel.hardware.load(frame, (at % PAGE / 8) as usize);
        word.to_le_bytes()[(at % 8) as usize]
    };
    for at in 0..3 * PAGE {
        let expected = if (4090..4090 + 4100).contains(&at) {
            byte(&rig, rig.bundle, at + 3)
        } else {
            0
        };
        assert_eq!(byte(&rig, to, at), expected, "byte {at}");
    }
}

#[test]
fn a_copy_obeys_rights_bounds_and_the_end_of_an_object() {
    let mut rig = Rig::new();
    let to = rig.make(Call::MemoryCreate, &[rig.budget, 1]);
    let from = rig.make(Call::MemoryCreate, &[rig.budget, 2]);
    let device = rig.make(Call::DeviceMemoryCreate, &[rig.machine, 0x1_0000_0000, 1]);
    let read_only = rig.make(Call::Duplicate, &[to, rights::READ, 0]);
    let write_only = rig.make(Call::Duplicate, &[from, rights::WRITE, 0]);
    for (arguments, error) in [
        ([read_only, 0, from, 0, 1], Error::Denied),
        ([to, 0, write_only, 0, 1], Error::Denied),
        ([rig.bundle, 0, from, 0, 1], Error::Denied),
        ([to, 0, device, 0, 1], Error::Invalid),
        ([device, 0, from, 0, 1], Error::Invalid),
        ([to, 1, from, 0, PAGE], Error::Invalid),
        ([to, 0, from, PAGE + 1, PAGE], Error::Invalid),
        ([to, u64::MAX, from, 0, 2], Error::Invalid),
        ([to, 0, from, 0, u64::MAX], Error::Invalid),
        ([from, 0, from, 99, 100], Error::Invalid),
        ([to, 0, rig.budget, 0, 1], Error::WrongKind),
    ] {
        let result = rig.call(rig.init, Call::MemoryCopy, &arguments);
        assert_eq!(result, Err(error), "{arguments:?}");
    }
    let touching = [from, 0, from, 100, 100];
    rig.call(rig.init, Call::MemoryCopy, &touching).unwrap();

    // Not even a copy changes code that runs.
    let child = rig.child(0);
    let code = rights::READ | rights::EXECUTE;
    let map = [child.space, to, 0x40_0000, 0, 1, code];
    rig.call(rig.init, Call::Map, &map).unwrap();
    let copy = [to, 0, from, 0, 8];
    let result = rig.call(rig.init, Call::MemoryCopy, &copy);
    assert_eq!(result, Err(Error::Occupied));

    // A program that lent memory can take it away. The borrower only sees
    // an error.
    let lent = rig.make(Call::MemoryCreate, &[child.budget, 1]);
    rig.call(rig.init, Call::Destroy, &[child.budget]).unwrap();
    let copy = [from, 0, lent, 0, 8];
    let result = rig.call(rig.init, Call::MemoryCopy, &copy);
    assert_eq!(result, Err(Error::Gone));
}

#[test]
fn an_unmapped_page_is_gone_at_once() {
    let mut rig = Rig::new();
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 1]);
    let access = rights::READ | rights::WRITE;
    let map = [rig.space, memory, 0x5000_0000, 0, 1, access];
    rig.call(rig.init, Call::Map, &map).unwrap();
    rig.schedule(rig.init);
    // The CPU remembers a translation that it has used.
    let reach = |rig: &mut Rig| rig.kernel.hardware.access(0, 0x5000_0000, true, false);
    assert!(reach(&mut rig).is_some());
    rig.call(rig.init, Call::Unmap, &[rig.space, 0x5000_0000])
        .unwrap();
    rig.schedule(rig.init);
    assert_eq!(reach(&mut rig), None);
}

#[test]
fn an_address_cannot_be_mapped_twice() {
    let mut rig = Rig::new();
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 3]);
    let at = |address, pages| [rig.space, memory, address, 0, pages, rights::READ];
    let (first, over, inside) = (at(0x5000_1000, 1), at(0x5000_0000, 3), at(0x5000_1000, 1));
    rig.call(rig.init, Call::Map, &first).unwrap();
    for arguments in [over, inside] {
        assert_eq!(
            rig.call(rig.init, Call::Map, &arguments),
            Err(Error::Occupied)
        );
    }
    let wrong = [rig.space, 0x5000_0000];
    assert_eq!(rig.call(rig.init, Call::Unmap, &wrong), Err(Error::Invalid));
    rig.call(rig.init, Call::Unmap, &[rig.space, 0x5000_1000])
        .unwrap();
    rig.call(rig.init, Call::Map, &over).unwrap();
}

#[test]
fn an_interrupt_waits_for_its_driver() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let line = [rig.machine, 4, channel, 0b10];
    let interrupt = rig.make(Call::InterruptCreate, &line);
    assert!(rig.kernel.hardware.enabled[4]);
    let again = rig.call(rig.init, Call::InterruptCreate, &line);
    assert_eq!(again, Err(Error::Occupied));

    rig.start(rig.init, Call::Receive, &[channel, FOREVER]);
    enter(&mut rig.kernel, 0, Event::Line(4));
    assert!(
        !rig.kernel.hardware.enabled[4],
        "blocked until acknowledged"
    );
    let r = rig.result(rig.init).unwrap();
    assert_eq!((r[R13], r[RDX]), (Message::Signal as u64, 0b10));
    rig.call(rig.init, Call::InterruptAcknowledge, &[interrupt])
        .unwrap();
    assert!(rig.kernel.hardware.enabled[4]);
    // An unclaimed line is blocked and otherwise ignored.
    enter(&mut rig.kernel, 0, Event::Line(9));
    enter(&mut rig.kernel, 0, Event::Line(4000));
    rig.call(rig.init, Call::Close, &[interrupt]).unwrap();
    assert!(!rig.kernel.hardware.enabled[4]);
    rig.make(Call::InterruptCreate, &line);
}

#[test]
fn messages_are_handed_out_one_by_one_and_never_blocked() {
    let mut rig = Rig::new();
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let create = [rig.machine, MESSAGE, channel, 0b100];
    let first = rig.call(rig.init, Call::InterruptCreate, &create).unwrap();
    let second = rig.call(rig.init, Call::InterruptCreate, &create).unwrap();
    assert_eq!([first[RSI], first[RDX]], [0xfee0_0000, 0x50]);
    assert_eq!([second[RSI], second[RDX]], [0xfee0_0000, 0x51]);
    enter(&mut rig.kernel, 0, Event::Line(LINES as u32 + 1));
    let r = rig.call(rig.init, Call::Receive, &[channel, 0]).unwrap();
    assert_eq!((r[R13], r[RDX]), (Message::Signal as u64, 0b100));
    // A message that is given back can be had again, but only so many exist.
    rig.call(rig.init, Call::Close, &[first[RDI]]).unwrap();
    let mut last = 0;
    for _ in 1..MESSAGES {
        last = rig.call(rig.init, Call::InterruptCreate, &create).unwrap()[RDX];
    }
    assert_eq!(last, 0x50 + MESSAGES as u64 - 1);
    let more = rig.call(rig.init, Call::InterruptCreate, &create);
    assert_eq!(more, Err(Error::Limit));
}

#[test]
fn only_the_machine_reveals_where_memory_is() {
    let mut rig = Rig::new();
    let memory = rig.make(Call::MemoryCreate, &[rig.budget, 3]);
    let access = rights::READ | rights::WRITE;
    let map = [rig.space, memory, 0x5000_0000, 0, 3, access];
    rig.call(rig.init, Call::Map, &map).unwrap();
    rig.schedule(rig.init);
    for page in 0..3 {
        let virtual_address = 0x5000_0000 + page * PAGE;
        let expected = rig.kernel.hardware.access(0, virtual_address, true, false);
        let arguments = [rig.machine, memory, page];
        let found = rig.call(rig.init, Call::MemoryAddress, &arguments).unwrap()[RDI];
        assert_eq!(Some(found), expected);
        rig.schedule(rig.init);
    }
    let read_only = rig.make(Call::Duplicate, &[memory, rights::READ, 0]);
    for (machine, memory, page, error) in [
        (rig.machine, memory, 3, Error::Invalid),
        (rig.machine, read_only, 0, Error::Denied),
        (rig.machine, rig.bundle, 0, Error::Denied),
        (rig.budget, memory, 0, Error::WrongKind),
    ] {
        let result = rig.call(rig.init, Call::MemoryAddress, &[machine, memory, page]);
        assert_eq!(result, Err(error));
    }
}

#[test]
fn a_port_range_reaches_only_its_own_ports() {
    let mut rig = Rig::new();
    let ports = rig.make(Call::PortsCreate, &[rig.machine, 0x3f8, 8]);
    rig.call(rig.init, Call::PortWrite, &[ports, 7, 1, 0x55])
        .unwrap();
    assert_eq!(rig.kernel.hardware.ports[&0x3ff], 0x55);
    assert_eq!(
        rig.call(rig.init, Call::PortRead, &[ports, 7, 1]).unwrap()[RDI],
        0x55
    );
    for (offset, width) in [
        (8, 1),
        (7, 2),
        (5, 4),
        (0, 3),
        (0, 0),
        (u64::MAX, 1),
        (0, 8),
    ] {
        for call in [Call::PortRead, Call::PortWrite] {
            let result = rig.call(rig.init, call, &[ports, offset, width]);
            assert_eq!(result, Err(Error::Invalid), "{offset} {width}");
        }
    }
    for (base, count) in [(0x1_0000, 1), (0xffff, 2), (0, 0), (0, u64::MAX)] {
        let result = rig.call(rig.init, Call::PortsCreate, &[rig.machine, base, count]);
        assert_eq!(result, Err(Error::Invalid));
    }
}

#[test]
fn device_memory_never_covers_ram_and_never_holds_code() {
    let mut rig = Rig::new();
    let ram = rig.call(
        rig.init,
        Call::DeviceMemoryCreate,
        &[rig.machine, 0x5000, 1],
    );
    assert_eq!(ram, Err(Error::Denied));
    let device = rig.make(Call::DeviceMemoryCreate, &[rig.machine, 0x1_0000_0000, 2]);
    let map = |access| [rig.space, device, 0x9000_0000, 0, 2, access];
    let (code, data) = (
        map(rights::READ | rights::EXECUTE),
        map(rights::READ | rights::WRITE),
    );
    assert_eq!(rig.call(rig.init, Call::Map, &code), Err(Error::Invalid));
    rig.call(rig.init, Call::Map, &data).unwrap();
}

#[test]
fn budgets_share_the_cpu_whatever_their_number_of_threads() {
    let mut rig = Rig::new();
    let (many, one) = (rig.child(0), rig.child(0));
    for _ in 0..7 {
        rig.make(Call::ThreadCreate, &[many.space, 0x1000, 0x1000, 0]);
    }
    let start = [many.budget, one.budget].map(|b| rig.numbers(b)[4]);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[channel, FOREVER]);
    let mut order = Vec::new();
    for _ in 0..40 {
        let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
            panic!("runnable threads exist");
        };
        order.push(rig.kernel.cpus[0].current);
        rig.kernel.hardware.time = deadline;
        enter(&mut rig.kernel, 0, Event::Tick);
    }
    rig.kernel.signal(
        rig.kernel
            .slots
            .handle(crate::kernel::slots::unpack(channel))
            .object
            .index,
        1,
    );
    let spent = [many.budget, one.budget].map(|b| rig.numbers(b)[4]);
    assert_eq!(spent[0] - start[0], 20 * TURN);
    assert_eq!(spent[1] - start[1], 20 * TURN);
    order.sort();
    order.dedup();
    assert_eq!(order.len(), 9, "every thread had a turn");
}

#[test]
fn two_programs_that_talk_cannot_starve_a_third() {
    let mut rig = Rig::new();
    let (client, worker) = (rig.child(0), rig.child(0));
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&client, channel, rights::CALL, 1);
    let mut turns = 0;
    let mut token = 0;
    for _ in 0..4000 {
        assert!(matches!(resume(&mut rig.kernel, 0), Next::Run { .. }));
        let current = rig.kernel.cpus[0].current;
        rig.kernel.hardware.time += TURN / 100;
        if current == worker.thread {
            turns += 1;
            enter(&mut rig.kernel, 0, Event::Tick);
            continue;
        }
        let (call, arguments) = if current == client.thread {
            (Call::Call, [port, 0])
        } else if token != 0 {
            (Call::Reply, [core::mem::take(&mut token), 0])
        } else if rig.kernel.register(current, R12) != 0 && rig.kernel.register(current, RAX) == 0 {
            (Call::Reply, [rig.kernel.register(current, R12), 0])
        } else {
            (Call::Receive, [channel, FOREVER])
        };
        rig.kernel.set_register(current, RAX, call as u64);
        rig.kernel.set_register(current, RDI, arguments[0]);
        rig.kernel.set_register(current, RSI, arguments[1]);
        enter(&mut rig.kernel, 0, Event::Call);
        if call == Call::Reply {
            rig.kernel.set_register(current, R12, 0);
        }
    }
    // Three budgets have work, but the two that talk never both at once.
    // They share their turns, and the worker gets half of all time.
    assert!(
        (1800..2200).contains(&turns),
        "the worker had {turns} of 4000 turns"
    );
    enter(&mut rig.kernel, 0, Event::Tick);
}

#[test]
fn a_woken_thread_moves_to_an_idle_cpu_only_if_this_one_stays_busy() {
    let mut rig = Rig::on(2, 400, 200);
    let child = rig.child(0);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&child, channel, rights::RECEIVE, 0);
    rig.start(child.thread, Call::Receive, &[port, FOREVER]);
    rig.schedule(rig.init);
    assert!(matches!(resume(&mut rig.kernel, 1), Next::Idle { .. }));
    rig.kernel.hardware.told = Default::default();

    rig.call(rig.init, Call::Signal, &[channel, 1]).unwrap();
    let look = rig.kernel.hardware.time + PATIENCE;
    let next = resume(&mut rig.kernel, 0);
    assert!(matches!(next, Next::Run { deadline, .. } if deadline <= look));
    assert_eq!(rig.kernel.cpus[0].current, rig.init);
    assert!(!rig.kernel.hardware.told[1]);

    rig.kernel.hardware.time = look;
    enter(&mut rig.kernel, 0, Event::Tick);
    resume(&mut rig.kernel, 0);
    assert_eq!(rig.kernel.cpus[0].current, rig.init);
    assert!(rig.kernel.hardware.told[1]);
    enter(&mut rig.kernel, 1, Event::Tick);
    resume(&mut rig.kernel, 1);
    assert_eq!(rig.kernel.cpus[1].current, child.thread);
    enter(&mut rig.kernel, 1, Event::Tick);
}

#[test]
fn a_woken_thread_moves_to_an_idle_cpu_while_this_one_makes_memory() {
    let mut rig = Rig::on(2, 1000, 200);
    let child = rig.child(0);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&child, channel, rights::RECEIVE, 0);
    rig.start(child.thread, Call::Receive, &[port, FOREVER]);
    rig.schedule(rig.init);
    assert!(matches!(resume(&mut rig.kernel, 1), Next::Idle { .. }));
    rig.call(rig.init, Call::Signal, &[channel, 1]).unwrap();
    rig.kernel.hardware.told = Default::default();

    let (init, budget) = (rig.init, rig.budget);
    let look = rig.kernel.hardware.time + PATIENCE;
    begin_large_memory(&mut rig, init, budget);
    assert!(!rig.kernel.hardware.told[1]);

    rig.kernel.hardware.time = look;
    enter(&mut rig.kernel, 0, Event::Tick);
    resume(&mut rig.kernel, 0);
    assert!(rig.is_making(rig.init));
    assert!(rig.kernel.hardware.told[1]);
    enter(&mut rig.kernel, 1, Event::Tick);
    resume(&mut rig.kernel, 1);
    assert_eq!(rig.kernel.cpus[1].current, child.thread);
    enter(&mut rig.kernel, 1, Event::Tick);
}

#[test]
fn ending_a_long_chain_of_objects_needs_no_recursion() {
    // Each space holds the only handle to the next one.
    let mut rig = Rig::with(3000, 5000);
    let mut next = rig.make(Call::SpaceCreate, &[rig.budget, 0]);
    for _ in 0..1000 {
        let space = rig.make_quietly(Call::SpaceCreate, &[rig.budget, 0]);
        rig.make_quietly(Call::Grant, &[space, next]);
        next = space;
    }
    let before = rig.kernel.pool.free();
    rig.call(rig.init, Call::Close, &[next]).unwrap();
    assert_eq!(rig.kernel.pool.free(), before + 1001);
}

impl Rig {
    /// Like `make`, without the audit that makes long loops slow.
    fn make_quietly(&mut self, call: Call, arguments: &[u64]) -> u64 {
        self.schedule(self.init);
        self.kernel.set_register(self.init, RAX, call as u64);
        for (index, register) in ARGUMENTS.into_iter().enumerate() {
            let value = arguments.get(index).copied().unwrap_or(0);
            self.kernel.set_register(self.init, register, value);
        }
        enter(&mut self.kernel, 0, Event::Call);
        self.result(self.init).unwrap()[RDI]
    }
}

#[test]
fn the_first_program_may_end_everything() {
    let mut rig = Rig::new();
    rig.start(rig.init, Call::Destroy, &[rig.budget]);
    assert_eq!(resume(&mut rig.kernel, 0), Next::Stop { code: 0 });
}

#[test]
fn the_machine_stops_when_asked_or_when_nothing_can_run() {
    let mut rig = Rig::new();
    rig.start(rig.init, Call::Shutdown, &[rig.machine, 3]);
    assert_eq!(resume(&mut rig.kernel, 0), Next::Stop { code: 3 });
    let mut rig = Rig::new();
    rig.start(rig.init, Call::Exit, &[1]);
    assert_eq!(resume(&mut rig.kernel, 0), Next::Stop { code: 0 });
    let threads = rig
        .kernel
        .slots
        .iter(rig.kernel.timers, Role::Timer)
        .count();
    assert_eq!(threads, 0);
}
