//! Import graph resolution across workspace packages, tsconfig path aliases, relative paths, Rust modules, Ruby constants, and Python modules.
//!
//! Follows named and wildcard re-exports up to a bounded depth with cycle protection so every edge
//! lands on the file that defines each imported symbol.

use crate::lang::{self, ExportedSymbol, ImportStmt};
use rayon::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

const MAX_REEXPORT_DEPTH: usize = 6;
const MAX_TSCONFIG_EXTENDS_DEPTH: usize = 5;

const TS_EXTENSIONS: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];
const TS_INDEX_FILES: &[&str] = &[
    "index.ts",
    "index.tsx",
    "index.mts",
    "index.cts",
    "index.js",
    "index.jsx",
    "index.mjs",
    "index.cjs",
];

const EXPORT_CONDITIONS: &[&str] = &["import", "default", "module", "node", "browser", "require", "types"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub target: String,
    pub names: Vec<String>,
    pub reexport: bool,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub path: String,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub path: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Graph {
    pub statements: BTreeMap<String, Vec<Statement>>,
    pub exported: BTreeMap<String, BTreeMap<String, usize>>,
    pub unresolved: usize,
}

#[derive(Debug, Clone)]
struct PackageWildcard {
    prefix: String,
    suffix: String,
    target: String,
    pkg_dir: String,
}

#[derive(Debug, Default)]
struct PackageMap {
    exact: HashMap<String, String>,
    wildcards: Vec<PackageWildcard>,
}

#[derive(Debug, Clone)]
struct PathRule {
    pattern: String,
    prefix: String,
    suffix: String,
    wildcard: bool,
    base_dir: String,
    targets: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct TsConfig {
    base_dir: Option<String>,
    rules: Vec<PathRule>,
}

enum FileKind {
    TsJs,
    Rust,
    Ruby,
    Python,
    Other,
}

fn file_kind(path: &str) -> FileKind {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("");
    if matches!(
        ext.to_ascii_lowercase().as_str(),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs"
    ) {
        FileKind::TsJs
    } else if ext.eq_ignore_ascii_case("rs") {
        FileKind::Rust
    } else if matches!(
        ext.to_ascii_lowercase().as_str(),
        "rb" | "rake" | "gemspec" | "ru" | "jbuilder"
    ) {
        FileKind::Ruby
    } else if ext.eq_ignore_ascii_case("py") || ext.eq_ignore_ascii_case("pyi") {
        FileKind::Python
    } else {
        FileKind::Other
    }
}

fn dirname_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

fn filename_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((_, name)) => name,
        None => path,
    }
}

fn join_slash(base: &str, suffix: &str) -> String {
    if base.is_empty() {
        suffix.to_owned()
    } else if suffix.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{suffix}")
    }
}

fn normalize_rel_path(base_dir: &str, rel: &str) -> Option<String> {
    if rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in base_dir.split(['/', '\\']) {
        if !segment.is_empty() && segment != "." {
            parts.push(segment);
        }
    }
    for segment in rel.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn strip_jsonc(input: &str) -> String {
    let mut without_comments = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_string {
            without_comments.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if ch == '"' {
            in_string = true;
            without_comments.push(ch);
            continue;
        }

        if ch == '/' {
            match chars.peek() {
                Some('/') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == '\n' {
                            without_comments.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '*' && chars.peek() == Some(&'/') {
                            chars.next();
                            break;
                        }
                        if next == '\n' {
                            without_comments.push('\n');
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }

        without_comments.push(ch);
    }

    let bytes = without_comments.as_bytes();
    let mut out = String::with_capacity(without_comments.len());
    let mut idx = 0;
    in_string = false;
    escaped = false;

    while idx < bytes.len() {
        let ch = without_comments[idx..].chars().next().unwrap();
        let step = ch.len_utf8();

        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            idx += step;
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push(ch);
            idx += step;
            continue;
        }

        if ch == ',' {
            let rest = without_comments[idx + step..].trim_start();
            if rest.starts_with('}') || rest.starts_with(']') {
                idx += step;
                continue;
            }
        }

        out.push(ch);
        idx += step;
    }

    out
}

fn resolve_export_condition(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(items) => items.iter().find_map(resolve_export_condition),
        Value::Object(map) => {
            for &key in EXPORT_CONDITIONS {
                if let Some(found) = map.get(key).and_then(resolve_export_condition) {
                    return Some(found);
                }
            }
            map.values().find_map(resolve_export_condition)
        }
        _ => None,
    }
}

fn packages_of(root: &Path, paths: &[String]) -> PackageMap {
    let mut packages = PackageMap::default();

    for path in paths
        .iter()
        .filter(|p| p.as_str() == "package.json" || p.ends_with("/package.json"))
    {
        let Ok(text) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(name) = fields.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let pkg_dir = dirname_of(path);

        if let Some(declared) = fields.get("exports") {
            match declared {
                Value::String(target) if !target.is_empty() => {
                    if let Some(norm) = normalize_rel_path(pkg_dir, target) {
                        packages.exact.insert(name.to_owned(), norm);
                    }
                }
                Value::Object(map) => {
                    let is_subpath_map = map.keys().any(|k| k.starts_with('.'));
                    if is_subpath_map {
                        for (subpath, val) in map {
                            let Some(target) = resolve_export_condition(val) else {
                                continue;
                            };
                            if let Some((sub_pre, sub_suf)) = subpath.split_once('*') {
                                let Some(rel_pre) = sub_pre.strip_prefix("./") else {
                                    continue;
                                };
                                packages.wildcards.push(PackageWildcard {
                                    prefix: format!("{name}/{rel_pre}"),
                                    suffix: sub_suf.to_owned(),
                                    target,
                                    pkg_dir: pkg_dir.to_owned(),
                                });
                            } else if subpath == "." {
                                if let Some(norm) = normalize_rel_path(pkg_dir, &target) {
                                    packages.exact.insert(name.to_owned(), norm);
                                }
                            } else if let Some(rest) = subpath.strip_prefix("./")
                                && let Some(norm) = normalize_rel_path(pkg_dir, &target)
                            {
                                packages.exact.insert(format!("{name}/{rest}"), norm);
                            }
                        }
                    } else if let Some(target) = resolve_export_condition(declared)
                        && let Some(norm) = normalize_rel_path(pkg_dir, &target)
                    {
                        packages.exact.insert(name.to_owned(), norm);
                    }
                }
                _ => {}
            }
            continue;
        }

        let main = fields
            .get("main")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| fields.get("module").and_then(Value::as_str).filter(|s| !s.is_empty()));
        if let Some(target) = main
            && let Some(norm) = normalize_rel_path(pkg_dir, target)
        {
            packages.exact.insert(name.to_owned(), norm);
        }
    }

    packages.wildcards.sort_by(|a, b| {
        let len_a = a.prefix.len() + a.suffix.len();
        let len_b = b.prefix.len() + b.suffix.len();
        len_b.cmp(&len_a).then_with(|| a.prefix.cmp(&b.prefix))
    });

    packages
}

fn load_tsconfig(root: &Path, rel_path: &str, depth: usize, visiting: &mut HashSet<String>) -> Option<TsConfig> {
    if depth > MAX_TSCONFIG_EXTENDS_DEPTH || !visiting.insert(rel_path.to_owned()) {
        return None;
    }

    let text = fs::read_to_string(root.join(rel_path)).ok()?;
    let cleaned = strip_jsonc(&text);
    let Value::Object(doc) = serde_json::from_str::<Value>(&cleaned).ok()? else {
        visiting.remove(rel_path);
        return None;
    };

    let config_dir = dirname_of(rel_path);
    let mut parent_base_dir: Option<String> = None;
    let mut parent_rules: Vec<PathRule> = Vec::new();

    let extends_list: Vec<&str> = match doc.get("extends") {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };

    for ext in extends_list {
        if !ext.starts_with('.') {
            continue;
        }
        let Some(norm) = normalize_rel_path(config_dir, ext) else {
            continue;
        };
        let candidates = [norm.clone(), format!("{norm}.json"), join_slash(&norm, "tsconfig.json")];
        let found = candidates.into_iter().find(|cand| root.join(cand).is_file());
        if let Some(parent_rel) = found
            && let Some(parent) = load_tsconfig(root, &parent_rel, depth + 1, visiting)
        {
            if parent.base_dir.is_some() {
                parent_base_dir = parent.base_dir;
            }
            for rule in parent.rules {
                if let Some(existing) = parent_rules.iter_mut().find(|r| r.pattern == rule.pattern) {
                    *existing = rule;
                } else {
                    parent_rules.push(rule);
                }
            }
        }
    }

    let mut own_base_dir: Option<String> = None;
    let mut own_rules: Vec<PathRule> = Vec::new();

    if let Some(Value::Object(opts)) = doc.get("compilerOptions") {
        if let Some(base_url) = opts.get("baseUrl").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            own_base_dir = normalize_rel_path(config_dir, base_url);
        }

        let paths_base_dir = own_base_dir
            .clone()
            .or_else(|| parent_base_dir.clone())
            .unwrap_or_else(|| config_dir.to_owned());

        if let Some(Value::Object(paths_obj)) = opts.get("paths") {
            for (pattern, val) in paths_obj {
                let Some(Value::Array(arr)) = Some(val) else {
                    continue;
                };
                let targets: Vec<String> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                if targets.is_empty() {
                    continue;
                }
                let (wildcard, prefix, suffix) = match pattern.split_once('*') {
                    Some((pre, suf)) => (true, pre.to_owned(), suf.to_owned()),
                    None => (false, pattern.clone(), String::new()),
                };
                own_rules.push(PathRule {
                    pattern: pattern.clone(),
                    prefix,
                    suffix,
                    wildcard,
                    base_dir: paths_base_dir.clone(),
                    targets,
                });
            }
        }
    }

    let mut merged = parent_rules;
    for rule in own_rules {
        if let Some(existing) = merged.iter_mut().find(|r| r.pattern == rule.pattern) {
            *existing = rule;
        } else {
            merged.push(rule);
        }
    }

    merged.sort_by(|a, b| {
        a.wildcard
            .cmp(&b.wildcard)
            .then_with(|| (b.prefix.len() + b.suffix.len()).cmp(&(a.prefix.len() + a.suffix.len())))
            .then_with(|| a.pattern.cmp(&b.pattern))
    });

    visiting.remove(rel_path);
    Some(TsConfig {
        base_dir: own_base_dir.or(parent_base_dir),
        rules: merged,
    })
}

fn tsconfigs_of(root: &Path, paths: &[String]) -> HashMap<String, TsConfig> {
    let mut configs = HashMap::new();
    for path in paths
        .iter()
        .filter(|p| p.as_str() == "tsconfig.json" || p.ends_with("/tsconfig.json"))
    {
        let mut visiting = HashSet::new();
        if let Some(cfg) = load_tsconfig(root, path, 0, &mut visiting)
            && (cfg.base_dir.is_some() || !cfg.rules.is_empty())
        {
            configs.insert(dirname_of(path).to_owned(), cfg);
        }
    }
    configs
}

fn resolve_ts_candidate(candidate: &str, tracked: &HashSet<&str>) -> Option<String> {
    if !candidate.is_empty() && tracked.contains(candidate) {
        return Some(candidate.to_owned());
    }

    if let Some(stem) = candidate.strip_suffix(".js") {
        for ext in [".ts", ".tsx", ".mts", ".cts", ".jsx"] {
            let probe = format!("{stem}{ext}");
            if tracked.contains(probe.as_str()) {
                return Some(probe);
            }
        }
        for index in TS_INDEX_FILES {
            let probe = join_slash(stem, index);
            if tracked.contains(probe.as_str()) {
                return Some(probe);
            }
        }
    } else if let Some(stem) = candidate.strip_suffix(".jsx") {
        for ext in [".tsx", ".ts", ".js"] {
            let probe = format!("{stem}{ext}");
            if tracked.contains(probe.as_str()) {
                return Some(probe);
            }
        }
    } else if let Some(stem) = candidate.strip_suffix(".mjs") {
        for ext in [".mts", ".ts"] {
            let probe = format!("{stem}{ext}");
            if tracked.contains(probe.as_str()) {
                return Some(probe);
            }
        }
    } else if let Some(stem) = candidate.strip_suffix(".cjs") {
        for ext in [".cts", ".ts"] {
            let probe = format!("{stem}{ext}");
            if tracked.contains(probe.as_str()) {
                return Some(probe);
            }
        }
    }

    if !candidate.is_empty() {
        for ext in TS_EXTENSIONS {
            let probe = format!("{candidate}{ext}");
            if tracked.contains(probe.as_str()) {
                return Some(probe);
            }
        }
    }

    for index in TS_INDEX_FILES {
        let probe = join_slash(candidate, index);
        if tracked.contains(probe.as_str()) {
            return Some(probe);
        }
    }

    None
}

enum TsResolve {
    Resolved(String),
    Unresolved,
    External,
}

fn resolve_via_tsconfig(
    specifier: &str,
    from: &str,
    tracked: &HashSet<&str>,
    tsconfigs: &HashMap<String, TsConfig>,
) -> TsResolve {
    if tsconfigs.is_empty() {
        return TsResolve::External;
    }

    let mut dir = dirname_of(from);
    let mut matched_named_rule = false;

    loop {
        if let Some(cfg) = tsconfigs.get(dir) {
            for rule in &cfg.rules {
                let captured = if rule.wildcard {
                    if specifier.starts_with(&rule.prefix)
                        && specifier.ends_with(&rule.suffix)
                        && specifier.len() >= rule.prefix.len() + rule.suffix.len()
                    {
                        Some(&specifier[rule.prefix.len()..specifier.len() - rule.suffix.len()])
                    } else {
                        None
                    }
                } else if specifier == rule.prefix {
                    Some("")
                } else {
                    None
                };

                if let Some(wildcard_val) = captured {
                    if !rule.wildcard || !rule.prefix.is_empty() || !rule.suffix.is_empty() {
                        matched_named_rule = true;
                    }
                    for target in &rule.targets {
                        let expanded = if rule.wildcard {
                            target.replacen('*', wildcard_val, 1)
                        } else {
                            target.clone()
                        };
                        if let Some(norm) = normalize_rel_path(&rule.base_dir, &expanded)
                            && let Some(found) = resolve_ts_candidate(&norm, tracked)
                        {
                            return TsResolve::Resolved(found);
                        }
                    }
                }
            }

            if let Some(base_dir) = &cfg.base_dir
                && let Some(norm) = normalize_rel_path(base_dir, specifier)
                && let Some(found) = resolve_ts_candidate(&norm, tracked)
            {
                return TsResolve::Resolved(found);
            }
        }

        if dir.is_empty() {
            break;
        }
        dir = dirname_of(dir);
    }

    if matched_named_rule {
        TsResolve::Unresolved
    } else {
        TsResolve::External
    }
}

fn resolve_ts_specifier(
    specifier: &str,
    from: &str,
    tracked: &HashSet<&str>,
    packages: &PackageMap,
    tsconfigs: &HashMap<String, TsConfig>,
) -> TsResolve {
    if specifier.starts_with('.') {
        let Some(norm) = normalize_rel_path(dirname_of(from), specifier) else {
            return TsResolve::Unresolved;
        };
        return match resolve_ts_candidate(&norm, tracked) {
            Some(found) => TsResolve::Resolved(found),
            None => TsResolve::Unresolved,
        };
    }

    if let Some(exact_target) = packages.exact.get(specifier) {
        return match resolve_ts_candidate(exact_target, tracked) {
            Some(found) => TsResolve::Resolved(found),
            None => TsResolve::Unresolved,
        };
    }

    for wildcard in &packages.wildcards {
        if specifier.starts_with(&wildcard.prefix)
            && specifier.ends_with(&wildcard.suffix)
            && specifier.len() >= wildcard.prefix.len() + wildcard.suffix.len()
        {
            let captured = &specifier[wildcard.prefix.len()..specifier.len() - wildcard.suffix.len()];
            let expanded = wildcard.target.replacen('*', captured, 1);
            if let Some(norm) = normalize_rel_path(&wildcard.pkg_dir, &expanded)
                && let Some(found) = resolve_ts_candidate(&norm, tracked)
            {
                return TsResolve::Resolved(found);
            }
            return TsResolve::Unresolved;
        }
    }

    resolve_via_tsconfig(specifier, from, tracked, tsconfigs)
}

fn rust_module_dir(from: &str) -> String {
    let dir = dirname_of(from);
    let file = filename_of(from);
    if matches!(file, "lib.rs" | "main.rs" | "mod.rs") {
        dir.to_owned()
    } else {
        let stem = file.strip_suffix(".rs").unwrap_or(file);
        join_slash(dir, stem)
    }
}

fn find_rust_module_file(base_dir: &str, name: &str, tracked: &HashSet<&str>) -> Option<String> {
    let direct = join_slash(base_dir, &format!("{name}.rs"));
    if tracked.contains(direct.as_str()) {
        return Some(direct);
    }
    let nested = join_slash(base_dir, &format!("{name}/mod.rs"));
    if tracked.contains(nested.as_str()) {
        return Some(nested);
    }
    None
}

fn find_rust_dir_file(dir: &str, tracked: &HashSet<&str>) -> Option<String> {
    let mod_rs = join_slash(dir, "mod.rs");
    if tracked.contains(mod_rs.as_str()) {
        return Some(mod_rs);
    }
    if !dir.is_empty() {
        let sibling_rs = format!("{dir}.rs");
        if tracked.contains(sibling_rs.as_str()) {
            return Some(sibling_rs);
        }
    }
    let lib_rs = join_slash(dir, "lib.rs");
    if tracked.contains(lib_rs.as_str()) {
        return Some(lib_rs);
    }
    let main_rs = join_slash(dir, "main.rs");
    if tracked.contains(main_rs.as_str()) {
        return Some(main_rs);
    }
    None
}

fn find_rust_crate_root(from: &str, tracked: &HashSet<&str>) -> Option<(String, String)> {
    let mut dir = dirname_of(from);
    loop {
        let lib_rs = join_slash(dir, "lib.rs");
        let main_rs = join_slash(dir, "main.rs");
        let has_lib = tracked.contains(lib_rs.as_str());
        let has_main = tracked.contains(main_rs.as_str());
        if has_lib || has_main {
            let root_file = if from == main_rs && has_main {
                main_rs
            } else if has_lib {
                lib_rs
            } else {
                main_rs
            };
            return Some((dir.to_owned(), root_file));
        }
        if dir.is_empty() {
            return None;
        }
        dir = dirname_of(dir);
    }
}

fn push_grouped_target(grouped: &mut Vec<(String, Vec<String>)>, target: String, name: String) {
    if let Some((_, names)) = grouped.iter_mut().find(|(t, _)| t == &target) {
        if !names.iter().any(|existing| existing == &name) {
            names.push(name);
        }
    } else {
        grouped.push((target, vec![name]));
    }
}

fn resolve_rust_segments(
    base_dir: &str,
    fallback_file: Option<&str>,
    segs: &[&str],
    names: &[String],
    tracked: &HashSet<&str>,
    exported: &BTreeMap<String, BTreeMap<String, usize>>,
) -> Vec<(String, Vec<String>)> {
    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();

    if segs.is_empty() {
        for name in names {
            if name != "*"
                && let Some(child) = find_rust_module_file(base_dir, name, tracked)
            {
                push_grouped_target(&mut grouped, child, name.clone());
            } else if let Some(file) = fallback_file {
                push_grouped_target(&mut grouped, file.to_owned(), name.clone());
            }
        }
        return grouped;
    }

    for k in (1..=segs.len()).rev() {
        let rel_path = segs[..k].join("/");
        let prefix = join_slash(base_dir, &rel_path);
        let direct = format!("{prefix}.rs");
        let nested = format!("{prefix}/mod.rs");
        let matched = if tracked.contains(direct.as_str()) {
            Some(direct)
        } else if tracked.contains(nested.as_str()) {
            Some(nested)
        } else {
            None
        };

        if let Some(target_file) = matched {
            if k == segs.len() {
                let target_mod_dir = rust_module_dir(&target_file);
                for name in names {
                    if name != "*"
                        && let Some(child) = find_rust_module_file(&target_mod_dir, name, tracked)
                    {
                        push_grouped_target(&mut grouped, child, name.clone());
                    } else {
                        push_grouped_target(&mut grouped, target_file.clone(), name.clone());
                    }
                }
            } else {
                for name in names {
                    push_grouped_target(&mut grouped, target_file.clone(), name.clone());
                }
            }
            return grouped;
        }
    }

    if let Some(file) = fallback_file
        && exported.get(file).is_some_and(|syms| syms.contains_key(segs[0]))
    {
        for name in names {
            push_grouped_target(&mut grouped, file.to_owned(), name.clone());
        }
    }

    grouped
}

fn resolve_rust_import(
    stmt: &ImportStmt,
    from: &str,
    tracked: &HashSet<&str>,
    exported: &BTreeMap<String, BTreeMap<String, usize>>,
) -> Option<Vec<(String, Vec<String>)>> {
    if let Some(mod_name) = stmt.specifier.strip_prefix("mod::") {
        let base_dir = rust_module_dir(from);
        if let Some(found) = find_rust_module_file(&base_dir, mod_name, tracked) {
            return Some(vec![(found, stmt.names.clone())]);
        }
        let parent_dir = dirname_of(from);
        let in_standalone_dir = parent_dir
            .split('/')
            .any(|seg| matches!(seg, "bin" | "tests" | "examples" | "benches"));
        if in_standalone_dir && let Some(found) = find_rust_module_file(parent_dir, mod_name, tracked) {
            return Some(vec![(found, stmt.names.clone())]);
        }
        return Some(Vec::new());
    }

    let segs: Vec<&str> = stmt.specifier.split("::").collect();
    match segs.first().copied() {
        Some("crate") => {
            let Some((crate_dir, root_file)) = find_rust_crate_root(from, tracked) else {
                return Some(Vec::new());
            };
            Some(resolve_rust_segments(
                &crate_dir,
                Some(&root_file),
                &segs[1..],
                &stmt.names,
                tracked,
                exported,
            ))
        }
        Some("super") => {
            let leading = segs.iter().take_while(|&&s| s == "super").count();
            let mut dir = rust_module_dir(from);
            for _ in 0..leading {
                if dir.is_empty() {
                    return Some(Vec::new());
                }
                dir = dirname_of(&dir).to_owned();
            }
            let fallback = find_rust_dir_file(&dir, tracked);
            Some(resolve_rust_segments(
                &dir,
                fallback.as_deref(),
                &segs[leading..],
                &stmt.names,
                tracked,
                exported,
            ))
        }
        Some("self") => {
            let dir = rust_module_dir(from);
            Some(resolve_rust_segments(
                &dir,
                Some(from),
                &segs[1..],
                &stmt.names,
                tracked,
                exported,
            ))
        }
        _ => None,
    }
}

const MAX_AMBIGUOUS_RUBY_DEFINITIONS: usize = 2;

#[derive(Default)]
struct RubyIndex<'a> {
    constants: HashMap<&'a str, Vec<&'a str>>,
    lib_files: HashMap<&'a str, &'a str>,
}

fn ruby_index_of<'a>(paths: &'a [String], exported: &'a BTreeMap<String, BTreeMap<String, usize>>) -> RubyIndex<'a> {
    let mut index = RubyIndex::default();
    for path in paths {
        if !matches!(file_kind(path), FileKind::Ruby) {
            continue;
        }
        let key = match path.rfind("/lib/") {
            Some(idx) => Some(&path[idx + 5..]),
            None => path.strip_prefix("lib/"),
        };
        if let Some(key) = key.and_then(|key| key.strip_suffix(".rb")) {
            index.lib_files.entry(key).or_insert(path.as_str());
        }
    }
    for (path, names) in exported {
        if !matches!(file_kind(path), FileKind::Ruby) {
            continue;
        }
        for name in names.keys() {
            if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                index.constants.entry(name.as_str()).or_default().push(path.as_str());
            }
        }
    }
    index
}

fn ruby_underscore(constant: &str) -> String {
    let chars: Vec<char> = constant.chars().collect();
    let mut out = String::with_capacity(constant.len() + 4);
    for (i, &ch) in chars.iter().enumerate() {
        if ch == ':' {
            if !out.ends_with('/') {
                out.push('/');
            }
            continue;
        }
        if ch.is_ascii_uppercase() {
            let prev = if i > 0 { chars[i - 1] } else { ':' };
            let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_lower) {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn ruby_definition_files<'a>(constant: &str, index: &RubyIndex<'a>) -> Vec<&'a str> {
    let Some(files) = index.constants.get(constant) else {
        return Vec::new();
    };
    if files.len() == 1 {
        return files.clone();
    }
    let conventional = format!("{}.rb", ruby_underscore(constant));
    let nested = format!("/{conventional}");
    let by_convention: Vec<&str> = files
        .iter()
        .copied()
        .filter(|path| *path == conventional || path.ends_with(&nested))
        .collect();
    if !by_convention.is_empty() {
        by_convention
    } else if files.len() <= MAX_AMBIGUOUS_RUBY_DEFINITIONS {
        files.clone()
    } else {
        Vec::new()
    }
}

fn resolve_ruby_constant(
    nesting: &str,
    reference: &str,
    called: &[String],
    from: &str,
    index: &RubyIndex<'_>,
    exported: &BTreeMap<String, BTreeMap<String, usize>>,
) -> Vec<(String, Vec<String>)> {
    let (absolute, reference) = match reference.strip_prefix("::") {
        Some(rest) => (true, rest),
        None => (false, reference),
    };
    let scopes: Vec<&str> = if absolute || nesting.is_empty() {
        Vec::new()
    } else {
        nesting.split("::").collect()
    };
    let segments: Vec<&str> = reference.split("::").collect();

    for kept in (1..=segments.len()).rev() {
        let tail = segments[..kept].join("::");
        for depth in (0..=scopes.len()).rev() {
            let candidate = if depth == 0 {
                tail.clone()
            } else {
                format!("{}::{tail}", scopes[..depth].join("::"))
            };
            let files = ruby_definition_files(&candidate, index);
            if files.is_empty() {
                continue;
            }
            return files
                .into_iter()
                .filter(|path| *path != from)
                .map(|path| {
                    let mut names = vec![candidate.clone()];
                    if let Some(symbols) = exported.get(path) {
                        let mut outer = candidate.as_str();
                        while let Some((scope, _)) = outer.rsplit_once("::") {
                            if symbols.contains_key(scope) {
                                names.push(scope.to_owned());
                            }
                            outer = scope;
                        }
                        if kept == segments.len() {
                            for name in called {
                                if symbols.contains_key(name) && !names.contains(name) {
                                    names.push(name.clone());
                                }
                            }
                        }
                    }
                    (path.to_owned(), names)
                })
                .collect();
        }
    }
    Vec::new()
}

fn resolve_ruby_import(
    stmt: &ImportStmt,
    from: &str,
    tracked: &HashSet<&str>,
    index: &RubyIndex<'_>,
    exported: &BTreeMap<String, BTreeMap<String, usize>>,
) -> Vec<(String, Vec<String>)> {
    if let Some(rest) = stmt.specifier.strip_prefix(lang::ruby::CONST_PREFIX) {
        let (nesting, reference) = rest.split_once('|').unwrap_or(("", rest));
        return resolve_ruby_constant(nesting, reference, &stmt.names, from, index, exported);
    }

    let target = if stmt.specifier.starts_with('.') {
        normalize_rel_path(dirname_of(from), &stmt.specifier).and_then(|path| {
            let with_ext = format!("{path}.rb");
            if tracked.contains(with_ext.as_str()) {
                Some(with_ext)
            } else {
                tracked.contains(path.as_str()).then_some(path)
            }
        })
    } else {
        let key = stmt.specifier.strip_suffix(".rb").unwrap_or(&stmt.specifier);
        index.lib_files.get(key).map(|path| (*path).to_owned())
    };

    match target {
        Some(path) if path != from => vec![(path, stmt.names.clone())],
        _ => Vec::new(),
    }
}

const PYTHON_MODULE_SUFFIXES: &[&str] = &["/__init__.py", ".py", "/__init__.pyi", ".pyi"];

enum PythonResolve {
    Resolved(Vec<(String, Vec<String>)>),
    Unresolved,
    External,
}

fn python_dirs_of(paths: &[String]) -> HashSet<&str> {
    let mut dirs = HashSet::new();
    for path in paths {
        if !matches!(file_kind(path), FileKind::Python) {
            continue;
        }
        let mut dir = dirname_of(path);
        while !dir.is_empty() && dirs.insert(dir) {
            dir = dirname_of(dir);
        }
    }
    dirs
}

fn python_module_file(dir: &str, segments: &[&str], tracked: &HashSet<&str>) -> Option<String> {
    let stem = join_slash(dir, &segments.join("/"));
    PYTHON_MODULE_SUFFIXES
        .iter()
        .map(|suffix| format!("{stem}{suffix}"))
        .find(|candidate| tracked.contains(candidate.as_str()))
}

fn is_python_package(dir: &str, tracked: &HashSet<&str>) -> bool {
    !dir.is_empty() && python_module_file(dir, &[], tracked).is_some_and(|file| file.contains("/__init__."))
}

fn python_source_roots(from: &str, tracked: &HashSet<&str>) -> Vec<String> {
    let mut ancestors = vec![""];
    let dir = dirname_of(from);
    for (idx, _) in dir.match_indices('/') {
        ancestors.push(&dir[..idx]);
    }
    if !dir.is_empty() {
        ancestors.push(dir);
    }

    let mut roots = Vec::new();
    for ancestor in ancestors {
        if is_python_package(ancestor, tracked) {
            continue;
        }
        roots.push(ancestor.to_owned());
        roots.push(join_slash(ancestor, "src"));
    }
    roots
}

fn resolve_python_names(
    dir: &str,
    segments: &[&str],
    names: &[String],
    tracked: &HashSet<&str>,
    python_dirs: &HashSet<&str>,
) -> Option<Vec<(String, Vec<String>)>> {
    let module = python_module_file(dir, segments, tracked);
    let package_dir = join_slash(dir, &segments.join("/"));
    if module.is_none() && !package_dir.is_empty() && !python_dirs.contains(package_dir.as_str()) {
        return None;
    }

    let mut resolved = Vec::new();
    let mut from_module = Vec::new();
    let mut missing = false;
    for name in names {
        if name == "*" {
            from_module.push(name.clone());
        } else if let Some(submodule) = python_module_file(&package_dir, &[name.as_str()], tracked) {
            resolved.push((submodule, vec!["*".to_owned()]));
        } else if module.is_some() {
            from_module.push(name.clone());
        } else {
            missing = true;
        }
    }
    if let Some(module) = module
        && !from_module.is_empty()
    {
        resolved.push((module, from_module));
    }
    if missing && resolved.is_empty() {
        return None;
    }
    Some(resolved)
}

fn resolve_python_import(
    stmt: &ImportStmt,
    from: &str,
    tracked: &HashSet<&str>,
    python_dirs: &HashSet<&str>,
) -> PythonResolve {
    let dots = stmt.specifier.bytes().take_while(|&b| b == b'.').count();
    let segments: Vec<&str> = stmt.specifier[dots..].split('.').filter(|s| !s.is_empty()).collect();

    if dots > 0 {
        let mut dir = dirname_of(from);
        for _ in 1..dots {
            if dir.is_empty() {
                return PythonResolve::Unresolved;
            }
            dir = dirname_of(dir);
        }
        return match resolve_python_names(dir, &segments, &stmt.names, tracked, python_dirs) {
            Some(resolved) => PythonResolve::Resolved(resolved),
            None => PythonResolve::Unresolved,
        };
    }

    let Some(&top) = segments.first() else {
        return PythonResolve::External;
    };
    let mut known = false;
    for root in python_source_roots(from, tracked) {
        if python_module_file(&root, &[top], tracked).is_none()
            && !python_dirs.contains(join_slash(&root, top).as_str())
        {
            continue;
        }
        known = true;
        if let Some(resolved) = resolve_python_names(&root, &segments, &stmt.names, tracked, python_dirs) {
            return PythonResolve::Resolved(resolved);
        }
    }
    if known {
        PythonResolve::Unresolved
    } else {
        PythonResolve::External
    }
}

struct ParsedFile {
    path: String,
    exports: Vec<ExportedSymbol>,
    imports: Vec<ImportStmt>,
}

pub fn graph_of(root: &Path, paths: &[String]) -> Graph {
    let tracked: HashSet<&str> = paths.iter().map(String::as_str).collect();
    let packages = packages_of(root, paths);
    let tsconfigs = tsconfigs_of(root, paths);

    let mut parsed: Vec<ParsedFile> = paths
        .par_iter()
        .filter(|path| lang::spec_for_path(path).is_some())
        .filter_map(|path| {
            let full = root.join(path);
            let text = fs::read_to_string(&full).ok()?;
            let exports = lang::extract_exports(path, &text);
            let imports = lang::extract_imports(path, &text);
            Some(ParsedFile {
                path: path.clone(),
                exports,
                imports,
            })
        })
        .collect();

    parsed.sort_by(|a, b| a.path.cmp(&b.path));

    let mut graph = Graph::default();

    for file in &parsed {
        let mut sym_map = BTreeMap::new();
        for sym in &file.exports {
            sym_map.entry(sym.name.clone()).or_insert(sym.line);
        }
        graph.exported.insert(file.path.clone(), sym_map);
    }

    let exported = graph.exported.clone();
    let ruby_index = ruby_index_of(paths, &exported);
    let python_dirs = python_dirs_of(paths);

    for file in parsed {
        let mut statements = Vec::new();
        let kind = file_kind(&file.path);

        for stmt in &file.imports {
            match kind {
                FileKind::TsJs => {
                    match resolve_ts_specifier(&stmt.specifier, &file.path, &tracked, &packages, &tsconfigs) {
                        TsResolve::Resolved(target) => {
                            statements.push(Statement {
                                target,
                                names: stmt.names.clone(),
                                reexport: stmt.reexport,
                                line: stmt.line,
                            });
                        }
                        TsResolve::Unresolved => {
                            graph.unresolved += 1;
                        }
                        TsResolve::External => {}
                    }
                }
                FileKind::Rust => {
                    if let Some(resolved_list) = resolve_rust_import(stmt, &file.path, &tracked, &graph.exported) {
                        if resolved_list.is_empty() {
                            graph.unresolved += 1;
                        } else {
                            for (target, names) in resolved_list {
                                statements.push(Statement {
                                    target,
                                    names,
                                    reexport: stmt.reexport,
                                    line: stmt.line,
                                });
                            }
                        }
                    }
                }
                FileKind::Ruby => {
                    for (target, names) in resolve_ruby_import(stmt, &file.path, &tracked, &ruby_index, &exported) {
                        statements.push(Statement {
                            target,
                            names,
                            reexport: false,
                            line: stmt.line,
                        });
                    }
                }
                FileKind::Python => match resolve_python_import(stmt, &file.path, &tracked, &python_dirs) {
                    PythonResolve::Resolved(resolved) => {
                        let in_init = filename_of(&file.path).starts_with("__init__.");
                        let star_import = stmt.names.iter().any(|name| name == "*");
                        for (target, names) in resolved {
                            if target == file.path {
                                continue;
                            }
                            let submodule = !star_import && names.iter().any(|name| name == "*");
                            let reexport = in_init && !submodule;
                            if reexport && let Some(own) = graph.exported.get_mut(&file.path) {
                                own.retain(|name, _| !names.contains(name));
                            }
                            statements.push(Statement {
                                target,
                                names,
                                reexport,
                                line: stmt.line,
                            });
                        }
                    }
                    PythonResolve::Unresolved => {
                        graph.unresolved += 1;
                    }
                    PythonResolve::External => {}
                },
                FileKind::Other => {}
            }
        }

        graph.statements.insert(file.path, statements);
    }

    graph
}

fn defining_of_inner<'a>(
    graph: &'a Graph,
    file: &'a str,
    name: &str,
    depth: usize,
    visiting: &mut HashSet<&'a str>,
) -> &'a str {
    if depth > MAX_REEXPORT_DEPTH || graph.exported.get(file).is_some_and(|names| names.contains_key(name)) {
        return file;
    }

    if !visiting.insert(file) {
        return file;
    }

    let result = if let Some(statements) = graph.statements.get(file) {
        if let Some(named) = statements
            .iter()
            .find(|s| s.reexport && s.names.iter().any(|n| n == name))
        {
            defining_of_inner(graph, &named.target, name, depth + 1, visiting)
        } else {
            let mut found_target = None;
            for star in statements
                .iter()
                .filter(|s| s.reexport && s.names.iter().any(|n| n == "*"))
            {
                if visiting.contains(star.target.as_str()) {
                    continue;
                }
                let found = defining_of_inner(graph, &star.target, name, depth + 1, visiting);
                if found != star.target.as_str()
                    || graph
                        .exported
                        .get(&star.target)
                        .is_some_and(|names| names.contains_key(name))
                {
                    found_target = Some(found);
                    break;
                }
            }
            found_target.unwrap_or(file)
        }
    } else {
        file
    };

    visiting.remove(file);
    result
}

pub fn defining_of<'a>(graph: &'a Graph, file: &'a str, name: &str) -> &'a str {
    let mut visiting = HashSet::new();
    defining_of_inner(graph, file, name, 0, &mut visiting)
}

fn add_edge_name(edges: &mut BTreeMap<String, Vec<String>>, path: &str, name: &str) {
    let names = edges.entry(path.to_owned()).or_default();
    if !names.iter().any(|existing| existing == name) {
        names.push(name.to_owned());
    }
}

pub fn imports_of(graph: &Graph, file: &str) -> Vec<Edge> {
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();

    if let Some(statements) = graph.statements.get(file) {
        for statement in statements {
            for name in &statement.names {
                let path = if name == "*" {
                    statement.target.as_str()
                } else {
                    defining_of(graph, &statement.target, name)
                };
                if path == file {
                    continue;
                }
                add_edge_name(&mut edges, path, name);
            }
        }
    }

    edges.into_iter().map(|(path, names)| Edge { path, names }).collect()
}

pub fn importers_of(graph: &Graph, file: &str) -> Vec<Edge> {
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (path, statements) in &graph.statements {
        if path == file {
            continue;
        }
        for statement in statements {
            if statement.reexport {
                continue;
            }
            for name in &statement.names {
                let defining = if name == "*" {
                    statement.target.as_str()
                } else {
                    defining_of(graph, &statement.target, name)
                };
                if defining != file {
                    continue;
                }
                add_edge_name(&mut edges, path, name);
            }
        }
    }

    edges.into_iter().map(|(path, names)| Edge { path, names }).collect()
}

pub fn names_symbol(exported: &str, asked: &str) -> bool {
    exported == asked || exported.strip_suffix(asked).is_some_and(|scope| scope.ends_with("::"))
}

pub fn definitions_of(graph: &Graph, name: &str) -> Vec<Definition> {
    let mut found = Vec::new();
    for (path, names) in &graph.exported {
        for (exported, &line) in names {
            if names_symbol(exported, name) {
                found.push(Definition {
                    path: path.clone(),
                    line,
                });
            }
        }
    }
    found
}
