mod extended;
pub mod java;

use tree_sitter::{Node, Parser};

use crate::analysis::languages::SupportedLanguage;
use crate::models::{SymbolKind, SymbolNode};

/// Compact structural index of a single file, safe to cache in RAM by `blob_sha`.
#[derive(Debug, Clone)]
pub struct ParsedFileIndex {
    pub(crate) config_keys: Vec<String>,
    pub(crate) sql_refs: Vec<(String, usize)>,
    pub(crate) incomplete: bool,
    pub java: Option<Box<java::JavaFile>>,
    pub language: String,
    pub total_lines: usize,
    pub imports: Vec<String>,
    pub(crate) go_packages: Vec<Vec<String>>,
    pub symbols: Vec<SymbolNode>,
}

/// Parse `source` using Tree-sitter (when supported) and return a compact `ParsedFileIndex`.
/// The raw Tree-sitter `Tree` is dropped before returning to keep memory usage minimal.
pub fn parse_file_index(path: &str, source: &str) -> ParsedFileIndex {
    let lang = SupportedLanguage::from_path(path);
    let tree = parse_tree(lang, source);
    index_tree(lang, source, tree.as_ref())
}

#[cfg(test)]
thread_local! { pub(super) static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(crate) fn parse_tree(lang: SupportedLanguage, source: &str) -> Option<tree_sitter::Tree> {
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()?).ok()?;
    #[cfg(test)]
    PARSES.set(PARSES.get() + 1);
    parser.parse(source, None)
}

pub(crate) fn index_tree(
    lang: SupportedLanguage,
    source: &str,
    tree: Option<&tree_sitter::Tree>,
) -> ParsedFileIndex {
    let total_lines = count_lines(source);
    let Some(tree) = tree else {
        return ParsedFileIndex {
            config_keys: if lang == SupportedLanguage::Properties {
                property_keys(source)
            } else {
                Vec::new()
            },
            sql_refs: vec![],
            incomplete: lang.is_ast_supported(),
            java: None,
            language: lang.as_str().to_string(),
            total_lines,
            imports: Vec::new(),
            go_packages: Vec::new(),
            symbols: Vec::new(),
        };
    };

    let root = tree.root_node();
    let bytes = source.as_bytes();
    let mut imports = Vec::new();
    let mut symbols = Vec::new();

    let mut sql_refs = Vec::new();
    let mut incomplete = false;
    let mut java = None;
    let mut go_packages = Vec::new();
    match lang {
        SupportedLanguage::Java => {
            let mut facts = Box::<java::JavaFile>::default();
            java::extract_java(root, bytes, None, &mut imports, &mut symbols, &mut facts);
            facts.persistence =
                java::persistence::extract(root, source, &mut symbols, &facts.imports);
            java = Some(facts);
        }
        SupportedLanguage::Go => {
            extract_go(root, bytes, &mut imports, &mut symbols, &mut go_packages)
        }
        SupportedLanguage::Rust => extract_rust(root, bytes, None, &mut imports, &mut symbols),
        SupportedLanguage::TypeScript | SupportedLanguage::Tsx | SupportedLanguage::JavaScript => {
            extract_ts_js(root, bytes, None, &mut imports, &mut symbols)
        }
        SupportedLanguage::Python => {
            if source.contains("import") {
                visit_named(root, |n| {
                    if matches!(n.kind(), "import_statement" | "import_from_statement") {
                        imports.push(collapse_whitespace(node_text(n, bytes)));
                    }
                });
            }
            extract_python(root, bytes, None, &mut symbols);
        }
        SupportedLanguage::PlainText => {}
        _ => {
            incomplete =
                extended::extract(lang, root, bytes, &mut imports, &mut symbols, &mut sql_refs)
        }
    }

    ParsedFileIndex {
        config_keys: Vec::new(),
        sql_refs,
        incomplete,
        java,
        go_packages,
        language: lang.as_str().to_string(),
        total_lines,
        imports,
        symbols,
    }
}

// Only literal keys. Ignore escaped keys and continuation lines, which
// could be fragments of a value. Never retain a property's value.
fn property_keys(source: &str) -> Vec<String> {
    let mut continuation = false;
    source
        .lines()
        .filter_map(|line| {
            let s = line.trim_start();
            if !continuation && s.starts_with(['#', '!']) {
                return None;
            }
            let skip = continuation;
            continuation = s.bytes().rev().take_while(|&c| c == b'\\').count() % 2 == 1;
            let key = s.split(['=', ':', ' ', '\t']).next()?;
            (!skip
                && !key.is_empty()
                && key.len() <= 256
                && key
                    .chars()
                    .all(|c| c.is_alphanumeric() || "._-".contains(c)))
            .then(|| key.to_owned())
        })
        .take(2049)
        .collect()
}

pub fn count_lines(source: &str) -> usize {
    if source.is_empty() {
        0
    } else {
        source.lines().count()
    }
}

// ============================================================================
// Common AST Utilities
// ============================================================================

fn node_text<'a>(node: Node<'_>, bytes: &'a [u8]) -> &'a str {
    node.utf8_text(bytes).unwrap_or("")
}

fn qualify(parent: Option<&str>, name: &str) -> String {
    match parent {
        Some(p) if !p.is_empty() => format!("{p}.{name}"),
        _ => name.to_string(),
    }
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Retain small values verbatim and avoid copying large initializers into
/// cached outlines. Use the grammar field so equals signs in types survive.
fn binding_signature(declaration: Node<'_>, value: Option<Node<'_>>, bytes: &[u8]) -> String {
    if let Some(v) = value.filter(|v| v.end_byte() - v.start_byte() > 256) {
        let prefix =
            std::str::from_utf8(&bytes[declaration.start_byte()..v.start_byte()]).unwrap_or("");
        return format!("{} ...", collapse_whitespace(prefix));
    }
    collapse_whitespace(node_text(declaration, bytes).trim_end_matches(';'))
}

/// Extract the declaration signature up to the body node (or opening brace), stripping the body.
fn signature_before_body(node: Node<'_>, body: Option<Node<'_>>, bytes: &[u8]) -> String {
    let start = node.start_byte();
    let end = body
        .map(|b| b.start_byte())
        .unwrap_or_else(|| node.end_byte());
    let slice = bytes
        .get(start..end.max(start))
        .and_then(|s| std::str::from_utf8(s).ok())
        .unwrap_or("");
    let cleaned = slice
        .trim()
        .trim_end_matches('{')
        .trim_end_matches(':')
        .trim();
    collapse_whitespace(cleaned)
}

/// Collect contiguous leading comments immediately preceding `node`.
fn preceding_doc_comment(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut comments = Vec::new();
    let mut cur = node.prev_sibling();
    let mut expected_end_row = node.start_position().row;

    while let Some(prev) = cur {
        let kind = prev.kind();
        if matches!(
            kind,
            "comment" | "line_comment" | "block_comment" | "attribute_item" | "decorator"
        ) {
            // Skip attributes/decorators while walking backwards to find doc comments above them.
            if matches!(kind, "attribute_item" | "decorator") {
                expected_end_row = prev.start_position().row;
                cur = prev.prev_sibling();
                continue;
            }
            let prev_end_row = prev.end_position().row;
            if expected_end_row.saturating_sub(prev_end_row) <= 1 {
                let text = node_text(prev, bytes).trim().to_string();
                if !text.is_empty() {
                    comments.push(text);
                }
                expected_end_row = prev.start_position().row;
                cur = prev.prev_sibling();
                continue;
            }
        }
        break;
    }

    if comments.is_empty() {
        None
    } else {
        comments.reverse();
        Some(comments.join("\n"))
    }
}

// ============================================================================
// Go Extraction
// ============================================================================

fn extract_go(
    root: Node<'_>,
    bytes: &[u8],
    imports: &mut Vec<String>,
    out: &mut Vec<SymbolNode>,
    packages: &mut Vec<Vec<String>>,
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        match child.kind() {
            "import_declaration" => {
                let mut paths = Vec::new();
                visit_named(child, |node| {
                    if node.kind() == "import_spec" {
                        if let Some(path) = node.child_by_field_name("path") {
                            paths.push(node_text(path, bytes).trim_matches(['"', '`']).to_string());
                        }
                    }
                });
                packages.push(paths);
                imports.push(collapse_whitespace(node_text(child, bytes)));
            }
            "type_declaration" => {
                let doc = preceding_doc_comment(child, bytes);
                let mut tc = child.walk();
                for spec in child.children(&mut tc) {
                    if spec.kind() == "type_spec" {
                        let Some(name_node) = spec.child_by_field_name("name") else {
                            continue;
                        };
                        let name = node_text(name_node, bytes).to_string();
                        let type_node = spec.child_by_field_name("type");
                        let (kind, children) = match type_node.map(|t| t.kind()) {
                            Some("interface_type") => {
                                let methods = type_node
                                    .map(|t| extract_go_interface_methods(t, bytes, &name))
                                    .unwrap_or_default();
                                (SymbolKind::Interface, methods)
                            }
                            Some("struct_type") => {
                                let fields = type_node
                                    .map(|t| extract_go_struct_fields(t, bytes, &name))
                                    .unwrap_or_default();
                                (SymbolKind::Struct, fields)
                            }
                            _ => (SymbolKind::Struct, Vec::new()),
                        };
                        let signature = match kind {
                            SymbolKind::Interface => format!("type {name} interface"),
                            SymbolKind::Struct => format!("type {name} struct"),
                            _ => format!("type {name}"),
                        };
                        out.push(SymbolNode {
                            java_method: None,
                            name: name.clone(),
                            qualified_name: name,
                            kind,
                            signature,
                            annotations: Vec::new(),
                            doc_comment: doc.clone(),
                            start_line: spec.start_position().row + 1,
                            end_line: spec.end_position().row + 1,
                            children,
                        });
                    }
                }
            }
            "function_declaration" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let body = child.child_by_field_name("body");
                out.push(SymbolNode {
                    java_method: None,
                    name: name.clone(),
                    qualified_name: name,
                    kind: SymbolKind::Function,
                    signature: signature_before_body(child, body, bytes),
                    annotations: Vec::new(),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
            "method_declaration" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let receiver_type = child
                    .child_by_field_name("receiver")
                    .and_then(|r| extract_go_receiver_type(r, bytes));
                let qualified_name = qualify(receiver_type.as_deref(), &name);
                let body = child.child_by_field_name("body");
                out.push(SymbolNode {
                    java_method: None,
                    name,
                    qualified_name,
                    kind: SymbolKind::Method,
                    signature: signature_before_body(child, body, bytes),
                    annotations: Vec::new(),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
            "const_declaration" | "var_declaration" => {
                let kind = if child.kind() == "const_declaration" {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Field
                };
                let doc = preceding_doc_comment(child, bytes);
                let mut sc = child.walk();
                for group in child.named_children(&mut sc) {
                    let mut c = group.walk();
                    if group.kind() == "var_spec_list" {
                        for spec in group.named_children(&mut c) {
                            go_bindings(spec, bytes, kind, &doc, out);
                        }
                    } else {
                        go_bindings(group, bytes, kind, &doc, out);
                    }
                }
            }
            _ => {}
        }
    }
}

fn go_bindings(
    spec: Node<'_>,
    bytes: &[u8],
    kind: SymbolKind,
    doc: &Option<String>,
    out: &mut Vec<SymbolNode>,
) {
    if !matches!(spec.kind(), "const_spec" | "var_spec") {
        return;
    }
    let mut cursor = spec.walk();
    for id in spec
        .children_by_field_name("name", &mut cursor)
        .filter(|n| n.kind() == "identifier")
    {
        let name = node_text(id, bytes);
        if name == "_" {
            continue;
        }
        out.push(SymbolNode {
            java_method: None,
            name: name.into(),
            qualified_name: name.into(),
            kind,
            signature: binding_signature(spec, spec.child_by_field_name("value"), bytes),
            annotations: Vec::new(),
            doc_comment: preceding_doc_comment(spec, bytes).or_else(|| doc.clone()),
            start_line: spec.start_position().row + 1,
            end_line: spec.end_position().row + 1,
            children: vec![],
        });
    }
}

fn extract_go_receiver_type(receiver: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut cursor = receiver.walk();
    for child in receiver.children(&mut cursor) {
        if child.kind() == "parameter_declaration" {
            if let Some(type_node) = child.child_by_field_name("type") {
                let raw = node_text(type_node, bytes).trim();
                let cleaned = raw.trim_start_matches('*').trim();
                let base = cleaned.split('[').next().unwrap_or(cleaned).trim();
                if !base.is_empty() {
                    return Some(base.to_string());
                }
            }
        }
    }
    None
}

fn extract_go_struct_fields(struct_node: Node<'_>, bytes: &[u8], parent: &str) -> Vec<SymbolNode> {
    let mut fields = Vec::new();
    let mut cursor = struct_node.walk();
    for child in struct_node.children(&mut cursor) {
        if child.kind() == "field_declaration_list" {
            let mut fc = child.walk();
            for f in child.children(&mut fc) {
                if f.kind() == "field_declaration" {
                    let mut names = f.walk();
                    for name_node in f
                        .children_by_field_name("name", &mut names)
                        .filter(|n| n.kind() == "field_identifier")
                    {
                        let name = node_text(name_node, bytes).to_string();
                        if name == "_" {
                            continue;
                        }
                        fields.push(SymbolNode {
                            java_method: None,
                            name: name.clone(),
                            qualified_name: qualify(Some(parent), &name),
                            kind: SymbolKind::Field,
                            signature: collapse_whitespace(node_text(f, bytes)),
                            annotations: Vec::new(),
                            doc_comment: preceding_doc_comment(f, bytes),
                            start_line: f.start_position().row + 1,
                            end_line: f.end_position().row + 1,
                            children: Vec::new(),
                        });
                    }
                }
            }
        }
    }
    fields
}

fn extract_go_interface_methods(
    iface_node: Node<'_>,
    bytes: &[u8],
    parent: &str,
) -> Vec<SymbolNode> {
    let mut methods = Vec::new();
    let mut cursor = iface_node.walk();
    for child in iface_node.children(&mut cursor) {
        if matches!(child.kind(), "method_elem" | "method_spec") {
            if let Some(name_node) = child.child_by_field_name("name") {
                let name = node_text(name_node, bytes).to_string();
                methods.push(SymbolNode {
                    java_method: None,
                    name: name.clone(),
                    qualified_name: qualify(Some(parent), &name),
                    kind: SymbolKind::Method,
                    signature: collapse_whitespace(node_text(child, bytes)),
                    annotations: Vec::new(),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
        }
    }
    methods
}

// ============================================================================
// Rust Extraction
// ============================================================================

fn extract_rust(
    node: Node<'_>,
    bytes: &[u8],
    parent: Option<&str>,
    imports: &mut Vec<String>,
    out: &mut Vec<SymbolNode>,
) {
    let mut deferred_impl_methods: Vec<(String, Vec<SymbolNode>)> = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "use_declaration" => {
                imports.push(collapse_whitespace(node_text(child, bytes)));
            }
            "struct_item" | "enum_item" | "trait_item" | "type_item" => {
                let kind = match child.kind() {
                    "enum_item" => SymbolKind::Enum,
                    "trait_item" => SymbolKind::Interface,
                    _ => SymbolKind::Struct,
                };
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let qualified_name = qualify(parent, &name);
                let body = child.child_by_field_name("body");
                let annotations = extract_rust_attributes(child, bytes);
                let doc_comment = preceding_doc_comment(child, bytes);
                let signature = signature_before_body(child, body, bytes);

                let mut children = Vec::new();
                if let Some(body_node) = body {
                    extract_rust_body_members(body_node, bytes, &qualified_name, &mut children);
                }

                out.push(SymbolNode {
                    java_method: None,
                    name,
                    qualified_name,
                    kind,
                    signature,
                    annotations,
                    doc_comment,
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children,
                });
            }
            "impl_item" => {
                let impl_type = child
                    .child_by_field_name("type")
                    .map(|t| {
                        let raw = node_text(t, bytes).trim();
                        raw.split('<').next().unwrap_or(raw).trim().to_string()
                    })
                    .unwrap_or_default();
                let impl_parent = qualify(parent, &impl_type);
                let mut methods = Vec::new();
                if let Some(body) = child.child_by_field_name("body") {
                    extract_rust_body_members(body, bytes, &impl_parent, &mut methods);
                }
                if !methods.is_empty() {
                    deferred_impl_methods.push((impl_parent, methods));
                }
            }
            "function_item" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let qualified_name = qualify(parent, &name);
                let body = child.child_by_field_name("body");
                out.push(SymbolNode {
                    java_method: None,
                    name,
                    qualified_name,
                    kind: if parent.is_some() {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    },
                    signature: signature_before_body(child, body, bytes),
                    annotations: extract_rust_attributes(child, bytes),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
            "const_item" | "static_item" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let qualified_name = qualify(parent, &name);
                out.push(SymbolNode {
                    java_method: None,
                    name,
                    qualified_name,
                    kind: SymbolKind::Constant,
                    signature: binding_signature(child, child.child_by_field_name("value"), bytes),
                    annotations: extract_rust_attributes(child, bytes),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
            "mod_item" => {
                if let Some(body) = child.child_by_field_name("body") {
                    let mod_name = child
                        .child_by_field_name("name")
                        .map(|n| node_text(n, bytes).to_string())
                        .unwrap_or_default();
                    let next_parent = qualify(parent, &mod_name);
                    extract_rust(body, bytes, Some(&next_parent), imports, out);
                }
            }
            _ => {}
        }
    }

    // Attach impl methods to their matching struct/enum when declared in the same scope,
    // otherwise emit them at the current scope with their qualified name (`Type.method`).
    for (impl_target, methods) in deferred_impl_methods {
        if let Some(owner) = out
            .iter_mut()
            .find(|s| s.qualified_name == impl_target || s.name == impl_target)
        {
            owner.children.extend(methods);
        } else {
            out.extend(methods);
        }
    }
}

fn extract_rust_body_members(
    body: Node<'_>,
    bytes: &[u8],
    parent: &str,
    out: &mut Vec<SymbolNode>,
) {
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        match child.kind() {
            "function_item" | "function_signature_item" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let body_node = child.child_by_field_name("body");
                out.push(SymbolNode {
                    java_method: None,
                    name: name.clone(),
                    qualified_name: qualify(Some(parent), &name),
                    kind: SymbolKind::Method,
                    signature: signature_before_body(child, body_node, bytes),
                    annotations: extract_rust_attributes(child, bytes),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
            "field_declaration" | "enum_variant" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, bytes).to_string();
                    out.push(SymbolNode {
                        java_method: None,
                        name: name.clone(),
                        qualified_name: qualify(Some(parent), &name),
                        kind: if child.kind() == "enum_variant" {
                            SymbolKind::Constant
                        } else {
                            SymbolKind::Field
                        },
                        signature: collapse_whitespace(
                            node_text(child, bytes).trim_end_matches(','),
                        ),
                        annotations: extract_rust_attributes(child, bytes),
                        doc_comment: preceding_doc_comment(child, bytes),
                        start_line: child.start_position().row + 1,
                        end_line: child.end_position().row + 1,
                        children: Vec::new(),
                    });
                }
            }
            _ => {}
        }
    }
}

fn extract_rust_attributes(node: Node<'_>, bytes: &[u8]) -> Vec<String> {
    let mut attrs = Vec::new();
    let mut cur = node.prev_sibling();
    while let Some(prev) = cur {
        if prev.kind() == "attribute_item" {
            attrs.push(collapse_whitespace(node_text(prev, bytes)));
            cur = prev.prev_sibling();
        } else if matches!(prev.kind(), "line_comment" | "block_comment") {
            cur = prev.prev_sibling();
        } else {
            break;
        }
    }
    attrs.reverse();
    attrs
}

// ============================================================================
// TypeScript / TSX / JavaScript Extraction
// ============================================================================

/// Iterative traversal for imports nested inside functions and control flow.
fn visit_named<'t>(root: Node<'t>, mut visit: impl FnMut(Node<'t>)) {
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if node.is_named() {
            visit(node);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

fn static_require(call: Node<'_>, bytes: &[u8]) -> Option<String> {
    let function = call.child_by_field_name("function")?;
    if function.kind() != "identifier" || node_text(function, bytes) != "require" {
        return None;
    }
    let args = call.child_by_field_name("arguments")?;
    let mut c = args.walk();
    let mut values = args.named_children(&mut c).filter(|n| !n.is_extra());
    let value = values.next()?;
    if value.kind() != "string" || values.next().is_some() {
        return None;
    }
    Some(format!("require({})", node_text(value, bytes)))
}

fn commonjs_export(
    statement: Node<'_>,
    bytes: &[u8],
    parent: Option<&str>,
    out: &mut Vec<SymbolNode>,
) {
    let Some(assign) = statement
        .named_child(0)
        .filter(|n| n.kind() == "assignment_expression")
    else {
        return;
    };
    let (Some(lhs), Some(rhs)) = (
        assign.child_by_field_name("left"),
        assign.child_by_field_name("right"),
    ) else {
        return;
    };
    if lhs.kind() != "member_expression" {
        return;
    }
    let Some(object) = lhs.child_by_field_name("object") else {
        return;
    };
    let owner = node_text(object, bytes)
        .split_whitespace()
        .collect::<String>();
    if !matches!(owner.as_str(), "exports" | "module.exports" | "module") {
        return;
    }
    let Some(prop) = lhs.child_by_field_name("property") else {
        return;
    };
    let name = node_text(prop, bytes);
    if owner == "module" && name != "exports" {
        return;
    }
    let kind = match rhs.kind() {
        "arrow_function" | "function_expression" | "generator_function" => SymbolKind::Function,
        "class" => SymbolKind::Class,
        _ => SymbolKind::Constant,
    };
    let signature = if let Some(body) = rhs.child_by_field_name("body") {
        signature_before_body(assign, Some(body), bytes)
    } else {
        binding_signature(assign, Some(rhs), bytes)
    };
    out.push(SymbolNode {
        java_method: None,
        name: name.into(),
        qualified_name: qualify(parent, &format!("{owner}.{name}")),
        kind,
        signature,
        annotations: vec![],
        doc_comment: preceding_doc_comment(statement, bytes),
        start_line: statement.start_position().row + 1,
        end_line: statement.end_position().row + 1,
        children: vec![],
    });
}

fn extract_ts_js(
    node: Node<'_>,
    bytes: &[u8],
    parent: Option<&str>,
    imports: &mut Vec<String>,
    out: &mut Vec<SymbolNode>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if parent.is_none() && node_text(child, bytes).contains("require") {
            visit_named(child, |n| {
                if n.kind() == "call_expression" {
                    if let Some(import) = static_require(n, bytes) {
                        imports.push(import);
                    }
                }
            });
        }
        match child.kind() {
            "import_statement" => {
                imports.push(collapse_whitespace(node_text(child, bytes)));
            }
            "expression_statement" => commonjs_export(child, bytes, parent, out),
            "export_statement" => {
                if child.child_by_field_name("source").is_some() {
                    imports.push(collapse_whitespace(node_text(child, bytes)));
                }
                let doc = preceding_doc_comment(child, bytes);
                let mut ec = child.walk();
                for inner in child.children(&mut ec) {
                    extract_ts_js_decl(inner, bytes, parent, doc.as_ref(), imports, out);
                }
            }
            _ => {
                let doc = preceding_doc_comment(child, bytes);
                extract_ts_js_decl(child, bytes, parent, doc.as_ref(), imports, out);
            }
        }
    }
}

fn extract_ts_js_decl(
    node: Node<'_>,
    bytes: &[u8],
    parent: Option<&str>,
    inherited_doc: Option<&String>,
    imports: &mut Vec<String>,
    out: &mut Vec<SymbolNode>,
) {
    match node.kind() {
        "class_declaration" | "abstract_class_declaration" => {
            let name = node
                .child_by_field_name("name")
                .map(|n| node_text(n, bytes).to_string())
                .unwrap_or_else(|| "<anonymous>".to_string());
            let qualified_name = qualify(parent, &name);
            let body = node.child_by_field_name("body");
            let mut children = Vec::new();
            if let Some(body_node) = body {
                extract_ts_js_class_members(body_node, bytes, &qualified_name, &mut children);
            }
            out.push(SymbolNode {
                java_method: None,
                name,
                qualified_name,
                kind: SymbolKind::Class,
                signature: signature_before_body(node, body, bytes),
                annotations: extract_ts_decorators(node, bytes),
                doc_comment: inherited_doc
                    .cloned()
                    .or_else(|| preceding_doc_comment(node, bytes)),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                children,
            });
        }
        "interface_declaration" => {
            let name = node
                .child_by_field_name("name")
                .map(|n| node_text(n, bytes).to_string())
                .unwrap_or_else(|| "<anonymous>".to_string());
            let qualified_name = qualify(parent, &name);
            let body = node.child_by_field_name("body");
            let mut children = Vec::new();
            if let Some(body_node) = body {
                extract_ts_js_class_members(body_node, bytes, &qualified_name, &mut children);
            }
            out.push(SymbolNode {
                java_method: None,
                name,
                qualified_name,
                kind: SymbolKind::Interface,
                signature: signature_before_body(node, body, bytes),
                annotations: Vec::new(),
                doc_comment: inherited_doc
                    .cloned()
                    .or_else(|| preceding_doc_comment(node, bytes)),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                children,
            });
        }
        "enum_declaration" => {
            let name = node
                .child_by_field_name("name")
                .map(|n| node_text(n, bytes).to_string())
                .unwrap_or_else(|| "<anonymous>".to_string());
            let qualified_name = qualify(parent, &name);
            let body = node.child_by_field_name("body");
            out.push(SymbolNode {
                java_method: None,
                name,
                qualified_name,
                kind: SymbolKind::Enum,
                signature: signature_before_body(node, body, bytes),
                annotations: Vec::new(),
                doc_comment: inherited_doc
                    .cloned()
                    .or_else(|| preceding_doc_comment(node, bytes)),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                children: Vec::new(),
            });
        }
        "type_alias_declaration" => {
            let name = node
                .child_by_field_name("name")
                .map(|n| node_text(n, bytes).to_string())
                .unwrap_or_else(|| "<anonymous>".to_string());
            let qualified_name = qualify(parent, &name);
            out.push(SymbolNode {
                java_method: None,
                name,
                qualified_name,
                kind: SymbolKind::Struct,
                signature: collapse_whitespace(node_text(node, bytes).trim_end_matches(';')),
                annotations: Vec::new(),
                doc_comment: inherited_doc
                    .cloned()
                    .or_else(|| preceding_doc_comment(node, bytes)),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                children: Vec::new(),
            });
        }
        "function_declaration" => {
            let name = node
                .child_by_field_name("name")
                .map(|n| node_text(n, bytes).to_string())
                .unwrap_or_else(|| "<anonymous>".to_string());
            let qualified_name = qualify(parent, &name);
            let body = node.child_by_field_name("body");
            out.push(SymbolNode {
                java_method: None,
                name,
                qualified_name,
                kind: SymbolKind::Function,
                signature: signature_before_body(node, body, bytes),
                annotations: Vec::new(),
                doc_comment: inherited_doc
                    .cloned()
                    .or_else(|| preceding_doc_comment(node, bytes)),
                start_line: node.start_position().row + 1,
                end_line: node.end_position().row + 1,
                children: Vec::new(),
            });
        }
        "lexical_declaration" | "variable_declaration" => {
            let is_const = node_text(node, bytes).trim_start().starts_with("const ");
            let mut vc = node.walk();
            for decl in node.children(&mut vc) {
                if decl.kind() == "variable_declarator" {
                    let Some(name_node) = decl.child_by_field_name("name") else {
                        continue;
                    };
                    if name_node.kind() != "identifier" {
                        continue;
                    }
                    let name = node_text(name_node, bytes).to_string();
                    let value = decl.child_by_field_name("value");
                    let is_fn = value.is_some_and(|v| {
                        matches!(v.kind(), "arrow_function" | "function_expression")
                    });
                    if is_fn {
                        let fn_body = value.and_then(|v| v.child_by_field_name("body"));
                        out.push(SymbolNode {
                            java_method: None,
                            name: name.clone(),
                            qualified_name: qualify(parent, &name),
                            kind: SymbolKind::Function,
                            signature: signature_before_body(node, fn_body, bytes),
                            annotations: Vec::new(),
                            doc_comment: inherited_doc
                                .cloned()
                                .or_else(|| preceding_doc_comment(node, bytes)),
                            start_line: node.start_position().row + 1,
                            end_line: node.end_position().row + 1,
                            children: Vec::new(),
                        });
                    } else if is_const {
                        out.push(SymbolNode {
                            java_method: None,
                            name: name.clone(),
                            qualified_name: qualify(parent, &name),
                            kind: SymbolKind::Constant,
                            signature: if node.named_child_count() > 1 {
                                format!("const {}", binding_signature(decl, value, bytes))
                            } else {
                                binding_signature(node, value, bytes)
                            },
                            annotations: Vec::new(),
                            doc_comment: inherited_doc
                                .cloned()
                                .or_else(|| preceding_doc_comment(node, bytes)),
                            start_line: node.start_position().row + 1,
                            end_line: node.end_position().row + 1,
                            children: Vec::new(),
                        });
                    }
                }
            }
        }
        "module" | "internal_module" => {
            if let Some(body) = node.child_by_field_name("body") {
                let ns_name = node
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_default();
                let next_parent = qualify(parent, &ns_name);
                extract_ts_js(body, bytes, Some(&next_parent), imports, out);
            }
        }
        _ => {}
    }
}

fn extract_ts_js_class_members(
    body: Node<'_>,
    bytes: &[u8],
    parent: &str,
    out: &mut Vec<SymbolNode>,
) {
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        match child.kind() {
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let body_node = child.child_by_field_name("body");
                out.push(SymbolNode {
                    java_method: None,
                    name: name.clone(),
                    qualified_name: qualify(Some(parent), &name),
                    kind: SymbolKind::Method,
                    signature: signature_before_body(child, body_node, bytes),
                    annotations: extract_ts_decorators(child, bytes),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
            "public_field_definition" | "field_definition" | "property_signature" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, bytes).to_string();
                    out.push(SymbolNode {
                        java_method: None,
                        name: name.clone(),
                        qualified_name: qualify(Some(parent), &name),
                        kind: SymbolKind::Field,
                        signature: collapse_whitespace(
                            node_text(child, bytes).trim_end_matches(';'),
                        ),
                        annotations: extract_ts_decorators(child, bytes),
                        doc_comment: preceding_doc_comment(child, bytes),
                        start_line: child.start_position().row + 1,
                        end_line: child.end_position().row + 1,
                        children: Vec::new(),
                    });
                }
            }
            _ => {}
        }
    }
}

fn extract_ts_decorators(node: Node<'_>, bytes: &[u8]) -> Vec<String> {
    let mut decs = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "decorator" {
            decs.push(collapse_whitespace(node_text(child, bytes)));
        }
    }
    decs
}

// ============================================================================
// Python Extraction
// ============================================================================

fn extract_python(node: Node<'_>, bytes: &[u8], parent: Option<&str>, out: &mut Vec<SymbolNode>) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "decorated_definition" => {
                let mut decorators = Vec::new();
                let mut inner_def = None;
                let mut dc = child.walk();
                for sub in child.children(&mut dc) {
                    if sub.kind() == "decorator" {
                        decorators.push(collapse_whitespace(node_text(sub, bytes)));
                    } else if matches!(sub.kind(), "class_definition" | "function_definition") {
                        inner_def = Some(sub);
                    }
                }
                if let Some(def_node) = inner_def {
                    extract_python_def(def_node, Some(child), decorators, bytes, parent, out);
                }
            }
            "class_definition" | "function_definition" => {
                extract_python_def(child, None, Vec::new(), bytes, parent, out);
            }
            "expression_statement" => {
                if let Some(assign) = child.child(0) {
                    if assign.kind() == "assignment" {
                        if let Some(left) = assign.child_by_field_name("left") {
                            if left.kind() == "identifier" {
                                let name = node_text(left, bytes).to_string();
                                let is_const = name.chars().all(|c| {
                                    c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
                                }) && name.chars().any(|c| c.is_ascii_uppercase());
                                if is_const || parent.is_some() {
                                    out.push(SymbolNode {
                                        java_method: None,
                                        name: name.clone(),
                                        qualified_name: qualify(parent, &name),
                                        kind: if is_const {
                                            SymbolKind::Constant
                                        } else {
                                            SymbolKind::Field
                                        },
                                        signature: binding_signature(
                                            assign,
                                            assign.child_by_field_name("right"),
                                            bytes,
                                        ),
                                        annotations: Vec::new(),
                                        doc_comment: preceding_doc_comment(child, bytes),
                                        start_line: child.start_position().row + 1,
                                        end_line: child.end_position().row + 1,
                                        children: Vec::new(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn extract_python_def(
    def_node: Node<'_>,
    outer_decorated: Option<Node<'_>>,
    decorators: Vec<String>,
    bytes: &[u8],
    parent: Option<&str>,
    out: &mut Vec<SymbolNode>,
) {
    let span_node = outer_decorated.unwrap_or(def_node);
    let name = def_node
        .child_by_field_name("name")
        .map(|n| node_text(n, bytes).to_string())
        .unwrap_or_else(|| "<anonymous>".to_string());
    let qualified_name = qualify(parent, &name);
    let body = def_node.child_by_field_name("body");
    let docstring = body
        .and_then(|b| extract_python_docstring(b, bytes))
        .or_else(|| preceding_doc_comment(span_node, bytes));

    let kind = if def_node.kind() == "class_definition" {
        SymbolKind::Class
    } else if parent.is_some() {
        SymbolKind::Method
    } else {
        SymbolKind::Function
    };

    let mut children = Vec::new();
    if def_node.kind() == "class_definition" {
        if let Some(body_node) = body {
            extract_python(body_node, bytes, Some(&qualified_name), &mut children);
        }
    }

    out.push(SymbolNode {
        java_method: None,
        name,
        qualified_name,
        kind,
        signature: signature_before_body(def_node, body, bytes),
        annotations: decorators,
        doc_comment: docstring,
        start_line: span_node.start_position().row + 1,
        end_line: span_node.end_position().row + 1,
        children,
    });
}

fn extract_python_docstring(body: Node<'_>, bytes: &[u8]) -> Option<String> {
    let first = body.named_child(0)?;
    if first.kind() == "expression_statement" {
        let expr = first.named_child(0)?;
        if expr.kind() == "string" {
            let raw = node_text(expr, bytes).trim();
            let stripped = raw
                .trim_start_matches("\"\"\"")
                .trim_end_matches("\"\"\"")
                .trim_start_matches("'''")
                .trim_end_matches("'''")
                .trim_start_matches('"')
                .trim_end_matches('"')
                .trim_start_matches('\'')
                .trim_end_matches('\'')
                .trim();
            if !stripped.is_empty() {
                return Some(stripped.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_initializers_are_compact_and_small_literals_survive() {
        let payload = "Ö".repeat(300);
        for (path, source) in [
            (
                "a.ts",
                format!("export const CONFIG: string = \"{payload}\";"),
            ),
            ("a.js", format!("const CONFIG = {{ value: '{payload}' }};")),
            (
                "a.java",
                format!("class A {{ static final String CONFIG = \"{payload}\"; }}"),
            ),
            ("a.go", format!("package p\nconst CONFIG = \"{payload}\"")),
            ("a.rs", format!("pub const CONFIG: &str = \"{payload}\";")),
            ("a.py", format!("CONFIG = '{payload}'")),
        ] {
            let idx = parse_file_index(path, &source);
            let item = crate::analysis::search::resolve_symbol(&idx, "CONFIG")
                .unwrap()
                .unwrap();
            assert!(
                item.signature.contains("CONFIG") && item.signature.ends_with("= ..."),
                "{path} {}",
                item.signature
            );
        }
        let java = parse_file_index(
            "a.java",
            &format!("class C {{ static final String S = \"ok\", CONFIG = \"{payload}\"; }}"),
        );
        let fields = &java.symbols[0].children;
        assert_eq!(fields[0].signature, "static final String S = \"ok\"");
        assert_eq!(fields[1].signature, "static final String CONFIG = ...");
        let small = parse_file_index("a.ts", "const PORT = 8080;");
        assert_eq!(small.symbols[0].signature, "const PORT = 8080");
    }
}

#[cfg(test)]
mod language_tests {
    use super::*;
    use crate::analysis::search::{flatten_symbols, resolve_symbol};

    #[test]
    fn grouped_go_declarations_include_each_nonblank_name() {
        let idx = parse_file_index(
            "a.go",
            r#"package p
type Point struct { X, Y int }
var a, b int
var (
 c, d = 1, 2
 e string
)
const (
 A, B = 1, 2
 _, C = 3, 4
)
"#,
        );
        let names: Vec<_> = flatten_symbols(&idx.symbols)
            .iter()
            .map(|s| s.qualified_name.as_str())
            .collect();
        assert_eq!(
            names,
            ["Point", "Point.X", "Point.Y", "a", "b", "c", "d", "e", "A", "B", "C"]
        );
    }

    #[test]
    fn rust_enum_variants_and_aliases_keep_module_paths() {
        let idx = parse_file_index(
            "lib.rs",
            r#"
            mod billing {
                enum State { Pending, Paid(String), Failed { code: usize } }
                pub type Result<T> = std::result::Result<T, State>;
            }
        "#,
        );
        for name in ["Pending", "Paid", "Failed"] {
            let s = resolve_symbol(&idx, &format!("billing.State.{name}"))
                .unwrap()
                .unwrap();
            assert_eq!(s.kind, SymbolKind::Constant);
        }
        let alias = resolve_symbol(&idx, "billing.Result").unwrap().unwrap();
        assert_eq!(alias.kind, SymbolKind::Struct);
        assert!(alias.signature.contains("std::result::Result<T, State>"));
    }

    #[test]
    fn typescript_barrels_and_static_commonjs_only() {
        let ts = parse_file_index(
            "index.ts",
            r#"
            export { Payment as Pay } from "./payment";
            export type { Item } from "./types";
            export * from "./models";
            export { local };
        "#,
        );
        assert_eq!(ts.imports.len(), 3);
        assert!(ts.imports[0].contains("./payment"));
        assert!(ts.imports[1].contains("./types"));
        assert!(ts.imports[2].contains("./models"));
        let js = parse_file_index(
            "index.js",
            r#"
            // require("fake")
            const notCode = "require('fake')";
            const { pay } = require("./payment");
            loader.require("ignore"); require(path);
            exports.charge = (id) => { return hidden(id); };
            module.exports.refund = function() { return require("./refund"); };
            module.exports = pay;
        "#,
        );
        assert_eq!(
            js.imports,
            ["require(\"./payment\")", "require(\"./refund\")"]
        );
        for key in ["exports.charge", "module.exports.refund"] {
            let s = resolve_symbol(&js, key).unwrap().unwrap();
            assert_eq!(s.kind, SymbolKind::Function);
            assert!(!s.signature.contains("return"));
        }
        assert!(resolve_symbol(&js, "module.exports").unwrap().is_some());
    }

    #[test]
    fn python_imports_in_control_flow_and_methods_are_collected_once() {
        let idx = parse_file_index(
            "service.py",
            r#"
import os
class Pay:
    def run(self):
        if ready:
            from .helpers import check
        def local():
            import billing as b
        # import fake
        text = "import fake"
"#,
        );
        assert_eq!(
            idx.imports,
            [
                "import os",
                "from .helpers import check",
                "import billing as b"
            ]
        );
        assert_eq!(idx.symbols[0].children.len(), 1);
    }
}
