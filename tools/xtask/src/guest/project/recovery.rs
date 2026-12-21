//! The same three KEX1 files run over both transports. The two stopped
//! programs restart at their original entry with fresh registers.
use super::{Case, Expect, Image, Scenario, Source, qemu};
use crate::{
    Result,
    guest::{self, Guest, MEMORY_MIB, Verified},
    observe::{self, Inspection},
};

fn file(mut code: Vec<u8>) -> Vec<u8> {
    code.extend([0xcd, 0x80]);
    [
        b"KEX1".as_slice(),
        &(code.len() as u32).to_le_bytes(),
        &code,
    ]
    .concat()
}

fn gate(code: &mut Vec<u8>, handle: u8, argument: u32) {
    code.extend([0xbe]); // mov esi, argument
    code.extend(argument.to_le_bytes());
    code.extend([0xbf, handle, 0, 0, 0, 0xcd, 0x82]);
}

fn fetch(code: &mut Vec<u8>) {
    gate(code, 5, 0);
    code.extend([0x48, 0x89, 0xc6, 0xbf, 10, 0, 0, 0, 0xcd, 0x82]);
}

pub(super) fn programs() -> [Vec<u8>; 3] {
    let mut reader = Vec::new();
    gate(&mut reader, 11, 0);

    let mut peer = Vec::new();
    for offset in [511, 128, 1020] {
        gate(&mut peer, 11, offset);
    }

    let mut provider = Vec::new();
    fetch(&mut provider);
    // The replacement receives generation four first. Jump straight
    // to attempts to replay the two abandoned generations.
    provider.extend([0x83, 0xfe, 4, 0x74, 0]);
    let branch = provider.len();
    gate(&mut provider, 6, 1);
    fetch(&mut provider);
    gate(&mut provider, 6, 2);
    gate(&mut provider, 9, 1);
    fetch(&mut provider);
    provider.extend([0x0f, 0x0b]); // the interrupted provider never resumes
    provider[branch - 1] = i8::try_from(provider.len() - branch).unwrap() as u8;
    for id in [1, 3] {
        gate(&mut provider, 6, id);
        gate(&mut provider, 9, id);
    }
    gate(&mut provider, 6, 4);
    [file(reader), file(provider), file(peer)]
}

pub(super) fn scenarios() -> Vec<Scenario> {
    [
        (Source::Serial, "project-recovery-serial", b"KPR1"),
        (Source::Virtio, "project-recovery-virtio", b"KPD1"),
    ]
    .into_iter()
    .map(|(source, name, magic)| {
        let input = guest::pattern(1027);
        let mut bundle = magic.to_vec();
        bundle.extend((input.len() as u32).to_le_bytes());
        bundle.extend(b"KREC");
        bundle.extend(3u32.to_le_bytes());
        for program in programs() {
            bundle.extend(program);
        }
        Scenario {
            purpose: qemu::Purpose::Project,
            expect: Expect::Project(Case {
                source,
                input,
                output: false,
                expected: None,
                interrupt: None,
            }),
            ..guest::boot(name, Image::Kernel, bundle)
        }
    })
    .collect()
}

fn address(record: &str, key: &str) -> Result<u64> {
    record
        .split_once(key)
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .and_then(|value| guest::root_address(value, MEMORY_MIB))
        .ok_or_else(|| format!("missing address {key}").into())
}

pub(super) fn inspect(
    guest: &Guest<'_>,
    layout: &observe::Layout,
    monitor: &mut qemu::Monitor,
    dump: &str,
    records: &[String],
    case: &Case,
    live: bool,
) -> Result<Verified> {
    let bundle = guest.bundle.unwrap();
    let lines = records.iter().map(String::as_str).collect::<Vec<_>>();
    let (memory, rest) = guest::booted(&lines, bundle)?;
    let ram = u64::from(MEMORY_MIB) * 256;
    let (_, free) = guest::parse_memory(memory, ram)?;
    let resident = *rest.first().ok_or("missing recovery launch")?;
    let [a, p] = guest::resident_roots(resident, MEMORY_MIB).ok_or("invalid recovery roots")?;
    let b = address(resident, " peer=")?;
    let queue = if case.source == Source::Virtio {
        Some(address(resident, " queue=")?)
    } else {
        None
    };
    let extra = u64::from(queue.is_some());
    let available = free.checked_sub(extra + 18).ok_or("insufficient pool")?;
    let suffix = queue.map_or_else(String::new, |base| format!(" queue={base:016x}"));
    if resident
        != format!("resident a={a:016x} b={p:016x} available={available} peer={b:016x}{suffix}")
    {
        return Err("incorrect recovery launch".into());
    }
    let fresh = rest.len() == 1;
    let draining = rest.last().unwrap().starts_with("project draining ");
    if live && !fresh {
        let checkpoint = if draining {
            "draining a=0 b=1"
        } else {
            "retired a=0 b=0"
        };
        if rest.last()
            != Some(&format!("project {checkpoint} available={}", available + 12).as_str())
        {
            return Err("incorrect project charge at retirement boundary".into());
        }
    }
    if queue.is_some() {
        observe::storage::device(monitor.storage()?, queue.filter(|_| draining), draining)?;
    }
    let [reader, source, peer] = programs();
    let mut programs = vec![(b, peer.clone(), live)];
    let mut verified = Verified::default();
    let mut frame = None;
    if fresh {
        programs.extend([(a, reader, true), (p, source, true)]);
    } else {
        let replacement = |prefix: &str| -> Result<u64> {
            address(
                rest.iter()
                    .find(|s| s.starts_with(prefix))
                    .ok_or("missing replacement")?,
                " root=",
            )
        };
        let client = replacement("project reader ")?;
        if live {
            programs.extend([(client, reader, false), (p, source, false)]);
        } else {
            let provider = replacement("project provider ")?;
            programs.push((provider, source.clone(), false));
            let trace = observe::project::trace(&guest.trace())?;
            let (saved, reads) = observe::project::verify_recovery(
                &trace,
                [a, b, p, client, provider],
                [&reader, &peer, &source],
                &case.input,
            )?;
            frame = Some(saved);
            let expected = transcript(available, client, provider, &reads, queue.is_some());
            guest::exactly(
                &rest[1..],
                &expected.iter().map(String::as_str).collect::<Vec<_>>(),
            )?;
            verified.summaries.push(format!(
                "Peer read 64 bytes, observed service loss once and read 7 fresh bytes. Pool peak {} frames, final 8. One reserved module frame, {} host bytes, {} device bytes.",
                26+extra, case.input.len(), guest.disk.map_or(0, |bytes| super::disk_bytes(bytes.len()))
            ));
            verified.summaries.push(layout.footprint("Kernel"));
        }
    }
    let inspection = Inspection::ProjectRecovery {
        programs,
        queue,
        fresh,
        frame,
    };
    let counts = layout.verify(dump, None, "halt", bundle, inspection, |address| {
        monitor.page(guest.name, address)
    });
    guest::memory_counts(memory, ram, &counts)?;
    Ok(verified)
}

fn transcript(
    available: u64,
    client: u64,
    provider: u64,
    reads: &[observe::project::Read; 3],
    disk: bool,
) -> Vec<String> {
    let two = available + 6;
    let one = two + 6;
    let none = one + 6;
    let release = |n| format!("reclaimed frames=6 available={n}");
    let read = |id: usize| {
        let r = &reads[id - 2];
        format!(
            "read id={id} offset={} count={} reader={} provider={}",
            r.offset,
            (1027 - r.offset).min(64),
            r.reader,
            r.provider
        )
    };
    let mut expected = vec![
        release(two),
        format!("project reader root={client:016x} a=1 b=1 available={available}"),
        "exit value=4294967294".into(),
        release(two),
        read(2),
        format!("reply ticks={}", reads[0].reply.unwrap()),
        format!("project committed a=1 b=0 available={two}"),
    ];
    // Serial reports the request before reading its header. The disk
    // reports the used chain after submission and provider teardown.
    if disk {
        expected.extend([release(one), read(3)]);
    } else {
        expected.extend([read(3), release(one)]);
    }
    expected.extend([
        format!("project draining a=0 b=1 available={one}"),
        format!("project retired a=0 b=0 available={one}"),
        format!("project provider root={provider:016x} a=0 b=0 available={two}"),
        read(4),
        format!("reply ticks={}", reads[2].reply.unwrap()),
        format!("project committed a=0 b=0 available={two}"),
        "exit value=7".into(),
        release(one),
        release(none),
    ]);
    if disk {
        expected.push(format!("reclaimed frames=1 available={}", none + 1));
    }
    expected.push("halt".into());
    expected
}
