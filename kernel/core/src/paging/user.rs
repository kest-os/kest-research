//! One private path down to a program's code and stack. A supervisor-only
//! link to the kernel's tables keeps exception handling available under
//! this root without exposing the kernel to the program.

use super::{
    ENTRIES, Error, IMAGE, LINK, PAGE_SIZE, READ_EXECUTE, READ_WRITE, ROOT_SHIFT, USER,
    check_claims, index,
};

// Leave page zero and both neighbours of the stack unmapped.
const CODE_PAGE: usize = 1;
const STACK_PAGE: usize = 3;
const KERNEL: usize = index(IMAGE, ROOT_SHIFT);
const _: () = assert!(STACK_PAGE < ENTRIES && KERNEL != 0);

/// The first code byte, with the bundle header omitted.
pub const ENTRY: u64 = CODE_PAGE as u64 * PAGE_SIZE;
/// The initial stack pointer. The first push lands just below it.
pub const STACK_TOP: u64 = (STACK_PAGE as u64 + 1) * PAGE_SIZE;

/// Private tables in claim order, followed by the code and stack frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Table {
    Root,
    Pdpt,
    Pd,
    Pt,
}

impl Table {
    /// Complete each child before linking its parent.
    pub const BUILD_ORDER: [Self; 4] = [Self::Pt, Self::Pd, Self::Pdpt, Self::Root];

    pub const fn slot(self) -> usize {
        self as usize
    }
}

pub const CODE_SLOT: usize = Table::BUILD_ORDER.len();
pub const STACK_SLOT: usize = CODE_SLOT + 1;
/// Frames required for a launch. Guards have no backing and the kernel
/// retains the charge for its shared tables.
pub const CLAIM_COUNT: usize = STACK_SLOT + 1;

/// The kernel keeps ownership of the shared tables for the entire lifetime
/// of this address space. Only the private frames belong to the program.
pub struct Plan {
    claims: [u64; CLAIM_COUNT],
    kernel_pdpt: u64,
}

impl Plan {
    pub fn new(kernel: &super::Plan, claims: [u64; CLAIM_COUNT]) -> Result<Self, Error> {
        check_claims(kernel.layout.live, &claims, kernel.claims())?;
        Ok(Self {
            claims,
            kernel_pdpt: kernel.address(super::Table::Pdpt),
        })
    }

    pub fn address(&self, table: Table) -> u64 {
        self.claims[table.slot()]
    }

    /// All private pages fit under entry zero of each upper level.
    pub fn entries(&self, table: Table) -> impl ExactSizeIterator<Item = u64> + '_ {
        let link = |child| self.address(child) | LINK | USER;
        (0..ENTRIES).map(move |slot| match (table, slot) {
            (Table::Root, KERNEL) => self.kernel_pdpt | LINK,
            (Table::Root, 0) => link(Table::Pdpt),
            (Table::Pdpt, 0) => link(Table::Pd),
            (Table::Pd, 0) => link(Table::Pt),
            (Table::Pt, CODE_PAGE) => self.claims[CODE_SLOT] | READ_EXECUTE | USER,
            (Table::Pt, STACK_PAGE) => self.claims[STACK_SLOT] | READ_WRITE | USER,
            _ => 0,
        })
    }
}
