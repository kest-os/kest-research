//! Supervise a user-mode prompt and one foreground child at a time.

use crate::arch::{serial, timer};
use crate::memory::{Frames, Prepared, program::prepare_inline};
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::dispatch::{Role, TURN, Wait};
use kest_kernel_core::output::Output;
use kest_kernel_core::program::{Catalogue, FRAME_LIMIT, Outcome, Refusal};
use kest_kernel_core::prompt::{self, Session};

pub(crate) fn run(frames: &mut Frames<'_>, files: Catalogue) {
    let programs = files.programs();
    let n = programs.len() as u8;
    // User code keeps the command byte in EDX and last reply in RBX
    // across reads. Only the selected position goes to the launch gate.
    let code = [
        0xb9, n, 0, 0, 0, // mov ecx, n
        0xbf, 2, 0, 0, 0, 0xcd, 0x82, // read on handle 2
        0x89, 0xc2, 0x2c, b'1', // mov edx, eax / sub al, '1'
        0x3c, n, 0x73, 12, // cmp al, n / jae next
        0x0f, 0xb6, 0xf0, 0xff, 0xc6, // movzx esi, al / inc esi
        0xff, 0xc7, 0xcd, 0x82, // launch on handle 3
        0x48, 0x89, 0xc3, // mov rbx, rax
        0xe2, 0xe3, // next: loop back to read
        0x31, 0xc0, 0xcd, 0x80, // exit 0
    ];
    if let Err(reason) = supervise(frames, &code, n, |frames, id| {
        let file = programs[usize::from(id - 1)];
        let reservation = frames.reserve(file, FRAME_LIMIT).map_err(Refusal::name)?;
        Ok(frames
            .prepare(reservation)
            .unwrap_or_else(|e| crate::reject::report(e)))
    }) {
        let mut line = serial::record();
        line.bytes(b"kest: session failed reason=");
        line.bytes(reason.as_bytes());
        line.finish();
    }
}

// Idle on the only CPU with delivery masked. No other program is
// runnable during the wait. Each interval uses a fresh PIT countdown.
pub(crate) fn input(intervals: usize) -> Result<Option<u8>, &'static str> {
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

pub(crate) fn supervise(
    frames: &mut Frames<'_>,
    code: &[u8],
    limit: u8,
    prepare: impl Fn(&mut Frames<'_>, u8) -> Result<Prepared, &'static str>,
) -> Result<(), &'static str> {
    let before = frames.free();
    let prompt = prepare_inline(frames, code)?;
    let mut line = serial::record();
    line.bytes(b"kest: prompt root=");
    line.hex(&prompt.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();

    let mut session = Session::new(limit);
    let mut program = prompt.start(NonZeroU8::MIN, Output::default());
    let mut reply = None;
    let mut commands = 0;
    let mut results = [0u64; 3];
    let mut launches = 0;
    let success = loop {
        let wait = match program.dispatch(frames, Role::Prompt(&mut session), reply, |_, _, _| {}) {
            ControlFlow::Break((Ok(outcome), count, _)) => {
                crate::report_outcome(outcome, count, frames.free());
                break outcome == Outcome::Exit(0) && commands == u64::from(limit);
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
                const TIMEOUT: usize = (30 * TICKS_PER_SECOND).div_ceil(TURN as usize);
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
            Wait::Launch(id) => {
                let free = frames.free();
                let value = match prepare(frames, id) {
                    Ok(child) => {
                        let mut line = serial::record();
                        line.bytes(b"kest: child id=");
                        line.decimal(id.into());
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
    Ok(())
}
