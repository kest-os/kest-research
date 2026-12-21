use super::Native;
use crate::reject::Reject;

fn admit(fields: [u32; 5], length: usize, free: u64) -> Result<Native, Reject> {
    let mut header = *b"KEX2....................";
    for (bytes, field) in header[4..].as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        bytes.copy_from_slice(&field.to_le_bytes());
    }
    Native::admit(length, free, |i| {
        assert!(i < length);
        header[i]
    })
}

#[test]
fn native_admission_charges_each_segment_and_the_complete_bundle() {
    // 128 code pages, 639 writable pages, one stack, five tables and 135 boot frames.
    let fields = [524264, 0, 0, 639 * 4096, 1];
    assert_eq!(admit(fields, 524288, 908).unwrap().count(), 773);
    assert_eq!(admit(fields, 524288, 907), Err(Reject::AddressSpace));
    assert_eq!(admit(fields, 524289, 909), Err(Reject::ModuleSize));
    assert_eq!(
        admit([524264, 0, 0, 639 * 4096 + 1, 1], 524288, 909),
        Err(Reject::ProgramSize)
    );
    assert_eq!(admit([1, 1, 1, 4097, 2], 27, 19).unwrap().count(), 11);
    assert_eq!(admit([1, 1, 1, 4097, 2], 27, 18), Err(Reject::AddressSpace));
}

#[test]
fn native_header_excludes_incomplete_ranges_and_unbounded_zero_fill() {
    for n in 0..24 {
        assert_eq!(admit([1, 0, 0, 0, 1], n, 100), Err(Reject::ProgramHeader));
    }
    for n in [26, 28] {
        assert_eq!(admit([1, 1, 1, 1, 1], n, 100), Err(Reject::ProgramLength));
    }
    for fields in [
        [0, 1, 0, 0, 1],
        [1, 0, 0, 0, 0],
        [1, 0, 1, 0, 1],
        [1, 0, 0, u32::MAX, 1],
        [1, 0, 0, 0, u32::MAX],
    ] {
        assert_eq!(
            admit(
                fields,
                24 + (fields[0] + fields[1] + fields[2]) as usize,
                1000
            ),
            Err(Reject::ProgramSize)
        );
    }
    assert_eq!(admit([u32::MAX; 5], 24, 1000), Err(Reject::ProgramLength));
    assert_eq!(Native::admit(24, 100, |_| 0), Err(Reject::ProgramFormat));
}

#[test]
fn native_pages_cross_the_directory_boundary_without_aliases_or_extra_permissions() {
    let kernel = crate::paging::tests::smallest_plan();
    let file = admit([4097, 1, 4097, 510 * 4096, 2], 24 + 8195, 1000).unwrap();
    let mut claims: [u64; 520] = core::array::from_fn(|i| (i as u64 + 128) * 4096);
    for (page, range) in [24..4120, 4120..4121, 4121..4122, 4122..8218, 8218..8219]
        .into_iter()
        .enumerate()
    {
        assert_eq!(file.source(page), range);
    }
    for page in 5..515 {
        assert!(file.source(page).is_empty())
    }
    let plan = file.bind(&kernel, &claims).unwrap();
    let entries = plan.entries(3).chain(plan.entries(4));
    for (i, entry) in entries.enumerate() {
        let expected = match i {
            1..=2 => claims[i + 4] | 0x25,
            3 => claims[7] | 0x8000_0000_0000_0025,
            4..=513 => claims[i + 4] | 0x8000_0000_0000_0067,
            1021..=1022 => claims[i - 503] | 0x8000_0000_0000_0067,
            _ => 0,
        };
        assert_eq!(entry, expected, "page {i}");
    }
    assert!(file.bind(&kernel, &claims[..519]).is_err());
    for bad in [claims[0], 4096, 75 * 4096, 1] {
        claims[519] = bad;
        assert!(file.bind(&kernel, &claims).is_err());
    }
}
