//! Lazy SQLite FTS5 index with parallel rayon sync for headers, symbols, code bodies, and docs.
//!
//! Compares tracked files' mtime and size against stored rows in parallel so warm queries skip
//! write transactions and only changed files are reparsed into contentless FTS5 tables.

use crate::{docs, headers, lang, text};
use rayon::prelude::*;
use rusqlite::{Connection, Transaction, params, params_from_iter};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

pub const SCHEMA_VERSION: i32 = 6;
pub const MAX_BODY_BYTES: u64 = 262_144;
pub const MAX_SUMMARY_EXPORTS: usize = 6;

#[derive(Debug)]
pub enum IndexError {
    Io(io::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "io error: {err}"),
            Self::Sqlite(err) => write!(f, "sqlite error: {err}"),
        }
    }
}

impl std::error::Error for IndexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Sqlite(err) => Some(err),
        }
    }
}

impl From<io::Error> for IndexError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rusqlite::Error> for IndexError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOptions<'a> {
    pub ignored_docs: &'a [&'a str],
}

impl Default for SyncOptions<'_> {
    fn default() -> Self {
        Self {
            ignored_docs: docs::DEFAULT_IGNORED_DOCS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncStats {
    pub indexed: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedHeader {
    pub path: String,
    pub header: String,
    pub first_sentence: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolDefinition {
    pub path: String,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CorpusStats {
    pub total: f64,
    pub avg_sentence: f64,
    pub avg_path: f64,
    pub avg_symbols: f64,
    pub avg_rest: f64,
}

impl Default for CorpusStats {
    fn default() -> Self {
        Self {
            total: 0.0,
            avg_sentence: 1.0,
            avg_path: 1.0,
            avg_symbols: 1.0,
            avg_rest: 1.0,
        }
    }
}

pub struct CodeIndex {
    conn: Connection,
}

struct FileStat<'a> {
    path: &'a str,
    mtime_ms: i64,
    size: i64,
}

struct PreparedDocRow {
    line: i64,
    kind: &'static str,
    is_test: i64,
    doc_text: String,
    exact_symbols: String,
    exact_header: String,
    sentence: String,
    path_tokens: String,
    symbol_tokens: String,
    rest_header: String,
    sentence_len: i64,
    path_len: i64,
    symbol_len: i64,
    rest_len: i64,
    body: Option<text::BodyTokens>,
}

struct PreparedFile {
    path: String,
    mtime_ms: i64,
    size: i64,
    kind: &'static str,
    header: String,
    summary: String,
    symbols: Vec<lang::ExportedSymbol>,
    docs: Vec<PreparedDocRow>,
}

fn is_body_source(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext,
        "ts" | "tsx"
            | "mts"
            | "cts"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "rs"
            | "css"
            | "sh"
            | "sql"
            | "lua"
            | "py"
            | "pyi"
            | "go"
            | "swift"
            | "rb"
            | "rake"
            | "gemspec"
            | "ru"
            | "jbuilder"
            | "erb"
    )
}

fn is_ruby_body(path: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|e| e.to_str()),
        Some("rb" | "rake" | "gemspec" | "ru" | "jbuilder" | "erb")
    )
}

fn unscoped<'a>(symbol: &'a str, symbols: &[&str]) -> &'a str {
    match symbol.rsplit_once("::") {
        Some((scope, member)) if symbols.contains(&scope) => member,
        _ => symbol,
    }
}

fn summary_of(symbols: &[&str]) -> String {
    if symbols.is_empty() {
        return String::new();
    }
    let shown = symbols
        .iter()
        .take(MAX_SUMMARY_EXPORTS)
        .map(|symbol| unscoped(symbol, symbols))
        .collect::<Vec<_>>()
        .join(", ");
    if symbols.len() > MAX_SUMMARY_EXPORTS {
        format!("exports: {shown}, +{}", symbols.len() - MAX_SUMMARY_EXPORTS)
    } else {
        format!("exports: {shown}")
    }
}

fn dedup_preserve_order<I>(iter: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in iter {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

fn mtime_ms_of(meta: &fs::Metadata) -> i64 {
    match meta.modified() {
        Ok(time) => match time.duration_since(UNIX_EPOCH) {
            Ok(dur) => dur.as_millis() as i64,
            Err(err) => -(err.duration().as_millis() as i64),
        },
        Err(_) => 0,
    }
}

fn clean_words_stemmed(input: &str) -> Vec<String> {
    text::words_of(input)
        .into_iter()
        .map(|w| text::fts_clean(&text::stem_of(&w)))
        .filter(|t| !t.is_empty())
        .collect()
}

fn clean_path_tokens(path: &str) -> Vec<String> {
    text::path_tokens_of(path)
        .into_iter()
        .map(|t| text::fts_clean(&t))
        .filter(|t| !t.is_empty())
        .collect()
}

fn clean_exact_header(header: &str) -> String {
    if header.is_empty() {
        return String::new();
    }
    text::identifier_tokens_of(header)
        .into_iter()
        .map(|t| text::fts_clean(&t))
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn prepare_doc_file(root: &Path, stat: &FileStat<'_>) -> PreparedFile {
    let text = fs::read(root.join(stat.path))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let path_list = clean_path_tokens(stat.path);
    let path_joined = path_list.join(" ");
    let path_len = path_list.len() as i64;

    let mut rows = Vec::new();
    for section in docs::sections_from_text(stat.path, &text) {
        let sentence = headers::first_sentence_of(&section.header);
        let exact_header = clean_exact_header(&section.header);
        let sentence_list = clean_words_stemmed(sentence);
        let rest_list = dedup_preserve_order(clean_words_stemmed(&section.header[sentence.len()..]));
        let sentence_len = sentence_list.len() as i64;
        let rest_len = rest_list.len() as i64;

        rows.push(PreparedDocRow {
            line: section.line as i64,
            kind: "doc",
            is_test: 0,
            doc_text: section.header,
            exact_symbols: String::new(),
            exact_header,
            sentence: sentence_list.join(" "),
            path_tokens: path_joined.clone(),
            symbol_tokens: String::new(),
            rest_header: rest_list.join(" "),
            sentence_len,
            path_len,
            symbol_len: 0,
            rest_len,
            body: None,
        });
    }

    PreparedFile {
        path: stat.path.to_owned(),
        mtime_ms: stat.mtime_ms,
        size: stat.size,
        kind: "doc",
        header: String::new(),
        summary: String::new(),
        symbols: Vec::new(),
        docs: rows,
    }
}

fn prepare_code_file(root: &Path, stat: &FileStat<'_>) -> PreparedFile {
    let full = root.join(stat.path);
    let is_source = is_body_source(stat.path);
    let has_lang = lang::spec_for_path(stat.path).is_some();
    let read_body = is_source && (stat.size as u64) <= MAX_BODY_BYTES;

    let (header, symbols, body) = if read_body || has_lang {
        match fs::read(&full) {
            Ok(bytes) => {
                let opening_end = bytes.len().min(headers::OPENING_BYTES);
                let opening = String::from_utf8_lossy(&bytes[..opening_end]);
                let header = headers::header_of(stat.path, &opening);
                let full_text = String::from_utf8_lossy(&bytes);
                let symbols = if has_lang {
                    lang::extract_exports(stat.path, &full_text)
                } else {
                    Vec::new()
                };
                let body = if read_body {
                    Some(if is_ruby_body(stat.path) {
                        text::ruby_body_tokens_of(&full_text)
                    } else {
                        text::body_tokens_of(&full_text)
                    })
                } else {
                    None
                };
                (header, symbols, body)
            }
            Err(_) => (String::new(), Vec::new(), None),
        }
    } else {
        let opening = headers::read_opening(&full).unwrap_or_default();
        let header = headers::header_of(stat.path, &opening);
        (header, Vec::new(), None)
    };

    let symbol_names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
    let indexed_as_code = !header.is_empty() || is_source || !symbol_names.is_empty();
    let summary = if header.is_empty() {
        summary_of(&symbol_names)
    } else {
        String::new()
    };

    let mut rows = Vec::new();
    if indexed_as_code {
        let sentence = if header.is_empty() {
            ""
        } else {
            headers::first_sentence_of(&header)
        };
        let exact_symbols = symbol_names
            .iter()
            .flat_map(|name| name.split("::"))
            .map(|name| text::fts_clean(&name.to_lowercase()))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let exact_header = clean_exact_header(&header);
        let sentence_list = if sentence.is_empty() {
            Vec::new()
        } else {
            clean_words_stemmed(sentence)
        };
        let path_list = clean_path_tokens(stat.path);
        let symbol_list: Vec<String> = text::symbol_tokens_of(&symbol_names)
            .into_iter()
            .map(|t| text::fts_clean(&t))
            .filter(|t| !t.is_empty())
            .collect();
        let rest_list = if header.is_empty() {
            Vec::new()
        } else {
            dedup_preserve_order(clean_words_stemmed(&header[sentence.len()..]))
        };

        let sentence_len = sentence_list.len() as i64;
        let path_len = path_list.len() as i64;
        let symbol_len = symbol_list.len() as i64;
        let rest_len = rest_list.len() as i64;

        rows.push(PreparedDocRow {
            line: 0,
            kind: "code",
            is_test: i64::from(text::is_test_path(stat.path)),
            doc_text: String::new(),
            exact_symbols,
            exact_header,
            sentence: sentence_list.join(" "),
            path_tokens: path_list.join(" "),
            symbol_tokens: symbol_list.join(" "),
            rest_header: rest_list.join(" "),
            sentence_len,
            path_len,
            symbol_len,
            rest_len,
            body,
        });
    }

    PreparedFile {
        path: stat.path.to_owned(),
        mtime_ms: stat.mtime_ms,
        size: stat.size,
        kind: if indexed_as_code { "code" } else { "other" },
        header,
        summary,
        symbols,
        docs: rows,
    }
}

fn init_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }

    conn.execute_batch(&format!(
        "DROP TABLE IF EXISTS files;
         DROP TABLE IF EXISTS symbols;
         DROP TABLE IF EXISTS docs;
         DROP TABLE IF EXISTS stats;
         DROP TABLE IF EXISTS header_fts;
         DROP TABLE IF EXISTS body_fts;

         CREATE TABLE files (
           path TEXT PRIMARY KEY,
           mtime_ms INTEGER NOT NULL,
           size INTEGER NOT NULL,
           kind TEXT NOT NULL,
           header TEXT NOT NULL DEFAULT '',
           summary TEXT NOT NULL DEFAULT ''
         );

         CREATE TABLE symbols (
           path TEXT NOT NULL,
           name TEXT NOT NULL,
           line INTEGER NOT NULL
         );
         CREATE INDEX idx_symbols_path ON symbols(path);
         CREATE INDEX idx_symbols_name ON symbols(name);

         CREATE TABLE docs (
           id INTEGER PRIMARY KEY AUTOINCREMENT,
           path TEXT NOT NULL,
           line INTEGER NOT NULL,
           kind TEXT NOT NULL,
           is_test INTEGER NOT NULL,
           doc_text TEXT NOT NULL DEFAULT '',
           exact_symbols TEXT NOT NULL,
           exact_header TEXT NOT NULL,
           sentence TEXT NOT NULL,
           path_tokens TEXT NOT NULL,
           symbol_tokens TEXT NOT NULL,
           rest_header TEXT NOT NULL,
           sentence_len INTEGER NOT NULL,
           path_len INTEGER NOT NULL,
           symbol_len INTEGER NOT NULL,
           rest_len INTEGER NOT NULL
         );
         CREATE INDEX idx_docs_path ON docs(path);

         CREATE TABLE stats (
           key TEXT PRIMARY KEY,
           value REAL NOT NULL
         );

         CREATE VIRTUAL TABLE header_fts USING fts5(
           exact_symbols,
           exact_header,
           sentence,
           path_tokens,
           symbol_tokens,
           rest_header,
           content='',
           contentless_delete=1,
           tokenize=\"unicode61 tokenchars '_'\"
         );

         CREATE VIRTUAL TABLE body_fts USING fts5(
           body_exact,
           body_stems,
           content='',
           contentless_delete=1,
           tokenize=\"unicode61 tokenchars '_'\"
         );

         PRAGMA user_version = {SCHEMA_VERSION};"
    ))?;

    Ok(())
}

fn refresh_stats(tx: &Transaction<'_>) -> Result<(), rusqlite::Error> {
    let (total, avg_sentence, avg_path, avg_symbols, avg_rest): (f64, f64, f64, f64, f64) = tx.query_row(
        "SELECT
           CAST(COUNT(*) AS REAL) AS total,
           COALESCE(AVG(NULLIF(sentence_len, 0)), 1.0) AS avg_sentence,
           COALESCE(AVG(NULLIF(path_len, 0)), 1.0) AS avg_path,
           COALESCE(AVG(NULLIF(symbol_len, 0)), 1.0) AS avg_symbols,
           COALESCE(AVG(NULLIF(rest_len, 0)), 1.0) AS avg_rest
         FROM docs",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )?;

    let nonzero = |value: f64| if value == 0.0 { 1.0 } else { value };
    let mut upsert = tx.prepare("INSERT OR REPLACE INTO stats (key, value) VALUES (?1, ?2)")?;
    upsert.execute(params!["total", total])?;
    upsert.execute(params!["avg_sentence", nonzero(avg_sentence)])?;
    upsert.execute(params!["avg_path", nonzero(avg_path)])?;
    upsert.execute(params!["avg_symbols", nonzero(avg_symbols)])?;
    upsert.execute(params!["avg_rest", nonzero(avg_rest)])?;
    Ok(())
}

pub fn default_cache_path(root: &Path) -> PathBuf {
    let ignored = Command::new("git")
        .args(["check-ignore", "-q", ".cache/codefind.db"])
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());

    if ignored {
        return root.join(".cache").join("codefind.db");
    }

    let digest = Sha1::digest(root.to_string_lossy().as_bytes());
    let mut hex = String::with_capacity(12);
    for byte in &digest[..6] {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    std::env::temp_dir().join(format!("codefind-{hex}.db"))
}

pub fn open_index(db_path: &Path) -> Result<CodeIndex, IndexError> {
    CodeIndex::open(db_path)
}

impl CodeIndex {
    pub fn open(db_path: &Path) -> Result<Self, IndexError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        init_schema(&conn)?;
        Ok(Self { conn })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn sync_index(&mut self, root: &Path, paths: &[String]) -> Result<SyncStats, IndexError> {
        self.sync_index_with_options(root, paths, &SyncOptions::default())
    }

    pub fn sync_index_with_options(
        &mut self,
        root: &Path,
        paths: &[String],
        options: &SyncOptions<'_>,
    ) -> Result<SyncStats, IndexError> {
        let stored: HashMap<String, (i64, i64)> = {
            let mut stmt = self.conn.prepare("SELECT path, mtime_ms, size FROM files")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?;
            rows.collect::<Result<HashMap<_, _>, _>>()?
        };

        let mut unique_paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        unique_paths.sort_unstable();
        unique_paths.dedup();

        let statted: Vec<FileStat<'_>> = unique_paths
            .par_iter()
            .filter_map(|&rel| {
                let meta = fs::metadata(root.join(rel)).ok()?;
                if !meta.is_file() {
                    return None;
                }
                Some(FileStat {
                    path: rel,
                    mtime_ms: mtime_ms_of(&meta),
                    size: meta.len() as i64,
                })
            })
            .collect();

        let mut current = HashSet::with_capacity(statted.len());
        let mut changed = Vec::new();
        for item in statted {
            current.insert(item.path);
            match stored.get(item.path) {
                Some(&(prev_mtime, prev_size)) if prev_mtime == item.mtime_ms && prev_size == item.size => {}
                _ => changed.push(item),
            }
        }

        let mut removed: Vec<String> = stored
            .keys()
            .filter(|path| !current.contains(path.as_str()))
            .cloned()
            .collect();
        removed.sort_unstable();

        if changed.is_empty() && removed.is_empty() {
            return Ok(SyncStats { indexed: 0, removed: 0 });
        }

        let ignored_docs = options.ignored_docs;
        let prepared: Vec<PreparedFile> = changed
            .par_iter()
            .map(|stat| {
                if docs::is_doc(stat.path, ignored_docs) {
                    prepare_doc_file(root, stat)
                } else {
                    prepare_code_file(root, stat)
                }
            })
            .collect();

        let indexed_count = prepared.len();
        let removed_count = removed.len();

        let tx = self.conn.transaction()?;
        {
            let mut select_doc_ids = tx.prepare("SELECT id FROM docs WHERE path = ?1")?;
            let mut delete_header_fts = tx.prepare("DELETE FROM header_fts WHERE rowid = ?1")?;
            let mut delete_body_fts = tx.prepare("DELETE FROM body_fts WHERE rowid = ?1")?;
            let mut delete_docs = tx.prepare("DELETE FROM docs WHERE path = ?1")?;
            let mut delete_symbols = tx.prepare("DELETE FROM symbols WHERE path = ?1")?;
            let mut delete_file = tx.prepare("DELETE FROM files WHERE path = ?1")?;

            let mut upsert_file = tx.prepare(
                "INSERT OR REPLACE INTO files (path, mtime_ms, size, kind, header, summary)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut insert_symbol = tx.prepare("INSERT INTO symbols (path, name, line) VALUES (?1, ?2, ?3)")?;
            let mut insert_doc = tx.prepare(
                "INSERT INTO docs (
                   path, line, kind, is_test, doc_text,
                   exact_symbols, exact_header, sentence, path_tokens, symbol_tokens, rest_header,
                   sentence_len, path_len, symbol_len, rest_len
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            )?;
            let mut insert_header_fts = tx.prepare(
                "INSERT INTO header_fts (rowid, exact_symbols, exact_header, sentence, path_tokens, symbol_tokens, rest_header)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            let mut insert_body_fts =
                tx.prepare("INSERT INTO body_fts (rowid, body_exact, body_stems) VALUES (?1, ?2, ?3)")?;

            let mut purge_path = |path: &str| -> Result<(), rusqlite::Error> {
                let ids: Vec<i64> = select_doc_ids
                    .query_map([path], |row| row.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                for id in ids {
                    delete_header_fts.execute([id])?;
                    delete_body_fts.execute([id])?;
                }
                delete_docs.execute([path])?;
                delete_symbols.execute([path])?;
                delete_file.execute([path])?;
                Ok(())
            };

            for path in &removed {
                purge_path(path)?;
            }

            for file in &prepared {
                purge_path(&file.path)?;
                upsert_file.execute(params![
                    &file.path,
                    file.mtime_ms,
                    file.size,
                    file.kind,
                    &file.header,
                    &file.summary,
                ])?;

                for sym in &file.symbols {
                    insert_symbol.execute(params![&file.path, &sym.name, sym.line as i64])?;
                }

                for doc in &file.docs {
                    insert_doc.execute(params![
                        &file.path,
                        doc.line,
                        doc.kind,
                        doc.is_test,
                        &doc.doc_text,
                        &doc.exact_symbols,
                        &doc.exact_header,
                        &doc.sentence,
                        &doc.path_tokens,
                        &doc.symbol_tokens,
                        &doc.rest_header,
                        doc.sentence_len,
                        doc.path_len,
                        doc.symbol_len,
                        doc.rest_len,
                    ])?;
                    let id = tx.last_insert_rowid();
                    insert_header_fts.execute(params![
                        id,
                        &doc.exact_symbols,
                        &doc.exact_header,
                        &doc.sentence,
                        &doc.path_tokens,
                        &doc.symbol_tokens,
                        &doc.rest_header,
                    ])?;
                    if let Some(body) = &doc.body
                        && (!body.exact.is_empty() || !body.stems.is_empty())
                    {
                        insert_body_fts.execute(params![id, &body.exact, &body.stems])?;
                    }
                }
            }

            refresh_stats(&tx)?;
        }
        tx.commit()?;

        Ok(SyncStats {
            indexed: indexed_count,
            removed: removed_count,
        })
    }

    pub fn corpus_stats(&self) -> Result<CorpusStats, IndexError> {
        let mut stats = CorpusStats::default();
        let mut stmt = self.conn.prepare("SELECT key, value FROM stats")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)))?;
        for row in rows {
            let (key, value) = row?;
            match key.as_str() {
                "total" => stats.total = value,
                "avg_sentence" => stats.avg_sentence = value,
                "avg_path" => stats.avg_path = value,
                "avg_symbols" => stats.avg_symbols = value,
                "avg_rest" => stats.avg_rest = value,
                _ => {}
            }
        }
        Ok(stats)
    }

    pub fn indexed_headers_of(&self, paths: Option<&[String]>) -> Result<Vec<IndexedHeader>, IndexError> {
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<IndexedHeader> {
            let path: String = row.get(0)?;
            let header: String = row.get(1)?;
            let summary: String = row.get(2)?;
            let first_sentence = headers::first_sentence_of(&header).to_owned();
            Ok(IndexedHeader {
                path,
                header,
                first_sentence,
                summary,
            })
        };

        match paths {
            None => {
                let mut stmt = self
                    .conn
                    .prepare("SELECT path, header, summary FROM files ORDER BY path")?;
                let rows = stmt.query_map([], map_row)?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            }
            Some([]) => Ok(Vec::new()),
            Some(filter) if filter.len() <= 500 => {
                let placeholders = vec!["?"; filter.len()].join(",");
                let sql =
                    format!("SELECT path, header, summary FROM files WHERE path IN ({placeholders}) ORDER BY path");
                let mut stmt = self.conn.prepare(&sql)?;
                let rows = stmt.query_map(params_from_iter(filter.iter().map(String::as_str)), map_row)?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            }
            Some(filter) => {
                let wanted: HashSet<&str> = filter.iter().map(String::as_str).collect();
                let mut stmt = self
                    .conn
                    .prepare("SELECT path, header, summary FROM files ORDER BY path")?;
                let rows = stmt.query_map([], map_row)?;
                let mut out = Vec::new();
                for row in rows {
                    let item = row?;
                    if wanted.contains(item.path.as_str()) {
                        out.push(item);
                    }
                }
                Ok(out)
            }
        }
    }

    pub fn indexed_definitions_of(&self, symbol: &str) -> Result<Vec<SymbolDefinition>, IndexError> {
        let mut stmt = self.conn.prepare(
            "SELECT path, line FROM symbols
                 WHERE name = ?1 OR substr(name, -length(?1) - 2) = '::' || ?1
                 ORDER BY path, line",
        )?;
        let rows = stmt.query_map([symbol], |row| {
            let path: String = row.get(0)?;
            let line: i64 = row.get(1)?;
            Ok(SymbolDefinition {
                path,
                line: line.max(0) as usize,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}
