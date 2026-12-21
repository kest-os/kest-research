use super::{
    End, Failure, Guest, MEMORY_MIB, Path, REQUIRED, Scenario, Verified, booted, decimal, exactly,
    memory_counts,
    observe::{self, storage},
    parse_memory, qemu, root_address, service, unverified,
};

#[derive(Clone, Copy)]
pub(super) enum Case {
    Read(&'static [u8; 64]),
    Missing,
    Short,
    Interrupt,
}

impl Case {
    fn sector(self) -> Option<&'static [u8; 64]> {
        match self {
            Self::Read(data) => Some(data),
            Self::Interrupt => Some(service::INPUT_17),
            Self::Missing | Self::Short => None,
        }
    }

    fn disk(self) -> Option<Vec<u8>> {
        if matches!(self, Self::Missing) {
            return None;
        }
        let mut file = vec![0x5a; 512];
        if let Some(input) = self.sector() {
            file.extend(input);
            file.resize(1024, 0xa5);
        }
        Some(file)
    }

    fn reply(self) -> Option<&'static [u8; 64]> {
        if let Self::Read(bytes) = self {
            Some(bytes)
        } else {
            None
        }
    }
}

fn address(record: &str) -> Option<u64> {
    let (base, _) = record
        .strip_prefix("storage queue=")?
        .split_once(" phase=")?;
    root_address(base, MEMORY_MIB)
}

struct Read {
    roots: [u64; 2],
    base: Option<u64>,
    summary: String,
}

fn judge(lines: &[&str], free: u64, case: Case) -> crate::Result<Read> {
    let [first, wait, next, ..] = lines else {
        return Err("missing disk read".into());
    };
    let (client, provider) = first
        .strip_prefix("storage client=")
        .and_then(|s| s.split_once(" provider="))
        .ok_or("missing storage roots")?;
    let (provider, _) = provider.split_once(" available=").ok_or("missing charge")?;
    let client = root_address(client, MEMORY_MIB).ok_or("invalid client root")?;
    let provider = root_address(provider, MEMORY_MIB).ok_or("invalid provider root")?;
    let (a, b) = wait
        .strip_prefix("storage waiting client=")
        .and_then(|s| s.split_once(" provider="))
        .ok_or("missing budgets")?;
    if client == provider || [a, b].iter().any(|s| !matches!(decimal(s), Some(1..65536))) {
        return Err("shared storage root or invalid budget".into());
    }
    let both = free
        .checked_sub(2 * REQUIRED)
        .filter(|&n| n > 0)
        .ok_or("insufficient storage frames")?;
    let one = free - REQUIRED;
    let release = |available| format!("reclaimed frames={REQUIRED} available={available}");
    let mut expected = vec![
        format!("storage client={client:016x} provider={provider:016x} available={both}"),
        wait.to_string(),
    ];
    let stop = "stopped reason=supervisor";
    let base = address(next);
    let mut value = u32::MAX - 2;
    let mut check = "program-storage";
    let summary = if case.sector().is_some() {
        let queue = base
            .filter(|a| ![client, provider].contains(a))
            .ok_or("invalid storage frame")?;
        expected.push(format!(
            "storage queue={queue:016x} phase=ready available={}",
            both - 1
        ));
        let remaining = if matches!(case, Case::Interrupt) {
            expected.extend([stop.into(), release(one - 1)]);
            check = "program-storage-interrupt";
            one
        } else {
            both
        };
        expected.push(format!(
            "storage queue={queue:016x} phase=used available={}",
            remaining - 1
        ));
        expected.push(format!("storage retired available={remaining}"));
        if let Some(input) = case.reply() {
            expected.extend(["exit value=0".into(), release(one)]);
            value = input.iter().filter(|&&b| b == b'\n').count() as u32;
            format!("Client counted {value} newlines in 64 bytes from sector 1.")
        } else {
            "Provider stopped after submission. Completion discarded. Client received service-lost."
                .into()
        }
    } else {
        let reason = if matches!(case, Case::Missing) {
            "block-missing"
        } else {
            "block-capacity"
        };
        expected.extend([
            format!("storage refused reason={reason}"),
            stop.into(),
            release(one),
        ]);
        format!("Read refused ({reason}). Client received service-lost.")
    };
    expected.extend([
        format!("exit value={value}"),
        release(free),
        format!("test check {check} ok"),
        "halt".into(),
    ]);
    exactly(
        lines,
        &expected.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    Ok(Read {
        roots: [client, provider],
        base,
        summary,
    })
}

pub(super) fn run(
    scenario: &Scenario,
    case: Case,
    loader: &Path,
    kernel: &Path,
    layout: &observe::Layout,
) -> Result<Verified, Failure> {
    let disk = case.disk();
    let bundle = scenario.bundle.as_deref().unwrap();
    let guest = Guest {
        name: &scenario.name,
        loader,
        kernel,
        bundle: Some(bundle),
        purpose: qemu::Purpose::Data,
        clock: scenario.expect.clock(),
        memory_mib: MEMORY_MIB,
        test: Some(qemu::Test::Storage {
            disk: disk.as_deref(),
            interrupt: matches!(case, Case::Interrupt),
        }),
    };
    let mut stages = 0;
    let mut inspected = 0;
    let mut summary = String::new();
    let outcome = qemu::boot_with_input(
        &guest,
        |record, _, path| {
            if !record.starts_with("storage queue=") {
                return Ok(None);
            }
            let base = address(record).ok_or("invalid queue address")?;
            let input = case.sector().ok_or("unexpected queue")?;
            let mut monitor = qemu::Monitor::connect(path)?;
            let used = stages == 1;
            storage::device(monitor.storage()?, Some(base), used)?;
            storage::queue(
                &monitor.page(guest.name, base)?,
                base,
                used.then_some(input),
            )?;
            stages += 1;
            Ok(Some(b'k'))
        },
        |monitor, dump, records| {
            let lines = records.iter().map(String::as_str).collect::<Vec<_>>();
            let (memory, rest) = booted(&lines, bundle)?;
            let frames = u64::from(MEMORY_MIB) * 256;
            let (_, free) = parse_memory(memory, frames)?;
            let read = judge(rest, free, case)?;
            if disk.is_some() {
                storage::device(monitor.storage()?, None, false)?;
            }
            let trace = std::fs::read_to_string(guest.trace())?;
            let frame = storage::verify(&trace, read.roots, case.reply())?;
            let inspection = observe::Inspection::Storage {
                roots: read.roots,
                reply: case.reply(),
                queue: read.base.zip(case.sector()),
                frame,
            };
            let counts = layout.verify(dump, None, "halt", bundle, inspection, |addr| {
                monitor.page(guest.name, addr)
            });
            memory_counts(memory, frames, &counts)?;
            summary = read.summary;
            inspected = records.len();
            Ok(())
        },
    )
    .map_err(|e| Failure {
        reason: unverified(e.to_string()),
        outcome: None,
    })?;
    if outcome.end != End::Halted
        || outcome.records.len() != inspected
        || stages != if case.sector().is_some() { 2 } else { 0 }
    {
        let reason = match &outcome.end {
            End::Failed(error) => error.clone(),
            other => format!("incomplete storage evidence ({other:?})"),
        };
        return Err(Failure {
            reason: unverified(reason),
            outcome: Some(outcome),
        });
    }
    Ok(Verified {
        summaries: vec![format!("{summary} No private or device frames held.")],
        ..Verified::default()
    })
}

#[test]
fn a_stopped_provider_returns_only_its_own_frames_until_reset() {
    let lines = [
        "storage client=0000000000009000 provider=000000000000f000 available=88",
        "storage waiting client=65095 provider=65356",
        "storage queue=0000000000015000 phase=ready available=87",
        "stopped reason=supervisor",
        "reclaimed frames=6 available=93",
        "storage queue=0000000000015000 phase=used available=93",
        "storage retired available=94",
        "exit value=4294967293",
        "reclaimed frames=6 available=100",
        "test check program-storage-interrupt ok",
        "halt",
    ];
    assert!(judge(&lines, 100, Case::Interrupt).is_ok());
    assert!(judge(&lines, 100, Case::Read(service::INPUT_17)).is_err());
    for (index, wrong) in [
        (1, "storage waiting client=65536 provider=65356"),
        (1, "storage waiting client=65095 provider=0"),
        (2, "storage queue=0000000000009000 phase=ready available=87"),
        (4, "reclaimed frames=6 available=94"),
        (5, "storage queue=0000000000016000 phase=used available=93"),
        (5, lines[2]),
        (6, "storage retired available=93"),
        (7, "exit value=17"),
        (8, "reclaimed frames=6 available=99"),
    ] {
        let mut bad = lines;
        bad[index] = wrong;
        assert!(judge(&bad, 100, Case::Interrupt).is_err(), "{wrong}");
    }
}
