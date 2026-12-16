//! Ruby class, module, constant, and public method extractors plus require and constant-reference imports.
//!
//! Ruby under Zeitwerk autoloading has no import statements, so every constant reference is emitted
//! as a `const:<lexical nesting>|<reference>` import that the graph resolves against the constants
//! other files define. Classes, modules, and constants export fully qualified names
//! (`Billing::Invoice`) because that is how other files refer to them, while methods export bare.

use super::{ExportedSymbol, ImportStmt};
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Tree};

pub const CONST_PREFIX: &str = "const:";

fn text_of<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

fn compact_text(node: Node<'_>, source: &[u8]) -> String {
    text_of(node, source).chars().filter(|c| !c.is_whitespace()).collect()
}

fn qualify(nesting: &str, name: &str) -> String {
    match name.strip_prefix("::") {
        Some(absolute) => absolute.to_owned(),
        None if nesting.is_empty() => name.to_owned(),
        None => format!("{nesting}::{name}"),
    }
}

fn is_constant_path(text: &str) -> bool {
    let path = text.strip_prefix("::").unwrap_or(text);
    !path.is_empty()
        && path.split("::").all(|seg| {
            let mut chars = seg.chars();
            chars.next().is_some_and(|c| c.is_ascii_uppercase()) && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

fn string_literal_of(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let mut out = String::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "string_content" => out.push_str(text_of(child, source)),
            _ => return None,
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn symbol_name_of(node: Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "simple_symbol" => {
            let name = text_of(node, source).trim_start_matches(':');
            (!name.is_empty()).then(|| name.to_owned())
        }
        "string" => string_literal_of(node, source),
        _ => None,
    }
}

fn bare_call_of<'a>(node: Node<'a>, source: &'a [u8]) -> Option<(&'a str, Option<Node<'a>>)> {
    if node.kind() != "call" || node.child_by_field_name("receiver").is_some() {
        return None;
    }
    let method = node.child_by_field_name("method")?;
    if method.kind() != "identifier" {
        return None;
    }
    Some((text_of(method, source), node.child_by_field_name("arguments")))
}

fn method_name_of(node: Node<'_>, source: &[u8]) -> Option<ExportedSymbol> {
    let name_node = node.child_by_field_name("name")?;
    if !matches!(name_node.kind(), "identifier" | "constant") {
        return None;
    }
    let name = text_of(name_node, source);
    if name.is_empty() || name == "initialize" {
        return None;
    }
    Some(ExportedSymbol {
        name: name.to_owned(),
        line: line_of(name_node),
    })
}

fn is_pure_namespace(body: Node<'_>) -> bool {
    let mut cursor = body.walk();
    let mut definitions = 0;
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "comment" => {}
            "class" | "module" => definitions += 1,
            _ => return false,
        }
    }
    definitions > 0
}

fn collect_namespace(node: Node<'_>, source: &[u8], nesting: &str, out: &mut Vec<ExportedSymbol>) {
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let name = compact_text(name_node, source);
    if !is_constant_path(&name) {
        return;
    }
    let qualified = qualify(nesting, &name);
    let body = node.child_by_field_name("body");
    if !body.is_some_and(is_pure_namespace) {
        out.push(ExportedSymbol {
            name: qualified.clone(),
            line: line_of(name_node),
        });
    }
    if let Some(body) = body {
        collect_body(body, source, &qualified, out);
    }
}

fn collect_body(body: Node<'_>, source: &[u8], nesting: &str, out: &mut Vec<ExportedSymbol>) {
    let start = out.len();
    let mut own: Vec<bool> = Vec::new();
    let mut hidden: HashSet<String> = HashSet::new();
    let mut public = true;

    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        let before = out.len();
        let mut is_own = true;
        match child.kind() {
            "class" | "module" => {
                collect_namespace(child, source, nesting, out);
                is_own = false;
            }
            "singleton_class" => {
                if let Some(inner) = child.child_by_field_name("body") {
                    collect_body(inner, source, nesting, out);
                }
                is_own = false;
            }
            "method" => {
                if public && let Some(sym) = method_name_of(child, source) {
                    out.push(sym);
                }
            }
            "singleton_method" => {
                if let Some(sym) = method_name_of(child, source) {
                    out.push(sym);
                }
            }
            "assignment" => {
                if let Some(left) = child.child_by_field_name("left")
                    && left.kind() == "constant"
                {
                    out.push(ExportedSymbol {
                        name: qualify(nesting, text_of(left, source)),
                        line: line_of(left),
                    });
                }
            }
            "identifier" => match text_of(child, source) {
                "private" | "protected" => public = false,
                "public" => public = true,
                _ => {}
            },
            "call" => {
                if let Some((method, args)) = bare_call_of(child, source) {
                    collect_declaration(method, args, source, public, &mut hidden, out);
                }
            }
            _ => {}
        }
        own.extend(std::iter::repeat_n(is_own, out.len() - before));
    }

    if hidden.is_empty() {
        return;
    }
    let mut index = 0;
    out.retain(|sym| {
        if index < start {
            index += 1;
            return true;
        }
        let is_own = own[index - start];
        index += 1;
        let bare = sym.name.rsplit("::").next().unwrap_or(&sym.name);
        !(is_own && hidden.contains(bare))
    });
}

fn collect_declaration(
    method: &str,
    args: Option<Node<'_>>,
    source: &[u8],
    public: bool,
    hidden: &mut HashSet<String>,
    out: &mut Vec<ExportedSymbol>,
) {
    let Some(args) = args else {
        return;
    };
    let mut cursor = args.walk();
    let children: Vec<Node<'_>> = args.named_children(&mut cursor).collect();

    match method {
        "private" | "protected" | "private_class_method" | "private_constant" => {
            for arg in children {
                if let Some(name) = symbol_name_of(arg, source) {
                    hidden.insert(name);
                }
            }
        }
        "attr_accessor" | "attr_reader" | "attr_writer" => {
            if public {
                for arg in children {
                    if let Some(name) = symbol_name_of(arg, source) {
                        out.push(ExportedSymbol {
                            name,
                            line: line_of(arg),
                        });
                    }
                }
            }
        }
        "scope" => {
            if public
                && let Some(first) = children.first()
                && let Some(name) = symbol_name_of(*first, source)
            {
                out.push(ExportedSymbol {
                    name,
                    line: line_of(*first),
                });
            }
        }
        _ => {
            let exposed = public || method == "public";
            for arg in children {
                let sym = match arg.kind() {
                    "method" if exposed => method_name_of(arg, source),
                    "singleton_method" => method_name_of(arg, source),
                    _ => None,
                };
                if let Some(sym) = sym {
                    out.push(sym);
                }
            }
        }
    }
}

pub fn extract_exports(tree: &Tree, source: &[u8]) -> Vec<ExportedSymbol> {
    let mut out = Vec::new();
    collect_body(tree.root_node(), source, "", &mut out);
    out
}

struct Imports<'a> {
    source: &'a [u8],
    out: Vec<ImportStmt>,
    seen: HashMap<String, usize>,
}

impl Imports<'_> {
    fn record_constant(&mut self, node: Node<'_>, nesting: &str) {
        let reference = compact_text(node, self.source);
        if !is_constant_path(&reference) {
            return;
        }
        let called = node
            .parent()
            .filter(|parent| parent.kind() == "call")
            .filter(|parent| {
                parent
                    .child_by_field_name("receiver")
                    .is_some_and(|r| r.id() == node.id())
            })
            .and_then(|parent| parent.child_by_field_name("method"))
            .filter(|method| method.kind() == "identifier")
            .map(|method| text_of(method, self.source).to_owned());

        let specifier = format!("{CONST_PREFIX}{nesting}|{reference}");
        let slot = match self.seen.get(&specifier) {
            Some(&slot) => slot,
            None => {
                self.seen.insert(specifier.clone(), self.out.len());
                self.out.push(ImportStmt {
                    specifier,
                    names: Vec::new(),
                    reexport: false,
                    line: line_of(node),
                });
                self.out.len() - 1
            }
        };
        if let Some(name) = called
            && !self.out[slot].names.contains(&name)
        {
            self.out[slot].names.push(name);
        }
    }

    fn record_require(&mut self, method: &str, args: Option<Node<'_>>, line: usize) {
        let Some(spec) = args
            .and_then(|args| args.named_child(0))
            .and_then(|arg| string_literal_of(arg, self.source))
        else {
            return;
        };
        let specifier = if method == "require_relative" && !spec.starts_with('.') {
            format!("./{spec}")
        } else {
            spec
        };
        self.out.push(ImportStmt {
            specifier,
            names: vec!["*".to_string()],
            reexport: false,
            line,
        });
    }

    fn walk_children(&mut self, node: Node<'_>, nesting: &str, skip: Option<usize>) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if Some(child.id()) != skip {
                self.walk(child, nesting);
            }
        }
    }

    fn walk(&mut self, node: Node<'_>, nesting: &str) {
        match node.kind() {
            "class" | "module" => {
                let name_node = node.child_by_field_name("name");
                if let Some(superclass) = node.child_by_field_name("superclass") {
                    self.walk(superclass, nesting);
                }
                let name = name_node.map(|n| compact_text(n, self.source)).unwrap_or_default();
                let inner = if is_constant_path(&name) {
                    qualify(nesting, &name)
                } else {
                    nesting.to_owned()
                };
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body, &inner);
                }
            }
            "assignment" => {
                let left = node
                    .child_by_field_name("left")
                    .filter(|left| left.kind() == "constant");
                self.walk_children(node, nesting, left.map(|left| left.id()));
            }
            "call" => {
                if let Some((method, args)) = bare_call_of(node, self.source)
                    && matches!(method, "require" | "require_relative")
                {
                    self.record_require(method, args, line_of(node));
                    return;
                }
                self.walk_children(node, nesting, None);
            }
            "scope_resolution" => {
                if is_constant_path(&compact_text(node, self.source)) {
                    self.record_constant(node, nesting);
                } else {
                    self.walk_children(node, nesting, None);
                }
            }
            "constant" => self.record_constant(node, nesting),
            _ => self.walk_children(node, nesting, None),
        }
    }
}

pub fn extract_imports(tree: &Tree, source: &[u8]) -> Vec<ImportStmt> {
    let mut imports = Imports {
        source,
        out: Vec::new(),
        seen: HashMap::new(),
    };
    imports.walk(tree.root_node(), "");
    imports.out
}
