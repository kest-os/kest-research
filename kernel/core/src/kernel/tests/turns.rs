//! Who gets the CPU, and for how long.

use super::audit::audit;
use super::calls::{Child, Rig};
use super::machine::{enter, resume};
use super::random::{Random, variable};
use crate::context::{R12, R13, RAX, RDI, RDX, RSI};
use crate::hardware::Hardware;
use crate::kernel::slots::{Index, unpack};
use crate::kernel::{Event, Next, TURN};
use kest_abi::{Call, FOREVER, Message, rights};
use std::vec::Vec;

/// A thread that computes for `work` each time and then waits for the clock
/// until `period` has passed since it last did.
struct Ticker {
    thread: Index,
    port: u64,
    work: u64,
    period: u64,
}

impl Rig {
    /// Another thread in a child's space.
    fn another(&mut self, child: &Child) -> Index {
        let thread = self.make(Call::ThreadCreate, &[child.space, 0x1000, 0x1000, 0]);
        let index = unpack(thread);
        self.kernel.slots.handle(index).object.index
    }

    /// The CPU time that each of these budgets has had.
    fn cpu_time(&self, budgets: &[u64]) -> Vec<u64> {
        let slots = &self.kernel.slots;
        let index = |&handle: &u64| slots.handle(unpack(handle)).object.index;
        budgets
            .iter()
            .map(|budget| slots.budget(index(budget)).cpu_time)
            .collect()
    }

    fn ticker(&mut self, child: &Child, thread: Index, work: u64, period: u64) -> Ticker {
        let channel = self.make(Call::ChannelCreate, &[self.budget]);
        let port = self.give(child, channel, rights::RECEIVE, 0);
        Ticker {
            thread,
            port,
            work,
            period,
        }
    }

    /// Let the first CPU run for `time` while the first program waits and
    /// every thread but the tickers computes. Returns the CPU time that
    /// each of `budgets` had.
    fn compete(&mut self, tickers: &[Ticker], budgets: &[u64], time: u64) -> Vec<u64> {
        let quiet = self.make(Call::ChannelCreate, &[self.budget]);
        self.start(self.init, Call::Receive, &[quiet, FOREVER]);
        let before = self.cpu_time(budgets);
        let end = self.kernel.hardware.time + time;
        let mut left: Vec<u64> = tickers.iter().map(|ticker| ticker.work).collect();
        while self.kernel.hardware.time < end {
            let Next::Run { deadline, .. } = resume(&mut self.kernel, 0) else {
                panic!("a program always computes");
            };
            let now = self.kernel.hardware.time;
            let current = self.kernel.cpus[0].current;
            let ticker = tickers.iter().position(|t| t.thread == current);
            if let Some(index) = ticker.filter(|&index| now + left[index] < deadline) {
                self.kernel.hardware.time += left[index];
                let Ticker {
                    port, work, period, ..
                } = tickers[index];
                left[index] = work;
                let until = self.kernel.hardware.time + period - work;
                self.kernel.set_register(current, RAX, Call::Receive as u64);
                self.kernel.set_register(current, RDI, port);
                self.kernel.set_register(current, RSI, until);
                enter(&mut self.kernel, 0, Event::Call);
            } else {
                if let Some(index) = ticker {
                    left[index] -= deadline - now;
                }
                self.kernel.hardware.time = deadline;
                enter(&mut self.kernel, 0, Event::Tick);
            }
            audit(&self.kernel);
        }
        let after = self.cpu_time(budgets);
        after.iter().zip(before).map(|(a, b)| a - b).collect()
    }
}

#[test]
fn a_clock_that_ticks_takes_nothing_from_those_who_compute() {
    // Shorter than a turn, as long as one, longer, and out of step with it.
    for period in [TURN / 50, TURN / 5, TURN - 1, TURN, TURN + 1, 3 * TURN] {
        let mut rig = Rig::new();
        let (one, other) = (rig.child(0), rig.child(0));
        let third = rig.child(0);
        let ticker = rig.ticker(&third, third.thread, 1000, period);
        let spent = rig.compete(&[ticker], &[one.budget, other.budget], 400 * TURN);
        let difference = spent[0].abs_diff(spent[1]);
        assert!(difference <= TURN, "ticks of {period} ns gave {spent:?}");
    }
}

#[test]
fn a_thread_that_an_interrupt_wakes_spends_its_own_turn() {
    // They wake in the middle of a turn, stay as long as they can and wait
    // again before the turn is over.
    let turns = 400;
    for (work, period) in [
        (TURN / 100, TURN / 50),
        (TURN * 9 / 10, TURN),
        (TURN * 49 / 50, 2 * TURN),
        (TURN * 49 / 50, 3 * TURN),
        (2 * TURN, 3 * TURN),
    ] {
        let mut rig = Rig::new();
        let (one, other) = (rig.child(0), rig.child(0));
        let third = rig.child(0);
        let ticker = rig.ticker(&third, third.thread, work, period);
        let budgets = [one.budget, other.budget, third.budget];
        let spent = rig.compete(&[ticker], &budgets, turns * TURN);
        let fair = turns * TURN / 3;
        for budget in &spent[..2] {
            assert!(
                *budget + 2 * TURN >= fair,
                "work {work} every {period} ns gave {spent:?}"
            );
        }
        assert!(spent[0].abs_diff(spent[1]) <= 2 * TURN, "{spent:?}");
    }
}

#[test]
fn a_budget_gains_nothing_from_a_second_thread_that_wakes_often() {
    for period in [TURN / 50, TURN / 5, TURN + 1, 3 * TURN] {
        let mut rig = Rig::new();
        let (two, one) = (rig.child(0), rig.child(0));
        let thread = rig.another(&two);
        let ticker = rig.ticker(&two, thread, period / 2, period);
        let spent = rig.compete(&[ticker], &[two.budget, one.budget], 400 * TURN);
        let difference = spent[0].abs_diff(spent[1]);
        assert!(difference <= TURN, "ticks of {period} ns gave {spent:?}");
    }
}

#[test]
fn an_interrupt_is_served_at_once_even_if_others_compute() {
    let mut rig = Rig::new();
    let _busy = [rig.child(0), rig.child(0), rig.child(0)];
    let driver = rig.child(0);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.make(Call::InterruptCreate, &[rig.machine, 4, channel, 1]);
    let port = rig.give(&driver, channel, rights::RECEIVE, 0);
    rig.start(driver.thread, Call::Receive, &[port, FOREVER]);
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    for round in 0..100 {
        let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
            panic!("three programs compute");
        };
        let interrupted = rig.kernel.cpus[0].current;
        let now = rig.kernel.hardware.time;
        rig.kernel.hardware.time += (deadline - now) * (round % 10) / 10;
        enter(&mut rig.kernel, 0, Event::Line(4));
        resume(&mut rig.kernel, 0);
        assert_eq!(rig.kernel.cpus[0].current, driver.thread);
        // Its work takes a while, and then the turn before goes on.
        rig.kernel.hardware.time += 1000;
        rig.start(driver.thread, Call::Receive, &[port, FOREVER]);
        let next = resume(&mut rig.kernel, 0);
        assert_eq!(rig.kernel.cpus[0].current, interrupted);
        assert!(matches!(next, Next::Run { deadline: end, .. } if end == deadline + 1000));
        rig.kernel.hardware.time = deadline + 1000;
        enter(&mut rig.kernel, 0, Event::Tick);
    }
}

#[test]
fn an_interrupt_after_a_turn_does_not_begin_another() {
    let mut rig = Rig::new();
    let (two, one) = (rig.child(0), rig.child(0));
    let driver = rig.another(&two);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.make(Call::InterruptCreate, &[rig.machine, 4, channel, 1]);
    let port = rig.give(&two, channel, rights::RECEIVE, 0);
    rig.start(driver, Call::Receive, &[port, FOREVER]);
    rig.schedule(two.thread);
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    loop {
        let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
            panic!("two programs compute");
        };
        rig.kernel.hardware.time = deadline;
        if rig.kernel.cpus[0].current == two.thread {
            break;
        }
        enter(&mut rig.kernel, 0, Event::Tick);
    }
    enter(&mut rig.kernel, 0, Event::Line(4));
    resume(&mut rig.kernel, 0);
    assert_eq!(rig.kernel.cpus[0].current, one.thread);
    enter(&mut rig.kernel, 0, Event::Tick);
}

#[test]
fn a_budget_whose_threads_wake_each_other_has_one_turn() {
    let mut rig = Rig::new();
    let (many, one) = (rig.child(0), rig.child(0));
    let (second, _third) = (rig.another(&many), rig.another(&many));
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&many, channel, rights::RECEIVE | rights::SIGNAL, 0);
    rig.start(second, Call::Receive, &[port, FOREVER]);
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    let empty = rig.give(&many, quiet, rights::RECEIVE, 0);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    // The first thread wakes the second and waits. That one uses up the turn.
    rig.start(many.thread, Call::Signal, &[port, 1]);
    rig.start(many.thread, Call::Receive, &[empty, FOREVER]);
    let next = |rig: &mut Rig| {
        let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
            panic!("two programs compute");
        };
        let current = rig.kernel.cpus[0].current;
        rig.kernel.hardware.time = deadline;
        enter(&mut rig.kernel, 0, Event::Tick);
        current
    };
    assert_eq!(next(&mut rig), second);
    assert_eq!(next(&mut rig), one.thread);
}

#[test]
fn a_client_cannot_spend_the_turn_of_its_server() {
    let mut rig = Rig::new();
    let (server, client, busy) = (rig.child(0), rig.child(0), rig.child(0));
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.make(Call::InterruptCreate, &[rig.machine, 4, channel, 1]);
    let port = rig.give(&server, channel, rights::RECEIVE, 0);
    let service = rig.give(&client, channel, rights::CALL, 1);
    rig.start(server.thread, Call::Receive, &[port, FOREVER]);
    rig.start(client.thread, Call::Call, &[service, 0]);
    let token = rig.result(server.thread).unwrap()[R12];
    rig.start(server.thread, Call::Receive, &[port, FOREVER]);
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    let current = |rig: &mut Rig| {
        resume(&mut rig.kernel, 0);
        rig.kernel.cpus[0].current
    };
    assert_eq!(current(&mut rig), busy.thread);

    // The device is done, so the server answers and waits again.
    enter(&mut rig.kernel, 0, Event::Line(4));
    assert_eq!(current(&mut rig), server.thread);
    rig.start(server.thread, Call::Reply, &[token, 0]);
    rig.start(server.thread, Call::Receive, &[port, FOREVER]);
    // The client keeps the CPU for as long as it can.
    while current(&mut rig) == client.thread {
        rig.kernel.hardware.time = rig.kernel.cpus[0].turn_end;
        enter(&mut rig.kernel, 0, Event::Tick);
    }
    assert_eq!(current(&mut rig), busy.thread);
    enter(&mut rig.kernel, 0, Event::Line(4));
    assert_eq!(current(&mut rig), server.thread);
    enter(&mut rig.kernel, 0, Event::Tick);
}

#[test]
fn a_lent_turn_that_is_used_up_leads_to_no_other() {
    let mut rig = Rig::new();
    let (server, client, one) = (rig.child(0), rig.child(0), rig.child(0));
    let _busy = rig.another(&server);
    let driver = rig.another(&client);
    let calls = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&server, calls, rights::RECEIVE, 0);
    let service = rig.give(&client, calls, rights::CALL, 1);
    let line = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.make(Call::InterruptCreate, &[rig.machine, 4, line, 1]);
    let events = rig.give(&client, line, rights::RECEIVE, 0);
    rig.start(server.thread, Call::Receive, &[port, FOREVER]);
    rig.start(driver, Call::Receive, &[events, FOREVER]);
    rig.schedule(client.thread);
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    let next = |rig: &mut Rig, wait: bool| {
        let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
            panic!("programs compute");
        };
        if wait {
            rig.kernel.hardware.time = deadline;
            enter(&mut rig.kernel, 0, Event::Tick);
        }
        rig.kernel.cpus[0].current
    };
    // Wait for a lap in which the server's budget has had its own turn.
    while next(&mut rig, false) != client.thread {
        next(&mut rig, true);
    }
    // The client lends its turn, which its own driver then uses up.
    rig.start(client.thread, Call::Call, &[service, 0]);
    assert_eq!(next(&mut rig, false), server.thread);
    enter(&mut rig.kernel, 0, Event::Line(4));
    assert_eq!(next(&mut rig, false), driver);
    next(&mut rig, true);
    // The server waits for its next turn like everyone else.
    assert_eq!(next(&mut rig, false), one.thread);
    enter(&mut rig.kernel, 0, Event::Tick);
}

/// A thread that does something at random between spells of computing, or
/// that only computes.
struct Actor {
    thread: Index,
    computes: bool,
    /// Its budget's channel, and those of all budgets to signal and call.
    port: u64,
    others: Vec<u64>,
    /// How long it still computes.
    work: u64,
    /// Whether it waits for a message, and the call that it has to answer.
    receives: bool,
    token: u64,
}

impl Actor {
    /// Its next call after `now`.
    fn act(&mut self, random: &mut Random, now: u64) -> (Call, [u64; 3]) {
        let longest = [TURN / 5000, TURN / 10, TURN, 3 * TURN][random.below(4) as usize];
        self.work = 1 + random.below(longest);
        if self.token != 0 && random.chance(75) {
            return (Call::Reply, [core::mem::take(&mut self.token), 0, 0]);
        }
        let other = self.others[random.below(self.others.len() as u64) as usize];
        match random.below(12) {
            0..6 => {
                let longest = [TURN / 20, 3 * TURN][random.below(2) as usize];
                self.receives = true;
                (Call::Receive, [self.port, now + random.below(longest), 0])
            }
            6..9 => (Call::Signal, [other, 1, 0]),
            9 | 10 => (Call::Call, [other, 0, 1]),
            _ => (Call::Yield, [0; 3]),
        }
    }
}

/// Whatever the others do, a budget whose threads only compute gets as much
/// as if all shared the CPU equally.
#[test]
fn nothing_takes_time_from_a_budget_that_computes() {
    let first = variable("KEST_SEED", 1);
    for seed in first..first + 100 {
        let mut random = Random::new(seed);
        let mut rig = Rig::with(3000, 2500);
        let count = 2 + random.below(5);
        let computing = 1 + random.below(count) as usize;
        let children: Vec<Child> = (0..count).map(|_| rig.child(0)).collect();
        let channels: Vec<u64> = children
            .iter()
            .map(|_| rig.make(Call::ChannelCreate, &[rig.budget]))
            .collect();
        let last = channels[channels.len() - 1];
        rig.make(Call::InterruptCreate, &[rig.machine, 4, last, 1]);
        let mut actors = Vec::new();
        for (index, child) in children.iter().enumerate() {
            let port = rig.give(child, channels[index], rights::RECEIVE, 0);
            let mut others = Vec::new();
            for &channel in &channels {
                others.push(rig.give(child, channel, rights::SIGNAL | rights::CALL, 1));
            }
            for number in 0..1 + random.below(4) {
                actors.push(Actor {
                    thread: if number == 0 {
                        child.thread
                    } else {
                        rig.another(child)
                    },
                    computes: index < computing,
                    port,
                    others: others.clone(),
                    work: 0,
                    receives: false,
                    token: 0,
                });
            }
        }
        let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
        rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
        let handles: Vec<u64> = children[..computing].iter().map(|c| c.budget).collect();
        let before = rig.cpu_time(&handles);
        let time = 40 * count * TURN;
        let end = rig.kernel.hardware.time + time;
        while rig.kernel.hardware.time < end {
            let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
                panic!("a budget computes");
            };
            let current = rig.kernel.cpus[0].current;
            let actor = actors.iter_mut().find(|actor| actor.thread == current);
            let actor = actor.expect("the first program waits");
            let left = deadline - rig.kernel.hardware.time;
            let work = if actor.computes { left } else { actor.work };
            // An interrupt may come at any time, also with the clock's.
            let interrupted = random.chance(8);
            let mut spell = work.min(left);
            if interrupted && random.chance(66) {
                spell = random.below(spell + 1);
            }
            rig.kernel.hardware.time += spell;
            if !actor.computes {
                actor.work -= spell;
            }
            if interrupted {
                enter(&mut rig.kernel, 0, Event::Line(4));
            } else if actor.computes || actor.work > 0 || spell == left {
                enter(&mut rig.kernel, 0, Event::Tick);
            } else {
                let register = |register| rig.kernel.register(current, register);
                if core::mem::take(&mut actor.receives)
                    && register(RAX) == 0
                    && register(R13) == Message::Call as u64
                {
                    actor.token = register(R12);
                }
                let (call, arguments) = actor.act(&mut random, rig.kernel.hardware.now());
                rig.kernel.set_register(current, RAX, call as u64);
                for (register, argument) in [RDI, RSI, RDX].into_iter().zip(arguments) {
                    rig.kernel.set_register(current, register, argument);
                }
                enter(&mut rig.kernel, 0, Event::Call);
            }
        }
        let after = rig.cpu_time(&handles);
        for (after, before) in after.iter().zip(before) {
            let had = after - before;
            assert!(
                had + 2 * TURN >= time / count,
                "KEST_SEED={seed}: one of {count} budgets had {had} of {time} ns"
            );
        }
    }
}
