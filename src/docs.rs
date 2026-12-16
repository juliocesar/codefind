//! Markdown doc extraction into searchable sections by heading or bold-led paragraph.
//!
//! Skips fenced code blocks and configurable ignored directories (defaulting to `plans`) so prose
//! rules and documentation headings index cleanly without picking up code samples or draft plans.

use std::fs;
use std::path::Path;

pub const DEFAULT_IGNORED_DOCS: &[&str] = &["plans"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub path: String,
    pub line: usize,
    pub header: String,
}

pub fn is_doc(path: &str, ignored: &[&str]) -> bool {
    if !path.ends_with(".md") {
        return false;
    }
    !ignored.iter().any(|dir| {
        let prefix = format!("{dir}/");
        let mid = format!("/{dir}/");
        path.starts_with(&prefix) || path.contains(&mid)
    })
}

fn parse_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=4).contains(&hashes) {
        return None;
    }
    let after_hashes = &line[hashes..];
    let trimmed = after_hashes.trim_start_matches(char::is_whitespace);
    if trimmed.len() == after_hashes.len() {
        return None;
    }
    Some(trimmed)
}

fn strip_list_marker(text: &str) -> &str {
    if let Some(rest) = text.strip_prefix('-').or_else(|| text.strip_prefix('*')) {
        let trimmed = rest.trim_start_matches(char::is_whitespace);
        if trimmed.len() < rest.len() {
            return trimmed;
        }
        return text;
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(rest) = text[digits..].strip_prefix('.')
    {
        let trimmed = rest.trim_start_matches(char::is_whitespace);
        if trimmed.len() < rest.len() {
            return trimmed;
        }
    }
    text
}

fn is_list_item(line: &str) -> bool {
    let trimmed = line.trim_start_matches(char::is_whitespace);
    strip_list_marker(trimmed).len() < trimmed.len()
}

fn is_bold_lead(line: &str) -> bool {
    let after_prefix = strip_list_marker(line);
    let Some(after_open) = after_prefix.strip_prefix("**") else {
        return false;
    };
    let mut chars = after_open.chars();
    chars.next().is_some() && chars.as_str().contains("**")
}

fn squeeze_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_ws = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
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

fn paragraph_at(lines: &[&str], start: usize) -> String {
    let mut kept = vec![lines.get(start).copied().unwrap_or("")];
    for &line in lines.iter().skip(start + 1) {
        if line.trim().is_empty() || parse_heading(line).is_some() || is_list_item(line) {
            break;
        }
        kept.push(line);
    }
    squeeze_whitespace(&kept.join(" "))
}

pub fn sections_from_text(path: &str, text: &str) -> Vec<Section> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut sections = Vec::new();
    let mut fenced = false;

    for (index, &line) in lines.iter().enumerate() {
        if line.trim().starts_with("```") {
            fenced = !fenced;
        }
        if fenced {
            continue;
        }
        if let Some(heading) = parse_heading(line) {
            let body = lines[index + 1..].iter().position(|next| !next.trim().is_empty());
            let first = body
                .and_then(|offset| lines.get(index + 1 + offset).copied())
                .unwrap_or("");
            let next = match body {
                Some(offset) if parse_heading(first).is_none() && !is_list_item(first) => {
                    paragraph_at(&lines, index + 1 + offset)
                }
                _ => String::new(),
            };
            let header = if next.is_empty() {
                format!("{heading}.")
            } else {
                format!("{heading}. {next}")
            };
            sections.push(Section {
                path: path.to_owned(),
                line: index + 1,
                header,
            });
            continue;
        }
        if is_bold_lead(line) {
            let without_bold = paragraph_at(&lines, index).replace("**", "");
            let cleaned = strip_list_marker(&without_bold).to_owned();
            sections.push(Section {
                path: path.to_owned(),
                line: index + 1,
                header: cleaned,
            });
        }
    }

    sections
}

pub fn sections_of<S: AsRef<str>>(root: &Path, paths: &[S], ignored: &[&str]) -> Vec<Section> {
    let mut sections = Vec::new();
    for path in paths {
        let rel = path.as_ref();
        if !is_doc(rel, ignored) {
            continue;
        }
        let Ok(bytes) = fs::read(root.join(rel)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        sections.extend(sections_from_text(rel, &text));
    }
    sections
}
