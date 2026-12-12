use std::collections::BTreeSet;

use regex::Regex;
use strsim::levenshtein;
use tree_sitter::{Node, Parser};

use crate::analysis::languages::SupportedLanguage;
use crate::models::{MatchMode, SymbolKind, SymbolNode, UsageMatch, UsageScopeFilter};

/// Flatten a hierarchical `SymbolNode` tree into a linear list in source order.
pub fn flatten_symbols(symbols: &[SymbolNode]) -> Vec<&SymbolNode> {
    let mut flat = Vec::new();
    for sym in symbols {
        flat.push(sym);
        if !sym.children.is_empty() {
            flat.extend(flatten_symbols(&sym.children));
        }
    }
    flat
}

/// Find a symbol in a file by exact qualified name, simple name, or suffix match.
pub fn find_symbol_in_file<'a>(symbols: &'a [SymbolNode], query: &str) -> Option<&'a SymbolNode> {
    let flat = flatten_symbols(symbols);
    let q = query.trim();
    let q_lower = q.to_ascii_lowercase();

    // 1. Exact qualified name (case-sensitive)
    if let Some(s) = flat.iter().find(|s| s.qualified_name == q) {
        return Some(*s);
    }
    // 2. Exact simple name (case-sensitive)
    if let Some(s) = flat.iter().find(|s| s.name == q) {
        return Some(*s);
    }
    // 3. Exact qualified name (case-insensitive)
    if let Some(s) = flat
        .iter()
        .find(|s| s.qualified_name.to_ascii_lowercase() == q_lower)
    {
        return Some(*s);
    }
    // 4. Exact simple name (case-insensitive)
    if let Some(s) = flat.iter().find(|s| s.name.to_ascii_lowercase() == q_lower) {
        return Some(*s);
    }
    // 5. Qualified suffix match (e.g. "OrderService.createOrder" matching "com.OrderService.createOrder")
    let suffix = format!(".{q_lower}");
    if let Some(s) = flat
        .iter()
        .find(|s| s.qualified_name.to_ascii_lowercase().ends_with(&suffix))
    {
        return Some(*s);
    }

    None
}

/// Suggest up to `max_suggestions` closest symbol names using Levenshtein distance & substring similarity.
pub fn suggest_symbols(symbols: &[SymbolNode], query: &str, max_suggestions: usize) -> Vec<String> {
    let flat = flatten_symbols(symbols);
    let q_lower = query.trim().to_ascii_lowercase();
    if flat.is_empty() || q_lower.is_empty() {
        return Vec::new();
    }

    let mut scored: Vec<(usize, String)> = flat
        .into_iter()
        .map(|s| {
            let qn_lower = s.qualified_name.to_ascii_lowercase();
            let n_lower = s.name.to_ascii_lowercase();
            let dist = levenshtein(&q_lower, &qn_lower).min(levenshtein(&q_lower, &n_lower));
            let bonus = if qn_lower.contains(&q_lower) || n_lower.contains(&q_lower) {
                0
            } else {
                2
            };
            (dist + bonus, s.qualified_name.clone())
        })
        .collect();

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.dedup_by(|a, b| a.1 == b.1);
    scored
        .into_iter()
        .take(max_suggestions)
        .map(|(_, name)| name)
        .collect()
}

/// Suggest up to `max_suggestions` closest file paths for `PATH_NOT_FOUND` errors.
pub fn suggest_paths(all_paths: &[String], requested: &str, max_suggestions: usize) -> Vec<String> {
    let req_lower = requested.trim().to_ascii_lowercase();
    let req_base = req_lower.rsplit('/').next().unwrap_or(&req_lower);

    let mut scored: Vec<(usize, &String)> = all_paths
        .iter()
        .map(|p| {
            let p_lower = p.to_ascii_lowercase();
            let p_base = p_lower.rsplit('/').next().unwrap_or(&p_lower);
            let dist = levenshtein(&req_lower, &p_lower).min(levenshtein(req_base, p_base));
            let bonus = if p_lower.contains(req_base) { 0 } else { 3 };
            (dist + bonus, p)
        })
        .collect();

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(max_suggestions)
        .map(|(_, p)| p.clone())
        .collect()
}

/// Returns true if a `SymbolNode` matches `query`, `mode`, and optional `kinds` filter.
pub fn matches_symbol_query(
    sym: &SymbolNode,
    query_lower: &str,
    mode: MatchMode,
    kinds: Option<&[SymbolKind]>,
) -> bool {
    if let Some(allowed) = kinds {
        if !allowed.is_empty() && !allowed.contains(&sym.kind) {
            return false;
        }
    }

    let name_lower = sym.name.to_ascii_lowercase();
    let qn_lower = sym.qualified_name.to_ascii_lowercase();

    match mode {
        MatchMode::Exact => name_lower == query_lower || qn_lower == query_lower,
        MatchMode::Prefix => {
            name_lower.starts_with(query_lower) || qn_lower.starts_with(query_lower)
        }
        MatchMode::Substring => name_lower.contains(query_lower) || qn_lower.contains(query_lower),
    }
}

/// Find the innermost AST symbol enclosing `line_1based`, returning its `qualified_name`.
pub fn find_enclosing_symbol(symbols: &[SymbolNode], line_1based: usize) -> Option<String> {
    let mut best: Option<(usize, &str)> = None;
    for sym in flatten_symbols(symbols) {
        if sym.start_line <= line_1based && line_1based <= sym.end_line {
            let span = sym.end_line.saturating_sub(sym.start_line);
            match best {
                Some((best_span, _)) if span <= best_span => {
                    best = Some((span, sym.qualified_name.as_str()));
                }
                None => {
                    best = Some((span, sym.qualified_name.as_str()));
                }
                _ => {}
            }
        }
    }
    best.map(|(_, name)| name.to_string())
}

/// Format 1-based inclusive line range `[start_line..=end_line]` with aligned line numbers.
pub fn format_numbered_lines(source: &str, start_line: usize, end_line: usize) -> String {
    let lines: Vec<&str> = source.lines().collect();
    if lines.is_empty() || start_line == 0 || start_line > lines.len() {
        return String::new();
    }
    let clamped_end = end_line.min(lines.len()).max(start_line);
    let width = clamped_end.to_string().len().max(2);

    let mut out = String::new();
    for line_no in start_line..=clamped_end {
        if !out.is_empty() {
            out.push('\n');
        }
        let text = lines[line_no - 1];
        out.push_str(&format!("{line_no:>width$} | {text}"));
    }
    out
}

/// Search for usages/references in a single file with optional Tree-sitter AST scope filtering.
pub fn find_usages_in_file(
    path: &str,
    source: &str,
    symbols: &[SymbolNode],
    regex: &Regex,
    scope_filter: UsageScopeFilter,
    context_lines: usize,
) -> Vec<UsageMatch> {
    // Fast pre-check: if regex doesn't match anywhere in the file, skip AST parsing entirely.
    if !regex.is_match(source) {
        return Vec::new();
    }

    let lang = SupportedLanguage::from_path(path);
    let needs_ast = lang.is_ast_supported() && !matches!(scope_filter, UsageScopeFilter::All);

    let tree = if needs_ast {
        lang.ts_language().and_then(|ts_lang| {
            let mut parser = Parser::new();
            parser.set_language(&ts_lang).ok()?;
            parser.parse(source, None)
        })
    } else {
        None
    };

    // Precompute line start byte offsets for O(log N) byte-offset -> 1-based line mapping.
    let line_starts = compute_line_starts(source);
    let total_lines = line_starts.len();

    let mut matched_lines = BTreeSet::new();
    for m in regex.find_iter(source) {
        if let Some(ref parsed_tree) = tree {
            if !passes_ast_scope_filter(parsed_tree.root_node(), m.start(), m.end(), scope_filter) {
                continue;
            }
        }
        let line_no = byte_offset_to_line(&line_starts, m.start());
        matched_lines.insert(line_no);
    }

    // Drop `tree` before building snippets.
    drop(tree);

    matched_lines
        .into_iter()
        .map(|line_no| {
            let start = line_no.saturating_sub(context_lines).max(1);
            let end = (line_no + context_lines).min(total_lines.max(1));
            let snippet = format_numbered_lines(source, start, end);
            let enclosing_symbol = find_enclosing_symbol(symbols, line_no);
            UsageMatch {
                path: path.to_string(),
                line: line_no,
                enclosing_symbol,
                snippet,
            }
        })
        .collect()
}

fn compute_line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' && idx + 1 < source.len() {
            starts.push(idx + 1);
        }
    }
    starts
}

fn byte_offset_to_line(line_starts: &[usize], offset: usize) -> usize {
    match line_starts.binary_search(&offset) {
        Ok(idx) => idx + 1,
        Err(idx) => idx.max(1),
    }
}

/// Inspect the Tree-sitter AST ancestry of a matched byte range to apply `code_only` / `call_sites_only`.
fn passes_ast_scope_filter(
    root: Node<'_>,
    start_byte: usize,
    end_byte: usize,
    scope_filter: UsageScopeFilter,
) -> bool {
    if matches!(scope_filter, UsageScopeFilter::All) {
        return true;
    }

    let Some(node) = root.descendant_for_byte_range(start_byte, end_byte.max(start_byte)) else {
        return true;
    };

    // Walk up the AST to check for comment/string exclusion and (for CallSitesOnly) call nodes.
    let mut cur = Some(node);
    let mut passed_through_arguments = false;
    let mut inside_call_site = false;

    while let Some(n) = cur {
        let kind = n.kind();
        if is_comment_or_string_kind(kind) {
            return false;
        }
        if matches!(scope_filter, UsageScopeFilter::CallSitesOnly) {
            if is_argument_list_kind(kind) {
                passed_through_arguments = true;
            } else if is_call_node_kind(kind) && !passed_through_arguments {
                inside_call_site = true;
            }
        }
        cur = n.parent();
    }

    match scope_filter {
        UsageScopeFilter::All => true,
        UsageScopeFilter::CodeOnly => true,
        UsageScopeFilter::CallSitesOnly => inside_call_site,
    }
}

fn is_comment_or_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "comment"
            | "line_comment"
            | "block_comment"
            | "string"
            | "string_literal"
            | "interpreted_string_literal"
            | "raw_string_literal"
            | "template_string"
            | "string_fragment"
            | "string_content"
            | "char_literal"
            | "character_literal"
            | "rune_literal"
    )
}

fn is_call_node_kind(kind: &str) -> bool {
    matches!(
        kind,
        "method_invocation"
            | "object_creation_expression"
            | "call_expression"
            | "call"
            | "new_expression"
            | "macro_invocation"
    )
}

fn is_argument_list_kind(kind: &str) -> bool {
    matches!(kind, "argument_list" | "arguments")
}

/// Find the most specific AST symbols overlapping the 1-based inclusive line range `[start_line..=end_line]`.
/// When both a parent container (e.g. class) and a child member (e.g. method) overlap the range,
/// prefers the child member(s) so `affected_symbols` stays concise and actionable.
pub fn find_symbols_overlapping_range(
    symbols: &[SymbolNode],
    start_line: usize,
    end_line: usize,
) -> Vec<String> {
    let mut out = Vec::new();
    collect_overlapping(symbols, start_line, end_line.max(start_line), &mut out);
    out.sort();
    out.dedup();
    out
}

fn collect_overlapping(
    symbols: &[SymbolNode],
    start_line: usize,
    end_line: usize,
    out: &mut Vec<String>,
) {
    for sym in symbols {
        if sym.end_line < start_line || sym.start_line > end_line {
            continue;
        }
        let mut child_matches = Vec::new();
        if !sym.children.is_empty() {
            collect_overlapping(&sym.children, start_line, end_line, &mut child_matches);
        }
        if child_matches.is_empty() {
            out.push(sym.qualified_name.clone());
        } else {
            out.extend(child_matches);
        }
    }
}

/// Derive candidate import matching tokens from a target file path and its top-level AST symbols.
/// Used by `POST /v1/code/dependents` to discover importing files without running an LSP.
pub fn derive_import_tokens(target_path: &str, top_level_symbols: &[SymbolNode]) -> Vec<String> {
    let mut tokens = Vec::new();

    if let Some(stem) = std::path::Path::new(target_path)
        .file_stem()
        .and_then(|s| s.to_str())
    {
        if !matches!(stem, "mod" | "lib" | "index" | "__init__" | "main") && stem.len() >= 2 {
            tokens.push(stem.to_string());
        }
    }

    // For Python/Rust/Go/TS module paths, include parent directory name for index/mod files.
    if tokens.is_empty() {
        if let Some(parent_name) = std::path::Path::new(target_path)
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
        {
            if parent_name.len() >= 2 {
                tokens.push(parent_name.to_string());
            }
        }
    }

    for sym in top_level_symbols {
        if sym.name.len() >= 2 && !tokens.iter().any(|t| t == &sym.name) {
            tokens.push(sym.name.clone());
        }
    }

    tokens
}

/// Returns true if an import statement contains `token` on an identifier/module boundary.
pub fn import_matches_token(import_stmt: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let hay = import_stmt.as_bytes();
    let needle = token.as_bytes();
    if needle.len() > hay.len() {
        return false;
    }

    let mut start = 0;
    while let Some(pos) = import_stmt[start..].find(token) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_ident_byte(hay[abs - 1]);
        let after_idx = abs + needle.len();
        let after_ok = after_idx == hay.len() || !is_ident_byte(hay[after_idx]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
