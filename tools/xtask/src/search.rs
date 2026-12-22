//! Optional comparison with sbase. Normal builds and tests never fetch,
//! unpack or execute upstream code.
use crate::guest::search::{ARGUMENT_BYTES, CASES, Case, TREE, Tool, WC_CASES};
use crate::{
    Result,
    build::{self, Image, Port},
    execute, limine,
    observe::Layout,
    sha256,
};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::Instant;
use std::{env, fs};

// https://dl.suckless.org/sbase/sha256sums.txt
const RELEASE: &str = "86f6bb67bcc7df3ba7a3f11da72eaeb2cf58c23e9a35a7dbcd316395d934c634";

// https://git.suckless.org/sbase/commit/52f075d1fbaea818ae220cf90f800cde38d7fe44.html
// git archive --format=tar --prefix=sbase-replay/ at that commit.
const REPLAY: &str = "6933d40374c509ccda1e1989b497dec5fc50ae1898ef9c32ac8e51f9810a29f8";

#[derive(Debug, Eq, PartialEq)]
struct Revision {
    directory: &'static str,
    inline_pattern: bool,
}

fn revision(digest: &str) -> Result<Revision> {
    match digest {
        RELEASE => Ok(Revision {
            directory: "sbase-0.1",
            inline_pattern: false,
        }),
        REPLAY => Ok(Revision {
            directory: "sbase-replay",
            inline_pattern: true,
        }),
        _ => Err("expected the pinned sbase release or replay archive".into()),
    }
}

pub fn run(archive: &Path) -> Result<()> {
    let bytes = fs::read(archive)?;
    let digest = sha256::of_bytes(&bytes);
    let revision = revision(&digest)?;
    println!("Verified {} (SHA-256 {digest}).", revision.directory);
    let root = env::current_dir()?;
    let scratch =
        std::path::absolute(env::temp_dir())?.join(format!("kest-search-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    let result = compare(&root, &scratch, &bytes, revision);
    fs::remove_dir_all(scratch)?;
    result
}

fn compare(root: &Path, scratch: &Path, bytes: &[u8], revision: Revision) -> Result<()> {
    // Extract exactly the bytes we checked even if the caller replaces the file.
    let directory = revision.directory;
    fs::write(scratch.join("archive"), bytes)?;
    execute(
        Command::new("tar")
            .current_dir(scratch)
            .args(["-xf", "archive"]),
    )?;
    let source = scratch.join(directory);
    let make = Command::new("make")
        .current_dir(&source)
        .args(["-s", "-j2", "grep", "wc", "CFLAGS=-Os"])
        .output()?;
    if !make.status.success() {
        return Err(format!(
            "cannot build sbase grep and wc: {}",
            String::from_utf8_lossy(&make.stderr)
        )
        .into());
    }
    let native = fs::read(build::search(root, None, &[])?)?;
    let port = fs::read(build::search(
        root,
        Some(Port::Grep {
            source: &source,
            inline_pattern: revision.inline_pattern,
        }),
        &[],
    )?)?;
    let wc = fs::read(build::search(root, Some(Port::Wc(&source)), &[])?)?;
    let notices = root
        .join(build::OUTPUT)
        .join("search-port-notices")
        .join(directory);
    fs::create_dir_all(notices.join("libutf"))?;
    for file in [
        "LICENSE",
        "queue.h",
        "arg.h",
        "utf.h",
        "libutf/runetype.h",
        "libutf/rune.c",
        "libutf/isspacerune.c",
        "libutf/runetype.c",
    ] {
        fs::copy(source.join(file), notices.join(file))?;
    }

    let tree = scratch.join("project");
    fs::create_dir(&tree)?;
    for dir in ["src", "t"] {
        fs::create_dir(tree.join(dir))?;
    }
    for (path, data) in TREE {
        let file = tree.join(path);
        fs::write(&file, data)?;
        fs::set_permissions(
            file,
            fs::Permissions::from_mode(if path == "private" { 0 } else { 0o644 }),
        )?;
    }
    let root_user = fs::metadata("/proc/self")?.uid() == 0;
    if root_user {
        // The unprivileged child only needs to traverse to known paths.
        for directory in [scratch, &tree, &tree.join("src"), &tree.join("t")] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o711))?;
        }
    }
    for (name, cases) in [("grep", &CASES[..]), ("wc", &WC_CASES[..])] {
        let binary = scratch.join(name);
        fs::copy(source.join(name), &binary)?;
        if root_user {
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
        }
        println!(
            "Linux sbase {name} ({} bytes). Elapsed host time includes process launch and collection.",
            fs::metadata(&binary)?.len()
        );
        for &case in cases {
            linux(case, &tree, &binary, root_user)?;
        }
    }

    let loader = limine::loader()?;
    let kernel = build::image(root, Image::TestImage, &[])?;
    let id = build::build_id(&kernel)?;
    let layout = Layout::read(&fs::read(&kernel)?)?;
    for (kind, program, cases) in [
        ("native", native, &CASES[..]),
        ("port", port, &CASES[..]),
        ("wc", wc, &WC_CASES[..]),
    ] {
        println!(
            "Kest {kind} ({} bytes plus {ARGUMENT_BYTES} argument bytes). Host time includes QEMU boot and verification.",
            program.len()
        );
        for &case in cases {
            let scenario = case.scenario(kind, &program);
            let start = Instant::now();
            let result = scenario
                .run(&loader, &kernel, &id, &layout, |_| {})
                .map_err(|f| format!("{}: {}", scenario.name, f.reason))?;
            println!(
                "  {:<14} {:>6} ms  {}",
                case.name,
                start.elapsed().as_millis(),
                result.summaries[0]
            );
        }
    }
    Ok(())
}

fn linux(case: Case, tree: &Path, binary: &Path, root_user: bool) -> Result<()> {
    let name = case.tool.name();
    let mut command = Command::new(binary);
    command.current_dir(tree).arg0(name).env("LC_ALL", "C");
    match case.tool {
        Tool::Grep(pattern) => command.args(["-Fl", pattern]),
        Tool::Wc => command.arg("-lw"),
    };
    command.args(case.paths);
    if root_user {
        // Root could read the mode-zero file. Run the reference unprivileged.
        command.gid(65534).uid(65534);
    }
    let start = Instant::now();
    let result = command.output()?;
    let elapsed = start.elapsed();
    let expected = case.expected();
    if result.status.code() != Some(expected.status as i32)
        || result.stdout != expected.stream(false).as_bytes()
        || result.stderr != expected.stream(true).as_bytes()
    {
        return Err(format!("{}: unexpected Linux {name} result {result:?}", case.name).into());
    }
    println!(
        "  {:<14} {:>6} µs  Exit {}. stdout {:?}, stderr {:?}. Child reaped.",
        case.name,
        elapsed.as_micros(),
        expected.status,
        expected.stream(false),
        expected.stream(true)
    );
    Ok(())
}

#[test]
fn search_rejects_an_unverified_release_before_extraction() {
    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    assert_eq!(
        run(&input).unwrap_err().to_string(),
        "expected the pinned sbase release or replay archive"
    );
}

#[test]
fn only_the_exact_archive_digest_selects_the_pattern_layout() {
    for (digest, directory, inline_pattern) in [
        (RELEASE, "sbase-0.1", false),
        (REPLAY, "sbase-replay", true),
    ] {
        assert_eq!(
            revision(digest).unwrap(),
            Revision {
                directory,
                inline_pattern
            }
        );
        assert!(revision(&digest[..63]).is_err());
        let mut altered = digest.to_owned();
        altered.replace_range(0..1, if digest.starts_with('0') { "1" } else { "0" });
        assert!(revision(&altered).is_err());
    }
}
