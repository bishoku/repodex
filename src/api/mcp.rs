use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{tool, tool_handler, tool_router, ErrorData as McpError, ServerHandler};
use serde::Serialize;

use crate::api::handlers;
use crate::api::AppState;
use crate::error::AppResult;
use crate::models::{
    DependentsRequest, DiffRequest, HistoryRequest, OutlineRequest, ReadBatchRequest, ReadRequest,
    SymbolSearchRequest, TreeRequest, UsageSearchRequest,
};

const SERVER_INSTRUCTIONS: &str = "Stateless Git & Tree-sitter code intelligence server. Always pass the returned `resolved_commit` SHA as `git_ref` in follow-up calls for deterministic, zero-fetch reads. Use `get_file_outline` before `read_code_segment` or `read_code_batch` to minimize token usage.";

/// Official `rmcp` MCP server wrapping `repodex`'s code intelligence handlers.
#[derive(Clone)]
pub struct RepodexMcpServer {
    state: Arc<AppState>,
    tool_router: ToolRouter<Self>,
}

impl RepodexMcpServer {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }
}

fn to_tool_result<T: Serialize>(res: AppResult<T>) -> Result<CallToolResult, McpError> {
    match res {
        Ok(value) => {
            let json = serde_json::to_value(&value)
                .map_err(|e| McpError::internal_error(format!("Serialization error: {e}"), None))?;
            Ok(CallToolResult::structured(json))
        }
        Err(app_err) => {
            let err_json = serde_json::to_value(app_err.to_response_body())
                .unwrap_or_else(|_| serde_json::json!({ "error_code": "INTERNAL_ERROR" }));
            Ok(CallToolResult::structured_error(err_json))
        }
    }
}

#[tool_router]
impl RepodexMcpServer {
    #[tool(
        name = "get_directory_tree",
        description = "List file paths in a Git repository at a given ref without checking out a working tree. Supports path_prefix, max_depth, glob filtering, and Bitbucket PR shorthand (pr:123).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_directory_tree(
        &self,
        Parameters(req): Parameters<TreeRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_directory_tree(&self.state, req).await)
    }

    #[tool(
        name = "get_file_outline",
        description = "Extract a token-saving Tree-sitter AST outline of a file (imports and symbol hierarchy with signatures, annotations, doc comments, and line spans — stripping function/method bodies).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_file_outline(
        &self,
        Parameters(req): Parameters<OutlineRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_file_outline(&self.state, req).await)
    }

    #[tool(
        name = "read_code_segment",
        description = "Read a targeted line-numbered code segment from a file by AST symbol_name (e.g. 'PaymentService.charge') or 1-based start_line/end_line (max 400 lines).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn read_code_segment(
        &self,
        Parameters(req): Parameters<ReadRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_read_code_segment(&self.state, req).await)
    }

    #[tool(
        name = "read_code_batch",
        description = "Read up to 20 files, AST symbols, or line ranges in a single batched round-trip with partial-success support.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn read_code_batch(
        &self,
        Parameters(req): Parameters<ReadBatchRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_read_code_batch(&self.state, req).await)
    }

    #[tool(
        name = "search_symbols",
        description = "Search AST symbol definitions across all supported source files in the repository, ignoring comments and string literals.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn search_symbols(
        &self,
        Parameters(req): Parameters<SymbolSearchRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_search_symbols(&self.state, req).await)
    }

    #[tool(
        name = "find_code_usages",
        description = "Find references/usages of an identifier or regex across the repository with git grep pre-filtering, Tree-sitter AST scope filtering (all, code_only, call_sites_only), and enclosing_symbol context.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn find_code_usages(
        &self,
        Parameters(req): Parameters<UsageSearchRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_find_code_usages(&self.state, req).await)
    }

    #[tool(
        name = "get_code_diff",
        description = "Compare two Git refs (base_ref vs head_ref, e.g. main vs pr:42) and enrich every diff hunk with Tree-sitter affected AST symbols.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_code_diff(
        &self,
        Parameters(req): Parameters<DiffRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_code_diff(&self.state, req).await)
    }

    #[tool(
        name = "get_code_history",
        description = "Inspect commit history for a repository, a specific file, or an exact AST symbol line span (via git log -L).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_code_history(
        &self,
        Parameters(req): Parameters<HistoryRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_code_history(&self.state, req).await)
    }

    #[tool(
        name = "find_file_dependents",
        description = "Find files whose import/use statements reference a target file, module, or symbol.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn find_file_dependents(
        &self,
        Parameters(req): Parameters<DependentsRequest>,
    ) -> Result<CallToolResult, McpError> {
        to_tool_result(handlers::exec_find_file_dependents(&self.state, req).await)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for RepodexMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("repodex", env!("CARGO_PKG_VERSION")))
            .with_instructions(SERVER_INSTRUCTIONS)
    }
}

/// Build the stateless Streamable HTTP MCP Tower service backed by the official `rmcp` SDK.
/// Supports both modern MCP `2026-07-28` (`server/discover`, `resultType`) and legacy versions.
pub fn build_mcp_service(
    state: Arc<AppState>,
) -> StreamableHttpService<RepodexMcpServer, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts();

    StreamableHttpService::new(
        move || Ok(RepodexMcpServer::new(Arc::clone(&state))),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}
