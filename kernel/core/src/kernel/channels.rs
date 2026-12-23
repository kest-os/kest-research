//! Calls, answers and signals.
//!
//! A sender keeps its message until a receiver takes it, so the kernel
//! never stores messages and never runs out of room for them.

use super::*;
use crate::context::{R12, R13, RAX, RDI, RDX, RIP, RSI, WORDS};
use kest_abi::Error;

impl<H: Hardware> Kernel<'_, H> {
    /// Queue the running thread's message and deliver whatever can be.
    pub(super) fn send(&mut self, index: Index, channel: Index, outgoing: Outgoing) {
        self.detach(index);
        let thread = self.slots.thread_mut(index);
        thread.outgoing = outgoing;
        thread.state = State::Sending(channel);
        on_list!(
            self.slots,
            channel(channel).callers,
            push_back(Role::Queue, index)
        );
        self.settle(channel);
    }

    pub(super) fn receive(&mut self, index: Index, channel: Index, deadline: u64) {
        self.detach(index);
        self.slots.thread_mut(index).state = State::Receiving(channel);
        on_list!(
            self.slots,
            channel(channel).receivers,
            push_back(Role::Queue, index)
        );
        self.settle(channel);
        if self.slots.thread(index).state != State::Receiving(channel) {
            return;
        }
        if deadline <= self.hardware.now() {
            on_list!(
                self.slots,
                channel(channel).receivers,
                unlink(Role::Queue, index)
            );
            self.complete(index, Err(Error::TimedOut));
        } else if deadline != kest_abi::FOREVER {
            self.set_timer(index, deadline);
        }
    }

    pub(super) fn signal(&mut self, channel: Index, bits: u64) {
        self.slots.channel_mut(channel).signals |= bits;
        self.settle(channel);
    }

    /// Wake receivers that wait here as long as there is something for them.
    ///
    /// Signals and callers take turns if both wait. Otherwise a program that
    /// keeps signalling could hold up every caller, or many callers could hold
    /// up an interrupt.
    fn settle(&mut self, channel: Index) {
        loop {
            let Channel {
                callers,
                receivers,
                signals,
                signalled,
            } = *self.slots.channel(channel);
            let receiver = receivers.first;
            if receiver == NONE || signals == 0 && callers.first == NONE {
                return;
            }
            let signal = signals != 0 && !(signalled && callers.first != NONE);
            self.slots.channel_mut(channel).signalled = signal;
            if signal {
                self.slots.channel_mut(channel).signals = 0;
                on_list!(
                    self.slots,
                    channel(channel).receivers,
                    pop_front(Role::Queue)
                );
                self.set_register(receiver, R13, Message::Signal as u64);
                self.set_register(receiver, RDX, signals);
                self.complete(receiver, Ok(()));
            } else {
                on_list!(self.slots, channel(channel).callers, pop_front(Role::Queue));
                self.deliver(channel, callers.first, receiver);
            }
        }
    }

    /// Hand a message to a receiver. If the handle in it cannot follow, the
    /// caller learns why and the receiver keeps waiting.
    fn deliver(&mut self, channel: Index, caller: Index, receiver: Index) {
        let Outgoing {
            kind,
            badge,
            mut handle,
            words,
        } = self.slots.thread(caller).outgoing;
        let from = self.slots.thread(caller).space;
        let to = self.slots.thread(receiver).space;
        let stopped = self.slots.thread(caller).outgoing.stopped();
        if handle != 0 {
            handle = match self.move_handle(handle, from, to) {
                Ok(value) => value,
                Err(error) => return self.complete(caller, Err(error)),
            };
        }
        if stopped {
            handle = self.slots.thread(caller).badge;
        }
        on_list!(
            self.slots,
            channel(channel).receivers,
            unlink(Role::Queue, receiver)
        );
        let slot = &mut self.slots[caller];
        slot.sequence += 1;
        let token = slots::pack(caller, slot.sequence);
        self.slots.thread_mut(caller).state = State::Awaiting(to);
        on_list!(self.slots, space(to).owed, push_back(Role::Queue, caller));

        for (register, value) in [
            (R13, kind as u64),
            (RDI, badge),
            (RSI, handle),
            (R12, if kind == Message::Exit { 0 } else { token }),
        ] {
            self.set_register(receiver, register, value);
        }
        self.set_words(receiver, words);
        self.complete(receiver, Ok(()));
        self.lend();
        // Nobody answers an exit. Delivering it was all that was left.
        if kind == Message::Exit {
            self.kill(caller);
        }
    }

    fn set_words(&mut self, thread: Index, words: [u64; 4]) {
        for (register, word) in WORDS.into_iter().zip(words) {
            self.set_register(thread, register, word);
        }
    }

    /// The thread that `token` names, if it waits for an answer from `space`.
    fn owed(&self, space: Index, token: u64) -> Result<Index, Error> {
        let caller = slots::unpack(token);
        let waiting = self.slots.get(caller).is_some_and(|slot| {
            matches!(&slot.node, Node::Thread(thread) if thread.state == State::Awaiting(space))
                && slots::pack(caller, slot.sequence) == token
        });
        if waiting {
            Ok(caller)
        } else {
            Err(Error::BadHandle)
        }
    }

    /// Like [`Self::owed`], but only for a thread that stopped because of a
    /// fault or a foreign call.
    pub(super) fn stopped(&self, space: Index, token: u64) -> Result<Index, Error> {
        let thread = self.owed(space, token)?;
        if self.slots.thread(thread).outgoing.stopped() {
            Ok(thread)
        } else {
            Err(Error::WrongKind)
        }
    }

    pub(super) fn reply(
        &mut self,
        space: Index,
        token: u64,
        mut handle: u64,
        words: [u64; 4],
    ) -> Result<(), Error> {
        let caller = self.owed(space, token)?;
        let outgoing = self.slots.thread(caller).outgoing;
        if outgoing.stopped() {
            if handle != 0 {
                return Err(Error::Invalid);
            }
            // Some CPUs save the malformed target of a jump. Returning to one
            // would fault in the kernel instead of in the program.
            let returns = self.register(caller, RIP) < kest_abi::USER_END;
            if words[0] == 0 || !returns {
                self.kill(caller);
            } else {
                on_list!(self.slots, space(space).owed, unlink(Role::Queue, caller));
                if outgoing.kind == Message::Foreign {
                    self.set_register(caller, RAX, words[1]);
                }
                self.wake(caller);
                self.return_turn();
            }
            return Ok(());
        }
        if handle != 0 {
            handle = self.move_handle(handle, space, self.slots.thread(caller).space)?;
        }
        on_list!(self.slots, space(space).owed, unlink(Role::Queue, caller));
        self.set_register(caller, RSI, handle);
        self.set_words(caller, words);
        self.complete(caller, Ok(()));
        self.return_turn();
        Ok(())
    }

    /// Tell a waiting thread how its call ended and let it run. It must be
    /// off every waiting list.
    pub(super) fn complete(&mut self, index: Index, result: Result<(), Error>) {
        let status = result.map_or_else(|error| error as u64, |()| 0);
        self.set_register(index, RAX, status);
        self.wake(index);
    }

    /// The space that took this thread's message is ending.
    pub(super) fn lose(&mut self, index: Index) {
        if self.slots.thread(index).outgoing.stopped() {
            self.kill(index);
            return;
        }
        let State::Awaiting(space) = self.slots.thread(index).state else {
            panic!("thread is not waiting for an answer");
        };
        on_list!(self.slots, space(space).owed, unlink(Role::Queue, index));
        self.complete(index, Err(Error::Lost));
    }

    /// Tell the supervisor of the running thread that it ends or faulted.
    /// Without a supervisor nobody can decide what to do, so it ends.
    pub(super) fn report(&mut self, index: Index, kind: Message, words: [u64; 4]) {
        let space = self.slots.space(self.slots.thread(index).space);
        let outgoing = Outgoing {
            kind,
            badge: space.supervisor_badge,
            handle: 0,
            words,
        };
        match self.slots.resolve(space.supervisor) {
            Some(channel) => self.send(index, channel, outgoing),
            None => self.kill(index),
        }
    }

    pub(super) fn destroy_channel(&mut self, index: Index) {
        while self.slots.channel(index).receivers.first != NONE {
            let receiver = on_list!(self.slots, channel(index).receivers, pop_front(Role::Queue));
            self.complete(receiver, Err(Error::Gone));
        }
        while self.slots.channel(index).callers.first != NONE {
            let caller = self.slots.channel(index).callers.first;
            if self.slots.thread(caller).outgoing.kind == Message::Call {
                on_list!(self.slots, channel(index).callers, pop_front(Role::Queue));
                self.complete(caller, Err(Error::Gone));
            } else {
                self.kill(caller);
            }
        }
        self.remove(index);
    }

    /// A line stays blocked from here until its driver acknowledges it.
    pub(super) fn interrupt(&mut self, line: u32) {
        let Some(&index) = self.lines.get(line as usize) else {
            return;
        };
        self.hardware.enable_line(line, false);
        if index != NONE
            && let Node::Device(Device::Interrupt { channel, bits, .. }) = self.slots[index].node
            && let Some(channel) = self.slots.resolve(channel)
        {
            self.signal(channel, bits);
        }
    }
}
