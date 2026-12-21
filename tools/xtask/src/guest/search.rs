//! One fixed project, the same ordered operands and the same expectations
//! for each implementation of the project search.
use super::{Expect, Image, MEMORY_MIB, Scenario, observe, qemu};

pub const TREE: [(&str, &[u8]); 4] = [
    (
        "src/a.c",
        include_bytes!("../../../../user/search/tree/src/a.c"),
    ),
    (
        "src/b.c",
        include_bytes!("../../../../user/search/tree/src/b.c"),
    ),
    (
        "t/a.c",
        include_bytes!("../../../../user/search/tree/t/a.c"),
    ),
    ("private", b"tick(private)\n"),
];

#[derive(Clone, Copy)]
pub struct Case {
    pub name: &'static str,
    pub pattern: &'static str,
    pub paths: &'static [&'static str],
}

const fn case(name: &'static str, pattern: &'static str, paths: &'static [&'static str]) -> Case {
    Case {
        name,
        pattern,
        paths,
    }
}

pub const CASES: [Case; 7] = [
    case("match", "tick(", &["t/a.c", "src/b.c", "src/a.c"]),
    case("none", "tick[", &["src/a.c", "src/b.c", "t/a.c"]),
    case("missing", "tick(", &["x.c"]),
    case("denied", "tick(", &["private"]),
    case("continue", "tick(", &["t/a.c", "x.c", "src/a.c"]),
    case("denied-first", "tick(", &["private", "src/b.c", "src/a.c"]),
    case("repeat", "return", &["src/b.c", "t/a.c", "src/b.c"]),
];

fn slot(s: &str) -> [u8; 8] {
    assert!((1..8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()));
    let mut bytes = [0; 8];
    bytes[..s.len()].copy_from_slice(s.as_bytes());
    bytes
}

impl Case {
    pub fn scenario(self, kind: &str, program: &[u8]) -> Scenario {
        assert!(
            program.starts_with(b"KEX1")
                && program.len() >= 8
                && program.len() + 32 <= observe::PAGE
        );
        assert_eq!(
            u32::from_le_bytes(program[4..8].try_into().unwrap()) as usize,
            program.len() - 8
        );
        let mut bundle = program.to_vec();
        bundle.extend(slot(self.pattern));
        assert!((1..=3).contains(&self.paths.len()));
        for path in self.paths {
            bundle.extend(slot(path));
        }
        bundle.resize(program.len() + 32, 0);
        let size = (bundle.len() - 8) as u32;
        bundle[4..8].copy_from_slice(&size.to_le_bytes());
        Scenario {
            name: format!("program-search-{kind}-{}", self.name),
            image: Image::TestImage,
            bundle: Some(bundle),
            purpose: qemu::Purpose::Data,
            rsp: observe::USER_STACK,
            stack: &[],
            memory_mib: MEMORY_MIB,
            expect: Expect::Search(self),
        }
    }
}

pub struct Expected {
    pub calls: Vec<observe::search::Call>,
    pub status: u32,
    output: Vec<u8>,
}

impl Expected {
    pub fn stream(&self, error: bool) -> String {
        self.output
            .iter()
            .filter(|&&b| (b >= 128) == error)
            .map(|b| char::from(b & 127))
            .collect()
    }
}

impl Case {
    pub fn expected(self) -> Expected {
        use observe::search::Call;
        let mut calls = Vec::new();
        let mut output = Vec::new();
        let mut found = false;
        let mut failed = false;
        for &path in self.paths {
            let data = TREE.iter().find(|(name, _)| *name == path);
            let (answer, text) = match data {
                Some(("private", _)) => (
                    Err(u64::MAX),
                    format!("grep: fopen {path}: Permission denied\n"),
                ),
                None => (
                    Err(u64::MAX - 4),
                    format!("grep: fopen {path}: No such file or directory\n"),
                ),
                Some((_, bytes)) => {
                    let mut padded = [0; 64];
                    padded[..bytes.len()].copy_from_slice(bytes);
                    let matches = std::str::from_utf8(bytes)
                        .unwrap()
                        .lines()
                        .any(|line| line.contains(self.pattern));
                    found |= matches;
                    (
                        Ok(padded),
                        if matches {
                            format!("{path}\n")
                        } else {
                            String::new()
                        },
                    )
                }
            };
            let error = answer.is_err();
            failed |= error;
            calls.push(Call::Read(u64::from_le_bytes(slot(path)), answer));
            for byte in text.bytes() {
                let tagged = if error { byte | 128 } else { byte };
                output.push(tagged);
                calls.push(Call::Append(tagged));
            }
        }
        Expected {
            calls,
            output,
            status: if failed {
                2
            } else if found {
                0
            } else {
                1
            },
        }
    }

    pub(super) fn judge(self, lines: &[&str], available: u64) -> Result<super::Verified, String> {
        let root = lines
            .first()
            .and_then(|s| root(s))
            .ok_or("invalid search root")?;
        let expected = self.expected();
        let left = available
            .checked_sub(super::REQUIRED)
            .ok_or("too few search frames")?;
        super::exactly(
            lines,
            &[
                &format!("search root={root:016x} available={left}"),
                &super::output_record(root, &expected.output),
                &format!("exit value={}", expected.status),
                &format!("reclaimed frames={} available={available}", super::REQUIRED),
                "test check program-search ok",
                "halt",
            ],
        )?;
        Ok(super::Verified {
            summaries: vec![format!(
                "Exit {}. stdout {:?}, stderr {:?}. 6 private frames reclaimed, 0 held.",
                expected.status,
                expected.stream(false),
                expected.stream(true)
            )],
            ..super::Verified::default()
        })
    }
}

pub(super) fn root(record: &str) -> Option<u64> {
    let (name, _) = record
        .strip_prefix("search root=")?
        .split_once(" available=")?;
    super::root_address(name, MEMORY_MIB)
}

#[test]
fn project_search_preserves_path_order_and_distinguishes_both_errors() {
    let missing = "grep: fopen x.c: No such file or directory\n";
    let denied = "grep: fopen private: Permission denied\n";
    let expected = [
        (0, "t/a.c\nsrc/a.c\n", ""),
        (1, "", ""),
        (2, "", missing),
        (2, "", denied),
        (2, "t/a.c\nsrc/a.c\n", missing),
        (2, "src/a.c\n", denied),
        (0, "src/b.c\nt/a.c\nsrc/b.c\n", ""),
    ];
    for (case, (code, out, err)) in CASES.into_iter().zip(expected) {
        let actual = case.expected();
        assert!(actual.output.len() <= 64);
        assert_eq!(actual.status, code);
        assert_eq!(actual.stream(false), out);
        assert_eq!(actual.stream(true), err);
    }
}

#[test]
fn search_charges_and_output_belong_to_the_one_prepared_root() {
    let lines = [
        "search root=0000000000009000 available=94",
        "output root=0000000000009000 hex=742f612e630a7372632f612e630a",
        "exit value=0",
        "reclaimed frames=6 available=100",
        "test check program-search ok",
        "halt",
    ];
    assert!(CASES[0].judge(&lines, 100).is_ok());
    for (index, wrong) in [
        (0, "search root=0000000000009000 available=95"),
        (
            1,
            "output root=000000000000a000 hex=742f612e630a7372632f612e630a",
        ),
        (1, "output root=0000000000009000 hex=742f612e630a"),
        (2, "exit value=2"),
        (3, "reclaimed frames=6 available=99"),
    ] {
        let mut bad = lines;
        bad[index] = wrong;
        assert!(CASES[0].judge(&bad, 100).is_err());
    }
}
