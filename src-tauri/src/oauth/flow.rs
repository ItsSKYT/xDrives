use std::collections::HashMap;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use serde::Deserialize;

use crate::error::{AppError, Result};
use crate::models::{Protocol, SecretBundle};
use crate::oauth::loopback::LoopbackServer;
use crate::oauth::pkce::generate_pkce;

#[derive(Debug, Clone)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub auth_url: String,
    pub token_url: String,
    pub scopes: Vec<String>,
    pub extra_auth: Vec<(String, String)>,
}

pub fn provider_config(protocol: Protocol, extra: &crate::models::ConnectionExtra) -> Result<OAuthClientConfig> {
    let client_id = extra
        .oauth_client_id
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Oauth("OAuth client ID is required".into()))?;
    match protocol {
        Protocol::GoogleDrive => Ok(OAuthClientConfig {
            client_id,
            client_secret: extra.oauth_client_secret.clone(),
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            scopes: vec![
                "https://www.googleapis.com/auth/drive".into(),
                "https://www.googleapis.com/auth/userinfo.email".into(),
            ],
            extra_auth: vec![
                ("access_type".into(), "offline".into()),
                ("prompt".into(), "consent".into()),
            ],
        }),
        Protocol::OneDrive => {
            let tenant = extra
                .oauth_tenant
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "common".into());
            Ok(OAuthClientConfig {
                client_id,
                client_secret: extra.oauth_client_secret.clone(),
                auth_url: format!(
                    "https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"
                ),
                token_url: format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
                scopes: vec![
                    "offline_access".into(),
                    "Files.ReadWrite.All".into(),
                    "User.Read".into(),
                ],
                extra_auth: vec![],
            })
        }
        Protocol::Dropbox => Ok(OAuthClientConfig {
            client_id,
            client_secret: extra.oauth_client_secret.clone(),
            auth_url: "https://www.dropbox.com/oauth2/authorize".into(),
            token_url: "https://api.dropboxapi.com/oauth2/token".into(),
            scopes: vec![
                "files.metadata.write".into(),
                "files.content.write".into(),
                "files.content.read".into(),
                "account_info.read".into(),
            ],
            extra_auth: vec![("token_access_type".into(), "offline".into())],
        }),
        _ => Err(AppError::Unsupported(format!(
            "oauth not used for {:?}",
            protocol
        ))),
    }
}

pub async fn authorize(
    protocol: Protocol,
    extra: &crate::models::ConnectionExtra,
) -> Result<SecretBundle> {
    let cfg = provider_config(protocol, extra)?;
    let pkce = generate_pkce();
    let server = LoopbackServer::bind().await?;
    let mut url = url::Url::parse(&cfg.auth_url)?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", &cfg.client_id);
        q.append_pair("redirect_uri", &server.redirect_uri);
        q.append_pair("scope", &cfg.scopes.join(" "));
        q.append_pair("state", &pkce.state);
        q.append_pair("code_challenge", &pkce.challenge);
        q.append_pair("code_challenge_method", "S256");
        for (k, v) in &cfg.extra_auth {
            q.append_pair(k, v);
        }
    }
    open::that(url.as_str()).map_err(|e| AppError::Oauth(e.to_string()))?;
    let params = server.wait(Duration::from_secs(180)).await?;
    if let Some(err) = params.get("error") {
        let desc = params
            .get("error_description")
            .cloned()
            .unwrap_or_default();
        return Err(AppError::Oauth(format!("{err} {desc}")));
    }
    let state = params
        .get("state")
        .ok_or_else(|| AppError::Oauth("missing state".into()))?;
    if state != &pkce.state {
        return Err(AppError::Oauth("state mismatch".into()));
    }
    let code = params
        .get("code")
        .ok_or_else(|| AppError::Oauth("missing code".into()))?;
    exchange_code(&cfg, &server_redirect_from_params(&params), code, &pkce.verifier).await
}

fn server_redirect_from_params(_params: &HashMap<String, String>) -> String {
    String::new()
}

pub async fn exchange_code(
    cfg: &OAuthClientConfig,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> Result<SecretBundle> {
    let client = reqwest::Client::new();
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", cfg.client_id.as_str()),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
    ];
    if let Some(secret) = cfg.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let resp = client
        .post(&cfg.token_url)
        .form(&form)
        .send()
        .await?
        .error_for_status()?;
    parse_token_response(resp.json().await?).await
}

pub async fn refresh_tokens(
    protocol: Protocol,
    extra: &crate::models::ConnectionExtra,
    secrets: &SecretBundle,
) -> Result<SecretBundle> {
    let refresh = secrets
        .refresh_token
        .clone()
        .ok_or_else(|| AppError::Auth("missing refresh token".into()))?;
    let cfg = provider_config(protocol, extra)?;
    let client = reqwest::Client::new();
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.as_str()),
        ("client_id", cfg.client_id.as_str()),
    ];
    if let Some(secret) = cfg.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let resp = client
        .post(&cfg.token_url)
        .form(&form)
        .send()
        .await?
        .error_for_status()?;
    let mut bundle = parse_token_response(resp.json().await?).await?;
    if bundle.refresh_token.is_none() {
        bundle.refresh_token = Some(refresh);
    }
    Ok(bundle)
}

pub async fn ensure_fresh(
    protocol: Protocol,
    extra: &crate::models::ConnectionExtra,
    secrets: &SecretBundle,
) -> Result<SecretBundle> {
    let needs = match secrets.token_expires_at {
        Some(exp) => Utc::now() + ChronoDuration::seconds(90) >= exp,
        None => secrets.access_token.is_none(),
    };
    if needs && secrets.refresh_token.is_some() {
        refresh_tokens(protocol, extra, secrets).await
    } else {
        Ok(secrets.clone())
    }
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    token_type: Option<String>,
}

async fn parse_token_response(resp: TokenResponse) -> Result<SecretBundle> {
    let _ = resp.token_type;
    let expires = resp
        .expires_in
        .map(|s| Utc::now() + ChronoDuration::seconds(s));
    Ok(SecretBundle {
        access_token: Some(resp.access_token),
        refresh_token: resp.refresh_token,
        token_expires_at: expires,
        password: None,
        private_key: None,
        passphrase: None,
        secret_key: None,
        session_token: None,
    })
}

pub async fn authorize_with_redirect(
    protocol: Protocol,
    extra: &crate::models::ConnectionExtra,
) -> Result<SecretBundle> {
    let cfg = provider_config(protocol, extra)?;
    let pkce = generate_pkce();
    let server = LoopbackServer::bind().await?;
    let redirect = server.redirect_uri.clone();
    let mut url = url::Url::parse(&cfg.auth_url)?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", &cfg.client_id);
        q.append_pair("redirect_uri", &redirect);
        q.append_pair("scope", &cfg.scopes.join(" "));
        q.append_pair("state", &pkce.state);
        q.append_pair("code_challenge", &pkce.challenge);
        q.append_pair("code_challenge_method", "S256");
        for (k, v) in &cfg.extra_auth {
            q.append_pair(k, v);
        }
    }
    open::that(url.as_str()).map_err(|e| AppError::Oauth(e.to_string()))?;
    let params = server.wait(Duration::from_secs(180)).await?;
    if let Some(err) = params.get("error") {
        return Err(AppError::Oauth(err.clone()));
    }
    if params.get("state").map(String::as_str) != Some(pkce.state.as_str()) {
        return Err(AppError::Oauth("state mismatch".into()));
    }
    let code = params
        .get("code")
        .ok_or_else(|| AppError::Oauth("missing code".into()))?;
    exchange_code(&cfg, &redirect, code, &pkce.verifier).await
}
