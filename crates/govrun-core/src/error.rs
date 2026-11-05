use thiserror::Error;

/// The result type used throughout govrun.
pub type Result<T> = std::result::Result<T, Error>;

/// The error type shared across all govrun crates.
#[derive(Debug, Error)]
pub enum Error {
    #[error("not implemented: {0}")]
    NotImplemented(String),

    #[error("not connected to the SecureVector app")]
    NotConnected,

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("config error: {0}")]
    Config(String),
}
