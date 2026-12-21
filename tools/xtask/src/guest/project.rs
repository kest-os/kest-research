//! Freeze one host object, serve requested spans, and reconcile the serial
//! transcript with the two user contexts and physical ownership in QEMU.
use super::{
    Expect, Failure, Guest, Image, Inspection, MEMORY_MIB, Scenario, Verified, observe, qemu,
};
use crate::Result;

pub const LIMIT: usize = kest_kernel_core::program::Project::LIMIT;

// Receive the generation, fetch its span, reply with all eight words, repeat.
const PROVIDER: &[u8] = b"KEX1\x1a\0\0\0\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\
    \xbf\x0a\0\0\0\xcd\x82\xbf\x06\0\0\0\xcd\x82\xeb\xe6";

pub struct Case {
    input: Vec<u8>,
    output: bool,
    expected: Option<observe::Stop>,
    interrupt: Option<u64>,
}

pub fn scenario(
    name: &str,
    file: &[u8],
    input: Vec<u8>,
    output: bool,
    expected: Option<observe::Stop>,
) -> Result<Scenario> {
    if input.len() > LIMIT {
        return Err("project input exceeds 32768 bytes".into());
    }
    let mut bundle = b"KPR1".to_vec();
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
            input,
            output,
            expected,
            interrupt: None,
        }),
        ..super::boot(name, Image::Kernel, bundle)
    })
}

pub(super) fn scenarios() -> Vec<Scenario> {
    let mut cases = Vec::new();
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
            name,
            &file,
            super::pattern(size),
            false,
            Some(observe::Stop::Exit(expected)),
        )
        .unwrap();
        if name == "project-interrupt"
            && let Expect::Project(case) = &mut trial.expect
        {
            case.interrupt = Some(2);
        }
        cases.push(trial);
    }
    // A segment prefix changes the return address for both gates.
    cases.push(
        scenario(
            "project-prefixed",
            b"KEX1\x14\0\0\0\xbf\x0b\0\0\0\x2e\xcd\x82\xbf\x01\0\0\0\x2e\xcd\x81\x2e\x2e\xcd\x80",
            vec![1],
            true,
            Some(observe::Stop::Exit(0)),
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
        )
        .unwrap(),
    );
    let mut excess = scenario("project-excess", PROVIDER, Vec::new(), false, None).unwrap();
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
    for file in files(bundle) {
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

fn response(line: &str, next: u64, case: &Case) -> Result<Vec<u8>> {
    let [id, offset, count, ..] = read(line)?;
    let data = case
        .input
        .get(usize::try_from(offset)?..)
        .ok_or("invalid project offset")?;
    if id != next || id > 1024 || count == 0 || count != data.len().min(64) as u64 {
        return Err("unexpected project request".into());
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
    let lines = records.iter().map(String::as_str).collect::<Vec<_>>();
    let (memory, rest) = super::booted(&lines, bundle)?;
    let ram = u64::from(MEMORY_MIB) * 256;
    let (_, free) = super::parse_memory(memory, ram)?;
    let (resident, rest) = rest.split_first().ok_or("missing project launch")?;
    let roots = super::resident_roots(resident, MEMORY_MIB).ok_or("invalid project roots")?;
    let [a, b] = roots;
    let held = free.checked_sub(12).ok_or("missing private frames")?;
    if *resident != format!("resident a={a:016x} b={b:016x} available={held}") {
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
        let first = format!("reclaimed frames=6 available={}", free - 6);
        let last = format!("reclaimed frames=6 available={free}");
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
            "Verified {} reads from {} host bytes. Pool peak 20 frames, final 8. \
             One reserved module frame, no device storage.",
            result.reads.len(),
            case.input.len()
        ));
        verified.summaries.push(layout.footprint("Kernel"));
        Some(result.frame)
    };
    let inspection = Inspection::Project {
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
    let mut next = 1;
    let mut ready = false;
    let outcome = qemu::boot_with_bytes(
        guest,
        |line, records, control| {
            if line.starts_with("resident ") {
                let mut monitor = qemu::Monitor::connect(control)?;
                let dump = monitor.registers()?;
                inspect(guest, layout, &mut monitor, &dump, records, case, true)?;
                monitor.trace_io()?;
                ready = true;
                return Ok(Some((case.input.len() as u32).to_le_bytes().to_vec()));
            }
            if line.starts_with("read ") {
                if !ready || case.interrupt.is_some_and(|id| next > id) {
                    return Err("read on closed transport".into());
                }
                let bytes = response(line, next, case)?;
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
    if ready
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
    assert!(scenario("too-large", PROVIDER, vec![0; 32769], false, None).is_err());
    let case = Case {
        input: vec![7, 8, 9],
        output: false,
        expected: None,
        interrupt: None,
    };
    let frame = response("read id=1 offset=1 count=2 reader=5 provider=4", 1, &case).unwrap();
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
        assert!(response(line, 1, &case).is_err(), "{line}");
    }
}
