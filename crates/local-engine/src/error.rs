use protocol::{ApiError, ErrorCode};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LocalEngineError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Cancelled(String),
    /// A download told to stop for now; what it fetched is kept.
    #[error("{0}")]
    Paused(String),
    #[error("{0}")]
    Unavailable(String),
    /// A server answered 403.
    #[error("{0}")]
    Forbidden(String),
    /// A downloaded artifact did not match its published size or digest.
    #[error("integrity check failed: {0}")]
    Integrity(String),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("{0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, LocalEngineError>;

impl LocalEngineError {
    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Self {
        let context = context.into();
        move |source| Self::Io { context, source }
    }
}

impl From<LocalEngineError> for ApiError {
    fn from(error: LocalEngineError) -> Self {
        let code = match &error {
            LocalEngineError::InvalidInput(_) => ErrorCode::BadRequest,
            LocalEngineError::NotFound(_) => ErrorCode::NotFound,
            LocalEngineError::Conflict(_) => ErrorCode::Conflict,
            LocalEngineError::Cancelled(_) | LocalEngineError::Paused(_) => ErrorCode::Cancelled,
            LocalEngineError::Unavailable(_) => ErrorCode::Unavailable,
            LocalEngineError::Forbidden(_) => ErrorCode::Forbidden,
            LocalEngineError::Integrity(_) | LocalEngineError::Io { .. } | LocalEngineError::Internal(_) => {
                ErrorCode::Internal
            }
        };
        ApiError::new(code, error.to_string())
    }
}
