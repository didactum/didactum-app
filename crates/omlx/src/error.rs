use protocol::{ApiError, ErrorCode};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum OmlxError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Unavailable(String),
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

pub type Result<T> = std::result::Result<T, OmlxError>;

impl OmlxError {
    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Self {
        let context = context.into();
        move |source| Self::Io { context, source }
    }
}

impl From<OmlxError> for ApiError {
    fn from(error: OmlxError) -> Self {
        let code = match &error {
            OmlxError::InvalidInput(_) => ErrorCode::BadRequest,
            OmlxError::NotFound(_) => ErrorCode::NotFound,
            OmlxError::Conflict(_) => ErrorCode::Conflict,
            OmlxError::Unavailable(_) => ErrorCode::Unavailable,
            OmlxError::Integrity(_) | OmlxError::Io { .. } | OmlxError::Internal(_) => {
                ErrorCode::Internal
            }
        };
        ApiError::new(code, error.to_string())
    }
}
