//! Why the kernel refuses to boot.
//!
//! The kernel supports one machine and one loader protocol revision. When
//! the handoff does not match, the first mismatch is named and the kernel
//! halts before it uses any memory it could not account for.

use crate::inventory;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reject {
    /// The loader does not implement the requested protocol revision.
    Revision,
    /// The CPU flags or control registers are not the supported ones.
    Machine,
    /// The CPU reports no usable physical address width.
    PhysicalWidth,
    /// A loader pointer does not lie between its direct map and the image.
    Address,
    DirectMap,
    Paging,
    /// The loader passed no module at all.
    MissingModule,
    /// The loader passed something other than exactly one module.
    Modules,
    /// The module is empty or exceeds its total or non-input allowance.
    ModuleSize,
    /// The loader supplied an unknown purpose for the module.
    ModuleString,
    /// The program header is incomplete.
    ProgramHeader,
    /// The program uses an unknown format or version.
    ProgramFormat,
    /// The declared code is empty or too large for the bundle.
    ProgramSize,
    /// The declared length does not account for all the bytes after the header.
    ProgramLength,
    /// A command input exceeds its backing or launch limit.
    InputLength,
    /// The loader did not place the image where it was linked.
    Executable,
    /// The memory map is missing or unreadable.
    Map,
    /// The memory map has more entries than the kernel accepts.
    MapCapacity(u64),
    /// One entry of the memory map is unreadable.
    MapEntry(usize),
    Inventory(inventory::Error),
    /// The kernel address space could not be built, or failed a check.
    AddressSpace,
    /// A program's private frames did not match the plan on readback.
    ProgramSpace,
    /// The dedicated read-only function failed a check.
    BlockMissing,
    BlockLayout,
    BlockCapacity,
    BlockSetup,
    BlockCompletion,
    BlockActive,
}

impl Reject {
    /// The name written in the `reject` record.
    pub fn name(&self) -> &'static str {
        use inventory::Error;
        match self {
            Self::Revision => "revision",
            Self::Machine => "machine",
            Self::PhysicalWidth | Self::Inventory(Error::PhysicalWidth(_)) => "physical-width",
            Self::Address => "address",
            Self::DirectMap => "direct-map",
            Self::Paging => "paging",
            Self::MissingModule => "missing-module",
            Self::Modules => "modules",
            Self::ModuleSize => "module-size",
            Self::ModuleString => "module-string",
            Self::ProgramHeader => "program-header",
            Self::ProgramFormat => "program-format",
            Self::ProgramSize => "program-size",
            Self::ProgramLength => "program-length",
            Self::InputLength => "input-length",
            Self::Executable => "executable",
            Self::Map | Self::Inventory(Error::EmptyMap) => "map",
            Self::MapCapacity(_) | Self::Inventory(Error::EntryCapacity { .. }) => "map-capacity",
            Self::MapEntry(_) => "map-entry",
            Self::Inventory(Error::ExtentCapacity { .. }) => "extent-capacity",
            Self::Inventory(Error::KernelRange) => "kernel-range",
            Self::Inventory(Error::ModuleRange) => "module-range",
            Self::Inventory(Error::LiveOverlap) => "live-overlap",
            Self::Inventory(Error::EntryRange(_)) => "map-range",
            Self::Inventory(Error::EntryOrder(_)) => "map-order",
            Self::Inventory(Error::EntryAlignment(_)) => "map-alignment",
            Self::Inventory(Error::OutsideRam(_)) => "map-beyond-ram",
            Self::Inventory(Error::EntryOverlap(_)) => "map-overlap",
            Self::Inventory(Error::LiveConflict(_)) => "live-conflict",
            Self::AddressSpace => "address-space",
            Self::ProgramSpace => "program-space",
            Self::BlockMissing => "block-missing",
            Self::BlockLayout => "block-layout",
            Self::BlockCapacity => "block-capacity",
            Self::BlockSetup => "block-setup",
            Self::BlockCompletion => "block-completion",
            Self::BlockActive => "block-active",
        }
    }

    /// The memory map entry the reason is about, if it is about one.
    pub fn index(&self) -> Option<usize> {
        use inventory::Error;
        match *self {
            Self::MapEntry(index)
            | Self::Inventory(
                Error::EntryRange(index)
                | Error::EntryOrder(index)
                | Error::EntryAlignment(index)
                | Error::OutsideRam(index)
                | Error::EntryOverlap(index)
                | Error::LiveConflict(index),
            ) => Some(index),
            _ => None,
        }
    }

    /// What was required and what was available, for a capacity reason.
    pub fn capacity(&self) -> Option<(u64, u64)> {
        use inventory::Error;
        match *self {
            Self::MapCapacity(required) => Some((required, inventory::MAX_MAP_ENTRIES as u64)),
            Self::Inventory(
                Error::EntryCapacity {
                    required,
                    available,
                }
                | Error::ExtentCapacity {
                    required,
                    available,
                },
            ) => Some((required as u64, available as u64)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Reject;
    use crate::inventory::Error;

    const ALL: [Reject; 41] = [
        Reject::Revision,
        Reject::Machine,
        Reject::PhysicalWidth,
        Reject::Address,
        Reject::DirectMap,
        Reject::Paging,
        Reject::MissingModule,
        Reject::Modules,
        Reject::ModuleSize,
        Reject::ModuleString,
        Reject::ProgramHeader,
        Reject::ProgramFormat,
        Reject::ProgramSize,
        Reject::ProgramLength,
        Reject::InputLength,
        Reject::Executable,
        Reject::Map,
        Reject::MapCapacity(300),
        Reject::MapEntry(7),
        Reject::AddressSpace,
        Reject::ProgramSpace,
        Reject::BlockMissing,
        Reject::BlockLayout,
        Reject::BlockCapacity,
        Reject::BlockSetup,
        Reject::BlockCompletion,
        Reject::BlockActive,
        Reject::Inventory(Error::PhysicalWidth(9)),
        Reject::Inventory(Error::EmptyMap),
        Reject::Inventory(Error::EntryCapacity {
            required: 300,
            available: 256,
        }),
        Reject::Inventory(Error::ExtentCapacity {
            required: 9,
            available: 8,
        }),
        Reject::Inventory(Error::KernelRange),
        Reject::Inventory(Error::ModuleRange),
        Reject::Inventory(Error::LiveOverlap),
        Reject::Inventory(Error::EntryRange(7)),
        Reject::Inventory(Error::EntryOrder(7)),
        Reject::Inventory(Error::EntryAlignment(7)),
        Reject::Inventory(Error::OutsideRam(7)),
        Reject::Inventory(Error::EntryOverlap(7)),
        Reject::Inventory(Error::LiveConflict(7)),
        Reject::Inventory(Error::EntryRange(0)),
    ];

    #[test]
    fn every_name_is_one_lowercase_word_with_hyphens() {
        for reason in ALL {
            let name = reason.name();
            assert!(!name.is_empty() && !name.starts_with('-') && !name.ends_with('-'));
            assert!(
                name.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'-'),
                "{name}"
            );
        }
    }

    #[test]
    fn details_belong_to_the_reasons_that_have_them() {
        assert_eq!(Reject::MapEntry(7).index(), Some(7));
        assert_eq!(Reject::Inventory(Error::LiveConflict(3)).index(), Some(3));
        assert_eq!(Reject::Machine.index(), None);
        assert_eq!(Reject::MapCapacity(300).capacity(), Some((300, 256)));
        assert_eq!(
            Reject::Inventory(Error::ExtentCapacity {
                required: 9,
                available: 8
            })
            .capacity(),
            Some((9, 8))
        );
        for reason in ALL {
            assert!(reason.index().is_none() || reason.capacity().is_none());
        }
    }
}
