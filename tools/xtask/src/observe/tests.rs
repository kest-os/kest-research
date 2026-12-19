use super::*;

#[test]
fn register_names_must_be_exact_and_unique() {
    let reply = r#"{"return": "CPU#0\r\nCR0=80010011 CR3=00001000\r\nHLT=1\r\n"}"#;
    assert_eq!(register(reply, "CR0").unwrap(), 0x8001_0011);
    assert_eq!(register(reply, "CR3").unwrap(), SIZE);
    assert_eq!(register(reply, "HLT").unwrap(), 1);
    for bad in ["XCR3=123", "CR3=xyz", "CR3=1 CR3=2", "CR3=1?", "CR3="] {
        assert!(register(bad, "CR3").is_err());
    }
}

const LAYOUT: Layout = Layout {
    constants: IMAGE + SIZE,
    data: IMAGE + 2 * SIZE,
    tail: IMAGE + 3 * SIZE,
};

#[test]
fn a_protection_fault_must_match_the_register_and_the_elf_segment() {
    let report = "fatal phase=ready exception vector=14 rip=ffffffff800000a0 error=00000003 cr2=ffffffff80000000";
    LAYOUT.fault("write-to-code", report, IMAGE).unwrap();
    assert!(LAYOUT.fault("write-to-constants", report, IMAGE).is_err());
    assert!(LAYOUT.fault("write-to-code", report, IMAGE + 1).is_err());
    for bad in [
        report.replace("00000003", "00000000"),
        report.replace("vector=14", "vector=6"),
        report.replace("ffffffff80000000", "00000080ffffffff"),
    ] {
        assert!(LAYOUT.fault("write-to-code", &bad, IMAGE).is_err());
    }
}

/// The tables occupy frames one through seven, the bundle frame eight,
/// and the image begins at frame sixteen. Its window table is frame twenty.
fn memory(frame: u64) -> Page {
    let mut page = [0; PAGE];
    let mut put = |slot: usize, entry: u64| {
        page[slot * 8..slot * 8 + 8].copy_from_slice(&entry.to_le_bytes());
    };
    match frame {
        1 => put(511, 0x2023),
        2 => {
            put(508, 0x3023);
            put(509, 0x4023);
            put(510, 0x5023);
        }
        3 => put(0, 0x14023),
        4 => put(0, 0x6023),
        5 => put(0, 0x7023),
        6 => put(0, 0x8000_0000_0000_8021),
        7 => {
            put(0, 0x10021);
            put(1, 0x8000_0000_0001_1021);
            for i in (2..5).chain(6..22).chain(24..28).chain(30..34) {
                put(i, 0x8000_0000_0001_0063 + i as u64 * SIZE);
            }
        }
        8 => page[0] = 42,
        9 | 20 => (),
        _ => panic!("unexpected physical read of frame {frame}"),
    }
    page
}

#[test]
fn a_single_wrong_entry_or_dirty_byte_fails_the_observation() {
    let verify = |frame, offset, bit| {
        LAYOUT.memory(SIZE, &[42], Some(9), |address| {
            let mut page = memory(address / SIZE);
            if address == frame * SIZE {
                page[offset] ^= bit;
            }
            Ok(page)
        })
    };
    verify(0, 0, 0).unwrap();
    for (frame, offset, bit) in [
        (1, 0, 1),        // second root entry
        (2, 508 * 8, 2),  // read-only upper level
        (7, 0, 2),        // writable code
        (7, 8 + 7, 128),  // executable constants
        (7, 5 * 8, 1),    // mapped guard
        (7, 34 * 8, 1),   // last guard
        (7, 35 * 8, 1),   // extra page
        (20, 0, 1),       // occupied window
        (8, 0, 1),        // bundle
        (8, PAGE - 1, 1), // bundle padding
        (9, PAGE - 1, 1), // reused frame
    ] {
        assert!(
            verify(frame, offset, bit).is_err(),
            "frame {frame}, byte {offset}"
        );
    }
    for reused in [0, 1, 8, 16, 20, RAM / SIZE, u64::MAX] {
        assert!(
            LAYOUT
                .memory(SIZE, &[42], Some(reused), |pa| Ok(memory(pa / SIZE)))
                .is_err()
        );
    }
}
