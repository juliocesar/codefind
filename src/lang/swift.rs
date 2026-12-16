//! Swift public or open declaration and import extractors over tree-sitter syntax trees.

use super::{ExportedSymbol, ImportStmt};
use tree_sitter::{Node, Tree};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Exported,
    Restricted,
    Implicit,
}

fn text_of<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

fn compact_text(node: Node<'_>, source: &[u8]) -> String {
    text_of(node, source).chars().filter(|c| !c.is_whitespace()).collect()
}

fn modifiers_of<'a>(node: Node<'a>) -> Option<Node<'a>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == "modifiers")
}

fn visibility_of(node: Node<'_>, source: &[u8]) -> Visibility {
    let Some(mods) = modifiers_of(node) else {
        return Visibility::Implicit;
    };
    let mut cursor = mods.walk();
    for child in mods.named_children(&mut cursor) {
        if child.kind() != "visibility_modifier" {
            continue;
        }
        let text = compact_text(child, source);
        if text.ends_with("(set)") {
            continue;
        }
        if matches!(text.as_str(), "public" | "open") {
            return Visibility::Exported;
        }
        return Visibility::Restricted;
    }
    Visibility::Implicit
}

fn is_exported(node: Node<'_>, source: &[u8], default_exported: bool) -> bool {
    match visibility_of(node, source) {
        Visibility::Exported => true,
        Visibility::Restricted => false,
        Visibility::Implicit => default_exported,
    }
}

fn is_static_or_class_member(node: Node<'_>, source: &[u8]) -> bool {
    let Some(mods) = modifiers_of(node) else {
        return false;
    };
    let mut cursor = mods.walk();
    mods.named_children(&mut cursor)
        .any(|child| child.kind() == "property_modifier" && matches!(text_of(child, source).trim(), "static" | "class"))
}

fn has_exported_attribute(node: Node<'_>, source: &[u8]) -> bool {
    let Some(mods) = modifiers_of(node) else {
        return false;
    };
    let mut cursor = mods.walk();
    mods.named_children(&mut cursor)
        .any(|child| child.kind() == "attribute" && compact_text(child, source) == "@_exported")
}

fn push_symbol(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let name = text_of(node, source).trim();
    if !name.is_empty() {
        out.push(ExportedSymbol {
            name: name.to_string(),
            line: line_of(node),
        });
    }
}

fn collect_pattern_identifiers(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    if node.kind() == "simple_identifier" {
        push_symbol(node, source, out);
        return;
    }
    if let Some(bound) = node.child_by_field_name("bound_identifier") {
        push_symbol(bound, source, out);
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(child.kind(), "pattern" | "simple_identifier") {
            collect_pattern_identifiers(child, source, out);
        }
    }
}

fn collect_type_name(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    match node.kind() {
        "type_identifier" | "simple_identifier" => push_symbol(node, source, out),
        "user_type" => {
            let mut cursor = node.walk();
            if let Some(ident) = node
                .named_children(&mut cursor)
                .find(|child| child.kind() == "type_identifier")
            {
                push_symbol(ident, source, out);
            }
        }
        _ => {}
    }
}

fn collect_exports_in(
    container: Node<'_>,
    source: &[u8],
    in_type_body: bool,
    default_exported: bool,
    out: &mut Vec<ExportedSymbol>,
) {
    let mut cursor = container.walk();
    for child in container.named_children(&mut cursor) {
        match child.kind() {
            "function_declaration" => {
                if is_exported(child, source, default_exported)
                    && let Some(name) = child.child_by_field_name("name")
                    && name.kind() == "simple_identifier"
                {
                    push_symbol(name, source, out);
                }
            }
            "class_declaration" => {
                let kind = child
                    .child_by_field_name("declaration_kind")
                    .map(|k| text_of(k, source).trim())
                    .unwrap_or("");
                if kind == "extension" {
                    let ext_default = visibility_of(child, source) == Visibility::Exported;
                    if let Some(body) = child.child_by_field_name("body") {
                        collect_exports_in(body, source, true, ext_default, out);
                    }
                    continue;
                }
                if !is_exported(child, source, default_exported) {
                    continue;
                }
                if let Some(name) = child.child_by_field_name("name") {
                    collect_type_name(name, source, out);
                }
                if let Some(body) = child.child_by_field_name("body") {
                    collect_exports_in(body, source, true, false, out);
                }
            }
            "protocol_declaration" | "typealias_declaration" => {
                if is_exported(child, source, default_exported)
                    && let Some(name) = child.child_by_field_name("name")
                {
                    collect_type_name(name, source, out);
                }
            }
            "property_declaration" => {
                let allow = !in_type_body || is_static_or_class_member(child, source);
                if allow && is_exported(child, source, default_exported) {
                    let mut prop_cursor = child.walk();
                    for name_node in child.children_by_field_name("name", &mut prop_cursor) {
                        collect_pattern_identifiers(name_node, source, out);
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn extract_exports(tree: &Tree, source: &[u8]) -> Vec<ExportedSymbol> {
    let mut out = Vec::new();
    collect_exports_in(tree.root_node(), source, false, false, &mut out);
    out
}

fn has_import_kind(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| {
        !child.is_named()
            && matches!(
                child.kind(),
                "typealias" | "struct" | "class" | "enum" | "protocol" | "let" | "var" | "func"
            )
    })
}

fn collect_import_declaration(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    let mut cursor = node.walk();
    let Some(ident_node) = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "identifier")
    else {
        return;
    };

    let mut seg_cursor = ident_node.walk();
    let segments: Vec<String> = ident_node
        .named_children(&mut seg_cursor)
        .filter(|child| child.kind() == "simple_identifier")
        .map(|child| text_of(child, source).trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if segments.is_empty() {
        return;
    }

    let reexport = has_exported_attribute(node, source);
    let (specifier, names) = if has_import_kind(node) && segments.len() >= 2 {
        (
            segments[..segments.len() - 1].join("."),
            vec![segments[segments.len() - 1].clone()],
        )
    } else {
        (segments.join("."), vec!["*".to_string()])
    };

    out.push(ImportStmt {
        specifier,
        names,
        reexport,
        line: line_of(node),
    });
}

fn walk_imports(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    if node.kind() == "import_declaration" {
        collect_import_declaration(node, source, out);
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_imports(child, source, out);
    }
}

pub fn extract_imports(tree: &Tree, source: &[u8]) -> Vec<ImportStmt> {
    let mut out = Vec::new();
    walk_imports(tree.root_node(), source, &mut out);
    out
}
