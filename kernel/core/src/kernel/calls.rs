//! What a running program can ask for. Every check comes before the first
//! change, so a refused call leaves no trace.

use super::*;
use crate::context::{ARGUMENTS, FS_BASE, R8, R9, R10, R12, R13, RAX, RDI, RDX, RSI};
use crate::inventory::PAGE_SIZE;
use kest_abi::{Call, Error, MESSAGE, USER_END, rights};

/// An address a program can run at or use as a stack.
fn user_address(address: u64) -> Result<u64, Error> {
    if (PAGE_SIZE..=USER_END).contains(&address) {
        Ok(address)
    } else {
        Err(Error::Invalid)
    }
}

/// Where [`Call::Inspect`] leaves the numbers of an object.
const NUMBERS: [usize; 7] = [RSI, RDX, R10, R8, R9, R12, R13];

impl<H: Hardware> Kernel<'_, H> {
    pub(super) fn call(&mut self, index: Index) {
        let name = self.slots.reference(index);
        let number = self.register(index, RAX);
        let arguments = ARGUMENTS.map(|register| self.register(index, register));
        if self.slots.space(self.slots.thread(index).space).foreign {
            let [a, b, c, ..] = arguments;
            return self.report(index, Message::Foreign, [number, a, b, c]);
        }
        let result = match Call::from_raw(number) {
            Some(call) => self.perform(index, call, arguments),
            None => Err(Error::UnknownCall),
        };
        // A call that waits or ends the thread has nothing to return here.
        if self.slots.resolve(name).is_some()
            && matches!(self.slots.thread(index).state, State::Running(_))
        {
            self.finish_call(index, result);
        }
    }

    pub(super) fn finish_call(&mut self, index: Index, result: Result<(), Error>) {
        let status = result.map_or_else(|error| error as u64, |()| 0);
        self.set_register(index, RAX, status);
    }

    /// Look up a handle and require its kind and rights.
    fn resolve(
        &self,
        space: Index,
        value: u64,
        kind: Kind,
        needed: u64,
    ) -> Result<(Index, Handle), Error> {
        let handle = *self.slots.handle(self.find_handle(space, value)?);
        let object = self.slots.resolve(handle.object).ok_or(Error::Gone)?;
        if self.kind(object) != Some(kind) {
            return Err(Error::WrongKind);
        }
        if handle.rights & needed != needed {
            return Err(Error::Denied);
        }
        Ok((object, handle))
    }

    /// Return a handle to a new object, or undo its creation.
    pub(super) fn publish(&mut self, thread: Index, object: Index) -> Result<(), Error> {
        let space = self.slots.thread(thread).space;
        match self.insert_handle(space, object, rights::ALL, 0) {
            Ok(value) => {
                self.set_register(thread, RDI, value);
                Ok(())
            }
            Err(error) => {
                self.destroy(object);
                Err(error)
            }
        }
    }

    fn perform(&mut self, thread: Index, call: Call, arguments: [u64; 6]) -> Result<(), Error> {
        let space = self.slots.thread(thread).space;
        let [a, b, c, d, e, f] = arguments;
        match call {
            Call::Exit => self.exit(thread, a, b != 0),
            Call::Yield => {
                self.set_register(thread, RAX, 0);
                self.yield_now(thread);
            }
            Call::Clock => {
                let now = self.hardware.now();
                self.set_register(thread, RDI, now);
            }
            Call::Close => {
                let handle = self.find_handle(space, a)?;
                self.close(handle);
            }
            Call::Duplicate => {
                let handle = *self.slots.handle(self.find_handle(space, a)?);
                let object = self.slots.resolve(handle.object).ok_or(Error::Gone)?;
                let changes_badge = c != 0 && handle.badge != 0 && c != handle.badge;
                if handle.rights & rights::DUPLICATE == 0
                    || b & !handle.rights != 0
                    || changes_badge
                {
                    return Err(Error::Denied);
                }
                let badge = if handle.badge != 0 { handle.badge } else { c };
                let value = self.insert_handle(space, object, b, badge)?;
                self.set_register(thread, RDI, value);
            }
            Call::Inspect => self.inspect(thread, a)?,
            Call::Destroy => {
                let handle = *self.slots.handle(self.find_handle(space, a)?);
                let object = self.slots.resolve(handle.object).ok_or(Error::Gone)?;
                if !matches!(
                    self.kind(object),
                    Some(Kind::Budget | Kind::Space | Kind::Thread)
                ) {
                    return Err(Error::WrongKind);
                }
                if handle.rights & rights::DESTROY == 0 {
                    return Err(Error::Denied);
                }
                self.destroy(object);
            }
            Call::BudgetCreate => {
                let (parent, _) = self.resolve(space, a, Kind::Budget, rights::USE)?;
                let Budget {
                    share,
                    given,
                    runs_on,
                    ..
                } = *self.slots.budget(parent);
                if d > 0 && d >= share - given {
                    return Err(Error::Limit);
                }
                self.charge(parent, b, c)?;
                let budget = Budget {
                    frame_limit: b,
                    frames: 0,
                    object_limit: c,
                    objects: 0,
                    cpu_time: 0,
                    share: d,
                    given: 0,
                    runs_on,
                    // Its first turn comes after everyone has had theirs.
                    lap: self.lap,
                    left: 0,
                    owned: List::default(),
                    runnable: List::default(),
                };
                let object = self
                    .insert(Node::Budget(budget), parent)
                    .inspect_err(|_| self.refund(parent, b, c))?;
                if d > 0 {
                    self.slots.budget_mut(parent).given += d;
                    self.slots.budget_mut(object).runs_on = object;
                }
                self.publish(thread, object)?;
            }
            Call::MemoryCreate => {
                let (budget, _) = self.resolve(space, a, Kind::Budget, rights::USE)?;
                let memory = self.create_memory(budget, b)?;
                self.hand_over(thread, memory);
            }
            Call::SpaceCreate => {
                let (budget, _) = self.resolve(space, a, Kind::Budget, rights::USE)?;
                let (supervisor, badge) = if b == 0 {
                    (Ref::default(), 0)
                } else {
                    let (_, handle) = self.resolve(space, b, Kind::Channel, rights::CALL)?;
                    (handle.object, handle.badge)
                };
                // Without a supervisor its first call would end it.
                if c != 0 && b == 0 {
                    return Err(Error::Invalid);
                }
                let object = self.create_space(budget, supervisor, badge, c != 0)?;
                self.publish(thread, object)?;
            }
            Call::Map => {
                let (target, _) = self.resolve(space, a, Kind::Space, rights::USE)?;
                let (memory, _) = self.resolve(space, b, Kind::Memory, f)?;
                self.map(target, memory, c, d, e, f)?;
            }
            Call::Unmap => {
                let (target, _) = self.resolve(space, a, Kind::Space, rights::USE)?;
                self.unmap(target, b)?;
            }
            Call::Grant => {
                let (target, _) = self.resolve(space, a, Kind::Space, rights::USE)?;
                let value = self.move_handle(b, space, target)?;
                self.set_register(thread, RDI, value);
            }
            Call::ThreadCreate => {
                let (target, _) = self.resolve(space, a, Kind::Space, rights::USE)?;
                let (entry, stack) = (user_address(b)?, user_address(c)?);
                let object = self.create_thread(target, entry, stack, d, e)?;
                self.publish(thread, object)?;
            }
            Call::ChannelCreate => {
                let (budget, _) = self.resolve(space, a, Kind::Budget, rights::USE)?;
                let object = self.insert(Node::Channel(Channel::default()), budget)?;
                self.publish(thread, object)?;
            }
            Call::Call => {
                let (channel, handle) = self.resolve(space, a, Kind::Channel, rights::CALL)?;
                if b != 0 {
                    self.find_handle(space, b)?;
                }
                let outgoing = Outgoing {
                    kind: Message::Call,
                    badge: handle.badge,
                    handle: b,
                    words: [c, d, e, f],
                };
                self.send(thread, channel, outgoing);
            }
            Call::Receive => {
                let (channel, _) = self.resolve(space, a, Kind::Channel, rights::RECEIVE)?;
                self.receive(thread, channel, b);
            }
            Call::Reply => self.reply(space, a, b, [c, d, e, f])?,
            Call::Signal => {
                let (channel, _) = self.resolve(space, a, Kind::Channel, rights::SIGNAL)?;
                self.signal(channel, b);
            }
            Call::ThreadPointer => {
                if a >= USER_END {
                    return Err(Error::Invalid);
                }
                self.set_register(thread, FS_BASE, a);
            }
            Call::PortsCreate => {
                self.resolve(space, a, Kind::Machine, rights::USE)?;
                let base = u16::try_from(b).map_err(|_| Error::Invalid)?;
                if c == 0 || c > 0x1_0000 - b {
                    return Err(Error::Invalid);
                }
                let ports = Device::Ports {
                    base,
                    count: c as u32,
                };
                let budget = self.slots[space].budget;
                let object = self.insert(Node::Device(ports), budget)?;
                self.publish(thread, object)?;
            }
            Call::PortRead => {
                let port = self.port(space, a, b, c, rights::READ)?;
                let value = self.hardware.port_read(port, c as u8);
                self.set_register(thread, RDI, value.into());
            }
            Call::PortWrite => {
                let port = self.port(space, a, b, c, rights::WRITE)?;
                self.hardware.port_write(port, c as u8, d as u32);
            }
            Call::InterruptCreate => {
                self.resolve(space, a, Kind::Machine, rights::USE)?;
                let (channel, _) = self.resolve(space, c, Kind::Channel, rights::SIGNAL)?;
                if d == 0 {
                    return Err(Error::Invalid);
                }
                let line = if b == MESSAGE {
                    let messages = &self.lines[LINES..];
                    let free = messages.iter().position(|&holder| holder == NONE);
                    LINES + free.ok_or(Error::Limit)?
                } else {
                    let line = usize::try_from(b).map_err(|_| Error::Invalid)?;
                    let holder = *self.lines[..LINES].get(line).ok_or(Error::Invalid)?;
                    if holder != NONE {
                        return Err(Error::Occupied);
                    }
                    line
                };
                let interrupt = Device::Interrupt {
                    line: line as u32,
                    channel: self.slots.reference(channel),
                    bits: d,
                };
                let budget = self.slots[space].budget;
                let object = self.insert(Node::Device(interrupt), budget)?;
                self.lines[line] = object;
                self.publish(thread, object)?;
                if let Some(message) = line.checked_sub(LINES) {
                    let (address, value) = self.hardware.message(message);
                    self.set_register(thread, RSI, address);
                    self.set_register(thread, RDX, value.into());
                }
                self.hardware.enable_line(line as u32, true);
            }
            Call::InterruptAcknowledge => {
                let (object, _) = self.resolve(space, a, Kind::Interrupt, rights::USE)?;
                if let Node::Device(Device::Interrupt { line, .. }) = self.slots[object].node {
                    self.hardware.enable_line(line, true);
                }
            }
            Call::DeviceMemoryCreate => {
                self.resolve(space, a, Kind::Machine, rights::USE)?;
                if !b.is_multiple_of(PAGE_SIZE) || !(1..=spaces::MAX_PAGES).contains(&c) {
                    return Err(Error::Invalid);
                }
                let first = b / PAGE_SIZE;
                if first + c > u64::from(u32::MAX) || !self.hardware.is_device(first, c) {
                    return Err(Error::Denied);
                }
                let budget = self.slots[space].budget;
                let object = self.create_fixed_memory(budget, Frame::numbered(first), c, true)?;
                self.publish(thread, object)?;
            }
            Call::MemoryAddress => {
                self.resolve(space, a, Kind::Machine, rights::USE)?;
                let access = rights::READ | rights::WRITE;
                let (memory, _) = self.resolve(space, b, Kind::Memory, access)?;
                let object = self.slots.memory(memory);
                if c >= object.pages || !matches!(object.backing, Backing::Pool { .. }) {
                    return Err(Error::Invalid);
                }
                let address = self.page(memory, c).address();
                self.set_register(thread, RDI, address);
            }
            Call::MemoryCopy => {
                let (to, _) = self.resolve(space, a, Kind::Memory, rights::WRITE)?;
                let (from, _) = self.resolve(space, c, Kind::Memory, rights::READ)?;
                self.copy(to, b, from, d, e)?;
            }
            Call::RegistersRead => {
                let stopped = self.stopped(space, a)?;
                let (memory, _) = self.resolve(space, b, Kind::Memory, rights::WRITE)?;
                self.read_registers(stopped, memory, c)?;
            }
            Call::RegistersWrite => {
                let stopped = self.stopped(space, a)?;
                let (memory, _) = self.resolve(space, b, Kind::Memory, rights::READ)?;
                self.write_registers(stopped, memory, c)?;
            }
            Call::Shutdown => {
                self.resolve(space, a, Kind::Machine, rights::USE)?;
                self.stopped = Some(b);
            }
        }
        Ok(())
    }

    fn port(
        &self,
        space: Index,
        handle: u64,
        offset: u64,
        width: u64,
        needed: u64,
    ) -> Result<u16, Error> {
        let (object, _) = self.resolve(space, handle, Kind::Ports, needed)?;
        let Node::Device(Device::Ports { base, count }) = self.slots[object].node else {
            return Err(Error::WrongKind);
        };
        let fits = offset
            .checked_add(width)
            .is_some_and(|end| end <= count.into());
        if !matches!(width, 1 | 2 | 4) || !fits {
            return Err(Error::Invalid);
        }
        Ok(base + offset as u16)
    }

    fn inspect(&mut self, thread: Index, value: u64) -> Result<(), Error> {
        let space = self.slots.thread(thread).space;
        let handle = *self.slots.handle(self.find_handle(space, value)?);
        let object = self.slots.resolve(handle.object).ok_or(Error::Gone)?;
        let mut numbers = [0; 7];
        match &self.slots[object].node {
            Node::Budget(budget) => {
                numbers = [
                    budget.frame_limit,
                    budget.frames,
                    budget.object_limit,
                    budget.objects,
                    budget.cpu_time,
                    budget.share,
                    budget.given,
                ];
            }
            Node::Space(space) => {
                numbers[0] = self.slots.iter(space.threads, Role::Member).count() as u64;
                numbers[1] = self.slots.iter(space.mappings, Role::Member).count() as u64;
            }
            Node::Memory(memory) => numbers[0] = memory.pages,
            &Node::Device(Device::Ports { base, count }) => {
                numbers[..2].copy_from_slice(&[base.into(), count.into()]);
            }
            &Node::Device(Device::Interrupt { line, .. }) => numbers[0] = line.into(),
            _ => {}
        }
        let kind = self.kind(object).ok_or(Error::BadHandle)?;
        self.set_register(thread, RDI, kind as u64);
        for (register, number) in NUMBERS.into_iter().zip(numbers) {
            self.set_register(thread, register, number);
        }
        Ok(())
    }
}
