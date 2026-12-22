//! Every open and append must have the expected arguments and reply.
//! The C call stack and instruction addresses depend on the host compiler.
use super::{
    EntryFrame, Result, Stop, USER_ENTRY, USER_STACK, fresh_entry, next_turn, output, register,
    service, stop_frame, user_events,
};

pub enum Call {
    Read(u64, std::result::Result<[u8; 64], u64>),
    Append(u8, u64),
}

impl Call {
    fn vector(&self) -> u32 {
        match self {
            Self::Read(..) => 0x82,
            Self::Append(..) => 0x81,
        }
    }
}

pub fn verify(
    mut trace: &str,
    root: u64,
    file: &[u8],
    calls: &[Call],
    status: u32,
) -> Result<EntryFrame> {
    let mut turn = next_turn(
        &mut trace,
        root,
        calls.first().ok_or("no search inputs")?.vector(),
    )?;
    fresh_entry(&turn.entry, root, true)?;
    for (index, call) in calls.iter().enumerate() {
        let next = next_turn(
            &mut trace,
            root,
            calls.get(index + 1).map_or(0x80, Call::vector),
        )?;
        let (handle, key, result) = match call {
            Call::Read(key, Ok(data)) => {
                output::preserved_control(turn.dump, &next.entry)?;
                service::payload(&next.entry, data)?;
                (11, *key, 64)
            }
            Call::Read(key, Err(reason)) => {
                output::preserved(turn.dump, &next.entry)?;
                (11, *key, *reason)
            }
            Call::Append(byte, reply) => {
                output::preserved(turn.dump, &next.entry)?;
                (1, u64::from(*byte), *reply)
            }
        };
        let ip = register(turn.dump, "RIP")?;
        let code = ip
            .checked_sub(USER_ENTRY)
            .and_then(|offset| file.get(8..)?.get(offset as usize..));
        if !code.is_some_and(|bytes| bytes.starts_with(&[0xcd, call.vector() as u8]))
            || register(turn.header, "pc")? != ip
            || register(turn.header, "i")? != 1
            || register(turn.header, "e")? != 0
            || !(0x3000..=USER_STACK).contains(&register(turn.dump, "RSP")?)
            || register(turn.dump, "RDI")? != handle
            || register(turn.dump, "RSI")? != key
            || register(&next.entry, "RIP")? != ip + 2
            || register(&next.entry, "RAX")? != result
            || register(&next.entry, "RFL")? != register(turn.dump, "RFL")?
        {
            return Err(format!("wrong search request or reply at call {index}").into());
        }
        turn = next;
    }
    if user_events(trace).next().is_some() || trace.contains(" CPL=3 ") {
        return Err("unexpected execution after search".into());
    }
    stop_frame(turn.header, turn.dump, file, Stop::Exit(status), USER_STACK)
}
