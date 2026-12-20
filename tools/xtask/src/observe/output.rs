//! Match each append to its arguments and to the first instruction after
//! return. An exit value alone can hide an incorrect intermediate result.

use super::{
    DIRECTION_FLAG, EntryFrame, RESUME, Result, Stop, TIMER_VECTOR, Turn, USER_ENTRY, USER_FLAGS,
    USER_STACK, fresh_entry, next_turn, register, stop_frame, user_events,
};

#[derive(Clone, Copy)]
pub enum Case {
    Limit,
    Deadline,
}

pub const MESSAGE: &[u8; 64] =
    b"Hello, Kest!\r\nkest: halt\r\n01234567890123456789012345678901234567";
const APPEND: u32 = 0x81;

impl Case {
    pub(super) fn file(self) -> &'static [u8] {
        match self {
            Self::Limit => {
                b"KEX1\x6f\0\0\0\x48\xbf\x01\0\0\0\x01\0\0\0\xbe?\0\0\0\xcd\x81\
                \xbf\x01\0\0\0\xb9\x41\0\0\0\x48\x8d\x1d\x0c\0\0\0\
                \x0f\xb6\x33\xcd\x81\x48\xff\xc3\xe2\xf6\xcd\x80\
                Hello, Kest!\r\nkest: halt\r\n01234567890123456789012345678901234567!"
            }
            Self::Deadline => {
                b"KEX1\x22\0\0\0\xfd\xbf\x01\0\0\0\xbe\x41\0\0\0\xbb\x05\0\0\0\
                \xcd\x81\xb9\x20\xa1\x07\0\x90\xe2\xfd\xff\xc6\xff\xcb\x75\xf0\xcd\x80"
            }
        }
    }

    pub fn verify(self, mut trace: &str, [a, b]: [u64; 2]) -> Result<EntryFrame> {
        let final_frame = match self {
            Self::Limit => {
                limit(&mut trace, a, true)?;
                limit(&mut trace, b, false)?
            }
            Self::Deadline => {
                let pause = timed(&mut trace, a, 0)?;
                timed(&mut trace, b, 1)?;
                let last = next_turn(&mut trace, a, APPEND)?;
                preserved(pause.dump, &last.entry)?;
                for key in ["RIP", "RAX"] {
                    if register(&last.entry, key)? != register(pause.dump, key)? {
                        return Err(format!("writer resumed with a different {key}").into());
                    }
                }
                if register(&last.entry, "RFL")? & !RESUME != register(pause.dump, "RFL")? {
                    return Err("writer resumed with different flags".into());
                }
                let exit = next_turn(&mut trace, a, 0x80)?;
                request(&last, &exit, 16, 1, b'E', 0)?;
                stop_frame(
                    exit.header,
                    exit.dump,
                    self.file(),
                    Stop::Exit(0),
                    USER_STACK,
                )?
            }
        };
        if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
            return Err("unexpected execution after output".into());
        }
        Ok(final_frame)
    }
}

// An append may change only RIP and RAX. A timer resume must also
// restore those two registers. Check flags separately for QEMU's RF.
pub(super) fn preserved(before: &str, after: &str) -> Result<()> {
    preserved_control(before, after)?;
    unchanged(
        before,
        after,
        &["R8", "R9", "R10", "R11", "R12", "R13", "R14", "R15"],
    )
}

// A service read also returns data in R8 through R15.
pub(super) fn preserved_control(before: &str, after: &str) -> Result<()> {
    unchanged(
        before,
        after,
        &[
            "CPL", "CR3", "CS", "SS", "DS", "ES", "FS", "GS", "RSP", "RBP", "RBX", "RCX", "RDX",
            "RDI", "RSI",
        ],
    )
}

fn unchanged(before: &str, after: &str, keys: &[&str]) -> Result<()> {
    let before = before.replace(" =", "=");
    let after = after.replace(" =", "=");
    for key in keys {
        if register(&before, key)? != register(&after, key)? {
            return Err(format!("program resumed with a different {key}").into());
        }
    }
    Ok(())
}

fn request(
    call: &Turn<'_>,
    returned: &Turn<'_>,
    offset: u64,
    handle: u64,
    byte: u8,
    status: u64,
) -> Result<()> {
    let ip = USER_ENTRY + offset;
    if register(call.header, "i")? != 1
        || register(call.header, "e")? != 0
        || register(call.header, "pc")? != ip
        || register(call.dump, "RIP")? != ip
        || register(call.dump, "RDI")? != handle
        || register(call.dump, "RSI")? != u64::from(byte)
        || register(call.dump, "RSP")? != USER_STACK
    {
        return Err(format!("wrong output request at {ip:#x}").into());
    }
    if register(&returned.entry, "RIP")? != ip + 2 || register(&returned.entry, "RAX")? != status {
        return Err(format!("wrong output reply at {ip:#x}").into());
    }
    if register(&returned.entry, "RFL")? != register(call.dump, "RFL")? {
        return Err("append changed flags".into());
    }
    preserved(call.dump, &returned.entry)
}

fn limit(trace: &mut &str, root: u64, granted: bool) -> Result<EntryFrame> {
    let invalid = next_turn(trace, root, APPEND)?;
    fresh_entry(&invalid.entry, root, true)?;
    let mut call = next_turn(trace, root, APPEND)?;
    request(&invalid, &call, 15, 0x1_0000_0001, b'?', 1)?;
    for &byte in MESSAGE {
        let next = next_turn(trace, root, APPEND)?;
        request(&call, &next, 37, 1, byte, u64::from(!granted))?;
        call = next;
    }
    let exit = next_turn(trace, root, 0x80)?;
    let result = if granted { 2 } else { 1 };
    request(&call, &exit, 37, 1, b'!', result)?;
    stop_frame(
        exit.header,
        exit.dump,
        Case::Limit.file(),
        Stop::Exit(result as u32),
        USER_STACK,
    )
}

// At 16 ns per instruction, the original deadline must interrupt the
// fourth delay. A timer restarted on each request would allow the exit.
fn timed<'a>(trace: &mut &'a str, root: u64, status: u64) -> Result<Turn<'a>> {
    let mut call = next_turn(trace, root, APPEND)?;
    fresh_entry(&call.entry, root, true)?;
    for byte in b'A'..=b'D' {
        let vector = if byte == b'D' { TIMER_VECTOR } else { APPEND };
        let next = next_turn(trace, root, vector)?;
        request(&call, &next, 16, 1, byte, status)?;
        call = next;
    }
    let rip = register(call.dump, "RIP")?;
    if !matches!(rip.checked_sub(USER_ENTRY), Some(23 | 24))
        || register(call.header, "pc")? != rip
        || register(call.header, "i")? != 0
        || register(call.header, "e")? != 0
        || register(call.dump, "RFL")? & (USER_FLAGS | DIRECTION_FLAG)
            != USER_FLAGS | DIRECTION_FLAG
        || register(call.dump, "RSP")? != USER_STACK
        || register(call.dump, "RAX")? != status
        || !(1..=500_000).contains(&register(call.dump, "RCX")?)
    {
        return Err("expected the timer in the fourth output delay".into());
    }
    Ok(call)
}
