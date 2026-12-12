use utoipa::OpenApi;

use crate::api::handlers;
use crate::error::ErrorResponse;
use crate::models::{
    AddPrCommentRequest, AddPrCommentResponse, BranchSummary, CachedRepoStatus, CommentLineType,
    CommitHistoryEntry, DependentFile, DependentsRequest, DependentsResponse, DiffFileEntry,
    DiffFileStatus, DiffHunk, DiffRequest, DiffResponse, GetPullRequestRequest,
    GetPullRequestResponse, HealthResponse, HistoryRequest, HistoryResponse, ListBranchesRequest,
    ListBranchesResponse, ListProjectsRequest, ListProjectsResponse, ListPullRequestsRequest,
    ListPullRequestsResponse, ListRepositoriesRequest, ListRepositoriesResponse, MatchMode,
    OutlineMember, OutlineRequest, OutlineResponse, OutlineSymbol, PrComment, PrReviewer,
    ProjectSummary, PullRequestState, PullRequestSummary, ReadBatchItem, ReadBatchItemResult,
    ReadBatchRequest, ReadBatchResponse, ReadRequest, ReadResponse, RepoTarget, RepositorySummary,
    StatusResponse, SymbolKind, SymbolMatch, SymbolSearchRequest, SymbolSearchResponse,
    TreeRequest, TreeResponse, UsageMatch, UsageScopeFilter, UsageSearchRequest,
    UsageSearchResponse,
};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "repodex — Stateless Git & Tree-sitter Code Intelligence API",
        version = "0.2.3",
        description = "Lightweight, stateless REST & MCP (Streamable HTTP 2026-07-28) API providing structural code reading, batched reads, Tree-sitter AST symbol outlines, AST-aware diffs (with automatic Bitbucket PR base resolution), symbol commit history, reverse-import dependents, symbol search, git-grep-accelerated AST usage discovery, and Bitbucket Data Center SCM/PR workflow tools.",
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
        handlers::list_projects,
        handlers::list_repositories,
        handlers::list_branches,
        handlers::list_pull_requests,
        handlers::get_pull_request,
        handlers::add_pull_request_comment,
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
            ListProjectsRequest,
            ProjectSummary,
            ListProjectsResponse,
            ListRepositoriesRequest,
            RepositorySummary,
            ListRepositoriesResponse,
            ListBranchesRequest,
            BranchSummary,
            ListBranchesResponse,
            PullRequestState,
            ListPullRequestsRequest,
            PullRequestSummary,
            ListPullRequestsResponse,
            GetPullRequestRequest,
            PrReviewer,
            PrComment,
            GetPullRequestResponse,
            CommentLineType,
            AddPrCommentRequest,
            AddPrCommentResponse,
            ErrorResponse,
        )
    ),
    tags(
        (name = "Health & Operations", description = "Liveness, readiness, and bare-repository disk budget telemetry."),
        (name = "Code Intelligence", description = "Stateless local Bare Git & Tree-sitter endpoints for trees, AST outlines, symbol/batch reads, AST-aware diffs, history, dependents, symbol search, and usage discovery."),
        (name = "Bitbucket SCM & Pull Requests", description = "Token-trimmed Bitbucket Data Center discovery and pull request workflow endpoints.")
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
