use super::{MEMORY_MIB, REQUIRED, Verified, decimal, exactly, root_address};

pub(super) const INPUT_17: &[u8; 64] =
    b"ABCD\nFGHI\nK\nMN\nP\nRSTU\nWXYZ\nb\nde\ng\nijkl\nnopq\ns\nuvwx\nz012\n4567\n9\n?";
pub(super) const INPUT_29: &[u8; 64] = b"AB\nD\nFG\nI\nK\n\nN\nP\nRS\nU\nWX\nZ\nb\n\ne\ng\
      \nij\nl\nno\nq\ns\n\nv\nx\nz0\n2\n45\n7\n9\n?";
pub(super) const INPUT_0: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!?";

pub(super) fn roots(line: &str) -> Option<[u64; 3]> {
    let (client, rest) = line
        .strip_prefix("service client=")?
        .split_once(" provider=")?;
    let (provider, rest) = rest.split_once(" peer=")?;
    let (peer, _) = rest.split_once(" available=")?;
    let root = |s| root_address(s, MEMORY_MIB);
    let roots = [root(client)?, root(provider)?, root(peer)?];
    (client != provider && client != peer && peer != provider).then_some(roots)
}

fn remaining_ticks(wait: &str) -> Result<u64, String> {
    wait.strip_prefix("waiting ticks=")
        .and_then(decimal)
        .filter(|n| (1..65_536).contains(n))
        .ok_or("invalid remaining client budget")
        .map_err(Into::into)
}

pub(super) fn judge(records: &[&str], free: u64, count: u32) -> Result<Verified, String> {
    let [first, wait, rest @ ..] = records else {
        return Err("missing service records".into());
    };
    let [client, provider, peer] = roots(first).ok_or("expected three private roots")?;
    let resident = free
        .checked_sub(3 * REQUIRED)
        .ok_or("insufficient private frames")?;
    let ticks = remaining_ticks(wait)?;
    exactly(
        &[first],
        &[&format!(
            "service client={client:016x} provider={provider:016x} peer={peer:016x} available={resident}"
        )],
    )?;
    let release = |n: u64| {
        format!(
            "reclaimed frames={REQUIRED} available={}",
            resident + n * REQUIRED
        )
    };
    exactly(
        rest,
        &[
            "exit value=4294967295",
            &release(1),
            "exit value=0",
            &release(2),
            &format!("exit value={count}"),
            &release(3),
            "test check program-service ok",
            "halt",
        ],
    )?;
    Ok(Verified {
        summaries: vec![format!(
            "Peer finished while client waited with {ticks} ticks left. Client counted {count} newlines in 64 bytes. All 18 private frames reclaimed."
        )],
        ..Verified::default()
    })
}

#[test]
fn each_resident_must_keep_its_frames_until_its_own_stop() {
    let records = [
        "service client=0000000000009000 provider=000000000000f000 peer=0000000000015000 available=82",
        "waiting ticks=64000",
        "exit value=4294967295",
        "reclaimed frames=6 available=88",
        "exit value=0",
        "reclaimed frames=6 available=94",
        "exit value=17",
        "reclaimed frames=6 available=100",
        "test check program-service ok",
        "halt",
    ];
    assert!(judge(&records, 100, 17).is_ok());
    for (i, bad) in [
        (
            0,
            "service client=0000000000009000 provider=0000000000009000 peer=0000000000015000 available=82",
        ),
        (1, "waiting ticks=65536"),
        (1, "waiting ticks=0"),
        (2, records[4]),
        (3, records[5]),
        (4, records[6]),
        (5, records[7]),
        (6, "exit value=29"),
        (7, records[5]),
    ] {
        let mut wrong = records;
        wrong[i] = bad;
        assert!(judge(&wrong, 100, 17).is_err());
    }
}

#[test]
fn the_three_inputs_have_equal_lengths_and_incomplete_last_lines() {
    let cases = super::scenarios(b"bundle", b"example", b"rust");
    let mut expected = vec![];
    for case in cases {
        if let super::Expect::Service(count) = case.expect {
            let bytes = case.bundle.unwrap();
            assert_eq!(bytes.len(), 64);
            assert_ne!(bytes[63], b'\n');
            assert_eq!(
                bytes.iter().filter(|&&b| b == b'\n').count(),
                count as usize
            );
            expected.push(count);
        }
    }
    expected.sort();
    assert_eq!(expected, [0, 17, 29]);
}

pub(super) fn recovery_input() -> Vec<u8> {
    [&INPUT_17[..24], INPUT_29, INPUT_0].concat()
}

pub(super) fn recovery_roots(lines: &[&str]) -> Result<[[u64; 2]; 3], String> {
    let mut roots = [[0; 2]; 3];
    let mut reads = lines.iter().filter_map(|s| s.strip_prefix("read client="));
    for pair in &mut roots {
        let (client, rest) = reads
            .next()
            .and_then(|s| s.split_once(" provider="))
            .ok_or("missing read roots")?;
        let (provider, _) = rest
            .split_once(" available=")
            .ok_or("missing read charge")?;
        *pair = [
            root_address(client, MEMORY_MIB).ok_or("invalid client root")?,
            root_address(provider, MEMORY_MIB).ok_or("invalid provider root")?,
        ];
        if pair[0] == pair[1] {
            return Err("shared read root".into());
        }
    }
    if reads.next().is_some() {
        return Err("unexpected read".into());
    }
    Ok(roots)
}

pub(super) fn recovery(lines: &[&str], free: u64) -> Result<Verified, String> {
    let roots = recovery_roots(lines)?;
    let peer = roots[1][0];
    if roots[0].contains(&peer) || free < 3 * REQUIRED {
        return Err("invalid resident peer".into());
    }
    let Some((first, mut rest)) = lines.split_first() else {
        return Err("missing peer".into());
    };
    exactly(
        &[first],
        &[&format!(
            "peer root={peer:016x} available={}",
            free - REQUIRED
        )],
    )?;
    let outcomes = [
        ("program fault vector=6", "exit value=4294967293"),
        ("exit value=0", "exit value=0"),
        ("exit value=4294967295", "exit value=29"),
    ];
    for (index, ([client, provider], (stop, result))) in roots.into_iter().zip(outcomes).enumerate()
    {
        let [read, wait, exit, release, answer, final_release, tail @ ..] = rest else {
            return Err("incomplete read".into());
        };
        let available = if index == 0 { free - REQUIRED } else { free };
        exactly(
            &[read],
            &[&format!(
                "read client={client:016x} provider={provider:016x} available={}",
                available - 2 * REQUIRED
            )],
        )?;
        remaining_ticks(wait)?;
        exactly(
            &[exit, release, answer, final_release],
            &[
                stop,
                &format!(
                    "reclaimed frames={REQUIRED} available={}",
                    available - REQUIRED
                ),
                result,
                &format!("reclaimed frames={REQUIRED} available={available}"),
            ],
        )?;
        rest = tail;
    }
    exactly(rest, &["test check program-service-recovery ok", "halt"])?;
    Ok(Verified {
        summaries: vec![
            concat!(
                "Provider faulted after 24 bytes. First client received service-lost. ",
                "Peer counted 0, replacement counted 29. Stale prefix and replay denied. ",
                "0 private frames held."
            )
            .into(),
        ],
        ..Verified::default()
    })
}

#[test]
fn recovery_requires_one_loss_an_independent_read_and_a_clean_replacement() {
    let records = [
        "peer root=0000000000009000 available=94",
        "read client=000000000000f000 provider=0000000000015000 available=82",
        "waiting ticks=65000",
        "program fault vector=6",
        "reclaimed frames=6 available=88",
        "exit value=4294967293",
        "reclaimed frames=6 available=94",
        "read client=0000000000009000 provider=000000000000f000 available=88",
        "waiting ticks=65000",
        "exit value=0",
        "reclaimed frames=6 available=94",
        "exit value=0",
        "reclaimed frames=6 available=100",
        "read client=0000000000009000 provider=000000000000f000 available=88",
        "waiting ticks=65000",
        "exit value=4294967295",
        "reclaimed frames=6 available=94",
        "exit value=29",
        "reclaimed frames=6 available=100",
        "test check program-service-recovery ok",
        "halt",
    ];
    assert!(recovery(&records, 100).is_ok());
    for (i, wrong) in [
        (0, "peer root=0000000000015000 available=94"),
        (2, "waiting ticks=0"),
        (3, records[9]),
        (5, records[11]),
        (6, records[12]),
        (7, records[1]),
        (11, records[5]),
        (15, records[9]),
        (17, "exit value=25"),
        (18, records[16]),
    ] {
        let mut changed = records;
        changed[i] = wrong;
        assert!(recovery(&changed, 100).is_err());
    }
    let mut duplicate = records.to_vec();
    duplicate.insert(6, records[5]);
    assert!(recovery(&duplicate, 100).is_err());
}
