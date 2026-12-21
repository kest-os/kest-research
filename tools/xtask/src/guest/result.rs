//! A boot is a fresh session. Keep all results private until the runner
//! has checked the entire trace, final records, mappings and pool.
mod fixture;
pub mod tinycc;

use super::{
    Expect, Failure, Guest, Image, Inspection, MEMORY_MIB, Scenario, Verified, native, observe,
    qemu,
};
use crate::Result;
use observe::{Stop, result::Launch};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Case {
    Compile(&'static [tinycc::Input]),
    Retry,
    Maximum,
    Unfinished,
    Mismatch,
    Failed,
    Deadline,
    Fault,
    Short,
    Corrupt,
    Lost,
    Partial,
}

impl Case {
    fn attempts(self) -> u8 {
        match self {
            Self::Compile(inputs) => inputs.len() as u8,
            Self::Retry => 2,
            _ => 1,
        }
    }
    fn size(self) -> usize {
        if self == Self::Maximum { 4096 } else { 676 }
    }
    fn limit(self, id: u8) -> u16 {
        if self == Self::Retry && id == 1 {
            675
        } else {
            self.size() as u16
        }
    }
    fn diagnostics(self, id: u8) -> bool {
        id == 1
    }
    fn appends(self) -> u32 {
        if self == Self::Retry { 65 } else { 1 }
    }
}

pub(super) fn scenarios() -> Vec<Scenario> {
    use Case::*;
    let mut cases = Vec::new();
    for (name, case) in [
        ("result-retry", Retry),
        ("result-maximum", Maximum),
        ("result-unfinished", Unfinished),
        ("result-mismatch", Mismatch),
        ("result-failed", Failed),
        ("result-deadline", Deadline),
        ("result-fault", Fault),
        ("result-short", Short),
        ("result-corrupt", Corrupt),
        ("result-lost", Lost),
        ("result-partial", Partial),
    ] {
        cases.push(Scenario {
            purpose: qemu::Purpose::Result,
            expect: Expect::Result(case),
            ..super::boot(name, Image::Kernel, fixture::bundle(case))
        });
    }
    let mut bad = fixture::bundle(Retry);
    bad[8] = 3;
    cases.push(Scenario {
        purpose: qemu::Purpose::Result,
        expect: Expect::Reject(&["program-format"]),
        ..super::boot("result-extra-attempt", Image::Kernel, bad)
    });
    cases
}

fn address(line: &str, key: &str) -> Result<u64> {
    line.split_whitespace()
        .find_map(|s| s.strip_prefix(key))
        .and_then(|text| super::root_address(text, MEMORY_MIB))
        .ok_or_else(|| format!("invalid {key} in {line}").into())
}

const DENIED: u64 = u64::MAX;

struct Production {
    stop: Stop,
    frame: observe::EntryFrame,
    accepted: usize,
    eligible: bool,
    diagnostics: String,
}

fn produce(
    mut run: Launch<'_, '_>,
    case: Case,
    id: u8,
    code: &[u8],
    object: &[u8],
) -> Result<Production> {
    let tag = u64::from(id) << 32;
    run.read(0, &[id])?;
    run.call(12, (tag - (1 << 32)) | (1 << 16), DENIED)?;
    run.call((1 << 32) | 12, tag, DENIED)?;
    let granted = case.diagnostics(id);
    for n in 0..case.appends() {
        run.call(
            1,
            33,
            if !granted {
                1
            } else if n >= 64 {
                2
            } else {
                0
            },
        )?;
    }
    let diagnostics = if granted {
        format!(
            " truncated={} hex={}",
            u8::from(case.appends() > 64),
            "21".repeat(case.appends().min(64) as usize)
        )
    } else {
        String::new()
    };
    let full = case == Case::Retry && id == 1;
    let accepted = if full {
        640
    } else if case == Case::Short {
        675
    } else {
        case.size()
    };
    let mut written = 0;
    for chunk in object.chunks(64) {
        let arg = tag | ((chunk.len() as u64) << 16) | written as u64;
        let overflow = written + chunk.len() > usize::from(case.limit(id));
        run.write(arg, chunk, if overflow { 2 } else { 0 })?;
        if !overflow {
            written += chunk.len()
        }
    }
    if written != accepted {
        return Err("wrong accepted length".into());
    }
    if case != Case::Unfinished {
        let total = tag | (object.len() - usize::from(case == Case::Mismatch)) as u64;
        run.call(
            13,
            total,
            if full {
                DENIED
            } else if case == Case::Mismatch {
                5
            } else {
                0
            },
        )?;
        run.call(13, total, DENIED)?;
        run.call(12, total, DENIED)?;
    }
    let stop = match case {
        Case::Deadline => Stop::Deadline,
        Case::Fault => fault(code),
        Case::Failed => Stop::Exit(1),
        _ => Stop::Exit(0),
    };
    let eligible =
        stop == Stop::Exit(0) && !full && !matches!(case, Case::Unfinished | Case::Mismatch);
    Ok(Production {
        stop,
        frame: run.stop(stop)?,
        accepted,
        eligible,
        diagnostics,
    })
}

fn fault(code: &[u8]) -> Stop {
    Stop::Fault {
        vector: 6,
        rip: observe::USER_ENTRY + code.len() as u64 - 2,
    }
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Withheld,
    InspectorFailed,
    Incomplete,
    Invalid,
    Valid,
}

// Publication requires the actual returned bytes and an observed EOF.
// The selected fixture has one exact target, layout, symbol and body.
fn validate(stop: Stop, eof: bool, bytes: &[u8], size: usize) -> Verdict {
    if stop != Stop::Exit(0) {
        return Verdict::InspectorFailed;
    }
    if !eof {
        return Verdict::Incomplete;
    }
    // Check the actual header and final section extent before matching
    // every section, string, symbol and instruction to the chosen input.
    if bytes.len() != size
        || &bytes[..7] != b"\x7fELF\x02\x01\x01"
        || &bytes[16..20] != b"\x01\0\x3e\0"
        || u64::from_le_bytes(bytes[40..48].try_into().unwrap()) != (size - 320) as u64
        || &bytes[58..64] != b"\x40\0\x05\0\x04\0"
        || bytes != fixture::reference(size)
    {
        return Verdict::Invalid;
    }
    Verdict::Valid
}

struct Pending {
    id: u8,
    production: Production,
    inspection: Option<Stop>,
    verdict: Verdict,
    bytes: Vec<u8>,
}

fn inspect(
    mut run: Launch<'_, '_>,
    case: Case,
    code: &[u8],
    object: &[u8],
    pending: &mut Pending,
) -> Result<observe::EntryFrame> {
    run.call(1, 0, 1)?;
    run.call(12, 0, DENIED)?;
    let partial = matches!(case, Case::Partial | Case::Lost);
    for chunk in object.chunks(64) {
        let data = run.read(pending.bytes.len(), chunk)?;
        pending.bytes.extend(&data[..chunk.len()]);
        if partial {
            break;
        }
    }
    if !partial {
        run.read(pending.bytes.len(), &[])?;
    }
    let stop = match case {
        Case::Lost => fault(code),
        Case::Short => Stop::Exit(1),
        _ => Stop::Exit(0),
    };
    let frame = run.stop(stop)?;
    pending.inspection = Some(stop);
    pending.verdict = validate(stop, !partial, &pending.bytes, case.size());
    Ok(frame)
}

#[derive(Default)]
struct Progress {
    previous: String,
    producer: String,
    stage: &'static str,
}

fn verify(
    bundle: &[u8],
    mut trace: &str,
    mut records: &[&str],
    case: Case,
    available: u64,
    progress: &mut Progress,
) -> Result<(Inspection, Vec<Pending>)> {
    let split = bundle.len() - u32::from_le_bytes(bundle[4..8].try_into()?) as usize;
    let reader = match case {
        Case::Compile(inputs) => 9 + inputs.len() * (4 + tinycc::SOURCE.len()),
        _ => 9 + 5 * usize::from(case.attempts()),
    };
    let producer = &bundle[split..];
    let count = observe::native::File::parse(producer)?.frames();
    let code_len = u32::from_le_bytes(producer[4..8].try_into()?) as usize;
    let (code, constants) = producer[24..].split_at(code_len);

    if case == Case::Maximum && (count != 773 || bundle.len() != 512 * 1024) {
        return Err("incomplete maximum launch".into());
    }
    let mut last = None;
    let mut results = Vec::new();
    let held = available.checked_sub(1).ok_or("missing slot capacity")?;
    let free = held
        .checked_sub(count as u64)
        .ok_or("missing launch capacity")?;
    for id in 1..=case.attempts() {
        progress.producer = format!("Attempt {id}.");
        progress.stage = "launch unconfirmed, handoff unknown";
        let (launch, rest) = records
            .split_at_checked(5)
            .ok_or("incomplete producer records")?;
        let slot = address(launch[0], "slot=")?;
        let root = address(launch[1], "root=")?;
        if root == slot {
            return Err("slot aliases producer root".into());
        }
        let run = Launch::start(&mut trace, root, code, Some(u64::from(id) << 32))?;
        let mut bytes = Vec::with_capacity(case.size());
        let production = match case {
            Case::Compile(inputs) => {
                tinycc::produce(run, inputs[usize::from(id - 1)], id, &mut bytes)?
            }
            _ => produce(
                run,
                case,
                id,
                code,
                &constants[..case.size() - usize::from(case == Case::Short)],
            )?,
        };
        super::exactly(
            launch,
            &[
                &format!("attempt id={id} slot={slot:016x}"),
                &format!("native root={root:016x} claimed={count} available={free}"),
                &super::stop_record(production.stop),
                &format!("reclaimed frames={count} available={held}"),
                &format!(
                    "result id={id} accepted={} eligible={}{}",
                    production.accepted,
                    u8::from(production.eligible),
                    production.diagnostics
                ),
            ],
        )?;
        progress.producer = format!(
            "Attempt {id}. Producer {:?}, accepted {}{}. Producer reclaimed.",
            production.stop, production.accepted, production.diagnostics
        );
        last = Some(Inspection::Result {
            root,
            slot,
            file: split..bundle.len(),
            frame: production.frame,
        });
        let mut pending = Pending {
            id,
            production,
            inspection: None,
            verdict: Verdict::Withheld,
            bytes,
        };
        records = rest;
        if pending.production.eligible {
            progress.stage = "producer retired, handoff unknown";
            let line = records.first().ok_or("missing inspection")?;
            let root = address(line, "root=")?;
            if slot == root {
                return Err("slot aliases inspector root".into());
            }
            super::exactly(
                &[line],
                &[&format!(
                    "inspect id={id} root={root:016x} available={}",
                    held - 6
                )],
            )?;
            let code = &bundle[reader + 8..split];
            let run = Launch::start(&mut trace, root, code, None)?;
            progress.stage = "handed off, inspection unknown";
            let frame = match case {
                Case::Compile(_) => tinycc::inspect(run, &mut pending)?,
                _ => inspect(
                    run,
                    case,
                    code,
                    &constants[..pending.production.accepted],
                    &mut pending,
                )?,
            };
            last = Some(Inspection::Result {
                root,
                slot,
                file: reader..split,
                frame,
            });
            let (inspection, rest) = records
                .split_at_checked(3)
                .ok_or("incomplete inspector records")?;
            super::exactly(
                &inspection[1..],
                &[
                    &super::stop_record(pending.inspection.unwrap()),
                    &format!("reclaimed frames=6 available={held}"),
                ],
            )?;
            progress.producer.push_str(&format!(
                " Handed off. Inspector {stop:?} reclaimed.",
                stop = pending.inspection.unwrap()
            ));
            progress.stage = "slot retirement unknown";
            records = rest;
        } else {
            progress.stage = "no handoff, slot retirement unknown";
        }
        let (retired, rest) = records.split_first().ok_or("missing result retirement")?;
        super::exactly(
            &[retired],
            &[&format!("retired id={id} available={available}")],
        )?;
        records = rest;
        progress.previous.push_str(&format!(
            " {} {} Slot retirement reported.",
            progress.producer,
            if pending.production.eligible {
                ""
            } else {
                "No handoff."
            }
        ));
        progress.producer.clear();
        progress.stage = "final pool unconfirmed";
        results.push(pending);
    }
    super::exactly(records, &["halt"])?;
    observe::result::ended(trace)?;
    Ok((last.unwrap(), results))
}

// The only transition that makes a result available consumes the proof
// for this boot. A late record or a lost final acknowledgement invalidates it.
struct Proof {
    records: usize,
    attempts: Vec<Pending>,
}

struct Published {
    summary: String,
    object: Option<Box<[u8]>>,
}

impl Proof {
    fn publish(self, end: &qemu::End, records: usize) -> Option<Vec<Published>> {
        if self.records != records || !matches!(end, qemu::End::Halted) {
            return None;
        }
        Some(self.attempts.into_iter().map(Pending::release).collect())
    }
}

impl Pending {
    fn release(self) -> Published {
        let production = self.production;
        let handoff = match self.inspection {
            Some(stop) => format!("Handed off. Inspector {}.", super::stop_record(stop)),
            None => "No handoff.".into(),
        };
        let status = match self.verdict {
            Verdict::InspectorFailed => "Inspector failed. ",
            Verdict::Incomplete => "Incomplete read. ",
            Verdict::Invalid => "Object mismatch. ",
            _ => "",
        };
        let summary = format!(
            "Attempt {}. Producer {}, accepted {}{}. {handoff} {status}All private frames reclaimed.",
            self.id,
            super::stop_record(production.stop),
            production.accepted,
            production.diagnostics
        );
        let object = (self.verdict == Verdict::Valid).then(|| self.bytes.into_boxed_slice());
        Published { summary, object }
    }
}

// Drop observations on either side of delivery in the same real boot.
// The inspector in this scenario makes three calls and then faults.
fn check_loss(bundle: &[u8], trace: &str, records: &[&str], available: u64) -> Result<()> {
    let events: Vec<_> = observe::user_events(trace).collect();
    let inspector = events
        .last_chunk::<4>()
        .ok_or("missing inspector evidence")?;
    let check = |trace: &str, records: &[&str], stage: &str| -> Result<()> {
        let mut progress = Progress::default();
        if verify(bundle, trace, records, Case::Lost, available, &mut progress).is_ok()
            || progress.stage != stage
        {
            return Err(format!("incorrect loss observation at {stage}").into());
        }
        Ok(())
    };
    let unknown = "producer retired, handoff unknown";
    check(&trace[..inspector[0]], records, unknown)?;
    check(
        &trace[..inspector[3]],
        records,
        "handed off, inspection unknown",
    )?;
    check(trace, &records[..8], "slot retirement unknown")?;
    let mut stale = records.to_vec();
    let wrong = records[5].replace("id=1", "id=2");
    stale[5] = &wrong;
    check(trace, &stale, unknown)
}

fn evidence(
    guest: &Guest<'_>,
    case: Case,
    records: &[String],
    progress: &mut Progress,
) -> Result<(observe::Counts, Inspection, Vec<Pending>)> {
    let bundle = guest.bundle.unwrap();
    let lines: Vec<_> = records.iter().map(String::as_str).collect();
    let (memory, rest) = super::booted(&lines, bundle)?;
    let (reported, available) = super::parse_memory(memory, u64::from(MEMORY_MIB) * 256)?;
    let trace = std::fs::read_to_string(guest.trace())?;
    let (inspection, results) = verify(bundle, &trace, rest, case, available, progress)?;
    if case == Case::Lost {
        check_loss(bundle, &trace, rest, available)?
    }
    Ok((reported, inspection, results))
}

pub(super) fn run(
    guest: &Guest<'_>,
    layout: &observe::Layout,
    case: Case,
    echo: impl FnMut(&str),
) -> std::result::Result<Verified, Failure> {
    let mut verified = Verified::default();
    for result in session(guest, layout, case, echo)? {
        let size = result.object.as_ref().map_or(0, |o| o.len());
        verified
            .summaries
            .push(format!("{} Published {size} bytes.", result.summary));
    }
    Ok(verified)
}

fn session(
    guest: &Guest<'_>,
    layout: &observe::Layout,
    case: Case,
    echo: impl FnMut(&str),
) -> std::result::Result<Vec<Published>, Failure> {
    let mut proof = None;
    let mut progress = Progress::default();
    let outcome = qemu::boot(guest, echo, |monitor, dump, raw| {
        let bundle = guest.bundle.unwrap();
        let (reported, inspection, results) = evidence(guest, case, raw, &mut progress)?;
        let counts = layout.verify(dump, None, "halt", bundle, inspection, |address| {
            monitor.page(guest.name, address)
        })?;
        if counts != reported {
            return Err("result memory counts disagree with loader map".into());
        }
        for item in &results {
            let expected = match case {
                Case::Retry if item.id == 2 => Verdict::Valid,
                Case::Maximum => Verdict::Valid,
                Case::Compile(inputs)
                    if inputs[usize::from(item.id - 1)] == tinycc::Input::Valid =>
                {
                    Verdict::Valid
                }
                Case::Lost | Case::Short => Verdict::InspectorFailed,
                Case::Partial => Verdict::Incomplete,
                Case::Corrupt => Verdict::Invalid,
                _ => Verdict::Withheld,
            };
            if item.verdict != expected {
                return Err(format!("unexpected verdict {:?}", item.verdict).into());
            }
        }
        progress.stage = "pool restored, final acknowledgement unknown";
        proof = Some(Proof {
            records: raw.len(),
            attempts: results,
        });
        Ok(())
    })
    .map_err(|e| Failure {
        reason: e.to_string(),
        outcome: None,
    })?;
    if let Some(results) = proof.and_then(|p| p.publish(&outcome.end, outcome.records.len())) {
        return Ok(results);
    }
    if progress.previous.is_empty() && progress.producer.is_empty() {
        // A timeout may bypass the halt callback. Recover only the proven
        // prefix for the failure report. This path cannot publish or retry.
        progress.stage = "launch and handoff unknown";
        let _ = evidence(guest, case, &outcome.records, &mut progress);
    }
    Err(Failure {
        reason: format!(
            "{} {} {}. Unconfirmed frames may remain charged. Publication withheld. {:?}",
            progress.previous, progress.producer, progress.stage, outcome.end
        ),
        outcome: Some(outcome),
    })
}

#[test]
fn even_a_clean_inspector_cannot_publish_an_incomplete_or_different_object() {
    let mut data = fixture::reference(676);
    let check = |bytes: &[u8]| validate(Stop::Exit(0), true, bytes, 676);
    assert_eq!(check(&data), Verdict::Valid);
    assert_eq!(
        validate(Stop::Exit(0), false, &data, 676),
        Verdict::Incomplete
    );
    assert_eq!(
        validate(Stop::Exit(1), true, &data, 676),
        Verdict::InspectorFailed
    );
    for i in 0..data.len() {
        assert_eq!(check(&data[..i]), Verdict::Invalid);
        data[i] ^= 1;
        assert_eq!(check(&data), Verdict::Invalid);
        data[i] ^= 1;
    }
    data.push(0);
    assert_eq!(check(&data), Verdict::Invalid);
}

#[test]
fn publication_requires_final_acknowledgement_and_survives_later_loss() {
    let proof = || Proof {
        records: 14,
        attempts: vec![Pending {
            id: 1,
            production: Production {
                stop: Stop::Exit(0),
                frame: observe::EntryFrame {
                    error: None,
                    rip: 0,
                    rsp: 0,
                    rflags: 0,
                },
                accepted: 676,
                eligible: true,
                diagnostics: String::new(),
            },
            inspection: Some(Stop::Exit(0)),
            verdict: Verdict::Valid,
            bytes: fixture::reference(676),
        }],
    };
    let lost = qemu::End::Failed("lost observation".into());
    for n in 0..=15 {
        assert!(proof().publish(&lost, n).is_none());
        assert_eq!(proof().publish(&qemu::End::Halted, n).is_some(), n == 14);
    }
    let result = proof().publish(&qemu::End::Halted, 14).unwrap();
    assert!(proof().publish(&lost, 14).is_none());
    assert_eq!(
        result[0].object.as_deref().unwrap(),
        fixture::reference(676)
    );
}
