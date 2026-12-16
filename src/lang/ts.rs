//! TypeScript, TSX, JavaScript and JSX export and import extractors over tree-sitter syntax trees.

use super::{ExportedSymbol, ImportStmt};
use tree_sitter::{Node, Tree};

fn text_of<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}

fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[trimmed.len() - 1];
        if (first == b'\'' && last == b'\'') || (first == b'"' && last == b'"') || (first == b'`' && last == b'`') {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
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

fn collect_pattern(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => push_symbol(node, source, out),
        "pair_pattern" => {
            if let Some(value) = node.child_by_field_name("value") {
                collect_pattern(value, source, out);
            }
        }
        "object_assignment_pattern" | "assignment_pattern" => {
            if let Some(left) = node.child_by_field_name("left") {
                collect_pattern(left, source, out);
            }
        }
        "object_pattern" | "array_pattern" | "rest_pattern" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_pattern(child, source, out);
            }
        }
        _ => {}
    }
}

fn collect_declaration(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    match node.kind() {
        "function_declaration"
        | "generator_function_declaration"
        | "function_signature"
        | "function_expression"
        | "generator_function"
        | "class_declaration"
        | "abstract_class_declaration"
        | "class"
        | "type_alias_declaration"
        | "interface_declaration"
        | "enum_declaration"
        | "internal_module"
        | "module" => {
            if let Some(name) = node.child_by_field_name("name")
                && matches!(name.kind(), "identifier" | "type_identifier" | "property_identifier")
            {
                push_symbol(name, source, out);
            }
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "variable_declarator"
                    && let Some(name) = child.child_by_field_name("name")
                {
                    collect_pattern(name, source, out);
                }
            }
        }
        "ambient_declaration" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_declaration(child, source, out);
            }
        }
        _ => {}
    }
}

fn collect_export_clause_symbols(clause: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let mut cursor = clause.walk();
    for child in clause.named_children(&mut cursor) {
        if child.kind() != "export_specifier" {
            continue;
        }
        let target = child
            .child_by_field_name("alias")
            .or_else(|| child.child_by_field_name("name"));
        if let Some(node) = target
            && node.kind() == "identifier"
        {
            push_symbol(node, source, out);
        }
    }
}

fn collect_export_statement(node: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    if node.child_by_field_name("source").is_some() {
        return;
    }

    if let Some(decl) = node.child_by_field_name("declaration") {
        collect_declaration(decl, source, out);
        return;
    }

    if let Some(value) = node.child_by_field_name("value") {
        match value.kind() {
            "identifier" => push_symbol(value, source, out),
            _ => collect_declaration(value, source, out),
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "export_clause" => collect_export_clause_symbols(child, source, out),
            "identifier" => push_symbol(child, source, out),
            _ => collect_declaration(child, source, out),
        }
    }
}

fn is_module_exports(node: Node<'_>, source: &[u8]) -> bool {
    if node.kind() != "member_expression" {
        return false;
    }
    let Some(object) = node.child_by_field_name("object") else {
        return false;
    };
    let Some(property) = node.child_by_field_name("property") else {
        return false;
    };
    object.kind() == "identifier" && text_of(object, source) == "module" && text_of(property, source) == "exports"
}

fn collect_cjs_rhs(rhs: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    match rhs.kind() {
        "object" => {
            let mut cursor = rhs.walk();
            for child in rhs.named_children(&mut cursor) {
                match child.kind() {
                    "shorthand_property_identifier" => push_symbol(child, source, out),
                    "pair" => {
                        if let Some(key) = child.child_by_field_name("key") {
                            match key.kind() {
                                "property_identifier" | "identifier" => push_symbol(key, source, out),
                                "string" => {
                                    let name = unquote(text_of(key, source));
                                    if !name.is_empty() {
                                        out.push(ExportedSymbol {
                                            name,
                                            line: line_of(key),
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    "method_definition" => {
                        if let Some(name) = child.child_by_field_name("name")
                            && name.kind() == "property_identifier"
                        {
                            push_symbol(name, source, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        "function_expression" | "generator_function" | "class" => {
            if let Some(name) = rhs.child_by_field_name("name")
                && name.kind() == "identifier"
            {
                push_symbol(name, source, out);
            }
        }
        "identifier" => push_symbol(rhs, source, out),
        "assignment_expression" => {
            if let Some(right) = rhs.child_by_field_name("right") {
                collect_cjs_rhs(right, source, out);
            }
        }
        _ => {}
    }
}

fn collect_cjs_assignment(expr: Node<'_>, source: &[u8], out: &mut Vec<ExportedSymbol>) {
    let Some(left) = expr.child_by_field_name("left") else {
        return;
    };
    let Some(right) = expr.child_by_field_name("right") else {
        return;
    };

    if is_module_exports(left, source) {
        collect_cjs_rhs(right, source, out);
        return;
    }

    if left.kind() == "member_expression" {
        let Some(object) = left.child_by_field_name("object") else {
            return;
        };
        let Some(property) = left.child_by_field_name("property") else {
            return;
        };
        let is_exports_prop = (object.kind() == "identifier" && text_of(object, source) == "exports")
            || is_module_exports(object, source);
        if is_exports_prop && property.kind() == "property_identifier" {
            push_symbol(property, source, out);
        }
        return;
    }

    if left.kind() == "identifier" && text_of(left, source) == "exports" && right.kind() == "assignment_expression" {
        collect_cjs_assignment(right, source, out);
    }
}

pub fn extract_exports(tree: &Tree, source: &[u8]) -> Vec<ExportedSymbol> {
    let mut out = Vec::new();
    let root = tree.root_node();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        match child.kind() {
            "export_statement" => collect_export_statement(child, source, &mut out),
            "expression_statement" => {
                if let Some(expr) = child.named_child(0)
                    && expr.kind() == "assignment_expression"
                {
                    collect_cjs_assignment(expr, source, &mut out);
                }
            }
            _ => {}
        }
    }
    out
}

fn import_clause_names(clause: Node<'_>, source: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = clause.walk();
    for child in clause.named_children(&mut cursor) {
        match child.kind() {
            "identifier" => {
                if !names.iter().any(|n| n == "default") {
                    names.push("default".to_string());
                }
            }
            "namespace_import" => {
                if !names.iter().any(|n| n == "*") {
                    names.push("*".to_string());
                }
            }
            "named_imports" => {
                let mut spec_cursor = child.walk();
                for spec in child.named_children(&mut spec_cursor) {
                    if spec.kind() == "import_specifier"
                        && let Some(name_node) = spec.child_by_field_name("name")
                    {
                        let name = unquote(text_of(name_node, source));
                        if !name.is_empty() && !names.iter().any(|n| n == &name) {
                            names.push(name);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    names
}

fn collect_import_statement(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    if let Some(source_node) = node.child_by_field_name("source") {
        let specifier = unquote(text_of(source_node, source));
        if specifier.is_empty() {
            return;
        }
        let mut names = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "import_clause" {
                names = import_clause_names(child, source);
                break;
            }
        }
        out.push(ImportStmt {
            specifier,
            names,
            reexport: false,
            line: line_of(node),
        });
        return;
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "import_require_clause" {
            let source_node = child.child_by_field_name("source").or_else(|| {
                let mut inner = child.walk();
                child.named_children(&mut inner).find(|c| c.kind() == "string")
            });
            if let Some(src) = source_node {
                let specifier = unquote(text_of(src, source));
                if !specifier.is_empty() {
                    out.push(ImportStmt {
                        specifier,
                        names: vec!["*".to_string()],
                        reexport: false,
                        line: line_of(node),
                    });
                }
            }
        }
    }
}

fn collect_reexport_statement(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    let Some(source_node) = node.child_by_field_name("source") else {
        return;
    };
    let specifier = unquote(text_of(source_node, source));
    if specifier.is_empty() {
        return;
    }

    let mut names = Vec::new();
    let mut found_clause = false;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "export_clause" => {
                found_clause = true;
                let mut spec_cursor = child.walk();
                for spec in child.named_children(&mut spec_cursor) {
                    if spec.kind() != "export_specifier" {
                        continue;
                    }
                    let target = spec
                        .child_by_field_name("alias")
                        .or_else(|| spec.child_by_field_name("name"));
                    if let Some(name_node) = target {
                        let name = unquote(text_of(name_node, source));
                        if !name.is_empty() && !names.iter().any(|n| n == &name) {
                            names.push(name);
                        }
                    }
                }
            }
            "namespace_export" => {
                found_clause = true;
                let mut ns_cursor = child.walk();
                let alias = child
                    .named_children(&mut ns_cursor)
                    .find(|c| matches!(c.kind(), "identifier" | "string"))
                    .map(|c| unquote(text_of(c, source)));
                if let Some(name) = alias.filter(|s| !s.is_empty()) {
                    names.push(name);
                } else {
                    names.push("*".to_string());
                }
            }
            _ => {}
        }
    }

    if !found_clause {
        names.push("*".to_string());
    }

    out.push(ImportStmt {
        specifier,
        names,
        reexport: true,
        line: line_of(node),
    });
}

fn collect_call_import(node: Node<'_>, source: &[u8], out: &mut Vec<ImportStmt>) {
    let Some(func) = node.child_by_field_name("function") else {
        return;
    };
    let is_dynamic_import = func.kind() == "import";
    let is_require = func.kind() == "identifier" && text_of(func, source) == "require";
    if !is_dynamic_import && !is_require {
        return;
    }
    let Some(args) = node.child_by_field_name("arguments") else {
        return;
    };
    let Some(first) = args.named_child(0) else {
        return;
    };
    if first.kind() != "string" {
        return;
    }
    let specifier = unquote(text_of(first, source));
    if specifier.is_empty() {
        return;
    }
    out.push(ImportStmt {
        specifier,
        names: vec!["*".to_string()],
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
        "export_statement" => {
            if node.child_by_field_name("source").is_some() {
                collect_reexport_statement(node, source, out);
                return;
            }
        }
        "call_expression" => {
            collect_call_import(node, source, out);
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
