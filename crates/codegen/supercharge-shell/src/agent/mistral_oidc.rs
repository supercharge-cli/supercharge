//! Mistral CLI OIDC sign-in: authorization-code + PKCE against the issuer, with
//! refresh-token rotation and a keyring-backed session.
//!
//! This is the second Mistral credential shape. [`super::mistral_browser_sign_in`]
//! ends in a long-lived API key; this one ends in a short-lived access token plus
//! a refresh token, so every model request resolves a fresh ID token and sends the
//! tenant headers the platform gateway requires.
//!
//! Ported from Mistral Vibe's `vibe/setup/auth/_oidc_*`. That implementation gates
//! on `VIBE_CLI_OIDC_ENABLED`; here the same gate exists but defaults to on,
//! because choosing this provider is itself the opt-in.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Dedicated CLI registration (Vibe's `_CLI_REGISTRATIONS[issuer]`).
pub const ISSUER: &str = "https://auth.mistral.ai";
pub const CLIENT_ID: &str = "829da7e7-628f-4795-829a-8cca609c76d4";
pub const AUDIENCE: &str = "https://api.mistral.ai";
/// Web origins that also accept an ID token minted for [`AUDIENCE`].
pub const WEB_ORIGINS: &[&str] = &["https://chat.mistral.ai", "https://console.mistral.ai"];
pub const CALLBACK_PORT: u16 = 8766;
pub const CALLBACK_PATH: &str = "/callback";
const SCOPE: &str = "openid offline_access email profile";
/// Refresh this far ahead of expiry so a request never races the deadline.
const REFRESH_SKEW_SECS: u64 = 30;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

const KEYRING_SERVICE: &str = "ai.supercharge.mistral.oidc";
const KEYRING_ENTRY: &str = "cli-oidc:v1:tokens";

/// The literal value stored as the provider's `api_key`. [`MistralOidcCredentialSource`]
/// swaps it for a live ID token at request time, the way Vibe's `vibe-cli-oidc` marker works.
pub const API_KEY_MARKER: &str = "supercharge-cli-oidc";
/// Setup provider id for this credential shape. Distinct from `mistral-auth`.
pub const PROVIDER_ID: &str = "mistral-oidc";

#[derive(Debug)]
pub struct OidcError {
    message: String,
}

impl OidcError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for OidcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OidcError {}

type Result<T> = std::result::Result<T, OidcError>;

/// One tenant the identity acts in, discovered once and kept with the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tenant {
    pub organization_id: String,
    pub workspace_id: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub issuer: String,
    pub client_id: String,
    pub audience: String,
    pub subject: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub id_token: String,
    /// Unix seconds.
    pub expires_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token_expires_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Tenant>,
    /// Unique per sign-in, carried across refreshes of that sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("issuer", &self.issuer)
            .field("subject", &self.subject)
            .field("expires_at", &self.expires_at)
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

impl Tokens {
    fn matches_config(&self, config: &OidcConfig) -> bool {
        (self.issuer.as_str(), self.client_id.as_str(), self.audience.as_str())
            == (
                config.issuer.as_str(),
                config.client_id.as_str(),
                config.audience.as_str(),
            )
    }
}

#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub audience: String,
    pub redirect_uri: String,
    pub scope: String,
}

impl OidcConfig {
    /// The built-in registration. `SUPERCHARGE_MISTRAL_OIDC_ISSUER` and friends
    /// override it for self-hosted or test issuers.
    pub fn from_env() -> Result<Self> {
        let issuer = std::env::var("SUPERCHARGE_MISTRAL_OIDC_ISSUER")
            .unwrap_or_else(|_| ISSUER.to_owned());
        let client_id = std::env::var("SUPERCHARGE_MISTRAL_OIDC_CLIENT_ID")
            .unwrap_or_else(|_| CLIENT_ID.to_owned());
        let audience = std::env::var("SUPERCHARGE_MISTRAL_OIDC_AUDIENCE")
            .unwrap_or_else(|_| AUDIENCE.to_owned());
        if client_id.trim().is_empty() {
            return Err(OidcError::new("OIDC client id is not configured"));
        }
        validate_https(&issuer)?;
        validate_https(&audience)?;
        Ok(Self {
            issuer,
            client_id,
            audience,
            redirect_uri: format!("http://127.0.0.1:{CALLBACK_PORT}{CALLBACK_PATH}"),
            scope: SCOPE.to_owned(),
        })
    }

    fn token_endpoint(&self) -> String {
        format!("{}/oauth/token", self.issuer.trim_end_matches('/'))
    }

    fn revoke_endpoint(&self) -> String {
        format!("{}/oauth/revoke", self.issuer.trim_end_matches('/'))
    }
}

/// Reject cleartext issuer/audience URLs: both receive tokens.
fn validate_https(value: &str) -> Result<()> {
    let url = url::Url::parse(value)
        .map_err(|_| OidcError::new("OIDC URL is malformed"))?;
    if url.scheme() != "https" {
        return Err(OidcError::new("OIDC URLs must use HTTPS"));
    }
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() {
        return Err(OidcError::new("OIDC URLs must not carry credentials or a query"));
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    revocation_endpoint: Option<String>,
    #[serde(default = "default_algs")]
    id_token_signing_alg_values_supported: Vec<String>,
}

fn default_algs() -> Vec<String> {
    vec!["RS256".to_owned()]
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    token_type: Option<String>,
    expires_in: f64,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
}

fn http_client() -> Result<reqwest::Client> {
    supercharge_extra_ca::build_reqwest_client(|builder| {
        builder
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
    })
    .map_err(|e| OidcError::new(format!("Could not build the OIDC HTTP client: {e}")))
}

async fn discover(client: &reqwest::Client, config: &OidcConfig) -> Result<Discovery> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        config.issuer.trim_end_matches('/')
    );
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|_| OidcError::new("OIDC discovery request failed"))?
        ;
    if !response.status().is_success() {
        return Err(OidcError::new("OIDC discovery returned an error status"));
    }
    let doc: Discovery = response
        .json()
        .await
        .map_err(|_| OidcError::new("OIDC discovery response is malformed"))?;
    if doc.issuer != config.issuer {
        return Err(OidcError::new("OIDC discovery issuer mismatch"));
    }
    for endpoint in [
        Some(&doc.authorization_endpoint),
        Some(&doc.token_endpoint),
        Some(&doc.jwks_uri),
        doc.userinfo_endpoint.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_https(endpoint)?;
    }
    Ok(doc)
}

fn pkce_pair() -> Result<(String, String)> {
    let verifier = crate::agent::os_random::secure_token_b64url::<64>()
        .map_err(|_| OidcError::new("Could not generate sign-in secrets"))?;
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

fn random_token<const N: usize>() -> Result<String> {
    crate::agent::os_random::secure_token_b64url::<N>()
        .map_err(|_| OidcError::new("Could not generate sign-in secrets"))
}

/// Build the authorization URL for a code+PKCE browser sign-in.
pub fn authorize_url(config: &OidcConfig, discovery: &Discovery) -> Result<(String, LoginState)> {
    let (verifier, challenge) = pkce_pair()?;
    let state = random_token::<32>()?;
    let nonce = random_token::<32>()?;
    let mut url = url::Url::parse(&discovery.authorization_endpoint)
        .map_err(|_| OidcError::new("OIDC authorization endpoint is malformed"))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", &config.redirect_uri)
        .append_pair("scope", &config.scope)
        .append_pair("state", &state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    if !config.audience.is_empty() {
        url.query_pairs_mut()
            .append_pair("audience", &config.audience);
    }
    Ok((
        url.into(),
        LoginState {
            verifier,
            state,
            nonce,
        },
    ))
}

#[derive(Clone)]
pub struct LoginState {
    verifier: String,
    state: String,
    nonce: String,
}

impl std::fmt::Debug for LoginState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginState").finish_non_exhaustive()
    }
}

/// Exchange an authorization code for the first token bundle and persist it.
pub async fn complete_login(
    config: &OidcConfig,
    discovery: &Discovery,
    login: &LoginState,
    code: &str,
) -> Result<Tokens> {
    let client = http_client()?;
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", config.client_id.as_str()),
        ("code", code),
        ("redirect_uri", config.redirect_uri.as_str()),
        ("code_verifier", login.verifier.as_str()),
    ];
    let response = client
        .post(&discovery.token_endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|_| OidcError::new("OIDC token request failed"))?;
    if !response.status().is_success() {
        return Err(OidcError::new("OIDC sign-in was rejected by the issuer"));
    }
    let raw: TokenResponse = response
        .json()
        .await
        .map_err(|_| OidcError::new("OIDC token response is malformed"))?;
    let tokens = validate_tokens(&client, config, discovery, raw, Some(&login.nonce), None).await?;
    store::save(&tokens)?;
    Ok(tokens)
}

/// Validate an ID token and assemble a bundle. `previous` carries the subject,
/// session id and refresh token across a refresh.
async fn validate_tokens(
    client: &reqwest::Client,
    config: &OidcConfig,
    discovery: &Discovery,
    raw: TokenResponse,
    nonce: Option<&str>,
    previous: Option<&Tokens>,
) -> Result<Tokens> {
    if raw
        .token_type
        .as_deref()
        .is_some_and(|t| !t.eq_ignore_ascii_case("bearer"))
    {
        return Err(OidcError::new("OIDC token response is not a bearer token"));
    }
    if raw.access_token.trim().is_empty() || !raw.expires_in.is_finite() || raw.expires_in <= 0.0 {
        return Err(OidcError::new("OIDC token response is invalid"));
    }
    let id_token = raw
        .id_token
        .clone()
        .or_else(|| previous.map(|p| p.id_token.clone()))
        .ok_or_else(|| OidcError::new("OIDC response did not include an ID token"))?;

    let mut subject = previous.map(|p| p.subject.clone()).unwrap_or_default();
    let mut id_token_expires_at = previous.and_then(|p| p.id_token_expires_at);
    if raw.id_token.is_some() {
        let (new_subject, exp) =
            verify_id_token(client, config, discovery, &id_token, nonce).await?;
        if let Some(previous) = previous
            && new_subject != previous.subject
        {
            return Err(OidcError::new("OIDC refresh changed the authenticated identity"));
        }
        subject = new_subject;
        id_token_expires_at = Some(exp);
    }
    if subject.is_empty() {
        return Err(OidcError::new("OIDC identity has no subject"));
    }

    let refresh_token = raw
        .refresh_token
        .or_else(|| previous.and_then(|p| p.refresh_token.clone()));
    let session_id = match previous.and_then(|p| p.session_id.clone()) {
        Some(id) => Some(id),
        None => Some(random_token::<16>()?),
    };
    Ok(Tokens {
        issuer: config.issuer.clone(),
        client_id: config.client_id.clone(),
        audience: config.audience.clone(),
        subject,
        access_token: raw.access_token,
        refresh_token,
        id_token,
        expires_at: now_secs() + raw.expires_in,
        id_token_expires_at,
        tenant: previous.and_then(|p| p.tenant.clone()),
        session_id,
    })
}

/// Validate the ID token's signature against the issuer's JWKS, plus issuer,
/// audience, nonce and expiry. Returns `(subject, exp)`.
async fn verify_id_token(
    client: &reqwest::Client,
    config: &OidcConfig,
    discovery: &Discovery,
    token: &str,
    nonce: Option<&str>,
) -> Result<(String, f64)> {
    jsonwebtoken::crypto::CryptoProvider::install_default(
        &jsonwebtoken::crypto::aws_lc::DEFAULT_PROVIDER,
    )
    .ok();
    let header = jsonwebtoken::decode_header(token)
        .map_err(|_| OidcError::new("OIDC ID token is malformed"))?;
    let kid = header
        .kid
        .ok_or_else(|| OidcError::new("OIDC ID token is missing its key id"))?;
    let allowed: Vec<jsonwebtoken::Algorithm> = discovery
        .id_token_signing_alg_values_supported
        .iter()
        .filter_map(|alg| match alg.as_str() {
            "RS256" => Some(jsonwebtoken::Algorithm::RS256),
            "RS384" => Some(jsonwebtoken::Algorithm::RS384),
            "RS512" => Some(jsonwebtoken::Algorithm::RS512),
            "ES256" => Some(jsonwebtoken::Algorithm::ES256),
            "ES384" => Some(jsonwebtoken::Algorithm::ES384),
            _ => None,
        })
        .collect();
    if allowed.is_empty() {
        return Err(OidcError::new("OIDC issuer has no supported signing algorithm"));
    }
    if !allowed.contains(&header.alg) {
        return Err(OidcError::new("OIDC ID token uses an unexpected algorithm"));
    }

    let jwks: jsonwebtoken::jwk::JwkSet = client
        .get(&discovery.jwks_uri)
        .send()
        .await
        .map_err(|_| OidcError::new("OIDC key set request failed"))?
        .json()
        .await
        .map_err(|_| OidcError::new("OIDC key set response is malformed"))?;
    let jwk = jwks
        .find(&kid)
        .ok_or_else(|| OidcError::new("OIDC key set does not contain the signing key"))?;
    let key = jsonwebtoken::DecodingKey::from_jwk(jwk)
        .map_err(|_| OidcError::new("OIDC signing key is unusable"))?;

    let mut validation = jsonwebtoken::Validation::new(header.alg);
    validation.set_issuer(&[config.issuer.as_str()]);
    validation.set_audience(&[config.client_id.as_str()]);
    validation.validate_exp = true;
    validation.validate_aud = true;
    validation.leeway = 30;
    validation.required_spec_claims = ["sub", "iss", "aud", "exp"]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();

    #[derive(Deserialize)]
    struct Claims {
        sub: String,
        exp: f64,
        #[serde(default)]
        nonce: Option<String>,
    }
    let decoded = jsonwebtoken::decode::<Claims>(token, &key, &validation)
        .map_err(|_| OidcError::new("OIDC ID token failed validation"))?;
    if let Some(expected) = nonce {
        if decoded.claims.nonce.as_deref() != Some(expected) {
            return Err(OidcError::new("OIDC ID token nonce mismatch"));
        }
    }
    if decoded.claims.sub.trim().is_empty() {
        return Err(OidcError::new("OIDC identity has no subject"));
    }
    Ok((decoded.claims.sub, decoded.claims.exp))
}

mod store {
    use super::*;

    fn entry() -> Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ENTRY)
            .map_err(|_| OidcError::new("OIDC credential store is unavailable"))
    }

    /// The stored session, or `None` when there is none or it is unreadable.
    pub(super) fn load() -> Option<Tokens> {
        let raw = entry().ok()?.get_password().ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub(super) fn save(tokens: &Tokens) -> Result<()> {
        let raw = serde_json::to_string(tokens)
            .map_err(|_| OidcError::new("OIDC credentials could not be serialized"))?;
        entry()?
            .set_password(&raw)
            .map_err(|_| OidcError::new("OIDC credentials could not be saved to the keyring"))
    }

    pub(super) fn clear() -> Result<()> {
        match entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(OidcError::new(
                "OIDC credentials could not be removed from the keyring",
            )),
        }
    }

    /// Replace the stored session only if it still holds `expected`.
    ///
    /// Another process may refresh in between; committing unconditionally would
    /// restore credentials that a concurrent sign-out already dropped.
    pub(super) fn save_if_current(next: &Tokens, expected_session: Option<&str>) -> Result<bool> {
        let current = load();
        let same = match (&current, expected_session) {
            (Some(cur), Some(id)) => cur.session_id.as_deref() == Some(id),
            (None, None) => true,
            _ => false,
        };
        if !same {
            return Ok(false);
        }
        save(next)?;
        Ok(true)
    }
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn fresh(expires_at: f64) -> bool {
    expires_at.is_finite() && expires_at > now_secs() + REFRESH_SKEW_SECS as f64
}

/// The stored session's ID token, refreshed first when it is near expiry.
///
/// This is the hot path: every model request calls it. The refresh is serialized
/// by [`REFRESH_LOCK`] so concurrent requests rotate the refresh token once.
pub async fn id_token() -> Result<String> {
    let config = OidcConfig::from_env()?;
    let tokens = store::load()
        .ok_or_else(|| OidcError::new("OIDC re-login required: no stored credentials"))?;
    if !tokens.matches_config(&config) {
        return Err(OidcError::new(
            "OIDC re-login required: credential configuration changed",
        ));
    }
    let current = tokens.id_token_expires_at.unwrap_or(tokens.expires_at);
    if fresh(current) {
        return Ok(tokens.id_token);
    }

    let _guard = REFRESH_LOCK.lock().await;
    // Another request may have refreshed while this one waited for the lock.
    let tokens = store::load().unwrap_or(tokens);
    let current = tokens.id_token_expires_at.unwrap_or(tokens.expires_at);
    if fresh(current) {
        return Ok(tokens.id_token);
    }
    let refreshed = refresh(&config, &tokens).await?;
    Ok(refreshed.id_token)
}

static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn refresh(config: &OidcConfig, tokens: &Tokens) -> Result<Tokens> {
    let refresh_token = tokens.refresh_token.as_deref().ok_or_else(|| {
        OidcError::new("OIDC re-login required: the session has no refresh token")
    })?;
    let client = http_client()?;
    let discovery = discover(&client, config).await?;
    let response = client
        .post(&discovery.token_endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", config.client_id.as_str()),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|_| OidcError::new("OIDC refresh request failed"))?;
    if response.status() == reqwest::StatusCode::BAD_REQUEST
        || response.status() == reqwest::StatusCode::UNAUTHORIZED
    {
        return Err(OidcError::new(
            "OIDC re-login required: the refresh token was rejected",
        ));
    }
    if !response.status().is_success() {
        return Err(OidcError::new("OIDC refresh failed; try again later"));
    }
    let raw: TokenResponse = response
        .json()
        .await
        .map_err(|_| OidcError::new("OIDC token response is malformed"))?;
    let mut next = validate_tokens(&client, config, &discovery, raw, None, Some(tokens)).await?;
    next.tenant = tokens.tenant.clone();
    // A refresh must not restore a session another process already replaced.
    if !store::save_if_current(&next, tokens.session_id.as_deref())? {
        return Err(OidcError::new(
            "OIDC credentials changed during refresh; retry or sign in again",
        ));
    }
    Ok(next)
}

/// Resolve the tenant headers the platform gateway requires, discovering the
/// workspace once and keeping it with the session.
async fn tenant_headers(config: &OidcConfig, tokens: &Tokens) -> Result<Vec<(String, String)>> {
    if let Some(tenant) = tokens.tenant.as_ref() {
        return Ok(tenant_header_values(tenant));
    }
    let client = http_client()?;
    let tenant = discover_tenant(&client, config, &tokens.access_token).await?;
    let mut with_tenant = tokens.clone();
    with_tenant.tenant = Some(tenant.clone());
    // Best effort: requests still carry the tenant if this write loses a race.
    let _ = store::save_if_current(&with_tenant, tokens.session_id.as_deref());
    Ok(tenant_header_values(&tenant))
}

fn tenant_header_values(tenant: &Tenant) -> Vec<(String, String)> {
    vec![
        ("x-external-organization-id".to_owned(), tenant.organization_id.clone()),
        ("x-external-workspace-id".to_owned(), tenant.workspace_id.clone()),
    ]
}

#[derive(Deserialize)]
struct Workspace {
    id: String,
    organization_id: String,
}

#[derive(Deserialize)]
struct Workspaces {
    workspaces: Vec<Workspace>,
}

async fn discover_tenant(
    client: &reqwest::Client,
    config: &OidcConfig,
    access_token: &str,
) -> Result<Tenant> {
    let url = format!(
        "{}/v1/users/me/workspaces",
        config.audience.trim_end_matches('/')
    );
    let response = client
        .get(&url)
        .bearer_auth(access_token)
        .query(&[("limit", "100"), ("offset", "0")])
        .send()
        .await
        .map_err(|_| OidcError::new("OIDC workspace discovery failed"))?;
    if !response.status().is_success() {
        return Err(OidcError::new(
            "OIDC workspace discovery failed; set an organization override or retry",
        ));
    }
    let page: Workspaces = response
        .json()
        .await
        .map_err(|_| OidcError::new("OIDC workspace response is malformed"))?;
    page.workspaces
        .into_iter()
        .next()
        .map(|w| Tenant {
            organization_id: w.organization_id,
            workspace_id: w.id,
        })
        .ok_or_else(|| OidcError::new("No accessible OIDC workspace found"))
}

/// Sign out: drop the local session, then best-effort revoke the refresh token.
pub async fn sign_out() -> Result<()> {
    let tokens = store::load();
    store::clear()?;
    let Some(tokens) = tokens else {
        return Ok(());
    };
    let Ok(config) = OidcConfig::from_env() else {
        return Ok(());
    };
    if !tokens.matches_config(&config) {
        return Ok(());
    }
    let Some(refresh_token) = tokens.refresh_token.as_deref() else {
        return Ok(());
    };
    let Ok(client) = http_client() else {
        return Ok(());
    };
    let Ok(discovery) = discover(&client, &config).await else {
        return Ok(());
    };
    let endpoint = discovery
        .revocation_endpoint
        .unwrap_or_else(|| config.revoke_endpoint());
    if validate_https(&endpoint).is_err() {
        return Ok(());
    }
    let _ = client
        .post(&endpoint)
        .form(&[
            ("token", refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", config.client_id.as_str()),
        ])
        .send()
        .await;
    Ok(())
}

/// Blocking wrapper for provider removal and other sync callers.
pub fn sign_out_blocking() -> bool {
    block_on(sign_out()).is_ok()
}

/// Write the sentinel key for [`PROVIDER_ID`]. The sampler replaces it per request.
pub fn persist_marker() -> Result<()> {
    let profile = crate::agent::provider_setup::find_setup_provider(PROVIDER_ID)
        .ok_or_else(|| OidcError::new("Mistral OIDC provider profile is unavailable"))?;
    let model_id = profile.default_model.to_owned();
    crate::agent::provider_setup::persist_provider_setup(
        &crate::agent::provider_setup::ProviderSetup {
            base_url: profile.base_url.to_owned(),
            api_key: API_KEY_MARKER.to_owned(),
            model_id: model_id.clone(),
            model_name: model_id,
            format: crate::agent::provider_setup::SetupWireFormat::Openai,
            provider_id: PROVIDER_ID.to_owned(),
        },
    )
    .map_err(|_| OidcError::new("Could not save the Mistral OIDC provider settings"))
}

struct LiveLogin {
    generation: u64,
    url: String,
    config: OidcConfig,
    discovery: Discovery,
    login: LoginState,
    listener: std::net::TcpListener,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

fn live_slot() -> &'static std::sync::Mutex<Option<LiveLogin>> {
    static SLOT: std::sync::Mutex<Option<LiveLogin>> = std::sync::Mutex::new(None);
    &SLOT
}

fn claimed() -> &'static std::sync::Mutex<std::collections::HashSet<u64>> {
    static CLAIMED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<u64>>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    &CLAIMED
}

/// Mark a pager generation as an OIDC sign-in before the shared browser effect runs.
pub fn claim_generation(generation: u64) {
    claimed()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(generation);
}

pub fn owns_generation(generation: u64) -> bool {
    claimed()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&generation)
}

fn release_generation(generation: u64) {
    claimed()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&generation);
}

/// Bind the loopback callback and return the authorization URL.
pub fn begin_live(generation: u64) -> Result<String> {
    let config = OidcConfig::from_env()?;
    let discovery = block_on(async {
        let client = http_client()?;
        discover(&client, &config).await
    })?;
    let (url, login) = authorize_url(&config, &discovery)?;
    let listener = std::net::TcpListener::bind(("127.0.0.1", CALLBACK_PORT)).map_err(|_| {
        OidcError::new(format!(
            "Could not listen on 127.0.0.1:{CALLBACK_PORT} for the OIDC callback"
        ))
    })?;
    let mut guard = live_slot().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(LiveLogin {
        generation,
        url: url.clone(),
        config,
        discovery,
        login,
        listener,
        cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    Ok(url)
}

pub fn sign_in_url(generation: u64) -> Option<String> {
    live_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|live| live.generation == generation)
        .map(|live| live.url.clone())
}

pub fn cancel_live(generation: u64) {
    let mut guard = live_slot().lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .is_some_and(|live| live.generation == generation)
    {
        if let Some(live) = guard.as_ref() {
            live.cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        *guard = None;
    }
    release_generation(generation);
}

const CALLBACK_SUCCESS_BODY: &str =
    "Sign-in complete. You can close this tab and return to the terminal.";
const CALLBACK_FAILURE_BODY: &str = "Sign-in failed. Check the terminal for details.";

fn http_reply(mut stream: std::net::TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
    let _ = std::io::Write::flush(&mut stream);
}

fn read_request_line(stream: &mut std::net::TcpStream) -> std::io::Result<String> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buffer = [0u8; 4096];
    let read = std::io::Read::read(stream, &mut buffer)?;
    let raw = String::from_utf8_lossy(&buffer[..read]);
    let line = raw.lines().next().unwrap_or_default().to_owned();
    if line.is_empty() {
        return Err(std::io::Error::other("empty callback request"));
    }
    Ok(line)
}

#[derive(Debug, PartialEq, Eq)]
enum Callback {
    Code(String),
    Denied(String),
    StateMismatch,
    Ignored,
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

fn parse_callback(path_and_query: &str, expected_state: &str) -> Callback {
    let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{path_and_query}")) else {
        return Callback::Ignored;
    };
    if url.path() != CALLBACK_PATH {
        return Callback::Ignored;
    }
    let get = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    match get("state") {
        Some(state) if constant_time_eq(&state, expected_state) => {}
        _ => return Callback::StateMismatch,
    }
    if let Some(error) = get("error") {
        return Callback::Denied(error);
    }
    match get("code").filter(|code| !code.is_empty()) {
        Some(code) => Callback::Code(code),
        None => Callback::Ignored,
    }
}

/// Accept the browser redirect and persist the token bundle.
pub fn wait_live(
    generation: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    use std::sync::atomic::Ordering;
    let (listener, login, config, discovery, slot_cancel) = {
        let mut guard = live_slot().lock().unwrap_or_else(|e| e.into_inner());
        let Some(live) = guard.as_mut() else {
            return Err(OidcError::new("OIDC sign-in is not in progress"));
        };
        if live.generation != generation {
            return Err(OidcError::new("OIDC sign-in was cancelled"));
        }
        (
            std::mem::replace(
                &mut live.listener,
                std::net::TcpListener::bind("127.0.0.1:0").map_err(|_| {
                    OidcError::new("OIDC sign-in was cancelled")
                })?,
            ),
            live.login.clone(),
            live.config.clone(),
            live.discovery.clone(),
            std::sync::Arc::clone(&live.cancel),
        )
    };
    let deadline = SystemTime::now() + Duration::from_secs(600);
    let outcome = loop {
        if cancel.load(Ordering::Relaxed) || slot_cancel.load(Ordering::Relaxed) {
            break Err(OidcError::new("OIDC sign-in was cancelled"));
        }
        if SystemTime::now() >= deadline {
            break Err(OidcError::new("OIDC sign-in timed out"));
        }
        listener
            .set_nonblocking(true)
            .map_err(|_| OidcError::new("OIDC callback listener failed"))?;
        match listener.accept() {
            Ok((mut stream, _)) => {
                let request_line = match read_request_line(&mut stream) {
                    Ok(line) => line,
                    Err(_) => {
                        http_reply(stream, "400 Bad Request", CALLBACK_FAILURE_BODY);
                        continue;
                    }
                };
                let target = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                match parse_callback(&target, &login.state) {
                    Callback::Code(code) => {
                        http_reply(stream, "200 OK", CALLBACK_SUCCESS_BODY);
                        break block_on(complete_login(&config, &discovery, &login, &code))
                            .map(|_| ());
                    }
                    Callback::Denied(reason) => {
                        http_reply(stream, "200 OK", CALLBACK_FAILURE_BODY);
                        break Err(OidcError::new(format!("OIDC sign-in was denied: {reason}")));
                    }
                    Callback::StateMismatch => {
                        http_reply(stream, "400 Bad Request", CALLBACK_FAILURE_BODY);
                        break Err(OidcError::new("OIDC sign-in failed: callback state mismatch"));
                    }
                    Callback::Ignored => {
                        http_reply(stream, "404 Not Found", CALLBACK_FAILURE_BODY);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(_) => break Err(OidcError::new("OIDC callback listener failed")),
        }
    };
    let mut guard = live_slot().lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .is_some_and(|live| live.generation == generation)
    {
        *guard = None;
    }
    release_generation(generation);
    outcome
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return tokio::task::block_in_place(|| handle.block_on(future));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("OIDC runtime");
    runtime.block_on(future)
}

/// Whether a usable session is stored for the configured issuer.
pub fn signed_in() -> bool {
    let Ok(config) = OidcConfig::from_env() else {
        return false;
    };
    store::load().is_some_and(|t| t.matches_config(&config))
}

/// Feeds the current ID token, plus the tenant headers the gateway requires, to
/// every request against the Mistral API.
#[derive(Debug, Default)]
pub struct MistralOidcCredentialSource;

impl MistralOidcCredentialSource {
    fn covered(&self, base_url: &str) -> bool {
        let Ok(url) = url::Url::parse(base_url.trim()) else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        let host = host.to_ascii_lowercase();
        let mut covered = [AUDIENCE]
            .iter()
            .chain(WEB_ORIGINS.iter())
            .filter_map(|base| url::Url::parse(base).ok())
            .filter_map(|base| base.host_str().map(|h| h.to_ascii_lowercase()))
            .any(|h| h == host);
        covered = covered || host == "api.mistral.ai";
        covered
    }
}

impl supercharge_sampler::dynamic_credentials::DynamicCredentialSource
    for MistralOidcCredentialSource
{
    fn bearer_for(&self, base_url: &str) -> Option<String> {
        if !self.covered(base_url) {
            return None;
        }
        let config = OidcConfig::from_env().ok()?;
        let tokens = store::load()?;
        if !tokens.matches_config(&config) {
            return None;
        }
        Some(tokens.id_token)
    }

    fn headers_for(&self, base_url: &str) -> Vec<(String, String)> {
        if !self.covered(base_url) {
            return Vec::new();
        }
        let Ok(config) = OidcConfig::from_env() else {
            return Vec::new();
        };
        let Some(tokens) = store::load() else {
            return Vec::new();
        };
        if !tokens.matches_config(&config) {
            return Vec::new();
        }
        match tokens.tenant {
            Some(tenant) => tenant_header_values(&tenant),
            None => Vec::new(),
        }
    }

    fn prepare<'a>(
        &'a self,
        base_url: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if !self.covered(base_url) {
                return;
            }
            // Resolve (and refresh if stale) before the request reads `bearer_for`.
            // The tenant headers are needed too, so discovery runs off the same session.
            if let Ok(config) = OidcConfig::from_env() {
                let Some(tokens) = store::load() else {
                    return;
                };
                let exp = tokens.id_token_expires_at.unwrap_or(tokens.expires_at);
                if !fresh(exp) {
                    let _ = id_token().await;
                }
                let current = store::load();
                if let Some(tokens) = current
                    && tokens.matches_config(&config)
                    && tokens.tenant.is_none()
                {
                    let _ = tenant_headers(&config, &tokens).await;
                }
            }
        })
    }
}

/// Register [`MistralOidcCredentialSource`] with the sampler once per process.
pub fn install_credential_source() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        supercharge_sampler::dynamic_credentials::register(std::sync::Arc::new(
            MistralOidcCredentialSource,
        ));
    });
}

/// Stable header map for tests and callers that build their own client.
pub fn debug_headers() -> BTreeMap<String, String> {
    match store::load() {
        Some(tokens) => tenant_headers_cached(&tokens),
        None => BTreeMap::new(),
    }
}

fn tenant_headers_cached(tokens: &Tokens) -> BTreeMap<String, String> {
    tokens
        .tenant
        .as_ref()
        .map(|t| tenant_header_values(t).into_iter().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc_7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn authorize_url_carries_pkce_state_and_nonce() {
        let config = OidcConfig::from_env().unwrap();
        let discovery = Discovery {
            issuer: ISSUER.to_owned(),
            authorization_endpoint: "https://auth.mistral.ai/oauth/authorize".to_owned(),
            token_endpoint: "https://auth.mistral.ai/oauth/token".to_owned(),
            jwks_uri: "https://auth.mistral.ai/.well-known/jwks.json".to_owned(),
            userinfo_endpoint: None,
            revocation_endpoint: None,
            id_token_signing_alg_values_supported: default_algs(),
        };
        let (url, state) = authorize_url(&config, &discovery).unwrap();
        let parsed = url::Url::parse(&url).unwrap();
        let get = |key: &str| {
            parsed
                .query_pairs()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into_owned())
        };
        assert_eq!(parsed.host_str(), Some("auth.mistral.ai"));
        assert_eq!(get("response_type").as_deref(), Some("code"));
        assert_eq!(get("client_id").as_deref(), Some(CLIENT_ID));
        assert_eq!(get("code_challenge_method").as_deref(), Some("S256"));
        assert_eq!(get("audience").as_deref(), Some(AUDIENCE));
        assert_eq!(get("state").as_deref(), Some(state.state.as_str()));
        assert_eq!(get("nonce").as_deref(), Some(state.nonce.as_str()));
        assert!(get("code_challenge").is_some_and(|c| c.len() == 43));
        assert!(parsed.query_pairs().all(|(_, v)| !v.contains(&state.verifier)));
    }

    #[test]
    fn authorize_urls_differ_per_attempt() {
        let config = OidcConfig::from_env().unwrap();
        let discovery = Discovery {
            issuer: ISSUER.to_owned(),
            authorization_endpoint: "https://auth.mistral.ai/oauth/authorize".to_owned(),
            token_endpoint: "https://auth.mistral.ai/oauth/token".to_owned(),
            jwks_uri: "https://auth.mistral.ai/.well-known/jwks.json".to_owned(),
            userinfo_endpoint: None,
            revocation_endpoint: None,
            id_token_signing_alg_values_supported: default_algs(),
        };
        let (a, sa) = authorize_url(&config, &discovery).unwrap();
        let (b, sb) = authorize_url(&config, &discovery).unwrap();
        assert_ne!(a, b);
        assert_ne!(sa.verifier, sb.verifier);
        assert_ne!(sa.state, sb.state);
    }

    #[test]
    fn cleartext_issuer_is_rejected() {
        assert!(validate_https("http://auth.mistral.ai").is_err());
        assert!(validate_https("https://user:pw@auth.mistral.ai").is_err());
        assert!(validate_https("https://auth.mistral.ai?x=1").is_err());
        assert!(validate_https("https://auth.mistral.ai").is_ok());
    }

    #[test]
    fn tokens_debug_does_not_leak_secrets() {
        let tokens = Tokens {
            issuer: ISSUER.to_owned(),
            client_id: CLIENT_ID.to_owned(),
            audience: AUDIENCE.to_owned(),
            subject: "user-1".to_owned(),
            access_token: "access-should-not-appear".to_owned(),
            refresh_token: Some("refresh-should-not-appear".to_owned()),
            id_token: "id-should-not-appear".to_owned(),
            expires_at: 0.0,
            id_token_expires_at: None,
            tenant: None,
            session_id: Some("s".to_owned()),
        };
        let rendered = format!("{tokens:?}");
        assert!(!rendered.contains("should-not-appear"));
    }

    #[test]
    fn freshness_uses_the_skew_window() {
        assert!(fresh(now_secs() + 3600.0));
        assert!(!fresh(now_secs() + 5.0));
        assert!(!fresh(now_secs() - 1.0));
        assert!(!fresh(f64::NAN));
    }

    #[test]
    fn credential_source_covers_only_mistral_hosts() {
        let source = MistralOidcCredentialSource;
        assert!(source.covered("https://api.mistral.ai/v1"));
        assert!(source.covered("https://console.mistral.ai/api"));
        assert!(source.covered("https://chat.mistral.ai"));
        assert!(!source.covered("https://api.openai.com/v1"));
        assert!(!source.covered("not a url"));
    }

    #[test]
    fn callback_accepts_matching_state_and_rejects_a_mismatch() {
        let ok = parse_callback("/callback?code=abc&state=expected", "expected");
        assert_eq!(ok, Callback::Code("abc".into()));
        let mismatch = parse_callback("/callback?code=abc&state=other", "expected");
        assert_eq!(mismatch, Callback::StateMismatch);
        let denied = parse_callback("/callback?error=access_denied&state=expected", "expected");
        assert_eq!(denied, Callback::Denied("access_denied".into()));
        let other_path = parse_callback("/favicon.ico", "expected");
        assert_eq!(other_path, Callback::Ignored);
    }

    #[test]
    fn tenant_headers_use_the_platform_header_names() {
        let headers = tenant_header_values(&Tenant {
            organization_id: "org-1".to_owned(),
            workspace_id: "ws-1".to_owned(),
        });
        assert_eq!(
            headers,
            vec![
                ("x-external-organization-id".to_owned(), "org-1".to_owned()),
                ("x-external-workspace-id".to_owned(), "ws-1".to_owned()),
            ]
        );
    }
}
