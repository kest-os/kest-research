//! Supervise a bounded project launch. A stopped program never retains
//! its private frames. Work held outside the program can live longer.
use crate::arch::serial;
use crate::memory::{Frames, Prepared, program::Runnable};
use crate::storage::{Disk, Stage};
use core::num::NonZeroU8;
use core::ops::ControlFlow::{Break, Continue};
use kest_kernel_core::dispatch::{Role, Wait};
use kest_kernel_core::program::{FRAME_LIMIT, Outcome, Program, Project};
use kest_kernel_core::reject::Reject;
use kest_kernel_core::service::{
    project::{Port, Request},
    shared::Workload::{self, A, B},
};

// PIT intervals. The runner walks all address spaces before the first
// byte. Each read waits for one serial response or disk acknowledgement.
const START_TIMEOUT: usize = 180;
const READ_TIMEOUT: usize = 4;
const FRAME_BYTES: usize = 8 + 1 + 64;

fn prepare(frames: &mut Frames<'_>, program: Program) -> Result<Prepared, Reject> {
    let reservation = frames
        .reserve(program, FRAME_LIMIT)
        .map_err(|_| Reject::AddressSpace)?;
    frames.prepare(reservation)
}

struct Session {
    project: Project,
    port: Port,
    readers: [Option<Runnable>; 2],
    provider: Option<Runnable>,
    disk: Option<Disk>,
}

pub(crate) fn run(frames: &mut Frames<'_>, project: Project) {
    let before = frames.free();
    let mut session = Session {
        project,
        port: Port::new(project.bytes),
        readers: [None, None],
        provider: None,
        disk: None,
    };
    let result = session.run(frames);
    for reader in session.readers.into_iter().flatten() {
        reader.release(frames);
    }
    if let Some(provider) = session.provider {
        let (count, _) = provider.release(frames);
        session.port.close();
        if result.is_ok() {
            crate::report_release(count, frames.free());
        }
    }
    if let Some(disk) = session.disk {
        disk.release(frames);
        if result.is_ok() {
            crate::report_release(1, frames.free());
        }
    }
    assert_eq!(frames.free(), before);
    if let Err(reason) = result {
        crate::reject::report(reason);
    }
}

fn release(frames: &mut Frames<'_>, program: Runnable) {
    let (count, _) = program.release(frames);
    crate::report_release(count, frames.free());
}

fn launch(
    frames: &mut Frames<'_>,
    file: Program,
    slot: &mut Option<Runnable>,
) -> Result<u64, Reject> {
    assert!(slot.is_none());
    let prepared = prepare(frames, file)?;
    let root = prepared.root();
    *slot = Some(prepared.start(NonZeroU8::MIN, file.output()));
    Ok(root)
}

impl Session {
    fn run(&mut self, frames: &mut Frames<'_>) -> Result<(), Reject> {
        let project = self.project;
        let root = launch(frames, project.reader, &mut self.readers[0])?;
        let provider = launch(frames, project.provider, &mut self.provider)?;
        let peer = project
            .recovery
            .map(|r| launch(frames, r.peer, &mut self.readers[1]))
            .transpose()?;
        self.disk = project
            .disk
            .map(|layout| Disk::open(frames, layout))
            .transpose()?;
        let mut line = serial::record();
        line.bytes(b"kest: resident a=");
        line.hex(&root.to_be_bytes());
        line.bytes(b" b=");
        line.hex(&provider.to_be_bytes());
        line.bytes(b" available=");
        line.decimal(frames.free().into());
        if let Some(peer) = peer {
            line.bytes(b" peer=");
            line.hex(&peer.to_be_bytes());
        }
        if let Some(disk) = &self.disk {
            line.bytes(b" queue=");
            line.hex(&disk.address().to_be_bytes());
        }
        line.finish();
        if serial::receive(START_TIMEOUT)
            .ok()
            .flatten()
            .map(u32::from_le_bytes)
            != Some(project.bytes as u32)
        {
            return Err(Reject::InputLength);
        }

        // Run each eligible reader to its next wait or stop before
        // polling any transport. The provider receives in admission order.
        while self.readers.iter().any(Option::is_some) {
            for owner in [A, B] {
                if !self.port.waiting(owner) {
                    self.reader(frames, owner, root);
                }
            }
            if [A, B].into_iter().any(|owner| self.port.waiting(owner)) {
                self.serve(frames)?;
            }
        }
        Ok(())
    }

    fn reader(&mut self, frames: &mut Frames<'_>, owner: Workload, root: u64) {
        let slot = &mut self.readers[owner as usize];
        let Some(reader) = slot.take() else {
            return;
        };
        match reader.dispatch(
            frames,
            Role::Reader(&mut self.port, owner),
            None,
            |_, _, _| {},
        ) {
            Continue((Wait::Read, paused)) => *slot = Some(paused),
            Break((stop, count, output)) => {
                self.port.stop(owner);
                if let Some(output) = output {
                    crate::report_output(root, output.bytes());
                }
                let outcome = match stop {
                    Ok(outcome) => outcome,
                    Err(Wait::Exhausted) => Outcome::Deadline,
                    _ => unreachable!(),
                };
                crate::report_outcome(outcome, count, frames.free());
            }
            _ => unreachable!(),
        }
    }

    fn serve(&mut self, frames: &mut Frames<'_>) -> Result<(), Reject> {
        let provider = self.provider.take().expect("closed port admitted a read");
        match provider.dispatch(frames, Role::Source(&mut self.port), None, |_, _, _| {}) {
            Continue((Wait::Device, paused)) => {
                self.provider = Some(paused);
                let request = self.port.request().unwrap();
                let owner = self.port.fetching().unwrap();
                if self.project.recovery.is_some() && request.id == 1 && matches!(owner, A) {
                    self.port.stop(A);
                    release(frames, self.readers[0].take().unwrap());
                    assert!(self.port.replace(A));
                    let root = launch(frames, self.project.reader, &mut self.readers[0])?;
                    report(&self.port, b"reader", Some(root), frames);
                    return Ok(());
                }
                let interrupt = self
                    .project
                    .recovery
                    .is_some_and(|r| r.interrupt == request.id);
                if !self.exchange(frames, request, owner, interrupt) {
                    if let Some(provider) = self.provider.take() {
                        release(frames, provider);
                        self.port.close();
                    }
                } else if interrupt {
                    report(&self.port, b"retired", None, frames);
                    // The runner observes retirement before permitting reuse.
                    if serial::receive(START_TIMEOUT).ok().flatten()
                        != Some((!request.id).to_le_bytes())
                    {
                        return Err(Reject::InputLength);
                    }
                    assert!(self.port.replace_provider());
                    let root = launch(frames, self.project.provider, &mut self.provider)?;
                    report(&self.port, b"provider", Some(root), frames);
                }
            }
            Continue((Wait::Receive, paused)) => {
                self.provider = Some(paused);
                let mut line = serial::record();
                line.bytes(b"kest: reply ticks=");
                line.decimal(self.port.provider_ticks().into());
                line.finish();
                if self.project.recovery.is_some() {
                    report(&self.port, b"committed", None, frames);
                }
            }
            Break((_, count, _)) => {
                crate::report_release(count, frames.free());
                self.port.close();
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn exchange(
        &mut self,
        frames: &mut Frames<'_>,
        request: Request,
        owner: Workload,
        interrupt: bool,
    ) -> bool {
        let port = &mut self.port;
        let provider = &mut self.provider;
        assert!(port.submit(request.id));
        let timeout = if interrupt {
            START_TIMEOUT
        } else {
            READ_TIMEOUT
        };
        let reader = port.reader_ticks(owner);
        let ticks = port.provider_ticks();
        let mut stop = |frames: &mut Frames<'_>, port: &mut Port| {
            release(frames, provider.take().unwrap());
            port.close();
        };
        if let Some(disk) = self.disk.as_mut() {
            let result = disk.read(frames, request.offset, request.count, |stage, _, frames| {
                match stage {
                    Stage::Submitted if interrupt => stop(frames, port),
                    Stage::Used => {
                        report_read(request, reader, ticks);
                        if interrupt {
                            report(port, b"draining", None, frames);
                        }
                        if serial::receive(timeout).ok().flatten() != Some(request.id.to_le_bytes())
                        {
                            return Err(Reject::BlockCompletion);
                        }
                    }
                    _ => (),
                }
                Ok(())
            });
            return match result {
                Ok(bytes) => port.complete(request.id, request.count, bytes),
                Err(Reject::BlockActive) => crate::reject::report(Reject::BlockActive),
                Err(_) => false,
            };
        }
        report_read(request, reader, ticks);
        // A supervised stop splits the response after its header. Drain
        // exactly the selected payload before reopening this channel.
        let frame = if interrupt {
            let Ok(Some(header)) = serial::receive::<9>(READ_TIMEOUT) else {
                return false;
            };
            stop(frames, port);
            report(port, b"draining", None, frames);
            let Ok(Some(data)) = serial::receive::<64>(START_TIMEOUT) else {
                return false;
            };
            let mut frame = [0; FRAME_BYTES];
            frame[..9].copy_from_slice(&header);
            frame[9..].copy_from_slice(&data);
            frame
        } else {
            let Ok(Some(frame)) = serial::receive::<FRAME_BYTES>(READ_TIMEOUT) else {
                return false;
            };
            frame
        };
        let id = u64::from_le_bytes(frame[..8].try_into().unwrap());
        port.complete(id, frame[8], frame[9..].try_into().unwrap())
    }
}

fn report(port: &Port, event: &[u8], root: Option<u64>, frames: &Frames<'_>) {
    let [a, b] = port.charges();
    let mut line = serial::record();
    line.bytes(b"kest: project ");
    line.bytes(event);
    if let Some(root) = root {
        line.bytes(b" root=");
        line.hex(&root.to_be_bytes());
    }
    line.bytes(b" a=");
    line.decimal(a.into());
    line.bytes(b" b=");
    line.decimal(b.into());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();
}

fn report_read(request: Request, reader: u32, provider: u32) {
    let mut line = serial::record();
    line.bytes(b"kest: read id=");
    line.decimal(request.id);
    line.bytes(b" offset=");
    line.decimal(request.offset);
    line.bytes(b" count=");
    line.decimal(request.count.into());
    line.bytes(b" reader=");
    line.decimal(reader.into());
    line.bytes(b" provider=");
    line.decimal(provider.into());
    line.finish();
}
