//! Optional source port. Neither a compiler nor a reference object is
//! part of the ordinary build. Only the source goes into the input grant.
use super::{Case, Guest, Launch, Pending, Production, Stop, Verdict, observe, qemu};
use crate::{Result, build, execute, limine, sha256};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;
use std::{env, fs};

// https://deb.debian.org/debian/pool/main/t/tcc/tcc_0.9.27+git20200814.62c30a4a-1.dsc
const RELEASE: &str = "d63c113bcdd657f51c8ee197a0b0a24203603313e19a52b5f678d40ab7f5df35";
// Linux libtcc, tcc_compile_string with -nostdinc -nostdlib and TCC_OUTPUT_OBJ.
const OBJECT: &str = "2b2aed70c33dd0ac5233d23f0d15a6269cbb0bbecea45573f2107c5a7b65b958";
pub(super) const SOURCE: &[u8; 50] = include_bytes!("../../../../../user/search/tree/src/a.c");
const ERROR: &[u8] = b"<string>:1: error: identifier expected\n";
const SIZE: usize = 676;
const FULL_PREFIX: usize = 640;
const STALL_OFFSET: usize = 0x100;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::guest) enum Input {
    Valid,
    Syntax,
    Full,
    Deadline,
}

use Input::{Deadline, Full, Syntax, Valid};

const BOOTS: &[(&str, &[Input])] = &[
    ("tinycc-valid", &[Valid]),
    ("tinycc-syntax", &[Syntax]),
    ("tinycc-recover-syntax", &[Syntax, Valid]),
    ("tinycc-recover-full", &[Full, Valid]),
    ("tinycc-recover-deadline", &[Deadline, Valid]),
];

fn bundle(inputs: &[Input], producer: &[u8], inspector: &[u8]) -> Vec<u8> {
    let mut bytes = b"KRS1".to_vec();
    bytes.extend((producer.len() as u32).to_le_bytes());
    bytes.push(inputs.len() as u8);
    for &input in inputs {
        let limit = if input == Full { SIZE - 1 } else { SIZE };
        bytes.extend((limit as u16).to_le_bytes());
        bytes.extend([1, SOURCE.len() as u8]);
        bytes.extend(input.source());
    }
    bytes.extend(inspector);
    bytes.extend(producer);
    bytes
}

impl Input {
    fn source(self) -> [u8; 50] {
        let mut bytes = *SOURCE;
        if self == Self::Syntax {
            bytes[29] = b' ';
        }
        bytes
    }
}

pub(super) fn produce(
    run: Launch<'_, '_>,
    input: Input,
    id: u8,
    bytes: &mut Vec<u8>,
) -> Result<Production> {
    let mut run = run.with_stack(8);
    run.read(0, &input.source())?;
    let tag = u64::from(id) << 32;
    let diagnostic = if input == Syntax { ERROR } else { &[] };
    for &byte in diagnostic {
        run.call(1, u64::from(byte), 0)?;
    }
    if input != Syntax {
        while bytes.len() < SIZE {
            let count = (SIZE - bytes.len()).min(64);
            let arg = tag | ((count as u64) << 16) | bytes.len() as u64;
            let refused = input == Full && bytes.len() == FULL_PREFIX;
            let chunk = run.collect(arg, if refused { 2 } else { 0 })?;
            bytes.extend(&chunk[..count]);
        }
        // Failed producers get no inspector. Check the entire offer here,
        // including the final 36 bytes refused by a full slot.
        if input != Valid && !matches_reference(bytes) {
            return Err("unexpected object offered before failure".into());
        }
    }
    let stop = match input {
        Syntax => Stop::Exit(1),
        Full => {
            bytes.truncate(FULL_PREFIX);
            Stop::Exit(1)
        }
        Valid | Deadline => {
            run.call(13, tag | SIZE as u64, 0)?;
            if input == Deadline {
                Stop::Deadline
            } else {
                Stop::Exit(0)
            }
        }
    };
    let frame = match stop {
        Stop::Deadline => run.deadline_at(STALL_OFFSET)?,
        _ => run.stop(stop)?,
    };
    let hex: String = diagnostic.iter().map(|b| format!("{b:02x}")).collect();
    Ok(Production {
        stop,
        frame,
        accepted: bytes.len(),
        eligible: input == Valid,
        diagnostics: format!(" truncated=0 hex={hex}"),
    })
}

pub(super) fn inspect(run: Launch<'_, '_>, pending: &mut Pending) -> Result<observe::EntryFrame> {
    let mut run = run.with_stack(1);
    for (i, chunk) in pending.bytes.chunks(64).enumerate() {
        run.read(i * 64, chunk)?;
    }
    run.read(pending.bytes.len(), &[])?;
    let stop = Stop::Exit(0);
    let frame = run.stop(stop)?;
    pending.inspection = Some(stop);
    pending.verdict = if matches_reference(&pending.bytes) {
        Verdict::Valid
    } else {
        Verdict::Invalid
    };
    Ok(frame)
}

fn matches_reference(bytes: &[u8]) -> bool {
    bytes.len() == SIZE && sha256::of_bytes(bytes) == OBJECT
}

pub fn run(archive: &Path) -> Result<()> {
    let bytes = fs::read(archive)?;
    if sha256::of_bytes(&bytes) != RELEASE {
        return Err("expected the pinned TinyCC source archive".into());
    }
    // The linker runs inside scratch, even when TMPDIR is relative.
    let scratch =
        std::path::absolute(env::temp_dir())?.join(format!("kest-tinycc-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    let result = build_and_boot(&scratch, &bytes);
    fs::remove_dir_all(scratch)?;
    result
}

fn build_and_boot(scratch: &Path, bytes: &[u8]) -> Result<()> {
    let root = env::current_dir()?;
    let port = root.join("user/tinycc");
    fs::write(scratch.join("release.tar.bz2"), bytes)?;
    execute(
        Command::new("tar")
            .current_dir(scratch)
            .args(["-xjf", "release.tar.bz2"]),
    )?;
    execute(
        Command::new("sh")
            .current_dir(scratch)
            .arg(port.join("build.sh"))
            .arg(&port),
    )?;
    let producer = fs::read(scratch.join("producer.kex"))?;
    let inspector = fs::read(scratch.join("inspector.kex"))?;
    let stalled = fs::read(scratch.join("stalled.kex"))?;
    let notices = root.join(build::OUTPUT).join("tinycc-notices");
    fs::create_dir_all(&notices)?;
    // Keep the complete verified release with its per-file notices.
    for file in ["COPYING", "README", "release.tar.bz2"] {
        fs::copy(scratch.join(file), notices.join(file))?;
    }
    for tool in ["gcc", "ld"] {
        let output = Command::new(tool).arg("--version").output()?;
        println!(
            "{}",
            String::from_utf8(output.stdout)?
                .lines()
                .next()
                .ok_or("missing tool version")?
        );
    }
    println!("{}", qemu::version()?);
    println!(
        "TinyCC 0.9.27+git20200814.62c30a4a. Inspector {} bytes.",
        inspector.len()
    );
    let loader = limine::loader()?;
    let kernel = build::image(&root, build::Image::Kernel, &[])?;
    let layout = observe::Layout::read(&fs::read(&kernel)?)?;
    println!("{}", layout.footprint("Kernel"));
    for &(name, inputs) in BOOTS {
        let program = if inputs.contains(&Deadline) {
            &stalled
        } else {
            &producer
        };
        let count = observe::native::File::parse(program)?.frames();
        let bundle = bundle(inputs, program, &inspector);
        let module = bundle.len().div_ceil(4096);
        let boot = 7 + module;
        let guest = Guest {
            name,
            loader: &loader,
            kernel: &kernel,
            bundle: Some(&bundle),
            purpose: qemu::Purpose::Result,
            clock: qemu::Clock::Instructions,
            memory_mib: qemu::MEMORY_MIB,
            test: None,
            disk: None,
        };
        let start = Instant::now();
        let results = super::session(&guest, &layout, Case::Compile(inputs), |_| {})
            .map_err(|f| format!("{name}: {}", f.reason))?;
        if results.len() != inputs.len() {
            return Err("unexpected number of attempts".into());
        }
        println!(
            "{name} ({} ms including boot and verification). Producer {} bytes, {count} frames. Pool peak {}, final {boot}. Reserved module frames {module}.",
            start.elapsed().as_millis(),
            program.len(),
            boot + count + 1
        );
        for (&input, published) in inputs.iter().zip(results) {
            println!("{}", published.summary);
            match (input, published.object) {
                (Valid, Some(object)) => {
                    println!(
                        "Published {} bytes. ELF64 x86-64 relocatable, 7 sections, tick (23 bytes). SHA-256 {}",
                        object.len(),
                        sha256::of_bytes(&object)
                    );
                    test_published(scratch, &port, name, &object)?;
                }
                (Syntax, None) => println!("No object. {}", std::str::from_utf8(ERROR)?.trim_end()),
                (Full | Deadline, None) => println!("No object."),
                _ => return Err("unexpected compilation result".into()),
            }
        }
    }
    Ok(())
}

fn test_published(root: &Path, port: &Path, name: &str, object: &[u8]) -> Result<()> {
    let directory = root.join(name);
    fs::create_dir(&directory)?;
    let scratch = directory.as_path();
    let published = scratch.join("published.o");
    fs::File::create_new(&published)?.write_all(object)?;
    execute(
        Command::new(root.join("test-inspector"))
            .current_dir(scratch)
            .stdin(Stdio::from(fs::File::open(&published)?)),
    )?;
    println!("Host reader rejected every strict prefix, an extra byte and altered metadata.");

    // Use the same snapshot the guest received. Rename only the reference
    // so a missing definition in the published object fails the link.
    let start = Instant::now();
    fs::write(scratch.join("reference.c"), SOURCE)?;
    execute(Command::new("gcc").current_dir(scratch).args([
        "-Dtick=gcc_tick",
        "-c",
        "reference.c",
        "-o",
        "reference.o",
    ]))?;
    execute(
        Command::new("gcc")
            .current_dir(scratch)
            .args(["-Wall", "-Wextra", "-Werror", "-Wl,-z,noexecstack"])
            .arg(port.join("test-tick.c"))
            .arg(&published)
            .args(["reference.o", "-o", "test-tick"]),
    )?;
    println!("Linux host linked the Kest object and GCC reference with the tick test.");
    execute(Command::new(scratch.join("test-tick")).current_dir(scratch))?;
    println!(
        "Linux host verified both implementations ({} ms including reference build and link).",
        start.elapsed().as_millis()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_inputs_launch_the_same_programs_with_only_the_source_changed() {
        for input in [Input::Valid, Input::Syntax] {
            let bundle = bundle(&[input], b"producer", b"reader");
            assert_eq!(&bundle[..13], b"KRS1\x08\0\0\0\x01\xa4\x02\x01\x32");
            let source = &bundle[13..63];
            assert_eq!(&source[..29], &SOURCE[..29]);
            assert_eq!(source[29], if input == Input::Valid { b'1' } else { b' ' });
            assert_eq!(&source[30..], &SOURCE[30..]);
            assert_eq!(&bundle[63..], b"readerproducer");
        }
    }

    #[test]
    fn recovery_selects_two_attempts_up_front_with_only_one_compiler() {
        for (name, first, limit) in [
            ("tinycc-recover-syntax", Syntax, 676u16),
            ("tinycc-recover-full", Full, 675),
            ("tinycc-recover-deadline", Deadline, 676),
        ] {
            let &(_, inputs) = BOOTS.iter().find(|(boot, _)| *boot == name).expect(name);
            assert_eq!(inputs, [first, Valid]);
            let bytes = bundle(inputs, b"compiler", b"reader");
            assert_eq!(&bytes[..9], b"KRS1\x08\0\0\0\x02");
            assert_eq!(&bytes[9..11], &limit.to_le_bytes());
            assert_eq!(&bytes[11..13], &[1, 50]);
            let mut source = *SOURCE;
            if first == Syntax {
                source[29] = b' ';
            }
            assert_eq!(&bytes[13..63], &source);
            assert_eq!(&bytes[63..67], b"\xa4\x02\x01\x32");
            assert_eq!(&bytes[67..117], SOURCE);
            assert_eq!(&bytes[117..], b"readercompiler");
        }
    }

    #[test]
    fn neither_size_nor_a_valid_synthetic_elf_proves_compilation() {
        let object = super::super::fixture::reference(676);
        assert!(!matches_reference(&object));
        assert!(!matches_reference(&[0; 676]));
    }

    #[test]
    fn reject_an_unverified_archive_before_extracting_anything() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(
            run(&path)
                .unwrap_err()
                .to_string()
                .contains("pinned TinyCC")
        );
    }
}
