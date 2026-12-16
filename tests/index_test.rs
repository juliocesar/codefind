//! Product-agnostic tests for SQLite FTS5 indexing, incremental rayon sync, and schema migration.

use codefind::index::{
    IndexedHeader, MAX_BODY_BYTES, SCHEMA_VERSION, SymbolDefinition, SyncStats, default_cache_path, open_index,
};
use codefind::search::{HitKind, SearchOptions, search_index};
use codefind::text;
use rusqlite::Connection;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(name: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("codefind-index-{name}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write fixture");
}

fn bump_mtime(path: &Path, secs: u64) {
    let file = OpenOptions::new().write(true).open(path).expect("open for mtime");
    let later = SystemTime::now() + Duration::from_secs(secs);
    file.set_modified(later).expect("set modified time");
}

fn fts_count(conn: &Connection, table: &str, query: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE {table} MATCH ?1");
    conn.query_row(&sql, [query], |row| row.get(0))
        .expect("query fts count")
}

#[test]
fn syncs_incrementally_across_initial_noop_edits_and_deletions() {
    let root = make_temp_dir("sync");
    write_file(
        &root,
        "src/tracker.ts",
        "// Background stop circles driven to a plan. Updates zones cleanly.\nexport function startTracker() { return addGeofences(\"app.tenant_id\") }\n",
    );
    write_file(
        &root,
        "src/other.ts",
        "// Plain helper for formatting.\nexport const fmt = 1\n",
    );
    write_file(
        &root,
        "docs/RULES.md",
        "# Rules\n\n- **Never twice.** A line is written once.\n",
    );
    write_file(&root, "plans/DRAFT.md", "# Draft\n\nIgnored plan doc.\n");
    write_file(&root, "data/blob.bin", "plain unheadered data\n");

    let db_path = root.join(".cache").join("codefind.db");
    let mut index = open_index(&db_path).expect("open index");

    let tracked = vec![
        "src/tracker.ts".to_owned(),
        "src/other.ts".to_owned(),
        "docs/RULES.md".to_owned(),
        "plans/DRAFT.md".to_owned(),
        "data/blob.bin".to_owned(),
    ];

    let first = index.sync_index(&root, &tracked).expect("initial sync");
    assert_eq!(first, SyncStats { indexed: 5, removed: 0 });

    let max_id_before: i64 = index
        .conn()
        .query_row("SELECT MAX(id) FROM docs", [], |row| row.get(0))
        .expect("max id");

    let second = index.sync_index(&root, &tracked).expect("warm noop sync");
    assert_eq!(second, SyncStats { indexed: 0, removed: 0 });

    let max_id_after: i64 = index
        .conn()
        .query_row("SELECT MAX(id) FROM docs", [], |row| row.get(0))
        .expect("max id after noop");
    assert_eq!(max_id_before, max_id_after);

    let format_stem = text::stem_of("formatting");
    let migrate_stem = text::stem_of("migrations");
    assert_eq!(fts_count(index.conn(), "body_fts", "body_exact : \"addgeofences\""), 1);
    assert_eq!(fts_count(index.conn(), "body_fts", "body_exact : \"tenant_id\""), 1);
    assert_eq!(
        fts_count(index.conn(), "header_fts", &format!("sentence : \"{format_stem}\"")),
        1
    );
    assert_eq!(fts_count(index.conn(), "header_fts", "sentence : \"never\""), 1);

    let stats_initial = index.corpus_stats().expect("stats initial");
    assert_eq!(stats_initial.total, 4.0);
    assert!(stats_initial.avg_sentence > 1.0);
    assert!(stats_initial.avg_path >= 1.0);
    assert!(stats_initial.avg_symbols >= 1.0);
    assert!(stats_initial.avg_rest >= 1.0);

    assert_eq!(
        index
            .indexed_definitions_of("startTracker")
            .expect("definitions of startTracker"),
        vec![SymbolDefinition {
            path: "src/tracker.ts".to_owned(),
            line: 2,
        }]
    );

    let all_headers = index.indexed_headers_of(None).expect("all headers");
    let paths: Vec<&str> = all_headers.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "data/blob.bin",
            "docs/RULES.md",
            "plans/DRAFT.md",
            "src/other.ts",
            "src/tracker.ts",
        ]
    );
    let tracker_header = all_headers
        .iter()
        .find(|h| h.path == "src/tracker.ts")
        .expect("tracker header");
    assert_eq!(
        tracker_header,
        &IndexedHeader {
            path: "src/tracker.ts".to_owned(),
            header: "Background stop circles driven to a plan. Updates zones cleanly.".to_owned(),
            first_sentence: "Background stop circles driven to a plan.".to_owned(),
            summary: String::new(),
        }
    );

    let subset = index
        .indexed_headers_of(Some(&["src/other.ts".to_owned()]))
        .expect("subset headers");
    assert_eq!(subset.len(), 1);
    assert_eq!(subset[0].path, "src/other.ts");
    assert_eq!(subset[0].first_sentence, "Plain helper for formatting.");
    assert!(index.indexed_headers_of(Some(&[])).expect("empty subset").is_empty());

    let edited = root.join("src/other.ts");
    write_file(
        &root,
        "src/other.ts",
        "// Advisory lock for migrations.\nexport function runMigration() { return pg_advisory_lock() }\n",
    );
    bump_mtime(&edited, 2);

    let after_edit = index.sync_index(&root, &tracked).expect("edit sync");
    assert_eq!(after_edit, SyncStats { indexed: 1, removed: 0 });
    assert_eq!(
        fts_count(index.conn(), "body_fts", "body_exact : \"pg_advisory_lock\""),
        1
    );
    assert_eq!(
        fts_count(index.conn(), "header_fts", &format!("sentence : \"{format_stem}\"")),
        0
    );
    assert_eq!(
        fts_count(index.conn(), "header_fts", &format!("sentence : \"{migrate_stem}\"")),
        1
    );
    assert!(
        index
            .indexed_definitions_of("fmt")
            .expect("old symbol removed")
            .is_empty()
    );
    assert_eq!(
        index
            .indexed_definitions_of("runMigration")
            .expect("new symbol indexed"),
        vec![SymbolDefinition {
            path: "src/other.ts".to_owned(),
            line: 2,
        }]
    );

    let remaining = vec!["src/tracker.ts".to_owned()];
    let after_delete = index.sync_index(&root, &remaining).expect("delete sync");
    assert_eq!(after_delete, SyncStats { indexed: 0, removed: 4 });
    assert_eq!(
        fts_count(index.conn(), "body_fts", "body_exact : \"pg_advisory_lock\""),
        0
    );
    assert_eq!(
        fts_count(index.conn(), "header_fts", &format!("sentence : \"{migrate_stem}\"")),
        0
    );
    assert_eq!(fts_count(index.conn(), "header_fts", "sentence : \"never\""), 0);
    assert!(
        index
            .indexed_definitions_of("runMigration")
            .expect("deleted symbol purged")
            .is_empty()
    );
    let doc_count: i64 = index
        .conn()
        .query_row("SELECT COUNT(*) FROM docs", [], |row| row.get(0))
        .expect("docs count");
    assert_eq!(doc_count, 1);
    assert_eq!(index.corpus_stats().expect("stats after delete").total, 1.0);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn indexes_headerless_files_with_exports_summary_fallback_and_truncation() {
    let root = make_temp_dir("headerless");
    write_file(
        &root,
        "src/BillingPortal.tsx",
        "export function BillingPortal() { return stripeCheckout() }\nexport const portalUrl = \"/billing\"\n",
    );
    write_file(
        &root,
        "src/ManyExports.ts",
        concat!(
            "export const one = 1\n",
            "export const two = 2\n",
            "export const three = 3\n",
            "export const four = 4\n",
            "export const five = 5\n",
            "export const six = 6\n",
            "export const seven = 7\n",
            "export const eight = 8\n",
        ),
    );
    write_file(
        &root,
        "src/WithHeader.ts",
        "// Documented module.\nexport const alpha = 1\n",
    );

    let mut index = open_index(&root.join(".cache/codefind.db")).expect("open index");
    let tracked = vec![
        "src/BillingPortal.tsx".to_owned(),
        "src/ManyExports.ts".to_owned(),
        "src/WithHeader.ts".to_owned(),
    ];
    let stats = index.sync_index(&root, &tracked).expect("sync");
    assert_eq!(stats, SyncStats { indexed: 3, removed: 0 });

    let headers = index.indexed_headers_of(None).expect("headers");
    let billing = headers
        .iter()
        .find(|h| h.path == "src/BillingPortal.tsx")
        .expect("billing");
    assert_eq!(billing.header, "");
    assert_eq!(billing.first_sentence, "");
    assert_eq!(billing.summary, "exports: BillingPortal, portalUrl");

    let many = headers.iter().find(|h| h.path == "src/ManyExports.ts").expect("many");
    assert_eq!(many.header, "");
    assert_eq!(many.summary, "exports: one, two, three, four, five, six, +2");

    let documented = headers
        .iter()
        .find(|h| h.path == "src/WithHeader.ts")
        .expect("documented");
    assert_eq!(documented.header, "Documented module.");
    assert_eq!(documented.summary, "");

    assert_eq!(
        fts_count(index.conn(), "body_fts", "body_exact : \"stripecheckout\""),
        1
    );
    assert_eq!(
        fts_count(index.conn(), "header_fts", "exact_symbols : \"billingportal\""),
        1
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn indexes_multilanguage_symbols_and_skips_oversized_bodies() {
    let root = make_temp_dir("multilang");
    write_file(
        &root,
        "lib/engine.rs",
        "//! Core solver loop.\npub fn sharedHandler() {}\n",
    );
    write_file(
        &root,
        "py/worker.py",
        "\"\"\"Queue consumer.\"\"\"\ndef sharedHandler():\n    return 1\n",
    );
    write_file(
        &root,
        "go/server.go",
        "// HTTP handler.\npackage server\n\nfunc SharedHandler() {}\n",
    );
    let mut big =
        String::from("// Generated bundle.\nexport function bigExport() {}\nconst marker = \"hugeBodyMarker\";\n");
    big.push_str(&"a".repeat(MAX_BODY_BYTES as usize + 1024));
    write_file(&root, "src/big.ts", &big);

    let mut index = open_index(&root.join(".cache/codefind.db")).expect("open index");
    let tracked = vec![
        "lib/engine.rs".to_owned(),
        "py/worker.py".to_owned(),
        "go/server.go".to_owned(),
        "src/big.ts".to_owned(),
    ];
    index.sync_index(&root, &tracked).expect("sync");

    assert_eq!(
        index.indexed_definitions_of("sharedHandler").expect("sharedHandler"),
        vec![
            SymbolDefinition {
                path: "lib/engine.rs".to_owned(),
                line: 2,
            },
            SymbolDefinition {
                path: "py/worker.py".to_owned(),
                line: 2,
            },
        ]
    );
    assert_eq!(
        index.indexed_definitions_of("SharedHandler").expect("SharedHandler"),
        vec![SymbolDefinition {
            path: "go/server.go".to_owned(),
            line: 4,
        }]
    );
    assert_eq!(
        index.indexed_definitions_of("bigExport").expect("bigExport"),
        vec![SymbolDefinition {
            path: "src/big.ts".to_owned(),
            line: 2,
        }]
    );
    assert_eq!(
        fts_count(index.conn(), "body_fts", "body_exact : \"hugebodymarker\""),
        0
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn migrates_older_schema_version_cleanly() {
    let root = make_temp_dir("migrate");
    let db_path = root.join(".cache").join("codefind.db");
    fs::create_dir_all(db_path.parent().expect("parent")).expect("mkdir");

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(
            "CREATE TABLE files (path TEXT PRIMARY KEY, old_col TEXT);
             INSERT INTO files (path, old_col) VALUES ('stale.ts', 'legacy');
             PRAGMA user_version = 4;",
        )
        .expect("seed old schema");
    }

    let index = open_index(&db_path).expect("open migrated index");
    let version: i32 = index
        .conn()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("read user_version");
    assert_eq!(version, SCHEMA_VERSION);

    let count: i64 = index
        .conn()
        .query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))
        .expect("count files");
    assert_eq!(count, 0);

    let journal: String = index
        .conn()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(journal.to_ascii_lowercase(), "wal");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn chooses_cache_path_based_on_git_ignore() {
    let ignored_repo = make_temp_dir("cache-ignored");
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&ignored_repo)
        .status()
        .expect("git init");
    assert!(init.success());
    write_file(&ignored_repo, ".gitignore", ".cache/\n");
    assert_eq!(
        default_cache_path(&ignored_repo),
        ignored_repo.join(".cache").join("codefind.db")
    );

    let plain_repo = make_temp_dir("cache-plain");
    let init_plain = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&plain_repo)
        .status()
        .expect("git init");
    assert!(init_plain.success());
    let fallback = default_cache_path(&plain_repo);
    assert_eq!(fallback.parent(), Some(std::env::temp_dir().as_path()));
    let name = fallback.file_name().and_then(|n| n.to_str()).expect("filename");
    assert!(name.starts_with("codefind-"));
    assert!(name.ends_with(".db"));
    assert_eq!(name.len(), "codefind-".len() + 12 + ".db".len());
    assert!(!plain_repo.join(".cache").exists());

    let _ = fs::remove_dir_all(&ignored_repo);
    let _ = fs::remove_dir_all(&plain_repo);
}

#[test]
fn searches_incrementally_with_body_recall_filters_and_headerless_summaries() {
    let root = make_temp_dir("search-sync");
    write_file(
        &root,
        "src/tracker.ts",
        "// Background stop circles driven to a plan.\nexport function startTracker() { return addGeofences(\"app.tenant_id\") }\n",
    );
    write_file(
        &root,
        "src/other.ts",
        "// Plain helper for formatting.\nexport const fmt = 1\n",
    );
    write_file(
        &root,
        "src/BillingPortal.tsx",
        "export function BillingPortal() { return stripeCheckout() }\nexport const portalUrl = \"/billing\"\n",
    );
    write_file(
        &root,
        "docs/RULES.md",
        "# Rules\n\n- **Never twice.** A line is written once.\n",
    );

    let mut index = open_index(&root.join(".cache/codefind.db")).expect("open index");
    let tracked = vec![
        "src/tracker.ts".to_owned(),
        "src/other.ts".to_owned(),
        "src/BillingPortal.tsx".to_owned(),
        "docs/RULES.md".to_owned(),
    ];
    index.sync_index(&root, &tracked).expect("initial sync");

    let geo_hits = search_index(&index, &["addGeofences"], &SearchOptions::default()).expect("body identifier");
    assert_eq!(geo_hits.first().map(|h| h.path.as_str()), Some("src/tracker.ts"));

    let string_lit_hits = search_index(&index, &["app.tenant_id"], &SearchOptions::default()).expect("string literal");
    assert_eq!(string_lit_hits.first().map(|h| h.path.as_str()), Some("src/tracker.ts"));

    let billing_hits = search_index(&index, &["stripeCheckout"], &SearchOptions::default()).expect("headerless body");
    assert_eq!(
        billing_hits.first().map(|h| h.path.as_str()),
        Some("src/BillingPortal.tsx")
    );
    assert_eq!(billing_hits[0].header, "");
    assert_eq!(billing_hits[0].summary, "exports: BillingPortal, portalUrl");

    let doc_hits = search_index(
        &index,
        &["never", "twice"],
        &SearchOptions {
            docs_only: true,
            ..SearchOptions::default()
        },
    )
    .expect("docs only");
    assert_eq!(doc_hits.first().map(|h| h.path.as_str()), Some("docs/RULES.md"));
    assert_eq!(doc_hits[0].kind, HitKind::Doc);
    assert!(doc_hits[0].line > 0);

    let code_only_hits = search_index(
        &index,
        &["never", "twice"],
        &SearchOptions {
            code_only: true,
            ..SearchOptions::default()
        },
    )
    .expect("code only");
    assert!(code_only_hits.is_empty());

    let edited = root.join("src/other.ts");
    write_file(
        &root,
        "src/other.ts",
        "// Advisory lock for migrations.\nexport function runMigration() { return pg_advisory_lock() }\n",
    );
    bump_mtime(&edited, 2);
    index.sync_index(&root, &tracked).expect("edit sync");

    let lock_hits = search_index(&index, &["pg_advisory_lock"], &SearchOptions::default()).expect("edited body");
    assert_eq!(lock_hits.first().map(|h| h.path.as_str()), Some("src/other.ts"));
    assert!(
        search_index(&index, &["formatting"], &SearchOptions::default())
            .expect("stale removed")
            .is_empty()
    );

    index
        .sync_index(&root, &["src/tracker.ts".to_owned(), "docs/RULES.md".to_owned()])
        .expect("delete sync");
    assert!(
        search_index(&index, &["pg_advisory_lock"], &SearchOptions::default())
            .expect("deleted purged")
            .is_empty()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ranks_by_bm25f_fields_idf_exact_symbols_path_filter_and_test_penalty() {
    let root = make_temp_dir("search-rank");
    write_file(
        &root,
        "a/deep.ts",
        "// Draws the board. Restocks are read from the van here too.\nexport const deep = 1\n",
    );
    write_file(
        &root,
        "a/restock.ts",
        "// The restocks a van needs at its base, by item.\nexport const restock = 1\n",
    );
    write_file(&root, "a/van-only.ts", "// What a van carries.\nexport const v = 1\n");
    write_file(
        &root,
        "a/words.ts",
        "// O texto da cancelação, em pt-BR.\nexport const w = 1\n",
    );
    write_file(
        &root,
        "b/one.ts",
        "// A day plan for the office.\nexport const o1 = 1\n",
    );
    write_file(&root, "b/two.ts", "// A day plan for the crew.\nexport const o2 = 1\n");
    write_file(&root, "b/three.ts", "// A day plan for the van.\nexport const o3 = 1\n");
    write_file(&root, "b/four.ts", "// A day plan for the base.\nexport const o4 = 1\n");
    write_file(
        &root,
        "b/lease.ts",
        "// Moves the advisory lease forward.\nexport const lease = 1\n",
    );
    write_file(
        &root,
        "pkg/tests/queue.test.ts",
        "// The solve queue for open days.\nexport const t = 1\n",
    );
    write_file(
        &root,
        "pkg/src/queue.ts",
        "// The solve queue for open days.\nexport const q = 1\n",
    );
    write_file(
        &root,
        "c/other.ts",
        "// A crew view shown at noon.\nexport const c1 = 1\n",
    );
    write_file(
        &root,
        "c/crew-day.ts",
        "// A crew day narrowed from the ledger.\nexport function crewViewAt() { return 1 }\n",
    );

    let mut index = open_index(&root.join(".cache/codefind.db")).expect("open index");
    let tracked = vec![
        "a/deep.ts".to_owned(),
        "a/restock.ts".to_owned(),
        "a/van-only.ts".to_owned(),
        "a/words.ts".to_owned(),
        "b/one.ts".to_owned(),
        "b/two.ts".to_owned(),
        "b/three.ts".to_owned(),
        "b/four.ts".to_owned(),
        "b/lease.ts".to_owned(),
        "pkg/tests/queue.test.ts".to_owned(),
        "pkg/src/queue.ts".to_owned(),
        "c/other.ts".to_owned(),
        "c/crew-day.ts".to_owned(),
    ];
    index.sync_index(&root, &tracked).expect("sync");

    let van_restock: Vec<String> = search_index(
        &index,
        &["van", "restock"],
        &SearchOptions {
            within: "a/",
            ..SearchOptions::default()
        },
    )
    .expect("van restock")
    .into_iter()
    .map(|h| h.path)
    .collect();
    assert_eq!(van_restock, vec!["a/restock.ts", "a/deep.ts", "a/van-only.ts"]);

    let accent = search_index(&index, &["cancelacao"], &SearchOptions::default()).expect("accent");
    assert_eq!(accent.first().map(|h| h.path.as_str()), Some("a/words.ts"));

    let lease = search_index(
        &index,
        &["day", "lease"],
        &SearchOptions {
            within: "b/",
            ..SearchOptions::default()
        },
    )
    .expect("idf lease");
    assert_eq!(lease.first().map(|h| h.path.as_str()), Some("b/lease.ts"));

    let queue_hits: Vec<String> = search_index(
        &index,
        &["solve", "queue"],
        &SearchOptions {
            within: "pkg/",
            ..SearchOptions::default()
        },
    )
    .expect("test penalty")
    .into_iter()
    .map(|h| h.path)
    .collect();
    assert_eq!(queue_hits, vec!["pkg/src/queue.ts", "pkg/tests/queue.test.ts"]);

    let test_within: Vec<String> = search_index(
        &index,
        &["solve", "queue"],
        &SearchOptions {
            within: "pkg/tests/",
            ..SearchOptions::default()
        },
    )
    .expect("within tests")
    .into_iter()
    .map(|h| h.path)
    .collect();
    assert_eq!(test_within, vec!["pkg/tests/queue.test.ts"]);

    let sym_hits = search_index(
        &index,
        &["crewViewAt"],
        &SearchOptions {
            within: "c/",
            ..SearchOptions::default()
        },
    )
    .expect("exact symbol");
    assert_eq!(sym_hits.first().map(|h| h.path.as_str()), Some("c/crew-day.ts"));

    let limited = search_index(
        &index,
        &["day"],
        &SearchOptions {
            within: "b/",
            limit: Some(2),
            ..SearchOptions::default()
        },
    )
    .expect("limit");
    assert_eq!(limited.len(), 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_search_flags_symbol_definitions_and_help_exit_codes() {
    let root = make_temp_dir("cli-search");
    write_file(
        &root,
        "src/billing.ts",
        "export function startCheckout() { return stripeSession() }\n",
    );
    write_file(
        &root,
        "src/app.ts",
        "// Entry point calling billing. Extra detail sentence.\nimport { startCheckout } from './billing'\nexport function runApp() { return startCheckout() }\n",
    );
    write_file(
        &root,
        "docs/GUIDE.md",
        "# Billing Guide\n\n- **Always verify webhook signatures.** Reject unsigned payloads immediately.\n",
    );

    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .status()
        .expect("git init");
    assert!(init.success());
    let add = Command::new("git")
        .args(["add", "."])
        .current_dir(&root)
        .status()
        .expect("git add");
    assert!(add.success());

    let bin = env!("CARGO_BIN_EXE_codefind");
    let cache = root.join(".cache/codefind.db");

    let help = Command::new(bin).arg("--help").output().expect("help");
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--cache"));

    let empty = Command::new(bin).output().expect("no args");
    assert!(!empty.status.success());

    let ver = Command::new(bin).arg("--version").output().expect("version");
    assert!(ver.status.success());
    assert_eq!(
        String::from_utf8(ver.stdout).expect("utf8").trim(),
        format!("codefind {}", env!("CARGO_PKG_VERSION"))
    );

    let sym = Command::new(bin)
        .args(["startCheckout", "--root"])
        .arg(&root)
        .arg("--cache")
        .arg(&cache)
        .output()
        .expect("symbol search");
    assert!(sym.status.success(), "stderr: {}", String::from_utf8_lossy(&sym.stderr));
    let sym_out = String::from_utf8(sym.stdout).expect("utf8");
    assert!(sym_out.contains("startCheckout is defined at src/billing.ts:1"));
    assert!(sym_out.contains("src/billing.ts\n    exports: startCheckout\n"));

    let docs_only = Command::new(bin)
        .args(["webhook", "signatures", "--docs", "--root"])
        .arg(&root)
        .arg("--cache")
        .arg(&cache)
        .output()
        .expect("docs search");
    assert!(docs_only.status.success());
    let docs_out = String::from_utf8(docs_only.stdout).expect("utf8");
    assert!(docs_out.contains("docs/GUIDE.md:"));
    assert!(docs_out.contains("Always verify webhook signatures."));

    let scoped = Command::new(bin)
        .args([
            "billing",
            "--code",
            "--in",
            "src/app.ts",
            "--full",
            "--limit",
            "1",
            "--root",
        ])
        .arg(&root)
        .arg("--cache")
        .arg(&cache)
        .output()
        .expect("scoped search");
    assert!(scoped.status.success());
    let scoped_out = String::from_utf8(scoped.stdout).expect("utf8");
    assert!(scoped_out.contains("src/app.ts\n    Entry point calling billing. Extra detail sentence.\n"));

    let near = Command::new(bin)
        .args(["--near", "src/app.ts", "--root"])
        .arg(&root)
        .arg("--cache")
        .arg(&cache)
        .output()
        .expect("near");
    assert!(near.status.success());
    let near_out = String::from_utf8(near.stdout).expect("utf8");
    assert!(near_out.contains("src/billing.ts  [startCheckout]\n        exports: startCheckout\n"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn indexes_ruby_constants_under_qualified_and_bare_names() {
    let root = make_temp_dir("ruby");
    let path = "app/models/billing/invoice.rb";
    write_file(
        &root,
        path,
        "# frozen_string_literal: true\n\nmodule Billing\n  class Invoice\n    STATUSES = %w[draft].freeze\n    def charge!; end\n  end\nend\n",
    );

    let mut index = open_index(&root.join(".cache/codefind.db")).expect("open index");
    index.sync_index(&root, &[path.to_owned()]).expect("sync");

    let class_def = vec![SymbolDefinition {
        path: path.to_owned(),
        line: 4,
    }];
    assert_eq!(index.indexed_definitions_of("Invoice").expect("bare"), class_def);
    assert_eq!(
        index.indexed_definitions_of("Billing::Invoice").expect("qualified"),
        class_def
    );
    assert_eq!(
        index.indexed_definitions_of("STATUSES").expect("constant"),
        vec![SymbolDefinition {
            path: path.to_owned(),
            line: 5,
        }]
    );
    assert!(index.indexed_definitions_of("voice").expect("partial").is_empty());

    assert_eq!(fts_count(index.conn(), "header_fts", "exact_symbols : \"invoice\""), 1);
    assert_eq!(fts_count(index.conn(), "header_fts", "exact_symbols : \"statuses\""), 1);
    assert_eq!(fts_count(index.conn(), "body_fts", "body_stems : \"draft\""), 1);

    assert_eq!(
        index.indexed_headers_of(None).expect("headers"),
        vec![IndexedHeader {
            path: path.to_owned(),
            header: String::new(),
            first_sentence: String::new(),
            summary: "exports: Billing::Invoice, STATUSES, charge!".to_owned(),
        }]
    );

    let _ = fs::remove_dir_all(&root);
}
