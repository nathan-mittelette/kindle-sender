//! # Azure Authentication Service
//!
//! This module provides services for authenticating with the Microsoft Azure API,
//! including token acquisition, refresh, and storage.

use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::{Engine as _, engine::general_purpose};
use chrono::Utc;
use log::{info, warn};
use reqwest::Client;
use tokio::sync::oneshot;
use warp::Filter;

use crate::models::{KindleError, TokenResponse};

/// Service for handling Azure authentication and API operations
pub struct AzureService<'a> {
    /// Azure application client ID
    pub client_id: &'a str,
    /// Azure application client secret
    pub client_secret: &'a str,
    /// Azure tenant ID
    pub tenant_id: &'a str,
    /// OAuth callback URL for redirection after authentication
    pub callback_url: &'a str,
    /// Optional login hint (email address) for pre-filling the login form
    pub login_hint: Option<&'a str>,
    /// Optional domain hint for pre-selecting the domain
    pub domain_hint: Option<&'a str>,
}

impl<'a> AzureService<'a> {
    /// Create a new instance of AzureService
    ///
    /// # Arguments
    ///
    /// * `client_id` - The Azure application client ID
    /// * `client_secret` - The Azure application client secret
    /// * `tenant_id` - The Azure tenant ID
    /// * `callback_url` - The OAuth callback URL
    ///
    /// # Returns
    ///
    /// * `Self` - A new AzureService instance
    pub fn new(
        client_id: &'a str,
        client_secret: &'a str,
        tenant_id: &'a str,
        callback_url: &'a str,
    ) -> Self {
        AzureService {
            client_id,
            client_secret,
            tenant_id,
            callback_url,
            login_hint: None,
            domain_hint: None,
        }
    }

    /// Create a new instance of AzureService with login hints
    ///
    /// # Arguments
    ///
    /// * `client_id` - The Azure application client ID
    /// * `client_secret` - The Azure application client secret
    /// * `tenant_id` - The Azure tenant ID
    /// * `callback_url` - The OAuth callback URL
    /// * `login_hint` - Optional email address to pre-fill the login form
    /// * `domain_hint` - Optional domain to pre-select in the login form
    ///
    /// # Returns
    ///
    /// * `Self` - A new AzureService instance
    pub fn with_hints(
        client_id: &'a str,
        client_secret: &'a str,
        tenant_id: &'a str,
        callback_url: &'a str,
        login_hint: Option<&'a str>,
        domain_hint: Option<&'a str>,
    ) -> Self {
        AzureService {
            client_id,
            client_secret,
            tenant_id,
            callback_url,
            login_hint,
            domain_hint,
        }
    }

    /// Authenticate with Azure and get an access token
    ///
    /// This method will:
    /// 1. Try to use a cached token if it's still valid
    /// 2. Try to refresh the token if it's expired but we have a refresh token
    /// 3. Start a new authentication flow if needed or if the refresh fails
    ///
    /// # Returns
    ///
    /// * `Result<String, KindleError>` - The access token or an error
    pub async fn authenticate(&self) -> Result<String, KindleError> {
        info!("Authenticating with Azure...");

        let auth_file_path = dirs::home_dir()
            .ok_or_else(|| KindleError::new("Could not determine the user home directory"))?
            .join(".kindle_sender/auth.json");

        // Check if the auth file exists and read the token
        if let Ok(token_response) = Self::read_token_from_file(&auth_file_path) {
            if token_response.is_token_valid() {
                Self::inspect_token(&token_response)?;
                return Ok(token_response.access_token);
            } else if let Some(refresh_token) = &token_response.refresh_token {
                match self.refresh_access_token(refresh_token).await {
                    Ok(mut new_token_response) => {
                        new_token_response.expires_at =
                            Some(Utc::now().timestamp() + new_token_response.expires_in as i64);
                        Self::inspect_token(&new_token_response)?;
                        Self::write_token_to_file(&auth_file_path, &new_token_response)?;
                        return Ok(new_token_response.access_token);
                    }
                    Err(e) => {
                        warn!(
                            "Failed to refresh access token: {}. Falling back to interactive authentication.",
                            e
                        );
                    }
                }
            }
        }

        // Generate a random state to protect the callback against CSRF
        let state = Self::generate_state();
        let auth_url = self.build_auth_url(&state)?;

        info!(
            "Please open the following URL in your browser:\n{}",
            auth_url
        );

        // Channel to receive the auth code
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));

        // Warp filter to handle the redirect
        let expected_state = state.clone();
        let callback_route = warp::path("callback")
            .and(warp::query::<HashMap<String, String>>())
            .map(move |query: HashMap<String, String>| {
                let result = if let Some(error) = query.get("error") {
                    let description = query
                        .get("error_description")
                        .map(String::as_str)
                        .unwrap_or("no description provided");
                    Err(KindleError::new(format!(
                        "Authorization failed: {} ({})",
                        error, description
                    )))
                } else if query.get("state").map(String::as_str) != Some(expected_state.as_str())
                {
                    Err(KindleError::new(
                        "State mismatch in OAuth callback: the response does not match the request (possible CSRF attempt)",
                    ))
                } else if let Some(code) = query.get("code") {
                    Ok(code.clone())
                } else {
                    Err(KindleError::new(
                        "Missing authorization code in OAuth callback",
                    ))
                };
                if let Some(tx) = tx.lock().unwrap().take() {
                    tx.send(result).ok();
                }
                warp::reply::html("You can close this tab and return to the CLI.")
            });

        // Start the warp server
        tokio::spawn(warp::serve(callback_route).run(([127, 0, 0, 1], 8080)));

        // Wait for the auth code
        let auth_code = rx
            .await
            .map_err(|_| KindleError::new("Failed to receive auth code"))??;

        // Exchange the auth code for a token
        let mut token_response = self
            .exchange_code_for_token(auth_code, self.callback_url)
            .await?;

        // Calculate the expiration time
        token_response.expires_at = Some(Utc::now().timestamp() + token_response.expires_in as i64);

        Self::inspect_token(&token_response)?;

        // Store the token response
        Self::write_token_to_file(&auth_file_path, &token_response)?;

        Ok(token_response.access_token)
    }

    /// Build the OAuth authorization URL with properly encoded query parameters
    ///
    /// # Arguments
    ///
    /// * `state` - Random state value to validate the callback against
    ///
    /// # Returns
    ///
    /// * `Result<url::Url, KindleError>` - The authorization URL or an error
    fn build_auth_url(&self, state: &str) -> Result<url::Url, KindleError> {
        let mut url = url::Url::parse(&format!(
            "https://login.microsoftonline.com/{}/oauth2/v2.0/authorize",
            self.tenant_id
        ))
        .map_err(|e| KindleError::with_source("Failed to build the authorization URL", e))?;

        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("client_id", self.client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", self.callback_url)
            .append_pair("response_mode", "query")
            .append_pair("scope", "offline_access Mail.Send")
            .append_pair("state", state);
        if let Some(hint) = self.login_hint {
            pairs.append_pair("login_hint", hint);
        }
        if let Some(domain) = self.domain_hint {
            pairs.append_pair("domain_hint", domain);
        }
        drop(pairs);

        Ok(url)
    }

    /// Generate a cryptographically secure random state for the OAuth flow
    fn generate_state() -> String {
        let mut bytes = [0u8; 32];
        rand::fill(&mut bytes);
        general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// Exchange an authorization code for an access token
    ///
    /// # Arguments
    ///
    /// * `auth_code` - Authorization code received from the OAuth redirect
    /// * `redirect_uri` - The redirect URI used in the initial authorization request
    ///
    /// # Returns
    ///
    /// * `Result<TokenResponse, KindleError>` - Token response or an error
    async fn exchange_code_for_token(
        &self,
        auth_code: String,
        redirect_uri: &str,
    ) -> Result<TokenResponse, KindleError> {
        let client = Client::new();
        let params = [
            ("client_id", self.client_id),
            ("scope", "Mail.Send"),
            ("code", auth_code.as_str()),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
            ("client_secret", self.client_secret),
        ];

        let response = client
            .post(format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                self.tenant_id
            ))
            .form(&params)
            .send()
            .await
            .map_err(|e| {
                KindleError::with_source("Failed to contact the Microsoft token endpoint", e)
            })?;

        Self::decode_token_response(response).await
    }

    /// Refresh an access token using a refresh token
    ///
    /// # Arguments
    ///
    /// * `refresh_token` - The refresh token to use
    ///
    /// # Returns
    ///
    /// * `Result<TokenResponse, KindleError>` - New token response or an error
    async fn refresh_access_token(
        &self,
        refresh_token: &str,
    ) -> Result<TokenResponse, KindleError> {
        let client = Client::new();
        let params = [
            ("client_id", self.client_id),
            ("scope", "Mail.Send offline_access"),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
            ("client_secret", self.client_secret),
        ];

        let response = client
            .post(format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                self.tenant_id
            ))
            .form(&params)
            .send()
            .await
            .map_err(|e| {
                KindleError::with_source("Failed to contact the Microsoft token endpoint", e)
            })?;

        Self::decode_token_response(response).await
    }

    /// Decode a token endpoint response, surfacing Azure error details on failure
    async fn decode_token_response(
        response: reqwest::Response,
    ) -> Result<TokenResponse, KindleError> {
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(KindleError::new(format!(
                "Microsoft token endpoint returned {}: {}",
                status, body
            )));
        }
        response.json::<TokenResponse>().await.map_err(|e| {
            KindleError::with_source("Failed to decode the token endpoint response", e)
        })
    }

    /// Decode the payload of a JWT (no signature verification, display only)
    fn decode_jwt_payload(token: &str) -> Result<serde_json::Value, KindleError> {
        let payload = token
            .split('.')
            .nth(1)
            .ok_or_else(|| KindleError::new("Invalid JWT: no payload segment"))?;
        let bytes = general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|e| KindleError::with_source("Failed to decode JWT payload", e))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| KindleError::with_source("Failed to parse JWT payload", e))?;
        Ok(value)
    }

    /// Log the identity (upn / preferred_username) and scopes carried by the
    /// access token, and fail early if the Mail.Send scope is missing.
    ///
    /// Microsoft Graph access tokens are not always decodable JWTs: tokens for
    /// Microsoft services can use a special format, and may be encrypted for
    /// consumer (Microsoft account) users. An opaque token is therefore
    /// accepted with a warning instead of failing: Graph enforces permissions
    /// server-side, and a missing scope will surface as an error on send.
    fn inspect_token(token_response: &TokenResponse) -> Result<(), KindleError> {
        let claims = match Self::decode_jwt_payload(&token_response.access_token) {
            Ok(claims) => claims,
            Err(e) => {
                warn!(
                    "Access token is not a decodable JWT: {}. Skipping local scope \
                     verification; Microsoft Graph enforces permissions server-side.",
                    e
                );
                return Ok(());
            }
        };

        let identity = claims
            .get("upn")
            .or_else(|| claims.get("preferred_username"))
            .and_then(|v| v.as_str())
            .unwrap_or("<unknown>");
        let scp = claims.get("scp").and_then(|v| v.as_str()).unwrap_or("");

        info!("Token identity: {} | scopes: {}", identity, scp);

        if !scp.split_whitespace().any(|s| s == "Mail.Send") {
            return Err(KindleError::new(format!(
                "Access token is missing the Mail.Send scope (scp: '{}'). \
                 Delete ~/.kindle_sender/auth.json and re-authenticate.",
                scp
            )));
        }
        Ok(())
    }

    /// Read a token from a file
    ///
    /// # Arguments
    ///
    /// * `file_path` - Path to the file containing the token
    ///
    /// # Returns
    ///
    /// * `Result<TokenResponse, KindleError>` - Token response or an error
    fn read_token_from_file(file_path: &PathBuf) -> Result<TokenResponse, KindleError> {
        if file_path.exists() {
            let mut file = File::open(file_path).map_err(|e| {
                KindleError::with_source(
                    format!("Failed to open token file {}", file_path.display()),
                    e,
                )
            })?;
            let mut contents = String::new();
            file.read_to_string(&mut contents).map_err(|e| {
                KindleError::with_source(
                    format!("Failed to read token file {}", file_path.display()),
                    e,
                )
            })?;
            let token_response: TokenResponse = serde_json::from_str(&contents).map_err(|e| {
                KindleError::with_source(
                    format!("Failed to parse token file {}", file_path.display()),
                    e,
                )
            })?;
            Ok(token_response)
        } else {
            Err(KindleError::new("Token file not found"))
        }
    }

    /// Write a token to a file
    ///
    /// The file is created with owner-only permissions (0600 on Unix) because
    /// it contains sensitive OAuth tokens.
    ///
    /// # Arguments
    ///
    /// * `file_path` - Path to write the token to
    /// * `token_response` - Token response to write
    ///
    /// # Returns
    ///
    /// * `Result<(), KindleError>` - Success or an error
    fn write_token_to_file(
        file_path: &PathBuf,
        token_response: &TokenResponse,
    ) -> Result<(), KindleError> {
        if let Some(parent_dir) = file_path.parent() {
            fs::create_dir_all(parent_dir).map_err(|e| {
                KindleError::with_source(
                    format!("Failed to create directory {}", parent_dir.display()),
                    e,
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(parent_dir, fs::Permissions::from_mode(0o700)).map_err(
                    |e| {
                        KindleError::with_source(
                            format!(
                                "Failed to restrict permissions on directory {}",
                                parent_dir.display()
                            ),
                            e,
                        )
                    },
                )?;
            }
        }

        let json = serde_json::to_string(token_response)
            .map_err(|e| KindleError::with_source("Failed to serialize token response", e))?;

        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(file_path).map_err(|e| {
            KindleError::with_source(
                format!("Failed to open token file {}", file_path.display()),
                e,
            )
        })?;
        file.write_all(json.as_bytes()).map_err(|e| {
            KindleError::with_source(
                format!("Failed to write token file {}", file_path.display()),
                e,
            )
        })?;

        // Also restrict permissions when the file already existed
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(file_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
                KindleError::with_source(
                    format!(
                        "Failed to restrict permissions on token file {}",
                        file_path.display()
                    ),
                    e,
                )
            })?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service_with_hints() -> AzureService<'static> {
        AzureService::with_hints(
            "client-id",
            "client-secret",
            "common",
            "http://localhost:8080/callback",
            Some("user+test@example.com"),
            Some("example.com"),
        )
    }

    #[test]
    fn generated_state_is_url_safe_and_unique() {
        let a = AzureService::generate_state();
        let b = AzureService::generate_state();
        assert_eq!(a.len(), 43);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );
        assert_ne!(a, b);
    }

    #[test]
    fn auth_url_encodes_query_parameters() {
        let url = service_with_hints().build_auth_url("test-state").unwrap();
        let pairs: HashMap<String, String> = url.query_pairs().into_owned().collect();

        assert_eq!(url.path(), "/common/oauth2/v2.0/authorize");
        assert_eq!(pairs.get("client_id").unwrap(), "client-id");
        assert_eq!(pairs.get("response_type").unwrap(), "code");
        assert_eq!(
            pairs.get("redirect_uri").unwrap(),
            "http://localhost:8080/callback"
        );
        assert_eq!(pairs.get("response_mode").unwrap(), "query");
        assert_eq!(pairs.get("scope").unwrap(), "offline_access Mail.Send");
        assert_eq!(pairs.get("state").unwrap(), "test-state");
        assert_eq!(pairs.get("login_hint").unwrap(), "user+test@example.com");
        assert_eq!(pairs.get("domain_hint").unwrap(), "example.com");
    }

    #[test]
    fn auth_url_omits_missing_hints() {
        let service = AzureService::new(
            "client-id",
            "client-secret",
            "common",
            "http://localhost:8080/callback",
        );
        let url = service.build_auth_url("test-state").unwrap();
        let pairs: HashMap<String, String> = url.query_pairs().into_owned().collect();

        assert!(!pairs.contains_key("login_hint"));
        assert!(!pairs.contains_key("domain_hint"));
        assert_eq!(pairs.get("state").unwrap(), "test-state");
    }

    fn token_response_with_access_token(access_token: String) -> TokenResponse {
        TokenResponse {
            access_token,
            refresh_token: None,
            id_token: None,
            expires_in: 3600,
            token_type: "Bearer".to_string(),
            expires_at: None,
        }
    }

    fn fake_jwt(payload: &str) -> String {
        let encoded = general_purpose::URL_SAFE_NO_PAD.encode(payload);
        format!("e30.{}.signature", encoded)
    }

    #[test]
    fn inspect_token_accepts_opaque_token() {
        let token = token_response_with_access_token("opaque-token-without-dots".to_string());
        assert!(AzureService::inspect_token(&token).is_ok());
    }

    #[test]
    fn inspect_token_accepts_undecodable_token() {
        let token = token_response_with_access_token("header.!!!invalid-base64!!!.sig".to_string());
        assert!(AzureService::inspect_token(&token).is_ok());
    }

    #[test]
    fn inspect_token_accepts_jwt_with_mail_send_scope() {
        let token = token_response_with_access_token(fake_jwt(
            r#"{"upn":"user@example.com","scp":"Mail.Send User.Read"}"#,
        ));
        assert!(AzureService::inspect_token(&token).is_ok());
    }

    #[test]
    fn inspect_token_rejects_jwt_without_mail_send_scope() {
        let token = token_response_with_access_token(fake_jwt(
            r#"{"upn":"user@example.com","scp":"User.Read"}"#,
        ));
        let err = AzureService::inspect_token(&token).unwrap_err();
        assert!(err.message.contains("Mail.Send"));
    }
}
