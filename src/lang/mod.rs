//! Language registry mapping source file extensions to tree-sitter grammars and symbol or import extractors.

use std::collections::HashSet;
use std::path::Path;
use tree_sitter::{Language, Parser, Tree};

mod go;
mod python;
pub mod ruby;
mod rust;
mod swift;
mod ts;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedSymbol {
    pub name: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportStmt {
    pub specifier: String,
    pub names: Vec<String>,
    pub reexport: bool,
    pub line: usize,
}

pub type ExportExtractor = fn(&Tree, &[u8]) -> Vec<ExportedSymbol>;
pub type ImportExtractor = fn(&Tree, &[u8]) -> Vec<ImportStmt>;

pub struct LanguageSpec {
    pub extensions: &'static [&'static str],
    pub language: fn() -> Language,
    pub extract_exports: ExportExtractor,
    pub extract_imports: ImportExtractor,
}

fn ts_language() -> Language {
    tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
}

fn tsx_language() -> Language {
    tree_sitter_typescript::LANGUAGE_TSX.into()
}

fn js_language() -> Language {
    tree_sitter_javascript::LANGUAGE.into()
}

fn rust_language() -> Language {
    tree_sitter_rust::LANGUAGE.into()
}

fn python_language() -> Language {
    tree_sitter_python::LANGUAGE.into()
}

fn ruby_language() -> Language {
    tree_sitter_ruby::LANGUAGE.into()
}

fn go_language() -> Language {
    tree_sitter_go::LANGUAGE.into()
}

fn swift_language() -> Language {
    tree_sitter_swift::LANGUAGE.into()
}

const SPECS: &[LanguageSpec] = &[
    LanguageSpec {
        extensions: &["ts", "mts", "cts"],
        language: ts_language,
        extract_exports: ts::extract_exports,
        extract_imports: ts::extract_imports,
    },
    LanguageSpec {
        extensions: &["tsx"],
        language: tsx_language,
        extract_exports: ts::extract_exports,
        extract_imports: ts::extract_imports,
    },
    LanguageSpec {
        extensions: &["js", "mjs", "cjs", "jsx"],
        language: js_language,
        extract_exports: ts::extract_exports,
        extract_imports: ts::extract_imports,
    },
    LanguageSpec {
        extensions: &["rs"],
        language: rust_language,
        extract_exports: rust::extract_exports,
        extract_imports: rust::extract_imports,
    },
    LanguageSpec {
        extensions: &["py", "pyi"],
        language: python_language,
        extract_exports: python::extract_exports,
        extract_imports: python::extract_imports,
    },
    LanguageSpec {
        extensions: &["rb", "rake", "gemspec", "ru", "jbuilder"],
        language: ruby_language,
        extract_exports: ruby::extract_exports,
        extract_imports: ruby::extract_imports,
    },
    LanguageSpec {
        extensions: &["go"],
        language: go_language,
        extract_exports: go::extract_exports,
        extract_imports: go::extract_imports,
    },
    LanguageSpec {
        extensions: &["swift"],
        language: swift_language,
        extract_exports: swift::extract_exports,
        extract_imports: swift::extract_imports,
    },
];

pub fn spec_for_path(path: &str) -> Option<&'static LanguageSpec> {
    let ext = Path::new(path).extension()?.to_str()?;
    SPECS.iter().find(|spec| {
        spec.extensions
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
    })
}

fn parse_with(spec: &LanguageSpec, source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&(spec.language)()).ok()?;
    parser.parse(source, None)
}

pub fn extract_exports(path: &str, source: &str) -> Vec<ExportedSymbol> {
    let Some(spec) = spec_for_path(path) else {
        return Vec::new();
    };
    let Some(tree) = parse_with(spec, source) else {
        return Vec::new();
    };
    let raw = (spec.extract_exports)(&tree, source.as_bytes());
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(raw.len());
    for sym in raw {
        if !sym.name.is_empty() && seen.insert(sym.name.clone()) {
            result.push(sym);
        }
    }
    result
}

pub fn extract_imports(path: &str, source: &str) -> Vec<ImportStmt> {
    let Some(spec) = spec_for_path(path) else {
        return Vec::new();
    };
    let Some(tree) = parse_with(spec, source) else {
        return Vec::new();
    };
    (spec.extract_imports)(&tree, source.as_bytes())
}
