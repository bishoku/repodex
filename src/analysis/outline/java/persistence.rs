//! File-local Java facts only. Entity names are resolved by the dependency
//! scan, since their mappings can change without the query blob changing.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, Default)]
pub(crate) struct Facts {
    pub entities: Vec<Entity>,
    pub queries: Vec<Query>,
    pub partial: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Entity {
    pub class: String,
    pub name: String,
    pub table: Option<String>,
    pub ids: Vec<String>,
    pub columns: Vec<(String, String)>,
    pub joins: Vec<String>,
    pub relations: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Query {
    pub owner: String,
    pub op: String,
    pub native: Vec<String>,
    pub roots: Vec<String>,
    pub properties: Vec<(String, String)>,
    pub joins: Vec<(String, String)>,
}

fn nodes(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut cursor = n.walk();
    let mut more = cursor.goto_first_child();
    std::iter::from_fn(move || {
        while more {
            let c = cursor.node();
            more = cursor.goto_next_sibling();
            if c.is_named() && !c.is_extra() {
                return Some(c);
            }
        }
        None
    })
}

fn field<'a>(n: Node<'_>, key: &str, b: &'a [u8]) -> &'a str {
    n.child_by_field_name(key)
        .map(|v| node_text(v, b))
        .unwrap_or("")
}

fn annotations(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    nodes(n)
        .filter(|c| c.kind() == "modifiers")
        .flat_map(nodes)
        .filter(|a| matches!(a.kind(), "annotation" | "marker_annotation"))
}

fn kind<'a>(n: Node<'_>, b: &'a [u8]) -> &'a str {
    field(n, "name", b).rsplit('.').next().unwrap_or("")
}

fn arg<'t>(a: Node<'t>, key: &str, b: &[u8]) -> Option<Node<'t>> {
    nodes(a.child_by_field_name("arguments")?).find_map(|v| {
        if v.kind() == "element_value_pair" {
            if field(v, "key", b) == key {
                v.child_by_field_name("value")
            } else {
                None
            }
        } else {
            (key == "value").then_some(v)
        }
    })
}

fn literal(n: Node<'_>, b: &[u8]) -> Option<String> {
    if n.kind() != "string_literal" {
        return None;
    }
    let s = node_text(n, b);
    let q = if s.starts_with("\"\"\"") {
        "\"\"\""
    } else {
        "\""
    };
    let mut chars = s.strip_prefix(q)?.strip_suffix(q)?.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            's' => out.push(' '),
            '\n' => {}
            c @ ('\\' | '"' | '\'') => out.push(c),
            _ => return None,
        }
    }
    Some(out)
}

fn value(a: Node<'_>, key: &str, b: &[u8]) -> Option<String> {
    literal(arg(a, key, b)?, b).filter(|s| !s.is_empty())
}

fn table(a: Node<'_>, b: &[u8]) -> Option<String> {
    let name = value(a, "name", b)?;
    Some(qualify(value(a, "schema", b).as_deref(), &name))
}

fn mapping(n: Node<'_>, owner: &str, b: &[u8]) -> Option<Entity> {
    let annotation = annotations(n).find(|&a| kind(a, b) == "Entity")?;
    let mut e = Entity {
        class: owner.into(),
        name: value(annotation, "name", b).unwrap_or_else(|| field(n, "name", b).into()),
        ..Default::default()
    };
    e.table = annotations(n)
        .find(|&a| kind(a, b) == "Table")
        .and_then(|a| table(a, b));
    for item in nodes(n.child_by_field_name("body")?) {
        let property = match item.kind() {
            "field_declaration" => {
                field(item.child_by_field_name("declarator")?, "name", b).to_owned()
            }
            "method_declaration" => {
                let name = field(item, "name", b);
                let Some(prop) = name.strip_prefix("get").or_else(|| name.strip_prefix("is"))
                else {
                    continue;
                };
                let mut chars = prop.chars();
                let Some(first) = chars.next() else { continue };
                format!("{}{}", first.to_ascii_lowercase(), chars.as_str())
            }
            _ => continue,
        };
        if annotations(item).any(|a| kind(a, b) == "Transient") {
            continue;
        }
        for a in annotations(item) {
            match kind(a, b) {
                "Id" => e.ids.push(property.clone()),
                "Column" | "JoinColumn" => {
                    if let Some(col) = value(a, "name", b) {
                        e.columns.push((property.clone(), col))
                    }
                }
                "JoinTable" => {
                    if let Some(t) = table(a, b) {
                        e.joins.push(t)
                    }
                }
                "ManyToOne" | "OneToOne" | "ManyToMany" | "OneToMany" => {
                    let ty = field(item, "type", b);
                    let dest = arg(a, "targetEntity", b)
                        .map(|v| node_text(v, b).trim_end_matches(".class"))
                        .unwrap_or_else(|| {
                            ty.rsplit(['<', ','])
                                .next()
                                .unwrap_or(ty)
                                .trim_end_matches('>')
                                .trim()
                        });
                    e.relations.insert(property.clone(), dest.into());
                }
                _ => {}
            }
        }
    }
    Some(e)
}

fn static_text(
    n: Node<'_>,
    b: &[u8],
    constants: &HashMap<&str, Node<'_>>,
    depth: usize,
    budget: &mut usize,
) -> Option<String> {
    if depth > 24 || *budget == 0 {
        return None;
    }
    *budget -= 1;
    match n.kind() {
        "string_literal" => literal(n, b),
        "identifier" => static_text(
            *constants.get(node_text(n, b))?,
            b,
            constants,
            depth + 1,
            budget,
        ),
        "parenthesized_expression" => {
            static_text(nodes(n).next()?, b, constants, depth + 1, budget)
        }
        "binary_expression" if field(n, "operator", b) == "+" => {
            let mut s = static_text(
                n.child_by_field_name("left")?,
                b,
                constants,
                depth + 1,
                budget,
            )?;
            s.push_str(&static_text(
                n.child_by_field_name("right")?,
                b,
                constants,
                depth + 1,
                budget,
            )?);
            (s.len() <= 65536).then_some(s)
        }
        _ => None,
    }
}

// Mask bind markers only outside literals, quoted identifiers and comments.
// Keep casts intact and reject expressions requiring runtime evaluation.
static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)'(?:''|[^'])*'|"(?:""|[^"])*"|--[^\n]*|/\*.*?\*/|::|:[\w$]+|\?[0-9]+|[\w$]+(?:\.[\w$]+)*|[(),]"#).unwrap()
});

fn analyze(sql: &str, native: bool, owner: String) -> Option<Query> {
    if sql.contains("#{") || sql.contains("${") || sql.len() > 65536 {
        return None;
    }
    let mut q = Query {
        owner,
        op: String::new(),
        native: vec![],
        roots: vec![],
        properties: vec![],
        joins: vec![],
    };
    if native {
        let normalized = TOKENS.replace_all(sql, |cap: &regex::Captures<'_>| {
            let s = &cap[0];
            if s != "::" && s.starts_with([':', '?']) {
                "?".to_owned()
            } else {
                s.to_owned()
            }
        });
        let index = parse_file_index("embedded.sql", &normalized);
        let statement = index.symbols.first()?;
        if index.incomplete
            || index.symbols.len() != 1
            || !matches!(
                statement.name.as_str(),
                "SELECT" | "UPDATE" | "INSERT" | "DELETE" | "MERGE"
            )
        {
            return None;
        }
        q.op = statement.name.clone();
        q.native = index.imports;
    } else {
        let words: Vec<_> = TOKENS
            .find_iter(sql)
            .map(|m| m.as_str())
            .filter(|s| !s.starts_with("--") && !s.starts_with("/*"))
            .collect();
        let first = words.first()?.to_ascii_uppercase();
        q.op = match first.as_str() {
            "FROM" => "SELECT".into(),
            "SELECT" | "UPDATE" | "DELETE" => first,
            _ => return None,
        };
        let mut aliases = HashMap::new();
        let mut depth = 0usize;
        for (i, word) in words.iter().enumerate() {
            if *word == "(" {
                depth += 1;
                continue;
            }
            if *word == ")" {
                depth = depth.saturating_sub(1);
                continue;
            }
            if depth != 0 {
                continue;
            }
            let join = word.eq_ignore_ascii_case("join");
            if !join && !word.eq_ignore_ascii_case("from") && !word.eq_ignore_ascii_case("update") {
                continue;
            }
            let mut pos = i + 1;
            if join && words.get(pos)?.eq_ignore_ascii_case("fetch") {
                pos += 1;
            }
            let entity = *words.get(pos)?;
            if join {
                if let Some((alias, prop)) = entity.split_once('.') {
                    if let Some(root) = aliases.get(alias) {
                        q.joins.push((String::from(*root), prop.into()));
                        continue;
                    }
                }
            }
            q.roots.push(entity.into());
            pos += 1;
            if words.get(pos).is_some_and(|v| v.eq_ignore_ascii_case("as")) {
                pos += 1;
            }
            if let Some(alias) = words.get(pos) {
                aliases.insert(*alias, entity);
            }
        }
        for token in words {
            if let Some((alias, prop)) = token.split_once('.') {
                if let Some(root) = aliases.get(alias) {
                    q.properties.push((String::from(*root), prop.into()));
                }
            }
        }
        q.properties.sort();
        q.properties.dedup();
        if q.roots.is_empty() {
            return None;
        }
    }
    Some(q)
}

struct Collector<'a, 't> {
    bytes: &'a [u8],
    constants: HashMap<&'a str, Node<'t>>,
    facts: &'a mut Facts,
    remaining: &'a mut usize,
}

impl<'t> Collector<'_, 't> {
    fn add(&mut self, expr: Node<'t>, native: bool, owner: &str, out: &mut Vec<SymbolNode>) {
        if self.facts.queries.len() >= 256 || *self.remaining == 0 {
            self.facts.partial = true;
            return;
        }
        let Some(sql) = static_text(expr, self.bytes, &self.constants, 0, &mut 128) else {
            return;
        };
        if sql.len() > *self.remaining || sql.len() > 65536 {
            self.facts.partial = true;
            return;
        }
        *self.remaining -= sql.len();
        let Some(q) = analyze(&sql, native, owner.into()) else {
            return;
        };
        let prefix = if native { "SQL" } else { "JPQL" };
        let ordinal = out
            .iter()
            .filter(|s| {
                s.kind == SymbolKind::Function
                    && s.name == q.op
                    && s.qualified_name.starts_with(&format!("{owner}.{prefix}."))
            })
            .count();
        let location = self
            .constants
            .get(node_text(expr, self.bytes))
            .copied()
            .unwrap_or(expr);
        let targets = if native {
            q.native.join(", ")
        } else {
            q.roots.join(", ")
        };
        out.push(SymbolNode {
            java_method: None,
            name: q.op.clone(),
            qualified_name: format!("{owner}.{prefix}.{}[{ordinal}]", q.op),
            kind: SymbolKind::Function,
            signature: format!("{prefix} {} {targets}", q.op)
                .chars()
                .take(512)
                .collect(),
            annotations: vec![],
            doc_comment: None,
            start_line: location.start_position().row + 1,
            end_line: location.end_position().row + 1,
            children: vec![],
        });
        self.facts.queries.push(q);
    }

    fn annotated(&mut self, n: Node<'t>, owner: &str, out: &mut Vec<SymbolNode>) {
        for annotation in annotations(n) {
            visit_named(annotation, |a| {
                if a.kind() != "annotation" {
                    return;
                }
                let b = self.bytes;
                let (key, native) = match kind(a, b) {
                    "Query" => (
                        "value",
                        arg(a, "nativeQuery", b).is_some_and(|flag| node_text(flag, b) == "true"),
                    ),
                    "NativeQuery" => ("value", true),
                    "NamedQuery" => ("query", false),
                    "NamedNativeQuery" => ("query", true),
                    _ => return,
                };
                for key in [key, "countQuery"] {
                    if let Some(expr) = arg(a, key, b) {
                        self.add(expr, native, owner, out)
                    }
                }
            });
        }
    }
}

fn scan(
    n: Node<'_>,
    b: &[u8],
    symbols: &mut [SymbolNode],
    facts: &mut Facts,
    remaining: &mut usize,
) {
    for class in nodes(n).filter(|n| {
        matches!(
            n.kind(),
            "class_declaration"
                | "record_declaration"
                | "interface_declaration"
                | "enum_declaration"
        )
    }) {
        let Some(body) = class.child_by_field_name("body") else {
            continue;
        };
        let Some(sym) = symbols
            .iter_mut()
            .find(|s| s.name == field(class, "name", b))
        else {
            continue;
        };
        if let Some(entity) = mapping(class, &sym.qualified_name, b) {
            facts.entities.push(entity)
        }
        let mut constants = HashMap::new();
        for item in
            nodes(body).filter(|v| matches!(v.kind(), "field_declaration" | "constant_declaration"))
        {
            if field(item, "type", b) != "String" {
                continue;
            }
            let mods = nodes(item)
                .find(|v| v.kind() == "modifiers")
                .map(|v| node_text(v, b))
                .unwrap_or("");
            if item.kind() != "constant_declaration"
                && !(mods.contains("static") && mods.contains("final"))
            {
                continue;
            }
            for decl in nodes(item).filter(|v| v.kind() == "variable_declarator") {
                if let Some(val) = decl.child_by_field_name("value") {
                    constants.insert(field(decl, "name", b), val);
                }
            }
        }
        let mut collector = Collector {
            bytes: b,
            constants,
            facts,
            remaining,
        };
        collector.annotated(class, &sym.qualified_name, &mut sym.children);
        let mut methods = sym.children.iter_mut().filter(|s| s.java_method.is_some());
        for method in nodes(body)
            .filter(|m| matches!(m.kind(), "method_declaration" | "constructor_declaration"))
        {
            let Some(member) = methods.next() else { break };
            let owner = member.lookup_name();
            collector.annotated(method, &owner, &mut member.children);
            if let Some(block) = method
                .child_by_field_name("body")
                .filter(|v| node_text(*v, b).contains("create"))
            {
                // A local or parameter can hide a static constant. Conservatively
                // skip that binding for the whole method rather than guessing.
                let mut hidden = Vec::new();
                if !collector.constants.is_empty() {
                    visit_named(method, |v| {
                        if matches!(
                            v.kind(),
                            "formal_parameter" | "variable_declarator" | "spread_parameter"
                        ) {
                            if let Some(binding) =
                                collector.constants.remove_entry(field(v, "name", b))
                            {
                                hidden.push(binding);
                            }
                        }
                    });
                }
                visit_named(block, |call| {
                    if call.kind() != "method_invocation" {
                        return;
                    }
                    let native = match field(call, "name", b) {
                        "createNativeQuery" => true,
                        "createQuery" => false,
                        _ => return,
                    };
                    if let Some(expr) = call
                        .child_by_field_name("arguments")
                        .and_then(|args| nodes(args).next())
                    {
                        collector.add(expr, native, &owner, &mut member.children);
                    }
                });
                collector.constants.extend(hidden);
            }
        }
        scan(body, b, &mut sym.children, facts, remaining);
    }
}

pub(crate) fn extract(
    root: Node<'_>,
    source: &str,
    symbols: &mut [SymbolNode],
) -> Option<Box<Facts>> {
    if !source.contains("Query") && !source.contains("Queries") && !source.contains("Entity") {
        return None;
    }
    let mut facts = Facts::default();
    scan(root, source.as_bytes(), symbols, &mut facts, &mut 524288);
    (facts.partial || !facts.entities.is_empty() || !facts.queries.is_empty())
        .then(|| Box::new(facts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::search::{find_symbols_overlapping_range, resolve_symbol};

    #[test]
    fn native_and_count_queries_keep_owner_and_ranges() {
        let idx = parse_file_index(
            "R.java",
            r#"interface R {
 @Query(value = """
 SELECT * FROM pay.orders
 WHERE id = ?1 AND owner = :owner
 """, countQuery="SELECT count(*) FROM pay.orders", nativeQuery=true)
 Object find(long id);
 Object find(String id);
}"#,
        );
        let sel = "R.find(long).SQL.SELECT[0]";
        let q = resolve_symbol(&idx, sel).unwrap().unwrap();
        assert_eq!((q.start_line, q.end_line), (2, 5));
        assert_eq!(q.signature, "SQL SELECT READ SELECT pay.orders");
        assert!(resolve_symbol(&idx, "R.find(long).SQL.SELECT[1]")
            .unwrap()
            .is_some());
        assert_eq!(
            find_symbols_overlapping_range(&idx.symbols, 4, 4),
            ["R.find(long)", sel]
        );
        assert!(resolve_symbol(&idx, "R.find").is_err());
    }

    #[test]
    fn shadowing_and_cycles_do_not_create_table_matches() {
        let idx = parse_file_index(
            "R.java",
            r#"class R {
          static final String SQL = "SELECT * FROM wrong";
          static final String LOOP = LOOP;
          void run(String SQL) {
            em.createNativeQuery(SQL);
            em.createNativeQuery(LOOP);
          }
        }"#,
        );
        assert!(idx.java.unwrap().persistence.is_none());
    }

    #[test]
    fn constants_and_calls_exclude_dynamic_queries() {
        let idx = parse_file_index(
            "R.java",
            r#"class R {
 static final String QUERY = "SELECT * " + "FROM app.codes";
 @NativeQuery(QUERY) Object read(){return null;}
 void run(String dynamic){
  em.createNativeQuery("DELETE FROM pay.a WHERE id=?1");
  session.createQuery("from Order o join fetch o.items");
  em.createNativeQuery("SELECT * FROM "+dynamic);
  String fake="SELECT * FROM fake";
  em.createNativeQuery("SELECT * FROM #{#entityName}");
 }
}"#,
        );
        assert_eq!(
            resolve_symbol(&idx, "R.read.SQL.SELECT[0]")
                .unwrap()
                .unwrap()
                .start_line,
            2
        );
        let p = idx.java.unwrap().persistence.unwrap();
        assert_eq!(p.queries.len(), 3);
        assert_eq!(p.queries[1].native, ["WRITE DELETE pay.a"]);
        assert_eq!(p.queries[2].joins, [("Order".into(), "items".into())]);
    }

    #[test]
    fn mappings_and_named_queries() {
        let idx = parse_file_index(
            "A.java",
            r#"import javax.persistence.*;
@Entity(name="Purchase") @Table(schema="pay",name="orders")
@NamedNativeQueries({@NamedNativeQuery(name="a",query="SELECT * FROM pay.orders"),
@NamedNativeQuery(name="b",query="UPDATE pay.orders SET x=1")})
@NamedQuery(name="recent",query="select p from Purchase p")
class A {
 @Id @Column(name="order_id") Long id;
 @Transient @Column(name="ignore_me") String obsolete;
 @ManyToOne @JoinColumn(name="user_id") User customer;
 @ManyToMany @JoinTable(name="order_lines") List<Line> lines;
 @Column(name="created_at") Date getCreated(){return null;}
}"#,
        );
        let p = idx.java.unwrap().persistence.unwrap();
        let e = &p.entities[0];
        assert_eq!(e.name, "Purchase");
        assert_eq!(e.table.as_deref(), Some("pay.orders"));
        assert_eq!(e.columns.len(), 3);
        assert_eq!(e.columns[2], ("created".into(), "created_at".into()));
        assert_eq!(e.relations["lines"], "Line");
        assert_eq!(e.joins, ["order_lines"]);
        assert_eq!(p.queries.len(), 3);
    }

    #[test]
    fn jpql_writes_and_native_parameter_lexing() {
        for (sql, op) in [
            ("UPDATE com.acme.Order o SET o.x=:value", "UPDATE"),
            ("DELETE FROM com.acme.Order o WHERE o.id=?1", "DELETE"),
        ] {
            let q = analyze(sql, false, "run".into()).unwrap();
            assert_eq!(q.roots, ["com.acme.Order"]);
            assert_eq!(q.op, op);
        }
        let q = analyze(
            "SELECT ':id', '?1' FROM t WHERE x=:x AND id IN (:ids) -- :no",
            true,
            "read".into(),
        )
        .unwrap();
        assert_eq!(q.native, ["READ SELECT t"]);
    }
}
