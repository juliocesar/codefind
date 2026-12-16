//! Per-field BM25F search reranker over the SQLite FTS5 header and code-body tables.
//!
//! Retrieves candidates from `header_fts` and `body_fts`, computes field-normalized BM25F scores
//! with exact-identifier and prefix boosts, applies test-file down-weighting, and hydrates metadata.

use crate::index::{CodeIndex, IndexError};
use crate::text;
use rusqlite::{Connection, params, params_from_iter};
use std::collections::{HashMap, HashSet};

pub const WEIGHT_EXACT_SYMBOL: f64 = 4.0;
pub const WEIGHT_EXACT_BODY: f64 = 2.5;
pub const WEIGHT_EXACT_HEADER: f64 = 2.0;
pub const WEIGHT_SENTENCE: f64 = 3.0;
pub const WEIGHT_PATH: f64 = 2.5;
pub const WEIGHT_SYMBOLS: f64 = 2.0;
pub const WEIGHT_REST: f64 = 1.0;

pub const NORM_SENTENCE: f64 = 0.6;
pub const NORM_PATH: f64 = 0.5;
pub const NORM_SYMBOLS: f64 = 0.3;
pub const NORM_REST: f64 = 0.5;

pub const K1: f64 = 1.2;
pub const PREFIX_WEIGHT: f64 = 0.6;
pub const BODY_STEM_WEIGHT: f64 = 0.08;
pub const TEST_PENALTY: f64 = 0.55;
pub const CANDIDATE_LIMIT: usize = 200;

const SQL_IN_CHUNK: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    Code,
    Doc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexHit {
    pub path: String,
    pub line: usize,
    pub kind: HitKind,
    pub header: String,
    pub summary: String,
    pub score: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SearchOptions<'a> {
    pub within: &'a str,
    pub code_only: bool,
    pub docs_only: bool,
    pub limit: Option<usize>,
}

struct ScoredRow {
    path: String,
    line: usize,
    kind: HitKind,
    doc_text: String,
    score: f64,
}

struct CandidateDoc {
    id: i64,
    path: String,
    line: usize,
    kind: HitKind,
    is_test: bool,
    doc_text: String,
    exact_symbols: String,
    exact_header: String,
    sentence: String,
    path_tokens: String,
    symbol_tokens: String,
    rest_header: String,
}

fn split_stored(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(' ').collect()
    }
}

fn field_tf(tokens: &[&str], query: &str) -> f64 {
    let mut tf = 0.0;
    for &token in tokens {
        if token == query {
            tf += 1.0;
        } else if query.len() >= 4 && token.starts_with(query) {
            tf += PREFIX_WEIGHT;
        }
    }
    tf
}

fn stem_expr(term: &str) -> String {
    if term.len() >= 4 {
        format!("(\"{term}\" OR \"{term}\"*)")
    } else {
        format!("\"{term}\"")
    }
}

fn body_stem_match_of(stems: &[String]) -> String {
    let mut clauses = Vec::with_capacity(stems.len());
    for raw in stems {
        let term = text::fts_clean(raw);
        if !term.is_empty() {
            clauses.push(format!("body_stems : {}", stem_expr(&term)));
        }
    }
    clauses.join(" OR ")
}

fn idf_of(total: f64, df: f64) -> f64 {
    (1.0 + (total - df + 0.5) / (df + 0.5)).ln()
}

fn body_scores_of(
    conn: &Connection,
    clean_stems: &[String],
    clean_exact: &[String],
    total: f64,
    candidate_ids: &mut HashSet<i64>,
) -> Result<HashMap<i64, f64>, rusqlite::Error> {
    let mut scores: HashMap<i64, f64> = HashMap::new();
    let stem_body_query = body_stem_match_of(clean_stems);

    if !stem_body_query.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT rowid, -bm25(body_fts, 0.0, 1.0) AS score
             FROM body_fts
             WHERE body_fts MATCH ?1
             ORDER BY score DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![&stem_body_query, CANDIDATE_LIMIT as i64], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?))
        })?;
        for row in rows {
            let (id, score) = row?;
            candidate_ids.insert(id);
            *scores.entry(id).or_insert(0.0) += score * BODY_STEM_WEIGHT;
        }
    }

    if !clean_exact.is_empty() {
        let mut count_body = conn.prepare("SELECT COUNT(*) AS c FROM body_fts WHERE body_fts MATCH ?1")?;
        let mut match_body = conn.prepare("SELECT rowid FROM body_fts WHERE body_fts MATCH ?1 LIMIT ?2")?;

        for term in clean_exact {
            let clause = format!("body_exact : \"{term}\"");
            let df: f64 = count_body.query_row([&clause], |row| row.get::<_, i64>(0))? as f64;
            if df == 0.0 {
                continue;
            }
            let boost = idf_of(total, df) * WEIGHT_EXACT_BODY;

            let rows = match_body.query_map(params![&clause, CANDIDATE_LIMIT as i64], |row| row.get::<_, i64>(0))?;
            for row in rows {
                let id = row?;
                candidate_ids.insert(id);
                *scores.entry(id).or_insert(0.0) += boost;
            }
        }
    }

    Ok(scores)
}

fn fetch_candidate_docs(conn: &Connection, ids: &[i64]) -> Result<Vec<CandidateDoc>, rusqlite::Error> {
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(SQL_IN_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT id, path, line, kind, is_test, doc_text,
                    exact_symbols, exact_header, sentence, path_tokens, symbol_tokens, rest_header
             FROM docs
             WHERE id IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter().copied()), |row| {
            let kind_str: String = row.get(3)?;
            let kind = if kind_str == "doc" { HitKind::Doc } else { HitKind::Code };
            let line: i64 = row.get(2)?;
            let is_test: i64 = row.get(4)?;
            Ok(CandidateDoc {
                id: row.get(0)?,
                path: row.get(1)?,
                line: line.max(0) as usize,
                kind,
                is_test: is_test == 1,
                doc_text: row.get(5)?,
                exact_symbols: row.get(6)?,
                exact_header: row.get(7)?,
                sentence: row.get(8)?,
                path_tokens: row.get(9)?,
                symbol_tokens: row.get(10)?,
                rest_header: row.get(11)?,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

fn hydrate_hits(conn: &Connection, kept: Vec<ScoredRow>) -> Result<Vec<IndexHit>, rusqlite::Error> {
    let mut code_paths: Vec<&str> = kept
        .iter()
        .filter(|item| item.kind == HitKind::Code)
        .map(|item| item.path.as_str())
        .collect();
    code_paths.sort_unstable();
    code_paths.dedup();

    let mut file_meta: HashMap<String, (String, String)> = HashMap::with_capacity(code_paths.len());
    for chunk in code_paths.chunks(SQL_IN_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!("SELECT path, header, summary FROM files WHERE path IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter().copied()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (path, header, summary) = row?;
            file_meta.insert(path, (header, summary));
        }
    }

    Ok(kept
        .into_iter()
        .map(|item| match item.kind {
            HitKind::Doc => IndexHit {
                path: item.path,
                line: item.line,
                kind: HitKind::Doc,
                header: item.doc_text,
                summary: String::new(),
                score: item.score,
            },
            HitKind::Code => {
                let (header, summary) = file_meta.get(&item.path).cloned().unwrap_or_default();
                IndexHit {
                    path: item.path,
                    line: 0,
                    kind: HitKind::Code,
                    header,
                    summary,
                    score: item.score,
                }
            }
        })
        .collect())
}

pub fn search_index<S: AsRef<str>>(
    index: &CodeIndex,
    search: &[S],
    options: &SearchOptions<'_>,
) -> Result<Vec<IndexHit>, IndexError> {
    let parsed = text::query_of(search);
    let clean_stems: Vec<String> = parsed
        .stems
        .iter()
        .map(|s| text::fts_clean(s))
        .filter(|s| !s.is_empty())
        .collect();
    let clean_exact: Vec<String> = parsed
        .exact
        .iter()
        .map(|s| text::fts_clean(s))
        .filter(|s| !s.is_empty())
        .collect();
    if clean_stems.is_empty() && clean_exact.is_empty() {
        return Ok(Vec::new());
    }

    let stats = index.corpus_stats()?;
    if stats.total <= 0.0 {
        return Ok(Vec::new());
    }
    let avg_sentence = if stats.avg_sentence > 0.0 {
        stats.avg_sentence
    } else {
        1.0
    };
    let avg_path = if stats.avg_path > 0.0 { stats.avg_path } else { 1.0 };
    let avg_symbols = if stats.avg_symbols > 0.0 {
        stats.avg_symbols
    } else {
        1.0
    };
    let avg_rest = if stats.avg_rest > 0.0 { stats.avg_rest } else { 1.0 };

    let within = options.within;
    let code_only = options.code_only;
    let docs_only = options.docs_only;
    let wants_tests = text::wants_test_results(&clean_stems, within);

    let conn = index.conn();
    let mut count_header = conn.prepare("SELECT COUNT(*) AS c FROM header_fts WHERE header_fts MATCH ?1")?;
    let mut stem_idf: HashMap<&str, f64> = HashMap::with_capacity(clean_stems.len());
    let mut header_clauses: Vec<String> = Vec::with_capacity(clean_stems.len() + clean_exact.len());

    for term in &clean_stems {
        let clause = format!(
            "{{sentence path_tokens symbol_tokens rest_header}} : {}",
            stem_expr(term)
        );
        let df: f64 = count_header.query_row([&clause], |row| row.get::<_, i64>(0))? as f64;
        stem_idf.insert(term.as_str(), idf_of(stats.total, df));
        header_clauses.push(clause);
    }

    let mut exact_idf: HashMap<&str, f64> = HashMap::with_capacity(clean_exact.len());
    for term in &clean_exact {
        let clause = format!("(exact_symbols : \"{term}\" OR exact_header : \"{term}\")");
        let df: f64 = count_header.query_row([&clause], |row| row.get::<_, i64>(0))? as f64;
        if df > 0.0 {
            exact_idf.insert(term.as_str(), idf_of(stats.total, df));
        }
        header_clauses.push(clause);
    }

    let mut candidate_ids: HashSet<i64> = HashSet::new();
    if !header_clauses.is_empty() {
        let header_query = header_clauses.join(" OR ");
        let mut stmt = conn.prepare(
            "SELECT rowid FROM header_fts
             WHERE header_fts MATCH ?1
             ORDER BY bm25(header_fts, 10.0, 4.0, 3.0, 2.5, 2.0, 1.0)
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![&header_query, CANDIDATE_LIMIT as i64], |row| {
            row.get::<_, i64>(0)
        })?;
        for row in rows {
            candidate_ids.insert(row?);
        }
    }

    let body_scores = if docs_only {
        HashMap::new()
    } else {
        body_scores_of(conn, &clean_stems, &clean_exact, stats.total, &mut candidate_ids)?
    };

    if candidate_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut ids: Vec<i64> = candidate_ids.into_iter().collect();
    ids.sort_unstable();
    let doc_rows = fetch_candidate_docs(conn, &ids)?;

    let mut scored: Vec<ScoredRow> = Vec::with_capacity(doc_rows.len());
    for row in doc_rows {
        if !within.is_empty() && !row.path.starts_with(within) {
            continue;
        }
        if code_only && row.kind != HitKind::Code {
            continue;
        }
        if docs_only && row.kind != HitKind::Doc {
            continue;
        }

        let sentence = split_stored(&row.sentence);
        let path_tokens = split_stored(&row.path_tokens);
        let symbol_tokens = split_stored(&row.symbol_tokens);
        let rest = split_stored(&row.rest_header);
        let exact_symbols: HashSet<&str> = split_stored(&row.exact_symbols).into_iter().collect();
        let exact_header: HashSet<&str> = split_stored(&row.exact_header).into_iter().collect();

        let mut score = 0.0;

        for term in &clean_stems {
            let tf_sentence = field_tf(&sentence, term);
            let tf_path = field_tf(&path_tokens, term);
            let tf_symbols = field_tf(&symbol_tokens, term);
            let tf_rest = field_tf(&rest, term);

            let weighted = (if tf_sentence > 0.0 {
                WEIGHT_SENTENCE
                    * (tf_sentence / (1.0 - NORM_SENTENCE + NORM_SENTENCE * (sentence.len() as f64 / avg_sentence)))
            } else {
                0.0
            }) + (if tf_path > 0.0 {
                WEIGHT_PATH * (tf_path / (1.0 - NORM_PATH + NORM_PATH * (path_tokens.len() as f64 / avg_path)))
            } else {
                0.0
            }) + (if tf_symbols > 0.0 {
                WEIGHT_SYMBOLS
                    * (tf_symbols / (1.0 - NORM_SYMBOLS + NORM_SYMBOLS * (symbol_tokens.len() as f64 / avg_symbols)))
            } else {
                0.0
            }) + (if tf_rest > 0.0 {
                WEIGHT_REST * (tf_rest / (1.0 - NORM_REST + NORM_REST * (rest.len() as f64 / avg_rest)))
            } else {
                0.0
            });

            if weighted > 0.0 {
                score +=
                    stem_idf.get(term.as_str()).copied().unwrap_or(0.0) * ((weighted * (K1 + 1.0)) / (weighted + K1));
            }
        }

        for term in &clean_exact {
            let in_symbols = exact_symbols.contains(term.as_str());
            let in_header = exact_header.contains(term.as_str());
            if in_symbols || in_header {
                let boost = (if in_symbols { WEIGHT_EXACT_SYMBOL } else { 0.0 })
                    + (if in_header { WEIGHT_EXACT_HEADER } else { 0.0 });
                score += exact_idf.get(term.as_str()).copied().unwrap_or(0.0) * boost;
            }
        }

        score += body_scores.get(&row.id).copied().unwrap_or(0.0);
        if score <= 0.0 {
            continue;
        }

        if !wants_tests && row.is_test {
            score *= TEST_PENALTY;
        }

        scored.push(ScoredRow {
            path: row.path,
            line: row.line,
            kind: row.kind,
            doc_text: row.doc_text,
            score,
        });
    }

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });

    if let Some(limit) = options.limit
        && limit > 0
        && scored.len() > limit
    {
        scored.truncate(limit);
    }

    Ok(hydrate_hits(conn, scored)?)
}
