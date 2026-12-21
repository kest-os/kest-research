//! Inspect the device, its only frame and both sides of the user read.
use super::{
    EntryFrame, Page, Result, Stop, USER_STACK, fresh_entry, next_turn, output,
    service::{CLIENT, arguments, payload, request},
    stop_frame, user_events,
};

pub(super) const PROVIDER: &[u8] =
    b"KEX1\x1a\0\0\0\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\xbf\x0a\0\0\0\xcd\x82\xbf\x06\0\0\0\xcd\x82\xcd\x80";

pub fn verify(
    mut trace: &str,
    [client, provider]: [u64; 2],
    reply: Option<&[u8; 64]>,
) -> Result<EntryFrame> {
    let read = next_turn(&mut trace, client, 0x82)?;
    fresh_entry(&read.entry, client, true)?;
    let receive = next_turn(&mut trace, provider, 0x82)?;
    fresh_entry(&receive.entry, provider, true)?;
    let sector = next_turn(&mut trace, provider, 0x82)?;
    request(&receive, &sector, 5, 5, 0, 1)?;
    let (status, result, stack) = if let Some(bytes) = reply {
        let send = next_turn(&mut trace, provider, 0x82)?;
        request(&sector, &send, 15, 10, 1, 64)?;
        payload(&send.entry, bytes)?;
        payload(send.dump, bytes)?;
        let exit = next_turn(&mut trace, provider, 0x80)?;
        request(&send, &exit, 22, 6, 1, 0)?;
        stop_frame(exit.header, exit.dump, PROVIDER, Stop::Exit(0), USER_STACK)?;
        (
            64,
            bytes.iter().filter(|&&b| b == b'\n').count() as u32,
            0x3000,
        )
    } else {
        arguments(&sector, 15, 10, 1)?;
        (u64::MAX - 2, u32::MAX - 2, USER_STACK)
    };
    let done = next_turn(&mut trace, client, 0x80)?;
    request(&read, &done, 5, 4, 0, status)?;
    if let Some(bytes) = reply {
        payload(&done.entry, bytes)?;
    } else {
        output::preserved(read.dump, &done.entry)?;
    }
    if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
        return Err("unexpected execution after the device read".into());
    }
    stop_frame(done.header, done.dump, CLIENT, Stop::Exit(result), stack)
}

/// Check every byte, including the part of the sector the client never sees.
pub fn queue(page: &Page, base: u64, completed: Option<&[u8; 64]>) -> Result<()> {
    let mut data = [0xa5; 512];
    let completed = completed.map(|bytes| {
        data[..64].copy_from_slice(bytes);
        &data[..]
    });
    check_queue(page, base, 1, 512, completed)
}

pub fn project_queue(page: &Page, base: u64, input: &[u8], offset: usize) -> Result<()> {
    let first = offset / 512;
    let last = (input.len().min(offset + 64) - 1) / 512;
    let length = (last - first + 1) * 512;
    let mut data = [0xa5; 1024];
    let sectors = &input[first * 512..input.len().min((last + 1) * 512)];
    data[..sectors.len()].copy_from_slice(sectors);
    check_queue(page, base, first as u64, length, Some(&data[..length]))
}

fn check_queue(
    page: &Page,
    base: u64,
    sector: u64,
    length: usize,
    completed: Option<&[u8]>,
) -> Result<()> {
    let mut expected = [0; super::PAGE];
    let status = 512 + length;
    for (start, address, size, flags) in [
        (0, base + 256, 16u32, [1, 0, 1, 0]),
        (16, base + 512, length as u32, [3, 0, 2, 0]),
        (32, base + status as u64, 1, [2, 0, 0, 0]),
    ] {
        expected[start..start + 8].copy_from_slice(&address.to_le_bytes());
        expected[start + 8..start + 12].copy_from_slice(&size.to_le_bytes());
        expected[start + 12..start + 16].copy_from_slice(&flags);
    }
    expected[128] = 1; // suppress interrupts
    expected[130] = 1; // one available chain, head zero
    expected[264..272].copy_from_slice(&sector.to_le_bytes());
    if let Some(bytes) = completed {
        expected[162] = 1;
        expected[168..172].copy_from_slice(&(length as u32 + 1).to_le_bytes());
        expected[512..status].copy_from_slice(bytes);
    } else {
        expected[status] = 0xff;
    }
    if let Some(index) = page.iter().zip(expected).position(|(&a, b)| a != b) {
        return Err(format!("unexpected device frame byte at offset {index}").into());
    }
    Ok(())
}

// Only select unique scalar fields from the two fixed QMP responses.
fn field<'a>(line: &'a str, key: &str) -> Result<&'a str> {
    let needle = format!("\"{key}\"");
    let invalid = || format!("missing or ambiguous VirtIO field {key}");
    let (_, tail) = line.split_once(&needle).ok_or_else(invalid)?;
    if tail.contains(&needle) {
        return Err(invalid().into());
    }
    let value = tail
        .trim_start()
        .strip_prefix(':')
        .and_then(|v| v.split_once([',', '}']))
        .ok_or_else(invalid)?
        .0
        .trim();
    Ok(value)
}

pub fn device((device, queue): (String, String), base: Option<u64>, used: bool) -> Result<()> {
    if field(&device, "name")? != "\"virtio-blk\""
        || field(&device, "device-id")? != "2"
        || field(&device, "num-vqs")? != "1"
        || field(&device, "broken")? != "false"
        || field(&device, "isr")? != "0"
        || field(&device, "started")? != used.to_string()
        || (base.is_none() && field(&device, "statuses")? != "[]")
        || field(&queue, "name")? != "\"virtio-blk\""
    {
        return Err("unexpected VirtIO device state".into());
    }
    let address = |offset| base.map_or(0, |a| a + offset);
    for (key, expected) in [
        ("queue-index", 0),
        ("vring-num", 8),
        ("inuse", 0),
        ("vring-desc", address(0)),
        ("vring-avail", address(128)),
        ("vring-used", address(160)),
        ("last-avail-idx", u64::from(used)),
        ("used-idx", u64::from(used)),
    ] {
        if field(&queue, key)? != expected.to_string() {
            return Err(format!("unexpected VirtIO {key}, expected {expected}").into());
        }
    }
    Ok(())
}

#[test]
fn a_reset_requires_an_idle_device_and_an_empty_queue() {
    let dev = r#"{"return":{"name":"virtio-blk","device-id":2,"num-vqs":1,"isr":0,"broken":false,"started":false,"status":{"statuses":[]}}}"#;
    let q = r#"{"return":{"name":"virtio-blk","queue-index":0,"vring-num":8,"inuse":0,"vring-desc":0,"vring-avail":0,"vring-used":0,"last-avail-idx":0,"used-idx":0}}"#;
    let reset = |d: &str, q: &str| device((d.into(), q.into()), None, false);
    reset(dev, q).unwrap();
    for key in [
        "inuse",
        "vring-desc",
        "vring-avail",
        "vring-used",
        "last-avail-idx",
        "used-idx",
    ] {
        let field = format!("\"{key}\":0");
        for bad in [
            format!("{field}, {field}"),
            format!("{field}1"),
            format!("\"{key}\":1"),
            "\"absent\":0".into(),
        ] {
            assert!(reset(dev, &q.replace(&field, &bad)).is_err(), "{bad}");
        }
    }
    for (before, after) in [("false", "true"), ("[]", "[1]"), ("\"isr\":0", "\"isr\":1")] {
        assert!(reset(&dev.replace(before, after), q).is_err());
    }
}

#[test]
fn device_release_must_restore_the_right_bits_across_extent_boundaries() {
    use super::{Layout, SIZE};
    let layout = Layout {
        constants: 0,
        data: super::IMAGE + SIZE,
        tail: super::IMAGE + 2 * SIZE,
        sizes: [0; 3],
    };
    let charged = [1, 2, 3, 4, 5, 6, 7, 8].map(|n| n * SIZE);
    let mut usable = [true; 70];
    usable[0] = false;
    usable[66] = false;
    let mut page = [0; super::PAGE];
    page[17..24].fill(255);
    page[24] = 1;
    page[32] = 7;
    let check = |page| layout.check_pool(SIZE, &charged, &usable, |_| Ok(page));
    check(page).unwrap();
    for index in [16, 17, 23, 24, 31, 32, 39] {
        let mut wrong = page;
        wrong[index] ^= 1;
        assert!(check(wrong).is_err());
    }
    // Same number of free frames, but a kernel frame has been returned.
    page[16] = 1;
    page[32] = 6;
    assert!(check(page).is_err());
}
