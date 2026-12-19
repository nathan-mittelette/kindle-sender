//! # Azure Authentication Models
//!
//! This module defines data structures for Azure authentication.

use chrono::Utc;
use serde::{Deserialize, Serialize};

/// Response structure from the OAuth token endpoint
#[derive(Debug, Deserialize, Serialize)]
pub struct TokenResponse {
    /// The OAuth access token
    pub access_token: String,
    /// Optional refresh token for obtaining a new access token
    pub refresh_token: Option<String>,
    /// Optional ID token containing user identity information
    pub id_token: Option<String>,
    /// Number of seconds until the access token expires
    pub expires_in: u32,
    /// Type of token, typically "Bearer"
    pub token_type: String,
    /// Optional timestamp when the token will expire (stored locally)
    pub expires_at: Option<i64>,
}

impl TokenResponse {
    /// Check if the current token is still valid
    ///
    /// # Returns
    ///
    /// * `bool` - true if the token is valid, false otherwise
    pub fn is_token_valid(&self) -> bool {
        if let Some(expires_at) = self.expires_at {
            let now = Utc::now().timestamp();
            return now < expires_at;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_response(expires_at: Option<i64>) -> TokenResponse {
        TokenResponse {
            access_token: "access".to_string(),
            refresh_token: Some("refresh".to_string()),
            id_token: None,
            expires_in: 3600,
            token_type: "Bearer".to_string(),
            expires_at,
        }
    }

    #[test]
    fn token_without_expiry_is_invalid() {
        assert!(!token_response(None).is_token_valid());
    }

    #[test]
    fn token_with_future_expiry_is_valid() {
        let future = Utc::now().timestamp() + 3600;
        assert!(token_response(Some(future)).is_token_valid());
    }

    #[test]
    fn token_with_past_expiry_is_invalid() {
        let past = Utc::now().timestamp() - 3600;
        assert!(!token_response(Some(past)).is_token_valid());
    }
}
