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

pub(super) fn judge(records: &[&str], free: u64, count: u32) -> Result<Verified, String> {
    let [first, wait, rest @ ..] = records else {
        return Err("missing service records".into());
    };
    let [client, provider, peer] = roots(first).ok_or("expected three private roots")?;
    let resident = free
        .checked_sub(3 * REQUIRED)
        .ok_or("insufficient private frames")?;
    let ticks = wait
        .strip_prefix("waiting ticks=")
        .and_then(decimal)
        .filter(|n| (1..65_536).contains(n))
        .ok_or("invalid remaining client budget")?;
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
