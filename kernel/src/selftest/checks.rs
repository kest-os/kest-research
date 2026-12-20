//! Checks: tests that inspect the running kernel and return a verdict.

mod prompt;
pub(super) mod search;
pub(super) mod service;
mod storage;
pub(super) mod workload;

use crate::arch::serial;
use crate::memory::{Frames, Prepared};
use core::arch::asm;
use core::iter::repeat_n;
use core::num::NonZeroU8;
use core::ops::ControlFlow;
use kest_kernel_core::frames::Frame;
use kest_kernel_core::inventory::{PAGE_SIZE, RAM_BYTES};
use kest_kernel_core::output::Output;
use kest_kernel_core::paging::{ENTRIES, user};
use kest_kernel_core::program::{FRAME_LIMIT, Outcome, Program, Refusal, Reservation};

/// The reuse check runs last, so its cleared frame stays available for
/// the runner to inspect in physical memory after the halt.
pub(super) type Verdict = Result<Option<u64>, &'static str>;
pub(super) type Run = fn(&mut Frames<'_>) -> Verdict;

/// These checks need their own records or leave frames for inspection at
/// halt. A later allocation could overwrite a returned program's frames.
pub(super) const ISOLATED: &[(&str, Run)] = &[
    ("serial-numbers", serial_numbers),
    ("program-resident-a-first", |frames| resident(frames, false)),
    ("program-resident-b-first", |frames| resident(frames, true)),
    ("program-switch", switch_programs),
    ("program-prompt", prompt::run),
    ("program-storage", |frames| storage::run(frames, false)),
    ("program-storage-interrupt", |frames| {
        storage::run(frames, true)
    }),
    ("program-output-limit", output_limit),
    ("program-output-deadline", output_deadline),
    ("program-survives-fault", |frames| {
        // mov esp, 0 / std / ud2. A fault discards the unused turn.
        survive(frames, b"\xbc\0\0\0\0\xfd\x0f\x0b", 2, Outcome::Fault(6))
    }),
    ("program-survives-forced-stop", |frames| {
        survive(frames, LOOP, 1, Outcome::Deadline)
    }),
];

pub(super) const CHECKS: &[(&str, Run)] = &[
    (
        "frames-are-distinct-and-accounted",
        frames_are_distinct_and_accounted,
    ),
    (
        "reused-program-frame-starts-zeroed",
        reused_program_frame_starts_zeroed,
    ),
    (
        "second-program-runs-after-fault",
        second_program_runs_after_fault,
    ),
    (
        "second-program-runs-after-forced-stop",
        second_program_runs_after_forced_stop,
    ),
    ("pending-stop-after-exit", |frames| {
        // int 0x80 with the initial EAX of zero.
        pending_stop(frames, b"\xcd\x80", Outcome::Exit(0))
    }),
    ("pending-stop-after-fault", |frames| {
        // ud2
        pending_stop(frames, b"\x0f\x0b", Outcome::Fault(6))
    }),
    (
        "repeated-launches-do-not-leak-frames",
        repeated_launches_do_not_leak_frames,
    ),
    ("timer-gate-is-privileged", timer_gate_is_privileged),
    ("output-ends-on-fault", output_ends_on_fault),
    ("prompt-limits", prompt::limits),
    ("service-limits", service::limits),
    ("memory-allowance-at-launch", memory_allowance_at_launch),
    ("frames-are-zeroed-on-reuse", frames_are_zeroed_on_reuse),
];

const EXHAUSTED: &str = "the pool ran out of frames";
const FRAME_COUNT: usize = (RAM_BYTES / PAGE_SIZE) as usize;

fn serial_numbers(_: &mut Frames<'_>) -> Verdict {
    let mut line = serial::record();
    line.bytes(b"kest: numbers ");
    line.decimal(0);
    let mut power = 1_u64;
    while let Some(next) = power.checked_mul(10) {
        line.bytes(b" ");
        line.decimal(next - 1);
        line.bytes(b" ");
        line.decimal(next);
        power = next;
    }
    line.bytes(b" ");
    line.decimal(u64::MAX);
    line.bytes(b" hex=");
    line.hex(&[0, 1, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    line.finish();
    Ok(None)
}

fn frames_are_distinct_and_accounted(frames: &mut Frames<'_>) -> Verdict {
    const COUNT: usize = 64;
    /// Repeats a small number in every byte of a word.
    const EVERY_BYTE: u64 = 0x0101_0101_0101_0101;
    let before = frames.allocated();
    let mut held: [Option<Frame>; COUNT] = [const { None }; COUNT];
    let mut exhausted = false;
    for slot in &mut held {
        match frames.allocate() {
            Ok(frame) => *slot = Some(frame),
            Err(_) => {
                exhausted = true;
                break;
            }
        }
    }
    if exhausted {
        for frame in held.into_iter().rev().flatten() {
            frames.release(frame);
        }
        return Err(if frames.allocated() == before {
            EXHAUSTED
        } else {
            "releases were not counted"
        });
    }
    let mut verdict = Ok(None);
    if frames.allocated() != before + COUNT as u32 {
        verdict = Err("allocations were not counted");
    }

    // Give every frame its own pattern, then read them all back. Two tokens
    // for one frame would make one pattern overwrite another.
    let pattern = |index: usize| EVERY_BYTE * (index as u64 + 1);
    for (index, frame) in held.iter_mut().flatten().enumerate() {
        if !frames.matches(frame, repeat_n(0, ENTRIES)) {
            verdict = Err("a new frame was not zeroed");
        }
        frames.write(frame, repeat_n(pattern(index), ENTRIES));
    }
    for (index, frame) in held.iter().flatten().enumerate() {
        if !frames.matches(frame, repeat_n(pattern(index), ENTRIES)) {
            verdict = Err("two frames share the same memory");
        }
    }

    for frame in held.into_iter().flatten() {
        frames.release(frame);
    }
    if frames.allocated() != before {
        verdict = Err("releases were not counted");
    }
    verdict
}

/// Give every inline program the same reader type so the image needs
/// only one copy of the code that prepares and verifies its frames.
fn kex1(code: &[u8]) -> impl Fn(usize) -> u8 + Copy + '_ {
    move |offset| {
        if offset < 4 {
            b"KEX1"[offset]
        } else if offset < 8 {
            (code.len() as u32).to_le_bytes()[offset - 4]
        } else {
            code[offset - 8]
        }
    }
}

fn reused_program_frame_starts_zeroed(frames: &mut Frames<'_>) -> Verdict {
    const PATTERN: u64 = 0x5a5a_5a5a_5a5a_5a5a;
    // mov edi, 0x3000 / mov ecx, 512 / movabs rax, 0x5a5a... /
    // rep stosq / mov eax, 0x5a / int 0x80
    const WRITER: &[u8] = b"\xbf\0\x30\0\0\xb9\0\x02\0\0\x48\xb8\x5a\x5a\x5a\x5a\x5a\x5a\x5a\x5a\xf3\x48\xab\xb8\x5a\0\0\0\xcd\x80";
    // mov esi, 0x3000 / mov ecx, 512 / xor edx, edx /
    // loop: or rdx, [rsi] / add rsi, 8 / dec ecx / jnz loop /
    // mov rax, rdx / shr rdx, 32 / or eax, edx / xor eax, 42 / int 0x80
    const READER: &[u8] = b"\xbe\0\x30\0\0\xb9\0\x02\0\0\x31\xd2\x48\x0b\x16\x48\x83\xc6\x08\xff\xc9\x75\xf5\x48\x89\xd0\x48\xc1\xea\x20\x09\xd0\x83\xf0\x2a\xcd\x80";

    let Ok(writer) = Program::parse(8 + WRITER.len(), kex1(WRITER)) else {
        return Err("invalid writer program");
    };
    let Ok(reader) = Program::parse(8 + READER.len(), kex1(READER)) else {
        return Err("invalid reader program");
    };

    // Track every physical frame filled by a writer program. Regardless of
    // pool search order, a later launch eventually receives one of them as
    // its stack frame and checks every byte from user mode.
    let mut dirty = [0_u8; FRAME_COUNT.div_ceil(8)];
    loop {
        let available = frames.free();
        let mut reservation = frames.reserve(writer, FRAME_LIMIT).map_err(Refusal::name)?;
        let stack = reservation.frames[user::STACK_SLOT].number();
        let byte = &mut dirty[stack as usize / 8];
        let bit = 1 << (stack % 8);
        if *byte & bit != 0 {
            reservation.program = reader;
            let Ok(prepared) = frames.prepare_with(reservation, kex1(READER)) else {
                return Err("a reused program stack was not zeroed before launch");
            };
            let (outcome, reclaimed) = prepared.run(frames);
            if reclaimed != user::CLAIM_COUNT as u32 || frames.free() != available {
                return Err("reused program frames were not reclaimed");
            }
            return if outcome == Outcome::Exit(42) {
                Ok(None)
            } else {
                Err("the second program saw nonzero memory")
            };
        }

        let Ok(prepared) = frames.prepare_with(reservation, kex1(WRITER)) else {
            return Err("could not prepare the dirtying program");
        };
        let mut written = false;
        let (outcome, reclaimed) = prepared.run_then(frames, |frames, reservation, outcome| {
            written = outcome == Outcome::Exit(0x5a)
                && frames.matches(
                    &reservation.frames[user::STACK_SLOT],
                    repeat_n(PATTERN, ENTRIES),
                );
        });
        if reclaimed != user::CLAIM_COUNT as u32 || frames.free() != available {
            return Err("dirtying program frames were not reclaimed");
        }
        if outcome != Outcome::Exit(0x5a) || !written {
            return Err("the first program did not dirty its stack");
        }
        *byte |= bit;
    }
}

fn prepare(frames: &mut Frames<'_>, code: &[u8]) -> Result<Prepared, &'static str> {
    let reservation = reserve_inline(frames, code)?;
    Ok(frames
        .prepare_with(reservation, kex1(code))
        .unwrap_or_else(|reason| crate::reject::report(reason)))
}

fn reserve_inline(frames: &mut Frames<'_>, code: &[u8]) -> Result<Reservation, &'static str> {
    let Ok(program) = Program::parse(8 + code.len(), kex1(code)) else {
        return Err("invalid test program");
    };
    frames.reserve(program, FRAME_LIMIT).map_err(Refusal::name)
}

fn run_inline(frames: &mut Frames<'_>, code: &[u8]) -> Result<Outcome, &'static str> {
    let available = frames.free();
    let reservation = reserve_inline(frames, code)?;
    let Ok(prepared) = frames.prepare_with(reservation, kex1(code)) else {
        return Err("could not prepare test program");
    };
    let (outcome, reclaimed) = prepared.run(frames);
    if reclaimed != user::CLAIM_COUNT as u32 || frames.free() != available {
        return Err("program frames were not reclaimed");
    }
    Ok(outcome)
}

fn prepare_pair(
    frames: &mut Frames<'_>,
    first: &[u8],
    second: &[u8],
    alone: Outcome,
) -> Result<[Prepared; 2], &'static str> {
    let available = frames.free();
    let cost = user::CLAIM_COUNT as u32;
    // A failed readback leaves isolation uncertain. Only an admission
    // refusal allows the other program to continue.
    let a = prepare(frames, first)?;
    let b = match prepare(frames, second) {
        Ok(b) => b,
        Err(reason) => {
            // A refused peer must leave the original program runnable.
            assert_eq!(frames.free(), available - cost);
            assert_eq!(a.run(frames), (alone, cost));
            assert_eq!(frames.free(), available);
            return Err(reason);
        }
    };
    assert_ne!(a.root(), b.root());
    assert_eq!(frames.free(), available - 2 * cost);
    let mut line = serial::record();
    line.bytes(b"kest: resident a=");
    line.hex(&a.root().to_be_bytes());
    line.bytes(b" b=");
    line.hex(&b.root().to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();

    Ok([a, b])
}

fn resident(frames: &mut Frames<'_>, reverse: bool) -> Verdict {
    // mov esp, 0x3008 / push value / pop rax / int 0x80. Both write the
    // same virtual stack slot, leaving distinguishable physical contents.
    const A: &[u8] = b"\xbc\x08\x30\0\0\x6a\x11\x58\xcd\x80";
    const B: &[u8] = b"\xbc\x08\x30\0\0\x6a\x1d\x58\xcd\x80";
    let [a, b] = prepare_pair(frames, A, B, Outcome::Exit(17))?;
    let cost = user::CLAIM_COUNT as u32;
    let mut order = [(a, 17), (b, 29)];
    if reverse {
        order.reverse();
    }
    let mut passed = true;
    for (program, value) in order {
        let before = frames.free();
        let (outcome, reclaimed) = program.run(frames);
        assert_eq!(frames.free(), before + cost);
        crate::report_outcome(outcome, reclaimed, frames.free());
        passed &= outcome == Outcome::Exit(value) && reclaimed == cost;
    }
    if !passed {
        return Err("unexpected resident program result");
    }
    Ok(None)
}

fn switch_programs(frames: &mut Frames<'_>) -> Verdict {
    // PUSH imm8 / POP seeds RBX, RCX, RDX, RSI, RDI, RBP, R8..R11 and
    // R13..R15 with sign-extended 0xa1..0xad for A and 0xb1..0xbd for B.
    // Reuse one stack slot so only the final stride remains in memory.
    // Both push a stride at 0x3000. A clears FS, reads without popping
    // and sets DF. B clears GS, pops and sets CF. LEA preserves flags
    // while adding the stride in RAX to R12 on every trip around the loop.
    const A: &[u8] = b"\x8e\xe0\xbc\x08\x30\0\0\
        \x6a\xa1\x5b\x6a\xa2\x59\x6a\xa3\x5a\x6a\xa4\x5e\x6a\xa5\x5f\x6a\xa6\x5d\
        \x6a\xa7\x41\x58\x6a\xa8\x41\x59\x6a\xa9\x41\x5a\x6a\xaa\x41\x5b\
        \x6a\xab\x41\x5d\x6a\xac\x41\x5e\x6a\xad\x41\x5f\
        \x6a\x11\x8b\x04\x24\xfd\x4d\x8d\x24\x04\xeb\xfa";
    const B: &[u8] = b"\x8e\xe8\xbc\x08\x30\0\0\
        \x6a\xb1\x5b\x6a\xb2\x59\x6a\xb3\x5a\x6a\xb4\x5e\x6a\xb5\x5f\x6a\xb6\x5d\
        \x6a\xb7\x41\x58\x6a\xb8\x41\x59\x6a\xb9\x41\x5a\x6a\xba\x41\x5b\
        \x6a\xbb\x41\x5d\x6a\xbc\x41\x5e\x6a\xbd\x41\x5f\
        \x6a\x1d\x58\xf9\x4d\x8d\x24\x04\xeb\xfa";
    let [a, b] = prepare_pair(frames, A, B, Outcome::Deadline)?;
    alternate(
        frames,
        [
            (a, 2, Outcome::Deadline, Output::default()),
            (b, 2, Outcome::Deadline, Output::default()),
        ],
    )
}

fn survive(frames: &mut Frames<'_>, peer: &[u8], turns: u8, stop: Outcome) -> Verdict {
    // mov esp, 0x3008 / push 17 / mov ecx, 2500000 / add eax, [rsp] /
    // loop back to ADD / int 0x80. RAX holds the sum, RCX the count
    // remaining. Every addition reads the private stack.
    const SUM: &[u8] = b"\xbc\x08\x30\0\0\x6a\x11\xb9\xa0\x25\x26\0\x03\x04\x24\xe2\xfb\xcd\x80";
    let [a, b] = prepare_pair(frames, SUM, peer, Outcome::Deadline)?;
    alternate(
        frames,
        [
            (a, 2, Outcome::Exit(2_500_000 * 17), Output::default()),
            (b, turns, stop, Output::default()),
        ],
    )
}

fn report_output(root: u64, bytes: &[u8]) {
    // A program must never be able to inject a serial record.
    let mut line = serial::record();
    line.bytes(b"kest: output root=");
    line.hex(&root.to_be_bytes());
    line.bytes(b" hex=");
    line.hex(bytes);
    line.finish();
}

fn output_ends_on_fault(frames: &mut Frames<'_>) -> Verdict {
    // Append with a zero stack pointer, then fault on UD2. A later
    // launch tries the same handle and exits with the request status.
    const FAULT: &[u8] = b"\x31\xe4\xbf\x01\0\0\0\xbeX\0\0\0\xcd\x81\x0f\x0b";
    const RETRY: &[u8] = b"\x31\xe4\xbf\x01\0\0\0\xbeX\0\0\0\xcd\x81\xcd\x80";
    let before = frames.free();
    let reservation = reserve_inline(frames, FAULT)?;
    let prepared = frames
        .prepare_with(reservation, kex1(FAULT))
        .map_err(|_| "could not prepare writer")?;
    let (outcome, reclaimed, output) = prepared
        .start(NonZeroU8::MIN, Output::granted())
        .turn(frames, |_, _, _| {})
        .break_value()
        .unwrap();
    if outcome != Outcome::Fault(6)
        || reclaimed != user::CLAIM_COUNT as u32
        || frames.free() != before
        || output.is_none_or(|accepted| accepted.bytes() != b"X")
    {
        return Err("incorrect output or release after fault");
    }
    if run_inline(frames, RETRY)? != Outcome::Exit(1) {
        return Err("later launch could use the previous grant");
    }
    Ok(None)
}

fn output_limit(frames: &mut Frames<'_>) -> Verdict {
    // Try '?' with handle 0x100000001, then load 65 bytes from the
    // code page in order with handle 1. Exit with the last reply.
    const CODE: &[u8] = b"\x48\xbf\x01\0\0\0\x01\0\0\0\xbe?\0\0\0\xcd\x81\
        \xbf\x01\0\0\0\xb9\x41\0\0\0\x48\x8d\x1d\x0c\0\0\0\
        \x0f\xb6\x33\xcd\x81\x48\xff\xc3\xe2\xf6\xcd\x80\
        Hello, Kest!\r\nkest: halt\r\n01234567890123456789012345678901234567!";
    let [a, b] = prepare_pair(frames, CODE, CODE, Outcome::Exit(1))?;
    alternate(
        frames,
        [
            (a, 1, Outcome::Exit(2), Output::granted()),
            (b, 1, Outcome::Exit(1), Output::default()),
        ],
    )
}

fn output_deadline(frames: &mut Frames<'_>) -> Verdict {
    // STD / append A through E, delaying 500,000 NOP and LOOP pairs
    // after each request. Only A has another turn after the fourth delay starts.
    const CODE: &[u8] = b"\xfd\xbf\x01\0\0\0\xbe\x41\0\0\0\xbb\x05\0\0\0\
        \xcd\x81\xb9\x20\xa1\x07\0\x90\xe2\xfd\xff\xc6\xff\xcb\x75\xf0\xcd\x80";
    let [a, b] = prepare_pair(frames, CODE, CODE, Outcome::Deadline)?;
    alternate(
        frames,
        [
            (a, 2, Outcome::Exit(0), Output::granted()),
            (b, 1, Outcome::Deadline, Output::default()),
        ],
    )
}

fn alternate(frames: &mut Frames<'_>, pair: [(Prepared, u8, Outcome, Output); 2]) -> Verdict {
    let mut programs = pair.map(|(p, turns, expected, output)| {
        (
            p.root(),
            Some(p.start(NonZeroU8::new(turns).unwrap(), output)),
            turns,
            expected,
        )
    });
    let mut passed = true;
    while programs.iter().any(|(_, p, ..)| p.is_some()) {
        for (root, slot, remaining, expected) in &mut programs {
            let Some(program) = slot.take() else { continue };
            // Count this owner's dispatches independently, including the
            // first resume after its peer has released its frames.
            assert_eq!(program.remaining().get(), *remaining);
            *remaining -= 1;
            let before = frames.free();
            match program.turn(frames, |_, _, _| {}) {
                ControlFlow::Continue(paused) => {
                    assert_eq!(frames.free(), before);
                    let mut line = serial::record();
                    line.bytes(b"kest: paused root=");
                    line.hex(&root.to_be_bytes());
                    line.bytes(b" remaining=");
                    line.decimal(paused.remaining().get().into());
                    line.bytes(b" available=");
                    line.decimal(frames.free().into());
                    line.finish();
                    *slot = Some(paused);
                }
                ControlFlow::Break((outcome, reclaimed, output)) => {
                    if let Some(accepted) = output {
                        report_output(*root, accepted.bytes());
                    }
                    assert_eq!(frames.free(), before + user::CLAIM_COUNT as u32);
                    crate::report_outcome(outcome, reclaimed, frames.free());
                    passed &= outcome == *expected && reclaimed == user::CLAIM_COUNT as u32;
                    if matches!(outcome, Outcome::Fault(_)) {
                        // Force the next dispatch to clear the failed peer's late IRQ.
                        wait_for_pending_stop()?;
                    }
                }
            }
        }
    }
    if !passed {
        return Err("unexpected result after switching programs");
    }
    Ok(None)
}

fn timer_gate_is_privileged(frames: &mut Frames<'_>) -> Verdict {
    // A software request for the timer vector must fault at INT.
    if run_inline(frames, b"\xcd\x20")? != Outcome::Fault(13) {
        return Err("the program could invoke the timer gate");
    }
    Ok(None)
}

// Matches `user/return-42.s` (verified by host tests).
const EXAMPLE: &[u8] = b"\xb8\x2a\0\0\0\xcd\x80";

fn memory_allowance_at_launch(frames: &mut Frames<'_>) -> Verdict {
    let available = frames.free();
    let Ok(program) = Program::parse(8 + EXAMPLE.len(), kex1(EXAMPLE)) else {
        return Err("invalid example");
    };
    let refused = crate::run_program(frames, program, 5, |_, _| {
        panic!("over-budget program reached preparation")
    });
    if refused != Err(Refusal::MemoryLimit) || frames.free() != available {
        return Err("expected a memory limit refusal with no claims");
    }
    if run_inline(frames, EXAMPLE)? != Outcome::Exit(42) {
        return Err("the example did not return 42 after refusal");
    }
    Ok(None)
}

/// Read the primary controller's request register without acknowledging IRQ0.
fn timer_pending() -> bool {
    const READ_REQUESTS: u8 = 0x0a;
    const IRQ0: u8 = 1;
    let requests: u8;
    // SAFETY: The boot CPU owns the controller and delivery is masked.
    // OCW3 selects the register for IN without changing the mask or latch.
    unsafe {
        asm!("out 0x20, al", "in al, 0x20", inout("al") READ_REQUESTS => requests,
            options(nomem, nostack, preserves_flags));
    }
    requests & IRQ0 != 0
}

fn wait_for_pending_stop() -> Result<(), &'static str> {
    // Require a fresh edge after return. Bound the wait in case the
    // timer never fires and leave the request pending for the next launch.
    const POLLS: usize = 1_000_000;
    if timer_pending() {
        return Err("IRQ0 was already pending on return");
    }
    if !(0..POLLS).any(|_| timer_pending()) {
        return Err("IRQ0 never became pending");
    }
    Ok(())
}

fn pending_stop(frames: &mut Frames<'_>, code: &[u8], expected: Outcome) -> Verdict {
    if run_inline(frames, code)? != expected {
        return Err("the first program did not finish as expected");
    }
    wait_for_pending_stop()?;
    match run_inline(frames, EXAMPLE)? {
        Outcome::Exit(42) => Ok(None),
        Outcome::Deadline => Err("the pending stop interrupted the example"),
        _ => Err("the example did not return 42"),
    }
}

// mov esp, 0 / std / jmp $. Only the timer can end this launch.
const LOOP: &[u8] = b"\xbc\0\0\0\0\xfd\xeb\xfe";

/// Use the ordinary launch records for both halves of the demonstration.
pub(crate) fn stop_loop(frames: &mut Frames<'_>) {
    let read = kex1(LOOP);
    let Ok(program) = Program::parse(8 + LOOP.len(), read) else {
        panic!("invalid loop");
    };
    let outcome = crate::run_program(frames, program, FRAME_LIMIT, |frames, reservation| {
        frames.prepare_with(reservation, read)
    });
    assert!(outcome == Ok(Outcome::Deadline));
}

fn second_program_runs_after_forced_stop(frames: &mut Frames<'_>) -> Verdict {
    if run_inline(frames, LOOP)? != Outcome::Deadline {
        return Err("the first program did not reach its deadline");
    }
    if run_inline(frames, EXAMPLE)? != Outcome::Exit(42) {
        return Err("the example did not return 42 after a forced stop");
    }
    Ok(None)
}

fn second_program_runs_after_fault(frames: &mut Frames<'_>) -> Verdict {
    // Fault with an unusable zero stack and DF=1, both without and with a
    // hardware error code, then complete the example in the same boot.
    let faults: [(&[u8], u32); 2] = [
        (b"\xbc\0\0\0\0\xfd\x0f\x0b", 6), // mov esp, 0 / std / ud2
        (b"\xbc\0\0\0\0\xfd\x50", 14),    // mov esp, 0 / std / push rax
    ];
    for (faulting, vector) in faults {
        if run_inline(frames, faulting)? != Outcome::Fault(vector) {
            return Err("the first program did not fault as expected");
        }
        if run_inline(frames, EXAMPLE)? != Outcome::Exit(42) {
            return Err("the example did not return 42 after a fault");
        }
    }
    Ok(None)
}

fn repeated_launches_do_not_leak_frames(frames: &mut Frames<'_>) -> Verdict {
    const ROUNDS: usize = 32;
    let cases: [(&[u8], Outcome); 6] = [
        // mov esp, 0x3008 / push 42 / pop rax / int 0x80
        (b"\xbc\x08\x30\0\0\x6a\x2a\x58\xcd\x80", Outcome::Exit(42)),
        // mov esp, 0 / std / mov eax, 0 / int 0x80
        (b"\xbc\0\0\0\0\xfd\xb8\0\0\0\0\xcd\x80", Outcome::Exit(0)),
        // mov esp, 0 / std / ud2
        (b"\xbc\0\0\0\0\xfd\x0f\x0b", Outcome::Fault(6)),
        // mov esp, 0 / std / push rax
        (b"\xbc\0\0\0\0\xfd\x50", Outcome::Fault(14)),
        // hlt
        (b"\xf4", Outcome::Fault(13)),
        // div edx
        (b"\xf7\xf2", Outcome::Fault(0)),
    ];
    let start_free = frames.free();
    let start_allocated = frames.allocated();
    for _ in 0..ROUNDS {
        for (code, expected) in cases {
            if run_inline(frames, code)? != expected {
                return Err("a repeated launch produced an unexpected outcome");
            }
            if frames.free() != start_free || frames.allocated() != start_allocated {
                return Err("a repeated launch changed the starting frame count");
            }
        }
    }
    Ok(None)
}

fn frames_are_zeroed_on_reuse(frames: &mut Frames<'_>) -> Verdict {
    const DIRT: u64 = 0xdddd_dddd_dddd_dddd;
    // Mark each physical frame we dirty and release. Even a pool that
    // visits every free frame before reusing one must eventually repeat.
    let mut dirty = [0_u8; FRAME_COUNT.div_ceil(8)];
    loop {
        let mut frame = frames.allocate().map_err(|_| EXHAUSTED)?;
        let number = frame.number();
        let byte = &mut dirty[number as usize / 8];
        let bit = 1 << (number % 8);
        if *byte & bit != 0 {
            let clean = frames.matches(&frame, repeat_n(0, ENTRIES));
            frames.release(frame);
            return if clean {
                Ok(Some(number))
            } else {
                Err("a reused frame kept its previous contents")
            };
        }
        frames.write(&mut frame, repeat_n(DIRT, ENTRIES));
        let written = frames.matches(&frame, repeat_n(DIRT, ENTRIES));
        frames.release(frame);
        if !written {
            return Err("could not dirty the entire frame");
        }
        *byte |= bit;
    }
}
