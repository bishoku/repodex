//! Structural indexes only. Never evaluate templates, expand aliases or resolve XML entities.
use super::*;
use SupportedLanguage as Lang;
use SymbolKind as Kind;

fn children(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    // Avoid repeated indexed lookup on wide mappings and declaration lists.
    let mut cursor = n.walk();
    let mut more = cursor.goto_first_child();
    std::iter::from_fn(move || {
        while more {
            let node = cursor.node();
            more = cursor.goto_next_sibling();
            if node.is_named() {
                return Some(node);
            }
        }
        None
    })
}

fn child<'a>(n: Node<'a>, kind: &str) -> Option<Node<'a>> {
    children(n).find(|c| c.kind() == kind)
}

struct Index<'a> {
    bytes: &'a [u8],
    remaining: usize,
    incomplete: bool,
}

pub(super) fn extract(
    lang: Lang,
    root: Node<'_>,
    bytes: &[u8],
    imports: &mut Vec<String>,
    out: &mut Vec<SymbolNode>,
) -> bool {
    let mut idx = Index {
        bytes,
        remaining: 2048,
        incomplete: false,
    };
    match lang {
        Lang::Yaml | Lang::Xml => idx.data(root, "", 0, out),
        Lang::Sql => idx.sql(root, out),
        _ => idx.code(root, "", 0, imports, out),
    }
    idx.incomplete
}

impl<'a> Index<'a> {
    fn text(&self, n: Node<'_>) -> &'a str {
        node_text(n, self.bytes)
    }

    fn reserve(&mut self, depth: usize, prefix: &str) -> bool {
        if self.remaining == 0 || depth > 48 || prefix.len() > 512 {
            self.incomplete = true;
            return false;
        }
        true
    }

    fn symbol(
        &mut self,
        n: Node<'_>,
        prefix: &str,
        name: &str,
        kind: Kind,
        signature: String,
    ) -> Option<SymbolNode> {
        if name.is_empty() || name.len() + prefix.len() > 512 || self.remaining == 0 {
            self.incomplete = true;
            return None;
        }
        self.remaining -= 1;
        let qualified_name = if prefix.is_empty() || name.starts_with('[') {
            format!("{prefix}{name}")
        } else {
            format!("{prefix}.{name}")
        };
        let end = n.end_position();
        Some(SymbolNode {
            java_method: None,
            name: name.to_owned(),
            qualified_name,
            kind,
            signature: signature.chars().take(512).collect(),
            annotations: vec![],
            doc_comment: None,
            start_line: n.start_position().row + 1,
            end_line: end.row + usize::from(end.column != 0),
            children: vec![],
        })
    }

    fn data(&mut self, n: Node<'_>, prefix: &str, depth: usize, out: &mut Vec<SymbolNode>) {
        if !self.reserve(depth, prefix) {
            return;
        }
        let multi = n.kind() == "stream"
            && children(n)
                .filter(|c| c.kind() == "document")
                .nth(1)
                .is_some();
        let mut counts = std::collections::HashMap::new();
        let mut pos = 0;
        for c in children(n) {
            if self.remaining == 0 {
                self.incomplete = true;
                break;
            }
            let (name, body) = match c.kind() {
                "element" => {
                    let Some(tag) = c.named_child(0) else {
                        continue;
                    };
                    let Some(key) = child(tag, "Name") else {
                        continue;
                    };
                    let label = self.text(key);
                    let id = children(tag)
                        .filter(|a| a.kind() == "Attribute")
                        .find_map(|a| {
                            matches!(self.text(child(a, "Name")?), "name" | "id")
                                .then(|| child(a, "AttValue"))
                                .flatten()
                        });
                    let key = match id {
                        Some(v) => format!("{}[{}]", label, self.text(v).trim_matches(['"', '\''])),
                        None => label.to_owned(),
                    };
                    let count = counts.entry(key.clone()).or_insert(0);
                    let name = if *count == 0 {
                        key
                    } else {
                        format!("{key}[{count}]")
                    };
                    *count += 1;
                    (name, child(c, "content"))
                }
                "block_mapping_pair" | "flow_pair" => {
                    let Some(key) = c.child_by_field_name("key") else {
                        continue;
                    };
                    let raw = self.text(key).trim_matches(['"', '\'']);
                    let name = if raw.contains(['.', '[', ']']) {
                        format!("[{raw:?}]")
                    } else {
                        raw.to_owned()
                    };
                    (name, c.child_by_field_name("value"))
                }
                "block_sequence_item" | "flow_node"
                    if matches!(n.kind(), "block_sequence" | "flow_sequence") =>
                {
                    pos += 1;
                    (format!("[{}]", pos - 1), Some(c))
                }
                "document" if n.kind() == "stream" && multi => {
                    pos += 1;
                    (format!("[{}]", pos - 1), Some(c))
                }
                "document" | "block_node" | "flow_node" | "block_mapping" | "block_sequence"
                | "flow_sequence" | "flow_mapping" => {
                    self.data(c, prefix, depth + 1, out);
                    continue;
                }
                _ => continue,
            };
            if let Some(mut sym) = self.symbol(c, prefix, &name, Kind::Field, name.clone()) {
                if let Some(body) = body {
                    self.data(body, &sym.qualified_name, depth + 1, &mut sym.children)
                }
                if !sym.children.is_empty() {
                    sym.kind = Kind::Struct;
                }
                out.push(sym);
            }
        }
    }

    fn sql(&mut self, root: Node<'_>, out: &mut Vec<SymbolNode>) {
        for stmt in children(root).filter(|n| n.kind() == "statement") {
            for ddl in children(stmt) {
                let kind = match ddl.kind() {
                    "create_table" | "create_view" | "create_materialized_view" | "alter_table" => {
                        Kind::Struct
                    }
                    "create_function" | "create_procedure" | "create_trigger" => Kind::Function,
                    "create_index" => Kind::Constant,
                    _ => continue,
                };
                let reference = if ddl.kind() == "create_index" {
                    child(ddl, "identifier")
                } else {
                    child(ddl, "object_reference")
                };
                let Some(reference) = reference else { continue };
                let full = self.text(reference);
                let (prefix, name) = full.rsplit_once('.').unwrap_or(("", full));
                let sig = format!("{} {full}", ddl.kind().replace('_', " ").to_uppercase());
                let Some(mut sym) = self.symbol(ddl, prefix, name, kind, sig) else {
                    continue;
                };
                if let Some(cols) = child(ddl, "column_definitions") {
                    for col in children(cols).filter(|c| c.kind() == "column_definition") {
                        let Some(key) = col.child_by_field_name("name") else {
                            continue;
                        };
                        let name = self.text(key);
                        let ty = col
                            .child_by_field_name("type")
                            .map(|t| self.text(t))
                            .unwrap_or("");
                        if let Some(field) = self.symbol(
                            col,
                            &sym.qualified_name,
                            name,
                            Kind::Field,
                            format!("{name} {ty}"),
                        ) {
                            sym.children.push(field)
                        }
                    }
                }
                out.push(sym);
            }
        }
    }
    fn code(
        &mut self,
        n: Node<'_>,
        prefix: &str,
        depth: usize,
        imports: &mut Vec<String>,
        out: &mut Vec<SymbolNode>,
    ) {
        if !self.reserve(depth, prefix) {
            return;
        }
        let mut owner = prefix.to_owned();
        for c in children(n) {
            if self.remaining == 0 {
                self.incomplete = true;
                break;
            }
            let mut name = c.child_by_field_name("name").map(|id| self.text(id));
            let kind = match c.kind() {
                "package_header" => {
                    if let Some(id) = child(c, "qualified_identifier") {
                        owner = self.text(id).to_owned()
                    }
                    continue;
                }
                "namespace_declaration" | "file_scoped_namespace_declaration" => {
                    if let Some(ns) = name {
                        let path = qualify((!prefix.is_empty()).then_some(prefix), ns);
                        self.code(c, &path, depth + 1, imports, out)
                    }
                    continue;
                }
                "import" | "using_directive" => {
                    imports.push(collapse_whitespace(self.text(c)));
                    continue;
                }
                "class_parameters"
                | "primary_constructor"
                | "declaration_list"
                | "enum_member_declaration_list" => {
                    self.code(c, &owner, depth + 1, imports, out);
                    continue;
                }
                "class_parameter" => {
                    if !self
                        .text(c)
                        .split_whitespace()
                        .any(|v| matches!(v, "var" | "val"))
                    {
                        continue;
                    }
                    Kind::Field
                }
                "field_declaration" => {
                    if let Some(vars) = child(c, "variable_declaration") {
                        for var in children(vars).filter(|v| v.kind() == "variable_declarator") {
                            if let Some(id) = var.child_by_field_name("name") {
                                let kind = if children(c)
                                    .any(|m| m.kind() == "modifier" && self.text(m) == "const")
                                {
                                    Kind::Constant
                                } else {
                                    Kind::Field
                                };
                                if let Some(field) = self.symbol(
                                    c,
                                    &owner,
                                    self.text(id),
                                    kind,
                                    self.text(id).to_owned(),
                                ) {
                                    out.push(field)
                                }
                            }
                        }
                    }
                    continue;
                }
                "class_declaration"
                    if c.children(&mut c.walk())
                        .any(|node| node.kind() == "interface") =>
                {
                    Kind::Interface
                }
                "class_declaration" if child(c, "enum_class_body").is_some() => Kind::Enum,
                "class_declaration" | "object_declaration" => Kind::Class,
                "companion_object" => {
                    name = Some(
                        child(c, "identifier")
                            .map(|v| self.text(v))
                            .unwrap_or("Companion"),
                    );
                    Kind::Class
                }
                "secondary_constructor" => {
                    name = Some("constructor");
                    Kind::Method
                }
                "record_declaration"
                    if c.children(&mut c.walk())
                        .any(|node| node.kind() == "struct") =>
                {
                    Kind::Struct
                }
                "record_declaration" => Kind::Class,
                "struct_declaration" | "type_alias" => Kind::Struct,
                "interface_declaration" => Kind::Interface,
                "enum_declaration" => Kind::Enum,
                "enum_entry" | "enum_member_declaration" => Kind::Constant,
                "method_declaration" | "constructor_declaration" => Kind::Method,
                "function_declaration" => {
                    if n.kind() == "source_file" {
                        Kind::Function
                    } else {
                        Kind::Method
                    }
                }
                "property_declaration" => {
                    if name.is_none() {
                        name = child(c, "variable_declaration")
                            .and_then(|v| child(v, "identifier"))
                            .map(|id| self.text(id))
                    }
                    Kind::Field
                }
                _ => continue,
            };
            let Some(name) = name.or_else(|| child(c, "identifier").map(|id| self.text(id))) else {
                continue;
            };
            let body = c.child_by_field_name("body").or_else(|| {
                children(c).find(|v| {
                    matches!(
                        v.kind(),
                        "class_body"
                            | "enum_class_body"
                            | "function_body"
                            | "accessor_list"
                            | "arrow_expression_clause"
                    )
                })
            });
            let sig = if c.kind() == "property_declaration" {
                signature_before_body(
                    c,
                    body.or_else(|| c.children(&mut c.walk()).find(|v| v.kind() == "=")),
                    self.bytes,
                )
            } else {
                signature_before_body(c, body, self.bytes)
            };
            let Some(mut sym) = self.symbol(c, &owner, name, kind, sig) else {
                continue;
            };
            sym.doc_comment = preceding_doc_comment(c, self.bytes);
            for attr in children(c) {
                match attr.kind() {
                    "attribute_list" => sym.annotations.push(self.text(attr).to_owned()),
                    "modifiers" => sym.annotations.extend(
                        children(attr)
                            .filter(|a| a.kind() == "annotation")
                            .map(|a| self.text(a).to_owned()),
                    ),
                    "primary_constructor" => self.code(
                        attr,
                        &sym.qualified_name,
                        depth + 1,
                        imports,
                        &mut sym.children,
                    ),
                    _ => {}
                }
            }
            if let Some(body) = body.filter(|b| {
                matches!(
                    b.kind(),
                    "class_body"
                        | "enum_class_body"
                        | "declaration_list"
                        | "enum_member_declaration_list"
                )
            }) {
                self.code(
                    body,
                    &sym.qualified_name,
                    depth + 1,
                    imports,
                    &mut sym.children,
                );
            }
            out.push(sym);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::search::flatten_symbols;

    #[test]
    fn structured_selectors_hide_values_and_bound_large_inputs() {
        let index = parse_file_index(
            "app.yml",
            "# config\napp:\n  a.b: secret-value\n  ports: [80, 443]\n---\napp: {key: yes}\n",
        );
        let symbols = flatten_symbols(&index.symbols);
        assert!(!format!("{symbols:?}").contains("secret-value"));
        for name in [r#"[0].app["a.b"]"#, "[0].app.ports[1]", "[1].app.key"] {
            assert!(
                symbols.iter().any(|s| s.qualified_name == name),
                "{name}: {symbols:?}"
            );
        }
        let large = parse_file_index("a.xml", &format!("<x>{}</x>", "<item/>".repeat(3000)));
        assert!(large.incomplete);
        assert_eq!(flatten_symbols(&large.symbols).len(), 2048);
    }

    #[test]
    fn ambiguous_symbols_and_over_limit_indexes_require_line_reads() {
        use crate::analysis::search::resolve_symbol;
        let idx = parse_file_index("x.cs", "class X { void Run(int x) {} void Run() {} }");
        assert!(resolve_symbol(&idx, "X.Run").is_err());
        let xml = format!("{}{}", "<node>".repeat(60), "</node>".repeat(60));
        let idx = parse_file_index("deep.xml", &xml);
        assert!(idx.incomplete);
        assert!(resolve_symbol(&idx, "node").is_err());
        let text = parse_file_index("readme.md", "# title");
        assert_eq!(text.language, "text");
        assert!(text.symbols.is_empty());
    }

    #[test]
    fn declarations_and_nested_types() {
        for (path, source, names) in [
            ("A.cs",
"namespace Pay { [Test] public record A(int X) { int x,y; public string Name {get;set;} class B {} } }",
vec!["Pay.A.x","Pay.A.y","Pay.A.Name","Pay.A.B"]),
            ("B.kt",
"package pay\n@Service\ndata class B(val id:Int) {\n companion object {\n fun create() = B(1)\n }\n}\nfun B.run() = id\n",
vec!["pay.B.id","pay.B.Companion.create","pay.run"]),
            ("x.sql",
"CREATE VIEW v AS SELECT * FROM t; CREATE INDEX ix ON t(id); CREATE FUNCTION f() RETURNS int AS $$ SELECT 1 $$ LANGUAGE SQL; CREATE PROCEDURE p() LANGUAGE SQL AS $$ SELECT 1 $$;",
vec!["v","ix","f","p"]),
        ] {
            let idx=parse_file_index(path,source);
            let symbols=flatten_symbols(&idx.symbols);
            for name in names {assert!(symbols.iter().any(|s|s.qualified_name==name),"{name}: {symbols:?}");}
        }
    }
}
