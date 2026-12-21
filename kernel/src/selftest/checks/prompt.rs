//! A fixed catalogue and a single foreground child. The prompt alone
//! interprets command bytes. No user address crosses the request gate.

use super::{Frames, Outcome, Verdict, prepare, run_inline};
use crate::prompt::input;
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::dispatch::{Role, TURN, Wait};
use kest_kernel_core::output::Output;
use kest_kernel_core::prompt::{self, Session};

// ECX = 2. Read on handle 2. Compare AL with 'f' and 'r' to select
// ID 1 or 2 in ESI. Skip launch on any other byte. Launch on handle 3,
// loop to the next read, then exit with zero.
const PROMPT: &[u8] = b"\xb9\x02\0\0\0\xbf\x02\0\0\0\xcd\x82\xbe\x01\0\0\0\
    \x3c\x66\x74\x06\xff\xc6\x3c\x72\x75\x07\xbf\x03\0\0\0\xcd\x82\xe2\xe1\x31\xc0\xcd\x80";
const FAULT: &[u8] = b"\x0f\x0b";
// Try the prompt's input handle before returning 42.
const RETURN: &[u8] = b"\xbf\x02\0\0\0\xcd\x82\xb8\x2a\0\0\0\xcd\x80";

pub(super) fn run(frames: &mut Frames<'_>) -> Verdict {
    crate::prompt::supervise(frames, PROMPT, 2, |frames, id| {
        prepare(frames, [FAULT, RETURN][usize::from(id - 1)])
    })?;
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
        assert_eq!(session.request(2, 0, || TURN / 2), Ok(Wait::Input));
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
    let ControlFlow::Continue((Wait::Launch(2), owner)) = paused.dispatch(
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
