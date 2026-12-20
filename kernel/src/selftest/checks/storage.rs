//! One supervised read. The provider can request bytes and return them
//! to its client. Only this code can submit or reset the device.

mod pci;

use super::{Frames, Verdict, prepare, prompt, serial, service::CLIENT};
use core::hint::spin_loop;
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::dispatch::{Role, Wait};
use kest_kernel_core::output::Output;
use kest_kernel_core::reject::Reject;
use kest_kernel_core::service::{Client, Port, block::Block};
use kest_kernel_core::virtio::{self, Submitted};

// Receive on handle 5. Use that generation in RSI to request the
// sector on handle 10, then forward R8..R15 unchanged on handle 6.
const PROVIDER: &[u8] = b"\xbf\x05\0\0\0\xcd\x82\x48\x89\xc6\xbf\x0a\0\0\0\xcd\x82\
    \xbf\x06\0\0\0\xcd\x82\xcd\x80";

fn checkpoint(phase: &[u8], queue: &Submitted, frames: &Frames<'_>) -> Result<(), Reject> {
    let mut line = serial::record();
    line.bytes(b"kest: storage queue=");
    line.hex(&queue.frame().address().to_be_bytes());
    line.bytes(b" phase=");
    line.bytes(phase);
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();
    // Keep the queue stable while the runner reads it through QEMU.
    if prompt::input(180) != Ok(Some(b'k')) {
        return Err(Reject::BlockSetup);
    }
    Ok(())
}

fn transfer(
    frames: &mut Frames<'_>,
    submitted: impl FnOnce(&mut Frames<'_>),
) -> Result<[u64; 8], Reject> {
    let device = pci::Device::open()?;
    let Ok(mut frame) = frames.allocate() else {
        if !device.reset().verified() {
            return Err(Reject::BlockActive);
        }
        return Err(Reject::BlockSetup);
    };
    let base = frame.address();
    frames.write(&mut frame, virtio::initial(base));
    let queue = Submitted::new(frame);
    let result = (|| {
        if !frames.matches(queue.frame(), virtio::initial(base)) {
            return Err(Reject::BlockSetup);
        }
        device.configure(&queue)?;
        checkpoint(b"ready", &queue, frames)?;
        device.submit()?;
        submitted(frames);
        let seen = frames.inspect(queue.frame(), |read| {
            for _ in 0..1_000_000 {
                if virtio::used_index(read(virtio::USED / 8)) != 0 {
                    return true;
                }
                spin_loop();
            }
            false
        });
        if !seen || !device.running() {
            return Err(Reject::BlockCompletion);
        }
        checkpoint(b"used", &queue, frames)
    })();
    // Every path after exposing the frame goes through the same reset.
    // On failed proof the token is lost, so no subsequent release can run.
    let frame = queue.retire(device.reset())?;
    let result = result.and_then(|()| frames.inspect(&frame, |read| virtio::completion(read)));
    frames.assert_program_inactive();
    frames.release(frame);
    let mut line = serial::record();
    line.bytes(b"kest: storage retired available=");
    line.decimal(frames.free().into());
    line.finish();
    result
}

pub(super) fn run(frames: &mut Frames<'_>, interrupt: bool) -> Verdict {
    let before = frames.free();
    let client = prepare(frames, CLIENT)?;
    let provider = match prepare(frames, PROVIDER) {
        Ok(provider) => provider,
        Err(reason) => {
            client
                .start(NonZeroU8::MIN, Output::default())
                .release(frames);
            return Err(reason);
        }
    };
    let mut line = serial::record();
    line.bytes(b"kest: storage client=");
    line.hex(&client.root().to_be_bytes());
    line.bytes(b" provider=");
    line.hex(&provider.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();

    let mut port = Port::default();
    let mut grant = Client::default();
    let mut block = Block::default();
    let client = client.start(NonZeroU8::MIN, Output::default());
    let provider = provider.start(NonZeroU8::MIN, Output::default());
    let ControlFlow::Continue((Wait::Read, client)) = client.dispatch(
        frames,
        Role::Client(&mut port, &mut grant),
        None,
        |_, _, _| {},
    ) else {
        panic!("client did not wait");
    };
    let ControlFlow::Continue((Wait::Device, provider)) = provider.dispatch(
        frames,
        Role::Block(&mut port, &mut grant, &mut block),
        None,
        |_, _, _| {},
    ) else {
        panic!("provider did not request a sector");
    };
    let mut line = serial::record();
    line.bytes(b"kest: storage waiting client=");
    line.decimal(grant.ticks().into());
    line.bytes(b" provider=");
    line.decimal(block.ticks().into());
    line.finish();

    let mut provider = Some(provider);
    let mut stop = |frames: &mut Frames<'_>| {
        let Some(program) = provider.take() else {
            return;
        };
        block.stop();
        let (released, _) = program.release(frames);
        serial::line(b"kest: stopped reason=supervisor");
        crate::report_release(released, frames.free());
    };
    let result = transfer(frames, |frames| {
        if interrupt {
            stop(frames);
        }
    });
    match result {
        Err(Reject::BlockActive) => crate::reject::report(Reject::BlockActive),
        Err(reason) => {
            let mut line = serial::record();
            line.bytes(b"kest: storage refused reason=");
            line.bytes(reason.name().as_bytes());
            line.finish();
            stop(frames);
        }
        Ok(words) if interrupt => {
            assert!(!block.complete(&port, words));
            assert!(port.charged());
        }
        Ok(words) => {
            assert!(block.complete(&port, words));
            let ControlFlow::Break((Ok(outcome), count, None)) = provider.unwrap().dispatch(
                frames,
                Role::Block(&mut port, &mut grant, &mut block),
                None,
                |_, _, _| {},
            ) else {
                panic!("provider did not finish");
            };
            crate::report_outcome(outcome, count, frames.free());
        }
    }
    port.retire(&mut grant);
    let ControlFlow::Break((Ok(outcome), count, None)) = client.dispatch(
        frames,
        Role::Client(&mut port, &mut grant),
        None,
        |_, _, _| {},
    ) else {
        panic!("client did not finish");
    };
    crate::report_outcome(outcome, count, frames.free());
    assert!(!port.charged() && frames.free() == before);
    Ok(None)
}
