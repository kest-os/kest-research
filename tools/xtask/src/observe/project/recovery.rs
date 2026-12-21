//! Reconstruct the two stops from QEMU, independently of the image's
//! announcements. Each interval starts with the next user interrupt.
use super::{
    ARM, EntryFrame, Gate, LATCH, Read, Result, Stop, counter, register, service, supplied_stop,
    switch, user_events,
};

const TURN: u64 = 65536;

fn reload(interval: &str, expected: u64) -> Result<()> {
    let (_, reload) = interval.rsplit_once(ARM).ok_or("missing recovery turn")?;
    if counter(reload, "write 0x40 value 0x")? != expected {
        return Err("wrong recovery turn".into());
    }
    Ok(())
}

pub fn verify_recovery(
    trace: &str,
    [a, b, p, replacement, restarted]: [u64; 5],
    [reader, peer, source]: [&[u8]; 3],
    input: &[u8],
) -> Result<(EntryFrame, [Read; 3])> {
    let mut events = user_events(trace).collect::<Vec<_>>();
    if events.len() != 23 || input.len() != 1027 {
        return Err("unexpected recovery execution".into());
    }
    reload(&trace[..events[0]], TURN)?;
    events.push(trace.len());
    let interval = |i: usize| &trace[events[i]..events[i + 1]];
    let gate = |i, handle, id| -> Result<Gate<'_>> {
        let (root, file) = match i {
            0 => (a, reader),
            4 => (replacement, reader),
            1 | 10 | 14 => (b, peer),
            15.. => (restarted, source),
            _ => (p, source),
        };
        let call = Gate::parse(interval(i), root, file)?;
        call.arguments(handle, id)?;
        if matches!(i, 0 | 1 | 2 | 4 | 15) {
            service::payload(call.call, &[0; 64])?;
        }
        Ok(call)
    };
    let immediate = |i, handle, id, status| -> Result<()> {
        let call = gate(i, handle, id)?;
        if call.interval.contains(ARM) || call.interval.contains(LATCH) {
            return Err("timer changed on immediate recovery result".into());
        }
        call.returned(call.interval, status, None)
    };
    // Both readers wait. Stop the first at its provider's fetch.
    gate(0, 11, 0)?;
    switch(interval(0), TURN, Some(TURN))?;
    let first = gate(1, 11, 511)?;
    let reader_left = switch(interval(1), TURN, Some(TURN))?;
    immediate(2, 5, 0, 1)?;
    let withdrawn = gate(3, 10, 1)?;
    let provider_left = switch(interval(3), TURN, Some(TURN))?;
    immediate(4, 11, 0, u64::MAX - 1)?;
    if supplied_stop(
        interval(5)
            .rsplit_once("\nRAX=")
            .ok_or("missing provider resume")?
            .0,
        replacement,
        reader,
    )?
    .0 != Stop::Exit(u32::MAX - 1)
    {
        return Err("replacement consumed occupied slot".into());
    }
    reload(interval(5), provider_left)?;
    withdrawn.returned(interval(5), u64::MAX - 3, None)?;
    immediate(6, 6, 1, u64::MAX)?;

    // The peer's first reply crosses a sector boundary while A still pays.
    immediate(7, 5, 0, 2)?;
    let data = input[511..575].try_into().unwrap();
    let fetch = gate(8, 10, 2)?;
    let fetched = switch(fetch.interval, provider_left, None)?;
    fetch.returned(fetch.interval, 64, Some(data))?;
    let reply = gate(9, 6, 2)?;
    service::payload(reply.call, data)?;
    let replied = switch(reply.interval, fetched, Some(reader_left))?;
    first.returned(reply.interval, 64, Some(data))?;
    let success = Read {
        offset: 511,
        reader: reader_left,
        provider: fetched,
        reply: Some(replied),
    };

    // Relinquish the abandoned use, then lose the provider mid-transfer.
    let second = gate(10, 11, 128)?;
    let reader_left = switch(second.interval, reader_left, Some(replied))?;
    reply.returned(second.interval, 0, None)?;
    immediate(11, 9, 1, 0)?;
    immediate(12, 5, 0, 3)?;
    let interrupted = gate(13, 10, 3)?;
    let provider = switch(interrupted.interval, replied, Some(reader_left))?;
    second.returned(interrupted.interval, u64::MAX - 2, None)?;
    let lost = Read {
        offset: 128,
        reader: reader_left,
        provider,
        reply: None,
    };

    // A fresh request is explicit. Give stale attempts the correct words
    // so only the missing right to reply or release can reject them.
    let third = gate(14, 11, 1020)?;
    let reader_left = switch(third.interval, reader_left, Some(TURN))?;
    immediate(15, 5, 0, 4)?;
    let mut tail = [0; 64];
    tail[..7].copy_from_slice(&input[1020..]);
    let fetch = gate(16, 10, 4)?;
    let fetched = switch(fetch.interval, TURN, None)?;
    fetch.returned(fetch.interval, 7, Some(&tail))?;
    for (i, handle, id) in [(17, 6, 1), (18, 9, 1), (19, 6, 3), (20, 9, 3)] {
        immediate(i, handle, id, u64::MAX)?;
        service::payload(gate(i, handle, id)?.call, &tail)?;
    }
    let reply = gate(21, 6, 4)?;
    service::payload(reply.call, &tail)?;
    let replied = switch(reply.interval, fetched, Some(reader_left))?;
    third.returned(reply.interval, 7, Some(&tail))?;
    let fresh = Read {
        offset: 1020,
        reader: reader_left,
        provider: fetched,
        reply: Some(replied),
    };
    let (stop, frame) = supplied_stop(interval(22), b, peer)?;
    if stop != Stop::Exit(7) || register(third.call, "RAX")? != u64::MAX - 2 {
        return Err("incorrect peer result after loss".into());
    }
    Ok((frame, [success, lost, fresh]))
}
