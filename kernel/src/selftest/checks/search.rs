//! Run the supplied program against three immutable project inputs.
//! Names are opaque to core. The private file has no data grant.

use super::{
    FRAME_LIMIT, Frames, NonZeroU8, Output, Program, Refusal, Verdict, report_output, serial,
};
use crate::memory::bundle_byte;
use core::ops::ControlFlow;
use kest_kernel_core::dispatch::{Input, Role};

fn input(key: &[u8; 8], data: &[u8]) -> Input {
    assert!(data.len() <= 64);
    let mut words = [[0; 8]; 8];
    words.as_flattened_mut()[..data.len()].copy_from_slice(data);
    Input {
        key: u64::from_le_bytes(*key),
        value: Some(words.map(u64::from_le_bytes)),
    }
}

pub(in crate::selftest) fn run(frames: &mut Frames<'_>, bundle_bytes: usize) -> Verdict {
    let inputs = [
        input(
            b"src/a.c\0",
            include_bytes!("../../../../user/search/tree/src/a.c"),
        ),
        input(
            b"src/b.c\0",
            include_bytes!("../../../../user/search/tree/src/b.c"),
        ),
        input(
            b"t/a.c\0\0\0",
            include_bytes!("../../../../user/search/tree/t/a.c"),
        ),
        Input {
            key: u64::from_le_bytes(*b"private\0"),
            value: None,
        },
    ];
    let program = Program::parse(bundle_bytes, bundle_byte).map_err(|_| "invalid search file")?;
    let before = frames.free();
    let reservation = frames
        .reserve(program, FRAME_LIMIT)
        .map_err(Refusal::name)?;
    let prepared = frames
        .prepare(reservation)
        .unwrap_or_else(|reason| crate::reject::report(reason));
    let root = prepared.root();
    let mut line = serial::record();
    line.bytes(b"kest: search root=");
    line.hex(&root.to_be_bytes());
    line.bytes(b" available=");
    line.decimal(frames.free().into());
    line.finish();
    let ControlFlow::Break((Ok(outcome), count, Some(output))) = prepared
        .start(NonZeroU8::MIN, Output::granted())
        .dispatch(frames, Role::Inputs(&inputs), None, |_, _, _| {})
    else {
        panic!("search did not finish");
    };
    report_output(root, output.bytes());
    crate::report_outcome(outcome, count, frames.free());
    assert_eq!(frames.free(), before);
    Ok(None)
}
