//! Freeze one host object, serve requested spans, and reconcile the serial
//! transcript with the two user contexts and physical ownership in QEMU.
mod recovery;

use super::{
    Expect, Failure, Guest, Image, Inspection, MEMORY_MIB, Scenario, Verified, observe, qemu,
};
use crate::Result;

pub const LIMIT: usize = kest_kernel_core::program::Project::LIMIT;

// Receive the generation, fetch its span, reply with all eight words, repeat.
const PROVIDER: &[u8] = b"KEX1\x1a\0\0\0\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\
    \xbf\x0a\0\0\0\xcd\x82\xbf\x06\0\0\0\xcd\x82\xeb\xe6";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Serial,
    Virtio,
    Missing,
    Short,
}

pub fn disk_bytes(length: usize) -> usize {
    length.max(1).next_multiple_of(512)
}

pub struct Case {
    source: Source,
    input: Vec<u8>,
    output: bool,
    expected: Option<observe::Stop>,
    interrupt: Option<u64>,
}

impl Case {
    pub(super) fn disk(&self) -> Option<&[u8]> {
        match self.source {
            Source::Serial | Source::Missing => None,
            Source::Virtio => Some(&self.input),
            Source::Short => Some(&self.input[..512]),
        }
    }
}

pub fn scenario(
    name: &str,
    file: &[u8],
    input: Vec<u8>,
    output: bool,
    expected: Option<observe::Stop>,
    source: Source,
) -> Result<Scenario> {
    if input.len() > LIMIT {
        return Err("project input exceeds 32768 bytes".into());
    }
    let mut bundle = if source == Source::Serial {
        b"KPR1"
    } else {
        b"KPD1"
    }
    .to_vec();
    bundle.extend((input.len() as u32).to_le_bytes());
    if output {
        bundle.extend(b"KOUT");
    }
    bundle.extend(file);
    bundle.extend(PROVIDER);
    kest_kernel_core::program::Project::admit(bundle.len(), u64::MAX, |i| bundle[i])
        .map_err(|e| e.name())?;
    Ok(Scenario {
        purpose: qemu::Purpose::Project,
        expect: Expect::Project(Case {
            source,
            input,
            output,
            expected,
            interrupt: None,
        }),
        ..super::boot(name, Image::Kernel, bundle)
    })
}

pub(super) fn scenarios() -> Vec<Scenario> {
    let mut cases = recovery::scenarios();
    for source in [Source::Serial, Source::Virtio] {
        for (name, size, expected) in [
            ("project-empty", 0, 0),
            ("project-short", 9, 9),
            ("project-maximum", LIMIT, 64),
            ("project-interrupt", 512, u32::MAX - 2),
        ] {
            let mut code = Vec::new();
            for (handle, offset) in [
                (11u64, 0u64),
                (11 + (1 << 32), 0),
                (11, 511),
                (11, size.saturating_sub(3) as u64),
                (11, size as u64),
                (11, u64::MAX),
                (11, 0),
            ] {
                code.extend([0x48, 0xbf]);
                code.extend(handle.to_le_bytes());
                code.extend([0x48, 0xbe]);
                code.extend(offset.to_le_bytes());
                code.extend([0xcd, 0x82]);
            }
            code.extend([0xcd, 0x80]);
            let file = [
                b"KEX1".as_slice(),
                &(code.len() as u32).to_le_bytes(),
                &code,
            ]
            .concat();
            let mut trial = scenario(
                &if source == Source::Serial {
                    name.to_string()
                } else {
                    name.replace("project-", "project-virtio-")
                },
                &file,
                super::pattern(size),
                false,
                Some(observe::Stop::Exit(expected)),
                source,
            )
            .unwrap();
            if name == "project-interrupt"
                && let Expect::Project(case) = &mut trial.expect
            {
                case.interrupt = Some(2);
            }
            cases.push(trial);
        }
    }
    for (name, source) in [
        ("project-virtio-missing", Source::Missing),
        ("project-virtio-capacity", Source::Short),
    ] {
        cases.push(scenario(name, PROVIDER, super::pattern(513), false, None, source).unwrap());
    }
    // A segment prefix changes the return address for both gates.
    cases.push(
        scenario(
            "project-prefixed",
            b"KEX1\x14\0\0\0\xbf\x0b\0\0\0\x2e\xcd\x82\xbf\x01\0\0\0\x2e\xcd\x81\x2e\x2e\xcd\x80",
            vec![1],
            true,
            Some(observe::Stop::Exit(0)),
            Source::Serial,
        )
        .unwrap(),
    );
    cases.push(
        scenario(
            "project-refused",
            b"KEX1\x02\0\0\0\xcd\x83",
            vec![1],
            false,
            Some(observe::Stop::Fault {
                vector: 13,
                rip: observe::USER_ENTRY,
            }),
            Source::Serial,
        )
        .unwrap(),
    );
    // Approach a full turn at 16 ns per instruction. Expiry may be
    // observed at the gate or by IRQ0 on either side of it.
    let mut spin = b"KEX1\x10\0\0\0\xbf\x0b\0\0\0\xb9".to_vec();
    spin.extend(3_432_600u32.to_le_bytes());
    spin.extend(b"\xe2\xfe\xcd\x82\xeb\xfe");
    cases.push(
        scenario(
            "project-deadline",
            &spin,
            vec![1],
            false,
            Some(observe::Stop::Deadline),
            Source::Serial,
        )
        .unwrap(),
    );
    let mut excess = scenario(
        "project-excess",
        PROVIDER,
        Vec::new(),
        false,
        None,
        Source::Serial,
    )
    .unwrap();
    excess.bundle.as_mut().unwrap()[4..8].copy_from_slice(&32769u32.to_le_bytes());
    excess.expect = Expect::Reject(&["input-length"]);
    cases.push(excess);
    cases
}

fn files(bundle: &[u8]) -> [&[u8]; 2] {
    let files = bundle[8..].strip_prefix(b"KOUT").unwrap_or(&bundle[8..]);
    [&files[..files.len() - PROVIDER.len()], PROVIDER]
}

pub(crate) fn filter(bundle: &[u8]) -> String {
    let mut addresses = std::collections::BTreeSet::new();
    let recovery;
    let list = if bundle[8..].starts_with(b"KREC") {
        recovery = recovery::programs();
        recovery.each_ref().map(Vec::as_slice).to_vec()
    } else {
        files(bundle).to_vec()
    };
    for file in list {
        for (i, bytes) in file[8..].windows(2).enumerate() {
            if matches!(bytes, [0xcd, 0x81 | 0x82]) {
                addresses.insert(format!("{:#x}+1", observe::USER_ENTRY + i as u64 + 2));
            }
        }
    }
    addresses.into_iter().collect::<Vec<_>>().join(",")
}

fn read(line: &str) -> Result<[u64; 5]> {
    let fields = line
        .strip_prefix("read ")
        .ok_or("missing read")?
        .split(' ')
        .collect::<Vec<_>>();
    super::numbers(&fields, ["id", "offset", "count", "reader", "provider"])
        .ok_or_else(|| "invalid project read".into())
}

fn response(
    line: &str,
    next: u64,
    case: &Case,
    inspect_disk: impl FnOnce(usize) -> Result<()>,
) -> Result<Vec<u8>> {
    let [id, offset, count, ..] = read(line)?;
    let data = case
        .input
        .get(usize::try_from(offset)?..)
        .ok_or("invalid project offset")?;
    if id != next || id > 1024 || count == 0 || count != data.len().min(64) as u64 {
        return Err("unexpected project request".into());
    }
    if case.source == Source::Virtio {
        inspect_disk(offset as usize)?;
        // Refuse the completed transfer before the image can commit it.
        let ack = if case.interrupt == Some(id) { 0 } else { id };
        return Ok(ack.to_le_bytes().to_vec());
    }
    let mut frame = id.to_le_bytes().to_vec();
    frame.push(count as u8);
    frame.extend(&data[..count as usize]);
    frame.resize(73, 0);
    if case.interrupt == Some(id) {
        // Deliver the header but no payload.
        frame.truncate(9);
    }
    Ok(frame)
}

fn queue(resident: &str) -> Option<u64> {
    super::root_address(resident.split_once(" queue=")?.1, MEMORY_MIB)
}

fn inspect(
    guest: &Guest<'_>,
    layout: &observe::Layout,
    monitor: &mut qemu::Monitor,
    dump: &str,
    records: &[String],
    case: &Case,
    live: bool,
) -> Result<Verified> {
    let bundle = guest.bundle.unwrap();
    if bundle[8..].starts_with(b"KREC") {
        return recovery::inspect(guest, layout, monitor, dump, records, case, live);
    }
    let lines = records.iter().map(String::as_str).collect::<Vec<_>>();
    let (memory, rest) = super::booted(&lines, bundle)?;
    let ram = u64::from(MEMORY_MIB) * 256;
    let (_, free) = super::parse_memory(memory, ram)?;
    if matches!(case.source, Source::Missing | Source::Short) {
        let rejection = if case.source == Source::Short {
            observe::storage::device(monitor.storage()?, None, false)?;
            "reject block-capacity"
        } else {
            "reject block-missing"
        };
        if live
            || rest != [rejection]
            || observe::project::trace(&guest.trace())?.contains(" CPL=3 ")
        {
            return Err("invalid project device rejection".into());
        }
        let counts = layout.verify(
            dump,
            None,
            "halt",
            bundle,
            Inspection::ProjectRefused,
            |address| monitor.page(guest.name, address),
        );
        super::memory_counts(memory, ram, &counts)?;
        return Ok(Verified::default());
    }
    let (resident, rest) = rest.split_first().ok_or("missing project launch")?;
    let roots = super::resident_roots(resident, MEMORY_MIB).ok_or("invalid project roots")?;
    let [a, b] = roots;
    let disk = case.source == Source::Virtio;
    let extra = u64::from(disk);
    let queue = if disk {
        observe::storage::device(monitor.storage()?, None, false)?;
        Some(queue(resident).ok_or("invalid device frame")?)
    } else {
        None
    };
    let suffix = queue.map_or_else(String::new, |base| format!(" queue={base:016x}"));
    let held = free
        .checked_sub(12 + extra)
        .ok_or("missing private frames")?;
    if *resident != format!("resident a={a:016x} b={b:016x} available={held}{suffix}") {
        return Err("incorrect peak charges".into());
    }
    let reader = files(bundle)[0];
    let mut verified = Verified::default();
    let frame = if live {
        if !rest.is_empty() {
            return Err("late project handshake".into());
        }
        None
    } else {
        let trace = observe::project::trace(&guest.trace())?;
        let result = observe::project::verify(
            &trace,
            roots,
            [reader, PROVIDER],
            &case.input,
            case.output,
            case.interrupt,
        )?;
        if let Some(value) = case.expected
            && result.stop != value
        {
            return Err(format!("expected {value:?}, observed {:?}", result.stop).into());
        }
        let mut records = rest.iter().copied();

        let mut next = || records.next().ok_or("incomplete project records");
        let first = format!("reclaimed frames=6 available={}", free - 6 - extra);
        let last = format!("reclaimed frames=6 available={}", free - extra);
        for (i, observed) in result.reads.iter().enumerate() {
            let offset = observed.offset;
            let [id, reported, count, r, p] = read(next()?)?;
            if id != i as u64 + 1
                || reported != offset
                || count != (case.input.len() as u64 - offset).min(64)
                || (r, p) != (observed.reader, observed.provider)
            {
                return Err("incorrect project range or remaining ticks".into());
            }

            if case.interrupt == Some(id) {
                if next()? != first {
                    return Err("provider not reclaimed after interruption".into());
                }
            } else {
                let after = next()?
                    .strip_prefix("reply ticks=")
                    .and_then(super::decimal)
                    .ok_or("missing reply")?;
                if Some(after) != observed.reply {
                    return Err("provider clock refreshed".into());
                }
            }
        }
        if case.output {
            let line = super::output_record(a, &result.output);
            if next()? != line {
                return Err("incorrect project output".into());
            }
            verified.summaries.push(crate::child_output(&result.output));
        }
        if next()? != super::stop_record(result.stop)
            || (case.interrupt.is_none() && next()? != first)
            || next()? != last
            || (disk && next()? != format!("reclaimed frames=1 available={free}"))
            || next()? != "halt"
            || records.next().is_some()
        {
            return Err("incorrect project stop or release".into());
        }
        verified.summaries.push(format!(
            "{}. Reclaimed both sets of six private frames.",
            super::stop_reason(result.stop)
        ));
        verified.summaries.push(format!(
            "Verified {} reads from {} host bytes. Pool peak {} frames, final 8. \
             One reserved module frame, {}.",
            result.reads.len(),
            case.input.len(),
            20 + extra,
            if disk {
                format!("{} device bytes", disk_bytes(case.input.len()))
            } else {
                "no device storage".into()
            }
        ));
        verified.summaries.push(layout.footprint("Kernel"));
        Some(result.frame)
    };
    let inspection = Inspection::Project {
        queue,
        roots,
        reader: reader.to_vec(),
        provider: PROVIDER,
        frame,
    };
    let counts = layout.verify(dump, None, "halt", bundle, inspection, |address| {
        monitor.page(guest.name, address)
    });
    super::memory_counts(memory, ram, &counts)?;
    Ok(verified)
}

pub(super) fn run(
    guest: &Guest<'_>,
    layout: &observe::Layout,
    case: &Case,
    mut echo: impl FnMut(&str),
) -> std::result::Result<Verified, Failure> {
    let mut verified = None;
    let supervised = guest.bundle.unwrap()[8..].starts_with(b"KREC");
    // The first delivered read is withdrawn before any transport submission.
    let mut next = if supervised { 2 } else { 1 };
    let mut pending = None;
    let mut retired = false;
    let mut ready = false;
    let mut base = None;
    let outcome = qemu::boot_with_bytes(
        guest,
        |line, records, control| {
            if line.starts_with("resident ") {
                let mut monitor = qemu::Monitor::connect(control)?;
                let dump = monitor.registers()?;
                inspect(guest, layout, &mut monitor, &dump, records, case, true)?;
                monitor.trace_io()?;
                base = queue(line);
                ready = true;
                return Ok(Some((case.input.len() as u32).to_le_bytes().to_vec()));
            }
            if supervised
                && (line.starts_with("project draining ") || line.starts_with("project retired "))
            {
                let mut monitor = qemu::Monitor::connect(control)?;
                let dump = monitor.registers()?;
                inspect(guest, layout, &mut monitor, &dump, records, case, true)?;
                if line.starts_with("project draining ") {
                    return Ok(Some(pending.take().ok_or("no outstanding transport")?));
                }
                if pending.is_some() || retired || next != 4 {
                    return Err("unexpected retirement".into());
                }
                retired = true;
                return Ok(Some((!3u64).to_le_bytes().to_vec()));
            }
            if line.starts_with("read ") {
                if supervised && next == 4 && !retired {
                    return Err("fresh request before retirement".into());
                }
                if !ready || case.interrupt.is_some_and(|id| next > id) {
                    return Err("read on closed transport".into());
                }
                let mut bytes = response(line, next, case, |offset| {
                    let address = base.ok_or("missing device frame")?;
                    let mut monitor = qemu::Monitor::connect(control)?;
                    observe::storage::device(monitor.storage()?, Some(address), true)?;
                    let page = monitor.page(guest.name, address)?;
                    observe::storage::project_queue(&page, address, &case.input, offset)
                })?;
                if supervised && next == 3 {
                    // Hold the serial payload or disk acknowledgement until
                    // QEMU confirms the provider's frames are already free.
                    pending = Some(bytes.split_off(if base.is_some() { 0 } else { 9 }));
                }
                next += 1;
                return Ok(Some(bytes));
            }
            if !line.starts_with("reply ") {
                echo(line);
            }
            Ok(None)
        },
        |monitor, dump, records| {
            verified = Some((
                records.len(),
                inspect(guest, layout, monitor, dump, records, case, false)?,
            ));
            Ok(())
        },
    )
    .map_err(|error| Failure {
        reason: error.to_string(),
        outcome: None,
    })?;
    if ready != matches!(case.source, Source::Missing | Source::Short)
        && outcome.end == qemu::End::Halted
        && let Some((n, result)) = verified
        && n == outcome.records.len()
    {
        return Ok(result);
    }
    Err(Failure {
        reason: super::unverified(format!("project verification failed ({:?})", outcome.end)),
        outcome: Some(outcome),
    })
}

#[test]
fn project_host_refuses_excess_and_serves_only_the_whole_selected_span() {
    assert!(
        scenario(
            "too-large",
            PROVIDER,
            vec![0; 32769],
            false,
            None,
            Source::Serial
        )
        .is_err()
    );
    let case = Case {
        source: Source::Serial,
        input: vec![7, 8, 9],
        output: false,
        expected: None,
        interrupt: None,
    };
    let frame = response(
        "read id=1 offset=1 count=2 reader=5 provider=4",
        1,
        &case,
        |_| unreachable!(),
    )
    .unwrap();
    assert_eq!(&frame[..11], &[1, 0, 0, 0, 0, 0, 0, 0, 2, 8, 9]);
    assert_eq!(frame[11..], [0; 62]);
    for line in [
        "read id=2 offset=1 count=2 reader=5 provider=4",
        "read id=1 offset=1 count=1 reader=5 provider=4",
        "read id=1 offset=1 count=3 reader=5 provider=4",
        "read id=1 offset=3 count=0 reader=5 provider=4",
        "read id=1 offset=18446744073709551615 count=1 reader=5 provider=4",
        "read id=1 offset=1 count=2 reader=5 provider=4 path=a",
    ] {
        assert!(
            response(line, 1, &case, |_| unreachable!()).is_err(),
            "{line}"
        );
    }
}

#[test]
fn a_disk_read_acknowledges_only_the_inspected_generation() {
    let mut case = Case {
        source: Source::Virtio,
        input: vec![9; 513],
        output: false,
        expected: None,
        interrupt: None,
    };
    let line = "read id=256 offset=511 count=2 reader=5 provider=4";
    assert!(response(line, 255, &case, |_| unreachable!()).is_err());
    assert!(response(line, 256, &case, |_| Err("bad queue".into())).is_err());
    let ack = response(line, 256, &case, |offset| {
        assert_eq!(offset, 511);
        Ok(())
    })
    .unwrap();
    assert_eq!(ack, 256u64.to_le_bytes());
    case.interrupt = Some(256);
    assert_eq!(response(line, 256, &case, |_| Ok(())).unwrap(), [0; 8]);
}
