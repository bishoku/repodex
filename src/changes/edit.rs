use super::{failure, EditOperation::*, FileChange};
use crate::{
    analysis::{outline, SupportedLanguage as Lang},
    error::{AppError, AppResult},
};
use axum::http::StatusCode;
use std::ops::Range;
use tree_sitter::Node;

type Edit = (Range<usize>, String);

pub(super) fn validate(change: &FileChange) -> AppResult<()> {
    let path = &change.path;
    if path.len() > 4096
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| {
            p.is_empty() || p != p.trim() || p.ends_with('.') || p.eq_ignore_ascii_case(".git")
        })
    {
        return Err(AppError::invalid_input("Unsafe repository-relative path."));
    }
    let fields = [
        change.content.is_some(),
        change.old_text.is_some(),
        change.new_text.is_some(),
        change.start_line.is_some(),
        change.end_line.is_some(),
        change.symbol_name.is_some(),
    ];
    let expected = match change.operation {
        CreateFile => [true, false, false, false, false, false],
        ReplaceText => [false, true, true, false, false, false],
        ReplaceLines => [true, false, false, true, true, false],
        ReplaceSymbol | AppendMember => [true, false, false, false, false, true],
    };
    if fields != expected {
        return Err(AppError::invalid_input(format!(
            "Incorrect fields for {:?} in {path}",
            change.operation
        )));
    }
    Ok(())
}

fn invalid_syntax(path: &str) -> AppError {
    failure(
        "SYNTAX_ERROR",
        StatusCode::BAD_REQUEST,
        format!("Could not validate syntax in {path}."),
    )
}

fn indent_at(source: &str, offset: usize) -> &str {
    let line = source[..offset].rsplit('\n').next().unwrap();
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

// Only direct declaration members are eligible. Never select declarations
// hidden inside method bodies or fall back to case-insensitive read matching.
fn declarations<'a>(
    parent: Node<'a>,
    source: &str,
    owner: &str,
    out: &mut Vec<(String, String, Node<'a>)>,
    depth: usize,
) -> AppResult<()> {
    if depth > 64 || owner.len() > 4096 {
        return Err(AppError::invalid_input(
            "Java nesting or qualified name too long.",
        ));
    }
    let mut cursor = parent.walk();
    for node in parent.named_children(&mut cursor) {
        let class = matches!(
            node.kind(),
            "class_declaration"
                | "record_declaration"
                | "interface_declaration"
                | "enum_declaration"
        );
        let method = matches!(
            node.kind(),
            "method_declaration" | "constructor_declaration"
        );
        if !class && !method {
            continue;
        }
        let Some(id) = node.child_by_field_name("name") else {
            continue;
        };
        let name = &source[id.byte_range()];
        let qualified = if owner.is_empty() {
            name.to_string()
        } else {
            format!("{owner}.{name}")
        };
        let params = if method {
            outline::java::parameters(node, source.as_bytes())
        } else {
            String::new()
        };
        out.push((qualified.clone(), params, node));
        if class {
            if let Some(body) = node.child_by_field_name("body") {
                declarations(body, source, &qualified, out, depth + 1)?;
            }
        }
    }
    Ok(())
}

fn java_edit(
    change: &FileChange,
    source: &str,
    nodes: &[(String, String, Node<'_>)],
    newline: &str,
    max: usize,
) -> AppResult<Edit> {
    let query = change
        .symbol_name
        .as_deref()
        .unwrap()
        .split_whitespace()
        .collect::<String>();
    let mut found = nodes.iter().filter(|(name, params, _)| {
        name == &query || query.strip_prefix(name).is_some_and(|tail| tail == params)
    });
    let Some((_, _, node)) = found.next() else {
        return Err(failure(
            "SYMBOL_NOT_FOUND",
            StatusCode::NOT_FOUND,
            "Use the exact Java declaration name from get_file_outline.",
        ));
    };
    if found.next().is_some() {
        return Err(AppError::invalid_input(
            "Ambiguous Java declaration. Specify parameter types.",
        ));
    }
    let content = change.content.as_deref().unwrap().trim();
    if content.is_empty() {
        return Err(AppError::invalid_input("Provide a Java declaration."));
    }
    let reindent = |indent: &str| -> AppResult<String> {
        let extra = content
            .lines()
            .count()
            .saturating_mul(indent.len() + newline.len());
        if content.len().saturating_add(extra) > max {
            return Err(AppError::invalid_input(
                "Indented declaration exceeds file limit.",
            ));
        }
        Ok(content
            .lines()
            .collect::<Vec<_>>()
            .join(&format!("{newline}{indent}")))
    };
    let indent = indent_at(source, node.start_byte());
    if change.operation == ReplaceSymbol {
        return Ok((node.byte_range(), reindent(indent)?));
    }
    let body = node
        .child_by_field_name("body")
        .filter(|n| matches!(n.kind(), "class_body" | "interface_body"))
        .ok_or_else(|| {
            AppError::invalid_input("append_member requires a Java class, record or interface.")
        })?;
    let close = body.end_byte() - 1;
    let first = body
        .named_child(0)
        .map(|child| indent_at(source, child.start_byte()));
    let member = first
        .filter(|s| s.len() > indent.len())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{indent}    "));
    let content = reindent(&member)?;
    let line = source[..close].rfind('\n').map_or(0, |i| i + 1);
    if source[line..close].trim().is_empty() {
        Ok((line..line, format!("{member}{content}{newline}")))
    } else {
        Ok((
            close..close,
            format!("{newline}{member}{content}{newline}{indent}"),
        ))
    }
}

fn text_edit(change: &FileChange, source: &str, newline: &str) -> AppResult<Edit> {
    if change.operation == ReplaceText {
        let old = change.old_text.as_deref().unwrap();
        if old.is_empty() {
            return Err(AppError::invalid_input("old_text cannot be empty."));
        }
        let Some(start) = source.find(old) else {
            return Err(failure(
                "TEXT_NOT_FOUND",
                StatusCode::BAD_REQUEST,
                "old_text did not match.",
            ));
        };
        if source.rfind(old) != Some(start) {
            return Err(failure(
                "AMBIGUOUS_TEXT_MATCH",
                StatusCode::BAD_REQUEST,
                "Use a longer unique old_text.",
            ));
        }
        return Ok((start..start + old.len(), change.new_text.clone().unwrap()));
    }
    let (start, end) = (change.start_line.unwrap(), change.end_line.unwrap());
    if start == 0 || start > end {
        return Err(AppError::invalid_input("Invalid inclusive line range."));
    }
    let mut lines = source.split_inclusive('\n');
    let offset = lines.by_ref().take(start - 1).map(str::len).sum::<usize>();
    let mut stop = offset;
    for _ in start..=end {
        stop += lines
            .next()
            .ok_or_else(|| AppError::invalid_input("Line range exceeds file."))?
            .len();
    }
    let mut replacement = change
        .content
        .clone()
        .unwrap()
        .replace("\r\n", "\n")
        .replace('\n', newline);
    if !replacement.is_empty() && !replacement.ends_with('\n') && source[..stop].ends_with('\n') {
        replacement.push_str(newline);
    }
    Ok((offset..stop, replacement))
}

pub(super) fn apply(
    path: &str,
    original: Option<&str>,
    changes: &[&FileChange],
    max: usize,
) -> AppResult<(String, bool)> {
    let lang = Lang::from_path(path);
    let source = original.unwrap_or_default();
    if source.contains('\0') {
        return Err(AppError::invalid_input("Binary file."));
    }
    let create = changes.iter().any(|c| c.operation == CreateFile);
    let result = if create {
        if original.is_some() {
            return Err(failure(
                "FILE_ALREADY_EXISTS",
                StatusCode::CONFLICT,
                format!("{path} exists."),
            ));
        }
        if changes.len() != 1 {
            return Err(AppError::invalid_input(
                "create_file must be the only edit to its path.",
            ));
        }
        changes[0].content.clone().unwrap()
    } else {
        if original.is_none() {
            return Err(failure(
                "PATH_NOT_FOUND",
                StatusCode::NOT_FOUND,
                format!("{path} not found."),
            ));
        }
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut nodes = Vec::new();
        let tree;
        if changes
            .iter()
            .any(|c| matches!(c.operation, ReplaceSymbol | AppendMember))
        {
            if lang != Lang::Java {
                return Err(AppError::invalid_input(
                    "Symbol editing requires a Java file.",
                ));
            }
            tree = outline::parse_tree(lang, source)
                .filter(|t| !t.root_node().has_error())
                .ok_or_else(|| invalid_syntax(path))?;
            declarations(tree.root_node(), source, "", &mut nodes, 0)?;
        }
        let mut edits = Vec::new();
        let mut remaining = max;
        for c in changes {
            let edit = match c.operation {
                ReplaceSymbol | AppendMember => java_edit(c, source, &nodes, newline, remaining)?,
                _ => text_edit(c, source, newline)?,
            };
            remaining = remaining
                .checked_sub(edit.1.len())
                .ok_or_else(|| AppError::invalid_input("Edits exceed file limit."))?;
            edits.push(edit);
        }
        edits.sort_by_key(|e| e.0.start);
        let mut output = String::new();
        let mut offset = 0;
        let mut previous = None;
        for (span, text) in edits {
            if span.start < offset || previous == Some(span.start) {
                return Err(failure(
                    "OVERLAPPING_CHANGES",
                    StatusCode::BAD_REQUEST,
                    format!("Edits overlap in {path}."),
                ));
            }
            output.push_str(&source[offset..span.start]);
            output.push_str(&text);
            offset = span.end;
            previous = Some(span.start);
        }
        output.push_str(&source[offset..]);
        output
    };
    if result.len() > max || result.contains('\0') {
        return Err(AppError::invalid_input(
            "Output exceeds file limit or contains NUL.",
        ));
    }
    if original == Some(result.as_str()) {
        return Err(failure(
            "NO_CHANGES",
            StatusCode::BAD_REQUEST,
            format!("Unchanged file {path}."),
        ));
    }
    let json = path.to_ascii_lowercase().ends_with(".json");
    if json && serde_json::from_str::<serde_json::Value>(&result).is_err() {
        return Err(invalid_syntax(path));
    }
    if lang.validates_edits() {
        let tree = outline::parse_tree(lang, &result).ok_or_else(|| invalid_syntax(path))?;
        if tree.root_node().has_error() {
            return Err(invalid_syntax(path));
        }
        if lang == Lang::Java {
            let mut nodes = Vec::new();
            declarations(tree.root_node(), &result, "", &mut nodes, 0)?;
            let mut unique = std::collections::HashSet::new();
            if nodes.iter().any(|(name, params, node)| {
                !unique.insert((name, params, node.kind() == "constructor_declaration"))
            }) {
                return Err(AppError::invalid_input(
                    "Duplicate Java declaration signature.",
                ));
            }
        }
    }
    Ok((result, json || lang.validates_edits()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn java_edits_validate_declarations_even_with_malformed_jdbc_sql() {
        let code = r#"import org.springframework.jdbc.core.JdbcTemplate;
class Dao {
 JdbcTemplate db;
 void run() {
  db.execute("SELECT * FROM broken WHERE (");
  db.execute("DELETE FROM logs");
 }
}"#;
        let replace = |name| {
            let edit: FileChange = serde_json::from_value(json!({
                "path":"Dao.java", "operation":"replace_symbol", "symbol_name":name,
                "content":"void run() {}"
            }))
            .unwrap();
            apply("Dao.java", Some(code), &[&edit], 1024)
        };
        assert!(replace("Dao.run.SQL.DELETE[0]").is_err());
        assert!(replace("Dao.run").unwrap().0.contains("void run() {}"));
        let edit: FileChange = serde_json::from_value(json!({
            "path":"Dao.java", "operation":"replace_text", "old_text":"logs", "new_text":"events"
        }))
        .unwrap();
        assert!(apply("Dao.java", Some(code), &[&edit], 1024).unwrap().1);
    }

    #[test]
    fn tolerant_grammars_do_not_gate_text_edits() {
        for path in ["app.yaml", "a.xml", "vendor.sql", "A.cs", "main.kts"] {
            let edit: FileChange = serde_json::from_value(
                json!({"path":path,"operation":"create_file","content":"{{ .Values.x }}"}),
            )
            .unwrap();
            assert!(!apply(path, None, &[&edit], 1024).unwrap().1);
        }
    }

    #[test]
    fn refuse_unsafe_paths_or_mixed_edit_fields() {
        let mut edit: FileChange =
            serde_json::from_value(json!({"path":"file","operation":"create_file","content":"x"}))
                .unwrap();
        for path in [
            "",
            "/root",
            "a//b",
            "../p",
            "a/./b",
            "dir/.GiT/config",
            "a\\b",
            "x\ny",
            "c:/foo",
        ] {
            edit.path = path.into();
            assert!(validate(&edit).is_err(), "{path}");
        }
        edit.path = "a.txt".into();
        edit.new_text = Some("x".into());
        assert!(validate(&edit).is_err());
    }

    #[test]
    fn reject_binary_and_non_java_symbol_edits() {
        let edit:FileChange=serde_json::from_value(json!({"path":"x.rs","operation":"append_member","symbol_name":"X","content":"void test() {}"})).unwrap();
        assert!(apply("x.rs", Some("struct X {}"), &[&edit], 1024).is_err());
        let edit: FileChange = serde_json::from_value(
            json!({"path":"x","operation":"replace_text","old_text":"x","new_text":"y"}),
        )
        .unwrap();
        assert!(apply("x", Some("x\0"), &[&edit], 1024).is_err());
        assert!(apply("x", Some("xx"), &[&edit], 1024).is_err());
    }
}
