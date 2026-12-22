//! Building the images and user programs reproducibly.
//!
//! The same sources must produce the same bytes on any machine and from any
//! checkout path. The build therefore ignores the environment variables
//! that change code generation, and maps the two local paths that could
//! leak into the image to fixed names. Cargo configuration files outside
//! the repository still apply: a wrapper or flag set there is the one thing
//! this cannot rule out.

use crate::bundle::{self, File as Packed};
use crate::scenario::{Bundle, SAMPLE};
use crate::{Result, TARGET, cargo, elf, execute, observe::Layout, sha256};
use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

const PROFILE: &str = "kernel";
/// Every crate of user programs.
const PROGRAMS: [&str; 5] = [
    "kest-init",
    "kest-console",
    "kest-shell",
    "kest-check",
    "kest-demos",
];

/// Where finished images are published, relative to the workspace root.
pub const OUTPUT: &str = "target/kest";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Image {
    /// The kernel.
    Kernel,
    /// The kernel with its faults built in.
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

fn optimized() -> Command {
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
        .args(["--config", &flags(root, &[])?, "build", "--quiet"])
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

/// Build every user program. Returns each name with its stripped file.
///
/// The programs have a target directory of their own, because they link
/// differently from the kernel and Cargo would otherwise rebuild both.
pub fn programs(root: &Path, environment: &[(&str, &str)]) -> Result<Vec<Packed>> {
    let (_, _lock) = lock_output(root)?;
    let target = root.join("target/user");
    let link = [
        "-Clink-arg=-Tuser/program.ld",
        "-Clink-arg=-zmax-page-size=4096",
    ];
    let mut build = optimized();
    build
        .current_dir(root)
        .args(["--config", &flags(root, &link)?, "build", "--quiet"])
        .arg("--target-dir")
        .arg(&target)
        .args(["--target", TARGET, "--profile", "user"])
        .args(PROGRAMS.iter().flat_map(|name| ["--package", name]));
    execute(build.envs(environment.iter().copied()))?;

    // Every executable in the output directory comes from one of these
    // crates. Cargo leaves those of removed programs behind, so ask the
    // sources for the names.
    let output = target.join(TARGET).join("user");
    let mut names: Vec<String> = Vec::new();
    for package in PROGRAMS {
        let source = root
            .join("user")
            .join(package.trim_start_matches("kest-"))
            .join("src");
        if source.join("main.rs").is_file() {
            names.push(package.into());
        }
        if let Ok(entries) = fs::read_dir(source.join("bin")) {
            for entry in entries {
                let path = entry?.path();
                let name = path.file_stem().and_then(|name| name.to_str());
                names.push(name.ok_or("program names must be UTF-8")?.into());
            }
        }
    }
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let bytes = elf::strip(&fs::read(output.join(&name))?)?;
            let name = name.trim_start_matches("kest-").into();
            Ok(Packed { name, bytes })
        })
        .collect()
}

/// Pack programs into one of the bundles that scenarios boot with. `main`
/// replaces the program that runs first after the console.
pub fn bundle(programs: &[Packed], kind: Bundle, main: Option<&str>) -> Result<Option<Vec<u8>>> {
    let copy = |file: &Packed| Packed {
        name: file.name.clone(),
        bytes: file.bytes.clone(),
    };
    let init = programs
        .iter()
        .find(|file| file.name == "init")
        .ok_or("the first program was not built")?;
    let mut files: Vec<Packed> = programs
        .iter()
        .filter(|file| file.name != "init")
        .map(copy)
        .collect();
    files.push(Packed {
        name: "sample".into(),
        bytes: SAMPLE.into(),
    });
    let main = main.or((kind == Bundle::Check).then_some("check"));
    if let Some(name) = main {
        files.push(Packed {
            name: "main".into(),
            bytes: name.into(),
        });
    }
    Ok(match kind {
        Bundle::Shell | Bundle::Check => Some(bundle::pack(&init.bytes, &files)?),
        Bundle::Garbage => Some(vec![0xa5; 4096]),
        Bundle::Truncated => {
            let mut bundle = bundle::pack(&init.bytes, &files)?;
            bundle.truncate(4096);
            Some(bundle)
        }
        Bundle::Missing => None,
    })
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
    let programs = programs(&root, &[])?;
    let bytes = bundle(&programs, Bundle::Shell, None)?.ok_or("no bundle")?;
    let path = format!("{OUTPUT}/bundle.bin");
    fs::write(&path, &bytes)?;
    println!("{}  {path}", sha256::of_bytes(&bytes));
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

/// Compiler flags for the bare-metal target, as a Cargo configuration.
///
/// They replace the checkout path and the toolchain's source path with fixed
/// names. Debug information and panic locations would otherwise differ from
/// one machine to the next.
fn flags(root: &Path, extra: &[&str]) -> Result<String> {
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
    let extra: String = extra.iter().map(|flag| format!(",\"{flag}\"")).collect();
    Ok(format!(
        "target.{TARGET}.rustflags=[{toolchain},{source}{extra}]"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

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
