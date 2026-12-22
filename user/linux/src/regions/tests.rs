use super::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::vec::Vec;

type Pages = Rc<RefCell<Vec<u8>>>;

/// Memory with one byte for each page, and a page table.
#[derive(Default)]
struct Machine {
    mappings: BTreeMap<u64, (Pages, u64, u64, u8)>,
    limit: Option<usize>,
}

impl Backing for Machine {
    type Memory = Pages;

    fn allocate(&mut self, pages: u64) -> Option<Pages> {
        if let Some(left) = &mut self.limit {
            *left = left.checked_sub(pages as usize)?;
        }
        Some(Rc::new(RefCell::new(std::vec![0; pages as usize])))
    }

    fn share(&mut self, memory: &Pages) -> Option<Pages> {
        Some(memory.clone())
    }

    fn copy(&mut self, to: &Pages, at: u64, from: &Pages, first: u64, pages: u64) -> bool {
        let bytes = from.borrow()[first as usize..][..pages as usize].to_vec();
        to.borrow_mut()[at as usize..][..pages as usize].copy_from_slice(&bytes);
        true
    }

    fn map(
        &mut self,
        memory: &Pages,
        address: u64,
        first: u64,
        pages: u64,
        access: u8,
    ) -> core::result::Result<(), Refusal> {
        assert!(first + pages <= memory.borrow().len() as u64);
        let end = address + pages * PAGE;
        for (&start, (other, _, count, theirs)) in &self.mappings {
            assert!(start >= end || start + count * PAGE <= address, "overlap");
            if Rc::ptr_eq(memory, other) && (access | theirs) & (WRITE | EXECUTE) == WRITE | EXECUTE
            {
                return Err(Refusal::Conflict);
            }
        }
        let mapping = (memory.clone(), first, pages, access);
        self.mappings.insert(address, mapping);
        Ok(())
    }

    fn unmap(&mut self, address: u64) {
        self.mappings.remove(&address).expect("nothing is mapped");
    }
}

impl Machine {
    /// What the CPU finds at an address.
    fn find(&self, address: u64, access: u8) -> Option<(&Pages, usize)> {
        let (&start, (memory, first, pages, allowed)) =
            self.mappings.range(..=address).next_back()?;
        let page = (address - start) / PAGE;
        let fits = page < *pages && allowed & access == access;
        fits.then_some((memory, (first + page) as usize))
    }
}

type Small = Regions<Machine>;

fn small() -> Small {
    let places = (0..512).map(|_| None).collect::<Vec<_>>();
    Regions::new(Machine::default(), places.leak())
}

/// Read or write as a program would: fault, be served, try again.
fn access(regions: &mut Small, address: u64, new: Option<u8>) -> Result<u8> {
    let need = if new.is_some() { WRITE } else { READ };
    if regions.backing.find(address, need).is_none() {
        regions.touch(address, need)?;
    }
    let found = regions.backing.find(address, need);
    let (memory, page) = found.expect("a served fault must not come back");
    let mut memory = memory.borrow_mut();
    let old = memory[page];
    memory[page] = new.unwrap_or(old);
    Ok(old)
}

#[test]
fn memory_is_zeroed_and_keeps_what_is_written() {
    let mut regions = small();
    let start = regions.reserve(1 << 40, READ | WRITE).unwrap();
    let far = start + (1 << 39);
    assert_eq!(access(&mut regions, far, Some(7)), Ok(0));
    assert_eq!(access(&mut regions, far, None), Ok(7));
    assert_eq!(access(&mut regions, far + PAGE, None), Ok(0));
    let taken: usize = regions
        .backing
        .mappings
        .values()
        .map(|mapping| mapping.0.borrow().len())
        .sum();
    assert_eq!(taken as u64, CHUNK, "only what was touched");
    assert_eq!(access(&mut regions, start - 1, None), Err(Errno::FAULT));
}

#[test]
fn nothing_is_writable_and_executable() {
    let mut regions = small();
    let both = WRITE | EXECUTE;
    assert_eq!(regions.reserve(PAGE, both), Err(Errno::ACCES));
    let start = regions.reserve(4 * PAGE, READ | WRITE).unwrap();
    assert_eq!(regions.protect(start, PAGE, both), Err(Errno::ACCES));
    for page in 0..4 {
        let value = Some(page as u8 + 1);
        access(&mut regions, start + page * PAGE, value).unwrap();
    }
    // Code in the middle of memory that stays writable.
    let code = start + PAGE;
    regions.protect(code, PAGE, READ | EXECUTE).unwrap();
    regions.touch(code, EXECUTE).unwrap();
    assert_eq!(access(&mut regions, code, None), Ok(2));
    assert_eq!(access(&mut regions, code, Some(9)), Err(Errno::ACCES));
    for page in [0, 2, 3] {
        let address = start + page * PAGE;
        assert_eq!(access(&mut regions, address, Some(8)), Ok(page as u8 + 1));
    }
}

#[test]
fn requests_that_make_no_sense_change_nothing() {
    let mut regions = small();
    let start = regions.reserve(2 * PAGE, READ).unwrap();
    for (address, bytes, expected) in [
        (start + 1, PAGE, Errno::INVAL),
        (start, 0, Errno::INVAL),
        (start, u64::MAX, Errno::NOMEM),
        (END, PAGE, Errno::NOMEM),
        (0, PAGE, Errno::PERM),
        (FIRST - PAGE, PAGE, Errno::PERM),
    ] {
        assert_eq!(regions.place(address, bytes, READ), Err(expected));
    }
    assert_eq!(regions.protect(start, 3 * PAGE, 0), Err(Errno::NOMEM));
    assert_eq!(regions.reserve(END, READ), Err(Errno::NOMEM));
    assert_eq!(regions.reserve(u64::MAX, READ), Err(Errno::NOMEM));
    assert_eq!(
        regions.resize(start, 3 * PAGE, PAGE, true),
        Err(Errno::FAULT)
    );
    assert_eq!(access(&mut regions, start + PAGE, None), Ok(0));
}

#[test]
fn running_out_of_memory_is_reported_and_heals() {
    let mut regions = small();
    regions.backing.limit = Some(CHUNK as usize);
    let start = regions.reserve(2 * CHUNK * PAGE, READ | WRITE).unwrap();
    access(&mut regions, start, Some(1)).unwrap();
    let other = start + CHUNK * PAGE;
    assert_eq!(access(&mut regions, other, None), Err(Errno::NOMEM));
    assert_eq!(access(&mut regions, start, None), Ok(1));
    regions.backing.limit = None;
    assert_eq!(access(&mut regions, other, None), Ok(0));
}

#[test]
fn growing_by_single_pages_does_not_use_up_the_table() {
    const PAGES: u64 = 5000;
    let mut regions = small();
    let start = 1 << 30;
    let value = |page: u64| (page % 251) as u8;
    regions.place(start, PAGE, READ | WRITE).unwrap();
    for page in 0..PAGES {
        if page > 0 {
            let bytes = page * PAGE;
            let result = regions.resize(start, bytes, bytes + PAGE, false);
            assert_eq!(result, Ok(start));
        }
        let old = access(&mut regions, start + page * PAGE, Some(value(page)));
        assert_eq!(old, Ok(0));
    }
    for page in 0..PAGES {
        let found = access(&mut regions, start + page * PAGE, None);
        assert_eq!(found, Ok(value(page)));
    }
}

#[test]
fn a_file_in_memory_is_not_forgotten() {
    const BASE: u64 = 0x10_0000;
    const KEPT: u64 = BASE + PAGE;
    let mut regions = small();
    regions.place(BASE, 3 * PAGE, READ | WRITE).unwrap();
    for page in 0..3 {
        access(&mut regions, BASE + page * PAGE, Some(7)).unwrap();
    }
    regions.describe(KEPT, PAGE, Source::File).unwrap();
    for (start, pages) in [(BASE, 3), (BASE, 2), (KEPT, 1), (KEPT, 2)] {
        assert_eq!(regions.forget(start, pages * PAGE), Err(Errno::INVAL));
    }
    let grown = regions.resize(KEPT, PAGE, 2 * PAGE, true);
    assert_eq!(grown, Err(Errno::INVAL), "the rest is in the file");
    // Refusing changed nothing, and the neighbours can be forgotten.
    for (page, left) in [(0, 0), (1, 7), (2, 0)] {
        let start = BASE + page * PAGE;
        assert_eq!(access(&mut regions, start, None), Ok(7));
        assert_eq!(regions.forget(start, PAGE).is_ok(), left == 0);
        assert_eq!(access(&mut regions, start, None), Ok(left));
    }
}

#[test]
fn nothing_makes_pages_after_a_file_accessible() {
    const BASE: u64 = 0x10_0000;
    let mut regions = small();
    regions.place(BASE, 3 * PAGE, READ | WRITE).unwrap();
    access(&mut regions, BASE + PAGE, Some(7)).unwrap();
    regions
        .describe(BASE + PAGE, PAGE, Source::Nothing)
        .unwrap();
    for allowed in [READ, READ | WRITE, 0, READ] {
        regions.protect(BASE, 3 * PAGE, allowed).unwrap();
        for (page, there) in [(0, allowed != 0), (1, false), (2, allowed != 0)] {
            let found = access(&mut regions, BASE + page * PAGE, None);
            assert_eq!(found.is_ok(), there);
        }
    }
    // Something else can take the place.
    regions.place(BASE + PAGE, PAGE, READ).unwrap();
    assert_eq!(access(&mut regions, BASE + PAGE, None), Ok(0));
}

#[test]
fn nothing_lands_right_below_the_first_stack() {
    let mut regions = small();
    let stack = END - 8 * PAGE;
    regions.place(stack, 8 * PAGE, READ | WRITE).unwrap();
    let first = regions.reserve(PAGE, READ).unwrap();
    assert_eq!(first, HIGHEST - PAGE);
    assert_eq!(access(&mut regions, stack - 1, None), Err(Errno::FAULT));
    regions.place(HIGHEST - 3 * PAGE, PAGE, READ).unwrap();
    assert_eq!(regions.reserve(PAGE, READ), Ok(HIGHEST - 2 * PAGE));
    assert_eq!(regions.reserve(2 * PAGE, READ), Ok(HIGHEST - 5 * PAGE));
}

#[test]
fn a_new_program_finds_nothing_of_the_old_one() {
    let mut regions = small();
    let start = regions.reserve(3 * PAGE, READ | WRITE).unwrap();
    regions.protect(start + PAGE, PAGE, READ).unwrap();
    access(&mut regions, start, Some(7)).unwrap();
    regions.clear(Machine::default());
    assert_eq!(access(&mut regions, start, None), Err(Errno::FAULT));
    assert!(regions.is_free(start, 3 * PAGE));
    regions.place(start, PAGE, READ).unwrap();
    assert_eq!(access(&mut regions, start, None), Ok(0));
}

#[test]
fn a_copy_shares_memory_until_someone_writes() {
    const BASE: u64 = 0x10_0000;
    const NEXT: u64 = BASE + CHUNK * PAGE;
    let (mut first, mut second) = (small(), small());
    first.place(BASE, 2 * CHUNK * PAGE, READ | WRITE).unwrap();
    for address in [BASE, BASE + PAGE, NEXT] {
        access(&mut first, address, Some(7)).unwrap();
    }
    first.copy_to(&mut second).unwrap();
    first.share();
    first.backing.limit = Some(CHUNK as usize);
    second.backing.limit = Some(0);
    for address in [BASE, BASE + PAGE, NEXT] {
        for regions in [&mut first, &mut second] {
            assert_eq!(access(regions, address, None), Ok(7));
        }
    }
    // One write is enough to separate the piece, but not the others.
    assert_eq!(access(&mut first, BASE, Some(8)), Ok(7));
    assert_eq!(access(&mut first, BASE + PAGE, Some(9)), Ok(7));
    assert_eq!(access(&mut second, BASE, Some(6)), Err(Errno::NOMEM));
    assert_eq!(access(&mut first, NEXT, Some(8)), Err(Errno::NOMEM));
    second.backing.limit = None;
    assert_eq!(access(&mut second, BASE, Some(6)), Ok(7));
    for (address, values) in [(BASE, [8, 6]), (BASE + PAGE, [9, 7]), (NEXT, [7, 7])] {
        let found = [&mut first, &mut second].map(|r| access(r, address, None).unwrap());
        assert_eq!(found, values);
    }
}

#[test]
fn a_copy_knows_which_memory_has_a_file() {
    const BASE: u64 = 0x10_0000;
    let (mut regions, mut other) = (small(), small());
    regions.place(BASE, 2 * PAGE, READ | WRITE).unwrap();
    access(&mut regions, BASE, Some(7)).unwrap();
    regions.describe(BASE, PAGE, Source::File).unwrap();
    regions
        .describe(BASE + PAGE, PAGE, Source::Nothing)
        .unwrap();
    regions.copy_to(&mut other).unwrap();
    regions.share();
    assert_eq!(other.forget(BASE, PAGE), Err(Errno::INVAL));
    assert_eq!(access(&mut other, BASE, None), Ok(7));
    assert_eq!(access(&mut other, BASE + PAGE, None), Err(Errno::FAULT));
}

#[test]
fn a_copy_that_does_not_fit_changes_nothing() {
    const BASE: u64 = 0x10_0000;
    let mut regions = small();
    for page in [0, 2, 4] {
        let address = BASE + page * PAGE;
        regions.place(address, PAGE, READ | WRITE).unwrap();
        access(&mut regions, address, Some(7)).unwrap();
    }
    let places = std::vec![None, None];
    let mut other = Regions::new(Machine::default(), places.leak());
    assert_eq!(regions.copy_to(&mut other), Err(Errno::NOMEM));
    other.clear(Machine::default());
    assert_eq!(access(&mut other, BASE, None), Err(Errno::FAULT));
    // Nobody shares it, so writing takes no memory.
    regions.backing.limit = Some(0);
    for page in [0, 2, 4] {
        assert_eq!(access(&mut regions, BASE + page * PAGE, Some(8)), Ok(7));
    }
}

/// Compare long runs of random requests with a table of single pages. Now
/// and then one process becomes a copy of another.
#[test]
fn random_requests_agree_with_a_simple_model() {
    const PAGES: u64 = 400;
    const BASE: u64 = HIGHEST - PAGES * PAGE;
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = move |limit: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % limit
    };
    for _ in 0..40 {
        let mut processes = [const { None }; 3];
        let mut regions = small();
        // Keep everything inside the pages that the model knows.
        regions.place(FIRST, BASE - FIRST, 0).unwrap();
        processes[0] = Some((regions, BTreeMap::<u64, (u8, u8)>::new()));
        for _ in 0..3000 {
            let (from, to) = (random(3) as usize, random(3) as usize);
            if from != to && random(50) == 0 && processes[from].is_some() {
                let mut copy = small();
                let (regions, model) = processes[from].as_mut().unwrap();
                regions.copy_to(&mut copy).unwrap();
                regions.share();
                processes[to] = Some((copy, model.clone()));
            }
            let Some((regions, model)) = &mut processes[from] else {
                continue;
            };
            let page = random(PAGES);
            let most = if random(4) == 0 { 150 } else { 12 };
            let count = 1 + random(most).min(PAGES - page - 1);
            let (start, bytes) = (BASE + page * PAGE, count * PAGE);
            let allowed = [0, READ, READ | WRITE, READ | WRITE, READ | EXECUTE][random(5) as usize];
            let all = (page..page + count).all(|page| model.contains_key(&page));
            match random(13) {
                0 => {
                    regions.place(start, bytes, allowed).unwrap();
                    model.extend((page..page + count).map(|page| (page, (allowed, 0))));
                }
                12 => {
                    if let Ok(found) = regions.reserve_for(start, bytes, allowed) {
                        let reserved = (found - BASE) / PAGE;
                        let taken = reserved..reserved + count;
                        assert!(!model.keys().any(|page| taken.contains(page)));
                        assert!(taken.end <= page || page + count <= taken.start);
                        let value = random(256) as u8;
                        let written = access(regions, found, Some(value)).is_ok();
                        regions.replace(start, bytes, found).unwrap();
                        model.extend((page..page + count).map(|page| (page, (allowed, 0))));
                        if written {
                            model.insert(page, (allowed, value));
                        }
                    }
                }
                1 => {
                    if let Ok(found) = regions.reserve(bytes, allowed) {
                        let page = (found - BASE) / PAGE;
                        for page in page..page + count {
                            assert_eq!(model.insert(page, (allowed, 0)), None);
                        }
                    }
                }
                2 => {
                    regions.remove(start, bytes).unwrap();
                    model.retain(|&at, _| !(page..page + count).contains(&at));
                }
                3 | 4 => {
                    let result = regions.protect(start, bytes, allowed);
                    assert_eq!(result.is_ok(), all);
                    if all {
                        for page in page..page + count {
                            model.get_mut(&page).unwrap().0 = allowed;
                        }
                    }
                }
                5 => {
                    let result = regions.forget(start, bytes);
                    assert_eq!(result.is_ok(), all);
                    if all {
                        for page in page..page + count {
                            model.get_mut(&page).unwrap().1 = 0;
                        }
                    }
                }
                6 => {
                    let new = 1 + random(60);
                    match regions.resize(start, bytes, new * PAGE, random(2) == 0) {
                        Ok(target) => {
                            assert!(all);
                            let last = model[&(page + count - 1)].0;
                            let old: Vec<_> = (page..page + count)
                                .map(|page| model.remove(&page).unwrap())
                                .collect();
                            let target = (target - BASE) / PAGE;
                            for index in 0..new {
                                let value = old.get(index as usize).copied();
                                let old = model.insert(target + index, value.unwrap_or((last, 0)));
                                assert_eq!(old, None, "moved onto something");
                            }
                        }
                        Err(error) => assert_eq!(error == Errno::FAULT, !all),
                    }
                }
                _ => {
                    let write = (random(2) == 0).then(|| random(256) as u8);
                    let expected = match (model.get_mut(&page), write) {
                        (None, _) => Err(Errno::FAULT),
                        (Some((access, _)), Some(_)) if *access & WRITE == 0 => Err(Errno::ACCES),
                        (Some((0, _)), _) => Err(Errno::ACCES),
                        (Some((_, value)), new) => {
                            let old = *value;
                            *value = new.unwrap_or(old);
                            Ok(old)
                        }
                    };
                    assert_eq!(access(regions, start, write), expected);
                }
            }
        }
        for (regions, model) in processes.iter_mut().flatten() {
            for page in 0..PAGES {
                let found = access(regions, BASE + page * PAGE, None).ok();
                let expected = model.get(&page).filter(|entry| entry.0 != 0);
                assert_eq!(found, expected.map(|entry| entry.1));
            }
        }
    }
}
