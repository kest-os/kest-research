//! Run one reader and its isolated provider. Serial input belongs exclusively
//! to this boot. A failed exchange closes it for the rest of the launch.
use crate::arch::serial;
use crate::memory::{Frames, Prepared, program::Runnable};
use core::num::NonZeroU8;
use core::ops::ControlFlow::{Break, Continue};
use kest_kernel_core::dispatch::{Role, Wait};
use kest_kernel_core::program::{FRAME_LIMIT, Outcome, Program, Project};
use kest_kernel_core::reject::Reject;
use kest_kernel_core::service::project::Port;

// PIT intervals. The runner walks both address spaces before the first
// byte, while a read needs only a bounded slice of the frozen object.
const START_TIMEOUT: usize = 180;
const READ_TIMEOUT: usize = 4;
const FRAME_BYTES: usize = 8 + 1 + 64;

fn prepare(frames: &mut Frames<'_>, program: Program) -> Result<Prepared, Reject> {
    let reservation = frames
        .reserve(program, FRAME_LIMIT)
        .map_err(|_| Reject::AddressSpace)?;
    frames.prepare(reservation)
}

pub(crate) fn run(frames: &mut Frames<'_>, project: Project) {
    let before = frames.free();
    let reader =
        prepare(frames, project.reader).unwrap_or_else(|reason| crate::reject::report(reason));
    let root = reader.root();
    let mut reader = reader.start(NonZeroU8::MIN, project.reader.output());
    let provider = match prepare(frames, project.provider) {
        Ok(p) => p,
        Err(reason) => {
            reader.release(frames);
            crate::reject::report(reason)
        }
    };
    let mut line = serial::record();
    line.bytes(b"kest: resident a=");
    line.hex(&root.to_be_bytes());
    line.bytes(b" b=");
    line.hex(&provider.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();
    let provider = provider.start(NonZeroU8::MIN, project.provider.output());
    let mut port = Port::new(project.bytes);
    // Before either launch, require the runner to confirm the backing length.
    if serial::receive(START_TIMEOUT)
        .ok()
        .flatten()
        .map(u32::from_le_bytes)
        != Some(project.bytes as u32)
    {
        reader.release(frames);
        provider.release(frames);
        crate::reject::report(Reject::InputLength)
    }
    let mut provider = Some(provider);
    loop {
        match reader.dispatch(frames, Role::Reader(&mut port), None, |_, _, _| {}) {
            Continue((Wait::Read, paused)) => {
                reader = paused;
                provider = serve(
                    frames,
                    &mut port,
                    provider.take().expect("closed port admitted a read"),
                );
                if provider.is_none() {
                    port.close();
                }
            }
            Break((stop, count, output)) => {
                if let Some(output) = output {
                    crate::report_output(root, output.bytes());
                }
                let outcome = match stop {
                    Ok(outcome) => outcome,
                    Err(Wait::Exhausted) => Outcome::Deadline,
                    _ => unreachable!(),
                };
                crate::report_outcome(outcome, count, frames.free());
                break;
            }
            _ => unreachable!(),
        }
    }
    if let Some(provider) = provider {
        let (count, _) = provider.release(frames);
        crate::report_release(count, frames.free());
    }
    assert_eq!(frames.free(), before);
}

fn serve(frames: &mut Frames<'_>, port: &mut Port, mut provider: Runnable) -> Option<Runnable> {
    loop {
        match provider.dispatch(frames, Role::Source(port), None, |_, _, _| {}) {
            Continue((Wait::Device, paused)) => {
                provider = paused;
                if !exchange(port) {
                    let (count, _) = provider.release(frames);
                    crate::report_release(count, frames.free());
                    return None;
                }
            }
            Continue((Wait::Receive, paused)) => {
                let mut line = serial::record();
                line.bytes(b"kest: reply ticks=");
                line.decimal(port.provider_ticks().into());
                line.finish();
                return Some(paused);
            }
            Break((_, count, _)) => {
                crate::report_release(count, frames.free());
                return None;
            }
            _ => unreachable!(),
        }
    }
}

fn exchange(port: &mut Port) -> bool {
    let request = port.request().unwrap();
    let mut line = serial::record();
    line.bytes(b"kest: read id=");
    line.decimal(request.id);
    line.bytes(b" offset=");
    line.decimal(request.offset);
    line.bytes(b" count=");
    line.decimal(request.count.into());
    line.bytes(b" reader=");
    line.decimal(port.reader_ticks().into());
    line.bytes(b" provider=");
    line.decimal(port.provider_ticks().into());
    line.finish();
    // Both programs are suspended. End input permanently on the first
    // timeout or framing error, even if a partial response arrived.
    let Ok(Some(frame)) = serial::receive::<FRAME_BYTES>(READ_TIMEOUT) else {
        return false;
    };
    let id = u64::from_le_bytes(frame[..8].try_into().unwrap());
    port.complete(id, frame[8], frame[9..].try_into().unwrap())
}
