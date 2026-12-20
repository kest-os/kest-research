//! Follow ownership through one stop, a busy response and an explicit retry.
use super::service::{CLIENT, arguments, payload, request};
use super::{
    EntryFrame, Result, Stop, USER_STACK, fresh_entry, next_turn, output, stop_frame, user_events,
};

pub(super) fn retry() -> Vec<u8> {
    let prefix = b"KEX1\x47\0\0\0\xbf\x04\0\0\0\xcd\x82\x48\x83\xf8\xfe\x75\x38";
    [prefix.as_slice(), &CLIENT[8..]].concat()
}

pub(super) fn server(input: &[u8]) -> Vec<u8> {
    let start = b"KEX1\x17\x01\0\0\xbf\x05\0\0\0\xcd\x82\x48\x89\xc5\x48\x89\xc6\
        \xbf\x09\0\0\0\xcd\x82\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\x48\x8d\x1d\xb2\0\0\0";
    let load = b"\x4c\x8b\x03\x4c\x8b\x4b\x08\x4c\x8b\x53\x10\x4c\x8b\x5b\x18\
        \x4c\x8b\x63\x20\x4c\x8b\x6b\x28\x4c\x8b\x73\x30\x4c\x8b\x7b\x38";
    let give_up = b"\xbf\x06\0\0\0\xcd\x82\x48\x89\xee\xbf\x09\0\0\0\xcd\x82\xbf\x05\0\0\0\xcd\x82";
    let stale =
        b"\x48\x89\xc1\xbf\x09\0\0\0\xcd\x82\xbf\x06\0\0\0\xcd\x82\x48\x89\xce\x48\x83\xeb\x40";
    [
        start.as_slice(),
        load,
        give_up,
        stale,
        load,
        b"\xcd\x82\xcd\x80",
        input,
    ]
    .concat()
}

pub fn verify(
    mut trace: &str,
    [first, service, next, peer]: [u64; 4],
    input: &[u8],
) -> Result<EntryFrame> {
    if input.len() != 128 {
        return Err("expected two private buffers".into());
    }
    let (a, b) = input.split_at(64);
    let count = |data: &[u8]| Stop::Exit(data.iter().filter(|&&c| c == b'\n').count() as u32);
    let initial = next_turn(&mut trace, first, 0x82)?;
    fresh_entry(&initial.entry, first, true)?;
    arguments(&initial, 5, 4, 0)?;
    let receive = next_turn(&mut trace, service, 0x82)?;
    fresh_entry(&receive.entry, service, true)?;
    let early = next_turn(&mut trace, service, 0x82)?;
    let wait = next_turn(&mut trace, service, 0x82)?;
    request(&receive, &early, 5, 5, 0, 1)?;
    request(&early, &wait, 0x12, 9, 1, u64::MAX)?;

    let busy = next_turn(&mut trace, next, 0x82)?;
    fresh_entry(&busy.entry, next, true)?;
    let other = next_turn(&mut trace, peer, 0x82)?;
    fresh_entry(&other.entry, peer, true)?;
    let answer = next_turn(&mut trace, service, 0x82)?;
    let release = next_turn(&mut trace, service, 0x82)?;
    let again = next_turn(&mut trace, service, 0x82)?;
    request(&wait, &answer, 0x19, 5, 1, 2)?;
    payload(answer.dump, b)?;
    request(&answer, &release, 0x49, 6, 2, 0)?;
    request(&release, &again, 0x53, 9, 1, 0)?;
    let done = next_turn(&mut trace, peer, 0x80)?;
    request(&other, &done, 5, 4, 0, 64)?;
    payload(&done.entry, b)?;
    stop_frame(done.header, done.dump, CLIENT, count(b), 0x3000)?;

    let read = next_turn(&mut trace, next, 0x82)?;
    request(&busy, &read, 5, 4, 0, u64::MAX - 1)?;
    output::preserved(busy.dump, &read.entry)?;
    let duplicate = next_turn(&mut trace, service, 0x82)?;
    let stale = next_turn(&mut trace, service, 0x82)?;
    let fresh = next_turn(&mut trace, service, 0x82)?;
    let exit = next_turn(&mut trace, service, 0x80)?;
    request(&again, &duplicate, 0x5a, 5, 1, 3)?;
    request(&duplicate, &stale, 0x64, 9, 1, u64::MAX)?;
    request(&stale, &fresh, 0x6b, 6, 1, u64::MAX)?;
    payload(stale.dump, b)?;
    request(&fresh, &exit, 0x93, 6, 3, 0)?;
    payload(fresh.dump, a)?;
    stop_frame(
        exit.header,
        exit.dump,
        &server(input),
        Stop::Exit(0),
        USER_STACK,
    )?;
    let result = next_turn(&mut trace, next, 0x80)?;
    request(&read, &result, 0x12, 4, 0, 64)?;
    payload(&result.entry, a)?;
    if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
        return Err("extra execution after workload completion".into());
    }
    stop_frame(result.header, result.dump, &retry(), count(a), 0x3000)
}
