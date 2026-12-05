use thiserror::Error;

#[derive(Debug, Error)]
pub enum ContentError {
    #[error("bad path: {0}")]
    BadPath(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("too large: {0}")]
    TooLarge(String),
    #[error("storage unavailable: {0}")]
    StorageUnavailable(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
