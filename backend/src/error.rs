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

    #[error("it gave no sign of life for {}, so it was stopped. What it did so far is still there. `--timeout` allows more", crate::tui::duration(*.0))]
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

    /// The agents could not do what they were asked to. Nothing is wrong with Legatus.
    #[error("{0}")]
    Unfinished(String),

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
