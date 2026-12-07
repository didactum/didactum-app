use thiserror::Error;

#[derive(Debug, Error)]
pub enum TutorError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("media processing failed: {0}")]
    Media(String),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("the model timed out: {0}")]
    Timeout(String),

    #[error("host error: {0}")]
    Host(String),

    /// A tool call the host refused with a fix the model must apply; shown to it verbatim.
    #[error("{0}")]
    Rejected(String),

    #[error("tutor turn cancelled")]
    Cancelled,

    #[error("the model returned an empty reply. Please try again.")]
    EmptyReply,

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<protocol::ApiError> for TutorError {
    fn from(err: protocol::ApiError) -> Self {
        Self::Host(err.message)
    }
}
