//! Repository rules that no compiler checks.
//!
//! `AGENTS.md` states the rules. The ones that can be decided by reading
//! files are decided here, so that they hold because a check fails and not
//! because everyone remembers them.

use crate::Result;
use std::fs;
use std::path::{Path, PathBuf};

/// The rulebook, whose glossary lists the words not to write.
const RULEBOOK: &str = "AGENTS.md";
/// The tests of these rules must spell out what the rules forbid, so they
/// are the one file the rules do not read.
const EXEMPT: &str = "tools/xtask/src/rules/tests.rs";
/// The only file outside `kernel/src/selftest` that may name the feature.
const TEST_IMAGE_GATE: &str = "kernel/src/main.rs";
const TEXT_EXTENSIONS: [&str; 9] = ["md", "rs", "toml", "s", "ld", "yml", "yaml", "conf", "txt"];

/// Every text file of the repository with its contents, in a stable order.
fn sources() -> Result<Vec<(PathBuf, String)>> {
    fn walk(directory: &Path, found: &mut Vec<(PathBuf, String)>) -> Result<()> {
        let mut entries: Vec<_> = fs::read_dir(directory)?.collect::<std::io::Result<_>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name();
            if entry.file_type()?.is_dir() {
                if name != "target" && name != ".git" {
                    walk(&path, found)?;
                }
            } else if path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| TEXT_EXTENSIONS.contains(&extension))
            {
                let relative = path.strip_prefix("./").unwrap_or(&path).to_owned();
                if relative != Path::new(EXEMPT) {
                    found.push((relative, fs::read_to_string(&path)?));
                }
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(Path::new("."), &mut found)?;
    Ok(found)
}

/// `line` without its web addresses, which are names chosen by others.
fn without_urls(line: &str) -> String {
    let mut kept = String::new();
    let mut rest = line;
    while let Some(start) = rest.find("https://") {
        kept.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | ')' | '>'))
            .unwrap_or(url.len());
        rest = &url[end..];
    }
    kept + rest
}

fn fail_on(violations: Vec<String>) -> Result<()> {
    if violations.is_empty() {
        return Ok(());
    }
    Err(format!("\n  {}", violations.join("\n  ")).into())
}

/// Every relative Markdown link must lead to a file, and every anchor to a
/// heading in it.
pub fn links() -> Result<()> {
    let mut violations = Vec::new();
    for (path, text) in sources()? {
        if path.extension().is_none_or(|extension| extension != "md") {
            continue;
        }
        let directory = path.parent().unwrap_or(Path::new("."));
        for target in link_targets(&text) {
            let (file, anchor) = target.split_once('#').unwrap_or((target, ""));
            let linked = if file.is_empty() {
                path.clone()
            } else {
                directory.join(file)
            };
            if !linked.exists() {
                violations.push(format!("{}: `{target}` leads nowhere", path.display()));
            } else if !anchor.is_empty() && linked.extension().is_some_and(|e| e == "md") {
                let headings = fs::read_to_string(&linked)?;
                if !anchors(&headings).iter().any(|known| known == anchor) {
                    violations.push(format!("{}: `{target}` names no heading", path.display()));
                }
            }
        }
    }
    fail_on(violations)
}

/// The test image may differ from the kernel only through `main.rs` and the
/// `selftest` module.
pub fn test_gates() -> Result<()> {
    let mut violations = Vec::new();
    for (path, text) in sources()? {
        let allowed = path == Path::new(TEST_IMAGE_GATE) || path.starts_with("kernel/src/selftest");
        if path.starts_with("kernel") && !allowed && text.contains(r#"feature = "selftest""#) {
            violations.push(format!(
                "{}: only {TEST_IMAGE_GATE} may depend on the `selftest` feature",
                path.display()
            ));
        }
    }
    fail_on(violations)
}

/// The tree describes the system as it is: no dates and no labels from a
/// plan.
pub fn no_dates_or_plan_labels() -> Result<()> {
    let mut violations = Vec::new();
    for (path, text) in sources()? {
        for (number, line) in text.lines().enumerate() {
            let line = without_urls(line);
            if let Some(found) = date(&line).or_else(|| plan_label(&line)) {
                violations.push(format!("{}:{}: `{found}`", path.display(), number + 1));
            }
        }
    }
    fail_on(violations)
}

/// Every concept has one name. The glossary in the rulebook lists the other
/// names it must not be given.
pub fn vocabulary() -> Result<()> {
    let glossary = fs::read_to_string(RULEBOOK)?;
    let avoided = avoided_terms(&glossary);
    if avoided.is_empty() {
        return Err(format!("{RULEBOOK} has no glossary").into());
    }
    let mut violations = Vec::new();
    for (path, text) in sources()? {
        let is_rulebook = path == Path::new(RULEBOOK);
        for (number, line) in text.lines().enumerate() {
            // The glossary itself has to name what it rules out.
            if is_rulebook && line.starts_with('|') {
                continue;
            }
            let lowercase = without_urls(line).to_lowercase();
            for (avoid, term) in &avoided {
                if contains_term(&lowercase, avoid) {
                    violations.push(format!(
                        "{}:{}: write `{term}`, not `{avoid}`",
                        path.display(),
                        number + 1
                    ));
                }
            }
        }
    }
    fail_on(violations)
}

/// The targets of the relative links in a Markdown document. Links inside
/// fenced code blocks are examples, not links.
fn link_targets(markdown: &str) -> Vec<&str> {
    let mut targets = Vec::new();
    let mut fenced = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut rest = line;
        while let Some(start) = rest.find("](") {
            rest = &rest[start + 2..];
            let Some(end) = rest.find(')') else { break };
            let target = &rest[..end];
            let external = ["http://", "https://", "mailto:"]
                .iter()
                .any(|scheme| target.starts_with(scheme));
            if !external {
                targets.push(target);
            }
            rest = &rest[end..];
        }
    }
    targets
}

/// The anchors of a document's headings, formed the way GitHub forms them:
/// lowercase, punctuation dropped, spaces turned into hyphens.
fn anchors(markdown: &str) -> Vec<String> {
    let mut fenced = false;
    let mut found = Vec::new();
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced && line.starts_with('#') {
            let title = line.trim_start_matches('#').trim();
            found.push(
                title
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                    .map(|c| if c == ' ' { '-' } else { c })
                    .collect(),
            );
        }
    }
    found
}

/// The words of a line: maximal runs of letters, digits and underscores,
/// each with the text that follows it.
fn words(line: &str) -> impl Iterator<Item = (&str, &str)> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = line;
    std::iter::from_fn(move || {
        let start = rest.find(is_word)?;
        let from = &rest[start..];
        let end = from.find(|c| !is_word(c)).unwrap_or(from.len());
        rest = &from[end..];
        Some((&from[..end], rest))
    })
}

/// A calendar date: year, month and day joined by hyphens, or a month name
/// followed by a year.
fn date(line: &str) -> Option<&str> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let digits =
        |text: &str, count| text.len() == count && text.bytes().all(|b| b.is_ascii_digit());
    let is_year =
        |text: &str| digits(text, 4) && (text.starts_with("19") || text.starts_with("20"));
    for (word, after) in words(line) {
        if is_year(word) {
            // Year, month and day joined by hyphens.
            let mut parts = after.splitn(3, '-');
            let joined = parts.next() == Some("")
                && parts.next().is_some_and(|month| digits(month, 2))
                && parts
                    .next()
                    .is_some_and(|day| digits(day.get(..2).unwrap_or_default(), 2));
            if joined {
                return Some(word);
            }
        }
        if MONTHS.contains(&word.to_lowercase().as_str()) {
            let next = words(after).next();
            if next.is_some_and(|(year, _)| is_year(year)) && after.starts_with(' ') {
                return Some(word);
            }
        }
    }
    None
}

/// A label from a plan: a capital letter directly followed by a number, as
/// in a numbered milestone, or a numbered step or phase.
fn plan_label(line: &str) -> Option<&str> {
    for (word, after) in words(line) {
        let mut characters = word.chars();
        let letter = characters.next()?;
        let number = characters.as_str();
        let numbered = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
        if numbered && matches!(letter, 'M' | 'B' | 'K' | 'L' | 'D') {
            return Some(word);
        }
        let counted = after
            .strip_prefix(' ')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        if counted && matches!(word, "Step" | "Phase" | "Milestone" | "Stage" | "Sprint") {
            return Some(word);
        }
    }
    None
}

/// The glossary's avoided names with the term to write instead.
///
/// The glossary is the table under the `## Glossary` heading. Its first
/// column is the term and its last column lists, separated by commas, the
/// names not to use for it.
fn avoided_terms(rulebook: &str) -> Vec<(String, String)> {
    let mut avoided = Vec::new();
    let table = rulebook
        .lines()
        .skip_while(|line| line.trim() != "## Glossary")
        .skip(1)
        .skip_while(|line| !line.starts_with('|'))
        .take_while(|line| line.starts_with('|'))
        .skip(2);
    for row in table {
        let cells: Vec<&str> = row.trim_matches('|').split('|').map(str::trim).collect();
        let (Some(term), Some(names)) = (cells.first(), cells.last()) else {
            continue;
        };
        if cells.len() < 3 {
            continue;
        }
        let term = term.trim_matches('*');
        for name in names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            avoided.push((name.to_lowercase(), term.to_owned()));
        }
    }
    avoided
}

/// Whether `line`, already in lowercase, uses `term` as a word or phrase of
/// its own, in the singular or with a plural `s`.
fn contains_term(line: &str, term: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(found) = line[from..].find(term) {
        let start = from + found;
        let end = start + term.len();
        let before = line[..start].chars().next_back();
        let after = line[end..].strip_prefix('s').unwrap_or(&line[end..]);
        if !before.is_some_and(is_word) && !after.starts_with(is_word) {
            return true;
        }
        from = end;
    }
    false
}

#[cfg(test)]
mod tests;
