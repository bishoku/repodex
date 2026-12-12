use utoipa::OpenApi;

use crate::api::handlers;
use crate::error::ErrorResponse;
use crate::models::{
    CachedRepoStatus, CommitHistoryEntry, DependentFile, DependentsRequest, DependentsResponse,
    DiffFileEntry, DiffFileStatus, DiffHunk, DiffRequest, DiffResponse, HealthResponse,
    HistoryRequest, HistoryResponse, MatchMode, OutlineMember, OutlineRequest, OutlineResponse,
    OutlineSymbol, ReadBatchItem, ReadBatchItemResult, ReadBatchRequest, ReadBatchResponse,
    ReadRequest, ReadResponse, RepoTarget, StatusResponse, SymbolKind, SymbolMatch,
    SymbolSearchRequest, SymbolSearchResponse, TreeRequest, TreeResponse, UsageMatch,
    UsageScopeFilter, UsageSearchRequest, UsageSearchResponse,
};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "repodex — Stateless Git & Tree-sitter Code Intelligence API",
        version = "0.1.4",
        description = "Lightweight, stateless REST & MCP (Streamable HTTP 2026-07-28) API providing structural code reading, batched reads, Tree-sitter AST symbol outlines, AST-aware diffs, symbol commit history, reverse-import dependents, symbol search, and git-grep-accelerated AST usage discovery over bare Git repositories.",
        license(name = "MIT", identifier = "MIT")
    ),
    paths(
        handlers::healthz,
        handlers::get_status,
        handlers::get_directory_tree,
        handlers::get_file_outline,
        handlers::read_code_segment,
        handlers::read_code_batch,
        handlers::search_symbols,
        handlers::find_code_usages,
        handlers::get_code_diff,
        handlers::get_code_history,
        handlers::find_file_dependents,
    ),
    components(
        schemas(
            RepoTarget,
            HealthResponse,
            CachedRepoStatus,
            StatusResponse,
            TreeRequest,
            TreeResponse,
            OutlineRequest,
            OutlineResponse,
            SymbolKind,
            OutlineSymbol,
            OutlineMember,
            ReadRequest,
            ReadResponse,
            ReadBatchItem,
            ReadBatchRequest,
            ReadBatchItemResult,
            ReadBatchResponse,
            MatchMode,
            SymbolSearchRequest,
            SymbolMatch,
            SymbolSearchResponse,
            UsageScopeFilter,
            UsageSearchRequest,
            UsageMatch,
            UsageSearchResponse,
            DiffFileStatus,
            DiffRequest,
            DiffHunk,
            DiffFileEntry,
            DiffResponse,
            HistoryRequest,
            CommitHistoryEntry,
            HistoryResponse,
            DependentsRequest,
            DependentFile,
            DependentsResponse,
            ErrorResponse,
        )
    ),
    tags(
        (name = "Health & Operations", description = "Liveness, readiness, and bare-repository disk budget telemetry."),
        (name = "Code Intelligence", description = "Stateless Git & Tree-sitter endpoints for browsing trees, extracting AST outlines, reading symbols/batches, inspecting diffs/history, finding dependents, searching symbols, and discovering code usages.")
    )
)]
pub struct ApiDoc;

/// Lightweight Scalar API documentation HTML page pointing to `/openapi.json`.
pub const SCALAR_DOCS_HTML: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>repodex API Documentation</title>
  </head>
  <body>
    <script id="api-reference" data-url="/openapi.json"></script>
    <script src="https://cdn.jsdelivr.net/npm/@scalar/api-reference"></script>
  </body>
</html>
"#;
