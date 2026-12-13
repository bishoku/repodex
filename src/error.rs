use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Structured API error response returned by all `repodex` endpoints.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErrorResponse {
    /// Machine-readable error code for programmatic handling by AI agents and clients.
    #[schema(example = "SYMBOL_NOT_FOUND")]
    pub error_code: String,
    /// Clear human- and LLM-readable explanation of what went wrong.
    #[schema(
        example = "Symbol 'OrderService.creatOrder' was not found in 'src/OrderService.java'."
    )]
    pub message: String,
    /// Optional actionable hint, such as closest matching symbol names, file paths, or retry guidance.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "Did you mean: OrderService.createOrder, OrderService.cancelOrder?")]
    pub suggestion: Option<String>,
    /// Number of seconds the caller should wait before retrying (populated on 503 DISK_BUDGET_EXHAUSTED).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = 142)]
    pub retry_after_seconds: Option<u64>,
}

/// Domain error type mapped to HTTP status codes and `ErrorResponse` payloads.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{code}: {message}")]
    Contribution {
        code: &'static str,
        status: StatusCode,
        message: String,
        suggestion: Option<String>,
    },
    #[error("Disk budget exhausted: {message}")]
    DiskBudgetExhausted {
        message: String,
        suggestion: Option<String>,
        retry_after_seconds: u64,
    },

    #[error("Repository not found: {message}")]
    RepoNotFound {
        message: String,
        suggestion: Option<String>,
    },

    #[error("Git ref not found: {message}")]
    RefNotFound {
        message: String,
        suggestion: Option<String>,
    },

    #[error("Path not found: {message}")]
    PathNotFound {
        message: String,
        suggestion: Option<String>,
    },

    #[error("Symbol not found: {message}")]
    SymbolNotFound {
        message: String,
        suggestion: Option<String>,
    },

    #[error("File too large: {message}")]
    FileTooLarge {
        message: String,
        suggestion: Option<String>,
    },

    #[error("Upstream Git error: {message}")]
    UpstreamGitError {
        message: String,
        suggestion: Option<String>,
    },

    #[error("Invalid input: {message}")]
    InvalidInput {
        message: String,
        suggestion: Option<String>,
    },

    #[error("Unauthorized: {message}")]
    Unauthorized { message: String },

    #[error("Write tools disabled: {message}")]
    WriteToolsDisabled {
        message: String,
        suggestion: Option<String>,
    },

    #[error("Internal error: {message}")]
    Internal { message: String },
}

impl AppError {
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: message.into(),
            suggestion: None,
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Contribution { status, .. } => *status,
            Self::DiskBudgetExhausted { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Self::RepoNotFound { .. }
            | Self::RefNotFound { .. }
            | Self::PathNotFound { .. }
            | Self::SymbolNotFound { .. } => StatusCode::NOT_FOUND,
            Self::FileTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UpstreamGitError { .. } => StatusCode::BAD_GATEWAY,
            Self::InvalidInput { .. } => StatusCode::BAD_REQUEST,
            Self::Unauthorized { .. } => StatusCode::UNAUTHORIZED,
            Self::WriteToolsDisabled { .. } => StatusCode::FORBIDDEN,
            Self::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Contribution { code, .. } => code,
            Self::DiskBudgetExhausted { .. } => "DISK_BUDGET_EXHAUSTED",
            Self::RepoNotFound { .. } => "REPO_NOT_FOUND",
            Self::RefNotFound { .. } => "REF_NOT_FOUND",
            Self::PathNotFound { .. } => "PATH_NOT_FOUND",
            Self::SymbolNotFound { .. } => "SYMBOL_NOT_FOUND",
            Self::FileTooLarge { .. } => "FILE_TOO_LARGE",
            Self::UpstreamGitError { .. } => "UPSTREAM_GIT_ERROR",
            Self::InvalidInput { .. } => "INVALID_INPUT",
            Self::Unauthorized { .. } => "UNAUTHORIZED",
            Self::WriteToolsDisabled { .. } => "WRITE_TOOLS_DISABLED",
            Self::Internal { .. } => "INTERNAL_ERROR",
        }
    }

    pub fn to_response_body(&self) -> ErrorResponse {
        match self {
            Self::DiskBudgetExhausted {
                message,
                suggestion,
                retry_after_seconds,
            } => ErrorResponse {
                error_code: self.error_code().to_string(),
                message: message.clone(),
                suggestion: suggestion.clone(),
                retry_after_seconds: Some(*retry_after_seconds),
            },
            Self::Contribution {
                message,
                suggestion,
                ..
            }
            | Self::RepoNotFound {
                message,
                suggestion,
            }
            | Self::RefNotFound {
                message,
                suggestion,
            }
            | Self::PathNotFound {
                message,
                suggestion,
            }
            | Self::SymbolNotFound {
                message,
                suggestion,
            }
            | Self::FileTooLarge {
                message,
                suggestion,
            }
            | Self::UpstreamGitError {
                message,
                suggestion,
            }
            | Self::InvalidInput {
                message,
                suggestion,
            }
            | Self::WriteToolsDisabled {
                message,
                suggestion,
            } => ErrorResponse {
                error_code: self.error_code().to_string(),
                message: message.clone(),
                suggestion: suggestion.clone(),
                retry_after_seconds: None,
            },
            Self::Unauthorized { message } | Self::Internal { message } => ErrorResponse {
                error_code: self.error_code().to_string(),
                message: message.clone(),
                suggestion: None,
                retry_after_seconds: None,
            },
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let retry_after = match &self {
            Self::DiskBudgetExhausted {
                retry_after_seconds,
                ..
            } => Some(*retry_after_seconds),
            _ => None,
        };
        let body = self.to_response_body();
        let mut response = (status, Json(body)).into_response();
        if let Some(secs) = retry_after {
            if let Ok(val) = HeaderValue::from_str(&secs.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, val);
            }
        }
        response
    }
}

pub type AppResult<T> = Result<T, AppError>;
