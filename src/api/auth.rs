use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::api::AppState;
use crate::error::AppError;

/// Optional Bearer token authentication middleware.
/// When `API_AUTH_TOKEN` is configured, all routes except `/healthz` require a matching
/// `Authorization: Bearer <token>` header.
pub async fn bearer_auth_middleware(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(keys) = &state.config.git_headers {
        for (name, value) in request.headers_mut().iter_mut() {
            if keys.0.contains(name) {
                value.set_sensitive(true);
            }
        }
    }
    let Some(ref expected_token) = state.config.api_auth_token else {
        return next.run(request).await;
    };

    if request.uri().path() == "/healthz" {
        return next.run(request).await;
    }

    let provided = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);

    match provided {
        Some(token) if constant_time_eq(token.as_bytes(), expected_token.as_bytes()) => {
            next.run(request).await
        }
        _ => AppError::Unauthorized {
            message: "Missing or invalid Bearer token in Authorization header.".to_string(),
        }
        .into_response(),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub struct ToolState(pub Arc<AppState>);

impl axum::extract::FromRequestParts<Arc<AppState>> for ToolState {
    type Rejection = AppError;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        state.for_tool(Some(&parts.headers)).map(Self)
    }
}

impl AppState {
    pub(crate) fn for_tool(
        self: &Arc<Self>,
        headers: Option<&axum::http::HeaderMap>,
    ) -> Result<Arc<Self>, AppError> {
        let Some(keys) = &self.config.git_headers else {
            return Ok(self.clone());
        };
        let invalid = || AppError::Unauthorized {
            message: "Missing, duplicate or invalid Git credentials or commit identity.".into(),
        };
        let headers = headers.ok_or_else(invalid)?;
        let [token, name, email] = keys.0.each_ref().map(|key| {
            let mut values = headers.get_all(key).iter();
            let raw = values.next().ok_or_else(invalid)?;
            let text = std::str::from_utf8(raw.as_bytes())
                .map_err(|_| invalid())?
                .trim();
            if values.next().is_some()
                || text.is_empty()
                || text.len() > 8192
                || text.chars().any(char::is_control)
            {
                return Err(invalid());
            }
            Ok(text.to_owned())
        });
        let token = token?;
        if !token.bytes().all(|b| b.is_ascii_graphic() && b != b',') {
            return Err(invalid());
        }
        let mut config = (*self.config).clone();
        config.set_identity(name?, email?).map_err(|_| invalid())?;
        config.git_auth_token = Some(token);
        let config = Arc::new(config);
        let bitbucket = Arc::new(self.bitbucket.scoped(config.clone()));
        let repo_manager = Arc::new(self.repo_manager.scoped(config.clone(), bitbucket.clone()));
        Ok(Arc::new(Self {
            config,
            repo_manager,
            bitbucket,
            symbol_cache: self.symbol_cache.clone(),
            spec: self.spec.clone(),
            started_at: self.started_at,
        }))
    }
}
