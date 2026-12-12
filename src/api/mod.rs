pub mod auth;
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
use crate::config::Config;
use crate::git::RepoManager;

/// Shared application state injected into Axum handlers.
pub struct AppState {
    pub config: Arc<Config>,
    pub repo_manager: Arc<RepoManager>,
    pub symbol_cache: Arc<SymbolCache>,
    pub started_at: Instant,
}

impl AppState {
    pub fn new(config: Config) -> crate::error::AppResult<Arc<Self>> {
        let config = Arc::new(config);
        let repo_manager = Arc::new(RepoManager::new(Arc::clone(&config))?);
        let symbol_cache = Arc::new(SymbolCache::new(config.symbol_cache_max_entries));
        Ok(Arc::new(Self {
            config,
            repo_manager,
            symbol_cache,
            started_at: Instant::now(),
        }))
    }
}

/// Build the complete Axum router with REST endpoints, native stateless MCP (`/mcp`),
/// tracing, CORS, compression, timeouts, and optional Bearer auth.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(handlers::healthz))
        .route("/openapi.json", get(handlers::openapi_json))
        .route("/docs", get(handlers::docs_ui))
        .route(
            "/mcp",
            post(mcp::mcp_post)
                .get(mcp::mcp_method_not_allowed)
                .delete(mcp::mcp_method_not_allowed),
        )
        .route("/v1/status", get(handlers::get_status))
        .route("/v1/code/tree", post(handlers::get_directory_tree))
        .route("/v1/code/outline", post(handlers::get_file_outline))
        .route("/v1/code/read", post(handlers::read_code_segment))
        .route("/v1/code/read_batch", post(handlers::read_code_batch))
        .route("/v1/code/symbols", post(handlers::search_symbols))
        .route("/v1/code/usages", post(handlers::find_code_usages))
        .route("/v1/code/diff", post(handlers::get_code_diff))
        .route("/v1/code/history", post(handlers::get_code_history))
        .route("/v1/code/dependents", post(handlers::find_file_dependents))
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
