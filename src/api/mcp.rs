use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::handlers;
use crate::api::AppState;
use crate::error::AppError;
use crate::models::{
    DependentsRequest, DiffRequest, HistoryRequest, OutlineRequest, ReadBatchRequest, ReadRequest,
    SymbolSearchRequest, TreeRequest, UsageSearchRequest,
};

/// Latest stateless modern MCP Streamable HTTP protocol version.
pub const MCP_PROTOCOL_VERSION: &str = "2026-07-28";

/// Legacy `initialize`-based MCP protocol versions supported for backward compatibility.
const SUPPORTED_LEGACY_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// All MCP protocol versions advertised by `server/discover`.
const SUPPORTED_ALL_VERSIONS: &[&str] = &[
    MCP_PROTOCOL_VERSION,
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

const SERVER_INSTRUCTIONS: &str = "Stateless Git & Tree-sitter code intelligence server. Always pass the returned `resolved_commit` SHA as `git_ref` in follow-up calls for deterministic, zero-fetch reads. Use `get_file_outline` before `read_code_segment` or `read_code_batch` to minimize token usage.";

const HEADER_MCP_PROTOCOL_VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

/// Stateless Streamable HTTP `POST /mcp` handler supporting modern MCP `2026-07-28` (`server/discover`)
/// as well as backward-compatible `initialize` version negotiation (`2025-11-25`, `2025-06-18`, `2025-03-26`).
pub async fn mcp_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let header_version = headers
        .get(HEADER_MCP_PROTOCOL_VERSION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| SUPPORTED_ALL_VERSIONS.contains(v))
        .unwrap_or(MCP_PROTOCOL_VERSION)
        .to_string();

    match payload {
        Value::Array(items) => {
            if items.is_empty() {
                return mcp_json_response(
                    StatusCode::BAD_REQUEST,
                    &header_version,
                    jsonrpc_error(Value::Null, -32600, "Invalid Request: empty batch array."),
                );
            }
            let mut responses = Vec::new();
            let mut effective_version = header_version;
            for item in items {
                let (resp_opt, negotiated) = handle_single_message(&state, item).await;
                if let Some(v) = negotiated {
                    effective_version = v;
                }
                if let Some(resp) = resp_opt {
                    responses.push(resp);
                }
            }
            if responses.is_empty() {
                mcp_empty_response(StatusCode::ACCEPTED, &effective_version)
            } else {
                mcp_json_response(StatusCode::OK, &effective_version, Value::Array(responses))
            }
        }
        Value::Object(_) => {
            let (resp_opt, negotiated) = handle_single_message(&state, payload).await;
            let effective_version = negotiated.unwrap_or(header_version);
            match resp_opt {
                Some(resp) => mcp_json_response(StatusCode::OK, &effective_version, resp),
                None => mcp_empty_response(StatusCode::ACCEPTED, &effective_version),
            }
        }
        _ => mcp_json_response(
            StatusCode::BAD_REQUEST,
            &header_version,
            jsonrpc_error(Value::Null, -32600, "Invalid JSON-RPC 2.0 payload."),
        ),
    }
}

/// Stateless MCP server does not expose a standalone SSE stream or session termination endpoint.
pub async fn mcp_method_not_allowed() -> Response {
    let mut resp = StatusCode::METHOD_NOT_ALLOWED.into_response();
    resp.headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    resp.headers_mut().insert(
        HEADER_MCP_PROTOCOL_VERSION,
        HeaderValue::from_static(MCP_PROTOCOL_VERSION),
    );
    resp
}

fn mcp_json_response(status: StatusCode, protocol_version: &str, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    if let Ok(val) = HeaderValue::from_str(protocol_version) {
        resp.headers_mut().insert(HEADER_MCP_PROTOCOL_VERSION, val);
    }
    resp
}

fn mcp_empty_response(status: StatusCode, protocol_version: &str) -> Response {
    let mut resp = status.into_response();
    if let Ok(val) = HeaderValue::from_str(protocol_version) {
        resp.headers_mut().insert(HEADER_MCP_PROTOCOL_VERSION, val);
    }
    resp
}

async fn handle_single_message(state: &AppState, raw: Value) -> (Option<Value>, Option<String>) {
    let req: JsonRpcRequest = match serde_json::from_value(raw) {
        Ok(r) => r,
        Err(e) => {
            return (
                Some(jsonrpc_error(
                    Value::Null,
                    -32600,
                    &format!("Invalid JSON-RPC 2.0 request: {e}"),
                )),
                None,
            );
        }
    };

    if req.jsonrpc != "2.0" {
        return (
            req.id.map(|id| {
                jsonrpc_error(
                    id,
                    -32600,
                    "Invalid Request: 'jsonrpc' field must be '2.0'.",
                )
            }),
            None,
        );
    }

    // Notifications (no `id`) must not return a JSON-RPC response body.
    let Some(id) = req.id else {
        return (None, None);
    };

    // Extract optional `_meta["io.modelcontextprotocol/protocolVersion"]` from stateless requests.
    let meta_version = req
        .params
        .as_ref()
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get("io.modelcontextprotocol/protocolVersion"))
        .and_then(Value::as_str)
        .filter(|v| SUPPORTED_ALL_VERSIONS.contains(v))
        .map(str::to_string);

    match req.method.as_str() {
        // Modern stateless MCP 2026-07-28 discovery method (mandatory for 2026-07-28 servers).
        "server/discover" => (
            Some(jsonrpc_ok(
                id,
                json!({
                    "resultType": "complete",
                    "supportedVersions": SUPPORTED_ALL_VERSIONS,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "_meta": {
                        "io.modelcontextprotocol/serverInfo": {
                            "name": "repodex",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    },
                    "instructions": SERVER_INSTRUCTIONS,
                    "ttlMs": 3600000,
                    "cacheScope": "public"
                }),
            )),
            Some(MCP_PROTOCOL_VERSION.to_string()),
        ),
        // Backward-compatible legacy `initialize` handshake with protocol version negotiation.
        "initialize" => {
            let requested = req
                .params
                .as_ref()
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);

            let negotiated = match requested {
                Some(v) if SUPPORTED_ALL_VERSIONS.contains(&v) => v,
                // Fall back to latest legacy initialize-era version so older clients do not fail.
                _ => SUPPORTED_LEGACY_VERSIONS[0],
            };

            (
                Some(jsonrpc_ok(
                    id,
                    json!({
                        "protocolVersion": negotiated,
                        "capabilities": {
                            "tools": {
                                "listChanged": false
                            }
                        },
                        "serverInfo": {
                            "name": "repodex",
                            "version": env!("CARGO_PKG_VERSION")
                        },
                        "instructions": SERVER_INSTRUCTIONS
                    }),
                )),
                Some(negotiated.to_string()),
            )
        }
        "ping" => (Some(jsonrpc_ok(id, json!({}))), meta_version),
        "tools/list" => (
            Some(jsonrpc_ok(id, json!({ "tools": mcp_tool_definitions() }))),
            meta_version,
        ),
        "tools/call" => (
            Some(handle_tool_call(state, id, req.params).await),
            meta_version,
        ),
        other => (
            Some(jsonrpc_error(
                id,
                -32601,
                &format!("Method not found: '{other}'"),
            )),
            meta_version,
        ),
    }
}

async fn handle_tool_call(state: &AppState, id: Value, params: Option<Value>) -> Value {
    let Some(params_val) = params else {
        return jsonrpc_error(id, -32602, "Missing params for tools/call.");
    };
    let Some(name) = params_val.get("name").and_then(Value::as_str) else {
        return jsonrpc_error(id, -32602, "Missing required string field 'name'.");
    };
    let args = params_val
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let result: Result<Value, ToolCallError> = match name {
        "get_directory_tree" => {
            dispatch_tool::<TreeRequest, _, _>(args, |r| handlers::exec_directory_tree(state, r))
                .await
        }
        "get_file_outline" => {
            dispatch_tool::<OutlineRequest, _, _>(args, |r| handlers::exec_file_outline(state, r))
                .await
        }
        "read_code_segment" => {
            dispatch_tool::<ReadRequest, _, _>(args, |r| handlers::exec_read_code_segment(state, r))
                .await
        }
        "read_code_batch" => {
            dispatch_tool::<ReadBatchRequest, _, _>(args, |r| {
                handlers::exec_read_code_batch(state, r)
            })
            .await
        }
        "search_symbols" => {
            dispatch_tool::<SymbolSearchRequest, _, _>(args, |r| {
                handlers::exec_search_symbols(state, r)
            })
            .await
        }
        "find_code_usages" => {
            dispatch_tool::<UsageSearchRequest, _, _>(args, |r| {
                handlers::exec_find_code_usages(state, r)
            })
            .await
        }
        "get_code_diff" => {
            dispatch_tool::<DiffRequest, _, _>(args, |r| handlers::exec_code_diff(state, r)).await
        }
        "get_code_history" => {
            dispatch_tool::<HistoryRequest, _, _>(args, |r| handlers::exec_code_history(state, r))
                .await
        }
        "find_file_dependents" => {
            dispatch_tool::<DependentsRequest, _, _>(args, |r| {
                handlers::exec_find_file_dependents(state, r)
            })
            .await
        }
        unknown => {
            return jsonrpc_error(id, -32602, &format!("Unknown tool: '{unknown}'"));
        }
    };

    match result {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            jsonrpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": value,
                    "isError": false
                }),
            )
        }
        Err(ToolCallError::InvalidParams(msg)) => jsonrpc_error(id, -32602, &msg),
        Err(ToolCallError::Domain(app_err)) => {
            let err_body = app_err.to_response_body();
            let val = serde_json::to_value(&err_body).unwrap_or_else(|_| json!({}));
            let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
            jsonrpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": val,
                    "isError": true
                }),
            )
        }
    }
}

enum ToolCallError {
    InvalidParams(String),
    Domain(AppError),
}

async fn dispatch_tool<Req, Resp, Fut>(
    args: Value,
    f: impl FnOnce(Req) -> Fut,
) -> Result<Value, ToolCallError>
where
    Req: serde::de::DeserializeOwned,
    Resp: serde::Serialize,
    Fut: std::future::Future<Output = crate::error::AppResult<Resp>>,
{
    let req: Req = serde_json::from_value(args)
        .map_err(|e| ToolCallError::InvalidParams(format!("Invalid tool arguments: {e}")))?;
    let resp = f(req).await.map_err(ToolCallError::Domain)?;
    serde_json::to_value(resp).map_err(|e| {
        ToolCallError::Domain(AppError::Internal {
            message: format!("Failed to serialize tool response: {e}"),
        })
    })
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn read_only_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

fn mcp_tool_definitions() -> Vec<Value> {
    let ann = read_only_annotations();
    vec![
        json!({
            "name": "get_directory_tree",
            "description": "List file paths in a Git repository at a given ref without checking out a working tree. Supports path_prefix, max_depth, glob filtering, and Bitbucket PR shorthand (pr:123).",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug"],
                "properties": {
                    "project_key": { "type": "string", "description": "Upstream project key or namespace (e.g. 'PAY')." },
                    "repo_slug": { "type": "string", "description": "Repository slug (e.g. 'payment-gateway')." },
                    "git_ref": { "type": "string", "description": "Branch, tag, 40-char commit SHA, full ref, or Bitbucket PR shorthand 'pr:123'." },
                    "path_prefix": { "type": "string", "description": "Optional directory prefix to scope listing." },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 15, "description": "Max depth relative to path_prefix (default 4)." },
                    "glob": { "type": "string", "description": "Optional glob pattern (e.g. '*.java')." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 5000, "description": "Max entries to return (default 500)." }
                }
            }
        }),
        json!({
            "name": "get_file_outline",
            "description": "Extract a token-saving Tree-sitter AST outline of a file (imports and symbol hierarchy with signatures, annotations, doc comments, and line spans — stripping function/method bodies).",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug", "path"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "git_ref": { "type": "string" },
                    "path": { "type": "string", "description": "Repository-relative file path." }
                }
            }
        }),
        json!({
            "name": "read_code_segment",
            "description": "Read a targeted line-numbered code segment from a file by AST symbol_name (e.g. 'PaymentService.charge') or 1-based start_line/end_line (max 400 lines).",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug", "path"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "git_ref": { "type": "string" },
                    "path": { "type": "string" },
                    "symbol_name": { "type": "string", "description": "AST symbol name or qualified name." },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                }
            }
        }),
        json!({
            "name": "read_code_batch",
            "description": "Read up to 20 files, AST symbols, or line ranges in a single batched round-trip with partial-success support.",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug", "items"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "git_ref": { "type": "string" },
                    "items": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 20,
                        "items": {
                            "type": "object",
                            "required": ["path"],
                            "properties": {
                                "path": { "type": "string" },
                                "symbol_name": { "type": "string" },
                                "start_line": { "type": "integer", "minimum": 1 },
                                "end_line": { "type": "integer", "minimum": 1 }
                            }
                        }
                    }
                }
            }
        }),
        json!({
            "name": "search_symbols",
            "description": "Search AST symbol definitions across all supported source files in the repository, ignoring comments and string literals.",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug", "query"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "git_ref": { "type": "string" },
                    "query": { "type": "string" },
                    "match_mode": { "type": "string", "enum": ["exact", "prefix", "substring"] },
                    "kinds": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["class", "interface", "struct", "enum", "method", "function", "field", "constant"] }
                    },
                    "path_glob": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }
        }),
        json!({
            "name": "find_code_usages",
            "description": "Find references/usages of an identifier or regex across the repository with git grep pre-filtering, Tree-sitter AST scope filtering (all, code_only, call_sites_only), and enclosing_symbol context.",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug", "query"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "git_ref": { "type": "string" },
                    "query": { "type": "string" },
                    "is_regex": { "type": "boolean" },
                    "scope_filter": { "type": "string", "enum": ["all", "code_only", "call_sites_only"] },
                    "path_glob": { "type": "string" },
                    "context_lines": { "type": "integer", "minimum": 0, "maximum": 5 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                }
            }
        }),
        json!({
            "name": "get_code_diff",
            "description": "Compare two Git refs (base_ref vs head_ref, e.g. main vs pr:42) and enrich every diff hunk with Tree-sitter affected AST symbols.",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug", "head_ref"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "base_ref": { "type": "string", "description": "Base ref (defaults to HEAD)." },
                    "head_ref": { "type": "string", "description": "Head ref (e.g. 'pr:42', 'feature/v2', or commit SHA)." },
                    "path_glob": { "type": "string" },
                    "context_lines": { "type": "integer", "minimum": 0, "maximum": 10 },
                    "include_patch": { "type": "boolean", "description": "Set false for compact symbol-only diff summary (default true)." },
                    "limit_files": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }
        }),
        json!({
            "name": "get_code_history",
            "description": "Inspect commit history for a repository, a specific file, or an exact AST symbol line span (via git log -L).",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "git_ref": { "type": "string" },
                    "path": { "type": "string", "description": "Optional file path to scope history." },
                    "symbol_name": { "type": "string", "description": "Optional AST symbol name (requires path)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                }
            }
        }),
        json!({
            "name": "find_file_dependents",
            "description": "Find files whose import/use statements reference a target file, module, or symbol.",
            "annotations": ann,
            "inputSchema": {
                "type": "object",
                "required": ["project_key", "repo_slug"],
                "properties": {
                    "project_key": { "type": "string" },
                    "repo_slug": { "type": "string" },
                    "git_ref": { "type": "string" },
                    "path": { "type": "string", "description": "Target file path to derive module/symbol import tokens from." },
                    "query": { "type": "string", "description": "Explicit import substring/token to match." },
                    "path_glob": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                }
            }
        }),
    ]
}
