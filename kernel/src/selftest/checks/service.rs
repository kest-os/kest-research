//! Service reads and recovery with a distinct private root per resident.

use super::{Frames, Prepared, Verdict, prepare, serial};
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::dispatch::{Role, Wait};
use kest_kernel_core::output::Output;
use kest_kernel_core::service::{Client, Port};

// Read on handle 4. Return any error unchanged. Push R15 through R8
// to put the reply at 0x3000, then compare each byte with LF and add
// SETE's result to EAX. No input or expected count in this program.
pub(super) const CLIENT: &[u8] = b"\xbf\x04\0\0\0\xcd\x82\x48\x83\xf8\x40\x75\x2b\x89\xc1\
    \xbc\x40\x30\0\0\x41\x57\x41\x56\x41\x55\x41\x54\x41\x53\x41\x52\x41\x51\x41\x50\
    \x48\x89\xe6\x31\xc0\x31\xd2\x80\x3e\x0a\x0f\x94\xc2\x01\xd0\x48\xff\xc6\xe2\xf3\xcd\x80";

// Receive on handle 5, copy the generation to RSI, load R8..R15
// from the bytes following INT 0x80 and reply on handle 6.
const PROVIDER: &[u8] = b"\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\x48\x8d\x1d\x28\0\0\0\
    \x4c\x8b\x03\x4c\x8b\x4b\x08\x4c\x8b\x53\x10\x4c\x8b\x5b\x18\x4c\x8b\x63\x20\
    \x4c\x8b\x6b\x28\x4c\x8b\x73\x30\x4c\x8b\x7b\x38\xbf\x06\0\0\0\xcd\x82\xcd\x80";

// Guess both the handle and the generation. Exit with the denial.
const PEER: &[u8] = b"\xbf\x06\0\0\0\xbe\x01\0\0\0\xcd\x82\xcd\x80";

const SIZE: usize = 64;

pub(in crate::selftest) fn run(frames: &mut Frames<'_>, bundle_bytes: usize) -> Verdict {
    if bundle_bytes != SIZE {
        return Err("expected 64 input bytes");
    }
    let mut code = [0; PROVIDER.len() + SIZE];
    code[..PROVIDER.len()].copy_from_slice(PROVIDER);
    let bundle = frames.bundle_reader();
    for (i, byte) in code[PROVIDER.len()..].iter_mut().enumerate() {
        *byte = bundle(i);
    }

    let before = frames.free();
    let client = prepare(frames, CLIENT)?;
    let provider = match prepare(frames, &code) {
        Ok(value) => value,
        Err(reason) => {
            client
                .start(NonZeroU8::MIN, Output::default())
                .release(frames);
            assert_eq!(frames.free(), before);
            return Err(reason);
        }
    };
    let peer = match prepare(frames, PEER) {
        Ok(value) => value,
        Err(reason) => {
            for owner in [client, provider] {
                owner
                    .start(NonZeroU8::MIN, Output::default())
                    .release(frames);
            }
            assert_eq!(frames.free(), before);
            return Err(reason);
        }
    };
    let mut line = serial::record();
    line.bytes(b"kest: service client=");
    line.hex(&client.root().to_be_bytes());
    line.bytes(b" provider=");
    line.hex(&provider.root().to_be_bytes());
    line.bytes(b" peer=");
    line.hex(&peer.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();

    read(frames, &mut Port::default(), client, provider, Some(peer));
    assert_eq!(frames.free(), before);
    Ok(None)
}

fn read(
    frames: &mut Frames<'_>,
    port: &mut Port,
    client: Prepared,
    provider: Prepared,
    peer: Option<Prepared>,
) {
    let mut grant = Client::default();
    let client = client.start(NonZeroU8::MIN, Output::default());
    let ControlFlow::Continue((Wait::Read, paused)) =
        client.dispatch(frames, Role::Client(port, &mut grant), None, |_, _, _| {})
    else {
        panic!("client did not wait");
    };
    let mut line = serial::record();
    line.bytes(b"kest: waiting ticks=");
    line.decimal(grant.ticks().into());
    line.finish();

    if let Some(peer) = peer {
        let (outcome, count) = peer.run(frames);
        crate::report_outcome(outcome, count, frames.free());
    }
    assert!(port.charged());
    let provider = provider.start(NonZeroU8::MIN, Output::default());
    let ControlFlow::Break((Ok(outcome), count, None)) =
        provider.dispatch(frames, Role::Provider(port, &mut grant), None, |_, _, _| {})
    else {
        panic!("provider still runnable");
    };
    port.retire(&mut grant);
    crate::report_outcome(outcome, count, frames.free());
    let ControlFlow::Break((Ok(outcome), count, None)) =
        paused.dispatch(frames, Role::Client(port, &mut grant), None, |_, _, _| {})
    else {
        panic!("client still runnable");
    };
    crate::report_outcome(outcome, count, frames.free());
}

// Receive, send the first three words on handle 7, then execute UD2.
const FAULT: &[u8] = b"\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\x48\x8d\x1d\x14\0\0\
    \0\x4c\x8b\x03\x4c\x8b\x4b\x08\x4c\x8b\x53\x10\xbf\x07\0\0\
    \0\xcd\x82\x0f\x0b";

// Keep the live generation in RBP. Replay generation 1's prefix, then
// use the live generation for the fresh prefix and both suffix attempts.
// Exit with the status of the duplicate suffix on handle 8.
const REPLACE: &[u8] = b"\xbf\x05\0\0\0\xcd\x82\x48\x89\xc5\x48\x8d\x1d\x47\0\0\
    \0\x4c\x8b\x03\x4c\x8b\x4b\x08\x4c\x8b\x53\x10\xbf\x07\0\0\
    \0\xbe\x01\0\0\0\xcd\x82\x48\x89\xee\x4c\x8b\x43\x18\x4c\
    \x8b\x4b\x20\x4c\x8b\x53\x28\xcd\x82\xbf\x08\0\0\0\x4c\x8b\
    \x43\x30\x4c\x8b\x4b\x38\x4c\x8b\x53\x40\x4c\x8b\x5b\x48\x4c\x8b\
    \x63\x50\xcd\x82\xcd\x82\xcd\x80";

// Recovery bundle order: delayed prefix, new data, unrelated data.
const PREFIX_BYTES: usize = 24;
const PEER_OFFSET: usize = PREFIX_BYTES + SIZE;
const BUNDLE_BYTES: usize = PEER_OFFSET + SIZE;

// Hold the unrelated client's original reservation across the fault.
// Only one read can be live, so it runs after the failed wait ends.
pub(in crate::selftest) fn recovery(frames: &mut Frames<'_>, bundle_bytes: usize) -> Verdict {
    if bundle_bytes != BUNDLE_BYTES {
        return Err("expected recovery inputs");
    }
    let before = frames.free();
    let mut port = Port::default();
    let peer = prepare(frames, CLIENT)?;
    let mut line = serial::record();
    line.bytes(b"kest: peer root=");
    line.hex(&peer.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();

    let first = prepare(frames, CLIENT)
        .and_then(|client| round(frames, &mut port, client, FAULT, 0..PREFIX_BYTES));
    if let Err(reason) = first {
        peer.start(NonZeroU8::MIN, Output::default())
            .release(frames);
        assert_eq!(frames.free(), before);
        return Err(reason);
    }
    assert_eq!(frames.free(), before - 6);
    assert!(port.restart());
    round(frames, &mut port, peer, PROVIDER, PEER_OFFSET..BUNDLE_BYTES)?;
    assert_eq!(frames.free(), before);
    assert!(port.restart());
    let fresh = prepare(frames, CLIENT)?;
    round(frames, &mut port, fresh, REPLACE, 0..PEER_OFFSET)?;
    assert_eq!(frames.free(), before);
    Ok(None)
}

fn round(
    frames: &mut Frames<'_>,
    port: &mut Port,
    client: Prepared,
    instructions: &[u8],
    input: core::ops::Range<usize>,
) -> Result<(), &'static str> {
    let mut code = [0; REPLACE.len() + PEER_OFFSET];
    let len = instructions.len() + input.len();
    code[..instructions.len()].copy_from_slice(instructions);
    let bundle = frames.bundle_reader();
    for (byte, offset) in code[instructions.len()..len].iter_mut().zip(input) {
        *byte = bundle(offset);
    }
    let provider = match prepare(frames, &code[..len]) {
        Ok(program) => program,
        Err(reason) => {
            client
                .start(NonZeroU8::MIN, Output::default())
                .release(frames);
            return Err(reason);
        }
    };
    let mut line = serial::record();
    line.bytes(b"kest: read client=");
    line.hex(&client.root().to_be_bytes());
    line.bytes(b" provider=");
    line.hex(&provider.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();
    read(frames, port, client, provider, None);
    Ok(())
}

pub(super) fn limits(frames: &mut Frames<'_>) -> Verdict {
    use kest_kernel_core::program::Outcome;
    use kest_kernel_core::service::{BUSY, CANCELLED, LOST};

    let before = frames.free();
    for expected in [CANCELLED, LOST] {
        let mut port = Port::default();
        let mut grant = Client::default();
        let client = prepare(frames, CLIENT)?.start(NonZeroU8::MIN, Output::default());
        let ControlFlow::Continue((Wait::Read, paused)) = client.dispatch(
            frames,
            Role::Client(&mut port, &mut grant),
            None,
            |_, _, _| {},
        ) else {
            return Err("client missed wait");
        };
        // A competing read must return busy without displacing the
        // waiter. In the other run the service receives, then faults.
        let code = if expected == CANCELLED {
            CLIENT
        } else {
            b"\xbf\x05\0\0\0\xcd\x82\x0f\x0b"
        };
        let other = match prepare(frames, code) {
            Ok(program) => program.start(NonZeroU8::MIN, Output::default()),
            Err(reason) => {
                port.stop(&mut grant);
                paused.release(frames);
                return Err(reason);
            }
        };
        if expected == CANCELLED {
            let mut second = Client::default();
            let ControlFlow::Break((Ok(Outcome::Exit(value)), 6, None)) = other.dispatch(
                frames,
                Role::Client(&mut port, &mut second),
                None,
                |_, _, _| {},
            ) else {
                return Err("competing client blocked");
            };
            assert_eq!(value, BUSY as u32);
            port.cancel(&mut grant);
        } else {
            let ControlFlow::Break((Ok(Outcome::Fault(6)), 6, None)) = other.dispatch(
                frames,
                Role::Provider(&mut port, &mut grant),
                None,
                |_, _, _| {},
            ) else {
                return Err("missing provider fault");
            };
            port.retire(&mut grant);
        }
        assert!(!port.charged());
        assert_eq!(frames.free(), before - 6);
        let ControlFlow::Break((Ok(Outcome::Exit(value)), 6, None)) = paused.dispatch(
            frames,
            Role::Client(&mut port, &mut grant),
            None,
            |_, _, _| {},
        ) else {
            return Err("client did not finish");
        };
        if value != expected as u32 || frames.free() != before {
            return Err("wrong service failure or charge");
        }
    }
    Ok(None)
}
