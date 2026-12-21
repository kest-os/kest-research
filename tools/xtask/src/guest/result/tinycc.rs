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

#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::guest) enum Input {
    Valid,
    Syntax,
}

impl Input {
    fn source(self) -> [u8; 50] {
        let mut bytes = *SOURCE;
        if self == Self::Syntax {
            bytes[29] = b' ';
        }
        bytes
    }

    fn bundle(self, producer: &[u8], inspector: &[u8]) -> Vec<u8> {
        let mut bytes = b"KRS1".to_vec();
        bytes.extend((producer.len() as u32).to_le_bytes());
        bytes.push(1);
        bytes.extend((SIZE as u16).to_le_bytes());
        bytes.extend([1, SOURCE.len() as u8]);
        bytes.extend(self.source());
        bytes.extend(inspector);
        bytes.extend(producer);
        bytes
    }
}

pub(super) fn produce(
    run: Launch<'_, '_>,
    input: Input,
    bytes: &mut Vec<u8>,
) -> Result<Production> {
    let mut run = run.with_stack(8);
    run.read(0, &input.source())?;
    let (stop, diagnostic) = match input {
        Input::Valid => {
            let tag = 1 << 32;
            while bytes.len() < SIZE {
                let count = (SIZE - bytes.len()).min(64);
                let arg = tag | ((count as u64) << 16) | bytes.len() as u64;
                let chunk = run.collect(arg)?;
                bytes.extend(&chunk[..count]);
            }
            run.call(13, tag | SIZE as u64, 0)?;
            (Stop::Exit(0), &[][..])
        }
        Input::Syntax => {
            for &byte in ERROR {
                run.call(1, u64::from(byte), 0)?;
            }
            (Stop::Exit(1), ERROR)
        }
    };
    let hex: String = diagnostic.iter().map(|b| format!("{b:02x}")).collect();
    Ok(Production {
        stop,
        frame: run.stop(stop)?,
        accepted: bytes.len(),
        eligible: input == Input::Valid,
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
    let count = observe::native::File::parse(&producer)?.frames();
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
        "TinyCC 0.9.27+git20200814.62c30a4a. Producer {} bytes, {count} frames. Inspector {} bytes.",
        producer.len(),
        inspector.len()
    );
    let loader = limine::loader()?;
    let kernel = build::image(&root, build::Image::Kernel, &[])?;
    let layout = observe::Layout::read(&fs::read(&kernel)?)?;
    println!("{}", layout.footprint("Kernel"));
    for (name, input) in [
        ("tinycc-valid", Input::Valid),
        ("tinycc-syntax", Input::Syntax),
    ] {
        let bundle = input.bundle(&producer, &inspector);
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
        let results = super::session(&guest, &layout, Case::Compile(input), |_| {})
            .map_err(|f| format!("{name}: {}", f.reason))?;
        let [published] = results.as_slice() else {
            return Err("expected one attempt".into());
        };
        println!(
            "{name} ({} ms including boot and verification). {} Pool peak {}, final {boot}. Reserved module frames {module}.",
            start.elapsed().as_millis(),
            published.summary,
            boot + count + 1
        );
        match (input, &published.object) {
            (Input::Valid, Some(object)) => {
                println!(
                    "Published {} bytes. ELF64 x86-64 relocatable, 7 sections, tick (23 bytes). SHA-256 {}",
                    object.len(),
                    sha256::of_bytes(object)
                );
                test_published(scratch, &port, object)?;
            }
            (Input::Syntax, None) => {
                println!("No object. {}", std::str::from_utf8(ERROR)?.trim_end())
            }
            _ => return Err("unexpected compilation result".into()),
        }
    }
    Ok(())
}

fn test_published(scratch: &Path, port: &Path, object: &[u8]) -> Result<()> {
    let published = scratch.join("published.o");
    fs::File::create_new(&published)?.write_all(object)?;
    execute(
        Command::new(scratch.join("test-inspector"))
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
            let bundle = input.bundle(b"producer", b"reader");
            assert_eq!(&bundle[..13], b"KRS1\x08\0\0\0\x01\xa4\x02\x01\x32");
            let source = &bundle[13..63];
            assert_eq!(&source[..29], &SOURCE[..29]);
            assert_eq!(source[29], if input == Input::Valid { b'1' } else { b' ' });
            assert_eq!(&source[30..], &SOURCE[30..]);
            assert_eq!(&bundle[63..], b"readerproducer");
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
