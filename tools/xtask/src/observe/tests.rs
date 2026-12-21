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

#[test]
fn one_user_interrupt_must_supply_the_result_under_the_prepared_root() {
    let bundle = b"KEX1\x07\0\0\0\xb8\x2a\0\0\0\xcd\x80";
    let trace = concat!(
        "     3: v=20 e=0000 i=0 cpl=0 pc=0000000000000042\nCR3=00001000\n",
        "RAX=0 RSP=4000 RIP=1000 CPL=3 CR3=9000\n",
        "     4: v=80 e=0000 i=1 cpl=3 IP=0033:0000000000001005 pc=0000000000001005\n",
        "RAX=000000000000002a RBX=0000000000000000 RSP=0000000000004000\n",
        "RIP=0000000000001005 RFL=00000002 CPL=3\n",
        "CR0=8001001b CR3=0000000000009000 CR4=00000020\n",
    );
    let check = |log: &str| user_stop(log, 0x9000, bundle, Stop::Exit(42), USER_STACK);
    assert_eq!(
        check(trace).unwrap(),
        EntryFrame {
            error: None,
            rip: 0x1007,
            rflags: 2,
            rsp: USER_STACK,
        }
    );
    // Only EAX crosses the boundary.
    check(&trace.replace("RAX=00000000", "RAX=deadbeef")).unwrap();
    assert!(check("").is_err());
    assert!(check(&trace.repeat(2)).is_err());
    for (from, to) in [
        ("RAX=0 RSP=4000 RIP=1000 CPL=3 CR3=9000", ""),
        ("RAX=0 ", "RAX=2a "),
        ("RSP=4000", "RSP=0"),
        ("RSP=0000000000004000", "RSP=0000000000000000"),
        ("RSP=0000000000004000", ""),
        ("RIP=1000", "RIP=1005"),
        ("CPL=3 CR3=", "CPL=0 CR3="),
        ("CR3=9000", "CR3=1000"),
        ("v=80", "v=81"),
        ("i=1", "i=0"),
        ("cpl=3", "cpl=0"),
        ("02 CPL=3", "02 CPL=0"),
        ("RFL=00000002", ""),
        ("1005", "1004"),
        ("1005", "0000"),
        ("1005", "ffff"),
        ("002a", "002b"),
        ("RAX=0000", "RAX=0 RAX=0000"),
        ("00009000", "00001000"),
        ("CR3=0000000000009000", "CR3=not-a-root"),
        (
            "CR3=0000000000009000",
            "5: v=20 e=0000 i=0 cpl=0\nCR3=0000000000009000",
        ),
    ] {
        assert!(check(&trace.replace(from, to)).is_err(), "accepted {to}");
    }
    assert!(user_stop(trace, 0x9000, bundle, Stop::Exit(0), USER_STACK).is_err());
    assert!(user_stop(trace, 0x9000, bundle, Stop::Exit(42), 0).is_err());
    assert!(user_stop(trace, 0x9000, &bundle[..14], Stop::Exit(42), USER_STACK).is_err());
}

#[test]
fn one_user_exception_must_match_the_faulting_instruction_and_root() {
    let trace = concat!(
        "  0: v=06 e=0000 i=0 cpl=0 pc=4000\nRAX=1 RIP=4000 CPL=0 CR3=1000\n",
        "RAX=0 RSP=4000 RIP=1000 CPL=3 CR3=9000\n",
        "  1: v=06 e=0000 i=0 cpl=3 pc=1001\n",
        "RAX=0 RSP=0 RIP=1001 RFL=00000402 CPL=3 CR3=00009000\n",
    );
    let check = |log: &str| {
        user_stop(
            log,
            0x9000,
            b"KEX1\x03\0\0\0\xfd\x0f\x0b",
            Stop::Fault {
                vector: 6,
                rip: 0x1001,
            },
            0,
        )
    };
    assert_eq!(
        check(trace).unwrap(),
        EntryFrame {
            error: None,
            rip: 0x1001,
            rflags: 0x402,
            rsp: 0,
        }
    );
    // Stack-segment and general-protection faults push a hardware error code.
    let stack_fault = trace
        .replace("v=06 e=0000 i=0 cpl=3", "v=0c e=0000 i=0 cpl=3")
        .replace("RSP=0 ", "RSP=0000800000000000 ");
    assert_eq!(
        user_stop(
            &stack_fault,
            0x9000,
            b"KEX1\x01\0\0\0\x50",
            Stop::Fault {
                vector: 12,
                rip: 0x1001,
            },
            0x0000_8000_0000_0000,
        )
        .unwrap(),
        EntryFrame {
            error: Some(0),
            rip: 0x1001,
            rflags: 0x402,
            rsp: 0x0000_8000_0000_0000,
        }
    );
    assert!(check(&trace.repeat(2)).is_err());
    for (from, to) in [
        ("v=06", "v=0d"),
        ("e=0000", "e=0001"),
        ("i=0", "i=1"),
        ("cpl=3", "cpl=0"),
        ("RSP=0 ", "RSP=4000 "),
        ("1001", "1000"),
        ("pc=1001", "pc=1002"),
        ("RIP=1001", "RIP=1000"),
        ("RFL=00000402 CPL=3", "RFL=00000402 CPL=0"),
        ("CR3=00009000", "CR3=1000"),
        ("CR3=00009000", "2: v=20 i=0 cpl=0\nCR3=9000"),
        ("CR3=9000", "CR3=2000"),
        ("v=06 e=0000 i=0", "v=80 e=0000 i=1"),
    ] {
        assert!(check(&trace.replace(from, to)).is_err(), "accepted {to}");
    }
}

#[test]
fn a_user_page_fault_must_match_the_address_and_kind_of_access() {
    let trace = concat!(
        "RAX=0 RSP=4000 RIP=1000 CPL=3 CR3=9000\n",
        "  1: v=0e e=0006 i=0 cpl=3 pc=1005 CR2=00002ff8\n",
        "RAX=0 RSP=3000 RIP=1005 RFL=00000002 CPL=3 CR2=2ff8 CR3=9000\n",
    );
    let stop = Stop::PageFault {
        rip: 0x1005,
        error: 6,
        address: 0x2ff8,
    };
    let check = |log: &str| {
        user_stop(
            log,
            0x9000,
            b"KEX1\x07\0\0\0\xbc\0\x30\0\0\x6a\x2a",
            stop,
            0x3000,
        )
    };
    assert_eq!(
        check(trace).unwrap(),
        EntryFrame {
            error: Some(6),
            rip: 0x1005,
            rflags: 2,
            rsp: 0x3000,
        }
    );
    for (from, to) in [
        ("v=0e", "v=0d"),
        ("e=0006", "e=0000"),
        ("e=0006", "e=0002"),
        ("e=0006", "e=0004"),
        ("e=0006", "e=0007"),
        ("RSP=3000", "RSP=4000"),
        ("1005", "1007"),
        ("CR2=00002ff8", "CR2=3000"),
        ("CR2=2ff8", "CR2=0"),
        ("2ff8", "2fff"),
        ("CR2=2ff8", ""),
        ("CR2=00002ff8", "CR2=2ff8 CR2=2ff8"),
    ] {
        assert!(check(&trace.replace(from, to)).is_err(), "accepted {to}");
    }
}

const LAYOUT: Layout = Layout {
    constants: IMAGE + SIZE,
    data: IMAGE + 2 * SIZE,
    tail: IMAGE + 3 * SIZE,
    sizes: [SIZE, SIZE, 39 * SIZE],
};

#[test]
fn the_footprint_counts_zero_fill_and_rounds_each_segment_separately() {
    let mut elf = vec![0_u8; 5 * 4096];
    elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    elf[16..20].copy_from_slice(&[2, 0, 62, 0]);
    elf[24..32].copy_from_slice(&IMAGE.to_le_bytes());
    elf[32] = 64;
    elf[54..58].copy_from_slice(&[56, 0, 3, 0]);
    // Two partial pages must stay separate even though their bytes fit in one.
    for (offset, flags, start, saved, size) in [
        (64, 5, 0, 4097, 4097),
        (120, 4, 8192, 17, 17),
        (176, 6, 12288, 8, 155648),
    ] {
        let fields = [
            1 | flags << 32,
            4096 + start,
            IMAGE + start,
            0,
            saved,
            size,
            4096,
        ];
        for (word, value) in elf[offset..].as_chunks_mut::<8>().0.iter_mut().zip(fields) {
            *word = value.to_le_bytes();
        }
    }
    let layout = Layout::read(&elf).unwrap();
    assert_eq!(layout.code_bytes(), 4097);
    let report = layout.footprint("example.elf");
    let rows: Vec<_> = report
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .collect();
    assert_eq!(rows[0], ["example.elf", "bytes", "4", "KiB", "pages"]);
    assert_eq!(
        rows[1..],
        [
            ["code", "4097", "2"],
            ["constants", "17", "1"],
            ["writable", "155648", "38"],
            ["total", "167936", "41"],
        ]
    );
    // A writable segment one page short would put the tail in constants.
    elf[176 + 40..176 + 48].copy_from_slice(&(37 * SIZE).to_le_bytes());
    assert!(Layout::read(&elf).is_err());
}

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

#[test]
fn user_entry_requires_a_user_fetch_and_the_saved_user_stack_pointer() {
    let report = "fatal phase=ready exception vector=14 rip=0000123456789abc error=00000014 cr2=0000123456789abc";
    let address = 0x1234_5678_9abc;
    LAYOUT.fault("user-entry", report, address).unwrap();
    assert!(LAYOUT.fault("user-entry", report, 0).is_err());
    for bad in [
        report.replace("00000014", "00000010"),
        report.replace("00000014", "00000004"),
        report.replace("rip=0000123456789abc", "rip=ffffffff80000000"),
    ] {
        assert!(LAYOUT.fault("user-entry", &bad, address).is_err());
    }
    let expected = EntryFrame {
        error: Some(20),
        rip: address,
        rflags: 2,
        rsp: 0,
    };
    let mut page = [0; PAGE];
    for (i, word) in [20, address, 0x33, 0x10002, 0, 0x2b]
        .into_iter()
        .enumerate()
    {
        page.as_chunks_mut::<8>().0[506 + i] = word.to_le_bytes();
    }
    entry_frame(&page, expected).unwrap();
    // The resume bit does not affect the privilege or the stack switch.
    page.as_chunks_mut::<8>().0[509] = 2_u64.to_le_bytes();
    entry_frame(&page, expected).unwrap();
    for slot in 506..512 {
        let mut bad = page;
        bad[slot * 8] ^= 1;
        assert!(entry_frame(&bad, expected).is_err(), "slot {slot}");
    }
    // Without a hardware error code, the slot below RIP is ignored.
    let no_error = EntryFrame {
        error: None,
        rip: 0x1006,
        rflags: 0x402,
        rsp: 0,
    };
    let mut five = [0; PAGE];
    for (i, word) in [2_u64, 0x1006, 0x33, 0x10402, 0, 0x2b]
        .into_iter()
        .enumerate()
    {
        five.as_chunks_mut::<8>().0[506 + i] = word.to_le_bytes();
    }
    entry_frame(&five, no_error).unwrap();
    for slot in 507..512 {
        let mut bad = five;
        bad[slot * 8] ^= 1;
        assert!(entry_frame(&bad, no_error).is_err(), "slot {slot}");
    }
}

#[test]
fn the_loaded_task_state_selects_the_entry_and_emergency_stacks() {
    // Split the task state across two frames in the middle of RSP0.
    let layout = Layout {
        tail: IMAGE + 4 * SIZE,
        sizes: [SIZE, SIZE, 40 * SIZE],
        ..LAYOUT
    };
    let load = 0x10000;
    let tr = r"TR =0018 ffffffff80002ff8 00000067 00008900 DPL=0 TSS64-avl\r\n";
    let verify = |dump: &str, damage: Option<usize>| {
        let mut data = [0; 2 * PAGE];
        let state = &mut data[PAGE - 8..][..104];
        for (offset, top) in [(4, 41), (36, 29), (44, 35)] {
            state[offset..offset + 8].copy_from_slice(&(IMAGE + top * SIZE).to_le_bytes());
        }
        state[102] = 104;
        if let Some(index) = damage {
            state[index] ^= 1;
        }
        layout.task_state(dump, load, |address| {
            assert!([0x12000, 0x13000].contains(&address));
            let start = (address - 0x12000) as usize;
            Ok(data[start..start + PAGE].try_into().unwrap())
        })
    };
    verify(tr, None).unwrap();
    verify(&tr.replace("TR =", "TR="), None).unwrap();
    for byte in 0..104 {
        assert!(verify(tr, Some(byte)).is_err(), "task state byte {byte}");
    }
    for bad in [
        String::new(),
        tr.repeat(2),
        tr.replace("TR =", "XTR ="),
        tr.replace("0018", "0008"),
        tr.replace("00000067", "00000066"),
        tr.replace("ffffffff80002ff8", "invalid"),
        tr.replace("2ff8", "1ff8"), // constants
        tr.replace("2ff8", "3ff8"), // overlaps the tail
        tr.replace("ffffffff80002ff8", "fffffffffffffff8"),
    ] {
        assert!(verify(&bad, None).is_err(), "accepted {bad}");
    }
}

/// The tables occupy frames one through seven, the bundle frame eight,
/// and the image begins at frame sixteen. Its window table is frame twenty.
fn memory(frame: u64, bundle: &[u8]) -> Page {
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
            for i in (2..5)
                .chain(6..22)
                .chain(24..28)
                .chain(30..34)
                .chain(36..40)
            {
                put(i, 0x8000_0000_0001_0063 + i as u64 * SIZE);
            }
        }
        8 => page[..bundle.len()].copy_from_slice(bundle),
        9 | 20 => (),
        _ => panic!("unexpected physical read of frame {frame}"),
    }
    page
}

#[test]
fn a_single_wrong_entry_or_dirty_byte_fails_the_observation() {
    let verify = |reused, frame, offset, bit| {
        let mut read = |address| {
            let mut page = memory(address / SIZE, &[42]);
            if address == frame * SIZE {
                page[offset] ^= bit;
            }
            Ok(page)
        };
        let kernel = LAYOUT.memory(SIZE, &[42], &mut read)?;
        let mut usable = [true; 64];
        usable[15] = false;
        kernel.inspect(Inspection::ReusedFrame(reused), &[42], &usable, read)
    };
    verify(9, 0, 0, 0).unwrap();
    for (frame, offset, bit) in [
        (1, 0, 1),            // second root entry
        (2, 508 * 8, 2),      // read-only upper level
        (7, 0, 2),            // writable code
        (7, 8 + 7, 128),      // executable constants
        (7, 5 * 8, 1),        // mapped guard
        (7, 34 * 8, 1),       // guard above the NMI stack
        (7, 35 * 8, 1),       // guard below the entry stack
        (7, 36 * 8, 4),       // user-accessible entry stack
        (7, 39 * 8 + 7, 128), // executable entry stack
        (7, 40 * 8, 1),       // guard above the entry stack
        (7, 41 * 8, 1),       // extra page
        (20, 0, 1),           // occupied window
        (8, 0, 1),            // bundle
        (8, PAGE - 1, 1),     // bundle padding
        (9, PAGE - 1, 1),     // reused frame
    ] {
        assert!(
            verify(9, frame, offset, bit).is_err(),
            "frame {frame}, byte {offset}"
        );
    }
    for reused in [0, 1, 8, 15, 16, 20, RAM / SIZE, u64::MAX] {
        assert!(verify(reused, 0, 0, 0).is_err());
    }
}

#[test]
fn every_boot_claimed_frame_must_come_from_usable_ram() {
    let mut usable = [false; 64];
    usable[1..=8].fill(true);
    let check = |usable: &[bool]| {
        let mut read = |address| Ok(memory(address / SIZE, &[42]));
        let kernel = LAYOUT.memory(SIZE, &[42], &mut read)?;
        kernel.inspect(Inspection::Kernel, &[42], usable, read)
    };
    // Only the seven tables and the bundle copy need to be in usable RAM;
    // the image frames (including the window table at frame 20) stay reserved.
    check(&usable).unwrap();
    for claimed in 1..=8 {
        let mut restricted = usable;
        restricted[claimed] = false;
        let error = check(&restricted).unwrap_err().to_string();
        assert!(
            error.contains("not in usable RAM"),
            "frame {claimed}: {error}"
        );
    }
}

#[test]
fn counts_come_from_the_loader_entries_and_the_linked_image() {
    // Put the pointer array across a page boundary. Only the first two
    // usable entries touch. The gap and loader memory both split runs.
    const BASE: u64 = 0xffff_8000_0000_0000;
    let counts = |pointer, length| {
        let mut bytes = vec![0; 4 * PAGE];
        let mut put = |offset: usize, words: &[u64]| {
            for (slot, word) in bytes[offset..].as_chunks_mut::<8>().0.iter_mut().zip(words) {
                slot.copy_from_slice(&word.to_le_bytes());
            }
        };
        put(168, &[BASE + SIZE]);
        put(216, &[BASE + SIZE + 24]);
        put(PAGE, &[0, 6, BASE + 2 * SIZE - 8, 0, BASE]);
        let entries = [
            [0, length, 0],
            [2 * SIZE, SIZE, 0],
            [3 * SIZE, 2 * SIZE, 5],
            [5 * SIZE, SIZE, 0],
            [6 * SIZE, SIZE, 1],
            [7 * SIZE, SIZE, 0],
        ];
        for (i, entry) in entries.iter().enumerate() {
            let offset = 3 * PAGE + 24 * i;
            put(2 * PAGE - 8 + 8 * i, &[BASE + offset as u64]);
            put(offset, entry);
        }
        put(2 * PAGE - 8, &[pointer]);
        LAYOUT.counts(0, 1, |address| {
            let start = address as usize;
            Ok(bytes[start..start + PAGE].try_into().unwrap())
        })
    };
    let (totals, usable) = counts(BASE + 0x3000, 2 * SIZE).unwrap();
    assert_eq!(
        usable[..8],
        [false, true, true, false, false, true, false, true]
    );
    // 41 image frames, the module, two loader frames and frame zero.
    assert_eq!(
        totals,
        Counts {
            managed: 4,
            reserved: 45,
            extents: 3
        }
    );
    for bad in [0, BASE + 1, BASE + RAM, u64::MAX] {
        assert!(counts(bad, SIZE).is_err());
    }
    for bad in [1, 3 * SIZE, u64::MAX] {
        assert!(counts(BASE + 0x3000, bad).is_err());
    }
}

// The program's six frames deliberately appear out of allocation order.
const PROGRAM: &[u8] = b"KEX1\x03\0\0\0\xb0\x2a\xc3";
const ROOT: u64 = 0xb000;

fn inspect_program(root: u64, change: impl Fn(u64, &mut Page)) -> Result<()> {
    inspect_stack(root, &[], change)
}

fn inspect_stack(root: u64, stack: &'static [u8], change: impl Fn(u64, &mut Page)) -> Result<()> {
    let kernel = LAYOUT.memory(SIZE, PROGRAM, |address| Ok(memory(address / SIZE, PROGRAM)))?;
    let mut usable = [true; 64];
    usable[15] = false;
    let mut seen = BTreeSet::new();
    let inspection = Inspection::Program {
        root,
        stack,
        frame: None,
    };
    kernel.inspect(inspection, PROGRAM, &usable, |address| {
        assert!(
            seen.insert(address),
            "followed a duplicate frame at {address:#x}"
        );
        let mut page = [0; PAGE];
        let mut put = |slot: usize, entry: u64| {
            page[slot * 8..slot * 8 + 8].copy_from_slice(&entry.to_le_bytes());
        };
        match address {
            ROOT => {
                put(0, 0xe027);
                put(511, 0x2023);
            }
            0xe000 => put(0, 0x9027),
            0x9000 => put(0, 0xc027),
            0xc000 => {
                put(1, 0xd025);
                put(3, 0x8000_0000_0000_a067);
            }
            0xd000 => page[..3].copy_from_slice(&[0xb0, 42, 0xc3]),
            0xa000 => (),
            _ => panic!("unexpected program read at {address:#x}"),
        }
        change(address, &mut page);
        Ok(page)
    })?;
    Ok(())
}

#[test]
fn a_prepared_program_has_exactly_two_user_pages_and_one_kernel_link() {
    inspect_program(ROOT, |_, _| {}).unwrap();
    for (frame, slot, mask) in [
        (ROOT, 0, 4),             // missing user access
        (ROOT, 511, 4),           // exposed kernel
        (ROOT, 511, 0x1000),      // different kernel tables
        (0xe000, 0, 2),           // read-only parent
        (0x9000, 0, 0x80),        // large page
        (0xc000, 1, 2),           // writable code
        (0xc000, 1, 1_u64 << 63), // non-executable code
        (0xc000, 3, 1_u64 << 63), // executable stack
        (0xc000, 3, 2),           // read-only stack
        (0xc000, 3, 1),           // missing stack
        (0xc000, 0, 0xd025),      // page zero
        (0xc000, 2, 0xd025),      // guard
        (0xc000, 4, 0xd025),      // above the stack
        (0xc000, 511, 0xd025),    // final slot
        (0x9000, 1, 0xc027),      // extra directory entry
        (0xe000, 511, 0x9027),    // extra table
        (ROOT, 1, 0xe027),        // extra root entry
    ] {
        let result = inspect_program(ROOT, |address, page| {
            if address == frame {
                let word = &mut page.as_chunks_mut::<8>().0[slot];
                *word = (u64::from_le_bytes(*word) ^ mask).to_le_bytes();
            }
        });
        assert!(
            result.is_err(),
            "frame {frame:#x}, slot {slot}, mask {mask:#x}"
        );
    }
}

#[test]
fn program_reads_stay_in_distinct_usable_frames_outside_the_kernel() {
    for root in [0, 1, SIZE, 8 * SIZE, 0xf000, 0x10000, RAM, u64::MAX] {
        assert!(inspect_program(root, |_, _| {}).is_err(), "root {root:#x}");
    }
    for frame in [0, 0x1000, 0x8000, 0xd000, 0xf000, 0x14000, RAM, 1 << 55] {
        let result = inspect_program(ROOT, |address, page| {
            if address == 0xc000 {
                let entry = frame | 0x8000_0000_0000_0067;
                page[24..32].copy_from_slice(&entry.to_le_bytes());
            }
        });
        assert!(result.is_err(), "stack {frame:#x}");
    }
}

#[test]
fn a_second_root_cannot_reuse_any_of_the_first_programs_frames() {
    let roots = [0x40000, 0x50000];
    let inspect = |alias: Option<u64>| {
        let kernel = LAYOUT.memory(SIZE, PROGRAM, |address| Ok(memory(address / SIZE, PROGRAM)))?;
        let inspection = Inspection::Residents {
            roots,
            pair: Pair::Exits { reverse: false },
            frame: None,
        };
        let mut seen = BTreeSet::new();
        kernel.inspect(inspection, PROGRAM, &[true; 96], |address| {
            assert!(seen.insert(address), "read a shared frame twice");
            let base = address & !0xffff;
            let value = if base == roots[0] { 17 } else { 29 };
            let mut page = [0; PAGE];
            let mut put = |slot: usize, offset: u64, flags: u64| {
                let shared = base == roots[1] && alias == Some(offset);
                let frame = if shared { roots[0] } else { base } + offset;
                page.as_chunks_mut::<8>().0[slot] = (frame | flags).to_le_bytes();
            };
            match address - base {
                0 => {
                    put(0, 0x1000, 0x27);
                    page.as_chunks_mut::<8>().0[511] = 0x2023u64.to_le_bytes();
                }
                0x1000 => put(0, 0x2000, 0x27),
                0x2000 => put(0, 0x3000, 0x27),
                0x3000 => {
                    put(1, 0x4000, 0x25);
                    put(3, 0x5000, 0x8000_0000_0000_0067);
                }
                0x4000 => page[..10].copy_from_slice(&resident_program(value)[8..]),
                0x5000 => page[0] = value,
                _ => panic!("unexpected read at {address:#x}"),
            }
            Ok(page)
        })
    };
    inspect(None).unwrap();
    for offset in [0x1000, 0x2000, 0x3000, 0x4000, 0x5000] {
        let error = inspect(Some(offset)).unwrap_err();
        assert!(
            error.to_string().contains("invalid or shared frame"),
            "{error}"
        );
    }
}

#[test]
fn the_stack_must_contain_exactly_the_value_the_program_pushed() {
    let check = |change: Option<usize>| {
        inspect_stack(ROOT, &[42], |address, page| {
            if address == 0xa000 {
                page[0] = 42;
                if let Some(i) = change {
                    page[i] ^= 1;
                }
            }
        })
    };
    check(None).unwrap();
    for byte in [0, 1, 7, 8, PAGE - 1] {
        assert!(check(Some(byte)).is_err(), "byte {byte}");
    }
    assert!(inspect_stack(ROOT, &[42], |_, _| {}).is_err());
}

#[test]
fn the_program_matches_the_payload_with_zero_padding_and_a_clean_stack() {
    for frame in [0xd000, 0xa000] {
        for byte in [0, 2, 3, PAGE - 1] {
            let result = inspect_program(ROOT, |address, page| {
                if address == frame {
                    page[byte] ^= 1;
                }
            });
            assert!(result.is_err(), "frame {frame:#x}, byte {byte}");
        }
    }
}

#[test]
fn the_timer_must_interrupt_the_loop_in_user_mode() {
    let trace = concat!(
        "RAX=0 RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\n",
        "Servicing hardware INT=0x20\n",
        "    1: v=20 e=0000 i=0 cpl=3 pc=1006\n",
        "RAX=0 RSP=0 RIP=1006 RFL=602 CPL=3 CR3=9000\n",
    );
    let bundle = b"KEX1\x08\0\0\0\xbc\0\0\0\0\xfd\xeb\xfe";
    let check = |log: &str, file: &[u8]| user_stop(log, 0x9000, file, Stop::Deadline, 0);
    assert_eq!(
        check(trace, bundle).unwrap(),
        EntryFrame {
            error: None,
            rip: 0x1006,
            rflags: 0x602,
            rsp: 0,
        }
    );
    for (from, to) in [
        ("1006", "1005"),
        ("1006", "1000"),
        ("1006", "ffff"),
        ("RFL=202", "RFL=002"),
        ("RFL=602", "RFL=402"),
        ("RFL=602", "RFL=202"),
        ("RSP=0", "RSP=4000"),
        ("v=20", "v=21"),
        ("i=0", "i=1"),
        ("cpl=3", "cpl=0"),
        ("602 CPL=3", "602 CPL=0"),
        ("602 CPL=3 CR3=9000", "602 CPL=3 CR3=1000"),
        ("Servicing hardware INT=0x20", ""),
    ] {
        assert!(
            check(&trace.replace(from, to), bundle).is_err(),
            "accepted {from} -> {to}"
        );
    }
    let mut wrong = *bundle;
    wrong[15] = 0xff;
    assert!(check(trace, &wrong).is_err());
    assert!(check(trace, &bundle[..15]).is_err());
    assert!(check(&trace.repeat(2), bundle).is_err());
}

#[test]
fn recovery_needs_the_timer_and_a_fresh_user_entry_before_exit() {
    let timer = concat!(
        "RAX=0 RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\n",
        "Servicing hardware INT=0x20\n",
        "    1: v=20 e=0000 i=0 cpl=3 pc=1006\n",
        "RAX=0 RSP=0 RIP=1006 RFL=602 CPL=3 CR3=9000\n",
    );
    let entry = "RAX=0 RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=a000\n";
    let exit = concat!(
        "    2: v=80 e=0000 i=1 cpl=3 pc=1005\n",
        "RAX=2a RSP=4000 RIP=1005 RFL=202 CPL=3 CR3=a000\n",
    );
    let example = b"KEX1\x07\0\0\0\xb8\x2a\0\0\0\xcd\x80";
    let check = |log: &str| recovery(log, 0x9000, 0xa000, example);
    let trace = format!("{timer}{entry}{exit}");
    assert_eq!(check(&trace).unwrap().rip, 0x1007);
    for bad in [
        format!("{entry}{exit}"),
        format!("{timer}{exit}"),
        format!("{entry}{exit}{timer}"),
        format!("{timer}{trace}"),
        format!("{trace}{entry}{exit}"),
        trace.replace("2a ", "29 "),
        trace.replace("9000", "a000"),
        trace.replace("a000", "9000"),
        trace.replace("Servicing hardware INT=0x20", ""),
    ] {
        assert!(check(&bad).is_err(), "accepted {bad}");
    }
    recovery(&trace.replace("a000", "9000"), 0x9000, 0x9000, example).unwrap();
}

#[test]
fn only_a_stopped_entry_block_can_repeat_before_a_request() {
    let entry = concat!(
        "\nTrace 0: 0xabc [00000000/0000000000001000/0000cab3/ff020000] ",
        "\nRAX=0 RBX=0 RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\nEFER=d00",
    );
    let stop = "\nStopped execution of TB chain before 0xabc [0000000000001000] ";
    let event = "\n  1: v=82 e=0000 i=1 cpl=3 pc=1005\nRAX=0 RIP=1005 CPL=3 CR3=9000";
    let check = |run: &str| -> Result<()> {
        // Keep the trace header with its dump even after a previous turn.
        let log = format!("{entry}{event}{run}{event}");
        let mut trace = log.as_str();
        for _ in 0..2 {
            let turn = next_turn(&mut trace, 0x9000, 0x82)?;
            fresh_entry(&turn.entry, 0x9000, true)?;
        }
        assert!(trace.is_empty());
        Ok(())
    };
    check(entry).unwrap();
    let retry = format!("{entry}{stop}{entry}");
    check(&retry).unwrap();
    check(&format!("{entry}{stop}{entry}{stop}{entry}")).unwrap();
    let progress = entry.replace("RIP=1000", "RIP=1003");
    for bad in [
        format!("{entry}{entry}"),
        format!("{entry}{retry}"),
        format!("{entry}{stop}{entry}{entry}"),
        format!("{entry}{progress}{stop}{entry}"),
        format!("{entry}{stop}"),
        format!("{entry}{stop}{progress}"),
        retry.replace("abc", "unknown"),
        retry.replace("1000/", "1003/"),
        retry.replace("\nEFER=d00", ""),
        retry.replace("EFER=d00", "EFER=invalid"),
        format!("{entry}{}{entry}", stop.replace("abc", "def")),
        format!("{entry}{}{entry}", stop.replace("1000", "1003")),
        format!("{}{stop}{entry}", entry.replace("abc", "def")),
        format!("{}{stop}{entry}", entry.replace("CPL=3", "CPL=0")),
        format!("{}{stop}{entry}", entry.replace("RAX=", "RBX=")),
        format!("{entry}{stop}{}", entry.replace("abc", "def")),
        format!("{entry}{stop}{}", entry.replace("RBX=0", "RBX=1")),
        format!("{entry}{stop}{}", entry.replace("CR3=9000", "CR3=f000")),
        format!("{entry}{stop}\nServicing hardware INT=0x20{entry}"),
    ] {
        assert!(check(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn each_turn_resumes_the_state_from_its_own_timer() {
    let dump = |root: u64, ip, sp, flags, stride, count, fs, gs| {
        let [
            rbx,
            rcx,
            rdx,
            rsi,
            rdi,
            rbp,
            r8,
            r9,
            r10,
            r11,
            r13,
            r14,
            r15,
        ] = std::array::from_fn(|i| match stride {
            0 => 0,
            17 => 0xffff_ffff_ffff_ffa1 + i as u64,
            29 => 0xffff_ffff_ffff_ffb1 + i as u64,
            _ => unreachable!(),
        });
        format!(
            "\nRAX={stride:x} RBX={rbx:x} RCX={rcx:x} RDX={rdx:x}\n\
             RSI={rsi:x} RDI={rdi:x} RBP={rbp:x} RSP={sp:x}\n\
             R8 ={r8:x} R9 ={r9:x} R10={r10:x} R11={r11:x}\n\
             R12={count:x} R13={r13:x} R14={r14:x} R15={r15:x}\n\
             RIP={ip:x} RFL={flags:x} CPL=3 CR3={root:x}\n\
             CS =0033 SS =002b DS =002b ES =002b FS ={fs:04x} GS ={gs:04x}\n"
        )
    };
    let a = |n| dump(0x9000, 0x103b, 0x3000, 0x602, 17, 17 * n, 0, 43);
    let b = |n| dump(0xf000, 0x1039, 0x3008, 0x203, 29, 29 * n, 43, 0);
    let fresh = |root| dump(root, 0x1000, 0x4000, 0x202, 0, 0, 43, 43);
    let turn = |entry: &str, ip, end: &str| {
        format!("{entry}Servicing hardware INT=0x20\n  1: v=20 e=0000 i=0 cpl=3 pc={ip:x}{end}")
    };
    let first = turn(&fresh(0x9000), 0x103b, &a(3));
    let second = turn(&fresh(0xf000), 0x1039, &b(5));
    let third = turn(&a(3).replace("RFL=602", "RFL=10602"), 0x103b, &a(4));
    let fourth = turn(&b(5), 0x1039, &b(9));
    let check = |log: &str| switching(log, [0x9000, 0xf000]);
    let log = format!("{first}{second}{third}{fourth}");
    assert_eq!(check(&log).unwrap().rip, 0x1039);
    for broken in [
        turn(&fresh(0x9000), 0x103b, &a(4)),
        turn(&format!("{}{}", a(3), fresh(0x9000)), 0x103b, &a(4)),
        turn(&a(2), 0x103b, &a(4)),
        format!("{third} 2: v=20 e=0000 i=0 cpl=3 pc=103b\n"),
        turn(&b(5), 0x103b, &a(4)),
        turn(&a(3), 0x103b, &a(3)),
        third.replace("RFL=10602", "RFL=10202"),
        third.replace("RSP=3000", "RSP=3008"),
        third.replace("FS =0000", "FS =002b"),
        third.replacen("R9 =ffffffffffffffa8", "R9 =0", 1),
        third.replacen("RBX=ffffffffffffffa1", "RBX=ffffffa1", 1),
        third.replacen("R13=ffffffffffffffab", "R13=ffffffffffffffac", 1),
        third.replacen("R15=ffffffffffffffad", "R15=ffffffffffffffbd", 1),
        third.replace("pc=103b", "pc=1000"),
        third.replace("i=0", "i=1"),
        third.replace("Servicing hardware INT=0x20", ""),
        format!("{third}{third}"),
        String::new(),
    ] {
        assert!(
            check(&format!("{first}{second}{broken}{fourth}")).is_err(),
            "{broken}"
        );
    }
}

#[test]
fn the_survivor_must_resume_its_partial_sum_after_the_peer_stops() {
    let pause = concat!(
        "\nRAX=0 RCX=0 RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\n",
        "Servicing hardware INT=0x20\n  1: v=20 e=0 i=0 cpl=3 pc=100c\n",
        "RAX=1bd39d4 RCX=bf50c RSP=3000 RIP=100c RFL=206 CPL=3 CR3=9000\n",
    );
    let peer = "\nRAX=0 RCX=0 RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=f000\n";
    let fault = "  2: v=06 e=0 i=0 cpl=3 pc=1006\n";
    let timer = "Servicing hardware INT=0x20\n  2: v=20 e=0 i=0 cpl=3 pc=1006\n";
    let stopped = "RAX=0 RCX=0 RSP=0 RIP=1006 RFL=602 CPL=3 CR3=f000\n";
    let finish = concat!(
        "\nRAX=1bd39d4 RCX=bf50c RSP=3000 RIP=100c RFL=10206 CPL=3 CR3=9000\n",
        "  3: v=80 e=0 i=1 cpl=3 pc=1011\n",
        "RAX=2887fa0 RCX=0 RSP=3000 RIP=1011 RFL=216 CPL=3 CR3=9000\n",
    );
    for (event, expected, other) in [
        (fault, Peer::Fault, Peer::Loop),
        (timer, Peer::Loop, Peer::Fault),
    ] {
        let check = |trace: &str| survival(trace, [0x9000, 0xf000], expected);
        let start = format!("{pause}{peer}{event}{stopped}");
        let log = format!("{start}{finish}");
        assert_eq!(
            check(&log).unwrap(),
            EntryFrame {
                rip: 0x1013,
                rsp: 0x3000,
                rflags: 0x216,
                error: None,
            }
        );
        assert!(survival(&log, [0x9000, 0xf000], other).is_err());
        // Between ADD and LOOP the sum includes one more addend than
        // the number of completed decrements would suggest.
        let at_loop = log.replace("100c", "100f").replace("bf50c", "bf50d");
        check(&at_loop).unwrap();
        for bad in [
            log.replace("1bd39d4", "1bd39d5"),
            log.replace("bf50c", "2625a0"),
            log.replace("2887fa0", "2a"),
            log.replace("206 CPL=3", "606 CPL=3"),
            log.replace("RFL=602", "RFL=202"),
            log.replace("f000", "9000"),
            log.replace("pc=1006", "pc=1005"),
            log.replace("Servicing hardware INT=0x20", ""),
            format!("{start}{peer}{timer}{stopped}{finish}"),
            format!("{start}{}", finish.replace("RIP=100c", "RIP=1000")),
            format!("{start}{}", finish.replace("1bd39d4", "0")),
            format!("{start}{}", finish.replace("bf50c", "bf50d")),
            format!("{start}{}", finish.replace("10206", "10202")),
            format!("{start}{}", finish.replace("3000", "3008")),
            format!("{start}{}", finish.replace("9000", "f000")),
        ] {
            assert!(check(&bad).is_err(), "{bad}");
        }
    }
}

#[test]
fn supplied_code_can_use_the_stack_and_request_a_denied_operation_before_exit() {
    let file = b"KEX1\x04\0\0\0\xcd\x81\xcd\x80";
    let trace = concat!(
        "  0: v=81 e=0000 i=1 cpl=3 pc=1000\nRIP=1000 RSP=3ff8 CPL=3 CR3=9000\n",
        "  1: v=80 e=0000 i=1 cpl=3 pc=1002\n",
        "RAX=ffffffff00000001 RSP=3ff8 RIP=1002 RFL=202 CPL=3 CR3=9000\n",
    );
    let check = |log: &str| supplied_stop(log, 0x9000, file);
    let (stop, frame) = check(trace).unwrap();
    assert!(matches!(stop, Stop::Exit(1)));
    assert_eq!((frame.rip, frame.rsp), (0x1004, 0x3ff8));
    for (from, to) in [
        ("v=80", "v=82"),
        ("v=80", "v=02"),
        ("pc=1002", "pc=1000"),
        ("CR3=9000", "CR3=1000"),
        ("i=1", "i=0"),
        ("CPL=3", "CPL=0"),
        ("RAX=", "RBX="),
    ] {
        assert!(check(&trace.replace(from, to)).is_err(), "accepted {to}");
    }
    assert!(check("").is_err());
    assert!(check(&trace.repeat(2)).is_err());
    assert!(supplied_stop(trace, 0x9000, &file[..11]).is_err());
}

#[test]
fn a_supplied_program_can_time_out_anywhere_or_fault_with_an_error_code() {
    let file = b"KEX1\x02\0\0\0\xeb\xfe";
    let trace = concat!(
        "Servicing hardware INT=0x20\n  1: v=20 e=0000 i=0 cpl=3 pc=1000\n",
        "RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\n",
    );
    let check = |log: &str| supplied_stop(log, 0x9000, file);
    assert!(matches!(check(trace), Ok((Stop::Deadline, _))));
    assert!(check(trace.lines().nth(1).unwrap()).is_err());
    assert!(check(&trace.replace("hardware", "software")).is_err());
    let fault = concat!(
        "  1: v=0e e=0004 i=0 cpl=3 pc=1000 CR2=1234\n",
        "RSP=0 RIP=1000 RFL=202 CPL=3 CR3=9000 CR2=1234\n",
    );
    let (stop, frame) = check(fault).unwrap();
    assert!(matches!(
        stop,
        Stop::PageFault {
            address: 0x1234,
            error: 4,
            ..
        }
    ));
    assert_eq!(frame.error, Some(4));
    assert!(check(&fault.replacen("CR2=1234", "CR2=1235", 1)).is_err());
}

#[test]
fn a_software_attempt_at_the_timer_gate_can_fault_but_cannot_expire_the_turn() {
    let file = b"KEX1\x02\0\0\0\xcd\x20";
    let trace = concat!(
        "  1: v=20 e=0000 i=1 cpl=3 pc=1000\nRSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\n",
        "  2: v=0d e=0102 i=0 cpl=3 pc=1000\nRSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\n",
    );
    let (stop, frame) = supplied_stop(trace, 0x9000, file).unwrap();
    assert!(matches!(stop, Stop::Fault { vector: 13, .. }));
    assert_eq!(frame.error, Some(0x102));
    assert!(supplied_stop(&trace[..trace.find("  2:").unwrap()], 0x9000, file).is_err());
}

#[test]
fn a_supplied_exit_saves_the_address_past_the_whole_instruction() {
    let trace = concat!(
        "  0: v=80 e=0000 i=1 cpl=3 pc=1000\n",
        "RAX=1 RSP=4000 RIP=1000 RFL=202 CPL=3 CR3=9000\n",
    );
    let check = |code| supplied_stop(trace, 0x9000, code);
    let (_, frame) = check(b"KEX1\x03\0\0\0\x66\xcd\x80").unwrap();
    assert_eq!(frame.rip, 0x1003);
    assert!(check(b"KEX1\x03\0\0\0\x90\xcd\x80").is_err());
}

#[test]
fn every_bundle_page_has_its_own_read_only_frame_and_exact_bytes() {
    let data: Vec<_> = (0..3 * PAGE + 1).map(|i| (i % 251) as u8).collect();
    let check = |frame, offset, bit| {
        LAYOUT.memory(SIZE, &data, |address| {
            let number = address / SIZE;
            let mut page = match number {
                6 => {
                    let mut table = [0; PAGE];
                    for (i, n) in [11, 8, 10, 9].into_iter().enumerate() {
                        table[i * 8..i * 8 + 8]
                            .copy_from_slice(&(0x8000_0000_0000_0021u64 + n * SIZE).to_le_bytes());
                    }
                    table
                }
                8..=11 => {
                    let index = [1, 3, 2, 0][number as usize - 8];
                    let chunk = data.chunks(PAGE).nth(index).unwrap();
                    let mut page = [0; PAGE];
                    page[..chunk.len()].copy_from_slice(chunk);
                    page
                }
                _ => memory(number, &[]),
            };
            if number == frame {
                page[offset] ^= bit;
            }
            Ok(page)
        })
    };
    check(0, 0, 0).unwrap();
    for page in 0..4 {
        assert!(check(6, 8 * page, 2).is_err());
        assert!(check(8 + page as u64, 0, 1).is_err());
    }
    assert!(check(6, 32, 1).is_err());
    assert!(check(9, PAGE - 1, 1).is_err());
}
