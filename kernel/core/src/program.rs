//! A KEX1 program starts with its own length. Its entry point is the first byte
//! of code after the header. The code itself is opaque.

use crate::descriptors::{PROGRAM_FAULTS, TIMER_VECTOR};
use crate::frames::{Frame, Pool};
use crate::inventory::PAGE_SIZE;
use crate::output::Output;
use crate::paging::{MAX_BUNDLE_BYTES, boot_frames, user};
use crate::reject::Reject;
use core::num::NonZeroU8;
use core::ops::Range;

const HEADER: usize = 8;

/// Kest sets this independently of the cost of the private address space.
pub const FRAME_LIMIT: u32 = 6;

/// The timer entry supplies a distinct tag and its interrupt vector.
pub const TIMER_RETURN: u64 = (2 << 32) | TIMER_VECTOR as u64;

/// The program can supply only an exit value. The CPU supplies the vector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Exit(u32),
    Fault(u32),
    Deadline,
}

impl Outcome {
    /// The budget includes the current turn. Exit and fault are final
    /// even when a timer request is pending.
    pub fn turns_left(self, turns: NonZeroU8) -> Option<NonZeroU8> {
        match self {
            Self::Deadline => NonZeroU8::new(turns.get() - 1),
            Self::Exit(_) | Self::Fault(_) => None,
        }
    }

    /// The entry stub zero-extends EAX on exit and sets bit 32 on a fault.
    /// Only timer delivery puts IRQ0 in service. A request still pending
    /// when the program exits or faults cannot change that outcome.
    pub fn decode(raw: u64, in_service: u8) -> Option<Self> {
        if in_service != 0 {
            return (in_service == 1 && raw == TIMER_RETURN).then_some(Self::Deadline);
        }
        let value = raw as u32;
        match raw >> u32::BITS {
            0 => Some(Self::Exit(value)),
            1 if value < u32::BITS && PROGRAM_FAULTS & (1 << value) != 0 => {
                Some(Self::Fault(value))
            }
            _ => None,
        }
    }
}

/// Where to find the code in the validated bundle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Program {
    /// A session snapshot ends just before the KEX1 header.
    input_start: Option<usize>,
    output: bool,
    start: usize,
    end: usize,
}

/// Each session entry is a KEX1 file with optional KOUT and KIN1 prefixes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Catalogue {
    Two([Program; 2]),
    Three([Program; 3]),
}

impl Catalogue {
    /// Validate the whole session before checking the inventory. The first
    /// allocation through the window needs one free frame after the switch.
    pub fn admit(
        length: usize,
        available: u64,
        read: impl FnMut(usize) -> u8,
    ) -> Result<Self, Reject> {
        let files = Self::parse(length, read)?;
        if available <= boot_frames(length as u64) {
            return Err(Reject::AddressSpace);
        }
        Ok(files)
    }

    fn parse(length: usize, mut read: impl FnMut(usize) -> u8) -> Result<Self, Reject> {
        if length > MAX_BUNDLE_BYTES {
            return Err(Reject::ModuleSize);
        }
        let first = Program::command(0, length, &mut read)?;
        let second = Program::command(first.end, length, &mut read)?;
        let files = if second.end == length {
            Self::Two([first, second])
        } else {
            let third = Program::command(second.end, length, read)?;
            if third.end != length {
                return Err(Reject::ProgramLength);
            }
            Self::Three([first, second, third])
        };
        // Only snapshot payloads may use the additional pages.
        let inputs: usize = files
            .programs()
            .iter()
            .filter_map(|p| p.input())
            .map(|r| r.len())
            .sum();
        if length - inputs > PAGE_SIZE as usize {
            return Err(Reject::ModuleSize);
        }
        Ok(files)
    }

    pub fn programs(&self) -> &[Program] {
        match self {
            Self::Two(files) => files,
            Self::Three(files) => files,
        }
    }
}

/// A supervised launch stops the first reader at delivery and the
/// provider during a later, preselected transfer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Recovery {
    pub peer: Program,
    pub interrupt: u64,
}

/// The project programs share one immutable object. None carries a snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Project {
    pub reader: Program,
    pub provider: Program,
    pub bytes: usize,
    pub disk: Option<crate::virtio::Disk>,
    pub recovery: Option<Recovery>,
}

impl Project {
    pub const LIMIT: usize = 32 * 1024;

    pub fn admit(
        length: usize,
        available: u64,
        mut read: impl FnMut(usize) -> u8,
    ) -> Result<Self, Reject> {
        if length > PAGE_SIZE as usize {
            return Err(Reject::ModuleSize);
        }
        if length < HEADER {
            return Err(Reject::ProgramHeader);
        }
        let magic = core::array::from_fn(&mut read);
        let bytes = u32::from_le_bytes(core::array::from_fn(|i| read(4 + i))) as usize;
        if bytes > Self::LIMIT {
            return Err(Reject::InputLength);
        }
        let disk = match &magic {
            b"KPR1" => None,
            b"KPD1" => Some(crate::virtio::Disk::new(bytes)?),
            _ => return Err(Reject::ProgramFormat),
        };
        let supervised = length >= 16 && core::array::from_fn(|i| read(8 + i)) == *b"KREC";
        let reader = Program::command(if supervised { 16 } else { HEADER }, length, &mut read)?;
        if reader.input().is_some() || (supervised && reader.output) {
            return Err(Reject::ProgramFormat);
        }
        let provider = Program::at(reader.end, length, &mut read)?;
        let recovery = if supervised {
            let interrupt = u32::from_le_bytes(core::array::from_fn(|i| read(12 + i))) as u64;
            if !(2..=2 * crate::service::project::ADMISSIONS).contains(&interrupt) {
                return Err(Reject::ProgramFormat);
            }
            let peer = Program::at(provider.end, length, read)?;
            Some(Recovery { peer, interrupt })
        } else {
            None
        };
        if recovery.map_or(provider.end, |r| r.peer.end) != length {
            return Err(Reject::ProgramLength);
        }
        let programs = 2 + u64::from(supervised);
        if available
            < boot_frames(length as u64)
                + programs * user::CLAIM_COUNT as u64
                + u64::from(disk.is_some())
        {
            return Err(Reject::AddressSpace);
        }
        Ok(Self {
            reader,
            provider,
            bytes,
            disk,
            recovery,
        })
    }
}

#[test]
fn disk_launch_reserves_one_more_frame_before_admission() {
    let mut file = *b"KPD1\0\0\0\0KEX1\x01\0\0\0aKEX1\x01\0\0\0b";
    let admit = |bytes: &[u8], frames| Project::admit(bytes.len(), frames, |i| bytes[i]);
    assert_eq!(admit(&file, 20), Err(Reject::AddressSpace));
    assert_eq!(admit(&file, 21).unwrap().disk.unwrap().sectors(), 1);
    file[2] = b'X';
    assert_eq!(admit(&file, 21), Err(Reject::ProgramFormat));
}

#[test]
fn project_admission_checks_both_roles_and_capacity_before_launch() {
    let file = b"KPR1\0\x80\0\0KOUTKEX1\x01\0\0\0aKEX1\x01\0\0\0b";
    let admit = |bytes: &[u8], frames| Project::admit(bytes.len(), frames, |i| bytes[i]);
    let launch = admit(file, 20).unwrap();
    assert_eq!(launch.bytes, 32768);
    assert!(launch.disk.is_none());
    assert_eq!(&file[launch.reader.code()], b"a");
    assert_eq!(&file[launch.provider.code()], b"b");
    assert!(launch.reader.output().finish().is_some());
    assert!(launch.provider.output().finish().is_none());
    for end in 0..file.len() {
        assert!(admit(&file[..end], 20).is_err());
    }
    assert_eq!(admit(file, 19), Err(Reject::AddressSpace));
    let mut bad = *file;
    bad[4] = 1;
    assert_eq!(admit(&bad, 20), Err(Reject::InputLength));
    assert_eq!(
        admit(
            b"KPR1\0\0\0\0KIN1\0\0\0\0KEX1\x01\0\0\0aKEX1\x01\0\0\0b",
            20
        ),
        Err(Reject::ProgramFormat)
    );
    assert_eq!(
        admit(b"KPR1\0\0\0\0KEX1\x01\0\0\0aKOUTKEX1\x01\0\0\0b", 20),
        Err(Reject::ProgramFormat)
    );
    assert_eq!(
        admit(b"KPR1\0\0\0\0KEX1\x01\0\0\0aKEX1\x01\0\0\0bc", 20),
        Err(Reject::ProgramLength)
    );
}

/// A launch can be refused even when the pool has ample free memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    MemoryLimit,
    PoolExhausted,
}

impl Refusal {
    pub fn name(self) -> &'static str {
        match self {
            Self::MemoryLimit => "memory-limit",
            Self::PoolExhausted => "pool-exhausted",
        }
    }
}

/// A validated program and all the frames for its private address space.
#[must_use = "a dropped reservation leaves its frames allocated"]
pub struct Reservation {
    pub program: Program,
    pub frames: [Frame; user::CLAIM_COUNT],
}

impl Reservation {
    /// Return the private frames once the caller has ended all access.
    /// Check the count and each frame's availability before reporting it.
    pub fn reclaim(self, pool: &mut Pool<'_>) -> u32 {
        let before = pool.free();
        let numbers = self.frames.each_ref().map(Frame::number);
        pool.release_array(self.frames);
        let returned = pool.free() - before;
        assert!(returned as usize == numbers.len() && numbers.into_iter().all(|n| pool.is_free(n)));
        returned
    }
}

impl Program {
    /// Check the entire file by reading just the header. The little-endian
    /// length must account for every subsequent byte, with no padding.
    pub fn parse(length: usize, read: impl FnMut(usize) -> u8) -> Result<Self, Reject> {
        if length > PAGE_SIZE as usize {
            return Err(Reject::ModuleSize);
        }
        let file = Self::at(0, length, read)?;
        if file.end != length {
            return Err(Reject::ProgramLength);
        }
        Ok(file)
    }

    pub(crate) fn at(
        offset: usize,
        length: usize,
        mut read: impl FnMut(usize) -> u8,
    ) -> Result<Self, Reject> {
        if length - offset < HEADER {
            return Err(Reject::ProgramHeader);
        }
        if core::array::from_fn(|i| read(offset + i)) != *b"KEX1" {
            return Err(Reject::ProgramFormat);
        }
        let size = u32::from_le_bytes(core::array::from_fn(|i| read(offset + 4 + i))) as usize;
        if !(1..=PAGE_SIZE as usize - HEADER).contains(&size) {
            return Err(Reject::ProgramSize);
        }
        let start = offset + HEADER;
        let end = start + size;
        if end > length {
            return Err(Reject::ProgramLength);
        }
        Ok(Self {
            input_start: None,
            output: false,
            start,
            end,
        })
    }

    fn command(
        mut offset: usize,
        length: usize,
        mut read: impl FnMut(usize) -> u8,
    ) -> Result<Self, Reject> {
        let output = length - offset >= 4 && core::array::from_fn(|i| read(offset + i)) == *b"KOUT";
        if output {
            offset += 4;
        }
        let mut input_start = None;
        if length - offset >= HEADER && core::array::from_fn(|i| read(offset + i)) == *b"KIN1" {
            let start = offset + HEADER;
            let size = u32::from_le_bytes(core::array::from_fn(|i| read(offset + 4 + i))) as usize;
            if size > length - start {
                return Err(Reject::InputLength);
            }
            input_start = Some(start);
            offset = start + size;
        }
        let mut file = Self::at(offset, length, read)?;
        file.input_start = input_start;
        file.output = output;
        Ok(file)
    }

    pub fn output(self) -> Output {
        if self.output {
            Output::granted()
        } else {
            Output::default()
        }
    }

    pub fn input(self) -> Option<Range<usize>> {
        self.input_start.map(|start| start..self.start - HEADER)
    }

    pub fn code(self) -> Range<usize> {
        self.start..self.end
    }

    /// The full code page in memory order. Read only the payload from
    /// the bundle, even when the final instruction ends partway through a word.
    pub fn words(self, read: impl FnMut(usize) -> u8) -> impl ExactSizeIterator<Item = u64> {
        let mut code = self.code().map(read);
        (0..PAGE_SIZE as usize / size_of::<u64>())
            .map(move |_| u64::from_le_bytes(core::array::from_fn(|_| code.next().unwrap_or(0))))
    }

    /// Claim every private frame together. On exhaustion the pool returns
    /// all partial claims before the caller sees the error. As with
    /// [`Pool::allocate`], `clear` must zero the whole frame.
    pub fn reserve(
        self,
        pool: &mut Pool<'_>,
        limit: u32,
        clear: impl FnMut(u64),
    ) -> Result<Reservation, Refusal> {
        // Check the entire charge before the pool can take or clear a frame.
        if limit < user::CLAIM_COUNT as u32 {
            return Err(Refusal::MemoryLimit);
        }
        Ok(Reservation {
            program: self,
            frames: pool
                .allocate_array(clear)
                .map_err(|_| Refusal::PoolExhausted)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_intermediate_deadline_preserves_the_program() {
        for count in 1..=u8::MAX {
            let mut turns = NonZeroU8::new(count);
            for elapsed in 0..count {
                let current = turns.unwrap();
                assert_eq!(current.get(), count - elapsed);
                assert_eq!(Outcome::Exit(0).turns_left(current), None);
                assert_eq!(Outcome::Fault(6).turns_left(current), None);
                turns = Outcome::Deadline.turns_left(current);
            }
            assert_eq!(turns, None);
        }
    }

    #[test]
    fn every_exit_is_distinct_from_a_fault_even_for_vector_zero() {
        for value in [0, 6, 13, 14, u32::MAX] {
            assert_eq!(Outcome::decode(value.into(), 0), Some(Outcome::Exit(value)));
        }
        for vector in [0, 6, 13, 14] {
            assert_eq!(
                Outcome::decode(0x1_0000_0000 + u64::from(vector), 0),
                Some(Outcome::Fault(vector))
            );
        }
    }

    #[test]
    fn only_a_timer_return_with_irq_zero_in_service_can_stop_a_program() {
        for irq in 0..=u8::MAX {
            assert_eq!(
                Outcome::decode(0x2_0000_0020, irq),
                (irq == 1).then_some(Outcome::Deadline)
            );
            assert_eq!(
                Outcome::decode(0x20, irq),
                (irq == 0).then_some(Outcome::Exit(32))
            );
            assert_eq!(
                Outcome::decode(0x1_0000_0006, irq),
                (irq == 0).then_some(Outcome::Fault(6))
            );
            for bad in [0x1_0000_0020, 0x2_0000_0000, 0x2_0000_0021, 0x3_0000_0020] {
                assert_eq!(Outcome::decode(bad, irq), None);
            }
        }
    }

    #[test]
    fn an_invalid_return_from_the_entry_stub_is_a_kernel_error() {
        for raw in [
            0x1_0000_0002,
            0x1_0000_0008,
            0x1_0000_0020,
            0x2_0000_0000,
            u64::MAX,
        ] {
            assert_eq!(Outcome::decode(raw, 0), None);
        }
    }

    #[test]
    fn every_nonempty_code_length_that_fits_is_accepted() {
        for size in 1..=4088u32 {
            let mut header = *b"KEX1\0\0\0\0";
            header[4..].copy_from_slice(&size.to_le_bytes());
            let length = 8 + size as usize;
            // No body bytes are needed to make the decision.
            let program = Program::parse(length, |i| header[i]).unwrap();
            assert_eq!(program.code(), 8..length);
        }
    }

    #[test]
    fn the_code_page_omits_the_header_and_zero_fills_every_unused_byte() {
        for size in [1usize, 7, 8, 9, 255, 256, 257, 4087, 4088] {
            let mut file = [0xa5; 4096];
            file[..4].copy_from_slice(b"KEX1");
            file[4..8].copy_from_slice(&(size as u32).to_le_bytes());
            for (i, byte) in file[8..8 + size].iter_mut().enumerate() {
                *byte = (i % 251 + 1) as u8;
            }
            let program = Program::parse(size + 8, |i| file[i]).unwrap();
            let words = program.words(|i| {
                assert!((8..8 + size).contains(&i));
                file[i]
            });
            let mut expected = [0; 4096];
            expected[..size].copy_from_slice(&file[8..8 + size]);
            assert!(words.flat_map(u64::to_le_bytes).eq(expected), "size {size}");
        }
    }

    #[test]
    fn an_incomplete_header_or_oversized_bundle_is_never_read() {
        for length in 0..8 {
            assert_eq!(
                Program::parse(length, |_| panic!()),
                Err(Reject::ProgramHeader)
            );
        }
        for length in [4097, usize::MAX] {
            assert_eq!(
                Program::parse(length, |_| panic!()),
                Err(Reject::ModuleSize)
            );
        }
    }

    #[test]
    fn the_magic_includes_the_version() {
        for offset in 0..4 {
            let mut bytes = *b"KEX1\x01\0\0\0\x90";
            bytes[offset] += 1;
            assert_eq!(
                Program::parse(bytes.len(), |i| bytes[i]),
                Err(Reject::ProgramFormat)
            );
        }
    }

    #[test]
    fn the_length_must_be_possible_and_exact() {
        for (declared, present, reason) in [
            (0u32, 0, Reject::ProgramSize),
            (0, 1, Reject::ProgramSize),
            (4089, 4088, Reject::ProgramSize),
            (u32::MAX, 1, Reject::ProgramSize),
            (1, 0, Reject::ProgramLength),
            (2, 1, Reject::ProgramLength),
            (1, 2, Reject::ProgramLength),
            (4088, 4087, Reject::ProgramLength),
        ] {
            let mut header = *b"KEX1\0\0\0\0";
            header[4..].copy_from_slice(&declared.to_le_bytes());
            assert_eq!(Program::parse(8 + present, |i| header[i]), Err(reason));
        }
    }

    #[test]
    fn a_session_contains_exactly_two_or_three_complete_files() {
        let bytes = b"KEX1\x01\0\0\0aKEX1\x03\0\0\0bcdKEX1\x02\0\0\0efKEX1\x01\0\0\0g";
        for end in 0..=bytes.len() {
            let result = Catalogue::parse(end, |i| bytes[..end][i]);
            if end != 20 && end != 30 {
                assert!(result.is_err(), "accepted {end} bytes");
                continue;
            }
            let files = result.unwrap();
            let expected = [8..9, 17..20, 28..30];
            let count = if end == 20 { 2 } else { 3 };
            assert!(
                files
                    .programs()
                    .iter()
                    .map(|p| p.code())
                    .eq(expected[..count].iter().cloned())
            );
            for (file, range) in files.programs().iter().zip(expected) {
                let mut code = file.words(|i| bytes[i]).flat_map(u64::to_le_bytes);
                assert!(
                    code.by_ref()
                        .take(range.len())
                        .eq(bytes[range].iter().copied())
                );
                assert!(code.all(|b| b == 0));
            }
        }
        assert_eq!(
            Catalogue::parse(16385, |_| panic!()),
            Err(Reject::ModuleSize)
        );
        for i in [0, 9, 20] {
            assert_eq!(
                Catalogue::parse(30, |j| if i == j { 0 } else { bytes[j] }),
                Err(Reject::ProgramFormat)
            );
        }
    }

    #[test]
    fn a_session_must_leave_one_frame_for_the_boot_check() {
        let files = b"KEX1\x01\0\0\0aKEX1\x01\0\0\0b";
        for (length, held) in [
            (4096, 8),
            (4097, 9),
            (8192, 9),
            (8193, 10),
            (12288, 10),
            (12289, 11),
            (16384, 11),
        ] {
            let mut bytes = [0; 16384];
            let input = length - 8 - files.len();
            bytes[..4].copy_from_slice(b"KIN1");
            bytes[4..8].copy_from_slice(&(input as u32).to_le_bytes());
            bytes[8 + input..length].copy_from_slice(files);
            let admit = |available| Catalogue::admit(length, available, |i| bytes[..length][i]);
            for available in 0..=held {
                assert_eq!(admit(available).unwrap_err().name(), "address-space");
            }
            assert_eq!(
                admit(held + 1).unwrap().programs()[0].input(),
                Some(8..8 + input)
            );
        }
    }

    #[test]
    fn invalid_input_takes_precedence_over_a_short_inventory() {
        let bytes = b"KEX1\x01\0\0\0aKIN1\x02\0\0\0x";
        assert_eq!(
            Catalogue::admit(bytes.len(), 0, |i| bytes[i]),
            Err(Reject::InputLength)
        );
        assert_eq!(
            Catalogue::admit(16385, 0, |_| panic!()),
            Err(Reject::ModuleSize)
        );
    }

    #[test]
    fn only_snapshots_can_use_the_extra_session_space() {
        // The headers, output marker and first program take 37 bytes.
        // Move one byte from the first snapshot into code at the same total size.
        for (input, code) in [(4096usize, 4059usize), (4095, 4060)] {
            let bytes = [
                b"KOUTKIN1".as_slice(),
                &(input as u32).to_le_bytes(),
                &[0; 4096][..input],
                b"KEX1\x01\0\0\0aKIN1\0\x20\0\0",
                &[0; 8192],
                b"KEX1",
                &(code as u32).to_le_bytes(),
                &[0; 4060][..code],
            ]
            .concat();
            assert_eq!(bytes.len(), 16384);
            let files = Catalogue::parse(bytes.len(), |i| bytes[i]);
            if input == 4096 {
                let files = files.unwrap();
                assert_eq!(files.programs()[0].input(), Some(12..4108));
                assert_eq!(files.programs()[1].input(), Some(4125..12317));
                assert_eq!(files.programs()[1].code(), 12325..16384);
            } else {
                assert_eq!(files, Err(Reject::ModuleSize));
            }
        }
    }

    #[test]
    fn only_a_session_prefix_can_grant_output() {
        let bytes = b"KOUTKIN1\x01\0\0\0xKEX1\x01\0\0\0aKEX1\x04\0\0\0KOUT";
        let files = Catalogue::parse(bytes.len(), |i| bytes[i]).unwrap();
        let [first, second] = files.programs() else {
            panic!()
        };
        assert_eq!(first.output().finish().unwrap().bytes(), b"");
        assert!(second.output().finish().is_none());
        assert_eq!(first.input(), Some(12..13));
        assert_eq!(first.code(), 21..22);
        assert_eq!(&bytes[second.code()], b"KOUT");
        assert_eq!(Program::parse(22, |i| bytes[i]), Err(Reject::ProgramFormat));
        for prefix in [b"KOUT".as_slice(), b"KIN1\0\0\0\0"] {
            let bad = [prefix, bytes].concat();
            assert_eq!(
                Catalogue::parse(bad.len(), |i| bad[i]),
                Err(Reject::ProgramFormat)
            );
        }
        for end in 0..22 {
            assert!(Catalogue::parse(end, |i| bytes[..end][i]).is_err());
        }
    }

    #[test]
    fn a_snapshot_belongs_only_to_the_following_command() {
        let bytes = b"KIN1\x04\0\0\0KEX1KEX1\x01\0\0\0aKEX1\x01\0\0\0bKIN1\0\0\0\0KEX1\x01\0\0\0c";
        for end in 0..=bytes.len() {
            let parsed = Catalogue::parse(end, |i| bytes[..end][i]);
            if end != 30 && end != bytes.len() {
                assert!(parsed.is_err(), "accepted {end} bytes");
                continue;
            }
            let files = parsed.unwrap();
            let expected = [
                (Some(8..12), 20..21),
                (None, 29..30),
                (Some(38..38), 46..47),
            ];
            assert!(
                files
                    .programs()
                    .iter()
                    .map(|p| (p.input(), p.code()))
                    .eq(expected[..if end == 30 { 2 } else { 3 }].iter().cloned())
            );
        }
        assert_eq!(
            Program::parse(bytes.len(), |i| bytes[i]),
            Err(Reject::ProgramFormat)
        );
        for bad in [
            b"KIN1\xff\xff\xff\xff".as_slice(),
            b"KIN1\0\0\0\0KIN1\0\0\0\0",
            b"KIN1\x01\0\0\0x",
        ] {
            assert!(Catalogue::parse(bad.len(), |i| bad[i]).is_err());
        }
    }
}

#[test]
fn recovery_binds_a_peer_and_reserves_all_three_roots() {
    for (magic, peak) in [(*b"KPR1", 26), (*b"KPD1", 27)] {
        let mut file =
            *b"KPR1\x01\0\0\0KREC\x03\0\0\0KEX1\x01\0\0\0aKEX1\x01\0\0\0pKEX1\x01\0\0\0b";
        file[..4].copy_from_slice(&magic);
        let admit = |f: &[u8], frames| Project::admit(f.len(), frames, |i| f[i]);
        assert!(admit(&file, peak).is_ok());
        assert_eq!(admit(&file, peak - 1), Err(Reject::AddressSpace));
        for n in 8..file.len() {
            assert!(admit(&file[..n], peak).is_err());
        }
        for invalid in [0u32, 1, 2049, u32::MAX] {
            file[12..16].copy_from_slice(&invalid.to_le_bytes());
            assert!(admit(&file, peak).is_err());
        }
    }
}
