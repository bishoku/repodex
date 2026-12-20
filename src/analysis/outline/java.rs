//! File-local Java facts. No classpath, type inference or repository paths.
pub(crate) mod persistence;
pub(crate) mod spring;
use super::*;
use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct JavaFile {
    pub(crate) spring: Option<Box<spring::Facts>>,
    pub(crate) persistence: Option<Box<persistence::Facts>>,
    pub package: Option<String>,
    pub imports: Vec<JavaImport>,
    pub inheritance: HashMap<String, Parents>,
}

#[derive(Debug, Clone)]
pub struct JavaImport {
    pub path: String,
    pub is_static: bool,
    pub wildcard: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Parents {
    pub extends: Vec<String>,
    pub implements: Vec<String>,
}

fn path(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    let name = node
        .named_children(&mut cursor)
        .find(|n| matches!(n.kind(), "identifier" | "scoped_identifier"))?;
    Some(type_text(name, bytes))
}

// Read leaf tokens instead of splitting text on commas or spaces. Generic
// arguments, annotated types and nested arrays can contain both.
fn type_text(node: Node<'_>, bytes: &[u8]) -> String {
    let mut text = String::new();
    let mut cursor = node.walk();
    loop {
        let n = cursor.node();
        if !matches!(
            n.kind(),
            "annotation" | "marker_annotation" | "line_comment" | "block_comment"
        ) {
            if cursor.goto_first_child() {
                continue;
            }
            text.push_str(node_text(n, bytes));
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return text;
            }
        }
    }
}

fn parameter_type(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    match node.kind() {
        "formal_parameter" => {
            let mut ty = type_text(node.child_by_field_name("type")?, bytes);
            if let Some(dim) = node.child_by_field_name("dimensions") {
                ty.push_str(&type_text(dim, bytes));
            }
            Some(ty)
        }
        "spread_parameter" => {
            let mut cursor = node.walk();
            let ty = node.named_children(&mut cursor).find(|n| {
                !matches!(
                    n.kind(),
                    "modifiers"
                        | "annotation"
                        | "marker_annotation"
                        | "line_comment"
                        | "block_comment"
                        | "variable_declarator"
                )
            })?;
            Some(format!("{}...", type_text(ty, bytes)))
        }
        _ => None,
    }
}

pub(crate) fn parameters(node: Node<'_>, bytes: &[u8]) -> String {
    let Some(params) = node.child_by_field_name("parameters") else {
        return "()".into();
    };
    let mut cursor = params.walk();
    let types = params
        .named_children(&mut cursor)
        .filter_map(|n| parameter_type(n, bytes))
        .collect::<Vec<_>>();
    format!("({})", types.join(","))
}

fn parents(node: Node<'_>, bytes: &[u8]) -> Parents {
    let mut result = Parents::default();
    let mut cursor = node.walk();
    for clause in node.named_children(&mut cursor) {
        let targets = match clause.kind() {
            "superclass" | "extends_interfaces" => &mut result.extends,
            "super_interfaces" => &mut result.implements,
            _ => continue,
        };
        let mut c = clause.walk();
        for item in clause.named_children(&mut c).filter(|n| !n.is_extra()) {
            if item.kind() == "type_list" {
                let mut list = item.walk();
                targets.extend(
                    item.named_children(&mut list)
                        .filter(|n| !n.is_extra())
                        .map(|n| type_text(n, bytes)),
                );
            } else {
                targets.push(type_text(item, bytes));
            }
        }
    }
    result
}

fn record_fields(node: Node<'_>, bytes: &[u8], owner: &str, children: &mut Vec<SymbolNode>) {
    let Some(params) = node.child_by_field_name("parameters") else {
        return;
    };
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        let name_node = param.child_by_field_name("name").or_else(|| {
            let mut c = param.walk();
            let declarator = param
                .named_children(&mut c)
                .find(|n| n.kind() == "variable_declarator")?;
            declarator.child_by_field_name("name")
        });
        let Some(id) = name_node else { continue };
        let name = node_text(id, bytes).to_owned();
        children.push(SymbolNode {
            qualified_name: qualify(Some(owner), &name),
            name,
            kind: SymbolKind::Field,
            signature: collapse_whitespace(node_text(param, bytes)),
            annotations: extract_java_annotations(param, bytes),
            doc_comment: preceding_doc_comment(param, bytes),
            start_line: param.start_position().row + 1,
            end_line: param.end_position().row + 1,
            children: Vec::new(),
            java_method: None,
        });
    }
}

fn mark_overloads(children: &mut [SymbolNode]) {
    let mut counts = HashMap::new();
    for child in children.iter().filter(|c| c.java_method.is_some()) {
        *counts.entry(child.name.clone()).or_insert(0usize) += 1;
    }
    for child in children {
        if let Some(method) = &mut child.java_method {
            method.overloaded = counts[&child.name] > 1;
        }
    }
}

pub(super) fn extract_java(
    node: Node<'_>,
    bytes: &[u8],
    parent: Option<&str>,
    imports: &mut Vec<String>,
    out: &mut Vec<SymbolNode>,
    facts: &mut JavaFile,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "package_declaration" => facts.package = path(child, bytes),
            "import_declaration" => {
                if let Some(path) = path(child, bytes) {
                    let mut c = child.walk();
                    let is_static = child.children(&mut c).any(|n| n.kind() == "static");
                    let wildcard = child.children(&mut c).any(|n| n.kind() == "asterisk");
                    facts.imports.push(JavaImport {
                        path,
                        is_static,
                        wildcard,
                    });
                }
                imports.push(collapse_whitespace(node_text(child, bytes)));
            }
            "class_declaration"
            | "record_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "annotation_type_declaration" => {
                let kind = match child.kind() {
                    "interface_declaration" | "annotation_type_declaration" => {
                        SymbolKind::Interface
                    }
                    "enum_declaration" => SymbolKind::Enum,
                    _ => SymbolKind::Class,
                };
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<anonymous>".to_string());
                let qualified_name = qualify(parent, &name);
                let body = child.child_by_field_name("body");
                let annotations = extract_java_annotations(child, bytes);
                let doc_comment = preceding_doc_comment(child, bytes);
                let signature = signature_before_body(child, body, bytes);

                let bases = parents(child, bytes);
                if !bases.extends.is_empty() || !bases.implements.is_empty() {
                    facts.inheritance.insert(qualified_name.clone(), bases);
                }
                let mut children = Vec::new();
                if child.kind() == "record_declaration" {
                    record_fields(child, bytes, &qualified_name, &mut children);
                }
                if let Some(body_node) = body {
                    extract_java(
                        body_node,
                        bytes,
                        Some(&qualified_name),
                        imports,
                        &mut children,
                        facts,
                    );
                    mark_overloads(&mut children);
                }

                spring::collect(child, bytes, &qualified_name, &children, facts);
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
            "enum_constant" => {
                let Some(id) = child.child_by_field_name("name") else {
                    continue;
                };
                let name = node_text(id, bytes).to_owned();
                out.push(SymbolNode {
                    qualified_name: qualify(parent, &name),
                    name,
                    kind: SymbolKind::Constant,
                    signature: signature_before_body(
                        child,
                        child.child_by_field_name("body"),
                        bytes,
                    ),
                    annotations: extract_java_annotations(child, bytes),
                    doc_comment: preceding_doc_comment(child, bytes),
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                    java_method: None,
                });
            }
            "method_declaration"
            | "constructor_declaration"
            | "annotation_type_element_declaration" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, bytes).to_string())
                    .unwrap_or_else(|| "<init>".to_string());
                let qualified_name = qualify(parent, &name);
                let body = child.child_by_field_name("body");
                let annotations = extract_java_annotations(child, bytes);
                let doc_comment = preceding_doc_comment(child, bytes);
                let signature = signature_before_body(child, body, bytes);

                out.push(SymbolNode {
                    java_method: Some(Box::new(crate::models::JavaMethod {
                        parameters: parameters(child, bytes),
                        overloaded: false,
                    })),
                    name,
                    qualified_name,
                    kind: SymbolKind::Method,
                    signature,
                    annotations,
                    doc_comment,
                    start_line: child.start_position().row + 1,
                    end_line: child.end_position().row + 1,
                    children: Vec::new(),
                });
            }
            "field_declaration" | "constant_declaration" => {
                let text = node_text(child, bytes);
                let is_const = child.kind() == "constant_declaration"
                    || (text.contains("static") && text.contains("final"));
                let kind = if is_const {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Field
                };
                let annotations = extract_java_annotations(child, bytes);
                let doc_comment = preceding_doc_comment(child, bytes);
                // A Java field declaration can bind multiple variables. Keep
                // shared modifiers and type, but summarize each value separately.
                let prefix = child
                    .child_by_field_name("declarator")
                    .map(|first| {
                        collapse_whitespace(
                            std::str::from_utf8(&bytes[child.start_byte()..first.start_byte()])
                                .unwrap_or(""),
                        )
                    })
                    .unwrap_or_default();

                let mut c = child.walk();
                for sub in child.children(&mut c) {
                    if sub.kind() == "variable_declarator" {
                        if let Some(name_node) = sub.child_by_field_name("name") {
                            let name = node_text(name_node, bytes).to_string();
                            let qualified_name = qualify(parent, &name);
                            out.push(SymbolNode {
                                java_method: None,
                                name,
                                qualified_name,
                                kind,
                                signature: format!(
                                    "{} {}",
                                    prefix,
                                    binding_signature(sub, sub.child_by_field_name("value"), bytes)
                                )
                                .trim()
                                .to_owned(),
                                annotations: annotations.clone(),
                                doc_comment: doc_comment.clone(),
                                start_line: child.start_position().row + 1,
                                end_line: child.end_position().row + 1,
                                children: Vec::new(),
                            });
                        }
                    }
                }
            }
            "enum_body" => {
                extract_java(child, bytes, parent, imports, out, facts);
            }
            "enum_body_declarations" => {
                extract_java(child, bytes, parent, imports, out, facts);
            }
            _ => {}
        }
    }
}

fn extract_java_annotations(node: Node<'_>, bytes: &[u8]) -> Vec<String> {
    let mut anns = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "modifiers" {
            let mut mc = child.walk();
            for m in child.children(&mut mc) {
                if matches!(m.kind(), "marker_annotation" | "annotation") {
                    anns.push(collapse_whitespace(node_text(m, bytes)));
                }
            }
        }
    }
    anns
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::search::resolve_symbol;

    #[test]
    fn package_imports_and_inheritance_are_scoped_to_the_declaration() {
        let idx = parse_file_index(
            "Service.java",
            r#"
            package com.acme.pay;
            import java.util.Map;
            import static com.acme.Flags.*;
            interface Runner extends A, B<Integer> {}
            class Service extends Base<String> implements Runner, Observer<Item> {
                class Inner implements Runnable {}
            }
        "#,
        );
        let facts = idx.java.as_ref().unwrap();
        assert_eq!(facts.package.as_deref(), Some("com.acme.pay"));
        assert_eq!(facts.imports[0].path, "java.util.Map");
        assert!(!facts.imports[0].is_static);
        assert_eq!(facts.imports[1].path, "com.acme.Flags");
        assert!(facts.imports[1].is_static && facts.imports[1].wildcard);
        assert_eq!(facts.inheritance["Runner"].extends, ["A", "B<Integer>"]);
        assert_eq!(facts.inheritance["Service"].extends, ["Base<String>"]);
        assert_eq!(
            facts.inheritance["Service"].implements,
            ["Runner", "Observer<Item>"]
        );
        assert_eq!(facts.inheritance["Service.Inner"].implements, ["Runnable"]);
        assert_eq!(
            resolve_symbol(&idx, "com.acme.pay.Service.Inner")
                .unwrap()
                .unwrap()
                .qualified_name,
            "Service.Inner"
        );
    }

    #[test]
    fn enum_record_and_annotation_members_use_existing_kinds() {
        let idx = parse_file_index(
            "State.java",
            r#"
            enum State {
                OPEN, CLOSED(2) { public void run() { hidden(); } };
                void reset() {}
            }
            record Request(@Valid String id, int count, String... tags) {}
            @interface Retry { int attempts() default 3; }
        "#,
        );
        for (name, kind) in [
            ("State.OPEN", SymbolKind::Constant),
            ("State.CLOSED", SymbolKind::Constant),
            ("State.reset", SymbolKind::Method),
            ("Request.id", SymbolKind::Field),
            ("Request.count", SymbolKind::Field),
            ("Request.tags", SymbolKind::Field),
            ("Retry.attempts()", SymbolKind::Method),
        ] {
            let sym = resolve_symbol(&idx, name)
                .unwrap()
                .unwrap_or_else(|| panic!("{name}"));
            assert_eq!(sym.kind, kind);
            assert!(!sym.signature.contains("hidden"));
        }
        assert!(resolve_symbol(&idx, "Retry.attempts")
            .unwrap()
            .unwrap()
            .signature
            .contains("default 3"));
    }

    #[test]
    fn overload_keys_preserve_generics_arrays_and_varargs() {
        let idx = parse_file_index(
            "C.java",
            r#"
          class C {
            C() {}
            C(String x) {}
            void save(@Valid final Map<String, List<@Valid Foo>> items, int ids[]) {}
            void save(String... labels) {}
            void save() {}
            class Nested { void save() {} }
          }
        "#,
        );
        for key in [
            "C.C()",
            "C.C(String)",
            "C.save(Map<String,List<Foo>>,int[])",
            "C.save(String...)",
            "C.save()",
        ] {
            assert_eq!(
                resolve_symbol(&idx, key)
                    .unwrap()
                    .unwrap_or_else(|| panic!("{key}"))
                    .lookup_name(),
                key
            );
        }
        assert!(resolve_symbol(&idx, "C.save(Object)").unwrap().is_none());
        assert!(resolve_symbol(&idx, "save()").is_err());
        assert!(resolve_symbol(&idx, "C.C").is_err());
        assert_eq!(
            resolve_symbol(&idx, "C").unwrap().unwrap().kind,
            SymbolKind::Class
        );
    }
}
