//! Error crate core. Semua error domain dipetakan server ke HTTP status di lapisan API.

/// Error domain 9router-core.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid json: {0}")]
    Json(String),
    #[error("password hash error: {0}")]
    Password(String),
    #[error("jwt error: {0}")]
    Jwt(String),
    #[error("invalid model id: {0}")]
    InvalidModel(String),
    #[error("unsupported provider format: {0}")]
    UnsupportedFormat(String),
}

/// Result shorthand crate core.
pub type CoreResult<T> = Result<T, CoreError>;
