//! What each boot must show.

use crate::build::Image;
use crate::qemu::{self, End, Guest, Outcome, Step};
use crate::{observe, qemu::MEMORY_MIB};
use std::path::Path;

pub struct Scenario {
    pub name: String,
    pub image: Image,
    pub bundle: Bundle,
    pub memory_mib: u32,
    pub fault: Option<String>,
    script: &'static [Step],
    expect: Expect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bundle {
    /// Every program, with the shell in charge.
    Shell,
    /// Every program, with `check` in charge.
    Check,
    /// A page that is not a bundle.
    Garbage,
    /// A valid header whose first program lies outside the file.
    Truncated,
    Missing,
}

impl Bundle {
    pub const ALL: [Self; 5] = [
        Self::Shell,
        Self::Check,
        Self::Garbage,
        Self::Truncated,
        Self::Missing,
    ];
}

enum Expect {
    /// These texts appear in this order, the machine stops with this code
    /// and every frame and object was given back.
    Stops {
        code: u64,
        texts: &'static [&'static str],
    },
    /// `check` reports at least this many passing checks and no other.
    Checks(usize),
    /// The kernel refuses to boot.
    Reject(&'static str),
    /// The fault announced by the test image is what it reports.
    Fault,
}

fn scenario(name: &str, bundle: Bundle, expect: Expect) -> Scenario {
    Scenario {
        name: name.into(),
        image: Image::Kernel,
        bundle,
        memory_mib: MEMORY_MIB,
        fault: None,
        script: &[],
        expect,
    }
}

const PROMPT: &str = "kest> ";

/// Every boot of the ordinary image.
pub fn all() -> Vec<Scenario> {
    vec![
        Scenario {
            script: &[(PROMPT, "help\r"), (PROMPT, "exit\r")],
            ..scenario(
                "boot",
                Bundle::Shell,
                Expect::Stops {
                    code: 0,
                    texts: &["kest: memory frames=", "Kest. Type", "Ctrl-C stops"],
                },
            )
        },
        Scenario {
            script: &[
                (PROMPT, "hello world\r"),
                (PROMPT, "lines < sample\r"),
                (PROMPT, "nosuch\r"),
                (PROMPT, "exit 7\r"),
            ],
            ..scenario(
                "programs",
                Bundle::Shell,
                Expect::Stops {
                    code: 7,
                    texts: &["Hello, world.\n", SAMPLE_COUNTS, "nosuch: not found\n"],
                },
            )
        },
        // A crash, a runaway program and one that takes all it can get
        // leave the shell exactly as they found it.
        Scenario {
            script: &[
                (PROMPT, "crash\r"),
                (PROMPT, "spin\r"),
                ("Spinning. Press Ctrl-C.\n", "\u{3}"),
                (PROMPT, "greedy\r"),
                (PROMPT, "crash\r"),
                (PROMPT, "hello\r"),
                (PROMPT, "exit\r"),
            ],
            ..scenario(
                "recovery",
                Bundle::Shell,
                Expect::Stops {
                    code: 0,
                    texts: &[
                        "crash: fault 14 at 0x",
                        "address 0xdead0000\n",
                        "spin: stopped\n",
                        "Got ",
                        "crash: fault 14 at 0x",
                        "Hello from user space.\n",
                    ],
                },
            )
        },
        // The console driver ends while a program runs. The next one still
        // stops the program, and a Ctrl-C at the prompt stops nothing.
        Scenario {
            script: &[
                (PROMPT, "spin\r"),
                ("Spinning. Press Ctrl-C.\n", "\u{1c}"),
                ("init: restarted the console\n", "\u{3}"),
                (PROMPT, "\u{3}hello\r"),
                (PROMPT, "exit\r"),
            ],
            ..scenario(
                "console-restart",
                Bundle::Shell,
                Expect::Stops {
                    code: 0,
                    texts: &["spin: stopped\n", "Hello from user space.\n"],
                },
            )
        },
        // Type ahead, faster than any program reads.
        Scenario {
            script: &[(PROMPT, "hello a\rhello b\rhello c\rexit 3\r")],
            ..scenario(
                "typed-ahead",
                Bundle::Shell,
                Expect::Stops {
                    code: 3,
                    texts: &["Hello, a.\n", "Hello, b.\n", "Hello, c.\n"],
                },
            )
        },
        scenario("checks", Bundle::Check, Expect::Checks(12)),
        Scenario {
            memory_mib: 5120,
            script: &[(PROMPT, "hello\r"), (PROMPT, "exit\r")],
            ..scenario(
                "memory-above-4-gib",
                Bundle::Shell,
                Expect::Stops {
                    code: 0,
                    texts: &["Hello from user space.\n"],
                },
            )
        },
        scenario(
            "bundle-missing",
            Bundle::Missing,
            Expect::Reject("missing-module"),
        ),
        scenario("bundle-garbage", Bundle::Garbage, Expect::Reject("bundle")),
        scenario(
            "bundle-truncated",
            Bundle::Truncated,
            Expect::Reject("bundle"),
        ),
    ]
}

/// The file `sample` and what `wc` says about it.
pub const SAMPLE: &str = "one two  three\n\tfour\n\nfive six\x0bseven\nno newline";
const SAMPLE_COUNTS: &str = "4 9 47\n";

/// The faults the test image knows, one boot each.
pub fn faults(names: &[&str]) -> Vec<Scenario> {
    names
        .iter()
        .map(|name| Scenario {
            image: Image::TestImage,
            fault: Some((*name).into()),
            ..scenario(&format!("fault-{name}"), Bundle::Shell, Expect::Fault)
        })
        .collect()
}

pub struct Failure {
    pub reason: String,
    pub outcome: Option<Outcome>,
}

/// What a passing scenario is worth mentioning.
#[derive(Default)]
pub struct Verified {
    pub checks: Vec<String>,
    pub notes: Vec<String>,
}

impl Scenario {
    pub fn run(
        &self,
        kernel: &Path,
        layout: &observe::Layout,
        build_id: &str,
        bundle: Option<&[u8]>,
    ) -> Result<Verified, Failure> {
        let guest = Guest {
            name: &self.name,
            kernel,
            bundle,
            memory_mib: self.memory_mib,
            fault: self.fault.as_deref(),
            accelerated: false,
        };
        // A rejected boot may still use the loader's tables.
        let inspect = !matches!(self.expect, Expect::Reject(_));
        let outcome = qemu::boot(&guest, self.script, |monitor, dump, _| {
            if inspect {
                observe::kernel_mappings(layout, &self.name, monitor, dump)?;
            }
            Ok(())
        })
        .map_err(|error| Failure {
            reason: error.to_string(),
            outcome: None,
        })?;
        let verdict = match &outcome.end {
            End::Halted if outcome.steps == self.script.len() => {
                self.verify(&outcome.text, build_id)
            }
            End::Halted => Err(format!(
                "halted after {} of {} steps",
                outcome.steps,
                self.script.len()
            )),
            End::Failed(reason) => Err(reason.clone()),
            end => Err(format!("did not halt ({end:?})")),
        };
        verdict.map_err(|reason| Failure {
            reason,
            outcome: Some(outcome),
        })
    }

    fn verify(&self, text: &str, build_id: &str) -> Result<Verified, String> {
        match &self.expect {
            Expect::Stops { code, texts } => {
                let mut rest = text;
                for expected in *texts {
                    let at = rest
                        .find(expected)
                        .ok_or_else(|| format!("missing `{}`", expected.trim_end()))?;
                    rest = &rest[at + expected.len()..];
                }
                stopped(text, *code)?;
                Ok(Verified::default())
            }
            Expect::Checks(least) => {
                let verified = checks(text)?;
                if verified.checks.len() < *least {
                    return Err(format!("only {} checks ran", verified.checks.len()));
                }
                stopped(text, 0)?;
                Ok(verified)
            }
            Expect::Reject(reason) => {
                let expected = format!("kest: boot\nkest: reject {reason}\n");
                // A bundle is only read after memory has been reported.
                let mut lines = text
                    .lines()
                    .filter(|line| !line.starts_with("kest: memory "));
                if lines.by_ref().eq(expected.lines()) {
                    Ok(Verified::default())
                } else {
                    Err(format!("expected only `reject {reason}`"))
                }
            }
            Expect::Fault => {
                let name = self.fault.as_deref().unwrap_or_default();
                fault(text, name, build_id)?;
                Ok(Verified::default())
            }
        }
    }
}

/// The end of an orderly run: nothing is still held.
fn stopped(text: &str, code: u64) -> Result<(), String> {
    let expected = format!("\nkest: stop code={code} held frames=0 objects=0\nkest: halt\n");
    if text.ends_with(&expected) {
        Ok(())
    } else {
        Err(format!(
            "expected `{}`",
            expected.trim().replace('\n', "`, `")
        ))
    }
}

fn checks(text: &str) -> Result<Verified, String> {
    let mut verified = Verified::default();
    for line in text.lines() {
        if let Some(check) = line.strip_prefix("check ") {
            match check.strip_suffix(" ok") {
                Some(name) => verified.checks.push(name.into()),
                None => return Err(line.into()),
            }
        }
        if line.starts_with("measured ") {
            verified.notes.push(line.into());
        }
    }
    let summary = format!("checks passed={} failed=0", verified.checks.len());
    if text.lines().any(|line| line == summary) {
        Ok(verified)
    } else {
        Err("the summary does not match the checks".into())
    }
}

/// The report must match the announcement word for word.
fn fault(text: &str, name: &str, build_id: &str) -> Result<(), String> {
    let mut lines = text.lines().filter(|line| !line.is_empty());
    let announced = format!("kest: test fault {name} expects ");
    let reported = format!("kest: fatal build={build_id} phase=ready ");
    let (Some("kest: boot"), Some(announcement), Some(report), None) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return Err("expected an announcement and one report".into());
    };
    let expected = announcement
        .strip_prefix(&announced)
        .ok_or("the fault was not announced")?;
    let found = report.strip_prefix(&reported).ok_or("no fatal report")?;
    if expected == found {
        Ok(())
    } else {
        Err(format!("expected {expected}, reported {found}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "kest: boot\nhi\n\nkest: stop code=0 held frames=0 objects=0\nkest: halt\n";

    #[test]
    fn a_leak_a_wrong_code_or_later_output_fails_the_run() {
        assert!(stopped(GOOD, 0).is_ok());
        assert!(stopped(GOOD, 1).is_err());
        assert!(stopped(&GOOD.replace("frames=0", "frames=1"), 0).is_err());
        assert!(stopped(&GOOD.replace("objects=0", "objects=2"), 0).is_err());
        assert!(stopped(&format!("{GOOD}more\n"), 0).is_err());
    }

    #[test]
    fn a_failed_or_missing_check_cannot_pass() {
        let text = "check a ok\ncheck b ok\nmeasured x\nchecks passed=2 failed=0\n";
        let verified = checks(text).ok().unwrap();
        assert_eq!(verified.checks, ["a", "b"]);
        assert_eq!(verified.notes, ["measured x"]);
        for bad in [
            text.replace("b ok", "b failed: x (0x1)"),
            text.replace("check b ok\n", ""),
            text.replace("failed=0", "failed=1"),
            text.replace("checks passed", "x"),
        ] {
            assert!(checks(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_fault_must_be_the_one_announced() {
        let text = "kest: boot\nkest: test fault x expects exception vector=6 rip=1\n\n\
                    kest: fatal build=ab phase=ready exception vector=6 rip=1\n";
        assert!(fault(text, "x", "ab").is_ok());
        assert!(fault(text, "y", "ab").is_err());
        assert!(fault(text, "x", "cd").is_err());
        assert!(fault(&text.replace("rip=1\n\n", "rip=2\n\n"), "x", "ab").is_err());
        assert!(fault(&format!("{text}{text}"), "x", "ab").is_err());
    }

    #[test]
    fn scenarios_have_distinct_valid_names_and_the_sample_is_counted_right() {
        let names: Vec<String> = all().into_iter().map(|s| s.name).collect();
        let unique: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
        assert!(names.iter().all(|name| qemu::is_name(name)));
        let lines = SAMPLE.matches('\n').count();
        let words = SAMPLE
            .split(|c: char| c.is_ascii_whitespace() || c == '\x0b')
            .filter(|word| !word.is_empty())
            .count();
        assert_eq!(format!("{lines} {words} {}\n", SAMPLE.len()), SAMPLE_COUNTS);
    }
}
