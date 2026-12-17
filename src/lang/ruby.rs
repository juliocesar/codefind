//! Ruby class, module, constant, and public method extractors plus require and constant-reference imports.
//!
//! Ruby under Zeitwerk autoloading has no import statements, so every constant reference is emitted
//! as a `const:<lexical nesting>|<reference>` import that the graph resolves against the constants
//! other files define. Classes, modules, and constants export fully qualified names
//! (`Courier::Parcel`) because that is how other files refer to them, while methods export bare.

use super::{ExportedSymbol, ImportStmt};
use std::collections::HashMap;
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

fn is_pure_namespace(node: Node<'_>) -> bool {
    if node.child_by_field_name("superclass").is_some() {
        return false;
    }
    let Some(body) = node.child_by_field_name("body") else {
        return false;
    };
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Instance,
    Singleton,
    Constant,
}

enum Item {
    Symbol {
        symbol: ExportedSymbol,
        kind: Kind,
        visible: bool,
    },
    Namespace {
        name: String,
        symbols: Vec<ExportedSymbol>,
        visible: bool,
    },
}

struct Body<'a> {
    source: &'a [u8],
    nesting: &'a str,
    items: Vec<Item>,
    public: bool,
}

impl Body<'_> {
    fn push(&mut self, symbol: Option<ExportedSymbol>, kind: Kind, visible: bool) {
        if let Some(symbol) = symbol {
            self.items.push(Item::Symbol { symbol, kind, visible });
        }
    }

    fn set_visibility(&mut self, target: Kind, name: &str, shown: bool) {
        for item in &mut self.items {
            match item {
                Item::Symbol { symbol, kind, visible } if *kind == target => {
                    if symbol.name.rsplit("::").next() == Some(name) {
                        *visible = shown;
                    }
                }
                Item::Namespace {
                    name: namespace,
                    visible,
                    ..
                } if target == Kind::Constant && namespace == name => *visible = shown,
                _ => {}
            }
        }
    }

    fn collect(&mut self, body: Node<'_>) {
        let mut cursor = body.walk();
        for child in body.named_children(&mut cursor) {
            match child.kind() {
                "class" | "module" => {
                    if let Some((name, symbols)) = collect_namespace(child, self.source, self.nesting) {
                        self.items.push(Item::Namespace {
                            name,
                            symbols,
                            visible: true,
                        });
                    }
                }
                "singleton_class" => {
                    if let Some(inner) = child.child_by_field_name("body") {
                        for symbol in collect_body(inner, self.source, self.nesting) {
                            self.push(Some(symbol), Kind::Singleton, true);
                        }
                    }
                }
                "method" => self.push(method_name_of(child, self.source), Kind::Instance, self.public),
                "singleton_method" => self.push(method_name_of(child, self.source), Kind::Singleton, true),
                "assignment" | "operator_assignment" => {
                    if let Some(left) = child.child_by_field_name("left")
                        && left.kind() == "constant"
                    {
                        let symbol = ExportedSymbol {
                            name: qualify(self.nesting, text_of(left, self.source)),
                            line: line_of(left),
                        };
                        self.push(Some(symbol), Kind::Constant, true);
                    }
                }
                "identifier" => match text_of(child, self.source) {
                    "private" | "protected" => self.public = false,
                    "public" => self.public = true,
                    _ => {}
                },
                "call" => {
                    if let Some((method, args)) = bare_call_of(child, self.source) {
                        self.declare(method, args, child.child_by_field_name("block"));
                    }
                }
                _ => {}
            }
        }
    }

    fn declare(&mut self, method: &str, args: Option<Node<'_>>, block: Option<Node<'_>>) {
        let children: Vec<Node<'_>> = match args {
            Some(args) => {
                let mut cursor = args.walk();
                args.named_children(&mut cursor).collect()
            }
            None => Vec::new(),
        };

        let visibility = match method {
            "private" | "protected" => Some((Kind::Instance, false)),
            "public" => Some((Kind::Instance, true)),
            "private_class_method" => Some((Kind::Singleton, false)),
            "public_class_method" => Some((Kind::Singleton, true)),
            "private_constant" => Some((Kind::Constant, false)),
            _ => None,
        };

        if let Some((kind, shown)) = visibility {
            for arg in children {
                match arg.kind() {
                    "method" if kind == Kind::Instance => {
                        self.push(method_name_of(arg, self.source), Kind::Instance, shown);
                    }
                    "singleton_method" => {
                        let visible = kind != Kind::Singleton || shown;
                        self.push(method_name_of(arg, self.source), Kind::Singleton, visible);
                    }
                    _ => {
                        if let Some(name) = symbol_name_of(arg, self.source) {
                            self.set_visibility(kind, &name, shown);
                        }
                    }
                }
            }
            return;
        }

        match method {
            "attr_accessor" | "attr_reader" | "attr_writer" => {
                for arg in children {
                    let symbol = symbol_name_of(arg, self.source).map(|name| ExportedSymbol {
                        name,
                        line: line_of(arg),
                    });
                    self.push(symbol, Kind::Instance, self.public);
                }
            }
            "scope" => {
                if let Some(first) = children.first() {
                    let symbol = symbol_name_of(*first, self.source).map(|name| ExportedSymbol {
                        name,
                        line: line_of(*first),
                    });
                    self.push(symbol, Kind::Singleton, true);
                }
            }
            "class_methods" | "included" | "prepended" => {
                let kind = if method == "class_methods" {
                    Kind::Singleton
                } else {
                    Kind::Instance
                };
                if let Some(inner) = block.and_then(|block| block.child_by_field_name("body")) {
                    for symbol in collect_body(inner, self.source, self.nesting) {
                        self.push(Some(symbol), kind, true);
                    }
                }
            }
            _ => {
                for arg in children {
                    match arg.kind() {
                        "method" => self.push(method_name_of(arg, self.source), Kind::Instance, self.public),
                        "singleton_method" => self.push(method_name_of(arg, self.source), Kind::Singleton, true),
                        _ => {}
                    }
                }
            }
        }
    }
}

fn collect_namespace(node: Node<'_>, source: &[u8], nesting: &str) -> Option<(String, Vec<ExportedSymbol>)> {
    let name_node = node.child_by_field_name("name")?;
    let name = compact_text(name_node, source);
    if !is_constant_path(&name) {
        return None;
    }
    let qualified = qualify(nesting, &name);
    let mut symbols = Vec::new();
    if !is_pure_namespace(node) {
        symbols.push(ExportedSymbol {
            name: qualified.clone(),
            line: line_of(name_node),
        });
    }
    if let Some(body) = node.child_by_field_name("body") {
        symbols.extend(collect_body(body, source, &qualified));
    }
    let bare = qualified.rsplit("::").next().unwrap_or(&qualified).to_owned();
    Some((bare, symbols))
}

fn collect_body(body: Node<'_>, source: &[u8], nesting: &str) -> Vec<ExportedSymbol> {
    let mut scope = Body {
        source,
        nesting,
        items: Vec::new(),
        public: true,
    };
    scope.collect(body);

    let mut out = Vec::new();
    for item in scope.items {
        match item {
            Item::Symbol {
                symbol, visible: true, ..
            } => out.push(symbol),
            Item::Namespace {
                symbols, visible: true, ..
            } => out.extend(symbols),
            _ => {}
        }
    }
    out
}

pub fn extract_exports(tree: &Tree, source: &[u8]) -> Vec<ExportedSymbol> {
    collect_body(tree.root_node(), source, "")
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
                } else if let Some(scope) = node.child_by_field_name("scope") {
                    self.walk(scope, nesting);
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
