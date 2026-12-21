//! Follow the prompt across child entries. Each child can reuse the same six frames.
//! Inspect the latest child at each input wait and halt.

use super::{
    Inspection, Result, Stop, Turn, USER_ENTRY, USER_STACK, fresh_entry, next_turn,
    output::preserved, register, stop_frame, user_events,
};

pub(super) const FILE: &[u8] = b"KEX1\x28\0\0\0\xb9\x02\0\0\0\xbf\x02\0\0\0\xcd\x82\xbe\x01\0\0\0\
    \x3c\x66\x74\x06\xff\xc6\x3c\x72\x75\x07\xbf\x03\0\0\0\xcd\x82\xe2\xe1\x31\xc0\xcd\x80";
const FAULT: &[u8] = b"KEX1\x02\0\0\0\x0f\x0b";
const RETURN: &[u8] = b"KEX1\x0e\0\0\0\xbf\x02\0\0\0\xcd\x82\xb8\x2a\0\0\0\xcd\x80";
const REQUEST: u32 = 0x82;

fn request(
    call: &Turn<'_>,
    returned: &Turn<'_>,
    offset: u64,
    handle: u64,
    reply: u64,
) -> Result<()> {
    let ip = USER_ENTRY + offset;
    if register(call.header, "i")? != 1
        || register(call.header, "e")? != 0
        || register(call.header, "pc")? != ip
        || register(call.dump, "RIP")? != ip
        || register(call.dump, "RDI")? != handle
        || register(call.dump, "RSP")? != USER_STACK
        || register(&returned.entry, "RIP")? != ip + 2
        || register(&returned.entry, "RAX")? != reply
        || register(&returned.entry, "RFL")? != register(call.dump, "RFL")?
    {
        return Err(format!("wrong prompt request or reply at {ip:#x}").into());
    }
    preserved(call.dump, &returned.entry)
}

pub fn verify(mut trace: &str, roots: [u64; 3], commands: &[u8]) -> Result<Inspection> {
    let root = roots[0];
    let mut last = None;
    let mut read = next_turn(&mut trace, root, REQUEST)?;
    fresh_entry(&read.entry, root, true)?;
    for (index, command) in commands.iter().copied().enumerate() {
        let next = if index == 0 { REQUEST } else { 0x80 };
        if register(read.dump, "RCX")? != 2 - index as u64 {
            return Err("incorrect prompt command count".into());
        }
        if !matches!(command, b'f' | b'r') {
            let skipped = next_turn(&mut trace, root, next)?;
            request(&read, &skipped, 10, 2, command.into())?;
            read = skipped;
            continue;
        }
        let launch = next_turn(&mut trace, root, REQUEST)?;
        request(&read, &launch, 10, 2, command.into())?;
        let child = roots[index + 1];
        let (id, reply, file) = if command == b'f' {
            let fault = next_turn(&mut trace, child, 6)?;
            fresh_entry(&fault.entry, child, true)?;
            stop_frame(
                fault.header,
                fault.dump,
                FAULT,
                Stop::Fault {
                    vector: 6,
                    rip: USER_ENTRY,
                },
                USER_STACK,
            )?;
            (1, 0x0601_0000_0006, FAULT)
        } else {
            let denied = next_turn(&mut trace, child, REQUEST)?;
            fresh_entry(&denied.entry, child, true)?;
            let exit = next_turn(&mut trace, child, 0x80)?;
            request(&denied, &exit, 5, 2, u64::MAX)?;
            stop_frame(exit.header, exit.dump, RETURN, Stop::Exit(42), USER_STACK)?;
            (2, 0x0600_0000_002a, RETURN)
        };
        if register(launch.dump, "RSI")? != id {
            return Err("wrong program ID".into());
        }
        last = Some((child, file));
        read = next_turn(&mut trace, root, next)?;
        request(&launch, &read, 32, 3, reply)?;
    }
    let frame = if commands.len() == 2 {
        stop_frame(read.header, read.dump, FILE, Stop::Exit(0), USER_STACK)?
    } else {
        if register(read.header, "i")? != 1
            || register(read.header, "e")? != 0
            || register(read.header, "pc")? != USER_ENTRY + 10
            || register(read.dump, "RIP")? != USER_ENTRY + 10
            || register(read.dump, "RDI")? != 2
            || register(read.dump, "RSP")? != USER_STACK
        {
            return Err("missing suspended prompt read".into());
        }
        super::EntryFrame {
            error: None,
            rip: USER_ENTRY + 12,
            rflags: register(read.dump, "RFL")?,
            rsp: USER_STACK,
        }
    };
    if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
        return Err("execution after prompt exit".into());
    }
    Ok(Inspection::Prompt { root, last, frame })
}

/// A command may revisit any instruction, so trace interrupts alone.
/// Split at the next prompt event to isolate the preceding child.
fn gate<'a>(
    trace: &mut &'a str,
    root: u64,
    offset: u64,
    left: usize,
) -> Result<(&'a str, &'a str)> {
    for start in user_events(trace) {
        let (before, event) = trace.split_at(start);
        let (_, rest) = event.split_once('\n').ok_or("missing prompt registers")?;
        let dump = rest.split_once(": v=").map_or(rest, |(d, _)| d);
        if register(dump, "CR3")? != root {
            continue;
        }
        let vector = if left == 0 { 0x80 } else { REQUEST };
        let (header, dump) = super::delivery(before, event, root, vector)?;
        let ip = USER_ENTRY + offset;
        if register(header, "i")? != 1
            || register(header, "e")? != 0
            || register(header, "pc")? != ip
            || register(dump, "RIP")? != ip
            || register(dump, "RSP")? != USER_STACK
            || register(dump, "RCX")? != left as u64
        {
            return Err(format!("unexpected prompt state at {ip:#x}").into());
        }
        *trace = rest;
        return Ok((before, dump));
    }
    Err("missing prompt event".into())
}

// Read on handle 11, advancing by 64 on each request. Leave RAX and
// R8–R15 intact until the next interrupt. A final count of 62 takes
// the invalid opcode, 63 spins until the deadline, all others exit.
pub const READER: &[u8] = b"KEX1\x1f\0\0\0\xbf\x0b\0\0\0\xcd\x82\x83\xc6\x40\x83\xf8\x40\x74\xf6\
    \x83\xf8\x3e\x74\x07\x83\xf8\x3f\x74\x04\xcd\x80\x0f\x0b\xeb\xfe";

// Try a handle with bit 32 set, then append 0 through 67 on handle 1.
// Delay after byte 63 and each retry. Leave RAX intact between interrupts.
pub const FULL_WRITER: &[u8] = b"KEX1\x29\0\0\0\x48\xbf\x01\0\0\0\x01\0\0\0\xcd\x81\xbf\x01\0\0\0\
    \xcd\x81\x83\xfe\x3f\x72\x08\xb9\x20\xa1\x07\0\x90\xe2\xfd\xff\xc6\x83\xfe\x44\x72\xea\xcd\x80";

#[derive(Debug, PartialEq)]
pub struct Command<T = Vec<u8>> {
    pub file: T,
    pub input: Option<T>,
    pub output: bool,
}

pub struct Launch {
    pub root: u64,
    pub stop: Stop,
    pub output: Option<Vec<u8>>,
}

fn writes(trace: &str, root: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for start in user_events(trace) {
        let (before, event) = trace.split_at(start);
        if register(event.lines().next().unwrap(), "v")? != 0x81 {
            continue;
        }
        let (header, dump) = super::delivery(before, event, root, 0x81)?;
        if register(header, "i")? != 1
            || register(header, "e")? != 0
            || register(header, "pc")? != register(dump, "RIP")?
        {
            return Err("invalid append request".into());
        }
        if register(dump, "RDI")? == 1 && bytes.len() < 64 {
            bytes.push(register(dump, "RSI")? as u8);
        }
    }
    Ok(bytes)
}

pub fn session(
    mut trace: &str,
    roots: &[u64],
    commands: &[u8],
    files: &[Command],
    waiting: bool,
    scripted: bool,
) -> Result<(Inspection, Vec<Launch>)> {
    let root = roots[0];
    // A scripted input session runs the same reader even when the
    // selected command has no grant. Check those replies too.
    let check_reads = scripted && files.iter().any(|file| file.input.is_some());
    let mut left = files.len();
    let mut code = b"KEX1\x26\0\0\0\xb9\x02\0\0\0\xbf\x02\0\0\0\xcd\x82\x89\xc2\x2c\x31\x3c\x02\
        \x73\x0c\x0f\xb6\xf0\xff\xc6\xff\xc7\xcd\x82\x48\x89\xc3\xe2\xe3\x31\xc0\xcd\x80"
        .to_vec();
    code[8 + 1] = left as u8;
    code[8 + 17] = left as u8;
    let (before, mut prompt) = gate(&mut trace, root, 10, left)?;
    if user_events(before).next().is_some() || register(prompt, "RDI")? != 2 {
        return Err("expected initial prompt read".into());
    }
    let mut last = None;
    let mut launches = Vec::new();
    let mut reply = 0;
    for (index, &byte) in commands.iter().enumerate() {
        let selected = files.get(usize::from(byte.wrapping_sub(b'1')));
        if selected.is_some() {
            let (before, launch) = gate(&mut trace, root, 27, left)?;
            if user_events(before).next().is_some()
                || register(launch, "RDI")? != 3
                || register(launch, "RSI")? != u64::from(byte - b'0')
                || register(launch, "RDX")? != u64::from(byte)
            {
                return Err("wrong command selection".into());
            }
        }
        left -= 1;
        let (child, resumed) = gate(&mut trace, root, if left == 0 { 36 } else { 10 }, left)?;
        if let Some(command) = selected {
            let file = &command.file;
            let address = roots[index + 1];
            if check_reads {
                reads(child, address, command.input.as_deref())?;
            }
            if scripted && file == FULL_WRITER {
                full_output(child, address, command.output)?;
            }
            let (stop, _) = super::supplied_stop(child, address, file)?;
            reply = match stop {
                Stop::Exit(value) => 0x0600_0000_0000 | u64::from(value),
                Stop::Deadline => 0x0602_0000_0000,
                _ => 0x0601_0000_0000 | u64::from(stop.vector()),
            };
            last = Some((address, file.clone()));
            launches.push(Launch {
                root: address,
                stop,
                output: command.output.then(|| writes(child, address)).transpose()?,
            });
        } else if user_events(child).next().is_some() {
            return Err("execution after unknown command".into());
        }
        if register(resumed, "RDX")? != u64::from(byte)
            || register(resumed, "RBX")? != reply
            || (left != 0 && register(resumed, "RDI")? != 2)
            || (left == 0 && register(resumed, "RAX")? != 0)
        {
            return Err("wrong command byte or reply".into());
        }
        prompt = resumed;
    }
    if user_events(trace).next().is_some() {
        return Err("execution after final prompt event".into());
    }
    let frame = super::EntryFrame {
        error: None,
        rip: register(prompt, "RIP")? + 2,
        rflags: register(prompt, "RFL")?,
        rsp: USER_STACK,
    };
    Ok((
        Inspection::Session {
            root,
            code,
            last,
            frame,
            waiting,
        },
        launches,
    ))
}

// The next interrupt exposes the previous append reply, including the
// last refusal before the timer. A renewed turn would allow byte 67.
fn full_output(trace: &str, root: u64, granted: bool) -> Result<()> {
    let mut events = user_events(trace);
    let mut next = |vector| {
        let (before, event) = trace.split_at(events.next().ok_or("missing writer event")?);
        super::delivery(before, event, root, vector)
    };
    let mut reply = 0;
    let invalid = (0x1_0000_0001, 0, 10);
    for (handle, byte, offset) in [invalid].into_iter().chain((0..=66).map(|n| (1, n, 17))) {
        let (header, dump) = next(0x81)?;
        let ip = USER_ENTRY + offset;
        if register(header, "i")? != 1
            || register(header, "e")? != 0
            || register(header, "pc")? != ip
            || register(dump, "RIP")? != ip
            || register(dump, "RDI")? != handle
            || register(dump, "RSI")? != byte
            || register(dump, "RAX")? != reply
        {
            return Err(format!("wrong append request or reply at byte {byte}").into());
        }
        reply = match (granted, handle, byte) {
            (true, 1, 0..64) => 0,
            (true, 1, _) => 2,
            _ => 1,
        };
    }
    // One million instructions per delay at 16 ns each.
    let (_, dump) = next(super::TIMER_VECTOR)?;
    if !matches!(
        register(dump, "RIP")?.checked_sub(USER_ENTRY),
        Some(29 | 30)
    ) || !(1..=500_000).contains(&register(dump, "RCX")?)
        || register(dump, "RSI")? != 66
        || register(dump, "RAX")? != reply
    {
        return Err("expected the deadline during the fourth writer delay".into());
    }
    Ok(())
}

/// The scripted reader leaves every reply intact until the next
/// interrupt. Reconstruct it from the original input, including padding.
fn reads(trace: &str, root: u64, input: Option<&[u8]>) -> Result<()> {
    let denied = input.is_none();
    let input = input.unwrap_or_default();
    let mut events = user_events(trace);
    let mut data = [0; 64];
    let mut status = 0;
    let mut offset = 0;
    loop {
        let (before, event) = trace.split_at(events.next().ok_or("missing reader event")?);
        let done = offset > input.len();
        let (vector, instruction) = match (done, status) {
            (false, _) => (REQUEST, 5),
            (true, 62) => (6, 27),
            (true, 63) => (super::TIMER_VECTOR, 29),
            (true, _) => (0x80, 25),
        };
        let (header, dump) = super::delivery(before, event, root, vector)?;
        let ip = USER_ENTRY + instruction;
        if register(header, "i")? != u64::from(matches!(vector, REQUEST | 0x80))
            || register(header, "e")? != 0
            || register(header, "pc")? != ip
            || register(dump, "RIP")? != ip
            || register(dump, "RSP")? != USER_STACK
            || register(dump, "RDI")? != 11
            || register(dump, "RSI")? != offset as u64
            || register(dump, "RAX")? != status
        {
            return Err("wrong command read or byte count".into());
        }
        super::service::payload(dump, &data)?;
        if done {
            return Ok(());
        }
        let count = 64.min(input.len() - offset);
        status = if denied { u64::MAX } else { count as u64 };
        data.fill(0);
        data[..count].copy_from_slice(&input[offset..offset + count]);
        offset += 64;
    }
}
