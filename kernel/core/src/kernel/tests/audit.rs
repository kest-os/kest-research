//! Recompute the kernel's bookkeeping from the objects themselves.

use super::machine::{Mode, TestKernel};
use crate::frames::Frame;
use crate::hardware::Hardware;
use crate::inventory::PAGE_SIZE;
use crate::kernel::slots::{Index, List, NONE, Node, Ref, Role};
use crate::kernel::{Backing, CPUS, Device, SHARE_TIME, State, spaces};
use crate::tables::{self, ENTRIES, PRESENT, USER_ENTRIES};
use kest_abi::rights;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::vec::Vec;

struct Audit<'a> {
    kernel: &'a TestKernel,
    /// Every frame in use and what uses it.
    frames: BTreeMap<Frame, &'static str>,
}

impl Audit<'_> {
    fn hold(&mut self, frame: Frame, use_: &'static str) {
        assert!(!self.kernel.pool.is_free(frame), "a free frame is in use");
        let other = self.frames.insert(frame, use_);
        assert_eq!(other, None, "{frame:?} also serves as {use_}");
    }

    fn memory(&mut self, frame: Frame, depth: u32, pages: u64) -> u64 {
        self.hold(frame, "memory");
        if depth == 0 {
            return 1;
        }
        let each = (ENTRIES as u64).pow(depth - 1);
        1 + (0..pages.div_ceil(each))
            .map(
                |slot| match self.kernel.hardware.load(frame, slot as usize) {
                    0 => 0,
                    child => {
                        let pages = each.min(pages - slot * each);
                        self.memory(Frame::at(child), depth - 1, pages)
                    }
                },
            )
            .sum::<u64>()
    }

    /// Collect the tables and leaves of a user address space.
    fn tables(&mut self, frame: Frame, level: u32, base: u64, leaves: &mut BTreeMap<u64, u64>) {
        self.hold(frame, "table");
        for slot in 0..if level == 3 { USER_ENTRIES } else { ENTRIES } {
            let entry = self.kernel.hardware.load(frame, slot);
            let address = base | (slot as u64) << (12 + 9 * level);
            if entry & PRESENT == 0 {
                assert_eq!(entry, 0);
            } else if level == 0 {
                leaves.insert(address, entry);
            } else {
                self.tables(Frame::at(tables::target(entry)), level - 1, address, leaves);
            }
        }
    }
}

fn members(kernel: &TestKernel, list: List, role: Role) -> Vec<Index> {
    // A damaged list can lead in circles.
    let limit = kernel.slots.capacity() + 1;
    let all: Vec<Index> = kernel.slots.iter(list, role).take(limit).collect();
    let unique: BTreeSet<Index> = all.iter().copied().collect();
    assert_eq!(all.len(), unique.len(), "a list repeats a slot");
    assert_eq!(all.last().copied().unwrap_or(NONE), list.last);
    all
}

pub fn audit(kernel: &TestKernel) {
    let slots = &kernel.slots;
    let all: Vec<Index> = (1..=slots.capacity() as Index)
        .filter(|&index| !matches!(slots[index].node, Node::Free))
        .collect();
    let mut audit = Audit {
        kernel,
        frames: BTreeMap::new(),
    };
    assert_eq!(kernel.doomed, List::default());
    assert!(!kernel.interrupting);

    // Who refers to what, according to the referring objects.
    let mut references: HashMap<Index, u32> = HashMap::new();
    let mut mapped: HashMap<Index, BTreeMap<u64, u64>> = HashMap::new();
    let mut access: HashMap<Index, [u32; 2]> = HashMap::new();
    for &index in &all {
        match &slots[index].node {
            Node::Handle(handle) => {
                assert!(
                    members(kernel, slots.space(handle.space).handles, Role::Member)
                        .contains(&index)
                );
                assert_eq!(slots[index].budget, slots[handle.space].budget);
                if let Some(object) = slots.resolve(handle.object)
                    && object != handle.space
                    && (!matches!(slots[object].node, Node::Channel(_))
                        || handle.rights & rights::RECEIVE != 0)
                {
                    *references.entry(object).or_default() += 1;
                }
            }
            Node::Thread(thread) => {
                *references.entry(thread.space).or_default() += 1;
                if let Some(memory) = slots.resolve(thread.making) {
                    *references.entry(memory).or_default() += 1;
                }
            }
            Node::Mapping(mapping) => {
                *references.entry(mapping.memory).or_default() += 1;
                let counts = access.entry(mapping.memory).or_default();
                counts[0] += u32::from(mapping.access & rights::WRITE != 0);
                counts[1] += u32::from(mapping.access & rights::EXECUTE != 0);
                let memory = slots.memory(mapping.memory);
                let device = matches!(memory.backing, Backing::Fixed { device: true, .. });
                let flags = tables::user_flags(mapping.access, device);
                let pages = mapped.entry(mapping.space).or_default();
                let first = pages_of(kernel, mapping.memory);
                // The entry of each page must point into the object.
                for page in 0..mapping.pages {
                    let address = mapping.address + page * PAGE_SIZE;
                    let entry = tables::find(
                        |frame, slot| kernel.hardware.load(frame, slot),
                        slots.space(mapping.space).root,
                        address,
                    );
                    let (entry, _) = entry.expect("a mapping lacks a page");
                    assert!(first.contains(&tables::target(entry)));
                    assert_eq!(entry & !tables::target(entry), flags);
                    assert!(pages.insert(address, entry).is_none(), "mappings overlap");
                }
            }
            _ => {}
        }
    }

    let mut threads: BTreeMap<Index, State> = BTreeMap::new();
    for &index in &all {
        let slot = &slots[index];
        assert!(!slot.doomed);
        let expected = references.get(&index).copied().unwrap_or(0);
        assert_eq!(slot.references, expected, "references of slot {index}");
        match &slot.node {
            Node::Budget(budget) => {
                let owned = members(kernel, budget.owned, Role::Owned);
                let charged: BTreeSet<Index> = all
                    .iter()
                    .copied()
                    .filter(|&i| slots[i].budget == index)
                    .collect();
                assert_eq!(owned.iter().copied().collect::<BTreeSet<_>>(), charged);
                let (mut frames, mut objects, mut given) = (0, 0, 0);
                for child in owned {
                    objects += 1;
                    match &slots[child].node {
                        Node::Budget(child) => {
                            frames += child.frame_limit;
                            objects += child.object_limit;
                            given += child.share;
                        }
                        Node::Space(space) => frames += space.tables,
                        Node::Thread(_) => frames += 1,
                        Node::Memory(memory) if matches!(memory.backing, Backing::Pool { .. }) => {
                            frames += spaces::frames_for(memory.pages);
                        }
                        _ => {}
                    }
                }
                assert_eq!((budget.frames, budget.objects), (frames, objects));
                assert!(frames <= budget.frame_limit && objects <= budget.object_limit);
                assert_eq!(budget.given, given);
                assert!(given == 0 || given < budget.share);
                let runs_on = if budget.share > 0 {
                    index
                } else {
                    slots.budget(slot.budget).runs_on
                };
                assert_eq!(budget.runs_on, runs_on);
                let useful = expected > 0 || objects > 0 || index == kernel.root_budget;
                assert!(useful, "an empty budget has no name");
                assert!(budget.lap <= kernel.lap);
                assert!(budget.left <= budget.share * SHARE_TIME);
                let ring = members(kernel, kernel.ring, Role::Queue);
                assert_eq!(ring.contains(&index), budget.runnable != List::default());
                for thread in members(kernel, budget.runnable, Role::Queue) {
                    assert_eq!(slots.budget(slots[thread].budget).runs_on, index);
                    assert_eq!(threads.insert(thread, State::Ready), None);
                }
            }
            Node::Space(space) => {
                assert!(expected > 0, "a space has neither a name nor a thread");
                let mut leaves = BTreeMap::new();
                let before = audit.frames.len();
                audit.tables(space.root, 3, 0, &mut leaves);
                assert_eq!((audit.frames.len() - before) as u64, space.tables);
                assert_eq!(leaves, mapped.remove(&index).unwrap_or_default());
                for slot in USER_ENTRIES..ENTRIES {
                    let shared = kernel.hardware.load(kernel.kernel_root, slot);
                    assert_eq!(kernel.hardware.load(space.root, slot), shared);
                }
                for thread in members(kernel, space.owed, Role::Queue) {
                    assert_eq!(threads.insert(thread, State::Awaiting(index)), None);
                }
                members(kernel, space.mappings, Role::Member);
                for thread in members(kernel, space.threads, Role::Member) {
                    assert_eq!(slots.thread(thread).space, index);
                }
            }
            Node::Thread(thread) => {
                audit.hold(thread.context, "context");
                let listed = members(kernel, slots.space(thread.space).threads, Role::Member);
                assert!(listed.contains(&index));
                let timers = members(kernel, kernel.timers, Role::Timer);
                assert_eq!(timers.contains(&index), thread.timed);
                let paused = thread.turn != Ref::default();
                assert!(!paused || thread.state == State::Ready);
                if thread.timed {
                    assert!(matches!(thread.state, State::Receiving(_)));
                }
            }
            Node::Channel(channel) => {
                assert!(expected > 0, "nobody can receive");
                let receivers = members(kernel, channel.receivers, Role::Queue);
                let callers = members(kernel, channel.callers, Role::Queue);
                assert!(receivers.is_empty() || callers.is_empty() && channel.signals == 0);
                for thread in receivers {
                    assert_eq!(threads.insert(thread, State::Receiving(index)), None);
                }
                for thread in callers {
                    assert_eq!(threads.insert(thread, State::Sending(index)), None);
                }
            }
            Node::Memory(memory) => {
                assert!(expected > 0, "memory has neither a name nor a mapping");
                if let Backing::Pool { root, depth } = memory.backing {
                    let held = audit.memory(root, depth, memory.pages);
                    let all = spaces::frames_for(memory.pages);
                    if memory.ready == memory.pages {
                        assert_eq!(held, all);
                    } else {
                        // Nobody can name it before it is complete.
                        assert!(held < all && expected == 1);
                        assert_eq!(memory.mappings, List::default());
                    }
                }
                let counts = access.get(&index).copied().unwrap_or_default();
                assert_eq!([memory.writable, memory.executable], counts);
                assert!(counts[0] == 0 || counts[1] == 0, "writable code");
                assert_eq!(
                    members(kernel, memory.mappings, Role::Queue).len() as u32,
                    all.iter()
                        .filter(
                            |&&i| matches!(&slots[i].node, Node::Mapping(m) if m.memory == index)
                        )
                        .count() as u32
                );
            }
            Node::Device(Device::Interrupt { line, .. }) => {
                assert!(expected > 0 && kernel.lines[*line as usize] == index);
            }
            Node::Device(Device::Ports { .. }) => assert!(expected > 0),
            Node::Device(Device::Machine) | Node::Handle(_) | Node::Mapping(_) => {}
            Node::Free => unreachable!(),
        }
    }

    for (cpu, state) in kernel.cpus.iter().enumerate() {
        if state.current != NONE {
            assert_eq!(threads.insert(state.current, State::Running(cpu)), None);
        }
    }
    let states: BTreeMap<Index, State> = all
        .iter()
        .filter_map(|&index| match &slots[index].node {
            Node::Thread(thread) => Some((index, thread.state)),
            _ => None,
        })
        .collect();
    assert_eq!(threads, states, "every thread is in exactly one place");
    assert_eq!(states.len() as u64, kernel.threads);
    let deadlines: Vec<u64> = members(kernel, kernel.timers, Role::Timer)
        .into_iter()
        .map(|index| slots.thread(index).deadline)
        .collect();
    assert!(deadlines.is_sorted());

    let charged = all.iter().map(|&index| match &slots[index].node {
        Node::Budget(budget) => budget.cpu_time,
        _ => 0,
    });
    let charged: u64 = charged.sum();
    // A budget that ends gives its time to its parent. Once the first one has
    // ended, nothing exists any more and nobody is left to ask.
    if !all.is_empty() {
        assert_eq!(charged, kernel.hardware.worked, "somebody's time is lost");
    }

    let used = kernel.pool.managed() - kernel.pool.free();
    assert_eq!(audit.frames.len() as u64, used, "frames leaked");

    // A cached translation may be old, but only if it is still true.
    assert!(kernel.hardware.cpus.len() <= CPUS);
    for cpu in &kernel.hardware.cpus {
        if let Some(root) = cpu.loaded {
            assert_eq!(
                audit.frames.get(&root),
                Some(&"table"),
                "a CPU uses a root that no longer exists"
            );
        }
        let Mode::User { root, context } = cpu.mode else {
            continue;
        };
        assert_eq!(audit.frames.get(&context), Some(&"context"));
        assert_eq!(audit.frames.get(&root), Some(&"table"));
        for (page, entry) in &cpu.cached {
            let load = |frame, slot| kernel.hardware.load(frame, slot);
            let now = tables::find(load, root, page * PAGE_SIZE);
            assert_eq!(
                now.map(|(entry, _)| entry),
                Some(*entry),
                "stale translation"
            );
        }
    }
}

/// The physical address of every page of a memory object.
fn pages_of(kernel: &TestKernel, memory: Index) -> BTreeSet<u64> {
    (0..kernel.slots.memory(memory).pages)
        .map(|page| kernel.page(memory, page).address())
        .collect()
}
