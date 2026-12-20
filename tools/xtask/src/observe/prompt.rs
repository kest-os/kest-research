//! Follow the prompt across child entries. The same six child frames
//! can be used twice. Inspect the latest child at each input wait and halt.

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
