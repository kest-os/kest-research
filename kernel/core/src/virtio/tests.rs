use super::*;
use crate::frames::{Pool, Storage};
use crate::inventory::Extent;

#[test]
fn only_the_dedicated_modern_function_can_be_programmed() {
    // PCI configuration read from the fixture with QEMU's monitor.
    let mut config = [0u32; CONFIG_WORDS];
    config[0] = 0x10421af4;
    config[1] = 0x00100006;
    config[2] = 0x01000001;
    config[13] = 0x84;
    config[16..].copy_from_slice(&[
        0x01100009, 4, 0, 4096, 0x03104009, 4, 4096, 4096, 0x04105009, 4, 8192, 4096, 0x02146009,
        4, 12288, 4096, 4, 0x05147009,
    ]);
    assert_eq!(identify(&config), Ok(()));
    for (word, mask) in [
        (0, 1),
        (0, 1 << 16),
        (1, 1 << 20),
        (2, 1 << 24),
        (3, 1 << 23),
        (13, 4),
    ] {
        let mut wrong = config;
        wrong[word] ^= mask;
        assert_eq!(identify(&wrong), Err(Reject::BlockLayout));
    }
    for word in 16..CONFIG_WORDS {
        for bit in 0..32 {
            let mut wrong = config;
            wrong[word] ^= 1 << bit;
            assert_eq!(identify(&wrong), Err(Reject::BlockLayout));
        }
    }
    assert_eq!(
        identify(&[u32::MAX; CONFIG_WORDS]),
        Err(Reject::BlockMissing)
    );
}

#[test]
fn a_short_disk_or_unsupported_queue_never_gets_a_buffer() {
    let setup = |n, s, o, c| Disk::new(1024).unwrap().setup(n, s, o, c);
    assert_eq!(features(32, 1), Ok(()));
    assert_eq!(setup(1, 8, 0, 2), Ok(()));
    for (low, high, queues, size, notify) in [
        (0, 1, 1, 8, 0),
        (32, 0, 1, 8, 0),
        (32, 1, 2, 8, 0),
        (32, 1, 1, 0, 0),
        (32, 1, 1, 16, 0),
        (32, 1, 1, 8, 1),
    ] {
        assert_eq!(
            features(low, high).and_then(|()| setup(queues, size, notify, 2)),
            Err(Reject::BlockSetup)
        );
    }
    for capacity in [0, 1, 3, u64::MAX] {
        assert_eq!(setup(1, 8, 0, capacity), Err(Reject::BlockCapacity));
    }
}

#[test]
fn one_split_chain_names_only_the_header_sector_and_status_in_its_own_frame() {
    for address in [4096, 0x0fff_f000] {
        let mut expected = [0u8; 4096];
        for (i, (offset, len, flags, next)) in [
            (256u64, 16u32, 1u16, 1u16),
            (512, 512, 3, 2),
            (1024, 1, 2, 0),
        ]
        .into_iter()
        .enumerate()
        {
            let d = &mut expected[i * 16..][..16];
            d[..8].copy_from_slice(&(address + offset).to_le_bytes());
            d[8..12].copy_from_slice(&len.to_le_bytes());
            d[12..14].copy_from_slice(&flags.to_le_bytes());
            d[14..].copy_from_slice(&next.to_le_bytes());
        }
        expected[128] = 1;
        expected[130] = 1;
        expected[264] = 1;
        expected[1024] = 255;
        assert!(
            Disk::new(1024)
                .unwrap()
                .read(512, 64)
                .unwrap()
                .initial(address)
                .flat_map(u64::to_le_bytes)
                .eq(expected)
        );
    }
}

#[test]
fn partial_stale_or_failed_completions_cannot_supply_a_reply() {
    let plan = Disk::new(1024).unwrap().read(512, 64).unwrap();
    let mut frame = [0; 512];
    frame[20] = 1 << 16;
    frame[21] = 513;
    for i in 0..8 {
        frame[64 + i] = i as u64;
    }
    let bytes = plan.completion(|i| frame[i]).unwrap();
    let words: &[[u8; 8]; 8] = bytes.as_chunks().0.try_into().unwrap();
    assert_eq!(words.map(u64::from_le_bytes), [0, 1, 2, 3, 4, 5, 6, 7]);
    for (i, value) in [
        (20, 0),
        (20, 2 << 16),
        (20, (1 << 32) | (1 << 16)),
        (21, 512),
        (21, 514),
        (128, 1),
        (128, 255),
    ] {
        let mut wrong = frame;
        wrong[i] = value;
        assert_eq!(plan.completion(|n| wrong[n]), Err(Reject::BlockCompletion));
    }
}

#[test]
fn an_uncertain_reset_keeps_the_exposed_frame_charged() {
    let mut storage = Storage::new();
    let mut pool = Pool::new(&mut storage, &[Extent { first: 1, end: 17 }]).unwrap();
    for bits in 0..16 {
        let held = pool.allocated();
        let queue = Submitted::new(pool.allocate(|_| {}).unwrap());
        let reset = Reset {
            status: bits & 1,
            enabled: u16::from((bits >> 1) & 1),
            command: 0x400 | u16::from(bits & 4),
            interrupt: bits >> 3,
        };
        let frame = queue.retire(reset);
        if bits == 0 {
            pool.release(frame.unwrap());
        } else {
            assert_eq!(frame.unwrap_err(), Reject::BlockActive);
        }
        assert_eq!(pool.allocated(), held + u32::from(bits != 0));
    }
    let last = Submitted::new(pool.allocate(|_| {}).unwrap());
    assert_eq!(
        last.retire(Reset {
            status: 0,
            enabled: 0,
            command: 0,
            interrupt: 0
        })
        .unwrap_err(),
        Reject::BlockActive
    );
    assert_eq!(pool.free(), 0);
}

#[test]
fn project_reads_cover_only_the_needed_sectors_and_return_only_granted_bytes() {
    for size in [0, 1, 63, 64, 511, 512, 513, 575, 1024, 32767, 32768] {
        let disk = Disk::new(size).unwrap();
        let capacity = ((size as u64).saturating_sub(1) / 512) + 1;
        assert_eq!(disk.sectors(), capacity);
        for n in [0, capacity - 1, capacity, capacity + 1, u64::MAX] {
            assert_eq!(
                disk.setup(1, 8, 0, n),
                if n == capacity {
                    Ok(())
                } else {
                    Err(Reject::BlockCapacity)
                }
            );
        }
        for offset in [
            0,
            1,
            448,
            449,
            490,
            511,
            512,
            513,
            size.saturating_sub(1) as u64,
            size as u64,
            u64::MAX,
        ] {
            let count = (size as u64).saturating_sub(offset).min(64) as u8;
            let plan = disk.read(offset, count);
            if count == 0 {
                assert!(plan.is_err());
                continue;
            }
            assert!(disk.read(offset, count - 1).is_err());
            assert!(disk.read(offset, count + 1).is_err());
            let plan = plan.unwrap();
            let mut page = [0; 4096];
            for (dest, byte) in page
                .iter_mut()
                .zip(plan.initial(4096).flat_map(u64::to_le_bytes))
            {
                *dest = byte;
            }
            let start = offset as usize / 512 * 512;
            let end = (offset as usize + usize::from(count)).next_multiple_of(512);
            let length = end - start;
            assert_eq!(page[264..272], (offset / 512).to_le_bytes());
            assert_eq!(page[24..28], (length as u32).to_le_bytes());
            assert_eq!(page[32..40], (4096 + 512 + length as u64).to_le_bytes());
            let status = 512 + length;
            assert_eq!(page[status], 255);
            page[162] = 1;
            page[168..172].copy_from_slice(&(length as u32 + 1).to_le_bytes());
            page[status] = 0;
            let pattern = |i: usize| (i % 241 + 1) as u8;
            for (i, b) in page[512..status].iter_mut().enumerate() {
                *b = pattern(start + i);
            }
            let complete = |page: &[u8; 4096]| {
                plan.completion(|i| u64::from_le_bytes(page[i * 8..i * 8 + 8].try_into().unwrap()))
            };
            let mut expected = [0; 64];
            for (i, b) in expected[..count as usize].iter_mut().enumerate() {
                *b = pattern(offset as usize + i);
            }
            assert_eq!(complete(&page), Ok(expected));
            for i in [162, 164, 169, status] {
                let mut bad = page;
                bad[i] ^= 1;
                assert_eq!(complete(&bad), Err(Reject::BlockCompletion));
            }
        }
    }
    assert!(Disk::new(32769).is_err());
}
