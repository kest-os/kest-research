use super::{
    End, Failure, Guest, MEMORY_MIB, Path, Verified, booted, memory_counts, observe, qemu,
    unverified,
};

/// Show a live balance only if both counts agree.
pub fn remaining(before: u64, release: &str) -> Option<u64> {
    let (count, free) = release
        .strip_prefix("reclaimed frames=")?
        .split_once(" available=")?;
    let held = before.checked_sub(super::decimal(free)?)?;
    (super::REQUIRED.checked_sub(super::decimal(count)?)? == held).then_some(held)
}

pub fn run(
    name: &str,
    loader: &Path,
    kernel: &Path,
    layout: &observe::Layout,
    bundle: &[u8],
    clock: qemu::Clock,
    mut respond: impl FnMut(&str) -> crate::Result<Option<u8>>,
) -> Result<Verified, Failure> {
    let guest = Guest {
        name,
        loader,
        kernel,
        bundle: Some(bundle),
        program: false,
        clock,
        memory_mib: MEMORY_MIB,
        test: Some(qemu::Test::Check("program-prompt")),
    };
    let commands = std::cell::RefCell::new(Vec::new());
    let mut inspected = 0;
    let mut verified = Err("no prompt evidence".into());
    let inspect = |monitor: &mut qemu::Monitor,
                   dump: &str,
                   records: &[String],
                   waiting: bool|
     -> crate::Result<()> {
        let commands = commands.borrow();
        let lines = records.iter().map(String::as_str).collect::<Vec<_>>();
        let (memory, rest) = booted(&lines, bundle)?;
        let (_, available) = super::parse_memory(memory, u64::from(MEMORY_MIB) * 256)?;
        let roots = judge(rest, &commands, available, waiting)?;
        let trace = std::fs::read_to_string(guest.trace())?;
        let inspection = observe::prompt::verify(&trace, roots, &commands)?;
        let counts = layout.verify(dump, None, "halt", bundle, inspection, |address| {
            monitor.page(name, address)
        });
        memory_counts(memory, u64::from(MEMORY_MIB) * 256, &counts)?;
        Ok(())
    };
    let outcome = qemu::boot_with_input(
        &guest,
        |record, records, control| {
            // While waiting for input no program can reuse the first
            // child's frames. Check them before delivering another byte.
            if !record.starts_with("prompt input ticks=") {
                respond(record)?;
                return Ok(None);
            }
            let sent = commands.borrow().len();
            if sent >= 2 {
                return Err("extra input request".into());
            }
            if sent == 1 {
                let mut monitor = qemu::Monitor::connect(control)?;
                let dump = monitor.registers()?;
                inspect(&mut monitor, &dump, records, true)?;
            }
            let byte = respond(record)?;
            if let Some(byte) = byte {
                commands.borrow_mut().push(byte);
            }
            Ok(byte)
        },
        |monitor, dump, records| {
            inspected = records.len();
            verified = inspect(monitor, dump, records, false)
                .map(|()| Verified {
                    summaries: vec![
                        if commands.borrow().len() == 2 {
                            "Verified two commands in one boot. All private frames reclaimed."
                        } else {
                            "Verified input timeout and full reclamation."
                        }
                        .into(),
                    ],
                    ..Verified::default()
                })
                .map_err(|e| e.to_string());
            Ok(())
        },
    )
    .map_err(|e| Failure {
        reason: unverified(e.to_string()),
        outcome: None,
    })?;
    if outcome.end != End::Halted || outcome.records.len() != inspected {
        verified = Err(format!("prompt did not halt cleanly ({:?})", outcome.end));
    }
    verified.map_err(|reason| Failure {
        reason: unverified(reason),
        outcome: Some(outcome),
    })
}

fn judge(
    lines: &[&str],
    commands: &[u8],
    available: u64,
    waiting: bool,
) -> crate::Result<[u64; 3]> {
    let single = available
        .checked_sub(super::REQUIRED)
        .ok_or("missing prompt frames")?;
    let both = single
        .checked_sub(super::REQUIRED)
        .ok_or("missing child frames")?;
    let mut records = lines.iter().copied();
    let mut next = || records.next().ok_or("incomplete prompt records");
    let root =
        |text: &str| super::root_address(text, MEMORY_MIB).ok_or("invalid prompt or child root");
    let (address, free) = next()?
        .strip_prefix("prompt root=")
        .and_then(|s| s.split_once(" available="))
        .ok_or("missing prompt")?;
    let mut roots = [root(address)?, 0, 0];
    if super::decimal(free) != Some(single) {
        return Err("incorrect prompt charge".into());
    }
    let mut ticks = 65_536;
    let mut charge = |text: &str| -> crate::Result<()> {
        ticks = super::decimal(text)
            .filter(|&n| n != 0 && n < ticks)
            .ok_or("prompt budget did not decrease")?;
        Ok(())
    };
    let mut launched = 0;
    let root_from_prompt = roots[0];
    for (byte, slot) in commands.iter().copied().zip(&mut roots[1..]) {
        charge(
            next()?
                .strip_prefix("prompt input ticks=")
                .ok_or("missing input request")?,
        )?;
        let (id, stop) = match byte {
            b'f' => (1, "program fault vector=6"),
            b'r' => (2, "exit value=42"),
            _ => continue,
        };
        let (address, rest) = next()?
            .strip_prefix(&format!("child id={id} root="))
            .and_then(|s| s.split_once(" ticks="))
            .ok_or("unexpected child launch")?;
        *slot = root(address)?;
        let (budget, free) = rest
            .split_once(" available=")
            .ok_or("missing child charge")?;
        charge(budget)?;
        if *slot == root_from_prompt || super::decimal(free) != Some(both) {
            return Err("incorrect resident child charge or root".into());
        }
        super::exactly(
            &[next()?, next()?],
            &[stop, &format!("reclaimed frames=6 available={single}")],
        )?;
        launched += 1;
    }
    let end = if commands.len() < 2 {
        charge(
            next()?
                .strip_prefix("prompt input ticks=")
                .ok_or("missing final wait")?,
        )?;
        if waiting {
            super::exactly(&records.collect::<Vec<_>>(), &[])?;
            return Ok(roots);
        }
        "session stopped reason=input-timeout"
    } else {
        "exit value=0"
    };
    super::exactly(
        &records.collect::<Vec<_>>(),
        &[
            end,
            &format!("reclaimed frames=6 available={available}"),
            &format!(
                "session commands={} launches={launched} held=0",
                commands.len()
            ),
            "test check program-prompt ok",
            "halt",
        ],
    )?;
    Ok(roots)
}

#[test]
fn each_child_must_release_before_the_prompt_continues() {
    let lines = [
        "prompt root=0000000000009000 available=94",
        "prompt input ticks=65000",
        "child id=1 root=000000000000f000 ticks=64000 available=88",
        "program fault vector=6",
        "reclaimed frames=6 available=94",
        "prompt input ticks=63000",
        "child id=2 root=000000000000f000 ticks=62000 available=88",
        "exit value=42",
        "reclaimed frames=6 available=94",
        "exit value=0",
        "reclaimed frames=6 available=100",
        "session commands=2 launches=2 held=0",
        "test check program-prompt ok",
        "halt",
    ];
    assert_eq!(
        judge(&lines, b"fr", 100, false).unwrap(),
        [0x9000, 0xf000, 0xf000]
    );
    assert_eq!(
        judge(&lines[..6], b"f", 100, true).unwrap(),
        [0x9000, 0xf000, 0]
    );
    assert!(judge(&lines[..7], b"f", 100, true).is_err());
    assert_eq!(remaining(94, lines[4]), Some(0));
    assert_eq!(remaining(94, "reclaimed frames=5 available=93"), Some(1));
    assert_eq!(remaining(94, "reclaimed frames=6 available=93"), None);
    assert_eq!(remaining(94, lines[10]), None);
    for (index, bad) in [
        (1, "prompt input ticks=65536"),
        (3, "exit value=42"),
        (4, lines[10]),
        (5, lines[1]),
        (
            6,
            "child id=2 root=0000000000009000 ticks=62000 available=88",
        ),
        (8, lines[10]),
        (9, lines[7]),
        (11, "session commands=2 launches=2 held=6"),
    ] {
        let mut altered = lines;
        altered[index] = bad;
        assert!(judge(&altered, b"fr", 100, false).is_err());
    }
}
