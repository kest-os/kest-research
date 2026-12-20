//! Faults: tests that must end in one specific fatal report.
//!
//! A fault announces the report it expects and then triggers it. Most
//! triggers end in `ud2`, an invalid instruction that produces a different
//! report if the CPU allows a forbidden access.
//!
//! A fault that tests protection first performs a permitted access right
//! next to the forbidden one, so that a mapping which is missing altogether
//! cannot pass for one that is protected.

use crate::arch::{image, serial};
use crate::fatal::{self, Exception};
use crate::memory::Frames;
use core::arch::naked_asm;
use core::iter::repeat_n;
use core::ops::Range;
use core::panic::Location;
use core::ptr::read_volatile;
use kest_kernel_core::descriptors::{GDT_ENTRIES, USER_CODE, USER_DATA};
use kest_kernel_core::frames::Frame;
use kest_kernel_core::paging::{BUNDLE, ENTRIES, WINDOW};

/// What a fault does. Addresses are functions because the linker, not the
/// compiler, knows them.
pub(super) enum Fault {
    Panic,
    InvalidOpcode,
    Breakpoint,
    GeneralProtection,
    /// Overflow the boot stack, which no ordinary handler can report.
    StackOverflow,
    /// Enter from user mode with no usable user stack.
    UserEntry,
    /// Read an address that must not be mapped.
    Read(fn() -> u64),
    /// Write to an address that must be mapped read-only.
    Write(fn() -> u64),
    /// Jump to writable data.
    ExecuteData,
    /// Read the byte just below a stack, which must be an unmapped guard.
    GuardBelow(fn() -> Range<u64>),
    /// Read the byte just above a stack, which must be an unmapped guard.
    GuardAbove(fn() -> Range<u64>),
    /// Read the window after the last access to a newly allocated frame.
    WindowAfterUse(fn(&mut Frames<'_>, &mut Frame)),
}

pub(super) const FAULTS: &[(&str, Fault)] = &[
    ("panic", Fault::Panic),
    ("invalid-opcode", Fault::InvalidOpcode),
    ("breakpoint", Fault::Breakpoint),
    ("general-protection", Fault::GeneralProtection),
    ("stack-overflow", Fault::StackOverflow),
    ("user-entry", Fault::UserEntry),
    ("read-unmapped", Fault::Read(|| UNMAPPED)),
    ("write-to-code", Fault::Write(image::start)),
    ("write-to-constants", Fault::Write(image::rodata_start)),
    ("write-to-bundle", Fault::Write(|| BUNDLE)),
    ("execute-data", Fault::ExecuteData),
    (
        "guard-below-boot-stack",
        Fault::GuardBelow(image::boot_stack),
    ),
    (
        "guard-above-boot-stack",
        Fault::GuardAbove(image::boot_stack),
    ),
    (
        "guard-below-double-fault-stack",
        Fault::GuardBelow(image::double_fault_stack),
    ),
    (
        "guard-above-double-fault-stack",
        Fault::GuardAbove(image::double_fault_stack),
    ),
    ("guard-below-nmi-stack", Fault::GuardBelow(image::nmi_stack)),
    ("guard-above-nmi-stack", Fault::GuardAbove(image::nmi_stack)),
    (
        "guard-below-entry-stack",
        Fault::GuardBelow(image::entry_stack),
    ),
    (
        "guard-above-entry-stack",
        Fault::GuardAbove(image::entry_stack),
    ),
    ("window-after-use", Fault::WindowAfterUse(|_, _| {})),
    (
        "window-after-write",
        Fault::WindowAfterUse(|frames, frame| frames.write(frame, repeat_n(1, ENTRIES))),
    ),
    (
        "window-after-read",
        Fault::WindowAfterUse(|frames, frame| {
            // Mismatch at the first word must still close the window.
            assert!(!frames.matches(frame, repeat_n(1, ENTRIES)));
        }),
    ),
];

const BREAKPOINT: u32 = 3;
const INVALID_OPCODE: u32 = 6;
const DOUBLE_FAULT: u32 = 8;
const GENERAL_PROTECTION: u32 = 13;
const PAGE_FAULT: u32 = 14;

// Page-fault error bits. No bit set means a supervisor read of a page that
// is not present.
const PRESENT: u32 = 1 << 0;
const WRITE: u32 = 1 << 1;
const USER: u32 = 1 << 2;
const FETCH: u32 = 1 << 4;

/// A valid (canonical) lower-half address; the kernel maps nothing there.
const UNMAPPED: u64 = 0x0000_1234_5678_9abc;
/// The first selector past the end of the kernel's descriptor table.
const SELECTOR_PAST_TABLE: u64 = (GDT_ENTRIES * size_of::<u64>()) as u64;

/// Two bytes of writable data that decode as `ud2`. If data were executable,
/// jumping here would run them and report an invalid opcode instead.
static mut LANDING: [u8; 2] = [0x0f, 0x0b];

impl Fault {
    /// Announce the expected report under `name`, then cause it.
    pub(super) fn trigger(&self, name: &str, frames: &mut Frames<'_>) -> ! {
        match *self {
            Self::Panic => announce_and_panic(name),
            Self::InvalidOpcode => {
                expect(name, exception(INVALID_OPCODE, address_of(undefined as _)));
                undefined()
            }
            Self::Breakpoint => {
                // INT3 is a trap, so the CPU reports RIP of the next byte.
                expect(name, exception(BREAKPOINT, address_of(trap as _) + 1));
                trap()
            }
            Self::GeneralProtection => {
                let mut expected = exception(GENERAL_PROTECTION, address_of(load_segment as _));
                expected.error = Some(SELECTOR_PAST_TABLE as u32);
                expect(name, expected);
                // SAFETY: The selector lies outside the descriptor table, so
                // the load faults before it changes the segment register.
                unsafe { load_segment(SELECTOR_PAST_TABLE) }
            }
            Self::StackOverflow => {
                // The page fault cannot be delivered on a stack that is
                // itself unusable, so the CPU raises a double fault on the
                // dedicated stack. Its saved instruction pointer is undefined.
                expect(
                    name,
                    Exception {
                        vector: DOUBLE_FAULT,
                        rip: None,
                        error: Some(0),
                        address: None,
                    },
                );
                // SAFETY: The push lands in the guard page below the boot
                // stack and faults. That stack is never used again.
                unsafe { overflow_stack(image::boot_stack().start) }
            }
            Self::UserEntry => {
                expect(name, page_fault(UNMAPPED, USER | FETCH, UNMAPPED));
                // SAFETY: The kernel's root is active and maps no lower-half
                // pages. The very first fetch faults before any user code runs.
                unsafe { fetch_without_stack(UNMAPPED) }
            }
            Self::Read(address) => forbidden_read(name, address()),
            Self::Write(address) => {
                let address = address();
                control_read(address);
                expect(
                    name,
                    page_fault(address_of(store as _), PRESENT | WRITE, address),
                );
                // SAFETY: The page is mapped read-only, so the store faults
                // before it changes anything.
                unsafe { store(address) }
            }
            Self::ExecuteData => {
                let target = (&raw const LANDING).addr() as u64;
                control_read(target);
                expect(name, page_fault(target, PRESENT | FETCH, target));
                // SAFETY: The data page is not executable, so the fetch faults.
                unsafe { jump(target) }
            }
            Self::GuardBelow(stack) => {
                let lowest = stack().start;
                control_read(lowest);
                forbidden_read(name, lowest - 1)
            }
            Self::GuardAbove(stack) => {
                let end = stack().end;
                control_read(end - 1);
                forbidden_read(name, end)
            }
            Self::WindowAfterUse(access) => {
                let Ok(mut frame) = frames.allocate() else {
                    panic!("no free frame for the window test");
                };
                access(frames, &mut frame);
                frames.release(frame);
                // No intervening mapping can hide a stale translation.
                forbidden_read(name, WINDOW)
            }
        }
    }
}

fn announce(name: &str) -> serial::Record {
    let mut line = serial::record();
    line.bytes(b"kest: test fault ");
    line.bytes(name.as_bytes());
    line.bytes(b" expects ");
    line
}

fn expect(name: &str, exception: Exception) {
    let mut line = announce(name);
    exception.describe(&mut line);
    line.finish();
}

/// An exception that reports only where it happened.
fn exception(vector: u32, rip: u64) -> Exception {
    Exception {
        vector,
        rip: Some(rip),
        error: None,
        address: None,
    }
}

fn page_fault(rip: u64, error: u32, address: u64) -> Exception {
    Exception {
        vector: PAGE_FAULT,
        rip: Some(rip),
        error: Some(error),
        address: Some(address),
    }
}

fn address_of(function: *const ()) -> u64 {
    function.addr() as u64
}

#[track_caller]
fn announce_and_panic(name: &str) -> ! {
    // `track_caller` makes the panic below report the caller's location,
    // which is the same location announced here.
    let mut line = announce(name);
    fatal::describe_panic(Some(Location::caller()), &mut line);
    line.finish();
    panic!("deliberate panic")
}

/// The permitted access: read one byte that must be mapped.
fn control_read(address: u64) {
    // SAFETY: Every caller passes an address the kernel address space maps
    // readable: an image page, the bundle page or the inside edge of a stack.
    let _ = unsafe { read_volatile(core::ptr::without_provenance::<u8>(address as usize)) };
}

fn forbidden_read(name: &str, address: u64) -> ! {
    expect(name, page_fault(address_of(load as _), 0, address));
    // SAFETY: The address is unmapped, so the load faults without effect.
    unsafe { load(address) }
}

// The triggers. Each is a naked function, so the address of the instruction
// under test is known: it is the function's first instruction, except in
// `overflow_stack`, whose double fault reports no instruction at all.

// Rust emits no line table for naked assembly. Give the instruction
// sequence its call site's location without adding a prologue.
macro_rules! trigger {
    ($($args:tt)*) => {
        naked_asm!(
            ".ifndef .Lkest_fault_file",
            ".set .Lkest_fault_file, 1",
            concat!(".file 1 \"", file!(), "\""),
            ".endif",
            concat!(".loc 1 ", line!()),
            $($args)*
        )
    };
}

#[unsafe(naked)]
extern "C" fn undefined() -> ! {
    trigger!("ud2")
}

#[unsafe(naked)]
extern "C" fn trap() -> ! {
    trigger!("int3", "ud2")
}

/// # Safety
/// The load must fault.
#[unsafe(naked)]
unsafe extern "C" fn load(_address: u64) -> ! {
    trigger!("mov al, [rdi]", "ud2")
}

/// # Safety
/// The store must fault.
#[unsafe(naked)]
unsafe extern "C" fn store(_address: u64) -> ! {
    trigger!("mov byte ptr [rdi], 0xa5", "ud2")
}

/// # Safety
/// The instruction fetch at the target must fault.
#[unsafe(naked)]
unsafe extern "C" fn jump(_address: u64) -> ! {
    trigger!("jmp rdi", "ud2")
}

/// # Safety
/// The selector must be invalid, so that the load faults.
#[unsafe(naked)]
unsafe extern "C" fn load_segment(_selector: u64) -> ! {
    trigger!("mov ds, di", "ud2")
}

/// # Safety
/// The kernel's segments and task state must be loaded. The address must
/// be canonical and unmapped, and the entry stack must be available.
#[unsafe(naked)]
unsafe extern "C" fn fetch_without_stack(_address: u64) -> ! {
    trigger!(
        "push {data}",
        "push 0", // Unusable user RSP.
        "push 2", // Only the fixed RFLAGS bit. Interrupts stay masked.
        "push {code}",
        "push rdi",
        "iretq",
        data = const USER_DATA,
        code = const USER_CODE,
    )
}

/// # Safety
/// `_lowest` must be the lowest address of a stack with a guard page below.
#[unsafe(naked)]
unsafe extern "C" fn overflow_stack(_lowest: u64) -> ! {
    trigger!("mov rsp, rdi", "push rax", "ud2")
}
