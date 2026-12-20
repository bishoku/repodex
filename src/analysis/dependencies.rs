//! Match imports using paths at query time. The same cached blob can live
//! in multiple directories, so its resolved imports cannot be cached by SHA.
use super::{search::import_matches_token, ParsedFileIndex, SupportedLanguage as Lang};

pub(crate) struct Target {
    path: String,
    lang: Lang,
    package: Option<String>,
    types: Vec<String>,
    entities: Vec<Entity>,
}

fn web(lang: Lang) -> bool {
    matches!(lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn stem(path: &str) -> &str {
    path.rsplit_once('.').map_or(path, |(path, _)| path)
}

fn relative(importer: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<_> = directory(importer)
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    for part in spec.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    Some(parts.join("/"))
}

// Unqualified names are candidates across schemas. Preserve quoted case and
// never conflate two explicitly different schemas.
fn table_matches(table: &str, query: &str) -> bool {
    let eq = |a: &str, b: &str| {
        if a.contains('"') || b.contains('"') {
            a == b
        } else {
            a.eq_ignore_ascii_case(b)
        }
    };
    if eq(table, query) {
        return true;
    }
    if !query.contains('.') && !table.contains('"') {
        return table
            .rsplit_once('.')
            .is_some_and(|(_, name)| eq(name, query));
    }
    false
}

impl Target {
    pub fn new(path: &str, index: &ParsedFileIndex) -> Self {
        let package = index.java.as_ref().and_then(|j| j.package.clone());
        let mut types: Vec<String> = package
            .iter()
            .flat_map(|p| {
                index
                    .symbols
                    .iter()
                    .map(move |sym| format!("{p}.{}", sym.name))
            })
            .collect();
        if matches!(Lang::from_path(path), Lang::Kotlin | Lang::CSharp) {
            types.extend(index.symbols.iter().map(|s| s.qualified_name.clone()));
        }
        Self {
            entities: index
                .java
                .as_ref()
                .and_then(|j| j.persistence.as_ref())
                .map(|f| f.entities.clone())
                .unwrap_or_default(),
            path: path.into(),
            lang: Lang::from_path(path),
            package,
            types,
        }
    }

    pub(crate) fn can_import(&self, lang: Lang) -> bool {
        self.lang == Lang::PlainText
            || self.lang == lang
            || (self.lang == Lang::Sql && lang == Lang::Java)
            || (!self.entities.is_empty() && lang == Lang::Sql)
            || (web(self.lang) && web(lang))
            || matches!(
                (self.lang, lang),
                (Lang::Java, Lang::Kotlin) | (Lang::Kotlin, Lang::Java)
            )
    }

    // None means the available facts cannot disambiguate the import.
    fn resolves(
        &self,
        importer: &str,
        index: &ParsedFileIndex,
        pos: usize,
        statement: &str,
    ) -> Option<bool> {
        let lang = Lang::from_path(importer);
        if web(self.lang) && web(lang) {
            let spec = web_spec(statement)?;
            if !spec.starts_with("./") && !spec.starts_with("../") && spec != "." && spec != ".." {
                return None; // bare packages and project aliases
            }
            let Some(resolved) = relative(importer, spec) else {
                return Some(false);
            };
            let target = stem(&self.path);
            return Some(
                resolved == self.path
                    || resolved == target
                    || target.strip_suffix("/index") == Some(&resolved)
                    || (matches!(self.lang, Lang::TypeScript | Lang::Tsx)
                        && matches!(
                            resolved.rsplit_once('.').map(|(_, s)| s),
                            Some("js" | "mjs" | "cjs" | "jsx")
                        )
                        && stem(&resolved) == target),
            );
        }
        if self.lang == Lang::PlainText {
            return None; // e.g. JS imports of JSON assets
        }
        if self.lang == Lang::CSharp && lang == Lang::CSharp {
            let path = statement
                .trim_end_matches(';')
                .trim_start_matches("global ")
                .trim_start_matches("using ")
                .trim_start_matches("static ")
                .split('=')
                .next_back()?
                .trim()
                .trim_start_matches("global::");
            return Some(
                self.types
                    .iter()
                    .any(|t| t == path || t.rsplit_once('.').is_some_and(|(ns, _)| ns == path)),
            );
        }
        if matches!(
            (self.lang, lang),
            (Lang::Kotlin, Lang::Java | Lang::Kotlin) | (Lang::Java, Lang::Kotlin)
        ) {
            let path = statement
                .trim_start_matches("import ")
                .trim_start_matches("static ")
                .trim_end_matches(';')
                .split_whitespace()
                .next()?;
            return Some(self.types.iter().any(|t| {
                t == path
                    || path
                        .strip_prefix(t)
                        .is_some_and(|rest| rest.starts_with('.'))
                    || path
                        .strip_suffix(".*")
                        .is_some_and(|ns| t.rsplit_once('.').is_some_and(|(p, _)| p == ns))
            }));
        }
        if lang != self.lang {
            return Some(false);
        }
        match lang {
            Lang::Java => {
                let package = self.package.as_ref()?;
                let facts = &index.java.as_ref()?.imports;
                if facts.len() != index.imports.len() || self.types.is_empty() {
                    return None;
                }
                let import = &facts[pos];
                Some(
                    (import.wildcard && !import.is_static && import.path == *package)
                        || self.types.iter().any(|name| {
                            import.path == *name
                                || import
                                    .path
                                    .strip_prefix(name)
                                    .is_some_and(|tail| tail.starts_with('.'))
                        }),
                )
            }
            Lang::Go => {
                let dir = directory(&self.path);
                if dir.is_empty() {
                    return None;
                }
                Some(index.go_packages.get(pos)?.iter().any(|path| {
                    path == dir
                        || path
                            .strip_suffix(dir)
                            .is_some_and(|prefix| prefix.ends_with('/'))
                }))
            }
            Lang::Python => python_matches(&self.path, importer, statement),
            _ => None,
        }
    }
}

fn web_spec(statement: &str) -> Option<&str> {
    // Import, re-export, side-effect import or an AST-confirmed static require.
    let rest = statement
        .strip_prefix("require(")
        .or_else(|| {
            // Read the module literal, including compact syntax such as export{X}from'./x'.
            let start = statement.find(['\'', '"'])?;
            Some(&statement[start..])
        })?
        .trim_start();
    let quote = rest.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    rest[1..].split_once(quote).map(|(name, _)| name)
}

fn python_matches(path: &str, importer: &str, statement: &str) -> Option<bool> {
    let target = stem(path);
    let target = target.strip_suffix("/__init__").unwrap_or(target);
    let matches = |module: &str| {
        let absolute = module.trim_start_matches('.');
        let levels = module.len() - absolute.len();
        let suffix = absolute.replace('.', "/");
        if levels > 0 {
            let spec = format!("{}{}", "../".repeat(levels - 1), suffix);
            relative(importer, &spec).as_deref() == Some(target)
        } else {
            target == suffix
                || target
                    .strip_suffix(&suffix)
                    .is_some_and(|p| p.ends_with('/'))
        }
    };
    fn names(s: &str) -> impl Iterator<Item = &str> {
        s.trim_matches(['(', ')'])
            .split(',')
            .filter_map(|part| part.split_whitespace().next())
    }
    if let Some(list) = statement.strip_prefix("import ") {
        return Some(names(list).any(matches));
    }
    let (module, list) = statement.strip_prefix("from ")?.split_once(" import ")?;
    let separator = if module.ends_with('.') { "" } else { "." };
    Some(matches(module) || names(list).any(|name| matches(&format!("{module}{separator}{name}"))))
}

fn key_matches(a: &str, b: &str) -> bool {
    let norm = |c: u8| c.to_ascii_lowercase();
    a.bytes()
        .filter(|c| *c != b'-')
        .map(norm)
        .eq(b.bytes().filter(|c| *c != b'-').map(norm))
}

fn column_match(label: &str, key: &str) -> bool {
    let Some((_, column)) = label.split_once(" COLUMN ") else {
        return false;
    };
    let Some((table, col)) = column.rsplit_once('.') else {
        return false;
    };
    let Some((t, c)) = key.rsplit_once('.') else {
        return false;
    };
    table_matches(table, t) && table_matches(col, c)
}

pub(crate) fn matched_imports(
    importer: &str,
    index: &ParsedFileIndex,
    target: Option<&Target>,
    query: Option<&str>,
    tokens: &[String],
) -> Vec<String> {
    if Lang::from_path(importer) == Lang::Sql {
        let selected = |label: &str| {
            let Some(table) = label.splitn(3, ' ').nth(2) else {
                return false;
            };
            query.is_some_and(|q| table_matches(table, q))
                || target.is_some_and(|t| {
                    t.lang == Lang::Sql
                        && tokens
                            .iter()
                            .any(|name| table_matches(table, name) || table_matches(name, table))
                })
        };
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (label, ordinal) in &index.sql_refs {
            let matched = if label.starts_with("READ COLUMN ") || label.starts_with("WRITE COLUMN ")
            {
                query.is_some_and(|key| column_match(label, key))
            } else {
                selected(label)
            };
            if matched {
                seen.insert(label);
                out.push(format!(
                    "{label} {}",
                    index.symbols[*ordinal].qualified_name
                ));
            }
        }
        // View definitions and other unindexed statements retain table evidence.
        out.extend(
            index
                .imports
                .iter()
                .filter(|s| !seen.contains(*s) && selected(s))
                .cloned(),
        );
        return out;
    }
    if matches!(Lang::from_path(importer), Lang::Yaml | Lang::Properties) {
        let Some(key) = query else { return vec![] };
        let mut hits = Vec::new();
        for s in super::search::flatten_symbols(&index.symbols) {
            let path = &s.qualified_name;
            let simple = path
                .split_once("].")
                .filter(|(p, _)| p.starts_with('['))
                .map_or(path.as_str(), |(_, v)| v);
            if key_matches(simple, key) {
                hits.push(format!("CONFIG KEY {path}"))
            }
        }
        for k in &index.config_keys {
            if key_matches(k, key) {
                hits.push(format!("CONFIG KEY {k}"))
            }
        }
        hits.sort();
        hits.dedup();
        return hits;
    }
    index
        .imports
        .iter()
        .enumerate()
        .filter(|(pos, stmt)| {
            query.is_some_and(|q| import_matches_token(stmt, q))
                || target.is_some_and(|target| {
                    target
                        .resolves(importer, index, *pos, stmt)
                        .unwrap_or_else(|| tokens.iter().any(|t| import_matches_token(stmt, t)))
                })
        })
        .map(|(_, stmt)| stmt.clone())
        .collect()
}

// Only complete direct property names on the mapped entity qualify.
// No nested-property guesses or repository execution.
fn derived<'a>(method: &str, e: &'a Entity) -> Option<(&'static str, Vec<&'a str>)> {
    let (verb, tail) = method.split_once("By")?;
    let access = match verb {
        "find" | "read" | "search" | "get" | "count" | "exists" => "READ",
        "delete" | "remove" => "WRITE",
        _ => return None,
    };
    let (mut rest, order) = tail
        .split_once("OrderBy")
        .map_or((tail, None), |(a, b)| (a, Some(b)));
    let mut props = Vec::new();
    let field = |s: &str| {
        e.fields
            .iter()
            .filter(|p| {
                !p.is_empty()
                    && s.get(..p.len())
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(p))
            })
            .max_by_key(|p| p.len())
            .map(String::as_str)
    };
    loop {
        if props.len() >= 16 {
            return None;
        }
        let p = field(rest)?;
        props.push(p);
        rest = &rest[p.len()..];
        if let Some(v) = ["Between", "IsNull", "Containing", "Like", "In"]
            .iter()
            .find_map(|op| rest.strip_prefix(op))
        {
            rest = v
        }
        if rest.is_empty() {
            break;
        }
        rest = rest
            .strip_prefix("And")
            .or_else(|| rest.strip_prefix("Or"))?;
    }
    if let Some(order) = order {
        let p = field(order)?;
        if !matches!(&order[p.len()..], "" | "Asc" | "Desc") {
            return None;
        }
        props.push(p)
    }
    Some((access, props))
}

// Resolve only within this scan's commit. A duplicate short name is ambiguous
// even if the entities happen to have identical table mappings.
use super::outline::java::persistence::{Entity, Query};
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct EntityCatalog<'a> {
    entities: HashMap<String, Option<&'a Entity>>,
    constants: HashMap<String, Option<&'a Query>>,
}

impl<'a> EntityCatalog<'a> {
    pub fn add(&mut self, index: &'a ParsedFileIndex) {
        let Some(java) = &index.java else { return };
        let Some(facts) = &java.persistence else {
            return;
        };
        for constant in &facts.constants {
            let key = java
                .package
                .as_ref()
                .map(|p| format!("{p}.{}", constant.selector))
                .unwrap_or_else(|| constant.selector.clone());
            self.constants
                .entry(key)
                .and_modify(|c| *c = None)
                .or_insert(Some(constant));
        }
        for e in &facts.entities {
            let full = java.package.as_ref().map(|p| format!("{p}.{}", e.class));
            for name in [Some(e.name.clone()), Some(e.class.clone()), full]
                .into_iter()
                .flatten()
            {
                self.entities
                    .entry(name)
                    .and_modify(|entry| {
                        if entry.is_some_and(|old| !std::ptr::eq(old, e)) {
                            *entry = None;
                        }
                    })
                    .or_insert(Some(e));
            }
        }
    }
    fn get(&self, key: &str) -> Option<&'a Entity> {
        self.entities.get(key).copied().flatten()
    }

    pub fn matches(
        &self,
        index: &ParsedFileIndex,
        target: Option<&Target>,
        query: Option<&str>,
        tokens: &[String],
    ) -> Vec<String> {
        let sql = target.is_some_and(|t| t.lang == Lang::Sql);
        let entities = target.map_or(&[][..], |t| t.entities.as_slice());
        let by_table = |table: &str| {
            let same = |name: &str| table_matches(table, name) || table_matches(name, table);
            query.is_some_and(|q| table_matches(table, q))
                || (sql && tokens.iter().any(|s| same(s)))
                || entities
                    .iter()
                    .any(|e| e.table.iter().chain(&e.joins).any(|name| same(name)))
        };
        let by_entity = |name: &str| {
            query == Some(name)
                || entities.iter().any(|e| {
                    name == e.name
                        || name == e.class
                        || self
                            .get(name)
                            .is_some_and(|r| r.class == e.class && r.name == e.name)
                })
        };
        let mut hits = Vec::new();
        if index.language == "sql" && !entities.is_empty() {
            for label in &index.imports {
                if label.splitn(3, ' ').nth(2).is_some_and(by_table) {
                    hits.push(label.clone())
                }
            }
            for s in &index.symbols {
                if s.kind == crate::models::SymbolKind::Struct && by_table(&s.qualified_name) {
                    hits.push(format!("DDL {}", s.qualified_name))
                }
            }
        }
        if let Some(java) = &index.java {
            if let Some(spring) = &java.spring {
                for (label, ty, owner) in &spring.edges {
                    let direct = query.is_some_and(|key| key == ty || java.resolves_type(ty, key));
                    let path = target.is_some_and(|t| {
                        t.lang == Lang::Java
                            && t.types.iter().any(|full| java.resolves_type(ty, full))
                    });
                    if path || direct && *label != "TYPE" {
                        hits.push(format!("{label} {ty} {owner}"));
                    }
                }
                if let Some(key) = query {
                    for (kind, p, owner) in &spring.keys {
                        if key_matches(p, key) {
                            hits.push(format!("SPRING {kind} {p} {owner}"))
                        }
                    }
                }
                for (ty, method, owner) in &spring.derived {
                    let full = java
                        .imports
                        .iter()
                        .find(|i| {
                            !i.is_static && !i.wildcard && i.path.rsplit('.').next() == Some(ty)
                        })
                        .map(|i| i.path.clone())
                        .unwrap_or_else(|| match &java.package {
                            Some(p) if !ty.contains('.') => format!("{p}.{ty}"),
                            _ => ty.clone(),
                        });
                    let Some(entity) = self.get(&full) else {
                        continue;
                    };
                    let Some((access, fields)) = derived(method, entity) else {
                        continue;
                    };
                    let Some(table) = &entity.table else { continue };
                    if by_table(table)
                        || by_entity(&entity.name)
                        || query.is_some_and(|key| {
                            entity.columns.iter().any(|(prop, col)| {
                                fields.contains(&prop.as_str()) && key == format!("{table}.{col}")
                            })
                        })
                    {
                        hits.push(format!("CANDIDATE SPRING_DATA {access} {table} {owner}"))
                    }
                }
            }
        }
        let Some(facts) = index.java.as_ref().and_then(|j| j.persistence.as_ref()) else {
            hits.sort();
            hits.dedup();
            return hits;
        };
        for e in &facts.entities {
            if let Some(table) = e.table.as_deref().filter(|t| by_table(t)) {
                hits.push(format!("JPA TABLE {table} {}", e.class));
            }
            for table in &e.joins {
                if by_table(table) {
                    hits.push(format!("JPA JOIN TABLE {table} {}", e.class))
                }
            }
            for (prop, col) in &e.columns {
                if query == Some(col)
                    || e.table
                        .as_ref()
                        .is_some_and(|t| query == Some(&format!("{t}.{col}")))
                {
                    let key = if e.ids.contains(prop) { "ID" } else { "COLUMN" };
                    hits.push(format!("JPA {key} {col} {}.{prop}", e.class));
                }
            }
            for (prop, entity) in &e.relations {
                if by_entity(entity)
                    || self
                        .get(entity)
                        .and_then(|r| r.table.as_deref())
                        .is_some_and(by_table)
                {
                    hits.push(format!("JPA RELATION {}.{prop} -> {entity}", e.class))
                }
            }
        }
        let mut sql_hits = |q: &Query, jdbc: bool, selector: &str| {
            let origin = if jdbc { "JDBC" } else { "NATIVE_SQL" };
            for label in &q.native {
                if label.splitn(3, ' ').nth(2).is_some_and(by_table) {
                    hits.push(format!("{origin} {label} {selector}"))
                }
            }
            if let Some(key) = query {
                for label in &q.columns {
                    if column_match(label, key) {
                        hits.push(format!("{origin} {label} {selector}"))
                    }
                }
            }
        };
        for (key, owner, jdbc) in &facts.external {
            let full = match index.java.as_ref().and_then(|j| j.package.as_ref()) {
                Some(p) if key.matches('.').count() == 1 => format!("{p}.{key}"),
                _ => key.clone(),
            };
            if let Some(Some(q)) = self.constants.get(&full) {
                sql_hits(q, *jdbc, &format!("{owner} -> {full}"))
            }
        }
        for q in &facts.queries {
            sql_hits(q, q.jdbc, &q.selector)
        }
        for q in &facts.queries {
            if let Some(key) = query {
                for (name, prop) in &q.properties {
                    if let Some(e) = self.get(name) {
                        let mapped = e.columns.iter().any(|(field, col)| {
                            field == prop
                                && (key == col
                                    || e.table
                                        .as_ref()
                                        .is_some_and(|t| key == format!("{t}.{col}")))
                        });
                        if mapped || key == format!("{name}.{prop}") {
                            hits.push(format!("JPQL PROPERTY {name}.{prop} {}", q.selector));
                        }
                    }
                }
            }
            let mut record = |name: &str, access: &str| {
                let table = self.get(name).and_then(|e| e.table.as_deref());
                if by_entity(name) || table.is_some_and(by_table) {
                    let mapping = table.map(|t| format!(" -> {t}")).unwrap_or_default();
                    hits.push(format!("{access} JPQL {name}{mapping} {}", q.selector));
                }
            };
            for name in &q.roots {
                record(name, if q.op == "SELECT" { "READ" } else { "WRITE" })
            }
            for (root, prop) in &q.joins {
                if let Some(dest) = self.get(root).and_then(|e| e.relations.get(prop)) {
                    record(dest, "READ")
                }
            }
        }
        hits.sort();
        hits.dedup();
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{outline::parse_file_index, search::derive_import_tokens};

    fn hits(path: &str, body: &str, caller: &str, code: &str, query: Option<&str>) -> usize {
        let file = parse_file_index(path, body);
        let target = Target::new(path, &file);
        let index = parse_file_index(caller, code);
        matched_imports(
            caller,
            &index,
            Some(&target),
            query,
            &derive_import_tokens(path, &file.symbols),
        )
        .len()
    }

    #[test]
    fn entity_resolution_does_not_guess_ambiguous_or_implicit_tables() {
        let a = parse_file_index(
            "A.java",
            r#"package a; @Entity @Table(name="one") class Order {}"#,
        );
        let b = parse_file_index(
            "B.java",
            r#"package b; @Entity @Table(name="two") class Order {}"#,
        );
        let c = parse_file_index("C.java", "@Entity class LineItem {}");
        let mut map = EntityCatalog::default();
        for file in [&a, &b, &c] {
            map.add(file);
        }
        assert!(map.get("Order").is_none());
        assert_eq!(map.get("a.Order").unwrap().table.as_deref(), Some("one"));
        assert_eq!(map.get("b.Order").unwrap().table.as_deref(), Some("two"));
        assert!(map.get("LineItem").unwrap().table.is_none());
    }

    #[test]
    fn jvm_and_csharp_candidates() {
        assert_eq!(
            hits(
                "X.java",
                "package pay; public class X {}",
                "Y.kt",
                "import pay.X as Z\nclass Y",
                None
            ),
            1
        );
        assert_eq!(
            hits(
                "X.kt",
                "package pay\nclass X",
                "Y.java",
                "import pay.X; class Y {}",
                None
            ),
            1
        );
        assert_eq!(
            hits(
                "X.kt",
                "package pay\nclass X",
                "Y.kt",
                "import other.X\nclass Y",
                None
            ),
            0
        );
        assert_eq!(
            hits(
                "X.cs",
                "namespace Pay; class X {}",
                "Y.cs",
                "using Pay; using static Pay.X; using Alias = Pay.X; using Other;",
                None
            ),
            3
        );
    }

    #[test]
    fn java_distinguishes_packages_and_static_members() {
        let code="import a.Pay; import b.Pay; import static a.Pay.run; import a.*; import static a.Pay.*; import other.Payroll;";
        let count = |q| {
            hits(
                "src/a/Pay.java",
                "package a; public class Pay {}",
                "C.java",
                code,
                q,
            )
        };
        assert_eq!(count(None), 4);
        assert_eq!(count(Some("b.Pay")), 5);
        assert_eq!(
            hits(
                "Pay.java",
                "class Pay {}",
                "C.java",
                "import unknown.Pay;",
                None
            ),
            1
        );
    }

    #[test]
    fn go_grouped_imports_use_paths_not_aliases_or_comments() {
        let code = r#"package client
import (
  pay "corp.org/app/internal/payment"
  _ "other/store"
  // "corp.org/app/internal/inactive"
)"#;
        for (path, count) in [
            ("internal/payment/service.go", 1),
            ("internal/inactive/pay.go", 0),
            ("ment/store.go", 0),
        ] {
            assert_eq!(hits(path, "package p", "client.go", code, None), count);
        }
    }

    #[test]
    fn web_imports_use_the_importers_directory() {
        let code =
            r#"import {Pay} from "../a/pay.js"; export * from '../a/pay'; require('../a/pay');"#;
        for (path, caller, count) in [
            ("src/a/pay.ts", "src/ui/x.tsx", 3),
            ("src/b/pay.ts", "src/ui/x.tsx", 0),
            ("src/a/pay.ts", "test/ui/x.tsx", 0),
            ("src/a/pay/index.js", "src/ui/x.js", 2),
        ] {
            assert_eq!(hits(path, "export class Pay {}", caller, code, None), count);
        }
    }

    #[test]
    fn python_dotted_and_relative_modules() {
        let code="from ..billing import pay as alias\nfrom other.pay import Pay\nimport app.billing.pay as p\nfrom .pay import Pay\n";
        assert_eq!(
            hits(
                "app/billing/pay.py",
                "class Pay: pass",
                "app/ui/x.py",
                code,
                None
            ),
            2
        );
        assert_eq!(
            hits("app/billing/__init__.py", "", "app/ui/x.py", code, None),
            1
        );
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use crate::analysis::outline::parse_file_index as parse;

    #[test]
    fn columns_are_scoped_and_ignore_unresolved_joins() {
        let idx = parse(
            "a.sql",
            r#"
SELECT o.id, status, u.login FROM pay.orders o JOIN auth.users u ON o.uid=u.id WHERE o.amount>0 ORDER BY o.id;
UPDATE pay.orders SET status='OK' WHERE id=1;
INSERT INTO pay.orders(id) VALUES (1);
INSERT INTO pay.orders(status) VALUES ('OK');
DELETE FROM pay.orders WHERE code=1;
SELECT label FROM pay.orders GROUP BY label HAVING count(label)>0;
SELECT * FROM pay.orders WHERE id IN (SELECT order_id FROM archive);
"#,
        );
        let refs = |key| matched_imports("a.sql", &idx, None, Some(key), &[]);
        assert_eq!(
            refs("pay.orders.status"),
            [
                "WRITE COLUMN pay.orders.status pay.orders.UPDATE[0]",
                "WRITE COLUMN pay.orders.status pay.orders.INSERT[0]"
            ],
            "{:?}",
            idx.sql_refs
        );
        assert_eq!(refs("orders.id").len(), 3);
        for key in [
            "auth.users.login",
            "pay.orders.uid",
            "auth.users.id",
            "pay.orders.amount",
            "pay.orders.code",
            "pay.orders.label",
        ] {
            assert_eq!(refs(key).len(), 1, "{key} {:?}", idx.sql_refs)
        }
        for key in [
            "auth.users.status",
            "pay.orders.login",
            "archive.order_id",
            "other.orders.id",
        ] {
            assert!(refs(key).is_empty())
        }
    }

    #[test]
    fn configuration_keys_do_not_include_values_or_continuations() {
        let p = parse(
            "application.properties",
            "# ignore=1\napp.retry-count: secret\nkey=hello\\\nfake.key=value\n",
        );
        assert_eq!(p.config_keys, ["app.retry-count", "key"]);
        assert_eq!(
            matched_imports("a.properties", &p, None, Some("app.retryCount"), &[]),
            ["CONFIG KEY app.retry-count"]
        );
        assert!(!format!("{p:?}").contains("secret"));
    }

    #[test]
    fn typed_injection_and_same_package_matching() {
        let service = parse("Payment.java", "package pay; public interface Payment {}");
        let target = Target::new("Payment.java", &service);
        let app = parse(
            "App.java",
            r#"package pay;
import org.springframework.stereotype.Service;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.context.annotation.Bean;
import lombok.RequiredArgsConstructor;
@Service class Impl implements Payment {}
@Service class A { A(Payment p){} }
@Service @RequiredArgsConstructor class B { final Payment service; final Payment initialized=null; }
class C { @Autowired Payment field; @Autowired void set(Payment p){} @Bean Payment build(){return null;} }
class D { Payment next; }"#,
        );
        let check = |idx| EntityCatalog::default().matches(idx, Some(&target), None, &[]);
        let hits = check(&app);
        for h in [
            "IMPLEMENTS Payment Impl",
            "INJECT Payment A.A",
            "CANDIDATE INJECT Payment B.service",
            "INJECT Payment C.field",
            "INJECT Payment C.set",
            "BEAN Payment C.build",
            "TYPE Payment D.next",
        ] {
            assert!(hits.iter().any(|s| s == h), "{h} {hits:?}")
        }
        assert!(!hits
            .iter()
            .any(|s| s == "CANDIDATE INJECT Payment B.initialized"));
        let other = parse(
            "Foreign.java",
            "package pay; import other.Payment; class Foreign implements Payment {}",
        );
        assert!(check(&other).is_empty());
    }

    #[test]
    fn spring_data_requires_mapped_entity_and_known_properties() {
        let entity = parse(
            "Order.java",
            r#"package model;
@Entity @Table(schema="pay",name="orders") class Order {
 @Column(name="order_status") String status;
 long customerId;
 @Transient String temporary;
}"#,
        );
        let repo = parse(
            "Repo.java",
            r#"package api; import model.Order; import org.springframework.data.jpa.repository.JpaRepository;
interface Repo extends JpaRepository<Order,Long> {
 Object findByStatusAndCustomerIdInOrderByStatusDesc(String s, Object ids);
 long deleteByStatus(String status);
 long countByTemporary(String x);
 Object getByMissing(String x);
 @Query("from Other") Object readByStatus(String status);
}"#,
        );
        let mut catalog = EntityCatalog::default();
        catalog.add(&entity);
        for key in ["pay.orders", "pay.orders.order_status"] {
            let hits = catalog.matches(&repo, None, Some(key), &[]);
            assert_eq!(hits,["CANDIDATE SPRING_DATA READ pay.orders Repo.findByStatusAndCustomerIdInOrderByStatusDesc","CANDIDATE SPRING_DATA WRITE pay.orders Repo.deleteByStatus"],"{repo:?}")
        }
    }

    #[test]
    fn constants_resolve_only_for_the_requested_snapshot() {
        let dao = parse(
            "Dao.java",
            r#"package pay; import sql.Queries; import static sql.Queries.FIND; import org.springframework.jdbc.core.JdbcTemplate;
class Dao { JdbcTemplate db; void run(){db.queryForList(Queries.FIND); db.queryForList(FIND); db.queryForList(Queries.FIND + suffix);} }"#,
        );
        for table in ["orders", "archive", "orders"] {
            let sql = parse(
                "Queries.java",
                &format!(
                    r#"package sql; class Queries {{ public static final String FIND="SELECT id FROM pay.{table}"; }}"#
                ),
            );
            let mut catalog = EntityCatalog::default();
            catalog.add(&sql);
            let hits = catalog.matches(&dao, None, Some("pay.orders.id"), &[]);
            assert_eq!(
                hits.len(),
                usize::from(table == "orders"),
                "{dao:?} {hits:?}"
            );
            assert!(catalog
                .matches(&sql, None, Some("pay.orders"), &[])
                .is_empty());
            catalog.add(&sql);
            assert!(catalog
                .matches(&dao, None, Some("pay.orders"), &[])
                .is_empty())
        }
    }
}
