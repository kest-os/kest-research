//! Repository checks shared by `cargo xtask check` and the full suite.

use crate::Result;
use std::fs;
use std::path::{Path, PathBuf};

const RULEBOOK: &str = "AGENTS.md";
const GLOSSARY: &str = "## Glossary";
const TEST_IMAGE_GATE: &str = "kernel/src/main.rs";
// These fixtures deliberately contain forbidden examples.
const EXEMPT: &str = "tools/xtask/src/rules/tests.rs";
const TEXT_EXTENSIONS: &[&str] = &[
    "md", "rs", "c", "h", "toml", "s", "ld", "yml", "yaml", "conf", "txt", "py",
];

fn sources(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if entry.file_name() != "target" && entry.file_name() != ".git" {
                sources(&path, paths)?;
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| TEXT_EXTENSIONS.contains(&e))
        {
            paths.push(path.strip_prefix(".")?.to_owned());
        }
    }
    Ok(())
}

pub fn check() -> Result<()> {
    let avoided = avoided_terms(&fs::read_to_string(RULEBOOK)?);
    if avoided.is_empty() {
        return Err(format!("{RULEBOOK} has no glossary").into());
    }

    let mut paths = Vec::new();
    sources(Path::new("."), &mut paths)?;
    paths.sort();
    let mut errors = Vec::new();
    for path in paths {
        if path == Path::new(EXEMPT) {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        if path.extension().is_some_and(|e| e == "md") {
            links(&path, &text, &mut errors)?;
        }
        if path.starts_with("kernel")
            && path != Path::new(TEST_IMAGE_GATE)
            && !path.starts_with("kernel/src/selftest")
            && text.contains(r#"feature = "selftest""#)
        {
            errors.push(format!(
                "{}: only {TEST_IMAGE_GATE} may enable selftest",
                path.display()
            ));
        }
        writing(&path, &text, &avoided, &mut errors);
    }
    if !errors.is_empty() {
        return Err(format!("\n  {}", errors.join("\n  ")).into());
    }
    Ok(())
}

fn writing(path: &Path, text: &str, avoided: &[(String, String)], errors: &mut Vec<String>) {
    let mut in_glossary = false;
    for (index, line) in text.lines().enumerate() {
        if line.starts_with('#') {
            in_glossary = path == Path::new(RULEBOOK) && line.trim() == GLOSSARY;
        }
        let line = without_urls(line);
        let number = index + 1;
        if let Some(found) = date(&line).or_else(|| plan_label(&line)) {
            errors.push(format!(
                "{}:{number}: remove date or plan label `{found}`",
                path.display()
            ));
        }
        // The glossary itself must name the terms to avoid.
        if in_glossary && line.starts_with('|') {
            continue;
        }
        let lower = line.to_lowercase();
        for (avoid, term) in avoided {
            if contains_term(&lower, avoid) {
                errors.push(format!(
                    "{}:{number}: write `{term}`, not `{avoid}`",
                    path.display()
                ));
            }
        }
    }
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

fn links(path: &Path, text: &str, errors: &mut Vec<String>) -> Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    for target in link_targets(text) {
        let (file, anchor) = target.split_once('#').unwrap_or((target, ""));
        let linked = if file.is_empty() {
            path.to_owned()
        } else {
            directory.join(file)
        };
        if !linked.exists() {
            errors.push(format!("{}: `{target}` leads nowhere", path.display()));
        } else if !anchor.is_empty() && linked.extension().is_some_and(|e| e == "md") {
            let headings = fs::read_to_string(&linked)?;
            if !anchors(&headings).iter().any(|known| known == anchor) {
                errors.push(format!("{}: `{target}` names no heading", path.display()));
            }
        }
    }
    Ok(())
}

/// Fenced examples can contain both shell comments and example links.
fn prose(markdown: &str) -> impl Iterator<Item = &str> {
    let mut fenced = false;
    markdown.lines().filter(move |line| {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            return false;
        }
        !fenced
    })
}

fn link_targets(markdown: &str) -> Vec<&str> {
    prose(markdown)
        .flat_map(|line| line.split("](").skip(1))
        .filter_map(|rest| rest.split_once(')').map(|(target, _)| target))
        .filter(|target| {
            !["http://", "https://", "mailto:"]
                .iter()
                .any(|scheme| target.starts_with(scheme))
        })
        .collect()
}

fn anchors(markdown: &str) -> Vec<String> {
    prose(markdown)
        .filter(|line| line.starts_with('#'))
        .map(|line| {
            line.trim_start_matches('#')
                .trim()
                .to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                .map(|c| if c == ' ' { '-' } else { c })
                .collect()
        })
        .collect()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The words of a line: maximal runs of letters, digits and underscores,
/// each with the text that follows it.
fn words(line: &str) -> impl Iterator<Item = (&str, &str)> {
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
        if is_year(word)
            && let Some(rest) = after.strip_prefix('-')
            && let Some((month, day)) = rest.split_once('-')
            && digits(month, 2)
            && day.get(..2).is_some_and(|d| digits(d, 2))
        {
            return Some(word);
        }
        if after.starts_with(' ')
            && MONTHS.iter().any(|month| word.eq_ignore_ascii_case(month))
            && words(after).next().is_some_and(|(year, _)| is_year(year))
        {
            return Some(word);
        }
    }
    None
}

/// A label from a plan: a capital letter directly followed by a number, as
/// in a numbered milestone, or a numbered step or phase.
fn plan_label(line: &str) -> Option<&str> {
    for (word, after) in words(line) {
        if matches!(word.strip_prefix('L'), Some("1" | "2"))
            && after.trim_start().split(|c| !is_word(c)).next() == Some("cache")
        {
            continue;
        }
        if let Some(number) = word.strip_prefix(['M', 'B', 'K', 'L', 'D'])
            && !number.is_empty()
            && number.bytes().all(|b| b.is_ascii_digit())
        {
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

fn avoided_terms(rulebook: &str) -> Vec<(String, String)> {
    let rows = rulebook
        .lines()
        .skip_while(|line| line.trim() != GLOSSARY)
        .skip(1)
        .take_while(|line| !line.starts_with('#'))
        .skip_while(|line| !line.starts_with('|'))
        .take_while(|line| line.starts_with('|'))
        .skip(2);

    let mut avoided = Vec::new();
    for row in rows {
        let mut cells = row.trim_matches('|').splitn(3, '|').map(str::trim);
        if let (Some(term), Some(_), Some(names)) = (cells.next(), cells.next(), cells.next()) {
            for name in names.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                avoided.push((name.to_lowercase(), term.trim_matches('*').to_owned()));
            }
        }
    }
    avoided
}

/// Match a whole word or phrase, including a trailing plural `s`.
fn contains_term(line: &str, term: &str) -> bool {
    line.match_indices(term).any(|(start, _)| {
        let after = &line[start + term.len()..];
        let suffix = after.strip_prefix('s').unwrap_or(after);
        !line[..start].ends_with(is_word) && !suffix.starts_with(is_word)
    })
}

#[cfg(test)]
mod tests;
