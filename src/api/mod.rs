pub mod auth;
mod contribution;
pub mod handlers;
pub mod mcp;
pub mod openapi;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::middleware;
use axum::routing::{get, post};
use axum::Router;
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::analysis::SymbolCache;
use crate::bitbucket::BitbucketClient;
use crate::config::Config;
use crate::git::RepoManager;

/// Shared application state injected into Axum handlers and the `rmcp` server.
pub struct AppState {
    pub config: Arc<Config>,
    pub(crate) spec: Arc<serde_json::Value>,
    pub repo_manager: Arc<RepoManager>,
    pub symbol_cache: Arc<SymbolCache>,
    pub bitbucket: Arc<BitbucketClient>,
    pub started_at: Instant,
}

impl AppState {
    pub fn new(mut config: Config) -> crate::error::AppResult<Arc<Self>> {
        crate::changes::validate_prefix(&config.code_contribution_branch_prefix)?;
        let spec = Arc::new(openapi::configured(&config));
        if config.git_headers.is_some() {
            config.git_auth_token = None;
            let remote = config.build_remote_url("PROJECT", "repo");
            for url in [remote.as_str(), config.bitbucket_rest_base_url()] {
                if !reqwest::Url::parse(url).is_ok_and(|url| {
                    matches!(url.scheme(), "http" | "https")
                        && url.username().is_empty()
                        && url.password().is_none()
                }) {
                    return Err(crate::error::AppError::invalid_input("Header mode requires HTTP(S) Git and Bitbucket URLs without embedded credentials."));
                }
            }
        }
        let config = Arc::new(config);
        let repo_manager = Arc::new(RepoManager::new(Arc::clone(&config))?);
        let symbol_cache = Arc::new(SymbolCache::new(config.symbol_cache_max_entries));
        let bitbucket = Arc::new(BitbucketClient::new(Arc::clone(&config))?);
        Ok(Arc::new(Self {
            config,
            spec,
            repo_manager,
            symbol_cache,
            bitbucket,
            started_at: Instant::now(),
        }))
    }
}

/// Build the complete Axum router with REST endpoints, native stateless MCP (`/mcp`),
/// tracing, CORS, compression, timeouts, and optional Bearer auth.
pub fn build_router(state: Arc<AppState>) -> Router {
    let mcp_service = mcp::build_mcp_service(Arc::clone(&state));

    Router::new()
        .route("/healthz", get(handlers::healthz))
        .route("/openapi.json", get(handlers::openapi_json))
        .route("/docs", get(handlers::docs_ui))
        .nest_service("/mcp", mcp_service)
        .route("/v1/status", get(handlers::get_status))
        // Code intelligence endpoints (local bare Git + Tree-sitter)
        .route("/v1/code/tree", post(handlers::get_directory_tree))
        .route("/v1/code/outline", post(handlers::get_file_outline))
        .route("/v1/code/read", post(handlers::read_code_segment))
        .route("/v1/code/read_batch", post(handlers::read_code_batch))
        .route("/v1/code/symbols", post(handlers::search_symbols))
        .route("/v1/code/usages", post(handlers::find_code_usages))
        .route("/v1/code/diff", post(handlers::get_code_diff))
        .route("/v1/code/history", post(handlers::get_code_history))
        .route("/v1/code/dependents", post(handlers::find_file_dependents))
        // Bitbucket DC discovery & PR workflow endpoints
        .route("/v1/scm/projects", post(handlers::list_projects))
        .route("/v1/scm/repos", post(handlers::list_repositories))
        .route("/v1/scm/branches", post(handlers::list_branches))
        .route("/v1/pr/list", post(handlers::list_pull_requests))
        .route("/v1/pr/get", post(handlers::get_pull_request))
        .route("/v1/code/commit", post(contribution::commit_code_changes))
        .route("/v1/pr/create", post(contribution::create_pull_request))
        .route("/v1/pr/comment", post(handlers::add_pull_request_comment))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            auth::bearer_auth_middleware,
        ))
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(120),
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
