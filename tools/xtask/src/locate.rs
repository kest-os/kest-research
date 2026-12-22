//! Locate a saved instruction in the image that reported it.
use crate::{Result, build, elf, observe};
use std::ops::Range;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::Command;
use std::{env, fs};

pub fn run(log: &Path, image: &Path) -> Result<String> {
    let log = fs::read(log)?;
    let (expected, rip) = report(&log)?;
    let bytes = fs::read(image)?;
    let (actual, note) = build::build_note(&bytes)?;
    if expected != actual {
        return Err(format!("build ID mismatch (report {expected}, image {actual})").into());
    }
    observe::Layout::read(&bytes)?;
    let segments = elf::segments(&bytes)?;
    // The linker places the note the reporter reads first in constants.
    if !segments[1].bytes.starts_with(note) {
        return Err("build ID outside its linked location".into());
    }
    let code = observe::IMAGE..observe::IMAGE + segments[0].bytes.len() as u64;
    if !code.contains(&rip) {
        return Err(format!("saved address {rip:016x} is outside the image's code").into());
    }

    // A concurrent build can replace the published image. Give both tools
    // exactly the bytes whose ID we checked.
    let scratch = env::temp_dir().join(format!("kest-locate-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    let copy = scratch.join("image.elf");
    let result = fs::write(&copy, bytes)
        .map_err(Into::into)
        .and_then(|()| resolve(&copy, code, rip));
    fs::remove_dir_all(scratch)?;
    result
}

fn output(command: &mut Command) -> Result<String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .env("DEBUGINFOD_URLS", "")
        .output()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    if !output.status.success() {
        return Err(format!("{program} ended with {}", output.status).into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn resolve(image: &Path, code: Range<u64>, rip: u64) -> Result<String> {
    let lookup = |addresses: &[String]| -> Result<String> {
        let rows = output(
            Command::new("addr2line")
                .arg("-e")
                .arg(image)
                .arg("-a")
                .args(addresses),
        )?;
        Ok(reply(&rows, addresses)?.to_owned())
    };
    let saved = format!("{rip:#x}");
    let mut line = lookup(std::slice::from_ref(&saved))?;
    if line.ends_with(":?") {
        // Older addr2line can miss naked assembly until it has read the
        // line table for a Rust range in the same compilation unit.
        let ranges = output(Command::new("readelf").args(["-wN", "-wr"]).arg(image))?;
        let mut addresses = range_starts(&ranges, code);
        if !addresses.is_empty() {
            addresses.push(saved);
            line = lookup(&addresses)?;
        }
    }
    Ok(source(&line)?.to_owned())
}

fn range_starts(ranges: &str, code: Range<u64>) -> Vec<String> {
    ranges
        .lines()
        .filter_map(|line| {
            let mut words = line.split_ascii_whitespace();
            let start = u64::from_str_radix(words.next()?, 16).ok()?;
            let len = u64::from_str_radix(words.next()?, 16).ok()?;
            (code.contains(&start) && len > 0 && len <= code.end - start)
                .then(|| format!("{start:#x}"))
        })
        .collect()
}

/// Only the last pair describes the requested instruction.
fn reply<'a>(output: &'a str, addresses: &[String]) -> Result<&'a str> {
    let mut lines = output.lines();
    let mut last = None;
    for address in addresses {
        if lines.next() != Some(address) {
            return Err("unexpected address from addr2line".into());
        }
        last = lines.next();
    }
    if lines.next().is_some() {
        return Err("extra output from addr2line".into());
    }
    last.ok_or_else(|| "missing output from addr2line".into())
}

fn report(log: &[u8]) -> Result<(&str, u64)> {
    // Firmware and a record interrupted by the fault may contain arbitrary bytes.
    let mut reports = log
        .split(|&b| b == b'\n')
        .filter_map(|line| line.strip_prefix(b"kest: fatal "));
    let raw = reports.next().ok_or("no fatal report")?;
    if reports.next().is_some() {
        return Err("multiple fatal reports".into());
    }
    let bad = "malformed fatal report";
    let record = std::str::from_utf8(raw.strip_suffix(b"\r").unwrap_or(raw))?;
    let (id, rest) = record
        .strip_prefix("build=")
        .and_then(|s| s.split_once(" phase="))
        .ok_or(bad)?;
    let (phase, detail) = rest.split_once(' ').ok_or(bad)?;
    let hex = |text: &str| {
        text.len() == 16
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    };
    if !hex(id) || !matches!(phase, "entry" | "handoff" | "ready") {
        return Err(bad.into());
    }
    let mut saved = detail.split(' ').filter_map(|s| s.strip_prefix("rip="));
    let rip = saved
        .next()
        .ok_or("fatal report has no saved instruction address")?;
    // The CPU saves no usable address for a double fault or machine check.
    let vector = detail
        .strip_prefix("exception vector=")
        .and_then(|rest| rest.split(' ').next())
        .and_then(decimal)
        .filter(|vector| *vector < 32 && !matches!(vector, 8 | 18));
    let complete = vector != Some(14) || detail.contains(" error=") && detail.contains(" cr2=");
    if vector.is_none() || !complete || !hex(rip) || saved.next().is_some() {
        return Err(bad.into());
    }
    Ok((id, u64::from_str_radix(rip, 16)?))
}

/// A number without leading zeroes.
fn decimal(text: &str) -> Option<u64> {
    let canonical = text == "0" || !text.starts_with('0');
    (canonical && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn source(output: &str) -> Result<&str> {
    let unknown = "no source line for the saved instruction";
    let line = output.strip_suffix('\n').unwrap_or(output);
    let line = match line.split_once(" (discriminator ") {
        Some((site, suffix)) => {
            suffix.strip_suffix(')').and_then(decimal).ok_or(unknown)?;
            site
        }
        None => line,
    };
    let site = line.strip_prefix("/kest/").unwrap_or(line);
    let (file, number) = site.rsplit_once(':').ok_or(unknown)?;
    if file.is_empty()
        || file == "??"
        || file.contains(char::is_control)
        || !matches!(decimal(number), Some(1..))
    {
        return Err(unknown.into());
    }
    Ok(site)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef";
    const FATAL: &str =
        "kest: fatal build=0123456789abcdef phase=ready exception vector=6 rip=ffffffff80000100";

    #[test]
    fn only_nonempty_debug_ranges_inside_code_are_queried() {
        let ranges = "  Address          Length
            0000000000000000 0000000000000012
            ffffffff80000000 0000000000000002
            ffffffff80000002 0000000000000000
            ffffffff80000003 0000000000000005
            ffffffff80000007 0000000000000002
            ffffffff80000008 0000000000000001
            ffffffff80000004 ffffffffffffffff
            ffffffff80000005 not-a-length
            0000000000000000 0000000000000000";
        assert_eq!(
            range_starts(ranges, observe::IMAGE..observe::IMAGE + 8),
            ["0xffffffff80000000", "0xffffffff80000003"]
        );
    }

    #[test]
    fn only_the_saved_address_can_supply_a_source_line() {
        let addresses = ["0x1010".into(), "0x1000".into()];
        let rows = "0x1010\nother.rs:12\n0x1000\nfaults.rs:17\n";
        assert_eq!(reply(rows, &addresses).unwrap(), "faults.rs:17");
        for wrong in [
            "0x1010\nother.rs:12\n",
            "0x1010\nother.rs:12\n0x1001\nfaults.rs:17\n",
            "0x1000\nfaults.rs:17\n0x1010\nother.rs:12\n",
            "0x1010\nother.rs:12\n0x1000\n",
            "0x1010\nother.rs:12\n0x1000\nfaults.rs:17\nextra.rs:32\n",
        ] {
            assert!(reply(wrong, &addresses).is_err(), "accepted {wrong}");
        }
        let unknown = "0x1010\nother.rs:12\n0x1000\nfile-cgu.5:?\n";
        assert!(source(reply(unknown, &addresses).unwrap()).is_err());
    }

    #[test]
    fn only_the_fatal_record_supplies_the_build_and_instruction() {
        for phase in ["entry", "handoff", "ready"] {
            let mut log =
                b"\xff\nkest: test fault x expects exception vector=6 rip=0000000000000001\r\n"
                    .to_vec();
            log.extend_from_slice(FATAL.replace("ready", phase).as_bytes());
            log.extend_from_slice(b"\r\n");
            assert_eq!(report(&log).unwrap(), (ID, 0xffff_ffff_8000_0100));
        }
        let page = FATAL.replace("vector=6", "vector=14") + " error=00000003 cr2=ffffffff80000000";
        assert_eq!(
            report(page.as_bytes()).unwrap(),
            (ID, 0xffff_ffff_8000_0100)
        );
    }

    #[test]
    fn missing_ambiguous_or_damaged_reports_have_no_location() {
        for log in [
            "kest: halt".to_string(),
            format!("other {FATAL}"),
            format!("{FATAL}\n{FATAL}"),
            format!("kest: fatal truncated\n{FATAL}"),
            format!("{FATAL} rip=ffffffff80000101"),
            FATAL.replace(ID, "123456789abcdef"),
            FATAL.replace(ID, "0123456789ABCDEF"),
            FATAL.replace("ready", "boot"),
            FATAL.replace("vector=6", "vector=8"),
            FATAL.replace("vector=6", "vector=14"),
            FATAL.replace("vector=6", "vector=18"),
            FATAL.replace("rip=", "cr2="),
            FATAL.replace("ffffffff", "FFFFFFFF"),
            FATAL.replace(
                "exception vector=6 rip=ffffffff80000100",
                "panic at file.rs:9:1",
            ),
            FATAL.replace("6 rip=ffffffff80000100", "8 error=00000000"),
        ] {
            assert!(report(log.as_bytes()).is_err(), "accepted {log}");
        }
    }

    #[test]
    fn the_location_requires_a_known_file_and_positive_line() {
        assert_eq!(
            source("/kest/kernel/src/main.rs:7\n").unwrap(),
            "kernel/src/main.rs:7"
        );
        assert_eq!(
            source("file.rs:42 (discriminator 3)\n").unwrap(),
            "file.rs:42"
        );
        for output in [
            "",
            "??:0",
            "??:9",
            "file.rs:?",
            "file.rs:0",
            ":1",
            "x:1\ny:2",
            "x:1 (discriminator 3)\ny:2",
            "file.rs:+1",
        ] {
            assert!(source(output).is_err(), "accepted {output}");
        }
    }
}
