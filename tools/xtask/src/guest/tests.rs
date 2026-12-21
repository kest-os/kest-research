//! The verdicts must hold against output that is truncated, padded, out of
//! order or subtly wrong, because a wrong kernel produces exactly that.

use super::*;
use std::path::PathBuf;

const BUNDLE: &[u8] = b"123456789";
const BUILD: &str = "0123456789abcdef";
const PREPARED: &str = "prepared root=00000000000ab000";
const EXIT: &str = "exit value=42";
const RECLAIMED: &str = "reclaimed frames=6 available=53008";
const BOOT: [&str; 3] = [
    "boot",
    "bundle bytes=9 crc32=cbf43926",
    "memory managed=53016 allocated=8 reserved=10931 extents=10",
];
const COUNTS: Counts = Counts {
    managed: 53016,
    reserved: 10931,
    extents: 10,
};
const ANNOUNCED: &str = "test fault invalid-opcode expects exception vector=6 rip=ffffffff80000100";
const FATAL: &str =
    "fatal build=0123456789abcdef phase=ready exception vector=6 rip=ffffffff80000100";

fn scenario(expect: Expect) -> Scenario {
    Scenario {
        name: "test".into(),
        image: Image::Kernel,
        bundle: Some(BUNDLE.to_vec()),
        purpose: qemu::Purpose::Data,
        rsp: observe::USER_STACK,
        stack: &[],
        memory_mib: 256,
        expect,
    }
}

fn outcome(records: &[&str], end: End) -> Outcome {
    Outcome {
        records: records.iter().map(|&record| record.to_owned()).collect(),
        end,
        directory: PathBuf::new(),
    }
}

fn judge_ended(expect: Expect, records: &[&str], end: End) -> Result<Verified, String> {
    scenario(expect).judge(&outcome(records, end), BUILD, Ok(COUNTS))
}

fn judge(expect: Expect, records: &[&str]) -> Result<Verified, String> {
    judge_ended(expect, records, End::Halted)
}

/// The three records of a completed boot, followed by `rest`.
fn after_boot<'a>(rest: &[&'a str]) -> Vec<&'a str> {
    BOOT.iter().chain(rest).copied().collect()
}

#[test]
fn program_deadlines_count_instructions_even_without_a_trace() {
    for expect in [
        Expect::Program(7, Stop::Exit(42)),
        Expect::Recovery,
        Expect::Resident(Pair::Switch),
        Expect::Prompt(*b"fr"),
        Expect::Storage(storage::Case::Interrupt),
        Expect::Service(17),
        Expect::ServiceRecovery,
        Expect::Workloads,
        Expect::Search(search::CASES[0]),
        Expect::Checks,
    ] {
        assert_eq!(expect.clock(), Clock::Instructions);
    }
    assert_eq!(Expect::Boot.clock(), Clock::Host);
    assert_eq!(Expect::Fault("invalid-opcode".into()).clock(), Clock::Host);
}

#[test]
fn checksum_matches_the_standard_check_value() {
    assert_eq!(crc32(b""), 0);
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
}

#[test]
fn a_complete_boot_passes() {
    let boot = judge(Expect::Boot, &after_boot(&["halt"])).unwrap();
    assert_eq!(
        boot.summaries,
        [
            "Boot memory      Frames        KiB",
            "  Free            53008     212032",
            "  In use              8         32",
            "  Reserved        10931      43724",
        ]
    );
}

#[test]
fn boot_memory_counts_only_tracked_frames() {
    for (managed, reserved) in [(9_u64, 1_u64), (10, 53), (65535, 1), (9, 65527)] {
        let memory = format!("memory managed={managed} allocated=8 reserved={reserved} extents=1");
        let records = [BOOT[0], BOOT[1], &memory, "halt"];
        let counts = Counts {
            managed,
            reserved,
            extents: 1,
        };
        let verified = scenario(Expect::Boot)
            .judge(&outcome(&records, End::Halted), BUILD, Ok(counts))
            .unwrap();
        let rows: Vec<_> = verified
            .summaries
            .iter()
            .map(|row| row.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        let free = managed - 8;
        assert_eq!(
            rows,
            [
                "Boot memory Frames KiB".to_string(),
                format!("Free {free} {}", free * 4),
                "In use 8 32".to_string(),
                format!("Reserved {reserved} {}", reserved * 4),
            ]
        );
    }
}

#[test]
fn serial_numbers_require_every_digit_in_order() {
    let mut sample = String::from("numbers 0");
    for power in 1..=19 {
        let n = 10_u64.pow(power);
        sample.push_str(&format!(" {} {n}", n - 1));
    }
    sample.push_str(&format!(" {} hex=000123456789abcdef", u64::MAX));
    let check = |line: &str| {
        judge(
            Expect::SerialNumbers,
            &after_boot(&[line, "test check serial-numbers ok", "halt"]),
        )
    };
    check(&sample).unwrap();
    for (from, to) in [
        (" 0 ", "  "),
        (" 9 10 ", " 9 010 "),
        (" 99 100 ", " 100 99 "),
        ("18446744073709551615", "8446744073709551615"),
        ("hex=0001", "hex=01"),
        ("abcdef", "ABCDEF"),
    ] {
        assert!(check(&sample.replacen(from, to, 1)).is_err());
    }
}

#[test]
fn only_the_peer_releases_frames_before_the_survivor_returns() {
    for (peer, stop) in [
        (Peer::Fault, "program fault vector=6"),
        (Peer::Loop, "stopped reason=deadline"),
    ] {
        let records = [
            "resident a=00000000000ab000 b=00000000000cd000 available=52996",
            "paused root=00000000000ab000 remaining=1 available=52996",
            stop,
            "reclaimed frames=6 available=53002",
            "exit value=42500000",
            RECLAIMED,
            "test check test ok",
            "halt",
        ];
        let check = |run: &[&str]| judge(Expect::Resident(Pair::Survival(peer)), &after_boot(run));
        check(&records).unwrap();
        for (index, wrong) in [
            (
                1,
                "paused root=00000000000cd000 remaining=1 available=52996",
            ),
            (
                1,
                "paused root=00000000000ab000 remaining=2 available=52996",
            ),
            (
                1,
                "paused root=00000000000ab000 remaining=1 available=53002",
            ),
            (2, "program fault vector=14"),
            (3, RECLAIMED),
            (4, "stopped reason=deadline"),
            (4, "exit value=42"),
            (5, records[3]),
        ] {
            let mut run = records;
            run[index] = wrong;
            assert!(
                check(&run)
                    .unwrap_err()
                    .contains("Private frame count unknown")
            );
        }
    }
}

#[test]
fn both_pauses_keep_the_twelve_frames_until_the_last_turns() {
    let records = [
        "resident a=00000000000ab000 b=00000000000cd000 available=52996",
        "paused root=00000000000ab000 remaining=1 available=52996",
        "paused root=00000000000cd000 remaining=1 available=52996",
        "stopped reason=deadline",
        "reclaimed frames=6 available=53002",
        "stopped reason=deadline",
        RECLAIMED,
        "test check test ok",
        "halt",
    ];
    let check = |run: &[&str]| judge(Expect::Resident(Pair::Switch), &after_boot(run));
    check(&records).unwrap();
    for (index, wrong) in [
        (1, records[2]),
        (
            2,
            "paused root=00000000000cd000 remaining=2 available=52996",
        ),
        (
            1,
            "paused root=00000000000ab000 remaining=1 available=53002",
        ),
        (3, records[1]),
        (4, RECLAIMED),
        (5, EXIT),
        (6, records[4]),
    ] {
        let mut run = records;
        run[index] = wrong;
        assert!(
            check(&run)
                .unwrap_err()
                .contains("Private frame count unknown")
        );
    }
}

#[test]
fn both_programs_must_be_charged_before_either_exits() {
    let run = [
        "resident a=00000000000ab000 b=00000000000cd000 available=52996",
        "exit value=17",
        "reclaimed frames=6 available=53002",
        "exit value=29",
        RECLAIMED,
        "test check test ok",
        "halt",
    ];
    let check = |records: &[&str], reverse| {
        judge(
            Expect::Resident(Pair::Exits { reverse }),
            &after_boot(records),
        )
    };
    check(&run, false).unwrap();
    assert!(check(&run, true).is_err());
    let mut reversed = run;
    reversed.swap(1, 3);
    check(&reversed, true).unwrap();
    for (index, wrong) in [
        (
            0,
            "resident a=00000000000ab000 b=00000000000ab000 available=52996",
        ),
        (
            0,
            "resident a=00000000000ab000 b=00000000000cd001 available=52996",
        ),
        (
            0,
            "resident a=00000000000ab000 b=00000000000cd000 available=53002",
        ),
        (1, "exit value=29"),
        (2, RECLAIMED),
        (3, "exit value=17"),
        (4, "reclaimed frames=6 available=53002"),
        (5, "test check other ok"),
    ] {
        let mut records = run;
        records[index] = wrong;
        let reason = check(&records, false).unwrap_err();
        assert!(reason.contains("Private frame count unknown"), "{reason}");
    }
    for cut in 0..run.len() {
        assert!(check(&run[..cut], false).is_err());
    }
}

#[test]
fn a_program_must_count_its_tables_and_report_free_frames_before_launch() {
    let check = |record| {
        judge(
            Expect::Program(1, Stop::Exit(42)),
            &after_boot(&[record, PREPARED, EXIT, RECLAIMED, "halt"]),
        )
    };
    check("program bytes=1 required=6 limit=6 available=53008 claimed=6").unwrap();
    for wrong in [
        "program bytes=1",
        "program bytes=1 required=6 available=53008 claimed=6",
        "program bytes=1 required=6 limit=5 available=53008 claimed=6",
        "program bytes=1 required=6 limit=7 available=53008 claimed=6",
        "program bytes=9 required=6 limit=6 available=53008 claimed=6",
        "program bytes=1 required=2 limit=6 available=53008 claimed=6",
        "program bytes=1 required=14 limit=6 available=53008 claimed=6",
        "program bytes=1 required=6 limit=6 available=53016 claimed=6",
        "program bytes=1 required=6 limit=6 available=53002 claimed=6",
        "program bytes=1 required=6 limit=6 available=53008",
        "program bytes=1 required=6 limit=6 available=53008 claimed=0",
        "program bytes=1 required=6 limit=6 available=53008 claimed=5",
        "program bytes=1 required=6 limit=6 available=53008 claimed=7",
        "program bytes=1 required=6 limit=6 available=53008 claimed=6 extra",
    ] {
        assert!(check(wrong).is_err(), "accepted `{wrong}`");
    }
}

#[test]
fn a_program_cannot_claim_more_frames_than_were_free() {
    for available in 1..=6 {
        let managed = 8 + available;
        let memory = format!("memory managed={managed} allocated=8 reserved=2 extents=1");
        let program = format!("program bytes=1 required=6 limit=6 available={available} claimed=6");
        let reclaimed = format!("reclaimed frames=6 available={available}");
        let records = [
            BOOT[0], BOOT[1], &memory, &program, PREPARED, EXIT, &reclaimed, "halt",
        ];
        let result = scenario(Expect::Program(1, Stop::Exit(42))).judge(
            &outcome(&records, End::Halted),
            BUILD,
            Ok(Counts {
                managed,
                reserved: 2,
                extents: 1,
            }),
        );
        assert_eq!(result.is_ok(), available == 6, "{program}");
    }
}

#[test]
fn a_program_needs_one_prepared_root_in_ram() {
    let cost = "program bytes=1 required=6 limit=6 available=53008 claimed=6";
    let check = |rest: &[&str]| judge(Expect::Program(1, Stop::Exit(42)), &after_boot(rest));
    check(&[cost, PREPARED, EXIT, RECLAIMED, "halt"]).unwrap();
    check(&[
        cost,
        "prepared root=000000000ffff000",
        EXIT,
        RECLAIMED,
        "halt",
    ])
    .unwrap();
    assert!(check(&[cost, EXIT, RECLAIMED, "halt"]).is_err());
    assert!(check(&[cost, PREPARED, PREPARED, EXIT, RECLAIMED, "halt"]).is_err());
    for wrong in [
        "prepared root=0000000000000000",
        "prepared root=0000000000001001",
        "prepared root=0000000010000000",
        "prepared root=fffffffffffff000",
        "prepared root=00000000000AB000",
        "prepared root=ab000",
        "prepared root=00000000000ab000 extra",
    ] {
        assert!(
            check(&[cost, wrong, EXIT, RECLAIMED, "halt"]).is_err(),
            "accepted `{wrong}`"
        );
    }
}

#[test]
fn manual_runs_and_scenarios_require_one_final_halt_after_reclamation() {
    let cost = "program bytes=1 required=6 limit=6 available=53008 claimed=6";
    let stop = Stop::Exit(42);
    let accepts = |tail: &[&str]| {
        let mut lines = after_boot(&[cost, PREPARED, EXIT, RECLAIMED]);
        lines.extend_from_slice(tail);
        let records = outcome(&lines, End::Halted).records;
        [
            judge(Expect::Program(1, stop), &lines).is_ok(),
            confirm_example(&records, BUNDLE, 256).is_ok(),
            confirm_supplied(&records, BUNDLE, stop, COUNTS).is_ok(),
        ]
    };
    assert_eq!(accepts(&["halt"]), [true; 3]);
    for tail in [&[][..], &["halt", "halt"], &["halt", EXIT], &[EXIT, "halt"]] {
        assert_eq!(accepts(tail), [false; 3], "accepted {tail:?}");
    }
}

#[test]
fn a_program_must_exit_once_with_the_expected_result_before_halt() {
    let cost = "program bytes=1 required=6 limit=6 available=53008 claimed=6";
    let check = |rest: &[&str]| judge(Expect::Program(1, Stop::Exit(42)), &after_boot(rest));
    assert!(check(&[cost, PREPARED, RECLAIMED, "halt"]).is_err());
    check(&[cost, PREPARED, EXIT, RECLAIMED, "halt"]).unwrap();
    assert!(check(&[cost, EXIT, PREPARED, RECLAIMED, "halt"]).is_err());
    assert!(check(&[cost, PREPARED, EXIT, EXIT, RECLAIMED, "halt"]).is_err());
    assert!(check(&[cost, PREPARED, "halt", EXIT, RECLAIMED]).is_err());
    for wrong in [
        "exit",
        "exit value=41",
        "exit value=042",
        "exit value=+42",
        "exit value=4294967338",
        "exit value=42 extra",
    ] {
        assert!(
            check(&[cost, PREPARED, wrong, RECLAIMED, "halt"]).is_err(),
            "accepted `{wrong}`"
        );
    }
}

#[test]
fn a_program_fault_must_name_its_vector_and_return_to_the_kernel() {
    let cost = "program bytes=3 required=6 limit=6 available=53008 claimed=6";
    let stop = Stop::Fault {
        vector: 6,
        rip: 0x1001,
    };
    let check = |rest: &[&str]| judge(Expect::Program(3, stop), &after_boot(rest));
    let fault = "program fault vector=6";
    check(&[cost, PREPARED, fault, RECLAIMED, "halt"]).unwrap();
    for wrong in [
        "exit value=6",
        FATAL,
        "program fault vector=13",
        "program fault vector=06",
    ] {
        assert!(check(&[cost, PREPARED, wrong, RECLAIMED, "halt"]).is_err());
    }
    assert!(check(&[cost, PREPARED, fault, "halt"]).is_err());
    assert!(check(&[cost, PREPARED, fault, EXIT, RECLAIMED, "halt"]).is_err());
    assert!(check(&[cost, PREPARED, fault, RECLAIMED]).is_err());
    assert!(check(&[cost, PREPARED, RECLAIMED, fault, "halt"]).is_err());
    assert!(check(&[cost, PREPARED, fault, RECLAIMED, RECLAIMED, "halt"]).is_err());
    for wrong in [
        "reclaimed frames=5 available=53007",
        "reclaimed frames=5 available=53008",
        "reclaimed frames=6 available=53007",
        "reclaimed frames=6 available=53009",
    ] {
        assert!(
            check(&[cost, PREPARED, fault, wrong, "halt"]).is_err(),
            "accepted `{wrong}`"
        );
    }
}

#[test]
fn every_exit_must_restore_the_initial_free_count() {
    let cost = "program bytes=1 required=6 limit=6 available=53008 claimed=6";
    let check = |rest: &[&str]| judge(Expect::Program(1, Stop::Exit(42)), &after_boot(rest));
    assert!(check(&[cost, PREPARED, EXIT, "halt"]).is_err());
    check(&[cost, PREPARED, EXIT, RECLAIMED, "halt"]).unwrap();
    assert!(check(&[cost, PREPARED, RECLAIMED, EXIT, "halt"]).is_err());
    assert!(check(&[cost, PREPARED, EXIT, RECLAIMED, RECLAIMED, "halt"]).is_err());
    for wrong in [
        "reclaimed frames=5 available=53007",
        "reclaimed frames=5 available=53008",
        "reclaimed frames=7 available=53008",
        "reclaimed frames=6 available=53007",
        "reclaimed frames=6 available=53009",
        "reclaimed frames=6 available=53008 extra",
    ] {
        assert!(
            check(&[cost, PREPARED, EXIT, wrong, "halt"]).is_err(),
            "accepted `{wrong}`"
        );
    }
}

#[test]
fn the_exit_value_belongs_to_the_selected_program() {
    let cost = "program bytes=7 required=6 limit=6 available=53008 claimed=6";
    for value in [0, 42, u32::MAX] {
        for reported in [0, 42, u32::MAX] {
            let exit = format!("exit value={reported}");
            let records = after_boot(&[cost, PREPARED, &exit, RECLAIMED, "halt"]);
            let result = judge(Expect::Program(7, Stop::Exit(value)), &records);
            assert_eq!(result.is_ok(), value == reported, "{value} vs {reported}");
        }
    }
}

#[test]
fn the_scenario_selects_which_frames_to_inspect_before_qemu_stops() {
    let program = scenario(Expect::Program(1, Stop::Exit(42)));
    let checks = scenario(Expect::Checks);
    let root = [PREPARED.to_owned()];
    let reused = [format!("test check {REUSE} ok frame=17")];
    assert!(matches!(
        program.inspection(&root),
        Ok(Inspection::Program {
            root: 0xab000,
            stack: [],
            frame: None,
        })
    ));
    assert!(matches!(
        checks.inspection(&reused),
        Ok(Inspection::ReusedFrame(17))
    ));
    assert!(program.inspection(&reused).is_err());
    assert!(checks.inspection(&root).is_err());
    assert!(matches!(
        scenario(Expect::Boot).inspection(&[]),
        Ok(Inspection::Kernel)
    ));
}

#[test]
fn only_a_confirmed_halt_passes() {
    for end in [End::Running, End::Exited, End::TimedOut] {
        assert!(judge_ended(Expect::Boot, &after_boot(&["halt"]), end).is_err());
    }
}

#[test]
fn a_boot_must_be_exact_and_complete() {
    let complete = after_boot(&["halt"]);
    for cut in 0..complete.len() {
        assert!(
            judge(Expect::Boot, &complete[..cut]).is_err(),
            "truncated at {cut}"
        );
    }
    assert!(judge(Expect::Boot, &after_boot(&["halt", "halt"])).is_err());
    assert!(judge(Expect::Boot, &after_boot(&["halt", "boot"])).is_err());
    for (index, wrong) in [
        (1, "bundle bytes=9 crc32=cbf43927"),
        (1, "bundle bytes=8 crc32=cbf43926"),
        (1, "bundle bytes=9 crc32=cbf43926 extra"),
        (
            2,
            "memory managed=53016 allocated=9 reserved=10931 extents=10",
        ),
        (
            2,
            "memory managed=53016 allocated=7 reserved=10931 extents=10",
        ),
        (2, "memory managed=0 allocated=8 reserved=10931 extents=10"),
        (2, "memory managed=1 allocated=8 reserved=10931 extents=1"),
        (2, "memory managed=9 allocated=8 reserved=10931 extents=10"),
        (2, "memory managed=8 allocated=8 reserved=10931 extents=1"),
        (2, "memory managed=9 allocated=8 reserved=0 extents=1"),
        (
            2,
            "memory managed=53016 allocated=8 reserved=10931 extents=0",
        ),
        (
            2,
            "memory managed=60000 allocated=8 reserved=10931 extents=10",
        ),
        (2, "memory managed=53016 allocated=8 reserved=10931"),
        (
            2,
            "memory managed=53016 allocated=8 reserved=10931 extents=10 junk",
        ),
        (
            2,
            "memory managed=1 managed=53016 allocated=8 reserved=10931 extents=10",
        ),
        (
            2,
            "memory allocated=8 managed=53016 reserved=10931 extents=10",
        ),
        (
            2,
            "memory managed=053016 allocated=8 reserved=10931 extents=10",
        ),
        (
            2,
            "memory managed=+53016 allocated=8 reserved=10931 extents=10",
        ),
        (
            2,
            "memory managed=18446744073709551615 allocated=8 reserved=1 extents=10",
        ),
        (
            2,
            "memory managed=99999999999999999999 allocated=8 reserved=1 extents=10",
        ),
        (3, "reject machine"),
    ] {
        let mut records = complete.clone();
        records[index] = wrong;
        assert!(judge(Expect::Boot, &records).is_err(), "accepted `{wrong}`");
    }
}

#[test]
fn plausible_counts_must_match_the_loader_map() {
    for wrong in [
        "memory managed=53015 allocated=8 reserved=10931 extents=10",
        "memory managed=53016 allocated=8 reserved=10932 extents=10",
        "memory managed=53016 allocated=8 reserved=10931 extents=11",
    ] {
        let mut records = after_boot(&["halt"]);
        records[2] = wrong;
        assert!(
            judge(Expect::Boot, &records)
                .unwrap_err()
                .contains("loader map")
        );
    }
}

#[test]
fn a_rejection_must_be_well_formed_and_name_an_expected_reason() {
    let expect = || Expect::Reject(&["map-beyond-ram", "kernel-range"]);
    for record in [
        "reject map-beyond-ram",
        "reject map-beyond-ram index=12",
        "reject kernel-range",
        "reject kernel-range required=300 available=256",
    ] {
        judge(expect(), &["boot", record]).unwrap();
    }
    for records in [
        &["boot", "reject map-beyond-ram-extra"][..],
        &["boot", "reject map"],
        &["boot", "reject map-beyond-ram anything"],
        &["boot", "reject map-beyond-ram index=12 junk"],
        &["boot", "reject map-beyond-ram index=x"],
        &["boot", "reject map-beyond-ram required=300"],
        &["boot", "reject map-beyond-ram available=256 required=300"],
        &["boot", "reject Map-Beyond-Ram"],
        &["boot", "reject"],
        &["boot", "halt"],
        &["boot"],
        &["reject map-beyond-ram"],
        &["boot", "reject map-beyond-ram", "halt"],
    ] {
        assert!(judge(expect(), records).is_err(), "accepted {records:?}");
    }
}

const REFUSAL: &str =
    "program bytes=7 required=6 limit=5 available=53008 claimed=0 reason=memory-limit";
const ALLOWANCE: &str = "test check memory-allowance-at-launch ok";

#[test]
fn checks_report_their_faults_and_must_all_pass() {
    let run = [
        "test plan checks=3 faults=2",
        "test fault panic",
        "test fault write-to-code",
        "test check first ok",
        "test check frames-are-zeroed-on-reuse ok frame=17",
        REFUSAL,
        ALLOWANCE,
        "test summary passed=3 failed=0",
        "halt",
    ];
    let verified = judge(Expect::Checks, &after_boot(&run)).unwrap();
    assert_eq!(verified.faults, ["panic", "write-to-code"]);

    for (index, wrong) in [
        (0, "test plan checks=3 faults=3"),
        (0, "test plan checks=4 faults=2"),
        (0, "test plan checks=0 faults=2"),
        (0, "test plan checks=3 faults=2 more=1"),
        (0, "test plan faults=2 checks=3"),
        (0, "test plan checks=18446744073709551615 faults=2"),
        (1, "test fault ../../escape"),
        (1, "test fault Panic"),
        (1, "test fault panic,net=on"),
        (2, "test fault panic"),
        (3, "test check first failed: a new frame was not zeroed"),
        (3, "test check frames-are-zeroed-on-reuse ok frame=18"),
        (4, "test check first ok"),
        (4, "test check second ok"),
        (4, "test check frames-are-zeroed-on-reuse ok"),
        (4, "test check frames-are-zeroed-on-reuse ok frame=017"),
        (7, "test summary passed=2 failed=1"),
        (
            8,
            "fatal build=0123456789abcdef phase=ready panic at x.rs:1:1",
        ),
    ] {
        let mut records = run;
        records[index] = wrong;
        let result = judge(Expect::Checks, &after_boot(&records));
        assert!(result.is_err(), "accepted `{wrong}`");
    }
    for cut in 0..run.len() {
        assert!(judge(Expect::Checks, &after_boot(&run[..cut])).is_err());
    }
}

#[test]
fn the_allowance_check_requires_a_refusal_before_preparation() {
    let run = [
        "test plan checks=2 faults=1",
        "test fault panic",
        REFUSAL,
        ALLOWANCE,
        "test check frames-are-zeroed-on-reuse ok frame=17",
        "test summary passed=2 failed=0",
        "halt",
    ];
    let check = |records: &[&str]| judge(Expect::Checks, &after_boot(records));
    assert_eq!(
        check(&run).unwrap().summaries,
        [
            "Example refused in the memory limit check (6 frames required, 5 allowed). 0 private frames claimed, 0 held."
        ]
    );
    for (field, wrong) in [
        ("bytes=7", "bytes=1"),
        ("required=6", "required=5"),
        ("limit=5", "limit=6"),
        ("available=53008", "available=53007"),
        ("claimed=0", "claimed=1"),
        ("reason=memory-limit", "reason=pool-exhausted"),
        (" reason=memory-limit", ""),
    ] {
        let mut records = run;
        let changed = REFUSAL.replace(field, wrong);
        records[2] = &changed;
        assert!(check(&records).is_err(), "accepted {changed}");
    }
    let mut missing = run.to_vec();
    missing.remove(2);
    assert!(check(&missing).is_err());
    missing.remove(2);
    missing[0] = "test plan checks=1 faults=1";
    missing[3] = "test summary passed=1 failed=0";
    assert!(check(&missing).is_err(), "omitted the allowance check");
    for extra in [REFUSAL, PREPARED, EXIT, RECLAIMED] {
        let mut records = run.to_vec();
        records.insert(3, extra);
        assert!(check(&records).is_err(), "accepted {extra}");
    }
}

#[test]
fn a_failed_check_explains_the_missing_frame() {
    let failure =
        "test check frames-are-zeroed-on-reuse failed: a reused frame kept its previous contents";
    let records = after_boot(&[
        "test plan checks=2 faults=1",
        "test fault panic",
        REFUSAL,
        ALLOWANCE,
        failure,
        "test summary passed=1 failed=1",
        "halt",
    ]);
    let observation = Err("machine state was not observed".into());
    let reason = scenario(Expect::Checks)
        .judge(&outcome(&records, End::Halted), BUILD, observation)
        .unwrap_err();
    assert!(reason.contains(failure), "{reason}");
}

#[test]
fn a_manual_example_run_must_exit_cleanly_and_reclaim_all_frames() {
    let example = b"KEX1\x07\0\0\0\xb8\x2a\0\0\0\xcd\x80";
    let bundle = format!(
        "bundle bytes={} crc32={:08x}",
        example.len(),
        crc32(example)
    );
    let cost = "program bytes=7 required=6 limit=6 available=53008 claimed=6";
    let run = |rest: &[&str]| {
        let records: Vec<String> = [BOOT[0], bundle.as_str(), BOOT[2]]
            .into_iter()
            .chain(rest.iter().copied())
            .map(str::to_owned)
            .collect();
        confirm_example(&records, example, 256)
    };
    for value in [0, 42, u32::MAX] {
        let exit = format!("exit value={value}");
        assert_eq!(
            run(&[cost, PREPARED, &exit, RECLAIMED, "halt"]).unwrap(),
            ExampleRun {
                exit: value,
                reclaimed: 6,
                available: 53008,
            }
        );
    }
    for wrong in [
        "exit",
        "exit value=042",
        "exit value=+42",
        "exit value=4294967296",
        "exit value=42 extra",
        "program fault vector=6",
    ] {
        assert!(
            run(&[cost, PREPARED, wrong, RECLAIMED, "halt"]).is_err(),
            "accepted `{wrong}`"
        );
    }
    for wrong in [
        "reclaimed frames=5 available=53007",
        "reclaimed frames=5 available=53008",
        "reclaimed frames=6 available=53007",
    ] {
        assert!(
            run(&[cost, PREPARED, EXIT, wrong, "halt"]).is_err(),
            "accepted `{wrong}`"
        );
    }
    assert!(run(&[cost, PREPARED, EXIT, "halt"]).is_err());
    assert!(run(&[cost, PREPARED, EXIT, RECLAIMED]).is_err());
    assert!(
        run(&[
            cost,
            "prepared root=0000000000000000",
            EXIT,
            RECLAIMED,
            "halt"
        ])
        .is_err()
    );
    assert!(confirm_example(&[], b"KEX1\0\0\0\0", 256).is_err());
}

#[test]
fn a_manual_fault_run_must_trigger_the_requested_fault() {
    let run = |name, rest: &[&str]| {
        let output = outcome(&after_boot(rest), End::Halted);
        confirm_fault(&output.records, BUNDLE, name, BUILD)
    };
    assert_eq!(
        run("no-such-fault", &["test unknown no-such-fault", "halt"]),
        Err("unknown fault `no-such-fault`".into())
    );
    run("invalid-opcode", &[ANNOUNCED, FATAL]).unwrap();
    assert!(run("breakpoint", &[ANNOUNCED, FATAL]).is_err());
    assert!(run("invalid-opcode", &["halt"]).is_err());
}

#[test]
fn a_fault_must_match_its_own_announcement_and_the_build() {
    let expect = || Expect::Fault("invalid-opcode".into());
    judge(expect(), &after_boot(&[ANNOUNCED, FATAL])).unwrap();

    let other_vector = FATAL.replace("vector=6", "vector=14");
    let other_address = FATAL.replace("80000100", "80000101");
    let other_phase = FATAL.replace("phase=ready", "phase=handoff");
    let other_build = FATAL.replace("build=0", "build=f");
    let extra_field = format!("{FATAL} cr2=0000000000000000");
    let other_fault = ANNOUNCED.replace("invalid-opcode", "breakpoint");
    for records in [
        &[ANNOUNCED][..],
        &[FATAL],
        &[ANNOUNCED, FATAL, "halt"],
        &[ANNOUNCED, "halt"],
        &[ANNOUNCED, &other_vector],
        &[ANNOUNCED, &other_address],
        &[ANNOUNCED, &other_phase],
        &[ANNOUNCED, &other_build],
        &[ANNOUNCED, &extra_field],
        &[&other_fault, FATAL],
        &["test unknown invalid-opcode", "halt"],
    ] {
        let result = judge(expect(), &after_boot(records));
        assert!(result.is_err(), "accepted {records:?}");
    }
}

#[test]
fn an_announcement_must_be_a_well_formed_fatal_detail() {
    for detail in [
        "panic at kernel/src/selftest/faults.rs:102:28",
        "exception vector=6 rip=ffffffff80000100",
        "exception vector=8 error=00000000",
        "exception vector=13 rip=ffffffff80000100 error=00000028",
        "exception vector=14 rip=ffffffff80000100 error=00000003 cr2=ffffffff80000000",
    ] {
        assert!(is_fatal_detail(detail), "refused `{detail}`");
        // The same text on both sides passes: the kernel agrees with itself.
        let announced = format!("test fault invalid-opcode expects {detail}");
        let fatal = format!("fatal build={BUILD} phase=ready {detail}");
        let expect = Expect::Fault("invalid-opcode".into());
        judge(expect, &after_boot(&[&announced, &fatal])).unwrap();
    }
    for detail in [
        "",
        "panic",
        "panic at",
        "panic at file.rs:1",
        "panic at file.rs:x:1",
        "panic at two words.rs:1:1",
        "exception",
        "exception vector=32",
        "exception vector=six",
        "exception vector=6 rip=80000100",
        "exception vector=6 rip=FFFFFFFF80000100",
        "exception vector=14 cr2=ffffffff80000000 rip=ffffffff80000100",
        "exception vector=14 error=00000003 error=00000003",
        "exception vector=6 rip=ffffffff80000100 trailing",
        "exception  vector=6",
        "something else",
    ] {
        assert!(!is_fatal_detail(detail), "accepted `{detail}`");
        // Even when the kernel agrees with itself, a malformed report fails.
        let announced = format!("test fault invalid-opcode expects {detail}");
        let fatal = format!("fatal build={BUILD} phase=ready {detail}");
        let expect = Expect::Fault("invalid-opcode".into());
        assert!(judge(expect, &after_boot(&[&announced, &fatal])).is_err());
    }
}

#[test]
fn names_are_lowercase_words_joined_by_hyphens() {
    for name in ["boot", "write-to-code", "guard-below-nmi-stack", "a1"] {
        assert!(is_name(name));
    }
    for name in ["", "Boot", "a b", "a/b", "..", "a,b", "a=b", "naïve"] {
        assert!(!is_name(name), "accepted `{name}`");
    }
}

#[test]
fn only_the_reuse_check_can_name_a_frame() {
    let valid = format!("test check {REUSE} ok frame=17");
    assert_eq!(check_result(&valid), Some((REUSE, Some(17))));
    for invalid in [
        valid.replace("17", "017"),
        valid.replace(REUSE, "other"),
        valid.replace(" frame=17", ""),
        valid.replace("17", "17 extra"),
    ] {
        assert!(check_result(&invalid).is_none());
    }
}

#[test]
fn a_deadline_requires_a_distinct_result_reclamation_and_a_clean_halt() {
    let cost = "program bytes=8 required=6 limit=6 available=53008 claimed=6";
    let check = |result, end| {
        judge_ended(
            Expect::Program(8, Stop::Deadline),
            &after_boot(&[cost, PREPARED, result, RECLAIMED, "halt"]),
            end,
        )
    };
    let stopped = "stopped reason=deadline";
    check(stopped, End::Halted).unwrap();
    for wrong in [EXIT, "program fault vector=32", "stopped", FATAL] {
        assert!(check(wrong, End::Halted).is_err());
    }
    for end in [End::TimedOut, End::Exited, End::Running] {
        assert!(check(stopped, end).is_err());
    }
    assert!(
        judge(
            Expect::Program(8, Stop::Deadline),
            &after_boot(&[cost, PREPARED, stopped, "halt"])
        )
        .is_err()
    );
}

#[test]
fn recovery_requires_two_complete_launches_in_one_boot() {
    let first = "program bytes=8 required=6 limit=6 available=53008 claimed=6";
    let second = "program bytes=7 required=6 limit=6 available=53008 claimed=6";
    let stopped = "stopped reason=deadline";
    let other = "prepared root=00000000000ac000";
    let valid = after_boot(&[
        first, PREPARED, stopped, RECLAIMED, second, other, EXIT, RECLAIMED, "halt",
    ]);
    let check = |records: &[&str]| judge(Expect::Recovery, records);
    assert_eq!(
        check(&valid).unwrap().summaries,
        [
            "Stopped at the timer deadline. 6 private frames reclaimed, 0 held.",
            "Returned 42. 6 private frames reclaimed, 0 held.",
        ]
    );
    let mut reused = valid.clone();
    reused[8] = PREPARED;
    check(&reused).unwrap();
    for index in 0..valid.len() {
        let mut missing = valid.clone();
        missing.remove(index);
        assert!(check(&missing).is_err(), "omitted {index}");
        let mut extra = valid.clone();
        extra.insert(index, valid[index]);
        assert!(check(&extra).is_err(), "duplicated {index}");
    }
    for (index, wrong) in [
        (3, second),
        (4, "prepared root=0000000000000000"),
        (5, "program fault vector=32"),
        (5, EXIT),
        (6, "reclaimed frames=5 available=53008"),
        (
            7,
            "program bytes=7 required=6 limit=6 available=53002 claimed=6",
        ),
        (8, "prepared root=0000000000000001"),
        (9, stopped),
        (9, "exit value=41"),
        (10, "reclaimed frames=6 available=53007"),
    ] {
        let mut changed = valid.clone();
        changed[index] = wrong;
        assert!(check(&changed).is_err(), "accepted {wrong} at {index}");
    }
    for end in [End::TimedOut, End::Exited, End::Running] {
        assert!(judge_ended(Expect::Recovery, &valid, end).is_err());
    }
}

#[test]
fn a_verified_launch_explains_the_stop_and_remaining_charge() {
    let cost = "program bytes=7 required=6 limit=6 available=53008 claimed=6";
    for (stop, result, explanation) in [
        (
            Stop::Exit(u32::MAX),
            "exit value=4294967295",
            "Returned 4294967295.",
        ),
        (
            Stop::Deadline,
            "stopped reason=deadline",
            "Stopped at the timer deadline.",
        ),
        (
            Stop::Fault {
                vector: 0,
                rip: 0x1000,
            },
            "program fault vector=0",
            "Divide error at 0x1000 (vector 0).",
        ),
        (
            Stop::Fault {
                vector: 6,
                rip: 0x1001,
            },
            "program fault vector=6",
            "Invalid opcode at 0x1001 (vector 6).",
        ),
        (
            Stop::Fault {
                vector: 13,
                rip: 0x1000,
            },
            "program fault vector=13",
            "General protection fault at 0x1000 (vector 13).",
        ),
        (
            Stop::PageFault {
                rip: 0x1005,
                error: 6,
                address: 0x2ff8,
            },
            "program fault vector=14",
            "Page fault at 0x1005 accessing 0x2ff8 (vector 14).",
        ),
    ] {
        let records = after_boot(&[cost, PREPARED, result, RECLAIMED, "halt"]);
        let verified = judge(Expect::Program(7, stop), &records).unwrap();
        assert_eq!(
            verified.summaries,
            [format!("{explanation} 6 private frames reclaimed, 0 held.")]
        );
    }
}

#[test]
fn unverified_programs_leave_the_remaining_charge_unknown() {
    let cost = "program bytes=7 required=6 limit=6 available=53008 claimed=6";
    let valid = after_boot(&[cost, PREPARED, EXIT, RECLAIMED, "halt"]);
    let incomplete = after_boot(&[cost, PREPARED, EXIT, "halt"]);
    let program = || Expect::Program(7, Stop::Exit(42));
    for error in [
        judge(program(), &incomplete).unwrap_err(),
        judge_ended(program(), &valid, End::TimedOut).unwrap_err(),
        scenario(program())
            .judge(
                &outcome(&valid, End::Halted),
                BUILD,
                Err("unconfirmed QEMU trace".into()),
            )
            .unwrap_err(),
    ] {
        assert!(error.contains("Private frame count unknown"), "{error}");
        assert!(!error.contains("0 held"), "{error}");
    }
}

#[test]
fn fatal_fields_match_the_saved_state_of_each_vector() {
    let rip = " rip=ffffffff80000100";
    let error = " error=00000000";
    let cr2 = " cr2=ffffffff80002000";
    let with_error = format!("{rip}{error}");
    let page_fault = format!("{with_error}{cr2}");
    let fields = [
        "",
        rip,
        error,
        cr2,
        &with_error,
        &page_fault,
        &format!("{rip}{cr2}"),
        &format!("{error}{cr2}"),
    ];
    for vector in 0..32 {
        let expected = match vector {
            8 => error,
            10 | 11 | 12 | 13 | 17 | 21 => &with_error,
            14 => &page_fault,
            18 => "",
            _ => rip,
        };
        for suffix in fields {
            let report = format!("exception vector={vector}{suffix}");
            assert_eq!(is_fatal_detail(&report), suffix == expected, "{report}");
        }
    }
}

#[test]
fn supplied_program_records_must_agree_with_the_observed_stop_and_release() {
    let file = b"KEX1\x02\0\0\0\xeb\xfe";
    let bundle = format!("bundle bytes=10 crc32={:08x}", crc32(file));
    let check = |result: &str, release: &str, stop| {
        let cost = "program bytes=2 required=6 limit=6 available=53008 claimed=6";
        let records = [
            BOOT[0], &bundle, BOOT[2], cost, PREPARED, result, release, "halt",
        ]
        .map(str::to_owned);
        confirm_supplied(&records, file, stop, COUNTS)
    };
    let deadline = "stopped reason=deadline";
    assert_eq!(
        check(deadline, RECLAIMED, Stop::Deadline).unwrap(),
        "Stopped at the timer deadline. 6 private frames reclaimed, 0 held."
    );
    assert!(check(EXIT, RECLAIMED, Stop::Deadline).is_err());
    assert!(check(EXIT, RECLAIMED, Stop::Exit(43)).is_err());
    assert!(
        check(
            deadline,
            "reclaimed frames=6 available=53007",
            Stop::Deadline
        )
        .is_err()
    );
}

#[test]
fn supplied_files_must_fit_one_page_without_truncation() {
    let mut file = b"KEX1\xf8\x0f\0\0".to_vec();
    file.resize(4096, 0x90);
    assert_eq!(read_program(&file[..]).unwrap(), file);
    assert!(read_program(&file[..4095]).is_err());
    file.extend_from_slice(&[0; 2]);
    let mut input = file.as_slice();
    assert!(read_program(&mut input).is_err());
    assert_eq!(input, &[0]);
    file[0] = b'X';
    assert!(read_program(&file[..4096]).is_err());
}
