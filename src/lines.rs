//! Matching code line extraction and folder tree filtering over file headers.
//!
//! Filters comment lines and import or re-export plumbing before scoring lines on query stems and
//! exact identifiers, then selects the highest-scoring lines above the quorum floor in file order.

use crate::headers::Entry;
use crate::text::{folded, holds, query_of, stem_of, words_of};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    pub line: usize,
    pub text: String,
    pub held: usize,
}

fn is_comment_line(trimmed: &str) -> bool {
    trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#')
        || trimmed.starts_with("--")
}

fn is_word_token(text: &str) -> bool {
    let core = text.strip_suffix(',').unwrap_or(text);
    !core.is_empty()
        && core
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

fn starts_with_keyword_ws<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(keyword)?;
    let trimmed = rest.trim_start_matches(char::is_whitespace);
    (trimmed.len() < rest.len()).then_some(trimmed)
}

fn contains_from_ws(text: &str) -> bool {
    text.match_indices("from")
        .any(|(idx, _)| text[idx + 4..].chars().next().is_some_and(char::is_whitespace))
}

fn is_plumbing(trimmed: &str) -> bool {
    if starts_with_keyword_ws(trimmed, "import").is_some()
        || starts_with_keyword_ws(trimmed, "require").is_some()
        || starts_with_keyword_ws(trimmed, "require_relative").is_some()
    {
        return true;
    }
    if let Some(after_export) = starts_with_keyword_ws(trimmed, "export") {
        let after_type = starts_with_keyword_ws(after_export, "type").unwrap_or(after_export);
        if (after_type.starts_with('*') || after_type.starts_with('{')) && contains_from_ws(&after_type[1..]) {
            return true;
        }
    }
    if let Some(after_brace) = trimmed.strip_prefix('}') {
        let after_ws = after_brace.trim_start_matches(char::is_whitespace);
        if starts_with_keyword_ws(after_ws, "from").is_some() {
            return true;
        }
    }
    if is_word_token(trimmed) {
        return true;
    }
    if let Some(after_type) = starts_with_keyword_ws(trimmed, "type")
        && is_word_token(after_type)
    {
        return true;
    }
    false
}

pub fn lines_of<S: AsRef<str>>(text: &str, search: &[S], count: usize) -> Vec<LineMatch> {
    let query = query_of(search);
    let total_terms = query.stems.len() + query.exact.len();
    let mut scored = Vec::new();

    for (index, line) in text.split('\n').enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || is_comment_line(trimmed) || is_plumbing(trimmed) {
            continue;
        }
        let tokens: Vec<String> = words_of(line).into_iter().map(|word| stem_of(&word)).collect();
        let raw_line = folded(line);
        let held = query.stems.iter().filter(|word| holds(&tokens, word)).count()
            + query
                .exact
                .iter()
                .filter(|word| raw_line.contains(word.as_str()))
                .count();
        if held > 0 {
            scored.push(LineMatch {
                line: index + 1,
                text: trimmed.chars().take(160).collect(),
                held,
            });
        }
    }

    let best = scored.iter().map(|m| m.held).max().unwrap_or(0);
    let floor = 1.max(best.min(total_terms.div_ceil(2)));

    let mut picked: Vec<LineMatch> = scored.into_iter().filter(|m| m.held >= floor).collect();
    picked.sort_by(|a, b| b.held.cmp(&a.held).then_with(|| a.line.cmp(&b.line)));
    picked.truncate(count);
    picked.sort_by_key(|m| m.line);
    picked
}

pub fn tree_of(entries: &[Entry], dir: &str) -> Vec<Entry> {
    let prefix = format!("{}/", dir.trim_end_matches('/'));
    entries
        .iter()
        .filter(|entry| !entry.header.is_empty() && entry.path.starts_with(&prefix))
        .cloned()
        .collect()
}
