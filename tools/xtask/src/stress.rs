//! Exercise different bundles and prove that known mistakes fail for the
//! intended reason. Only a private copy under target is ever modified.

use crate::{Result, cargo, execute, test};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

// The checks boot runs alongside every selected scenario and can fail
// for the same reason. Only accept evidence from the requested boot.
fn guest_failed(output: &str, scenario: &str, reason: &str) -> bool {
    let mut lines = output.lines();
    lines.any(|line| line.strip_prefix("  FAIL  ") == Some(scenario))
        && lines
            .take_while(|line| line.starts_with("        "))
            .any(|line| line.contains(reason))
}

#[test]
fn a_failure_in_checks_cannot_stand_in_for_a_failed_program_boot() {
    let output = concat!(
        "  FAIL  program-forced-stop\n        | kest: fatal release\n",
        "  FAIL  checks\n        | kest: fatal root\n",
    );
    assert!(!guest_failed(output, "program-forced-stop", "fatal root"));
    assert!(guest_failed(output, "program-forced-stop", "fatal release"));
    assert!(!guest_failed(output, "program-example", "fatal root"));
}

pub fn run() -> Result<()> {
    let seed = env::var("KEST_SEED").map_or(Ok(1), |s| s.parse::<u64>())?;
    println!("Replay with KEST_SEED={seed} cargo xtask stress");
    test::run(None, None, None)?;

    let root = env::current_dir()?;
    for (command, summary) in [
        ("run", "Boot memory      Frames        KiB"),
        (
            "run test-image",
            "Example refused in the memory limit check",
        ),
        (
            "run example",
            "Example returned 42. Kest reclaimed 6 private frames (24 KiB). 0 held,",
        ),
        (
            "run rust",
            "Example returned 55. Kest reclaimed 6 private frames (24 KiB). 0 held,",
        ),
        (
            "run program target/kest/fibonacci.kex",
            "Returned 55. 6 private frames reclaimed, 0 held.",
        ),
        (
            "run recovery",
            concat!(
                "1. Loop    | Stopped at the timer deadline. 6 private frames reclaimed, 0 held.\n",
                "2. Example | Returned 42. 6 private frames reclaimed, 0 held."
            ),
        ),
    ] {
        let run = cargo()
            .current_dir(&root)
            .arg("xtask")
            .args(command.split_whitespace())
            .output()?;
        let stdout = String::from_utf8_lossy(&run.stdout);
        if !run.status.success() || !stdout.contains(summary) {
            print!("{stdout}{}", String::from_utf8_lossy(&run.stderr));
            return Err(
                format!("cargo xtask {command} did not report the expected summary").into(),
            );
        }
    }
    let copy = root
        .join("target/kest")
        .join(format!("stress-{}", std::process::id()));
    fs::create_dir(&copy)?;
    test::copy_sources(&root, &copy)?;
    if let Err(error) = exercise(&copy, &root, seed) {
        return Err(format!("{error} (copy retained in {})", copy.display()).into());
    }
    Ok(fs::remove_dir_all(copy)?)
}

fn inspection_failures(copy: &Path) -> Result<()> {
    for (args, name) in [
        (&["test", "guest", "program-example"][..], "program-example"),
        (
            &["test", "guest", "program-resident-b-first"],
            "program-resident-b-first",
        ),
        (&["test", "guest", "program-switch"], "program-switch"),
        (&["run"], "run"),
        (&["run", "test-image"], "run"),
        (&["run", "example"], "run"),
        (&["run", "rust"], "run"),
        (
            &["run", "program", "target/kest/fibonacci.kex"],
            crate::guest::SUPPLIED,
        ),
        (&["run", "recovery"], "program-recovery"),
    ] {
        let result = cargo().current_dir(copy).arg("xtask").args(args).output()?;
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        let logs = copy.join("target/kest/guests").join(name);
        let bytes = fs::read(logs.join("serial.log"))?;
        let serial = String::from_utf8_lossy(&bytes);
        let records = serial.lines().filter(|line| line.starts_with("kest: "));
        let reason = if matches!(args, ["run"] | ["run", "test-image"]) {
            "lost register dump"
        } else {
            "lost register dump. Private frame count unknown"
        };
        let reported = if args[0] == "test" {
            guest_failed(&stdout, name, reason)
                && guest_failed(&stdout, name, &format!("logs: {}", logs.display()))
                && !guest_failed(&stdout, name, "0 held")
        } else {
            stderr.contains(&format!("{reason}. Logs: {}", logs.display()))
                && !stdout.contains("0 held")
                && !stdout.contains("Boot memory")
        };
        let echoed = stdout.lines().filter_map(|line| {
            let line = line.strip_prefix("        | ").unwrap_or(line);
            line.starts_with("kest: ").then_some(line)
        });
        if result.status.code() != Some(1)
            || !reported
            || !serial.lines().any(|line| line == "kest: halt")
            || !records.eq(echoed)
        {
            print!("{stdout}{stderr}");
            return Err(format!("{args:?} lost evidence after inspection failed").into());
        }
        println!("  caught  {args:?}: {reason}");
    }
    Ok(())
}

fn reduced_failure(copy: &Path) -> Result<()> {
    let run = |op: &str, name: &str| {
        cargo()
            .current_dir(copy)
            .args(["xtask", "frames", op, name])
            .output()
    };
    let trace = "extent 1 130\ntake 8\nrelease 8\ntake 7\nmeasure\ntake 2\nrelease 7\nrelease 2\n";
    let reason = "Rotating measured step 1: premature exhaustion";
    fs::write(copy.join("input.trace"), trace)?;
    let reduced = run("reduce", "input.trace")?;
    if !reduced.status.success()
        || reduced.stdout != b"extent 1 130\ntake 7\nmeasure\ntake 2\n"
        || fs::read_to_string(copy.join("input.trace"))? != trace
    {
        return Err("did not isolate the failing pair of allocations".into());
    }
    fs::write(copy.join("small.trace"), reduced.stdout)?;
    for name in ["input.trace", "small.trace"] {
        let result = run("replay", name)?;
        if result.status.code() != Some(1)
            || !String::from_utf8_lossy(&result.stderr).contains(reason)
        {
            return Err(format!("{name} did not reproduce {reason}").into());
        }
    }
    println!("  caught  frame replay: {reason}");
    Ok(())
}

fn mutate(source: &str, from: &str, to: &str) -> Option<String> {
    // A target can start inside a line. Only indentation after a
    // matched newline may vary, never the bytes within an instruction.
    let mut lines = from.split_inclusive('\n');
    let first = lines.next()?;
    let mut sites = source.match_indices(first).filter_map(|(start, _)| {
        let mut rest = &source[start + first.len()..];
        for line in lines.clone() {
            let indent = [' ', '\t'];
            rest = rest
                .trim_start_matches(indent)
                .strip_prefix(line.trim_start_matches(indent))?;
        }
        Some(start..source.len() - rest.len())
    });
    let site = sites.next()?;
    if sites.next().is_some() || from == to || &source[site.clone()] == to {
        return None;
    }
    let mut changed = source.to_owned();
    changed.replace_range(site, to);
    Some(changed)
}

#[test]
fn stress_mutations_ignore_indentation_but_require_one_site() {
    let from = "pop r12\n    pop r11";
    let to = "pop r12\n    xor r12d, r12d\n    pop r11";
    let source = "    pop r12\n\tpop r11\n    pop r10\n";
    assert_eq!(
        mutate(source, from, to).unwrap(),
        format!("    {to}\n    pop r10\n")
    );
    assert!(mutate(&format!("{source}{from}"), from, to).is_none());
    assert!(mutate("pop r12\n    pop r10", from, to).is_none());
    assert!(mutate("pop r12\n    nop\n    pop r11", from, to).is_none());
    assert!(mutate("pop r12\n    pop r 11", from, to).is_none());
    assert!(mutate("pop r12\n\tpop r11", from, "pop r12\n\tpop r11").is_none());
    assert!(mutate(from, from, from).is_none());
}

fn replace(copy: &Path, file: &str, from: &str, to: &str) -> Result<(PathBuf, String)> {
    let path = copy.join(file);
    let source = fs::read_to_string(&path)?;
    let changed = mutate(&source, from, to)
        .ok_or_else(|| format!("expected one mutation site in {file}: {from}"))?;
    fs::write(&path, changed)?;
    Ok((path, source))
}

pub(super) fn rotate(copy: &Path) -> Result<(PathBuf, String)> {
    replace(
        copy,
        "kernel/core/src/bitmap.rs",
        "const ROTATE: bool = false;",
        "const ROTATE: bool = true;",
    )
}

fn exercise(copy: &Path, base: &Path, seed: u64) -> Result<()> {
    let bundle = copy.join("boot/bundle.txt");
    let original = fs::read(&bundle)?;
    // Partial words, an arbitrary length and the last byte before a full page.
    const PAGE: usize = crate::observe::PAGE;
    for size in [7, 9, 1 + seed as usize % PAGE, PAGE - 1] {
        let bytes: Vec<_> = seed.to_le_bytes().into_iter().cycle().take(size).collect();
        fs::write(&bundle, bytes)?;
        println!("\nBundle of {size} bytes");
        execute(cargo().current_dir(copy).args(["xtask", "test", "guest"]))?;
    }
    fs::write(bundle, original)?;

    let change = |file: &str, from: &str, to: &str| replace(copy, file, from, to);

    // Moving on to the next word delays reuse and spreads the program's
    // frames apart. Every guest run also includes the frame checks.
    println!("\nRotate the frame pool's search after every allocation");
    let (path, source) = rotate(copy)?;
    execute(
        cargo()
            .current_dir(copy)
            .args(["xtask", "test", "guest", "program"]),
    )?;
    fs::write(path, source)?;

    let challenge = |file: &str, from: &str, to: &str, args: &[&str], reason: &str| -> Result<()> {
        let (path, source) = change(file, from, to)?;
        let mut command = cargo();
        command.current_dir(copy).arg("xtask");
        if !args.starts_with(&["run"]) {
            command.arg("test");
        }
        let result = command.args(args).output()?;
        let output = String::from_utf8_lossy(&result.stdout);
        let errors = String::from_utf8_lossy(&result.stderr);
        let caught = match args {
            ["guest", scenario] => guest_failed(&output, scenario, reason),
            ["run", "test-image"] => errors.contains(reason) && !output.contains("0 held"),
            _ => output.contains(reason) || errors.contains(reason),
        };
        if result.status.code() != Some(1) || !caught {
            print!("{output}{errors}");
            return Err(format!("mutation in {file} did not fail with `{reason}`").into());
        }
        fs::write(path, source)?;
        println!("  caught  {file}: {reason}");
        Ok(())
    };

    println!("\nDeliberate regressions");
    // A plausible memory or reclamation record cannot establish success
    // if the runner loses the final machine state.
    let (path, source) = change(
        "tools/xtask/src/qemu.rs",
        "inspect(monitor, dump, &records)",
        r#"if guest.name == "run" || guest.purpose == Purpose::Program || matches!(guest.test, Some(Test::Check(_))) { return Err("lost register dump".into()); }
           inspect(monitor, dump, &records)"#,
    )?;
    inspection_failures(copy)?;
    fs::write(path, source)?;
    let (path, source) = change(
        "kernel/core/src/frames.rs",
        "let mut reads = 0;",
        "if order == Search::Rotating && self.allocated() > 0 { return (Err(Exhausted), 0); }
         let mut reads = 0;",
    )?;
    reduced_failure(copy)?;
    fs::write(path, source)?;
    challenge(
        "kernel/core/src/frames.rs",
        "self.free += 1;",
        "self.free += 2;",
        &["host"],
        "mixed_requests_match_a_set_of_free_frames ... FAILED",
    )?;
    challenge(
        "kernel/core/src/frames/tests.rs",
        "fn all_or_nothing_allocation_rolls_back",
        "#[ignore]\nfn all_or_nothing_allocation_rolls_back",
        &["host"],
        "all_or_nothing_allocation_rolls_back_when_frames_run_out ... ignored",
    )?;
    challenge(
        "kernel/core/src/limine.rs",
        "1..=PAGE_SIZE",
        "2..=PAGE_SIZE",
        &["guest", "bundle-one-byte"],
        "reject module-size",
    )?;
    challenge(
        "kernel/src/memory.rs",
        "managed: inventory.frames,",
        "managed: 1,",
        &["guest", "boot"],
        "implausible counts",
    )?;
    challenge(
        "kernel/src/memory.rs",
        "extents: inventory.extents.len(),",
        "extents: inventory.extents.len() + 1,",
        &["guest", "boot"],
        "loader map yields",
    )?;
    challenge(
        "kernel/src/arch/x86_64/serial.rs",
        "u64::MAX.ilog10() as usize + 1",
        "u64::MAX.ilog10() as usize",
        &["guest", "serial-numbers"],
        " 8446744073709551615 hex=",
    )?;
    challenge(
        "kernel/src/fatal.rs",
        "address.to_be_bytes()",
        "address.to_le_bytes()",
        &["guest", "fault-write-to-code"],
        "unexpected write-to-code report",
    )?;
    // Spoil one frame after the last write. The kernel must reject each
    // change before publishing the root, including a writable code page.
    let readback = "self.matches(&frames[CODE_SLOT], code())";
    for damage in [
        "self.write(&mut frames[CODE_SLOT], repeat_n(0, ENTRIES));",
        "self.write(&mut frames[STACK_SLOT], code());",
        "self.write(&mut frames[Table::Pt.slot()], plan.entries(Table::Pt)
            .map(|entry| if entry == 0 { 0 } else { entry | 2 }));",
    ] {
        challenge(
            "kernel/src/memory/program.rs",
            readback,
            &format!("{damage} {readback}"),
            &["guest", "program-example"],
            "kest: reject program-space",
        )?;
    }
    // Change the plan itself so both the writes and the kernel's readback
    // agree on the same mistake. Only the runner sees the discrepancy.
    const PLAN: &str = "kernel/core/src/paging/user.rs";
    challenge(
        PLAN,
        "(Table::Pt, STACK_PAGE)",
        "(Table::Pt, 2 | STACK_PAGE)",
        &["guest", "program-example"],
        "unexpected mapping in slot 2",
    )?;
    challenge(
        PLAN,
        "READ_EXECUTE | USER,",
        "READ_EXECUTE | USER | 2,",
        &["guest", "program-example"],
        "expected a frame with flags 0x25 in slot 1",
    )?;
    // Preserve the reported outcome and change the evidence. Return 42 without
    // touching the stack, then fault one byte into the kernel image.
    const SCENARIOS: &str = "tools/xtask/src/guest.rs";
    challenge(
        SCENARIOS,
        r"\xbc\x08\x30\0\0\x6a\x2a\x58",
        r"\xbc\x08\x30\0\0\xb0\x2a\x90",
        &["guest", "program-access-stack"],
        "unexpected contents of the program stack",
    )?;
    challenge(
        SCENARIOS,
        r"\x8a\x04\x25\0\0\0\x80",
        r"\x8a\x04\x25\x01\0\0\x80",
        &["guest", "program-access-kernel"],
        "expected a page fault at 0xffffffff80000000",
    )?;
    challenge(
        SCENARIOS,
        r"\xbc\0\0\0\0\xfd\x0f\x0b",
        r"\x90\x90\x90\x90\x90\xfd\x0f\x0b",
        &["guest", "program-fault-without-stack"],
        "expected user RSP=0x0, QEMU saw 0x4000",
    )?;
    // The original example's records and memory are identical if the
    // kernel simply returns 42 without running a single user instruction.
    const USER: &str = "kernel/src/arch/x86_64/user.s";
    challenge(
        USER,
        "kest_run_program:\n",
        "kest_run_program:\n    mov eax, 42\n    ret\n",
        &["guest", "program-example"],
        "expected one QEMU interrupt 0x80",
    )?;
    // A timer return without IRQ0 in service must never count as a stop.
    challenge(
        USER,
        "kest_run_program:\n",
        "kest_run_program:\n    mov rax, {timer_return}\n    ret\n",
        &["guest", "program-forced-stop"],
        "phase=ready panic at kernel/src/arch/x86_64/mod.rs:",
    )?;
    // Replacing STD with NOP leaves the records and loop address unchanged.
    challenge(
        "tools/xtask/src/observe.rs",
        r"\xfd\xeb\xfe",
        r"\x90\xeb\xfe",
        &["guest", "program-forced-stop"],
        "expected the timer at the user loop with IF and DF set",
    )?;
    // The same invalid opcode is fatal inside the kernel. Before IRETQ
    // the launch is already suspended. After a program fault the kernel
    // must still be able to report a failure of its own.
    for (point, fault) in [("iretq", "ud2"), ("mov cr3, rdx", "mov cr3, rdx\n    ud2")] {
        challenge(
            USER,
            point,
            fault,
            &["guest", "program-fault-invalid-opcode"],
            "phase=ready exception vector=6 rip=ffffffff",
        )?;
    }
    // The invalid handle comes first. Faking its reply leaves the
    // buffer, final exit and all records unchanged.
    let gate = "kernel/src/arch/x86_64/exception.rs";
    let denied = "Err(AppendError::Denied) => 1,";
    challenge(
        gate,
        denied,
        "Err(AppendError::Denied) => u64::from(handle == 1),",
        &["guest", "program-output-limit"],
        "wrong output reply at 0x100f",
    )?;
    // Renewing only denied requests lets the peer reach its fifth
    // append instead of taking the timer in its fourth delay.
    challenge(
        gate,
        denied,
        "Err(AppendError::Denied) => { super::timer::arm(); 1 },",
        &["guest", "program-output-deadline"],
        "missing hardware timer interrupt",
    )?;
    // The software balance can decrease even if the PIT always
    // reloads a full turn. Require readback before entering user mode.
    challenge(
        "kernel/src/arch/x86_64/timer.rs",
        "(ticks as u16).to_le_bytes()",
        "[0, 0]",
        &["guest", "checks"],
        "phase=ready panic at kernel/src/arch/x86_64/timer.rs:",
    )?;
    // Reversing each word preserves the newline count and all records.
    challenge(
        gate,
        "*register = word;",
        "*register = word.swap_bytes();",
        &["guest", "program-service-17"],
        "service data differs from input",
    )?;
    // Without request matching the old prefix is accepted first. The
    // client sees six old newlines and nineteen fresh ones instead of 29.
    challenge(
        "kernel/core/src/service.rs",
        "generation != self.generation || client.generation != self.generation",
        "client.generation != self.generation",
        &["guest", "program-service-recovery"],
        "expected exit value 29, QEMU saw 25",
    )?;
    // Returning busy while dropping the outstanding use still lets
    // both clients finish. The service can no longer retire that use.
    challenge(
        "kernel/core/src/service/shared.rs",
        "if port.charged() && client.may_read(handle) {",
        "if port.charged() && client.may_read(handle) { port.phase = Phase::Idle;",
        &["guest", "program-service-workloads"],
        "wrong service request or reply at 0x1053",
    )?;
    // A denial must leave all eight data registers untouched even
    // when the exit code and diagnostic still match the Linux tool.
    challenge(
        "kernel/src/arch/x86_64/mod.rs",
        "Err(status) => context.reply(status),",
        "Err(status) => { context.complete_read(kest_kernel_core::service::Reply::Data([1;8])); context.reply(status) },",
        &["guest", "program-search-native-denied"],
        "program resumed with a different R8",
    )?;
    // Reporting the right paths still fails if a later match erases
    // the error status from an earlier operand.
    challenge(
        "user/search/native.c",
        "if (status != 2)",
        "if (status <= 2)",
        &["guest", "program-search-native-continue"],
        "expected exit value 2, QEMU saw 0",
    )?;
    // The client never sees the rest of the sector. Only independent
    // inspection can distinguish this disk from the right one.
    challenge(
        "tools/xtask/src/guest/storage.rs",
        "file.resize(1024, 0xa5);",
        "file.resize(1024, 0xa4);",
        &["guest", "program-storage-17"],
        "unexpected device frame byte at offset 576",
    )?;
    // Releasing the provider's frames must leave the transfer charged.
    challenge(
        "kernel/core/src/service/project.rs",
        "slot.held() || self.transfer == Some(slot.request)",
        "slot.held()",
        &["guest", "project-recovery-serial"],
        "incorrect project charge at retirement boundary",
    )?;
    // A stale release can return success without changing the final bytes.
    challenge(
        "kernel/core/src/service/project.rs",
        "if self.closed || self.provider == 0 {",
        "if self.replaced && handle == RELEASE && id == 3 { return Err(0); }
         if self.closed || self.provider == 0 {",
        &["guest", "project-recovery-virtio"],
        "incorrect continuation or return value, expected 18446744073709551615",
    )?;
    // A repeated device acknowledgement cannot authorise a restart.
    challenge(
        "tools/xtask/src/guest/project.rs",
        "Some((!3u64).to_le_bytes().to_vec())",
        "Some(3u64.to_le_bytes().to_vec())",
        &["guest", "project-recovery-virtio"],
        "| kest: reject input-length",
    )?;
    // The project object ends nine bytes into its last sector.
    challenge(
        "tools/xtask/src/qemu.rs",
        "file.write_all(&[0xa5; 512][..padding])?;",
        "file.write_all(&[0xa4; 512][..padding])?;",
        &["guest", "project-virtio-short"],
        "unexpected device frame byte at offset 521",
    )?;
    // An uncertain reset after submission must stop the check before
    // any buffer can return to the pool, even after a valid completion.
    challenge(
        "kernel/src/storage.rs",
        "let frame = queue.retire(device.reset())?;",
        "let mut reset = device.reset(); reset.enabled = 1; let frame = queue.retire(reset)?;",
        &["guest", "program-storage-interrupt"],
        "kest: reject block-active",
    )?;
    // A wrong reply can leave both children and every record unchanged.
    challenge(
        "kernel/src/prompt.rs",
        "reply = Some(results[launches]);",
        "reply = Some(results[launches] ^ 1);",
        &["guest", "program-prompt"],
        "wrong prompt request or reply at 0x1020",
    )?;
    challenge(
        "kernel/src/prompt.rs",
        "reply = Some(results[launches]);",
        "reply = Some(results[launches] ^ 1);",
        &["guest", "program-session-reverse"],
        "wrong command byte or reply",
    )?;
    // A denial can still disclose data while the exit value, serial
    // records and frame charges all agree.
    challenge(
        "kernel/src/arch/x86_64/mod.rs",
        "Err(reply) => context.reply(reply),",
        "Err(reply) => context.data(reply, [1; 8]),",
        &["guest", "program-session-input-deadline"],
        "service data differs from input",
    )?;
    // Hold one frame only while waiting after the deadline. Leave its
    // bytes, the serial records and the final pool bitmap unchanged.
    let (path, source) = change(
        "kernel/src/memory/window.rs",
        "    /// Take one zeroed frame.",
        "    pub(crate) fn hold(&mut self) -> Frame { self.pool.allocate(|_| {}).unwrap() }",
    )?;
    challenge(
        "kernel/src/prompt.rs",
        "let byte = match input(TIMEOUT) {",
        r#"let held = (commands == 2).then(|| frames.hold());
           let result = input(TIMEOUT);
           if let Some(frame) = held { frames.release(frame); }
           let byte = match result {"#,
        &["guest", "program-session-recovery"],
        "pool bitmap disagrees with live frames",
    )?;
    fs::write(path, source)?;
    // Advance the Fibonacci sequence by one term without changing the entry code.
    challenge(
        "user/fibonacci.rs",
        "(0u32, 1u32)",
        "(1u32, 1u32)",
        &["guest", "program-rust"],
        "expected exit value 55, QEMU saw 89",
    )?;
    // Run the program, but replace its result. Catch both a wrong record
    // and a correct-looking record that disagrees with the CPU.
    let fixed = "mov eax, 42";
    challenge(
        USER,
        "mov eax, eax",
        fixed,
        &["guest", "program-return-max"],
        r#"expected ["exit value=4294967295"], found ["exit value=42"]"#,
    )?;
    let (path, source) = change("user/return-42.s", fixed, "mov eax, 41")?;
    challenge(
        USER,
        "mov eax, eax",
        fixed,
        &["guest", "program-example"],
        "expected exit value 42, QEMU saw 41",
    )?;
    challenge(
        USER,
        "mov eax, eax",
        fixed,
        &["guest", "program-recovery"],
        "expected exit value 42, QEMU saw 41",
    )?;
    fs::write(path, source)?;
    const POOL: &str = "kernel/core/src/frames.rs";
    // Leave five frames for B. A must still run and reclaim its own six
    // before the isolated check can report the refusal.
    challenge(
        POOL,
        "let words = &self.storage.words[..self.word_count];",
        "if self.allocated() >= 19 { return Err(Exhausted); } let words = &self.storage.words[..self.word_count];",
        &["guest", "program-resident-a-first"],
        "test check program-resident-a-first failed: pool-exhausted",
    )?;
    // A failed readback with both programs resident must end the boot.
    challenge(
        "kernel/src/memory/program.rs",
        readback,
        &format!("self.allocated() != 20 && {readback}"),
        &["guest", "program-resident-a-first"],
        "kest: reject program-space",
    )?;
    // After the first exit, lose the outstanding charges in the bitmap
    // while preserving the free count. Trap just before the second entry
    // so a late failure during release cannot pass for a pre-entry check.
    let enter = "let result = unsafe {";
    let (path, source) = change(
        "kernel/src/memory/program.rs",
        enter,
        &format!("assert!(frames.allocated() != 14); {enter}"),
    )?;
    challenge(
        POOL,
        "for frame in frames.into_iter().rev() {\n            self.release(frame);\n        }",
        "for frame in frames.into_iter().rev() { self.release(frame); }
         if N == 6 && self.allocated() == 14 { self.storage.words.fill(u64::MAX); }",
        &["guest", "program-resident-b-first"],
        "phase=ready panic at kernel/core/src/frames.rs:",
    )?;
    fs::write(path, source)?;
    // Count the six private frames without returning any of their bits
    // on each path back from user mode.
    let release = "for frame in frames.into_iter().rev() {";
    let recovery = [
        "program-example",
        "program-fault-without-stack",
        "program-forced-stop",
    ];
    for scenario in recovery {
        challenge(
            POOL,
            release,
            &format!("if N == 6 {{ self.free += 6; return; }} {release}"),
            &["guest", scenario],
            "phase=ready panic at kernel/core/src/program.rs:",
        )?;
    }
    // Trap at the first attempt to return the reservation. A bad root
    // or a live window must stop the kernel *before* it gets this far.
    let (path, source) = change(POOL, release, &format!("assert!(N != 6); {release}"))?;
    let restore = "mov cr3, rdx";
    for scenario in recovery {
        challenge(
            USER,
            restore,
            "nop",
            &["guest", scenario],
            "phase=ready panic at kernel/src/arch/x86_64/mod.rs:",
        )?;
        // Leave a read-only link to the private root in the last window slot.
        challenge(
            USER,
            restore,
            &format!(
                "{restore}\n    or rcx, 0x21\n    bts rcx, 63\n    mov [rip + KEST_WINDOW_TABLE + 4088], rcx"
            ),
            &["guest", scenario],
            "phase=ready panic at kernel/src/memory/window.rs:",
        )?;
    }
    fs::write(path, source)?;
    const CHECKS: &str = "kernel/src/selftest/checks.rs";
    challenge(
        CHECKS,
        "order.reverse();",
        "order.reverse(); order.reverse();",
        &["guest", "program-resident-b-first"],
        "unexpected CPU state at program entry",
    )?;
    // These mutations still print the expected pauses and stops. Require
    // the first instruction after resuming to carry the interrupted state.
    challenge(
        "kernel/src/memory/program.rs",
        "self.turns = left;",
        "self.turns = left; self.context = arch::Context::INITIAL;",
        &["guest", "program-switch"],
        "unexpected RIP for counter",
    )?;
    challenge(
        USER,
        "pop r12\n    pop r11",
        "pop r12\n    xor r12d, r12d\n    pop r11",
        &["guest", "program-switch"],
        "unexpected R12 for counter",
    )?;
    // Swapping two saved registers or clearing one must fail even when
    // neither register participates in the counting loop.
    challenge(
        USER,
        "pop r14\n    pop r13\n    pop r12\n    pop r11",
        "pop r13\n    pop r14\n    pop r12\n    pop r11",
        &["guest", "program-switch"],
        "unexpected R13 for counter",
    )?;
    challenge(
        USER,
        "pop rbx\n    pop rax",
        "pop rbx\n    xor ebx, ebx\n    pop rax",
        &["guest", "program-switch"],
        "unexpected RBX for counter",
    )?;
    // Dropping the partial sum leaves a valid exit instruction and the
    // right stack. Catch the loss at the first resumed instruction.
    challenge(
        USER,
        "pop rax\n    iretq",
        "pop rax\n    xor eax, eax\n    iretq",
        &["guest", "program-survives-forced-stop"],
        "survivor resumed with a different RAX",
    )?;
    // Even a correct result cannot substitute for both private stacks.
    challenge(
        "kernel/src/memory/program.rs",
        "inspect(frames, &self.prepared.0, outcome);",
        "inspect(frames, &self.prepared.0, outcome);
         if matches!(outcome, Outcome::Exit(_)) {
             frames.write(&mut self.prepared.0.frames[STACK_SLOT], repeat_n(0, ENTRIES));
         }",
        &["guest", "program-survives-fault"],
        "unexpected contents of the program stack",
    )?;
    // The loop in the test image must supply its own timer evidence.
    challenge(
        CHECKS,
        r"\xfd\xeb\xfe",
        r"\x90\xeb\xfe",
        &["guest", "program-recovery"],
        "expected the timer at the user loop with IF and DF set",
    )?;
    // Initialise the primary controller only once. Reloading the timer
    // alone leaves the previous launch's edge latched across the next IRETQ.
    let skip_reset = "use core::sync::atomic::{AtomicBool, Ordering};
        static FIRST: AtomicBool = AtomicBool::new(true);
        if FIRST.swap(false, Ordering::Relaxed) { write(PIC_COMMAND, INIT); }";
    for event in ["exit", "fault"] {
        challenge(
            "kernel/src/arch/x86_64/timer.rs",
            "write(PIC_COMMAND, INIT);",
            skip_reset,
            &["guest", "checks"],
            &format!(
                "| kest: test check pending-stop-after-{event} failed: the pending stop interrupted the example"
            ),
        )?;
    }
    challenge(
        "kernel/src/arch/x86_64/timer.rs",
        "write(PIC_COMMAND, INIT);",
        skip_reset,
        &["guest", "program-survives-fault"],
        "| kest: stopped reason=deadline",
    )?;
    // Reading in-service interrupts instead of pending requests must
    // fail the setup even though the next example could still return 42.
    challenge(
        CHECKS,
        "const READ_REQUESTS: u8 = 0x0a;",
        "const READ_REQUESTS: u8 = 0x0b;",
        &["guest", "checks"],
        "test check pending-stop-after-exit failed: IRQ0 never became pending",
    )?;
    // A late check can roll back the count after clearing private frames.
    challenge(
        "kernel/core/src/program.rs",
        "return Err(Refusal::MemoryLimit);",
        "if let Ok(frame) = pool.allocate(clear) { pool.release(frame); }
         return Err(Refusal::MemoryLimit);",
        &["host"],
        "the_allowance_covers_all_private_frames_before_any_are_cleared ... FAILED",
    )?;
    // With only five allocations left after boot, the distinct-frame check
    // must return its partial claims. A launch that fits its allowance must
    // report pool exhaustion and return its partial claims too.
    for (scenario, evidence) in [
        (
            "checks",
            "| kest: test check frames-are-zeroed-on-reuse ok frame=",
        ),
        ("program-example", "claimed=0 reason=pool-exhausted"),
    ] {
        challenge(
            POOL,
            "let words = &self.storage.words[..self.word_count];",
            "if self.allocated() >= 13 { return Err(Exhausted); } let words = &self.storage.words[..self.word_count];",
            &["guest", scenario],
            evidence,
        )?;
    }
    // Program reuse: verify incomplete dirtying, pre-launch readback and
    // user-mode scanning of the very last bit of the reused stack frame.
    challenge(
        CHECKS,
        r#"b"\xbf\0\x30\0\0\xb9\0\x02\0\0"#,
        r#"b"\xbf\0\x30\0\0\xb9\xff\x01\0\0"#,
        &["guest", "checks"],
        "a check did not pass: `test check reused-program-frame-starts-zeroed failed: the first program did not dirty its stack`",
    )?;
    challenge(
        CHECKS,
        "reservation.program = reader;",
        "reservation.program = reader; frames.write(&mut reservation.frames[user::STACK_SLOT], repeat_n(PATTERN, ENTRIES));",
        &["guest", "checks"],
        "a check did not pass: `test check reused-program-frame-starts-zeroed failed: a reused program stack was not zeroed before launch`",
    )?;
    challenge(
        "kernel/src/memory/program.rs",
        "if self.populate(&mut reservation, read) {\n            Ok(Prepared(reservation))",
        "if self.populate(&mut reservation, read) {\n            self.write(&mut reservation.frames[STACK_SLOT], repeat_n(0, ENTRIES - 1).chain([1_u64 << 63]));\n            Ok(Prepared(reservation))",
        &["guest", "checks"],
        "a check did not pass: `test check reused-program-frame-starts-zeroed failed: the second program saw nonzero memory`",
    )?;
    // Leaving the saved launch pointer behind passes every single-program
    // boot and fails only when a second program launches in the same boot.
    challenge(
        USER,
        "xchg [rip + .Lkernel_stack], rdx",
        "mov rdx, [rip + .Lkernel_stack]",
        &["guest", "checks"],
        "phase=ready exception vector=6 rip=ffffffff",
    )?;
    // Leave the saved stack slot nonzero only on a timer return. Launching
    // the next program must now trip the nested-launch guard.
    challenge(
        USER,
        "xor edx, edx\n    xchg [rip + .Lkernel_stack], rdx",
        "xor edx, edx\n    bt rax, 33\n    setc dl\n    xchg [rip + .Lkernel_stack], rdx",
        &["guest", "checks"],
        "phase=ready exception vector=6 rip=ffffffff",
    )?;
    challenge(
        CHECKS,
        r#"(b"\xbc\0\0\0\0\xfd\x0f\x0b", 6),"#,
        r#"(b"\xb8\x2a\0\0\0\xcd\x80", 6),"#,
        &["guest", "checks"],
        "a check did not pass: `test check second-program-runs-after-fault failed: the first program did not fault as expected`",
    )?;
    challenge(
        CHECKS,
        r#"const EXAMPLE: &[u8] = b"\xb8\x2a\0\0\0\xcd\x80";"#,
        r#"const EXAMPLE: &[u8] = b"\xb8\x29\0\0\0\xcd\x80";"#,
        &["guest", "checks"],
        "a check did not pass: `test check second-program-runs-after-fault failed: the example did not return 42 after a fault`",
    )?;
    // Leak a single frame only on a vector exercised by the repeated-launch check.
    challenge(
        "kernel/src/memory/program.rs",
        "inspect(frames, &self.prepared.0, outcome);",
        "inspect(frames, &self.prepared.0, outcome);\n        if outcome == Outcome::Fault(13) { let _ = frames.allocate(); }",
        &["guest", "checks"],
        "a check did not pass: `test check repeated-launches-do-not-leak-frames failed: program frames were not reclaimed`",
    )?;
    challenge(
        CHECKS,
        "if frames.free() != start_free || frames.allocated() != start_allocated {",
        "let _ = frames.allocate();\n            if frames.free() != start_free || frames.allocated() != start_allocated {",
        &["guest", "checks"],
        "a check did not pass: `test check repeated-launches-do-not-leak-frames failed: a repeated launch changed the starting frame count`",
    )?;
    // Dirt before the check must surface the kernel's reason. Dirt after
    // it must still be caught independently in physical memory at halt.
    let check = "let clean = frames.matches(&frame, repeat_n(0, ENTRIES));";
    let dirty = "frames.write(&mut frame, repeat_n(DIRT, ENTRIES));";
    for args in [["guest", "checks"], ["run", "test-image"]] {
        challenge(
            CHECKS,
            check,
            &format!("{dirty} {check}"),
            &args,
            "a check did not pass: `test check frames-are-zeroed-on-reuse failed: a reused frame kept its previous contents`",
        )?;
        challenge(
            CHECKS,
            check,
            &format!("{check} {dirty}"),
            &args,
            "reused frame contains nonzero bytes",
        )?;
    }
    const FAULTS: &str = "kernel/src/selftest/faults.rs";
    // The user fetch faults in exactly the same way. Only the CPU's
    // saved frame reveals that it came from a different stack pointer.
    challenge(
        FAULTS,
        "\"push 0\",",
        "\"push 16\",",
        &["guest", "fault-user-entry"],
        "unexpected frame on the entry stack",
    )?;
    challenge(
        FAULTS,
        "Fault::Write(image::rodata_start)",
        "Fault::Write(image::start)",
        &["guest", "fault-write-to-constants"],
        "unexpected write-to-constants report",
    )?;
    challenge(
        FAULTS,
        "    (\"write-to-constants\", Fault::Write(image::rodata_start)),\n",
        "",
        &["--against", base.to_str().ok_or("non-UTF-8 checkout")?],
        "missing tests from the base checkout:\nscenario fault-write-to-constants",
    )
}
