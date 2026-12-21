//! Stop one client while its service still holds a delivered read.

use super::{Frames, Verdict, prepare, serial, service::CLIENT};
use crate::memory::program::Runnable;
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::dispatch::{Role, Wait};
use kest_kernel_core::output::Output;
use kest_kernel_core::service::shared::{
    Shared,
    Workload::{A, B},
};

// Request a read. Only BUSY (-2) reaches the ordinary client's read.
// Anything else jumps straight to its exit with the unexpected result.
const RETRY: &[u8] = b"\xbf\x04\0\0\0\xcd\x82\x48\x83\xf8\xfe\x75\x38";

// Keep the first generation in RBP. Try to retire it before stop,
// then wait for the peer and reply from the second 64-byte buffer.
// Retire the abandoned use on handle 9 and receive the replacement.
// Replay the retirement and old reply before sending the first buffer
// with the replacement's generation from RCX.
const SERVER: &[u8] = b"\xbf\x05\0\0\0\xcd\x82\x48\x89\xc5\x48\x89\xc6\xbf\x09\0\0\0\
    \xcd\x82\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\x48\x8d\x1d\xb2\0\0\
    \0\x4c\x8b\x03\x4c\x8b\x4b\x08\x4c\x8b\x53\x10\x4c\x8b\x5b\x18\x4c\x8b\
    \x63\x20\x4c\x8b\x6b\x28\x4c\x8b\x73\x30\x4c\x8b\x7b\x38\xbf\x06\0\0\
    \0\xcd\x82\x48\x89\xee\xbf\x09\0\0\0\xcd\x82\xbf\x05\0\0\0\
    \xcd\x82\x48\x89\xc1\xbf\x09\0\0\0\xcd\x82\xbf\x06\0\0\0\xcd\
    \x82\x48\x89\xce\x48\x83\xeb\x40\x4c\x8b\x03\x4c\x8b\x4b\x08\x4c\x8b\x53\
    \x10\x4c\x8b\x5b\x18\x4c\x8b\x63\x20\x4c\x8b\x6b\x28\x4c\x8b\x73\x30\x4c\
    \x8b\x7b\x38\xcd\x82\xcd\x80";

fn launch(frames: &mut Frames<'_>, code: &[u8]) -> Result<Runnable, &'static str> {
    let program = prepare(frames, code)?;
    let mut line = serial::record();
    line.bytes(b"kest: workload root=");
    line.hex(&program.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();
    Ok(program.start(NonZeroU8::MIN, Output::default()))
}

fn pair(frames: &mut Frames<'_>, a: &[u8], b: &[u8]) -> Result<[Runnable; 2], &'static str> {
    let first = launch(frames, a)?;
    match launch(frames, b) {
        Ok(second) => Ok([first, second]),
        Err(reason) => {
            first.release(frames);
            Err(reason)
        }
    }
}

fn charges(port: &Shared, ticks: Option<u32>) {
    let [a, b] = port.charges();
    let mut line = serial::record();
    line.bytes(b"kest: uses a=");
    line.decimal(a.into());
    line.bytes(b" b=");
    line.decimal(b.into());
    if let Some(left) = ticks {
        line.bytes(b" ticks=");
        line.decimal(left.into());
    }
    line.finish();
}

fn pause(frames: &mut Frames<'_>, program: Runnable, role: Role<'_>, expected: Wait) -> Runnable {
    let ControlFlow::Continue((wait, program)) = program.dispatch(frames, role, None, |_, _, _| {})
    else {
        panic!("program did not wait");
    };
    assert_eq!(wait, expected);
    program
}

fn finish(frames: &mut Frames<'_>, program: Runnable, role: Role<'_>) {
    let ControlFlow::Break((Ok(outcome), count, None)) =
        program.dispatch(frames, role, None, |_, _, _| {})
    else {
        panic!("unexpected wait");
    };
    crate::report_outcome(outcome, count, frames.free());
}

pub(in crate::selftest) fn run(frames: &mut Frames<'_>, bundle_bytes: usize) -> Verdict {
    const INPUT: usize = 2 * 64;
    if bundle_bytes != INPUT {
        return Err("expected two service buffers");
    }
    let mut code = [0; SERVER.len() + INPUT];
    code[..SERVER.len()].copy_from_slice(SERVER);
    let bundle = frames.bundle_reader();
    for (i, byte) in code[SERVER.len()..].iter_mut().enumerate() {
        *byte = bundle(i);
    }
    let before = frames.free();
    let mut port = Shared::default();
    let [first, server] = pair(frames, CLIENT, &code)?;
    let first = pause(frames, first, Role::Member(&mut port, A), Wait::Read);
    charges(&port, Some(port.client(A).ticks()));
    let server = pause(frames, server, Role::Server(&mut port), Wait::Receive);
    charges(&port, Some(port.ticks()));

    port.stop(A);
    let (count, _) = first.release(frames);
    serial::line(b"kest: stopped reason=supervisor");
    crate::report_release(count, frames.free());

    let mut retry = [0; RETRY.len() + CLIENT.len()];
    retry[..RETRY.len()].copy_from_slice(RETRY);
    retry[RETRY.len()..].copy_from_slice(CLIENT);
    let [next, peer] = match pair(frames, &retry, CLIENT) {
        Ok(pair) => pair,
        Err(reason) => {
            server.release(frames);
            port.retire();
            assert_eq!(frames.free(), before);
            return Err(reason);
        }
    };
    assert!(port.replace(A));
    let next = pause(frames, next, Role::Member(&mut port, A), Wait::Busy);
    charges(&port, Some(port.client(A).ticks()));
    let peer = pause(frames, peer, Role::Member(&mut port, B), Wait::Read);
    charges(&port, Some(port.client(B).ticks()));
    let server = pause(frames, server, Role::Server(&mut port), Wait::Receive);
    charges(&port, Some(port.ticks()));
    finish(frames, peer, Role::Member(&mut port, B));

    let next = pause(frames, next, Role::Member(&mut port, A), Wait::Read);
    charges(&port, Some(port.client(A).ticks()));
    finish(frames, server, Role::Server(&mut port));
    port.retire();
    finish(frames, next, Role::Member(&mut port, A));
    charges(&port, None);
    assert_eq!(frames.free(), before);
    Ok(None)
}
