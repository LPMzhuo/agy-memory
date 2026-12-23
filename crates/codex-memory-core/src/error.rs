use std::path::PathBuf;

/// Error type returned by `codex-memory-core` operations.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("I/O error{}: {source}", path.as_ref().map(|p| format!(" at {}", p.display())).unwrap_or_default())]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON parse/serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("git command `{command}` failed: {message}")]
    Git { command: String, message: String },

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("memory workspace is busy: {0}")]
    WorkspaceBusy(String),
}

impl CoreError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: Some(path.into()),
            source,
        }
    }

    pub fn io_plain(source: std::io::Error) -> Self {
        Self::Io { path: None, source }
    }
}
