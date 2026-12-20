//! A fixed catalogue and a single foreground child. The prompt alone
//! interprets command bytes. No user address crosses the request gate.

use super::{Frames, Outcome, Prepared, Verdict, kex1, reserve_inline, run_inline};
use crate::arch::{serial, timer};
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::output::Output;
use kest_kernel_core::prompt::{self, Child, Role, Session, Wait};

// ECX = 2. Read on handle 2. Compare AL with 'f' and 'r' to select
// ID 1 or 2 in ESI. Skip launch on any other byte. Launch on handle 3,
// loop to the next read, then exit with zero.
const PROMPT: &[u8] = b"\xb9\x02\0\0\0\xbf\x02\0\0\0\xcd\x82\xbe\x01\0\0\0\
    \x3c\x66\x74\x06\xff\xc6\x3c\x72\x75\x07\xbf\x03\0\0\0\xcd\x82\xe2\xe1\x31\xc0\xcd\x80";
const FAULT: &[u8] = b"\x0f\x0b";
// Try the prompt's input handle before returning 42.
const RETURN: &[u8] = b"\xbf\x02\0\0\0\xcd\x82\xb8\x2a\0\0\0\xcd\x80";

fn prepare(frames: &mut Frames<'_>, code: &[u8]) -> Result<Prepared, &'static str> {
    let reservation = reserve_inline(frames, code)?;
    Ok(frames
        .prepare_with(reservation, kex1(code))
        .unwrap_or_else(|reason| crate::reject::report(reason)))
}

// Idle on the only CPU with delivery masked. No other program is
// runnable in this check. Each interval uses a fresh PIT countdown.
fn input(intervals: usize) -> Result<Option<u8>, &'static str> {
    const DATA_READY: u8 = 1;
    // Overrun, parity, framing or break.
    const INPUT_ERRORS: u8 = 0x1e;
    const POLLS_PER_INTERVAL: usize = 1_000_000;
    for _ in 0..intervals {
        timer::arm();
        assert_eq!(timer::retire(), 0);
        for _ in 0..POLLS_PER_INTERVAL {
            if timer::remaining() == 0 {
                break;
            }
            let status = serial::read(serial::LINE_STATUS);
            if status & INPUT_ERRORS != 0 {
                return Err("serial input failed");
            }
            if status & DATA_READY != 0 {
                return Ok(Some(serial::read(serial::DATA)));
            }
            core::hint::spin_loop();
        }
        if timer::remaining() != 0 {
            return Err("idle timer failed");
        }
    }
    Ok(None)
}

pub(super) fn run(frames: &mut Frames<'_>) -> Verdict {
    let before = frames.free();
    let prompt = prepare(frames, PROMPT)?;
    let mut line = serial::record();
    line.bytes(b"kest: prompt root=");
    line.hex(&prompt.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();

    let mut session = Session::default();
    let mut program = prompt.start(NonZeroU8::MIN, Output::default());
    let mut reply = None;
    let mut commands = 0;
    let mut results = [0u64; 2];
    let mut launches = 0;
    let success = loop {
        let wait = match program.dispatch(frames, Role::Prompt(&mut session), reply, |_, _, _| {}) {
            ControlFlow::Break((Ok(outcome), count, _)) => {
                crate::report_outcome(outcome, count, frames.free());
                break outcome == Outcome::Exit(0) && commands == 2;
            }
            ControlFlow::Break((Err(reason), released, _)) => {
                assert_eq!(reason, Wait::Exhausted);
                serial::line(b"kest: session stopped reason=budget");
                crate::report_release(released, frames.free());
                break false;
            }
            ControlFlow::Continue((wait, paused)) => {
                program = paused;
                wait
            }
        };
        match wait {
            Wait::Input => {
                let mut line = serial::record();
                line.bytes(b"kest: prompt input ticks=");
                line.decimal(session.ticks().into());
                line.finish();
                // Round 30 seconds up to complete 65,536-tick intervals.
                const TICKS_PER_SECOND: usize = 1_193_182;
                const TIMEOUT: usize = (30 * TICKS_PER_SECOND).div_ceil(prompt::TURN as usize);
                let byte = match input(TIMEOUT) {
                    Ok(Some(byte)) => byte,
                    end => {
                        let (released, _) = program.release(frames);
                        let timed_out = matches!(end, Ok(None));
                        serial::line(if timed_out {
                            b"kest: session stopped reason=input-timeout"
                        } else {
                            b"kest: session stopped reason=input-error"
                        });
                        crate::report_release(released, frames.free());
                        break timed_out;
                    }
                };
                commands += 1;
                reply = Some(byte.into());
            }
            Wait::Launch(child) => {
                let (id, code) = match child {
                    Child::Fault => (1, FAULT),
                    Child::Return => (2, RETURN),
                };
                let free = frames.free();
                let value = match prepare(frames, code) {
                    Ok(child) => {
                        let mut line = serial::record();
                        line.bytes(b"kest: child id=");
                        line.decimal(id);
                        line.bytes(b" root=");
                        line.hex(&child.root().to_be_bytes());
                        line.bytes(b" ticks=");
                        line.decimal(session.ticks().into());
                        line.bytes(b" available=");
                        line.decimal(frames.free().into());
                        line.finish();
                        let (outcome, count) = child.run(frames);
                        assert_eq!(frames.free(), free);
                        crate::report_outcome(outcome, count, frames.free());
                        prompt::reply(outcome, count)
                    }
                    Err(reason) => {
                        assert_eq!(frames.free(), free);
                        let mut line = serial::record();
                        line.bytes(b"kest: child refused reason=");
                        line.bytes(reason.as_bytes());
                        line.finish();
                        prompt::REFUSED
                    }
                };
                results[launches] = value;
                reply = Some(results[launches]);
                launches += 1;
            }
            _ => unreachable!(),
        }
    };
    assert_eq!(frames.free(), before);
    let mut line = serial::record();
    line.bytes(b"kest: session commands=");
    line.decimal(commands);
    line.bytes(b" launches=");
    line.decimal(launches as u64);
    line.bytes(b" held=");
    line.decimal((before - frames.free()).into());
    line.finish();
    if !success {
        return Err("prompt ended early");
    }
    Ok(None)
}

pub(super) fn limits(frames: &mut Frames<'_>) -> Verdict {
    let before = frames.free();
    for handle in [2, 3] {
        let code = [
            0xbf, handle, 0, 0, 0, 0xbe, 1, 0, 0, 0, 0xcd, 0x82, 0xcd, 0x80,
        ];
        if run_inline(frames, &code)? != Outcome::Exit(u32::MAX) {
            return Err("child used a prompt grant");
        }
    }
    if input(1)?.is_some() {
        return Err("unexpected idle input");
    }
    // Suspend on a real read, then request an unlisted ID or spin
    // through the remaining ticks. Neither case may admit a child.
    for (code, expected) in [
        (
            b"\xbf\x02\0\0\0\xcd\x82\xbf\x03\0\0\0\xbe\x09\0\0\0\xcd\x82\xcd\x80".as_slice(),
            Outcome::Exit(prompt::REFUSED as u32),
        ),
        (b"\xbf\x02\0\0\0\xcd\x82\xeb\xfe", Outcome::Deadline),
    ] {
        let mut session = Session::default();
        // Start the second command with half a turn. A fresh full
        // countdown would exceed the remainder even on a slow host.
        assert_eq!(session.request(2, 0, || prompt::TURN / 2), Ok(Wait::Input));
        let program = prepare(frames, code)?.start(NonZeroU8::MIN, Output::default());
        let ControlFlow::Continue((Wait::Input, paused)) =
            program.dispatch(frames, Role::Prompt(&mut session), None, |_, _, _| {})
        else {
            return Err("missing input wait");
        };
        let ControlFlow::Break((Ok(outcome), 6, None)) =
            paused.dispatch(frames, Role::Prompt(&mut session), Some(0), |_, _, _| {})
        else {
            return Err("unexpected prompt wait");
        };
        if outcome != expected {
            return Err("incorrect refusal or budget");
        }
    }
    // An unrelated resident must survive cancellation of both owners.
    let peer = prepare(frames, RETURN)?;
    // Cancel while a prompt is waiting for its foreground child.
    let mut session = Session::default();
    let program = prepare(frames, PROMPT)?.start(NonZeroU8::MIN, Output::default());
    let ControlFlow::Continue((Wait::Input, paused)) =
        program.dispatch(frames, Role::Prompt(&mut session), None, |_, _, _| {})
    else {
        return Err("missing command");
    };
    let ControlFlow::Continue((Wait::Launch(Child::Return), owner)) = paused.dispatch(
        frames,
        Role::Prompt(&mut session),
        Some(b'r'.into()),
        |_, _, _| {},
    ) else {
        return Err("missing foreground child");
    };
    let child = prepare(frames, RETURN)?.start(NonZeroU8::MIN, Output::default());
    let ControlFlow::Break((Err(Wait::Cancelled), 6, None)) =
        child.dispatch(frames, Role::CancelOnEntry, None, |_, _, _| {})
    else {
        return Err("dependent resumed after cancellation");
    };
    assert_eq!(frames.free(), before - 12);
    owner.release(frames);
    if frames.free() != before - 6
        || peer.run(frames) != (Outcome::Exit(42), 6)
        || frames.free() != before
    {
        return Err("cancellation affected another program");
    }
    Ok(None)
}
