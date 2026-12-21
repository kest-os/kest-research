//! Independent evidence from the linked image and the halted machine.
//! The runner derives the expected mappings from the ELF, independently of core.

use crate::{Result, qemu::MEMORY_MIB};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fmt::Write;
use std::ops::Range;

pub mod native;
pub mod result;

pub const PAGE: usize = 4096;
const SIZE: u64 = PAGE as u64;
const RAM: u64 = (MEMORY_MIB as u64) << 20;
pub const IMAGE: u64 = 0xffff_ffff_8000_0000;
const BUNDLE: u64 = 0xffff_ffff_4000_0000;
const WINDOW: u64 = 0xffff_ffff_0000_0000;
const UNMAPPED: u64 = 0x0000_1234_5678_9abc;
const ENTRIES: u64 = SIZE / 8;
const TAIL: u64 = 38 * SIZE;
pub const USER_ENTRY: u64 = 0x1000;
pub const USER_STACK: u64 = 0x4000;

// Exact x86-64 flags, including the preset accessed and dirty bits.
const LINK: u64 = 0x23;
const CODE: u64 = 0x21;
const CONSTANT: u64 = 0x8000_0000_0000_0021;
const DATA: u64 = 0x8000_0000_0000_0063;
const USER: u64 = 4;

/// Bounds from the three ELF load segments. Only the layout emitted by
/// Kest's linker script is accepted.
pub struct Layout {
    constants: u64,
    data: u64,
    tail: u64,
    sizes: [u64; 3],
}

impl Layout {
    pub fn read(bytes: &[u8]) -> Result<Self> {
        Ok(Self::segments(bytes)?.0)
    }

    /// The bytes stored in the file, excluding alignment and zero fill.
    pub fn segments(bytes: &[u8]) -> Result<(Self, [&[u8]; 3])> {
        const HEADER: usize = 64;
        const SEGMENT: usize = 56;
        const LOAD: u32 = 1;
        const RX: u32 = 5;
        const R: u32 = 4;
        const RW: u32 = 6;
        let bad = "expected an x86-64 ELF image with separate code, constants and data";
        let elf = bytes.get(..HEADER + 3 * SEGMENT).ok_or(bad)?;
        let word = |offset| u64::from_le_bytes(elf[offset..offset + 8].try_into().unwrap());
        // ELF64, little endian, executable, x86-64. Check the entry point,
        // program header offset, entry size and count before indexing them.
        if &elf[..7] != b"\x7fELF\x02\x01\x01"
            || elf[16..20] != [2, 0, 62, 0]
            || word(24) != IMAGE
            || word(32) != HEADER as u64
            || elf[54..58] != [SEGMENT as u8, 0, 3, 0]
        {
            return Err(bad.into());
        }
        let mut next = IMAGE;
        let mut starts = [0; 3];
        let mut segments = [&[][..]; 3];
        let mut sizes = [0; 3];
        for (index, flags) in [RX, R, RW].into_iter().enumerate() {
            let offset = HEADER + index * SEGMENT;
            let size = word(offset + 40);
            let file = word(offset + 8);
            let saved = word(offset + 32);
            if word(offset) != (u64::from(LOAD) | (u64::from(flags) << 32))
                || word(offset + 16) != next
                || size == 0
                || size > ENTRIES * SIZE
                || saved > size
                || file
                    .checked_add(saved)
                    .is_none_or(|end| end > bytes.len() as u64)
                || !file.is_multiple_of(SIZE)
                || word(offset + 48) != SIZE
            {
                return Err(bad.into());
            }
            segments[index] = &bytes[file as usize..(file + saved) as usize];
            starts[index] = next;
            sizes[index] = size;
            next += size.next_multiple_of(SIZE);
        }
        let [_, constants, data] = starts;
        if next > IMAGE + ENTRIES * SIZE || next < data + TAIL {
            return Err(bad.into());
        }
        Ok((
            Self {
                constants,
                data,
                tail: next - TAIL,
                sizes,
            },
            segments,
        ))
    }

    /// The loader reserves each segment up to the next page boundary,
    /// including zero-filled data and the space for the guards.
    fn image_bytes(&self) -> u64 {
        self.tail + TAIL - IMAGE
    }

    pub fn code_bytes(&self) -> u64 {
        self.sizes[0]
    }

    pub fn footprint(&self, name: &str) -> String {
        let [code, constants, writable] = self.sizes;
        let mut report = format!("{name:<16} {:>8} {:>12}", "bytes", "4 KiB pages");
        for (label, bytes) in [
            ("code", code),
            ("constants", constants),
            ("writable", writable),
            ("total", self.image_bytes()),
        ] {
            let pages = bytes.div_ceil(SIZE);
            write!(report, "\n  {label:<14} {bytes:>8} {pages:>12}").unwrap();
        }
        report
    }

    fn stacks(&self) -> [Range<u64>; 4] {
        // Page indices in the linker script's tail. Each end touches a guard.
        [3..19, 21..25, 27..31, 33..37]
            .map(|r| self.tail + r.start * SIZE..self.tail + r.end * SIZE)
    }

    fn guard(&self, address: u64) -> bool {
        self.stacks()
            .iter()
            .any(|s| address == s.start - SIZE || address == s.end)
    }
}

/// The monitor wraps the register dump in a JSON string with escaped newlines.
pub fn register(dump: &str, key: &str) -> Result<u64> {
    let mut fields = dump
        .split("\\n")
        .flat_map(str::split_ascii_whitespace)
        .filter_map(|field| {
            field
                .trim_end_matches("\\r")
                .strip_prefix(key)?
                .strip_prefix('=')
        });
    let value = fields.next().and_then(|v| u64::from_str_radix(v, 16).ok());
    match (value, fields.next()) {
        (Some(value), None) => Ok(value),
        _ => Err(format!("missing, malformed or repeated QEMU register {key}").into()),
    }
}

type Page = [u8; PAGE];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    Exit(u32),
    Deadline,
    Fault { vector: u32, rip: u64 },
    PageFault { rip: u64, error: u32, address: u64 },
}

impl Stop {
    pub fn vector(self) -> u32 {
        match self {
            Self::Exit(_) => 0x80,
            Self::Deadline => TIMER_VECTOR,
            Self::Fault { vector, .. } => vector,
            Self::PageFault { .. } => 14,
        }
    }
}

/// The hardware interrupt frame the CPU saved at the top of the entry stack.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryFrame {
    pub error: Option<u64>,
    pub rip: u64,
    pub rflags: u64,
    pub rsp: u64,
}

fn has_error_code(vector: u32) -> bool {
    matches!(vector, 8 | 10..=14 | 17)
}

const TIMER_VECTOR: u32 = 0x20;
const USER_FLAGS: u64 = 0x202;
const DIRECTION_FLAG: u64 = 1 << 10;
// QEMU can set RF in the saved frame. It clears on the next instruction.
const RESUME: u64 = 1 << 16;

// Firmware can raise the same exception before launch. Count all
// events from user mode and every attempt to use the exit gate.
pub(crate) fn user_events(trace: &str) -> impl Iterator<Item = usize> {
    trace.match_indices(": v=").filter_map(|(start, _)| {
        let header = trace[start..].lines().next().unwrap();
        (header.starts_with(": v=80 ") || header.contains(" cpl=3 ")).then_some(start)
    })
}

/// Find the interrupt and its register dump. Entry and delivery must
/// both be in user mode under the same private root.
fn user_event(trace: &str, root: u64, vector: u32) -> Result<(&str, &str)> {
    let mut events = user_events(trace);
    let (Some(start), None) = (events.next(), events.next()) else {
        return Err(format!("expected one QEMU interrupt {vector:#x} from user mode").into());
    };
    let (before, event) = trace.split_at(start);
    // Each 64-bit register dump starts with RAX. Ignore firmware activity
    // before entry and never borrow fields from the next interrupt.
    let entry = &before[before.rfind("\nRAX=").unwrap_or(0)..];
    fresh_entry(entry, root, vector == TIMER_VECTOR)?;
    delivery(before, event, root, vector)
}

fn fresh_entry(entry: &str, root: u64, check_flags: bool) -> Result<()> {
    if register(entry, "RIP")? != USER_ENTRY
        || register(entry, "CPL")? != 3
        || register(entry, "CR3")? != root
        || register(entry, "RSP")? != USER_STACK
        || register(entry, "RAX")? != 0
        || (check_flags && register(entry, "RFL")? != USER_FLAGS)
    {
        return Err("unexpected CPU state at program entry".into());
    }
    Ok(())
}

fn delivery<'a>(
    before: &str,
    event: &'a str,
    root: u64,
    vector: u32,
) -> Result<(&'a str, &'a str)> {
    if vector == TIMER_VECTOR && before.lines().rev().nth(1) != Some("Servicing hardware INT=0x20")
    {
        return Err("missing hardware timer interrupt".into());
    }
    let (header, dump) = event
        .split_once('\n')
        .ok_or("missing interrupt register dump")?;
    let dump = dump.split_once(": v=").map_or(dump, |(first, _)| first);
    if register(header, "v")? != u64::from(vector)
        || register(header, "cpl")? != 3
        || register(dump, "CPL")? != 3
        || register(dump, "CR3")? != root
    {
        return Err(format!("unexpected program interrupt: {header}").into());
    }
    Ok((header, dump))
}

/// Check the cause independently of the program's serial result and
/// return the hardware frame the CPU must have saved on the entry stack.
pub fn user_stop(
    trace: &str,
    root: u64,
    bundle: &[u8],
    stop: Stop,
    expected_rsp: u64,
) -> Result<EntryFrame> {
    let (header, dump) = user_event(trace, root, stop.vector())?;
    stop_frame(header, dump, bundle, stop, expected_rsp)
}

fn interrupt_return(file: &[u8], rip: u64, vector: u8) -> Result<u64> {
    code_return(file.get(8..).ok_or("missing code")?, rip, vector)
}

fn code_return(code: &[u8], rip: u64, vector: u8) -> Result<u64> {
    // QEMU reports the first prefix. The CPU saves the address
    // after the entire INT instruction, at most 15 bytes long.
    let code = rip
        .checked_sub(USER_ENTRY)
        .and_then(|offset| code.get(offset as usize..))
        .ok_or("interrupt outside program")?;
    let prefixes = code
        .iter()
        .take(13)
        .take_while(|byte| {
            matches!(byte,
                0x26 | 0x2e | 0x36 | 0x3e | 0x40..=0x4f | 0x64..=0x67 | 0xf2 | 0xf3
            )
        })
        .count();
    if !code[prefixes..].starts_with(&[0xcd, vector]) {
        return Err(format!("no INT {vector:#x} at {rip:#x} in the program").into());
    }
    Ok(rip + prefixes as u64 + 2)
}

/// For a supplied file there is no known answer, final stack pointer
/// or loop address. Derive the stop from QEMU before reading the result.
pub fn supplied_stop(trace: &str, root: u64, file: &[u8]) -> Result<(Stop, EntryFrame)> {
    supplied_turns(trace, root, file.get(8..).ok_or("missing code")?, 1)
}

fn supplied_turns(
    trace: &str,
    root: u64,
    code: &[u8],
    mut turns: u8,
) -> Result<(Stop, EntryFrame)> {
    let mut events = user_events(trace).peekable();
    while let Some(start) = events.next() {
        let (before, event) = trace.split_at(start);
        let header = event.lines().next().unwrap();
        let vector = u32::try_from(register(header, "v")?)?;
        let software = register(header, "i")?;
        // QEMU logs even a refused INT before the protection fault.
        // Only the exit gate can end a launch by software interrupt.
        if software == 1 && vector != 0x80 {
            continue;
        }
        let (header, dump) = delivery(before, event, root, vector)?;
        let result = program_event(header, dump, vector, code)?;
        if result.0 == Stop::Deadline && turns > 1 {
            turns -= 1;
            continue;
        }
        if events.peek().is_some() {
            return Err("user execution after stop".into());
        }
        return Ok(result);
    }
    Err("missing user stop".into())
}

fn program_event(header: &str, dump: &str, vector: u32, code: &[u8]) -> Result<(Stop, EntryFrame)> {
    let rip = register(dump, "RIP")?;
    if register(header, "i")? != u64::from(vector == 0x80) || register(header, "pc")? != rip {
        return Err("unexpected user interrupt".into());
    }
    let error = u32::try_from(register(header, "e")?)?;
    if error != 0 && !has_error_code(vector) {
        return Err("unexpected interrupt error code".into());
    }
    let mut frame = EntryFrame {
        error: has_error_code(vector).then_some(error.into()),
        rip,
        rflags: register(dump, "RFL")?,
        rsp: register(dump, "RSP")?,
    };
    let stop = match vector {
        0x80 => {
            frame.rip = code_return(code, rip, 0x80)?;
            Stop::Exit(register(dump, "RAX")? as u32)
        }
        TIMER_VECTOR => Stop::Deadline,
        14 => {
            let address = register(header, "CR2")?;
            if address != register(dump, "CR2")? {
                return Err("page fault address differs from CR2".into());
            }
            Stop::PageFault {
                rip,
                error,
                address,
            }
        }
        0 | 1 | 3..=7 | 11..=13 | 16 | 17 | 19 => Stop::Fault { vector, rip },
        _ => return Err(format!("unexpected user vector {vector}").into()),
    };
    Ok((stop, frame))
}

fn stop_frame(
    header: &str,
    dump: &str,
    bundle: &[u8],
    stop: Stop,
    expected_rsp: u64,
) -> Result<EntryFrame> {
    let rip = register(dump, "RIP")?;
    let rsp = register(dump, "RSP")?;
    if rsp != expected_rsp {
        return Err(format!("expected user RSP={expected_rsp:#x}, QEMU saw {rsp:#x}").into());
    }
    let rflags = register(dump, "RFL")?;
    let (software, error, expected_rip, saved_rip, saved_error) = match stop {
        Stop::Deadline => {
            // The loop follows mov esp, 0 and std. Both IF and DF must
            // still be set at the backward jump, before kernel entry.
            const JUMP: usize = 6;
            let loop_ip = USER_ENTRY + JUMP as u64;
            if bundle.get(8 + JUMP..) != Some(b"\xeb\xfe")
                || rflags != (USER_FLAGS | DIRECTION_FLAG)
            {
                return Err("expected the timer at the user loop with IF and DF set".into());
            }
            (0, 0, loop_ip, loop_ip, None)
        }
        Stop::Exit(value) => {
            let code = rip
                .checked_sub(USER_ENTRY)
                .and_then(|offset| bundle.get(8..)?.get(offset as usize..));
            if !code.is_some_and(|b| b.starts_with(&[0xcd, 0x80])) {
                return Err(format!("no exit instruction at {rip:#x} in the program").into());
            }
            let eax = register(dump, "RAX")? as u32;
            if eax != value {
                return Err(format!("expected exit value {value}, QEMU saw {eax}").into());
            }
            (1, 0, rip, rip + 2, None)
        }
        Stop::Fault { vector, rip } => (0, 0, rip, rip, has_error_code(vector).then_some(0)),
        Stop::PageFault {
            rip,
            address,
            error,
        } => {
            let target = register(header, "CR2")?;
            let cr2 = register(dump, "CR2")?;
            if target != address || cr2 != address {
                return Err(format!(
                    "expected a page fault at {address:#x}, QEMU reported {target:#x} and CR2={cr2:#x}"
                ).into());
            }
            (0, error, rip, rip, Some(u64::from(error)))
        }
    };
    if register(header, "i")? != software
        || register(header, "e")? != u64::from(error)
        || register(header, "pc")? != expected_rip
    {
        return Err(format!("unexpected program interrupt: {header}").into());
    }
    if rip != expected_rip {
        return Err(format!("expected an event at {expected_rip:#x}, QEMU saw {rip:#x}").into());
    }
    Ok(EntryFrame {
        error: saved_error,
        rip: saved_rip,
        rflags,
        rsp,
    })
}

// mov esp, 0 / std / jmp $. No exit, fault or usable user stack.
pub const LOOP: &[u8] = b"KEX1\x08\0\0\0\xbc\0\0\0\0\xfd\xeb\xfe";

/// Split at the second entry dump so each launch must independently
/// account for exactly one user interrupt, even if both use the same root.
fn two_launches(trace: &str) -> Result<(&str, &str)> {
    let exit = trace.rfind(": v=80 ").ok_or("missing second exit")?;
    let entry = trace[..exit]
        .rfind("\nRAX=")
        .ok_or("missing second entry")?;
    Ok(trace.split_at(entry))
}

pub fn recovery(trace: &str, first: u64, second: u64, example: &[u8]) -> Result<EntryFrame> {
    let (loop_trace, example_trace) = two_launches(trace)?;
    user_stop(loop_trace, first, LOOP, Stop::Deadline, 0)?;
    user_stop(example_trace, second, example, Stop::Exit(42), USER_STACK)
}

pub const RESIDENT_VALUES: [u8; 2] = [17, 29];

// Each program pushes its own value to the same virtual address, then
// pops it into RAX. The bytes remain in the lowest word of its stack.
fn resident_program(value: u8) -> [u8; 18] {
    let mut file = *b"KEX1\x0a\0\0\0\xbc\x08\x30\0\0\x6a\0\x58\xcd\x80";
    file[14] = value;
    file
}

pub fn residents(trace: &str, roots: [u64; 2], reverse: bool) -> Result<EntryFrame> {
    let (first, second) = two_launches(trace)?;
    let check = |log, index: usize| {
        let value = RESIDENT_VALUES[index];
        user_stop(
            log,
            roots[index],
            &resident_program(value),
            Stop::Exit(value.into()),
            0x3008,
        )
    };
    check(first, usize::from(reverse))?;
    check(second, usize::from(!reverse))
}

#[derive(Clone, Copy)]
pub enum Pair {
    Output(output::Case),
    Exits { reverse: bool },
    Switch,
    Survival(Peer),
}

#[derive(Clone, Copy)]
pub enum Peer {
    Fault,
    Loop,
}

struct Turn<'a> {
    entry: String,
    header: &'a str,
    dump: &'a str,
}

// QEMU dumps registers before running a translated block. Skip a stopped
// attempt only at entry, with the same block and registers on the retry.
fn skip_stopped_entries(mut run: &str) -> Result<&str> {
    while let Some((before, stop)) = run.split_once("\nStopped execution of TB chain before ") {
        let (target, retry) = stop.split_once('\n').ok_or("missing block after stop")?;
        let pc = format!("{USER_ENTRY:016x}");
        let Some(block) = target.trim_end().strip_suffix(&format!(" [{pc}]")) else {
            break;
        };
        let (prior, attempt) = before
            .rsplit_once("\nTrace 0: ")
            .ok_or("missing stopped block")?;
        let (label, dump) = attempt.split_once('\n').ok_or("missing stopped dump")?;
        let pointer = block
            .strip_prefix("0x")
            .and_then(|n| u64::from_str_radix(n, 16).ok());
        // EFER ends the x86-64 dump. A matching prefix isn't enough.
        register(dump.lines().next_back().unwrap_or(""), "EFER")?;
        if prior.contains(" CPL=3 ")
            || pointer.is_none()
            || !label.starts_with(&format!("{block} ["))
            || label.split('/').nth(1) != Some(&pc)
            || !dump.starts_with("RAX=")
            || register(dump, "CPL")? != 3
            || register(dump, "RIP")? != USER_ENTRY
            || !retry.starts_with(&format!("Trace 0: {attempt}\n"))
        {
            return Err("unverified retry of a stopped entry block".into());
        }
        run = &stop[target.len()..]; // Keep the newline before Trace.
    }
    Ok(run)
}

/// Logging covers the whole user code page. Split at the first dump
/// after delivery, keeping each turn's own entry.
fn next_turn<'a>(trace: &mut &'a str, root: u64, vector: u32) -> Result<Turn<'a>> {
    let start = user_events(trace).next().ok_or("missing user turn")?;
    let (run, event) = trace.split_at(start);
    // The interrupt has its own dump. Keep the next block's trace header
    // with its registers so a retry can be verified on any turn.
    let (_, body) = event.split_once('\n').ok_or("missing interrupt dump")?;
    let end = body.find("\nRAX=").unwrap_or(body.len());
    let end = body[..end].find("\nTrace 0: ").unwrap_or(end);
    let (event, rest) = event.split_at(event.len() - body.len() + end);
    *trace = rest;
    let (header, dump) = delivery(run, event, root, vector)?;
    let mut entries = skip_stopped_entries(run)?
        .split("\nRAX=")
        .skip(1)
        .skip_while(|d| !d.contains(" CPL=3 "));
    let entry = entries
        .next()
        .ok_or("missing first instruction of a turn")?;
    for block in entries {
        if register(block, "RIP")? == USER_ENTRY || register(block, "CR3")? != root {
            return Err("unexpected program entry inside a turn".into());
        }
    }

    Ok(Turn {
        entry: format!("RAX={entry}"),
        header,
        dump,
    })
}

const ADDITIONS: u32 = 2_500_000;
const ADDEND: u8 = 17;
pub const SUM: u32 = ADDITIONS * ADDEND as u32;
const SURVIVOR: &[u8] =
    b"KEX1\x13\0\0\0\xbc\x08\x30\0\0\x6a\x11\xb9\xa0\x25\x26\0\x03\x04\x24\xe2\xfb\xcd\x80";

impl Peer {
    fn file(self) -> &'static [u8] {
        match self {
            Self::Fault => b"KEX1\x08\0\0\0\xbc\0\0\0\0\xfd\x0f\x0b",
            Self::Loop => LOOP,
        }
    }
}

/// A timer must interrupt the sum, then B must stop, then the same
/// calculation must finish. No other user interrupt is expected.
pub fn survival(mut trace: &str, [a, b]: [u64; 2], peer: Peer) -> Result<EntryFrame> {
    if user_events(trace).count() != 3 {
        return Err("expected a pause, a peer stop and a survivor exit".into());
    }
    let pause = next_turn(&mut trace, a, TIMER_VECTOR)?;
    fresh_entry(&pause.entry, a, true)?;
    let rip = register(pause.dump, "RIP")?;
    let left = register(pause.dump, "RCX")?;
    // LOOP decrements RCX after ADD. At LOOP, the current addend
    // already contributes to RAX but is still included in RCX.
    let at_loop = match rip.checked_sub(USER_ENTRY) {
        Some(12) => false,
        Some(15) => true,
        _ => return Err("timer missed the survivor's addition loop".into()),
    };
    // The sum stays positive and fits in 32 bits. Only parity and
    // auxiliary carry can vary after ADD.
    const VARIABLE_FLAGS: u64 = (1 << 2) | (1 << 4);
    if register(pause.header, "pc")? != rip
        || register(pause.header, "i")? != 0
        || register(pause.header, "e")? != 0
        || register(pause.dump, "RFL")? & !VARIABLE_FLAGS != USER_FLAGS
        || register(pause.dump, "RSP")? != 0x3000
        || !(1..=u64::from(ADDITIONS)).contains(&left)
    {
        return Err("invalid survivor timer state".into());
    }
    let completed = u64::from(ADDITIONS) - left + u64::from(at_loop);
    if !(1..u64::from(ADDITIONS)).contains(&completed)
        || register(pause.dump, "RAX")? != completed * u64::from(ADDEND)
    {
        return Err("expected a partial sum at the first timer".into());
    }

    let stop = match peer {
        Peer::Fault => Stop::Fault {
            vector: 6,
            rip: USER_ENTRY + 6,
        },
        Peer::Loop => Stop::Deadline,
    };
    let failed = next_turn(&mut trace, b, stop.vector())?;
    fresh_entry(&failed.entry, b, true)?;
    let frame = stop_frame(failed.header, failed.dump, peer.file(), stop, 0)?;
    if frame.rflags != USER_FLAGS | DIRECTION_FLAG {
        return Err("expected the peer to stop with IF and DF set".into());
    }

    let exit = Stop::Exit(SUM);
    let finish = next_turn(&mut trace, a, exit.vector())?;
    for key in ["CPL", "CR3", "RIP", "RSP", "RAX", "RCX"] {
        if register(&finish.entry, key)? != register(pause.dump, key)? {
            return Err(format!("survivor resumed with a different {key}").into());
        }
    }
    if register(&finish.entry, "RFL")? & !RESUME != register(pause.dump, "RFL")?
        || register(finish.dump, "RCX")? != 0
        || !trace.is_empty()
    {
        return Err("unexpected execution while finishing the sum".into());
    }
    stop_frame(finish.header, finish.dump, SURVIVOR, exit, 0x3000)
}

// Both loops add the value from the bottom of the private stack to R12.
// FS or GS is null and only the first program leaves the value pushed.
const COUNTERS: [&[u8]; 2] = [
    b"KEX1\x41\0\0\0\x8e\xe0\xbc\x08\x30\0\0\
      \x6a\xa1\x5b\x6a\xa2\x59\x6a\xa3\x5a\x6a\xa4\x5e\x6a\xa5\x5f\x6a\xa6\x5d\
      \x6a\xa7\x41\x58\x6a\xa8\x41\x59\x6a\xa9\x41\x5a\x6a\xaa\x41\x5b\
      \x6a\xab\x41\x5d\x6a\xac\x41\x5e\x6a\xad\x41\x5f\
      \x6a\x11\x8b\x04\x24\xfd\x4d\x8d\x24\x04\xeb\xfa",
    b"KEX1\x3f\0\0\0\x8e\xe8\xbc\x08\x30\0\0\
      \x6a\xb1\x5b\x6a\xb2\x59\x6a\xb3\x5a\x6a\xb4\x5e\x6a\xb5\x5f\x6a\xb6\x5d\
      \x6a\xb7\x41\x58\x6a\xb8\x41\x59\x6a\xb9\x41\x5a\x6a\xba\x41\x5b\
      \x6a\xbb\x41\x5d\x6a\xbc\x41\x5e\x6a\xbd\x41\x5f\
      \x6a\x1d\x58\xf9\x4d\x8d\x24\x04\xeb\xfa",
];

// QEMU pads two-character register names with a space before the equals sign.
fn counter_state(dump: &str, root: u64, index: usize, frame: EntryFrame, count: u64) -> Result<()> {
    let dump = dump.replace(" =", "=");
    let running = count != 0;
    let stride = if running { RESIDENT_VALUES[index] } else { 0 };
    let data = 0x2b;
    for (key, expected) in [
        ("CPL", 3),
        ("CR3", root),
        ("RIP", frame.rip),
        ("RSP", frame.rsp),
        ("RAX", stride.into()),
        ("R12", count),
        ("CS", 0x33),
        ("SS", data),
        ("DS", data),
        ("ES", data),
        ("FS", if running && index == 0 { 0 } else { data }),
        ("GS", if running && index == 1 { 0 } else { data }),
    ] {
        if register(&dump, key)? != expected {
            return Err(format!("unexpected {key} for counter under root {root:#x}").into());
        }
    }
    // PUSH sign-extends each byte to a full word. Fresh entries must
    // still see zeroes before the program assigns its own register tags.
    let first = [0xa1_u8, 0xb1][index];
    for (key, tag) in [
        "RBX", "RCX", "RDX", "RSI", "RDI", "RBP", "R8", "R9", "R10", "R11", "R13", "R14", "R15",
    ]
    .into_iter()
    .zip(first..)
    {
        let expected = if running { tag as i8 as u64 } else { 0 };
        if register(&dump, key)? != expected {
            return Err(format!("unexpected {key} for counter under root {root:#x}").into());
        }
    }
    let flags = register(&dump, "RFL")?;
    if flags != frame.rflags && !(running && flags == frame.rflags | RESUME) {
        return Err("unexpected flags in counting program".into());
    }
    Ok(())
}

/// Compare the first instruction of each turn with the previous interrupt
/// for that root. The loop may run any number of times between the two.
pub fn switching(mut trace: &str, roots: [u64; 2]) -> Result<EntryFrame> {
    if user_events(trace).count() != 4 {
        return Err("expected exactly four user timer interrupts".into());
    }
    let initial = EntryFrame {
        error: None,
        rip: USER_ENTRY,
        rflags: USER_FLAGS,
        rsp: USER_STACK,
    };
    let mut saved = [(initial, 0); 2];
    for index in [0, 1, 0, 1] {
        let root = roots[index];
        let Turn {
            entry,
            header,
            dump,
        } = next_turn(&mut trace, root, TIMER_VECTOR)?;
        let (previous, count) = saved[index];
        counter_state(&entry, root, index, previous, count)?;

        let rip = register(dump, "RIP")?;
        // Both end in a four-byte LEA and a two-byte backward jump.
        let end = USER_ENTRY + COUNTERS[index].len() as u64 - 8;
        if ![end - 6, end - 2].contains(&rip)
            || register(header, "pc")? != rip
            || register(header, "e")? != 0
            || register(header, "i")? != 0
        {
            return Err("expected a hardware timer in the counting loop".into());
        }
        let frame = EntryFrame {
            error: None,
            rip,
            rflags: USER_FLAGS | [DIRECTION_FLAG, 1][index],
            rsp: [0x3000, 0x3008][index],
        };
        let next = register(dump, "R12")?;
        if next <= count || !next.is_multiple_of(RESIDENT_VALUES[index].into()) {
            return Err("counter did not advance by its own stride".into());
        }
        counter_state(dump, root, index, frame, next)?;
        saved[index] = (frame, next);
    }
    if !trace.is_empty() {
        return Err("unexpected execution after both counters stopped".into());
    }
    Ok(saved[1].0)
}

/// The kernel is always inspected. A scenario may name additional memory
/// that must still be intact at halt.
pub enum Inspection {
    ProjectRefused,
    ProjectRecovery {
        programs: Vec<(u64, Vec<u8>, bool)>,
        queue: Option<u64>,
        fresh: bool,
        frame: Option<EntryFrame>,
    },
    Project {
        queue: Option<u64>,
        roots: [u64; 2],
        reader: Vec<u8>,
        provider: &'static [u8],
        frame: Option<EntryFrame>,
    },
    Result {
        root: u64,
        slot: u64,
        file: Range<usize>,
        frame: EntryFrame,
    },
    Native {
        root: u64,
        frame: EntryFrame,
        expected: Option<native::Fixture>,
    },
    Supplied {
        root: u64,
        frame: EntryFrame,
    },
    Search {
        root: u64,
        frame: Option<EntryFrame>,
    },
    Storage {
        roots: [u64; 2],
        reply: Option<&'static [u8; 64]>,
        queue: Option<(u64, &'static [u8; 64])>,
        frame: EntryFrame,
    },
    Workloads {
        roots: [u64; 4],
        frame: Option<EntryFrame>,
    },
    ServiceRecovery {
        roots: [[u64; 2]; 3],
        frame: Option<EntryFrame>,
    },
    Service {
        roots: [u64; 3],
        frame: Option<EntryFrame>,
    },
    Session {
        root: u64,
        code: Vec<u8>,
        last: Option<(u64, Vec<u8>)>,
        frame: EntryFrame,
        waiting: bool,
    },
    Prompt {
        root: u64,
        last: Option<(u64, &'static [u8])>,
        frame: EntryFrame,
    },
    Kernel,
    ReusedFrame(u64),
    Residents {
        pair: Pair,
        roots: [u64; 2],
        frame: Option<EntryFrame>,
    },
    Program {
        root: u64,
        stack: &'static [u8],
        frame: Option<EntryFrame>,
    },
}

struct KernelMappings {
    load: u64,
    shared: u64,
    claimed: Vec<u64>,
    owned: BTreeSet<u64>,
}

/// A table must have exactly the expected nonzero slots. Each address is
/// checked before it becomes an argument to a physical memory read.
fn table<const N: usize>(bytes: &Page, entries: [(u64, u64); N]) -> Result<[u64; N]> {
    let mut addresses = [0; N];
    table_into(bytes, &entries, &mut addresses)?;
    Ok(addresses)
}

fn table_into(bytes: &Page, entries: &[(u64, u64)], addresses: &mut [u64]) -> Result<()> {
    assert_eq!(entries.len(), addresses.len());
    for (slot, word) in bytes.as_chunks::<8>().0.iter().enumerate() {
        let entry = u64::from_le_bytes(*word);
        if let Some(i) = entries.iter().position(|&(index, _)| index == slot as u64) {
            let address = entry & (RAM - SIZE);
            let flags = entries[i].1;
            if address == 0 || entry != (address | flags) {
                return Err(format!(
                    "expected a frame with flags {flags:#x} in slot {slot}, found {entry:#x}"
                )
                .into());
            }
            addresses[i] = address;
        } else if entry != 0 {
            return Err(format!("unexpected mapping in slot {slot}: {entry:#x}").into());
        }
    }
    Ok(())
}

fn padded(page: &Page, bytes: &[u8]) -> bool {
    page.starts_with(bytes) && page[bytes.len()..].iter().all(|&b| b == 0)
}

/// In memory order the CPU saved the optional error code, RIP, CS,
/// RFLAGS, RSP and SS. A fault may set the resume bit in the saved flags.
fn entry_frame(page: &Page, expected: EntryFrame) -> Result<()> {
    let words = page.as_chunks::<8>().0;
    let end = words.len();
    let word = |from_end: usize| u64::from_le_bytes(words[end - from_end]);
    let (rip, cs, rflags, rsp, ss) = (word(5), word(4), word(3), word(2), word(1));
    let error_ok = expected.error.is_none_or(|error| word(6) == error);
    if error_ok
        && rip == expected.rip
        && cs == 0x33
        && rflags & !RESUME == expected.rflags & !RESUME
        && rsp == expected.rsp
        && ss == 0x2b
    {
        Ok(())
    } else {
        let frame: [u64; 6] = std::array::from_fn(|i| word(6 - i));
        Err(format!("unexpected frame on the entry stack: {frame:#x?}").into())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Counts {
    pub managed: u64,
    pub reserved: u64,
    pub extents: u64,
}

impl Layout {
    /// The request block starts the writable segment. The loader's responses
    /// stay in reserved RAM after the switch, outside the kernel's mappings.
    fn counts(
        &self,
        requests: u64,
        module_pages: u64,
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<(Counts, Vec<bool>)> {
        const USABLE: u64 = 0;
        const LOADER_RECLAIMABLE: u64 = 5;
        const MAX_ENTRIES: u64 = 256;
        const MAP_RESPONSE: usize = 168;
        const DIRECT_RESPONSE: usize = 216;
        let block = read(requests)?;
        let pointer = |offset| u64::from_le_bytes(block[offset..offset + 8].try_into().unwrap());
        let direct = pointer(DIRECT_RESPONSE);
        // The pinned loader aligns the direct map to at least the size of
        // RAM. Confirm the inferred base against its response before use.
        let base = direct & !(RAM - 1);
        let mut pages = BTreeMap::new();
        let mut word = |pointer: u64, index: u64| -> Result<u64> {
            let address = pointer
                .checked_sub(base)
                .and_then(|p| p.checked_add(8 * index))
                .filter(|p| *p < RAM && p.is_multiple_of(8))
                .ok_or("invalid loader map pointer")?;
            let page = address / SIZE * SIZE;
            let bytes = match pages.entry(page) {
                Entry::Occupied(slot) => slot.into_mut(),
                Entry::Vacant(slot) => slot.insert(read(page)?),
            };
            let offset = (address % SIZE) as usize;
            Ok(u64::from_le_bytes(
                bytes[offset..offset + 8].try_into().unwrap(),
            ))
        };
        if base < 0xffff_8000_0000_0000 || word(direct, 0)? != 0 || word(direct, 1)? != base {
            return Err("unexpected loader direct map".into());
        }
        let map = pointer(MAP_RESPONSE);
        let count = word(map, 1)?;
        if word(map, 0)? != 0 || !(1..=MAX_ENTRIES).contains(&count) {
            return Err("unexpected loader map response".into());
        }
        let entries = word(map, 2)?;

        // Mark individual frames, then count runs. The image and the
        // module are reserved independently of map kinds.
        let mut usable = vec![false; (RAM / SIZE) as usize];
        let mut reserved = self.image_bytes() / SIZE + module_pages;
        let mut previous_end = 0;
        for index in 0..count {
            let entry = word(entries, index)?;
            let kind = word(entry, 2)?;
            let length = word(entry, 1)?;
            if !matches!(kind, USABLE | LOADER_RECLAIMABLE) || length == 0 {
                continue;
            }
            let start = word(entry, 0)?;
            if start < previous_end
                || start >= RAM
                || length > RAM - start
                || !start.is_multiple_of(SIZE)
                || !length.is_multiple_of(SIZE)
            {
                return Err("invalid RAM range in loader map".into());
            }
            previous_end = start + length;
            if kind == LOADER_RECLAIMABLE {
                reserved += length / SIZE;
            } else {
                usable[(start / SIZE) as usize..(previous_end / SIZE) as usize].fill(true);
            }
        }
        reserved += u64::from(usable[0]);
        usable[0] = false;
        let counts = Counts {
            managed: usable.iter().filter(|&&free| free).count() as u64,
            reserved,
            extents: usable
                .windows(2)
                .filter(|pair| *pair == [false, true])
                .count() as u64,
        };
        Ok((counts, usable))
    }

    fn memory(
        &self,
        root: u64,
        bundle: &[u8],
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<KernelMappings> {
        if root == 0 || root >= RAM || !root.is_multiple_of(SIZE) {
            return Err(format!("invalid root table {root:#x}").into());
        }
        let slot = |address: u64, shift| (address >> shift) % ENTRIES;
        let [shared] = table(&read(root)?, [(slot(IMAGE, 39), LINK)])?;
        let dirs = table(
            &read(shared)?,
            [WINDOW, BUNDLE, IMAGE].map(|a| (slot(a, 30), LINK)),
        )?;
        let mut owned = BTreeSet::from([root, shared]);
        let mut leaves = [0; 3];
        for (leaf, dir) in leaves.iter_mut().zip(dirs) {
            [*leaf] = table(&read(dir)?, [(0, LINK)])?;
            owned.extend([dir, *leaf]);
        }
        let [window, copy, image] = leaves;
        table(&read(window)?, [])?;
        let pages = bundle.len().div_ceil(PAGE);
        if !(1..=128).contains(&pages) {
            return Err("unexpected bundle size".into());
        }
        let slots: Vec<_> = (0..pages as u64).map(|i| (i, CONSTANT)).collect();
        let mut claimed = vec![root, shared, dirs[0], dirs[1], dirs[2], copy, image];
        let tables = claimed.len();
        claimed.resize(tables + pages, 0);
        let frames = &mut claimed[tables..];
        table_into(&read(copy)?, &slots, frames)?;
        owned.extend(frames.iter().copied());
        if owned.len() != 8 + pages {
            return Err("page tables and bundle must occupy distinct frames".into());
        }
        for (&frame, bytes) in frames.iter().zip(bundle.chunks(PAGE)) {
            if !padded(&read(frame)?, bytes) {
                return Err("physical bundle bytes or padding differ".into());
            }
        }

        // The loader places the image contiguously. Only the window table
        // belongs to both the image and the set of live tables.
        let entries = read(image)?;
        let load = u64::from_le_bytes(entries[..8].try_into().unwrap()) & (RAM - SIZE);
        let end = self.tail + TAIL;
        if load == 0 || load + (end - IMAGE) > RAM || window != load + (self.tail - IMAGE) + SIZE {
            return Err("unexpected image or window table backing".into());
        }
        owned.remove(&window);
        for (index, word) in entries.as_chunks::<8>().0.iter().enumerate() {
            let offset = index as u64 * SIZE;
            let address = IMAGE + offset;
            let physical = load + offset;
            if address < end && !owned.insert(physical) {
                return Err(format!("image aliases another frame at {physical:#x}").into());
            }
            let expected = if address >= end || self.guard(address) {
                0
            } else if address < self.constants {
                physical | CODE
            } else if address < self.data {
                physical | CONSTANT
            } else {
                physical | DATA
            };
            let actual = u64::from_le_bytes(*word);
            if actual != expected {
                return Err(format!(
                    "page {address:#x}: expected {expected:#x}, found {actual:#x}"
                )
                .into());
            }
        }
        Ok(KernelMappings {
            load,
            shared,
            claimed,
            owned,
        })
    }

    /// Follow the CPU's loaded task register, independently of the image's
    /// symbol names. The task state must be in writable data before the tail.
    fn task_state(
        &self,
        dump: &str,
        load: u64,
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<()> {
        let mut registers = dump.split("\\n").filter_map(|line| {
            let (name, fields) = line.split_once('=')?;
            (name.trim() == "TR").then_some(fields)
        });
        let (Some(fields), None) = (registers.next(), registers.next()) else {
            return Err("missing or repeated QEMU task register".into());
        };
        // QEMU prints the selector, base and inclusive limit in hexadecimal.
        let mut fields = fields.trim_end_matches("\\r").split_ascii_whitespace();
        let mut next = || u64::from_str_radix(fields.next()?, 16).ok();
        let (Some(0x18), Some(base), Some(103)) = (next(), next(), next()) else {
            return Err("unexpected QEMU task register".into());
        };
        let [_, double, nmi, entry] = self.stacks();
        let mut expected = [0; 104];
        for (offset, top) in [(4, entry.end), (36, double.end), (44, nmi.end)] {
            expected[offset..offset + 8].copy_from_slice(&top.to_le_bytes());
        }
        expected[102..].copy_from_slice(&104u16.to_le_bytes());
        if !(self.data..=self.tail - expected.len() as u64).contains(&base) {
            return Err("task state outside kernel data".into());
        }

        // The task state can straddle two pages.
        let mut address = load + (base - IMAGE);
        let mut left = &expected[..];
        while !left.is_empty() {
            let offset = (address % SIZE) as usize;
            let page = read(address - offset as u64)?;
            let count = left.len().min(PAGE - offset);
            if page[offset..offset + count] != left[..count] {
                return Err("unexpected stack pointer or other task state".into());
            }
            left = &left[count..];
            address += count as u64;
        }
        Ok(())
    }

    /// Check the CPU where it actually stopped. Only a stack overflow
    /// or an entry from user mode should have left the boot stack.
    pub fn verify(
        &self,
        dump: &str,
        fault: Option<&str>,
        report: &str,
        bundle: &[u8],
        inspection: Inspection,
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<Counts> {
        let [boot, double, _, entry] = self.stacks();
        let stack = match fault {
            Some("stack-overflow") => &double,
            Some("user-entry") => &entry,
            _ => &boot,
        };
        if !stack.contains(&register(dump, "RSP")?)
            || !(IMAGE..self.constants).contains(&register(dump, "RIP")?)
        {
            return Err("halt outside the expected stack or code".into());
        }
        const INTERRUPT_ENABLE: u64 = 1 << 9;
        if register(dump, "RFL")? & INTERRUPT_ENABLE != 0 {
            return Err("interrupts enabled at halt".into());
        }
        // Paging, write protection, four levels, long mode and no-execute.
        for (name, expected) in [("CR0", 0x8001_0011), ("CR4", 0x20), ("EFER", 0xd00)] {
            if register(dump, name)? != expected {
                return Err(format!("unexpected {name} at halt").into());
            }
        }
        if let Some(name) = fault {
            self.fault(name, report, register(dump, "CR2")?)?;
        }
        if bundle.len() > 4 * PAGE
            && !matches!(
                inspection,
                Inspection::Native { .. } | Inspection::Result { .. }
            )
        {
            return Err("oversized ordinary bundle".into());
        }
        let kernel = self.memory(register(dump, "CR3")?, bundle, &mut read)?;
        self.task_state(dump, kernel.load, &mut read)?;
        if matches!(
            inspection,
            Inspection::Native { .. } | Inspection::Result { .. }
        ) {
            // The batch of frame tokens lives on the boot stack. Look
            // for any spill into its bottom quarter, initially zero.
            for page in 0..4 {
                if read(kernel.load + (boot.start - IMAGE) + page * SIZE)? != [0; PAGE] {
                    return Err("native launch consumed the boot stack margin".into());
                }
            }
        }
        let saved = match (fault, &inspection) {
            (_, Inspection::Project { frame, .. } | Inspection::ProjectRecovery { frame, .. }) => {
                *frame
            }
            (Some("user-entry"), _) => Some(EntryFrame {
                error: Some(0x14),
                rip: UNMAPPED,
                rflags: 2,
                rsp: 0,
            }),
            (
                _,
                Inspection::Session { frame, .. }
                | Inspection::Prompt { frame, .. }
                | Inspection::Storage { frame, .. }
                | Inspection::Native { frame, .. }
                | Inspection::Result { frame, .. }
                | Inspection::Supplied { frame, .. },
            ) => Some(*frame),
            (
                _,
                Inspection::Program { frame, .. }
                | Inspection::Search { frame, .. }
                | Inspection::Residents { frame, .. }
                | Inspection::Workloads { frame, .. }
                | Inspection::Service { frame, .. }
                | Inspection::ServiceRecovery { frame, .. },
            ) => Some(frame.ok_or("missing expected frame on the entry stack")?),
            _ => None,
        };
        if let Some(frame) = saved {
            entry_frame(&read(kernel.load + (entry.end - IMAGE) - SIZE)?, frame)?;
        }
        let (counts, usable) = self.counts(
            kernel.load + (self.data - IMAGE),
            bundle.len().div_ceil(PAGE) as u64,
            &mut read,
        )?;
        let check_pool = matches!(
            inspection,
            Inspection::Project { .. }
                | Inspection::ProjectRecovery { .. }
                | Inspection::ProjectRefused
                | Inspection::Storage { .. }
                | Inspection::Search { .. }
                | Inspection::Native { .. }
                | Inspection::Result { .. }
                | Inspection::Supplied { .. }
                | Inspection::Session { .. }
        );
        let load = kernel.load;
        let charged = kernel.inspect(inspection, bundle, &usable, &mut read)?;
        if check_pool {
            self.check_pool(load, &charged, &usable, read)?;
        }
        Ok(counts)
    }

    /// A matching announcement and report can still name the wrong target.
    fn fault(&self, name: &str, report: &str, cr2: u64) -> Result<()> {
        let (_, detail) = report
            .split_once(" phase=ready ")
            .ok_or("no ready fatal report")?;
        let [boot, double, nmi, entry] = self.stacks();
        const READ: u32 = 0;
        const WRITE: u32 = 3;
        const FETCH: u32 = 17;
        const USER_FETCH: u32 = 20;
        let mismatch = || format!("unexpected {name} report `{detail}` (QEMU CR2={cr2:016x})");
        if name == "panic" {
            return detail
                .starts_with("panic at kernel/src/selftest/faults.rs:")
                .then_some(())
                .ok_or_else(|| mismatch().into());
        }
        if name == "stack-overflow" {
            return (detail == "exception vector=8 error=00000000")
                .then_some(())
                .ok_or_else(|| mismatch().into());
        }
        let rip = detail
            .split_whitespace()
            .find_map(|field| field.strip_prefix("rip="))
            .and_then(|word| u64::from_str_radix(word, 16).ok())
            .ok_or_else(mismatch)?;
        let expected_rip = match name {
            "execute-data" => (self.data..self.tail).contains(&rip),
            "user-entry" => rip == UNMAPPED,
            _ => (IMAGE..self.constants).contains(&rip),
        };
        if !expected_rip {
            return Err(mismatch().into());
        }
        let expected = match name {
            "invalid-opcode" => format!("exception vector=6 rip={rip:016x}"),
            "breakpoint" => format!("exception vector=3 rip={rip:016x}"),
            "general-protection" => format!("exception vector=13 rip={rip:016x} error=00000038"),
            _ => {
                let (error, target) = match name {
                    "read-unmapped" => (READ, UNMAPPED),
                    "write-to-code" => (WRITE, IMAGE),
                    "write-to-constants" => (WRITE, self.constants),
                    "write-to-bundle" => (WRITE, BUNDLE),
                    "execute-data" => (FETCH, rip),
                    "user-entry" => (USER_FETCH, UNMAPPED),
                    "guard-below-boot-stack" => (READ, boot.start - 1),
                    "guard-above-boot-stack" => (READ, boot.end),
                    "guard-below-double-fault-stack" => (READ, double.start - 1),
                    "guard-above-double-fault-stack" => (READ, double.end),
                    "guard-below-nmi-stack" => (READ, nmi.start - 1),
                    "guard-above-nmi-stack" => (READ, nmi.end),
                    "guard-below-entry-stack" => (READ, entry.start - 1),
                    "guard-above-entry-stack" => (READ, entry.end),
                    "window-after-use" | "window-after-write" | "window-after-read" => {
                        (READ, WINDOW)
                    }
                    _ => return Err(mismatch().into()),
                };
                if cr2 != target {
                    return Err(mismatch().into());
                }
                format!("exception vector=14 rip={rip:016x} error={error:08x} cr2={cr2:016x}")
            }
        };
        if detail != expected {
            return Err(mismatch().into());
        }
        Ok(())
    }
}

impl Layout {
    /// Reconstruct every active bitmap word from the loader's extents.
    /// At an input wait the prompt is still charged. At halt only the
    /// kernel tables and bundle may remain.
    /// Find the complete sequence once in writable data, independently
    /// of Rust field order, symbols and any pointer supplied by the guest.
    fn check_pool(
        &self,
        load: u64,
        charged: &[u64],
        usable: &[bool],
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<()> {
        let mut words = Vec::<u64>::new();
        let mut offset = 0;
        for (frame, &managed) in usable.iter().enumerate() {
            if !managed {
                offset = 0;
                continue;
            }
            if offset == 0 {
                words.push(0);
            }
            if !charged.contains(&(frame as u64 * SIZE)) {
                *words.last_mut().unwrap() |= 1 << offset;
            }
            offset = (offset + 1) % 64;
        }
        let expected = words
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>();
        let mut writable = Vec::new();
        for page in (self.data..self.tail).step_by(PAGE) {
            writable.extend(read(load + (page - IMAGE))?);
        }
        if expected.is_empty()
            || writable
                .windows(expected.len())
                .step_by(8)
                .filter(|w| *w == expected)
                .count()
                != 1
        {
            return Err("pool bitmap disagrees with live frames".into());
        }
        Ok(())
    }
}

impl KernelMappings {
    /// Return the frames that must still be charged. A stopped child's
    /// mappings may remain readable in QEMU after the pool releases them.
    fn inspect(
        mut self,
        inspection: Inspection,
        bundle: &[u8],
        usable: &[bool],
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<Vec<u64>> {
        let mut charged = self.claimed;
        for &address in &charged {
            if usable.get((address / SIZE) as usize) != Some(&true) {
                return Err(format!("boot frame at {address:#x} is not in usable RAM").into());
            }
        }
        // Check each address before asking QEMU for its bytes. Recording
        // each visit also rules out aliases between private frames.
        let mut private = |address: u64| -> Result<Page> {
            if !(SIZE..RAM).contains(&address)
                || !address.is_multiple_of(SIZE)
                || usable.get((address / SIZE) as usize) != Some(&true)
                || !self.owned.insert(address)
            {
                return Err(format!("invalid or shared frame at {address:#x}").into());
            }
            read(address)
        };
        // A single ownership set covers every walk, including both resident roots.
        let mut program_stack = |root: u64, file: &[u8]| -> Result<(Page, [u64; 6])> {
            let link = (0, LINK | USER);
            let [pdpt, kernel] = table(&private(root)?, [link, (511, LINK)])?;
            if kernel != self.shared {
                return Err("program does not share the active kernel tables".into());
            }
            let [pd] = table(&private(pdpt)?, [link])?;
            let [pt] = table(&private(pd)?, [link])?;
            let [code, stack] = table(&private(pt)?, [(1, CODE | USER), (3, DATA | USER)])?;
            // Use the host's expected payload, independent of both the
            // kernel's parser and its copy of the bundle.
            let payload = file
                .get(8..)
                .filter(|p| !p.is_empty())
                .ok_or("missing program payload")?;
            if !padded(&private(code)?, payload) {
                return Err("program code or padding differs from the bundle".into());
            }
            Ok((private(stack)?, [root, pdpt, pd, pt, code, stack]))
        };
        let mut program = |root: u64, file: &[u8], expected: &[u8]| -> Result<[u64; 6]> {
            let (stack, frames) = program_stack(root, file)?;
            if !padded(&stack, expected) {
                return Err("unexpected contents of the program stack".into());
            }
            Ok(frames)
        };
        match inspection {
            Inspection::ProjectRecovery {
                programs,
                queue,
                fresh,
                frame,
            } => {
                for (root, file, held) in programs {
                    let frames = program(root, &file, &[])?;
                    if held {
                        charged.extend(frames);
                    }
                }
                if let Some(base) = queue {
                    let page = private(base)?;
                    if fresh && page != [0; PAGE] {
                        return Err("uncleared project queue".into());
                    }
                    if frame.is_none() {
                        charged.push(base);
                    }
                }
            }
            Inspection::Project {
                queue,
                roots: [a, b],
                reader,
                provider,
                frame,
            } => {
                let source = program(b, provider, &[])?;
                let (stack, command) = program_stack(a, &reader)?;
                if let Some(address) = queue {
                    let page = private(address)?;
                    if frame.is_none() {
                        if page != [0; PAGE] {
                            return Err("device frame not clear before launch".into());
                        }
                        charged.push(address);
                    }
                }
                if frame.is_none() {
                    if stack != [0; PAGE] {
                        return Err("reader stack not clear before launch".into());
                    }
                    charged.extend(source);
                    charged.extend(command);
                }
            }
            Inspection::Result {
                root, slot, file, ..
            } => {
                let bytes = &bundle[file];
                if bytes.starts_with(b"KEX1") {
                    program(root, bytes, &[])?;
                } else {
                    native::File::parse(bytes)?.inspect(root, self.shared, None, &mut private)?;
                }
                if private(slot)? != [0; PAGE] {
                    return Err("retired result frame still contains data".into());
                }
            }
            Inspection::Native { root, expected, .. } => {
                native::File::parse(bundle)?.inspect(root, self.shared, expected, private)?
            }
            Inspection::Supplied { root, .. } => {
                // Its stack contents are private to the supplied program.
                program_stack(root, bundle)?;
            }
            Inspection::Storage {
                roots: [client, provider],
                reply,
                queue,
                ..
            } => {
                program(
                    client,
                    service::CLIENT,
                    reply.map_or(&[], |bytes| bytes.as_slice()),
                )?;
                program(provider, storage::PROVIDER, &[])?;
                if let Some((address, bytes)) = queue {
                    storage::queue(&private(address)?, address, Some(bytes))?;
                }
            }
            Inspection::Session {
                root,
                code,
                last,
                waiting,
                ..
            } => {
                let prompt = program(root, &code, &[])?;
                if waiting {
                    charged.extend(prompt);
                }
                if let Some((root, file)) = last {
                    program_stack(root, &file)?;
                }
            }
            Inspection::Prompt { root, last, .. } => {
                program(root, prompt::FILE, &[])?;
                // A later child can overwrite every frame of the first.
                if let Some((root, code)) = last {
                    program(root, code, &[])?;
                }
            }
            Inspection::Service {
                roots: [client, provider, peer],
                ..
            } => {
                program(client, service::CLIENT, bundle)?;
                program(provider, &service::provider(bundle), &[])?;
                program(peer, service::PEER, &[])?;
            }
            Inspection::Workloads {
                roots: [_, provider, next, peer],
                ..
            } => {
                // Only the original child can have been overwritten.
                program(provider, &workload::server(bundle), &[])?;
                program(next, &workload::retry(), &bundle[..64])?;
                program(peer, service::CLIENT, &bundle[64..])?;
            }
            Inspection::ServiceRecovery { roots, .. } => {
                // Earlier private frames can be reused after release.
                let [client, provider] = roots[2];
                program(client, service::CLIENT, &bundle[24..88])?;
                program(provider, &service::replacement(bundle), &[])?;
            }
            Inspection::Kernel | Inspection::ProjectRefused => (),
            Inspection::ReusedFrame(number) => {
                let address = number.checked_mul(SIZE).ok_or("invalid reused frame")?;
                if private(address)? != [0; PAGE] {
                    return Err("reused frame contains nonzero bytes at halt".into());
                }
            }
            Inspection::Search { root, .. } => {
                program(root, bundle, &[])?;
            }
            Inspection::Program { root, stack, .. } => {
                program(root, bundle, stack)?;
            }
            Inspection::Residents { roots, pair, .. } => match pair {
                Pair::Output(case) => {
                    for root in roots {
                        program(root, case.file(), &[])?;
                    }
                }
                Pair::Survival(peer) => {
                    program(roots[0], SURVIVOR, &[ADDEND])?;
                    program(roots[1], peer.file(), &[])?;
                }
                Pair::Exits { .. } => {
                    for (root, value) in roots.into_iter().zip(RESIDENT_VALUES) {
                        program(root, &resident_program(value), &[value])?;
                    }
                }
                Pair::Switch => {
                    for ((root, value), code) in
                        roots.into_iter().zip(RESIDENT_VALUES).zip(COUNTERS)
                    {
                        program(root, code, &[value])?;
                    }
                }
            },
        }
        Ok(charged)
    }
}

pub mod output;

pub mod project;
pub mod prompt;
pub mod search;
pub mod service;
pub mod storage;
#[cfg(test)]
mod tests;
pub mod workload;
