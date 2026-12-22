//! Pipes: reading, writing and waiting for the other end.

use crate::calls::only;
use crate::files::{CLOSE_LATER, IMPATIENT, Open};
use crate::machine::STAGING;
use crate::process::Origin;
use crate::server::{Server, Thread, Wait};
use core::ops::ControlFlow;
use kest::object::Memory;
use kest::{FOREVER, PAGE};
use kest_linux::pipe::{self, Ring};
use kest_linux::{Errno, Result, signal};

pub const PIPES: usize = 64;

/// `poll` always tells about the last two.
pub const READABLE: u16 = 1;
pub const WRITABLE: u16 = 4;
const BROKEN: u16 = 8;
const ENDED: u16 = 0x10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Read,
    Write,
}

/// It lasts as long as one of its sides is open or used.
pub struct Pipe {
    pub memory: Memory,
    pub ring: Ring,
}

/// What a call writes, in the program's memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Text {
    One {
        address: u64,
        bytes: u64,
    },
    /// A list of addresses and lengths.
    Many {
        list: u64,
        count: u64,
    },
}

impl Server<'_> {
    /// Make a pipe and store both of its descriptors.
    pub fn pipe(&mut self, to: u64, flags: u64) -> Result<u64> {
        only(flags, CLOSE_LATER | IMPATIENT)?;
        let memory = self.budget.memory(pipe::BYTES as u64 / PAGE);
        let pipe = Pipe {
            memory: memory.map_err(|_| Errno::NOMEM)?,
            ring: Ring::default(),
        };
        let files = &mut self.tables.files;
        let [read, write] = files.add_pipe(pipe, flags)?;
        self.store_words(to, &[read | write << 32])
            .inspect_err(|_| {
                let _ = self.close(read);
                let _ = self.close(write);
            })?;
        Ok(0)
    }

    /// Whether this side of a pipe is open. A call that waits for the pipe
    /// goes on even if its descriptor is closed meanwhile.
    fn has_side(&self, slot: usize, side: Side) -> bool {
        let used = |thread: &Thread| thread.wait.pipe() == Some((slot, side));
        self.tables.files.has_side(slot, side) || self.tables.threads.iter().flatten().any(used)
    }

    /// Read what there is. Returns nothing if the thread has to wait.
    pub fn read_pipe(&mut self, slot: usize, buffer: u64, bytes: u64) -> Result<Option<u64>> {
        let mut done = 0;
        while done < bytes
            && let Some(pipe) = &self.tables.files.pipes[slot]
        {
            let (start, length) = pipe
                .ring
                .filled((bytes - done).min(STAGING as u64) as usize);
            if length == 0 {
                break;
            }
            let staging = &self.staging.memory;
            let copied = staging.copy_from(0, &pipe.memory, start, length);
            let result = copied
                .map_err(|_| Errno::IO)
                .and_then(|()| buffer.checked_add(done).ok_or(Errno::FAULT))
                .and_then(|to| self.unstage_some(to, length));
            match result {
                Ok(count) => {
                    self.tables.files.change_pipe(slot, |ring| ring.take(count));
                    done += count as u64;
                }
                Err(error) if done == 0 => return Err(error),
                Err(_) => break,
            }
        }
        let ended = !self.has_side(slot, Side::Write);
        Ok((done > 0 || bytes == 0 || ended).then_some(done))
    }

    /// The bytes of `text` that come after the first `skip`, as far as they
    /// lie together.
    fn part(&mut self, text: Text, mut skip: u64) -> Result<(u64, u64)> {
        let (list, count) = match text {
            Text::One { address, bytes } => {
                let address = address.checked_add(skip).ok_or(Errno::FAULT)?;
                return Ok((address, bytes.saturating_sub(skip)));
            }
            Text::Many { list, count } => (list, count),
        };
        for vector in 0..count {
            let [address, bytes] = self.load_words(list + vector * 16)?;
            if skip < bytes {
                let address = address.checked_add(skip).ok_or(Errno::FAULT)?;
                return Ok((address, bytes - skip));
            }
            skip -= bytes;
        }
        Ok((0, 0))
    }

    fn length(&mut self, text: Text) -> Result<u64> {
        let mut length = 0_u64;
        match text {
            Text::One { bytes, .. } => length = bytes,
            Text::Many { list, count } => {
                for vector in 0..count {
                    let [_, bytes] = self.load_words(list + vector * 16)?;
                    length = length.saturating_add(bytes);
                }
            }
        }
        Ok(length)
    }

    /// Write what fits after the first `done` bytes. Returns how many were
    /// written in all, and whether the thread has to go on.
    fn fill_pipe(
        &mut self,
        index: usize,
        slot: usize,
        text: Text,
        mut done: u64,
    ) -> Result<ControlFlow<u64, u64>> {
        let length = self.length(text)?;
        while done < length {
            if !self.has_side(slot, Side::Read) {
                let number = self.thread(index).ok_or(Errno::SRCH)?.number;
                let _ = self.send_to_thread(index, number, signal::PIPE);
                return if done == 0 {
                    Err(Errno::PIPE)
                } else {
                    Ok(ControlFlow::Break(done))
                };
            }
            let pipe = self.tables.files.pipes[slot].as_ref();
            let ring = pipe.ok_or(Errno::PIPE)?.ring;
            if !ring.takes(length - done, length <= pipe::WHOLE) {
                return Ok(ControlFlow::Continue(done));
            }
            let staged = self.part(text, done).and_then(|(from, bytes)| {
                let (start, room) = ring.free(bytes.min(STAGING as u64) as usize);
                Ok((start, self.stage_some(from, room)?))
            });
            let (start, count) = match staged {
                // The program changed its list meanwhile.
                Ok((_, 0)) => break,
                Ok(found) => found,
                Err(error) if done == 0 => return Err(error),
                Err(_) => break,
            };
            let pipe = self.tables.files.pipes[slot].as_ref();
            let memory = &pipe.ok_or(Errno::PIPE)?.memory;
            let copied = memory.copy_from(start, &self.staging.memory, 0, count);
            copied.map_err(|_| Errno::IO)?;
            self.tables.files.change_pipe(slot, |ring| ring.put(count));
            done += count as u64;
        }
        Ok(ControlFlow::Break(done))
    }

    /// Returns nothing if the thread waits for room.
    pub fn write_pipe(
        &mut self,
        index: usize,
        slot: usize,
        text: Text,
        patient: bool,
    ) -> Result<Option<u64>> {
        match self.fill_pipe(index, slot, text, 0)? {
            ControlFlow::Break(done) => Ok(Some(done)),
            ControlFlow::Continue(0) if !patient => Err(Errno::AGAIN),
            ControlFlow::Continue(done) if !patient => Ok(Some(done)),
            ControlFlow::Continue(done) => {
                let pipe = slot;
                self.wait(index, Wait::Write { pipe, text, done }, FOREVER);
                Ok(None)
            }
        }
    }

    /// Let those who wait for a pipe or watch one try again if any changed.
    /// Who has waited longest comes first. Then forget the pipes that nobody
    /// uses any more.
    pub fn pass_pipes_on(&mut self) {
        while core::mem::take(&mut self.tables.files.changed) {
            let mut last = 0;
            while let Some((index, order)) = self.next_waiting(last, |wait| {
                matches!(
                    wait,
                    Wait::Read { .. } | Wait::Write { .. } | Wait::Poll { .. }
                )
            }) {
                last = order;
                if let Some(thread) = self.thread(index) {
                    let process = thread.process;
                    self.within(process, |server| server.try_again(index));
                }
            }
        }
        for slot in 0..PIPES {
            if self.tables.files.pipes[slot].is_some()
                && !self.has_side(slot, Side::Read)
                && !self.has_side(slot, Side::Write)
            {
                self.tables.files.pipes[slot] = None;
            }
        }
    }

    fn try_again(&mut self, index: usize) {
        let Some(thread) = self.thread(index) else {
            return;
        };
        match thread.wait {
            Wait::Read {
                pipe,
                buffer,
                bytes,
            } => match self.read_pipe(pipe, buffer, bytes) {
                Ok(None) => {}
                Ok(Some(count)) => self.finish(index, Ok(count)),
                Err(error) => self.finish(index, Err(error)),
            },
            Wait::Write { pipe, text, done } => match self.fill_pipe(index, pipe, text, done) {
                Ok(ControlFlow::Continue(done)) => {
                    if let Some(thread) = self.thread(index) {
                        thread.wait = Wait::Write { pipe, text, done };
                    }
                }
                Ok(ControlFlow::Break(done)) => self.finish(index, Ok(done)),
                Err(error) => self.finish(index, Err(error)),
            },
            // It may wait for something else, or only for time to pass.
            Wait::Poll { list, count } => {
                let result = self.look(list, count);
                if result != Ok(0) {
                    self.finish(index, result);
                }
            }
            _ => {}
        }
    }

    /// What `poll` finds at one side of a pipe.
    pub fn watch_pipe(&mut self, slot: usize, side: Side, wanted: u16) -> u16 {
        let ring = self.tables.files.pipes[slot].as_ref();
        let ring = ring.map(|pipe| pipe.ring).unwrap_or_default();
        let mut found = 0;
        match side {
            Side::Read => {
                if !ring.is_empty() {
                    found |= READABLE;
                }
                if !self.has_side(slot, Side::Write) {
                    found |= ENDED;
                }
            }
            Side::Write => {
                if ring.takes(pipe::WHOLE, true) {
                    found |= WRITABLE;
                }
                if !self.has_side(slot, Side::Read) {
                    found |= BROKEN;
                }
            }
        }
        found & (wanted | BROKEN | ENDED)
    }

    /// The pipe behind a descriptor, if it is one.
    pub fn pipe_of(&mut self, file: u64) -> Option<usize> {
        match self.tables.files.kind(file) {
            Ok(Open::Pipe(slot, _)) => Some(slot),
            _ => None,
        }
    }

    /// Where a signal comes from that a thread caused itself.
    pub fn own_origin(&mut self) -> Origin {
        Origin {
            code: signal::FROM_THREAD,
            process: self.tables.processes.own().number,
            status: 0,
        }
    }
}
