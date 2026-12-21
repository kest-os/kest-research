//! Reconstruct the read stream from user interrupts. At each continuation
//! QEMU dumps the registers before executing the first user instruction.
use super::{
    EntryFrame, Result, Stop, delivery, output, register, service, supplied_stop, user_events,
};

pub struct Read {
    pub offset: u64,
    pub reader: u64,
    pub provider: u64,
    pub reply: Option<u64>,
}

pub struct Report {
    pub stop: Stop,
    pub frame: EntryFrame,
    pub reads: Vec<Read>,
    pub output: Vec<u8>,
}

struct Gate<'a> {
    vector: u32,
    call: &'a str,
    // From the interrupt until the next user interrupt. A blocked
    // reader's continuation appears after the provider's last gate.
    interval: &'a str,
}

impl<'a> Gate<'a> {
    fn parse(interval: &'a str, root: u64) -> Result<Self> {
        let (header, body) = interval
            .split_once('\n')
            .ok_or("missing interrupt header")?;
        let vector = u32::try_from(register(header, "v")?)?;
        let call = body.split_once("\nRAX=").map_or(body, |(call, _)| call);
        delivery("", &interval[..header.len() + 1 + call.len()], root, vector)?;
        if !matches!(vector, 0x81 | 0x82)
            || register(header, "i")? != 1
            || register(header, "e")? != 0
            || register(header, "pc")? != register(call, "RIP")?
        {
            return Err("unexpected project interrupt".into());
        }
        Ok(Self {
            vector,
            call,
            interval,
        })
    }

    fn provider(&self, handle: u64, id: u64) -> Result<()> {
        if self.vector != 0x82
            || register(self.call, "RDI")? != handle
            || register(self.call, "RSI")? != id
        {
            return Err("incorrect provider operation or generation".into());
        }
        Ok(())
    }

    fn returned(&self, interval: &str, status: u64, data: Option<&[u8; 64]>) -> Result<()> {
        let (_, body) = interval.split_once('\n').unwrap();
        let start = body.find("\nRAX=").ok_or("missing gate continuation")?;
        let dump = &body[start + 1..];
        let dump = dump.split_once("\nRAX=").map_or(dump, |(first, _)| first);
        if register(dump, "RIP")? != register(self.call, "RIP")? + 2
            || register(dump, "RAX")? != status
        {
            return Err(
                format!("incorrect continuation or return value, expected {status}").into(),
            );
        }
        if let Some(bytes) = data {
            output::preserved_control(self.call, dump)?;
            service::payload(dump, bytes)
        } else {
            output::preserved(self.call, dump)
        }
    }
}

const ARM: &str = "pit_ioport_write [0x3] <- 0x30\n";
const LATCH: &str = "pit_ioport_write [0x3] <- 0xc2\n";

fn counter(text: &str, prefix: &str) -> Result<u64> {
    let mut lines = text.lines();
    let mut byte = || -> Result<u8> {
        Ok(u8::from_str_radix(
            lines
                .next()
                .and_then(|line| line.strip_prefix(prefix))
                .ok_or("missing PIT byte")?,
            16,
        )?)
    };
    let count = u16::from_le_bytes([byte()?, byte()?]);
    Ok(if count == 0 { 65536 } else { count.into() })
}

// The first latch measures the caller. The last reload belongs to the
// next user context, after any idle intervals spent on serial input.
fn switch(interval: &str, prior: u64, resume: Option<u64>) -> Result<u64> {
    let (before, latch) = interval.split_once(LATCH).ok_or("missing PIT latch")?;
    let count = latch
        .strip_prefix("pit_ioport_read [0x0] -> 0x30\n")
        .ok_or("expired PIT")?;
    let left = counter(count, "pit_ioport_read [0x0] -> 0x")?;
    let saved = left.min(prior - 1);
    let (_, reload) = latch.rsplit_once(ARM).ok_or("missing PIT reload")?;
    if before.contains(ARM)
        || left > prior
        || counter(reload, "pit_ioport_write [0x0] <- 0x")? != resume.unwrap_or(saved)
    {
        return Err("incorrect PIT countdown across wait".into());
    }
    Ok(saved)
}

pub fn verify(
    trace: &str,
    [reader, provider]: [u64; 2],
    file: &[u8],
    input: &[u8],
    output_granted: bool,
    interrupt: Option<u64>,
) -> Result<Report> {
    let positions = user_events(trace).collect::<Vec<_>>();
    let first = *positions.first().ok_or("missing project exit")?;
    let (_, initial) = trace[..first]
        .rsplit_once(ARM)
        .ok_or("missing first turn")?;
    if counter(initial, "pit_ioport_write [0x0] <- 0x")? != 65536 {
        return Err("incorrect initial reader turn".into());
    }
    let (stop, frame) = supplied_stop(trace, reader, file)?;
    let mut intervals = positions.windows(2).map(|pair| &trace[pair[0]..pair[1]]);
    let mut reads = Vec::new();
    let mut output = Vec::new();
    let mut reader_ticks = 65536;
    let mut provider_ticks = 65536;
    let mut closed = false;
    let mut pending = None::<Gate<'_>>;
    let mut padded = [0; 64];
    while let Some(interval) = intervals.next() {
        let mut next = || intervals.next().ok_or("missing provider gate");
        let gate = Gate::parse(interval, reader)?;
        let handle = register(gate.call, "RDI")?;
        let offset = register(gate.call, "RSI")?;
        let mut data = None;
        let status = if gate.vector == 0x81 {
            if !output_granted || handle != 1 {
                1
            } else if output.len() == 64 {
                2
            } else {
                output.push(offset as u8);
                0
            }
        } else if handle != 11 {
            u64::MAX
        } else if offset >= input.len() as u64 {
            padded.fill(0);
            data = Some(&padded);
            0
        } else if closed {
            u64::MAX - 2
        } else if reads.len() == 1024 {
            u64::MAX - 5
        } else {
            let id = reads.len() as u64 + 1;
            let bytes = &input[offset as usize..];
            let n = bytes.len().min(64);
            padded.fill(0);
            padded[..n].copy_from_slice(&bytes[..n]);
            reader_ticks = switch(interval, reader_ticks, Some(provider_ticks))?;
            if let Some(reply) = pending.take() {
                reply.returned(interval, 0, None)?;
            }
            let receive = Gate::parse(next()?, provider)?;
            receive.provider(5, id - 1)?;
            receive.returned(receive.interval, id, None)?;
            if receive.interval.contains(ARM) || receive.interval.contains(LATCH) {
                return Err("receive refreshed the timer".into());
            }
            let fetch = Gate::parse(next()?, provider)?;
            fetch.provider(10, id)?;
            closed = interrupt == Some(id);
            let mut read = Read {
                offset,
                reader: reader_ticks,
                provider: 0,
                reply: None,
            };
            if closed {
                read.provider = switch(fetch.interval, provider_ticks, Some(reader_ticks))?;
                gate.returned(fetch.interval, u64::MAX - 2, None)?;
            } else {
                read.provider = switch(fetch.interval, provider_ticks, None)?;
                fetch.returned(fetch.interval, n as u64, Some(&padded))?;
                let reply = Gate::parse(next()?, provider)?;
                reply.provider(6, id)?;
                if register(reply.call, "RAX")? != n as u64 {
                    return Err("incorrect reply length".into());
                }
                service::payload(reply.call, &padded)?;
                provider_ticks = switch(reply.interval, read.provider, Some(reader_ticks))?;
                read.reply = Some(provider_ticks);
                gate.returned(reply.interval, n as u64, Some(&padded))?;
                pending = Some(reply);
            }
            reads.push(read);
            continue;
        };
        if interval.contains(ARM) || interval.contains(LATCH) {
            return Err("immediate response changed the timer".into());
        }
        gate.returned(interval, status, data)?;
    }
    if closed != interrupt.is_some() {
        return Err("expected interrupted transfer".into());
    }
    Ok(Report {
        stop,
        frame,
        reads,
        output,
    })
}

#[test]
fn project_ticks_require_the_actual_latch_and_reload() {
    let trace = "pit_ioport_write [0x3] <- 0xc2\npit_ioport_read [0x0] -> 0x30\n\
        pit_ioport_read [0x0] -> 0x2a\npit_ioport_read [0x0] -> 0x0\n\
        pit_ioport_write [0x3] <- 0x30\npit_ioport_write [0x0] <- 0x29\npit_ioport_write [0x0] <- 0x0\n";
    assert_eq!(switch(trace, 42, None).unwrap(), 41);
    assert_eq!(switch(trace, 43, Some(41)).unwrap(), 42);
    assert!(switch(trace, 43, None).is_err());
    assert!(switch(trace, 41, Some(41)).is_err());
    assert!(switch(trace, 42, Some(42)).is_err());
    assert!(switch(&trace.replace("-> 0x30", "-> 0xb0"), 42, None).is_err());
}
