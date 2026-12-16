//! Product-agnostic tests for text folding, Porter stemming, markdown docs, matching lines, and `--tree`.

use codefind::docs::{DEFAULT_IGNORED_DOCS, Section, is_doc, sections_from_text, sections_of};
use codefind::headers::Entry;
use codefind::lines::{LineMatch, lines_of, tree_of};
use codefind::text::{
    CODE_NOISE, IGNORED, PATH_NOISE, RUBY_NOISE, body_tokens_of, folded, holds, identifier_tokens_of, is_symbol_name,
    is_test_path, path_tokens_of, query_of, ruby_body_tokens_of, stem_of, symbol_tokens_of, wants_test_results,
    words_of,
};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(name: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("codefind-text-docs-{name}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(root: &std::path::Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write fixture");
}

#[test]
fn noise_and_ignored_tables_are_sorted_for_binary_search() {
    assert!(IGNORED.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(PATH_NOISE.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(CODE_NOISE.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(RUBY_NOISE.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn ruby_keywords_are_noise_only_in_ruby_bodies() {
    let source = "def reroute\n  require 'dock'\n  yield parcel unless parcel.nil?\nrescue\n  return\nend\n";

    let ruby = ruby_body_tokens_of(source);
    let ruby_stems: Vec<&str> = ruby.stems.split(' ').collect();
    for keyword in ["def", "nil", "require", "rescue", "unless", "yield"] {
        assert!(
            !ruby_stems.contains(&stem_of(keyword).as_str()),
            "{keyword} kept in a ruby body"
        );
    }
    assert!(!ruby_stems.contains(&"return"));
    assert!(ruby_stems.contains(&"rerout"));
    assert!(ruby_stems.contains(&"parcel"));

    let other = body_tokens_of(source);
    let other_stems: Vec<&str> = other.stems.split(' ').collect();
    for keyword in ["def", "nil", "require", "rescue", "unless", "yield"] {
        assert!(
            other_stems.contains(&stem_of(keyword).as_str()),
            "{keyword} dropped outside ruby"
        );
    }
    assert!(!other_stems.contains(&"return"));
}

#[test]
fn folds_accents_and_combining_marks_like_js_nfd() {
    assert_eq!(folded("Cancelação"), "cancelacao");
    assert_eq!(
        folded("O texto da cancelação, em pt-BR."),
        "o texto da cancelacao, em pt-br."
    );
    assert_eq!(folded("Café naïve résumé"), "cafe naive resume");
    assert_eq!(folded("A\u{0301}B\u{20DD}"), "ab");
}

#[test]
fn stems_inflections_derivations_and_cvc_guard() {
    assert_eq!(stem_of("solving"), stem_of("solved"));
    assert_eq!(stem_of("solving"), stem_of("solve"));
    assert_eq!(stem_of("cancelling"), stem_of("cancellation"));
    assert_eq!(stem_of("cancelling"), stem_of("cancellable"));
    assert_eq!(stem_of("migrating"), stem_of("migration"));
    assert_eq!(stem_of("sharing"), stem_of("shared"));
    assert_eq!(stem_of("undoing"), stem_of("undo"));
    assert_eq!(stem_of("reclosing"), stem_of("reclose"));
    assert_eq!(stem_of("staging"), stem_of("staged"));
    assert_ne!(stem_of("stripe"), stem_of("strip"));
    assert_eq!(stem_of("stripe"), "stripe");
    assert_eq!(stem_of("strip"), "strip");

    assert_eq!(stem_of("restocks"), stem_of("restock"));
    assert_eq!(stem_of("entries"), stem_of("entry"));
    assert_eq!(stem_of("boxes"), "box");
    assert_eq!(stem_of("classes"), "class");
    assert_eq!(stem_of("status"), "status");
    assert_eq!(stem_of("basis"), "basis");
    assert_eq!(stem_of("running"), "run");
    assert_eq!(stem_of("amendment"), "amend");
    assert_eq!(stem_of("operational"), "oper");
    assert_eq!(stem_of("organization"), "organiz");
    assert_eq!(stem_of("free"), "free");
    assert_eq!(stem_of("cookie"), "cookie");
    assert_eq!(stem_of("12345"), "12345");
    assert_eq!(stem_of("cat"), "cat");
}

#[test]
fn tokenizes_words_paths_symbols_and_queries() {
    assert_eq!(words_of("dispatchViewAt"), vec!["dispatch", "view", "at"]);
    assert_eq!(
        words_of("O texto da cancelação, em pt-BR."),
        vec!["o", "texto", "da", "cancelacao", "em", "pt", "br"]
    );
    assert_eq!(words_of("v2Api"), vec!["v2", "api"]);

    assert_eq!(
        path_tokens_of("pkg/src/restocks/entry.ts"),
        vec!["pkg", "restock", "entri"]
    );

    assert_eq!(
        symbol_tokens_of(&["dispatchViewAt", "parseEntry"]),
        vec!["dispatch", "view", "pars", "entri"]
    );

    let parsed = query_of(&["dispatchViewAt", "for", "the", "queues"]);
    assert_eq!(parsed.exact, vec!["dispatchviewat"]);
    assert_eq!(parsed.stems, vec!["dispatch", "view", "queue"]);
    assert_eq!(parsed.raw_terms, vec!["dispatchviewat", "queues"]);

    let stop_only = query_of(&["in", "the"]);
    assert_eq!(stop_only.stems, vec!["in", "the"]);

    assert!(holds(&["dispatch".to_owned(), "queue".to_owned()], "disp"));
    assert!(!holds(&["dispatch".to_owned()], "dis"));
}

#[test]
fn preserves_string_literal_identifiers_and_filters_body_noise() {
    let source = r#"
        export async function setScope(tx: any, companyId: string) {
            const count = 42000;
            await tx.execute("SELECT set_config('app.company_id', $1, true)", [companyId]);
            await tx.execute("SELECT pg_advisory_lock(998877)");
            return count;
        }
    "#;

    let ids = identifier_tokens_of(source);
    assert!(ids.contains(&"setscope".to_owned()));
    assert!(ids.contains(&"companyid".to_owned()));
    assert!(ids.contains(&"set_config".to_owned()));
    assert!(ids.contains(&"company_id".to_owned()));
    assert!(ids.contains(&"pg_advisory_lock".to_owned()));

    let body = body_tokens_of(source);
    let exact: Vec<&str> = body.exact.split(' ').collect();
    let stems: Vec<&str> = body.stems.split(' ').collect();

    assert!(exact.contains(&"company_id"));
    assert!(exact.contains(&"pg_advisory_lock"));
    assert!(exact.contains(&"setscope"));
    assert!(!exact.contains(&"export"));
    assert!(!exact.contains(&"function"));

    assert!(stems.contains(&"app"));
    assert!(stems.contains(&"compani"));
    assert!(stems.contains(&"advisori"));
    assert!(stems.contains(&"lock"));
    assert!(!stems.contains(&"async"));
    assert!(!stems.contains(&"function"));
    assert!(!stems.contains(&"const"));
    assert!(!stems.contains(&"return"));
    assert!(!stems.contains(&"42000"));
    assert!(!stems.contains(&"998877"));
}

#[test]
fn detects_test_paths_and_test_queries() {
    assert!(is_test_path("pkg/tests/queue.test.ts"));
    assert!(is_test_path("tests/unit.rs"));
    assert!(is_test_path("src/widget.test.tsx"));
    assert!(!is_test_path("pkg/src/queue.ts"));
    assert!(is_test_path("spec/models/user_spec.rb"));
    assert!(is_test_path("spec/support/helpers.rb"));
    assert!(is_test_path("engines/courier/spec/factories/parcels.rb"));
    assert!(is_test_path("app/models/user_test.rb"));
    assert!(!is_test_path("spec/openapi.yaml"));
    assert!(!is_test_path("app/models/spec.rb"));
    assert!(!is_test_path("spec/fixtures/payload.yml"));
    assert!(!is_test_path("src/inspector.rb"));

    assert!(is_symbol_name("createSession"));
    assert!(is_symbol_name("Courier::Parcel"));
    assert!(is_symbol_name("paid?"));
    assert!(is_symbol_name("charge!"));
    assert!(!is_symbol_name(""));
    assert!(!is_symbol_name("Courier::"));
    assert!(!is_symbol_name("two words"));
    assert!(!is_symbol_name("src/auth.ts"));

    assert!(!wants_test_results(&["solv", "queue"], ""));
    assert!(wants_test_results(&["solv", "test"], ""));
    assert!(wants_test_results(&["spec"], ""));
    assert!(wants_test_results(&["solv", "queue"], "pkg/tests/"));
    assert!(wants_test_results(&["solv", "queue"], "pkg/tests"));
    assert!(!wants_test_results(&["solv", "queue"], "pkg/testing"));
}

#[test]
fn extracts_markdown_doc_sections_and_skips_fences_and_ignored_dirs() {
    assert!(is_doc("docs/RULES.md", DEFAULT_IGNORED_DOCS));
    assert!(is_doc("README.md", DEFAULT_IGNORED_DOCS));
    assert!(!is_doc("plans/MIGRATION.md", DEFAULT_IGNORED_DOCS));
    assert!(!is_doc("sub/plans/DRAFT.md", DEFAULT_IGNORED_DOCS));
    assert!(is_doc("plans-notes/GUIDE.md", DEFAULT_IGNORED_DOCS));
    assert!(!is_doc("docs/RULES.ts", DEFAULT_IGNORED_DOCS));
    assert!(!is_doc("drafts/NOTE.md", &["drafts"]));

    let dir = make_temp_dir("docs");
    write_file(
        &dir,
        "docs/RULES.md",
        concat!(
            "# Rules\n",
            "\n",
            "What the repo holds to.\n",
            "\n",
            "- **Never twice.** A line is written once.\n",
            "\n",
            "```\n",
            "# not a heading\n",
            "**not a bold lead**\n",
            "```\n",
            "\n",
            "## Details\n",
            "- list right after heading\n",
            "1. **Ordered item.** Continues on\n",
            "   the next line.\n",
            "\n",
            "##### Heading five ignored\n",
            "\n",
            "**Standalone bold.** Works too.\n",
        ),
    );
    write_file(&dir, "plans/SKIP.md", "# Ignored plan\n\nShould not appear.\n");

    let paths = vec!["docs/RULES.md", "plans/SKIP.md"];
    let sections = sections_of(&dir, &paths, DEFAULT_IGNORED_DOCS);
    assert_eq!(
        sections,
        vec![
            Section {
                path: "docs/RULES.md".to_owned(),
                line: 1,
                header: "Rules. What the repo holds to.".to_owned(),
            },
            Section {
                path: "docs/RULES.md".to_owned(),
                line: 5,
                header: "Never twice. A line is written once.".to_owned(),
            },
            Section {
                path: "docs/RULES.md".to_owned(),
                line: 12,
                header: "Details.".to_owned(),
            },
            Section {
                path: "docs/RULES.md".to_owned(),
                line: 14,
                header: "Ordered item. Continues on the next line.".to_owned(),
            },
            Section {
                path: "docs/RULES.md".to_owned(),
                line: 19,
                header: "Standalone bold. Works too.".to_owned(),
            },
        ]
    );

    let edge = sections_from_text("a.md", "****\n  - **Indented.**\n*****");
    assert_eq!(
        edge,
        vec![Section {
            path: "a.md".to_owned(),
            line: 3,
            header: "*".to_owned(),
        }]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn extracts_matching_lines_filtering_comments_and_plumbing() {
    let source = concat!(
        "// solve queue comment ignored\n",
        "import { solveQueue } from './queue'\n",
        "export { solveQueue } from './queue'\n",
        "export type { QueueItem } from './types'\n",
        "  solveQueue,\n",
        "  type QueueItem,\n",
        "} from './other'\n",
        "export function enqueueSolve(queue: QueueItem[]) {\n",
        "  const pending = queue.length\n",
        "  return runSolveQueue(queue, pending)\n",
        "}\n",
    );

    let matches = lines_of(source, &["solve", "queue"], 2);
    assert_eq!(
        matches,
        vec![
            LineMatch {
                line: 8,
                text: "export function enqueueSolve(queue: QueueItem[]) {".to_owned(),
                held: 2,
            },
            LineMatch {
                line: 10,
                text: "return runSolveQueue(queue, pending)".to_owned(),
                held: 2,
            },
        ]
    );

    let long_utf8 = format!("const label = \"{}\"; // keep", "é".repeat(200));
    let truncated = lines_of(&long_utf8, &["label"], 2);
    assert_eq!(truncated.len(), 1);
    assert_eq!(truncated[0].text.chars().count(), 160);
}

#[test]
fn filters_tree_entries_and_formats_cli_tree_output() {
    let entries = vec![
        Entry {
            path: "pkg/src/alpha.ts".to_owned(),
            header: "Alpha module. Extra detail.".to_owned(),
        },
        Entry {
            path: "pkg/src/bare.ts".to_owned(),
            header: String::new(),
        },
        Entry {
            path: "pkg/other/beta.ts".to_owned(),
            header: "Beta module.".to_owned(),
        },
    ];

    let picked = tree_of(&entries, "pkg/src///");
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0].path, "pkg/src/alpha.ts");

    let dir = make_temp_dir("cli-tree");
    write_file(
        &dir,
        "lib/b.ts",
        "// Beta summary. Second sentence.\nexport const b = 2;\n",
    );
    write_file(&dir, "lib/a.ts", "// Alpha summary. More text.\nexport const a = 1;\n");
    write_file(&dir, "lib/bare.ts", "export const c = 3;\n");
    write_file(&dir, "lib/empty.ts", "const hidden = 1;\n");
    write_file(&dir, "other/x.ts", "// Other summary.\n");

    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .expect("git init");
    assert!(init.success());
    let add = Command::new("git")
        .args(["add", "."])
        .current_dir(&dir)
        .status()
        .expect("git add");
    assert!(add.success());

    let cache = dir.join(".cache/codefind.db");
    let bin = env!("CARGO_BIN_EXE_codefind");
    let out = Command::new(bin)
        .args(["--tree", "lib", "--root"])
        .arg(&dir)
        .arg("--cache")
        .arg(&cache)
        .output()
        .expect("run --tree");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8(out.stdout).expect("utf8"),
        "lib/a.ts\n    Alpha summary.\nlib/b.ts\n    Beta summary.\nlib/bare.ts\n    exports: c\n"
    );

    let full_out = Command::new(bin)
        .args(["--tree", "lib/", "--full", "--root"])
        .arg(&dir)
        .arg("--cache")
        .arg(&cache)
        .output()
        .expect("run --tree --full");
    assert!(full_out.status.success());
    assert_eq!(
        String::from_utf8(full_out.stdout).expect("utf8"),
        "lib/a.ts\n    Alpha summary. More text.\nlib/b.ts\n    Beta summary. Second sentence.\nlib/bare.ts\n    exports: c\n"
    );

    let empty_out = Command::new(bin)
        .args(["--tree", "missing", "--root"])
        .arg(&dir)
        .arg("--cache")
        .arg(&cache)
        .output()
        .expect("run --tree empty");
    assert!(empty_out.status.success());
    assert_eq!(
        String::from_utf8(empty_out.stdout).expect("utf8"),
        "No file with a summary under missing.\n"
    );

    let _ = fs::remove_dir_all(&dir);
}
