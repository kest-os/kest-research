//! Run the same checks on supplied programs and on fixtures with known
//! stops and writable contents.
use super::{
    Expect, Failure, Guest, Image, Inspection, MEMORY_MIB, Scenario, Verified, observe, qemu,
};
use crate::Result;
use observe::Stop;
use observe::native::{File, Fixture};

const LIMIT: usize = 512 * 1024;

pub const SUPPLIED: &str = "run-native";

pub fn supplied(input: impl std::io::Read) -> Result<Scenario> {
    let file = super::read_file(input, LIMIT)?;
    File::parse(&file)?;
    Ok(scenario(SUPPLIED, file, Expect::Native(None)))
}

fn scenario(name: &str, file: Vec<u8>, expect: Expect) -> Scenario {
    let restart = matches!(expect, Expect::Native(Some(Fixture { restart: true, .. })));
    Scenario {
        purpose: qemu::Purpose::Native,
        expect,
        ..super::boot(
            name,
            if restart {
                Image::TestImage
            } else {
                Image::Kernel
            },
            file,
        )
    }
}

pub(super) fn file(
    code: &[u8],
    constants: &[u8],
    data: &[u8],
    writable: u32,
    stack: u32,
) -> Vec<u8> {
    let mut bytes = b"KEX2".to_vec();
    for value in [
        code.len() as u32,
        constants.len() as u32,
        data.len() as u32,
        writable,
        stack,
    ] {
        bytes.extend(value.to_le_bytes());
    }
    for segment in [code, constants, data] {
        bytes.extend(segment)
    }
    bytes
}

pub fn scenarios() -> Vec<Scenario> {
    let run = |name, bytes, stop, writes, restart| {
        scenario(
            name,
            bytes,
            Expect::Native(Some(Fixture {
                stop,
                writes,
                restart,
            })),
        )
    };
    // Jump into the second code page. Add a constant to initialised data,
    // store through the second leaf and push/pop the sum on the high stack.
    let mut code = vec![0x90; 4160];
    code[..5].copy_from_slice(b"\xe9\xfb\x0f\0\0");
    let tail = b"\x8b\x04\x25\x00\x30\0\0\
        \x03\x04\x25\0\x20\x08\0\
        \x89\x04\x25\xfc\xef\x2f\0\
        \x50\x58\xcd\x80";
    code[4096..4096 + tail.len()].copy_from_slice(tail);
    let mut constants = vec![0; LIMIT - 24 - code.len() - 1];
    constants[0] = 17;
    *constants.last_mut().unwrap() = 0xab;
    let full = file(&code, &constants, &[25], 637 * 4096, 2);
    let mut over = full.clone();
    over.push(0);
    let reject = |name, bytes, reasons| scenario(name, bytes, Expect::Reject(reasons));
    let small = |code: &[u8]| file(code, &[1], &[2], 8192, 1);
    let protection = |name, code: &[u8], address, rip, error| {
        run(
            name,
            small(code),
            Stop::PageFault {
                address,
                rip,
                error,
            },
            &[],
            false,
        )
    };
    // Increment a zero-fill word before the first tick, then loop
    // across a turn. A dirty replacement would return two.
    let counter = b"\x8b\x04\x25\0\x40\0\0\xff\xc0\
        \x89\x04\x25\0\x40\0\0\xb9\xa0\x25\x26\0\xff\xc9\x75\xfc\xcd\x80";
    vec![
        run(
            "native-full",
            full,
            Stop::Exit(42),
            &[(0x2feffc, 42), (0x3feff8, 42)],
            false,
        ),
        reject("native-bundle-over", over, &["module-size"]),
        reject(
            "native-pages-over",
            file(&[0x90], &[], &[], 766 * 4096 + 1, 1),
            &["program-size"],
        ),
        reject(
            "native-data-over",
            file(&[0x90], &[], &[1], 0, 1),
            &["program-size"],
        ),
        reject(
            "native-truncated",
            small(&[0x90])[..26].to_vec(),
            &["program-length"],
        ),
        protection(
            "native-read-only",
            b"\xc6\x04\x25\0\x20\0\0\x05",
            0x2000,
            0x1000,
            7,
        ),
        protection("native-no-execute", b"\xe9\xfb\x1f\0\0", 0x3000, 0x3000, 21),
        protection(
            "native-stack-guard",
            b"\x8b\x04\x25\xff\xdf\x3f\0",
            0x3fdfff,
            0x1000,
            4,
        ),
        run(
            "native-deadline",
            small(b"\x90\xeb\xfe"),
            Stop::Deadline,
            &[],
            false,
        ),
        run(
            "native-cancel",
            small(counter),
            Stop::Exit(1),
            &[(0x4000, 1)],
            true,
        ),
    ]
}

pub(super) fn run(
    guest: &Guest<'_>,
    layout: &observe::Layout,
    expected: Option<Fixture>,
    echo: impl FnMut(&str),
) -> std::result::Result<Verified, Failure> {
    let mut summary = None;
    let outcome = qemu::boot(guest, echo, |monitor, dump, records| {
        let bundle = guest.bundle.unwrap();
        let file = File::parse(bundle)?;
        let records: Vec<_> = records.iter().map(String::as_str).collect();
        let (memory, rest) = super::booted(&records, bundle)?;
        let attempts = if expected.is_some_and(|f| f.restart) {
            2
        } else {
            1
        };
        if rest.len() != 3 * attempts + 1 || rest.last() != Some(&"halt") {
            return Err("incomplete native records".into());
        }
        let mut roots = Vec::new();
        for launch in rest.as_chunks::<3>().0 {
            let (text, _) = launch[0]
                .strip_prefix("native root=")
                .and_then(|s| s.split_once(' '))
                .ok_or("missing native root")?;
            roots.push(super::root_address(text, MEMORY_MIB).ok_or("invalid native root")?);
        }
        let trace = std::fs::read_to_string(guest.trace())?;
        let (stop, frame) = file.trace(&trace, &roots, expected)?;
        let inspection = Inspection::Native {
            root: *roots.last().unwrap(),
            frame,
            expected,
        };
        let counts = layout.verify(dump, None, "halt", bundle, inspection, |address| {
            monitor.page(guest.name, address)
        })?;
        let (_, available) =
            super::memory_counts(memory, u64::from(MEMORY_MIB) * 256, &Ok(counts))?;
        let count = file.frames();
        let free = available
            .checked_sub(count as u64)
            .ok_or("insufficient native capacity")?;
        for (i, launch) in rest.as_chunks::<3>().0.iter().enumerate() {
            let root = roots[i];
            let result = if i + 1 == attempts {
                super::stop_record(stop)
            } else {
                "stopped reason=cancelled".into()
            };
            super::exactly(
                launch,
                &[
                    &format!("native root={root:016x} claimed={count} available={free}"),
                    &result,
                    &format!("reclaimed frames={count} available={available}"),
                ],
            )?;
        }
        summary = Some((
            records.len(),
            format!(
                "{}. {count} private frames reclaimed, 0 held.",
                super::stop_reason(stop)
            ),
        ));
        Ok(())
    })
    .map_err(|e| Failure {
        reason: e.to_string(),
        outcome: None,
    })?;
    if let (qemu::End::Halted, Some((n, text))) = (&outcome.end, summary)
        && n == outcome.records.len()
    {
        return Ok(Verified {
            summaries: vec![text],
            ..Verified::default()
        });
    }
    Err(Failure {
        reason: super::unverified(format!("native verification failed: {:?}", outcome.end)),
        outcome: Some(outcome),
    })
}
