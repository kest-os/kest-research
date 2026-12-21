//! Both programs are ordinary user instructions. The producer ignores
//! every error, including a refused last write.
use super::{Case, native};

pub fn bundle(case: Case) -> Vec<u8> {
    let mut object = reference(case.size());
    if case == Case::Corrupt {
        object[64] ^= 1;
    }
    if case == Case::Short {
        object.pop();
    }
    let code = producer(case, object.len());
    assert!(code.len() <= 4096);
    let inspector = inspector(case);
    // Exercise all three ceilings together: the copy, producer and slot.
    let writable = if case == Case::Maximum {
        let headers = 9 + 5 + 8 + 24;
        object.resize(512 * 1024 - headers - code.len() - inspector.len(), 0);
        (768 - 2 - object.len().div_ceil(4096) as u32) * 4096
    } else {
        0
    };
    let producer = native::file(&code, &object, &[], writable, 1);
    let mut bytes = b"KRS1".to_vec();
    bytes.extend((producer.len() as u32).to_le_bytes());
    bytes.push(case.attempts());
    for id in 1..=case.attempts() {
        bytes.extend(case.limit(id).to_le_bytes());
        bytes.extend([case.diagnostics(id).into(), 1, id]);
    }
    bytes.extend(b"KEX1");
    bytes.extend((inspector.len() as u32).to_le_bytes());
    bytes.extend(inspector);
    bytes.extend(producer);
    bytes
}

// A synthetic x86-64 relocatable with just tick(int), its symbol and
// the two string tables. Put the section table last so every strict
// prefix is incomplete, even when the last bytes are all zero.
pub fn reference(size: usize) -> Vec<u8> {
    let mut elf = vec![0; size];
    let table = size - 5 * 64;
    elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    elf[16..21].copy_from_slice(b"\x01\0\x3e\0\x01");
    elf[40..48].copy_from_slice(&(table as u64).to_le_bytes());
    elf[52] = 64;
    elf[58] = 64;
    elf[60] = 5;
    elf[62] = 4;
    elf[64..68].copy_from_slice(b"\x8d\x47\x01\xc3"); // lea eax,[rdi+1]; ret
    elf[96] = 1;
    elf[100] = 0x12; // global function in section 1
    elf[102] = 1;
    elf[112] = 4;
    elf[120..126].copy_from_slice(b"\0tick\0");
    let names = b"\0.text\0.symtab\0.strtab\0.shstrtab\0";
    elf[128..128 + names.len()].copy_from_slice(names);
    for (i, fields) in [
        [1, 1, 6, 64, 4, 0, 0, 1, 0],
        [7, 2, 0, 72, 48, 3, 1, 8, 24],
        [15, 3, 0, 120, 6, 0, 0, 1, 0],
        [23, 3, 0, 128, names.len() as u8, 0, 0, 1, 0],
    ]
    .into_iter()
    .enumerate()
    {
        for (at, byte) in [0, 4, 8, 24, 32, 40, 44, 48, 56].into_iter().zip(fields) {
            elf[table + (i + 1) * 64 + at] = byte;
        }
    }
    elf
}

fn producer(case: Case, len: usize) -> Vec<u8> {
    // Save the launch tag in RBX and read the source. Try the previous
    // tag and a handle with high bits set before the first genuine write.
    let mut code = b"\x48\x89\xfb\xbf\x0b\0\0\0\xcd\x82\
        \xbf\x0c\0\0\0\x48\xbe\0\0\x01\0\xff\xff\xff\xff\x48\x01\xde\xcd\x82\
        \x48\xbf\x0c\0\0\0\x01\0\0\0\x48\x89\xde\xcd\x82"
        .to_vec();
    // Append '!' even without a diagnostic grant.
    code.extend(b"\xbf\x01\0\0\0\xbe\x21\0\0\0\xb9");
    code.extend(case.appends().to_le_bytes());
    code.extend(b"\xcd\x81\xe2\xfc\xbf\x0c\0\0\0");
    for start in (0..len).step_by(64) {
        // Load R8..R15 from the read-only constants page at 0x2000.
        code.push(0xbd);
        code.extend((0x2000 + start as u32).to_le_bytes());
        for i in 0..8 {
            code.extend([0x4c, 0x8b, 0x45 + i * 8, i * 8]);
        }
        code.push(0xbe);
        code.extend((start as u16).to_le_bytes());
        code.extend([(len - start).min(64) as u8, 0]);
        code.extend(b"\x48\x09\xde\xcd\x82"); // or rsi,rbx; int 82
    }
    if case != Case::Unfinished {
        code.extend(b"\xbf\x0d\0\0\0\xbe");
        code.extend(((len - usize::from(case == Case::Mismatch)) as u32).to_le_bytes());
        // Repeat finish, then try writing into the sealed slot.
        code.extend(b"\x48\x09\xde\xcd\x82\xcd\x82\xff\xcf\xcd\x82");
    }
    code.extend_from_slice(match case {
        Case::Failed => b"\xb8\x01\0\0\0\xcd\x80",
        Case::Deadline => b"\xeb\xfe",
        Case::Fault => b"\x0f\x0b",
        _ => b"\x31\xc0\xcd\x80",
    });
    code
}

fn inspector(case: Case) -> Vec<u8> {
    // Denied append and write, followed by the first read at offset 0.
    let mut code = b"\xbf\x01\0\0\0\xcd\x81\xbf\x0c\0\0\0\xcd\x82\xbf\x0b\0\0\0\xcd\x82".to_vec();
    match case {
        Case::Lost => code.extend(b"\x0f\x0b"),
        Case::Partial => code.extend(b"\x31\xc0\xcd\x80"),
        _ => {
            // Check the header length, ELF magic, type/machine, then
            // e_shentsize, e_shnum and e_shstrndx. Branch to exit 1.
            let mut failures = Vec::new();
            for check in [
                &b"\x48\x83\xf8\x40"[..],
                b"\x41\x81\xf8\x7fELF",
                b"\x41\x81\xfa\x01\0\x3e\0",
                b"\x48\xba\0\0\x40\0\x05\0\x04\0\x49\x39\xd7",
            ] {
                code.extend(check);
                code.extend([0x75, 0]);
                failures.push(code.len());
            }
            // RBX = e_shoff + 5*64. Advance RSI by each count until EOF.
            code.extend(
                b"\x49\x8d\x9d\x40\x01\0\0\x48\x01\xc6\xcd\x82\x48\x85\xc0\x75\xf6\
                \x48\x39\xde\x75\x04\x31\xc0\xcd\x80",
            );
            for after in failures {
                code[after - 1] = (code.len() - after) as u8;
            }
            code.extend(b"\xb8\x01\0\0\0\xcd\x80");
        }
    }
    code
}
