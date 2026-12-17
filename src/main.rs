//! CLI entry point for codefind, supporting BM25F search, import neighbourhoods, folder outlines, and header extraction.

use codefind::index::{self, CodeIndex};
use codefind::search::{HitKind, SearchOptions};
use codefind::{graph, headers, lines, search, text};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode};

// musl's malloc serialises parallel indexing (8x slower cold index than glibc), so musl builds
// swap in mimalloc, whose `override` feature also covers SQLite's and tree-sitter's C allocations.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const HELP: &str = "\
codefind <words...> [--in <path>] [--code | --docs] [--limit <n>] [--full] [--root <dir>] [--cache <path>]
codefind --near <file or symbol> [--tests] [--full] [--root <dir>] [--cache <path>]
codefind --tree <dir> [--full] [--root <dir>] [--cache <path>]
codefind --headers-json [--root <dir>] [--stdin-paths] [paths...]

Search: ranks tracked code files (by header comment, path, exported symbols and body) and
markdown docs (by headings and bold-led paragraphs). Files without a header fall back to
their exported symbols as a summary. A word that names an exported symbol also prints where
it is defined.

  --in <path>    only results under this path
  --root <dir>   search another git repo or folder
  --cache <path> SQLite index cache file (defaults to .cache/codefind.db when gitignored)
  --code         code only            --docs   docs only
  --limit <n>    results shown (10)   --full   whole headers and paragraphs

Near: a file's neighbourhood, or a symbol's (its defining file, then the files that use it):
what it imports and what imports it, followed through package indexes.

Tree: every file under a folder with its summary, in path order.";

struct Args {
    headers_json: bool,
    stdin_paths: bool,
    within: Option<String>,
    root: Option<PathBuf>,
    cache: Option<PathBuf>,
    limit: Option<String>,
    near: Option<String>,
    tree: Option<String>,
    code: bool,
    docs: bool,
    tests: bool,
    full: bool,
    help: bool,
    version: bool,
    positionals: Vec<String>,
}

fn parse_args<I>(iter: I) -> Result<Args, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = Args {
        headers_json: false,
        stdin_paths: false,
        within: None,
        root: None,
        cache: None,
        limit: None,
        near: None,
        tree: None,
        code: false,
        docs: false,
        tests: false,
        full: false,
        help: false,
        version: false,
        positionals: Vec::new(),
    };
    let mut iter = iter.into_iter();
    let mut rest_positional = false;

    while let Some(arg) = iter.next() {
        if rest_positional {
            args.positionals.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => rest_positional = true,
            "-h" | "--help" => args.help = true,
            "-V" | "--version" => args.version = true,
            "--headers-json" => args.headers_json = true,
            "--stdin-paths" => args.stdin_paths = true,
            "--code" => args.code = true,
            "--docs" => args.docs = true,
            "--tests" => args.tests = true,
            "--full" => args.full = true,
            "--in" => {
                let value = iter.next().ok_or_else(|| "missing value for --in".to_owned())?;
                args.within = Some(value);
            }
            "--root" => {
                let value = iter.next().ok_or_else(|| "missing value for --root".to_owned())?;
                args.root = Some(PathBuf::from(value));
            }
            "--cache" => {
                let value = iter.next().ok_or_else(|| "missing value for --cache".to_owned())?;
                args.cache = Some(PathBuf::from(value));
            }
            "--limit" => {
                let value = iter.next().ok_or_else(|| "missing value for --limit".to_owned())?;
                args.limit = Some(value);
            }
            "--near" => {
                let value = iter.next().ok_or_else(|| "missing value for --near".to_owned())?;
                args.near = Some(value);
            }
            "--tree" => {
                let value = iter.next().ok_or_else(|| "missing value for --tree".to_owned())?;
                args.tree = Some(value);
            }
            _ => {
                if let Some(value) = arg.strip_prefix("--in=") {
                    args.within = Some(value.to_owned());
                } else if let Some(value) = arg.strip_prefix("--root=") {
                    args.root = Some(PathBuf::from(value));
                } else if let Some(value) = arg.strip_prefix("--cache=") {
                    args.cache = Some(PathBuf::from(value));
                } else if let Some(value) = arg.strip_prefix("--limit=") {
                    args.limit = Some(value.to_owned());
                } else if let Some(value) = arg.strip_prefix("--near=") {
                    args.near = Some(value.to_owned());
                } else if let Some(value) = arg.strip_prefix("--tree=") {
                    args.tree = Some(value.to_owned());
                } else if arg.starts_with('-') {
                    return Err(format!("unknown option: {arg}"));
                } else {
                    args.positionals.push(arg);
                }
            }
        }
    }

    Ok(args)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn caller_cwd() -> io::Result<PathBuf> {
    if let Some(init_cwd) = env::var_os("INIT_CWD")
        && !init_cwd.is_empty()
    {
        return Ok(PathBuf::from(init_cwd));
    }
    env::current_dir()
}

fn resolve_root(caller: &Path, root_flag: Option<&Path>) -> PathBuf {
    if let Some(dir) = root_flag {
        return normalize_path(&caller.join(dir));
    }

    if env::var_os("GIT_DIR").is_none() && env::var_os("GIT_WORK_TREE").is_none() {
        let norm_caller = normalize_path(caller);
        for ancestor in norm_caller.ancestors() {
            if ancestor.join(".git").exists() {
                return ancestor.to_path_buf();
            }
        }
        return norm_caller;
    }

    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(caller)
        .output();

    if let Ok(out) = output
        && out.status.success()
    {
        let top = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !top.is_empty() {
            return normalize_path(Path::new(&top));
        }
    }

    normalize_path(caller)
}

fn resolve_cache(caller: &Path, root: &Path, cache_flag: Option<&Path>) -> PathBuf {
    if let Some(path) = cache_flag {
        return normalize_path(&caller.join(path));
    }
    index::default_cache_path(root)
}

fn path_to_slash(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn from_caller(root: &Path, caller: &Path, root_flag_set: bool, asked: &str) -> String {
    let base = if root_flag_set { root } else { caller };
    let target = normalize_path(&base.join(asked));
    let norm_root = normalize_path(root);

    if let Ok(rel) = target.strip_prefix(&norm_root) {
        return path_to_slash(rel);
    }

    if let (Ok(canon_root), Ok(canon_base)) = (fs::canonicalize(&norm_root), fs::canonicalize(base)) {
        let canon_target = normalize_path(&canon_base.join(asked));
        if let Ok(rel) = canon_target.strip_prefix(&canon_root) {
            return path_to_slash(rel);
        }
    }

    path_to_slash(&target)
}

fn git_ls_files(root: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .args(["ls-files"])
        .current_dir(root)
        .output()
        .map_err(|err| format!("failed to run git ls-files: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git ls-files failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

fn shown<'a>(header: &'a str, summary: &'a str, full: bool) -> &'a str {
    let primary = if full {
        header
    } else {
        headers::first_sentence_of(header)
    };
    if !primary.is_empty() {
        primary
    } else if !summary.is_empty() {
        summary
    } else {
        "(no header)"
    }
}

fn run_headers_json(root: &Path, stdin_paths: bool, positionals: Vec<String>) -> Result<ExitCode, String> {
    let paths = if stdin_paths || !positionals.is_empty() {
        let mut list = positionals;
        if stdin_paths {
            let mut input = String::new();
            io::stdin()
                .read_to_string(&mut input)
                .map_err(|err| format!("failed to read stdin: {err}"))?;
            for line in input.split('\n') {
                let line = line.strip_suffix('\r').unwrap_or(line);
                if !line.is_empty() {
                    list.push(line.to_owned());
                }
            }
        }
        list
    } else {
        git_ls_files(root)?
    };

    let records = headers::records_of(root, &paths);
    let json = serde_json::to_string(&records).map_err(|err| format!("failed to serialize headers: {err}"))?;
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    handle
        .write_all(json.as_bytes())
        .and_then(|()| handle.write_all(b"\n"))
        .map_err(|err| format!("failed to write stdout: {err}"))?;

    Ok(ExitCode::SUCCESS)
}

fn run_tree(
    index: &CodeIndex,
    root: &Path,
    caller: &Path,
    root_flag_set: bool,
    tree_arg: &str,
    full: bool,
) -> Result<ExitCode, String> {
    let entries: Vec<headers::Entry> = index
        .indexed_headers_of(None)
        .map_err(|err| format!("failed to read index headers: {err}"))?
        .into_iter()
        .map(|entry| headers::Entry {
            path: entry.path,
            header: if entry.header.is_empty() {
                entry.summary
            } else {
                entry.header
            },
        })
        .collect();
    let dir = from_caller(root, caller, root_flag_set, tree_arg);
    let files = lines::tree_of(&entries, &dir);

    let stdout = io::stdout();
    let mut handle = stdout.lock();
    if files.is_empty() {
        writeln!(handle, "No file with a summary under {tree_arg}.")
            .map_err(|err| format!("failed to write stdout: {err}"))?;
    } else {
        for entry in &files {
            writeln!(handle, "{}\n    {}", entry.path, shown(&entry.header, "", full))
                .map_err(|err| format!("failed to write stdout: {err}"))?;
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn write_edges<W: Write>(
    handle: &mut W,
    header_map: &HashMap<String, (String, String)>,
    title: &str,
    edges: &[graph::Edge],
    show_tests: bool,
) -> io::Result<()> {
    let mut code: Vec<&graph::Edge> = edges.iter().filter(|e| !text::is_test_path(&e.path)).collect();
    code.sort_by(|a, b| a.path.cmp(&b.path));
    let mut tests: Vec<&graph::Edge> = edges.iter().filter(|e| text::is_test_path(&e.path)).collect();
    tests.sort_by(|a, b| a.path.cmp(&b.path));

    if tests.is_empty() {
        writeln!(handle, "  {title} ({}):", code.len())?;
    } else {
        writeln!(handle, "  {title} ({}, and {} tests):", code.len(), tests.len())?;
    }

    for edge in code {
        let names = if edge.names.is_empty() || edge.names.iter().any(|n| n == "*") {
            String::new()
        } else {
            format!("  [{}]", edge.names.join(", "))
        };
        let (header, summary) = header_map
            .get(&edge.path)
            .map(|(h, s)| (h.as_str(), s.as_str()))
            .unwrap_or(("", ""));
        writeln!(
            handle,
            "    {}{names}\n        {}",
            edge.path,
            shown(header, summary, false)
        )?;
    }

    if show_tests {
        for edge in tests {
            writeln!(handle, "    {}  (test)", edge.path)?;
        }
    }

    Ok(())
}

fn write_neighbourhood<W: Write>(
    handle: &mut W,
    graph: &graph::Graph,
    header_map: &HashMap<String, (String, String)>,
    file: &str,
    symbol: Option<&str>,
    show_tests: bool,
    full: bool,
) -> io::Result<()> {
    let (header, summary) = header_map
        .get(file)
        .map(|(h, s)| (h.as_str(), s.as_str()))
        .unwrap_or(("", ""));
    writeln!(handle, "{file}\n    {}", shown(header, summary, full))?;

    let imports = graph::imports_of(graph, file);
    write_edges(handle, header_map, "imports", &imports, show_tests)?;

    let importers = graph::importers_of(graph, file);
    if let Some(sym) = symbol {
        let filtered: Vec<graph::Edge> = importers
            .into_iter()
            .filter(|edge| edge.names.iter().any(|n| graph::names_symbol(n, sym)))
            .collect();
        let title = format!("uses {sym}");
        write_edges(handle, header_map, &title, &filtered, show_tests)?;
    } else {
        write_edges(handle, header_map, "imported by", &importers, show_tests)?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_near(
    index: &CodeIndex,
    root: &Path,
    tracked: &[String],
    caller: &Path,
    root_flag_set: bool,
    asked: &str,
    show_tests: bool,
    full: bool,
) -> Result<ExitCode, String> {
    let graph = graph::graph_of(root, tracked);
    let header_map: HashMap<String, (String, String)> = index
        .indexed_headers_of(None)
        .map_err(|err| format!("failed to read index headers: {err}"))?
        .into_iter()
        .map(|entry| (entry.path, (entry.header, entry.summary)))
        .collect();
    let file = from_caller(root, caller, root_flag_set, asked);

    let stdout = io::stdout();
    let mut handle = stdout.lock();

    if graph.statements.contains_key(&file) {
        write_neighbourhood(&mut handle, &graph, &header_map, &file, None, show_tests, full)
            .map_err(|err| format!("failed to write stdout: {err}"))?;
        return Ok(ExitCode::SUCCESS);
    }

    let definitions = if text::is_symbol_name(asked) {
        graph::definitions_of(&graph, asked)
    } else {
        Vec::new()
    };

    if definitions.is_empty() {
        writeln!(handle, "No tracked code file or exported symbol named {asked}.")
            .map_err(|err| format!("failed to write stdout: {err}"))?;
        return Ok(ExitCode::SUCCESS);
    }

    for def in definitions {
        writeln!(handle, "{asked} is defined at {}:{}", def.path, def.line)
            .map_err(|err| format!("failed to write stdout: {err}"))?;
        write_neighbourhood(
            &mut handle,
            &graph,
            &header_map,
            &def.path,
            Some(asked),
            show_tests,
            full,
        )
        .map_err(|err| format!("failed to write stdout: {err}"))?;
    }

    Ok(ExitCode::SUCCESS)
}

fn run_search(
    index: &CodeIndex,
    root: &Path,
    caller: &Path,
    root_flag_set: bool,
    args: &Args,
) -> Result<ExitCode, String> {
    let within = match args.within.as_deref() {
        Some(path) if !path.is_empty() => from_caller(root, caller, root_flag_set, path),
        _ => String::new(),
    };
    let limit = args
        .limit
        .as_deref()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(10);

    let hits = search::search_index(
        index,
        &args.positionals,
        &SearchOptions {
            within: &within,
            code_only: args.code,
            docs_only: args.docs,
            limit: None,
        },
    )
    .map_err(|err| format!("search failed: {err}"))?;

    let stdout = io::stdout();
    let mut handle = stdout.lock();

    if !args.docs {
        for word in &args.positionals {
            if text::is_symbol_name(word) && word.bytes().any(|b| b.is_ascii_uppercase() || b == b'_') {
                let defs = index
                    .indexed_definitions_of(word)
                    .map_err(|err| format!("failed to look up symbol {word}: {err}"))?;
                for def in defs {
                    writeln!(handle, "{word} is defined at {}:{}", def.path, def.line)
                        .map_err(|err| format!("failed to write stdout: {err}"))?;
                }
            }
        }
    }

    if hits.is_empty() {
        writeln!(handle, "Nothing matches. Try other words, or grep the code.")
            .map_err(|err| format!("failed to write stdout: {err}"))?;
        return Ok(ExitCode::SUCCESS);
    }

    for hit in hits.iter().take(limit) {
        if hit.kind == HitKind::Doc {
            if args.full {
                writeln!(handle, "{}:{}\n    {}", hit.path, hit.line, hit.header)
                    .map_err(|err| format!("failed to write stdout: {err}"))?;
            } else {
                let mut chars = hit.header.chars();
                let paragraph: String = chars.by_ref().take(320).collect();
                let ellipsis = if chars.next().is_some() { "…" } else { "" };
                writeln!(handle, "{}:{}\n    {paragraph}{ellipsis}", hit.path, hit.line)
                    .map_err(|err| format!("failed to write stdout: {err}"))?;
            }
            continue;
        }

        writeln!(
            handle,
            "{}\n    {}",
            hit.path,
            shown(&hit.header, &hit.summary, args.full)
        )
        .map_err(|err| format!("failed to write stdout: {err}"))?;

        if let Ok(bytes) = fs::read(root.join(&hit.path)) {
            let file_text = String::from_utf8_lossy(&bytes);
            for m in lines::lines_of(&file_text, &args.positionals, 2) {
                writeln!(handle, "    {}: {}", m.line, m.text)
                    .map_err(|err| format!("failed to write stdout: {err}"))?;
            }
        }
    }

    if hits.len() > limit {
        writeln!(handle, "({} more, --limit to see them)", hits.len() - limit)
            .map_err(|err| format!("failed to write stdout: {err}"))?;
    }

    Ok(ExitCode::SUCCESS)
}

fn run() -> Result<ExitCode, String> {
    let args = parse_args(env::args().skip(1))?;

    if args.help {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }

    if args.version {
        println!("codefind {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }

    if !args.headers_json && args.tree.is_none() && args.near.is_none() && args.positionals.is_empty() {
        println!("{HELP}");
        return Ok(ExitCode::from(1));
    }

    let caller = caller_cwd().map_err(|err| format!("failed to read cwd: {err}"))?;
    let root_flag_set = args.root.is_some();
    let root = resolve_root(&caller, args.root.as_deref());

    if args.headers_json {
        return run_headers_json(&root, args.stdin_paths, args.positionals);
    }

    let (db_path, tracked) = if let Some(cache_flag) = args.cache.as_deref() {
        (resolve_cache(&caller, &root, Some(cache_flag)), git_ls_files(&root))
    } else {
        std::thread::scope(|scope| {
            let cache_handle = scope.spawn(|| resolve_cache(&caller, &root, None));
            let tracked = git_ls_files(&root);
            let db_path = cache_handle
                .join()
                .unwrap_or_else(|_| resolve_cache(&caller, &root, None));
            (db_path, tracked)
        })
    };
    let tracked = tracked?;
    let mut index = index::open_index(&db_path).map_err(|err| format!("failed to open index: {err}"))?;
    index
        .sync_index(&root, &tracked)
        .map_err(|err| format!("failed to sync index: {err}"))?;

    if let Some(tree_arg) = args.tree.as_deref() {
        return run_tree(&index, &root, &caller, root_flag_set, tree_arg, args.full);
    }

    if let Some(near_arg) = args.near.as_deref() {
        return run_near(
            &index,
            &root,
            &tracked,
            &caller,
            root_flag_set,
            near_arg,
            args.tests,
            args.full,
        );
    }

    run_search(&index, &root, &caller, root_flag_set, &args)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("codefind: {msg}");
            ExitCode::from(2)
        }
    }
}
