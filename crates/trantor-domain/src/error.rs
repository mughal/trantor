//! Error taxonomy shared by all crates.
//!
//! Errors carry a machine-readable [`ErrorKind`] (used by the UI to pick a
//! status label and by the scheduler to decide whether to retry) plus a
//! human-readable message. Messages must not contain document text or secrets.

use serde::{Deserialize, Serialize};

pub type TrantorResult<T> = Result<T, TrantorError>;

/// Coarse error categories. Stable across versions; add variants, don't rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorKind {
    /// Path, root or record does not exist.
    NotFound,
    /// OS denied access (ACL, sharing violation without retry).
    AccessDenied,
    /// File is locked or changing; retry later.
    Busy,
    /// Root's volume is disconnected. Records must not be purged.
    Offline,
    /// Path is outside approved roots or matches an exclusion.
    Excluded,
    /// Format or feature not supported (or disabled by feature flag).
    Unsupported,
    /// Encrypted / password protected content.
    Encrypted,
    /// Malformed or oversized input rejected by a parser or limit.
    InvalidInput,
    /// Resource budget exceeded (size, time, memory).
    LimitExceeded,
    /// Operation cancelled cooperatively.
    Cancelled,
    /// Database or migration failure.
    Storage,
    /// Configuration is invalid.
    Config,
    /// Optional external endpoint failed (LLM). Never fatal to core search.
    External,
    /// Unexpected internal error (a bug).
    Internal,
}

impl ErrorKind {
    /// Whether a scheduler should retry the job with backoff.
    #[must_use]
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Busy | Self::Offline | Self::External)
    }
}

/// The error type returned by every port trait.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("{kind:?}: {message}")]
pub struct TrantorError {
    pub kind: ErrorKind,
    pub message: String,
}

impl TrantorError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "operation cancelled")
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, message)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Storage, message)
    }
}

impl From<std::io::Error> for TrantorError {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind as Io;
        let kind = match e.kind() {
            Io::NotFound => ErrorKind::NotFound,
            Io::PermissionDenied => ErrorKind::AccessDenied,
            Io::WouldBlock | Io::ResourceBusy => ErrorKind::Busy,
            Io::InvalidData | Io::InvalidInput => ErrorKind::InvalidInput,
            _ => ErrorKind::Internal,
        };
        Self::new(kind, e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_map_to_kinds() {
        let e: TrantorError = std::io::Error::from(std::io::ErrorKind::PermissionDenied).into();
        assert_eq!(e.kind, ErrorKind::AccessDenied);
        let e: TrantorError = std::io::Error::from(std::io::ErrorKind::NotFound).into();
        assert_eq!(e.kind, ErrorKind::NotFound);
    }

    #[test]
    fn retry_policy() {
        assert!(ErrorKind::Busy.is_retryable());
        assert!(ErrorKind::Offline.is_retryable());
        assert!(!ErrorKind::Encrypted.is_retryable());
        assert!(!ErrorKind::Cancelled.is_retryable());
    }

    #[test]
    fn display_includes_kind_and_message() {
        let e = TrantorError::unsupported("pptx disabled");
        assert_eq!(e.to_string(), "Unsupported: pptx disabled");
    }
}
