//! Booting an image on the reference machine.
//!
//! The reference machine is QEMU's `q35` board with four emulated CPUs, 256
//! MiB of RAM, UEFI firmware and a serial port. This file is its
//! definition. Every boot starts from a fresh run directory: a new copy of
//! the firmware variables and a boot partition that QEMU synthesises from
//! plain files. Nothing a previous run left behind can influence the next.

use crate::{Result, build::OUTPUT, limine};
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
pub const CPUS: u32 = 4;
const QEMU: &str = "qemu-system-x86_64";
/// How long a scripted session may take.
const DEADLINE: Duration = Duration::from_secs(40);
/// How long the CPU has to stop after the final record.
const HALT_DEADLINE: Duration = Duration::from_secs(2);

/// How long a machine with a counted clock may print nothing before the runner
/// connects to its monitor. Without that, about one boot in a hundred stops in
/// the firmware and never goes on: QEMU's main thread sleeps while the emulated
/// CPU waits for it. A connection to the monitor wakes that thread.
const SILENCE: Duration = Duration::from_millis(10);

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

/// One boot of one image.
pub struct Guest<'a> {
    /// Names the run directory under `target/kest/guests`.
    pub name: &'a str,
    pub kernel: &'a Path,
    /// The bundle, or `None` to boot without a module.
    pub bundle: Option<&'a [u8]>,
    pub memory_mib: u32,
    pub cpus: u32,
    /// A fault for the test image to trigger.
    pub fault: Option<&'a str>,
    pub cpu: Cpu,
    pub devices: &'a [Device],
}

/// What executes the instructions of a machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cpu {
    Emulated,
    /// One emulated CPU and a clock that advances by one nanosecond with every
    /// instruction, so the same work takes the same time on every run. The
    /// machine has no devices, because a device answers when the host is ready
    /// and not after a fixed number of instructions. Runs still differ by a
    /// few millionths, because the kernel measures at boot how fast its clock
    /// is.
    Counted,
    /// The CPU of this machine.
    Host,
}

/// Something to wait for on the console, and what to type then.
pub type Step = (String, String);

/// Hardware beyond the reference machine, for the driver of that device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Device {
    /// A disk behind VirtIO at `00:05.0`.
    VirtioDisk(Disk),
    /// A disk behind NVMe at `00:06.0`.
    NvmeDisk(Disk),
    /// A VirtIO entropy source at `00:04.0`.
    VirtioRandom,
    /// A VirtIO network card at `00:07.0`. QEMU itself is the other end: a
    /// router at 10.0.2.2 for the network 10.0.2.0/24.
    VirtioNetwork(Others),
}

/// Who else is on the network, besides the router.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Others {
    Nobody,
    /// A host at 10.0.2.100 that sends back what it gets over TCP on port 7.
    Echo,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disk {
    Fresh,
    ReadOnly,
    LargeSectors,
    FlushError,
    /// Only for manual boots. Scenarios always get an empty disk.
    Kept,
}

/// What a machine has that someone uses by hand.
pub const BY_HAND: [Device; 3] = [
    Device::VirtioRandom,
    Device::VirtioDisk(Disk::Kept),
    Device::VirtioNetwork(Others::Nobody),
];

impl Device {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "virtio-disk" => Self::VirtioDisk(Disk::Fresh),
            "nvme-disk" => Self::NvmeDisk(Disk::Fresh),
            // QEMU does not advertise a read-only backend in the NVMe namespace.
            "virtio-disk read-only" => Self::VirtioDisk(Disk::ReadOnly),
            "virtio-disk 4k" => Self::VirtioDisk(Disk::LargeSectors),
            "nvme-disk 4k" => Self::NvmeDisk(Disk::LargeSectors),
            "virtio-disk flush-error" => Self::VirtioDisk(Disk::FlushError),
            "nvme-disk flush-error" => Self::NvmeDisk(Disk::FlushError),
            "virtio-network" => Self::VirtioNetwork(Others::Nobody),
            "virtio-network echo" => Self::VirtioNetwork(Others::Echo),
            "virtio-random" => Self::VirtioRandom,
            _ => return None,
        })
    }

    fn attach(self, qemu: &mut Command, directory: &Path) -> Result<()> {
        // Every file store must manage with this.
        const DISK_BYTES: u64 = 8 << 20;
        const VIRTIO: &str = "virtio-blk-pci,addr=05.0,disable-legacy=on";
        let mut disk = |name: &str, device: &str, kind: Disk| -> Result<()> {
            let mut path = directory.join(format!("{name}.raw"));
            if kind == Disk::Kept {
                path = env::current_dir()?.join(OUTPUT).join("disk.raw");
            }
            if kind != Disk::Kept || !path.try_exists()? {
                File::create(&path)?.set_len(DISK_BYTES)?;
            }
            let path = option(&path)?;
            let file = match kind {
                Disk::ReadOnly => format!("file={path},readonly=on"),
                Disk::FlushError => format!(
                    "file.driver=blkdebug,file.image.driver=file,file.image.filename={path},\
                     file.inject-error.0.event=flush_to_disk,file.inject-error.0.iotype=flush"
                ),
                _ => format!("file={path}"),
            };
            let size = if kind == Disk::LargeSectors {
                ",logical_block_size=4096,physical_block_size=4096"
            } else {
                ""
            };
            qemu.arg("-drive")
                .arg(format!("if=none,id={name},format=raw,{file}"))
                .arg("-device")
                .arg(format!("{device},drive={name}{size}"));
            Ok(())
        };
        match self {
            Self::VirtioDisk(kind) => disk("virtio", VIRTIO, kind),
            Self::NvmeDisk(kind) => disk("nvme", "nvme,addr=06.0,serial=kest", kind),
            Self::VirtioRandom => {
                qemu.args(["-device", "virtio-rng-pci,addr=04.0,disable-legacy=on"]);
                Ok(())
            }
            Self::VirtioNetwork(others) => {
                let network = "user,id=network,restrict=on";
                // QEMU speaks TCP and starts this program for each connection.
                let echo = match others {
                    Others::Nobody => "",
                    Others::Echo => ",guestfwd=tcp:10.0.2.100:7-cmd:cat",
                };
                qemu.args(["-netdev", &format!("{network}{echo}"), "-device"])
                    .arg("virtio-net-pci,addr=07.0,disable-legacy=on,netdev=network,romfile=");
                Ok(())
            }
        }
    }
}

/// How a boot ended.
#[derive(Debug, Eq, PartialEq)]
pub enum End {
    /// The kernel wrote a final record and its CPUs are halted.
    Halted,
    /// The kernel wrote a final record but a CPU kept running. Says where
    /// each CPU was.
    Running(String),
    /// QEMU exited on its own, as it does when the guest resets.
    Exited,
    /// No final record arrived before the deadline. Says where each CPU was.
    TimedOut(String),
    /// The runner lost access to the machine state or serial stream.
    Failed(String),
}

pub struct Outcome {
    /// Everything that appeared on the serial port after the firmware.
    pub text: String,
    pub end: End,
    /// How many steps of the script were reached.
    pub steps: usize,
    /// Holds `serial.log` and `qemu.log` for this run.
    pub directory: PathBuf,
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

/// Names end up in paths and QEMU options.
pub fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Lay out a fresh run directory and return it with the command that boots
/// it. The caller connects the serial port.
fn prepare(guest: &Guest<'_>) -> Result<(PathBuf, Command)> {
    if !is_name(guest.name) || guest.fault.is_some_and(|name| !is_name(name)) {
        return Err(format!("`{}` is not a scenario name", guest.name).into());
    }
    let directory = env::current_dir()?
        .join("target/kest/guests")
        .join(guest.name);
    if directory.try_exists()? {
        fs::remove_dir_all(&directory)?;
    }
    let partition = directory.join("esp");
    fs::create_dir_all(partition.join("EFI/BOOT"))?;
    fs::create_dir_all(partition.join("kest"))?;
    fs::copy(limine::loader()?, partition.join("EFI/BOOT/BOOTX64.EFI"))?;
    fs::copy(guest.kernel, partition.join("kest/kernel.elf"))?;

    let config = fs::read_to_string("boot/limine.conf")?;
    let names_module = |line: &&str| line.trim_start().starts_with("module_path:");
    if config.lines().filter(names_module).count() != 1 {
        return Err("boot/limine.conf must name exactly one module".into());
    }
    let config: Vec<&str> = match guest.bundle {
        Some(bundle) => {
            fs::write(partition.join("kest/bundle.bin"), bundle)?;
            config.lines().collect()
        }
        None => config.lines().filter(|line| !names_module(line)).collect(),
    };
    fs::write(
        partition.join("EFI/BOOT/limine.conf"),
        config.join("\n") + "\n",
    )?;

    let (code, template) = firmware()?;
    let variables = directory.join("vars.fd");
    fs::copy(template, &variables)?;

    let mut qemu = Command::new(QEMU);
    qemu.args(match guest.cpu {
        Cpu::Host => ["-machine", "q35,accel=kvm", "-cpu", "host"],
        Cpu::Emulated | Cpu::Counted => ["-machine", "q35,accel=tcg", "-cpu", "Nehalem-v1,+nx"],
    })
    .args(["-smp", &guest.cpus.to_string()])
    .args(["-m", &format!("{}M", guest.memory_mib)])
    .args(["-nodefaults", "-no-user-config", "-no-reboot"])
    .args(["-display", "none", "-nic", "none", "-monitor", "none"])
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
    if guest.cpu == Cpu::Counted {
        qemu.args(["-icount", "shift=0,sleep=off"]);
    }
    for device in guest.devices {
        device.attach(&mut qemu, &directory)?;
    }
    if let Some(name) = guest.fault {
        qemu.arg("-fw_cfg")
            .arg(format!("name=opt/kest/fault,string={name}"));
    }
    Ok((directory, qemu))
}

/// A started machine and what arrives from its serial port. Dropping it
/// stops the emulator.
struct Machine {
    child: Child,
    serial: mpsc::Receiver<Vec<u8>>,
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
    let mut log = File::create(directory.join("serial.log"))?;
    let mut child = qemu
        .args(["-serial", "stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(emulator_log)
        .spawn()
        .map_err(|error| format!("cannot start {QEMU}: {error}"))?;
    let mut stream = child.stdout.take().expect("stdout is piped");
    let (sender, serial) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buffer = [0; 4096];
        loop {
            let count = stream.read(&mut buffer)?;
            if count == 0 {
                return Ok(());
            }
            log.write_all(&buffer[..count])?;
            // The receiver may already have stopped listening.
            let _ = sender.send(buffer[..count].to_vec());
        }
    });
    Ok(Machine {
        child,
        serial,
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

/// Drop what the firmware and the loader wrote before the kernel started.
fn after_firmware(bytes: &[u8]) -> String {
    const START: &[u8] = b"kest: boot";
    let start = bytes
        .windows(START.len())
        .position(|window| window == START);
    String::from_utf8_lossy(&bytes[start.unwrap_or(bytes.len())..]).replace('\r', "")
}

/// Whether the kernel has written a complete final record.
pub fn is_final(text: &str) -> bool {
    text.split_inclusive('\n').any(|line| {
        line.ends_with('\n')
            && line.strip_prefix("kest: ").is_some_and(|record| {
                record == "halt\n" || record.starts_with("reject ") || record.starts_with("fatal ")
            })
    })
}

/// Boot `guest` and play `script` against its console until its final
/// record, its exit or the deadline. The first `used` CPUs must then halt.
/// The kernel leaves the others in the loader, where they wait for good.
/// `inspect` sees the halted machine, with the registers of each CPU.
pub fn boot(
    guest: &Guest<'_>,
    script: &[Step],
    used: usize,
    inspect: impl FnOnce(&mut Monitor, &[&str]) -> Result<()>,
) -> Result<Outcome> {
    let control = socket("qmp");
    let mut machine = start(guest, |qemu| {
        qemu.arg("-qmp")
            .arg(format!("unix:{},server=on,wait=off", option(&control)?));
        Ok(())
    })?;
    let started = Instant::now();
    let mut bytes = Vec::new();
    let mut text = String::new();
    let mut steps = 0;
    // Where the search for the next expected text begins.
    let mut seen = 0;
    let end = loop {
        let remaining = DEADLINE.saturating_sub(started.elapsed());
        let patience = match guest.cpu {
            Cpu::Counted => remaining.min(SILENCE),
            Cpu::Emulated | Cpu::Host => remaining,
        };
        match machine.serial.recv_timeout(patience) {
            Ok(chunk) => bytes.extend(chunk),
            Err(RecvTimeoutError::Timeout) if patience < remaining => {
                // This may fail, because QEMU is still starting or has
                // ended. Then there is nothing to wake.
                let _ = Monitor::connect(&control);
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {
                let cpus = Monitor::connect(&control)
                    .map_err(Into::into)
                    .and_then(|mut monitor| keep_registers(&mut monitor, &machine.directory))
                    .map_or_else(
                        |error| format!("no registers: {error}"),
                        |dump| whereabouts(&dump),
                    );
                break Ok(End::TimedOut(cpus));
            }
            Err(RecvTimeoutError::Disconnected) => break Ok(End::Exited),
        }
        text = after_firmware(&bytes);
        let mut failed = None;
        while let Some((expected, typed)) = script.get(steps)
            && let Some(at) = text.get(seen..).and_then(|new| new.find(&expected[..]))
        {
            seen += at + expected.len();
            steps += 1;
            let input = machine.child.stdin.as_mut().expect("stdin is piped");
            if let Err(error) = input
                .write_all(typed.as_bytes())
                .and_then(|()| input.flush())
            {
                failed = Some(error);
                break;
            }
        }
        if let Some(error) = failed {
            break Err(error.into());
        }
        if is_final(&text) {
            let cpus = (guest.cpus as usize, used);
            break confirm_halt(&mut machine, &control, cpus, inspect);
        }
    };
    let _ = machine.child.kill();
    let _ = machine.child.wait();
    let _ = fs::remove_file(&control);
    let serial = machine.reader.take().map_or(Ok(()), |reader| {
        reader.join().expect("the serial reader does not panic")
    });
    // Anything the kernel wrote after its final record is kept as evidence.
    bytes.extend(machine.serial.try_iter().flatten());
    if bytes.len() > text.len() {
        text = after_firmware(&bytes);
    }
    let end = match (end, serial) {
        (Err(error), _) => End::Failed(error.to_string()),
        (_, Err(error)) => End::Failed(error.to_string()),
        (Ok(end), Ok(())) => end,
    };
    Ok(Outcome {
        text,
        end,
        steps,
        directory: machine.directory.clone(),
    })
}

/// Ask the emulator, not the kernel, whether the first CPUs have stopped.
/// The registers of every CPU are kept either way.
fn confirm_halt(
    machine: &mut Machine,
    control: &Path,
    (all, used): (usize, usize),
    inspect: impl FnOnce(&mut Monitor, &[&str]) -> Result<()>,
) -> Result<End> {
    let started = Instant::now();
    let child = &mut machine.child;
    let mut running = String::new();
    let mut monitor = match Monitor::connect(control) {
        Ok(monitor) => monitor,
        // An emulator that is gone cannot answer. That is a reset.
        Err(_) if child.try_wait()?.is_some() => return Ok(End::Exited),
        Err(error) => return Err(format!("cannot reach the emulator's monitor: {error}").into()),
    };
    while started.elapsed() < HALT_DEADLINE {
        match keep_registers(&mut monitor, &machine.directory) {
            Ok(dump) => {
                let each = split(&dump);
                if each.len() != all {
                    return Err(format!("the emulator listed {} CPUs", each.len()).into());
                }
                let mut halted = true;
                for cpu in each.iter().take(used) {
                    halted &= is_halted(cpu)?;
                }
                if halted {
                    inspect(&mut monitor, &each)?;
                    return Ok(End::Halted);
                }
                running = whereabouts(&dump);
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) if child.try_wait()?.is_some() => return Ok(End::Exited),
            Err(error) => return Err(format!("the emulator's monitor failed: {error}").into()),
        }
    }
    Ok(End::Running(running))
}

/// Read the registers of every CPU and leave a copy beside the logs.
fn keep_registers(monitor: &mut Monitor, directory: &Path) -> Result<String> {
    let dump = monitor.registers()?;
    fs::write(directory.join("registers.json"), &dump)?;
    Ok(dump)
}

/// The registers of each CPU. The text before the first belongs to none.
fn split(dump: &str) -> Vec<&str> {
    dump.split("CPU#").skip(1).collect()
}

fn is_halted(cpu: &str) -> Result<bool> {
    Ok(crate::observe::register(cpu, "HLT")? == 1)
}

/// What each CPU did and where, for whoever reads the failure.
fn whereabouts(dump: &str) -> String {
    let place = |cpu: &str| -> Result<String> {
        let state = if is_halted(cpu)? { "waited" } else { "ran" };
        // Firmware and loaders also run in 32-bit mode.
        let [long, short] = ["RIP", "EIP"].map(|key| crate::observe::register(cpu, key));
        Ok(format!("{state} at {:#x}", long.or(short)?))
    };
    let cpus = split(dump).into_iter().enumerate().map(|(index, cpu)| {
        let place = place(cpu).unwrap_or_else(|_| "is unknown".to_owned());
        format!("CPU {index} {place}")
    });
    cpus.collect::<Vec<_>>().join(", ")
}

/// Minimal client for QMP (QEMU Machine Protocol): one JSON object per line.
pub struct Monitor {
    stream: BufReader<UnixStream>,
}

impl Monitor {
    fn connect(path: &Path) -> std::io::Result<Self> {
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

    fn registers(&mut self) -> std::io::Result<String> {
        // QMP reports a halted CPU as "running". The human monitor's register
        // dump is what exposes the HLT=1 flag.
        self.execute(
            r#"{"execute":"human-monitor-command","arguments":{"command-line":"info registers -a"}}"#,
        )
    }

    /// Read one page of physical memory. Only the validated scenario name
    /// and the numeric address vary in this relative path. QEMU inherits the
    /// runner's working directory.
    pub fn page(&mut self, name: &str, address: u64) -> Result<[u8; crate::observe::PAGE]> {
        let path = format!("target/kest/guests/{name}/{address:x}.bin");
        let size = crate::observe::PAGE;
        self.execute(&format!(
            r#"{{"execute":"pmemsave","arguments":{{"val":{address},"size":{size},"filename":"{path}"}}}}"#
        ))?;
        let bytes = fs::read(&path)?;
        fs::remove_file(path)?;
        bytes
            .try_into()
            .map_err(|_| "incomplete physical memory read".into())
    }
}

/// Boot with the terminal as the console, until the kernel halts.
pub fn interact(guest: &Guest<'_>) -> Result<()> {
    let (directory, mut qemu) = prepare(guest)?;
    let log = directory.join("serial.log");
    // Without signals, Ctrl-C reaches the program that runs inside.
    qemu.arg("-chardev")
        .arg(format!(
            "stdio,id=console,signal=off,logfile={}",
            option(&log)?
        ))
        .args(["-serial", "chardev:console"]);
    let mut child = qemu
        .spawn()
        .map_err(|error| format!("cannot start {QEMU}: {error}"))?;
    let halted = loop {
        if child.try_wait()?.is_some() {
            break false;
        }
        let text = after_firmware(&fs::read(&log).unwrap_or_default());
        if is_final(&text) {
            break true;
        }
        thread::sleep(Duration::from_millis(50));
    };
    // SIGTERM lets QEMU restore the terminal.
    let _ = Command::new("kill").arg(child.id().to_string()).status();
    child.wait()?;
    if halted {
        Ok(())
    } else {
        Err(format!("the machine stopped on its own. Log: {}", log.display()).into())
    }
}

/// Boot paused, with a debugger stub, and print the console until the
/// machine is stopped.
pub fn debug(kernel: &Path, bundle: &[u8]) -> Result<()> {
    let guest = Guest {
        name: "debug",
        kernel,
        bundle: Some(bundle),
        memory_mib: MEMORY_MIB,
        cpus: CPUS,
        fault: None,
        cpu: Cpu::Emulated,
        devices: &BY_HAND,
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
    println!("The console appears below. Press Ctrl-C to stop the machine.\n");
    for chunk in &machine.serial {
        std::io::stdout().write_all(&chunk)?;
        std::io::stdout().flush()?;
    }
    let _ = fs::remove_file(&stub);
    println!("\nThe machine stopped.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_record_from_the_kernel_is_final() {
        for text in [
            "kest: halt\n",
            "a\nkest: reject map\n",
            "kest: fatal x\nmore",
        ] {
            assert!(is_final(text), "{text:?}");
        }
        for text in [
            "",
            "kest: halt",
            "kest: halted\n",
            " kest: halt\n",
            "type kest: halt\n",
            "kest: boot\n",
        ] {
            assert!(!is_final(text), "{text:?}");
        }
    }

    #[test]
    fn the_console_text_begins_with_the_kernel() {
        let bytes = b"\x1b[2J\xffBdsDxe\r\nkest: boot\r\nhi\r\n";
        assert_eq!(after_firmware(bytes), "kest: boot\nhi\n");
        assert_eq!(after_firmware(b"BdsDxe: starting"), "");
    }

    #[test]
    fn a_failure_names_where_every_cpu_was() {
        let dump = r#"{"return": "\r\nCPU#0\r\nRIP=ffffffff8000c090 RFL=2\r\nHLT=0\r\n
            CPU#1\r\nRIP=000000000000fff0 RFL=2\r\nHLT=1\r\n
            CPU#2\r\nEIP=00008000 EFL=2\r\nHLT=0\r\nCPU#3\r\nnonsense"}"#;
        let expected = "CPU 0 ran at 0xffffffff8000c090, CPU 1 waited at 0xfff0, \
                        CPU 2 ran at 0x8000, CPU 3 is unknown";
        assert_eq!(whereabouts(dump), expected);
    }

    #[test]
    fn a_monitor_error_is_not_mistaken_for_an_answer() {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(b"{\"event\":\"STOP\"}\n{\"error\":{\"desc\":\"no\"}}\n")
            .unwrap();
        let mut monitor = Monitor {
            stream: BufReader::new(stream),
        };
        let error = monitor.registers().unwrap_err().to_string();
        assert_eq!(error, r#"{"error":{"desc":"no"}}"#);
    }
}
