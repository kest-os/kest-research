//! Follow one launch from its fresh entry through every gate reply.
//! Only bytes observed on return to the inspector can reach the caller.
use super::{
    EntryFrame, Result, Stop, Turn, USER_ENTRY, USER_STACK, code_return, fresh_entry, native,
    next_turn, output, program_event, register, user_events,
};

pub struct Launch<'a, 't> {
    trace: &'a mut &'t str,
    root: u64,
    code: &'a [u8],
    event: Turn<'t>,
    stack: u64,
    bottom: u64,
}

fn next<'t>(trace: &mut &'t str, root: u64) -> Result<Turn<'t>> {
    let at = user_events(trace).next().ok_or("missing result event")?;
    let vector = register(trace[at..].lines().next().unwrap(), "v")?;
    next_turn(trace, root, vector.try_into()?)
}

fn data(dump: &str) -> Result<[u8; 64]> {
    let dump = dump.replace(" =", "=");
    let mut bytes = [0; 64];
    for (n, word) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        word.copy_from_slice(&register(&dump, &format!("R{}", n + 8))?.to_le_bytes());
    }
    Ok(bytes)
}

impl<'a, 't> Launch<'a, 't> {
    pub fn start(
        trace: &'a mut &'t str,
        root: u64,
        code: &'a [u8],
        tag: Option<u64>,
    ) -> Result<Self> {
        let event = next(trace, root)?;
        let stack = if let Some(tag) = tag {
            native::check_entry(&event.entry, root, None, tag)?;
            0x3ff000
        } else {
            fresh_entry(&event.entry, root, true)?;
            USER_STACK
        };
        Ok(Self {
            trace,
            root,
            code,
            event,
            stack,
            bottom: stack,
        })
    }

    // Compiled code calls the gates on its private stack. The assembly
    // fixtures keep RSP at its initial value throughout.
    pub fn with_stack(mut self, pages: u64) -> Self {
        self.bottom = self.stack - pages * 4096;
        self
    }

    pub fn call(&mut self, handle: u64, arg: u64, status: u64) -> Result<()> {
        let event = &self.event;
        let vector = if handle == 1 { 0x81 } else { 0x82 };
        let ip = register(event.dump, "RIP")?;
        let actual = register(event.header, "v")?;
        if actual != u64::from(vector) {
            return Err(format!(
                "unexpected vector {actual:#x} at {ip:#x}, expected gate {vector:#x}"
            )
            .into());
        }
        let resume = code_return(self.code, ip, vector)?;
        if register(event.header, "i")? != 1
            || register(event.header, "e")? != 0
            || register(event.header, "pc")? != ip
            || !(self.bottom..=self.stack).contains(&register(event.dump, "RSP")?)
            || register(event.dump, "RDI")? != handle
            || register(event.dump, "RSI")? != arg
        {
            return Err(format!("wrong request at {ip:#x}, expected {handle}/{arg:#x}").into());
        }
        let next = next(self.trace, self.root)?;
        if register(&next.entry, "RIP")? != resume
            || register(&next.entry, "RAX")? != status
            || register(&next.entry, "RFL")? != register(event.dump, "RFL")?
        {
            return Err(format!("wrong response at {resume:#x}, expected {status}").into());
        }
        if handle == 11 {
            output::preserved_control(event.dump, &next.entry)?;
        } else {
            output::preserved(event.dump, &next.entry)?;
        }
        self.event = next;
        Ok(())
    }

    pub fn collect(&mut self, arg: u64, status: u64) -> Result<[u8; 64]> {
        let bytes = data(self.event.dump)?;
        self.call(12, arg, status)?;
        Ok(bytes)
    }

    pub fn write(&mut self, arg: u64, chunk: &[u8], status: u64) -> Result<()> {
        if !data(self.event.dump)?.starts_with(chunk) {
            return Err("producer supplied unexpected bytes".into());
        }
        self.call(12, arg, status)
    }

    pub fn read(&mut self, offset: usize, expected: &[u8]) -> Result<[u8; 64]> {
        self.call(11, offset as u64, expected.len() as u64)?;
        let bytes = data(&self.event.entry)?;
        if !bytes.starts_with(expected) || bytes[expected.len()..].iter().any(|&b| b != 0) {
            return Err("wrong input or nonzero tail".into());
        }
        Ok(bytes)
    }

    pub fn deadline_at(self, offset: usize) -> Result<EntryFrame> {
        if self.code.get(offset..offset + 2) != Some(b"\xeb\xfe") {
            return Err("missing producer loop".into());
        }
        self.stop_at(Stop::Deadline, offset)
    }

    pub fn stop(self, expected: Stop) -> Result<EntryFrame> {
        let end_loop = self.code.len().saturating_sub(2);
        self.stop_at(expected, end_loop)
    }

    fn stop_at(mut self, expected: Stop, loop_offset: usize) -> Result<EntryFrame> {
        let turns = if expected == Stop::Deadline && self.stack != USER_STACK {
            8
        } else {
            1
        };
        for turn in 1..=turns {
            let event = self.event;
            let vector = expected.vector();
            let (stop, frame) = program_event(event.header, event.dump, vector, self.code)?;
            if register(event.header, "v")? != u64::from(vector)
                || stop != expected
                || frame.rsp != self.stack
                || (stop == Stop::Deadline && frame.rip != USER_ENTRY + loop_offset as u64)
            {
                return Err(
                    format!("unexpected result stop {stop:?}, expected {expected:?}").into(),
                );
            }
            if turn == turns {
                return Ok(frame);
            }
            self.event = next(self.trace, self.root)?;
            native::check_entry(&self.event.entry, self.root, Some(event.dump), 0)?;
        }
        unreachable!()
    }
}

pub fn ended(trace: &str) -> Result<()> {
    if !trace.is_empty() {
        return Err("execution after final result stop".into());
    }
    Ok(())
}
