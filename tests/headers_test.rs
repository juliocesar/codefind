//! Product-agnostic tests for opening header comment extraction, first-sentence slicing, and CLI output.

use codefind::headers::{OPENING_BYTES, entries_of, first_sentence_of, header_of};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(name: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("codefind-headers-{name}-{}-{id}", std::process::id()));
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
fn extracts_every_comment_style() {
    assert_eq!(
        header_of(
            "a.ts",
            "/**\n * Block header.\n * Second sentence.\n */\nexport const x = 1;\n"
        ),
        "Block header. Second sentence."
    );
    assert_eq!(
        header_of("b.ts", "/* Plain block\n * with star prefix.\n */\nconst a = 1;\n"),
        "Plain block with star prefix."
    );
    assert_eq!(
        header_of("c.ts", "// Line one.\n// Line two.\n\n// Not part of header.\n"),
        "Line one. Line two."
    );
    assert_eq!(
        header_of("d.rs", "//! Crate doc.\n//! Second line.\npub mod m;\n"),
        "Crate doc. Second line."
    );
    assert_eq!(
        header_of("e.rs", "/// Item doc.\n/// Extra details.\npub fn f() {}\n"),
        "Item doc. Extra details."
    );
    assert_eq!(
        header_of("f.html", "\n<!--\n  HTML comment.\n  More context.\n-->\n<div></div>\n"),
        "HTML comment. More context."
    );
    assert_eq!(
        header_of(
            "g.sql",
            "-- Migration header.\n-- Creates table.\nCREATE TABLE t (id int);\n"
        ),
        "Migration header. Creates table."
    );
    assert_eq!(header_of("h.txt", "-- Not SQL.\n"), "");
    assert_eq!(
        header_of(
            "i.sh",
            "#!/usr/bin/env bash\n# Shell script header.\n# Runs tasks.\nset -e\n"
        ),
        "Shell script header. Runs tasks."
    );
    assert_eq!(header_of("j.yml", "# Workflow config.\nname: ci\n"), "Workflow config.");
    assert_eq!(header_of("k.yaml", "# YAML header.\nkey: value\n"), "YAML header.");
    assert_eq!(header_of("l.toml", "# Crate manifest.\n[package]\n"), "Crate manifest.");
    assert_eq!(
        header_of("Dockerfile", "# Image recipe.\nFROM scratch\n"),
        "Image recipe."
    );
    assert_eq!(header_of(".gitignore", "# Ignored paths.\ntarget/\n"), "Ignored paths.");
    assert_eq!(
        header_of(".dockerignore", "# Build context exclusions.\nnode_modules/\n"),
        "Build context exclusions."
    );
    assert_eq!(
        header_of(".env.example", "# Sample environment.\nPORT=3000\n"),
        "Sample environment."
    );
    assert_eq!(
        header_of("bin/tool", "#!/usr/bin/env node\n# Shebang script without extension.\n"),
        "Shebang script without extension."
    );
    assert_eq!(header_of("notes.md", "# Markdown heading is not a hash comment.\n"), "");
}

#[test]
fn handles_empty_and_unclosed_and_edge_cases() {
    assert_eq!(header_of("empty.ts", ""), "");
    assert_eq!(header_of("blank.ts", "   \n\t\n  "), "");
    assert_eq!(header_of("code.ts", "export const answer = 42;\n"), "");
    assert_eq!(header_of("unclosed.html", "<!-- never closed\n<p>hi</p>"), "");
    assert_eq!(
        header_of("unclosed.ts", "/* unclosed block\n * still kept"),
        "unclosed block still kept"
    );
    assert_eq!(header_of("empty-block.ts", "/***/\nconst x = 1;"), "");
    assert_eq!(header_of("indented-sql.sql", "  -- indented sql ignored\n"), "");
    assert_eq!(header_of("indented-sh.sh", "  # indented hash ignored\n"), "");
}

#[test]
fn extracts_python_triple_quoted_docstrings_only_on_py_files() {
    assert_eq!(
        header_of(
            "mod.py",
            "\"\"\"Double-quoted docstring.\n\nExtra line.\n\"\"\"\nx = 1\n"
        ),
        "Double-quoted docstring. Extra line."
    );
    assert_eq!(
        header_of("single.py", "'''Single-quoted docstring.\nSecond sentence.'''\n"),
        "Single-quoted docstring. Second sentence."
    );
    assert_eq!(
        header_of(
            "shebang.py",
            "#!/usr/bin/env python3\n\n\"\"\"Script with shebang.\"\"\"\n"
        ),
        "Script with shebang."
    );
    assert_eq!(
        header_of("raw.py", "r\"\"\"Raw docstring with \\d+.\"\"\"\n"),
        "Raw docstring with \\d+."
    );
    assert_eq!(header_of("unclosed.py", "\"\"\"Never closed\nx = 1\n"), "");
    assert_eq!(header_of("not_py.txt", "\"\"\"Not a Python file.\"\"\"\n"), "");
    assert_eq!(header_of("not_py.rs", "\"\"\"Not a Python file.\"\"\"\n"), "");
}

#[test]
fn slices_first_sentence_matching_ts_rules() {
    assert_eq!(first_sentence_of("One sentence."), "One sentence.");
    assert_eq!(first_sentence_of("First sentence. Second sentence."), "First sentence.");
    assert_eq!(first_sentence_of("Watch out! Next comes here."), "Watch out!");
    assert_eq!(first_sentence_of("Why here? Because of speed."), "Why here?");
    assert_eq!(
        first_sentence_of("Uses v1.2 format. Details follow."),
        "Uses v1.2 format."
    );
    assert_eq!(
        first_sentence_of("Stops before backtick. `code` starts next."),
        "Stops before backtick."
    );
    assert_eq!(
        first_sentence_of("Stops before paren. (parenthetical note)"),
        "Stops before paren."
    );
    assert_eq!(
        first_sentence_of("Stops before double quote. \"Quoted\" follows."),
        "Stops before double quote."
    );
    assert_eq!(
        first_sentence_of("Stops before single quote. 'Quoted' follows."),
        "Stops before single quote."
    );
    assert_eq!(
        first_sentence_of("Keeps lowercase after stop. like e.g. this one."),
        "Keeps lowercase after stop. like e.g. this one."
    );
    assert_eq!(first_sentence_of("No terminal punctuation"), "No terminal punctuation");
    assert_eq!(first_sentence_of("Ellipsis... Then next."), "Ellipsis...");
    assert_eq!(first_sentence_of(""), "");
}

#[test]
fn entries_of_deduplicates_sorts_filters_and_caps_opening_bytes() {
    let dir = make_temp_dir("entries");
    write_file(&dir, "z.ts", "// Zeta file.\n");
    write_file(&dir, "a.py", "\"\"\"Alpha module. More text.\"\"\"\n");
    fs::create_dir_all(dir.join("subdir")).expect("create subdir");

    let mut large = String::from("// Large header.\n");
    large.push_str(&"x".repeat(OPENING_BYTES + 4096));
    write_file(&dir, "m.ts", &large);

    let paths = vec![
        "z.ts".to_owned(),
        "missing.ts".to_owned(),
        "a.py".to_owned(),
        "subdir".to_owned(),
        "z.ts".to_owned(),
        "m.ts".to_owned(),
    ];

    let entries = entries_of(&dir, &paths);
    let got: Vec<(&str, &str)> = entries.iter().map(|e| (e.path.as_str(), e.header.as_str())).collect();
    assert_eq!(
        got,
        vec![
            ("a.py", "Alpha module. More text."),
            ("m.ts", "Large header."),
            ("z.ts", "Zeta file."),
        ]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_headers_json_stdin_paths_contract() {
    let dir = make_temp_dir("cli");
    write_file(&dir, "b.rs", "//! Beta module. Second line.\n");
    write_file(&dir, "a.ts", "// Alpha file. More info.\n");
    write_file(&dir, "c.py", "\"\"\"Gamma module. Extra.\"\"\"\n");

    let bin = env!("CARGO_BIN_EXE_codefind");
    let mut child = Command::new(bin)
        .args(["--headers-json", "--root"])
        .arg(&dir)
        .arg("--stdin-paths")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codefind");

    {
        let stdin = child.stdin.as_mut().expect("stdin pipe");
        stdin
            .write_all(b"b.rs\n\nmissing.rs\na.ts\nb.rs\nc.py\n")
            .expect("write stdin");
    }

    let output = child.wait_with_output().expect("wait for codefind");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let expected = concat!(
        r#"[{"path":"a.ts","header":"Alpha file. More info.","firstSentence":"Alpha file."},"#,
        r#"{"path":"b.rs","header":"Beta module. Second line.","firstSentence":"Beta module."},"#,
        r#"{"path":"c.py","header":"Gamma module. Extra.","firstSentence":"Gamma module."}]"#,
        "\n"
    );
    assert_eq!(stdout, expected);

    let positional = Command::new(bin)
        .args(["--headers-json", "--root"])
        .arg(&dir)
        .args(["b.rs", "missing.rs", "a.ts", "b.rs"])
        .output()
        .expect("run codefind with positional paths");
    assert!(positional.status.success());
    let expected_pos = concat!(
        r#"[{"path":"a.ts","header":"Alpha file. More info.","firstSentence":"Alpha file."},"#,
        r#"{"path":"b.rs","header":"Beta module. Second line.","firstSentence":"Beta module."}]"#,
        "\n"
    );
    assert_eq!(String::from_utf8(positional.stdout).expect("utf8"), expected_pos);

    let mut empty_child = Command::new(bin)
        .args(["--headers-json", "--root"])
        .arg(&dir)
        .arg("--stdin-paths")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn codefind empty stdin");
    drop(empty_child.stdin.take());
    let empty_out = empty_child.wait_with_output().expect("wait empty stdin");
    assert!(empty_out.status.success());
    assert_eq!(String::from_utf8(empty_out.stdout).expect("utf8"), "[]\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn extracts_ruby_headers_past_magic_comments_requires_and_module_wrappers() {
    assert_eq!(
        header_of(
            "app/models/user.rb",
            "# frozen_string_literal: true\n\n# Stores login identity. Second sentence.\nclass User\nend\n"
        ),
        "Stores login identity. Second sentence."
    );
    assert_eq!(
        header_of(
            "app/services/charge.rb",
            "# typed: strict\nrequire \"json\"\n\nmodule Courier\n  # Charges cards.\n  class Charge\n  end\nend\n"
        ),
        "Charges cards."
    );
    assert_eq!(
        header_of("bin/import.rb", "#!/usr/bin/env ruby\n# Runs the importer.\nputs 1\n"),
        "Runs the importer."
    );
    assert_eq!(
        header_of(
            "Rakefile",
            "# Loads every task.\n\nrequire_relative \"config/application\"\n"
        ),
        "Loads every task."
    );
}

#[test]
fn ignores_ruby_directives_generated_annotations_and_inner_comments() {
    assert_eq!(
        header_of("a.rb", "# frozen_string_literal: true\n\nclass User\nend\n"),
        ""
    );
    assert_eq!(
        header_of(
            "b.rb",
            "# frozen_string_literal: true\n\n# :nodoc:\nclass User\n  # NOTE: inner comment.\nend\n"
        ),
        ""
    );
    assert_eq!(
        header_of(
            "c.rb",
            "# == Schema Information\n#\n# Table name: users\n#\nclass User\nend\n"
        ),
        ""
    );
    assert_eq!(header_of("d.rb", "class A\nend\n# Trailing note.\n"), "");
    assert_eq!(
        header_of(
            "e.rb",
            "# rubocop:disable Metrics/ClassLength\n# Syncs calendars.\nclass Sync\nend\n"
        ),
        "Syncs calendars."
    );
}

#[test]
fn ruby_headers_skip_license_notices_and_match_ruby_filenames_exactly() {
    assert_eq!(
        header_of(
            "a.rb",
            "# Copyright 2020 Acme\n# All rights reserved\n\n# frozen_string_literal: true\n# Sorts parcels.\nclass A; end\n"
        ),
        "Sorts parcels."
    );
    assert_eq!(header_of("b.rb", "# Copyright 2020 Acme\n\nclass B; end\n"), "");
    assert_eq!(
        header_of("c.rb", "=begin\nOld banner.\n=end\n# Real header.\nclass C; end\n"),
        "Old banner. Real header."
    );
    assert_eq!(header_of("Gemfile", "# Lists gems.\nsource \"x\"\n"), "Lists gems.");
    assert_eq!(
        header_of("tools/Gemfile", "# Lists gems.\nsource \"x\"\n"),
        "Lists gems."
    );
    assert_eq!(header_of("MyGemfile", "# Hello gem\nsource \"x\"\n"), "");
    assert_eq!(header_of("Gemfile.lock", "# Hello gem\nGEM\n"), "");
    assert_eq!(
        header_of("APP.RB", "# Boots the app.\nclass A; end\n"),
        "Boots the app."
    );
}
