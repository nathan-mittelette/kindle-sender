//! # Error models
//!
//! This module defines the error types used throughout the application.

/// Custom error type for the Kindle-Sender application
///
/// Carries a human-readable message and, when available, the underlying
/// cause so the full error chain can be reported to the user.
#[derive(Debug)]
pub struct KindleError {
    /// Error message describing the problem
    pub message: String,
    /// Underlying cause of the error, if any
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl KindleError {
    /// Create a new error with only a message
    pub fn new(message: impl Into<String>) -> Self {
        KindleError {
            message: message.into(),
            source: None,
        }
    }

    /// Create a new error with a message and the underlying cause
    pub fn with_source(
        message: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        KindleError {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl std::fmt::Display for KindleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for KindleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    #[test]
    fn new_has_no_source() {
        let err = KindleError::new("something failed");
        assert_eq!(err.message, "something failed");
        assert!(err.source().is_none());
        assert_eq!(err.to_string(), "something failed");
    }

    #[test]
    fn with_source_preserves_error_chain() {
        let root = std::io::Error::new(std::io::ErrorKind::NotFound, "file not found");
        let mid = KindleError::with_source("failed to read config", root);
        let top = KindleError::with_source("command failed", mid);

        assert_eq!(top.to_string(), "command failed");

        let mut chain = Vec::new();
        let mut current = top.source();
        while let Some(e) = current {
            chain.push(e.to_string());
            current = e.source();
        }
        assert_eq!(
            chain,
            vec![
                "failed to read config".to_string(),
                "file not found".to_string()
            ]
        );
    }
}
