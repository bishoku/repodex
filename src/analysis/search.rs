use std::sync::Arc;

use super::{outline, ParsedFileIndex, SymbolCache};
use regex::Regex;
use strsim::levenshtein;
use tree_sitter::Node;

use crate::analysis::languages::SupportedLanguage;
use crate::models::{MatchMode, SymbolKind, SymbolNode, UsageMatch, UsageScopeFilter};

/// Flatten a hierarchical `SymbolNode` tree into a linear list in source order.
pub fn flatten_symbols(symbols: &[SymbolNode]) -> Vec<&SymbolNode> {
    fn append<'a>(nodes: &'a [SymbolNode], flat: &mut Vec<&'a SymbolNode>) {
        flat.reserve(nodes.len());
        for node in nodes {
            flat.push(node);
            if !node.children.is_empty() {
                append(&node.children, flat);
            }
        }
    }
    let mut flat = Vec::new();
    append(symbols, &mut flat);
    flat
}

/// Split Java parameter selectors once per query. Parameter names and
/// annotations are deliberately absent from the declaration's lookup key.
pub(crate) struct SymbolQuery<'a> {
    original: &'a str,
    name: &'a str,
    parameters: Option<String>,
}

impl<'a> SymbolQuery<'a> {
    pub fn new(query: &'a str) -> Self {
        let q = query.trim();
        match q.find('(') {
            Some(i) if q.ends_with(')') => Self {
                original: q,
                name: q[..i].trim(),
                parameters: Some(q[i..].split_whitespace().collect()),
            },
            _ => Self {
                original: q,
                name: q,
                parameters: None,
            },
        }
    }

    pub fn in_file(&self, index: &ParsedFileIndex) -> &str {
        if index.java.is_none() {
            return self.original;
        }
        index
            .java
            .as_ref()
            .and_then(|facts| facts.package.as_deref())
            .and_then(|pkg| self.name.strip_prefix(pkg)?.strip_prefix('.'))
            .unwrap_or(self.name)
    }

    pub fn accepts(&self, index: &ParsedFileIndex, sym: &SymbolNode) -> bool {
        index.java.is_none()
            || self
                .parameters
                .as_ref()
                .is_none_or(|p| sym.java_method.as_ref().is_some_and(|m| m.parameters == *p))
    }
}

/// Preserve the previous name precedence. A tie involving Java methods
/// needs an explicit owner or parameter list rather than source-order selection.
pub(crate) fn resolve_symbol<'a>(
    index: &'a ParsedFileIndex,
    query: &str,
) -> crate::error::AppResult<Option<&'a SymbolNode>> {
    if index.incomplete {
        return Err(crate::error::AppError::invalid_input(
            "Structural index limit reached. Use line ranges or text search for this file.",
        ));
    }
    let selector = SymbolQuery::new(query);
    let q = selector.in_file(index);
    let mut best = u8::MAX;
    let mut hits = Vec::new();
    for sym in flatten_symbols(&index.symbols) {
        if !selector.accepts(index, sym) {
            continue;
        }
        let qualified = &sym.qualified_name;
        let rank = if qualified == q {
            0
        } else if sym.name == q {
            1
        } else if qualified.eq_ignore_ascii_case(q) {
            2
        } else if sym.name.eq_ignore_ascii_case(q) {
            3
        } else if qualified.len() > q.len()
            && qualified.as_bytes()[qualified.len() - q.len() - 1] == b'.'
            && qualified.as_bytes()[qualified.len() - q.len()..].eq_ignore_ascii_case(q.as_bytes())
        {
            4
        } else {
            continue;
        };
        if rank < best {
            hits.clear();
            best = rank;
        }
        if rank == best {
            hits.push(sym);
        }
    }
    if hits.len() > 1
        && (hits.iter().any(|s| s.java_method.is_some())
            || matches!(
                index.language.as_str(),
                "csharp" | "kotlin" | "yaml" | "xml" | "sql"
            ))
    {
        let options = hits
            .iter()
            .take(8)
            .map(|s| {
                let params = s.java_method.as_ref().map_or("", |m| m.parameters.as_str());
                format!(
                    "{}{} [{}-{}]",
                    s.qualified_name, params, s.start_line, s.end_line
                )
            })
            .collect::<Vec<_>>();
        return Err(crate::error::AppError::InvalidInput {
            message: format!("Multiple definitions match '{query}'."),
            suggestion: Some(format!(
                "Specify a qualified name, Java signature or line range. Candidates include {}",
                options.join(", ")
            )),
        });
    }
    Ok(hits.first().copied())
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
            (dist + bonus, s.lookup_name())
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

    if max_suggestions == 0 {
        return Vec::new();
    }
    let req_len = req_lower.chars().count();
    let base_len = req_base.chars().count();
    let mut best = std::collections::BinaryHeap::new();
    for path in all_paths {
        let lower = path.to_ascii_lowercase();
        let base = lower.rsplit('/').next().unwrap_or(&lower);
        let penalty = if lower.contains(req_base) { 0 } else { 3 };
        // Length difference bounds edit distance from below. Prune only
        // candidates that cannot beat the current top K, including ties.
        let full_bound = req_len.abs_diff(lower.chars().count());
        let base_bound = base_len.abs_diff(base.chars().count());
        let bound = (full_bound.min(base_bound) + penalty, path);
        if best.len() == max_suggestions && best.peek().is_some_and(|worst| bound >= *worst) {
            continue;
        }
        let mut distance = levenshtein(req_base, base);
        if full_bound < distance {
            distance = distance.min(levenshtein(&req_lower, &lower));
        }
        best.push((distance + penalty, path));
        if best.len() > max_suggestions {
            best.pop();
        }
    }
    best.into_sorted_vec()
        .into_iter()
        .map(|(_, p)| p.clone())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Relevance {
    Qualified,
    Name,
    Folded,
    Prefix,
    Substring,
}

/// Preserve ASCII case folding without allocating lowercase strings per symbol.
pub(crate) fn symbol_rank(
    sym: &SymbolNode,
    query: &str,
    mode: MatchMode,
    kinds: Option<&[SymbolKind]>,
) -> Option<Relevance> {
    if query.is_empty() || kinds.is_some_and(|k| !k.is_empty() && !k.contains(&sym.kind)) {
        return None;
    }
    if sym.qualified_name == query {
        return Some(Relevance::Qualified);
    }
    if sym.name == query {
        return Some(Relevance::Name);
    }
    let names = [sym.name.as_bytes(), sym.qualified_name.as_bytes()];
    let q = query.as_bytes();
    if names.iter().any(|s| s.eq_ignore_ascii_case(q)) {
        return Some(Relevance::Folded);
    }
    if matches!(mode, MatchMode::Exact) {
        return None;
    }
    if names
        .iter()
        .any(|s| s.get(..q.len()).is_some_and(|p| p.eq_ignore_ascii_case(q)))
    {
        return Some(Relevance::Prefix);
    }
    if matches!(mode, MatchMode::Substring)
        && names
            .iter()
            .any(|s| s.windows(q.len()).any(|part| part.eq_ignore_ascii_case(q)))
    {
        return Some(Relevance::Substring);
    }
    None
}

/// Opt-in metadata queries retain the original declaration as the read selector.
pub(crate) fn metadata_hit<'a>(
    index: &'a ParsedFileIndex,
    sym: &'a SymbolNode,
    q: &str,
    mode: MatchMode,
    kinds: Option<&[SymbolKind]>,
) -> Option<(Relevance, &'a str)> {
    let java = index.java.as_ref()?;
    if kinds.is_some_and(|k| !k.is_empty() && !k.contains(&sym.kind)) {
        return None;
    }
    let rank = |name: &str, needle: &str| {
        if name.eq_ignore_ascii_case(needle) {
            Some(Relevance::Name)
        } else if !matches!(mode, MatchMode::Exact)
            && name
                .as_bytes()
                .get(..needle.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(needle.as_bytes()))
        {
            Some(Relevance::Prefix)
        } else if matches!(mode, MatchMode::Substring)
            && !needle.is_empty()
            && name
                .as_bytes()
                .windows(needle.len())
                .any(|s| s.eq_ignore_ascii_case(needle.as_bytes()))
        {
            Some(Relevance::Substring)
        } else {
            None
        }
    };
    if let Some(needle) = q.strip_prefix('@') {
        if needle.is_empty() {
            return None;
        }
        return sym
            .annotations
            .iter()
            .filter_map(|a| {
                let name = a.strip_prefix('@')?.split(['(', ' ']).next()?;
                rank(
                    if needle.contains('.') {
                        name
                    } else {
                        name.rsplit('.').next()?
                    },
                    needle,
                )
                .map(|r| (r, a.split(['(', ' ']).next().unwrap_or("")))
            })
            .min();
    }
    if !q.contains('/') || sym.java_method.is_none() {
        return None;
    }
    java.spring
        .as_ref()?
        .routes
        .get(&sym.lookup_name())?
        .iter()
        .filter_map(|route| {
            let key = if q.starts_with('/') {
                route.split_once(' ')?.1
            } else {
                route
            };
            Some((rank(key, q)?, route.as_str()))
        })
        .min()
}

/// Find the innermost AST symbol enclosing `line_1based`, returning its `qualified_name`.
pub fn find_enclosing_symbol(symbols: &[SymbolNode], line_1based: usize) -> Option<String> {
    enclosing_in_flat(&flatten_symbols(symbols), line_1based)
}

fn enclosing_in_flat(symbols: &[&SymbolNode], line_1based: usize) -> Option<String> {
    let mut best: Option<(usize, &SymbolNode)> = None;
    for sym in symbols {
        if sym.start_line <= line_1based && line_1based <= sym.end_line {
            let span = sym.end_line.saturating_sub(sym.start_line);
            match best {
                Some((best_span, _)) if span <= best_span => {
                    best = Some((span, sym));
                }
                None => {
                    best = Some((span, sym));
                }
                _ => {}
            }
        }
    }
    best.map(|(_, sym)| sym.lookup_name())
}

/// Format 1-based inclusive line range `[start_line..=end_line]` with aligned line numbers.
pub fn format_numbered_lines(source: &str, start_line: usize, end_line: usize) -> String {
    IndexedSource::new(source.into()).render(start_line, end_line)
}

/// Request-local offsets, shared by every read of a blob in the same batch.
pub(crate) struct IndexedSource<'a> {
    pub source: std::borrow::Cow<'a, str>,
    starts: Vec<usize>,
}

impl<'a> IndexedSource<'a> {
    pub fn new(source: std::borrow::Cow<'a, str>) -> Self {
        let starts = if source.is_empty() {
            Vec::new()
        } else {
            compute_line_starts(&source)
        };
        Self { source, starts }
    }

    pub fn len(&self) -> usize {
        self.starts.len()
    }

    pub fn render(&self, start: usize, end: usize) -> String {
        if start == 0 || start > self.len() {
            return String::new();
        }
        let end = end.min(self.len()).max(start);
        numbered_range(&self.source, &self.starts, start, end)
    }
}

fn numbered_range(source: &str, starts: &[usize], start: usize, end: usize) -> String {
    use std::fmt::Write;
    let width = end.to_string().len().max(2);
    let mut snippet = String::new();
    for n in start..=end {
        if n > start {
            snippet.push('\n');
        }
        let stop = starts.get(n).copied().unwrap_or(source.len());
        let text = source[starts[n - 1]..stop].lines().next().unwrap_or("");
        write!(snippet, "{n:>width$} | {text}").unwrap();
    }
    snippet
}

/// Count distinct matching lines, retaining only the first page per file.
/// Render after merging files so discarded results never allocate snippets.
pub(crate) struct UsageLines {
    pub total: usize,
    lines: Vec<usize>,
    starts: Vec<usize>,
    index: Arc<ParsedFileIndex>,
}

impl UsageLines {
    pub fn render(
        &self,
        path: &str,
        source: &str,
        context: usize,
        limit: usize,
    ) -> Vec<UsageMatch> {
        let flat = flatten_symbols(&self.index.symbols);
        self.lines
            .iter()
            .take(limit)
            .map(|&line| {
                let start = line.saturating_sub(context).max(1);
                let end = (line + context).min(self.starts.len());
                let snippet = numbered_range(source, &self.starts, start, end);
                UsageMatch {
                    path: path.to_owned(),
                    line,
                    snippet,
                    enclosing_symbol: enclosing_in_flat(&flat, line),
                }
            })
            .collect()
    }
}

pub(crate) struct UsageQuery<'a> {
    pub regex: &'a Regex,
    pub is_regex: bool,
    pub scope: UsageScopeFilter,
    pub limit: usize,
}

impl UsageQuery<'_> {
    pub fn scan(
        &self,
        cache: &SymbolCache,
        sha: &str,
        path: &str,
        source: &str,
    ) -> Option<UsageLines> {
        if !self.regex.is_match(source) {
            return None;
        }
        let lang = SupportedLanguage::from_path(path);
        let tree = if !matches!(self.scope, UsageScopeFilter::All) && lang.is_ast_supported() {
            Some(outline::parse_tree(lang, source)?)
        } else {
            None
        };
        if tree.is_none() && matches!(self.scope, UsageScopeFilter::CallSitesOnly) {
            return None;
        }
        let starts = compute_line_starts(source);
        let mut lines = Vec::new();
        let mut total = 0;
        let mut last = 0;
        for m in self.regex.find_iter(source) {
            let line = byte_offset_to_line(&starts, m.start());
            if line == last {
                continue;
            }
            if let Some(t) = &tree {
                if !passes_ast_scope_filter(
                    t.root_node(),
                    m.start(),
                    m.end(),
                    self.scope,
                    self.is_regex,
                ) {
                    continue;
                }
            }
            total += 1;
            last = line;
            if total <= self.limit {
                lines.push(line);
            }
        }
        if total == 0 {
            return None;
        }
        let index = if tree.is_some() {
            cache.index_tree(sha, lang, source, tree.as_ref())
        } else {
            cache.get_or_parse(sha, path, source)
        };
        Some(UsageLines {
            total,
            lines,
            starts,
            index,
        })
    }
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
    is_regex: bool,
) -> bool {
    let Some(node) = root.descendant_for_byte_range(start_byte, end_byte) else {
        return false;
    };
    let mut cur = Some(node);
    let mut interpolated = false;
    let mut matched = matches!(scope_filter, UsageScopeFilter::CodeOnly);
    while let Some(n) = cur {
        if matches!(n.kind(), "interpolation" | "template_substitution") {
            interpolated = true;
        }
        if is_comment_or_string_kind(n.kind()) && !interpolated {
            return false;
        }
        if !matched {
            if let Some(target) = call_target(n) {
                matched = if is_regex {
                    target.start_byte() <= start_byte && end_byte <= target.end_byte()
                } else {
                    target.byte_range() == (start_byte..end_byte)
                };
            }
        }
        cur = n.parent();
    }
    matched
}

/// Resolve only the called name. Receiver, type arguments and ordinary
/// arguments are not calls, even when they share the same identifier.
fn call_target(call: Node<'_>) -> Option<Node<'_>> {
    let field = match call.kind() {
        "method_invocation" => "name",
        "object_creation_expression" => "type",
        "call_expression" | "call" | "invocation_expression" => "function",
        "new_expression" => "constructor",
        "macro_invocation" => "macro",
        _ => return None,
    };
    let mut target = call.child_by_field_name(field).or_else(|| {
        (call.kind() == "call_expression")
            .then(|| call.named_child(0))
            .flatten()
    })?;
    loop {
        target = match target.kind() {
            "member_access_expression" | "generic_name" => target
                .child_by_field_name("name")
                .or_else(|| target.named_child(0))?,
            "navigation_expression" => {
                target.named_child(target.named_child_count().checked_sub(1)?)?
            }
            "member_expression" => target.child_by_field_name("property")?,
            "selector_expression" | "field_expression" => target.child_by_field_name("field")?,
            "attribute" => target.child_by_field_name("attribute")?,
            "scoped_identifier" | "scoped_type_identifier" => target
                .child_by_field_name("name")
                .or_else(|| target.named_child(target.named_child_count().checked_sub(1)?))?,
            "generic_function" => target.child_by_field_name("function")?,
            "generic_type" | "parenthesized_expression" | "non_null_expression" => {
                target.named_child(0)?
            }
            "identifier"
            | "type_identifier"
            | "field_identifier"
            | "property_identifier"
            | "private_property_identifier" => return Some(target),
            _ => return None,
        };
    }
}

fn is_comment_or_string_kind(kind: &str) -> bool {
    matches!(
        kind,
        "comment"
            | "Comment"
            | "multiline_comment"
            | "literal"
            | "verbatim_string_literal"
            | "multiline_string_literal"
            | "interpolated_string_expression"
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
        // Rust impl methods are logical children outside their owner's span.
        let mut child_matches = Vec::new();
        if !sym.children.is_empty() {
            collect_overlapping(&sym.children, start_line, end_line, &mut child_matches);
        }
        if !child_matches.is_empty() {
            if sym.java_method.is_some() && sym.end_line >= start_line && sym.start_line <= end_line
            {
                out.push(sym.lookup_name());
            }
            out.extend(child_matches);
        } else if sym.end_line >= start_line && sym.start_line <= end_line {
            out.push(sym.lookup_name());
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
    let identifier = |c: char| c.is_alphanumeric() || c == '_';
    import_stmt.match_indices(token).any(|(pos, _)| {
        !import_stmt[..pos]
            .chars()
            .next_back()
            .is_some_and(identifier)
            && !import_stmt[pos + token.len()..]
                .chars()
                .next()
                .is_some_and(identifier)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_boundaries_are_unicode_safe() {
        assert!(!import_matches_token("import x.ÖdemeServisi;", "Ödeme"));
        assert!(!import_matches_token("import x.Ödeme;", "deme"));
        assert!(import_matches_token(
            "import x.ÖdemeServisi, y.Ödeme;",
            "Ödeme"
        ));
    }

    #[test]
    fn bounded_path_suggestions_agree_with_full_scoring() {
        let paths: Vec<_> = [
            "src/Pay.java",
            "Pay.java",
            "api/Pay.java",
            "src/Payment.java",
            "src/Ödeme.java",
            "test/pay.js",
            "a/b/c/d/e/long/path.ts",
            "app.js",
            "src/Pay.ts",
        ]
        .map(String::from)
        .into();
        for req in ["Pay.java", "src/Ödem.java", "a/PaY.js", "x", "README.md"] {
            let lower = req.to_ascii_lowercase();
            let base = lower.rsplit('/').next().unwrap();
            let mut expected = paths.clone();
            expected.sort_by_key(|path| {
                let p = path.to_ascii_lowercase();
                let dist =
                    levenshtein(&lower, &p).min(levenshtein(base, p.rsplit('/').next().unwrap()));
                (dist + if p.contains(base) { 0 } else { 3 }, path.clone())
            });
            for k in 0..=paths.len() {
                assert_eq!(suggest_paths(&paths, req, k), expected[..k]);
            }
        }
    }

    #[test]
    fn cold_filtered_scan_builds_outline_and_counts_lines_in_one_parse() {
        let cache = SymbolCache::new(1);
        let query = UsageQuery {
            regex: &Regex::new("pay").unwrap(),
            is_regex: false,
            scope: UsageScopeFilter::CodeOnly,
            limit: 1,
        };
        let source = "fn run(){\n pay(); pay();\n pay();\n}";
        let before = outline::PARSES.get();
        let lines = query.scan(&cache, "abc", "a.rs", source).unwrap();
        assert_eq!(outline::PARSES.get() - before, 1);
        assert_eq!(lines.total, 2);
        assert_eq!(lines.lines, [2]);
        assert_eq!(cache.get("abc", "a.rs").unwrap().symbols[0].name, "run");
        assert_eq!(
            lines.render("a.rs", source, 1, 1)[0].snippet,
            format_numbered_lines(source, 1, 3)
        );
    }

    #[test]
    fn code_only_ignores_comments_in_new_grammars() {
        let cache = SymbolCache::new(10);
        let query = UsageQuery {
            regex: &Regex::new("charge").unwrap(),
            is_regex: false,
            scope: UsageScopeFilter::CodeOnly,
            limit: 3,
        };
        for (path, source) in [
            ("a.cs", "// charge\nclass charge {}"),
            ("a.kt", "// charge\nclass charge"),
            ("a.sql", "-- charge\nCREATE TABLE charge (id INT);"),
            ("a.yml", "# charge\ncharge: true"),
            ("a.xml", "<!-- charge -->\n<charge/>"),
        ] {
            assert_eq!(
                query.scan(&cache, path, path, source).unwrap().lines,
                [2],
                "{path}"
            );
        }
    }

    #[test]
    fn only_terminal_callees_match_across_grammars() {
        let cache = SymbolCache::new(32);
        let query = UsageQuery {
            regex: &Regex::new("charge").unwrap(),
            is_regex: false,
            scope: UsageScopeFilter::CallSitesOnly,
            limit: 3,
        };
        for (path, source) in [
            ("a.java", "class C { void f(){ obj.charge(); } }"),
            ("a.cs", "class C { void f(){obj.charge();} }"),
            ("a.kt", "fun f(){obj.charge()}"),
            ("a.go", "package p\nfunc f(){ obj.charge() }"),
            ("a.rs", "fn f(){ obj.charge(); }"),
            ("a.ts", "obj.charge<T>()"),
            ("a.tsx", "obj.charge()"),
            ("a.js", "obj.charge()"),
            ("a.py", "obj.charge()"),
            ("b.rs", "fn f(){ module::charge!(); }"),
        ] {
            assert_eq!(
                query
                    .scan(&cache, path, path, source)
                    .unwrap_or_else(|| panic!("{path}"))
                    .total,
                1
            );
        }
        assert!(query.scan(&cache, "txt", "a.txt", "charge()").is_none());
        let source = "charge.other()\r\nother(charge)\r\nrecharge()\r\nrun(charge()); charge()\r\n// charge()\r\n`x ${charge()}`";
        let hits = query.scan(&cache, "calls", "a.js", source).unwrap();
        assert_eq!(hits.lines, [4, 6]);
        assert_eq!(
            hits.render("a.js", source, 0, 1)[0].snippet,
            " 4 | run(charge()); charge()"
        );
    }
}

#[test]
fn indexed_source_keeps_line_boundaries() {
    let file = IndexedSource::new("α\r\n\nabc\n".into());
    assert_eq!(file.len(), 3);
    assert_eq!(file.render(1, 9), " 1 | α\n 2 | \n 3 | abc");
    assert_eq!(file.render(3, 3), " 3 | abc");
    assert_eq!(IndexedSource::new("".into()).len(), 0);
}
