//! These tests spell out what the rules forbid, which is why the rules do
//! not read this file.

use super::{anchors, avoided_terms, contains_term, date, link_targets, plan_label, without_urls};

#[test]
fn web_addresses_are_left_out_of_what_the_rules_read() {
    assert_eq!(
        without_urls("see https://example.org/Some-Bootloader/2026-12-19 for more"),
        "see  for more"
    );
    assert_eq!(
        without_urls(r#"const A: &str = "https://a.example/x"; // and https://b.example"#),
        r#"const A: &str = ""; // and "#
    );
    assert_eq!(without_urls("no address here"), "no address here");
}

#[test]
fn links_are_found_outside_code_blocks_only() {
    let markdown = "\
See [the guide](docs/guide.md#testing) and [the site](https://example.org).
Two on a line: [a](a.md) and [b](#local).
```sh
echo '[not a link](nowhere.md)'
```
Mail [us](mailto:someone@example.org).";
    assert_eq!(
        link_targets(markdown),
        ["docs/guide.md#testing", "a.md", "#local"]
    );
}

#[test]
fn anchors_are_formed_like_the_hosting_site_forms_them() {
    let markdown = "\
# Engineering guide
## Two crates: decide, then act
### What a pass means
```text
# not a heading
```
## `cargo xtask` and CI";
    assert_eq!(
        anchors(markdown),
        [
            "engineering-guide",
            "two-crates-decide-then-act",
            "what-a-pass-means",
            "cargo-xtask-and-ci"
        ]
    );
}

#[test]
fn dates_are_found_in_both_common_forms() {
    for line in [
        "Accepted on 2026-12-19 by review.",
        "// 1999-01-31: first version",
        "Verified in December 2026.",
        "19 December 2026",
        "january 2001",
    ] {
        assert!(date(line).is_some(), "missed `{line}`");
    }
    for line in [
        "channel = \"1.100.1\"",
        "const RAM_BYTES: u64 = 256 << 20;",
        "0x2026-0x12",
        "the range 2000-2100",
        "frame 2026 of 4096",
        "It may take a while.",
        "march through every frame",
        "version 12.12.0",
        "b44200c2eea9016fbe4df96b532a2f76dcd46401ea41c381cb9e9b965052b75c",
    ] {
        assert_eq!(date(line), None, "flagged `{line}`");
    }
}

#[test]
fn plan_labels_are_found_and_ordinary_names_are_not() {
    for line in [
        "Closes M0 with all checks.",
        "// B5 uses one restricted pool",
        "see K3 and L7",
        "per D4, review is required",
        "Step 4 integrates the pool",
        "Phase 2 begins here",
        "Milestone 3",
    ] {
        assert!(plan_label(line).is_some(), "missed `{line}`");
    }
    for line in [
        "mov cr3, rsi",
        "COM1 at 0x3f8",
        "const K: [u32; 64] = [",
        "0xB5c0fbcf",
        "CR0, CR4 and EFER",
        "the M in MiB",
        "one step at a time",
        "Phase::Ready",
        "impl<const N: usize>",
        "L = 5",
        "D-bus",
        "ffff_ffff_8000_0000",
    ] {
        assert_eq!(plan_label(line), None, "flagged `{line}`");
    }
}

#[test]
fn cache_names_leave_other_plan_labels_visible() {
    for (line, expected) in [
        ("The L1 cache feeds the core.", None),
        ("See the L2 cache.", None),
        ("L1 cache and L2 cache", None),
        ("L2  cache", None),
        ("L1", Some("L1")),
        ("L1 cache in L2", Some("L2")),
        ("L2 cache in Phase 3", Some("Phase")),
        ("L1 cacheline", Some("L1")),
        ("L2 cache_size", Some("L2")),
        ("L1: cache policy", Some("L1")),
        ("L7 cache", Some("L7")),
        ("M1 cache", Some("M1")),
    ] {
        assert_eq!(plan_label(line), expected, "{line}");
    }
}

#[test]
fn the_glossary_table_lists_what_not_to_write() {
    let rulebook = "\
# Guide

## Glossary

Some introduction.

| Term | Meaning | Do not write |
| --- | --- | --- |
| **loader** | Limine. | bootloader, boot loader |
| frame | 4 KiB of physical memory. | physical page |
| page | 4 KiB of virtual address space. | |

## Next section

| Not | A | Glossary |
";
    assert_eq!(
        avoided_terms(rulebook),
        [
            ("bootloader".to_owned(), "loader".to_owned()),
            ("boot loader".to_owned(), "loader".to_owned()),
            ("physical page".to_owned(), "frame".to_owned()),
        ]
    );
    assert!(avoided_terms("# No glossary here").is_empty());
}

#[test]
fn an_avoided_term_matches_as_a_whole_word_or_phrase() {
    for line in [
        "the bootloader hands over",
        "two bootloaders",
        "(bootloader)",
        "bootloader",
        "a `bootloader`.",
    ] {
        assert!(contains_term(line, "bootloader"), "missed `{line}`");
    }
    for line in [
        "bootloader_reclaimable",
        "the_bootloader",
        "rebootloader",
        "bootloaderish",
        "boot loader",
        "",
    ] {
        assert!(!contains_term(line, "bootloader"), "flagged `{line}`");
    }
    assert!(contains_term("the boot loader starts", "boot loader"));
    assert!(contains_term("a pool, not an allocator", "allocator"));
    assert!(!contains_term("a reallocator", "allocator"));
}

#[test]
fn an_empty_glossary_cannot_take_terms_from_another_section() {
    let guide = "## Glossary\n\n## Other\n| A | B | C |\n| --- | --- | --- |\n| a | b | c |";
    assert!(avoided_terms(guide).is_empty());
}

#[test]
fn only_the_glossary_may_list_avoided_terms() {
    let guide = "## Glossary\n| Term | Meaning | Avoid |\n| --- | --- | --- |\n\
                 | pool | Frames | allocator |\n## Testing\n| allocator |\n";
    let mut errors = Vec::new();
    super::writing(
        std::path::Path::new(super::RULEBOOK),
        guide,
        &avoided_terms(guide),
        &mut errors,
    );
    assert_eq!(errors, ["AGENTS.md:6: write `pool`, not `allocator`"]);
}
