//! Starting another program.

use crate::elf::Program;
use crate::map::Mapping;
use crate::object::{Budget, Channel, Space};
use crate::{Error, PAGE, Result, rights};
use kest_abi::startup::{self, names};

pub const STACK_TOP: u64 = 0xc0_0000;
/// The page below the stack stays unmapped.
pub const STACK_PAGES: u64 = 16;

/// How to start a program.
pub struct Launch<'a> {
    /// This program's own space, to fill the new program's memory.
    pub space: &'a Space,
    /// Pays for everything. Destroying it stops the program.
    pub budget: &'a Budget,
    /// Learns about exits and faults. The new program cannot reach it.
    pub supervisor: Option<&'a Channel>,
    pub arguments: &'a [u8],
}

impl Launch<'_> {
    /// Load `file` and start it with exactly the listed handles, besides
    /// its own space and a share of its own budget. The handles leave this
    /// program even if the launch fails.
    pub fn start<const N: usize>(&self, file: &[u8], grants: [(&str, u64); N]) -> Result<Space> {
        self.start_with(file, &grants)
    }

    /// Like `start`, for a number of handles that is not known in advance.
    pub fn start_with(&self, file: &[u8], grants: &[(&str, u64)]) -> Result<Space> {
        let started = self.build(file, grants);
        if started.is_err() {
            for &(_, handle) in grants {
                // The new program may already have received some of them. Then
                // the number is not valid here any more, and closing it does
                // nothing.
                drop(Channel::from_raw(handle));
            }
        }
        started
    }

    fn build(&self, file: &[u8], grants: &[(&str, u64)]) -> Result<Space> {
        let program = Program::parse(file).ok_or(Error::Invalid)?;
        let child = self.budget.space(self.supervisor)?;
        for segment in program.segments() {
            let segment = segment.ok_or(Error::Invalid)?;
            let memory = self.budget.memory(segment.pages)?;
            Mapping::new(self.space, &memory, true)?.copy_in(0, segment.bytes);
            let mut access = rights::READ;
            if segment.writable {
                access |= rights::WRITE;
            }
            if segment.executable {
                access |= rights::EXECUTE;
            }
            child.map(&memory, segment.address, 0, segment.pages, access)?;
        }
        let stack = self.budget.memory(STACK_PAGES)?;
        let bottom = STACK_TOP - STACK_PAGES * PAGE;
        child.map(&stack, bottom, 0, STACK_PAGES, rights::READ | rights::WRITE)?;

        // A program may use its space and budget but not end them, so that
        // its supervisor always hears about the end.
        let own = child.duplicate(rights::USE | rights::DUPLICATE)?;
        let budget = self.budget.duplicate(rights::USE | rights::DUPLICATE)?;
        let mut all = [("", 0); startup::MAX_GRANTS];
        let count = grants.len() + 2;
        let list = all.get_mut(..count).ok_or(Error::Limit)?;
        list[0] = (names::SPACE, child.grant(own.into_raw())?);
        list[1] = (names::BUDGET, child.grant(budget.into_raw())?);
        for (entry, &(name, handle)) in list[2..].iter_mut().zip(grants) {
            *entry = (name, child.grant(handle)?);
        }
        let mut page = [0; PAGE as usize];
        startup::write(&mut page, list, self.arguments).ok_or(Error::Invalid)?;
        let memory = self.budget.memory(1)?;
        Mapping::new(self.space, &memory, true)?.copy_in(0, &page);
        child.map(&memory, startup::ADDRESS, 0, 1, rights::READ)?;

        // SAFETY: The thread runs in the child's space, not in this one.
        unsafe { child.start(program.entry, STACK_TOP, startup::ADDRESS)? };
        Ok(child)
    }
}
