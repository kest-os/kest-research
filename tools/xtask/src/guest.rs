//! Guest scenarios: what to boot and what the kernel must report.
//!
//! A scenario passes only if the kernel's records are exactly the expected
//! ones, in order, with nothing missing, nothing extra and no stray token,
//! and the emulator confirms that the CPU halted afterwards. This module is
//! the definition of the record formats: a record is valid if and only if
//! the functions here accept it.
//!
//! Two values are computed here, independently of the kernel: the checksum
//! of the bundle, and the build ID that every fatal report must carry.

pub mod locate;
pub mod prompt;
pub mod search;
mod service;
mod storage;
mod workload;

use crate::build::Image;
use crate::observe::{self, Counts, Inspection, Pair, Peer, Stop};
use crate::qemu::{self, Clock, End, Guest, MEMORY_MIB, Outcome};
use std::path::Path;

pub struct Scenario {
    pub name: String,
    pub image: Image,
    bundle: Option<Vec<u8>>,
    purpose: qemu::Purpose,
    /// Expected user stack pointer when the program stops.
    rsp: u64,
    /// Expected bytes at the bottom of the program stack. The rest must be zero.
    stack: &'static [u8],
    memory_mib: u32,
    expect: Expect,
}

enum Expect {
    Prompt([u8; 2]),
    Session(&'static [u8], Vec<prompt::Command>, &'static [Stop]),
    Service(u32),
    ServiceRecovery,
    Workloads,
    Storage(storage::Case),
    Search(search::Case),
    /// A complete boot.
    Boot,
    SerialNumbers,
    /// Code length and how the program must end.
    Program(usize, Stop),
    /// A timer stop followed by the built example in the same boot.
    Recovery,
    /// Both programs are prepared before either runs.
    Resident(Pair),
    /// A rejection, for one of these reasons.
    Reject(&'static [&'static str]),
    /// The test image lists its tests and passes every check.
    Checks,
    /// The test image announces this fault and then reports exactly it.
    Fault(String),
}

impl Expect {
    fn clock(&self) -> Clock {
        match self {
            Self::Boot | Self::Reject(_) | Self::SerialNumbers | Self::Fault(_) => Clock::Host,
            _ => Clock::Instructions,
        }
    }
}

/// A plain data bundle, with the same inspection for manual runs and tests.
pub fn boot(name: &str, image: Image, bundle: Vec<u8>) -> Scenario {
    Scenario {
        name: name.into(),
        image,
        bundle: Some(bundle),
        purpose: qemu::Purpose::Data,
        rsp: observe::USER_STACK,
        stack: &[],
        memory_mib: MEMORY_MIB,
        expect: match image {
            Image::Kernel => Expect::Boot,
            Image::TestImage => Expect::Checks,
        },
    }
}

/// A selected program in the test image runs after the built-in loop.
pub fn recovery(example: &[u8]) -> Scenario {
    Scenario {
        name: "program-recovery".into(),
        image: Image::TestImage,
        bundle: Some(example.to_vec()),
        purpose: qemu::Purpose::Program,
        rsp: observe::USER_STACK,
        stack: &[],
        memory_mib: MEMORY_MIB,
        expect: Expect::Recovery,
    }
}

/// Every scenario that needs no knowledge of what the test image contains.
pub fn scenarios(bundle: &[u8], example: &[u8], rust: &[u8]) -> Vec<Scenario> {
    // Page-fault error bits from the CPU, independent of the kernel.
    const PROTECTION: u32 = 1;
    const WRITE: u32 = 1 << 1;
    const USER: u32 = 1 << 2;
    const FETCH: u32 = 1 << 4;
    const STACK_BASE: u64 = 0x3000;
    // The five-byte MOV and CALL put the exit instruction at offset 10.
    // RET restores RSP but leaves that address in the top stack slot.
    const RUST_STACK: [u8; observe::PAGE] = {
        let mut stack = [0; observe::PAGE];
        *stack.last_chunk_mut().unwrap() = (observe::USER_ENTRY + 10).to_le_bytes();
        stack
    };

    let scenario = |name: &str, image, bundle: Option<Vec<u8>>, memory_mib, expect| Scenario {
        name: name.to_owned(),
        image,
        bundle,
        purpose: qemu::Purpose::Data,
        rsp: observe::USER_STACK,
        stack: &[],
        memory_mib,
        expect,
    };
    let program = |name: &str, bytes: &[u8], expect| Scenario {
        purpose: qemu::Purpose::Program,
        ..scenario(
            name,
            Image::Kernel,
            Some(bytes.to_vec()),
            MEMORY_MIB,
            expect,
        )
    };
    let run = |name, code: &[u8], stop| {
        let length = u32::try_from(code.len()).unwrap().to_le_bytes();
        let file = [b"KEX1".as_slice(), &length, code].concat();
        program(name, &file, Expect::Program(code.len(), stop))
    };
    let session = |name: &str, files: Vec<prompt::Command>, commands, stops| Scenario {
        purpose: qemu::Purpose::Session,
        ..scenario(
            name,
            Image::Kernel,
            Some(prompt::bundle(&files).unwrap()),
            MEMORY_MIB,
            Expect::Session(commands, files, stops),
        )
    };
    let plain = |name, files: &[&[u8]], commands, stops| {
        let files = files
            .iter()
            .map(|file| prompt::Command {
                file: file.to_vec(),
                input: None,
            })
            .collect();
        session(name, files, commands, stops)
    };
    let pattern = |length: usize| (0..length).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
    let reader = |input| prompt::Command {
        file: observe::prompt::READER.to_vec(),
        input,
    };
    let relaunch = |name, length, stops| {
        session(
            name,
            vec![reader(Some(pattern(length))), reader(None)],
            b"12",
            stops,
        )
    };
    let storage = |name, case| {
        scenario(
            name,
            Image::TestImage,
            Some(b"storage".to_vec()),
            MEMORY_MIB,
            Expect::Storage(case),
        )
    };
    // Pad the example with NOPs to the largest supported program size.
    let mut full = example.to_vec();
    full.resize(4096, 0x90);
    full[4..8].copy_from_slice(&4088u32.to_le_bytes());
    vec![
        boot("boot", Image::Kernel, bundle.to_vec()),
        boot("program-as-data", Image::Kernel, example.to_vec()),
        program(
            "program-example",
            example,
            Expect::Program(7, Stop::Exit(42)),
        ),
        Scenario {
            stack: &RUST_STACK,
            ..program(
                "program-rust",
                rust,
                Expect::Program(rust.len().saturating_sub(8), Stop::Exit(55)),
            )
        },
        program(
            "program-fills-a-page",
            &full,
            Expect::Program(4088, Stop::Exit(42)),
        ),
        Scenario {
            rsp: 0,
            ..program(
                "program-forced-stop",
                observe::LOOP,
                Expect::Program(8, Stop::Deadline),
            )
        },
        recovery(example),
        storage("program-storage-17", storage::Case::Read(service::INPUT_17)),
        storage("program-storage-29", storage::Case::Read(service::INPUT_29)),
        storage("program-storage-0", storage::Case::Read(service::INPUT_0)),
        storage("program-storage-missing", storage::Case::Missing),
        storage("program-storage-short", storage::Case::Short),
        storage("program-storage-interrupt", storage::Case::Interrupt),
        scenario(
            "program-service-workloads",
            Image::TestImage,
            Some([service::INPUT_29.as_slice(), service::INPUT_17].concat()),
            MEMORY_MIB,
            Expect::Workloads,
        ),
        scenario(
            "program-service-recovery",
            Image::TestImage,
            Some(service::recovery_input()),
            MEMORY_MIB,
            Expect::ServiceRecovery,
        ),
        scenario(
            "program-service-17",
            Image::TestImage,
            Some(service::INPUT_17.to_vec()),
            MEMORY_MIB,
            Expect::Service(17),
        ),
        scenario(
            "program-service-29",
            Image::TestImage,
            Some(service::INPUT_29.to_vec()),
            MEMORY_MIB,
            Expect::Service(29),
        ),
        scenario(
            "program-service-0",
            Image::TestImage,
            Some(service::INPUT_0.to_vec()),
            MEMORY_MIB,
            Expect::Service(0),
        ),
        plain(
            "program-session",
            &[example, rust],
            b"12",
            &[Stop::Exit(42), Stop::Exit(55)],
        ),
        plain(
            "program-session-reverse",
            &[example, rust],
            b"21",
            &[Stop::Exit(55), Stop::Exit(42)],
        ),
        plain(
            "program-session-repeat",
            &[example, rust, b"KEX1\x02\0\0\0\xcd\x80"],
            b"323",
            &[Stop::Exit(0), Stop::Exit(55), Stop::Exit(0)],
        ),
        plain(
            "program-session-recovery",
            &[
                b"KEX1\x02\0\0\0\x0f\x0b",
                b"KEX1\x02\0\0\0\xeb\xfe",
                example,
            ],
            b"123",
            &[
                Stop::Fault {
                    vector: 6,
                    rip: observe::USER_ENTRY,
                },
                Stop::Deadline,
                Stop::Exit(42),
            ],
        ),
        session(
            "program-session-input",
            [pattern(129), vec![], vec![0xff; 64]]
                .map(|input| reader(Some(input)))
                .into(),
            b"312",
            &[Stop::Exit(0), Stop::Exit(1), Stop::Exit(0)],
        ),
        relaunch(
            "program-session-input-exit",
            61,
            &[Stop::Exit(61), Stop::Exit(u32::MAX)],
        ),
        relaunch(
            "program-session-input-fault",
            62,
            &[
                Stop::Fault {
                    vector: 6,
                    rip: observe::USER_ENTRY + 27,
                },
                Stop::Exit(u32::MAX),
            ],
        ),
        relaunch(
            "program-session-input-deadline",
            63,
            &[Stop::Deadline, Stop::Exit(u32::MAX)],
        ),
        Scenario {
            purpose: qemu::Purpose::Session,
            ..scenario(
                "program-session-input-truncated",
                Image::Kernel,
                Some([example, b"KIN1\x02\0\0\0x"].concat()),
                MEMORY_MIB,
                Expect::Reject(&["input-length"]),
            )
        },
        plain(
            "program-session-unknown",
            &[example, rust],
            b"31",
            &[Stop::Exit(42)],
        ),
        Scenario {
            purpose: qemu::Purpose::Session,
            ..scenario(
                "program-session-truncated",
                Image::Kernel,
                Some([example, &rust[..rust.len() - 1]].concat()),
                MEMORY_MIB,
                Expect::Reject(&["program-length"]),
            )
        },
        scenario(
            "program-prompt",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Prompt(*b"fr"),
        ),
        scenario(
            "program-prompt-unknown",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Prompt(*b"?r"),
        ),
        scenario(
            "program-output-limit",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Resident(Pair::Output(observe::output::Case::Limit)),
        ),
        scenario(
            "program-output-deadline",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Resident(Pair::Output(observe::output::Case::Deadline)),
        ),
        scenario(
            "program-resident-a-first",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Resident(Pair::Exits { reverse: false }),
        ),
        scenario(
            "program-resident-b-first",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Resident(Pair::Exits { reverse: true }),
        ),
        scenario(
            "program-switch",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Resident(Pair::Switch),
        ),
        scenario(
            "program-survives-fault",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Resident(Pair::Survival(Peer::Fault)),
        ),
        scenario(
            "program-survives-forced-stop",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::Resident(Pair::Survival(Peer::Loop)),
        ),
        // Change only the immediate in mov eax, imm32.
        run(
            "program-return-zero",
            b"\xb8\0\0\0\0\xcd\x80",
            Stop::Exit(0),
        ),
        run(
            "program-return-max",
            b"\xb8\xff\xff\xff\xff\xcd\x80",
            Stop::Exit(u32::MAX),
        ),
        // mov esp, 0 / std / mov eax, 42 / int 0x80. Neither the user
        // stack nor the direction flag may affect the kernel's return.
        Scenario {
            rsp: 0,
            ..run(
                "program-exit-without-stack",
                b"\xbc\0\0\0\0\xfd\xb8\x2a\0\0\0\xcd\x80",
                Stop::Exit(42),
            )
        },
        // mov rax, 0x100000006 / int 0x80. Only EAX may affect the result.
        run(
            "program-exit-high-bits",
            b"\x48\xb8\x06\0\0\0\x01\0\0\0\xcd\x80",
            Stop::Exit(6),
        ),
        // mov esp, ... / push 42 / pop rax / int 0x80. Move the push
        // from the lowest stack word to the word immediately below it.
        Scenario {
            rsp: STACK_BASE + 8,
            stack: &[42],
            ..run(
                "program-access-stack",
                b"\xbc\x08\x30\0\0\x6a\x2a\x58\xcd\x80",
                Stop::Exit(42),
            )
        },
        Scenario {
            rsp: STACK_BASE,
            ..run(
                "program-access-guard",
                b"\xbc\x00\x30\0\0\x6a\x2a\x58\xcd\x80",
                Stop::PageFault {
                    rip: 0x1005,
                    error: USER | WRITE,
                    address: STACK_BASE - 8,
                },
            )
        },
        // Read the first byte of the kernel image. UD2 catches a permitted read.
        run(
            "program-access-kernel",
            b"\x8a\x04\x25\0\0\0\x80\x0f\x0b",
            Stop::PageFault {
                rip: observe::USER_ENTRY,
                error: USER | PROTECTION,
                address: observe::IMAGE,
            },
        ),
        // Try to overwrite the first instruction with a NOP, then UD2.
        run(
            "program-access-write-code",
            b"\xc6\x04\x25\0\x10\0\0\x90\x0f\x0b",
            Stop::PageFault {
                rip: observe::USER_ENTRY,
                error: USER | WRITE | PROTECTION,
                address: observe::USER_ENTRY,
            },
        ),
        // Push UD2 to the bottom of the stack and jump there. The fetch
        // must fault before the CPU can execute it.
        Scenario {
            rsp: STACK_BASE,
            stack: &[0x0f, 0x0b],
            ..run(
                "program-access-execute-stack",
                b"\xbc\x08\x30\0\0\x68\x0f\x0b\0\0\xff\xe4",
                Stop::PageFault {
                    rip: STACK_BASE,
                    error: USER | FETCH | PROTECTION,
                    address: STACK_BASE,
                },
            )
        },
        // std / ud2, hlt and div edx. Only the fault on hlt has an error code.
        run(
            "program-fault-invalid-opcode",
            b"\xfd\x0f\x0b",
            Stop::Fault {
                vector: 6,
                rip: 0x1001,
            },
        ),
        run(
            "program-fault-privileged-instruction",
            b"\xf4",
            Stop::Fault {
                vector: 13,
                rip: 0x1000,
            },
        ),
        run(
            "program-fault-divide-by-zero",
            b"\xf7\xf2",
            Stop::Fault {
                vector: 0,
                rip: 0x1000,
            },
        ),
        // mov esp, 0 / std / ud2. Recover all frames when a program faults
        // with no usable stack and the direction flag set.
        Scenario {
            rsp: 0,
            ..run(
                "program-fault-without-stack",
                b"\xbc\0\0\0\0\xfd\x0f\x0b",
                Stop::Fault {
                    vector: 6,
                    rip: 0x1006,
                },
            )
        },
        // mov esp, 0 / std / push rax. A stack push with a zero stack pointer
        // wraps to 0xfffffffffffffff8 (unmapped) and faults with an error code.
        Scenario {
            rsp: 0,
            ..run(
                "program-fault-push-without-stack",
                b"\xbc\0\0\0\0\xfd\x50",
                Stop::PageFault {
                    rip: 0x1006,
                    error: USER | WRITE,
                    address: u64::MAX - 7,
                },
            )
        },
        program(
            "program-short",
            b"KEX1",
            Expect::Reject(&["program-header"]),
        ),
        program(
            "program-unknown",
            b"KEX2\x01\0\0\0\x90",
            Expect::Reject(&["program-format"]),
        ),
        program(
            "program-empty",
            b"KEX1\0\0\0\0",
            Expect::Reject(&["program-size"]),
        ),
        program(
            "program-truncated",
            b"KEX1\x02\0\0\0\x90",
            Expect::Reject(&["program-length"]),
        ),
        program(
            "program-trailing",
            b"KEX1\x01\0\0\0\x90\x90",
            Expect::Reject(&["program-length"]),
        ),
        boot("bundle-one-byte", Image::Kernel, vec![0xa5]),
        boot("bundle-fills-a-page", Image::Kernel, pattern(4096)),
        scenario(
            "bundle-too-large",
            Image::Kernel,
            Some(pattern(4097)),
            MEMORY_MIB,
            Expect::Reject(&["module-size"]),
        ),
        scenario(
            "bundle-missing",
            Image::Kernel,
            None,
            MEMORY_MIB,
            Expect::Reject(&["missing-module"]),
        ),
        scenario(
            "memory-too-large",
            Image::Kernel,
            Some(bundle.to_vec()),
            2 * MEMORY_MIB,
            // Which limit is hit first depends on where the loader places
            // the image and the module in the larger memory.
            Expect::Reject(&["map-beyond-ram", "kernel-range", "module-range"]),
        ),
        scenario(
            "serial-numbers",
            Image::TestImage,
            Some(bundle.to_vec()),
            MEMORY_MIB,
            Expect::SerialNumbers,
        ),
        boot("checks", Image::TestImage, bundle.to_vec()),
    ]
}

/// One scenario per fault that the test image reported it contains.
pub fn faults(names: &[String], bundle: &[u8]) -> Vec<Scenario> {
    names
        .iter()
        .map(|name| Scenario {
            name: format!("fault-{name}"),
            image: Image::TestImage,
            bundle: Some(bundle.to_vec()),
            purpose: qemu::Purpose::Data,
            rsp: observe::USER_STACK,
            stack: &[],
            memory_mib: MEMORY_MIB,
            expect: Expect::Fault(name.clone()),
        })
        .collect()
}

#[derive(Debug, Default)]
pub struct Verified {
    pub faults: Vec<String>,
    pub summaries: Vec<String>,
}

impl Scenario {
    /// Boot the scenario. `build_id` is the ID read from the image file.
    /// Return summaries and discovered faults only after the full verdict.
    pub fn run(
        &self,
        loader: &Path,
        kernel: &Path,
        build_id: &str,
        layout: &crate::observe::Layout,
        echo: impl FnMut(&str),
    ) -> Result<Verified, Failure> {
        if let Expect::Storage(case) = self.expect {
            return storage::run(self, case, loader, kernel, layout);
        }
        let fault = match &self.expect {
            Expect::Fault(name) => Some(name.as_str()),
            _ => None,
        };
        let guest = Guest {
            name: &self.name,
            loader,
            kernel,
            bundle: self.bundle.as_deref(),
            purpose: self.purpose,
            clock: self.expect.clock(),
            memory_mib: self.memory_mib,
            test: match self.expect {
                Expect::Prompt(_) => Some(qemu::Test::Check("program-prompt")),
                Expect::Service(_) => Some(qemu::Test::Check("program-service")),
                Expect::Search(_) => Some(qemu::Test::Check("program-search")),
                Expect::SerialNumbers
                | Expect::Workloads
                | Expect::ServiceRecovery
                | Expect::Resident(_) => Some(qemu::Test::Check(&self.name)),
                _ => fault.map(qemu::Test::Fault),
            },
        };
        let prompt = match &self.expect {
            Expect::Prompt(commands) => Some((commands.as_slice(), &[][..], None)),
            Expect::Session(commands, files, stops) => {
                Some((*commands, files.as_slice(), Some(*stops)))
            }
            _ => None,
        };
        if let Some((commands, files, stops)) = prompt {
            let mut input = commands.iter().copied();
            return prompt::run(&guest, layout, files, stops, |line| {
                Ok(if line.starts_with("prompt input ticks=") {
                    input.next()
                } else {
                    None
                })
            });
        }
        // Judge the records first. An unexpected rejection, for example,
        // explains why the CPU is still using the loader's stack.
        let mut observation = Err("machine state was not observed".into());
        let outcome = qemu::boot(&guest, echo, |monitor, dump, records| {
            if !matches!(self.expect, Expect::Reject(_)) {
                observation = self.inspection(records).and_then(|mut inspection| {
                    let bundle = guest.bundle.ok_or("no expected bundle")?;
                    if let Inspection::Program { root, frame, .. } = &mut inspection {
                        let trace = std::fs::read_to_string(guest.trace())?;
                        *frame = Some(match self.expect {
                            Expect::Program(_, stop) => {
                                observe::user_stop(&trace, *root, bundle, stop, self.rsp)?
                            }
                            Expect::Recovery => {
                                let first = records
                                    .iter()
                                    .find_map(|r| prepared_root(r, self.memory_mib))
                                    .ok_or("missing loop root")?;
                                observe::recovery(&trace, first, *root, bundle)?
                            }
                            _ => unreachable!(),
                        });
                    }
                    if let (Expect::Search(case), Inspection::Search { root, frame }) =
                        (&self.expect, &mut inspection)
                    {
                        let trace = std::fs::read_to_string(guest.trace())?;
                        let expected = case.expected();
                        *frame = Some(observe::search::verify(
                            &trace,
                            *root,
                            bundle,
                            &expected.calls,
                            expected.status,
                        )?);
                    }
                    if let Inspection::Workloads { roots, frame } = &mut inspection {
                        let trace = std::fs::read_to_string(guest.trace())?;
                        *frame = Some(observe::workload::verify(&trace, *roots, bundle)?);
                    }
                    if let Inspection::ServiceRecovery { roots, frame } = &mut inspection {
                        let trace = std::fs::read_to_string(guest.trace())?;
                        *frame = Some(observe::service::recovery(&trace, *roots, bundle)?);
                    }
                    if let Inspection::Service { roots, frame } = &mut inspection {
                        let trace = std::fs::read_to_string(guest.trace())?;
                        *frame = Some(observe::service::verify(&trace, *roots, bundle)?);
                    }
                    if let Inspection::Residents { roots, pair, frame } = &mut inspection {
                        let trace = std::fs::read_to_string(guest.trace())?;
                        *frame = Some(match *pair {
                            Pair::Exits { reverse } => observe::residents(&trace, *roots, reverse)?,
                            Pair::Output(case) => case.verify(&trace, *roots)?,
                            Pair::Switch => observe::switching(&trace, *roots)?,
                            Pair::Survival(peer) => observe::survival(&trace, *roots, peer)?,
                        });
                    }
                    layout.verify(
                        dump,
                        fault,
                        records.last().ok_or("no final record")?,
                        bundle,
                        inspection,
                        |address| monitor.page(&self.name, address),
                    )
                });
            }
            Ok(())
        })
        .map_err(|error| Failure {
            reason: error.to_string(),
            outcome: None,
        })?;
        self.judge(&outcome, build_id, observation)
            .map_err(|reason| Failure {
                reason,
                outcome: Some(outcome),
            })
    }

    /// Select the physical reads while QEMU is still available. The final
    /// verdict also checks the order and uniqueness of the records.
    fn inspection(&self, records: &[String]) -> crate::Result<Inspection> {
        match self.expect {
            // The last launch can overwrite both the previous private
            // frames and the interrupt frame on the kernel entry stack.
            Expect::Program(..) | Expect::Recovery => records
                .iter()
                .rev()
                .find_map(|r| prepared_root(r, self.memory_mib))
                .map(|root| Inspection::Program {
                    root,
                    stack: self.stack,
                    frame: None,
                })
                .ok_or_else(|| "missing prepared root".into()),
            Expect::Search(_) => {
                let root = records
                    .iter()
                    .find_map(|line| search::root(line))
                    .ok_or("missing search root")?;
                Ok(Inspection::Search { root, frame: None })
            }
            Expect::Workloads => {
                let lines = records.iter().map(String::as_str).collect::<Vec<_>>();
                Ok(Inspection::Workloads {
                    roots: workload::roots(&lines)?,
                    frame: None,
                })
            }
            Expect::ServiceRecovery => {
                let lines = records.iter().map(String::as_str).collect::<Vec<_>>();
                Ok(Inspection::ServiceRecovery {
                    roots: service::recovery_roots(&lines)?,
                    frame: None,
                })
            }
            Expect::Service(_) => {
                let roots = records
                    .iter()
                    .find_map(|line| service::roots(line))
                    .ok_or("missing service roots")?;
                Ok(Inspection::Service { roots, frame: None })
            }
            Expect::Resident(pair) => {
                let roots = records
                    .iter()
                    .find_map(|record| resident_roots(record, self.memory_mib))
                    .ok_or("missing distinct resident roots")?;
                Ok(Inspection::Residents {
                    roots,
                    pair,
                    frame: None,
                })
            }
            Expect::Checks => records
                .iter()
                .find_map(|r| check_result(r)?.1)
                .map(Inspection::ReusedFrame)
                .ok_or_else(|| "missing reused frame number".into()),
            _ => Ok(Inspection::Kernel),
        }
    }

    fn judge(
        &self,
        outcome: &Outcome,
        build_id: &str,
        observation: crate::Result<Counts>,
    ) -> Result<Verified, String> {
        let verdict = match outcome.end {
            End::Halted => self.halted(&outcome.records, build_id, observation),
            End::Running => Err("the CPU kept running after the final record".into()),
            End::Exited => Err("the machine reset or exited".into()),
            End::TimedOut => Err("no final record before the deadline".into()),
            End::Failed(ref reason) => Err(reason.clone()),
        };
        match self.expect {
            Expect::Program(..)
            | Expect::Recovery
            | Expect::Resident(_)
            | Expect::Service(_)
            | Expect::Search(_)
            | Expect::Workloads
            | Expect::ServiceRecovery => verdict.map_err(unverified),
            _ => verdict,
        }
    }

    fn halted(
        &self,
        records: &[String],
        build_id: &str,
        observation: crate::Result<Counts>,
    ) -> Result<Verified, String> {
        let records: Vec<&str> = records.iter().map(String::as_str).collect();
        let bundle = self.bundle.as_deref().unwrap_or_default();
        let frames = u64::from(self.memory_mib) * 256;
        let booted = || booted(&records, bundle);
        let before_launch = || -> Result<_, String> {
            let (memory, rest) = booted()?;
            let (_, available) = memory_counts(memory, frames, &observation)?;
            Ok((rest, available))
        };
        let programs = |launches: &[(usize, Stop)]| {
            let (mut rest, available) = before_launch()?;
            for &(bytes, stop) in launches {
                rest = launch(rest, self.memory_mib, available, bytes, stop)?;
            }
            exactly(rest, &["halt"])?;
            Ok(Verified {
                summaries: launches.iter().map(|&(_, stop)| summary(stop)).collect(),
                ..Verified::default()
            })
        };
        let (memory, verified) = match &self.expect {
            Expect::Prompt(_) | Expect::Session(..) | Expect::Storage(_) => unreachable!(),
            Expect::Search(case) => {
                let (rest, available) = before_launch()?;
                return case.judge(rest, available);
            }
            Expect::Workloads => {
                let (rest, available) = before_launch()?;
                return workload::judge(rest, available);
            }
            Expect::ServiceRecovery => {
                let (rest, available) = before_launch()?;
                return service::recovery(rest, available);
            }
            Expect::Service(count) => {
                let (rest, available) = before_launch()?;
                return service::judge(rest, available, *count);
            }
            Expect::Resident(pair) => {
                let (rest, available) = before_launch()?;
                return resident(rest, &self.name, self.memory_mib, available, *pair);
            }
            Expect::Boot => {
                let (memory, rest) = booted()?;
                exactly(rest, &["halt"])?;
                let (counts, free) = memory_counts(memory, frames, &observation)?;
                return Ok(Verified {
                    summaries: boot_memory(counts, free),
                    ..Verified::default()
                });
            }
            Expect::Program(bytes, stop) => return programs(&[(*bytes, *stop)]),
            Expect::Recovery => return programs(&[(8, Stop::Deadline), (7, Stop::Exit(42))]),
            Expect::Reject(reasons) => {
                let [boot, reject] = records[..] else {
                    return Err(format!("expected two records, found {}", records.len()));
                };
                exactly(&[boot], &["boot"])?;
                let reason = rejection(reject)?;
                if !reasons.contains(&reason) {
                    return Err(format!(
                        "expected a rejection for {reasons:?}, found `{reject}`"
                    ));
                }
                return Ok(Verified::default());
            }
            Expect::SerialNumbers => {
                let (memory, rest) = booted()?;
                // Build each boundary as text, independently of the image's arithmetic.
                let mut line = String::from("numbers 0");
                for width in 1..=19 {
                    line.push_str(&format!(" {} 1{}", "9".repeat(width), "0".repeat(width)));
                }
                line.push_str(" 18446744073709551615 hex=000123456789abcdef");
                exactly(rest, &[&line, "test check serial-numbers ok", "halt"])?;
                (memory, Verified::default())
            }
            Expect::Checks => {
                let (memory, rest) = booted()?;
                let (_, available) = parse_memory(memory, frames)?;
                (memory, checked(rest, available)?)
            }
            Expect::Fault(name) => {
                let (memory, rest) = booted()?;
                faulted(rest, name, build_id)?;
                (memory, Verified::default())
            }
        };
        memory_counts(memory, frames, &observation)?;
        Ok(verified)
    }
}

pub fn unverified(reason: String) -> String {
    format!("{reason}. Private frame count unknown")
}

pub struct Failure {
    pub reason: String,
    /// Absent only if the machine never started.
    pub outcome: Option<Outcome>,
}

// Four private tables, one code frame and one stack frame.
const REQUIRED: u64 = 4 + 1 + 1;
const CHECK_LIMIT: u64 = 5;

fn output_record(root: u64, bytes: &[u8]) -> String {
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("output root={root:016x} hex={hex}")
}

fn resident(
    records: &[&str],
    name: &str,
    memory_mib: u32,
    available: u64,
    pair: Pair,
) -> Result<Verified, String> {
    let [a, b] = records
        .first()
        .and_then(|r| resident_roots(r, memory_mib))
        .ok_or("missing distinct resident roots")?;
    let free = available
        .checked_sub(2 * REQUIRED)
        .ok_or("too few frames for both programs")?;
    let resident = format!("resident a={a:016x} b={b:016x} available={free}");
    let first_release = format!("reclaimed frames={REQUIRED} available={}", free + REQUIRED);
    let second_release = format!("reclaimed frames={REQUIRED} available={available}");
    let passed = format!("test check {name} ok");
    let summary = match pair {
        Pair::Output(case) => {
            let output = |bytes: &[u8]| output_record(a, bytes);
            match case {
                observe::output::Case::Limit => {
                    exactly(
                        records,
                        &[
                            &resident,
                            &output(observe::output::MESSAGE),
                            "exit value=2",
                            &first_release,
                            "exit value=1",
                            &second_release,
                            &passed,
                            "halt",
                        ],
                    )?;
                    "A wrote 64 bytes beginning with “Hello, Kest!” and hit the limit on byte 65. B ran the same code without a grant and wrote nothing. 0 held.".into()
                }
                observe::output::Case::Deadline => {
                    exactly(
                        records,
                        &[
                            &resident,
                            &format!("paused root={a:016x} remaining=1 available={free}"),
                            "stopped reason=deadline",
                            &first_release,
                            &output(b"ABCDE"),
                            "exit value=0",
                            &second_release,
                            &passed,
                            "halt",
                        ],
                    )?;
                    "A paused after ABCD. B reached its deadline despite denied writes. A resumed and appended E. 0 held.".into()
                }
            }
        }
        Pair::Exits { reverse } => {
            let [a_value, b_value] = observe::RESIDENT_VALUES;
            let mut order = [('A', a_value), ('B', b_value)];
            if reverse {
                order.reverse();
            }
            let [(first, x), (second, y)] = order;
            exactly(
                records,
                &[
                    &resident,
                    &format!("exit value={x}"),
                    &first_release,
                    &format!("exit value={y}"),
                    &second_release,
                    &passed,
                    "halt",
                ],
            )?;
            format!(
                "Both resident with {} private frames. {first} returned {x}, {second} holds {REQUIRED}. {second} returned {y}, 0 held.",
                2 * REQUIRED
            )
        }
        Pair::Survival(peer) => {
            let (stop, reason) = match peer {
                Peer::Fault => ("program fault vector=6", "faulted"),
                Peer::Loop => ("stopped reason=deadline", "ran out of time"),
            };
            exactly(
                records,
                &[
                    &resident,
                    &format!("paused root={a:016x} remaining=1 available={free}"),
                    stop,
                    &first_release,
                    &format!("exit value={}", observe::SUM),
                    &second_release,
                    &passed,
                    "halt",
                ],
            )?;
            format!(
                "A paused mid-sum with {} private frames held across both programs. B {reason} and Kest reclaimed its {REQUIRED} frames. A resumed and returned {}. 0 held.",
                2 * REQUIRED,
                observe::SUM
            )
        }
        Pair::Switch => {
            exactly(
                records,
                &[
                    &resident,
                    &format!("paused root={a:016x} remaining=1 available={free}"),
                    &format!("paused root={b:016x} remaining=1 available={free}"),
                    "stopped reason=deadline",
                    &first_release,
                    "stopped reason=deadline",
                    &second_release,
                    &passed,
                    "halt",
                ],
            )?;
            format!(
                "A and B each counted, paused and resumed counting. {} private frames held through both pauses, {REQUIRED} after A stopped, 0 after B stopped.",
                2 * REQUIRED
            )
        }
    };
    Ok(Verified {
        summaries: vec![summary],
        ..Verified::default()
    })
}

/// Only a complete launch with the original free count restored gets a summary.
fn summary(stop: Stop) -> String {
    let reason = match stop {
        Stop::Exit(value) => format!("Returned {value}"),
        Stop::Deadline => "Stopped at the timer deadline".to_owned(),
        Stop::Fault { vector, rip } => {
            let name = match vector {
                0 => "Divide error",
                6 => "Invalid opcode",
                13 => "General protection fault",
                _ => "Program fault",
            };
            format!("{name} at {rip:#x} (vector {vector})")
        }
        Stop::PageFault { rip, address, .. } => {
            format!(
                "Page fault at {rip:#x} accessing {address:#x} (vector {})",
                stop.vector()
            )
        }
    };
    format!("{reason}. {REQUIRED} private frames reclaimed, 0 held.")
}

/// Each launch must restore the free count from boot before another starts.
fn launch<'a>(
    records: &'a [&'a str],
    memory_mib: u32,
    available: u64,
    bytes: usize,
    stop: Stop,
) -> Result<&'a [&'a str], String> {
    let [reported, prepared, result, reclaimed, rest @ ..] = records else {
        return Err(format!("expected a complete launch, found {records:?}"));
    };
    if prepared_root(prepared, memory_mib).is_none() {
        return Err(format!("invalid prepared root `{prepared}`"));
    }
    if available < REQUIRED {
        return Err(format!("only {available} frames free for the program"));
    }
    let program = format!(
        "program bytes={bytes} required={REQUIRED} limit=6 available={available} claimed={REQUIRED}"
    );
    exactly(&[reported], &[&program])?;
    let expected = stop_record(stop);
    exactly(&[result], &[&expected])?;
    let recovery = format!("reclaimed frames={REQUIRED} available={available}");
    exactly(&[reclaimed], &[&recovery])?;
    Ok(rest)
}

fn stop_record(stop: Stop) -> String {
    match stop {
        Stop::Exit(value) => format!("exit value={value}"),
        Stop::Deadline => "stopped reason=deadline".to_owned(),
        _ => format!("program fault vector={}", stop.vector()),
    }
}

fn exactly(records: &[&str], expected: &[&str]) -> Result<(), String> {
    if records == expected {
        return Ok(());
    }
    Err(format!("expected {expected:?}, found {records:?}"))
}

/// A name in records and on the command line: lowercase letters, digits
/// and hyphens. Anything else could change a QEMU option or a path.
pub fn is_name(text: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    !text.is_empty() && text.bytes().all(plain)
}

/// A decimal number as the kernel writes it: digits only, no leading zero.
fn decimal(text: &str) -> Option<u64> {
    let canonical = text == "0" || !text.starts_with('0');
    (canonical && !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// Exactly `digits` lowercase hexadecimal digits.
fn is_hex(text: &str, digits: usize) -> bool {
    text.len() == digits
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn prepared_root(record: &str, memory_mib: u32) -> Option<u64> {
    root_address(record.strip_prefix("prepared root=")?, memory_mib)
}

fn resident_roots(record: &str, memory_mib: u32) -> Option<[u64; 2]> {
    let (a, rest) = record.strip_prefix("resident a=")?.split_once(" b=")?;
    let (b, _) = rest.split_once(" available=")?;
    let roots = [root_address(a, memory_mib)?, root_address(b, memory_mib)?];
    (roots[0] != roots[1]).then_some(roots)
}

fn root_address(text: &str, memory_mib: u32) -> Option<u64> {
    if !is_hex(text, 16) {
        return None;
    }
    let ram = u64::from(memory_mib) << 20;
    u64::from_str_radix(text, 16)
        .ok()
        .filter(|&root| root != 0 && root < ram && root.is_multiple_of(crate::observe::PAGE as u64))
}

/// Parse `words` as exactly the fields `keys`, in order, each a decimal
/// number written `key=value`.
fn numbers<const N: usize>(words: &[&str], keys: [&str; N]) -> Option<[u64; N]> {
    if words.len() != N {
        return None;
    }
    let mut values = [0; N];
    for ((value, word), key) in values.iter_mut().zip(words).zip(keys) {
        *value = decimal(word.strip_prefix(key)?.strip_prefix('=')?)?;
    }
    Some(values)
}

/// Check the boot and bundle records and return the memory record and what follows.
fn booted<'a>(records: &'a [&'a str], bundle: &[u8]) -> Result<(&'a str, &'a [&'a str]), String> {
    let [boot, reported, memory, rest @ ..] = records else {
        return Err(format!("boot did not complete: {records:?}"));
    };
    exactly(&[boot], &["boot"])?;
    let expected = format!("bundle bytes={} crc32={:08x}", bundle.len(), crc32(bundle));
    exactly(&[reported], &[&expected])?;

    Ok((memory, rest))
}

fn boot_memory(counts: Counts, free: u64) -> Vec<String> {
    let mut rows = vec![format!("{:<14}{:>9}{:>11}", "Boot memory", "Frames", "KiB")];
    for (label, frames) in [
        ("Free", free),
        ("In use", counts.managed - free),
        ("Reserved", counts.reserved),
    ] {
        let kib = frames * (observe::PAGE as u64 / 1024);
        rows.push(format!("  {label:<12}{frames:>9}{kib:>11}"));
    }
    rows
}

/// Return the inventory and free count only if they agree with the loader's map.
fn memory_counts(
    memory: &str,
    frames: u64,
    observation: &crate::Result<Counts>,
) -> Result<(Counts, u64), String> {
    let (reported, available) = parse_memory(memory, frames)?;
    let expected = observation.as_ref().map_err(|error| error.to_string())?;
    if *expected != reported {
        let Counts {
            managed,
            reserved,
            extents,
        } = expected;
        return Err(format!(
            "loader map yields managed={managed} reserved={reserved} extents={extents}, found `{memory}`"
        ));
    }
    Ok((reported, available))
}

fn parse_memory(memory: &str, frames: u64) -> Result<(Counts, u64), String> {
    let words: Vec<&str> = memory.split(' ').collect();
    let counts = match words.split_first() {
        Some((&"memory", fields)) => {
            numbers(fields, ["managed", "allocated", "reserved", "extents"])
        }
        _ => None,
    };
    let [managed, allocated, reserved, extents] =
        counts.ok_or_else(|| format!("malformed memory record `{memory}`"))?;
    // The address space owns seven page tables and the bundle's frame.
    if allocated != 8 {
        return Err(format!("expected 8 allocated frames: `{memory}`"));
    }
    let total = managed.checked_add(reserved);
    // Boot also takes and releases a ninth frame. Each extent contains
    // at least one frame, and the image and module are reserved.
    if managed <= allocated
        || !(1..=managed).contains(&extents)
        || reserved == 0
        || total.is_none_or(|total| total > frames)
    {
        return Err(format!(
            "implausible counts for a machine of {frames} frames: `{memory}`"
        ));
    }
    Ok((
        Counts {
            managed,
            reserved,
            extents,
        },
        managed - allocated,
    ))
}

/// The reason of a well-formed `reject` record.
fn rejection(record: &str) -> Result<&str, String> {
    let words: Vec<&str> = record.split(' ').collect();
    let well_formed = match &words[..] {
        ["reject", reason] => is_name(reason),
        ["reject", reason, detail @ ..] => {
            is_name(reason)
                && (numbers(detail, ["index"]).is_some()
                    || numbers(detail, ["required", "available"]).is_some())
        }
        _ => false,
    };
    if !well_formed {
        return Err(format!("malformed reject record `{record}`"));
    }
    Ok(words[1])
}

const ALLOWANCE_CHECK: &str = "memory-allowance-at-launch";
const REUSE: &str = "frames-are-zeroed-on-reuse";

fn check_result(record: &str) -> Option<(&str, Option<u64>)> {
    let (name, detail) = record.strip_prefix("test check ")?.split_once(" ok")?;
    if name == REUSE {
        Some((name, Some(decimal(detail.strip_prefix(" frame=")?)?)))
    } else {
        (is_name(name) && detail.is_empty()).then_some((name, None))
    }
}

/// Verify the check run, including its fault list and refused launch.
fn checked(records: &[&str], available: u64) -> Result<Verified, String> {
    let [plan, rest @ ..] = records else {
        return Err("the test image reported no plan".into());
    };
    let words: Vec<&str> = plan.split(' ').collect();
    let counts = match &words[..] {
        ["test", "plan", fields @ ..] => numbers(fields, ["checks", "faults"]),
        _ => None,
    };
    let [checks, faults] = counts.ok_or_else(|| format!("malformed test plan `{plan}`"))?;
    // The allowance check emits one launch record before its verdict.
    let listed = faults
        .checked_add(checks)
        .and_then(|sum| sum.checked_add(3));
    if checks == 0 || faults == 0 || listed != Some(rest.len() as u64) {
        return Err(format!("the records do not match `{plan}`: {rest:?}"));
    }
    let (checks, faults) = (checks as usize, faults as usize);

    let mut names = Vec::new();
    for record in &rest[..faults] {
        let name = record
            .strip_prefix("test fault ")
            .filter(|name| is_name(name))
            .ok_or_else(|| format!("expected a fault name, found `{record}`"))?;
        if names.iter().any(|known| known == name) {
            return Err(format!("fault `{name}` is listed twice"));
        }
        names.push(name.to_owned());
    }
    let mut seen = Vec::new();
    let (results, end) = rest[faults..].split_at(checks + 1);
    let mut results = results.iter().copied().peekable();
    for _ in 0..checks {
        let refusal = results.next_if(|line| line.starts_with("program "));
        let record = results
            .next()
            .ok_or_else(|| format!("missing checks for `{plan}`"))?;
        let (name, _) =
            check_result(record).ok_or_else(|| format!("a check did not pass: `{record}`"))?;
        if name == ALLOWANCE_CHECK {
            let expected = format!(
                "program bytes=7 required={REQUIRED} limit={CHECK_LIMIT} available={available} claimed=0 reason=memory-limit"
            );
            exactly(refusal.as_slice(), &[&expected])?;
        } else if let Some(report) = refusal {
            return Err(format!("unexpected launch before `{name}`: `{report}`"));
        }
        if seen.contains(&name) {
            return Err(format!("check `{name}` ran twice"));
        }
        seen.push(name);
    }
    if !seen.contains(&ALLOWANCE_CHECK) {
        return Err("missing memory allowance check".into());
    }
    if !seen.contains(&REUSE) {
        return Err("missing reused frame number".into());
    }
    let summary = format!("test summary passed={checks} failed=0");
    exactly(end, &[&summary, "halt"])?;
    let refusal = format!(
        "Example refused in the memory limit check ({REQUIRED} frames required, {CHECK_LIMIT} allowed). 0 private frames claimed, 0 held."
    );
    Ok(Verified {
        faults: names,
        summaries: vec![refusal],
    })
}

/// Whether `detail` is a well-formed description of a fatal stop: a panic
/// location, or an exception with its fields in their fixed order.
fn is_fatal_detail(detail: &str) -> bool {
    if let Some(location) = detail.strip_prefix("panic at ") {
        let mut parts = location.rsplitn(3, ':');
        let column = parts.next().and_then(decimal);
        let line = parts.next().and_then(decimal);
        let file = parts.next().unwrap_or_default();
        let graphic = !file.is_empty() && file.bytes().all(|byte| byte.is_ascii_graphic());
        return column.is_some() && line.is_some() && graphic;
    }
    let mut words = detail.split(' ');
    if words.next() != Some("exception") {
        return false;
    }
    let vector = words
        .next()
        .and_then(|word| word.strip_prefix("vector="))
        .and_then(decimal);
    let Some(vector @ 0..=31) = vector else {
        return false;
    };
    // Double faults and machine checks have no reliable instruction
    // address. The entry stubs know which vectors push an error code.
    let fields = [
        ("rip=", 16, !matches!(vector, 8 | 18)),
        ("error=", 8, matches!(vector, 8 | 10..=14 | 17 | 21)),
        ("cr2=", 16, vector == 14),
    ];
    for (key, digits, present) in fields {
        if present
            && !words
                .next()
                .and_then(|s| s.strip_prefix(key))
                .is_some_and(|s| is_hex(s, digits))
        {
            return false;
        }
    }
    words.next().is_none()
}

pub const SUPPLIED: &str = "run-program";

/// Read one byte beyond the limit so an oversized file cannot become
/// a valid program by truncation.
pub fn read_file(input: impl std::io::Read) -> crate::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = Vec::new();
    input
        .take(observe::PAGE as u64 + 1)
        .read_to_end(&mut file)?;
    Ok(file)
}

pub fn read_program(input: impl std::io::Read) -> crate::Result<Vec<u8>> {
    let file = read_file(input)?;
    kest_kernel_core::program::Program::parse(file.len(), |i| file[i])
        .map_err(|reason| reason.name())?;
    Ok(file)
}

pub fn inspect_supplied(
    guest: &Guest<'_>,
    monitor: &mut qemu::Monitor,
    dump: &str,
    records: &[String],
) -> crate::Result<(Stop, Counts)> {
    let file = guest.bundle.ok_or("missing program")?;
    let root = records
        .iter()
        .find_map(|r| prepared_root(r, MEMORY_MIB))
        .ok_or("missing prepared root")?;
    let trace = std::fs::read_to_string(guest.trace())?;
    let (stop, frame) = observe::supplied_stop(&trace, root, file)?;
    let layout = observe::Layout::read(&std::fs::read(guest.kernel)?)?;
    let counts = layout.verify(
        dump,
        None,
        "halt",
        file,
        Inspection::Supplied { root, frame },
        |address| monitor.page(guest.name, address),
    )?;
    Ok((stop, counts))
}

pub fn confirm_supplied(
    records: &[String],
    file: &[u8],
    stop: Stop,
    counts: Counts,
) -> Result<String, String> {
    let records: Vec<_> = records.iter().map(String::as_str).collect();
    let (memory, rest) = booted(&records, file)?;
    let (_, free) = memory_counts(memory, u64::from(MEMORY_MIB) * 256, &Ok(counts))?;
    let rest = launch(rest, MEMORY_MIB, free, file.len() - 8, stop)?;
    exactly(rest, &["halt"])?;
    Ok(summary(stop))
}

#[derive(Debug, Eq, PartialEq)]
pub struct ExampleRun {
    pub exit: u32,
    pub reclaimed: u64,
    pub available: u64,
}

/// Confirm that a manual example boot exited cleanly and reclaimed all of its
/// frames, returning the result and recovery counts for display.
pub fn confirm_example(
    records: &[String],
    bundle: &[u8],
    memory_mib: u32,
) -> Result<ExampleRun, String> {
    let code_bytes = bundle
        .len()
        .checked_sub(8)
        .filter(|&length| length > 0)
        .ok_or("missing example payload")?;
    let records: Vec<_> = records.iter().map(String::as_str).collect();
    let (memory, rest) = booted(&records, bundle)?;
    let (_, available) = parse_memory(memory, u64::from(memory_mib) * 256)?;
    let result = rest.get(2).ok_or("missing example result")?;
    let exit = result
        .strip_prefix("exit value=")
        .and_then(decimal)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| format!("expected an exit record, found `{result}`"))?;
    let rest = launch(rest, memory_mib, available, code_bytes, Stop::Exit(exit))?;
    exactly(rest, &["halt"])?;
    Ok(ExampleRun {
        exit,
        reclaimed: REQUIRED,
        available,
    })
}

/// A manual fault run must actually trigger the requested fault.
pub fn confirm_fault(
    records: &[String],
    bundle: &[u8],
    name: &str,
    build_id: &str,
) -> Result<(), String> {
    let records: Vec<_> = records.iter().map(String::as_str).collect();
    let (_, rest) = booted(&records, bundle)?;
    faulted(rest, name, build_id)
}

/// Check that the test image announced a fault and that the kernel then
/// reported exactly it, in the right phase and with the image's build ID.
fn faulted(records: &[&str], name: &str, build_id: &str) -> Result<(), String> {
    if let [unknown, "halt"] = records
        && unknown.starts_with("test unknown ")
    {
        return Err(format!("unknown fault `{name}`"));
    }
    let [announced, fatal] = records else {
        return Err(format!(
            "expected an announcement and a fatal report: {records:?}"
        ));
    };
    let expected = announced
        .strip_prefix("test fault ")
        .and_then(|rest| rest.strip_prefix(name))
        .and_then(|rest| rest.strip_prefix(" expects "))
        .ok_or_else(|| format!("expected the announcement of `{name}`, found `{announced}`"))?;
    if !is_fatal_detail(expected) {
        return Err(format!("malformed announcement `{announced}`"));
    }
    let wanted = format!("fatal build={build_id} phase=ready {expected}");
    if *fatal != wanted {
        return Err(format!("expected `{wanted}`, found `{fatal}`"));
    }
    Ok(())
}

/// CRC-32 by table lookup. The kernel computes the same value bit by bit.
fn crc32(bytes: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        *entry = (0..8).fold(index as u32, |value, _| {
            if value & 1 == 1 {
                (value >> 1) ^ 0xedb8_8320
            } else {
                value >> 1
            }
        });
    }
    !bytes.iter().fold(!0u32, |crc, &byte| {
        table[usize::from(crc as u8 ^ byte)] ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests;
