use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use noel_config::jwt_exp_claim;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::oauth_refresh::{CLAUDE_CLIENT_ID, CODEX_CLIENT_ID};

pub const CODEX_ISSUER: &str = "https://auth.openai.com";
pub const CLAUDE_AUTHORIZE_URL: &str = "https://platform.claude.com/oauth/authorize";
pub const CLAUDE_MANUAL_REDIRECT_URI: &str = "https://platform.claude.com/oauth/code/callback";
pub const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
/// The out-of-band redirect the Gemini CLI uses for its no-browser login
/// (`authWithUserCode` in `code_assist/oauth2.ts`): Google's authorization
/// page shows the code for it instead of redirecting.
pub const GOOGLE_MANUAL_REDIRECT_URI: &str = "https://codeassist.google.com/authcode";

const CLAUDE_SCOPES: [&str; 5] = [
    "org:create_api_key",
    "user:profile",
    "user:inference",
    "user:sessions:claude_code",
    "user:mcp_servers",
];

/// The Gemini CLI's scope set (OAUTH_SCOPE in `code_assist/oauth2.ts`):
/// `cloud-platform` carries the Gemini API, the two userinfo scopes make
/// the account chooser show the signed-in address.
const GOOGLE_SCOPES: [&str; 3] = [
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
];

/// The scopes Antigravity's client requests (as `agy` 1.5.17 does, and
/// Codewire's #6555 pins): cloud-platform carries the licensed Code Assist
/// inference, the rest identify the account and feed the Antigravity
/// services' logging/experiment scopes.
const ANTIGRAVITY_SCOPES: [&str; 7] = [
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
    "https://www.googleapis.com/auth/aicode",
    "openid",
];

/// Antigravity's public installed-app client, the one `agy` itself uses.
pub const ANTIGRAVITY_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const ANTIGRAVITY_REDIRECT_URI: &str = "https://antigravity.google/oauth-callback";

pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    pub verification_url: String,
    pub user_code: String,
    pub device_auth_id: String,
    pub interval: u64,
}

#[derive(Debug, Deserialize)]
struct UserCodeResp {
    device_auth_id: String,
    #[serde(alias = "usercode")]
    user_code: String,
    #[serde(default)]
    interval: Option<Value>,
}

impl UserCodeResp {
    fn interval_seconds(&self) -> u64 {
        match &self.interval {
            Some(Value::String(text)) => text.trim().parse().unwrap_or(5),
            Some(Value::Number(number)) => number.as_u64().unwrap_or(5),
            _ => 5,
        }
        .max(1)
    }
}

#[derive(Debug, Deserialize)]
pub struct CodeSuccessResp {
    authorization_code: String,
    code_verifier: String,
}

#[derive(Debug, Deserialize)]
pub struct ExchangedTokens {
    #[serde(default)]
    id_token: Option<String>,
    access_token: String,
    refresh_token: String,
}

pub async fn request_device_code(
    client: &reqwest::Client,
    base_url: &str,
    client_id: &str,
) -> Result<DeviceCode> {
    let response = client
        .post(format!("{base_url}/api/accounts/deviceauth/usercode"))
        .json(&serde_json::json!({ "client_id": client_id }))
        .send()
        .await
        .context("device code request failed")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "device code request failed with status {status}: {body}"
        ));
    }
    let parsed = serde_json::from_str::<UserCodeResp>(&body)?;
    let interval = parsed.interval_seconds();
    Ok(DeviceCode {
        verification_url: format!("{base_url}/codex/device"),
        user_code: parsed.user_code,
        device_auth_id: parsed.device_auth_id,
        interval,
    })
}

pub async fn poll_device_token(
    client: &reqwest::Client,
    base_url: &str,
    device: &DeviceCode,
    timeout: Duration,
) -> Result<CodeSuccessResp> {
    let start = Instant::now();
    loop {
        let response = client
            .post(format!("{base_url}/api/accounts/deviceauth/token"))
            .json(&serde_json::json!({
                "device_auth_id": device.device_auth_id,
                "user_code": device.user_code,
            }))
            .send()
            .await
            .context("device token poll failed")?;
        let status = response.status();
        if status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return serde_json::from_str::<CodeSuccessResp>(&body)
                .map_err(|error| anyhow!("invalid device token response: {error}"));
        }
        if status != reqwest::StatusCode::FORBIDDEN && status != reqwest::StatusCode::NOT_FOUND {
            let body = response.text().await.unwrap_or_default();
            return Err(anyhow!("device auth failed with status {status}: {body}"));
        }
        if start.elapsed() >= timeout {
            let minutes = timeout.as_secs().div_ceil(60);
            return Err(anyhow!("device auth timed out after {minutes} minutes"));
        }
        tokio::time::sleep(Duration::from_secs(device.interval)).await;
    }
}

pub async fn exchange_authorization_code(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
) -> Result<ExchangedTokens> {
    let response = client
        .post(token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .context("authorization code exchange failed")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "device code exchange failed with status {status}: {body}"
        ));
    }
    Ok(serde_json::from_str::<ExchangedTokens>(&body)?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

fn random_urlsafe(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).expect("system randomness unavailable");
    URL_SAFE_NO_PAD.encode(buffer)
}

pub fn s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn generate_pkce() -> Pkce {
    let verifier = random_urlsafe(32);
    let challenge = s256_challenge(&verifier);
    Pkce {
        verifier,
        challenge,
    }
}

pub fn generate_state() -> String {
    random_urlsafe(32)
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

pub fn claude_authorize_url(
    authorize_url: &str,
    client_id: &str,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
) -> String {
    let scope = CLAUDE_SCOPES.join(" ");
    format!(
        "{authorize_url}?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        percent_encode(client_id),
        percent_encode(redirect_uri),
        percent_encode(&scope),
        percent_encode(code_challenge),
        percent_encode(state),
    )
}

pub fn parse_pasted_code(input: &str, expected_state: &str) -> Result<String> {
    let (code, state) = input.trim().split_once('#').ok_or_else(|| {
        anyhow!("invalid code: paste the full value shown after signing in (code#state)")
    })?;
    if code.trim().is_empty() || state.trim().is_empty() {
        return Err(anyhow!(
            "invalid code: paste the full value shown after signing in (code#state)"
        ));
    }
    if state.trim() != expected_state {
        return Err(anyhow!(
            "pasted code does not match this login session (state mismatch); restart login and copy the full code"
        ));
    }
    Ok(code.trim().to_string())
}

pub fn google_authorize_url(client_id: &str, code_challenge: &str, state: &str) -> String {
    format!(
        "{}?client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}&access_type=offline&prompt=consent",
        GOOGLE_AUTHORIZE_URL,
        percent_encode(client_id),
        percent_encode(GOOGLE_MANUAL_REDIRECT_URI),
        percent_encode(&GOOGLE_SCOPES.join(" ")),
        percent_encode(code_challenge),
        percent_encode(state),
    )
}

/// The pasted value is either the authorization code alone, or the whole
/// URL of the page Google lands on (`...authcode?state=...&code=...`, or
/// `...authcode#state=...&code=...`, Google's out-of-band page uses the
/// fragment). A mismatched state fails the login.
pub fn parse_google_pasted_code(input: &str, expected_state: &str) -> Result<String> {
    let trimmed = input.trim();
    let (code, state) = if let Some(code) = trimmed.strip_prefix("http") {
        let url = code.trim();
        let (path, query) = url
            .split_once('?')
            .or_else(|| url.split_once('#'))
            .ok_or_else(|| anyhow!("invalid input: paste the authorization code, or the full URL of the page you land on"))?;
        if !path.contains("codeassist.google.com/authcode")
            && !path
                .split('/')
                .next_back()
                .is_some_and(|segment| segment.contains("authcode"))
        {
            return Err(anyhow!(
                "pasted URL is not the sign-in result page; paste the code shown on it, or the full URL of the page you land on"
            ));
        }
        let code = query_param(query, "code")
            .ok_or_else(|| anyhow!("pasted URL has no authorization code in it"))?;
        let state =
            query_param(query, "state").ok_or_else(|| anyhow!("pasted URL has no state in it"))?;
        (code, state)
    } else {
        // The Gemini CLI's manual page shows a bare code; no state travels
        // with it, so none is checked.
        return Ok(trimmed.to_string());
    };
    if state != expected_state {
        return Err(anyhow!(
            "pasted code does not match this login session (state mismatch); restart login and copy the full URL"
        ));
    }
    Ok(code)
}

/// One `key=value` pair of a query or fragment string, URL-decoded.
fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| percent_decode(value))
    })
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = String::from_utf8_lossy(&bytes[index + 1..index + 3]).to_string();
            let byte = u8::from_str_radix(&hex, 16).unwrap_or(b'%');
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).to_string()
}

/// The pasted value is the raw code Google shows on the callback page, the
/// callback URL (`https://antigravity.google/oauth-callback?code=...`), or
/// `code#state`. A mismatched state fails the login.
pub fn parse_antigravity_pasted_code(input: &str, expected_state: &str) -> Result<String> {
    let trimmed = input.trim();
    let (code, state) = if let Some(code) = trimmed.strip_prefix("http") {
        let url = code.trim();
        let (path, query) = url.split_once('?').ok_or_else(|| {
            anyhow!("invalid input: paste the authorization code, the callback URL, or code#state")
        })?;
        if !path.contains("antigravity.google/oauth-callback") {
            return Err(anyhow!(
                "pasted URL is not the Antigravity sign-in callback; paste the code shown on it, or the callback URL"
            ));
        }
        let code = query_param(query, "code")
            .ok_or_else(|| anyhow!("pasted URL has no authorization code in it"))?;
        let state = query_param(query, "state");
        (code, state)
    } else if let Some((code, state)) = trimmed.split_once('#') {
        (code.to_string(), Some(state.to_string()))
    } else {
        (trimmed.to_string(), None)
    };
    if code.trim().is_empty() {
        return Err(anyhow!("the pasted code is empty"));
    }
    if let Some(state) = state
        && state.trim() != expected_state
    {
        return Err(anyhow!(
            "pasted code does not match this login session (state mismatch); restart login and copy the full code"
        ));
    }
    Ok(code.trim().to_string())
}

#[derive(Debug, Deserialize)]
pub struct ClaudeTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

pub async fn claude_exchange_code(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
    state: &str,
) -> Result<ClaudeTokenResponse> {
    let response = client
        .post(token_url)
        .json(&serde_json::json!({
            "grant_type": "authorization_code",
            "code": code,
            "redirect_uri": redirect_uri,
            "client_id": client_id,
            "code_verifier": code_verifier,
            "state": state,
        }))
        .send()
        .await
        .context("claude token exchange failed")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "token exchange failed with status {status}: {body}"
        ));
    }
    Ok(serde_json::from_str::<ClaudeTokenResponse>(&body)?)
}

pub fn chatgpt_account_id(token: &str) -> Option<String> {
    let parts = token.split('.').collect::<Vec<_>>();
    if parts.len() != 3 {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(parts[1]).ok()?;
    let payload = serde_json::from_slice::<Value>(&payload).ok()?;
    payload
        .pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
}

pub struct LoginTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires: u64,
    pub account_id: Option<String>,
}

pub async fn run_codex_device_login<F>(
    client: &reqwest::Client,
    base_url: &str,
    token_url: &str,
    on_code: F,
) -> Result<LoginTokens>
where
    F: FnOnce(&DeviceCode),
{
    let device = request_device_code(client, base_url, CODEX_CLIENT_ID).await?;
    on_code(&device);
    // Ctrl+C is handled process-wide (`signals`): noel exits with status 130.
    let success = poll_device_token(client, base_url, &device, LOGIN_TIMEOUT).await?;
    let redirect_uri = format!("{base_url}/deviceauth/callback");
    let tokens = exchange_authorization_code(
        client,
        token_url,
        CODEX_CLIENT_ID,
        &redirect_uri,
        &success.authorization_code,
        &success.code_verifier,
    )
    .await?;
    let expires = jwt_exp_claim(&tokens.access_token).unwrap_or(0);
    let account_id = chatgpt_account_id(&tokens.access_token)
        .or_else(|| tokens.id_token.as_deref().and_then(chatgpt_account_id));
    Ok(LoginTokens {
        access_token: tokens.access_token,
        refresh_token: Some(tokens.refresh_token),
        expires,
        account_id,
    })
}

pub async fn run_claude_pkce_login<F>(
    client: &reqwest::Client,
    authorize_url: &str,
    token_url: &str,
    read_code: F,
) -> Result<LoginTokens>
where
    F: FnOnce(&str) -> Result<String>,
{
    let pkce = generate_pkce();
    let state = generate_state();
    let url = claude_authorize_url(
        authorize_url,
        CLAUDE_CLIENT_ID,
        CLAUDE_MANUAL_REDIRECT_URI,
        &pkce.challenge,
        &state,
    );
    let pasted = read_code(&url)?;
    let code = parse_pasted_code(&pasted, &state)?;
    let tokens = claude_exchange_code(
        client,
        token_url,
        CLAUDE_CLIENT_ID,
        CLAUDE_MANUAL_REDIRECT_URI,
        &code,
        &pkce.verifier,
        &state,
    )
    .await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    Ok(LoginTokens {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires: tokens
            .expires_in
            .map(|seconds| now.saturating_add(seconds))
            .unwrap_or(0),
        account_id: None,
    })
}

/// Google's token response (`oauth2.googleapis.com/token`): an OAuth 2.0
/// error body on failure, `access_token`/`refresh_token`/`expires_in` on
/// success.
#[derive(Debug, Deserialize)]
pub struct GoogleTokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

pub async fn google_exchange_code(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
) -> Result<GoogleTokenResponse> {
    let response = client
        .post(token_url)
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code),
            ("code_verifier", code_verifier),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri),
        ])
        .send()
        .await
        .context("google token exchange failed")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "google token exchange failed with status {status}: {body}"
        ));
    }
    let tokens: GoogleTokenResponse =
        serde_json::from_str(&body).map_err(|error| anyhow!("invalid token response: {error}"))?;
    if let Some(error) = tokens.error {
        return Err(anyhow!(
            "google token exchange failed: {error} ({})",
            tokens.error_description.as_deref().unwrap_or("no details")
        ));
    }
    Ok(tokens)
}

/// The Google login: a PKCE authorization URL opened in the browser, the
/// code (or the landing page's URL) pasted back, exchanged with the
/// Gemini CLI's public client credentials. The access token expires within
/// the hour; the refresh token outlives it, and `noel auth` rotates it.
pub async fn run_google_pkce_login<F>(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    client_secret: &str,
    read_code: F,
) -> Result<LoginTokens>
where
    F: FnOnce(&str) -> Result<String>,
{
    let pkce = generate_pkce();
    let state = generate_state();
    let url = google_authorize_url(client_id, &pkce.challenge, &state);
    let pasted = read_code(&url)?;
    if pasted.trim().is_empty() {
        return Err(anyhow!("no authorization code was pasted"));
    }
    let code = parse_google_pasted_code(&pasted, &state)?;
    let tokens = google_exchange_code(
        client,
        token_url,
        client_id,
        client_secret,
        GOOGLE_MANUAL_REDIRECT_URI,
        &code,
        &pkce.verifier,
    )
    .await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    Ok(LoginTokens {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires: tokens
            .expires_in
            .map(|seconds| now.saturating_add(seconds))
            .unwrap_or(0),
        account_id: None,
    })
}

/// The Antigravity login: the same PKCE paste-code flow as the Google one,
/// with Antigravity's client and scopes, so the token carries the licensed
/// `aicode` entitlements. Google's consent screen shows the Antigravity app.
pub async fn run_antigravity_pkce_login<F>(
    client: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    client_secret: &str,
    read_code: F,
) -> Result<LoginTokens>
where
    F: FnOnce(&str) -> Result<String>,
{
    let pkce = generate_pkce();
    let state = generate_state();
    let url = antigravity_authorize_url(client_id, &pkce.challenge, &state);
    let pasted = read_code(&url)?;
    if pasted.trim().is_empty() {
        return Err(anyhow!("no authorization code was pasted"));
    }
    let code = parse_antigravity_pasted_code(&pasted, &state)?;
    let tokens = google_exchange_code(
        client,
        token_url,
        client_id,
        client_secret,
        ANTIGRAVITY_REDIRECT_URI,
        &code,
        &pkce.verifier,
    )
    .await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    Ok(LoginTokens {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expires: tokens
            .expires_in
            .map(|seconds| now.saturating_add(seconds))
            .unwrap_or(0),
        account_id: None,
    })
}

fn antigravity_authorize_url(client_id: &str, code_challenge: &str, state: &str) -> String {
    format!(
        "{}?client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}&access_type=offline&prompt=consent",
        ANTIGRAVITY_AUTHORIZE_URL,
        percent_encode(client_id),
        percent_encode(ANTIGRAVITY_REDIRECT_URI),
        percent_encode(&ANTIGRAVITY_SCOPES.join(" ")),
        percent_encode(code_challenge),
        percent_encode(state),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use noel_config::{AuthCredential, AuthData, DEFAULT_ACCOUNT_NAME};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    pub(crate) struct StubServer {
        pub(crate) url: String,
        hits: Arc<AtomicUsize>,
        pub(crate) requests: Arc<Mutex<Vec<String>>>,
    }

    pub(crate) fn spawn_stub(responses: Vec<(u16, &'static str)>) -> StubServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let url = format!("http://{}", listener.local_addr().expect("stub addr"));
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Mutex::new(
            responses
                .into_iter()
                .map(|(status, body)| (status, body.to_string()))
                .collect::<Vec<_>>(),
        ));
        let server = StubServer {
            url,
            hits: hits.clone(),
            requests: requests.clone(),
        };
        thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                let mut content_length = 0;
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok() {
                    let trimmed = line.trim_end();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some(value) = trimmed
                        .to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                    {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                    request.push_str(trimmed);
                    request.push('\n');
                    line.clear();
                }
                let mut body_bytes = vec![0; content_length];
                if reader.read_exact(&mut body_bytes).is_ok() {
                    request.push_str(&String::from_utf8_lossy(&body_bytes));
                }
                requests.lock().expect("requests lock").push(request);
                let (status, body) = {
                    let mut pending = responses.lock().expect("responses lock");
                    if pending.len() > 1 {
                        pending.remove(0)
                    } else {
                        pending[0].clone()
                    }
                };
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        server
    }

    pub(crate) fn fake_jwt(payload: &str) -> String {
        let encode = |json: &str| URL_SAFE_NO_PAD.encode(json.as_bytes());
        format!(
            "{}.{}.signature",
            encode(r#"{"alg":"none"}"#),
            encode(payload)
        )
    }

    fn test_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ))
    }

    #[tokio::test]
    async fn device_code_response_parses_usercode_alias_and_interval() {
        let stub = spawn_stub(vec![(
            200,
            r#"{"device_auth_id":"dev-1","usercode":"ABCD-EFGH","interval":"2"}"#,
        )]);
        let client = reqwest::Client::new();
        let device = request_device_code(&client, &stub.url, CODEX_CLIENT_ID)
            .await
            .expect("device code");
        assert_eq!(device.device_auth_id, "dev-1");
        assert_eq!(device.user_code, "ABCD-EFGH");
        assert_eq!(device.interval, 2);
        assert_eq!(
            device.verification_url,
            format!("{}/codex/device", stub.url)
        );
        let requests = stub.requests.lock().expect("requests lock");
        assert!(
            requests[0].contains("/api/accounts/deviceauth/usercode"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].contains(&format!("\"client_id\":\"{CODEX_CLIENT_ID}\"")),
            "{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn device_flow_pending_then_success_then_exchange() {
        let access_token = fake_jwt(
            r#"{"exp":4102444800,"https://api.openai.com/auth":{"chatgpt_account_id":"acct-123"}}"#,
        );
        let success_body = format!(
            r#"{{"id_token":"id","access_token":"{access_token}","refresh_token":"refresh-1"}}"#
        );
        let stub = spawn_stub(vec![
            (403, r#"{"error":"authorization_pending"}"#),
            (403, r#"{"error":"slow_down"}"#),
            (
                200,
                r#"{"authorization_code":"code-1","code_challenge":"ch","code_verifier":"ver-1"}"#,
            ),
            (200, Box::leak(success_body.into_boxed_str())),
        ]);
        let client = reqwest::Client::new();
        let device = DeviceCode {
            verification_url: format!("{}/codex/device", stub.url),
            user_code: "ABCD".to_string(),
            device_auth_id: "dev-1".to_string(),
            interval: 1,
        };
        let success = poll_device_token(&client, &stub.url, &device, Duration::from_secs(10))
            .await
            .expect("poll success");
        assert_eq!(success.authorization_code, "code-1");
        assert_eq!(success.code_verifier, "ver-1");
        assert_eq!(stub.hits.load(Ordering::SeqCst), 3);

        let redirect_uri = format!("{}/deviceauth/callback", stub.url);
        let tokens = exchange_authorization_code(
            &client,
            &stub.url,
            CODEX_CLIENT_ID,
            &redirect_uri,
            &success.authorization_code,
            &success.code_verifier,
        )
        .await
        .expect("exchange");
        assert_eq!(tokens.access_token, access_token);
        assert_eq!(jwt_exp_claim(&tokens.access_token), Some(4102444800));
        assert_eq!(
            chatgpt_account_id(&tokens.access_token).as_deref(),
            Some("acct-123")
        );

        let requests = stub.requests.lock().expect("requests lock");
        let exchange_request = &requests[3];
        assert!(
            exchange_request.contains("grant_type=authorization_code"),
            "{exchange_request}"
        );
        assert!(
            exchange_request.contains("code_verifier=ver-1"),
            "{exchange_request}"
        );
        assert!(
            exchange_request.contains("redirect_uri="),
            "{exchange_request}"
        );
    }

    #[tokio::test]
    async fn device_flow_times_out_when_only_pending() {
        let stub = spawn_stub(vec![(403, r#"{"error":"authorization_pending"}"#)]);
        let client = reqwest::Client::new();
        let device = DeviceCode {
            verification_url: String::new(),
            user_code: "ABCD".to_string(),
            device_auth_id: "dev-1".to_string(),
            interval: 1,
        };
        let error = poll_device_token(&client, &stub.url, &device, Duration::from_millis(1500))
            .await
            .expect_err("should time out");
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[tokio::test]
    async fn device_flow_surfaces_endpoint_errors() {
        let stub = spawn_stub(vec![(500, "server error")]);
        let client = reqwest::Client::new();
        let device = DeviceCode {
            verification_url: String::new(),
            user_code: "ABCD".to_string(),
            device_auth_id: "dev-1".to_string(),
            interval: 1,
        };
        let error = poll_device_token(&client, &stub.url, &device, Duration::from_secs(10))
            .await
            .expect_err("should fail");
        assert!(error.to_string().contains("500"), "{error}");
    }

    #[test]
    fn pkce_s256_matches_rfc7636_test_vector() {
        assert_eq!(
            s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let pkce = generate_pkce();
        assert_eq!(pkce.verifier.len(), 43);
        assert_eq!(pkce.challenge, s256_challenge(&pkce.verifier));
        assert_ne!(generate_state(), generate_state());
    }

    #[test]
    fn claude_authorize_url_contains_official_parameters() {
        let url = claude_authorize_url(
            CLAUDE_AUTHORIZE_URL,
            CLAUDE_CLIENT_ID,
            CLAUDE_MANUAL_REDIRECT_URI,
            "challenge",
            "state-1",
        );
        assert!(
            url.starts_with("https://platform.claude.com/oauth/authorize?"),
            "{url}"
        );
        assert!(url.contains("code=true"), "{url}");
        assert!(
            url.contains(&format!("client_id={CLAUDE_CLIENT_ID}")),
            "{url}"
        );
        assert!(url.contains("response_type=code"), "{url}");
        assert!(
            url.contains(
                "redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback"
            ),
            "{url}"
        );
        assert!(url.contains("scope=org%3Acreate_api_key%20user%3Aprofile%20user%3Ainference%20user%3Asessions%3Aclaude_code%20user%3Amcp_servers"), "{url}");
        assert!(url.contains("code_challenge=challenge"), "{url}");
        assert!(url.contains("code_challenge_method=S256"), "{url}");
        assert!(url.contains("state=state-1"), "{url}");
    }

    #[test]
    fn parse_pasted_code_splits_and_verifies_state() {
        assert_eq!(
            parse_pasted_code("code123#state456", "state456").expect("parse"),
            "code123"
        );
        assert!(parse_pasted_code("code123", "state456").is_err());
        assert!(parse_pasted_code("#state456", "state456").is_err());
        let mismatch = parse_pasted_code("code123#other", "state456").expect_err("mismatch");
        assert!(
            mismatch.to_string().contains("state mismatch"),
            "{mismatch}"
        );
    }

    #[tokio::test]
    async fn claude_exchange_posts_json_with_verifier_and_state() {
        let stub = spawn_stub(vec![(
            200,
            r#"{"access_token":"claude-access","refresh_token":"claude-refresh","expires_in":3600}"#,
        )]);
        let client = reqwest::Client::new();
        let tokens = claude_exchange_code(
            &client,
            &stub.url,
            CLAUDE_CLIENT_ID,
            CLAUDE_MANUAL_REDIRECT_URI,
            "code-1",
            "verifier-1",
            "state-1",
        )
        .await
        .expect("exchange");
        assert_eq!(tokens.access_token, "claude-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("claude-refresh"));
        assert_eq!(tokens.expires_in, Some(3600));
        let requests = stub.requests.lock().expect("requests lock");
        let request = &requests[0];
        assert!(
            request.contains("\"code_verifier\":\"verifier-1\""),
            "{request}"
        );
        assert!(request.contains("\"state\":\"state-1\""), "{request}");
        assert!(
            request
                .contains("\"redirect_uri\":\"https://platform.claude.com/oauth/code/callback\""),
            "{request}"
        );
        assert!(
            request.contains("\"grant_type\":\"authorization_code\""),
            "{request}"
        );
    }

    #[tokio::test]
    async fn google_authorize_url_matches_gemini_cli_parameters() {
        let url = google_authorize_url("client-id-1", "challenge-1", "state-1");
        assert!(
            url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"),
            "{url}"
        );
        assert!(url.contains("client_id=client-id-1"), "{url}");
        assert!(url.contains("response_type=code"), "{url}");
        assert!(
            url.contains("redirect_uri=https%3A%2F%2Fcodeassist.google.com%2Fauthcode"),
            "{url}"
        );
        assert!(
            url.contains(
                "scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcloud-platform%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.email%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.profile"
            ),
            "{url}"
        );
        assert!(url.contains("code_challenge=challenge-1"), "{url}");
        assert!(url.contains("code_challenge_method=S256"), "{url}");
        assert!(url.contains("state=state-1"), "{url}");
        assert!(url.contains("access_type=offline"), "{url}");
        assert!(url.contains("prompt=consent"), "{url}");
    }

    #[test]
    fn parse_google_pasted_code_takes_code_url_and_raw() {
        // The bare code the Gemini CLI's manual page shows.
        assert_eq!(
            parse_google_pasted_code("4/0Aabc-def", "state-1").expect("bare"),
            "4/0Aabc-def"
        );
        // The full landing page URL, query form.
        assert_eq!(
            parse_google_pasted_code(
                "https://codeassist.google.com/authcode?state=state-1&code=4%2F0Aabc-def",
                "state-1"
            )
            .expect("query url"),
            "4/0Aabc-def"
        );
        // Fragment form, and a trailing slash before the query.
        assert_eq!(
            parse_google_pasted_code(
                "https://codeassist.google.com/authcode/#state=state-1&code=4%2F0Aabc-def",
                "state-1"
            )
            .expect("fragment url"),
            "4/0Aabc-def"
        );
        // A state mismatch fails instead of logging the wrong session in.
        let mismatch = parse_google_pasted_code(
            "https://codeassist.google.com/authcode?state=other&code=4%2F0Aabc-def",
            "state-1",
        )
        .expect_err("mismatch");
        assert!(
            mismatch.to_string().contains("state mismatch"),
            "{mismatch}"
        );
        // A URL that is not the sign-in result page is refused.
        let wrong_page = parse_google_pasted_code(
            "https://example.com/?code=4%2F0Aabc&state=state-1",
            "state-1",
        )
        .expect_err("wrong page");
        assert!(
            wrong_page
                .to_string()
                .contains("not the sign-in result page"),
            "{wrong_page}"
        );
    }

    #[tokio::test]
    async fn google_exchange_posts_form_with_verifier_and_secret() {
        let stub = spawn_stub(vec![(
            200,
            r#"{"access_token":"ya29.access","refresh_token":"google-refresh","expires_in":3600}"#,
        )]);
        let client = reqwest::Client::new();
        let tokens = google_exchange_code(
            &client,
            &stub.url,
            "client-id-1",
            "client-secret-1",
            GOOGLE_MANUAL_REDIRECT_URI,
            "code-1",
            "verifier-1",
        )
        .await
        .expect("exchange");
        assert_eq!(tokens.access_token, "ya29.access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("google-refresh"));
        assert_eq!(tokens.expires_in, Some(3600));
        let requests = stub.requests.lock().expect("requests lock");
        let request = &requests[0];
        // Google takes a form, not the JSON the Claude exchange posts.
        assert!(
            request.contains("grant_type=authorization_code"),
            "{request}"
        );
        assert!(request.contains("code=code-1"), "{request}");
        assert!(request.contains("code_verifier=verifier-1"), "{request}");
        assert!(
            request.contains("redirect_uri=https%3A%2F%2Fcodeassist.google.com%2Fauthcode"),
            "{request}"
        );
        assert!(request.contains("client_id=client-id-1"), "{request}");
        assert!(
            request.contains("client_secret=client-secret-1"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn google_login_stores_refresh_and_expiry() {
        let stub = spawn_stub(vec![(
            200,
            r#"{"access_token":"ya29.access","refresh_token":"google-refresh","expires_in":3600}"#,
        )]);
        let client = reqwest::Client::new();
        let tokens = run_google_pkce_login(
            &client,
            &stub.url,
            "client-id-1",
            "client-secret-1",
            |url| {
                // The URL is printed for the user; the paste is the landing
                // page's URL with the flow's own state in it.
                let state = query_param(
                    url.split_once('?')
                        .map(|(_, query)| query)
                        .unwrap_or_default(),
                    "state",
                )
                .expect("state in url");
                Ok(format!(
                    "https://codeassist.google.com/authcode?state={state}&code=4%2F0Aabc-def"
                ))
            },
        )
        .await
        .expect("login");
        assert_eq!(tokens.access_token, "ya29.access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("google-refresh"));
        assert!(tokens.expires > 0, "expires set from expires_in");
        let requests = stub.requests.lock().expect("requests lock");
        assert!(
            requests[0].contains("code=4%2F0Aabc-def"),
            "{}",
            requests[0]
        );
    }

    #[test]
    fn antigravity_authorize_url_matches_agy_parameters() {
        let url = antigravity_authorize_url("client-id-1", "challenge-1", "state-1");
        assert!(
            url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"),
            "{url}"
        );
        assert!(url.contains("client_id=client-id-1"), "{url}");
        assert!(
            url.contains("redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback"),
            "{url}"
        );
        assert!(
            url.contains(
                "scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcloud-platform%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.email%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.profile%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcclog%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fexperimentsandconfigs%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Faicode%20openid"
            ),
            "{url}"
        );
        assert!(url.contains("code_challenge=challenge-1"), "{url}");
        assert!(url.contains("state=state-1"), "{url}");
        assert!(url.contains("access_type=offline"), "{url}");
        assert!(url.contains("prompt=consent"), "{url}");
    }

    #[test]
    fn parse_antigravity_pasted_code_takes_code_url_and_fragment() {
        // The raw code Google shows on the callback page.
        assert_eq!(
            parse_antigravity_pasted_code("4/0Aabc-def", "state-1").expect("raw"),
            "4/0Aabc-def"
        );
        // The callback URL with state.
        assert_eq!(
            parse_antigravity_pasted_code(
                "https://antigravity.google/oauth-callback?code=4%2F0Aabc-def&state=state-1",
                "state-1"
            )
            .expect("callback url"),
            "4/0Aabc-def"
        );
        // `code#state` with a matching state.
        assert_eq!(
            parse_antigravity_pasted_code("4/0Aabc-def#state-1", "state-1").expect("fragment"),
            "4/0Aabc-def"
        );
        // A mismatched state fails.
        let mismatch = parse_antigravity_pasted_code(
            "https://antigravity.google/oauth-callback?code=4%2F0Aabc&state=other",
            "state-1",
        )
        .expect_err("mismatch");
        assert!(
            mismatch.to_string().contains("state mismatch"),
            "{mismatch}"
        );
        // A URL that is not the Antigravity callback is refused.
        let wrong = parse_antigravity_pasted_code(
            "https://example.com/?code=4%2F0Aabc&state=state-1",
            "state-1",
        )
        .expect_err("wrong page");
        assert!(
            wrong
                .to_string()
                .contains("not the Antigravity sign-in callback"),
            "{wrong}"
        );
    }

    #[tokio::test]
    async fn antigravity_login_exchanges_code_with_client_secret() {
        let stub = spawn_stub(vec![(
            200,
            r#"{"access_token":"ya29.agy","refresh_token":"agy-refresh","expires_in":3600}"#,
        )]);
        let client = reqwest::Client::new();
        let tokens = run_antigravity_pkce_login(
            &client,
            &stub.url,
            "client-id-1",
            "client-secret-1",
            |url| {
                let state = query_param(
                    url.split_once('?')
                        .map(|(_, query)| query)
                        .unwrap_or_default(),
                    "state",
                )
                .expect("state in url");
                Ok(format!(
                    "https://antigravity.google/oauth-callback?code=4%2F0Aabc&state={state}"
                ))
            },
        )
        .await
        .expect("login");
        assert_eq!(tokens.access_token, "ya29.agy");
        assert_eq!(tokens.refresh_token.as_deref(), Some("agy-refresh"));
        let requests = stub.requests.lock().expect("requests lock");
        let request = &requests[0];
        assert!(
            request.contains("redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback"),
            "{request}"
        );
        assert!(request.contains("client_id=client-id-1"), "{request}");
        assert!(
            request.contains("client_secret=client-secret-1"),
            "{request}"
        );
        assert!(
            request.contains("grant_type=authorization_code"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn codex_login_stores_oauth_credential_with_jwt_metadata() {
        let root = test_dir("noel-cli-oauth-login-store");
        let auth_path = root.join("auth.json");
        let access_token = fake_jwt(
            r#"{"exp":4102444800,"https://api.openai.com/auth":{"chatgpt_account_id":"acct-xyz"}}"#,
        );
        let success_body = format!(
            r#"{{"id_token":"id","access_token":"{access_token}","refresh_token":"refresh-1"}}"#
        );
        let stub = spawn_stub(vec![
            (
                200,
                r#"{"device_auth_id":"dev-1","user_code":"ABCD","interval":1}"#,
            ),
            (
                200,
                r#"{"authorization_code":"code-1","code_challenge":"ch","code_verifier":"ver-1"}"#,
            ),
            (200, Box::leak(success_body.into_boxed_str())),
        ]);
        let client = reqwest::Client::new();

        let tokens = run_codex_device_login(&client, &stub.url, &stub.url, |_| {})
            .await
            .expect("login");
        assert_eq!(tokens.expires, 4102444800);
        assert_eq!(tokens.account_id.as_deref(), Some("acct-xyz"));

        let mut auth = AuthData::default();
        auth.insert(
            "openai-codex",
            DEFAULT_ACCOUNT_NAME,
            AuthCredential::OAuth {
                access_token: tokens.access_token.clone(),
                refresh_token: tokens.refresh_token.clone(),
                expires: tokens.expires,
                account_id: tokens.account_id.clone(),
            },
        );
        let serialized = serde_json::to_string(&auth).expect("serialize");
        let reloaded = serde_json::from_str::<AuthData>(&serialized).expect("reload");
        let credential = reloaded
            .credential("openai-codex", DEFAULT_ACCOUNT_NAME)
            .expect("credential");
        assert!(matches!(
            credential,
            AuthCredential::OAuth { expires: 4102444800, account_id: Some(id), .. } if id == "acct-xyz"
        ));

        let _ = std::fs::remove_dir_all(root);
        let _ = auth_path;
    }
}
