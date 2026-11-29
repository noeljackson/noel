use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use noel_config::{
    auth_for_provider, is_expired, listed_accounts_for_provider, read_auth_file, read_usage_cache,
    write_usage_cache, AccountSource, AccountUsage, AuthData, Balance, LoadedConfig, ResolvedAuth,
    UsageWindow,
};
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const MOONSHOT_BALANCE_URL: &str = "https://api.moonshot.ai/v1/users/me/balance";
pub const OPENROUTER_CREDITS_URL: &str = "https://openrouter.ai/api/v1/credits";
pub const DEEPSEEK_BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
pub const COPILOT_USAGE_URL: &str = "https://api.github.com/copilot_internal/user";

const ZAI_QUOTA_PATH: &str = "/api/monitor/usage/quota/limit";
const ZAI_ALLOWED_ORIGINS: [&str; 2] = ["https://api.z.ai", "https://open.bigmodel.cn"];

pub const USAGE_CACHE_TTL_SECONDS: i64 = 15 * 60;

#[derive(Debug, Clone, PartialEq)]
pub enum UsageProbeResult {
    Usage(AccountUsage),
    Unsupported,
    Failed(String),
}

pub fn usage_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Debug, Clone)]
pub struct UsageRequest<'a> {
    pub provider: &'a str,
    pub account: &'a str,
    pub auth: &'a ResolvedAuth,
    pub base_url: Option<&'a str>,
    pub refresh: bool,
    pub endpoint_override: Option<&'a str>,
}

pub async fn get_usage(
    client: &reqwest::Client,
    cache_path: &Path,
    request: UsageRequest<'_>,
    now: i64,
) -> UsageProbeResult {
    let key = format!("{}:{}", request.provider, request.account);
    let cached = read_usage_cache(cache_path)
        .ok()
        .flatten()
        .and_then(|cache| cache.accounts.get(&key).cloned());
    if !request.refresh
        && let Some(usage) = cached
            .as_ref()
            .filter(|usage| now - usage.fetched_at < USAGE_CACHE_TTL_SECONDS)
    {
        return UsageProbeResult::Usage(usage.clone());
    }

    match probe(
        client,
        request.provider,
        request.auth,
        request.base_url,
        request.endpoint_override,
        now,
    )
    .await
    {
        UsageProbeResult::Usage(usage) => {
            let _ = store_usage(cache_path, &key, &usage, now);
            UsageProbeResult::Usage(usage)
        }
        UsageProbeResult::Failed(reason) => match cached {
            Some(stale) => UsageProbeResult::Usage(stale),
            None => UsageProbeResult::Failed(reason),
        },
        UsageProbeResult::Unsupported => UsageProbeResult::Unsupported,
    }
}

/// The providers whose usage reports a 5h window, the one account failover
/// reads.
const FIVE_HOUR_WINDOW_PROVIDERS: [&str; 6] = [
    "anthropic",
    "openai",
    "openai-codex",
    "zai",
    "zai-coding",
    "zai-anthropic",
];

/// Refreshes an account's cached usage in the background when `cached` is
/// older than [`USAGE_CACHE_TTL_SECONDS`], for account failover's 5h window.
/// Each account is tried at most once per that time in a process, so a
/// probe that fails is not repeated on every request.
pub fn refresh_stale_in_background(
    cache_path: PathBuf,
    provider: &str,
    account: &str,
    auth: ResolvedAuth,
    base_url: Option<String>,
    cached: Option<&AccountUsage>,
    now: i64,
) {
    static TRIED: Mutex<BTreeMap<String, i64>> = Mutex::new(BTreeMap::new());
    if !FIVE_HOUR_WINDOW_PROVIDERS.contains(&provider)
        || cached.is_some_and(|usage| now - usage.fetched_at < USAGE_CACHE_TTL_SECONDS)
    {
        return;
    }
    let key = format!("{provider}:{account}");
    {
        let mut tried = TRIED.lock().unwrap_or_else(PoisonError::into_inner);
        if tried
            .get(&key)
            .is_some_and(|at| now - at < USAGE_CACHE_TTL_SECONDS)
        {
            return;
        }
        tried.insert(key, now);
    }
    let (provider, account) = (provider.to_string(), account.to_string());
    tokio::spawn(async move {
        let request = UsageRequest {
            provider: &provider,
            account: &account,
            auth: &auth,
            base_url: base_url.as_deref(),
            refresh: false,
            endpoint_override: None,
        };
        get_usage(&usage_http_client(), &cache_path, request, now).await;
    });
}

fn store_usage(cache_path: &Path, key: &str, usage: &AccountUsage, now: i64) -> Result<(), String> {
    let mut cache = read_usage_cache(cache_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    cache.refreshed_at = now.max(0) as u64;
    cache.accounts.insert(key.to_string(), usage.clone());
    write_usage_cache(cache_path, &cache).map_err(|error| error.to_string())
}

async fn probe(
    client: &reqwest::Client,
    provider: &str,
    auth: &ResolvedAuth,
    base_url: Option<&str>,
    endpoint_override: Option<&str>,
    now: i64,
) -> UsageProbeResult {
    match provider {
        "openai" | "openai-codex" => match auth {
            ResolvedAuth::ChatGptOAuth {
                access_token,
                account_id,
                ..
            } => {
                let url = endpoint_override.unwrap_or(CODEX_USAGE_URL);
                match crate::chatgpt_model_headers(access_token, account_id.as_deref()) {
                    Ok(headers) => fetch_usage(client, url, headers, now, parse_codex_usage).await,
                    Err(error) => UsageProbeResult::Failed(error.to_string()),
                }
            }
            _ => UsageProbeResult::Unsupported,
        },
        "anthropic" => match auth {
            ResolvedAuth::ClaudeCodeOAuth { .. } => {
                let url = endpoint_override.unwrap_or(CLAUDE_USAGE_URL);
                match crate::anthropic_model_headers(auth) {
                    Ok(headers) => fetch_usage(client, url, headers, now, parse_claude_usage).await,
                    Err(error) => UsageProbeResult::Failed(error.to_string()),
                }
            }
            _ => UsageProbeResult::Unsupported,
        },
        "zai" | "zai-coding" | "zai-anthropic" => match auth {
            ResolvedAuth::ApiKey(api_key) => {
                let origin = base_url
                    .and_then(origin_of)
                    .unwrap_or("https://api.z.ai")
                    .to_string();
                if !ZAI_ALLOWED_ORIGINS.contains(&origin.as_str()) {
                    return UsageProbeResult::Unsupported;
                }
                let url = endpoint_override
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{origin}{ZAI_QUOTA_PATH}"));
                fetch_usage(client, &url, bearer_headers(api_key), now, parse_zai_usage).await
            }
            _ => UsageProbeResult::Unsupported,
        },
        "moonshotai" => match auth {
            ResolvedAuth::ApiKey(api_key) => {
                let url = endpoint_override.unwrap_or(MOONSHOT_BALANCE_URL);
                fetch_usage(
                    client,
                    url,
                    bearer_headers(api_key),
                    now,
                    parse_moonshot_balance,
                )
                .await
            }
            _ => UsageProbeResult::Unsupported,
        },
        "openrouter" => match auth {
            ResolvedAuth::ApiKey(api_key) => {
                let url = endpoint_override.unwrap_or(OPENROUTER_CREDITS_URL);
                fetch_usage(
                    client,
                    url,
                    bearer_headers(api_key),
                    now,
                    parse_openrouter_credits,
                )
                .await
            }
            _ => UsageProbeResult::Unsupported,
        },
        "deepseek" => match auth {
            ResolvedAuth::ApiKey(api_key) => {
                let url = endpoint_override.unwrap_or(DEEPSEEK_BALANCE_URL);
                fetch_usage(
                    client,
                    url,
                    bearer_headers(api_key),
                    now,
                    parse_deepseek_balance,
                )
                .await
            }
            _ => UsageProbeResult::Unsupported,
        },
        "github-copilot" => match auth {
            ResolvedAuth::ApiKey(token) => {
                let url = endpoint_override.unwrap_or(COPILOT_USAGE_URL);
                fetch_usage(client, url, github_headers(token), now, parse_copilot_usage).await
            }
            _ => UsageProbeResult::Unsupported,
        },
        _ => UsageProbeResult::Unsupported,
    }
}

fn bearer_headers(value: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {value}")) {
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("noel"),
    );
    headers
}

fn github_headers(token: &str) -> reqwest::header::HeaderMap {
    let mut headers = bearer_headers(token);
    headers.insert(
        "x-github-api-version",
        reqwest::header::HeaderValue::from_static("2022-11-28"),
    );
    headers.insert(
        "user-agent",
        reqwest::header::HeaderValue::from_static("noel"),
    );
    headers
}

async fn fetch_usage(
    client: &reqwest::Client,
    url: &str,
    headers: reqwest::header::HeaderMap,
    now: i64,
    parse: fn(&str, i64) -> Result<AccountUsage, String>,
) -> UsageProbeResult {
    let result = async {
        let response = client
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|error| error_chain(&error))?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error_chain(&error))?;
        if !status.is_success() {
            return Err(format!("status {status}: {body}"));
        }
        parse(&body, now)
    }
    .await;
    match result {
        Ok(usage) => UsageProbeResult::Usage(usage),
        Err(reason) => UsageProbeResult::Failed(reason),
    }
}

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut chain = vec![error.to_string()];
    let mut source = error.source();
    while let Some(error) = source {
        chain.push(error.to_string());
        source = error.source();
    }
    chain.join(": ")
}

fn origin_of(base_url: &str) -> Option<&str> {
    let rest = base_url.split_once("//")?.1;
    let end = rest.find('/').unwrap_or(rest.len());
    Some(&base_url[..base_url.len() - rest.len() + end])
}

fn flexible_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn flexible_epoch(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return Some(if number > 1_000_000_000_000 {
            number / 1000
        } else {
            number
        });
    }
    value.as_str().and_then(|text| {
        OffsetDateTime::parse(text, &Rfc3339)
            .ok()
            .map(|parsed| parsed.unix_timestamp())
    })
}

fn window(label: &str, used_pct: Option<f64>, resets_at: Option<i64>) -> Option<UsageWindow> {
    Some(UsageWindow {
        label: label.to_string(),
        used_pct: used_pct?,
        resets_at,
        active: None,
        severity: None,
    })
}

/// A window from Anthropic's `limits[]`: the kind's display name (scoped
/// limits name their scope), its used percent, reset, active flag, and
/// severity.
fn window_from_limit(
    kind: &str,
    scope_model: Option<&str>,
    percent: Option<f64>,
    resets_at: Option<i64>,
    active: Option<bool>,
    severity: Option<&str>,
) -> Option<UsageWindow> {
    let label = match kind {
        "session" => "5h".to_string(),
        "weekly_all" => "weekly".to_string(),
        other => match scope_model {
            Some(model) => format!("weekly ({model})"),
            None => other.to_string(),
        },
    };
    Some(UsageWindow {
        label,
        used_pct: percent?,
        resets_at,
        active,
        severity: severity.map(str::to_string),
    })
}

fn parse_codex_usage(body: &str, now: i64) -> Result<AccountUsage, String> {
    let value = serde_json::from_str::<Value>(body).map_err(|error| error.to_string())?;
    let rate_limit = value.get("rate_limit");
    let mut windows = Vec::new();
    for (key, label) in [("primary_window", "5h"), ("secondary_window", "weekly")] {
        let window_value = rate_limit.and_then(|rate_limit| rate_limit.get(key));
        if let Some(window) = window(
            label,
            window_value
                .and_then(|window| window.get("used_percent"))
                .and_then(flexible_f64),
            window_value
                .and_then(|window| window.get("reset_at"))
                .and_then(flexible_epoch),
        ) {
            windows.push(window);
        }
    }
    let balance = value
        .get("credits")
        .and_then(|credits| credits.get("balance"))
        .and_then(flexible_f64)
        .map(|amount| Balance {
            amount,
            currency: "USD".to_string(),
        });
    Ok(AccountUsage {
        plan: value
            .get("plan_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        windows,
        balance,
        fetched_at: now,
    })
}

fn parse_claude_usage(body: &str, now: i64) -> Result<AccountUsage, String> {
    let value = serde_json::from_str::<Value>(body).map_err(|error| error.to_string())?;
    // The `limits` array is the current truth: it names each limit
    // (session, weekly_all, and per-model weekly_scoped entries), says which
    // is active, and how severe it is. Legacy five_hour/seven_day remain the
    // fallback for responses without it.
    let mut windows = Vec::new();
    if let Some(limits) = value.get("limits").and_then(Value::as_array) {
        for limit in limits {
            let scope_model = limit
                .get("scope")
                .and_then(|scope| scope.get("model"))
                .and_then(|model| model.get("display_name"))
                .and_then(Value::as_str);
            if let Some(window) = window_from_limit(
                limit
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                scope_model,
                limit.get("percent").and_then(flexible_f64),
                limit.get("resets_at").and_then(flexible_epoch),
                limit.get("is_active").and_then(Value::as_bool),
                limit.get("severity").and_then(Value::as_str),
            ) {
                windows.push(window);
            }
        }
    }
    if windows.is_empty() {
        for (key, label) in [("five_hour", "5h"), ("seven_day", "weekly")] {
            let window_value = value.get(key);
            if let Some(window) = window(
                label,
                window_value
                    .and_then(|window| window.get("utilization"))
                    .and_then(flexible_f64),
                window_value
                    .and_then(|window| window.get("resets_at"))
                    .and_then(flexible_epoch),
            ) {
                windows.push(window);
            }
        }
    }
    Ok(AccountUsage {
        plan: None,
        windows,
        balance: None,
        fetched_at: now,
    })
}

fn parse_zai_usage(body: &str, now: i64) -> Result<AccountUsage, String> {
    let value = serde_json::from_str::<Value>(body).map_err(|error| error.to_string())?;
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    let plan = data
        .get("level")
        .and_then(Value::as_str)
        .map(str::to_string);
    let limits = data.get("limits").and_then(Value::as_array);
    let mut windows = Vec::new();
    for limit in limits.into_iter().flatten() {
        let kind = limit.get("type").and_then(Value::as_str).unwrap_or("");
        let label = match kind {
            "TIME_LIMIT" => "5h".to_string(),
            "TOKENS_LIMIT" => "weekly".to_string(),
            "CREDIT_LIMIT" => zai_credit_window_label(limit),
            other => other.to_string(),
        };
        if let Some(window) = window(
            &label,
            limit.get("percentage").and_then(flexible_f64),
            limit
                .get("nextResetTime")
                .or_else(|| limit.get("next_reset_time"))
                .and_then(flexible_epoch),
        ) {
            windows.push(window);
        }
    }
    Ok(AccountUsage {
        plan,
        windows,
        balance: None,
        fetched_at: now,
    })
}

fn zai_credit_window_label(limit: &Value) -> String {
    let number = limit.get("number").and_then(flexible_f64).unwrap_or(0.0);
    match limit.get("unit").and_then(flexible_f64) {
        // unit 3 measures hours, unit 6 measures days; the 1-day window is the weekly quota
        Some(3.0) => format!("{}h", number as i64),
        Some(6.0) if number == 1.0 => "weekly".to_string(),
        Some(6.0) => format!("{}d", number as i64),
        _ => "credit".to_string(),
    }
}

fn parse_moonshot_balance(body: &str, now: i64) -> Result<AccountUsage, String> {
    let value = serde_json::from_str::<Value>(body).map_err(|error| error.to_string())?;
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    let amount = data
        .get("cash_balance")
        .or_else(|| data.get("balance"))
        .and_then(flexible_f64);
    Ok(AccountUsage {
        plan: None,
        windows: Vec::new(),
        balance: amount.map(|amount| Balance {
            amount,
            currency: "CNY".to_string(),
        }),
        fetched_at: now,
    })
}

fn parse_openrouter_credits(body: &str, now: i64) -> Result<AccountUsage, String> {
    let value = serde_json::from_str::<Value>(body).map_err(|error| error.to_string())?;
    let data = value.get("data").cloned().unwrap_or(Value::Null);
    let remaining = match (
        data.get("total_credits").and_then(flexible_f64),
        data.get("total_usage").and_then(flexible_f64),
    ) {
        (Some(credits), Some(used)) => Some(credits - used),
        _ => None,
    };
    Ok(AccountUsage {
        plan: None,
        windows: Vec::new(),
        balance: remaining.map(|amount| Balance {
            amount,
            currency: "USD".to_string(),
        }),
        fetched_at: now,
    })
}

fn parse_deepseek_balance(body: &str, now: i64) -> Result<AccountUsage, String> {
    let value = serde_json::from_str::<Value>(body).map_err(|error| error.to_string())?;
    let infos = value
        .get("balance_infos")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let entry = infos
        .iter()
        .find(|info| info.get("currency").and_then(Value::as_str) == Some("USD"))
        .or_else(|| infos.first());
    let balance = entry.and_then(|info| {
        let amount = info.get("total_balance").and_then(flexible_f64)?;
        let currency = info
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("USD")
            .to_string();
        Some(Balance { amount, currency })
    });
    Ok(AccountUsage {
        plan: None,
        windows: Vec::new(),
        balance,
        fetched_at: now,
    })
}

fn parse_copilot_usage(body: &str, now: i64) -> Result<AccountUsage, String> {
    let value = serde_json::from_str::<Value>(body).map_err(|error| error.to_string())?;
    Ok(AccountUsage {
        plan: value
            .get("plan")
            .or_else(|| value.get("copilot_plan"))
            .and_then(Value::as_str)
            .map(str::to_string),
        windows: Vec::new(),
        balance: None,
        fetched_at: now,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStatusTarget {
    pub provider: String,
    pub account: String,
    pub source: AccountSource,
}

pub fn account_status_targets(config: &LoadedConfig) -> Vec<AccountStatusTarget> {
    let mut providers: BTreeSet<String> = config
        .models
        .iter()
        .map(|model| model.provider.clone())
        .collect();
    providers.extend(config.auth.providers.keys().cloned());
    providers
        .into_iter()
        .flat_map(|provider| {
            listed_accounts_for_provider(&config.auth, &provider)
                .into_iter()
                .map(move |(account, source)| AccountStatusTarget {
                    provider: provider.clone(),
                    account,
                    source,
                })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthState {
    Ok,
    Expired,
    Invalid,
    Missing,
}

impl AuthState {
    fn label(self) -> &'static str {
        match self {
            AuthState::Ok => "ok",
            AuthState::Expired => "expired",
            AuthState::Invalid => "invalid",
            AuthState::Missing => "missing",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccountStatusRow {
    pub provider: String,
    pub account: String,
    auth_state: AuthState,
    usage: Option<AccountUsage>,
    unsupported: bool,
    error: Option<String>,
}

pub async fn collect_account_status(
    config: &LoadedConfig,
    refresh: bool,
    endpoint_override: Option<&str>,
    token_endpoint_override: Option<(&str, &str)>,
    now: i64,
) -> Vec<AccountStatusRow> {
    let client = usage_http_client();
    let cache_path = config.paths.agent_dir.join("usage-cache.json");
    let (auth, refresh_failures) =
        refresh_stored_oauth(config, token_endpoint_override, now.max(0) as u64).await;
    let mut rows = Vec::new();
    let context = ProbeContext {
        client: &client,
        config,
        auth: &auth,
        cache_path: &cache_path,
        refresh,
        endpoint_override,
    };
    for target in account_status_targets(config) {
        rows.push(
            probe_account_row(
                &context,
                &target,
                refresh_failures
                    .get(&(target.provider.clone(), target.account.clone()))
                    .map(String::as_str),
                now,
            )
            .await,
        );
    }
    rows
}

fn refresh_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Rotate every stored OAuth credential that carries a refresh token and is
/// expiring, so status probes run with live tokens and stored credentials
/// stay rotated without an active session. Environment and imported-login
/// credentials are not noel's to rotate and are skipped. Refresh failures
/// are returned per account and surface as that row's note; the probe then
/// still runs with the stored token.
async fn refresh_stored_oauth(
    config: &LoadedConfig,
    token_endpoint_override: Option<(&str, &str)>,
    now: u64,
) -> (AuthData, BTreeMap<(String, String), String>) {
    let client = refresh_http_client();
    let mut failures = BTreeMap::new();
    let mut touched = false;
    for target in account_status_targets(config) {
        if target.source != AccountSource::Stored {
            continue;
        }
        let Some(resolved) =
            auth_for_provider(&config.auth, &target.provider, Some(&target.account))
        else {
            continue;
        };
        let window = crate::oauth_refresh::REFRESH_WINDOW_SECONDS;
        if !crate::oauth_refresh::needs_refresh(&resolved, now, window) {
            continue;
        }
        let outcome = crate::oauth_refresh::refresh_auth_expiring_within(
            &client,
            &config.paths.auth_path,
            &config.auth,
            &target.provider,
            Some(&target.account),
            token_endpoint_override,
            now,
            window,
        )
        .await;
        match outcome {
            // The auth file holds a newer credential than the snapshot,
            // refreshed here or by another process: read it again below.
            Ok(Some(
                crate::oauth_refresh::RefreshOutcome::Refreshed(_)
                | crate::oauth_refresh::RefreshOutcome::Fresh(_),
            )) => touched = true,
            Ok(_) => {}
            Err(error) => {
                failures.insert(
                    (target.provider.clone(), target.account.clone()),
                    error.to_string(),
                );
            }
        }
    }
    let auth = if touched {
        read_auth_file(&config.paths.auth_path).unwrap_or_else(|_| config.auth.clone())
    } else {
        config.auth.clone()
    };
    (auth, failures)
}

/// Per-collection invariants shared by every row probe.
struct ProbeContext<'a> {
    client: &'a reqwest::Client,
    config: &'a LoadedConfig,
    auth: &'a AuthData,
    cache_path: &'a Path,
    refresh: bool,
    endpoint_override: Option<&'a str>,
}

async fn probe_account_row(
    context: &ProbeContext<'_>,
    target: &AccountStatusTarget,
    refresh_failure: Option<&str>,
    now: i64,
) -> AccountStatusRow {
    let ProbeContext {
        client,
        config,
        auth,
        cache_path,
        refresh,
        endpoint_override,
    } = *context;
    let base_row = |auth_state, usage, unsupported, error| AccountStatusRow {
        provider: target.provider.clone(),
        account: target.account.clone(),
        auth_state,
        usage,
        unsupported,
        error,
    };
    let Some(auth) = auth_for_provider(auth, &target.provider, Some(&target.account)) else {
        return base_row(AuthState::Missing, None, false, None);
    };
    let mut auth_state = if is_expired(auth.expires(), now.max(0) as u64) {
        AuthState::Expired
    } else {
        AuthState::Ok
    };
    let base_url = config
        .models
        .iter()
        .find(|model| model.provider == target.provider)
        .and_then(|model| model.base_url.as_deref());
    match get_usage(
        client,
        cache_path,
        UsageRequest {
            provider: &target.provider,
            account: &target.account,
            auth: &auth,
            base_url,
            refresh,
            endpoint_override,
        },
        now,
    )
    .await
    {
        UsageProbeResult::Usage(usage) => base_row(auth_state, Some(usage), false, None),
        UsageProbeResult::Unsupported => base_row(auth_state, None, true, None),
        UsageProbeResult::Failed(reason) => {
            if reason.contains("status 401") {
                auth_state = AuthState::Invalid;
            }
            let note = refresh_failure
                .map(|reason| short_reason_max(reason, 200))
                .unwrap_or_else(|| short_reason(&reason));
            base_row(auth_state, None, false, Some(note))
        }
    }
}

fn short_reason(reason: &str) -> String {
    short_reason_max(reason, 80)
}

fn short_reason_max(reason: &str, max_len: usize) -> String {
    let first_line = reason.lines().next().unwrap_or(reason);
    if first_line.len() > max_len {
        format!("{}…", &first_line[..max_len])
    } else {
        first_line.to_string()
    }
}

fn format_relative_duration(seconds: i64) -> String {
    if seconds <= 0 {
        return "now".to_string();
    }
    let days = seconds / 86_400;
    let hours = seconds % 86_400 / 3_600;
    let minutes = seconds % 3_600 / 60;
    if days > 0 {
        format!("{days}d{hours}h")
    } else if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else {
        format!("{minutes}m")
    }
}

pub fn format_account_status(rows: &[AccountStatusRow], now: i64) -> String {
    if rows.is_empty() {
        return format!(
            "no accounts configured\n\n{}",
            account_howto_lines().join("\n")
        );
    }
    // One table per provider: the columns are the limits that provider's
    // accounts have (5h, weekly, the scoped weekly, balance, resets), so no
    // n/a filler anywhere; one row per account, `!` marks a limit at its
    // threshold, and the resets column shows the soonest binding reset.
    let mut lines = Vec::new();
    let mut providers: Vec<&str> = Vec::new();
    for row in rows {
        if providers.last() != Some(&row.provider.as_str()) {
            providers.push(row.provider.as_str());
        }
    }
    for provider in providers {
        let group: Vec<&AccountStatusRow> =
            rows.iter().filter(|row| row.provider == provider).collect();
        lines.push(provider.to_string());

        // The columns this provider's accounts actually have.
        let has_short = group.iter().any(|row| short_window(row).is_some());
        let weekly_labels = scoped_weekly_labels(&group);
        let has_balance = group.iter().any(|row| {
            row.usage
                .as_ref()
                .and_then(|usage| usage.balance.as_ref())
                .is_some()
        });
        let has_resets = group.iter().any(|row| soonest_reset(row, now).is_some());
        let has_notes = group.iter().any(|row| account_note(row).is_some());

        let mut headers: Vec<String> = Vec::new();
        if has_short {
            headers.push("5h".to_string());
        }
        let weekly_column = group.iter().any(|row| {
            row.usage
                .as_ref()
                .is_some_and(|usage| usage.windows.iter().any(|window| window.label == "weekly"))
        });
        if weekly_column || !weekly_labels.is_empty() {
            headers.push("weekly".to_string());
        }
        for label in &weekly_labels {
            headers.push(label.clone());
        }
        if has_balance {
            headers.push("balance".to_string());
        }
        if has_resets {
            headers.push("resets".to_string());
        }
        let mut header_cells = vec![String::new()];
        header_cells.extend(headers.iter().cloned());
        if has_notes {
            header_cells.push(String::new());
        }

        let mut table: Vec<Vec<String>> = Vec::new();
        for row in &group {
            let auth = row.auth_state.label();
            let name = match row.auth_state {
                AuthState::Ok => row.account.clone(),
                _ => format!("{} ({auth})", row.account),
            };
            let mut cells = vec![name];
            if has_short {
                cells.push(
                    short_window(row)
                        .map(|window| percent_cell(window, false))
                        .unwrap_or_else(|| "-".to_string()),
                );
            }
            if weekly_column || !weekly_labels.is_empty() {
                cells.push(
                    find_window(row, "weekly", None)
                        .map(|window| percent_cell(window, true))
                        .unwrap_or_else(|| "-".to_string()),
                );
            }
            for label in &weekly_labels {
                cells.push(
                    find_window(row, "scoped", Some(label.as_str()))
                        .map(|window| percent_cell(window, true))
                        .unwrap_or_else(|| "-".to_string()),
                );
            }
            if has_balance {
                cells.push(
                    row.usage
                        .as_ref()
                        .and_then(|usage| usage.balance.as_ref())
                        .map(|balance| format!("{:.0} {}", balance.amount, balance.currency))
                        .unwrap_or_else(|| "-".to_string()),
                );
            }
            if has_resets {
                cells.push(
                    soonest_reset(row, now)
                        .map(|at| format_relative_duration(at - now))
                        .unwrap_or_else(|| "-".to_string()),
                );
            }
            if has_notes {
                cells.push(account_note(row).unwrap_or_default());
            }
            table.push(cells);
        }

        // Widths: the account column from names, each limit column from its
        // header (percent cells are fixed-width).
        let mut widths = vec![table.iter().map(|cells| cells[0].len()).max().unwrap_or(0)];
        widths[0] = widths[0].max(2);
        for column in 1..header_cells.len() {
            widths.push(
                header_cells[column].len().max(
                    table
                        .iter()
                        .map(|cells| cells[column].len())
                        .max()
                        .unwrap_or(0),
                ),
            );
        }
        let render = |cells: &[String]| {
            cells
                .iter()
                .enumerate()
                .map(|(column, cell)| {
                    format!(
                        "{cell:<width$}",
                        width = widths.get(column).copied().unwrap_or(0)
                    )
                })
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_string()
        };
        if header_cells.iter().all(|cell| cell.is_empty()) {
            // No limits at all: the account line with its note, if any.
            for cells in &table {
                let note = cells.last().filter(|note| !note.is_empty());
                match note {
                    Some(note) => lines.push(format!("  {}  {note}", cells[0])),
                    None => lines.push(format!("  {}", cells[0])),
                }
            }
        } else {
            lines.push(format!("  {}", render(&header_cells)));
            for cells in &table {
                lines.push(format!("  {}", render(cells)));
            }
        }
    }
    lines.push(String::new());
    lines.push("% used; ! = at its limit".to_string());
    lines.push(String::new());
    lines.extend(account_howto_lines().into_iter().map(String::from));
    lines.join("\n")
}

/// The short (5h/session) window of a usage row, if it has one.
fn short_window(row: &AccountStatusRow) -> Option<&UsageWindow> {
    row.usage
        .as_ref()?
        .windows
        .iter()
        .find(|window| window.label == "5h")
}

/// The distinct scoped-weekly labels across a provider's accounts, in first
/// seen order: `Fable` from `weekly (Fable)`.
fn scoped_weekly_labels(group: &[&AccountStatusRow]) -> Vec<String> {
    let mut labels = Vec::new();
    for row in group {
        for window in row.usage.iter().flat_map(|usage| &usage.windows) {
            if let Some(label) = window
                .label
                .strip_prefix("weekly (")
                .and_then(|rest| rest.strip_suffix(')'))
                && !labels.iter().any(|seen| seen == label)
            {
                labels.push(label.to_string());
            }
        }
    }
    labels
}

fn find_window<'a>(
    row: &'a AccountStatusRow,
    kind: &'static str,
    label: Option<&str>,
) -> Option<&'a UsageWindow> {
    row.usage
        .as_ref()?
        .windows
        .iter()
        .find(|window| match (kind, label) {
            ("weekly", _) => window.label == "weekly",
            ("scoped", Some(label)) => window.label == format!("weekly ({label})"),
            _ => false,
        })
}

/// The soonest reset among a row's windows that is still in the future.
fn soonest_reset(row: &AccountStatusRow, now: i64) -> Option<i64> {
    row.usage
        .as_ref()?
        .windows
        .iter()
        .filter_map(|window| window.resets_at)
        .filter(|at| *at > now)
        .min()
}

/// The account's note: an error, or "no usage endpoint".
fn account_note(row: &AccountStatusRow) -> Option<String> {
    if let Some(note) = &row.error {
        return Some(short_reason(note));
    }
    if row.unsupported {
        return Some("no usage endpoint".to_string());
    }
    None
}

/// A limit's cell: `41%`, `100% !` at its threshold. Weekly cells bold the
/// percent when critical; plain text terminals still read the `!`.
fn percent_cell(window: &UsageWindow, _weekly: bool) -> String {
    let used = window.used_pct.round().clamp(0.0, 100.0) as i64;
    if window.severity.as_deref() == Some("critical") {
        format!("{used}% !")
    } else {
        format!("{used}%")
    }
}

/// The add-and-use hint appended to account status: where another account
/// comes from, and how to switch to one. The TUI's `/accounts`, mid-turn
/// `/accounts`, and `noel accounts status` all show it.
fn account_howto_lines() -> Vec<&'static str> {
    vec![
        "add an account: noel login <provider> --account <name> --api-key <key|env:VAR|->",
        "             or noel login <provider> --account <name>  (OAuth: google, antigravity, openai-codex, anthropic)",
        "in the TUI: /login runs the same flow, /account switches (auto or a named account)",
        "            /logout <provider> [account] removes one",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use noel_config::{AuthCredential, AuthData};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    struct StubServer {
        url: String,
        hits: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    fn spawn_stub(status: u16, body: &'static str) -> StubServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let url = format!("http://{}", listener.local_addr().expect("stub addr"));
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let thread_hits = hits.clone();
        let thread_requests = requests.clone();
        thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                thread_hits.fetch_add(1, Ordering::SeqCst);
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
                thread_requests.lock().expect("requests lock").push(request);
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        StubServer {
            url,
            hits,
            requests,
        }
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

    fn oauth_codex_auth() -> ResolvedAuth {
        ResolvedAuth::ChatGptOAuth {
            access_token: "codex-access".to_string(),
            refresh_token: None,
            expires: 0,
            account_id: Some("account-id".to_string()),
        }
    }

    fn claude_auth() -> ResolvedAuth {
        ResolvedAuth::ClaudeCodeOAuth {
            access_token: "claude-access".to_string(),
            refresh_token: None,
            expires: 0,
        }
    }

    #[test]
    fn origin_of_extracts_scheme_and_host() {
        assert_eq!(
            origin_of("https://api.z.ai/api/coding/paas/v4"),
            Some("https://api.z.ai")
        );
        assert_eq!(
            origin_of("https://open.bigmodel.cn"),
            Some("https://open.bigmodel.cn")
        );
        assert_eq!(origin_of("not-a-url"), None);
    }

    #[test]
    fn parse_codex_usage_normalizes_windows_and_credits() {
        let usage = parse_codex_usage(
            r#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":12,"reset_at":1800000000},"secondary_window":{"used_percent":34.5,"reset_at":1800500000}},"credits":{"has_credits":true,"unlimited":false,"balance":"10.50"}}"#,
            1000,
        )
        .expect("parse codex usage");
        assert_eq!(usage.plan.as_deref(), Some("plus"));
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(usage.windows[0].used_pct, 12.0);
        assert_eq!(usage.windows[0].resets_at, Some(1800000000));
        assert_eq!(usage.windows[1].label, "weekly");
        assert_eq!(
            usage.balance,
            Some(Balance {
                amount: 10.5,
                currency: "USD".to_string()
            })
        );
        assert_eq!(usage.fetched_at, 1000);
    }

    #[test]
    fn parse_codex_usage_tolerates_missing_sections() {
        let usage = parse_codex_usage(r#"{"plan_type":"free"}"#, 1000).expect("parse sparse");
        assert_eq!(usage.plan.as_deref(), Some("free"));
        assert!(usage.windows.is_empty());
        assert_eq!(usage.balance, None);
    }

    #[test]
    fn parse_claude_usage_prefers_limits_array_with_active_and_severity() {
        // The live shape (2026-10): limits[] carries session/weekly_all plus
        // per-model weekly_scoped entries, with is_active and severity.
        let usage = parse_claude_usage(
            r#"{"five_hour":{"utilization":0.0,"resets_at":null},"seven_day":{"utilization":100.0,"resets_at":"2026-10-28T17:00:00.059118+00:00"},"limits":[
                {"kind":"session","group":"session","percent":0,"severity":"normal","resets_at":null,"scope":null,"is_active":false},
                {"kind":"weekly_all","group":"weekly","percent":100,"severity":"critical","resets_at":"2026-10-28T17:00:00.059118+00:00","scope":null,"is_active":true},
                {"kind":"weekly_scoped","group":"weekly","percent":8,"severity":"normal","resets_at":"2026-10-28T17:00:00.059263+00:00","scope":{"model":{"id":null,"display_name":"Fable"},"surface":null},"is_active":false}
            ]}"#,
            1000,
        )
        .expect("parse claude usage");
        assert_eq!(usage.windows.len(), 3);
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(usage.windows[0].used_pct, 0.0);
        assert_eq!(usage.windows[0].active, Some(false));
        assert_eq!(usage.windows[1].label, "weekly");
        assert_eq!(usage.windows[1].used_pct, 100.0);
        assert_eq!(usage.windows[1].active, Some(true));
        assert_eq!(usage.windows[1].severity.as_deref(), Some("critical"));
        assert!(usage.windows[1].resets_at.is_some());
        assert_eq!(usage.windows[2].label, "weekly (Fable)");
        assert_eq!(usage.windows[2].used_pct, 8.0);
        assert_eq!(usage.windows[2].active, Some(false));
    }

    #[test]
    fn parse_claude_usage_falls_back_to_legacy_windows() {
        let usage = parse_claude_usage(
            r#"{"five_hour":{"utilization":42.0,"resets_at":"2027-11-24T15:00:00Z"},"seven_day":{"utilization":8.0,"resets_at":null}}"#,
            1000,
        )
        .expect("parse claude usage");
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(usage.windows[0].used_pct, 42.0);
        assert_eq!(usage.windows[0].active, None);
    }

    #[test]
    fn parse_claude_usage_normalizes_utilization_windows() {
        let usage = parse_claude_usage(
            r#"{"five_hour":{"utilization":42.0,"resets_at":"2027-11-24T15:00:00Z"},"seven_day":{"utilization":8.0,"resets_at":"2027-11-30T00:00:00.000Z"}}"#,
            1000,
        )
        .expect("parse claude usage");
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(usage.windows[0].used_pct, 42.0);
        assert!(usage.windows[0].resets_at.is_some());
        assert_eq!(usage.windows[1].label, "weekly");
        assert!(usage.windows[1].resets_at.is_some());
    }

    #[test]
    fn parse_zai_usage_maps_limit_types() {
        let usage = parse_zai_usage(
            r#"{"code":200,"msg":"ok","data":{"limits":[{"type":"TIME_LIMIT","percentage":12,"next_reset_time":1800000000000},{"type":"TOKENS_LIMIT","percentage":34,"next_reset_time":1800500000000,"usage":20000000}]}}"#,
            1000,
        )
        .expect("parse zai usage");
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(usage.windows[0].used_pct, 12.0);
        assert_eq!(usage.windows[0].resets_at, Some(1800000000));
        assert_eq!(usage.windows[1].label, "weekly");
        assert_eq!(usage.windows[1].resets_at, Some(1800500000));
    }

    #[test]
    fn parse_zai_usage_handles_credit_limit_windows() {
        let usage = parse_zai_usage(
            r#"{"code":200,"data":{"level":"max","limits":[
                {"type":"CREDIT_LIMIT","unit":3,"number":5,"usage":28000,"currentValue":335,"remaining":27664,"percentage":1,"nextResetTime":1790148374072},
                {"type":"CREDIT_LIMIT","unit":6,"number":1,"usage":140000,"currentValue":113681,"remaining":26318,"percentage":81,"nextResetTime":1790569993976}]}}"#,
            1000,
        )
        .expect("parse zai credit usage");
        assert_eq!(usage.plan.as_deref(), Some("max"));
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(usage.windows[0].used_pct, 1.0);
        assert_eq!(usage.windows[0].resets_at, Some(1790148374));
        assert_eq!(usage.windows[1].label, "weekly");
        assert_eq!(usage.windows[1].used_pct, 81.0);
        assert_eq!(usage.windows[1].resets_at, Some(1790569993));
    }

    #[test]
    fn parse_balance_variants() {
        let moonshot = parse_moonshot_balance(
            r#"{"code":0,"data":{"cash_balance":"12.34","voucher_balance":"0.50"}}"#,
            1000,
        )
        .expect("moonshot");
        assert_eq!(
            moonshot.balance,
            Some(Balance {
                amount: 12.34,
                currency: "CNY".to_string()
            })
        );

        let openrouter =
            parse_openrouter_credits(r#"{"data":{"total_credits":10.0,"total_usage":2.5}}"#, 1000)
                .expect("openrouter");
        assert_eq!(
            openrouter.balance,
            Some(Balance {
                amount: 7.5,
                currency: "USD".to_string()
            })
        );

        let deepseek = parse_deepseek_balance(
            r#"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"20.00"},{"currency":"USD","total_balance":"5.00"}]}"#,
            1000,
        )
        .expect("deepseek");
        assert_eq!(
            deepseek.balance,
            Some(Balance {
                amount: 5.0,
                currency: "USD".to_string()
            })
        );
    }

    #[test]
    fn parse_copilot_usage_reads_plan_leniently() {
        let usage = parse_copilot_usage(r#"{"plan":"individual_pro","quota_snapshots":{}}"#, 1000)
            .expect("copilot");
        assert_eq!(usage.plan.as_deref(), Some("individual_pro"));
        let sparse = parse_copilot_usage(r#"{"login":"octocat"}"#, 1000).expect("sparse");
        assert_eq!(sparse.plan, None);
    }

    #[tokio::test]
    async fn probe_codex_sends_oauth_headers() {
        let stub = spawn_stub(
            200,
            r#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":5,"reset_at":1800000000}}}"#,
        );
        let client = usage_http_client();
        let result = probe(
            &client,
            "openai-codex",
            &oauth_codex_auth(),
            None,
            Some(&stub.url),
            1000,
        )
        .await;

        assert!(matches!(result, UsageProbeResult::Usage(_)));
        let requests = stub.requests.lock().expect("requests lock");
        let request = &requests[0];
        assert!(request.starts_with("GET / HTTP/1.1"), "{request}");
        assert!(
            request.contains("authorization: Bearer codex-access"),
            "{request}"
        );
        assert!(
            request.contains("chatgpt-account-id: account-id"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn probe_claude_sends_oauth_beta_header() {
        let stub = spawn_stub(
            200,
            r#"{"five_hour":{"utilization":10.0,"resets_at":"2027-11-24T15:00:00Z"}}"#,
        );
        let client = usage_http_client();
        let result = probe(
            &client,
            "anthropic",
            &claude_auth(),
            None,
            Some(&stub.url),
            1000,
        )
        .await;

        assert!(matches!(result, UsageProbeResult::Usage(_)));
        let requests = stub.requests.lock().expect("requests lock");
        let request = &requests[0];
        assert!(
            request.contains("authorization: Bearer claude-access"),
            "{request}"
        );
        assert!(
            request.contains("anthropic-beta: oauth-2025-04-20"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn probe_zai_enforces_origin_allowlist() {
        let stub = spawn_stub(200, r#"{"code":200,"data":{"limits":[]}}"#);
        let client = usage_http_client();
        let auth = ResolvedAuth::ApiKey("zai-key".to_string());

        let blocked = probe(
            &client,
            "zai-coding",
            &auth,
            Some("https://evil.example.com/v4"),
            None,
            1000,
        )
        .await;
        assert_eq!(blocked, UsageProbeResult::Unsupported);

        let allowed = probe(
            &client,
            "zai-coding",
            &auth,
            Some("https://api.z.ai/api/coding/paas/v4"),
            Some(&stub.url),
            1000,
        )
        .await;
        assert!(matches!(allowed, UsageProbeResult::Usage(_)));
        let requests = stub.requests.lock().expect("requests lock");
        assert!(
            requests[0].contains("authorization: Bearer zai-key"),
            "{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn probe_api_key_balance_providers_and_unsupported() {
        let stub = spawn_stub(200, r#"{"data":{"total_credits":10.0,"total_usage":2.5}}"#);
        let client = usage_http_client();
        let auth = ResolvedAuth::ApiKey("or-key".to_string());

        let result = probe(&client, "openrouter", &auth, None, Some(&stub.url), 1000).await;
        match result {
            UsageProbeResult::Usage(usage) => assert_eq!(
                usage.balance,
                Some(Balance {
                    amount: 7.5,
                    currency: "USD".to_string()
                })
            ),
            other => panic!("expected usage, got {other:?}"),
        }
        let captured = stub.requests.lock().expect("requests lock").clone();
        assert!(
            captured[0].contains("authorization: Bearer or-key"),
            "{}",
            captured[0]
        );

        assert_eq!(
            probe(&client, "xai", &auth, None, None, 1000).await,
            UsageProbeResult::Unsupported
        );
        assert_eq!(
            probe(&client, "google", &auth, None, None, 1000).await,
            UsageProbeResult::Unsupported
        );
        assert_eq!(
            probe(&client, "openrouter", &claude_auth(), None, None, 1000).await,
            UsageProbeResult::Unsupported
        );
    }

    #[tokio::test]
    async fn get_usage_caches_within_ttl() {
        let root = test_dir("noel-cli-usage-cache-ttl");
        let cache_path = root.join("usage-cache.json");
        let stub = spawn_stub(
            200,
            r#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":5,"reset_at":1800000000}}}"#,
        );
        let client = usage_http_client();
        let auth = oauth_codex_auth();

        let first = get_usage(
            &client,
            &cache_path,
            UsageRequest {
                provider: "openai-codex",
                account: "default",
                auth: &auth,
                base_url: None,
                refresh: false,
                endpoint_override: Some(&stub.url),
            },
            1_000,
        )
        .await;
        assert!(matches!(first, UsageProbeResult::Usage(_)));
        assert_eq!(stub.hits.load(Ordering::SeqCst), 1);

        let second = get_usage(
            &client,
            &cache_path,
            UsageRequest {
                provider: "openai-codex",
                account: "default",
                auth: &auth,
                base_url: None,
                refresh: false,
                endpoint_override: Some(&stub.url),
            },
            1_000 + USAGE_CACHE_TTL_SECONDS - 1,
        )
        .await;
        assert!(matches!(second, UsageProbeResult::Usage(_)));
        assert_eq!(stub.hits.load(Ordering::SeqCst), 1);

        let third = get_usage(
            &client,
            &cache_path,
            UsageRequest {
                provider: "openai-codex",
                account: "default",
                auth: &auth,
                base_url: None,
                refresh: false,
                endpoint_override: Some(&stub.url),
            },
            1_000 + USAGE_CACHE_TTL_SECONDS,
        )
        .await;
        assert!(matches!(third, UsageProbeResult::Usage(_)));
        assert_eq!(stub.hits.load(Ordering::SeqCst), 2);

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn get_usage_falls_back_to_stale_cache_on_failure() {
        let root = test_dir("noel-cli-usage-stale");
        let cache_path = root.join("usage-cache.json");
        let stub = spawn_stub(
            200,
            r#"{"five_hour":{"utilization":33.0,"resets_at":"2027-11-24T15:00:00Z"}}"#,
        );
        let client = usage_http_client();
        let auth = claude_auth();

        let first = get_usage(
            &client,
            &cache_path,
            UsageRequest {
                provider: "anthropic",
                account: "default",
                auth: &auth,
                base_url: None,
                refresh: false,
                endpoint_override: Some(&stub.url),
            },
            1_000,
        )
        .await;
        let UsageProbeResult::Usage(fresh) = first else {
            panic!("expected usage");
        };
        assert_eq!(fresh.windows[0].used_pct, 33.0);

        let rate_limited = spawn_stub(429, r#"{"error":"rate limited"}"#);
        let second = get_usage(
            &client,
            &cache_path,
            UsageRequest {
                provider: "anthropic",
                account: "default",
                auth: &auth,
                base_url: None,
                refresh: true,
                endpoint_override: Some(&rate_limited.url),
            },
            5_000,
        )
        .await;
        let UsageProbeResult::Usage(stale) = second else {
            panic!("expected stale cache fallback");
        };
        assert_eq!(stale.windows[0].used_pct, 33.0);
        assert_eq!(stale.fetched_at, 1_000);
        assert_eq!(rate_limited.hits.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn get_usage_reports_failure_without_cache() {
        let root = test_dir("noel-cli-usage-failed");
        let cache_path = root.join("usage-cache.json");
        let stub = spawn_stub(429, r#"{"error":"rate limited"}"#);
        let client = usage_http_client();
        let auth = claude_auth();

        let result = get_usage(
            &client,
            &cache_path,
            UsageRequest {
                provider: "anthropic",
                account: "default",
                auth: &auth,
                base_url: None,
                refresh: false,
                endpoint_override: Some(&stub.url),
            },
            1_000,
        )
        .await;
        match result {
            UsageProbeResult::Failed(reason) => assert!(reason.contains("429"), "{reason}"),
            other => panic!("expected failure, got {other:?}"),
        }
        assert!(!cache_path.exists());

        let _ = std::fs::remove_dir_all(root);
    }

    fn status_test_config(root: &Path, auth: AuthData) -> LoadedConfig {
        let agent_dir = root.join("agent");
        LoadedConfig {
            paths: noel_config::ConfigPaths {
                cwd: root.to_path_buf(),
                session_dir: agent_dir.join("sessions"),
                settings_path: agent_dir.join("settings.json"),
                project_settings_path: root.join(".noel/settings.json"),
                auth_path: agent_dir.join("auth.json"),
                models_path: agent_dir.join("models.json"),
                model_cache_path: agent_dir.join("model-cache.json"),
                keybindings_path: agent_dir.join("keybindings.json"),
                agent_dir,
            },
            settings: noel_config::Settings::default(),
            auth,
            models: Vec::new(),
            model_scope: Vec::new(),
            image_models: Vec::new(),
            keybindings: Vec::new(),
            context_files: Vec::new(),
            extensions: Vec::new(),
            skills: Vec::new(),
            agents: Vec::new(),
            mcp_servers: Vec::new(),
            prompt_templates: Vec::new(),
            themes: Vec::new(),
            diagnostics: Vec::new(),
            system_prompt: None,
            append_system_prompt: Vec::new(),
        }
    }

    fn status_row(
        provider: &str,
        account: &str,
        auth_state: AuthState,
        usage: Option<AccountUsage>,
        unsupported: bool,
        error: Option<&str>,
    ) -> AccountStatusRow {
        AccountStatusRow {
            provider: provider.to_string(),
            account: account.to_string(),
            auth_state,
            usage,
            unsupported,
            error: error.map(str::to_string),
        }
    }

    #[test]
    fn format_account_status_groups_by_provider_with_limit_columns() {
        let now = 1_799_996_880;
        let rows = vec![
            status_row(
                "anthropic",
                "code@noeljackson.com",
                AuthState::Ok,
                Some(AccountUsage {
                    plan: None,
                    windows: vec![
                        UsageWindow {
                            label: "5h".to_string(),
                            used_pct: 41.0,
                            resets_at: Some(now + 10_800),
                            active: Some(false),
                            severity: Some("normal".to_string()),
                        },
                        UsageWindow {
                            label: "weekly".to_string(),
                            used_pct: 100.0,
                            resets_at: Some(now + 133_200),
                            active: Some(true),
                            severity: Some("critical".to_string()),
                        },
                        UsageWindow {
                            label: "weekly (Fable)".to_string(),
                            used_pct: 0.0,
                            resets_at: Some(now + 133_200),
                            active: Some(false),
                            severity: Some("normal".to_string()),
                        },
                    ],
                    balance: None,
                    fetched_at: now - 60,
                }),
                false,
                None,
            ),
            status_row(
                "anthropic",
                "claude-import",
                AuthState::Expired,
                Some(AccountUsage {
                    plan: None,
                    windows: vec![UsageWindow {
                        label: "5h".to_string(),
                        used_pct: 42.0,
                        resets_at: None,
                        active: None,
                        severity: None,
                    }],
                    balance: None,
                    fetched_at: now - 60,
                }),
                false,
                None,
            ),
            status_row(
                "openai-codex",
                "codex-import",
                AuthState::Ok,
                Some(AccountUsage {
                    plan: None,
                    windows: vec![UsageWindow {
                        label: "5h".to_string(),
                        used_pct: 8.0,
                        resets_at: Some(now + 573_000),
                        active: None,
                        severity: None,
                    }],
                    balance: Some(Balance {
                        amount: 62500.0,
                        currency: "USD".to_string(),
                    }),
                    fetched_at: now - 60,
                }),
                false,
                None,
            ),
            status_row("kimi-coding", "env", AuthState::Ok, None, true, None),
            status_row(
                "openrouter",
                "env",
                AuthState::Invalid,
                None,
                false,
                Some("status 401: unauthorized"),
            ),
        ];

        let output = format_account_status(&rows, now);
        let lines: Vec<&str> = output.lines().collect();
        // anthropic: header carries the scoped column; rows align under it.
        assert_eq!(lines[0], "anthropic");
        let header = lines[1];
        assert!(header.contains("5h"));
        assert!(header.contains("weekly"));
        assert!(header.contains("Fable"));
        assert!(header.contains("resets"));
        assert!(lines[2].contains("code@noeljackson.com"));
        assert!(lines[2].contains("41%"));
        assert!(lines[2].contains("100% !"));
        // Non-ok auth appears beside the name.
        assert!(lines
            .iter()
            .any(|line| line.contains("claude-import (expired)")));
        // A missing window in a row is a dash, not a shift.
        let import = lines.iter().find(|l| l.contains("claude-import")).unwrap();
        assert!(import.contains("42%"));
        // Balance formats compactly under its own column.
        assert!(output.contains("62500 USD"));
        // No-endpoint providers say so on the account line.
        assert!(output.contains("env  no usage endpoint"));
        // Errors land beside the account.
        assert!(output.contains("env (invalid)"));
        assert!(output.contains("status 401: unauthorized"));
    }

    #[test]
    fn format_relative_duration_formats_compactly() {
        assert_eq!(format_relative_duration(0), "now");
        assert_eq!(format_relative_duration(-5), "now");
        assert_eq!(format_relative_duration(540), "9m");
        assert_eq!(format_relative_duration(3_120), "52m");
        assert_eq!(format_relative_duration(11_520), "3h12m");
        assert_eq!(format_relative_duration(503_120), "5d19h");
    }

    #[tokio::test]
    async fn collect_account_status_covers_stored_and_env_accounts() {
        let root = test_dir("noel-cli-accounts-status");
        let saved = std::env::var("OPENROUTER_API_KEY").ok();
        // Test setup: the environment is process-wide, and writing it is unsafe since Rust 2024 while another thread may read it.
        unsafe { std::env::set_var("OPENROUTER_API_KEY", "or-env-key") };

        let mut auth = AuthData::default();
        auth.insert(
            "faux",
            "work",
            AuthCredential::ApiKey {
                key: "faux-key".to_string(),
            },
        );
        let mut config = status_test_config(&root, auth);
        for (provider, id) in [("faux", "echo"), ("openrouter", "or-model")] {
            config.models.push(noel_config::ModelDefinition {
                context_window: None,
                provider: provider.to_string(),
                id: id.to_string(),
                name: None,
                api: noel_config::ProviderApi::Faux,
                base_url: None,
                ..noel_config::ModelDefinition::default()
            });
        }
        let stub = spawn_stub(200, r#"{"data":{"total_credits":10.0,"total_usage":2.5}}"#);

        let rows = collect_account_status(&config, false, Some(&stub.url), None, 1_000).await;
        assert_eq!(rows.len(), 2);
        let faux_row = rows
            .iter()
            .find(|row| row.provider == "faux")
            .expect("faux row");
        assert_eq!(faux_row.account, "work");
        assert_eq!(faux_row.auth_state, AuthState::Ok);
        assert!(faux_row.unsupported);

        let env_row = rows
            .iter()
            .find(|row| row.provider == "openrouter")
            .expect("openrouter row");
        assert_eq!(env_row.account, "env");
        assert_eq!(env_row.auth_state, AuthState::Ok);
        let usage = env_row.usage.as_ref().expect("env row usage");
        assert_eq!(
            usage.balance,
            Some(Balance {
                amount: 7.5,
                currency: "USD".to_string()
            })
        );
        assert_eq!(stub.hits.load(Ordering::SeqCst), 1);

        let cached = collect_account_status(&config, false, Some(&stub.url), None, 1_100).await;
        assert_eq!(cached.len(), 2);
        assert_eq!(stub.hits.load(Ordering::SeqCst), 1);

        let refreshed = collect_account_status(&config, true, Some(&stub.url), None, 1_100).await;
        assert_eq!(refreshed.len(), 2);
        assert_eq!(stub.hits.load(Ordering::SeqCst), 2);

        match saved {
            // Test setup: the environment is process-wide, and writing it is unsafe since Rust 2024 while another thread may read it.
            Some(value) => unsafe { std::env::set_var("OPENROUTER_API_KEY", value) },
            // Test setup: the environment is process-wide, and writing it is unsafe since Rust 2024 while another thread may read it.
            None => unsafe { std::env::remove_var("OPENROUTER_API_KEY") },
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn collect_account_status_rotates_expiring_stored_oauth() {
        let root = test_dir("noel-cli-accounts-refresh");
        let auth_path = root.join("agent").join("auth.json");
        std::fs::create_dir_all(root.join("agent")).expect("create agent dir");
        let mut auth = AuthData::default();
        auth.insert(
            "anthropic",
            "work",
            AuthCredential::OAuth {
                access_token: "stale-access".to_string(),
                refresh_token: Some("stale-refresh".to_string()),
                expires: 900,
                account_id: None,
            },
        );
        std::fs::write(
            &auth_path,
            format!("{}\n", serde_json::to_string_pretty(&auth).unwrap()),
        )
        .expect("write auth file");
        let config = status_test_config(&root, auth);

        let token_stub = spawn_stub(
            200,
            r#"{"access_token":"fresh-access","refresh_token":"fresh-refresh","expires_in":3600}"#,
        );
        let usage_stub = spawn_stub(
            200,
            r#"{"five_hour":{"utilization":10.0,"resets_at":"2027-11-24T15:00:00Z"}}"#,
        );

        let rows = collect_account_status(
            &config,
            true,
            Some(&usage_stub.url),
            Some((&token_stub.url, "test-client")),
            1_000,
        )
        .await;

        let row = rows
            .iter()
            .find(|row| row.provider == "anthropic" && row.account == "work")
            .expect("stored anthropic row");
        assert_eq!(row.auth_state, AuthState::Ok, "note: {:?}", row.error);
        assert!(row.usage.is_some(), "note: {:?}", row.error);

        let token_requests = token_stub.requests.lock().expect("token requests");
        assert_eq!(token_requests.len(), 1, "one refresh request");
        assert!(
            token_requests[0].contains("grant_type=refresh_token"),
            "{}",
            token_requests[0]
        );
        drop(token_requests);

        let usage_requests = usage_stub.requests.lock().expect("usage requests");
        assert!(
            usage_requests
                .iter()
                .any(|request| request.contains("authorization: Bearer fresh-access")),
            "probe must use the rotated token: {usage_requests:?}"
        );
        drop(usage_requests);

        let persisted: AuthData =
            serde_json::from_str(&std::fs::read_to_string(&auth_path).unwrap())
                .expect("persisted auth parses");
        match persisted.credential("anthropic", "work") {
            Some(AuthCredential::OAuth {
                access_token,
                refresh_token,
                expires,
                ..
            }) => {
                assert_eq!(access_token, "fresh-access");
                assert_eq!(refresh_token.as_deref(), Some("fresh-refresh"));
                assert_eq!(*expires, 4_600);
            }
            other => panic!("expected persisted oauth credential, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn collect_account_status_reports_refresh_failure() {
        let root = test_dir("noel-cli-accounts-refresh-failure");
        let auth_path = root.join("agent").join("auth.json");
        std::fs::create_dir_all(root.join("agent")).expect("create agent dir");
        let mut auth = AuthData::default();
        auth.insert(
            "anthropic",
            "work",
            AuthCredential::OAuth {
                access_token: "stale-access".to_string(),
                refresh_token: Some("revoked-refresh".to_string()),
                expires: 900,
                account_id: None,
            },
        );
        std::fs::write(
            &auth_path,
            format!("{}\n", serde_json::to_string_pretty(&auth).unwrap()),
        )
        .expect("write auth file");
        let config = status_test_config(&root, auth);

        let token_stub = spawn_stub(400, r#"{"error":"invalid_grant"}"#);
        let usage_stub = spawn_stub(
            401,
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
        );

        let rows = collect_account_status(
            &config,
            true,
            Some(&usage_stub.url),
            Some((&token_stub.url, "test-client")),
            1_000,
        )
        .await;

        let row = rows
            .iter()
            .find(|row| row.provider == "anthropic" && row.account == "work")
            .expect("stored anthropic row");
        assert_eq!(row.auth_state, AuthState::Invalid);
        let note = row.error.as_deref().expect("refresh failure note");
        assert!(note.contains("invalid_grant"), "note: {note}");
        assert!(note.contains("claude login"), "note: {note}");
        assert_eq!(token_stub.hits.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(root);
    }
}
