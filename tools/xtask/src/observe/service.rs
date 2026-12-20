//! Follow one copied read across three independent address spaces.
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

fn payload(dump: &str, input: &[u8]) -> Result<()> {
    let dump = dump.replace(" =", "=");
    for (n, word) in input.as_chunks::<8>().0.iter().enumerate() {
        if register(&dump, &format!("R{}", 8 + n))?.to_le_bytes() != *word {
            return Err("service data differs from input".into());
        }
    }
    Ok(())
}

fn request(
    call: &Turn<'_>,
    resume: &Turn<'_>,
    offset: u64,
    handle: u64,
    status: u64,
) -> Result<()> {
    let ip = USER_ENTRY + offset;
    if register(call.header, "i")? != 1
        || register(call.header, "e")? != 0
        || register(call.header, "pc")? != ip
        || register(call.dump, "RIP")? != ip
        || register(call.dump, "RSP")? != USER_STACK
        || register(call.dump, "RDI")? != handle
        || (handle == 6 && register(call.dump, "RSI")? != 1)
        || register(&resume.entry, "RIP")? != ip + 2
        || register(&resume.entry, "RAX")? != status
        || register(&resume.entry, "RFL")? != register(call.dump, "RFL")?
    {
        return Err(format!("wrong service request or reply at {ip:#x}").into());
    }
    if handle == 4 {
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
    request(&guess, &denied, 10, 6, u64::MAX)?;
    stop_frame(
        denied.header,
        denied.dump,
        PEER,
        Stop::Exit(u32::MAX),
        USER_STACK,
    )?;

    let receive = next_turn(&mut trace, service, 0x82)?;
    fresh_entry(&receive.entry, service, true)?;
    let reply = next_turn(&mut trace, service, 0x82)?;
    request(&receive, &reply, 5, 5, 1)?;
    payload(reply.dump, input)?;
    let sent = next_turn(&mut trace, service, 0x80)?;
    request(&reply, &sent, 53, 6, 0)?;
    stop_frame(
        sent.header,
        sent.dump,
        &provider(input),
        Stop::Exit(0),
        USER_STACK,
    )?;

    let done = next_turn(&mut trace, client, 0x80)?;
    request(&read, &done, 5, 4, 64)?;
    payload(&done.entry, input)?;
    if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
        return Err("unexpected execution after the read".into());
    }
    let count = input.iter().filter(|&&byte| byte == b'\n').count() as u32;
    stop_frame(done.header, done.dump, CLIENT, Stop::Exit(count), 0x3000)
}
