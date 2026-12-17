//! Product-agnostic tests for import graph resolution, tsconfig path aliases, Rust modules, Ruby constants, and --near CLI output.

use codefind::graph::{Definition, Edge, definitions_of, graph_of, importers_of, imports_of};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(name: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("codefind-graph-{name}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_tree(root: &Path, files: &[(&str, &str)]) -> Vec<String> {
    let mut paths = Vec::with_capacity(files.len());
    for &(rel, content) in files {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, content).expect("write fixture");
        paths.push(rel.to_owned());
    }
    paths
}

fn edge(path: &str, names: &[&str]) -> Edge {
    Edge {
        path: path.to_owned(),
        names: names.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn init_git_repo(root: &Path) {
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    run(&["add", "."]);
}

#[test]
fn follows_workspace_package_index_and_reexports_to_defining_files() {
    let dir = make_temp_dir("workspace");
    let paths = write_tree(
        &dir,
        &[
            (
                "packages/x/package.json",
                r#"{"name":"@acme/x","exports":{".":"./src/index.ts"}}"#,
            ),
            (
                "packages/x/src/index.ts",
                "export { alpha } from './alpha'\nexport * from './beta'\n",
            ),
            ("packages/x/src/alpha.ts", "export const alpha = 1\n"),
            (
                "packages/x/src/beta.ts",
                "export function beta() {}\nexport type Gamma = string\n",
            ),
            (
                "apps/y/src/use.ts",
                "import {\n  alpha,\n  type Gamma,\n} from '@acme/x'\nimport { beta } from '@acme/x'\nimport { gone } from './gone'\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);
    assert_eq!(
        imports_of(&graph, "apps/y/src/use.ts"),
        vec![
            edge("packages/x/src/alpha.ts", &["alpha"]),
            edge("packages/x/src/beta.ts", &["Gamma", "beta"]),
        ]
    );
    assert_eq!(
        importers_of(&graph, "packages/x/src/beta.ts"),
        vec![edge("apps/y/src/use.ts", &["Gamma", "beta"])]
    );
    assert_eq!(
        definitions_of(&graph, "beta"),
        vec![Definition {
            path: "packages/x/src/beta.ts".to_owned(),
            line: 1,
        }]
    );
    assert_eq!(graph.unresolved, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolves_package_export_variants_conditions_wildcards_main_and_module() {
    let dir = make_temp_dir("pkg-variants");
    let paths = write_tree(
        &dir,
        &[
            (
                "packages/str/package.json",
                r#"{"name":"@acme/str","exports":"./src/entry.ts"}"#,
            ),
            ("packages/str/src/entry.ts", "export const fromStr = 1\n"),
            (
                "packages/cond/package.json",
                r#"{"name":"@acme/cond","exports":{".":{"types":"./src/types.d.ts","import":"./src/esm.ts","default":"./src/fallback.ts"},"./*":"./src/sub/*.ts"}}"#,
            ),
            ("packages/cond/src/esm.ts", "export const fromCond = 2\n"),
            ("packages/cond/src/sub/tool.ts", "export const fromWild = 3\n"),
            (
                "packages/main-only/package.json",
                r#"{"name":"@acme/main","main":"./src/main.ts"}"#,
            ),
            ("packages/main-only/src/main.ts", "export const fromMain = 4\n"),
            (
                "packages/mod-only/package.json",
                r#"{"name":"@acme/mod","module":"./src/mod.ts"}"#,
            ),
            ("packages/mod-only/src/mod.ts", "export const fromMod = 5\n"),
            (
                "apps/app/src/index.ts",
                "import { fromStr } from '@acme/str'\nimport { fromCond } from '@acme/cond'\nimport { fromWild } from '@acme/cond/tool'\nimport { fromMain } from '@acme/main'\nimport { fromMod } from '@acme/mod'\nimport external from 'third-party-lib'\nexport const all = [fromStr, fromCond, fromWild, fromMain, fromMod, external]\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);
    assert_eq!(
        imports_of(&graph, "apps/app/src/index.ts"),
        vec![
            edge("packages/cond/src/esm.ts", &["fromCond"]),
            edge("packages/cond/src/sub/tool.ts", &["fromWild"]),
            edge("packages/main-only/src/main.ts", &["fromMain"]),
            edge("packages/mod-only/src/mod.ts", &["fromMod"]),
            edge("packages/str/src/entry.ts", &["fromStr"]),
        ]
    );
    assert_eq!(graph.unresolved, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn handles_reexport_cycles_and_depth_limits_cleanly() {
    let dir = make_temp_dir("cycles");
    let paths = write_tree(
        &dir,
        &[
            ("src/a.ts", "export * from './b'\nexport * from './leaf'\n"),
            ("src/b.ts", "export * from './a'\n"),
            ("src/leaf.ts", "export const found = 1\n"),
            ("src/loop1.ts", "export { ghost } from './loop2'\n"),
            ("src/loop2.ts", "export { ghost } from './loop1'\n"),
            (
                "src/consumer.ts",
                "import { found } from './a'\nimport { ghost } from './loop1'\nexport const v = [found, ghost]\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);
    let imports = imports_of(&graph, "src/consumer.ts");
    assert!(imports.contains(&edge("src/leaf.ts", &["found"])));
    assert_eq!(
        importers_of(&graph, "src/leaf.ts"),
        vec![edge("src/consumer.ts", &["found"])]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolves_tsconfig_jsonc_aliases_extends_base_url_and_nearest_config() {
    let dir = make_temp_dir("tsconfig");
    let paths = write_tree(
        &dir,
        &[
            (
                "tsconfig.base.json",
                r#"{
                  // Shared base aliases
                  "compilerOptions": {
                    "paths": {
                      "@shared/*": ["./packages/shared/src/*"],
                    },
                  },
                }"#,
            ),
            (
                "apps/web/tsconfig.json",
                r#"{
                  /* App config with comments and trailing commas */
                  "extends": "../../tsconfig.base.json",
                  "compilerOptions": {
                    "paths": {
                      "@/*": ["./src/*", "./generated/*"],
                      "exact-cfg": ["./src/config.ts"],
                    },
                  },
                }"#,
            ),
            (
                "apps/admin/tsconfig.json",
                r#"{
                  "extends": "@external/preset/tsconfig.json",
                  "compilerOptions": {
                    "baseUrl": "./src",
                    "paths": {
                      "@/*": ["./*"],
                    },
                  },
                }"#,
            ),
            ("packages/shared/src/util.ts", "export const sharedUtil = () => 1\n"),
            (
                "apps/web/src/components/Button.tsx",
                "export function Button() { return null }\n",
            ),
            ("apps/web/generated/schema.ts", "export type Schema = { id: string }\n"),
            (
                "apps/web/src/config.ts",
                "export const API_URL = 'https://example.test'\n",
            ),
            (
                "apps/web/src/pages/Home.tsx",
                "import { Button } from '@/components/Button'\nimport type { Schema } from '@/schema'\nimport { API_URL } from 'exact-cfg'\nimport { sharedUtil } from '@shared/util'\nimport { missingAlias } from '@/missing'\nexport const Home = () => [Button, API_URL, sharedUtil, missingAlias] as unknown as Schema\n",
            ),
            ("apps/admin/src/theme.ts", "export const theme = 'dark'\n"),
            ("apps/admin/src/lib/auth.ts", "export const checkAuth = () => true\n"),
            (
                "apps/admin/src/App.tsx",
                "import { theme } from '@/theme'\nimport { checkAuth } from 'lib/auth'\nexport const App = () => [theme, checkAuth]\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);
    assert_eq!(
        imports_of(&graph, "apps/web/src/pages/Home.tsx"),
        vec![
            edge("apps/web/generated/schema.ts", &["Schema"]),
            edge("apps/web/src/components/Button.tsx", &["Button"]),
            edge("apps/web/src/config.ts", &["API_URL"]),
            edge("packages/shared/src/util.ts", &["sharedUtil"]),
        ]
    );
    assert_eq!(
        imports_of(&graph, "apps/admin/src/App.tsx"),
        vec![
            edge("apps/admin/src/lib/auth.ts", &["checkAuth"]),
            edge("apps/admin/src/theme.ts", &["theme"]),
        ]
    );
    assert_eq!(graph.unresolved, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolves_esm_js_to_ts_rewriting_and_index_files() {
    let dir = make_temp_dir("esm-rewrite");
    let paths = write_tree(
        &dir,
        &[
            ("src/math.ts", "export const add = (a: number, b: number) => a + b\n"),
            ("src/widget.tsx", "export const Widget = () => null\n"),
            ("src/runner.mts", "export const run = () => true\n"),
            ("src/legacy.cts", "export const old = 1\n"),
            ("src/dir/index.tsx", "export const fromIndex = 'ok'\n"),
            (
                "src/app.ts",
                "import { add } from './math.js'\nimport { Widget } from './widget.jsx'\nimport { run } from './runner.mjs'\nimport { old } from './legacy.cjs'\nimport { fromIndex } from './dir'\nexport const res = [add, Widget, run, old, fromIndex]\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);
    assert_eq!(
        imports_of(&graph, "src/app.ts"),
        vec![
            edge("src/dir/index.tsx", &["fromIndex"]),
            edge("src/legacy.cts", &["old"]),
            edge("src/math.ts", &["add"]),
            edge("src/runner.mts", &["run"]),
            edge("src/widget.tsx", &["Widget"]),
        ]
    );
    assert_eq!(graph.unresolved, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolves_rust_mod_crate_super_self_and_pub_use_reexports() {
    let dir = make_temp_dir("rust-graph");
    let paths = write_tree(
        &dir,
        &[
            (
                "src/lib.rs",
                "pub mod engine;\npub mod models;\npub use crate::models::Order;\npub fn root_helper() {}\n",
            ),
            ("src/models/mod.rs", "pub mod item;\npub use self::item::Order;\n"),
            ("src/models/item.rs", "pub struct Order;\n"),
            (
                "src/engine.rs",
                "mod helper;\nuse crate::models::Order;\nuse super::root_helper;\nuse self::helper::step;\npub struct EngineState;\n",
            ),
            (
                "src/engine/helper.rs",
                "use super::EngineState;\nuse super::super::Order;\npub fn step() {}\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);

    assert_eq!(
        imports_of(&graph, "src/engine.rs"),
        vec![
            edge("src/engine/helper.rs", &["*", "step"]),
            edge("src/lib.rs", &["root_helper"]),
            edge("src/models/item.rs", &["Order"]),
        ]
    );

    assert_eq!(
        imports_of(&graph, "src/engine/helper.rs"),
        vec![
            edge("src/engine.rs", &["EngineState"]),
            edge("src/models/item.rs", &["Order"]),
        ]
    );

    assert_eq!(
        importers_of(&graph, "src/models/item.rs"),
        vec![
            edge("src/engine.rs", &["Order"]),
            edge("src/engine/helper.rs", &["Order"]),
            edge("src/models/mod.rs", &["*"]),
        ]
    );

    assert_eq!(
        definitions_of(&graph, "Order"),
        vec![Definition {
            path: "src/models/item.rs".to_owned(),
            line: 1,
        }]
    );
    assert_eq!(graph.unresolved, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_near_formats_file_symbol_and_tests_filter() {
    let dir = make_temp_dir("cli-near");
    write_tree(
        &dir,
        &[
            (
                "src/core.ts",
                "// Core domain helpers. More details here.\nexport function compute(x: number) { return x + 1 }\nexport const VERSION = 1\n",
            ),
            (
                "src/caller.ts",
                "// Calls compute from core.\nimport { compute, VERSION } from './core'\nexport const out = compute(VERSION)\n",
            ),
            (
                "src/other.ts",
                "// Uses only VERSION.\nimport { VERSION } from './core'\nexport const v = VERSION\n",
            ),
            (
                "tests/core.test.ts",
                "// Core unit tests.\nimport { compute } from '../src/core'\nexport const tested = compute(1)\n",
            ),
        ],
    );
    init_git_repo(&dir);

    let bin = env!("CARGO_BIN_EXE_codefind");

    let file_out = Command::new(bin)
        .args(["--near", "src/core.ts", "--root"])
        .arg(&dir)
        .output()
        .expect("run --near file");
    assert!(
        file_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&file_out.stderr)
    );
    let file_stdout = String::from_utf8(file_out.stdout).expect("utf8");
    assert_eq!(
        file_stdout,
        concat!(
            "src/core.ts\n",
            "    Core domain helpers.\n",
            "  imports (0):\n",
            "  imported by (2, and 1 tests):\n",
            "    src/caller.ts  [compute, VERSION]\n",
            "        Calls compute from core.\n",
            "    src/other.ts  [VERSION]\n",
            "        Uses only VERSION.\n",
        )
    );

    let with_tests_out = Command::new(bin)
        .args(["--near", "src/core.ts", "--tests", "--root"])
        .arg(&dir)
        .output()
        .expect("run --near --tests");
    assert!(with_tests_out.status.success());
    let with_tests_stdout = String::from_utf8(with_tests_out.stdout).expect("utf8");
    assert!(
        with_tests_stdout.contains("    tests/core.test.ts  (test)\n"),
        "expected test line in:\n{with_tests_stdout}"
    );

    let sym_out = Command::new(bin)
        .args(["--near", "compute", "--root"])
        .arg(&dir)
        .output()
        .expect("run --near symbol");
    assert!(sym_out.status.success());
    let sym_stdout = String::from_utf8(sym_out.stdout).expect("utf8");
    assert_eq!(
        sym_stdout,
        concat!(
            "compute is defined at src/core.ts:2\n",
            "src/core.ts\n",
            "    Core domain helpers.\n",
            "  imports (0):\n",
            "  uses compute (1, and 1 tests):\n",
            "    src/caller.ts  [compute, VERSION]\n",
            "        Calls compute from core.\n",
        )
    );

    let missing_out = Command::new(bin)
        .args(["--near", "nonexistentSymbol", "--root"])
        .arg(&dir)
        .output()
        .expect("run --near missing");
    assert!(missing_out.status.success());
    assert_eq!(
        String::from_utf8(missing_out.stdout).expect("utf8"),
        "No tracked code file or exported symbol named nonexistentSymbol.\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolves_ruby_constant_references_and_requires_to_defining_files() {
    let dir = make_temp_dir("ruby");
    let paths = write_tree(
        &dir,
        &[
            ("app/models/application_record.rb", "class ApplicationRecord; end\n"),
            (
                "app/models/courier.rb",
                "module Courier\n  def self.table_name_prefix; end\nend\n",
            ),
            (
                "app/models/courier/parcel.rb",
                "module Courier\n  class Parcel < ApplicationRecord\n    STATUSES = %w[draft paid].freeze\n    scope :delayed, -> { where(paid: false) }\n    def self.build(attrs); end\n    def charge!; end\n  end\nend\n",
            ),
            (
                "app/models/courier/reroute.rb",
                "module Courier\n  class Reroute\n    def call(id)\n      Parcel.delayed\n      Parcel.where(id: id)\n      Parcel::STATUSES\n    end\n  end\nend\n",
            ),
            (
                "app/services/route_planner.rb",
                "require_relative \"../../lib/tracking_client\"\nrequire \"ledger\"\nrequire \"json\"\n\nclass RoutePlanner\n  def run\n    Courier::Parcel.build({})\n    Courier.table_name_prefix\n    String.new\n    TrackingClient.new\n  end\nend\n",
            ),
            ("lib/courier_ext.rb", "module Courier\n  EXT = 1\nend\n"),
            ("lib/courier_more.rb", "module Courier\n  MORE = 1\nend\n"),
            ("lib/ledger.rb", "module Ledger\n  VERSION = \"1\"\nend\n"),
            ("lib/tracking_client.rb", "class TrackingClient; end\n"),
            (
                "spec/models/courier/parcel_spec.rb",
                "RSpec.describe Courier::Parcel do\nend\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);
    let parcel = "app/models/courier/parcel.rb";

    assert_eq!(
        imports_of(&graph, "app/services/route_planner.rb"),
        vec![
            edge("app/models/courier.rb", &["Courier", "table_name_prefix"]),
            edge(parcel, &["Courier::Parcel", "build"]),
            edge("lib/ledger.rb", &["*"]),
            edge("lib/tracking_client.rb", &["*", "TrackingClient"]),
        ]
    );
    assert_eq!(
        imports_of(&graph, "app/models/courier/reroute.rb"),
        vec![edge(
            parcel,
            &["Courier::Parcel", "delayed", "Courier::Parcel::STATUSES"]
        )]
    );
    assert_eq!(
        importers_of(&graph, parcel),
        vec![
            edge(
                "app/models/courier/reroute.rb",
                &["Courier::Parcel", "delayed", "Courier::Parcel::STATUSES"]
            ),
            edge("app/services/route_planner.rb", &["Courier::Parcel", "build"]),
            edge("spec/models/courier/parcel_spec.rb", &["Courier::Parcel"]),
        ]
    );

    let class_def = vec![Definition {
        path: parcel.to_owned(),
        line: 2,
    }];
    assert_eq!(definitions_of(&graph, "Parcel"), class_def);
    assert_eq!(definitions_of(&graph, "Courier::Parcel"), class_def);
    assert_eq!(
        definitions_of(&graph, "charge!"),
        vec![Definition {
            path: parcel.to_owned(),
            line: 6,
        }]
    );
    assert_eq!(graph.unresolved, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ruby_reopened_constants_prefer_the_conventional_path_and_drop_wide_ambiguity() {
    let dir = make_temp_dir("ruby-ambiguity");
    let paths = write_tree(
        &dir,
        &[
            ("a/one.rb", "class Twin; end\n"),
            ("b/two.rb", "class Twin; end\n"),
            ("x/first.rb", "class Triple; end\n"),
            ("x/second.rb", "class Triple; end\n"),
            ("x/third.rb", "class Triple; end\n"),
            ("lib/http_client.rb", "class HTTPClient; end\n"),
            ("m/patch_one.rb", "class HTTPClient; end\n"),
            ("m/patch_two.rb", "class HTTPClient; end\n"),
            ("lib/s3_client.rb", "module Storage\n  class S3Client; end\nend\n"),
            (
                "app/caller.rb",
                "class Caller\n  def run\n    Twin.new\n    Triple.new\n    HTTPClient.new\n    Storage::S3Client.new\n    Storage::Missing\n    Caller\n  end\nend\n",
            ),
        ],
    );

    let graph = graph_of(&dir, &paths);
    assert_eq!(
        imports_of(&graph, "app/caller.rb"),
        vec![
            edge("a/one.rb", &["Twin"]),
            edge("b/two.rb", &["Twin"]),
            edge("lib/http_client.rb", &["HTTPClient"]),
            edge("lib/s3_client.rb", &["Storage::S3Client"]),
        ]
    );
    assert!(importers_of(&graph, "x/first.rb").is_empty());
    assert!(importers_of(&graph, "m/patch_one.rb").is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resolves_python_absolute_relative_package_and_submodule_imports() {
    let dir = make_temp_dir("python");
    let paths = write_tree(
        &dir,
        &[
            (
                "orchard/__init__.py",
                "from .arbor import Arbor\nfrom . import nursery\n\n__all__ = [\"Arbor\", \"nursery\"]\n",
            ),
            (
                "orchard/arbor.py",
                "class Arbor:\n    pass\n\n\ndef prune():\n    pass\n",
            ),
            ("orchard/nursery/__init__.py", "from .catalog import Catalog\n"),
            (
                "orchard/nursery/catalog.py",
                "LIMIT = 3\n\n\nclass Catalog:\n    pass\n",
            ),
            ("orchard/soil.pyi", "class Acidity: ...\n"),
            (
                "orchard/irrigation.py",
                "import os\nimport orchard.nursery.catalog\nfrom orchard.arbor import Arbor, prune\nfrom .nursery import Catalog\nfrom . import nursery\nfrom .soil import Acidity\n\n\ndef water():\n    pass\n",
            ),
            (
                "tools/report.py",
                "import json\nimport tally\nfrom orchard import Arbor\nfrom orchard.nursery.catalog import LIMIT as cap\nfrom orchard.compost import Heap\nfrom plots import beds\nfrom plots.beds import Bed\n",
            ),
            ("tools/tally.py", "def count():\n    pass\n"),
            ("plots/beds.py", "class Bed:\n    pass\n"),
        ],
    );

    let graph = graph_of(&dir, &paths);

    assert_eq!(
        imports_of(&graph, "orchard/irrigation.py"),
        vec![
            edge("orchard/arbor.py", &["Arbor", "prune"]),
            edge("orchard/nursery/__init__.py", &["*"]),
            edge("orchard/nursery/catalog.py", &["*", "Catalog"]),
            edge("orchard/soil.pyi", &["Acidity"]),
        ]
    );
    assert_eq!(
        imports_of(&graph, "tools/report.py"),
        vec![
            edge("orchard/arbor.py", &["Arbor"]),
            edge("orchard/nursery/catalog.py", &["LIMIT"]),
            edge("plots/beds.py", &["*", "Bed"]),
            edge("tools/tally.py", &["*"]),
        ]
    );
    assert_eq!(
        importers_of(&graph, "orchard/arbor.py"),
        vec![
            edge("orchard/irrigation.py", &["Arbor", "prune"]),
            edge("tools/report.py", &["Arbor"]),
        ]
    );
    assert_eq!(
        definitions_of(&graph, "Arbor"),
        vec![Definition {
            path: "orchard/arbor.py".to_owned(),
            line: 1,
        }]
    );
    assert_eq!(graph.unresolved, 1);
}

#[test]
fn python_imports_resolve_from_nested_source_roots_but_not_from_inside_packages() {
    let dir = make_temp_dir("python-roots");
    let paths = write_tree(
        &dir,
        &[
            ("services/planner/src/almanac/__init__.py", ""),
            ("services/planner/src/almanac/moon.py", "def phase():\n    pass\n"),
            (
                "services/planner/src/almanac/tide.py",
                "import redis\nfrom almanac.moon import phase\n\n\ndef level():\n    pass\n",
            ),
            ("services/planner/src/almanac/redis.py", "def connect():\n    pass\n"),
            (
                "services/planner/tests/test_tide.py",
                "from almanac.tide import level\nfrom ... import nowhere\n",
            ),
            ("services/ledger/almanac/moon.py", "def phase():\n    pass\n"),
            ("services/ledger/run.py", "from almanac.moon import phase\n"),
        ],
    );

    let graph = graph_of(&dir, &paths);

    assert_eq!(
        imports_of(&graph, "services/planner/src/almanac/tide.py"),
        vec![edge("services/planner/src/almanac/moon.py", &["phase"])]
    );
    assert_eq!(
        imports_of(&graph, "services/planner/tests/test_tide.py"),
        vec![edge("services/planner/src/almanac/tide.py", &["level"])]
    );
    assert_eq!(
        imports_of(&graph, "services/ledger/run.py"),
        vec![edge("services/ledger/almanac/moon.py", &["phase"])]
    );
    assert_eq!(graph.unresolved, 1);
}

#[test]
fn python_edge_cases_root_relative_partial_names_precedence_and_star_imports() {
    let dir = make_temp_dir("python-edges");
    let paths = write_tree(
        &dir,
        &[
            (
                "main.py",
                "from . import helpers\nfrom plots import beds, Missing\nfrom nursery import Hidden\n",
            ),
            ("helpers.py", "def assist():\n    pass\n"),
            ("plots/beds.py", "class Bed:\n    pass\n"),
            ("plots/rows.py", "from .. import helpers\nfrom .beds import *\n"),
            (
                "nursery/__init__.py",
                "from . import stock\nfrom .stock import Sapling as Young\n",
            ),
            (
                "nursery/stock.py",
                "class Hidden:\n    pass\n\n\nclass Sapling:\n    pass\n",
            ),
            ("orchard.py", "LEGACY = True\n"),
            ("orchard/__init__.py", "from .arbor import Arbor\n"),
            ("orchard/arbor.py", "import orchard\n\n\nclass Arbor:\n    pass\n"),
            ("survey.py", "from orchard import Arbor\nfrom nursery import *\n"),
        ],
    );

    let graph = graph_of(&dir, &paths);

    assert_eq!(
        imports_of(&graph, "main.py"),
        vec![
            edge("helpers.py", &["*"]),
            edge("nursery/__init__.py", &["Hidden"]),
            edge("plots/beds.py", &["*"]),
        ]
    );
    assert_eq!(
        imports_of(&graph, "plots/rows.py"),
        vec![edge("helpers.py", &["*"]), edge("plots/beds.py", &["*"])]
    );
    assert_eq!(
        imports_of(&graph, "survey.py"),
        vec![
            edge("nursery/__init__.py", &["*"]),
            edge("orchard/arbor.py", &["Arbor"])
        ]
    );
    assert_eq!(
        imports_of(&graph, "orchard/arbor.py"),
        vec![edge("orchard/__init__.py", &["*"])]
    );
    assert_eq!(
        importers_of(&graph, "nursery/stock.py"),
        vec![edge("nursery/__init__.py", &["*"])]
    );
    assert_eq!(graph.unresolved, 0);
}
