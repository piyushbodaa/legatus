use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, LegatusError>;

#[derive(Debug, Error)]
pub enum LegatusError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("provider '{provider}' failed: {message}")]
    Provider {
        provider: String,
        message: String,
        retryable: bool,
    },

    #[error("no available provider for route '{0}'")]
    NoAvailableProvider(String),

    #[error("budget exceeded: spent ${spent:.4} >= limit ${limit:.4}")]
    BudgetExceeded { spent: f64, limit: f64 },

    #[error("execution timed out after {0}s")]
    Timeout(u64),

    #[error("mission cancelled: {0}")]
    Cancelled(String),

    #[error("invalid DAG: {0}")]
    InvalidDag(String),

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl LegatusError {
    pub fn is_retryable(&self) -> bool {
        match self {
            LegatusError::Provider { retryable, .. } => *retryable,
            LegatusError::Timeout(_) => true,
            _ => false,
        }
    }

    pub fn provider_err(
        provider: impl Into<String>,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self::Provider {
            provider: provider.into(),
            message: message.into(),
            retryable,
        }
    }
}

impl IntoResponse for LegatusError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            LegatusError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            LegatusError::Validation(_) | LegatusError::InvalidDag(_) => {
                (StatusCode::BAD_REQUEST, "invalid_request")
            }
            LegatusError::BudgetExceeded { .. } => {
                (StatusCode::PAYMENT_REQUIRED, "budget_exceeded")
            }
            LegatusError::NoAvailableProvider(_) => {
                (StatusCode::SERVICE_UNAVAILABLE, "no_available_provider")
            }
            LegatusError::Timeout(_) => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
            LegatusError::Cancelled(_) => (StatusCode::CONFLICT, "cancelled"),
            LegatusError::Provider { .. } => (StatusCode::BAD_GATEWAY, "provider_error"),
            LegatusError::Config(_)
            | LegatusError::Database(_)
            | LegatusError::Io(_)
            | LegatusError::Serialization(_)
            | LegatusError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
        };

        let body = Json(json!({
            "error": {
                "code": code,
                "message": self.to_string(),
            }
        }));
        (status, body).into_response()
    }
}
