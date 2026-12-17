use std::sync::LazyLock;

use serde_json::{json, Value};
use utoipa::OpenApi;

use crate::api::{contribution, handlers};
use crate::changes::*;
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
        contribution::commit_code_changes,contribution::create_pull_request,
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
            ErrorResponse,CommitChangesRequest,CommitChangesResponse,CreatePullRequestRequest,CreatePullRequestResponse,FileChange,CommitMode,EditOperation,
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

/// Shared OpenAPI 3.1 source for REST and MCP. Add JSON Schema constraints
/// that are not expressible by utoipa's field attributes.
pub fn document() -> &'static Value {
    static DOCUMENT: LazyLock<Value> = LazyLock::new(|| {
        let mut doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = &mut doc["components"]["schemas"];
        for (name, schema) in schemas.as_object_mut().unwrap() {
            if !(name.ends_with("Request") || name == "ReadBatchItem" || name == "RepoTarget") {
                continue;
            }
            for (key, field) in schema["properties"].as_object_mut().unwrap() {
                match key.as_str() {
                    "project_key" | "repo_slug" => {
                        field["pattern"] = json!("^[A-Za-z0-9_.-]+$");
                        field["maxLength"] = json!(128);
                        field["not"] = json!({"pattern": r"^\.$|\.\."});
                    }
                    "git_ref" | "head_ref" => {
                        field["maxLength"] = json!(256);
                        field["pattern"] = json!(r"\S");
                    }
                    "query" | "text" | "path" | "symbol_name" if name != "DependentsRequest" => {
                        field["pattern"] = json!(r"\S");
                    }
                    "match_mode" => field["default"] = json!(MatchMode::default()),
                    "scope_filter" => field["default"] = json!(UsageScopeFilter::default()),
                    "state" => field["default"] = json!(PullRequestState::default()),
                    "line_type" => field["default"] = json!(CommentLineType::default()),
                    _ => {}
                }
            }
        }
        schemas["FileChange"]["oneOf"] = json!([
            {"properties":{"operation":{"const":"create_file"},"content":{"type":"string"}},"required":["content"]},
            {"properties":{"operation":{"const":"replace_text"},"old_text":{"type":"string","minLength":1},"new_text":{"type":"string"}},"required":["old_text","new_text"]},
            {"properties":{"operation":{"const":"replace_lines"},"content":{"type":"string"},"start_line":{"type":"integer"},"end_line":{"type":"integer"}},"required":["content","start_line","end_line"]},
            {"properties":{"operation":{"enum":["replace_symbol","append_member"]},"symbol_name":{"type":"string"},"content":{"type":"string"}},"required":["content","symbol_name"]}
        ]);
        schemas["CommitChangesRequest"]["if"] =
            json!({"properties":{"mode":{"const":"create_branch"}}});
        schemas["CommitChangesRequest"]["then"] =
            json!({"required":["base_branch"],"properties":{"base_branch":{"type":"string"}}});
        schemas["CommitChangesRequest"]["else"] =
            json!({"properties":{"base_branch":{"type":"null"}}});
        let path =
            json!({"required":["path"],"properties":{"path":{"type":"string","pattern":r"\S"}}});
        schemas["DependentsRequest"]["anyOf"] = json!([
            path, {"required":["query"],"properties":{"query":{"type":"string","pattern":r"\S"}}}
        ]);
        for (name, key, kind) in [
            ("HistoryRequest", "symbol_name", "string"),
            ("AddPrCommentRequest", "line", "integer"),
        ] {
            schemas[name]["if"] = json!({"required":[key],"properties":{(key):{"type":kind}}});
            schemas[name]["then"] = path.clone();
        }
        for schema in schemas.as_object_mut().unwrap().values_mut() {
            for field in [
                "resolved_commit",
                "head_commit",
                "base_commit",
                "commit_sha",
            ] {
                if let Some(prop) = schema
                    .get_mut("properties")
                    .and_then(|props| props.get_mut(field))
                {
                    prop["pattern"] = json!("^[0-9a-fA-F]{40}$");
                }
            }
            visit_schema(schema, &normalize_union);
        }
        doc
    });
    &DOCUMENT
}

/// Derive both discovery surfaces from the same deployment settings.
pub(crate) fn configured(cfg: &crate::Config) -> Value {
    let mut spec = document().clone();
    let paths = spec["paths"].as_object_mut().unwrap();
    if !cfg.enable_write_tools {
        paths.remove("/v1/pr/comment");
    }
    for path in ["/v1/code/commit", "/v1/pr/create"] {
        if !cfg.enable_code_contribution {
            paths.remove(path);
            continue;
        }
        let desc = &mut paths.get_mut(path).unwrap()["post"]["description"];
        *desc = json!(format!(
            "{} Contribution branch names must start with {}.",
            desc.as_str().unwrap_or_default(),
            cfg.code_contribution_branch_prefix
        ));
    }
    let schemas = spec["components"]["schemas"].as_object_mut().unwrap();
    if !cfg.enable_code_contribution {
        for name in [
            "CommitChangesRequest",
            "CommitChangesResponse",
            "CreatePullRequestRequest",
            "CreatePullRequestResponse",
            "FileChange",
            "CommitMode",
            "EditOperation",
        ] {
            schemas.remove(name);
        }
    }
    if !cfg.enable_write_tools {
        for name in [
            "AddPrCommentRequest",
            "AddPrCommentResponse",
            "CommentLineType",
        ] {
            schemas.remove(name);
        }
    }
    spec
}

// Visit schema positions only. Examples and defaults may contain arbitrary JSON.
pub(super) fn visit_schema(
    schema: &mut Value,
    visit: &impl Fn(&mut serde_json::Map<String, Value>),
) {
    let Some(obj) = schema.as_object_mut() else {
        return;
    };
    visit(obj);
    if let Some(props) = obj.get_mut("properties").and_then(|v| v.as_object_mut()) {
        for property in props.values_mut() {
            visit_schema(property, visit);
        }
    }
    for key in ["items", "if", "then", "else", "not", "additionalProperties"] {
        if let Some(child) = obj.get_mut(key) {
            visit_schema(child, visit);
        }
    }
    for key in ["oneOf", "anyOf", "allOf", "prefixItems"] {
        if let Some(children) = obj.get_mut(key).and_then(|v| v.as_array_mut()) {
            for child in children {
                visit_schema(child, visit);
            }
        }
    }
}

// REST-to-MCP gateways copy property schemas from OpenAPI. Normalize at
// document creation so both discovery paths expose the same unions.
fn normalize_union(obj: &mut serde_json::Map<String, Value>) {
    // Kuadrant 1.0 rejects type arrays, even though 2020-12 permits them.
    if obj.get("type").is_some_and(|t| t.is_array()) {
        let types = obj.remove("type").unwrap();
        let alternatives: Vec<_> = types
            .as_array()
            .unwrap()
            .iter()
            .map(|t| json!({"type": t}))
            .collect();
        if obj.contains_key("anyOf") {
            obj.entry("allOf")
                .or_insert(json!([]))
                .as_array_mut()
                .unwrap()
                .push(json!({"anyOf": alternatives}));
        } else {
            obj.insert("anyOf".into(), serde_json::Value::Array(alternatives));
        }
    }
}

#[test]
fn published_openapi_matches_all_tools() {
    let spec = configured(&crate::Config {
        enable_write_tools: true,
        enable_code_contribution: true,
        ..Default::default()
    });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("openapi.json");
    if std::env::var("REPODEX_UPDATE_OPENAPI").as_deref() == Ok("1") {
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&spec).unwrap()),
        )
        .unwrap();
    }
    let published: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(published == spec, "Regenerate openapi.json with REPODEX_UPDATE_OPENAPI=1 cargo test --lib published_openapi_matches_all_tools");
}
