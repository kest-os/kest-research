//! One fixed project, the same ordered operands and the same expectations
//! for each implementation of grep and wc.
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
pub enum Tool {
    Grep(&'static str),
    Wc,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Grep(_) => "grep",
            Self::Wc => "wc",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Case {
    pub name: &'static str,
    pub tool: Tool,
    pub paths: &'static [&'static str],
}

const fn case(name: &'static str, pattern: &'static str, paths: &'static [&'static str]) -> Case {
    Case {
        name,
        tool: Tool::Grep(pattern),
        paths,
    }
}

const PROJECT: &[&str] = &["t/a.c", "src/b.c", "src/a.c"];
const REPEAT: &[&str] = &["src/b.c", "t/a.c", "src/b.c"];

pub const CASES: [Case; 7] = [
    case("match", "tick(", PROJECT),
    case("none", "tick[", &["src/a.c", "src/b.c", "t/a.c"]),
    case("missing", "tick(", &["x.c"]),
    case("denied", "tick(", &["private"]),
    case("continue", "tick(", &["t/a.c", "x.c", "src/a.c"]),
    case("denied-first", "tick(", &["private", "src/b.c", "src/a.c"]),
    case("repeat", "return", REPEAT),
];

const fn wc(name: &'static str, paths: &'static [&'static str]) -> Case {
    Case {
        name,
        tool: Tool::Wc,
        paths,
    }
}

pub const WC_CASES: [Case; 8] = [
    wc("count", PROJECT),
    wc("repeat", REPEAT),
    wc("denied", &["private"]),
    wc("missing", &["x.c"]),
    wc("denied-first", &["private", "t/a.c"]),
    wc("below-limit", &["t/a.c", "x.c"]),
    wc("exact-limit", &["t/a.c", "xx.c"]),
    wc("over-limit", &["t/a.c", "xxx.c"]),
];

pub const ARGUMENT_BYTES: usize = 8 + 3 * 8 + 3;

fn input(path: &str) -> Result<&'static [u8], u64> {
    match TREE.iter().find(|(name, _)| *name == path) {
        Some(("private", _)) => Err(u64::MAX),
        None => Err(u64::MAX - 4),
        Some((_, bytes)) => {
            assert!(bytes.len() <= 64);
            Ok(bytes)
        }
    }
}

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
                && program.len() + ARGUMENT_BYTES <= observe::PAGE
        );
        assert_eq!(
            u32::from_le_bytes(program[4..8].try_into().unwrap()) as usize,
            program.len() - 8
        );
        let mut bundle = program.to_vec();
        bundle.extend(match self.tool {
            Tool::Grep(pattern) => slot(pattern),
            Tool::Wc => [0; 8],
        });
        assert!((1..=3).contains(&self.paths.len()));
        let mut lengths = [0; 3];
        for (i, path) in self.paths.iter().enumerate() {
            bundle.extend(slot(path));
            lengths[i] = input(path).map_or(0, |data| data.len() as u8);
        }
        bundle.resize(program.len() + ARGUMENT_BYTES - lengths.len(), 0);
        bundle.extend(lengths);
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

const OUTPUT_LIMIT: usize = 64;

// Model the complete Linux result, including any final byte Kest refuses.
#[derive(Default)]
pub struct Expected {
    pub calls: Vec<observe::search::Call>,
    pub status: u32,
    output: Vec<u8>,
}

impl Expected {
    pub(super) fn guest_status(&self) -> u32 {
        if self.output.len() > OUTPUT_LIMIT {
            3
        } else {
            self.status
        }
    }

    fn write(&mut self, text: &str, error: bool) {
        for byte in text.bytes() {
            let tagged = if error { byte | 128 } else { byte };
            let reply = if self.output.len() < OUTPUT_LIMIT {
                0
            } else {
                2
            };
            self.calls
                .push(observe::search::Call::Append(tagged, reply));
            self.output.push(tagged);
        }
    }

    fn accepted(&self) -> &[u8] {
        &self.output[..self.output.len().min(OUTPUT_LIMIT)]
    }

    fn summary(&self) -> String {
        if self.output.len() > OUTPUT_LIMIT {
            return "Output full. Final byte refused after 64 accepted.".into();
        }
        format!(
            "stdout {:?}, stderr {:?}.",
            self.stream(false),
            self.stream(true)
        )
    }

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
        let mut expected = Expected::default();
        let mut found = false;
        let mut failed = false;
        let (mut lines, mut words) = (0, 0);
        for &path in self.paths {
            let data = input(path);
            let answer = data.map(|bytes| {
                let mut padded = [0; 64];
                padded[..bytes.len()].copy_from_slice(bytes);
                padded
            });
            expected
                .calls
                .push(Call::Read(u64::from_le_bytes(slot(path)), answer));
            let bytes = match data {
                Err(code) => {
                    failed = true;
                    let reason = if code == u64::MAX {
                        "Permission denied"
                    } else {
                        "No such file or directory"
                    };
                    expected.write(
                        &format!("{}: fopen {path}: {reason}\n", self.tool.name()),
                        true,
                    );
                    continue;
                }
                Ok(bytes) => bytes,
            };
            let text = std::str::from_utf8(bytes).unwrap();
            match self.tool {
                Tool::Grep(pattern) => {
                    if text.lines().any(|line| line.contains(pattern)) {
                        found = true;
                        expected.write(&format!("{path}\n"), false);
                    }
                }
                Tool::Wc => {
                    // These three fixed ASCII files have no other sbase separators.
                    let nl = text.matches('\n').count();
                    let nw = text.split_whitespace().count();
                    lines += nl;
                    words += nw;
                    expected.write(&format!("{nl} {nw} {path}\n"), false);
                }
            }
        }
        expected.status = match self.tool {
            Tool::Grep(_) if failed => 2,
            Tool::Grep(_) => u32::from(!found),
            Tool::Wc => {
                if self.paths.len() > 1 {
                    expected.write(&format!("{lines} {words} total\n"), false);
                }
                u32::from(failed)
            }
        };
        // Only the final newline of the over-limit case may be refused.
        assert!(
            expected.output.len() <= OUTPUT_LIMIT
                || (matches!(self.tool, Tool::Wc)
                    && expected.output.len() == OUTPUT_LIMIT + 1
                    && expected.output.last() == Some(&b'\n'))
        );
        expected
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
                &super::output_record(root, expected.accepted()),
                &format!("exit value={}", expected.guest_status()),
                &format!("reclaimed frames={} available={available}", super::REQUIRED),
                "test check program-search ok",
                "halt",
            ],
        )?;
        Ok(super::Verified {
            summaries: vec![format!(
                "Exit {}. {} 6 private frames reclaimed, 0 held.",
                expected.guest_status(),
                expected.summary()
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

#[test]
fn wc_counts_only_granted_bytes_and_preserves_operand_order() {
    let expected = [
        (
            0,
            "1 10 t/a.c\n2 11 src/b.c\n2 13 src/a.c\n5 34 total\n",
            "",
        ),
        (
            0,
            "2 11 src/b.c\n1 10 t/a.c\n2 11 src/b.c\n5 32 total\n",
            "",
        ),
        (1, "", "wc: fopen private: Permission denied\n"),
        (1, "", "wc: fopen x.c: No such file or directory\n"),
        (
            1,
            "1 10 t/a.c\n1 10 total\n",
            "wc: fopen private: Permission denied\n",
        ),
    ];
    assert_eq!(WC_CASES.len(), expected.len() + 3);
    for (case, (code, out, err)) in WC_CASES.into_iter().zip(expected) {
        let actual = case.expected();
        assert_eq!(actual.status, code);
        assert_eq!(actual.stream(false), out);
        assert_eq!(actual.stream(true), err);
    }
}

#[test]
fn wc_distinguishes_a_full_buffer_from_a_refused_final_newline() {
    for (case, (size, missing)) in
        WC_CASES[5..]
            .iter()
            .zip([(63, "x.c"), (64, "xx.c"), (65, "xxx.c")])
    {
        let actual = case.expected();
        assert_eq!(actual.status, 1);
        assert_eq!(actual.output.len(), size);
        assert_eq!(actual.stream(false), "1 10 t/a.c\n1 10 total\n");
        assert_eq!(
            actual.stream(true),
            format!("wc: fopen {missing}: No such file or directory\n")
        );
        let refused = size == 65;
        assert_eq!(actual.guest_status(), if refused { 3 } else { 1 });
        let observe::search::Call::Append(b'\n', reply) = actual.calls.last().unwrap() else {
            panic!("expected the final newline");
        };
        assert_eq!(*reply, if refused { 2 } else { 0 });
        assert_eq!(actual.accepted().len(), size.min(64));
        assert_eq!(actual.accepted().ends_with(b"\n"), !refused);
    }
}

#[test]
fn operand_lengths_exclude_padding_and_disclose_nothing_on_denial() {
    let program = b"KEX1\x01\0\0\0\x90";
    for (case, lengths) in [
        (CASES[0], [54, 53, 50]),
        (WC_CASES[1], [53, 54, 53]),
        (WC_CASES[4], [0, 54, 0]),
        (WC_CASES[7], [54, 0, 0]),
    ] {
        let bundle = case.scenario("test", program).bundle.unwrap();
        assert_eq!(&bundle[program.len() + 32..], &lengths);
    }
}
