//! Booting an image on the reference machine.
//!
//! The reference machine is QEMU's `q35` board with one emulated CPU,
//! 256 MiB of RAM, UEFI firmware and a serial port. This file is its
//! definition. Every boot starts from a fresh run directory: a new copy of
//! the firmware variables and a boot partition that QEMU synthesises from
//! plain files. Nothing a previous run left behind can influence the next.

use crate::{Result, guest};
pub use kest_kernel_core::limine::Purpose;
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

pub const MEMORY_MIB: u32 = 256;
const QEMU: &str = "qemu-system-x86_64";
/// How long the kernel has to write its final record.
const DEADLINE: Duration = Duration::from_secs(60);
/// How long the CPU has to stop after the final record.
const HALT_DEADLINE: Duration = Duration::from_secs(2);
/// Every record starts with this prefix on a line of its own.
const PREFIX: &str = "kest: ";

/// Where supported Linux distributions install OVMF (UEFI firmware) and its
/// variable template.
const FIRMWARE: [(&str, &str); 3] = [
    // Debian and Ubuntu.
    (
        "/usr/share/OVMF/OVMF_CODE_4M.fd",
        "/usr/share/OVMF/OVMF_VARS_4M.fd",
    ),
    // Fedora.
    (
        "/usr/share/edk2/ovmf/OVMF_CODE.fd",
        "/usr/share/edk2/ovmf/OVMF_VARS.fd",
    ),
    // Arch.
    (
        "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
        "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
    ),
];

/// The test image can run one check in isolation or trigger one fault.
pub enum Test<'a> {
    Check(&'a str),
    Fault(&'a str),
    Storage { interrupt: bool },
}

#[derive(Debug, Eq, PartialEq)]
pub enum Clock {
    Host,
    Instructions,
}

/// One boot of one image.
pub struct Guest<'a> {
    /// Names the run directory under `target/kest/guests`.
    pub name: &'a str,
    /// The verified UEFI loader, from [`crate::limine::loader`].
    pub loader: &'a Path,
    pub kernel: &'a Path,
    /// The bundle, or `None` to boot without a module.
    pub bundle: Option<&'a [u8]>,
    /// The loader selects whether and how to run this bundle.
    pub purpose: Purpose,
    pub clock: Clock,
    pub memory_mib: u32,
    pub test: Option<Test<'a>>,
    pub disk: Option<&'a [u8]>,
}

impl Guest<'_> {
    fn directory(&self) -> PathBuf {
        Path::new("target/kest/guests").join(self.name)
    }

    pub fn trace(&self) -> PathBuf {
        self.directory().join("program.log")
    }
}

/// How a boot ended.
#[derive(Debug, Eq, PartialEq)]
pub enum End {
    /// The kernel wrote a final record and the CPU is halted.
    Halted,
    /// The kernel wrote a final record but the CPU kept running.
    Running,
    /// QEMU exited on its own, as it does when the guest resets.
    Exited,
    /// No final record arrived before the deadline.
    TimedOut,
    /// The runner lost access to the machine state or serial stream.
    Failed(String),
}

fn boot_end(end: Result<End>, serial: std::io::Result<()>) -> End {
    match (end, serial) {
        (Err(error), _) => End::Failed(error.to_string()),
        (_, Err(error)) => End::Failed(error.to_string()),
        (Ok(end), Ok(())) => end,
    }
}

#[test]
fn a_serial_error_fails_the_boot_without_hiding_an_inspection_error() {
    let serial = || Err(std::io::Error::other("serial failed"));
    assert_eq!(
        boot_end(Ok(End::Halted), serial()),
        End::Failed("serial failed".into())
    );
    assert_eq!(
        boot_end(Err("inspection failed".into()), serial()),
        End::Failed("inspection failed".into())
    );
}

pub struct Outcome {
    /// Every record in order, without the `kest: ` prefix.
    pub records: Vec<String>,
    pub end: End,
    /// Holds `serial.log` and `qemu.log` for this run.
    pub directory: PathBuf,
}

/// A record after which the kernel does nothing but halt.
pub fn is_final(record: &str) -> bool {
    record == "halt" || record.starts_with("reject ") || record.starts_with("fatal ")
}

/// The version line of the installed emulator.
pub fn version() -> Result<String> {
    let output = Command::new(QEMU)
        .arg("--version")
        .output()
        .map_err(|error| format!("cannot run {QEMU}: {error} (install QEMU for x86-64)"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().next().unwrap_or("unknown QEMU").to_owned())
}

fn firmware() -> Result<(PathBuf, PathBuf)> {
    let overrides = (env::var_os("KEST_OVMF_CODE"), env::var_os("KEST_OVMF_VARS"));
    if let (Some(code), Some(variables)) = overrides {
        return Ok((code.into(), variables.into()));
    }
    FIRMWARE
        .iter()
        .map(|(code, variables)| (PathBuf::from(code), PathBuf::from(variables)))
        .find(|(code, variables)| code.is_file() && variables.is_file())
        .ok_or_else(|| {
            "no UEFI firmware found: install OVMF, or set KEST_OVMF_CODE and KEST_OVMF_VARS \
             to the firmware image and its variable template"
                .into()
        })
}

/// QEMU splits option values at commas; escape each comma by doubling it.
fn option(path: &Path) -> Result<String> {
    let text = path.to_str().ok_or("paths passed to QEMU must be UTF-8")?;
    Ok(text.replace(',', ",,"))
}

/// Lay out a fresh run directory and return it with the command that boots
/// it.
fn prepare(guest: &Guest<'_>) -> Result<(PathBuf, Command)> {
    // Both names end up in a path or a QEMU option.
    if !guest::is_name(guest.name) {
        return Err(format!("`{}` is not a scenario name", guest.name).into());
    }
    let selection = match guest.test {
        Some(Test::Check(name)) => Some(("check", name)),
        Some(Test::Fault(name)) => Some(("fault", name)),
        Some(Test::Storage { interrupt }) => Some((
            "check",
            if interrupt {
                "program-storage-interrupt"
            } else {
                "program-storage"
            },
        )),
        None => None,
    };
    if let Some((kind, name)) = selection
        && !guest::is_name(name)
    {
        return Err(format!("`{name}` is not a {kind} name").into());
    }
    let directory = env::current_dir()?.join(guest.directory());
    if directory.try_exists()? {
        fs::remove_dir_all(&directory)?;
    }
    let partition = directory.join("esp");
    fs::create_dir_all(partition.join("EFI/BOOT"))?;
    fs::create_dir_all(partition.join("kest"))?;
    fs::copy(guest.loader, partition.join("EFI/BOOT/BOOTX64.EFI"))?;
    fs::copy(guest.kernel, partition.join("kest/kernel.elf"))?;

    let config = fs::read_to_string("boot/limine.conf")?;
    let names_module = |line: &&str| line.trim_start().starts_with("module_path:");
    if config.lines().filter(names_module).count() != 1 {
        return Err("boot/limine.conf must name exactly one module".into());
    }
    let mut config: Vec<&str> = match guest.bundle {
        Some(bundle) => {
            fs::write(partition.join("kest/bundle.bin"), bundle)?;
            config.lines().collect()
        }
        None => config.lines().filter(|line| !names_module(line)).collect(),
    };
    match guest.purpose {
        Purpose::Data => (),
        Purpose::Result => config.push("    module_string: result"),
        Purpose::Native => config.push("    module_string: native"),
        Purpose::Program => config.push("    module_string: program"),
        Purpose::Project => config.push("    module_string: project"),
        Purpose::Session => config.push("    module_string: session"),
    }
    fs::write(
        partition.join("EFI/BOOT/limine.conf"),
        config.join("\n") + "\n",
    )?;

    let (code, template) = firmware()?;
    let variables = directory.join("vars.fd");
    fs::copy(template, &variables)?;

    let mut qemu = Command::new(QEMU);
    qemu.args(["-machine", "q35,accel=tcg", "-cpu", "Nehalem-v1,+nx"])
        .args(["-smp", "1", "-m", &format!("{}M", guest.memory_mib)])
        .args(["-nodefaults", "-no-user-config", "-no-reboot"])
        .args(["-display", "none", "-nic", "none", "-monitor", "none"])
        .args(["-serial", "stdio"])
        .arg("-drive")
        .arg(format!(
            "if=pflash,unit=0,format=raw,readonly=on,file={}",
            option(&code)?
        ))
        .arg("-drive")
        .arg(format!(
            "if=pflash,unit=1,format=raw,file={}",
            option(&variables)?
        ))
        .arg("-drive")
        .arg(format!(
            "if=none,id=esp,format=raw,readonly=on,file=fat:{}",
            option(&partition)?
        ))
        .args(["-device", "virtio-blk-pci,drive=esp,bootindex=1"]);
    // The fixture is a different function from the firmware's disk.
    if let Some(bytes) = guest.disk {
        let path = directory.join("fixture.raw");
        if guest.purpose == Purpose::Project
            && guest
                .bundle
                .is_some_and(|bundle| bundle.starts_with(b"KPD1"))
        {
            let mut file = File::create(&path)?;
            file.write_all(bytes)?;
            let padding = guest::project::disk_bytes(bytes.len()) - bytes.len();
            file.write_all(&[0xa5; 512][..padding])?;
        } else if matches!(guest.test, Some(Test::Storage { .. })) {
            fs::write(&path, bytes)?;
        } else {
            return Err("unexpected disk attachment".into());
        }
        qemu.arg("-drive")
            .arg(format!(
                "if=none,id=fixture,format=raw,readonly=on,file={}",
                option(&path)?
            ))
            .args([
                "-device",
                concat!(
                    "virtio-blk-pci,drive=fixture,id=storage,addr=05.0,disable-legacy=on,",
                    "vectors=0,num-queues=1,queue-size=8,rombar=0"
                ),
            ]);
    }
    if guest.clock == Clock::Instructions {
        // Charge 16 ns per instruction. Descheduling QEMU or draining a
        // trace must not consume a program's turn.
        qemu.args(["-icount", "shift=4"]);
    }
    if guest.purpose == Purpose::Project {
        // Observe return registers at gate continuations without tracing
        // every iteration of the supplied command's inner loop.
        qemu.args(["-d", "int,cpu", "-dfilter"])
            .arg(guest::project::filter(guest.bundle.unwrap()))
            .arg("-D")
            .arg(guest.trace());
    } else if guest.name == guest::SUPPLIED
        || guest.name == guest::native::SUPPLIED
        || guest.purpose == Purpose::Session
    {
        // A supplied loop can revisit its entry millions of times. Each
        // interrupt already includes the registers at the point of delivery.
        qemu.args(["-d", "int", "-D"]).arg(guest.trace());
    } else if matches!(
        guest.purpose,
        Purpose::Program | Purpose::Native | Purpose::Result
    ) || matches!(guest.test, Some(Test::Check(_) | Test::Storage { .. }))
    {
        // A resumed turn can start anywhere on the code page. Interrupt
        // events include their own register dump regardless of the filter.
        let length = match guest.test {
            _ if guest.purpose == Purpose::Result => crate::observe::PAGE,
            _ if guest.purpose == Purpose::Native => 2 * crate::observe::PAGE,
            Some(Test::Check(
                "program-survives-fault"
                | "program-survives-forced-stop"
                | "program-output-deadline"
                | "program-output-limit"
                | "program-switch"
                | "program-prompt"
                | "program-search"
                | "program-service"
                | "program-service-recovery"
                | "program-service-workloads",
            )) => crate::observe::PAGE,
            Some(Test::Storage { .. }) => crate::observe::PAGE,
            _ => 1,
        };
        // A CPU dump precedes execution. For multi-turn traces we also
        // need QEMU's notice that a block stopped before it started.
        let log = if length == 1 {
            "int,cpu"
        } else {
            "int,cpu,exec"
        };
        qemu.args(["-d", log, "-dfilter"])
            .arg(format!("{:#x}+{length}", crate::observe::USER_ENTRY))
            .arg("-D")
            .arg(guest.trace());
    }
    if let Some((kind, name)) = selection {
        qemu.arg("-fw_cfg")
            .arg(format!("name=opt/kest/{kind},string={name}"));
    }
    Ok((directory, qemu))
}

/// A started machine and the records arriving from its serial port.
/// Dropping it stops the emulator.
struct Machine {
    child: Child,
    records: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<std::io::Result<()>>>,
    directory: PathBuf,
}

impl Drop for Machine {
    fn drop(&mut self) {
        // The guest holds no state worth saving, so there is nothing to
        // flush. Killing the emulator closes the serial stream, which ends
        // the reader.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Start `guest` in a fresh run directory. `configure` adds the options
/// that differ between an automated boot and a debugging session.
fn start(guest: &Guest<'_>, configure: impl FnOnce(&mut Command) -> Result<()>) -> Result<Machine> {
    let (directory, mut qemu) = prepare(guest)?;
    configure(&mut qemu)?;
    // Everything that can fail comes before the spawn, so that an error
    // never leaves an emulator running.
    let emulator_log = File::create(directory.join("qemu.log"))?;
    let serial_log = File::create(directory.join("serial.log"))?;
    let mut child = qemu
        .stdin(
            if matches!(guest.purpose, Purpose::Session | Purpose::Project)
                || matches!(
                    guest.test,
                    Some(Test::Check("program-prompt") | Test::Storage { .. })
                )
            {
                Stdio::piped()
            } else {
                Stdio::null()
            },
        )
        .stdout(Stdio::piped())
        .stderr(emulator_log)
        .spawn()
        .map_err(|error| format!("cannot start {QEMU}: {error}"))?;
    let serial = child.stdout.take().expect("stdout is piped");
    let (sender, records) = mpsc::channel();
    let reader = thread::spawn(move || read_records(serial, serial_log, sender));
    Ok(Machine {
        child,
        records,
        reader: Some(reader),
        directory,
    })
}

/// A socket path has a short length limit, so control sockets live in the
/// temporary directory instead of a possibly deeply nested run directory.
fn socket(kind: &str) -> PathBuf {
    static SEQUENCE: AtomicU32 = AtomicU32::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!("kest-{}-{sequence}.{kind}", std::process::id()))
}

/// Boot `guest` and follow it until its final record, its exit or the
/// deadline. `echo` receives every record as it arrives. Once QEMU starts,
/// failures belong to the outcome so the caller keeps the records and logs.
pub fn boot(
    guest: &Guest<'_>,
    mut echo: impl FnMut(&str),
    inspect: impl FnOnce(&mut Monitor, &str, &[String]) -> Result<()>,
) -> Result<Outcome> {
    boot_with_input(
        guest,
        |record, _, _| {
            echo(record);
            Ok(None)
        },
        inspect,
    )
}

pub fn boot_with_input(
    guest: &Guest<'_>,
    mut respond: impl FnMut(&str, &[String], &Path) -> Result<Option<u8>>,
    inspect: impl FnOnce(&mut Monitor, &str, &[String]) -> Result<()>,
) -> Result<Outcome> {
    boot_with_bytes(
        guest,
        |line, records, path| Ok(respond(line, records, path)?.map(|byte| [byte])),
        inspect,
    )
}

pub fn boot_with_bytes<B: AsRef<[u8]>>(
    guest: &Guest<'_>,
    mut respond: impl FnMut(&str, &[String], &Path) -> Result<Option<B>>,
    inspect: impl FnOnce(&mut Monitor, &str, &[String]) -> Result<()>,
) -> Result<Outcome> {
    let control = socket("qmp");
    let mut machine = start(guest, |qemu| {
        qemu.arg("-qmp")
            .arg(format!("unix:{},server=on,wait=off", option(&control)?));
        Ok(())
    })?;

    let deadline = if guest.purpose == Purpose::Session {
        DEADLINE + Duration::from_secs(90)
    } else if machine.child.stdin.is_some() {
        DEADLINE + Duration::from_secs(60)
    } else {
        DEADLINE
    };
    let started = Instant::now();
    let mut records = Vec::new();
    let end = loop {
        let remaining = deadline.saturating_sub(started.elapsed());
        match machine.records.recv_timeout(remaining) {
            Ok(record) => {
                let last = is_final(&record);
                records.push(record);
                let response = respond(records.last().unwrap(), &records, &control);
                if let Err(error) = response.and_then(|bytes| {
                    if let Some(bytes) = bytes {
                        machine
                            .child
                            .stdin
                            .as_mut()
                            .ok_or("no serial input")?
                            .write_all(bytes.as_ref())?;
                    }
                    Ok(())
                }) {
                    break Err(error);
                }
                if last {
                    break confirm_halt(&mut machine.child, &control, |monitor, dump| {
                        fs::write(machine.directory.join("registers.json"), dump)?;
                        inspect(monitor, dump, &records)
                    });
                }
            }
            Err(RecvTimeoutError::Timeout) => break Ok(End::TimedOut),
            Err(RecvTimeoutError::Disconnected) => break Ok(End::Exited),
        }
    };
    let _ = machine.child.kill();
    let _ = machine.child.wait();
    let _ = fs::remove_file(&control);
    let serial = machine.reader.take().map_or(Ok(()), |reader| {
        reader.join().expect("the serial reader does not panic")
    });
    // Anything the kernel wrote after its final record is kept as evidence.
    for record in machine.records.try_iter() {
        let _ = respond(&record, &records, &control);
        records.push(record);
    }
    Ok(Outcome {
        records,
        end: boot_end(end, serial),
        directory: machine.directory.clone(),
    })
}

/// Copy the serial stream to `log` and forward each record.
fn read_records(
    mut serial: impl Read,
    mut log: File,
    records: mpsc::Sender<String>,
) -> std::io::Result<()> {
    // Firmware output can be one very long line of terminal control codes.
    const LONGEST_LINE: usize = 4096;
    let mut line = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let read = serial.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        log.write_all(&buffer[..read])?;
        for &byte in &buffer[..read] {
            if byte != b'\n' {
                if line.len() < LONGEST_LINE {
                    line.push(byte);
                }
                continue;
            }
            let text = String::from_utf8_lossy(&line);
            if let Some(record) = text.trim_end_matches('\r').strip_prefix(PREFIX) {
                // The receiver may already have stopped listening.
                let _ = records.send(record.to_owned());
            }
            line.clear();
        }
    }
}

/// Ask the emulator, not the kernel, whether the CPU has stopped.
fn confirm_halt(
    child: &mut Child,
    control: &Path,
    inspect: impl FnOnce(&mut Monitor, &str) -> Result<()>,
) -> Result<End> {
    let started = Instant::now();
    let mut monitor = match Monitor::connect(control) {
        Ok(monitor) => monitor,
        // An emulator that is gone cannot answer. That is a reset.
        Err(_) if child.try_wait()?.is_some() => return Ok(End::Exited),
        Err(error) => return Err(format!("cannot reach the emulator's monitor: {error}").into()),
    };
    while started.elapsed() < HALT_DEADLINE {
        match monitor.registers() {
            Ok(dump) if crate::observe::register(&dump, "HLT")? == 1 => {
                inspect(&mut monitor, &dump)?;
                return Ok(End::Halted);
            }
            Ok(_) => thread::sleep(Duration::from_millis(10)),
            Err(_) if child.try_wait()?.is_some() => return Ok(End::Exited),
            Err(error) => return Err(format!("the emulator's monitor failed: {error}").into()),
        }
    }
    Ok(End::Running)
}

/// Minimal client for QMP (QEMU Machine Protocol): one JSON object per line.
pub struct Monitor {
    stream: BufReader<UnixStream>,
}

#[cfg(test)]
fn monitor_with_reply(reply: &str) -> (Monitor, UnixStream) {
    let (stream, mut peer) = UnixStream::pair().unwrap();
    peer.write_all(reply.as_bytes()).unwrap();
    peer.shutdown(std::net::Shutdown::Write).unwrap();
    let monitor = Monitor {
        stream: BufReader::new(stream),
    };
    (monitor, peer)
}

#[test]
fn a_monitor_error_keeps_the_reply_on_one_line() {
    let reply = r#"{"error":{"class":"GenericError","desc":"device stopped"}}"#;
    let (mut monitor, _peer) = monitor_with_reply(&format!("{reply}\r\n"));
    assert_eq!(
        monitor.storage().unwrap_err().to_string(),
        format!("QEMU x-query-virtio-status failed: {reply}")
    );
}

#[test]
fn a_lost_monitor_names_the_unanswered_virtio_query() {
    for (reply, command) in [
        ("", "x-query-virtio-status"),
        ("{\"return\":{}}\n", "x-query-virtio-queue-status"),
    ] {
        let (mut monitor, mut peer) = monitor_with_reply(reply);
        let error = monitor.storage().unwrap_err().to_string();
        drop(monitor);
        let mut sent = String::new();
        peer.read_to_string(&mut sent).unwrap();
        let last = sent.lines().last().unwrap();
        assert!(last.contains(&format!(r#""execute":"{command}""#)));
        assert!(error.contains(command), "{error}");
    }
}

impl Monitor {
    pub fn connect(path: &Path) -> std::io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(HALT_DEADLINE))?;
        let mut monitor = Self {
            stream: BufReader::new(stream),
        };
        let mut greeting = String::new();
        monitor.stream.read_line(&mut greeting)?;
        monitor.execute(r#"{"execute":"qmp_capabilities"}"#)?;
        Ok(monitor)
    }

    /// Send one command and return its reply, skipping asynchronous events.
    fn execute(&mut self, command: &str) -> std::io::Result<String> {
        self.stream.get_mut().write_all(command.as_bytes())?;
        self.stream.get_mut().write_all(b"\n")?;
        loop {
            let mut line = String::new();
            if self.stream.read_line(&mut line)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            if line.contains(r#""return""#) {
                return Ok(line);
            }
            if line.contains(r#""error""#) {
                return Err(std::io::Error::other(line.trim_end().to_owned()));
            }
        }
    }

    /// Start after the firmware and the live memory inspection. Some
    /// QEMU builds expose the PIT only through general port I/O events.
    pub fn trace_io(&mut self) -> Result<()> {
        self.execute(r#"{"execute":"trace-event-set-state","arguments":{"name":"memory_region_ops_*","enable":true}}"#)?;
        Ok(())
    }

    pub fn storage(&mut self) -> Result<(String, String)> {
        let path = "/machine/peripheral/storage/virtio-backend";
        let mut query = |command: &str, extra: &str| {
            self.execute(&format!(
                r#"{{"execute":"{command}","arguments":{{"path":"{path}"{extra}}}}}"#
            ))
            .map_err(|error| format!("QEMU {command} failed: {error}"))
        };
        let device = query("x-query-virtio-status", "")?;
        let queue = query("x-query-virtio-queue-status", r#","queue":0"#)?;
        Ok((device, queue))
    }

    pub fn registers(&mut self) -> std::io::Result<String> {
        // QMP reports a halted CPU as "running". The human monitor's register
        // dump is what exposes the HLT=1 flag.
        self.execute(
            r#"{"execute":"human-monitor-command","arguments":{"command-line":"info registers"}}"#,
        )
    }

    /// Only the validated scenario name and the numeric address vary in
    /// this relative path. QEMU inherits the runner's working directory.
    pub fn page(&mut self, name: &str, address: u64) -> Result<[u8; crate::observe::PAGE]> {
        let path = format!("target/kest/guests/{name}/{address:x}.bin");
        let size = crate::observe::PAGE;
        self.execute(&format!(
            r#"{{"execute":"pmemsave","arguments":{{"val":{address},"size":{size},"filename":"{path}"}}}}"#
        ))?;
        fs::read(path)?
            .try_into()
            .map_err(|_| "incomplete physical memory read".into())
    }
}

/// Boot the kernel paused, with a debugger stub, and print its records
/// until the machine is stopped.
pub fn debug(loader: &Path, kernel: &Path) -> Result<()> {
    let guest = Guest {
        name: "debug",
        loader,
        kernel,
        bundle: Some(&fs::read("boot/bundle.txt")?),
        purpose: Purpose::Data,
        clock: Clock::Host,
        memory_mib: MEMORY_MIB,
        test: None,
        disk: None,
    };
    let stub = socket("gdb");
    let machine = start(&guest, |qemu| {
        qemu.arg("-S")
            .arg("-chardev")
            .arg(format!(
                "socket,id=gdb,path={},server=on,wait=off",
                option(&stub)?
            ))
            .args(["-gdb", "chardev:gdb"]);
        Ok(())
    })?;
    println!("The machine is paused before the firmware runs. In another terminal:\n");
    println!(
        "  gdb {} -ex 'target remote {}'\n",
        kernel.display(),
        stub.display()
    );
    println!("Records appear below. Press Ctrl-C to stop the machine.\n");
    for record in &machine.records {
        println!("{PREFIX}{record}");
    }
    let _ = fs::remove_file(&stub);
    println!("\nThe machine stopped.");
    Ok(())
}
