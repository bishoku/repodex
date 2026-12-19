//! Match imports using paths at query time. The same cached blob can live
//! in multiple directories, so its resolved imports cannot be cached by SHA.
use super::{search::import_matches_token, ParsedFileIndex, SupportedLanguage as Lang};

pub(crate) struct Target {
    path: String,
    lang: Lang,
    package: Option<String>,
    types: Vec<String>,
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
            path: path.into(),
            lang: Lang::from_path(path),
            package,
            types,
        }
    }

    pub(crate) fn can_import(&self, lang: Lang) -> bool {
        self.lang == Lang::PlainText
            || self.lang == lang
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

pub(crate) fn matched_imports(
    importer: &str,
    index: &ParsedFileIndex,
    target: Option<&Target>,
    query: Option<&str>,
    tokens: &[String],
) -> Vec<String> {
    if Lang::from_path(importer) == Lang::Sql {
        return index
            .imports
            .iter()
            .filter(|label| {
                let Some(table) = label.splitn(3, ' ').nth(2) else {
                    return false;
                };
                query.is_some_and(|q| table_matches(table, q))
                    || target.is_some_and(|t| {
                        t.lang == Lang::Sql
                            && tokens.iter().any(|name| {
                                table_matches(table, name) || table_matches(name, table)
                            })
                    })
            })
            .cloned()
            .collect();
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
