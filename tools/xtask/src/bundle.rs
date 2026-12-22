//! Packing user programs into the bundle that boots with the kernel.

use crate::{Result, elf};
use kest_abi::PAGE;
use kest_abi::bundle::{INIT_CODE, INIT_DATA, Init, write_header};

/// A file to include, by the name programs know it under.
#[derive(Clone)]
pub struct File {
    pub name: String,
    pub bytes: Vec<u8>,
}

fn pages(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(PAGE)
}

/// Lay out the first program and the files behind one header page.
pub fn pack(init: &[u8], files: &[File]) -> Result<Vec<u8>> {
    let segments = elf::segments(init)?;
    let (code, data) = match &segments[..] {
        [code] => (code, None),
        [code, data] => (code, Some(data)),
        _ => return Err("the first program must have one or two segments".into()),
    };
    if code.address != INIT_CODE
        || code.flags != elf::READ_EXECUTE
        || elf::entry(init)? != INIT_CODE
        || data.is_some_and(|data| data.address != INIT_DATA || data.flags != elf::READ_WRITE)
    {
        return Err("the first program is not linked with user/program.ld".into());
    }

    let mut bundle = vec![0; PAGE as usize];
    let mut append = |bytes: &[u8]| {
        let start = bundle.len() as u64;
        bundle.extend_from_slice(bytes);
        bundle.resize(bundle.len().next_multiple_of(PAGE as usize), 0);
        start
    };
    let stored = data.map_or(&[][..], |data| data.bytes);
    let layout = Init {
        code: append(code.bytes) / PAGE,
        code_pages: pages(code.bytes.len()),
        data: append(stored) / PAGE,
        data_pages: pages(stored.len()),
        total_data_pages: data.map_or(0, |data| data.size.div_ceil(PAGE)),
        files: files.len(),
    };
    let entries: Vec<(&str, u64, u64)> = files
        .iter()
        .map(|file| {
            let start = append(&file.bytes);
            (&file.name[..], start, file.bytes.len() as u64)
        })
        .collect();
    let header = bundle
        .first_chunk_mut()
        .expect("the header has a page of its own");
    write_header(header, layout, &entries)
        .ok_or("a file name or the number of files is too large")?;
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kest_abi::bundle;

    #[test]
    fn a_packed_bundle_reads_back() {
        let init = elf::tests::program(&[
            (INIT_CODE, elf::READ_EXECUTE, &[0x90; 5000], 5000),
            (INIT_DATA, elf::READ_WRITE, &[7; 10], 9000),
        ]);
        let file = |name: &str, bytes: &[u8]| File {
            name: name.into(),
            bytes: bytes.into(),
        };
        let files = [file("empty", b""), file("hello", &[1; 4097])];
        let packed = pack(&init, &files).unwrap();
        assert!(packed.len().is_multiple_of(PAGE as usize));
        let header = packed.first_chunk().unwrap();
        let layout = bundle::init(header, packed.len() as u64 / PAGE).unwrap();
        assert_eq!((layout.code, layout.code_pages), (1, 2));
        assert_eq!(
            (layout.data, layout.data_pages, layout.total_data_pages),
            (3, 1, 3)
        );
        assert_eq!(packed[4096..][..5000], [0x90; 5000]);
        assert_eq!(packed[3 * 4096..][..11], [7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 0]);
        let found: Vec<_> = bundle::files(&packed).collect();
        assert_eq!((found[0].name, found[0].bytes), ("empty", &b""[..]));
        assert_eq!((found[1].name, found[1].bytes), ("hello", &[1; 4097][..]));
    }

    #[test]
    fn a_first_program_with_another_layout_is_refused() {
        let code: elf::tests::Part = (INIT_CODE, elf::READ_EXECUTE, &[0x90], 1);
        for parts in [
            &[(0x50_0000, elf::READ_EXECUTE, &[0x90][..], 1)][..],
            &[(INIT_CODE, elf::READ_WRITE, &[0x90], 1)],
            &[code, (0x90_0000, elf::READ_WRITE, &[1], 1)],
            &[code, (INIT_DATA, elf::READ_EXECUTE, &[1], 1)],
            &[],
        ] {
            assert!(pack(&elf::tests::program(parts), &[]).is_err());
        }
    }
}
