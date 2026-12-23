//! A machine that is exactly as forgetful as the real one.

use crate::context;
use crate::frames::{Frame, Pool};
use crate::hardware::Hardware;
use crate::inventory::Extent;
use crate::kernel::slots::NONE;
use crate::kernel::{CPUS, Event, Kernel, Next, PATIENCE, SOURCES, STEP, Slot};
use crate::tables::{self, ENTRIES, PRESENT, USER, WRITE};
use kest_abi::PAGE;
use kest_abi::bundle::Init;
use std::boxed::Box;
use std::collections::HashMap;
use std::vec;
use std::vec::Vec;

/// Where the simulated bundle lives, outside the pool.
pub const BUNDLE: u64 = 0x8000;
pub const BUNDLE_PAGES: u64 = 3;
pub const INIT: Init = Init {
    code: 1,
    code_pages: 1,
    data: 2,
    data_pages: 1,
    total_data_pages: 2,
    files: 0,
};
/// Upper-half entry that must appear in every space.
const KERNEL_ENTRY: u64 = 0x1234_5000 | PRESENT;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    /// In the kernel, or waiting to enter it.
    Kernel,
    Idle,
    User {
        context: Frame,
        root: Frame,
    },
}

pub struct SimulatedCpu {
    pub mode: Mode,
    /// The root the CPU translates with, which stays loaded in the kernel.
    pub loaded: Option<Frame>,
    /// Virtual page to page-table entry.
    pub cached: HashMap<u64, u64>,
}

pub struct Machine {
    memory: HashMap<Frame, Box<[u64; ENTRIES]>>,
    pub time: u64,
    pub cpus: Vec<SimulatedCpu>,
    /// The CPU that is running the kernel.
    pub active: usize,
    /// Registers that a CPU is about to save when the kernel stops it.
    pub in_flight: HashMap<usize, [u64; 7]>,
    pub enabled: [bool; SOURCES],
    pub ports: HashMap<u16, u32>,
    pub quiesced: u64,
    /// Frames cleared since a CPU last entered the kernel.
    cleared: u64,
    /// CPUs that were woken and have not entered the kernel yet.
    pub told: [bool; CPUS],
    /// Since when a thread has waited beside an idle CPU that nobody told.
    unshared: Option<u64>,
    /// Since when each CPU has worked for a thread.
    busy: [Option<u64>; CPUS],
    /// How long all of them have done that.
    pub worked: u64,
}

impl Machine {
    pub fn new(cpus: usize) -> Self {
        Self {
            memory: HashMap::new(),
            time: 1,
            cpus: (0..cpus)
                .map(|_| SimulatedCpu {
                    mode: Mode::Kernel,
                    loaded: None,
                    cached: HashMap::new(),
                })
                .collect(),
            active: 0,
            in_flight: HashMap::new(),
            enabled: [false; SOURCES],
            ports: HashMap::new(),
            quiesced: 0,
            cleared: 0,
            told: [false; CPUS],
            unshared: None,
            busy: [None; CPUS],
            worked: 0,
        }
    }

    /// What a program reaches at `address`, the way a CPU finds it: first
    /// in the cached translations, then in the tables.
    pub fn access(&mut self, cpu: usize, address: u64, write: bool, execute: bool) -> Option<u64> {
        let Mode::User { root, .. } = self.cpus[cpu].mode else {
            panic!("only a program accesses memory");
        };
        let page = address / PAGE;
        let entry = match self.cpus[cpu].cached.get(&page) {
            Some(&entry) => entry,
            None => {
                let load = |frame, slot| self.load(frame, slot);
                let (entry, _) = tables::find(load, root, address)?;
                self.cpus[cpu].cached.insert(page, entry);
                entry
            }
        };
        let allowed = entry & USER != 0
            && (!write || entry & WRITE != 0)
            && (!execute || entry & tables::NO_EXECUTE == 0);
        allowed.then(|| tables::target(entry) + address % PAGE)
    }
}

impl Hardware for Machine {
    fn load(&self, frame: Frame, index: usize) -> u64 {
        self.memory.get(&frame).expect("frame was never written")[index]
    }

    fn store(&mut self, frame: Frame, index: usize, value: u64) {
        self.memory
            .entry(frame)
            .or_insert_with(|| Box::new([0; ENTRIES]))[index] = value;
    }

    fn clear(&mut self, frame: Frame) {
        self.cleared += 1;
        self.memory.insert(frame, Box::new([0; ENTRIES]));
    }

    fn copy(&mut self, to: (Frame, usize), from: (Frame, usize), bytes: usize) {
        for index in 0..bytes {
            let (source, target) = (from.1 + index, to.1 + index);
            let byte = self.load(from.0, source / 8).to_le_bytes()[source % 8];
            let mut word = self.load(to.0, target / 8).to_le_bytes();
            word[target % 8] = byte;
            self.store(to.0, target / 8, u64::from_le_bytes(word));
        }
    }

    fn now(&self) -> u64 {
        self.time
    }

    fn quiesce(&mut self) {
        self.quiesced += 1;
        for cpu in 0..self.cpus.len() {
            let before = self.cpus[cpu].mode;
            // A CPU saves its registers on the way in.
            if let Mode::User { context, .. } = before
                && cpu != self.active
                && let Some(&registers) = self.in_flight.get(&cpu)
            {
                let places = [context::RAX].into_iter().chain(context::ARGUMENTS);
                for (place, value) in places.zip(registers) {
                    self.store(context, place, value);
                }
            }
            self.cpus[cpu].cached.clear();
            self.cpus[cpu].loaded = None;
            if before != Mode::Idle {
                self.cpus[cpu].mode = Mode::Kernel;
            }
        }
    }

    fn forget(&mut self, context: Frame) {
        for cpu in &self.cpus {
            assert!(
                !matches!(cpu.mode, Mode::User { context: running, .. } if running == context),
                "a running thread lost its registers"
            );
        }
    }

    fn wake(&mut self, cpu: usize) {
        assert_eq!(self.cpus[cpu].mode, Mode::Idle);
        self.told[cpu] = true;
    }

    fn is_device(&self, first: u64, _count: u64) -> bool {
        first >= 0x10_0000
    }

    fn enable_line(&mut self, line: u32, enabled: bool) {
        self.enabled[line as usize] = enabled;
    }

    fn message(&self, message: usize) -> (u64, u32) {
        (0xfee0_0000, 0x50 + message as u32)
    }

    fn port_read(&mut self, port: u16, _width: u8) -> u32 {
        self.ports.get(&port).copied().unwrap_or(0)
    }

    fn port_write(&mut self, port: u16, _width: u8, value: u32) {
        self.ports.insert(port, value);
    }
}

pub type TestKernel = Kernel<'static, Machine>;

/// Boot with `frames` free frames and room for `objects` objects.
pub fn boot(cpus: usize, frames: u64, objects: usize) -> TestKernel {
    let mut machine = Machine::new(cpus);
    let kernel_root = Frame::numbered(BUNDLE - 1);
    machine.clear(kernel_root);
    machine.store(kernel_root, ENTRIES - 1, KERNEL_ENTRY);
    for page in 0..BUNDLE_PAGES {
        for word in 0..ENTRIES {
            let value = page * 1000 + word as u64;
            machine.store(Frame::numbered(BUNDLE + page), word, value);
        }
    }
    // Two extents, so that frame numbers and bitmap positions differ.
    let split = frames / 3 + 1;
    let extents = vec![
        Extent {
            first: 1,
            end: 1 + split,
        },
        Extent {
            first: 2 + split,
            end: 2 + frames,
        },
    ];
    let extents: &'static [Extent] = extents.leak();
    let starts = vec![0; extents.len()].leak();
    let words = vec![0; crate::frames::words(extents)].leak();
    let slots: Vec<Slot> = (0..=objects + 1).map(|_| Slot::default()).collect();
    let pool = Pool::new(extents, starts, words);
    assert_eq!(pool.free(), frames);
    let mut kernel = Kernel::new(machine, slots.leak(), pool, kernel_root);
    kernel
        .start(INIT, Frame::numbered(BUNDLE), BUNDLE_PAGES)
        .unwrap();
    // Nobody else waits while the first program is made.
    kernel.hardware.cleared = 0;
    kernel
}

/// Take a CPU into the kernel.
pub fn enter(kernel: &mut TestKernel, cpu: usize, event: Event) {
    kernel.hardware.active = cpu;
    kernel.hardware.told[cpu] = false;
    kernel.hardware.cleared = 0;
    kernel.hardware.cpus[cpu].mode = Mode::Kernel;
    let now = kernel.hardware.time;
    if let Some(since) = kernel.hardware.busy[cpu].replace(now) {
        kernel.hardware.worked += now - since;
    }
    kernel.event(cpu, event);
    // The event may also have ended threads on other CPUs.
    for (cpu, state) in kernel.cpus.iter().enumerate() {
        if state.current == NONE
            && let Some(since) = kernel.hardware.busy[cpu].take()
        {
            kernel.hardware.worked += now - since;
        }
    }
}

/// Let a CPU follow the kernel's decision.
pub fn resume(kernel: &mut TestKernel, cpu: usize) -> Next {
    let next = kernel.next(cpu);
    // One step with the frames that lead to its pages, and what a call
    // needs, such as the tables of a mapping.
    let cleared = core::mem::take(&mut kernel.hardware.cleared);
    assert!(
        cleared <= STEP + 3 + 3,
        "others waited for {cleared} frames"
    );
    // A thread that could run waits beside a CPU that has nothing to do only
    // until one is told, and this one looks again before that is late.
    let idle = kernel.cpus.iter().any(|cpu| cpu.idle);
    let coming = kernel.hardware.told.contains(&true);
    let waits = kernel.ring.first != NONE;
    if let Next::Run { deadline, .. } | Next::Idle { deadline } = next
        && waits
        && idle
        && !coming
    {
        let now = kernel.hardware.time;
        let late = *kernel.hardware.unshared.get_or_insert(now) + PATIENCE;
        let sleeps = kernel.cpus[cpu].idle;
        assert!(!sleeps && now < late && deadline <= late, "a CPU sleeps");
    } else {
        kernel.hardware.unshared = None;
    }
    let works = kernel.cpus[cpu].current != NONE;
    kernel.hardware.busy[cpu] = works.then_some(kernel.hardware.time);
    let state = &mut kernel.hardware.cpus[cpu];
    let root = match next {
        Next::Run { root, .. } => Some(root),
        // An idle or stopped CPU goes back to the kernel's own root.
        _ => None,
    };
    // Loading a root drops every cached translation, but the image does not
    // load one that is already active.
    if state.loaded != root {
        state.cached.clear();
        state.loaded = root;
    }
    state.mode = match next {
        Next::Run { context, root, .. } => Mode::User { context, root },
        Next::Idle { .. } => Mode::Idle,
        Next::Stop { .. } => Mode::Kernel,
    };
    next
}
