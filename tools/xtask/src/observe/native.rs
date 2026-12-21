//! Reconstruct KEX2 from the original file and walk both leaves, including
//! all unused slots. Only fixtures have known final writable bytes.
use super::{
    CODE, CONSTANT, DATA, ENTRIES, EntryFrame, LINK, PAGE, Page, Result, Stop, USER, USER_ENTRY,
    USER_FLAGS, program_event, register, table, table_into, user_events,
};

const PAGE_ENTRIES: usize = ENTRIES as usize;
const TOP: usize = 1023;
const STACK: u64 = (TOP * PAGE) as u64;

#[derive(Clone, Copy)]
pub struct Fixture {
    pub stop: Stop,
    pub writes: &'static [(usize, u8)],
    pub restart: bool,
}

pub struct File<'a> {
    code: &'a [u8],
    constants: &'a [u8],
    data: &'a [u8],
    writable: usize,
    stack: usize,
}

impl<'a> File<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() > 512 * 1024 {
            return Err("module-size".into());
        }
        let header = bytes.get(..24).ok_or("program-header")?;
        if &header[..4] != b"KEX2" {
            return Err("program-format".into());
        }
        let [code, constants, data, writable, stack] = core::array::from_fn(|i| {
            u32::from_le_bytes(header[4 + i * 4..8 + i * 4].try_into().unwrap()) as usize
        });
        if bytes.len() as u64 != 24 + code as u64 + constants as u64 + data as u64 {
            return Err("program-length".into());
        }
        let (code, rest) = bytes[24..].split_at(code);
        let (constants, data) = rest.split_at(constants);
        let file = Self {
            code,
            constants,
            data,
            writable: writable.div_ceil(PAGE),
            stack,
        };
        if code.is_empty()
            || data.len() > writable
            || !(1..=768).contains(&stack)
            || file.frames() > 773
        {
            return Err("program-size".into());
        }
        Ok(file)
    }

    pub fn frames(&self) -> usize {
        5 + self.code.len().div_ceil(PAGE)
            + self.constants.len().div_ceil(PAGE)
            + self.writable
            + self.stack
    }

    pub(super) fn inspect(
        &self,
        root: u64,
        shared: u64,
        expected: Option<Fixture>,
        mut read: impl FnMut(u64) -> Result<Page>,
    ) -> Result<()> {
        let link = (0, LINK | USER);
        let [pdpt, kernel] = table(&read(root)?, [link, (511, LINK)])?;
        if kernel != shared {
            return Err("wrong native supervisor link".into());
        }
        let [pd] = table(&read(pdpt)?, [link])?;
        let leaves = table(&read(pd)?, [link, (1, LINK | USER)])?;
        let mut pages = Vec::new();
        for (segment, flags) in [
            (self.code, CODE),
            (self.constants, CONSTANT),
            (self.data, DATA),
        ] {
            for chunk in segment.chunks(PAGE) {
                let mut bytes = [0; PAGE];
                bytes[..chunk.len()].copy_from_slice(chunk);
                pages.push((pages.len() + 1, flags, bytes));
            }
        }
        for _ in self.data.len().div_ceil(PAGE)..self.writable {
            pages.push((pages.len() + 1, DATA, [0; PAGE]));
        }
        for page in TOP - self.stack..TOP {
            pages.push((page, DATA, [0; PAGE]));
        }
        if let Some(fixture) = expected {
            for &(address, value) in fixture.writes {
                let (_, _, bytes) = pages
                    .iter_mut()
                    .find(|(i, f, _)| *i == address / PAGE && *f == DATA)
                    .ok_or("fixture write outside data")?;
                bytes[address % PAGE] = value;
            }
        }
        for (index, leaf) in leaves.into_iter().enumerate() {
            let group: Vec<_> = pages
                .iter()
                .filter(|(p, _, _)| *p / PAGE_ENTRIES == index)
                .collect();
            let entries: Vec<_> = group
                .iter()
                .map(|(p, f, _)| ((p % PAGE_ENTRIES) as u64, f | USER))
                .collect();
            let mut addresses = vec![0; entries.len()];
            table_into(&read(leaf)?, &entries, &mut addresses)?;
            for (address, (_, flags, bytes)) in addresses.into_iter().zip(group) {
                let actual = read(address)?;
                if (*flags != DATA || expected.is_some()) && actual != *bytes {
                    return Err(format!("wrong native page at {address:#x}").into());
                }
            }
        }
        Ok(())
    }

    pub fn trace(
        &self,
        trace: &str,
        roots: &[u64],
        expected: Option<Fixture>,
    ) -> Result<(Stop, EntryFrame)> {
        let mut events = user_events(trace).peekable();
        let mut start = 0;
        for (launch, &root) in roots.iter().enumerate() {
            let cancel = launch + 1 < roots.len();
            let mut turns = 0;
            let mut fresh = true;
            loop {
                let pos = events.next().ok_or("missing native stop")?;
                let (before, rest) = trace.split_at(pos);
                let event = &rest[..events.peek().copied().unwrap_or(trace.len()) - pos];
                // A new entry dump may follow the interrupted state before
                // the next interrupt, even under the very same root.
                let event = match event.match_indices("\nRAX=").nth(1) {
                    Some((end, _)) => &event[..end],
                    None => event,
                };
                if fresh && expected.is_some() {
                    let entry = &before[start..];
                    let entry = &entry[entry.rfind("\nRAX=").ok_or("missing native entry")?..];
                    for (key, value) in [
                        ("CPL", 3),
                        ("CR3", root),
                        ("RIP", USER_ENTRY),
                        ("RSP", STACK),
                        ("RAX", 0),
                        ("RFL", USER_FLAGS),
                    ] {
                        if register(entry, key)? != value {
                            return Err(format!("wrong native entry {key}").into());
                        }
                    }
                }
                fresh = false;
                start = pos;
                let header = event.lines().next().unwrap();
                let vector = u32::try_from(register(header, "v")?)?;
                if register(header, "i")? == 1 && vector != 0x80 && expected.is_none() {
                    continue;
                }
                let (stop, frame) = program_event(before, event, root, vector, self.code)?;
                turns += 1;
                if expected.is_some() && frame.rsp != STACK {
                    return Err("unexpected native stack pointer".into());
                }
                if stop == Stop::Deadline
                    && let Some(f) = expected
                {
                    let in_loop = if f.restart {
                        matches!(frame.rip, 0x1015 | 0x1017)
                    } else {
                        frame.rip == 0x1001
                    };
                    if !in_loop {
                        return Err("timer outside expected loop".into());
                    }
                }
                if cancel {
                    if stop != Stop::Deadline || register(event, "RAX")? != 1 {
                        return Err("expected cancellation with dirty data".into());
                    }
                    break;
                }
                if stop == Stop::Deadline && turns < 8 {
                    continue;
                }
                if events.peek().is_some()
                    || expected.is_some_and(|f| f.stop != stop || (f.restart && turns != 2))
                {
                    return Err(
                        format!("unexpected native outcome {stop:?} after {turns} turns").into(),
                    );
                }
                return Ok((stop, frame));
            }
        }
        Err("no native launch".into())
    }
}
