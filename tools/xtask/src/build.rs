//! Building the images reproducibly.
//!
//! The same sources must produce the same bytes on any machine and from any
//! checkout path. The build therefore ignores the environment variables
//! that change code generation, and maps the two local paths that could
//! leak into the image to fixed names. Cargo configuration files outside
//! the repository still apply: a wrapper or flag set there is the one thing
//! this cannot rule out.

use crate::{Result, TARGET, cargo, execute, observe::Layout, sha256};
use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const PROFILE: &str = "kernel";

/// Where finished images are published, relative to the workspace root.
pub const OUTPUT: &str = "target/kest";

#[derive(Clone, Copy)]
pub enum Example {
    Assembly,
    Rust,
}

impl Example {
    pub const ALL: [Self; 2] = [Self::Assembly, Self::Rust];

    pub fn file_name(self) -> &'static str {
        match self {
            Self::Assembly => "return-42.kex",
            Self::Rust => "fibonacci.kex",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Image {
    /// The kernel.
    Kernel,
    /// The kernel with its checks and faults built in.
    TestImage,
}

impl Image {
    pub const ALL: [Self; 2] = [Self::Kernel, Self::TestImage];

    pub fn file_name(self) -> &'static str {
        match self {
            Self::Kernel => "kernel.elf",
            Self::TestImage => "test-image.elf",
        }
    }
}

/// Serialise builds that write the same output paths. Both images also
/// share one link destination inside Cargo's target directory.
fn lock_output(root: &Path) -> Result<(PathBuf, File)> {
    let output = root.join(OUTPUT);
    fs::create_dir_all(&output)?;
    let lock = File::create(output.join(".lock"))?;
    lock.lock()?;
    Ok((output, lock))
}

pub(super) fn optimized() -> Command {
    let mut build = cargo();
    // Nothing from the caller's environment may change the generated code.
    for (key, _) in env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"CARGO_PROFILE_") {
            build.env_remove(key);
        }
    }
    for key in [
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_TARGET_DIR",
        "CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTC_WRAPPER",
        "RUSTFLAGS",
    ] {
        build.env_remove(key);
    }
    build.env("CARGO_INCREMENTAL", "0");
    build
}

/// Build one image from the workspace at `root` and publish it under
/// `root/target/kest`. Returns the published path. `environment` adds
/// variables that a reproducible build must not be sensitive to.
pub fn image(root: &Path, image: Image, environment: &[(&str, &str)]) -> Result<PathBuf> {
    let (output, _lock) = lock_output(root)?;
    let mut build = optimized();
    build
        .current_dir(root)
        .args(["--config", &remap_paths(root)?, "build", "--quiet"])
        .arg("--target-dir")
        .arg(root.join("target"))
        .args(["--package", "kest-kernel", "--bin", "kest-kernel"])
        .args(["--target", TARGET, "--profile", PROFILE]);
    if matches!(image, Image::TestImage) {
        build.args(["--features", "selftest"]);
    }
    execute(build.envs(environment.iter().copied()))?;

    let linked = root
        .join("target")
        .join(TARGET)
        .join(PROFILE)
        .join("kest-kernel");
    let published = output.join(image.file_name());
    fs::copy(linked, &published)?;
    Ok(published)
}

/// Link one freestanding object as a flat Kest program.
pub fn example(root: &Path, kind: Example, environment: &[(&str, &str)]) -> Result<PathBuf> {
    let (output, _lock) = lock_output(root)?;
    let input = match kind {
        Example::Assembly => PathBuf::from("user/return-42.s"),
        Example::Rust => {
            let object = output.join("fibonacci.o");
            execute(
                Command::new("rustc")
                    .current_dir(root)
                    .envs(environment.iter().copied())
                    .args([
                        "--target",
                        TARGET,
                        "--edition=2024",
                        "--crate-type=lib",
                        "--emit=obj",
                    ])
                    .args(["-Copt-level=s", "-Cpanic=abort", "-Dwarnings"])
                    .args(["user/fibonacci.rs", "-o"])
                    .arg(&object),
            )?;
            object
        }
    };
    let path = output.join(kind.file_name());
    execute(
        Command::new("cc")
            .current_dir(root)
            .envs(environment.iter().copied())
            .args([
                "-nostdlib",
                "-static",
                "-Wl,--oformat=binary,--build-id=none,--orphan-handling=error,-T,user/kex.ld",
            ])
            .arg(input)
            .arg("-o")
            .arg(&path),
    )?;
    Ok(path)
}

/// Keep all C state in the two existing user pages. The optional
/// source port also reserves the bottom of its stack for zeroed data.
pub enum Port<'a> {
    Grep {
        source: &'a Path,
        inline_pattern: bool,
    },
    Wc(&'a Path),
}

pub fn search(
    root: &Path,
    upstream: Option<Port<'_>>,
    environment: &[(&str, &str)],
) -> Result<PathBuf> {
    let (output, _lock) = lock_output(root)?;
    let mut cc = Command::new("cc");
    cc.current_dir(root)
        .envs(environment.iter().copied())
        .args([
            "-std=gnu11",
            "-Os",
            "-Wall",
            "-Werror",
            "-ffreestanding",
            "-fno-builtin",
            "-fno-pie",
            "-fno-stack-protector",
            "-fno-asynchronous-unwind-tables",
            "-fno-unwind-tables",
            "-mno-red-zone",
            "-mgeneral-regs-only",
            "-fdata-sections",
            "-fno-common",
            "-nostdlib",
            "-static",
            "-Wl,--oformat=binary,--build-id=none,--orphan-handling=error",
            "user/search/start.s",
        ]);
    let name = match upstream {
        None => {
            cc.args(["-Wl,-T,user/kex.ld", "user/search/native.c"]);
            "search.kex"
        }
        Some(Port::Grep {
            source,
            inline_pattern,
        }) => {
            if inline_pattern {
                cc.arg("-DSBASE_INLINE_PATTERN");
            }
            cc.args(["-Wl,-T,user/search/port.ld", "user/search/port.c", "-I"])
                .arg(source);
            "search-port.kex"
        }
        Some(Port::Wc(source)) => {
            cc.args(["-Wl,-T,user/search/port.ld", "user/search/count.c", "-I"])
                .arg(source);
            for file in ["rune.c", "isspacerune.c", "runetype.c"] {
                cc.arg(source.join("libutf").join(file));
            }
            "wc-port.kex"
        }
    };
    let path = output.join(name);
    execute(cc.arg("-o").arg(&path))?;
    Ok(path)
}

/// The build ID the linker stored in an image: the eight bytes after the
/// header of its one GNU build-ID note.
pub fn build_id(image: &Path) -> Result<String> {
    Ok(build_note(&fs::read(image)?)?.0)
}

pub fn build_note(bytes: &[u8]) -> Result<(String, &[u8])> {
    // A note header: a four-byte name, an eight-byte ID, the build-ID type
    // and the name itself.
    const HEADER: [u8; 16] = [4, 0, 0, 0, 8, 0, 0, 0, 3, 0, 0, 0, b'G', b'N', b'U', 0];
    let mut notes = bytes
        .windows(HEADER.len() + 8)
        .filter(|window| window.starts_with(&HEADER));
    match (notes.next(), notes.next()) {
        (Some(note), None) => Ok((
            note[HEADER.len()..]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            note,
        )),
        _ => Err("the image must hold exactly one build ID".into()),
    }
}

/// Keep stdout usable as a checksum file.
pub fn all() -> Result<()> {
    let root = env::current_dir()?;
    for kind in Image::ALL {
        let bytes = fs::read(image(&root, kind, &[])?)?;
        let name = kind.file_name();
        eprintln!("{}", Layout::read(&bytes)?.footprint(name));
        println!("{}  {OUTPUT}/{name}", sha256::of_bytes(&bytes));
    }
    for kind in Example::ALL {
        let path = example(&root, kind, &[])?;
        println!("{}  {OUTPUT}/{}", sha256::of_file(&path)?, kind.file_name());
    }
    Ok(())
}

// Cargo parses each flag in the configuration override as a TOML string.
fn remap_flag(from: &Path, to: &str) -> Result<String> {
    let path = from.to_str().ok_or("build paths must be UTF-8")?;
    if path.chars().any(char::is_control) {
        return Err("build path contains a control character".into());
    }
    let path = path.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!(r#""--remap-path-prefix={path}={to}""#))
}

/// Compiler flags that replace the checkout path and the toolchain's source
/// path with fixed names. Debug information and panic locations would
/// otherwise differ from one machine to the next.
fn remap_paths(root: &Path) -> Result<String> {
    let rustc = |arguments: &[&str]| -> Result<String> {
        let output = Command::new("rustc")
            .current_dir(root)
            .args(arguments)
            .output()
            .map_err(|error| format!("cannot run rustc: {error}"))?;
        if !output.status.success() {
            return Err(format!("rustc {arguments:?} failed").into());
        }
        Ok(String::from_utf8(output.stdout)?)
    };
    let sysroot = rustc(&["--print", "sysroot"])?;
    let version = rustc(&["-vV"])?;
    let commit = version
        .lines()
        .find_map(|line| line.strip_prefix("commit-hash: "))
        .ok_or("rustc did not report its commit hash")?;
    // With the rust-src component installed, the compiler names real files
    // here. Without it, it already uses this virtual path.
    let toolchain = remap_flag(
        &Path::new(sysroot.trim_end()).join("lib/rustlib/src/rust"),
        &format!("/rustc/{commit}"),
    )?;
    let source = remap_flag(root, "/kest")?;
    Ok(format!("target.{TARGET}.rustflags=[{toolchain},{source}]"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn the_example_only_returns_42() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bytes = fs::read(example(&root, Example::Assembly, &[])?)?;
        assert_eq!(&bytes, b"KEX1\x07\0\0\0\xb8\x2a\0\0\0\xcd\x80");
        Ok(())
    }

    #[test]
    fn the_rust_example_calls_into_the_kex_payload() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bytes = fs::read(example(&root, Example::Rust, &[])?)?;
        assert_eq!(&bytes[..4], b"KEX1");
        let length = u32::from_le_bytes(bytes[4..8].try_into()?) as usize;
        let code = &bytes[8..];
        assert_eq!(length, code.len());
        assert!(bytes.len() <= crate::observe::PAGE);
        // mov edi, 10 / call rel32 / int 0x80. Leave the Rust body to the compiler.
        assert_eq!(&code[..6], b"\xbf\x0a\0\0\0\xe8");
        assert_eq!(&code[10..12], b"\xcd\x80");
        let target = 10 + i64::from(i32::from_le_bytes(code[6..10].try_into()?));
        assert!((12..length as i64).contains(&target));
        Ok(())
    }

    #[test]
    fn the_recovery_check_matches_the_built_example() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bytes = fs::read(example(&root, Example::Assembly, &[])?)?;
        let checks = fs::read_to_string(root.join("kernel/src/selftest/checks.rs"))?;
        assert_eq!(&bytes[8..], b"\xb8\x2a\0\0\0\xcd\x80");
        assert!(checks.contains(r#"const EXAMPLE: &[u8] = b"\xb8\x2a\0\0\0\xcd\x80";"#));
        Ok(())
    }

    #[test]
    fn the_build_id_is_read_from_the_one_note_that_holds_it() -> Result<()> {
        let path = env::temp_dir().join(format!("kest-xtask-{}-build-id", std::process::id()));
        let note = [4, 0, 0, 0, 8, 0, 0, 0, 3, 0, 0, 0, b'G', b'N', b'U', 0];
        let id = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];

        fs::write(
            &path,
            [&[9; 40][..], &note[..], &id[..], &[9; 40][..]].concat(),
        )?;
        assert_eq!(build_id(&path)?, "0123456789abcdef");

        fs::write(&path, [9; 100])?;
        assert!(build_id(&path).is_err(), "accepted an image without a note");
        fs::write(&path, [&note[..], &id[..], &note[..], &id[..]].concat())?;
        assert!(build_id(&path).is_err(), "accepted two notes");
        fs::write(&path, [&note[..], &id[..7]].concat())?;
        assert!(build_id(&path).is_err(), "accepted a truncated note");
        Ok(fs::remove_file(path)?)
    }

    #[test]
    fn a_remapped_path_stays_one_toml_string() {
        let root = Path::new(r#"/a path/"b"\c"#);
        assert_eq!(
            remap_flag(root, "/kest").unwrap(),
            r#""--remap-path-prefix=/a path/\"b\"\\c=/kest""#
        );
        assert!(remap_flag(Path::new("/bad\npath"), "/kest").is_err());
        assert!(remap_flag(Path::new(OsStr::from_bytes(b"/bad\xff")), "/kest").is_err());
    }
}
