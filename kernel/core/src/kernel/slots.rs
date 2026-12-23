//! One table holds every kernel object. Lists run through it by index.

use super::{Budget, Channel, Device, Handle, Mapping, Memory, Space, Thread};

/// Index of a slot. Slot zero is never used, so zero means none.
pub type Index = u32;
pub const NONE: Index = 0;

/// The slot index takes the low bits of handles and reply tokens. The rest
/// tells apart successive uses of one slot.
pub const INDEX_BITS: u32 = 24;
pub const MAX_SLOTS: usize = 1 << INDEX_BITS;

/// Reusing the slot changes its generation, so this reference stays
/// invalid after the original object is gone.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Ref {
    pub index: Index,
    pub generation: u64,
}

pub fn pack(index: Index, count: u64) -> u64 {
    count << INDEX_BITS | u64::from(index)
}

pub fn unpack(value: u64) -> Index {
    (value % MAX_SLOTS as u64) as Index
}

#[derive(Default)]
pub enum Node {
    #[default]
    Free,
    Budget(Budget),
    Space(Space),
    Thread(Thread),
    Channel(Channel),
    Memory(Memory),
    Mapping(Mapping),
    Handle(Handle),
    Device(Device),
}

/// The lists a slot can be on at the same time.
#[derive(Clone, Copy)]
pub enum Role {
    /// Everything charged to one budget. Free slots use this link too.
    Owned,
    /// The handles, mappings or threads of one space.
    Member,
    /// Threads: runnable, waiting on a channel or waiting for an answer.
    /// Budgets: those with runnable threads. Mappings: those of one memory
    /// object. Others: objects about to be destroyed.
    Queue,
    /// Threads with a deadline.
    Timer,
}

#[derive(Clone, Copy, Default)]
struct Link {
    previous: Index,
    next: Index,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct List {
    pub first: Index,
    pub last: Index,
}

#[derive(Default)]
pub struct Slot {
    pub generation: u64,
    /// Counts the calls that have been delivered from this slot. It
    /// survives reuse so that an old reply token never fits a new thread.
    pub sequence: u64,
    /// The budget that pays for this slot.
    pub budget: Index,
    /// What keeps the object alive. See `Kernel::release`.
    pub references: u32,
    pub doomed: bool,
    links: [Link; 4],
    pub node: Node,
}

pub struct Slots<'a> {
    slots: &'a mut [Slot],
    free: List,
}

impl<'a> Slots<'a> {
    pub fn new(slots: &'a mut [Slot]) -> Self {
        assert!((2..=MAX_SLOTS).contains(&slots.len()));
        let mut all = Self {
            slots,
            free: List::default(),
        };
        for index in 1..all.slots.len() as Index {
            let mut free = all.free;
            all.push_back(&mut free, Role::Owned, index);
            all.free = free;
        }
        all
    }

    /// Slots that can hold an object.
    pub fn capacity(&self) -> usize {
        self.slots.len() - 1
    }

    pub fn insert(&mut self, node: Node, budget: Index) -> Index {
        let mut free = self.free;
        let index = self.pop_front(&mut free, Role::Owned);
        assert!(index != NONE, "budgets promised more objects than exist");
        self.free = free;
        let slot = &mut self[index];
        slot.generation += 1;
        slot.budget = budget;
        slot.references = 0;
        slot.doomed = false;
        slot.node = node;
        index
    }

    /// The slot must already be off every list.
    pub fn remove(&mut self, index: Index) -> Node {
        // Reuse the longest unused slot first. An old name then takes
        // the longest to come round again.
        let mut free = self.free;
        self.push_back(&mut free, Role::Owned, index);
        self.free = free;
        self[index].budget = NONE;
        core::mem::take(&mut self[index].node)
    }

    pub fn reference(&self, index: Index) -> Ref {
        Ref {
            index,
            generation: self[index].generation,
        }
    }

    pub fn resolve(&self, name: Ref) -> Option<Index> {
        let slot = self.slots.get(name.index as usize)?;
        (name.index != NONE
            && slot.generation == name.generation
            && !matches!(slot.node, Node::Free))
        .then_some(name.index)
    }

    pub fn get(&self, index: Index) -> Option<&Slot> {
        self.slots.get(index as usize)
    }

    fn link(&mut self, index: Index, role: Role) -> &mut Link {
        &mut self[index].links[role as usize]
    }

    pub fn next(&self, index: Index, role: Role) -> Index {
        self[index].links[role as usize].next
    }

    pub fn iter(&self, list: List, role: Role) -> impl Iterator<Item = Index> + '_ {
        core::iter::successors(Some(list.first), move |&at| Some(self.next(at, role)))
            .take_while(|&at| at != NONE)
    }

    /// Insert `index` before `next`, or at the end if `next` is none.
    pub fn insert_before(&mut self, list: &mut List, role: Role, next: Index, index: Index) {
        let previous = if next == NONE {
            list.last
        } else {
            self.link(next, role).previous
        };
        *self.link(index, role) = Link { previous, next };
        match previous {
            NONE => list.first = index,
            _ => self.link(previous, role).next = index,
        }
        match next {
            NONE => list.last = index,
            _ => self.link(next, role).previous = index,
        }
    }

    pub fn push_back(&mut self, list: &mut List, role: Role, index: Index) {
        self.insert_before(list, role, NONE, index);
    }

    pub fn push_front(&mut self, list: &mut List, role: Role, index: Index) {
        self.insert_before(list, role, list.first, index);
    }

    /// `index` must be on this list.
    pub fn unlink(&mut self, list: &mut List, role: Role, index: Index) {
        let Link { previous, next } = core::mem::take(self.link(index, role));
        match previous {
            NONE => {
                assert!(list.first == index, "slot is on another list");
                list.first = next;
            }
            _ => self.link(previous, role).next = next,
        }
        match next {
            NONE => {
                assert!(list.last == index, "slot is on another list");
                list.last = previous;
            }
            _ => self.link(next, role).previous = previous,
        }
    }

    pub fn pop_front(&mut self, list: &mut List, role: Role) -> Index {
        let index = list.first;
        if index != NONE {
            self.unlink(list, role, index);
        }
        index
    }
}

// Handling one event looks up some thirty objects. As functions of their own,
// these lookups made up a third of its instructions.

impl core::ops::Index<Index> for Slots<'_> {
    type Output = Slot;

    #[inline(always)]
    fn index(&self, index: Index) -> &Slot {
        &self.slots[index as usize]
    }
}

impl core::ops::IndexMut<Index> for Slots<'_> {
    #[inline(always)]
    fn index_mut(&mut self, index: Index) -> &mut Slot {
        &mut self.slots[index as usize]
    }
}

macro_rules! accessors {
    ($($get:ident $variant:ident $(mut $get_mut:ident)?,)*) => {
        impl Slots<'_> {
            $(
                #[inline(always)]
                pub fn $get(&self, index: Index) -> &$variant {
                    match &self[index].node {
                        Node::$variant(node) => node,
                        _ => panic!(concat!("slot is not a ", stringify!($get))),
                    }
                }

                $(
                    #[inline(always)]
                    pub fn $get_mut(&mut self, index: Index) -> &mut $variant {
                        match &mut self[index].node {
                            Node::$variant(node) => node,
                            _ => panic!(concat!("slot is not a ", stringify!($get))),
                        }
                    }
                )?
            )*
        }
    };
}

accessors! {
    budget Budget mut budget_mut,
    space Space mut space_mut,
    thread Thread mut thread_mut,
    channel Channel mut channel_mut,
    memory Memory mut memory_mut,
    mapping Mapping,
    handle Handle mut handle_mut,
}
