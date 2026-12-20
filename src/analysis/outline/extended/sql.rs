//! Index complete top-level statements. Only relation positions denote tables:
//! field qualifiers, aliases and function names can all be object_reference nodes too.
use super::*;
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy)]
struct Statement<'t> {
    op: &'static str,
    target: Option<Node<'t>>,
    bulk: bool,
}

fn classify(stmt: Node<'_>) -> Option<Statement<'_>> {
    for node in children(stmt) {
        let mut bulk = false;
        let (op, target) = match node.kind() {
            "select" | "set_operation" => ("SELECT", None),
            "insert" if child(node, "keyword_insert").is_some() => {
                bulk = child(node, "keyword_values").is_some()
                    && !stmt.has_error()
                    && children(stmt).all(|n| n.kind() == "insert")
                    && children(node).all(|n| {
                        matches!(
                            n.kind(),
                            "keyword_insert"
                                | "keyword_into"
                                | "object_reference"
                                | "keyword_values"
                                | "list"
                        )
                    });
                ("INSERT", Some(child(node, "object_reference")?))
            }
            "update" => (
                "UPDATE",
                Some(child(child(node, "relation")?, "object_reference")?),
            ),
            "delete" => (
                "DELETE",
                Some(child(child(stmt, "from")?, "object_reference")?),
            ),
            "keyword_merge" => ("MERGE", Some(child(stmt, "object_reference")?)),
            // An EXPLAIN describes a plan, not an ordinary write statement.
            "keyword_explain" => return None,
            _ => continue,
        };
        return Some(Statement { op, target, bulk });
    }
    None
}

#[derive(Default)]
struct Sources<'s> {
    scope: Vec<&'s str>,
    reads: Vec<&'s str>,
    writes: Vec<(&'static str, &'s str)>,
    complex: bool,
    incomplete: bool,
}

impl<'s> Sources<'s> {
    fn walk(&mut self, idx: &Index<'s>, n: Node<'_>, target: Option<Node<'_>>, depth: usize) {
        if depth > 96 {
            self.incomplete = true;
            return;
        }
        let saved = self.scope.len();
        let mut recursive = false;
        for c in children(n) {
            match c.kind() {
                "keyword_recursive" => recursive = true,
                "statement" => {
                    let nested = classify(c);
                    let dest = nested.and_then(|d| d.target);
                    if let (Some(d), Some(t)) = (nested, dest) {
                        self.writes.push((d.op, idx.text(t)));
                    }
                    self.walk(idx, c, dest, depth + 1);
                }
                "cte" => {
                    let Some(id) = child(c, "identifier") else {
                        continue;
                    };
                    let name = idx.text(id);
                    if recursive {
                        self.scope.push(name);
                    }
                    self.walk(idx, c, target, depth + 1);
                    if !recursive {
                        self.scope.push(name);
                    }
                }
                "object_reference"
                    if Some(c) != target && matches!(n.kind(), "relation" | "statement") =>
                {
                    let table = idx.text(c);
                    if !self
                        .scope
                        .iter()
                        .any(|alias| alias.eq_ignore_ascii_case(table))
                    {
                        self.reads.push(table);
                    }
                }
                "invocation" | "binary_expression" | "subquery" => {
                    self.complex = true;
                    self.walk(idx, c, target, depth + 1);
                }
                "object_reference" | "literal" | "comment" => {}
                _ if c.named_child_count() > 0 => self.walk(idx, c, target, depth + 1),
                _ => {}
            }
        }
        self.scope.truncate(saved);
    }
}

// Only resolve flat statements. Nested scopes, star expansion and output
// aliases require lineage information that the current snapshot cannot prove.
fn columns(
    stmt: Node<'_>,
    idx: &Index<'_>,
    target: Option<Node<'_>>,
    labels: &mut BTreeSet<String>,
) {
    let mut tables = Vec::new();
    let mut fields = Vec::new();
    let mut aliases = Vec::new();
    let mut ambiguous = false;
    visit_named(stmt, |n| {
        if ambiguous {
            return;
        }
        match n.kind() {
            "statement" if n != stmt => ambiguous = true,
            "cte" | "subquery" | "set_operation" | "keyword_merge" => ambiguous = true,
            "relation" => {
                if let Some(t) = child(n, "object_reference") {
                    let table = idx.text(t);
                    let alias = n
                        .child_by_field_name("alias")
                        .map(|a| idx.text(a))
                        .unwrap_or_else(|| table.rsplit('.').next().unwrap_or(table));
                    tables.push((alias, table));
                } else {
                    ambiguous = true
                }
            }
            "term" => {
                if let Some(a) = n.child_by_field_name("alias") {
                    aliases.push(idx.text(a))
                }
            }
            "field" | "column" => fields.push(n),
            _ => {}
        }
        ambiguous |= tables.len() > 32 || fields.len() > 512 || aliases.len() > 128;
    });
    if ambiguous {
        return;
    }
    if let Some(t) = target {
        if tables.is_empty() {
            let table = idx.text(t);
            tables.push((table.rsplit('.').next().unwrap_or(table), table))
        }
    }
    let same = |a: &str, b: &str| {
        if a.contains('"') || b.contains('"') {
            a == b
        } else {
            a.eq_ignore_ascii_case(b)
        }
    };
    for f in fields {
        let Some(parent) = f.parent() else { continue };
        let insert = f.kind() == "column" && parent.parent().is_some_and(|p| p.kind() == "insert");
        let write = insert
            || parent.kind() == "assignment" && parent.child_by_field_name("left") == Some(f);
        let Some(id) = f
            .child_by_field_name("name")
            .or_else(|| child(f, "identifier"))
        else {
            continue;
        };
        let col = idx.text(id);
        let table = if write {
            let Some(t) = target else { continue };
            idx.text(t)
        } else if let Some(q) = child(f, "object_reference") {
            let prefix = idx.text(q);
            let mut matched = tables
                .iter()
                .filter(|(alias, t)| same(alias, prefix) || same(t, prefix));
            let Some((_, table)) = matched.next() else {
                continue;
            };
            if matched.next().is_some() {
                continue;
            }
            *table
        } else {
            if tables.len() != 1 || aliases.iter().any(|a| same(a, col)) {
                continue;
            }
            tables[0].1
        };
        if col.len() + table.len() <= 512 {
            let role = if write { "WRITE" } else { "READ" };
            labels.insert(format!("{role} COLUMN {table}.{col}"));
        }
    }
}

impl Index<'_> {
    pub(super) fn sql(
        &mut self,
        root: Node<'_>,
        imports: &mut Vec<String>,
        out: &mut Vec<SymbolNode>,
        sql_refs: &mut Vec<(String, usize)>,
    ) {
        let mut refs = BTreeSet::new();
        let mut counts = HashMap::new();
        let mut previous = None;
        for stmt in children(root) {
            if refs.len() > 2048 {
                self.incomplete = true;
                break;
            }
            if stmt.kind() != "statement" {
                previous = None;
                continue;
            }
            let mut sources = Sources::default();
            let Some(statement) = classify(stmt) else {
                previous = None;
                self.ddl(stmt, out);
                // Include underlying view sources but never walk routine bodies.
                for view in children(stmt).filter(|n| {
                    matches!(
                        n.kind(),
                        "create_view" | "create_materialized_view" | "create_table"
                    )
                }) {
                    sources.walk(self, view, None, 0);
                }
                self.incomplete |= sources.incomplete;
                for source in sources.reads {
                    refs.insert(format!("READ SELECT {source}"));
                }
                continue;
            };
            let Statement { op, target, bulk } = statement;
            sources.walk(self, stmt, target, 0);
            self.incomplete |= sources.incomplete;
            let table = target
                .map(|t| self.text(t))
                .or_else(|| sources.reads.first().copied())
                .unwrap_or("");
            let mut labels = BTreeSet::new();
            for (op, table) in sources.writes {
                labels.insert(format!("WRITE {op} {table}"));
            }
            if target.is_some() {
                labels.insert(format!("WRITE {op} {table}"));
            }
            for source in &sources.reads {
                let label = if op == "MERGE" {
                    "READ MERGE"
                } else {
                    "READ SELECT"
                };
                labels.insert(format!("{label} {source}"));
            }
            refs.extend(labels.iter().cloned());
            // Group adjacent VALUES statements only. INSERT SELECT and scalar
            // subqueries retain independent selectors and source ranges.
            let simple = bulk && !sources.complex && sources.reads.is_empty();
            if simple {
                if let Some((last, count)) = previous {
                    if last == table {
                        let ordinal = out.len() - 1;
                        let sym = out.last_mut().unwrap();
                        sym.end_line = stmt.end_position().row + 1;
                        sym.signature = format!("INSERT INTO {table} ({} statements)", count + 1);
                        if sql_refs.len() < 4097
                            && child(stmt, "insert")
                                .and_then(|n| child(n, "list"))
                                .is_some_and(|n| child(n, "column").is_some())
                        {
                            columns(stmt, self, target, &mut labels);
                            for label in labels {
                                if sql_refs.len() >= 4097 {
                                    break;
                                }
                                if !sql_refs
                                    .iter()
                                    .rev()
                                    .take_while(|(_, s)| *s == ordinal)
                                    .any(|(l, _)| l == &label)
                                {
                                    sql_refs.push((label, ordinal))
                                }
                            }
                        }
                        previous = Some((last, count + 1));
                        continue;
                    }
                }
            }
            previous = None;
            if self.remaining == 0 {
                self.incomplete = true;
                continue;
            }
            let ordinal = counts.entry((table, op)).or_insert(0usize);
            let name = format!("{op}[{ordinal}]");
            *ordinal += 1;
            let mut signature = match op {
                "SELECT" => "SELECT".to_string(),
                "DELETE" => format!("DELETE FROM {table}"),
                "UPDATE" => format!("UPDATE {table}"),
                _ => format!("{op} INTO {table}"),
            };
            if !sources.reads.is_empty() {
                signature.push_str(if op == "SELECT" { " FROM " } else { " READS " });
                signature.push_str(&sources.reads.join(", "));
            }
            if let Some(mut sym) = self.symbol(stmt, table, &name, Kind::Function, signature) {
                if sql_refs.len() < 4097 {
                    if !stmt.has_error() {
                        columns(stmt, self, target, &mut labels);
                    }
                    sql_refs.extend(
                        labels
                            .into_iter()
                            .take(4097 - sql_refs.len())
                            .map(|label| (label, out.len())),
                    );
                }
                sym.name = op.into();
                out.push(sym);
                if simple {
                    previous = Some((table, 1usize));
                }
            }
        }
        // Dependency labels are deduplicated separately from statement symbols.
        self.incomplete |= refs.len() > 2048;
        imports.extend(refs.into_iter().take(2048));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_joins_and_nested_sources() {
        let idx = parse_file_index(
            "a.sql",
            r#"
WITH active AS (SELECT id FROM pay.orders),
     recent AS (SELECT id FROM active)
SELECT r.id FROM recent r JOIN pay.users u ON u.id=r.id
WHERE EXISTS (SELECT 1 FROM audit.log l WHERE l.id=r.id);
SELECT * FROM active UNION ALL SELECT * FROM pay.users;
CREATE VIEW v AS SELECT * FROM pay.orders;
"#,
        );
        assert_eq!(
            idx.imports,
            [
                "READ SELECT active",
                "READ SELECT audit.log",
                "READ SELECT pay.orders",
                "READ SELECT pay.users"
            ]
        );
        assert_eq!(idx.symbols[0].start_line, 2);
        assert_eq!(idx.symbols[0].end_line, 5);
        assert_eq!(idx.symbols[1].qualified_name, "active.SELECT[0]");
        assert_eq!(idx.symbols[2].qualified_name, "v");
    }

    #[test]
    fn cte_names_are_local_and_do_not_hide_qualified_tables() {
        let idx = parse_file_index(
            "a.sql",
            "WITH t AS (SELECT * FROM app.t) SELECT x.id FROM t x JOIN app.y y ON x.id=y.id;",
        );
        assert_eq!(idx.imports, ["READ SELECT app.t", "READ SELECT app.y"]);
        let idx = parse_file_index(
            "a.sql",
            "WITH RECURSIVE r AS (SELECT * FROM base UNION ALL SELECT * FROM r) SELECT * FROM r;",
        );
        assert_eq!(idx.imports, ["READ SELECT base"]);
    }

    #[test]
    fn ignore_comments_literals_and_routine_bodies() {
        let idx = parse_file_index(
            "a.sql",
            r#"
-- UPDATE ignored SET x=1;
SELECT 'DELETE FROM secret' FROM "Pay"."Items";
CREATE FUNCTION f() RETURNS int AS $$ SELECT 1 FROM internal_table $$ LANGUAGE SQL;
"#,
        );
        assert_eq!(idx.imports, [r#"READ SELECT "Pay"."Items""#]);
        assert_eq!(idx.symbols.len(), 2);
        assert!(!idx.symbols[0].signature.contains("secret"));
    }

    #[test]
    fn writes_and_aliases() {
        let idx = parse_file_index(
            "x.sql",
            r#"
UPDATE pay.a SET x=(SELECT max(x) FROM b) WHERE id=2;
INSERT INTO pay.a(id) SELECT id FROM b;
DELETE FROM pay.a WHERE id IN (SELECT id FROM b);
MERGE INTO pay.a t USING b s ON t.id=s.id WHEN MATCHED THEN UPDATE SET x=s.x;
UPDATE pay.a SET x=1;
SELECT 1;
"#,
        );
        assert_eq!(
            idx.symbols
                .iter()
                .map(|s| s.qualified_name.as_str())
                .collect::<Vec<_>>(),
            [
                "pay.a.UPDATE[0]",
                "pay.a.INSERT[0]",
                "pay.a.DELETE[0]",
                "pay.a.MERGE[0]",
                "pay.a.UPDATE[1]",
                "SELECT[0]"
            ]
        );
        assert_eq!(
            idx.imports,
            [
                "READ MERGE b",
                "READ SELECT b",
                "WRITE DELETE pay.a",
                "WRITE INSERT pay.a",
                "WRITE MERGE pay.a",
                "WRITE UPDATE pay.a"
            ]
        );
    }

    #[test]
    fn bulk_values_stay_compact_without_swallowing_other_statements() {
        let mut sql = "INSERT INTO t VALUES ('sensitive');\n".repeat(5000);
        sql.push_str("INSERT INTO t SELECT * FROM u;\nINSERT INTO t VALUES (2);\nDELETE FROM t;");
        let idx = parse_file_index("x.sql", &sql);
        assert!(!idx.incomplete);
        assert_eq!(idx.symbols.len(), 4);
        assert_eq!(idx.symbols[0].end_line, 5000);
        assert_eq!(idx.symbols[0].signature, "INSERT INTO t (5000 statements)");
        assert_eq!(idx.symbols[2].qualified_name, "t.INSERT[2]");
        assert_eq!(
            idx.imports,
            ["READ SELECT u", "WRITE DELETE t", "WRITE INSERT t"]
        );
        assert!(!format!("{idx:?}").contains("sensitive"));
    }
}
