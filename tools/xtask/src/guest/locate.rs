//! Locate a saved instruction in the image that reported it.
use super::{is_fatal_detail, is_hex};
use crate::{Result, build, observe};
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
    let (_, [code, constants, _]) = observe::Layout::segments(&bytes)?;
    // The linker places the note the reporter reads first in constants.
    if !constants.starts_with(note) {
        return Err("build ID outside its linked location".into());
    }
    if !(observe::IMAGE..observe::IMAGE + code.len() as u64).contains(&rip) {
        return Err(format!("saved address {rip:016x} is outside the image's code").into());
    }

    // A concurrent build can replace the published image. Give addr2line
    // exactly the bytes whose ID we checked.
    let scratch = env::temp_dir().join(format!("kest-locate-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    let copy = scratch.join("image.elf");
    let result = fs::write(&copy, bytes).and_then(|()| {
        Command::new("addr2line")
            .env("DEBUGINFOD_URLS", "")
            .arg("-e")
            .arg(&copy)
            .arg(format!("0x{rip:016x}"))
            .output()
    });
    fs::remove_dir_all(scratch)?;
    let output = result.map_err(|error| format!("cannot run addr2line: {error}"))?;
    if !output.status.success() {
        return Err(format!("addr2line ended with {}", output.status).into());
    }
    Ok(source(std::str::from_utf8(&output.stdout)?)?.to_owned())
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
    if !is_hex(id, 16)
        || !matches!(phase, "entry" | "handoff" | "ready")
        || !is_fatal_detail(detail)
    {
        return Err(bad.into());
    }
    let rip = detail
        .split(' ')
        .find_map(|s| s.strip_prefix("rip="))
        .ok_or("fatal report has no saved instruction address")?;
    Ok((id, u64::from_str_radix(rip, 16)?))
}

fn source(output: &str) -> Result<&str> {
    let unknown = "no source line for the saved instruction";
    let line = output.strip_suffix('\n').unwrap_or(output);
    let line = match line.split_once(" (discriminator ") {
        Some((site, suffix)) => {
            suffix
                .strip_suffix(')')
                .and_then(super::decimal)
                .ok_or(unknown)?;
            site
        }
        None => line,
    };
    let site = line.strip_prefix("/kest/").unwrap_or(line);
    let (file, number) = site.rsplit_once(':').ok_or(unknown)?;
    if file.is_empty()
        || file == "??"
        || file.contains(char::is_control)
        || !matches!(super::decimal(number), Some(1..))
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
