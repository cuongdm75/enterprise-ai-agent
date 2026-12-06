use std::collections::HashMap;

use agent_types::{McpAuthKind, McpServerConfig, OAuthConfig};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{McpError, Result};

/// Resolves secret values (API keys, Bearer tokens, OAuth tokens) by key name.
pub trait SecretResolver: Send + Sync {
    fn resolve(&self, secret_key: &str) -> Option<String>;
}

#[derive(Debug, Default)]
pub struct NoopSecretResolver;

impl SecretResolver for NoopSecretResolver {
    fn resolve(&self, _secret_key: &str) -> Option<String> {
        None
    }
}

#[derive(Debug, Default)]
pub struct MemorySecretResolver {
    secrets: std::sync::RwLock<HashMap<String, String>>,
}

impl MemorySecretResolver {
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            secrets: std::sync::RwLock::new(entries.into_iter().collect()),
        }
    }

    pub fn set(&self, key: impl Into<String>, value: impl Into<String>) {
        self.secrets
            .write()
            .expect("memory secret lock poisoned")
            .insert(key.into(), value.into());
    }
}

impl SecretResolver for MemorySecretResolver {
    fn resolve(&self, secret_key: &str) -> Option<String> {
        self.secrets
            .read()
            .expect("memory secret lock poisoned")
            .get(secret_key)
            .cloned()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PkceChallenge {
    pub code_verifier: String,
    pub code_challenge: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
}

pub fn generate_pkce() -> PkceChallenge {
    let raw_verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let code_verifier = URL_SAFE_NO_PAD.encode(raw_verifier.as_bytes());
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    let state = Uuid::new_v4().simple().to_string();
    PkceChallenge {
        code_verifier,
        code_challenge,
        state,
    }
}

pub fn build_authorize_url(oauth: &OAuthConfig, pkce: &PkceChallenge) -> Result<String> {
    let mut parsed = url::Url::parse(&oauth.auth_url)
        .map_err(|e| McpError::Auth(format!("invalid auth_url: {e}")))?;
    let redirect = oauth
        .redirect_uri
        .as_deref()
        .unwrap_or("http://127.0.0.1:43821/oauth/callback");
    {
        let mut qp = parsed.query_pairs_mut();
        qp.append_pair("response_type", "code");
        qp.append_pair("client_id", &oauth.client_id);
        qp.append_pair("redirect_uri", redirect);
        qp.append_pair("code_challenge", &pkce.code_challenge);
        qp.append_pair("code_challenge_method", "S256");
        qp.append_pair("state", &pkce.state);
        if !oauth.scopes.is_empty() {
            qp.append_pair("scope", &oauth.scopes.join(" "));
        }
    }
    Ok(parsed.to_string())
}

pub async fn exchange_oauth_code(
    client: &reqwest::Client,
    oauth: &OAuthConfig,
    code: &str,
    code_verifier: &str,
) -> Result<OAuthTokenResponse> {
    let redirect = oauth
        .redirect_uri
        .as_deref()
        .unwrap_or("http://127.0.0.1:43821/oauth/callback");
    let resp = client
        .post(&oauth.token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", oauth.client_id.as_str()),
            ("code", code),
            ("redirect_uri", redirect),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .map_err(|e| McpError::Auth(format!("token exchange request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(McpError::Auth(format!(
            "OAuth token exchange failed ({status}): {body}"
        )));
    }
    resp.json::<OAuthTokenResponse>()
        .await
        .map_err(|e| McpError::Auth(format!("invalid OAuth token response: {e}")))
}

pub async fn refresh_oauth_token(
    client: &reqwest::Client,
    oauth: &OAuthConfig,
    refresh_token: &str,
) -> Result<OAuthTokenResponse> {
    let resp = client
        .post(&oauth.token_url)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", oauth.client_id.as_str()),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|e| McpError::Auth(format!("token refresh request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(McpError::Auth(format!(
            "OAuth token refresh failed ({status}): {body}"
        )));
    }
    resp.json::<OAuthTokenResponse>()
        .await
        .map_err(|e| McpError::Auth(format!("invalid OAuth refresh response: {e}")))
}

pub fn apply_auth_headers(
    req: reqwest::RequestBuilder,
    cfg: &McpServerConfig,
    resolver: &dyn SecretResolver,
) -> reqwest::RequestBuilder {
    let Some(secret_key) = cfg.secret_key.as_deref().filter(|s| !s.trim().is_empty()) else {
        return req;
    };
    let Some(secret) = resolver.resolve(secret_key) else {
        return req;
    };
    match cfg.auth_kind {
        McpAuthKind::None => req,
        McpAuthKind::Bearer | McpAuthKind::OAuth2Pkce => req.bearer_auth(secret),
        McpAuthKind::ApiKey => {
            let header = cfg
                .auth_header
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("X-API-Key");
            req.header(header, secret)
        }
    }
}
