//! `init` starts the console driver, services and main program. It gives
//! the serial port to the driver and a console channel to its clients.
//!
//! Each line in the bundle's `services` file names a service and the peers
//! it can call, its program, a PCI address (or `-`) and any arguments.
//! For example, `files:block treefs -` lets TreeFS call only `block`
//! besides the console. The main program can call all services.
//!
//! When a service exits, `init` resets its device before starting a
//! replacement on the same channel. When the main program exits, `init`
//! stops the machine with its exit code.
#![no_std]
#![no_main]

mod access;
mod log;
mod reset;

use core::sync::atomic::{AtomicBool, Ordering};
use kest::bundle::{self, INIT_BUNDLE};
use kest::console::NAME;
use kest::launch::Launch;
use kest::object::{Budget, Channel, Machine, Memory, Message, Space, Token};
use kest::{Error, FOREVER, PAGE, Result, now, pci, rights, startup, system};
use log::Log;
use reset::Resets;

kest::entry!(start);

/// The first serial port and its interrupt line.
const SERIAL_PORT: u16 = 0x3f8;
const SERIAL_PORTS: u32 = 8;
const SERIAL_LINE: u32 = 4;

// Badges identify supervised programs and console clients.
const CONSOLE: u64 = 1;
const MAIN: u64 = 2;
const PCI: u64 = 3;
const INIT: u64 = 4;
/// Requests from the main program use a separate badge from its exit reports.
const REQUEST: u64 = 5;
/// Add the service's index in the file to get its badge.
const SERVICE: u64 = 16;
const SERVICES: usize = 8;
const _: () = assert!(SERVICE + (SERVICES as u64) <= system::FIRST_BADGE);

const CONSOLE_FRAMES: u64 = 128;
const CONSOLE_OBJECTS: u64 = 64;
const SERVICE_FRAMES: u64 = 4096;
const SERVICE_OBJECTS: u64 = 512;
/// Each service gets this CPU share. Idle services leave their time to the rest.
const SERVICE_SHARE: u64 = 50;
/// Leave enough for init to run and restart services.
const RESERVED_FRAMES: u64 = 512;
const RESERVED_OBJECTS: u64 = 512;
const RESERVED_SHARE: u64 = 50;
/// Bound the cost of repeatedly starting a service that exits immediately.
const RESTARTS: u32 = 8;
/// Reset the failure count after a minute of continuous operation.
const STEADY: u64 = 60_000_000_000;

const SERVICES_FILE: &str = "services";
/// Names the program to run instead of the shell.
const MAIN_FILE: &str = "main";
const SHELL: &str = "shell";

/// Stop codes for failures in init.
const NO_MAIN_PROGRAM: u64 = 200;
const NO_CONSOLE: u64 = 201;
const MAIN_FAULTED: u64 = 202;
/// A device may still write to memory that its lender no longer holds.
const LOST_PCI: u64 = 203;
const NO_SERVICE: u64 = 204;

/// A service keeps the same channel across restarts but gets a fresh budget.
struct Service {
    name: &'static str,
    program: &'static str,
    /// The badge of the PCI function it drives, or zero.
    function: u64,
    arguments: &'static str,
    channel: Channel,
    /// Indexed by the same slots as the service badges, even after a restart.
    peers: [bool; SERVICES],
    budget: Option<Budget>,
    failures: Failures,
    /// Losing a dependency can force this one to exit. For example,
    /// the file store stops when its disk driver does. Exclude that exit
    /// from the restart limit.
    excused: bool,
    /// Reply to the caller once the replacement starts.
    asked: Option<Token>,
}

#[derive(Default)]
struct Failures {
    /// How often it failed since it last ran for [`STEADY`] nanoseconds.
    count: u32,
    /// When it was last started again, in nanoseconds since boot.
    started: u64,
}

impl Failures {
    fn may_restart(&mut self, failed: bool) -> bool {
        let now = now();
        if now - self.started > STEADY {
            self.count = 0;
        }
        self.count += u32::from(failed);
        self.started = now;
        self.count <= RESTARTS
    }
}

struct System {
    space: Space,
    budget: Budget,
    machine: Machine,
    supervisor: Channel,
    /// Kept open so that callers survive a restart of the driver.
    console: Channel,
    files: &'static [u8],
    log: Log,
}

extern "C" fn start(space: u64, budget: u64, machine: u64, bundle: u64, pages: u64) -> ! {
    static STARTED: AtomicBool = AtomicBool::new(false);
    assert!(!STARTED.swap(true, Ordering::Relaxed));
    let budget = Budget::from_raw(budget);
    let machine = Machine::from_raw(machine);
    let space = Space::from_raw(space);
    let (Ok(supervisor), Ok(console)) = (budget.channel(), budget.channel()) else {
        machine.shutdown(NO_CONSOLE)
    };
    let log = console
        .client(INIT)
        .and_then(|client| Log::new(&space, &budget, client));
    let Ok(log) = log else {
        machine.shutdown(NO_CONSOLE)
    };
    // SAFETY: The kernel maps the whole bundle here, read-only, for as long
    // as this program runs. Nobody can write to it.
    let files = unsafe {
        let start = core::ptr::with_exposed_provenance(INIT_BUNDLE as usize);
        core::slice::from_raw_parts(start, (pages * PAGE) as usize)
    };
    let system = System {
        space,
        budget,
        machine,
        supervisor,
        console,
        files,
        log,
    };
    let code = system.run(&Memory::from_raw(bundle));
    system.log.finish();
    system.machine.shutdown(code)
}

fn refuse(token: Token, error: Error) {
    let _ = token.reply([error as u64, 0, 0, 0]);
}

impl System {
    fn file(&self, name: &str) -> Option<&'static [u8]> {
        bundle::files(self.files)
            .find(|file| file.name == name)
            .map(|file| file.bytes)
    }

    fn run(&self, bundle: &Memory) -> u64 {
        let Ok(mut driver) = self.start_console() else {
            return NO_CONSOLE;
        };
        let Some(mut services) = self.services() else {
            return NO_SERVICE;
        };
        let functions = services.iter().flatten().any(|s| s.function != 0);
        let pci = match functions.then(|| self.start_pci()).transpose() {
            Ok(pci) => pci,
            Err(error) => {
                self.log.line(format_args!("cannot start pci: {error}"));
                return NO_SERVICE;
            }
        };
        let resets = pci
            .as_ref()
            .map(|pci| Resets::new(&self.space, &self.budget, pci, &self.supervisor))
            .transpose();
        let Ok(resets) = resets else {
            return NO_SERVICE;
        };
        for index in 0..services.len() {
            match self.start_service(index, &services, pci.as_ref()) {
                Ok(budget) => {
                    if let Some(service) = &mut services[index] {
                        service.budget = budget;
                    }
                }
                Err(error) => {
                    let program = services[index].as_ref().map_or("", |s| s.program);
                    self.log
                        .line(format_args!("cannot start {program}: {error}"));
                    return NO_SERVICE;
                }
            }
        }

        let main = self
            .file(MAIN_FILE)
            .and_then(|name| core::str::from_utf8(name).ok())
            .map_or(SHELL, str::trim);
        if let Err(error) = self.start_main(main, bundle, &services) {
            self.log.line(format_args!("cannot start {main}: {error}"));
            return NO_MAIN_PROGRAM;
        }
        let mut failures = Failures::default();
        loop {
            let (badge, end) = match self.supervisor.receive(FOREVER) {
                Ok(Message::Signal(bits)) => {
                    // Functions have been stopped, or could not be.
                    for index in 0..SERVICES {
                        if bits & reset::stopped(index) != 0 {
                            self.start_again(index, &mut services, pci.as_ref());
                        } else if bits & reset::failed(index) != 0 {
                            self.give_up(index, &mut services, "PCI function did not stop");
                        }
                    }
                    continue;
                }
                Ok(Message::Call {
                    badge: REQUEST,
                    words,
                    token,
                    ..
                }) => {
                    let wanted = services.iter().position(|service| {
                        let name = service.as_ref().and_then(|s| system::pack(s.name));
                        words[0] == system::RESTART && name == Some(words[1])
                    });
                    let service = wanted.and_then(|index| services[index].as_mut());
                    match (wanted, service) {
                        (Some(index), Some(service)) if service.asked.is_none() => {
                            service.asked = Some(token);
                            self.end(index, &mut services, resets.as_ref(), pci.as_ref());
                        }
                        (Some(_), _) => refuse(token, Error::Occupied),
                        _ => refuse(token, Error::Invalid),
                    }
                    continue;
                }
                Ok(Message::Exit { badge: MAIN, code }) => return code,
                Ok(Message::Exit { badge, code }) => (badge, Err(code)),
                Ok(Message::Fault {
                    badge,
                    vector,
                    address,
                    instruction,
                    ..
                }) => (badge, Ok((vector, instruction, address))),
                _ => continue,
            };
            let index = badge.checked_sub(SERVICE).map_or(SERVICES, |i| i as usize);
            let service = services.get(index).and_then(Option::as_ref);
            let name = match badge {
                MAIN => main,
                CONSOLE => "console",
                PCI => "pci",
                _ => service.map_or("a program", |s| s.program),
            };
            match end {
                Ok((vector, instruction, address)) => self.log.line(format_args!(
                    "{name} faulted: vector {vector} at {instruction:#x}, address {address:#x}"
                )),
                Err(code) => self.log.line(format_args!("{name} ended with {code}")),
            }
            match badge {
                MAIN => return MAIN_FAULTED,
                PCI => return LOST_PCI,
                CONSOLE => {
                    let _ = driver.destroy();
                    match self.start_console() {
                        Ok(next) if failures.may_restart(true) => driver = next,
                        _ => return NO_CONSOLE,
                    }
                    self.log.line(format_args!("restarted the console"));
                }
                _ if service.is_some() => {
                    self.end(index, &mut services, resets.as_ref(), pci.as_ref());
                }
                _ => {}
            }
        }
    }

    /// A rejected line still occupies a slot so later service badges keep
    /// their original indices.
    fn services(&self) -> Option<[Option<Service>; SERVICES]> {
        let text = self.file(SERVICES_FILE).unwrap_or(b"");
        let Ok(text) = core::str::from_utf8(text) else {
            self.log.line(format_args!("services must be UTF-8"));
            return None;
        };
        let mut lines = text.lines().filter(|line| !line.trim().is_empty());
        let mut taken = [0; SERVICES];
        let mut services = [const { None }; SERVICES];
        let mut peers = [None; SERVICES];
        for (index, line) in lines.by_ref().take(SERVICES).enumerate() {
            let mut words = line.splitn(4, ' ');
            let mut word = || words.next().unwrap_or("");
            let (declaration, program, function) = (word(), word(), word());
            let mut names = declaration.splitn(2, ':');
            let name = names.next().unwrap_or("");
            let function = match function {
                "-" => Some(0),
                address => pci::parse_address(address),
            };
            let Some(function) = function else {
                self.log.line(format_args!(
                    "ignored `{line}`: expected a PCI address or '-'"
                ));
                continue;
            };
            // Only one driver may configure a given PCI function.
            if function != 0 && taken.contains(&function) {
                self.log.line(format_args!(
                    "ignored `{line}`: PCI function already assigned"
                ));
                continue;
            }
            taken[index] = function;
            peers[index] = names.next();
            services[index] = Some(Service {
                name,
                program,
                function,
                arguments: words.next().unwrap_or(""),
                channel: self.budget.channel().ok()?,
                peers: [false; SERVICES],
                budget: None,
                failures: Failures::default(),
                excused: false,
                asked: None,
            });
        }
        for line in lines {
            self.log.line(format_args!(
                "ignored `{line}`: limit of {SERVICES} services"
            ));
        }
        access::resolve(&mut services, peers, &self.log)?;
        Some(services)
    }

    /// Stop the service. The PCI service holds its buffers until the device
    /// resets because the device can keep writing after the driver exits.
    fn end(
        &self,
        index: usize,
        services: &mut [Option<Service>; SERVICES],
        resets: Option<&Resets>,
        pci: Option<&Channel>,
    ) {
        let Some(service) = &mut services[index] else {
            return;
        };
        // A missing budget means a restart is already in progress.
        let Some(budget) = service.budget.take() else {
            return;
        };
        let _ = budget.destroy();
        let function = service.function;
        for client in services.iter_mut().flatten() {
            if client.peers[index] {
                client.excused = true;
            }
        }
        match resets.filter(|_| function != 0) {
            Some(resets) => resets.request(index, function),
            None => self.start_again(index, services, pci),
        }
    }

    fn start_again(
        &self,
        index: usize,
        services: &mut [Option<Service>; SERVICES],
        pci: Option<&Channel>,
    ) {
        let Some(service) = &mut services[index] else {
            return;
        };
        // A deliberate restart or a lost dependency does not count as a failure.
        let excused = core::mem::take(&mut service.excused);
        let failed = service.asked.is_none() && !excused;
        if !service.failures.may_restart(failed) {
            return self.give_up(index, services, "restart limit reached");
        }
        let program = service.program;
        match self.start_service(index, services, pci) {
            Ok(budget) => {
                if let Some(service) = &mut services[index] {
                    service.budget = budget;
                    if let Some(token) = service.asked.take() {
                        let _ = token.reply([0; 4]);
                    }
                }
                self.log.line(format_args!("restarted {program}"));
            }
            Err(_) => self.give_up(index, services, "replacement failed to start"),
        }
    }

    /// Drop the channel to wake any clients still waiting for a reply.
    fn give_up(&self, index: usize, services: &mut [Option<Service>; SERVICES], reason: &str) {
        if let Some(service) = services[index].take() {
            self.log.line(format_args!(
                "stopped restarting {}: {reason}",
                service.program
            ));
            if let Some(token) = service.asked {
                refuse(token, Error::Gone);
            }
        }
    }

    fn service_budget(&self, frames: u64, objects: u64) -> Result<Budget> {
        self.budget
            .create_with_share(frames, objects, SERVICE_SHARE)
    }

    /// Start the one other program that holds the machine.
    fn start_pci(&self) -> Result<Channel> {
        let channel = self.budget.channel()?;
        let budget = self.service_budget(SERVICE_FRAMES, SERVICE_OBJECTS)?;
        let supervisor = self.supervisor.client(PCI)?;
        let listen = channel.duplicate(rights::RECEIVE)?;
        let machine = self.machine.duplicate(rights::USE)?;
        let file = self.file("pci").ok_or(Error::Gone)?;
        let launch = Launch {
            space: &self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: b"",
        };
        launch.start(
            file,
            [
                (NAME, self.console.client(PCI)?.into_raw()),
                (startup::LISTEN, listen.into_raw()),
                ("machine", machine.into_raw()),
            ],
        )?;
        budget.into_raw();
        // Without a receiver here, calls fail as soon as the service ends.
        channel.client(0)
    }

    /// Services can call a peer listed after them. Its channel already
    /// exists, so the call waits until the peer starts.
    fn start_service(
        &self,
        index: usize,
        services: &[Option<Service>; SERVICES],
        pci: Option<&Channel>,
    ) -> Result<Option<Budget>> {
        let Some(service) = &services[index] else {
            return Ok(None);
        };
        let budget = self.service_budget(SERVICE_FRAMES, SERVICE_OBJECTS)?;
        let badge = SERVICE + index as u64;
        let supervisor = self.supervisor.client(badge)?;
        let file = self.file(service.program).ok_or(Error::Gone)?;
        // Keep the handles until every grant is ready. A peer that init
        // has given up restarting can no longer supply its channel.
        let mut channels = [const { None }; 3 + SERVICES];
        let listen = rights::RECEIVE | rights::SIGNAL | rights::DUPLICATE;
        channels[0] = Some((NAME, self.console.client(badge)?));
        channels[1] = Some((startup::LISTEN, service.channel.duplicate(listen)?));
        if let Some(pci) = pci.filter(|_| service.function != 0) {
            channels[2] = Some((pci::NAME, pci.badged(rights::CALL, service.function)?));
        }
        for (slot, peer) in services.iter().enumerate() {
            if service.peers[slot] {
                let peer = peer.as_ref().ok_or(Error::Gone)?;
                channels[3 + slot] = Some((peer.name, peer.channel.client(badge)?));
            }
        }
        let mut grants = [("", 0); 3 + SERVICES];
        let mut count = 0;
        for (name, channel) in channels.into_iter().flatten() {
            grants[count] = (name, channel.into_raw());
            count += 1;
        }
        let launch = Launch {
            space: &self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: service.arguments.as_bytes(),
        };
        launch.start_with(file, &grants[..count])?;
        Ok(Some(budget))
    }

    /// Start the serial driver with the port, its interrupt and the
    /// receiving end of the console channel.
    fn start_console(&self) -> Result<Budget> {
        let budget = self.service_budget(CONSOLE_FRAMES, CONSOLE_OBJECTS)?;
        let file = self.file("console").ok_or(Error::Gone)?;
        let listen = rights::RECEIVE | rights::SIGNAL;
        let ports = self.machine.ports(SERIAL_PORT, SERIAL_PORTS)?;
        let interrupt = self.machine.interrupt(SERIAL_LINE, &self.console, 1)?;
        let supervisor = self.supervisor.client(CONSOLE)?;
        let launch = Launch {
            space: &self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: b"",
        };
        launch.start(
            file,
            [
                (startup::LISTEN, self.console.duplicate(listen)?.into_raw()),
                ("ports", ports.into_raw()),
                ("irq", interrupt.into_raw()),
            ],
        )?;
        Ok(budget)
    }

    /// Start the main program with everything that is left.
    fn start_main(
        &self,
        name: &str,
        bundle: &Memory,
        services: &[Option<Service>; SERVICES],
    ) -> Result<()> {
        // Words after the first are the program's arguments.
        let (name, arguments) = name.split_once(' ').unwrap_or((name, ""));
        let file = self.file(name).ok_or(Error::Gone)?;
        let usage = self.budget.usage()?;
        let frames = (usage.frame_limit - usage.frames).saturating_sub(RESERVED_FRAMES);
        let objects = (usage.object_limit - usage.objects).saturating_sub(RESERVED_OBJECTS);
        let share = (usage.share - usage.shares_given).saturating_sub(RESERVED_SHARE);
        let budget = self.budget.create_with_share(frames, objects, share)?;
        let supervisor = self.supervisor.client(MAIN)?;
        let launch = Launch {
            space: &self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: arguments.as_bytes(),
        };
        let mut grants = [("", 0); 3 + SERVICES];
        // The handles to the console and to the services carry no badge, so
        // that the program can choose one for each program that it starts.
        grants[0] = (NAME, self.console.client(0)?.into_raw());
        let bundle = bundle.duplicate(rights::READ | rights::DUPLICATE)?;
        grants[1] = (startup::BUNDLE, bundle.into_raw());
        let system = self.supervisor.badged(rights::CALL, REQUEST)?;
        grants[2] = (system::NAME, system.into_raw());
        let mut count = 3;
        for service in services.iter().flatten() {
            let channel = service.channel.client(0)?;
            grants[count] = (service.name, channel.into_raw());
            count += 1;
        }
        launch.start_with(file, &grants[..count])?;
        // The program lives on without a name for its budget.
        budget.into_raw();
        Ok(())
    }
}
