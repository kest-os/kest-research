//! Who gets the CPU, and for how long.

use super::audit::audit;
use super::calls::{CHILD_SHARE, Child, Rig, TURN};
use super::machine::{enter, resume};
use super::random::{Random, variable};
use crate::context::{R12, R13, RAX, RDI, RDX, RSI};
use crate::hardware::Hardware;
use crate::kernel::slots::{Index, unpack};
use crate::kernel::{Cpu, Event, Next, SHARE_TIME, SLICE};
use kest_abi::{Call, Error, FOREVER, Message, rights};
use std::vec;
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

    /// Who computes next on the first CPU and for how long, `count` times.
    fn spells(&mut self, count: usize) -> Vec<(Index, u64)> {
        let spell = |_| {
            let Next::Run { deadline, .. } = resume(&mut self.kernel, 0) else {
                panic!("a program always computes");
            };
            let time = deadline - self.kernel.hardware.time;
            let current = self.kernel.cpus[0].current;
            self.kernel.hardware.time = deadline;
            enter(&mut self.kernel, 0, Event::Tick);
            audit(&self.kernel);
            (current, time)
        };
        (0..count).map(spell).collect()
    }

    /// Who has the first CPU next.
    fn runs(&mut self) -> Index {
        assert!(matches!(resume(&mut self.kernel, 0), Next::Run { .. }));
        self.kernel.cpus[0].current
    }

    /// Let everyone compute until it is the turn of `thread`.
    fn compute_until(&mut self, thread: Index) {
        for _ in 0..100 {
            if self.runs() == thread {
                return;
            }
            self.spells(1);
        }
        panic!("thread {thread} has no turn");
    }

    /// Which of the first program's children gave the first CPU its turn,
    /// even if that came from a budget inside. None if it has ended.
    fn payer(&self) -> Option<Index> {
        let slots = &self.kernel.slots;
        let above = slots.handle(unpack(self.budget)).object.index;
        let mut budget = slots.resolve(self.kernel.cpus[0].turn)?;
        while slots[budget].budget != above {
            budget = slots[budget].budget;
        }
        Some(budget)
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
    let mut steps = 0;
    while current(&mut rig) == client.thread {
        steps += 1;
        assert!(steps < 100, "the client keeps its turn");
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
    rig.compute_until(client.thread);
    // The client lends its turn, which its own driver then uses up.
    rig.start(client.thread, Call::Call, &[service, 0]);
    assert_eq!(rig.runs(), server.thread);
    enter(&mut rig.kernel, 0, Event::Line(4));
    assert_eq!(rig.runs(), driver);
    rig.spells(1);
    // The server waits for its next turn like everyone else.
    assert_eq!(rig.runs(), one.thread);
    enter(&mut rig.kernel, 0, Event::Tick);
}

#[test]
fn a_lent_turn_ends_with_the_budget_that_lent_it() {
    let mut rig = Rig::with(1000, 400);
    let (server, client, one) = (rig.child(0), rig.child(0), rig.child(0));
    let _busy = rig.another(&server);
    let driver = rig.child(0);
    let calls = rig.make(Call::ChannelCreate, &[rig.budget]);
    let port = rig.give(&server, calls, rights::RECEIVE, 0);
    let service = rig.give(&client, calls, rights::CALL, 1);
    let line = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.make(Call::InterruptCreate, &[rig.machine, 4, line, 1]);
    let events = rig.give(&driver, line, rights::RECEIVE, 0);
    let lender = rig.give(&driver, client.budget, rights::DESTROY, 0);
    rig.start(server.thread, Call::Receive, &[port, FOREVER]);
    rig.start(driver.thread, Call::Receive, &[events, FOREVER]);
    rig.schedule(client.thread);
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    rig.compute_until(client.thread);
    rig.start(client.thread, Call::Call, &[service, 0]);
    assert_eq!(rig.runs(), server.thread);
    enter(&mut rig.kernel, 0, Event::Line(4));
    assert_eq!(rig.runs(), driver.thread);
    rig.start(driver.thread, Call::Destroy, &[lender]);
    rig.start(driver.thread, Call::Receive, &[events, FOREVER]);
    // The server waits for its next turn like everyone else.
    assert_eq!(rig.runs(), one.thread);
    enter(&mut rig.kernel, 0, Event::Tick);
}

/// A client whose turns last three and a half slices and two servers with
/// short ones, which may be threads `together` in one space. Only the client's
/// threads do not wait. Returns them, the servers and the client's names for
/// these.
fn client_and_servers<const N: usize>(
    rig: &mut Rig,
    together: bool,
) -> ([Index; N], [Index; 2], [u64; 2]) {
    let client = rig.child_with(0, 7 * SLICE / SHARE_TIME / 2);
    let first = rig.child_with(0, 10);
    let other = rig.child_with(0, 10);
    let second = if together {
        (&first, rig.another(&first))
    } else {
        (&other, other.thread)
    };
    let servers = [(&first, first.thread), second].map(|(child, thread)| {
        let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
        let port = rig.give(child, channel, rights::RECEIVE, 0);
        rig.start(thread, Call::Receive, &[port, FOREVER]);
        (thread, rig.give(&client, channel, rights::CALL, 1))
    });
    let threads = std::array::from_fn(|index| match index {
        0 => client.thread,
        _ => rig.another(&client),
    });
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    (threads, servers.map(|s| s.0), servers.map(|s| s.1))
}

#[test]
fn a_lent_turn_lasts_as_long_as_one_that_is_kept() {
    let mut rig = Rig::new();
    let busy = rig.child_with(0, 10).thread;
    let ([client], [server, _], [service, _]) = client_and_servers(&mut rig, false);
    rig.start(client, Call::Call, &[service, 0]);
    let short = 10 * SHARE_TIME;
    let lent = [SLICE, SLICE, SLICE, SLICE / 2].map(|time| (server, time));
    assert_eq!(rig.spells(4), lent);
    // Then it waits for its own turns like everyone else.
    let own = [(busy, short), (server, short)];
    assert_eq!(rig.spells(4), [own, own].concat());
}

#[test]
fn servers_take_part_in_the_turn_that_they_were_lent() {
    for together in [false, true] {
        let mut rig = Rig::new();
        let (threads, servers, services) = client_and_servers(&mut rig, together);
        let [first, second, busy] = threads;
        rig.start(first, Call::Call, &[services[0], 0]);
        assert_eq!(rig.spells(1), [(servers[0], SLICE)]);
        // The next thread of the client also calls a server.
        rig.start(second, Call::Call, &[services[1], 0]);
        assert_eq!(rig.spells(1), [(servers[1], SLICE)]);
        assert_eq!(rig.spells(2), [(busy, SLICE), (servers[0], SLICE / 2)]);
    }
}

/// What a server does next.
#[derive(Clone, Copy)]
enum Step {
    Receive,
    Compute(u64),
    Reply,
}

#[test]
fn lent_time_is_that_of_the_lender_alone() {
    for servers in 1..4 {
        // The client's threads do nothing but call. Each finds a server that
        // waits. The servers' budget also has a thread that computes.
        let request = TURN / 2;
        let mut rig = Rig::new();
        let shares = [50, 50, 3 * SLICE / SHARE_TIME];
        let children = shares.map(|share| rig.child_with(0, share));
        let budgets = children.each_ref().map(|child| {
            let handle = rig.kernel.slots.handle(unpack(child.budget));
            handle.object.index
        });
        let [_, server, client] = children;
        let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
        let port = rig.give(&server, channel, rights::RECEIVE, 0);
        let service = rig.give(&client, channel, rights::CALL, 1);
        let mut steps = vec![(server.thread, Step::Receive)];
        let mut callers = vec![client.thread];
        for _ in 1..servers {
            steps.push((rig.another(&server), Step::Receive));
            callers.push(rig.another(&client));
        }
        rig.another(&server);
        let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
        rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);

        let mut spent = [0; 3];
        let laps = 100;
        let end = rig.kernel.hardware.time + laps * shares.iter().sum::<u64>() * SHARE_TIME;
        while rig.kernel.hardware.time < end {
            let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
                panic!("a program always computes");
            };
            let Cpu { current, turn, .. } = rig.kernel.cpus[0];
            let mut time = deadline - rig.kernel.hardware.time;
            let step = steps.iter_mut().find(|step| step.0 == current);
            let call = match step.map(|step| &mut step.1) {
                Some(step @ Step::Receive) => {
                    *step = Step::Compute(request);
                    Some([Call::Receive as u64, port, FOREVER])
                }
                Some(step @ Step::Reply) => {
                    *step = Step::Receive;
                    Some([Call::Reply as u64, rig.kernel.register(current, R12), 0])
                }
                Some(step @ &mut Step::Compute(work)) => {
                    time = time.min(work);
                    *step = match work - time {
                        0 => Step::Reply,
                        work => Step::Compute(work),
                    };
                    None
                }
                None if callers.contains(&current) => Some([Call::Call as u64, service, 0]),
                None => None,
            };
            if let Some(call) = call {
                for (register, value) in [RAX, RDI, RSI].into_iter().zip(call) {
                    rig.kernel.set_register(current, register, value);
                }
                enter(&mut rig.kernel, 0, Event::Call);
                continue;
            }
            let turn = rig.kernel.slots.resolve(turn);
            let budget = budgets.iter().position(|&budget| Some(budget) == turn);
            spent[budget.unwrap()] += time;
            rig.kernel.hardware.time += time;
            enter(&mut rig.kernel, 0, Event::Tick);
        }
        for (spent, share) in spent.iter().zip(shares) {
            let turns = spent / (share * SHARE_TIME);
            assert!(
                turns.abs_diff(laps) <= 2,
                "{servers} servers, {share} shares had {turns} turns"
            );
        }
    }
}

#[test]
fn time_follows_shares() {
    let mut rig = Rig::new();
    let shares = [10, 40, 200, 500];
    let children = shares.map(|share| rig.child_with(0, share));
    let budgets = children.map(|child| child.budget);
    let spent = rig.compete(&[], &budgets, 40 * 750 * SHARE_TIME);
    for (spent, share) in spent.iter().zip(shares) {
        assert_eq!(*spent, 40 * share * SHARE_TIME);
    }
}

#[test]
fn threads_of_a_long_turn_change_within_it() {
    let mut rig = Rig::new();
    // Its turns last three and a half slices.
    let share = 7 * SLICE / SHARE_TIME / 2;
    let (many, one) = (rig.child_with(0, share), rig.child(0));
    let threads = [many.thread, rig.another(&many), rig.another(&many)];
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    let spells = rig.spells(12);
    let first = spells.iter().position(|spell| spell.0 == one.thread);
    let turn = &spells[first.unwrap() + 1..][..5];
    let times: Vec<u64> = turn.iter().map(|spell| spell.1).collect();
    assert_eq!(times, [SLICE, SLICE, SLICE, SLICE / 2, TURN]);
    assert_eq!(turn[4].0, one.thread);
    for thread in threads {
        assert!(turn[..3].iter().any(|spell| spell.0 == thread));
    }
}

#[test]
fn a_budget_gains_nothing_from_children() {
    // Without shares of their own they run on the turns of the one above.
    for share in [0, 9] {
        let mut rig = Rig::with(3000, 2000);
        let one = rig.child(0);
        let above = rig.make(Call::BudgetCreate, &[rig.budget, 400, 400, CHILD_SHARE]);
        let mut budgets = vec![one.budget];
        for _ in 0..10 {
            let budget = rig.make(Call::BudgetCreate, &[above, 20, 20, share]);
            let space = rig.make(Call::SpaceCreate, &[budget, 0]);
            rig.make(Call::ThreadCreate, &[space, 0x1000, 0x2000, 0]);
            budgets.push(budget);
        }
        let spent = rig.compete(&[], &budgets, 400 * TURN);
        let many: u64 = spent[1..].iter().sum();
        assert!(many <= spent[0] + TURN, "{many} against {}", spent[0]);
        // Nor do the children lose anything to each other.
        for part in &spent[1..] {
            assert!(part.abs_diff(many / 10) <= TURN, "{spent:?}");
        }
    }
}

#[test]
fn a_clock_that_ticks_gives_no_thread_of_a_long_turn_more_of_it() {
    for period in [SLICE / 50, SLICE / 5, SLICE - 1, SLICE + 1] {
        let mut rig = Rig::with(3000, 2000);
        let clock = rig.child(0);
        let ticker = rig.ticker(&clock, clock.thread, 1000, period);
        // Its turns last three slices.
        let share = 3 * SLICE / SHARE_TIME;
        let above = rig.make(Call::BudgetCreate, &[rig.budget, 400, 400, share]);
        let budgets = [0; 3].map(|_| {
            let budget = rig.make(Call::BudgetCreate, &[above, 20, 20, 0]);
            let space = rig.make(Call::SpaceCreate, &[budget, 0]);
            rig.make(Call::ThreadCreate, &[space, 0x1000, 0x2000, 0]);
            budget
        });
        let spent = rig.compete(&[ticker], &budgets, 60 * SLICE);
        for part in &spent {
            let difference = part.abs_diff(spent[0]);
            assert!(difference <= SLICE, "ticks of {period} ns gave {spent:?}");
        }
    }
}

#[test]
fn a_share_is_taken_from_the_budget_above_and_returns() {
    let mut rig = Rig::new();
    let shares = |rig: &mut Rig, budget| {
        let result = rig.call(rig.init, Call::Inspect, &[budget]).unwrap();
        [result[R12], result[R13]]
    };
    let above = rig.make(Call::BudgetCreate, &[rig.budget, 100, 100, 10]);
    assert_eq!(shares(&mut rig, above), [10, 0]);
    let init = rig.init;
    // Something must remain, because its own threads need it too.
    for share in [10, 11, u64::MAX] {
        let refused = rig.call(init, Call::BudgetCreate, &[above, 1, 1, share]);
        assert_eq!(refused, Err(Error::Limit));
    }
    let part = rig.make(Call::BudgetCreate, &[above, 10, 10, 9]);
    let none = rig.make(Call::BudgetCreate, &[part, 5, 5, 0]);
    assert_eq!(shares(&mut rig, above), [10, 9]);
    let refused = rig.call(init, Call::BudgetCreate, &[none, 1, 1, 1]);
    assert_eq!(refused, Err(Error::Limit), "it has none to give");
    rig.call(init, Call::Destroy, &[part]).unwrap();
    assert_eq!(shares(&mut rig, above), [10, 0]);
}

/// What the random programs may do with their own channel and all others.
const PORT: u64 = rights::RECEIVE | rights::DUPLICATE;
const OTHER: u64 = rights::SIGNAL | rights::CALL | rights::DUPLICATE;

/// A thread that does something at random between spells of computing, or
/// that only computes.
#[derive(Clone)]
struct Actor {
    thread: Index,
    computes: bool,
    /// Its budget, and a number for that and for each one above it.
    budget: u64,
    inside: Vec<usize>,
    /// The budget that it took from its own and has not ended yet.
    child: Option<(u64, usize)>,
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
    /// The first thread of the program that owns the channel numbered `id`.
    fn new(rig: &mut Rig, child: &Child, channels: &[u64], id: usize) -> Self {
        Self {
            thread: child.thread,
            computes: false,
            budget: rig.give(child, child.budget, rights::USE | rights::DUPLICATE, 0),
            inside: vec![id],
            child: None,
            port: rig.give(child, channels[id], PORT, 0),
            others: channels
                .iter()
                .map(|&channel| rig.give(child, channel, OTHER, 1))
                .collect(),
            work: 0,
            receives: false,
            token: 0,
        }
    }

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

    /// Take a budget with a `share` from its own and start a program there,
    /// if there is room for that. Both get the number `id`.
    fn divide(&mut self, rig: &mut Rig, share: u64, id: usize) -> Result<Self, Error> {
        let mut make = |call, arguments: &[u64]| Ok(rig.call(self.thread, call, arguments)?[RDI]);
        let budget = make(Call::BudgetCreate, &[self.budget, 25, 45, share])?;
        self.child = Some((budget, id));
        let space = make(Call::SpaceCreate, &[budget, 0])?;
        let mut give = |handle, rights| {
            let copy = make(Call::Duplicate, &[handle, rights, 0])?;
            make(Call::Grant, &[space, copy])
        };
        let mut actor = Self {
            budget: give(budget, rights::ALL)?,
            child: None,
            port: give(self.port, PORT)?,
            work: 0,
            receives: false,
            token: 0,
            ..self.clone()
        };
        for other in &mut actor.others {
            *other = give(*other, OTHER)?;
        }
        actor.inside.push(id);
        let thread = make(Call::ThreadCreate, &[space, 0x1000, 0x2000, 0])?;
        make(Call::Close, &[space])?;
        actor.thread = rig.kernel.slots.handle(unpack(thread)).object.index;
        rig.call(self.thread, Call::Close, &[thread])?;
        Ok(actor)
    }

    /// The most shares that it could take from its own budget.
    fn most(&self, rig: &mut Rig) -> u64 {
        let own = rig.call(self.thread, Call::Inspect, &[self.budget]);
        own.map_or(0, |own| (own[R12] - own[R13]).saturating_sub(1))
    }
}

/// A budget cannot have more than its share by giving it to others that end.
#[test]
fn a_budget_gains_nothing_from_children_that_end() {
    let mut rig = Rig::with(3000, 2000);
    let other = rig.child(0);
    let above = rig.child_of([200, 200, CHILD_SHARE], 0);
    let channel = rig.make(Call::ChannelCreate, &[rig.budget]);
    let mut above = Actor::new(&mut rig, &above, &[channel], 0);
    let mut below = None;
    let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
    rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
    let before = rig.cpu_time(&[other.budget])[0];
    let end = rig.kernel.hardware.time + 100 * TURN;
    while rig.kernel.hardware.time < end {
        let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
            panic!("a program always computes");
        };
        let current = rig.kernel.cpus[0].current;
        // Both act just before their time is over.
        let acts = current != other.thread && rig.kernel.hardware.time + SHARE_TIME < deadline;
        rig.kernel.hardware.time = deadline - if acts { SHARE_TIME / 2 } else { 0 };
        enter(&mut rig.kernel, 0, Event::Tick);
        if acts && current == above.thread {
            below = Some(above.divide(&mut rig, CHILD_SHARE - 1, 1).unwrap());
            let until = rig.kernel.hardware.time + 2 * TURN;
            rig.start(current, Call::Receive, &[above.port, until]);
        } else if acts {
            let below = below.take().expect("nobody else computes");
            rig.start(current, Call::Destroy, &[below.budget]);
        }
        audit(&rig.kernel);
    }
    let had = rig.cpu_time(&[other.budget])[0] - before;
    assert!(had >= 49 * TURN, "it had {had} of {} ns", 100 * TURN);
}

/// Whatever the others do, a budget whose threads only compute gets its
/// share of the CPU. In every lap that is exactly its turn, and nobody gets
/// more than that, whichever budgets come and go inside.
#[test]
fn nothing_takes_time_from_a_budget_that_computes() {
    let first = variable("KEST_SEED", 1);
    for seed in first..first + 100 {
        let mut random = Random::new(seed);
        let mut rig = Rig::with(3000, 2500);
        let count = 2 + random.below(5);
        let computing = 1 + random.below(count) as usize;
        let mut shares: Vec<u64> = (0..count).map(|_| 10 + random.below(90)).collect();
        if random.chance(50) {
            // Such a turn lasts longer than a slice.
            shares[count as usize - 1] += random.below(390);
        }
        let children: Vec<Child> = shares
            .iter()
            .map(|&share| rig.child_of([200, 200, share], 0))
            .collect();
        let all: u64 = shares.iter().sum();
        let channels: Vec<u64> = children
            .iter()
            .map(|_| rig.make(Call::ChannelCreate, &[rig.budget]))
            .collect();
        let last = channels[channels.len() - 1];
        rig.make(Call::InterruptCreate, &[rig.machine, 4, last, 1]);
        let mut actors = Vec::new();
        for (index, child) in children.iter().enumerate() {
            let actor = Actor {
                computes: index < computing,
                ..Actor::new(&mut rig, child, &channels, index)
            };
            for _ in 0..random.below(4) {
                actors.push(Actor {
                    thread: rig.another(child),
                    ..actor.clone()
                });
            }
            actors.push(actor);
        }
        let quiet = rig.make(Call::ChannelCreate, &[rig.budget]);
        rig.start(rig.init, Call::Receive, &[quiet, FOREVER]);
        let mut budgets = children.len();
        let handles: Vec<u64> = children[..computing].iter().map(|c| c.budget).collect();
        let before = rig.cpu_time(&handles);
        let paying = children
            .iter()
            .map(|child| rig.kernel.slots.handle(unpack(child.budget)).object.index);
        let paying: Vec<Index> = paying.collect();
        let start = rig.kernel.lap;
        let mut lap = start;
        let mut spent = vec![0; paying.len()];
        let mut pays = 0;
        // Everyone has had a turn after this long.
        let time = 40 * all * SHARE_TIME;
        let end = rig.kernel.hardware.time + time;
        while rig.kernel.hardware.time < end {
            let Next::Run { deadline, .. } = resume(&mut rig.kernel, 0) else {
                panic!("a budget computes");
            };
            if rig.kernel.lap != lap {
                for (index, (spent, share)) in spent.iter_mut().zip(&shares).enumerate() {
                    let had = core::mem::take(spent);
                    let turn = share * SHARE_TIME;
                    assert!(
                        had == turn || had < turn && (index >= computing || lap == start),
                        "KEST_SEED={seed}: budget {index} had {had} of {turn} ns in lap {lap}"
                    );
                }
                lap = rig.kernel.lap;
            }
            if let Some(payer) = rig.payer() {
                pays = paying.iter().position(|&index| index == payer).unwrap();
            }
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
            spent[pays] += spell;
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
                if random.chance(25) {
                    // Budgets come and go, with all that is in them.
                    enter(&mut rig.kernel, 0, Event::Tick);
                    let ended = if let Some((budget, id)) = actor.child.take() {
                        rig.start(current, Call::Destroy, &[budget]);
                        rig.start(current, Call::Close, &[budget]);
                        id
                    } else if actor.inside.len() > 1 && random.chance(50) {
                        rig.start(current, Call::Destroy, &[actor.budget]);
                        *actor.inside.last().unwrap()
                    } else {
                        budgets += 1;
                        let most = actor.most(&mut rig);
                        let share = random.below(most + 1);
                        if let Ok(new) = actor.divide(&mut rig, share, budgets) {
                            actors.push(new);
                        }
                        continue;
                    };
                    actors.retain(|actor| !actor.inside.contains(&ended));
                    continue;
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
        for ((after, before), share) in after.iter().zip(before).zip(&shares) {
            let had = after - before;
            assert!(
                had + 2 * share * SHARE_TIME >= time / all * share,
                "KEST_SEED={seed}: {share} of {all} shares had {had} of {time} ns"
            );
        }
    }
}
