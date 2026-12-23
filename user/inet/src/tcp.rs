//! One connection of TCP, as [RFC 9293] defines it.
//!
//! A connection carries two streams of bytes, one in each direction. Whoever
//! sends numbers its bytes. The other side confirms them, and what it does not
//! confirm in time is sent again. The beginning and the end of a stream have a
//! number too, so they are confirmed in the same way.
//!
//! At most as many bytes as fit in two segments are on their way at any time,
//! because a connection has room for no more. This also leaves little of
//! [congestion control]. A connection may begin with two segments, goes back to
//! one when something was lost, and may send two again once new bytes are
//! confirmed.
//!
//! What arrives out of order is dropped, and the other side sends it again.
//!
//! [RFC 9293]: https://www.rfc-editor.org/rfc/rfc9293
//! [congestion control]: https://www.rfc-editor.org/rfc/rfc5681

use crate::wire::Segment;
use core::net::SocketAddrV4;
use kest::inet::{Failure, Result};

/// The most data that this host sends in a segment, or takes in one.
const SEGMENT: usize = Segment::LONGEST;
/// Bytes that can wait in each direction.
const ROOM: usize = 2 * SEGMENT;
/// The longest segment for someone who does not tell it. Every host takes that.
const USUAL: u16 = 536;
/// Nobody needs shorter ones, because every network takes packets of 68 bytes and
/// 40 of them are headers. With shorter ones, a hostile host could make this one
/// send a frame for each byte.
const SHORTEST: usize = 28;

const SECOND: u64 = 1_000_000_000;
/// How long to wait before something is sent again: at first, after the first
/// segment got lost, and within which limits. RFC 6298 asks for these.
const PATIENCE: u64 = SECOND;
const PATIENCE_AFTER_LOSS: u64 = 3 * SECOND;
const LONGEST_PATIENCE: u64 = 60 * SECOND;
/// How long to go on if nothing is confirmed. RFC 9293 asks for 3 minutes.
const GIVE_UP: u64 = 180 * SECOND;
/// How long a connection can go on after its client has closed it.
const REMAINING: u64 = 120 * SECOND;
/// How long to stay after both sides have finished. If the last confirmation got
/// lost, the other side asks again, and old segments have to be gone before two
/// hosts use the same ports again.
const REST: u64 = 60 * SECOND;

/// Whether `a` comes before `b`. Numbers start again after the last one, so the
/// shorter way counts.
fn is_before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Bytes that wait, the oldest first.
struct Queue {
    bytes: [u8; ROOM],
    length: usize,
}

impl Queue {
    const EMPTY: Self = Self {
        bytes: [0; ROOM],
        length: 0,
    };

    fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }

    fn room(&self) -> usize {
        ROOM - self.length
    }

    /// Add as much as there is room for. Returns how much that is.
    fn add(&mut self, data: &[u8]) -> usize {
        let count = data.len().min(self.room());
        self.bytes[self.length..][..count].copy_from_slice(&data[..count]);
        self.length += count;
        count
    }

    fn remove(&mut self, count: usize) {
        self.bytes.copy_within(count..self.length, 0);
        self.length -= count;
    }
}

/// How far the end of a stream has come.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum End {
    Open,
    /// Nothing more follows after the bytes that wait.
    Wanted,
    /// The other side knows it.
    Confirmed,
}

/// The stream from this host.
struct Output {
    /// Whatever the other side has not confirmed. Only this can be sent again.
    waiting: Queue,
    /// The number of the first byte that is not confirmed.
    first: u32,
    /// How many numbers from there on were sent, since the last time that this
    /// host began again and at most.
    sent: u32,
    most: u32,
    /// The other side has confirmed the beginning.
    begun: bool,
    end: End,
    /// How many bytes the other side has room for, from `first` on. The number of
    /// the segment that said so, and the most it ever was.
    window: u32,
    window_from: u32,
    widest: u32,
    /// The most data in a segment.
    segment: usize,
    /// Something was lost, so only one segment may be on its way.
    careful: bool,
    /// Send something even if the other side has no room, to get an answer.
    probe: bool,
    /// When to send again, and how long to wait for that.
    timer: Option<u64>,
    patience: u64,
    /// The usual time until a confirmation, and how much that varies.
    usual: Option<(u64, u64)>,
    /// When everything before this number was sent, to measure that time.
    timed: Option<(u32, u64)>,
    /// Since when it waits without any sign that the other side goes on.
    since: Option<u64>,
}

/// What the next segment carries.
struct Part<'a> {
    syn: bool,
    fin: bool,
    data: &'a [u8],
}

impl Output {
    const NEW: Self = Self {
        waiting: Queue::EMPTY,
        first: 0,
        sent: 0,
        most: 0,
        begun: false,
        end: End::Open,
        window: 0,
        window_from: 0,
        widest: 0,
        segment: 0,
        careful: false,
        probe: false,
        timer: None,
        patience: PATIENCE,
        usual: None,
        timed: None,
        since: None,
    };

    /// The number for a segment that carries nothing. It lies after everything
    /// that was sent, or the other side takes the segment for an old one. But if
    /// it has less room by now, it only takes numbers up to there.
    fn number(&self) -> u32 {
        self.first.wrapping_add(self.most.min(self.window))
    }

    /// Whether the end was sent.
    fn has_ended(&self) -> bool {
        self.end == End::Confirmed || self.begun && self.most as usize > self.waiting.length
    }

    /// What can be sent now, after the numbers that were sent already.
    fn next(&self) -> Option<Part<'_>> {
        let at = self.sent as usize;
        if !self.begun {
            let (syn, fin, data) = (true, false, &[][..]);
            return (at == 0).then_some(Part { syn, fin, data });
        }
        // There is nothing here if even the end was sent.
        let rest = self.waiting.bytes().get(at..)?;
        let ends = self.end == End::Wanted;
        let segments = if self.careful { 1 } else { 2 };
        let allowed = (segments * self.segment).saturating_sub(at);
        let mut length = rest.len().min(allowed).min(self.segment).min(self.room());
        // Many short segments would cost more than they carry. So part of what
        // waits only goes if it is not much shorter than any other.
        let whole = length == rest.len();
        let good = whole || length == self.segment || 2 * length as u32 >= self.widest;
        // The end needs room like a byte.
        let mut fin = ends && whole && length < self.room();
        if !(good && length > 0 || fin) {
            if !self.probe || rest.is_empty() && !ends {
                return None;
            }
            fin = rest.is_empty();
            length = length.max(usize::from(!fin));
        }
        let (syn, data) = (false, &rest[..length]);
        Some(Part { syn, fin, data })
    }

    /// How many more numbers the other side has room for.
    fn room(&self) -> usize {
        self.window.saturating_sub(self.sent) as usize
    }

    /// So many numbers were sent, as [`next`](Self::next) said.
    fn sent(&mut self, count: u32, now: u64) {
        if count == 0 {
            return;
        }
        // It may have waited long for a way, so the time only counts from here.
        if self.sent == 0 {
            self.timer = Some(now + self.patience);
        }
        if self.most == 0 {
            self.since = Some(now);
        }
        let end = self.sent + count;
        // A byte that was sent twice tells nothing, because nobody knows which of
        // the two was confirmed.
        if self.sent == self.most && self.timed.is_none() {
            self.timed = Some((self.first.wrapping_add(end), now));
        }
        self.most = self.most.max(end);
        // If the other side has no room, this only asks. It is sent again.
        if !self.begun || self.room() > 0 {
            self.sent = end;
        }
        self.probe = false;
    }

    /// Wait for the other side, if there is anything that it has not confirmed. If
    /// nothing can be sent now, this host has to ask or give up at some time.
    fn wait(&mut self, now: u64) {
        if !self.begun || !self.waiting.bytes().is_empty() || self.end == End::Wanted {
            self.timer.get_or_insert(now + self.patience);
            self.since.get_or_insert(now);
        }
    }

    /// Everything before this number has arrived. It is after `first`, and was
    /// sent.
    fn confirm(&mut self, ack: u32, now: u64) {
        let count = ack.wrapping_sub(self.first);
        self.first = ack;
        self.sent = self.sent.saturating_sub(count);
        self.most -= count;
        (self.timer, self.since) = (None, None);
        self.probe = false;
        let timed = self.timed.take_if(|(number, _)| !is_before(ack, *number));
        if let Some((_, at)) = timed {
            self.measure(now - at);
        }
        if !self.begun {
            self.begun = true;
            if self.careful {
                self.patience = PATIENCE_AFTER_LOSS;
            }
        } else {
            let data = self.waiting.length.min(count as usize);
            self.waiting.remove(data);
            if count as usize > data {
                self.end = End::Confirmed;
            }
            self.careful = false;
        }
    }

    /// Learn how long a confirmation takes, as RFC 6298 defines it.
    fn measure(&mut self, time: u64) {
        let (usual, varies) = match self.usual {
            None => (time, time / 2),
            Some((usual, varies)) => (
                (7 * usual + time) / 8,
                (3 * varies + usual.abs_diff(time)) / 4,
            ),
        };
        self.usual = Some((usual, varies));
        self.patience = self.usual_patience();
    }

    fn usual_patience(&self) -> u64 {
        let measured = self.usual.map(|(usual, varies)| usual + 4 * varies);
        measured.map_or(PATIENCE, |time| time.clamp(PATIENCE, LONGEST_PATIENCE))
    }

    /// The other side has told how much room it has, after `first`. `from` is the
    /// number of this segment, and `new` whether it confirms anything new. If not,
    /// an older segment may have arrived late.
    fn permit(&mut self, window: u32, from: u32, new: bool) {
        if window == 0 {
            // It is there, so this can go on for as long as it wants.
            self.since = None;
        }
        let more = from == self.window_from && window > self.window;
        if !(new || more || is_before(self.window_from, from)) {
            return;
        }
        if window > 0 && self.window == 0 {
            // It had no room for whatever was sent before.
            self.again();
            self.patience = self.usual_patience();
        }
        self.window_from = from;
        self.window = window;
        self.widest = self.widest.max(window);
    }

    /// Send everything again that is not confirmed.
    fn again(&mut self) {
        self.sent = 0;
        self.timed = None;
        self.timer = None;
    }

    /// When to give up, however often something was sent again.
    fn end(&self) -> Option<u64> {
        self.since.map(|since| since + GIVE_UP)
    }

    /// Do what is due. Returns whether to give up.
    fn tick(&mut self, now: u64) -> bool {
        if self.end().is_some_and(|end| end <= now) {
            return true;
        }
        if self.timer.is_some_and(|timer| timer <= now) {
            self.again();
            self.careful = true;
            self.probe = true;
            self.patience = (2 * self.patience).min(LONGEST_PATIENCE);
        }
        false
    }
}

/// The stream to this host.
struct Input {
    /// What the client has not taken yet.
    waiting: Queue,
    /// The number that follows, once the other side has begun.
    expected: Option<u32>,
    /// The first number for which this host has not promised room.
    edge: u32,
    /// The other side has sent everything.
    finished: bool,
    /// Tell the other side what is expected, even if nothing else is to be sent.
    confirm: bool,
}

impl Input {
    const NEW: Self = Self {
        waiting: Queue::EMPTY,
        expected: None,
        edge: 0,
        finished: false,
        confirm: false,
    };

    fn window(&self) -> u32 {
        let promised = |expected| self.edge.wrapping_sub(expected);
        self.expected.map_or(ROOM as u32, promised)
    }

    fn begin(&mut self, expected: u32) {
        self.expected = Some(expected);
        self.edge = expected.wrapping_add(ROOM as u32);
        self.confirm = true;
    }

    fn remove(&mut self, count: usize) {
        self.waiting.remove(count);
        // If this host told about every byte of room, the other side could send
        // single bytes.
        let more = self.waiting.room() as u32 - self.window();
        if more as usize >= SEGMENT && !self.finished {
            self.edge = self.edge.wrapping_add(more);
            self.confirm = true;
        }
    }
}

/// One end of a connection.
pub struct Stream {
    port: u16,
    /// Nobody, until the client has said where to connect to.
    there: Option<SocketAddrV4>,
    output: Output,
    input: Input,
    /// Why there is no connection any more.
    failure: Option<Failure>,
    /// The other side has to be told that there is none.
    reset: bool,
    /// The client has closed it. When to end it in any case.
    closed: Option<u64>,
    /// The other side ended its stream after this one. So this host sent the last
    /// confirmation, and does not know whether it has arrived.
    last: bool,
    /// Both streams have ended. How long to stay.
    rest: Option<u64>,
    /// There was no way to send now.
    held: bool,
}

impl Stream {
    pub const fn new(port: u16) -> Self {
        Self {
            port,
            there: None,
            output: Output::NEW,
            input: Input::NEW,
            failure: None,
            reset: false,
            closed: None,
            last: false,
            rest: None,
            held: false,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether the segments from this address are for this connection.
    pub fn is_with(&self, there: SocketAddrV4) -> bool {
        self.there == Some(there) && self.failure.is_none()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.is_some()
    }

    /// Until when it is better to keep it, although nobody uses it any more.
    /// `None` if someone does.
    pub fn rests_until(&self) -> Option<u64> {
        if !self.is_closed() || self.reset {
            None
        } else if self.failure.is_some() {
            Some(0)
        } else {
            self.rest
        }
    }

    /// Begin to connect. `first` is the number of the beginning.
    pub fn connect(&mut self, there: SocketAddrV4, first: u32) -> Result<()> {
        if self.there.is_some() {
            return Err(Failure::Invalid);
        }
        self.there = Some(there);
        self.output.first = first;
        Ok(())
    }

    /// Take bytes from the client. Returns how many.
    pub fn write(&mut self, data: &[u8]) -> Result<usize> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.there.is_none() || self.output.end != End::Open {
            return Err(Failure::Invalid);
        }
        if !self.output.begun {
            return Err(Failure::Again);
        }
        let count = self.output.waiting.add(data);
        if count == 0 && !data.is_empty() {
            return Err(Failure::Again);
        }
        Ok(count)
    }

    /// What has arrived. Nothing means that the other side has finished.
    pub fn received(&self) -> Result<&[u8]> {
        let waiting = self.input.waiting.bytes();
        if !waiting.is_empty() || self.input.finished {
            return Ok(waiting);
        }
        match self.there {
            Some(_) => Err(self.failure.unwrap_or(Failure::Again)),
            None => Err(Failure::Invalid),
        }
    }

    /// The client has taken the oldest bytes.
    pub fn remove(&mut self, count: usize) {
        self.input.remove(count);
    }

    /// The client sends nothing more.
    pub fn finish(&mut self) -> Result<()> {
        if self.there.is_none() {
            return Err(Failure::Invalid);
        }
        if self.output.end == End::Open {
            self.output.end = End::Wanted;
        }
        Ok(())
    }

    /// The client has gone. What it wrote is still sent. But if there is something
    /// that it has not read, the other side must not believe that it has.
    pub fn close(&mut self, now: u64) {
        self.closed = Some(now + REMAINING);
        if !self.output.begun || !self.input.waiting.bytes().is_empty() {
            self.abort(Failure::Reset);
        }
        // This fails if there was no connection, which needs no end then.
        let _ = self.finish();
    }

    /// There is no connection any more.
    fn fail(&mut self, failure: Failure) {
        self.failure.get_or_insert(failure);
    }

    /// End the connection at once, and tell the other side if it knows of one.
    fn abort(&mut self, failure: Failure) {
        if self.failure.is_none() {
            self.reset = self.input.expected.is_some();
            self.held = false;
            self.fail(failure);
        }
    }

    /// Take a segment that has arrived. Returns an answer for someone who believes
    /// in another connection.
    pub fn receive(&mut self, segment: &Segment, now: u64) -> Option<Segment<'static>> {
        let Some(expected) = self.input.expected else {
            return self.begin(segment, now);
        };
        let ahead = segment.sequence.wrapping_sub(expected) as i32;
        let window = self.input.window() as i32;
        if segment.reset {
            // Only the right number counts, so that a stranger would have to guess
            // it. If it is close, the other side can send another one.
            if ahead == 0 && self.rest.is_none() {
                self.fail(if self.output.begun {
                    Failure::Reset
                } else {
                    Failure::Refused
                });
            } else if ahead > 0 && ahead < window {
                self.input.confirm = true;
            }
            return None;
        }
        // It was here before, there is no room for it, or it begins a connection
        // that has begun already.
        let old = ahead < 0 && ahead + segment.count() as i32 <= 0;
        if old || ahead > window || segment.syn {
            self.input.confirm = true;
            // The other side repeats its end, so it does not know that it has arrived.
            let again = old && segment.fin && ahead + segment.count() as i32 == 0;
            if self.last && self.rest.is_some() && again {
                self.rest = Some(now + REST);
            }
            return None;
        }
        let ack = segment.ack?;
        let news = ack.wrapping_sub(self.output.first) as i32;
        if news > self.output.most as i32 || news < -i32::from(u16::MAX) {
            // It confirms what was never sent, or is very old. Someone may be
            // guessing.
            self.input.confirm = self.output.begun;
            return segment.refusal().filter(|_| !self.output.begun);
        }
        if news > 0 {
            self.output.confirm(ack, now);
        }
        if !self.output.begun {
            return segment.refusal();
        }
        if news >= 0 {
            let window = segment.window.into();
            self.output.permit(window, segment.sequence, news > 0);
        }
        self.take(segment, ahead);
        if self.output.end == End::Confirmed && self.input.finished && self.rest.is_none() {
            self.rest = Some(if self.last { now + REST } else { now });
        }
        None
    }

    /// The first segment from the other side.
    fn begin(&mut self, segment: &Segment, now: u64) -> Option<Segment<'static>> {
        let first = self.output.first;
        let confirms = segment
            .ack
            .map(|ack| ack.wrapping_sub(first) == 1 && self.output.most == 1);
        if confirms == Some(false) {
            return segment.refusal();
        }
        if segment.reset {
            if confirms.is_some() {
                self.fail(Failure::Refused);
            }
            return None;
        }
        if !segment.syn {
            return None;
        }
        self.input.begin(segment.sequence.wrapping_add(1));
        let longest = usize::from(segment.longest.unwrap_or(USUAL));
        self.output.segment = longest.clamp(SHORTEST, SEGMENT);
        match segment.ack {
            Some(ack) => {
                self.output.confirm(ack, now);
                self.take(segment, 0);
            }
            // Both sides began at the same time. Begin again, and confirm the other
            // side's beginning.
            None => self.output.again(),
        }
        self.output.window = segment.window.into();
        self.output.widest = self.output.window;
        self.output.window_from = segment.sequence;
        None
    }

    /// Take the data of a segment that begins `ahead` of what is expected.
    fn take(&mut self, segment: &Segment, ahead: i32) {
        if segment.count() == 0 {
            return;
        }
        self.input.confirm = true;
        // Something before it is missing, or it follows the end.
        if ahead > 0 || self.input.finished {
            return;
        }
        let data = segment.data.get(ahead.unsigned_abs() as usize..);
        let data = data.unwrap_or_default();
        if !data.is_empty() && self.is_closed() {
            // Nobody reads it any more.
            self.abort(Failure::Reset);
            return;
        }
        let fits = data.len().min(self.input.window() as usize);
        let taken = self.input.waiting.add(&data[..fits]) as u32;
        let mut expected = self.input.expected.unwrap_or_default().wrapping_add(taken);
        if segment.fin && taken as usize == data.len() {
            self.input.finished = true;
            self.last = self.output.has_ended();
            // The end takes up a number but no room.
            expected = expected.wrapping_add(1);
            self.input.edge = self.input.edge.wrapping_add(1);
        }
        self.input.expected = Some(expected);
    }

    /// What to send now, if anything. Then call either [`sent`](Self::sent) or
    /// [`hold`](Self::hold), and this again until it returns nothing.
    pub fn next(&mut self, now: u64) -> Option<(SocketAddrV4, Segment<'_>)> {
        let there = self.there?;
        if self.failure.is_none() {
            self.output.wait(now);
        } else if !self.reset {
            return None;
        }
        if self.held {
            return None;
        }
        let mut segment = Segment {
            from: self.port,
            to: there.port(),
            sequence: self.output.number(),
            ack: self.input.expected,
            syn: false,
            fin: false,
            reset: self.reset,
            window: self.input.window() as u16,
            longest: None,
            data: &[],
        };
        if self.reset {
            return Some((there, segment));
        }
        if let Some(part) = self.output.next() {
            segment.sequence = self.output.first.wrapping_add(self.output.sent);
            (segment.syn, segment.fin) = (part.syn, part.fin);
            segment.longest = part.syn.then_some(SEGMENT as u16);
            segment.data = part.data;
        } else if !self.input.confirm {
            return None;
        }
        Some((there, segment))
    }

    /// The last segment was sent. It took up `count` numbers.
    pub fn sent(&mut self, count: u32, now: u64) {
        self.reset = false;
        // Every segment also says what is expected.
        self.input.confirm = false;
        self.output.sent(count, now);
    }

    /// The last segment could not be sent. Keep it and all others back until there
    /// is room.
    pub fn hold(&mut self) {
        self.held = true;
        // Nobody keeps a place only for a reset. Whatever the other side sends next
        // is answered with another one.
        self.reset = false;
    }

    /// There may be room again.
    pub fn release(&mut self) {
        self.held = false;
    }

    /// Do what is due. Returns whether the client gets other answers now.
    pub fn tick(&mut self, now: u64) -> bool {
        if self.failure.is_some() {
            return false;
        }
        let late = self.rest.is_none() && self.closed.is_some_and(|end| end <= now);
        let failed = self.output.tick(now) || late;
        if failed {
            self.abort(Failure::TimedOut);
        }
        failed
    }

    /// When to call [`tick`](Self::tick) again.
    pub fn due(&self) -> Option<u64> {
        if self.failure.is_some() {
            return None;
        }
        let end = self.closed.filter(|_| self.rest.is_none());
        let due = [self.output.timer, self.output.end(), end];
        due.into_iter().flatten().min()
    }
}

#[cfg(test)]
mod tests;
