//! Reconstruct KEX2 from the original file and walk both leaves, including
//! all unused slots. Only fixtures have known final writable bytes.
use super::{
    CODE, CONSTANT, DATA, ENTRIES, EntryFrame, LINK, PAGE, Page, RESUME, Result, Stop,
    TIMER_VECTOR, USER, USER_ENTRY, USER_FLAGS, next_turn, program_event, register, supplied_turns,
    table, table_into,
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
        mut trace: &str,
        roots: &[u64],
        expected: Option<Fixture>,
    ) -> Result<(Stop, EntryFrame)> {
        let Some(fixture) = expected else {
            return supplied_turns(trace, roots[0], self.code, 8);
        };
        for (launch, &root) in roots.iter().enumerate() {
            let cancel = launch + 1 < roots.len();
            let mut saved = None;
            for turn in 1..=8 {
                let vector = if fixture.restart && turn == 1 {
                    TIMER_VECTOR
                } else {
                    fixture.stop.vector()
                };
                let event = next_turn(&mut trace, root, vector)?;
                check_entry(&event.entry, root, saved, 0)?;
                let (stop, frame) = program_event(event.header, event.dump, vector, self.code)?;
                if frame.rsp != STACK {
                    return Err("unexpected native stack pointer".into());
                }
                if stop == Stop::Deadline {
                    let in_loop = if fixture.restart {
                        matches!(frame.rip, 0x1015 | 0x1017)
                    } else {
                        frame.rip == 0x1001
                    };
                    if !in_loop {
                        return Err("timer outside expected loop".into());
                    }
                    if cancel {
                        if register(event.dump, "RAX")? != 1 {
                            return Err("expected cancellation with dirty data".into());
                        }
                        break;
                    }
                    if turn < 8 {
                        saved = Some(event.dump);
                        continue;
                    }
                }
                if cancel || stop != fixture.stop || !trace.is_empty() {
                    return Err(
                        format!("unexpected native outcome {stop:?} after {turn} turns").into(),
                    );
                }
                return Ok((stop, frame));
            }
        }
        Err("no native launch".into())
    }
}

// QEMU pads two-character names and may set RF on interrupt return.
pub(super) fn check_entry(entry: &str, root: u64, saved: Option<&str>, tag: u64) -> Result<()> {
    let entry = entry.replace(" =", "=");
    let saved = saved.map(|s| s.replace(" =", "="));
    for key in [
        "CPL", "CR3", "RIP", "RSP", "RFL", "CS", "SS", "DS", "ES", "FS", "GS", "RAX", "RBX", "RCX",
        "RDX", "RSI", "RDI", "RBP", "R8", "R9", "R10", "R11", "R12", "R13", "R14", "R15",
    ] {
        let expected = if let Some(dump) = &saved {
            register(dump, key)?
        } else {
            match key {
                "CPL" => 3,
                "CR3" => root,
                "RIP" => USER_ENTRY,
                "RDI" => tag,
                "RSP" => STACK,
                "RFL" => USER_FLAGS,
                "CS" => 0x33,
                "SS" | "DS" | "ES" | "FS" | "GS" => 0x2b,
                _ => 0,
            }
        };
        let actual = register(&entry, key)?;
        if actual != expected && !(saved.is_some() && key == "RFL" && actual == expected | RESUME) {
            return Err(format!("wrong native entry {key}").into());
        }
    }
    Ok(())
}

#[test]
fn native_deadlines_require_an_exact_resume_at_every_turn() {
    let program = File {
        code: b"\x90\xeb\xfe",
        constants: &[],
        data: &[],
        writable: 0,
        stack: 1,
    };
    let expected = Fixture {
        stop: Stop::Deadline,
        writes: &[],
        restart: false,
    };
    let check = |trace: &str| program.trace(trace, &[0x9000], Some(expected));
    let entry = "\nRAX=0 RBX=0 RCX=0 RDX=0 RSI=0 RDI=0 RBP=0 RSP=3ff000\n\
               R8 =0 R9 =0 R10=0 R11=0 R12=0 R13=0 R14=0 R15=0\n\
               RIP=1000 RFL=202 CPL=3 CR3=9000\n\
               CS =0033 SS =002b DS =002b ES =002b FS =002b GS =002b\n";
    let saved = entry.replace("RIP=1000", "RIP=1001");
    let tick = format!("Servicing hardware INT=0x20\n  1: v=20 e=0000 i=0 cpl=3 pc=1001{saved}");
    let trace = |replacement: &str| {
        format!(
            "{entry}{tick}{}{replacement}{tick}",
            format!("{saved}{tick}").repeat(6)
        )
    };
    check(&trace(&saved)).unwrap();
    for wrong in [
        entry.to_owned(),
        saved.replace("RBX=0", "RBX=1"),
        saved.replace("RFL=202", "RFL=602"),
        saved.replace("R15=0", "R15=1"),
        String::new(),
    ] {
        assert!(check(&trace(&wrong)).is_err(), "accepted {wrong:?}");
    }
}
