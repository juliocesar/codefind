//! Rust public item and internal module or use-tree import extractors over tree-sitter syntax trees.

use super::{ExportedSymbol, ImportStmt};
use tree_sitter::{Node, Tree};

fn text_of<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

fn has_exported_visibility(node: Node<'_>, source: &[u8]) -> bool {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            let compact: String = text_of(child, source).chars().filter(|c| !c.is_whitespace()).collect();
            return compact != "pub(self)" && compact != "pub(inself)";
        }
    }
    false
}

fn is_cfg_test_attr(attr: Node<'_>, source: &[u8]) -> bool {
    let compact: String = text_of(attr, source).chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("cfg(test)")
}

fn is_macro_export_attr(attr: Node<'_>, source: &[u8]) -> bool {
    let compact: String = text_of(attr, source).chars().filter(|c| !c.is_whitespace()).collect();
    compact == "#[macro_export]"
}

fn collect_exports_in(container: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let mut pending_cfg_test = false;
    let mut pending_macro_export = false;
    let mut cursor = container.walk();

    for child in container.named_children(&mut cursor) {
        if matches!(child.kind(), "line_comment" | "block_comment") {
            continue;
        }
        if child.kind() == "attribute_item" {
            if is_cfg_test_attr(child, source) {
                pending_cfg_test = true;
            }
            if is_macro_export_attr(child, source) {
                pending_macro_export = true;
            }
            continue;
        }

        let cfg_test = pending_cfg_test;
        let macro_export = pending_macro_export;
        pending_cfg_test = false;
        pending_macro_export = false;

        match child.kind() {
            "function_item" | "struct_item" | "enum_item" | "union_item" | "trait_item" | "type_item"
            | "const_item" | "static_item" => {
                if has_exported_visibility(child, source)
                    && let Some(name) = child.child_by_field_name("name")
                {
                    let sym = text_of(name, source).trim();
                    if !sym.is_empty() {
                        out.push(ExportedSymbol {
                            name: sym.to_string(),
                            line: line_of(name),
                        });
                    }
                }
            }
            "mod_item" => {
                if cfg_test {
                    continue;
                }
                if has_exported_visibility(child, source)
                    && let Some(name) = child.child_by_field_name("name")
                {
                    let sym = text_of(name, source).trim();
                    if !sym.is_empty() {
                        out.push(ExportedSymbol {
                            name: sym.to_string(),
                            line: line_of(name),
                        });
                    }
                }
                if let Some(body) = child.child_by_field_name("body") {
                    collect_exports_in(body, source, out);
                }
            }
            "impl_item" => {
                if cfg_test {
                    continue;
                }
                if let Some(body) = child.child_by_field_name("body") {
                    collect_exports_in(body, source, out);
                }
            }
            "macro_definition" if macro_export => {
                if let Some(name) = child.child_by_field_name("name") {
                    let sym = text_of(name, source).trim();
                    if !sym.is_empty() {
                        out.push(ExportedSymbol {
                            name: sym.to_string(),
                            line: line_of(name),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn extract_exports(tree: &Tree, source: &[u8]) -> Vec<ExportedSymbol> {
    let mut out = Vec::new();
    collect_exports_in(tree.root_node(), source, &mut out);
    out
}

fn collect_path_segments(node: Node<'_>, source: &[u8], segments: &mut Vec<String>) {
    match node.kind() {
        "scoped_identifier" => {
            if let Some(path) = node.child_by_field_name("path") {
                collect_path_segments(path, source, segments);
            }
            if let Some(name) = node.child_by_field_name("name") {
                let text = text_of(name, source).trim();
                if !text.is_empty() {
                    segments.push(text.to_string());
                }
            }
        }
        "identifier" | "crate" | "super" | "self" => {
            let text = text_of(node, source).trim();
            if !text.is_empty() {
                segments.push(text.to_string());
            }
        }
        _ => {}
    }
}

fn flatten_use_tree(node: Node<'_>, source: &[u8], prefix: &[String], out: &mut Vec<(Vec<String>, Option<String>)>) {
    match node.kind() {
        "identifier" | "crate" | "super" | "self" | "scoped_identifier" => {
            let mut full = prefix.to_vec();
            collect_path_segments(node, source, &mut full);
            if !full.is_empty() {
                out.push((full, None));
            }
        }
        "use_as_clause" => {
            let Some(path) = node.child_by_field_name("path") else {
                return;
            };
            let mut full = prefix.to_vec();
            collect_path_segments(path, source, &mut full);
            let alias = node
                .child_by_field_name("alias")
                .map(|a| text_of(a, source).trim().to_string())
                .filter(|s| !s.is_empty() && s != "_");
            if !full.is_empty() {
                out.push((full, alias));
            }
        }
        "use_wildcard" => {
            let mut full = prefix.to_vec();
            if let Some(path) = node.named_child(0) {
                collect_path_segments(path, source, &mut full);
            }
            full.push("*".to_string());
            out.push((full, None));
        }
        "scoped_use_list" => {
            let mut next_prefix = prefix.to_vec();
            if let Some(path) = node.child_by_field_name("path") {
                collect_path_segments(path, source, &mut next_prefix);
            }
            if let Some(list) = node.child_by_field_name("list") {
                flatten_use_tree(list, source, &next_prefix, out);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                flatten_use_tree(child, source, prefix, out);
            }
        }
        _ => {}
    }
}

fn collect_use_declaration(node: Node<'_>, source: &[u8], inline_mod_depth: usize, out: &mut Vec<ImportStmt>) {
    let Some(arg) = node.child_by_field_name("argument") else {
        return;
    };
    let reexport = has_exported_visibility(node, source);
    let line = line_of(node);

    let mut entries = Vec::new();
    flatten_use_tree(arg, source, &[], &mut entries);

    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    for (segs, alias) in entries {
        if segs.len() < 2 {
            continue;
        }
        let effective: &[String] = match segs[0].as_str() {
            "crate" => &segs,
            "self" => {
                if inline_mod_depth > 0 {
                    continue;
                }
                &segs
            }
            "super" => {
                if inline_mod_depth == 0 {
                    &segs
                } else {
                    let leading_supers = segs.iter().take_while(|s| s.as_str() == "super").count();
                    if leading_supers <= inline_mod_depth {
                        continue;
                    }
                    &segs[inline_mod_depth..]
                }
            }
            _ => continue,
        };
        if effective.len() < 2 {
            continue;
        }
        let specifier = effective[..effective.len() - 1].join("::");
        let raw_leaf = &effective[effective.len() - 1];
        let name = if raw_leaf == "*" || raw_leaf == "self" {
            "*".to_string()
        } else if reexport {
            alias.unwrap_or_else(|| raw_leaf.clone())
        } else {
            raw_leaf.clone()
        };

        if let Some((_, names)) = grouped.iter_mut().find(|(spec, _)| spec == &specifier) {
            if !names.iter().any(|existing| existing == &name) {
                names.push(name);
            }
        } else {
            grouped.push((specifier, vec![name]));
        }
    }

    for (specifier, names) in grouped {
        out.push(ImportStmt {
            specifier,
            names,
            reexport,
            line,
        });
    }
}

fn walk_imports(node: Node<'_>, source: &[u8], inline_mod_depth: usize, out: &mut Vec<ImportStmt>) {
    match node.kind() {
        "mod_item" => {
            if let Some(body) = node.child_by_field_name("body") {
                walk_imports(body, source, inline_mod_depth + 1, out);
                return;
            }
            if let Some(name) = node.child_by_field_name("name") {
                let mod_name = text_of(name, source).trim();
                if !mod_name.is_empty() {
                    out.push(ImportStmt {
                        specifier: format!("mod::{mod_name}"),
                        names: vec!["*".to_string()],
                        reexport: false,
                        line: line_of(node),
                    });
                }
            }
            return;
        }
        "use_declaration" => {
            collect_use_declaration(node, source, inline_mod_depth, out);
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk_imports(child, source, inline_mod_depth, out);
    }
}

pub fn extract_imports(tree: &Tree, source: &[u8]) -> Vec<ImportStmt> {
    let mut out = Vec::new();
    walk_imports(tree.root_node(), source, 0, &mut out);
    out
}
