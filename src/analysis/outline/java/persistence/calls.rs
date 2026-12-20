//! Resolve only explicitly typed receivers and file-local, static SQL expressions.
use super::*;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq)]
enum Receiver {
    Template,
    Named,
    Client,
    Connection,
    Statement,
}

impl Receiver {
    fn resolve(ty: &str, imports: &[JavaImport]) -> Option<Self> {
        let (package, name) = ty.rsplit_once('.').unwrap_or(("", ty));
        let (expected, receiver) = match name {
            "JdbcTemplate" | "JdbcOperations" => ("org.springframework.jdbc.core", Self::Template),
            "NamedParameterJdbcTemplate" | "NamedParameterJdbcOperations" => {
                ("org.springframework.jdbc.core.namedparam", Self::Named)
            }
            "JdbcClient" => ("org.springframework.jdbc.core.simple", Self::Client),
            "Connection" => ("java.sql", Self::Connection),
            "Statement" => ("java.sql", Self::Statement),
            _ => return None,
        };
        if !package.is_empty() {
            return (package == expected).then_some(receiver);
        }
        let mut wildcard = false;
        for import in imports.iter().filter(|i| !i.is_static) {
            if import.wildcard {
                wildcard |= import.path == expected;
            } else if let Some((pkg, simple)) = import.path.rsplit_once('.') {
                if simple == name {
                    return (pkg == expected).then_some(receiver);
                }
            }
        }
        wildcard.then_some(receiver)
    }

    fn accepts(self, name: &str) -> bool {
        match self {
            Self::Template | Self::Named => matches!(
                name,
                "query"
                    | "queryForObject"
                    | "queryForList"
                    | "queryForMap"
                    | "queryForRowSet"
                    | "queryForStream"
                    | "update"
                    | "batchUpdate"
                    | "execute"
            ),
            Self::Client => name == "sql",
            Self::Connection => name == "prepareStatement",
            Self::Statement => matches!(
                name,
                "executeQuery" | "executeUpdate" | "executeLargeUpdate" | "execute" | "addBatch"
            ),
        }
    }
}

struct Local<'a, 't> {
    name: &'a str,
    start: usize,
    receiver: Option<Receiver>,
    value: Option<Node<'t>>,
}

pub(super) struct Scope<'a, 't> {
    class: &'a str,
    imports: &'a [JavaImport],
    pub(super) constants: HashMap<&'a str, Node<'t>>,
    fields: HashMap<&'a str, Receiver>,
    locals: Vec<Local<'a, 't>>,
    assigned: HashSet<&'a str>,
    method: std::ops::Range<usize>,
}

impl<'a, 't> Scope<'a, 't> {
    pub(super) fn new(class: &'a str, imports: &'a [JavaImport]) -> Self {
        Self {
            class,
            imports,
            constants: HashMap::new(),
            fields: HashMap::new(),
            locals: vec![],
            assigned: HashSet::new(),
            method: 0..0,
        }
    }

    pub(super) fn fields(&mut self, item: Node<'t>, b: &'a [u8]) {
        if let Some(receiver) = Receiver::resolve(field(item, "type", b), self.imports) {
            for d in nodes(item).filter(|d| d.kind() == "variable_declarator") {
                self.fields.insert(field(d, "name", b), receiver);
            }
        }
    }

    fn local(&self, name: &str, pos: usize) -> Option<&Local<'a, 't>> {
        // References inside a field initializer cannot see method locals.
        if !self.method.contains(&pos) {
            return None;
        }
        self.locals
            .iter()
            .rev()
            .find(|v| v.name == name && v.start <= pos)
    }

    pub(super) fn initializer(&self, expr: Node<'t>, b: &[u8]) -> Option<Node<'t>> {
        let name = node_text(expr, b);
        let key = match expr.kind() {
            "identifier" => {
                if let Some(local) = self.local(name, expr.start_byte()) {
                    return local.value;
                }
                name
            }
            "field_access" => {
                let (prefix, key) = name.split_once('.')?;
                if prefix != "this" && prefix != self.class {
                    return None;
                }
                key
            }
            _ => return None,
        };
        self.constants.get(key).copied()
    }

    pub(super) fn external(&self, expr: Node<'t>, b: &[u8]) -> Option<String> {
        let raw = node_text(expr, b);
        if raw.len() > 512 {
            return None;
        }
        match expr.kind() {
            "identifier"
                if self.local(raw, expr.start_byte()).is_none()
                    && !self.constants.contains_key(raw) =>
            {
                self.imports
                    .iter()
                    .find(|i| i.is_static && !i.wildcard && i.path.rsplit('.').next() == Some(raw))
                    .map(|i| i.path.clone())
            }
            "field_access" => {
                let (ty, id) = raw.rsplit_once('.')?;
                if ty == "this"
                    || ty == self.class
                    || self.local(ty, expr.start_byte()).is_some()
                    || !ty.rsplit('.').next()?.starts_with(char::is_uppercase)
                {
                    return None;
                }
                if let Some(i) = self
                    .imports
                    .iter()
                    .find(|i| !i.is_static && !i.wildcard && i.path.rsplit('.').next() == Some(ty))
                {
                    return Some(format!("{}.{id}", i.path));
                }
                Some(raw.into())
            }
            _ => None,
        }
    }

    fn receiver(&self, call: Node<'t>, b: &[u8]) -> Option<Receiver> {
        let object = field(call, "object", b);
        if let Some(local) = self.local(object, call.start_byte()) {
            return local.receiver;
        }
        self.fields
            .get(object.strip_prefix("this.").unwrap_or(object))
            .copied()
    }

    fn bind(&mut self, n: Node<'t>, b: &'a [u8]) {
        let (name, ty) = match n.kind() {
            "variable_declarator" => (
                field(n, "name", b),
                n.parent().map(|p| field(p, "type", b)).unwrap_or(""),
            ),
            "identifier" => (node_text(n, b), ""),
            _ => (field(n, "name", b), field(n, "type", b)),
        };
        let value = if matches!(ty, "String" | "var" | "String[]" | "java.lang.String")
            && !self.assigned.contains(name)
        {
            n.child_by_field_name("value")
        } else {
            None
        };
        self.locals.push(Local {
            name,
            start: n.start_byte(),
            receiver: Receiver::resolve(ty, self.imports),
            value,
        });
    }
}

impl<'a, 't> Collector<'a, 't> {
    pub(super) fn calls(&mut self, method: Node<'t>, owner: &str, out: &mut Vec<SymbolNode>) {
        let b = self.bytes;
        let Some(body) = method.child_by_field_name("body") else {
            return;
        };
        let text = node_text(body, b);
        if self.pass == Pass::Jpa && !text.contains("create") {
            return;
        }
        if self.pass == Pass::Jdbc
            && self.scope.fields.is_empty()
            && !["Jdbc", "Connection", "Statement"]
                .iter()
                .any(|s| node_text(method, b).contains(s))
        {
            return;
        }
        self.scope.method = method.byte_range();
        // No data-flow guesses across branches or loops. A write anywhere
        // invalidates the local, including writes to individual batch elements.
        if text.contains('=') {
            visit_named(body, |n| {
                if n.kind() == "assignment_expression" {
                    if let Some(lhs) = n.child_by_field_name("left") {
                        let name = lhs.child_by_field_name("array").unwrap_or(lhs);
                        self.scope.assigned.insert(node_text(name, b));
                    }
                }
            });
        }
        self.walk(method, owner, out, 0);
        self.scope.locals.clear();
        self.scope.assigned.clear();
    }

    fn walk(&mut self, n: Node<'t>, owner: &str, out: &mut Vec<SymbolNode>, depth: usize) {
        if depth > 128 {
            self.facts.partial = true;
            return;
        }
        let mark = self.scope.locals.len();
        let b = self.bytes;
        let scoped = match n.kind() {
            "class_body" | "class_declaration" | "record_declaration" | "interface_declaration" => {
                return
            }
            "block"
            | "for_statement"
            | "try_with_resources_statement"
            | "catch_clause"
            | "switch_block" => true,
            "lambda_expression" => {
                if let Some(params) = n.child_by_field_name("parameters") {
                    match params.kind() {
                        "identifier" => self.scope.bind(params, b),
                        "inferred_parameters" => {
                            for id in nodes(params) {
                                self.scope.bind(id, b)
                            }
                        }
                        _ => {}
                    }
                }
                true
            }
            "enhanced_for_statement"
            | "resource"
            | "variable_declarator"
            | "formal_parameter"
            | "catch_formal_parameter" => {
                self.scope.bind(n, b);
                n.kind() == "enhanced_for_statement"
            }
            "method_invocation" => {
                self.invocation(n, owner, out);
                false
            }
            _ => false,
        };
        for child in nodes(n) {
            self.walk(child, owner, out, depth + 1);
        }
        if scoped {
            self.scope.locals.truncate(mark);
        }
    }

    fn invocation(&mut self, call: Node<'t>, owner: &str, out: &mut Vec<SymbolNode>) {
        let b = self.bytes;
        let name = field(call, "name", b);
        let Some(args) = call.child_by_field_name("arguments") else {
            return;
        };
        let mut args = nodes(args);
        let Some(first) = args.next() else { return };
        if self.pass == Pass::Jpa {
            match name {
                "createQuery" => self.add(first, Source::Jpql, owner, out),
                "createNativeQuery" => self.add(first, Source::Native, owner, out),
                _ => {}
            }
            return;
        }

        let Some(receiver) = self.scope.receiver(call, b).filter(|r| r.accepts(name)) else {
            return;
        };
        if receiver == Receiver::Template && name == "batchUpdate" {
            let value = self.scope.initializer(first, b).unwrap_or(first);
            let array = match value.kind() {
                "array_initializer" => Some(value),
                "array_creation_expression" if field(value, "type", b) == "String" => {
                    value.child_by_field_name("value")
                }
                _ => None,
            };
            if let Some(array) = array {
                for item in nodes(array) {
                    self.add(item, Source::Jdbc, owner, out);
                }
                return;
            }
            // Only JdbcOperations has batchUpdate(String...). Other
            // overloads take bind values or a callback after the SQL.
            self.add(first, Source::Jdbc, owner, out);
            for item in args {
                self.add(item, Source::Jdbc, owner, out);
            }
            return;
        }
        self.add(first, Source::Jdbc, owner, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::search::resolve_symbol;

    #[test]
    fn spring_and_standard_calls_keep_bindings_and_source_ranges() {
        let idx = parse_file_index(
            "Dao.java",
            r#"import org.springframework.jdbc.core.*;
import org.springframework.jdbc.core.namedparam.NamedParameterJdbcOperations;
import org.springframework.jdbc.core.simple.JdbcClient;
import java.sql.*;
class Dao {
 static final String BASE = "SELECT * FROM pay.orders";
 JdbcOperations ops;
 JdbcClient client;
 void run(NamedParameterJdbcOperations named, Connection connection) {
  final String base = Dao.BASE;
  var query = base + " WHERE id = :id";
  named.queryForObject(query, params, mapper);
  this.ops.queryForList(this.BASE);
  client.sql("""
    UPDATE pay.orders SET price = :price
    WHERE id = :id
    """).param("id", id).update();
  connection.prepareStatement("INSERT INTO audit_log (id) VALUES (?)");
  try (Statement stmt = connection.createStatement()) {
    stmt.executeLargeUpdate("DELETE FROM pay.orders WHERE id = 1");
  }
  org.springframework.jdbc.core.JdbcTemplate local = getTemplate();
  local.queryForStream("SELECT * FROM logs WHERE id = ?", mapper, id);
  String jpql = "from Purchase p";
  em.createQuery(jpql);
  em.createNativeQuery(query);
 }
}"#,
        );
        let facts = idx.java.as_ref().unwrap().persistence.as_ref().unwrap();
        let labels: Vec<_> = facts
            .queries
            .iter()
            .filter(|q| q.jdbc)
            .flat_map(|q| q.native.iter().map(String::as_str))
            .collect();
        assert_eq!(
            labels,
            [
                "READ SELECT pay.orders",
                "READ SELECT pay.orders",
                "WRITE UPDATE pay.orders",
                "WRITE INSERT audit_log",
                "WRITE DELETE pay.orders",
                "READ SELECT logs"
            ]
        );
        assert_eq!(facts.queries.len(), 8);
        assert_eq!(facts.queries[0].roots, ["Purchase"]);
        assert!(!facts.queries[1].jdbc);
        for (key, start, end) in [
            ("SELECT[1]", 11, 11),
            ("SELECT[2]", 6, 6),
            ("UPDATE[0]", 14, 17),
        ] {
            let q = resolve_symbol(&idx, &format!("Dao.run.SQL.{key}"))
                .unwrap()
                .unwrap();
            assert_eq!((q.start_line, q.end_line), (start, end));
        }
    }

    #[test]
    fn jdbc_does_not_displace_jpa_selectors_or_starve_existing_queries() {
        let calls = "db.queryForList(\"SELECT * FROM jdbc_table\");".repeat(260);
        let code = format!(
            r#"import org.springframework.jdbc.core.JdbcTemplate;
class Repo {{
 JdbcTemplate db;
 void run() {{
  {calls}
  em.createNativeQuery("SELECT * FROM native_table");
 }}
 @Query("from Purchase p") Object find() {{return null;}}
}}"#
        );
        let idx = parse_file_index("Repo.java", &code);
        let native = resolve_symbol(&idx, "Repo.run.SQL.SELECT[0]")
            .unwrap()
            .unwrap();
        assert!(native.signature.contains("native_table"));
        assert!(resolve_symbol(&idx, "Repo.find.JPQL.SELECT[0]")
            .unwrap()
            .is_some());
        let facts = idx.java.unwrap().persistence.unwrap();
        assert!(facts.partial);
        assert_eq!(facts.queries.len(), 256);
    }

    #[test]
    fn batch_order_and_recovery_are_per_statement() {
        let idx = parse_file_index(
            "Dao.java",
            r#"import org.springframework.jdbc.core.JdbcTemplate;
class Dao {
 JdbcTemplate jdbc;
 void run() {
   jdbc.batchUpdate("DELETE FROM a","DELETE FROM b");
   String[] sql = {"DELETE FROM c", "SELECT * FROM broken WHERE (", "DELETE FROM d"};
   jdbc.batchUpdate(sql);
   jdbc.batchUpdate(new String[]{"DELETE FROM e","DELETE FROM f"});
   jdbc.batchUpdate("DELETE FROM g WHERE id=?", batchArgs);
   jdbc.update("UPDATE h SET x = ?", "DELETE FROM fake");
 }
 void after() {}
}"#,
        );
        assert!(!idx.incomplete);
        assert!(resolve_symbol(&idx, "Dao.after").unwrap().is_some());
        let facts = idx.java.unwrap().persistence.unwrap();
        assert!(!facts.partial);
        let labels: Vec<_> = facts
            .queries
            .iter()
            .flat_map(|q| q.native.iter().map(String::as_str))
            .collect();
        assert_eq!(
            labels,
            [
                "WRITE DELETE a",
                "WRITE DELETE b",
                "WRITE DELETE c",
                "WRITE DELETE d",
                "WRITE DELETE e",
                "WRITE DELETE f",
                "WRITE DELETE g",
                "WRITE UPDATE h"
            ]
        );
    }

    #[test]
    fn invalid_sql_is_local_even_in_overloaded_methods() {
        let code = r#"import org.springframework.jdbc.core.namedparam.NamedParameterJdbcTemplate;
class Dao {
 NamedParameterJdbcTemplate db;
 void find(String id) {
    db.queryForList("SELECT * FROM a WHERE id = :id", params);
    db.update("UPDATE broken SET x = (", params);
    db.queryForList("SELECT * FROM b; DELETE FROM c", params);
    db.queryForList("SELECT * FROM d WHERE id IN (:ids)", params);
 }
 void find(long id) { db.queryForMap("SELECT * FROM e WHERE id=:id", params); }
}"#;
        let idx = parse_file_index("Dao.java", code);
        let facts = idx.java.as_ref().unwrap().persistence.as_ref().unwrap();
        assert!(!facts.partial && !idx.incomplete);
        assert_eq!(facts.queries.len(), 3);
        for (selector, table) in [
            ("find(String).SQL.SELECT[0]", "a"),
            ("find(String).SQL.SELECT[1]", "d"),
            ("find(long).SQL.SELECT[0]", "e"),
        ] {
            let sym = resolve_symbol(&idx, &format!("Dao.{selector}"))
                .unwrap()
                .unwrap();
            assert_eq!(sym.signature, format!("SQL SELECT READ SELECT {table}"));
        }
        assert!(resolve_symbol(&idx, "Dao.find").is_err());
    }

    #[test]
    fn plain_java_and_unrelated_calls_do_not_parse_sql() {
        let before = PARSES.get();
        for body in ["class Plain { String s = \"SELECT * FROM t\"; }",
            "import java.sql.*; class Other { void run(Service db){ db.execute(\"DELETE FROM t\"); } }"] {
            let idx=parse_file_index("Other.java",body);
            assert!(idx.java.unwrap().persistence.is_none());
        }
        assert_eq!(PARSES.get() - before, 2);
    }

    #[test]
    fn shadowing_dynamic_inputs_and_unrelated_receivers_are_excluded() {
        let idx = parse_file_index(
            "Dao.java",
            r#"import org.springframework.jdbc.core.*;
import other.JdbcTemplate;
class Dao {
 JdbcTemplate unrelated;
 JdbcOperations db;
 static final String SQL = "SELECT * FROM real_table";
 void run(String input) {
    unrelated.update("DELETE FROM wrong");
    mongoTemplate.execute("SELECT * FROM wrong");
    { Other db = other(); db.query(SQL, mapper); }
    list.forEach(db -> db.execute(SQL));
    String sql = "SELECT * FROM wrong";
    sql += input;
    db.query(sql, mapper);
    String[] batch = {"DELETE FROM wrong"};
    batch[0] = input;
    db.batchUpdate(batch);
    db.query("SELECT * FROM " + input, mapper);
    db.execute(conn -> conn.prepareStatement("SELECT * FROM wrong"));
    db.query(Else.SQL, mapper);
    db.query(SQL, mapper);
 }
}"#,
        );
        let facts = idx.java.unwrap().persistence.unwrap();
        assert_eq!(facts.queries.len(), 1, "{facts:?}");
        assert_eq!(facts.queries[0].native, ["READ SELECT real_table"]);
    }
}
