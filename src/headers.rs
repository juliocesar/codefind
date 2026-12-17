//! File opening header comment extraction and first-sentence slicing.
//!
//! Reads only the first 16,384 bytes of each file, since a header sits at the top or nowhere and
//! datasets can be megabytes. Supports C-style blocks, line and doc slashes, HTML comments, SQL
//! dashes, hash comments on shell, config or shebang files, Python triple-quoted module
//! docstrings, and Ruby comment blocks above the first class or module once magic comments are skipped.

use rayon::prelude::*;
use serde::Serialize;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

pub const OPENING_BYTES: usize = 16_384;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub path: String,
    pub header: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeaderRecord {
    pub path: String,
    pub header: String,
    #[serde(rename = "firstSentence")]
    pub first_sentence: String,
}

fn is_js_whitespace(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{0085}') || ch == '\u{FEFF}'
}

fn trim_js(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn trim_start_js(text: &str) -> &str {
    text.trim_start_matches(is_js_whitespace)
}

fn strip_one_js_whitespace(text: &str) -> &str {
    match text.chars().next() {
        Some(ch) if is_js_whitespace(ch) => &text[ch.len_utf8()..],
        _ => text,
    }
}

fn squeezed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_ws = true;

    for ch in text.chars() {
        if is_js_whitespace(ch) {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }

    out
}

fn is_hash_commented(path: &str) -> bool {
    path.ends_with(".sh")
        || path.ends_with(".yml")
        || path.ends_with(".yaml")
        || path.ends_with(".toml")
        || path.ends_with("Dockerfile")
        || path.ends_with(".gitignore")
        || path.ends_with(".dockerignore")
        || path.ends_with(".env.example")
}

fn lines_opening<'a, F>(lines: &[&'a str], mut strip: F) -> Vec<&'a str>
where
    F: FnMut(&'a str) -> Option<&'a str>,
{
    let mut kept = Vec::new();
    for &line in lines {
        match strip(line) {
            Some(rest) => kept.push(rest),
            None => break,
        }
    }
    kept
}

fn strip_slash_comment(line: &str) -> Option<&str> {
    let s = trim_start_js(line).strip_prefix("//")?;
    let s = s.strip_prefix('/').or_else(|| s.strip_prefix('!')).unwrap_or(s);
    Some(s.strip_prefix(' ').unwrap_or(s))
}

fn strip_sql_comment(line: &str) -> Option<&str> {
    let s = line.strip_prefix("--")?;
    Some(strip_one_js_whitespace(s))
}

fn strip_hash_comment(line: &str) -> Option<&str> {
    let s = line.strip_prefix('#')?;
    Some(strip_one_js_whitespace(s))
}

fn python_docstring_open(trimmed: &str) -> Option<(&'static str, &str)> {
    let s = trimmed.strip_prefix(['r', 'R', 'u', 'U']).unwrap_or(trimmed);
    if let Some(after) = s.strip_prefix("\"\"\"") {
        Some(("\"\"\"", after))
    } else if let Some(after) = s.strip_prefix("'''") {
        Some(("'''", after))
    } else {
        None
    }
}

fn is_ruby_source(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    name == "Gemfile"
        || name == "Rakefile"
        || lower.ends_with(".rb")
        || lower.ends_with(".rake")
        || lower.ends_with(".gemspec")
        || lower.ends_with(".ru")
}

fn is_ruby_directive(comment: &str) -> bool {
    let lower = comment.trim().to_ascii_lowercase();
    lower == ":nodoc:"
        || lower.starts_with("-*-")
        || lower.starts_with("rubocop:")
        || lower.starts_with("typed:")
        || lower.starts_with("frozen_string_literal:")
        || lower.starts_with("encoding:")
        || lower.starts_with("coding:")
        || lower.starts_with("warn_indent:")
        || lower.starts_with("shareable_constant_value:")
}

fn is_license_notice(header: &str) -> bool {
    let lower = header.to_ascii_lowercase();
    lower.contains("copyright") || lower.contains("license") || lower.contains("all rights reserved")
}

fn ruby_header_of(lines: &[&str]) -> String {
    let mut block: Vec<&str> = Vec::new();
    let mut generated = false;
    let mut in_block_comment = false;

    for line in lines {
        let trimmed = trim_js(line);
        if in_block_comment {
            if line.starts_with("=end") {
                in_block_comment = false;
            } else {
                block.push(trimmed);
            }
            continue;
        }
        if line.starts_with("=begin") {
            in_block_comment = true;
            continue;
        }
        if let Some(comment) = trimmed.strip_prefix('#') {
            let comment = strip_one_js_whitespace(comment);
            if generated || is_ruby_directive(comment) {
                continue;
            }
            if comment.trim_start().starts_with("==") {
                generated = true;
                block.clear();
                continue;
            }
            block.push(comment);
            continue;
        }

        generated = false;
        let header = squeezed(&block.join(" "));
        block.clear();
        if !header.is_empty() && !is_license_notice(&header) {
            return header;
        }

        let is_preamble = trimmed.is_empty()
            || trimmed.starts_with("require ")
            || trimmed.starts_with("require_relative ")
            || trimmed.starts_with("module ");
        if !is_preamble {
            return String::new();
        }
    }

    let header = squeezed(&block.join(" "));
    if is_license_notice(&header) {
        String::new()
    } else {
        header
    }
}

pub fn read_opening(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut buf = [0u8; OPENING_BYTES];
    let mut total = 0;

    while total < OPENING_BYTES {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }

    Ok(String::from_utf8_lossy(&buf[..total]).into_owned())
}

pub fn header_of(path: &str, text: &str) -> String {
    let all: Vec<&str> = text.split('\n').collect();
    let has_shebang = all.first().is_some_and(|line| line.starts_with("#!"));
    let lines = if has_shebang { &all[1..] } else { &all[..] };
    let start = lines.iter().position(|line| !trim_js(line).is_empty());
    let rest = match start {
        Some(idx) => &lines[idx..],
        None => &[],
    };
    let first = rest.first().map(|line| trim_js(line)).unwrap_or("");

    if is_ruby_source(path) {
        return ruby_header_of(rest);
    }

    if first.starts_with("/*") {
        let joined = rest.join("\n");
        let trimmed_start = trim_start_js(&joined);
        let after_open = trimmed_start
            .strip_prefix("/**")
            .or_else(|| trimmed_start.strip_prefix("/*"))
            .unwrap_or("");
        let block = match after_open.find("*/") {
            Some(end) => &after_open[..end],
            None => after_open,
        };
        let cleaned = block
            .split('\n')
            .map(|line| {
                let trimmed = trim_start_js(line);
                if let Some(after_star) = trimmed.strip_prefix('*') {
                    after_star.strip_prefix(' ').unwrap_or(after_star)
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        return squeezed(&cleaned);
    }

    if first.starts_with("//") {
        return squeezed(&lines_opening(rest, strip_slash_comment).join(" "));
    }

    if first.starts_with("<!--") {
        let joined = rest.join("\n");
        if let Some(after_open) = joined.find("<!--").map(|idx| &joined[idx + 4..])
            && let Some(end) = after_open.find("-->")
        {
            return squeezed(&after_open[..end]);
        }
        return String::new();
    }

    if first.starts_with("--") && path.ends_with(".sql") {
        return squeezed(&lines_opening(rest, strip_sql_comment).join(" "));
    }

    if first.starts_with('#') && (is_hash_commented(path) || has_shebang) {
        return squeezed(&lines_opening(rest, strip_hash_comment).join(" "));
    }

    if path.ends_with(".py") {
        let joined = rest.join("\n");
        let trimmed_start = trim_start_js(&joined);
        if let Some((quote, after_open)) = python_docstring_open(trimmed_start) {
            return match after_open.find(quote) {
                Some(end) => squeezed(&after_open[..end]),
                None => String::new(),
            };
        }
    }

    String::new()
}

pub fn first_sentence_of(header: &str) -> &str {
    for (idx, ch) in header.char_indices() {
        if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            return header;
        }
        if matches!(ch, '.' | '!' | '?') {
            let after = &header[idx + 1..];
            if after.is_empty() {
                return &header[..=idx];
            }
            let rest = trim_start_js(after);
            if rest.len() < after.len()
                && rest
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_uppercase() || matches!(c, '`' | '(' | '"' | '\''))
            {
                return &header[..=idx];
            }
        }
    }
    header
}

pub fn entries_of(root: &Path, paths: &[String]) -> Vec<Entry> {
    let mut unique: Vec<&str> = paths.iter().map(String::as_str).collect();
    unique.sort_unstable();
    unique.dedup();

    unique
        .par_iter()
        .filter_map(|&rel| {
            let full = root.join(rel);
            if !fs::metadata(&full).is_ok_and(|m| m.is_file()) {
                return None;
            }
            let text = read_opening(&full).unwrap_or_default();
            Some(Entry {
                path: rel.to_owned(),
                header: header_of(rel, &text),
            })
        })
        .collect()
}

pub fn records_of(root: &Path, paths: &[String]) -> Vec<HeaderRecord> {
    entries_of(root, paths)
        .into_iter()
        .map(|entry| {
            let first_sentence = first_sentence_of(&entry.header).to_owned();
            HeaderRecord {
                path: entry.path,
                header: entry.header,
                first_sentence,
            }
        })
        .collect()
}
