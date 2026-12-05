use protocol::ApiError;
use thiserror::Error;

/// Error type returned by [`crate::DidactumDb`] operations.
#[derive(Debug, Error)]
pub enum DbError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("cycle detected in prerequisite graph: {0}")]
    CycleDetected(String),
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::NotFound(msg) => ApiError::not_found(msg),
            DbError::InvalidInput(msg) => ApiError::bad_request(msg),
            DbError::Conflict(msg) | DbError::CycleDetected(msg) => ApiError::conflict(msg),
            DbError::Sqlite(e) => ApiError::internal(format!("database error: {e}")),
            DbError::Json(e) => ApiError::internal(format!("serialization error: {e}")),
            DbError::Io(e) => ApiError::internal(format!("io error: {e}")),
        }
    }
}
