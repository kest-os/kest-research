use super::{MEMORY_MIB, REQUIRED, Verified, decimal, exactly, root_address};

pub(super) fn roots(lines: &[&str]) -> Result<[u64; 4], String> {
    let mut found = lines
        .iter()
        .filter_map(|s| s.strip_prefix("workload root="));
    let mut roots = [0; 4];
    for root in &mut roots {
        *root = found
            .next()
            .and_then(|s| s.split_once(" available="))
            .and_then(|(address, _)| root_address(address, MEMORY_MIB))
            .ok_or("missing workload root")?;
    }
    let [first, provider, next, peer] = roots;
    if found.next().is_some() || [first, next, peer].contains(&provider) || next == peer {
        return Err("invalid resident workload roots".into());
    }
    Ok(roots)
}

pub(super) fn judge(lines: &[&str], free: u64) -> Result<Verified, String> {
    let [first, provider, next, peer] = roots(lines)?;
    if free < 3 * REQUIRED {
        return Err("insufficient workload frames".into());
    }
    let launch = |root: u64, n: u64| {
        format!(
            "workload root={root:016x} available={}",
            free - REQUIRED * n
        )
    };
    let release = |n: u64| {
        format!(
            "reclaimed frames={REQUIRED} available={}",
            free - REQUIRED * n
        )
    };
    let mut ticks = lines
        .iter()
        .filter_map(|s| s.strip_prefix("uses a="))
        .filter_map(|s| s.split_once(" ticks="));
    let mut balance = |uses, previous| -> Result<u64, String> {
        ticks
            .next()
            .filter(|(pair, _)| *pair == uses)
            .and_then(|(_, n)| decimal(n))
            .filter(|&n| n > 0 && n < previous)
            .ok_or_else(|| "invalid workload charge or timer".into())
    };
    let turn = 65_536;
    let first_ticks = balance("1 b=0", turn)?;
    let waiting = balance("1 b=0", turn)?;
    let busy = balance("1 b=0", turn)?;
    let other = balance("1 b=1", turn)?;
    let again = balance("0 b=0", waiting)?;
    let admitted = balance("1 b=0", busy)?;
    exactly(
        lines,
        &[
            &launch(first, 1),
            &launch(provider, 2),
            &format!("uses a=1 b=0 ticks={first_ticks}"),
            &format!("uses a=1 b=0 ticks={waiting}"),
            "stopped reason=supervisor",
            &release(1),
            &launch(next, 2),
            &launch(peer, 3),
            &format!("uses a=1 b=0 ticks={busy}"),
            &format!("uses a=1 b=1 ticks={other}"),
            &format!("uses a=0 b=0 ticks={again}"),
            "exit value=17",
            &release(2),
            &format!("uses a=1 b=0 ticks={admitted}"),
            "exit value=0",
            &release(1),
            "exit value=29",
            &release(0),
            "uses a=0 b=0",
            "test check program-service-workloads ok",
            "halt",
        ],
    )?;
    Ok(Verified { summaries: vec![
        "A stopped after delivery. Replacement got busy. B counted 17, then A counted 29. Stale retirement and reply denied. 0 outstanding reads, 0 private frames held.".into()
    ], ..Verified::default() })
}

#[test]
fn only_the_stopped_child_can_lose_its_frames_before_retirement() {
    let lines = [
        "workload root=0000000000009000 available=94",
        "workload root=000000000000f000 available=88",
        "uses a=1 b=0 ticks=60000",
        "uses a=1 b=0 ticks=59000",
        "stopped reason=supervisor",
        "reclaimed frames=6 available=94",
        "workload root=0000000000009000 available=88",
        "workload root=0000000000015000 available=82",
        "uses a=1 b=0 ticks=58000",
        "uses a=1 b=1 ticks=65000",
        "uses a=0 b=0 ticks=58000",
        "exit value=17",
        "reclaimed frames=6 available=88",
        "uses a=1 b=0 ticks=57000",
        "exit value=0",
        "reclaimed frames=6 available=94",
        "exit value=29",
        "reclaimed frames=6 available=100",
        "uses a=0 b=0",
        "test check program-service-workloads ok",
        "halt",
    ];
    assert!(judge(&lines, 100).is_ok());
    for (i, bad) in [
        (1, "workload root=0000000000009000 available=88"),
        (3, "uses a=1 b=0 ticks=0"),
        (5, lines[17]),
        (6, lines[1]),
        (7, "workload root=0000000000009000 available=82"),
        (8, "uses a=0 b=0 ticks=58000"),
        (9, "uses a=2 b=0 ticks=65000"),
        (10, "uses a=0 b=0 ticks=59000"),
        (11, lines[16]),
        (12, lines[15]),
        (13, lines[8]),
        (15, lines[17]),
        (16, lines[11]),
        (17, lines[12]),
        (18, "uses a=1 b=0"),
    ] {
        let mut wrong = lines;
        wrong[i] = bad;
        assert!(judge(&wrong, 100).is_err(), "accepted {bad} at {i}");
    }
    let mut extra = lines.to_vec();
    extra.insert(4, lines[2]);
    assert!(judge(&extra, 100).is_err());
}
