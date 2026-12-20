//! One prompt owns two reads and at most one launch per command.
//! Only a blocking request may suspend its CPU budget.

use crate::program::Outcome;

/// One full interval of the reference machine timer.
pub const TURN: u32 = 65_536;
pub const DENIED: u64 = u64::MAX;
pub const REFUSED: u64 = u64::MAX - 1;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Child {
    Fault,
    Return,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Wait {
    Paused,
    Input,
    Launch(Child),
    Exhausted,
    Cancelled,
}

pub enum Role<'a> {
    Ordinary,
    Prompt(&'a mut Session),
    /// The supervisor has withdrawn the dependent's next resume.
    CancelOnEntry,
}

pub struct Session {
    reads: u8,
    launch: bool,
    ticks: u32,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            reads: 0,
            launch: false,
            ticks: TURN,
        }
    }
}

impl Session {
    pub fn ticks(&self) -> u32 {
        self.ticks
    }

    /// The supervisor passes a request only for the running owner.
    /// A blocked owner cannot issue a second request until it resumes.
    pub fn request(
        &mut self,
        handle: u64,
        id: u64,
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        if self.ticks == 0 {
            return Err(DENIED);
        }
        let wait = match handle {
            2 if self.reads < 2 => {
                self.reads += 1;
                self.launch = true;
                Wait::Input
            }
            3 if self.launch => {
                self.launch = false;
                Wait::Launch(match id {
                    1 => Child::Fault,
                    2 => Child::Return,
                    _ => return Err(REFUSED),
                })
            }
            _ => return Err(DENIED),
        };
        // Charge at least one tick even for back-to-back requests.
        self.ticks = remaining().min(self.ticks - 1);
        Ok(if self.ticks == 0 {
            Wait::Exhausted
        } else {
            wait
        })
    }
}

/// A successful cleanup leaves zero charged frames. An uncertain release
/// is fatal and never produces a reply.
pub fn reply(outcome: Outcome, reclaimed: u32) -> u64 {
    let (kind, value) = match outcome {
        Outcome::Exit(value) => (0u64, value),
        Outcome::Fault(vector) => (1, vector),
        Outcome::Deadline => (2, 0),
    };
    (u64::from(reclaimed) << 40) | (kind << 32) | u64::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_commands_cannot_mint_more_launches_or_time() {
        let mut session = Session::default();
        assert_eq!(session.request(3, 1, || panic!()), Err(DENIED));
        for (id, child) in [(1, Child::Fault), (2, Child::Return)] {
            let before = session.ticks();
            assert_eq!(session.request(2, 0, || before), Ok(Wait::Input));
            assert_eq!(session.ticks(), before - 1);
            assert_eq!(
                session.request(3, id, || before - 8),
                Ok(Wait::Launch(child))
            );
            assert_eq!(session.ticks(), before - 8);
            assert_eq!(session.request(3, id, || panic!()), Err(DENIED));
        }
        assert_eq!(session.request(2, 0, || panic!()), Err(DENIED));
        assert_eq!(session.ticks(), 65_520);
    }

    #[test]
    fn a_bad_id_spends_the_attempt_but_never_suspends_the_caller() {
        for bad in [0, 3, 0x1_0000_0001, u64::MAX] {
            let mut session = Session::default();
            assert_eq!(session.request(2, 0, || 100), Ok(Wait::Input));
            assert_eq!(session.request(0x1_0000_0003, 1, || panic!()), Err(DENIED));
            assert_eq!(session.request(3, bad, || panic!()), Err(REFUSED));
            assert_eq!(session.request(3, 2, || panic!()), Err(DENIED));
            assert_eq!(session.ticks(), 100);
        }
    }

    #[test]
    fn expiry_wins_before_input_or_launch() {
        for left in [0, 1, 2, 65_535, 65_536] {
            let mut session = Session::default();
            let read = session.request(2, 0, || left);
            if left == 0 {
                assert_eq!(read, Ok(Wait::Exhausted));
            } else {
                assert_eq!(read, Ok(Wait::Input));
                assert_eq!(session.request(3, 2, || 0), Ok(Wait::Exhausted));
            }
            assert_eq!(session.ticks(), 0);
            assert_eq!(session.request(2, 0, || panic!()), Err(DENIED));
        }
    }

    #[test]
    fn a_result_keeps_all_exit_bits_separate_from_the_stop_and_charge() {
        assert_eq!(reply(Outcome::Exit(u32::MAX), 6), 0x0600_ffff_ffff);
        assert_eq!(reply(Outcome::Fault(6), 6), 0x0601_0000_0006);
        assert_eq!(reply(Outcome::Deadline, 6), 0x0602_0000_0000);
    }
}
