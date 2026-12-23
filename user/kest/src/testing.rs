//! What the tests of the contracts share.

pub mod partner;

use crate::object::{Budget, Channel, Memory, Message, Space};
use crate::{Result, now, rights, thread};

/// Something that was tested, or what went wrong.
pub type Outcome<T = ()> = core::result::Result<T, &'static str>;

pub fn ensure(condition: bool, promise: &'static str) -> Outcome {
    if condition { Ok(()) } else { Err(promise) }
}

/// Tells the runner which promises of a contract hold, each by its name.
pub struct Report {
    contract: &'static str,
    /// Printed when a promise is broken, so that the same random requests can
    /// be made again. Zero if the test makes no random requests.
    seed: u64,
    held: u64,
}

/// A promise did not hold, and the report has said so.
pub struct Broken;

impl Report {
    pub const fn new(contract: &'static str, seed: u64) -> Self {
        Self {
            contract,
            seed,
            held: 0,
        }
    }

    /// Stop unless the promise has held so far.
    pub fn still<T>(&self, promise: &str, outcome: Outcome<T>) -> core::result::Result<T, Broken> {
        outcome.map_err(|reason| {
            let Self { contract, seed, .. } = self;
            if *seed == 0 {
                crate::println!("check {contract}: {promise}: {reason}");
            } else {
                crate::println!("check {contract}: {promise}: {reason} (seed {seed})");
            }
            Broken
        })
    }

    /// The promise has held to the end of its test.
    pub fn holds<T>(
        &mut self,
        promise: &str,
        outcome: Outcome<T>,
    ) -> core::result::Result<T, Broken> {
        let result = self.still(promise, outcome)?;
        crate::println!("check {}: {promise} ok", self.contract);
        self.held += 1;
        Ok(result)
    }

    /// Every promise held.
    pub fn finish(self) {
        crate::println!("checks passed={} failed=0", self.held);
    }
}

/// Numbers that a seed repeats. The seed must not be zero.
pub struct Random(pub u64);

impl Random {
    pub fn number(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.number() >> 11) as usize % limit
    }
}

/// Ends budgets while the test does something else, such as waiting for the
/// answer of a provider that uses memory from one of them.
pub struct Thief(Channel);

impl Thief {
    pub fn new(space: &Space, budget: &Budget) -> Result<Self> {
        let channel = budget.channel()?;
        let listen = channel.duplicate(rights::RECEIVE)?;
        thread::spawn(space, budget, steal, listen.into_raw())?;
        Ok(Self(channel))
    }

    /// End `budget` after this many nanoseconds.
    pub fn take(&self, budget: Budget, after: u64) -> Result<()> {
        self.0.call_with(budget.into_raw(), [after, 0, 0, 0])?;
        Ok(())
    }
}

extern "C" fn steal(listen: u64) -> ! {
    let listen = Channel::from_raw(listen);
    while let Ok(message) = listen.receive(crate::FOREVER) {
        if let Message::Call {
            words: [after, ..],
            handle: Some(budget),
            token,
            ..
        } = message
        {
            let end = now() + after;
            let _ = token.reply([0; 4]);
            while now() < end {
                core::hint::spin_loop();
            }
            let _ = Budget::from_raw(budget.into_raw()).destroy();
        }
    }
    crate::end_thread()
}

/// The promise that [`Thief`] is for.
pub const TAKEN: &str = "a write that loses its memory says whether it changed anything";
/// How often to take memory away from a write, each time a bit later.
pub const THEFTS: usize = 40;

/// Clients that every provider must have room for.
const CLIENTS: u64 = 32;
/// Enough to fill a provider that has more room.
const CROWD: u64 = 256;
/// No test uses badges this high for anything else.
const FIRST_BADGE: u64 = 1 << 32;

/// The promise that [`visitors`] checks.
pub const VISITORS: &str = "clients that have ended make room for others";

/// Let far more clients attach than any provider has room for, but end each
/// one before the next. `attach` is the request.
pub fn visitors(service: &Channel, budget: &Budget, attach: u64) -> Outcome {
    let failed = |_| "no visitor for the test";
    for visitor in 0..CROWD {
        let own = budget.create(2, 4).map_err(failed)?;
        let lent = own.memory(1).map_err(failed)?.into_raw();
        // No other test uses these badges, so each is new to the provider.
        let badge = FIRST_BADGE + CROWD + visitor;
        let client = service.badged(rights::CALL, badge).map_err(failed)?;
        let answer = client.call_with(lent, [attach, 0, 0, 0]);
        let ([status, ..], _) = answer.map_err(|_| "a visitor ended the provider")?;
        ensure(status == 0, "a visitor found no room")?;
        own.destroy().map_err(failed)?;
    }
    Ok(())
}

/// Attach clients beside the `known` ones until the provider refuses one.
/// `attach` is the request, and `busy` is how it must be refused.
pub fn crowd(service: &Channel, memory: &Memory, known: u64, attach: u64, busy: u64) -> Outcome {
    for client in known..CROWD {
        let lent = memory.duplicate(rights::READ | rights::WRITE);
        let another = service.badged(rights::CALL, FIRST_BADGE + client);
        let (Ok(lent), Ok(another)) = (lent, another) else {
            return Err("no handles for the test");
        };
        let answer = another.call_with(lent.into_raw(), [attach, 0, 0, 0]);
        let ([status, ..], _) = answer.map_err(|_| "a crowd ended the provider")?;
        if status != 0 {
            ensure(client >= CLIENTS, "there is no room for 32 clients")?;
            return ensure(status == busy, "a client too many was not told so");
        }
    }
    Ok(())
}
