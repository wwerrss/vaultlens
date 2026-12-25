use std::path::PathBuf;
use thiserror::Error;

/// Typed errors produced by [`crate::Vault`] and its underlying subsystems.
#[derive(Debug, Error)]
pub enum VaultError {
    #[error("vault directory does not exist or is not a directory: {0}")]
    VaultNotFound(PathBuf),

    #[error("path escapes vault root or targets a restricted directory: {0}")]
    PathTraversal(String),

    #[error("note not found: {0}")]
    NoteNotFound(String),

    #[error("note already exists: {0}")]
    NoteAlreadyExists(String),

    #[error("heading not found: {0}")]
    HeadingNotFound(String),

    #[error("vault is opened in read-only mode; write operations are disabled")]
    ReadOnlyMode,

    #[error("invalid YAML frontmatter: {0}")]
    InvalidFrontmatter(String),

    #[error("search engine error: {0}")]
    Search(String),

    #[error("embedding provider error: {0}")]
    Embedding(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, VaultError>;
