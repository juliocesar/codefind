//! Go exported declaration and import extractors over tree-sitter syntax trees.

use super::{ExportedSymbol, ImportStmt};
use tree_sitter::{Node, Tree};

fn text_of<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

fn is_exported(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'`' && last == b'`') {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

fn push_if_exported(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let name = text_of(node, source).trim();
    if is_exported(name) {
        out.push(ExportedSymbol {
            name: name.to_string(),
            line: line_of(node),
        });
    }
}

fn collect_value_spec(spec: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let mut cursor = spec.walk();
    for name_node in spec.children_by_field_name("name", &mut cursor) {
        if name_node.kind() == "identifier" {
            push_if_exported(name_node, source, out);
        }
    }
}

fn collect_var_declaration(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "var_spec" => collect_value_spec(child, source, out),
            "var_spec_list" => {
                let mut inner = child.walk();
                for spec in child.named_children(&mut inner) {
                    if spec.kind() == "var_spec" {
                        collect_value_spec(spec, source, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_const_declaration(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "const_spec" {
            collect_value_spec(child, source, out);
        }
    }
}

fn collect_type_declaration(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(child.kind(), "type_spec" | "type_alias")
            && let Some(name) = child.child_by_field_name("name")
        {
            push_if_exported(name, source, out);
        }
    }
}

pub fn extract_exports(tree: &Tree, source: &[u8]) -> Vec<ExportedSymbol> {
    let mut out = Vec::new();
    let root = tree.root_node();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        match child.kind() {
            "function_declaration" | "method_declaration" => {
                if let Some(name) = child.child_by_field_name("name") {
                    push_if_exported(name, source, &mut out);
                }
            }
            "type_declaration" => collect_type_declaration(child, source, &mut out),
            "var_declaration" => collect_var_declaration(child, source, &mut out),
            "const_declaration" => collect_const_declaration(child, source, &mut out),
            _ => {}
        }
    }
    out
}

fn collect_import_spec(spec: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    let Some(path_node) = spec.child_by_field_name("path") else {
        return;
    };
    let specifier = unquote(text_of(path_node, source));
    if specifier.is_empty() {
        return;
    }
    let is_blank = spec
        .child_by_field_name("name")
        .is_some_and(|n| n.kind() == "blank_identifier");
    let names = if is_blank { Vec::new() } else { vec!["*".to_string()] };
    out.push(ImportStmt {
        specifier,
        names,
        reexport: false,
        line: line_of(spec),
    });
}

pub fn extract_imports(tree: &Tree, source: &[u8]) -> Vec<ImportStmt> {
    let mut out = Vec::new();
    let root = tree.root_node();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        if child.kind() != "import_declaration" {
            continue;
        }
        let mut decl_cursor = child.walk();
        for item in child.named_children(&mut decl_cursor) {
            match item.kind() {
                "import_spec" => collect_import_spec(item, source, &mut out),
                "import_spec_list" => {
                    let mut list_cursor = item.walk();
                    for spec in item.named_children(&mut list_cursor) {
                        if spec.kind() == "import_spec" {
                            collect_import_spec(spec, source, &mut out);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}
