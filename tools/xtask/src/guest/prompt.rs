use super::{
    End, Expect, Failure, Guest, Image, MEMORY_MIB, Scenario, Stop, Verified, boot, booted,
    memory_counts, observe, pattern, qemu, unverified,
};

pub use observe::prompt::Command;
use observe::prompt::READER;

pub(super) fn scenarios(
    data: &[u8],
    example: &[u8],
    rust: &[u8],
) -> impl IntoIterator<Item = Scenario> {
    let fixed = |name, commands| Scenario {
        expect: Expect::Prompt(commands),
        ..boot(name, Image::TestImage, data.to_vec())
    };
    let supplied = |name, bytes, expect| Scenario {
        purpose: qemu::Purpose::Session,
        expect,
        ..boot(name, Image::Kernel, bytes)
    };
    let session = |name, files: Vec<Command>, commands, stops| {
        supplied(
            name,
            bundle(&files).unwrap(),
            Expect::Session(commands, files, stops),
        )
    };
    let plain = |name, files: &[&[u8]], commands, stops| {
        let files = files
            .iter()
            .map(|file| Command {
                file: file.to_vec(),
                input: None,
                output: false,
            })
            .collect();
        session(name, files, commands, stops)
    };
    let reader = |input| Command {
        file: READER.to_vec(),
        input,
        output: false,
    };
    // Append one byte on handle 1. Only success reaches the chosen stop.
    // A denied launch of the same file must exit with the error.
    let writer = |output, byte, stop: &[u8; 2]| Command {
        file: [
            b"KEX1\x14\0\0\0\xbf\x01\0\0\0\xbe".as_slice(),
            &[byte],
            b"\0\0\0\xcd\x81\x85\xc0\x75\x02",
            stop,
            b"\xcd\x80",
        ]
        .concat(),
        input: None,
        output,
    };
    const EXIT: &[u8; 2] = b"\xcd\x80";
    let output_session = |name, stop, expected| {
        session(
            name,
            vec![
                writer(true, b'X', stop),
                writer(false, b'X', stop),
                writer(true, b'Y', EXIT),
            ],
            b"123",
            expected,
        )
    };
    const DENIED: Stop = Stop::Exit(u32::MAX);
    const READER_FAULT: Stop = Stop::Fault {
        vector: 6,
        rip: observe::USER_ENTRY + 27,
    };
    let relaunch = |name, length, stops| {
        session(
            name,
            vec![reader(Some(pattern(length))), reader(None)],
            b"12",
            stops,
        )
    };
    // The same final count makes both readers stop the same way. Change
    // the length and every shared byte so a stale grant cannot look fresh.
    let replace_input = |name, tail, stops| {
        let first = pattern(2 * observe::PAGE + tail);
        let second = first[..observe::PAGE + tail]
            .iter()
            .map(|byte| !byte)
            .collect();
        session(
            name,
            vec![reader(Some(first)), reader(Some(second)), reader(None)],
            b"123",
            stops,
        )
    };
    // Allow for KIN1 and its length so the last read takes 56 bytes
    // from the second page and one from the third.
    const INPUT_HEADER: usize = 8;
    let short_tail = pattern(2 * observe::PAGE + 1 - INPUT_HEADER);
    // Use distinct data for the full final block followed by EOF.
    let mut exact = pattern(observe::PAGE);
    exact.reverse();
    // Build the rejected sessions directly so they reach the kernel.
    const FULL_INPUT: usize = SESSION_BYTES - 2 * READER.len() - INPUT_HEADER;
    let oversized = [
        READER,
        b"KIN1",
        &((FULL_INPUT + 1) as u32).to_le_bytes(),
        &pattern(FULL_INPUT + 1),
        READER,
    ]
    .concat();
    // Keep the module at the limit but declare one more byte than remains.
    let remaining = SESSION_BYTES - READER.len() - INPUT_HEADER;
    let truncated = [
        READER,
        b"KIN1",
        &((remaining + 1) as u32).to_le_bytes(),
        &pattern(remaining),
    ]
    .concat();
    [
        plain(
            "program-session",
            &[example, rust],
            b"12",
            &[Stop::Exit(42), Stop::Exit(55)],
        ),
        plain(
            "program-session-reverse",
            &[example, rust],
            b"21",
            &[Stop::Exit(55), Stop::Exit(42)],
        ),
        plain(
            "program-session-repeat",
            &[example, rust, b"KEX1\x02\0\0\0\xcd\x80"],
            b"323",
            &[Stop::Exit(0), Stop::Exit(55), Stop::Exit(0)],
        ),
        plain(
            "program-session-recovery",
            &[
                b"KEX1\x02\0\0\0\x0f\x0b",
                b"KEX1\x02\0\0\0\xeb\xfe",
                example,
            ],
            b"123",
            &[
                Stop::Fault {
                    vector: 6,
                    rip: observe::USER_ENTRY,
                },
                Stop::Deadline,
                Stop::Exit(42),
            ],
        ),
        session(
            "program-session-output",
            vec![writer(true, b'X', EXIT), writer(false, b'X', EXIT)],
            b"12",
            &[Stop::Exit(0), Stop::Exit(1)],
        ),
        output_session(
            "program-session-output-exit",
            EXIT,
            &[Stop::Exit(0), Stop::Exit(1), Stop::Exit(0)],
        ),
        output_session(
            "program-session-output-fault",
            b"\x0f\x0b",
            &[
                Stop::Fault {
                    vector: 6,
                    rip: observe::USER_ENTRY + 16,
                },
                Stop::Exit(1),
                Stop::Exit(0),
            ],
        ),
        output_session(
            "program-session-output-deadline",
            b"\xeb\xfe",
            &[Stop::Deadline, Stop::Exit(1), Stop::Exit(0)],
        ),
        session(
            "program-session-output-full",
            [true, false]
                .map(|output| Command {
                    file: observe::prompt::FULL_WRITER.to_vec(),
                    input: None,
                    output,
                })
                .into(),
            b"12",
            &[Stop::Deadline, Stop::Deadline],
        ),
        session(
            "program-session-input",
            [pattern(129), vec![], vec![0xff; 64]]
                .map(|input| reader(Some(input)))
                .into(),
            b"312",
            &[Stop::Exit(0), Stop::Exit(1), Stop::Exit(0)],
        ),
        relaunch(
            "program-session-input-large",
            3 * observe::PAGE + 1,
            &[Stop::Exit(1), DENIED],
        ),
        relaunch(
            "program-session-input-limit",
            FULL_INPUT,
            &[Stop::Exit(42), DENIED],
        ),
        supplied(
            "program-session-input-limit-over",
            oversized,
            Expect::Reject(&["module-size"]),
        ),
        supplied(
            "program-session-input-limit-truncated",
            truncated,
            Expect::Reject(&["input-length"]),
        ),
        session(
            "program-session-input-boundaries",
            vec![reader(Some(short_tail)), reader(Some(exact))],
            b"12",
            &[Stop::Exit(57), Stop::Exit(0)],
        ),
        relaunch("program-session-input-exit", 61, &[Stop::Exit(61), DENIED]),
        relaunch("program-session-input-fault", 62, &[READER_FAULT, DENIED]),
        relaunch(
            "program-session-input-deadline",
            63,
            &[Stop::Deadline, DENIED],
        ),
        replace_input(
            "program-session-input-restart-exit",
            61,
            &[Stop::Exit(61), Stop::Exit(61), DENIED],
        ),
        replace_input(
            "program-session-input-restart-fault",
            62,
            &[READER_FAULT, READER_FAULT, DENIED],
        ),
        replace_input(
            "program-session-input-restart-deadline",
            63,
            &[Stop::Deadline, Stop::Deadline, DENIED],
        ),
        supplied(
            "program-session-input-truncated",
            [example, b"KIN1\x02\0\0\0x"].concat(),
            Expect::Reject(&["input-length"]),
        ),
        plain(
            "program-session-unknown",
            &[example, rust],
            b"31",
            &[Stop::Exit(42)],
        ),
        supplied(
            "program-session-truncated",
            [example, &rust[..rust.len() - 1]].concat(),
            Expect::Reject(&["program-length"]),
        ),
        fixed("program-prompt", *b"fr"),
        fixed("program-prompt-unknown", *b"?r"),
    ]
}

pub const SESSION_BYTES: usize = 4 * observe::PAGE;

pub fn bundle(commands: &[Command]) -> crate::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut snapshots = 0;
    for command in commands {
        if command.output {
            bytes.extend_from_slice(b"KOUT");
        }
        if let Some(input) = &command.input {
            bytes.extend_from_slice(b"KIN1");
            bytes.extend_from_slice(&u32::try_from(input.len())?.to_le_bytes());
            snapshots += input.len();
            bytes.extend_from_slice(input);
        }
        bytes.extend_from_slice(&command.file);
    }
    if bytes.len() - snapshots > observe::PAGE {
        return Err("the supplied programs and headers must fit together in 4096 bytes".into());
    }
    if bytes.len() > SESSION_BYTES {
        return Err(
            format!("the session including inputs must fit in {SESSION_BYTES} bytes").into(),
        );
    }
    Ok(bytes)
}

#[test]
fn snapshot_headers_and_bytes_count_towards_the_page_limit() {
    let mut commands = [None, Some(vec![])].map(|input| Command {
        file: b"KEX1\x02\0\0\0\xcd\x80".to_vec(),
        input,
        output: false,
    });
    let exact = b"KEX1\x02\0\0\0\xcd\x80KIN1\0\0\0\0KEX1\x02\0\0\0\xcd\x80";
    assert_eq!(bundle(&commands).unwrap(), exact);
    let remaining = observe::PAGE - exact.len();
    commands[1].input = Some(vec![42; remaining]);
    assert_eq!(bundle(&commands).unwrap().len(), observe::PAGE);
    for total in [4097, 8192, 12289, 16384] {
        commands[1].input = Some(vec![42; total - exact.len()]);
        assert_eq!(bundle(&commands).unwrap().len(), total);
    }
    commands[1].input = Some(vec![42; 16385 - exact.len()]);
    assert!(bundle(&commands).is_err());
    commands[1].input = Some(vec![42; 64]);
    commands[0].file.extend(vec![0; remaining]);
    assert_eq!(bundle(&commands).unwrap().len(), 4096 + 64);
    commands[0].output = true;
    assert!(bundle(&commands).is_err());
}

/// Show a live balance only if both counts agree.
pub fn remaining(before: u64, release: &str) -> Option<u64> {
    let (count, free) = release
        .strip_prefix("reclaimed frames=")?
        .split_once(" available=")?;
    let held = before.checked_sub(super::decimal(free)?)?;
    (super::REQUIRED.checked_sub(super::decimal(count)?)? == held).then_some(held)
}

pub fn run(
    guest: &Guest<'_>,
    layout: &observe::Layout,
    files: &[Command],
    expected: Option<&[Stop]>,
    show: impl Fn(&[u8]),
    mut respond: impl FnMut(&str) -> crate::Result<Option<u8>>,
) -> Result<Verified, Failure> {
    let bundle = guest.bundle.expect("prompt bundle");
    let native = (guest.purpose == qemu::Purpose::Session).then_some(files.len());
    let limit = native.unwrap_or(2);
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
        let (roots, results) = judge(rest, &commands, available, waiting, native)?;
        let trace = std::fs::read_to_string(guest.trace())?;
        let mut output = None;
        let inspection = if native.is_some() {
            let (inspection, launches) = observe::prompt::session(
                &trace,
                &roots,
                &commands,
                files,
                waiting,
                expected.is_some(),
            )?;
            let mut records = Vec::new();
            let mut stops = Vec::new();
            for launch in launches {
                if let Some(bytes) = &launch.output {
                    records.push(super::output_record(launch.root, bytes));
                }
                records.push(super::stop_record(launch.stop));
                stops.push(launch.stop);
                output = launch.output;
            }
            if records != results {
                return Err("command records disagree with QEMU".into());
            }
            if let Some(expected) = expected
                && ((!waiting && (commands.len() != limit || stops != expected))
                    || !expected.starts_with(&stops))
            {
                return Err(format!("expected {expected:?}, observed {stops:?}").into());
            }
            inspection
        } else {
            observe::prompt::verify(&trace, roots.as_slice().try_into().unwrap(), &commands)?
        };
        let counts = layout.verify(dump, None, "halt", bundle, inspection, |address| {
            monitor.page(guest.name, address)
        });
        memory_counts(memory, u64::from(MEMORY_MIB) * 256, &counts)?;
        // A timeout repeats the previous wait. An unknown choice has no launch.
        if (waiting || commands.len() == limit)
            && roots[commands.len()] != 0
            && let Some(bytes) = output
        {
            show(&bytes);
        }
        Ok(())
    };
    let outcome = qemu::boot_with_input(
        guest,
        |record, records, control| {
            // While waiting for input no program can reuse the previous
            // child's frames. Check them before delivering another byte.
            if !record.starts_with("prompt input ticks=") {
                respond(record)?;
                return Ok(None);
            }
            let sent = commands.borrow().len();
            if sent >= limit {
                return Err("extra input request".into());
            }
            if sent > 0 {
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
                .map(|()| {
                    let mut summaries = Vec::new();
                    if let Some(stops) = expected {
                        summaries.extend(stops.iter().copied().map(super::summary));
                    }
                    let end = if commands.borrow().len() < limit {
                        "Verified input timeout and full reclamation."
                    } else if limit == 2 {
                        "Verified two commands in one boot. All private frames reclaimed."
                    } else {
                        "Verified three commands in one boot. All private frames reclaimed."
                    };
                    summaries.push(end.into());
                    Verified {
                        summaries,
                        ..Verified::default()
                    }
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

fn judge<'a>(
    lines: &[&'a str],
    commands: &[u8],
    available: u64,
    waiting: bool,
    native: Option<usize>,
) -> crate::Result<(Vec<u64>, Vec<&'a str>)> {
    let limit = native.unwrap_or(2);
    if commands.len() > limit || (waiting && commands.len() == limit) {
        return Err("extra command or wait".into());
    }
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
    let mut roots = vec![0; limit + 1];
    roots[0] = root(address)?;
    let mut results = Vec::new();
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
    let root_from_prompt = roots[0];
    for (byte, slot) in commands.iter().copied().zip(&mut roots[1..]) {
        charge(
            next()?
                .strip_prefix("prompt input ticks=")
                .ok_or("missing input request")?,
        )?;
        let (id, stop) = match (native, byte) {
            (None, b'f') => (1, Some("program fault vector=6")),
            (None, b'r') => (2, Some("exit value=42")),
            (Some(n), b'1'..=b'3') if usize::from(byte - b'0') <= n => (byte - b'0', None),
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
        let mut result = next()?;
        if native.is_some() && result.starts_with("output ") {
            results.push(result);
            result = next()?;
        }
        if let Some(stop) = stop {
            super::exactly(&[result], &[stop])?;
        }
        results.push(result);
        super::exactly(
            &[next()?],
            &[&format!("reclaimed frames=6 available={single}")],
        )?;
    }
    let end = if commands.len() < limit {
        charge(
            next()?
                .strip_prefix("prompt input ticks=")
                .ok_or("missing final wait")?,
        )?;
        if waiting {
            super::exactly(&records.collect::<Vec<_>>(), &[])?;
            return Ok((roots, results));
        }
        "session stopped reason=input-timeout"
    } else {
        "exit value=0"
    };
    super::exactly(
        &[next()?, next()?, next()?],
        &[
            end,
            &format!("reclaimed frames=6 available={available}"),
            &format!(
                "session commands={} launches={} held=0",
                commands.len(),
                roots[1..].iter().filter(|&&address| address != 0).count()
            ),
        ],
    )?;
    if native.is_none() {
        super::exactly(&[next()?], &["test check program-prompt ok"])?;
    }
    super::exactly(&records.collect::<Vec<_>>(), &["halt"])?;
    Ok((roots, results))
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
        judge(&lines, b"fr", 100, false, None).unwrap().0,
        [0x9000, 0xf000, 0xf000]
    );
    assert_eq!(
        judge(&lines[..6], b"f", 100, true, None).unwrap().0,
        [0x9000, 0xf000, 0]
    );
    assert!(judge(&lines[..7], b"f", 100, true, None).is_err());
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
        assert!(judge(&altered, b"fr", 100, false, None).is_err());
    }
}
