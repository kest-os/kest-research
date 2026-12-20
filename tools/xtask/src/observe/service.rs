//! Match each copied read to the issuing and responding user contexts.
use super::{
    EntryFrame, Result, Stop, Turn, USER_ENTRY, USER_STACK, fresh_entry, next_turn, register,
    stop_frame, user_events,
};

pub(super) const CLIENT: &[u8] =
    b"KEX1\x3a\0\0\0\xbf\x04\0\0\0\xcd\x82\x48\x83\xf8\x40\x75\x2b\x89\xc1\
    \xbc\x40\x30\0\0\x41\x57\x41\x56\x41\x55\x41\x54\x41\x53\x41\x52\x41\x51\x41\x50\
    \x48\x89\xe6\x31\xc0\x31\xd2\x80\x3e\x0a\x0f\x94\xc2\x01\xd0\x48\xff\xc6\xe2\xf3\xcd\x80";
pub(super) const PEER: &[u8] = b"KEX1\x0e\0\0\0\xbf\x06\0\0\0\xbe\x01\0\0\0\xcd\x82\xcd\x80";

pub(super) fn provider(input: &[u8]) -> Vec<u8> {
    let prefix = b"KEX1\x79\0\0\0\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\x48\x8d\x1d\x28\0\0\0\
        \x4c\x8b\x03\x4c\x8b\x4b\x08\x4c\x8b\x53\x10\x4c\x8b\x5b\x18\x4c\x8b\x63\x20\
        \x4c\x8b\x6b\x28\x4c\x8b\x73\x30\x4c\x8b\x7b\x38\xbf\x06\0\0\0\xcd\x82\xcd\x80";
    [prefix.as_slice(), input].concat()
}

pub(super) fn payload(dump: &str, input: &[u8]) -> Result<()> {
    let dump = dump.replace(" =", "=");
    for (n, word) in input.as_chunks::<8>().0.iter().enumerate() {
        if register(&dump, &format!("R{}", 8 + n))?.to_le_bytes() != *word {
            return Err("service data differs from input".into());
        }
    }
    Ok(())
}

pub(super) fn arguments(call: &Turn<'_>, offset: u64, handle: u64, generation: u64) -> Result<()> {
    let ip = USER_ENTRY + offset;
    if register(call.header, "i")? != 1
        || register(call.header, "e")? != 0
        || register(call.header, "pc")? != ip
        || register(call.dump, "RIP")? != ip
        || register(call.dump, "RSP")? != USER_STACK
        || register(call.dump, "RDI")? != handle
        || register(call.dump, "RSI")? != generation
    {
        return Err(format!("wrong service request at {ip:#x}").into());
    }
    Ok(())
}

pub(super) fn request(
    call: &Turn<'_>,
    resume: &Turn<'_>,
    offset: u64,
    handle: u64,
    generation: u64,
    status: u64,
) -> Result<()> {
    arguments(call, offset, handle, generation)?;
    let ip = USER_ENTRY + offset;
    if register(&resume.entry, "RIP")? != ip + 2
        || register(&resume.entry, "RAX")? != status
        || register(&resume.entry, "RFL")? != register(call.dump, "RFL")?
    {
        return Err(format!("wrong service request or reply at {ip:#x}").into());
    }
    if matches!(handle, 4 | 10) {
        super::output::preserved_control(call.dump, &resume.entry)
    } else {
        super::output::preserved(call.dump, &resume.entry)
    }
}

pub fn verify(
    mut trace: &str,
    [client, service, peer]: [u64; 3],
    input: &[u8],
) -> Result<EntryFrame> {
    if input.len() != 64 {
        return Err("expected a 64-byte service input".into());
    }
    let read = next_turn(&mut trace, client, 0x82)?;
    fresh_entry(&read.entry, client, true)?;
    let guess = next_turn(&mut trace, peer, 0x82)?;
    fresh_entry(&guess.entry, peer, true)?;
    let denied = next_turn(&mut trace, peer, 0x80)?;
    request(&guess, &denied, 10, 6, 1, u64::MAX)?;
    stop_frame(
        denied.header,
        denied.dump,
        PEER,
        Stop::Exit(u32::MAX),
        USER_STACK,
    )?;

    whole(&mut trace, service, input, 1)?;
    let done = next_turn(&mut trace, client, 0x80)?;
    request(&read, &done, 5, 4, 0, 64)?;
    payload(&done.entry, input)?;
    if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
        return Err("unexpected execution after the read".into());
    }
    let count = input.iter().filter(|&&byte| byte == b'\n').count() as u32;
    stop_frame(done.header, done.dump, CLIENT, Stop::Exit(count), 0x3000)
}

pub(super) fn replacement(input: &[u8]) -> Vec<u8> {
    let code = b"KEX1\xb0\0\0\0\xbf\x05\0\0\0\xcd\x82\x48\
    \x89\xc5\x48\x8d\x1d\x47\0\0\0\x4c\x8b\x03\x4c\x8b\x4b\x08\
    \x4c\x8b\x53\x10\xbf\x07\0\0\0\xbe\x01\0\0\0\xcd\x82\
    \x48\x89\xee\x4c\x8b\x43\x18\x4c\x8b\x4b\x20\x4c\x8b\x53\x28\xcd\
    \x82\xbf\x08\0\0\0\x4c\x8b\x43\x30\x4c\x8b\x4b\x38\x4c\x8b\
    \x53\x40\x4c\x8b\x5b\x48\x4c\x8b\x63\x50\xcd\x82\xcd\x82\xcd\x80";
    [code.as_slice(), &input[..88]].concat()
}

fn whole(trace: &mut &str, service: u64, input: &[u8], generation: u64) -> Result<()> {
    let receive = next_turn(trace, service, 0x82)?;
    fresh_entry(&receive.entry, service, true)?;
    let reply = next_turn(trace, service, 0x82)?;
    request(&receive, &reply, 5, 5, 0, generation)?;
    payload(reply.dump, input)?;
    let sent = next_turn(trace, service, 0x80)?;
    request(&reply, &sent, 53, 6, generation, 0)?;
    stop_frame(
        sent.header,
        sent.dump,
        &provider(input),
        Stop::Exit(0),
        USER_STACK,
    )?;
    Ok(())
}

pub fn recovery(
    mut trace: &str,
    [[first, failed], [peer, other], [fresh, service]]: [[u64; 2]; 3],
    input: &[u8],
) -> Result<EntryFrame> {
    if input.len() != 152 {
        return Err("invalid recovery input".into());
    }
    let (old, rest) = input.split_at(24);
    let (new, independent) = rest.split_at(64);

    let read = next_turn(&mut trace, first, 0x82)?;
    fresh_entry(&read.entry, first, true)?;
    let receive = next_turn(&mut trace, failed, 0x82)?;
    fresh_entry(&receive.entry, failed, true)?;
    let prefix = next_turn(&mut trace, failed, 0x82)?;
    request(&receive, &prefix, 5, 5, 0, 1)?;
    payload(prefix.dump, old)?;
    let fault = next_turn(&mut trace, failed, 6)?;
    request(&prefix, &fault, 33, 7, 1, 0)?;
    stop_frame(
        fault.header,
        fault.dump,
        &[],
        Stop::Fault {
            vector: 6,
            rip: USER_ENTRY + 35,
        },
        USER_STACK,
    )?;
    let lost = next_turn(&mut trace, first, 0x80)?;
    request(&read, &lost, 5, 4, 0, u64::MAX - 2)?;
    super::output::preserved(read.dump, &lost.entry)?;
    stop_frame(
        lost.header,
        lost.dump,
        CLIENT,
        Stop::Exit(u32::MAX - 2),
        USER_STACK,
    )?;

    let read = next_turn(&mut trace, peer, 0x82)?;
    fresh_entry(&read.entry, peer, true)?;
    whole(&mut trace, other, independent, 2)?;
    let done = next_turn(&mut trace, peer, 0x80)?;
    request(&read, &done, 5, 4, 0, 64)?;
    payload(&done.entry, independent)?;
    stop_frame(done.header, done.dump, CLIENT, Stop::Exit(0), 0x3000)?;

    let read = next_turn(&mut trace, fresh, 0x82)?;
    fresh_entry(&read.entry, fresh, true)?;
    let receive = next_turn(&mut trace, service, 0x82)?;
    fresh_entry(&receive.entry, service, true)?;
    let stale = next_turn(&mut trace, service, 0x82)?;
    let prefix = next_turn(&mut trace, service, 0x82)?;
    let suffix = next_turn(&mut trace, service, 0x82)?;
    let replay = next_turn(&mut trace, service, 0x82)?;
    let exit = next_turn(&mut trace, service, 0x80)?;
    let done = next_turn(&mut trace, fresh, 0x80)?;
    // Measure the client's actual answer first. Missing generation
    // checks can also change both prefix acknowledgements.
    let expected = new.iter().filter(|&&b| b == b'\n').count() as u32;
    let frame = stop_frame(done.header, done.dump, CLIENT, Stop::Exit(expected), 0x3000)?;
    request(&receive, &stale, 5, 5, 0, 3)?;
    request(&stale, &prefix, 38, 7, 1, u64::MAX)?;
    payload(stale.dump, old)?;
    request(&prefix, &suffix, 55, 7, 3, 0)?;
    payload(prefix.dump, &new[..24])?;
    request(&suffix, &replay, 82, 8, 3, 0)?;
    payload(suffix.dump, &new[24..])?;
    request(&replay, &exit, 84, 8, 3, u64::MAX)?;
    payload(replay.dump, &new[24..])?;
    stop_frame(
        exit.header,
        exit.dump,
        &replacement(input),
        Stop::Exit(u32::MAX),
        USER_STACK,
    )?;
    request(&read, &done, 5, 4, 0, 64)?;
    payload(&done.entry, new)?;
    if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
        return Err("unexpected execution after recovery".into());
    }
    Ok(frame)
}
