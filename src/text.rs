//! Text folding, conservative Porter stemming, query parsing, and identifier tokenization.
//!
//! Mirrors the exact normalization, stemming, noise-filtering, and tokenization rules used by
//! BM25F header scoring, line matching, and FTS5 body indexing.

use std::collections::HashSet;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

pub const IGNORED: &[&str] = &[
    "an", "and", "are", "as", "at", "be", "by", "do", "does", "for", "from", "has", "have", "how", "if", "in", "into",
    "is", "it", "its", "no", "not", "of", "on", "or", "so", "that", "the", "there", "this", "to", "up", "was", "we",
    "what", "when", "where", "which", "who", "why", "with",
];

pub const PATH_NOISE: &[&str] = &[
    "cjs", "erb", "js", "json", "md", "mjs", "mts", "rb", "rs", "sql", "src", "ts", "tsx",
];

pub const CODE_NOISE: &[&str] = &[
    "async",
    "await",
    "boolean",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "crate",
    "default",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "fn",
    "from",
    "function",
    "impl",
    "implements",
    "import",
    "interface",
    "keyof",
    "let",
    "match",
    "mut",
    "new",
    "null",
    "number",
    "private",
    "pub",
    "public",
    "readonly",
    "return",
    "self",
    "static",
    "string",
    "struct",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "use",
    "var",
    "void",
    "while",
];

pub const RUBY_NOISE: &[&str] = &["def", "elsif", "ensure", "nil", "require", "rescue", "unless", "yield"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub stems: Vec<String>,
    pub exact: Vec<String>,
    pub raw_terms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyTokens {
    pub exact: String,
    pub stems: String,
}

pub fn is_ignored(word: &str) -> bool {
    IGNORED.binary_search(&word).is_ok()
}

pub fn is_path_noise(word: &str) -> bool {
    PATH_NOISE.binary_search(&word).is_ok()
}

pub fn is_code_noise(word: &str) -> bool {
    CODE_NOISE.binary_search(&word).is_ok()
}

pub fn is_ruby_noise(word: &str) -> bool {
    is_code_noise(word) || RUBY_NOISE.binary_search(&word).is_ok()
}

fn is_combining_mark(ch: char) -> bool {
    matches!(
        get_general_category(ch),
        GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark | GeneralCategory::EnclosingMark
    )
}

pub fn folded(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let stripped: String = text.nfd().filter(|&ch| !is_combining_mark(ch)).collect();
    stripped.to_lowercase()
}

fn is_vowel(ch: char) -> bool {
    matches!(ch, 'a' | 'e' | 'i' | 'o' | 'u' | 'y')
}

fn is_all_digits(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

fn dedouble(word: &mut String) {
    if word.chars().count() <= 3 {
        return;
    }
    let mut chars = word.chars().rev();
    if let (Some(last), Some(prev)) = (chars.next(), chars.next())
        && last == prev
        && !matches!(last, 'a' | 'e' | 'i' | 'o' | 'u' | 'l' | 's' | 'z')
    {
        word.truncate(word.len() - last.len_utf8());
    }
}

fn measure_of(word: &str) -> usize {
    let mut count = 0;
    let mut prev_vowel = false;
    for ch in word.chars() {
        let vowel = is_vowel(ch);
        if prev_vowel && !vowel {
            count += 1;
        }
        prev_vowel = vowel;
    }
    count
}

fn ends_cvc(word: &str) -> bool {
    let mut chars = word.chars().rev();
    let (Some(c3), Some(c2), Some(c1)) = (chars.next(), chars.next(), chars.next()) else {
        return false;
    };
    !is_vowel(c1) && is_vowel(c2) && !is_vowel(c3) && !matches!(c3, 'w' | 'x')
}

pub fn stem_of(raw: &str) -> String {
    let mut word = folded(raw);
    let len = word.chars().count();
    if len < 4 || is_all_digits(&word) {
        return word;
    }

    if len > 4 && word.ends_with("ies") {
        word.truncate(word.len() - 3);
        word.push('i');
    } else if len > 4
        && (word.ends_with("sses") || word.ends_with("xes") || word.ends_with("ches") || word.ends_with("shes"))
    {
        word.truncate(word.len() - 2);
    } else if word.ends_with('s') && !(word.ends_with("ss") || word.ends_with("us") || word.ends_with("is")) {
        word.pop();
    }

    let len = word.chars().count();
    if len > 8 && (word.ends_with("ational") || word.ends_with("ization")) {
        word.truncate(word.len() - 5);
    } else if len > 7 && word.ends_with("ation") {
        word.truncate(word.len() - 5);
        dedouble(&mut word);
    } else if len > 6 && (word.ends_with("tion") || word.ends_with("sion")) {
        word.truncate(word.len() - 3);
    } else if len > 7 && word.ends_with("ment") {
        word.truncate(word.len() - 4);
    } else if len > 6 && (word.ends_with("able") || word.ends_with("ible")) {
        word.truncate(word.len() - 4);
        dedouble(&mut word);
    } else if len > 5 && word.ends_with("ing") {
        word.truncate(word.len() - 3);
        dedouble(&mut word);
    } else if len > 4 && word.ends_with("ed") {
        word.truncate(word.len() - 2);
        dedouble(&mut word);
    }

    let len = word.chars().count();
    if len > 3 && word.ends_with('e') && !(word.ends_with("ee") || word.ends_with("ie") || word.ends_with("ye")) {
        let base = &word[..word.len() - 1];
        let m = measure_of(base);
        if m > 1 || (m == 1 && !ends_cvc(base)) {
            word.pop();
        }
    }

    if word.chars().count() > 5 && word.ends_with("at") {
        word.truncate(word.len() - 2);
    }
    if word.chars().count() > 3 && word.ends_with('y') {
        word.pop();
        word.push('i');
    }

    word
}

pub fn words_of(text: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(text.len() + 8);
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if let Some(p) = prev
            && (p.is_ascii_lowercase() || p.is_ascii_digit())
            && ch.is_ascii_uppercase()
        {
            spaced.push(' ');
        }
        spaced.push(ch);
        prev = Some(ch);
    }
    let lowered = folded(&spaced);
    lowered
        .split(|ch: char| !(ch.is_ascii_lowercase() || ch.is_ascii_digit()))
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub fn path_tokens_of(path: &str) -> Vec<String> {
    words_of(path)
        .into_iter()
        .filter(|word| word.len() > 1 && !is_path_noise(word))
        .map(|word| stem_of(&word))
        .collect()
}

pub fn symbol_tokens_of<S: AsRef<str>>(symbols: &[S]) -> Vec<String> {
    if symbols.is_empty() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for symbol in symbols {
        for word in words_of(symbol.as_ref()) {
            if word.len() > 1 && !is_ignored(&word) {
                let stem = stem_of(&word);
                if seen.insert(stem.clone()) {
                    out.push(stem);
                }
            }
        }
    }
    out
}

pub fn is_symbol_name(text: &str) -> bool {
    let core = text.strip_suffix(['?', '!']).unwrap_or(text);
    !core.is_empty() && core.split("::").all(is_identifier)
}

pub fn is_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

pub fn identifier_tokens_of(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')) {
        if part.len() > 2
            && part.bytes().any(|b| b.is_ascii_uppercase() || b == b'_')
            && part.bytes().any(|b| b.is_ascii_alphabetic())
        {
            let lower = folded(part);
            if seen.insert(lower.clone()) {
                out.push(lower);
            }
        }
    }
    out
}

pub fn fts_clean(token: &str) -> String {
    token
        .chars()
        .filter(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || *ch == '_')
        .collect()
}

pub fn body_tokens_of(text: &str) -> BodyTokens {
    body_tokens(text, is_code_noise)
}

pub fn ruby_body_tokens_of(text: &str) -> BodyTokens {
    body_tokens(text, is_ruby_noise)
}

fn body_tokens(text: &str, is_noise: fn(&str) -> bool) -> BodyTokens {
    let mut exact_seen = HashSet::new();
    let mut exact = Vec::new();
    for token in identifier_tokens_of(text) {
        let clean = fts_clean(&token);
        if clean.len() >= 3 && !is_all_digits(&clean) && !is_noise(&clean) && exact_seen.insert(clean.clone()) {
            exact.push(clean);
        }
    }

    let mut stem_seen = HashSet::new();
    let mut stems = Vec::new();
    for word in words_of(text) {
        if word.len() <= 1 || is_all_digits(&word) || is_noise(&word) {
            continue;
        }
        let stem = fts_clean(&stem_of(&word));
        if stem.len() > 1 && !is_noise(&stem) && stem_seen.insert(stem.clone()) {
            stems.push(stem);
        }
    }

    BodyTokens {
        exact: exact.join(" "),
        stems: stems.join(" "),
    }
}

pub fn query_of<S: AsRef<str>>(words: &[S]) -> ParsedQuery {
    let mut parts: Vec<&str> = Vec::new();
    for word in words {
        for piece in word.as_ref().trim().split(char::is_whitespace) {
            if piece.is_empty() {
                continue;
            }
            for sub in piece.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')) {
                if !sub.is_empty() {
                    parts.push(sub);
                }
            }
        }
    }

    let mut exact_seen = HashSet::new();
    let mut exact = Vec::new();
    for &part in &parts {
        if is_identifier(part) && part.bytes().any(|b| b.is_ascii_uppercase() || b == b'_') {
            let lower = folded(part);
            if exact_seen.insert(lower.clone()) {
                exact.push(lower);
            }
        }
    }

    let mut raw_seen = HashSet::new();
    let mut raw_terms = Vec::new();
    for &part in &parts {
        let lower = folded(part);
        if lower.len() >= 3 && !is_ignored(&lower) && raw_seen.insert(lower.clone()) {
            raw_terms.push(lower);
        }
    }

    let split: Vec<String> = parts
        .iter()
        .flat_map(|part| words_of(part))
        .filter(|word| word.len() > 1)
        .collect();
    let kept: Vec<&str> = split
        .iter()
        .map(String::as_str)
        .filter(|word| !is_ignored(word))
        .collect();
    let chosen: Vec<&str> = if !kept.is_empty() {
        kept
    } else {
        split.iter().map(String::as_str).collect()
    };

    let mut stem_seen = HashSet::new();
    let mut stems = Vec::new();
    for word in chosen {
        let stem = stem_of(word);
        if stem_seen.insert(stem.clone()) {
            stems.push(stem);
        }
    }

    ParsedQuery {
        stems,
        exact,
        raw_terms,
    }
}

pub fn is_test_path(path: &str) -> bool {
    path.starts_with("test/")
        || path.starts_with("tests/")
        || path.contains("/test/")
        || path.contains("/tests/")
        || path.ends_with(".test.ts")
        || path.ends_with(".test.tsx")
        || path.ends_with("_spec.rb")
        || path.ends_with("_test.rb")
        || ((path.starts_with("spec/") || path.contains("/spec/")) && path.ends_with(".rb"))
}

pub fn wants_test_results<S: AsRef<str>>(stems: &[S], within: &str) -> bool {
    stems.iter().any(|term| matches!(term.as_ref(), "test" | "spec"))
        || is_test_path(within)
        || within.split('/').any(|segment| matches!(segment, "test" | "tests"))
}

pub fn holds(tokens: &[String], query: &str) -> bool {
    tokens
        .iter()
        .any(|token| token == query || (query.len() >= 4 && token.starts_with(query)))
}
