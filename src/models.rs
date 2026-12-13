use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::{AppError, AppResult, ErrorResponse};

/// Common repository targeting fields shared across all `/v1/code/*` endpoints.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct RepoTarget {
    /// Upstream project key or namespace (e.g. `"PAY"` for Bitbucket DC or an organization name).
    /// Must contain only `[A-Za-z0-9_.-]+` characters.
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    /// Must contain only `[A-Za-z0-9_.-]+` characters.
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git reference: 40-char commit SHA, branch name (e.g. `"main"`, `"feature/auth"`),
    /// tag, full ref (e.g. `"refs/pull-requests/123/from"`), or Bitbucket PR shorthand `"pr:123"`.
    /// Defaults to the repository's `HEAD` / default branch when omitted.
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,
}

impl RepoTarget {
    /// Strictly validates `project_key`, `repo_slug`, and optional `git_ref` against path traversal
    /// and shell/Git flag injection.
    pub fn validate(&self) -> AppResult<()> {
        validate_identifier(&self.project_key, "project_key")?;
        validate_identifier(&self.repo_slug, "repo_slug")?;
        if let Some(ref git_ref) = self.git_ref {
            validate_git_ref(git_ref)?;
        }
        Ok(())
    }
}

pub fn validate_identifier(value: &str, field_name: &str) -> AppResult<()> {
    if value.is_empty() || value.len() > 128 {
        return Err(AppError::invalid_input(format!(
            "Field '{field_name}' must be between 1 and 128 characters."
        )));
    }
    if value == "." || value == ".." || value.contains("..") {
        return Err(AppError::invalid_input(format!(
            "Field '{field_name}' contains forbidden path traversal sequence."
        )));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(AppError::invalid_input(format!(
            "Field '{field_name}' must match [A-Za-z0-9_.-]+."
        )));
    }
    Ok(())
}

pub fn validate_git_ref(git_ref: &str) -> AppResult<()> {
    let trimmed = git_ref.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(AppError::invalid_input(
            "Field 'git_ref' must be between 1 and 256 characters when provided.",
        ));
    }
    if trimmed.starts_with('-') {
        return Err(AppError::invalid_input(
            "Field 'git_ref' must not start with '-'.",
        ));
    }
    if trimmed.contains("..")
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains(' ')
        || trimmed.contains('\\')
        || trimmed.contains("~")
        || trimmed.contains('^')
    {
        return Err(AppError::invalid_input(
            "Field 'git_ref' contains disallowed characters.",
        ));
    }
    Ok(())
}

pub fn validate_repo_path(path: &str) -> AppResult<String> {
    let normalized = path.trim().trim_start_matches('/');
    if normalized.is_empty() {
        return Err(AppError::invalid_input(
            "Field 'path' must be a non-empty repository-relative file path.",
        ));
    }
    if normalized.contains('\0') || normalized.contains('\\') {
        return Err(AppError::invalid_input(
            "Field 'path' contains invalid characters.",
        ));
    }
    for segment in normalized.split('/') {
        if segment == ".." || segment == "." {
            return Err(AppError::invalid_input(
                "Field 'path' must not contain '.' or '..' path segments.",
            ));
        }
    }
    Ok(normalized.to_string())
}

// ============================================================================
// Health & Status Models
// ============================================================================

/// Liveness and readiness response from `GET /healthz`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthResponse {
    /// Service status (`"ok"` when healthy).
    #[schema(example = "ok")]
    pub status: String,
    /// `repodex` crate version.
    #[schema(example = "0.1.0")]
    pub version: String,
    /// Detected system `git --version` string.
    #[schema(example = "git version 2.47.0")]
    pub git_version: String,
    /// Seconds elapsed since the server started.
    #[schema(example = 3600)]
    pub uptime_seconds: u64,
}

/// Disk cache entry summary for a single cached bare repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CachedRepoStatus {
    /// Upstream project key.
    #[schema(example = "PAY")]
    pub project_key: String,
    /// Repository slug.
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,
    /// Total disk usage of the bare repository directory in bytes.
    #[schema(example = 14820352)]
    pub disk_usage_bytes: u64,
    /// UTC timestamp when the repository was last accessed by any code endpoint.
    pub last_accessed_at: DateTime<Utc>,
    /// True if the repository has been idle for at least `idle_eviction_seconds` and can be evicted.
    #[schema(example = false)]
    pub evictable: bool,
}

/// Disk budget and bare-repository cache status returned by `GET /v1/status`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StatusResponse {
    /// Configured maximum disk budget across all cached bare repositories, in bytes.
    #[schema(example = 5368709120_u64)]
    pub max_budget_bytes: u64,
    /// Current aggregate disk usage across all cached bare repositories, in bytes.
    #[schema(example = 29412864_u64)]
    pub used_bytes: u64,
    /// Number of bare repositories currently cached on disk.
    #[schema(example = 2)]
    pub cached_repos_count: usize,
    /// Minimum idle duration (seconds) before a cached repository becomes eligible for LRU eviction.
    #[schema(example = 1800)]
    pub idle_eviction_seconds: u64,
    /// List of cached bare repositories sorted by most recently accessed first.
    pub repos: Vec<CachedRepoStatus>,
}

// ============================================================================
// POST /v1/code/tree
// ============================================================================

/// Request payload for `POST /v1/code/tree` to list repository file paths.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct TreeRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    /// Defaults to repository `HEAD` when omitted.
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// Optional directory prefix to scope the listing (e.g. `"src/main/java"`). Defaults to root `""`.
    #[serde(default)]
    #[schema(example = "src")]
    pub path_prefix: Option<String>,

    /// Maximum directory depth relative to `path_prefix` (default: `4`, max: `15`).
    #[serde(default)]
    #[schema(example = 4, minimum = 1, maximum = 15, default = 4)]
    pub max_depth: Option<usize>,

    /// Optional glob filter applied to file paths (e.g. `"*.java"`, `"**/*.rs"`).
    #[serde(default)]
    #[schema(example = "*.java")]
    pub glob: Option<String>,

    /// Maximum number of file entries to return (default: `500`, max: `5000`).
    #[serde(default)]
    #[schema(example = 500, minimum = 1, maximum = 5000, default = 500)]
    pub limit: Option<usize>,
}

/// Response payload for `POST /v1/code/tree`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TreeResponse {
    /// Full 40-character Git commit SHA resolved for the requested `git_ref`.
    /// Pass this SHA back as `git_ref` in follow-up calls for deterministic, zero-fetch reads.
    #[schema(example = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b")]
    pub resolved_commit: String,
    /// Total number of matching file paths found before applying `limit`.
    #[schema(example = 42)]
    pub total_entries: usize,
    /// True if more entries matched than were returned due to `limit`.
    #[schema(example = false)]
    pub truncated: bool,
    /// Sorted list of matching repository-relative file paths.
    #[schema(example = json!(["src/main.rs", "src/lib.rs"]))]
    pub entries: Vec<String>,
}

// ============================================================================
// POST /v1/code/outline
// ============================================================================

/// Request payload for `POST /v1/code/outline` to extract a token-saving AST outline of a file.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct OutlineRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// Repository-relative path to the source file (e.g. `"src/services/OrderService.java"`).
    #[schema(example = "src/services/OrderService.java")]
    pub path: String,
}

/// Structural AST symbol category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Class,
    Interface,
    Struct,
    Enum,
    Method,
    Function,
    Field,
    Constant,
}

#[derive(Debug, Clone)]
pub(crate) struct JavaMethod {
    pub parameters: String,
    pub overloaded: bool,
}

/// Internal hierarchical AST symbol declaration extracted via Tree-sitter (with function/method bodies stripped).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolNode {
    #[serde(skip)]
    pub(crate) java_method: Option<Box<JavaMethod>>,
    /// Unqualified symbol name (e.g. `"createOrder"`).
    pub name: String,
    /// Fully qualified symbol name within the file (e.g. `"OrderService.createOrder"`).
    pub qualified_name: String,
    /// Structural symbol kind.
    pub kind: SymbolKind,
    /// Compact declaration signature without the implementation body.
    pub signature: String,
    /// Annotations, attributes, or decorators attached to this symbol (e.g. `@Transactional`, `#[derive(Debug)]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<String>,
    /// Leading documentation comment or docstring, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_comment: Option<String>,
    /// 1-based inclusive start line in the source file.
    pub start_line: usize,
    /// 1-based inclusive end line in the source file.
    pub end_line: usize,
    /// Nested child symbols (e.g. methods and fields inside a class, struct, or impl block).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<SymbolNode>,
}

impl SymbolNode {
    /// A lookup key suitable for follow-up reads, including from diff hunks.
    pub(crate) fn lookup_name(&self) -> String {
        if let Some(method) = self.java_method.as_ref().filter(|m| m.overloaded) {
            format!("{}{}", self.qualified_name, method.parameters)
        } else {
            self.qualified_name.clone()
        }
    }
}

/// A non-recursive member symbol (method, field, constant, or nested inner member) inside an `OutlineSymbol`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutlineMember {
    /// Unqualified symbol name (e.g. `"createOrder"`).
    #[schema(example = "createOrder")]
    pub name: String,
    /// Fully qualified symbol name within the file (e.g. `"OrderService.createOrder"`).
    #[schema(example = "OrderService.createOrder")]
    pub qualified_name: String,
    /// Structural symbol kind.
    pub kind: SymbolKind,
    /// Compact declaration signature without the implementation body.
    #[schema(example = "public Order createOrder(OrderRequest req)")]
    pub signature: String,
    /// Annotations, attributes, or decorators attached to this symbol.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<String>,
    /// Leading documentation comment or docstring, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_comment: Option<String>,
    /// 1-based inclusive start line in the source file.
    #[schema(example = 24)]
    pub start_line: usize,
    /// 1-based inclusive end line in the source file.
    #[schema(example = 58)]
    pub end_line: usize,
}

/// Top-level AST symbol declaration returned by `POST /v1/code/outline` (non-recursive OpenAPI schema).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutlineSymbol {
    /// Unqualified symbol name (e.g. `"OrderService"`).
    #[schema(example = "OrderService")]
    pub name: String,
    /// Fully qualified symbol name within the file (e.g. `"OrderService"`).
    #[schema(example = "OrderService")]
    pub qualified_name: String,
    /// Structural symbol kind.
    pub kind: SymbolKind,
    /// Compact declaration signature without the implementation body.
    #[schema(example = "public class OrderService")]
    pub signature: String,
    /// Annotations, attributes, or decorators attached to this symbol.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<String>,
    /// Leading documentation comment or docstring, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_comment: Option<String>,
    /// 1-based inclusive start line in the source file.
    #[schema(example = 10)]
    pub start_line: usize,
    /// 1-based inclusive end line in the source file.
    #[schema(example = 120)]
    pub end_line: usize,
    /// Member symbols (methods, fields, constants, and flattened inner members) declared inside this symbol.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<OutlineMember>,
}

impl OutlineSymbol {
    /// Convert a recursive `SymbolNode` into an acyclic `OutlineSymbol`, flattening any 3rd-level
    /// nested symbols into `children` while preserving their full `qualified_name`.
    pub fn from_node(node: &SymbolNode) -> Self {
        let mut children = Vec::new();
        collect_outline_members(&node.children, &mut children);
        Self {
            name: node.name.clone(),
            qualified_name: node.qualified_name.clone(),
            kind: node.kind,
            signature: node.signature.clone(),
            annotations: node.annotations.clone(),
            doc_comment: node.doc_comment.clone(),
            start_line: node.start_line,
            end_line: node.end_line,
            children,
        }
    }
}

fn collect_outline_members(nodes: &[SymbolNode], out: &mut Vec<OutlineMember>) {
    for n in nodes {
        out.push(OutlineMember {
            name: n.name.clone(),
            qualified_name: n.qualified_name.clone(),
            kind: n.kind,
            signature: n.signature.clone(),
            annotations: n.annotations.clone(),
            doc_comment: n.doc_comment.clone(),
            start_line: n.start_line,
            end_line: n.end_line,
        });
        if !n.children.is_empty() {
            collect_outline_members(&n.children, out);
        }
    }
}

/// Response payload for `POST /v1/code/outline`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutlineResponse {
    /// Resolved 40-character Git commit SHA.
    #[schema(example = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b")]
    pub resolved_commit: String,
    /// Repository-relative file path.
    #[schema(example = "src/services/OrderService.java")]
    pub path: String,
    /// Detected language identifier (e.g. `"java"`, `"go"`, `"rust"`, `"typescript"`, `"tsx"`, `"javascript"`, `"python"`, or `"text"`).
    #[schema(example = "java")]
    pub language: String,
    /// Total number of lines in the file.
    #[schema(example = 184)]
    pub total_lines: usize,
    /// Top-level import/use/package statements found in the file.
    pub imports: Vec<String>,
    /// AST symbols declared in the file (acyclic 2-level hierarchy).
    pub symbols: Vec<OutlineSymbol>,
}

// ============================================================================
// POST /v1/code/read
// ============================================================================

/// Request payload for `POST /v1/code/read` to read a specific symbol or line range from a file.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ReadRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// Repository-relative path to the file.
    #[schema(example = "src/services/OrderService.java")]
    pub path: String,

    /// Optional AST symbol name or qualified name to read (e.g. `"OrderService.createOrder"` or `"createOrder"`).
    /// When provided, `start_line` and `end_line` are derived automatically from the symbol's AST span.
    #[serde(default)]
    #[schema(example = "OrderService.createOrder")]
    pub symbol_name: Option<String>,

    /// Optional 1-based inclusive start line (used when `symbol_name` is omitted; defaults to `1`).
    #[serde(default)]
    #[schema(example = 1, minimum = 1, default = 1)]
    pub start_line: Option<usize>,

    /// Optional 1-based inclusive end line (capped at 400 lines per call).
    #[serde(default)]
    #[schema(example = 100, minimum = 1)]
    pub end_line: Option<usize>,
}

/// Response payload for `POST /v1/code/read`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReadResponse {
    /// Resolved 40-character Git commit SHA.
    #[schema(example = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b")]
    pub resolved_commit: String,
    /// Repository-relative file path.
    #[schema(example = "src/services/OrderService.java")]
    pub path: String,
    /// Qualified symbol name that was matched when reading by `symbol_name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "OrderService.createOrder")]
    pub symbol_matched: Option<String>,
    /// 1-based inclusive start line returned.
    #[schema(example = 24)]
    pub start_line: usize,
    /// 1-based inclusive end line returned.
    #[schema(example = 58)]
    pub end_line: usize,
    /// Total number of lines in the file.
    #[schema(example = 184)]
    pub total_lines: usize,
    /// Line-numbered source code (`" 24 | public Order createOrder(...) {"`).
    pub content: String,
}

// ============================================================================
// POST /v1/code/symbols
// ============================================================================

/// Matching strategy for symbol search queries.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    Exact,
    Prefix,
    #[default]
    Substring,
}

/// Request payload for `POST /v1/code/symbols` to search AST symbol definitions across the repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct SymbolSearchRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// Case-insensitive symbol name query (matches against both simple and qualified names).
    #[schema(example = "createOrder")]
    pub query: String,

    /// Match mode: `exact`, `prefix`, or `substring` (default: `substring`).
    #[serde(default)]
    pub match_mode: MatchMode,

    /// Optional filter restricting results to specific symbol kinds.
    #[serde(default)]
    pub kinds: Option<Vec<SymbolKind>>,

    /// Optional glob pattern to restrict which file paths are searched (e.g. `"src/**/*.java"`).
    #[serde(default)]
    #[schema(example = "src/**/*.java")]
    pub path_glob: Option<String>,

    /// Maximum number of symbol matches to return (default: `30`, max: `100`).
    #[serde(default)]
    #[schema(example = 30, minimum = 1, maximum = 100, default = 30)]
    pub limit: Option<usize>,
}

/// A single AST symbol match returned by `POST /v1/code/symbols`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SymbolMatch {
    /// Repository-relative file path containing the symbol.
    #[schema(example = "src/services/OrderService.java")]
    pub path: String,
    /// Unqualified symbol name.
    #[schema(example = "createOrder")]
    pub name: String,
    /// Qualified symbol name within the file.
    #[schema(example = "OrderService.createOrder")]
    pub qualified_name: String,
    /// Symbol kind.
    pub kind: SymbolKind,
    /// Compact declaration signature.
    #[schema(example = "public Order createOrder(OrderRequest req)")]
    pub signature: String,
    /// 1-based inclusive start line.
    #[schema(example = 24)]
    pub start_line: usize,
    /// 1-based inclusive end line.
    #[schema(example = 58)]
    pub end_line: usize,
}

/// Response payload for `POST /v1/code/symbols`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SymbolSearchResponse {
    /// Resolved 40-character Git commit SHA.
    #[schema(example = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b")]
    pub resolved_commit: String,
    /// Total number of matching symbol definitions found before applying `limit`.
    #[schema(example = 3)]
    pub total_matches: usize,
    /// True if more matches existed than were returned due to `limit`.
    #[schema(example = false)]
    pub truncated: bool,
    /// Matching AST symbol definitions.
    pub matches: Vec<SymbolMatch>,
}

// ============================================================================
// POST /v1/code/usages
// ============================================================================

/// AST scope filtering mode for `POST /v1/code/usages`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum UsageScopeFilter {
    /// Return all text/regex matches including comments and string literals.
    All,
    /// Exclude matches inside comments and string literals using Tree-sitter AST node inspection.
    #[default]
    CodeOnly,
    /// Return only matches that occur inside function/method call or invocation AST nodes.
    CallSitesOnly,
}

/// Request payload for `POST /v1/code/usages` to find identifier or regex references across the repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct UsageSearchRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// Identifier or regular expression pattern to search for.
    #[schema(example = "charge")]
    pub query: String,

    /// Treat `query` as a regular expression when `true`; otherwise match literal text (default: `false`).
    #[serde(default)]
    #[schema(example = false, default = false)]
    pub is_regex: bool,

    /// AST scope filter: `all`, `code_only` (default), or `call_sites_only`.
    #[serde(default)]
    pub scope_filter: UsageScopeFilter,

    /// Optional glob pattern to restrict which file paths are searched (e.g. `"**/*.go"`).
    #[serde(default)]
    #[schema(example = "**/*.java")]
    pub path_glob: Option<String>,

    /// Number of context lines to include above and below each matched line (default: `2`, max: `5`).
    #[serde(default)]
    #[schema(example = 2, minimum = 0, maximum = 5, default = 2)]
    pub context_lines: Option<usize>,

    /// Maximum number of usage matches to return (default: `40`, max: `100`).
    #[serde(default)]
    #[schema(example = 40, minimum = 1, maximum = 100, default = 40)]
    pub limit: Option<usize>,
}

/// A single code usage/reference match returned by `POST /v1/code/usages`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageMatch {
    /// Repository-relative file path.
    #[schema(example = "src/controllers/CheckoutController.java")]
    pub path: String,
    /// 1-based line number of the match.
    #[schema(example = 47)]
    pub line: usize,
    /// Qualified name of the innermost AST symbol (class/method/function) enclosing the matched line, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "CheckoutController.submitPayment")]
    pub enclosing_symbol: Option<String>,
    /// Line-numbered code snippet centered around the matched line.
    pub snippet: String,
}

/// Response payload for `POST /v1/code/usages`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageSearchResponse {
    /// Resolved 40-character Git commit SHA.
    #[schema(example = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b")]
    pub resolved_commit: String,
    /// Total number of matching usages found before applying `limit`.
    #[schema(example = 12)]
    pub total_matches: usize,
    /// True if more matches existed than were returned due to `limit`.
    #[schema(example = false)]
    pub truncated: bool,
    /// Matched code usages with enclosing symbol context and line-numbered snippets.
    pub usages: Vec<UsageMatch>,
}

// ============================================================================
// POST /v1/code/diff
// ============================================================================

/// Change status for a file in a Git diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// Request payload for `POST /v1/code/diff` to compare two refs with AST-aware affected symbols.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct DiffRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional base Git ref (branch, tag, or commit SHA).
    /// Omit when `head_ref` is a PR shorthand (`"pr:42"`) — the PR target branch is auto-resolved via Bitbucket DC REST API and diffed using merge-base.
    /// Omit when `head_ref` is a 40-char commit SHA — automatically diffs against its parent commit (`<sha>^`).
    #[serde(default)]
    #[schema(example = "main")]
    pub base_ref: Option<String>,

    /// Head Git ref to compare against `base_ref` (e.g. `"feature/v2"`, `"pr:42"`, or 40-char SHA).
    #[schema(example = "pr:42")]
    pub head_ref: String,

    /// Optional glob pattern restricting which changed files are returned (e.g. `"**/*.java"`).
    #[serde(default)]
    #[schema(example = "**/*.java")]
    pub path_glob: Option<String>,

    /// Number of unified diff context lines per hunk (default: `3`, max: `10`).
    #[serde(default)]
    #[schema(example = 3, minimum = 0, maximum = 10, default = 3)]
    pub context_lines: Option<usize>,

    /// Whether to include raw unified diff patch text per hunk (default: `true`).
    /// Set to `false` for a compact structural summary of changed files and affected symbols.
    #[serde(default = "default_true")]
    #[schema(example = true, default = true)]
    pub include_patch: bool,

    /// Maximum number of changed files to return (default: `50`, max: `200`).
    #[serde(default)]
    #[schema(example = 50, minimum = 1, maximum = 200, default = 50)]
    pub limit_files: Option<usize>,
}

fn default_true() -> bool {
    true
}

/// A single unified diff hunk enriched with Tree-sitter affected symbols.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiffHunk {
    /// 1-based start line in the base revision.
    #[schema(example = 18)]
    pub old_start: usize,
    /// Number of lines in the base revision covered by this hunk.
    #[schema(example = 6)]
    pub old_lines: usize,
    /// 1-based start line in the head revision.
    #[schema(example = 18)]
    pub new_start: usize,
    /// Number of lines in the head revision covered by this hunk.
    #[schema(example = 11)]
    pub new_lines: usize,
    /// Raw hunk header line (`@@ -a,b +c,d @@ ...`).
    pub header: String,
    /// Qualified AST symbol names overlapping this hunk's changed line range.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_symbols: Vec<String>,
    /// Unified diff lines for this hunk (omitted when `include_patch` is `false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
}

/// Diff summary and hunks for a single changed file.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiffFileEntry {
    /// Repository-relative file path (in head, or base if deleted).
    #[schema(example = "src/main/java/com/example/PaymentService.java")]
    pub path: String,
    /// Previous path when the file was renamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// File change status.
    pub status: DiffFileStatus,
    /// Number of added lines in this file.
    #[schema(example = 14)]
    pub additions: usize,
    /// Number of deleted lines in this file.
    #[schema(example = 3)]
    pub deletions: usize,
    /// Deduplicated list of qualified AST symbols touched across all hunks in this file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_symbols: Vec<String>,
    /// Structured diff hunks for this file.
    pub hunks: Vec<DiffHunk>,
}

/// Response payload for `POST /v1/code/diff`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiffResponse {
    /// Resolved 40-character commit SHA for `base_ref`.
    pub base_commit: String,
    /// Resolved 40-character commit SHA for `head_ref`.
    pub head_commit: String,
    /// Total number of changed files matching filters before `limit_files`.
    pub total_files: usize,
    /// True if more changed files existed than were returned due to `limit_files`.
    pub truncated: bool,
    /// Total added lines across returned files.
    pub total_additions: usize,
    /// Total deleted lines across returned files.
    pub total_deletions: usize,
    /// Changed files with AST-enriched hunks.
    pub files: Vec<DiffFileEntry>,
}

// ============================================================================
// POST /v1/code/history
// ============================================================================

/// Request payload for `POST /v1/code/history` to inspect commit history for a repo, file, or AST symbol.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct HistoryRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// Optional base ref to restrict history to commits reachable from `git_ref` but not `base_ref` (`base_ref..git_ref`).
    /// When `git_ref` is `"pr:<id>"` and `base_ref` is omitted, the PR target branch is auto-resolved via Bitbucket API so only the PR's own commits are returned.
    #[serde(default)]
    #[schema(example = "main")]
    pub base_ref: Option<String>,

    /// Optional repository-relative file path to scope commit history.
    #[serde(default)]
    #[schema(example = "src/main/java/com/example/PaymentService.java")]
    pub path: Option<String>,

    /// Optional AST symbol name (requires `path`). Traces the commit history of the exact line span
    /// of that symbol using `git log -L`.
    #[serde(default)]
    #[schema(example = "PaymentService.charge")]
    pub symbol_name: Option<String>,

    /// Maximum number of commits to return (default: `10`, max: `50`).
    #[serde(default)]
    #[schema(example = 10, minimum = 1, maximum = 50, default = 10)]
    pub limit: Option<usize>,
}

/// A single commit entry returned by `POST /v1/code/history`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CommitHistoryEntry {
    /// Full 40-character commit SHA.
    pub commit_sha: String,
    /// Short 7-character commit SHA.
    pub short_sha: String,
    /// Commit author name.
    pub author_name: String,
    /// Commit author email.
    pub author_email: String,
    /// Author timestamp in ISO-8601 format.
    pub authored_at: String,
    /// First line of the commit message.
    pub subject: String,
    /// Optional commit body (omitted when empty).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Response payload for `POST /v1/code/history`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HistoryResponse {
    /// Resolved 40-character Git commit SHA at which history starts.
    pub resolved_commit: String,
    /// File path scoped to, if provided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Qualified symbol name matched when `symbol_name` was provided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol_matched: Option<String>,
    /// Commit history entries in reverse chronological order.
    pub commits: Vec<CommitHistoryEntry>,
}

// ============================================================================
// POST /v1/code/read_batch
// ============================================================================

/// A single file/symbol/line-range item inside `POST /v1/code/read_batch`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ReadBatchItem {
    /// Repository-relative path to the file.
    #[schema(example = "src/main/java/com/example/PaymentService.java")]
    pub path: String,
    /// Optional AST symbol name or qualified name to read.
    #[serde(default)]
    #[schema(example = "PaymentService.charge")]
    pub symbol_name: Option<String>,
    /// Optional 1-based inclusive start line (used when `symbol_name` is omitted).
    #[serde(default)]
    #[schema(minimum = 1, default = 1)]
    pub start_line: Option<usize>,
    /// Optional 1-based inclusive end line (capped at 400 lines per item).
    #[serde(default)]
    #[schema(minimum = 1)]
    pub end_line: Option<usize>,
}

/// Request payload for `POST /v1/code/read_batch` to read up to 20 code segments in one round-trip.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ReadBatchRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// List of 1 to 20 read items to fetch in a single batched call.
    #[schema(min_items = 1, max_items = 20)]
    pub items: Vec<ReadBatchItem>,
}

/// Per-item result inside `ReadBatchResponse` (allows partial success without failing the whole batch).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReadBatchItemResult {
    /// Requested repository-relative path.
    pub path: String,
    /// Whether this item succeeded.
    pub ok: bool,
    /// Qualified symbol name matched, if read by `symbol_name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol_matched: Option<String>,
    /// 1-based inclusive start line returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    /// 1-based inclusive end line returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    /// Total number of lines in the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_lines: Option<usize>,
    /// Line-numbered source code content when `ok` is `true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Structured error details when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorResponse>,
}

/// Response payload for `POST /v1/code/read_batch`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReadBatchResponse {
    /// Resolved 40-character Git commit SHA shared by all batch items.
    pub resolved_commit: String,
    /// Ordered per-item read results matching the input `items` array.
    pub results: Vec<ReadBatchItemResult>,
}

// ============================================================================
// POST /v1/code/dependents
// ============================================================================

/// Request payload for `POST /v1/code/dependents` to find files importing a target file, module, or symbol.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct DependentsRequest {
    /// Upstream project key or namespace (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional Git ref (branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand `"pr:123"`).
    #[serde(default)]
    #[schema(example = "main")]
    pub git_ref: Option<String>,

    /// Optional repository-relative path of the target file whose dependents you want to find.
    /// `repodex` derives module/stem/top-level symbol tokens from this file automatically.
    #[serde(default)]
    #[schema(example = "src/main/java/com/example/PaymentService.java")]
    pub path: Option<String>,

    /// Optional explicit module/package/symbol import substring to match (e.g. `"com.example.PaymentService"` or `"./http"`).
    /// At least one of `path` or `query` must be provided.
    #[serde(default)]
    #[schema(example = "PaymentService")]
    pub query: Option<String>,

    /// Optional glob pattern to restrict candidate dependent files (e.g. `"**/*.java"`).
    #[serde(default)]
    pub path_glob: Option<String>,

    /// Maximum number of dependent files to return (default: `50`, max: `200`).
    #[serde(default)]
    #[schema(example = 50, minimum = 1, maximum = 200, default = 50)]
    pub limit: Option<usize>,
}

/// A single dependent file whose import/use statements reference the target.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DependentFile {
    /// Repository-relative path of the importing file.
    pub path: String,
    /// The specific import/use statements in this file that matched the target.
    pub matched_imports: Vec<String>,
}

/// Response payload for `POST /v1/code/dependents`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DependentsResponse {
    /// Resolved 40-character Git commit SHA.
    pub resolved_commit: String,
    /// Import tokens used to match dependent files.
    pub matched_tokens: Vec<String>,
    /// Total number of dependent files found before applying `limit`.
    pub total_dependents: usize,
    /// True if more dependents existed than were returned due to `limit`.
    pub truncated: bool,
    /// Files importing the target file/module/symbol.
    pub dependents: Vec<DependentFile>,
}

macro_rules! impl_repo_target {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl $ty {
                pub fn repo_target(&self) -> RepoTarget {
                    RepoTarget {
                        project_key: self.project_key.clone(),
                        repo_slug: self.repo_slug.clone(),
                        git_ref: self.git_ref.clone(),
                    }
                }
            }
        )+
    };
}

impl_repo_target!(
    TreeRequest,
    OutlineRequest,
    ReadRequest,
    ReadBatchRequest,
    SymbolSearchRequest,
    UsageSearchRequest,
    HistoryRequest,
    DependentsRequest,
);

// ============================================================================
// Phase 2: Bitbucket Data Center SCM Discovery & Pull Request Models
// ============================================================================

/// Request payload for `POST /v1/scm/projects` to list accessible Bitbucket projects.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ListProjectsRequest {
    /// Optional case-insensitive name/key filter substring.
    #[serde(default)]
    #[schema(example = "PAY")]
    pub name_filter: Option<String>,

    /// Maximum number of projects to return (default: `25`, max: `100`).
    #[serde(default)]
    #[schema(example = 25, minimum = 1, maximum = 100, default = 25)]
    pub limit: Option<usize>,
}

/// Compact Bitbucket project summary.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProjectSummary {
    /// Project key (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub key: String,
    /// Human-readable project name.
    #[schema(example = "Payments Platform")]
    pub name: String,
    /// Optional project description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Response payload for `POST /v1/scm/projects`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ListProjectsResponse {
    /// Number of projects returned.
    pub count: usize,
    /// True if more projects exist upstream beyond `limit`.
    pub truncated: bool,
    /// Matching projects.
    pub projects: Vec<ProjectSummary>,
}

/// Request payload for `POST /v1/scm/repos` to list repositories in a project (or across all projects).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ListRepositoriesRequest {
    /// Optional project key to scope repository listing (e.g. `"PAY"`). When omitted, searches across all accessible projects.
    #[serde(default)]
    #[schema(example = "PAY")]
    pub project_key: Option<String>,

    /// Optional repository name/slug filter substring.
    #[serde(default)]
    #[schema(example = "payment")]
    pub name_filter: Option<String>,

    /// Maximum number of repositories to return (default: `25`, max: `100`).
    #[serde(default)]
    #[schema(example = 25, minimum = 1, maximum = 100, default = 25)]
    pub limit: Option<usize>,
}

/// Compact Bitbucket repository summary.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RepositorySummary {
    /// Project key owning this repository.
    #[schema(example = "PAY")]
    pub project_key: String,
    /// Repository slug.
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,
    /// Human-readable repository name.
    #[schema(example = "Payment Gateway")]
    pub name: String,
    /// Optional repository description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Default branch name if reported by upstream.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "main")]
    pub default_branch: Option<String>,
}

/// Response payload for `POST /v1/scm/repos`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ListRepositoriesResponse {
    /// Number of repositories returned.
    pub count: usize,
    /// True if more repositories exist upstream beyond `limit`.
    pub truncated: bool,
    /// Matching repositories.
    pub repositories: Vec<RepositorySummary>,
}

/// Request payload for `POST /v1/scm/branches` to list branches without cloning the repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ListBranchesRequest {
    /// Upstream project key (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Optional branch name filter substring (e.g. `"feature/"`).
    #[serde(default)]
    #[schema(example = "feature/")]
    pub filter: Option<String>,

    /// Maximum number of branches to return (default: `30`, max: `100`).
    #[serde(default)]
    #[schema(example = 30, minimum = 1, maximum = 100, default = 30)]
    pub limit: Option<usize>,
}

/// Compact branch entry.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BranchSummary {
    /// Short branch display name (e.g. `"main"`, `"feature/v2"`).
    #[schema(example = "main")]
    pub name: String,
    /// Full Git ref ID (e.g. `"refs/heads/main"`).
    #[schema(example = "refs/heads/main")]
    pub ref_id: String,
    /// Latest 40-character commit SHA on this branch.
    pub latest_commit: String,
    /// True if this is the repository's default branch.
    pub is_default: bool,
}

/// Response payload for `POST /v1/scm/branches`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ListBranchesResponse {
    /// Number of branches returned.
    pub count: usize,
    /// True if more branches exist upstream beyond `limit`.
    pub truncated: bool,
    /// Matching branches.
    pub branches: Vec<BranchSummary>,
}

/// Pull request state filter for `POST /v1/pr/list`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum PullRequestState {
    #[default]
    Open,
    Merged,
    Declined,
    All,
}

impl PullRequestState {
    pub fn as_bitbucket_param(&self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Merged => "MERGED",
            Self::Declined => "DECLINED",
            Self::All => "ALL",
        }
    }
}

/// Request payload for `POST /v1/pr/list` to list pull requests for a repository.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ListPullRequestsRequest {
    /// Upstream project key (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Pull request state filter (`OPEN`, `MERGED`, `DECLINED`, or `ALL`; default: `OPEN`).
    #[serde(default)]
    pub state: PullRequestState,

    /// Maximum number of pull requests to return (default: `20`, max: `100`).
    #[serde(default)]
    #[schema(example = 20, minimum = 1, maximum = 100, default = 20)]
    pub limit: Option<usize>,
}

/// Token-compact pull request list summary.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PullRequestSummary {
    /// Numeric pull request ID (pass `"pr:<id>"` as `git_ref` or `head_ref` in code intelligence tools).
    #[schema(example = 42)]
    pub id: u64,
    /// Pull request title.
    #[schema(example = "Add positive amount validation to PaymentService.charge")]
    pub title: String,
    /// Pull request state (`OPEN`, `MERGED`, `DECLINED`).
    #[schema(example = "OPEN")]
    pub state: String,
    /// Author display name or username.
    #[schema(example = "Alice Dev")]
    pub author: String,
    /// Source branch name.
    #[schema(example = "feature/v2")]
    pub from_branch: String,
    /// Target branch name.
    #[schema(example = "main")]
    pub to_branch: String,
    /// Last updated timestamp (epoch milliseconds).
    pub updated_date_ms: i64,
    /// Number of comments on the pull request, if reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_count: Option<u64>,
}

/// Response payload for `POST /v1/pr/list`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ListPullRequestsResponse {
    /// Number of pull requests returned.
    pub count: usize,
    /// True if more pull requests exist upstream beyond `limit`.
    pub truncated: bool,
    /// Matching pull requests.
    pub pull_requests: Vec<PullRequestSummary>,
}

/// Request payload for `POST /v1/pr/get` to fetch PR metadata and (optionally) filtered review comments.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct GetPullRequestRequest {
    /// Upstream project key (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Numeric pull request ID.
    #[schema(example = 42)]
    pub pr_id: u64,

    /// Include filtered review comments and reviewer decisions (default: `true`).
    /// Noisy `RESCOPED`/`OPENED` events are stripped automatically to save agent tokens.
    #[serde(default = "default_true")]
    #[schema(example = true, default = true)]
    pub include_comments: bool,

    /// Maximum number of review comments to include when `include_comments` is `true` (default: `30`, max: `100`).
    #[serde(default)]
    #[schema(example = 30, minimum = 1, maximum = 100, default = 30)]
    pub comments_limit: Option<usize>,
}

/// Compact reviewer status entry on a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PrReviewer {
    /// Reviewer display name or username.
    pub name: String,
    /// Review status (`UNAPPROVED`, `APPROVED`, `NEEDS_WORK`).
    pub status: String,
}

/// Compact review comment extracted from Bitbucket PR activities (flattened, acyclic).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PrComment {
    /// Comment ID (can be passed as `parent_id` when replying via `add_pull_request_comment`).
    pub id: u64,
    /// Parent comment ID if this is a reply in a thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<u64>,
    /// Comment author display name.
    pub author: String,
    /// Comment markdown text.
    pub text: String,
    /// File path if this is an inline diff comment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Line number if this is an inline diff comment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// Comment severity/state (e.g. `"NORMAL"`, `"BLOCKER"`, or `"RESOLVED"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Created timestamp (epoch milliseconds).
    pub created_date_ms: i64,
}

/// Detailed, token-optimized pull request metadata and optional review comments.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GetPullRequestResponse {
    /// Numeric pull request ID.
    pub id: u64,
    /// Pull request title.
    pub title: String,
    /// Optional pull request description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Pull request state (`OPEN`, `MERGED`, `DECLINED`).
    pub state: String,
    /// Author display name.
    pub author: String,
    /// Source branch name.
    pub from_branch: String,
    /// Source latest 40-char commit SHA.
    pub from_commit: String,
    /// Target branch name.
    pub to_branch: String,
    /// Target latest 40-char commit SHA.
    pub to_commit: String,
    /// Reviewers and their approval status.
    pub reviewers: Vec<PrReviewer>,
    /// Filtered review comments (populated when `include_comments` is `true`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<PrComment>,
}

/// Line type for inline Bitbucket PR comments.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum CommentLineType {
    #[default]
    Added,
    Removed,
    Context,
}

impl CommentLineType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Added => "ADDED",
            Self::Removed => "REMOVED",
            Self::Context => "CONTEXT",
        }
    }
}

/// Request payload for `POST /v1/pr/comment` to post a general, reply, or inline comment on a PR.
/// Requires `ENABLE_WRITE_TOOLS=true` on the server.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct AddPrCommentRequest {
    /// Upstream project key (e.g. `"PAY"`).
    #[schema(example = "PAY")]
    pub project_key: String,

    /// Repository slug (e.g. `"payment-gateway"`).
    #[schema(example = "payment-gateway")]
    pub repo_slug: String,

    /// Numeric pull request ID.
    #[schema(example = 42)]
    pub pr_id: u64,

    /// Markdown comment body to post.
    #[schema(example = "Consider validating that `amount` is non-null before calling `signum()`.")]
    pub text: String,

    /// Optional repository-relative file path to attach an inline diff comment.
    #[serde(default)]
    #[schema(example = "src/main/java/com/example/PaymentService.java")]
    pub path: Option<String>,

    /// Optional 1-based line number (requires `path`) for an inline diff comment.
    #[serde(default)]
    #[schema(example = 20, minimum = 1)]
    pub line: Option<usize>,

    /// Line side for inline diff comments (`ADDED`, `REMOVED`, or `CONTEXT`; default: `ADDED`).
    #[serde(default)]
    pub line_type: CommentLineType,

    /// Optional parent comment ID to post this comment as a reply in an existing thread.
    #[serde(default)]
    pub parent_id: Option<u64>,
}

/// Response payload for `POST /v1/pr/comment`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AddPrCommentResponse {
    /// Newly created comment ID on Bitbucket Data Center.
    pub id: u64,
    /// Posted comment text.
    pub text: String,
    /// File path if attached as an inline comment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Line number if attached as an inline comment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}
