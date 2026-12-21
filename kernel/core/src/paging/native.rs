//! KEX2 has no supplied addresses or permission bits. The three segments
//! grow up from the fixed entry, the stack down from the last guard.

use super::{
    ENTRIES, Error, IMAGE, LINK, PAGE_SIZE, READ_EXECUTE, READ_ONLY, READ_WRITE, ROOT_SHIFT, USER,
    boot_frames, check_claims, index,
};
use crate::reject::Reject;
use core::ops::Range;

pub const BUNDLE_PAGES: usize = 128;
pub const BUNDLE_LIMIT: usize = BUNDLE_PAGES * PAGE;
pub const TURNS: u8 = 8;
const PAGE: usize = PAGE_SIZE as usize;
const HEADER: usize = 24;
const PAYLOAD: usize = 768;
const TOP: usize = 2 * ENTRIES - 1;
pub const STACK_TOP: u64 = TOP as u64 * PAGE_SIZE;
const _: () = assert!(1 + PAYLOAD < TOP);

const ROOT: usize = 0;
const PDPT: usize = 1;
const PD: usize = 2;
const LOW: usize = 3;
const HIGH: usize = 4;
pub const TABLES: usize = 5;
pub const MAX_FRAMES: usize = TABLES + PAYLOAD;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Native {
    base: usize,
    code: usize,
    constants: usize,
    data: usize,
    writable: usize,
    stack: usize,
}

impl Native {
    pub fn admit(
        length: usize,
        available: u64,
        read: impl FnMut(usize) -> u8,
    ) -> Result<Self, Reject> {
        let file = Self::at(0, length, read)?;
        if available < boot_frames(length as u64) + file.count() as u64 {
            return Err(Reject::AddressSpace);
        }
        Ok(file)
    }

    pub(crate) fn at(
        base: usize,
        end: usize,
        read: impl FnMut(usize) -> u8,
    ) -> Result<Self, Reject> {
        let length = end - base;
        if length > BUNDLE_LIMIT {
            return Err(Reject::ModuleSize);
        }
        if length < HEADER {
            return Err(Reject::ProgramHeader);
        }
        let mut bytes = (base..base + HEADER).map(read);
        let mut word = || u32::from_le_bytes(core::array::from_fn(|_| bytes.next().unwrap()));
        if word() != u32::from_le_bytes(*b"KEX2") {
            return Err(Reject::ProgramFormat);
        }
        let [code, constants, data, writable, stack] = core::array::from_fn(|_| u64::from(word()));
        if HEADER as u64 + code + constants + data != length as u64 {
            return Err(Reject::ProgramLength);
        }
        if code == 0
            || data > writable
            || stack == 0
            || code.div_ceil(PAGE_SIZE)
                + constants.div_ceil(PAGE_SIZE)
                + writable.div_ceil(PAGE_SIZE)
                + stack
                > PAYLOAD as u64
        {
            return Err(Reject::ProgramSize);
        }
        Ok(Self {
            base,
            code: code as usize,
            constants: constants as usize,
            data: data as usize,
            writable: writable as usize,
            stack: stack as usize,
        })
    }

    fn pages(self) -> usize {
        self.code.div_ceil(PAGE) + self.constants.div_ceil(PAGE) + self.writable.div_ceil(PAGE)
    }

    pub fn count(self) -> usize {
        TABLES + self.pages() + self.stack
    }

    /// File bytes for one payload frame, excluding padding and zero fill.
    pub fn source(self, mut page: usize) -> Range<usize> {
        assert!(page < self.count() - TABLES);
        let mut offset = self.base + HEADER;
        for bytes in [self.code, self.constants, self.data] {
            let pages = bytes.div_ceil(PAGE);
            if page < pages {
                let start = offset + page * PAGE;
                return start..(start + PAGE).min(offset + bytes);
            }
            offset += bytes;
            page -= pages;
        }
        0..0
    }

    pub fn bind<'a>(self, kernel: &super::Plan, claims: &'a [u64]) -> Result<Plan<'a>, Error> {
        if claims.len() != self.count() {
            return Err(Error::ClaimCount);
        }
        check_claims(kernel.layout.live, claims, kernel.claims())?;
        Ok(Plan {
            file: self,
            claims,
            shared: kernel.address(super::Table::Pdpt),
        })
    }
}

pub struct Plan<'a> {
    file: Native,
    claims: &'a [u64],
    shared: u64,
}

impl Plan<'_> {
    pub fn root(&self) -> u64 {
        self.claims[ROOT]
    }

    pub fn entries(&self, table: usize) -> impl ExactSizeIterator<Item = u64> + '_ {
        let link = |child: usize| self.claims[child] | LINK | USER;
        (0..ENTRIES).map(move |slot| match (table, slot) {
            (ROOT, 0) => link(PDPT),
            (ROOT, i) if i == index(IMAGE, ROOT_SHIFT) => self.shared | LINK,
            (PDPT, 0) => link(PD),
            (PD, 0) => link(LOW),
            (PD, 1) => link(HIGH),
            (LOW | HIGH, _) => self.leaf((table - LOW) * ENTRIES + slot),
            _ => 0,
        })
    }

    fn leaf(&self, page: usize) -> u64 {
        let file = self.file;
        if (TOP - file.stack..TOP).contains(&page) {
            return self.claims[self.claims.len() - (TOP - page)] | READ_WRITE | USER;
        }
        if !(1..=file.pages()).contains(&page) {
            return 0;
        }
        let code = file.code.div_ceil(PAGE);
        let flags = if page <= code {
            READ_EXECUTE
        } else if page <= code + file.constants.div_ceil(PAGE) {
            READ_ONLY
        } else {
            READ_WRITE
        };
        self.claims[TABLES + page - 1] | flags | USER
    }
}

#[cfg(test)]
mod tests;
