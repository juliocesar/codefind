//! Python top-level declaration, __all__ export, and import extractors over tree-sitter syntax trees.

use super::{ExportedSymbol, ImportStmt};
use std::collections::HashMap;
use tree_sitter::{Node, Tree};

fn text_of<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

fn is_uppercase_constant(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_uppercase() && chars.all(|c| c.is_uppercase() || c.is_ascii_digit() || c == '_')
}

fn extract_string_literal(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let mut out = String::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "interpolation" => return None,
            "string_content" => out.push_str(text_of(child, source)),
            _ => {}
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn extract_all_sequence(node: Node<'_>, source: &[u8]) -> Vec<String> {
    if !matches!(node.kind(), "list" | "tuple") {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if let Some(name) = extract_string_literal(child, source) {
            names.push(name);
        }
    }
    names
}

fn collect_assignment_targets(
    node: Node<'_>,
    source: &[u8],
    defined_lines: &mut HashMap<String, usize>,
    defaults: &mut Vec<ExportedSymbol>,
) {
    match node.kind() {
        "identifier" => {
            let name = text_of(node, source).trim();
            if name.is_empty() {
                return;
            }
            let line = line_of(node);
            defined_lines.entry(name.to_string()).or_insert(line);
            if is_uppercase_constant(name) {
                defaults.push(ExportedSymbol {
                    name: name.to_string(),
                    line,
                });
            }
        }
        "pattern_list" | "tuple_pattern" | "list_pattern" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_assignment_targets(child, source, defined_lines, defaults);
            }
        }
        _ => {}
    }
}

fn collect_assignment(
    node: Node<'_>,
    source: &[u8],
    defined_lines: &mut HashMap<String, usize>,
    defaults: &mut Vec<ExportedSymbol>,
    explicit_all: &mut Option<Vec<(String, usize)>>,
) {
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    if left.kind() == "identifier" && text_of(left, source).trim() == "__all__" {
        if let Some(right) = node.child_by_field_name("right") {
            let names = extract_all_sequence(right, source);
            if !names.is_empty() {
                let line = line_of(left);
                *explicit_all = Some(names.into_iter().map(|n| (n, line)).collect());
            }
        }
        return;
    }

    collect_assignment_targets(left, source, defined_lines, defaults);

    if let Some(right) = node.child_by_field_name("right")
        && right.kind() == "assignment"
    {
        collect_assignment(right, source, defined_lines, defaults, explicit_all);
    }
}

fn collect_definition(
    node: Node<'_>,
    source: &[u8],
    defined_lines: &mut HashMap<String, usize>,
    defaults: &mut Vec<ExportedSymbol>,
) {
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let name = text_of(name_node, source).trim();
    if name.is_empty() {
        return;
    }
    let line = line_of(name_node);
    defined_lines.entry(name.to_string()).or_insert(line);
    if !name.starts_with('_') {
        defaults.push(ExportedSymbol {
            name: name.to_string(),
            line,
        });
    }
}

pub fn extract_exports(tree: &Tree, source: &[u8]) -> Vec<ExportedSymbol> {
    let mut defaults = Vec::new();
    let mut defined_lines = HashMap::new();
    let mut explicit_all: Option<Vec<(String, usize)>> = None;

    let root = tree.root_node();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        match child.kind() {
            "function_definition" | "class_definition" => {
                collect_definition(child, source, &mut defined_lines, &mut defaults);
            }
            "decorated_definition" => {
                if let Some(def) = child.child_by_field_name("definition")
                    && matches!(def.kind(), "function_definition" | "class_definition")
                {
                    collect_definition(def, source, &mut defined_lines, &mut defaults);
                }
            }
            "expression_statement" => {
                let Some(expr) = child.named_child(0) else {
                    continue;
                };
                match expr.kind() {
                    "assignment" => {
                        collect_assignment(expr, source, &mut defined_lines, &mut defaults, &mut explicit_all);
                    }
                    "augmented_assignment" => {
                        if let Some(left) = expr.child_by_field_name("left")
                            && left.kind() == "identifier"
                            && text_of(left, source).trim() == "__all__"
                            && expr
                                .child_by_field_name("operator")
                                .is_some_and(|op| text_of(op, source).trim() == "+=")
                            && let Some(right) = expr.child_by_field_name("right")
                        {
                            let extra = extract_all_sequence(right, source);
                            if !extra.is_empty() {
                                let line = line_of(left);
                                let pairs: Vec<(String, usize)> = extra.into_iter().map(|n| (n, line)).collect();
                                match explicit_all.as_mut() {
                                    Some(existing) => existing.extend(pairs),
                                    None => explicit_all = Some(pairs),
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if let Some(all_entries) = explicit_all {
        return all_entries
            .into_iter()
            .map(|(name, all_line)| {
                let line = defined_lines.get(&name).copied().unwrap_or(all_line);
                ExportedSymbol { name, line }
            })
            .collect();
    }

    defaults
}

fn compact_text(node: Node<'_>, source: &[u8]) -> String {
    text_of(node, source).chars().filter(|c| !c.is_whitespace()).collect()
}

fn collect_import_statement(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    let line = line_of(node);
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let target = match child.kind() {
            "dotted_name" => Some(child),
            "aliased_import" => child.child_by_field_name("name"),
            _ => None,
        };
        if let Some(name_node) = target {
            let specifier = compact_text(name_node, source);
            if !specifier.is_empty() {
                out.push(ImportStmt {
                    specifier,
                    names: vec!["*".to_string()],
                    reexport: false,
                    line,
                });
            }
        }
    }
}

fn collect_import_from_statement(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    let Some(module_node) = node.child_by_field_name("module_name") else {
        return;
    };
    let specifier = compact_text(module_node, source);
    if specifier.is_empty() {
        return;
    }

    let mut names = Vec::new();
    let mut has_wildcard = false;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.id() == module_node.id() {
            continue;
        }
        match child.kind() {
            "wildcard_import" => {
                has_wildcard = true;
            }
            "dotted_name" => {
                let name = compact_text(child, source);
                if !name.is_empty() && !names.iter().any(|existing| existing == &name) {
                    names.push(name);
                }
            }
            "aliased_import" => {
                if let Some(orig) = child.child_by_field_name("name") {
                    let name = compact_text(orig, source);
                    if !name.is_empty() && !names.iter().any(|existing| existing == &name) {
                        names.push(name);
                    }
                }
            }
            _ => {}
        }
    }

    if has_wildcard {
        names = vec!["*".to_string()];
    }

    out.push(ImportStmt {
        specifier,
        names,
        reexport: false,
        line: line_of(node),
    });
}

fn walk_imports(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    match node.kind() {
        "import_statement" => {
            collect_import_statement(node, source, out);
            return;
        }
        "import_from_statement" => {
            collect_import_from_statement(node, source, out);
            return;
        }
        _ => {}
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
