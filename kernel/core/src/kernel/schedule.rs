//! Threads, deadlines and who runs next.
//!
//! Budgets take turns, so a budget with many threads gets no more time than
//! one with a single thread. Each has one turn before any has another, and
//! what is left of an interrupted turn is not lost. A thread that hands work
//! to another through a channel also hands over the rest of the turn. One
//! that an interrupt wakes runs at once, but on the turn of its own budget.

use super::*;
use kest_abi::{Error, FOREVER};

impl<H: Hardware> Kernel<'_, H> {
    pub(super) fn create_thread(
        &mut self,
        space: Index,
        entry: u64,
        stack: u64,
        argument: u64,
        badge: u64,
    ) -> Result<Index, Error> {
        let budget = self.slots[space].budget;
        self.charge(budget, 1, 0)?;
        let context = self.take_frame();
        let thread = Thread {
            space,
            badge,
            context,
            state: State::Ready,
            outgoing: Outgoing {
                kind: Message::Call,
                badge: 0,
                handle: 0,
                words: [0; 4],
            },
            deadline: FOREVER,
            timed: false,
            turn: Ref::default(),
        };
        let index = self.insert(Node::Thread(thread), budget).inspect_err(|_| {
            self.give_back(context);
            self.refund(budget, 1, 0);
        })?;
        context::initialize(&mut self.hardware, context, entry, stack, argument);
        on_list!(
            self.slots,
            space(space).threads,
            push_back(Role::Member, index)
        );
        self.slots[space].references += 1;
        self.threads += 1;
        self.enqueue(index, false);
        Ok(index)
    }

    /// End a thread wherever it is.
    pub(super) fn kill(&mut self, index: Index) {
        match self.slots.thread(index).state {
            State::Running(cpu) => {
                // Wait until another CPU has saved the registers into the
                // frame that is about to be reused.
                if cpu != self.cpu {
                    self.quiesce();
                }
                self.cpus[cpu].current = NONE;
            }
            State::Ready => self.dequeue(index),
            State::Receiving(channel) => {
                on_list!(
                    self.slots,
                    channel(channel).receivers,
                    unlink(Role::Queue, index)
                );
            }
            State::Sending(channel) => {
                on_list!(
                    self.slots,
                    channel(channel).callers,
                    unlink(Role::Queue, index)
                );
            }
            State::Awaiting(space) => {
                on_list!(self.slots, space(space).owed, unlink(Role::Queue, index));
            }
        }
        self.cancel_timer(index);
        let Thread { space, context, .. } = *self.slots.thread(index);
        self.hardware.forget(context);
        self.give_back(context);
        self.refund(self.slots[index].budget, 1, 0);
        on_list!(
            self.slots,
            space(space).threads,
            unlink(Role::Member, index)
        );
        self.remove(index);
        self.threads -= 1;
        self.release(space);
    }

    /// The running thread is done, and with it every other thread of its
    /// space if `all` says so. Only the last one is worth reporting.
    pub(super) fn exit(&mut self, index: Index, code: u64, all: bool) {
        let space = self.slots.thread(index).space;
        let alone = |slots: &Slots<'_>| {
            let threads = slots.space(space).threads;
            threads.first == index && threads.last == index
        };
        while all && !alone(&self.slots) {
            let first = self.slots.space(space).threads.first;
            let other = if first == index {
                self.slots.next(first, Role::Member)
            } else {
                first
            };
            self.kill(other);
        }
        if alone(&self.slots) {
            self.hollow(space);
            self.report(index, Message::Exit, [code, 0, 0, 0]);
        } else {
            self.kill(index);
        }
    }

    /// Take the running thread off its CPU. The caller gives it a new state.
    pub(super) fn detach(&mut self, index: Index) {
        let State::Running(cpu) = self.slots.thread(index).state else {
            panic!("thread is not running");
        };
        self.cpus[cpu].current = NONE;
    }

    /// Make a thread runnable, as the `first` of all or behind the others of
    /// its budget.
    fn enqueue(&mut self, index: Index, first: bool) {
        self.slots.thread_mut(index).state = State::Ready;
        let budget = self.slots[index].budget;
        let waiting = self.slots.budget(budget).runnable.first != NONE;
        if first {
            on_list!(
                self.slots,
                budget(budget).runnable,
                push_front(Role::Queue, index)
            );
        } else {
            on_list!(
                self.slots,
                budget(budget).runnable,
                push_back(Role::Queue, index)
            );
        }
        if !waiting {
            let mut ring = self.ring;
            self.slots.push_back(&mut ring, Role::Queue, budget);
            self.ring = ring;
        }
        if first {
            self.go_first(budget);
        }
    }

    /// Move a budget to the front of the ring.
    fn go_first(&mut self, budget: Index) {
        let mut ring = self.ring;
        self.slots.unlink(&mut ring, Role::Queue, budget);
        self.slots.push_front(&mut ring, Role::Queue, budget);
        self.ring = ring;
    }

    /// Move a budget to the end of the ring, if it is there.
    fn go_last(&mut self, budget: Index) {
        if self.slots.budget(budget).runnable.first != NONE {
            let mut ring = self.ring;
            self.slots.unlink(&mut ring, Role::Queue, budget);
            self.slots.push_back(&mut ring, Role::Queue, budget);
            self.ring = ring;
        }
    }

    fn dequeue(&mut self, index: Index) {
        self.slots.thread_mut(index).turn = Ref::default();
        let budget = self.slots[index].budget;
        on_list!(
            self.slots,
            budget(budget).runnable,
            unlink(Role::Queue, index)
        );
        if self.slots.budget(budget).runnable.first == NONE {
            let mut ring = self.ring;
            self.slots.unlink(&mut ring, Role::Queue, budget);
            self.ring = ring;
        }
    }

    /// Make a waiting thread runnable. It is off every waiting list.
    pub(super) fn wake(&mut self, index: Index) {
        self.cancel_timer(index);
        if self.interrupting {
            let budget = self.slots[index].budget;
            self.enqueue(index, self.time_left(budget) > 0);
            return;
        }
        self.enqueue(index, false);
        let cpu = &mut self.cpus[self.cpu];
        cpu.hint = self.slots.reference(index);
        cpu.lent = false;
        cpu.patience = self.hardware.now() + PATIENCE;
    }

    /// Take a thread off this CPU although it could go on. If something is
    /// left of the turn, only threads that an interrupt wakes go first.
    pub(super) fn pause(&mut self, index: Index, now: u64) {
        let Cpu { turn, turn_end, .. } = self.cpus[self.cpu];
        self.cpus[self.cpu].current = NONE;
        self.leave_turn(now);
        self.enqueue(index, now < turn_end);
        if now < turn_end {
            self.slots.thread_mut(index).turn = turn;
        }
    }

    /// What a budget may still use before the others have had their turns.
    fn time_left(&self, budget: Index) -> u64 {
        let &Budget { lap, left, .. } = self.slots.budget(budget);
        if lap < self.lap { TURN } else { left }
    }

    /// Go on with what `budget` has left of its turn, or begin its next one.
    /// Its other threads go last meanwhile.
    fn begin_turn(&mut self, budget: Index, now: u64) {
        self.go_last(budget);
        if self.time_left(budget) == 0 {
            self.lap += 1;
        }
        let (lap, left) = (self.lap, self.time_left(budget));
        let cpu = &mut self.cpus[self.cpu];
        cpu.turn = self.slots.reference(budget);
        cpu.turn_end = now + left;
        cpu.hint = Ref::default();
        let budget = self.slots.budget_mut(budget);
        (budget.lap, budget.left) = (lap, left);
    }

    /// Keep what is left of the turn that this CPU is on for later.
    fn leave_turn(&mut self, now: u64) {
        let cpu = &mut self.cpus[self.cpu];
        let left = core::mem::take(&mut cpu.turn_end).saturating_sub(now);
        if let Some(index) = self.slots.resolve(core::mem::take(&mut cpu.turn)) {
            let budget = self.slots.budget_mut(index);
            budget.left = budget.left.min(left);
            // Its other threads went last while this one ran. They finish the
            // turn before the next budget begins one.
            if budget.left > 0 && budget.runnable.first != NONE {
                self.go_first(index);
            }
        }
    }

    /// The thread that was woken last works on a call. It goes on with this
    /// turn, because the caller waits.
    pub(super) fn lend(&mut self) {
        self.cpus[self.cpu].lent = true;
    }

    /// The thread that was woken last has its answer. It goes on with this
    /// turn if that was lent. A server keeps its own for other clients.
    pub(super) fn return_turn(&mut self) {
        let Cpu { turn, current, .. } = self.cpus[self.cpu];
        let own = self.slots[current].budget;
        self.cpus[self.cpu].lent = self.slots.resolve(turn) != Some(own);
    }

    /// Ask an idle CPU to take a thread that this one leaves waiting. It
    /// asks the next one if there are more.
    fn share(&mut self) {
        if let Some(cpu) = (0..CPUS).find(|&cpu| self.cpus[cpu].idle) {
            self.cpus[cpu].idle = false;
            self.hardware.wake(cpu);
        }
    }

    /// Whether the thread that this CPU woke last is the only one waiting.
    fn only_hint_waits(&self, cpu: usize) -> bool {
        self.ring.first != NONE && self.ring.first == self.ring.last && {
            let List { first, last } = self.slots.budget(self.ring.first).runnable;
            first == last && self.slots.resolve(self.cpus[cpu].hint) == Some(first)
        }
    }

    pub(super) fn yield_now(&mut self, index: Index) {
        self.detach(index);
        self.cpus[self.cpu].turn_end = 0;
        self.leave_turn(0);
        self.enqueue(index, false);
    }

    pub(super) fn set_timer(&mut self, index: Index, deadline: u64) {
        let thread = self.slots.thread_mut(index);
        thread.deadline = deadline;
        thread.timed = true;
        let later = self
            .slots
            .iter(self.timers, Role::Timer)
            .find(|&other| self.slots.thread(other).deadline > deadline)
            .unwrap_or(NONE);
        let mut timers = self.timers;
        self.slots
            .insert_before(&mut timers, Role::Timer, later, index);
        self.timers = timers;
    }

    fn cancel_timer(&mut self, index: Index) {
        if core::mem::take(&mut self.slots.thread_mut(index).timed) {
            let mut timers = self.timers;
            self.slots.unlink(&mut timers, Role::Timer, index);
            self.timers = timers;
        }
    }

    fn first_deadline(&self) -> u64 {
        match self.timers.first {
            NONE => FOREVER,
            first => self.slots.thread(first).deadline,
        }
    }

    fn is_late(&self, now: u64) -> bool {
        self.first_deadline() <= now
    }

    /// Only a receive can time out.
    fn expire(&mut self, now: u64) {
        while self.is_late(now) {
            let index = self.timers.first;
            let State::Receiving(channel) = self.slots.thread(index).state else {
                panic!("only a receiver has a deadline");
            };
            on_list!(
                self.slots,
                channel(channel).receivers,
                unlink(Role::Queue, index)
            );
            self.complete(index, Err(Error::TimedOut));
        }
    }

    /// Decide what this CPU does until its next event.
    pub fn next(&mut self, cpu: usize) -> Next {
        self.cpu = cpu;
        if self.threads == 0 && self.stopped.is_none() {
            self.stopped = Some(0);
        }
        if let Some(code) = self.stopped {
            return Next::Stop { code };
        }
        let now = self.hardware.now();
        let state = self.cpus[cpu];
        let mut chosen = state.current;
        if chosen != NONE && now >= state.turn_end {
            self.pause(chosen, now);
            chosen = NONE;
        }
        if chosen == NONE {
            // The hint stays until this CPU has room for it. A server that
            // has just answered goes on until it waits, and then its client
            // runs.
            let hint = core::mem::take(&mut self.cpus[cpu].hint);
            let ready = self.slots.resolve(hint).filter(|&index| {
                now < state.turn_end && self.slots.thread(index).state == State::Ready
            });
            if ready.is_none() || !state.lent {
                self.leave_turn(now);
            }
            if let Some(index) = ready
                && let budget = self.slots[index].budget
                && (state.lent || self.time_left(budget) > 0)
            {
                self.dequeue(index);
                if !state.lent {
                    self.begin_turn(budget, now);
                }
                chosen = index;
            }
        }
        if self.is_late(now) {
            if chosen != NONE {
                self.pause(chosen, now);
                chosen = NONE;
            }
            self.interrupting = true;
            self.expire(now);
            self.interrupting = false;
        }
        if chosen == NONE && self.ring.first != NONE {
            chosen = self.take_turn(now);
        }
        self.cpus[cpu].current = chosen;
        if chosen == NONE {
            self.cpus[cpu].idle = true;
            return Next::Idle {
                deadline: self.first_deadline(),
            };
        }
        let mut deadline = self.cpus[cpu].turn_end.min(self.first_deadline());
        if now < self.cpus[cpu].patience && self.only_hint_waits(cpu) {
            deadline = deadline.min(self.cpus[cpu].patience);
        } else if self.ring.first != NONE {
            self.share();
        }
        self.cpus[cpu].since = now;
        let thread = self.slots.thread_mut(chosen);
        thread.state = State::Running(cpu);
        let (context, space) = (thread.context, thread.space);
        Next::Run {
            context,
            root: self.slots.space(space).root,
            deadline,
        }
    }

    /// The first thread of the first budget begins or continues a turn.
    fn take_turn(&mut self, now: u64) -> Index {
        loop {
            let budget = self.ring.first;
            let index = self.slots.budget(budget).runnable.first;
            let paused = self.slots.resolve(self.slots.thread(index).turn);
            self.dequeue(index);
            self.go_last(budget);
            let turn = paused.unwrap_or(budget);
            if turn == budget || self.time_left(turn) > 0 {
                self.begin_turn(turn, now);
                return index;
            }
            // Others have used up the turn that it was lent. It has lost its
            // place in front, but not its own turn.
            self.enqueue(index, false);
        }
    }
}
