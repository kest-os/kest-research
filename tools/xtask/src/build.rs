//! Building the images and user programs reproducibly.
//!
//! The same sources must produce the same bytes on any machine and from any
//! checkout path. The build therefore ignores the environment variables
//! that change code generation, and maps the two local paths that could
//! leak into the image to fixed names. Cargo configuration files outside
//! the repository still apply: a wrapper or flag set there is the one thing
//! this cannot rule out.

use crate::bundle::{self, File as Packed};
use crate::download;
use crate::scenario::SAMPLE;
use crate::{LINUX_TARGET, Result, TARGET, cargo, elf, execute, observe::Layout, sha256};
use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

const PROFILE: &str = "kernel";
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
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS",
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
        .args(["--config", &flags(root, TARGET, &[])?, "build", "--quiet"])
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

/// Where programs come from. One is built or fetched as a whole.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Component {
    /// A crate in `user`, by its package name.
    User(String),
    /// The programs in `linux`, and those that others have built.
    Linux,
}

/// Every component with the names of its programs, without building any.
pub fn components(root: &Path) -> Result<Vec<(Component, Vec<String>)>> {
    let mut components = Vec::new();
    for entry in fs::read_dir(root.join("user"))? {
        let path = entry?.path();
        let source = path.join("src");
        let mut names = binaries(&source)?;
        let directory = path.file_name().and_then(|name| name.to_str());
        let directory = directory.ok_or("crate names must be UTF-8")?;
        if source.join("main.rs").is_file() {
            names.push(directory.into());
        }
        if !names.is_empty() {
            components.push((Component::User(format!("kest-{directory}")), names));
        }
    }
    components.sort_by(|(_, a), (_, b)| a.cmp(b));
    let mut linux = binaries(&root.join("linux/src"))?;
    let list = foreign_list(root)?;
    linux.extend(foreign(&list)?.into_iter().map(|[name, ..]| name.into()));
    components.push((Component::Linux, linux));
    Ok(components)
}

/// Where Cargo leaves the Linux programs.
pub fn linux_output(root: &Path) -> PathBuf {
    root.join("target/user").join(LINUX_TARGET).join("linux")
}

/// Build the Linux programs in `linux`. Returns each name with its file,
/// as it would be installed on Linux.
pub fn linux_programs(root: &Path, environment: &[(&str, &str)]) -> Result<Vec<Packed>> {
    let (_, _lock) = lock_output(root)?;
    let target = root.join("target/user");
    // The toolchain brings its own linker and C library for this target. The
    // host's would make the result depend on the host.
    let link = [
        "-Clinker=rust-lld",
        "-Clinker-flavor=ld.lld",
        "-Clink-self-contained=yes",
    ];
    let mut build = optimized();
    build
        .current_dir(root)
        .args(["--config", &flags(root, LINUX_TARGET, &link)?])
        .args(["build", "--quiet", "--package", "linux-programs"])
        .arg("--target-dir")
        .arg(&target)
        .args(["--target", LINUX_TARGET, "--profile", "linux"]);
    execute(build.envs(environment.iter().copied()))?;
    let output = linux_output(root);
    binaries(&root.join("linux/src"))?
        .into_iter()
        .map(|name| {
            let bytes = fs::read(output.join(&name))?;
            Ok(Packed { name, bytes })
        })
        .collect()
}

/// Download the prebuilt Linux programs used only in tests. The regular
/// bundle excludes them.
pub fn foreign_programs(root: &Path) -> Result<Vec<Packed>> {
    let list = foreign_list(root)?;
    let cache = download::cache()?;
    foreign(&list)?
        .into_iter()
        .map(|[name, digest, url]| {
            let bytes = fs::read(download::fetch(&cache, url, digest)?)?;
            let name = name.into();
            Ok(Packed { name, bytes })
        })
        .collect()
}

fn foreign_list(root: &Path) -> Result<String> {
    let path = root.join("linux/foreign.txt");
    // An older checkout has none.
    if !path.try_exists()? {
        return Ok(String::new());
    }
    Ok(fs::read_to_string(path)?)
}

/// The name, digest and address on each line of the list.
fn foreign(list: &str) -> Result<Vec<[&str; 3]>> {
    list.lines()
        .enumerate()
        .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'))
        .map(|(index, line)| {
            let fields: Vec<_> = line.split(' ').collect();
            <[&str; 3]>::try_from(fields).map_err(|_| {
                format!(
                    "linux/foreign.txt:{}: expected NAME SHA256 URL, got `{line}`",
                    index + 1
                )
                .into()
            })
        })
        .collect()
}

/// Cargo leaves old executables behind. Read `src/bin` to avoid bundling
/// programs that no longer exist.
fn binaries(source: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(source.join("bin")) {
        for entry in entries {
            let path = entry?.path();
            let name = path.file_stem().and_then(|name| name.to_str());
            names.push(name.ok_or("program names must be UTF-8")?.into());
        }
    }
    names.sort();
    Ok(names)
}

/// Programs that belong together, and where they come from.
pub type Built = Vec<(Component, Vec<Packed>)>;

/// Build the programs of these components.
pub fn programs(
    root: &Path,
    components: &[Component],
    environment: &[(&str, &str)],
) -> Result<Built> {
    let mut built = user_programs(root, components, environment)?;
    if components.contains(&Component::Linux) {
        built.push((Component::Linux, linux_programs(root, environment)?));
    }
    Ok(built)
}

/// Build every program in this repository.
pub fn all_programs(root: &Path, environment: &[(&str, &str)]) -> Result<Built> {
    let components = components(root)?.into_iter();
    let components: Vec<_> = components.map(|(component, _)| component).collect();
    programs(root, &components, environment)
}

/// Leave tests out to keep the bundle small. If the user selects a test,
/// include its whole component so it can start its helpers.
pub fn everyday(programs: Built, first: Option<&str>) -> Vec<Packed> {
    let mut all = Vec::new();
    for (_, mut files) in programs {
        if !files.iter().any(|file| Some(&file.name[..]) == first) {
            files.retain(|file| !file.name.starts_with("check"));
        }
        all.extend(files);
    }
    all
}

/// Build user programs. Returns each with its stripped file.
///
/// The programs have a target directory of their own, because they link
/// differently from the kernel and Cargo would otherwise rebuild both.
fn user_programs(root: &Path, wanted: &[Component], environment: &[(&str, &str)]) -> Result<Built> {
    let (_, _lock) = lock_output(root)?;
    let target = root.join("target/user");
    let link = [
        "-Clink-arg=-Tuser/program.ld",
        "-Clink-arg=-zmax-page-size=4096",
    ];
    let mut build = optimized();
    build
        .current_dir(root)
        .args(["--config", &flags(root, TARGET, &link)?, "build", "--quiet"]);
    let mut components = components(root)?;
    components.retain(|(component, _)| wanted.contains(component));
    components.retain(|(component, _)| {
        let Component::User(package) = component else {
            return false;
        };
        build.args(["--package", package]);
        true
    });
    build
        .arg("--target-dir")
        .arg(&target)
        .args(["--target", TARGET, "--profile", "user"]);
    execute(build.envs(environment.iter().copied()))?;

    let output = target.join(TARGET).join("user");
    components
        .into_iter()
        .map(|(component, names)| {
            let Component::User(package) = &component else {
                unreachable!("only user programs are left");
            };
            let directory = package.trim_start_matches("kest-");
            let main = root.join("user").join(directory).join("src/main.rs");
            let files = names.into_iter().map(|name| -> Result<Packed> {
                // The program of a `main.rs` has the name of its package.
                let own = name == directory && main.is_file();
                let file = output.join(if own { package } else { &name });
                let bytes = elf::strip(&fs::read(file)?)?;
                Ok(Packed { name, bytes })
            });
            let files = files.collect::<Result<_>>()?;
            Ok((component, files))
        })
        .collect()
}

/// Pack programs and the sample file. `main` runs instead of the shell
/// and `services` is what `user/init` starts.
pub fn bundle(programs: &[Packed], main: Option<&str>, services: &str) -> Result<Vec<u8>> {
    let text = |name: &str, text: &str| Packed {
        name: name.into(),
        bytes: text.into(),
    };
    let init = programs
        .iter()
        .find(|file| file.name == "init")
        .ok_or("the first program was not built")?;
    let mut files: Vec<Packed> = programs
        .iter()
        .filter(|file| file.name != "init")
        .cloned()
        .collect();
    files.push(text("sample", SAMPLE));
    if let Some(name) = main {
        files.push(text("main", name));
    }
    if !services.is_empty() {
        files.push(text("services", services));
    }
    bundle::pack(&init.bytes, &files)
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
    let programs = everyday(all_programs(&root, &[])?, None);
    let bytes = bundle(&programs, None, "")?;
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

/// Compiler flags for one target, as a Cargo configuration.
///
/// They replace the checkout path and the toolchain's source path with fixed
/// names. Debug information and panic locations would otherwise differ from
/// one machine to the next.
fn flags(root: &Path, target: &str, extra: &[&str]) -> Result<String> {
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
        "target.{target}.rustflags=[{toolchain},{source}{extra}]"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn a_bad_linux_program_entry_names_the_file_line_and_fields() {
        let error = foreign("# fixture\n\nbusybox missing-url").unwrap_err();
        assert_eq!(
            error.to_string(),
            "linux/foreign.txt:3: expected NAME SHA256 URL, got `busybox missing-url`"
        );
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
