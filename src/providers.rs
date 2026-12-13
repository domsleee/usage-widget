//! Fetches usage for each service using credentials already stored by the
//! corresponding CLI (gh, Claude Code, Codex). The only thing persisted is
//! Claude's last API response, rate-limit backoff and renewal date (see `ClaudeState`).

use crate::config::Config;
use crate::timeutil::{age, now_unix, parse_rfc3339, until};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const UA: &str = "usage-widget/1.0 (+https://github.com/pepsi-enjoyer/usage-widget)";

/// Copilot premium-request credits: 50,000 credits = $500.
const COPILOT_USD_PER_CREDIT: f64 = 500.0 / 50_000.0;
/// Codex workspace spend credits: 12,500 credits = $500.
pub(crate) const CODEX_USD_PER_CREDIT: f64 = 500.0 / 12_500.0;
/// Cheapest Codex model, for the headless run that refreshes its token.
const CODEX_REFRESH_MODEL: &str = "gpt-6-luna";
/// How long a headless CLI run may take before it is given up on.
const HEADLESS_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Copilot,
    Claude,
    Codex,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Self::Copilot, Self::Claude, Self::Codex];

    pub fn name(self) -> &'static str {
        match self {
            Provider::Copilot => "Copilot",
            Provider::Claude => "Claude",
            Provider::Codex => "Codex",
        }
    }

    /// Three-letter tag for the minimized view.
    pub fn short_name(self) -> &'static str {
        match self {
            Provider::Copilot => "COP",
            Provider::Claude => "CLD",
            Provider::Codex => "CDX",
        }
    }

    pub fn usage_url(self) -> Option<&'static str> {
        match self {
            Provider::Copilot => Some("https://github.com/settings/copilot/features"),
            Provider::Claude => Some("https://claude.ai/settings/usage"),
            Provider::Codex => Some("https://chatgpt.com/settings/usage?tab=overview"),
        }
    }

    /// Whether the token comes from a CLI that only refreshes it while it runs,
    /// which `refresh_token` can make it do. `gh auth token` does not expire.
    pub fn refreshes_token(self) -> bool {
        matches!(self, Provider::Claude | Provider::Codex)
    }

    /// Runs a one-line headless prompt on the CLI's cheapest model, so it
    /// refreshes its token and writes it back for the next fetch to pick up.
    /// This spends a little usage, so it is only done when asked for.
    pub fn refresh_token(self) -> Result<(), String> {
        match self {
            Provider::Copilot => Err("the gh token does not expire".into()),
            Provider::Claude => refresh_claude_token(),
            Provider::Codex => {
                // The user config is skipped so a costly default model or effort
                // and MCP servers are not used for it.
                let run = |model: &[&str]| {
                    let mut args = vec![
                        "exec",
                        "--skip-git-repo-check",
                        "--ephemeral",
                        "--ignore-user-config",
                        "--ignore-rules",
                        "--sandbox",
                        "read-only",
                        "-c",
                        "model_reasoning_effort=\"low\"",
                    ];
                    args.extend(model);
                    args.push("Reply with ok.");
                    run_headless("codex", &args)
                };
                // Once that model is retired, the default one still refreshes.
                run(&["-m", CODEX_REFRESH_MODEL]).or_else(|_| run(&[]))
            }
        }
    }

    pub fn fetch(self, config: &Config) -> Result<Usage, FetchError> {
        match self {
            Provider::Copilot => copilot(),
            Provider::Claude => claude(&config.claude),
            Provider::Codex => codex(config.codex.estimate),
        }
    }
}

fn refresh_claude_token() -> Result<(), String> {
    refresh_claude_token_with(claude_credentials, || {
        run_headless(
            "claude",
            &[
                "-p",
                "--model",
                "haiku",
                "--effort",
                "low",
                "--max-turns",
                "1",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--tools",
                "",
                "--disable-slash-commands",
                "--setting-sources",
                "",
                "--system-prompt",
                "Reply with ok.",
                "ok",
            ],
        )
    })
}

fn refresh_claude_token_with(
    mut credentials: impl FnMut() -> Result<Value, FetchError>,
    run: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let before = credentials().ok();
    let result = run();
    // Claude can renew the credentials before the prompt fails at the usage cap.
    // A new, unexpired token is a successful refresh even when that prompt fails.
    result.or_else(|error| {
        if claude_token_refreshed(before.as_ref(), credentials().ok().as_ref(), now_unix()) {
            Ok(())
        } else {
            Err(error)
        }
    })
}

fn claude_token_refreshed(before: Option<&Value>, after: Option<&Value>, now: i64) -> bool {
    let Some(after) = after.map(|c| &c["claudeAiOauth"]) else {
        return false;
    };
    let Ok(token) = claude_access_token(after, now) else {
        return false;
    };
    let before = before.map(|c| &c["claudeAiOauth"]);
    !token.is_empty()
        && i64_of(&after["expiresAt"]).is_some_and(|ms| ms / 1000 > now)
        && before.is_none_or(|b| {
            b["accessToken"].as_str() != Some(token) || b["expiresAt"] != after["expiresAt"]
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// Amount in whole currency units.
    Dollars,
    /// Only a percentage is known.
    Percent,
}

#[derive(Serialize)]
pub struct Usage {
    /// Personal subscriptions use percent windows in the compact header.
    pub personal: bool,
    /// Subscription name, e.g. "Max 5x" or "Enterprise".
    pub plan: Option<String>,
    /// When the plan renews or its quota resets.
    pub cycle: Option<Cycle>,
    /// Caveat about the data, e.g. that it is old because of rate limiting.
    pub note: Option<String>,
    /// Labels of meters whose values include a local estimate (see `estimate`).
    pub estimated: Vec<String>,
    /// Only a tooltip or the usage command needs to read the local transcripts.
    #[serde(skip)]
    pub api_spend: Option<SpendQuery>,
    pub meters: Vec<Meter>,
}

/// A weekly reset and its local price reader. Creating this does no file I/O.
#[derive(Clone, Copy)]
pub struct SpendQuery {
    window: i64,
    read: fn(i64) -> Option<f64>,
}

impl SpendQuery {
    pub fn for_week(meters: &[Meter], read: fn(i64) -> Option<f64>) -> Option<Self> {
        let window = meters
            .iter()
            .find(|m| m.unit == Unit::Percent && m.label.as_deref() == Some("week"))?
            .resets_at?;
        Some(Self { window, read })
    }

    pub fn run(self) -> Option<f64> {
        (self.read)(self.window)
    }
}

/// A billing-cycle boundary; `verb` is "renews", "resets" or "ends".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cycle {
    pub verb: String,
    pub at: i64,
    #[serde(default)]
    pub date_only: bool,
}

impl Cycle {
    pub fn countdown(&self, today: chrono::NaiveDate) -> String {
        if self.date_only {
            let date = chrono::DateTime::from_timestamp(self.at, 0)
                .unwrap_or_default()
                .with_timezone(&chrono::Local)
                .date_naive();
            let days = (date - today).num_days();
            if days == 0 {
                "today".into()
            } else if days > 0 {
                format!("{days}d")
            } else {
                "date passed".into()
            }
        } else {
            crate::timeutil::until_short(self.at)
        }
    }

    pub fn when(&self) -> String {
        if self.date_only {
            chrono::DateTime::from_timestamp(self.at, 0)
                .unwrap_or_default()
                .with_timezone(&chrono::Local)
                .format("%a %d %b %Y")
                .to_string()
        } else {
            crate::timeutil::local_when(self.at)
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Meter {
    /// Optional sub-label when a provider has more than one meter (e.g. "5h", "week").
    pub label: Option<String>,
    pub used: f64,
    pub total: f64,
    pub unit: Unit,
    /// Unix timestamp when a rolling window (5h, week) resets. Monthly spend leaves this unset.
    pub resets_at: Option<i64>,
}

/// Monthly spend without rolling usage windows, including uncapped accounts.
pub fn spend_meter(meters: &[Meter]) -> Option<&Meter> {
    match meters {
        [m] if m.unit == Unit::Dollars && m.label.is_none() => Some(m),
        _ => None,
    }
}

impl Meter {
    pub fn fraction(&self) -> f32 {
        if self.total <= 0.0 {
            return 0.0;
        }
        (self.used / self.total).clamp(0.0, 1.0) as f32
    }

    pub fn percent(&self) -> f64 {
        if self.total <= 0.0 {
            0.0
        } else {
            (self.used / self.total * 100.0).clamp(0.0, 100.0)
        }
    }

    pub fn summary(&self) -> String {
        match self.unit {
            Unit::Dollars => format!("${} / ${}", money(self.used), money(self.total)),
            Unit::Percent => format!("{:.0}%", self.used),
        }
    }
}

/// Formats a dollar amount with thousands separators; cents only when non-zero.
pub fn money(v: f64) -> String {
    let cents_total = (v * 100.0).round() as i64;
    let whole = cents_total / 100;
    let cents = cents_total % 100;
    let mut w = whole.abs().to_string();
    let mut out = String::new();
    while w.len() > 3 {
        let tail = w.split_off(w.len() - 3);
        out = format!(",{tail}{out}");
    }
    let whole_s = format!("{w}{out}");
    if cents == 0 {
        whole_s
    } else {
        format!("{whole_s}.{cents:02}")
    }
}

// ---------------------------------------------------------------------------
// HTTP plumbing
// ---------------------------------------------------------------------------

/// The OS TLS stack (SChannel on Windows) trusting the OS certificate store, so
/// corporate TLS-inspecting proxies whose root is installed there just work.
pub fn tls() -> ureq::tls::TlsConfig {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build()
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(tls())
        .timeout_global(Some(Duration::from_secs(25)))
        .http_status_as_error(false)
        .user_agent(UA)
        .build()
        .into()
}

fn get_json(url: &str, headers: &[(&str, &str)]) -> Result<(u16, Value), FetchError> {
    get_json_retry(url, headers).map(|(status, json, _)| (status, json))
}

/// Like `get_json`, plus the `Retry-After` seconds when the server sends them.
fn get_json_retry(
    url: &str,
    headers: &[(&str, &str)],
) -> Result<(u16, Value, Option<i64>), FetchError> {
    let mut req = agent().get(url).header("Accept", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req
        .call()
        .map_err(|e| FetchError::new(Problem::Connection, format!("request failed: {e}")))?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok());
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| FetchError::new(Problem::Connection, format!("read failed: {e}")))?;
    let json = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    Ok((status, json, retry_after))
}

/// Stops a console window flashing up when a CLI is run from the windowless exe.
fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Runs a CLI with no window or input, and fails with the last line it wrote to
/// stderr if it does not succeed within `HEADLESS_TIMEOUT`.
fn run_headless(program: &str, args: &[&str]) -> Result<(), String> {
    let spawn = |program: &str| {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        no_window(&mut cmd);
        cmd.spawn()
    };
    // npm installs the CLIs as .cmd shims, which Command does not look for.
    let mut child = spawn(program)
        .or_else(|_| spawn(&format!("{program}.cmd")))
        .map_err(|e| format!("could not run {program}: {e}"))?;
    // Read on another thread so a chatty CLI cannot fill the pipe and stall.
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut text);
        }
        text
    });

    let status = wait_for_cli(&mut child, program, Instant::now() + HEADLESS_TIMEOUT)?;
    if status.success() {
        return Ok(());
    }
    let text = reader.join().unwrap_or_default();
    Err(match text.lines().rev().find(|l| !l.trim().is_empty()) {
        Some(line) => format!("{program} failed: {}", line.trim()),
        None => format!("{program} failed ({status})"),
    })
}

fn wait_for_cli(
    child: &mut std::process::Child,
    program: &str,
    deadline: Instant,
) -> Result<std::process::ExitStatus, String> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            // The reader is left behind: a process the shim started may still
            // hold the pipe open.
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out"));
            }
            Err(e) => return Err(format!("{program} did not finish: {e}")),
        }
    }
}

fn home() -> Result<PathBuf, String> {
    std::env::home_dir().ok_or_else(|| "cannot resolve home directory".to_string())
}

/// A missing file means the CLI was never logged in here, so the service is
/// reported as not available, with `hint` saying how to set it up.
fn read_json_file(path: &PathBuf, hint: &str) -> Result<Value, FetchError> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            FetchError::new(
                Problem::NotAvailable,
                format!("{} not found; {hint}", path.display()),
            )
        } else {
            FetchError::new(
                Problem::Other,
                format!("cannot read {}: {e}", path.display()),
            )
        }
    })?;
    serde_json::from_str(&text).map_err(|e| {
        FetchError::new(
            Problem::Other,
            format!("bad JSON in {}: {e}", path.display()),
        )
    })
}

fn f64_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn i64_of(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Reads the `exp` claim from a JWT without verifying it.
fn jwt_exp(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    i64_of(&v["exp"])
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// What went wrong reading a service, shown in short on the widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The service is not set up on this machine (no login or no subscription).
    NotAvailable,
    TokenExpired,
    TokenRejected,
    RateLimited,
    Connection,
    /// The service answered with an unexpected HTTP status.
    Service,
    /// The service answered, but without the usage data expected.
    BadResponse,
    Other,
}

impl Problem {
    pub fn label(self) -> &'static str {
        match self {
            Problem::NotAvailable => "Not Available",
            Problem::TokenExpired => "Token expired",
            Problem::TokenRejected => "Token rejected",
            Problem::RateLimited => "Rate limited",
            Problem::Connection => "Connection failed",
            Problem::Service => "Service error",
            Problem::BadResponse => "Unexpected response",
            Problem::Other => "Error",
        }
    }
}

/// A short `problem` for the widget, plus the full `detail` shown on hover.
#[derive(Clone, Debug)]
pub struct FetchError {
    pub problem: Problem,
    pub detail: String,
}

impl FetchError {
    fn new(problem: Problem, detail: impl Into<String>) -> Self {
        Self {
            problem,
            detail: detail.into(),
        }
    }
}

impl From<String> for FetchError {
    fn from(e: String) -> Self {
        FetchError::new(Problem::Other, e)
    }
}

// ---------------------------------------------------------------------------
// GitHub Copilot
// ---------------------------------------------------------------------------

fn github_token() -> Result<String, FetchError> {
    for var in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(t) = std::env::var(var)
            && !t.trim().is_empty()
        {
            return Ok(t.trim().to_string());
        }
    }
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token"]);
    no_window(&mut cmd);
    let out = cmd.output().map_err(|e| {
        FetchError::new(
            Problem::NotAvailable,
            format!("gh not found ({e}); set GITHUB_TOKEN or install GitHub CLI"),
        )
    })?;
    if !out.status.success() {
        return Err(FetchError::new(
            Problem::NotAvailable,
            "`gh auth token` failed; run `gh auth login`",
        ));
    }
    let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if tok.is_empty() {
        return Err(FetchError::new(
            Problem::NotAvailable,
            "gh returned an empty token; run `gh auth login`",
        ));
    }
    Ok(tok)
}

fn copilot() -> Result<Usage, FetchError> {
    let token = github_token()?;
    let auth = format!("token {token}");
    let (status, json) = get_json(
        "https://api.github.com/copilot_internal/user",
        &[
            ("Authorization", &auth),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ],
    )?;
    match status {
        200 => {}
        401 | 403 => {
            return Err(FetchError::new(
                Problem::TokenRejected,
                "GitHub token rejected; run `gh auth login`",
            ));
        }
        404 => {
            return Err(FetchError::new(
                Problem::NotAvailable,
                "no Copilot access on this GitHub account",
            ));
        }
        s => {
            return Err(FetchError::new(
                Problem::Service,
                format!("GitHub returned HTTP {s}"),
            ));
        }
    }

    // Seats are billed to the org or enterprise; the monthly quota reset is the only date.
    let cycle = json["quota_reset_date_utc"]
        .as_str()
        .and_then(parse_rfc3339)
        .map(|at| Cycle {
            date_only: false,
            verb: "resets".into(),
            at,
        });
    Ok(Usage {
        personal: json["copilot_plan"]
            .as_str()
            .is_some_and(|p| p.starts_with("individual")),
        plan: copilot_plan(&json),
        api_spend: None,
        cycle,
        note: None,
        estimated: Vec::new(),
        meters: copilot_meters(&json)?,
    })
}

fn copilot_meters(json: &Value) -> Result<Vec<Meter>, FetchError> {
    let plan = json["copilot_plan"].as_str().unwrap_or_default();
    if plan == "free"
        || (plan.starts_with("individual")
            && json["access_type_sku"]
                .as_str()
                .is_some_and(|s| s.contains("free")))
    {
        return Err(FetchError::new(
            Problem::NotAvailable,
            "Copilot Free has no paid plan to track",
        ));
    }
    let snap = &json["quota_snapshots"]["premium_interactions"];
    if snap.is_null() {
        return Err(FetchError::new(
            Problem::NotAvailable,
            "no Copilot premium request quota on this GitHub account",
        ));
    }

    let total = f64_of(&snap["entitlement"]).unwrap_or(0.0);
    if total <= 0.0 && snap["unlimited"].as_bool() == Some(true) {
        return Ok(vec![Meter {
            label: Some("unlimited".into()),
            used: 0.0,
            total: 0.0,
            unit: Unit::Percent,
            resets_at: None,
        }]);
    }

    let used = f64_of(&snap["credits_used"])
        .or_else(|| f64_of(&snap["remaining"]).map(|r| total - r))
        .unwrap_or(0.0);
    if plan.starts_with("individual") {
        return Ok(vec![Meter {
            label: Some("mo".into()),
            used: if total > 0.0 {
                used / total * 100.0
            } else {
                0.0
            },
            total: if total > 0.0 { 100.0 } else { 0.0 },
            unit: Unit::Percent,
            resets_at: None,
        }]);
    }
    Ok(vec![Meter {
        label: None,
        used: used * COPILOT_USD_PER_CREDIT,
        total: total * COPILOT_USD_PER_CREDIT,
        unit: Unit::Dollars,
        resets_at: None,
    }])
}

fn copilot_plan(json: &Value) -> Option<String> {
    let sku = json["access_type_sku"].as_str().unwrap_or("");
    Some(
        match json["copilot_plan"].as_str().filter(|s| !s.is_empty())? {
            "individual" if sku.contains("pro_plus") => "Pro+".into(),
            "individual_pro" => "Pro+".into(),
            "individual" if sku.contains("free") => "Free".into(),
            "individual" => "Pro".into(),
            other => title_case(other),
        },
    )
}

// ---------------------------------------------------------------------------
// Claude (Claude Code OAuth token)
// ---------------------------------------------------------------------------

fn claude_credentials() -> Result<Value, FetchError> {
    let path = home()?.join(".claude").join(".credentials.json");
    #[cfg(target_os = "macos")]
    if !path.exists() {
        return claude_keychain_credentials();
    }
    read_json_file(&path, "log in with `claude`")
}

/// Claude Code on macOS keeps its credentials in the login keychain, not on disk.
#[cfg(target_os = "macos")]
fn claude_keychain_credentials() -> Result<Value, FetchError> {
    let out = Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            "Claude Code-credentials",
            "-w",
        ])
        .output()
        .map_err(|e| format!("cannot run `security` ({e})"))?;
    if !out.status.success() {
        return Err(FetchError::new(
            Problem::NotAvailable,
            "no Claude Code credentials in keychain; log in with `claude`",
        ));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| FetchError::from(format!("bad JSON in keychain entry: {e}")))
}

/// Anthropic limits usage calls per OAuth token, and Claude Code spends the same
/// budget. Claude Code caches its own responses in ~/.claude.json, so read that
/// and call the API only when it is stale, and no more than once per this many
/// seconds. Clients that identify as Claude Code are reported safe at this rate.
const CLAUDE_POLL_SECS: i64 = 180;
/// Older Claude data is flagged as old, and a 429 pauses calls at least this long.
const CLAUDE_FRESH_SECS: i64 = 15 * 60;
/// Sent when ~/.claude.json doesn't name a version; it need not be exact.
const CLAUDE_CODE_VERSION: &str = "2.1.276";

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    at: i64,
    usage: Value,
    /// The Claude account it belongs to, so a login switch doesn't show old usage.
    #[serde(default)]
    account: Option<String>,
}

/// Our last API response, rate-limit backoff and renewal date, kept across restarts.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ClaudeState {
    last: Option<Snapshot>,
    last_attempt: i64,
    blocked_until: i64,
    /// The claude.ai renewal (`browser_cookies`) and when it was fetched.
    renewal: Option<(i64, Cycle)>,
    renewal_attempt: i64,
    /// Claude Code's organization and plan when `renewal` was fetched.
    renewal_org: Option<String>,
    renewal_plan: Option<String>,
    /// The Claude Code account last seen, and since when (0 if it was the first).
    account: Option<String>,
    account_since: i64,
}

impl ClaudeState {
    fn path() -> Option<PathBuf> {
        crate::paths::cache_dir().map(|d| d.join("usage-widget").join("claude.json"))
    }

    fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written beside it and renamed over it, so the widget and `usage-widget
        // usage` saving at once never leave a half-written file.
        if let Ok(bytes) = serde_json::to_vec(self) {
            let tmp = path.with_extension(format!("json.{}", std::process::id()));
            if std::fs::write(&tmp, bytes).is_err() || std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

/// Claude Code hands the statusline command live `rate_limits` taken from each
/// response's headers; a statusline script can save that JSON here (see README).
fn claude_statusline() -> Option<(i64, Value)> {
    let path = home()
        .ok()?
        .join(".claude")
        .join("usage-widget-statusline.json");
    let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
    let at = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let mut v = read_json_file(&path, "").ok()?;
    let rate_limits = v["rate_limits"].take();
    rate_limits.is_object().then_some((at, rate_limits))
}

/// Records the Claude Code account, and when it last changed. A switch also ends
/// the old account's rate-limit backoff, since the limit is per OAuth token.
/// Returns whether `state` changed.
fn note_account(state: &mut ClaudeState, account: Option<&str>, now: i64) -> bool {
    let Some(account) = account else {
        return false;
    };
    if state.account.as_deref() == Some(account) {
        return false;
    }
    if state.account.is_some() {
        state.account_since = now;
        state.blocked_until = 0;
        state.last_attempt = 0;
    } else {
        // The first account seen keeps whatever the statusline file already holds.
        state.account_since = 0;
    }
    state.account = Some(account.to_string());
    true
}

/// Overwrites (or adds) the 5h and weekly meters from statusline `rate_limits`.
/// A window that has reset since the file was written is skipped, since its
/// percentage belongs to the previous window.
fn apply_statusline(meters: &mut Vec<Meter>, rate_limits: &Value, now: i64) {
    for (i, (key, label)) in [("five_hour", "5h"), ("seven_day", "week")]
        .into_iter()
        .enumerate()
    {
        let w = &rate_limits[key];
        let Some(used) = f64_of(&w["used_percentage"]) else {
            continue;
        };
        // Seconds per the docs; tolerate milliseconds.
        let resets_at =
            i64_of(&w["resets_at"]).map(|t| if t > 100_000_000_000 { t / 1000 } else { t });
        if resets_at.is_some_and(|t| t <= now) {
            continue;
        }
        match meters
            .iter_mut()
            .find(|m| m.label.as_deref() == Some(label))
        {
            Some(m) => {
                m.used = used;
                m.resets_at = resets_at.or(m.resets_at);
            }
            None => meters.insert(
                i.min(meters.len()),
                Meter {
                    label: Some(label.into()),
                    used,
                    total: 100.0,
                    unit: Unit::Percent,
                    resets_at,
                },
            ),
        }
    }
}

/// The "old" note for Claude. Live statusline figures cover only 5h and week, so
/// when they are fresh, name the meters that came from the older full response.
fn claude_staleness(
    now: i64,
    live_at: Option<i64>,
    snap_at: Option<i64>,
    labels: &[&str],
) -> Option<String> {
    match (live_at, snap_at) {
        (Some(live), Some(snap)) if now - live < CLAUDE_FRESH_SECS => {
            let others: Vec<&str> = labels
                .iter()
                .copied()
                .filter(|l| !matches!(*l, "5h" | "week"))
                .collect();
            (now - snap >= CLAUDE_FRESH_SECS && !others.is_empty())
                .then(|| format!("{} {} old", others.join(", "), age(snap)))
        }
        (live, snap) => {
            let at = live.into_iter().chain(snap).max()?;
            (now - at >= CLAUDE_FRESH_SECS).then(|| format!("{} old", age(at)))
        }
    }
}

fn claude_should_call(api: bool, now: i64, newest: Option<i64>, state: &ClaudeState) -> bool {
    let fresh = newest.is_some_and(|at| now - at < CLAUDE_POLL_SECS);
    api && !fresh && now >= state.blocked_until && now - state.last_attempt >= CLAUDE_POLL_SECS
}

fn claude(config: &crate::config::Claude) -> Result<Usage, FetchError> {
    claude_usage(
        config,
        claude_credentials(),
        claude_code_state(),
        &mut ClaudeState::load(),
    )
}

fn claude_usage(
    config: &crate::config::Claude,
    creds: Result<Value, FetchError>,
    code: ClaudeCodeState,
    state: &mut ClaudeState,
) -> Result<Usage, FetchError> {
    let api = config.api;
    let ClaudeCodeState {
        cache,
        account,
        version,
        org,
        plan: profile_plan,
    } = code;
    let now = now_unix();
    let plan = profile_plan.or_else(|| claude_oauth(&creds).ok().and_then(claude_plan));
    if plan.as_deref() == Some("Free") {
        return Err(FetchError::new(
            Problem::NotAvailable,
            "Claude Free has no plan usage to track",
        ));
    }
    // Check expiry even when fresh cached usage or API backoff skips the call.
    // Keep the typed error so the widget shows its short red label.
    if api
        && let Ok(oauth) = claude_oauth(&creds)
        && let Err(error) = claude_access_token(oauth, now)
        && error.problem == Problem::TokenExpired
    {
        return Err(error);
    }
    if note_account(state, account.as_deref(), now) {
        state.save();
    }
    // Our saved response is only good for the account it was fetched for.
    if account.is_some() && state.last.as_ref().is_some_and(|s| s.account != account) {
        state.last = None;
    }

    // The statusline refreshes only 5h and week, so it doesn't make the rest fresh.
    // It doesn't name an account either, so after a switch anything written before
    // the switch was noticed is ignored until a session of the new account rewrites it.
    let statusline = claude_statusline().filter(|(at, _)| *at > state.account_since);
    let newest = [&cache, &state.last]
        .into_iter()
        .flatten()
        .map(|s| s.at)
        .max();
    // The last API failure, so a refresh that skips the call still explains why
    // there is no reading (for example an expired token).
    static LAST_PROBLEM: std::sync::Mutex<Option<FetchError>> = std::sync::Mutex::new(None);
    let mut problem = None;
    if claude_should_call(api, now, newest, state) {
        state.last_attempt = now;
        let result = claude_api(claude_oauth(&creds), version.as_deref());
        match result {
            Ok(usage) => {
                state.last = Some(Snapshot {
                    // When it arrived; a token refresh can take a while.
                    at: now_unix(),
                    usage,
                    account: account.clone(),
                })
            }
            Err(ClaudeError::RateLimited(retry_after)) => {
                // From when the 429 arrived; a token refresh can take a while.
                state.blocked_until = now_unix() + retry_after.max(CLAUDE_FRESH_SECS);
            }
            Err(ClaudeError::Fetch(e)) => problem = Some(e),
        }
        *LAST_PROBLEM.lock().unwrap_or_else(|e| e.into_inner()) = problem.clone();
        state.save();
    }
    let problem = problem.or_else(|| {
        LAST_PROBLEM
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    });
    if let Some(error) = &problem
        && matches!(
            error.problem,
            Problem::TokenExpired | Problem::TokenRejected
        )
    {
        return Err(error.clone());
    }

    let rate_limited = now < state.blocked_until;
    let snap = [cache.as_ref(), state.last.as_ref()]
        .into_iter()
        .flatten()
        .max_by_key(|s| s.at);
    let mut meters = snap
        .as_ref()
        .map(|s| claude_meters(&s.usage))
        .unwrap_or_default();
    let snap_at = snap.as_ref().map(|s| s.at);
    // Live 5h/weekly numbers from the statusline beat an older full response.
    let mut live_at = None;
    if let Some((at, rate_limits)) = statusline
        && snap_at.is_none_or(|d| at > d)
    {
        apply_statusline(&mut meters, &rate_limits, now);
        live_at = Some(at);
    }
    // When the 5h and week readings were taken.
    let Some(data_at) = live_at.or(snap_at).filter(|_| !meters.is_empty()) else {
        return Err(if rate_limited {
            FetchError::new(
                Problem::RateLimited,
                format!(
                    "Claude rate limited; retrying in {}",
                    until(state.blocked_until)
                ),
            )
        } else {
            // Not logged in shows as such even when the API was not called.
            problem
                .or_else(|| creds.as_ref().err().cloned())
                .unwrap_or_else(|| {
                    FetchError::new(
                        Problem::Other,
                        "no Claude usage cached yet; open Claude Code",
                    )
                })
        });
    };

    // Claude reports whole percents; estimate the part of the next one from local use.
    let mut estimated = Vec::new();
    let mut history_problem = None;
    if config.estimate {
        let plan = plan.clone().unwrap_or_default();
        // Rounded: statusline figures carry float noise (55.00000000000001).
        let readings: Vec<(String, f64, i64)> = meters
            .iter()
            .filter(|m| {
                m.unit == Unit::Percent && matches!(m.label.as_deref(), Some("5h" | "week"))
            })
            .filter_map(|m| Some((m.label.clone()?, m.used, m.resets_at?)))
            .collect();
        let refs: Vec<(&str, f64, i64)> = readings
            .iter()
            .map(|(label, pct, window)| (label.as_str(), *pct, *window))
            .collect();
        let source = if live_at.is_some() {
            "statusline"
        } else {
            "usage_snapshot"
        };
        let fractions = crate::claude_estimate::fractions(&refs, data_at, &plan, source)
            .unwrap_or_else(|e| {
                history_problem = Some(e);
                vec![None; readings.len()]
            });
        for ((label, pct, _), fraction) in readings.iter().zip(fractions) {
            if let Some(fraction) = fraction
                && let Some(m) = meters.iter_mut().find(|m| m.label.as_ref() == Some(label))
            {
                m.used = pct.round() + fraction;
                estimated.push(label.clone());
            }
        }
    }

    let note = claude_note(
        now,
        live_at,
        snap_at,
        &meters,
        state.blocked_until,
        problem.map(|e| e.detail),
    );
    let (cycle, renewal_problem) =
        claude_renewal(config, state, now, &meters, org.as_deref(), plan.as_deref());
    // Say why the renewal date is missing, but only when there is none to show.
    let note = match renewal_problem.filter(|_| cycle.is_none()) {
        Some(e) => Some(note.map_or(format!("renewal: {e}"), |n| format!("{n} · renewal: {e}"))),
        None => note,
    };
    let note = match history_problem {
        Some(e) => Some(note.map_or_else(|| e.clone(), |n| format!("{n} · {e}"))),
        None => note,
    };
    Ok(Usage {
        personal: plan
            .as_deref()
            .is_some_and(|p| p == "Pro" || p.starts_with("Max")),
        plan,
        cycle,
        note,
        estimated,
        api_spend: SpendQuery::for_week(&meters, crate::claude_estimate::week_spend),
        meters,
    })
}

fn claude_note(
    now: i64,
    live_at: Option<i64>,
    snap_at: Option<i64>,
    meters: &[Meter],
    blocked_until: i64,
    problem: Option<String>,
) -> Option<String> {
    let labels: Vec<&str> = meters.iter().filter_map(|m| m.label.as_deref()).collect();
    let stale = claude_staleness(now, live_at, snap_at, &labels)?;
    let mut notes = Vec::new();
    if spend_meter(meters).is_none() {
        notes.push(stale);
    }
    if now < blocked_until {
        notes.push(format!("rate limited · retry {}", until(blocked_until)));
    } else if let Some(problem) = problem {
        notes.push(problem);
    }
    (!notes.is_empty()).then(|| notes.join(" · "))
}

fn claude_renewal(
    config: &crate::config::Claude,
    state: &mut ClaudeState,
    now: i64,
    meters: &[Meter],
    org: Option<&str>,
    plan: Option<&str>,
) -> (Option<Cycle>, Option<String>) {
    // Monthly spend needs neither a manual subscription date nor browser lookup.
    if spend_meter(meters).is_some() {
        return (None, None);
    }
    let manual_cycle = config
        .renewal_date
        .as_deref()
        .map(|date| manual_claude_cycle(date, chrono::Local::now().date_naive()));
    let mut renewal_problem = manual_cycle
        .as_ref()
        .and_then(|c| c.as_ref().err())
        .cloned();
    // A date looked up for another organization belongs to another account, and a
    // plan change starts a new billing cycle.
    let changed = |was: &Option<String>, now: Option<&str>| now.is_some() && was.as_deref() != now;
    if state.renewal.is_some()
        && (changed(&state.renewal_org, org) || changed(&state.renewal_plan, plan))
    {
        state.renewal = None;
        state.renewal_attempt = 0;
    }
    if config.browser_cookies && !matches!(&manual_cycle, Some(Ok(_))) {
        // Fetch daily and again once the saved date has passed; after a failure retry
        // at most hourly, so a denied keychain prompt doesn't return every refresh.
        let due = state
            .renewal
            .as_ref()
            .is_none_or(|(fetched, c)| now - fetched >= 86_400 || now >= c.at);
        if due && now - state.renewal_attempt >= 3600 {
            state.renewal_attempt = now;
            match crate::claude_web::cycle(org) {
                Ok(c) => {
                    state.renewal = Some((now, c));
                    state.renewal_org = org.map(String::from);
                    state.renewal_plan = plan.map(String::from);
                }
                Err(e) => {
                    renewal_problem = Some(renewal_problem.map_or_else(
                        || e.clone(),
                        |manual| format!("{manual}; browser lookup: {e}"),
                    ))
                }
            }
            state.save();
        }
    }

    let cycle = match manual_cycle {
        Some(Ok(cycle)) => Some(cycle),
        _ => state
            .renewal
            .as_ref()
            .filter(|_| config.browser_cookies)
            .map(|(_, c)| c.clone()),
    };
    (cycle, renewal_problem)
}

/// A manually supplied next billing date, without guessing the billing cadence.
pub(crate) fn manual_claude_cycle(date: &str, today: chrono::NaiveDate) -> Result<Cycle, String> {
    use chrono::{Local, NaiveDate, TimeZone};

    let parsed = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .filter(|d| d.format("%Y-%m-%d").to_string() == date)
        .ok_or("set claude.renewal_date to a valid YYYY-MM-DD date")?;
    if parsed < today {
        return Err("the renewal date has passed; use the refresh icon beside Claude to look it up again, or update claude.renewal_date".into());
    }
    let at = Local
        .from_local_datetime(&parsed.and_hms_opt(0, 0, 0).unwrap())
        .earliest()
        .ok_or("claude.renewal_date has no local midnight; choose another date")?
        .timestamp();
    Ok(Cycle {
        date_only: true,
        verb: "renews".into(),
        at,
    })
}

/// What ~/.claude.json says about the logged-in Claude Code install.
#[derive(Default)]
struct ClaudeCodeState {
    /// Claude Code's latest /api/oauth/usage response, if it belongs to `account`.
    cache: Option<Snapshot>,
    account: Option<String>,
    /// The newest Claude Code version that has run, e.g. "2.1.276".
    version: Option<String>,
    /// The claude.ai organization Claude Code is logged in to.
    org: Option<String>,
    /// The plan per Claude Code's profile, which it refreshes as it runs.
    plan: Option<String>,
}

/// The claude.ai organization Claude Code is logged in to, if known.
#[cfg(target_os = "macos")]
pub(crate) fn claude_org() -> Option<String> {
    claude_code_state().org
}

fn claude_code_state() -> ClaudeCodeState {
    let Some(v) = home()
        .ok()
        .and_then(|h| read_json_file(&h.join(".claude.json"), "").ok())
    else {
        return ClaudeCodeState::default();
    };
    let account = v["oauthAccount"]["accountUuid"].as_str().map(String::from);
    let version = v["lastReleaseNotesSeen"].as_str().map(String::from);
    let org = v["oauthAccount"]["organizationUuid"]
        .as_str()
        .map(String::from);
    let plan = v["oauthAccount"]["organizationType"]
        .as_str()
        .and_then(|kind| {
            plan_name(
                kind,
                v["oauthAccount"]["organizationRateLimitTier"].as_str(),
            )
        });
    let c = &v["cachedUsageUtilization"];
    // Ignore a cache left behind by another account.
    let cache = (account.is_none() || c["accountUuid"].as_str() == account.as_deref())
        .then(|| {
            Some(Snapshot {
                at: i64_of(&c["fetchedAtMs"])? / 1000,
                usage: c["utilization"].clone(),
                account: account.clone(),
            })
        })
        .flatten();
    ClaudeCodeState {
        cache,
        account,
        version,
        org,
        plan,
    }
}

fn claude_oauth(creds: &Result<Value, FetchError>) -> Result<&Value, &FetchError> {
    creds.as_ref().map(|c| &c["claudeAiOauth"])
}

enum ClaudeError {
    /// Seconds from `Retry-After`, 0 when absent.
    RateLimited(i64),
    Fetch(FetchError),
}

impl From<FetchError> for ClaudeError {
    fn from(e: FetchError) -> Self {
        ClaudeError::Fetch(e)
    }
}

/// The usage endpoint answers unknown clients with 429s after a few calls but
/// gives Claude Code a generous limit, so identify as Claude Code.
fn claude_user_agent(version: Option<&str>) -> String {
    let version = version
        .filter(|v| {
            v.split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
        .unwrap_or(CLAUDE_CODE_VERSION);
    format!("claude-code/{version}")
}

fn claude_access_token(oauth: &Value, now: i64) -> Result<&str, FetchError> {
    let token = oauth["accessToken"].as_str().ok_or_else(|| {
        FetchError::new(
            Problem::NotAvailable,
            "no claudeAiOauth.accessToken; log in with `claude`",
        )
    })?;
    if i64_of(&oauth["expiresAt"]).is_some_and(|ms| ms / 1000 <= now) {
        return Err(FetchError::new(
            Problem::TokenExpired,
            "Claude token expired; right-click > Refresh > Claude, or run `claude`",
        ));
    }
    Ok(token)
}

fn claude_api(
    oauth: Result<&Value, &FetchError>,
    version: Option<&str>,
) -> Result<Value, ClaudeError> {
    let token = claude_access_token(oauth.map_err(|e| e.clone())?, now_unix())?;
    let auth = format!("Bearer {token}");
    let user_agent = claude_user_agent(version);
    let (status, json, retry_after) = get_json_retry(
        "https://api.anthropic.com/api/oauth/usage",
        &[
            ("Authorization", &auth),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("User-Agent", &user_agent),
        ],
    )?;
    match status {
        200 => Ok(json),
        401 | 403 => Err(FetchError::new(
            Problem::TokenRejected,
            "Claude token rejected; right-click > Refresh > Claude, or run `claude`",
        )
        .into()),
        429 => Err(ClaudeError::RateLimited(retry_after.unwrap_or(0))),
        s => Err(FetchError::new(Problem::Service, format!("Anthropic returned HTTP {s}")).into()),
    }
}

/// The plan from the OAuth credentials. These are written at login, so a plan
/// change since then only shows in Claude Code's profile (`ClaudeCodeState::plan`).
fn claude_plan(oauth: &Value) -> Option<String> {
    plan_name(
        oauth["subscriptionType"].as_str()?,
        oauth["rateLimitTier"].as_str(),
    )
}

/// "Max 5x" from a subscription kind ("max", or the profile's "claude_max") and a
/// rate-limit tier like "default_claude_max_5x".
fn plan_name(kind: &str, tier: Option<&str>) -> Option<String> {
    let kind = kind.strip_prefix("claude_").unwrap_or(kind);
    if kind.is_empty() {
        return None;
    }
    let name = title_case(kind);
    // Keep the "5x".
    let tier = tier.and_then(|t| t.rsplit('_').next()).filter(|t| {
        t.strip_suffix('x')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    });
    Some(match tier {
        Some(t) => format!("{name} {t}"),
        None => name,
    })
}

fn claude_meters(json: &Value) -> Vec<Meter> {
    let mut meters = Vec::new();
    for (key, label) in [
        ("five_hour", "5h"),
        ("seven_day", "week"),
        ("seven_day_opus", "opus wk"),
        ("seven_day_sonnet", "sonnet wk"),
    ] {
        let w = &json[key];
        if let Some(util) = f64_of(&w["utilization"]) {
            meters.push(Meter {
                label: Some(label.into()),
                used: util,
                total: 100.0,
                unit: Unit::Percent,
                resets_at: w["resets_at"].as_str().and_then(parse_rfc3339),
            });
        }
    }

    // Per-model weekly caps (e.g. Fable) are only reported in `limits`.
    for l in json["limits"].as_array().into_iter().flatten() {
        if l["kind"].as_str() != Some("weekly_scoped") {
            continue;
        }
        let (Some(model), Some(pct)) = (
            l["scope"]["model"]["display_name"].as_str(),
            f64_of(&l["percent"]),
        ) else {
            continue;
        };
        let label = format!("{} wk", model.to_lowercase());
        if meters.iter().any(|m| m.label.as_deref() == Some(&label)) {
            continue;
        }
        meters.push(Meter {
            label: Some(label),
            used: pct,
            total: 100.0,
            unit: Unit::Percent,
            resets_at: l["resets_at"].as_str().and_then(parse_rfc3339),
        });
    }

    // Spend against a monthly credit cap (enterprise / extra usage).
    let spend = &json["spend"];
    let spend_label = |meters: &Vec<Meter>| {
        if meters.is_empty() {
            None
        } else {
            Some("spend".to_string())
        }
    };
    if let (Some(used_minor), Some(limit_minor)) = (
        i64_of(&spend["used"]["amount_minor"]),
        i64_of(&spend["limit"]["amount_minor"]),
    ) {
        let exp = i64_of(&spend["used"]["exponent"]).unwrap_or(2) as i32;
        let div = 10f64.powi(exp);
        meters.push(Meter {
            label: spend_label(&meters),
            used: used_minor as f64 / div,
            total: limit_minor as f64 / div,
            unit: Unit::Dollars,
            resets_at: None,
        });
    } else {
        let extra = &json["extra_usage"];
        if let (Some(used), Some(limit)) = (
            f64_of(&extra["used_credits"]),
            f64_of(&extra["monthly_limit"]),
        ) {
            meters.push(Meter {
                label: spend_label(&meters),
                used: used / 100.0,
                total: limit / 100.0,
                unit: Unit::Dollars,
                resets_at: None,
            });
        }
    }
    meters
}

// ---------------------------------------------------------------------------
// Codex (Codex CLI ChatGPT token)
// ---------------------------------------------------------------------------

/// Like Claude Code, the Codex CLI only refreshes its ChatGPT token while it runs,
/// so an expired token is reported until `codex` is run again, by hand or with
/// `Provider::refresh_token`.
fn codex(estimate: bool) -> Result<Usage, FetchError> {
    codex_once(estimate)
}

fn codex_once(estimate: bool) -> Result<Usage, FetchError> {
    let path = home()?.join(".codex").join("auth.json");
    let auth_file = read_json_file(&path, "log in with `codex`")?;
    let tokens = &auth_file["tokens"];
    let token = tokens["access_token"].as_str().ok_or_else(|| {
        FetchError::new(
            Problem::NotAvailable,
            "no tokens.access_token; log in with `codex`",
        )
    })?;
    if let Some(exp) = jwt_exp(token)
        && exp < now_unix()
    {
        return Err(FetchError::new(
            Problem::TokenExpired,
            "Codex token expired; right-click > Refresh > Codex, or run `codex`",
        ));
    }
    let account_id = tokens["account_id"].as_str().unwrap_or("");

    let auth = format!("Bearer {token}");
    let mut headers: Vec<(&str, &str)> = vec![("Authorization", &auth)];
    if !account_id.is_empty() {
        headers.push(("ChatGPT-Account-Id", account_id));
    }
    let (status, json) = get_json("https://chatgpt.com/backend-api/wham/usage", &headers)?;
    let observed_at = now_unix();
    match status {
        200 => {}
        401 | 403 => {
            return Err(FetchError::new(
                Problem::TokenRejected,
                "Codex token rejected; right-click > Refresh > Codex, or run `codex`",
            ));
        }
        s => {
            return Err(FetchError::new(
                Problem::Service,
                format!("OpenAI returned HTTP {s}"),
            ));
        }
    }

    if json["plan_type"].as_str() == Some("free") {
        return Err(FetchError::new(
            Problem::NotAvailable,
            "ChatGPT Free has no paid plan to track",
        ));
    }
    let personal = codex_personal(&json);
    let plan = codex_plan(&json);
    let cycle = codex_cycle_cached(&headers, account_id);
    let mut meters = codex_meters(&json);
    if meters.is_empty() {
        if json["credits"]["unlimited"].as_bool() == Some(true) {
            return Ok(Usage {
                personal: false,
                plan,
                cycle,
                note: None,
                estimated: Vec::new(),
                api_spend: None,
                meters: vec![Meter {
                    label: Some("unlimited".into()),
                    used: 0.0,
                    total: 0.0,
                    unit: Unit::Percent,
                    resets_at: None,
                }],
            });
        }
        return Err(FetchError::new(
            Problem::BadResponse,
            "no rate limit or spend data in response",
        ));
    }

    // Codex reports whole percents; estimate the part of the next one from local use.
    let mut estimated = Vec::new();
    let mut note = None;
    if estimate {
        let plan_type = json["plan_type"].as_str().unwrap_or_default();
        if let Some(week) = meters
            .iter_mut()
            .find(|m| m.label.as_deref() == Some("week") && m.unit == Unit::Percent)
            && let Some(window) = week.resets_at
        {
            match crate::codex_estimate::fraction(week.used, window, plan_type, observed_at) {
                Ok(Some(fraction)) => {
                    week.used = week.used.round() + fraction.clamp(0.0, 0.99);
                    estimated.extend(week.label.clone());
                }
                Ok(None) => {}
                Err(e) => note = Some(e),
            }
        }
    }
    Ok(Usage {
        personal,
        plan,
        cycle,
        note,
        estimated,
        api_spend: SpendQuery::for_week(&meters, crate::codex_estimate::week_spend),
        meters,
    })
}

/// The subscription record changes about once a month, so it is fetched at most
/// daily (hourly after a failure, and again once the saved date passes) instead
/// of with every usage refresh.
fn codex_cycle_cached(headers: &[(&str, &str)], account_id: &str) -> Option<Cycle> {
    type Cached = Option<(String, i64, Option<Cycle>)>;
    static CACHE: std::sync::Mutex<Cached> = std::sync::Mutex::new(None);
    let now = now_unix();
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((account, fetched, cycle)) = cache.as_ref()
        && account == account_id
    {
        let ttl = if cycle.is_some() { 86_400 } else { 3600 };
        if now - fetched < ttl && cycle.as_ref().is_none_or(|c| c.at > now) {
            return cycle.clone();
        }
    }
    let cycle = codex_cycle(headers, account_id);
    *cache = Some((account_id.to_string(), now, cycle.clone()));
    cycle
}

/// When the ChatGPT plan renews, or ends once cancelled, from the subscription record.
fn codex_cycle(headers: &[(&str, &str)], account_id: &str) -> Option<Cycle> {
    if account_id.is_empty() {
        return None;
    }
    let url = format!("https://chatgpt.com/backend-api/subscriptions?account_id={account_id}");
    let (200, sub) = get_json(&url, headers).ok()? else {
        return None;
    };
    let at = sub["active_until"].as_str().and_then(parse_rfc3339)?;
    let verb = if sub["will_renew"].as_bool() == Some(false) {
        "ends"
    } else {
        "renews"
    };
    Some(Cycle {
        date_only: false,
        verb: verb.into(),
        at,
    })
}

// Fractional service readings are already more precise than this estimator.
pub(crate) fn whole_percent(value: f64) -> Option<f64> {
    (value.is_finite() && (value - value.round()).abs() < 1e-9).then(|| value.round())
}

/// The Pro tiers are named by their monthly price, as the Codex CLI names them.
fn codex_plan(json: &Value) -> Option<String> {
    Some(
        match json["plan_type"].as_str().filter(|s| !s.is_empty())? {
            "prolite" => "Pro 100".into(),
            "pro" => "Pro 200".into(),
            "promax" => "Pro 500".into(),
            other => title_case(other),
        },
    )
}

fn codex_personal(json: &Value) -> bool {
    matches!(
        json["plan_type"].as_str(),
        Some("plus" | "pro" | "prolite" | "promax" | "go")
    )
}

fn codex_meters(json: &Value) -> Vec<Meter> {
    let mut meters = Vec::new();

    let rl = &json["rate_limit"];
    for (key, fallback) in [("primary_window", "5h"), ("secondary_window", "week")] {
        let w = &rl[key];
        if let Some(pct) = f64_of(&w["used_percent"]) {
            let label = i64_of(&w["limit_window_seconds"])
                .map(window_label)
                .unwrap_or_else(|| fallback.into());
            meters.push(Meter {
                label: Some(label),
                used: pct,
                total: 100.0,
                unit: Unit::Percent,
                resets_at: i64_of(&w["reset_at"])
                    .or_else(|| w["reset_at"].as_str().and_then(parse_rfc3339))
                    .or_else(|| i64_of(&w["reset_after_seconds"]).map(|s| now_unix() + s)),
            });
        }
    }

    let lim = &json["spend_control"]["individual_limit"];
    if let (false, Some(used), Some(limit)) = (
        codex_personal(json),
        f64_of(&lim["used"]),
        f64_of(&lim["limit"]),
    ) {
        meters.push(Meter {
            label: if meters.is_empty() {
                None
            } else {
                Some("spend".into())
            },
            used: used * CODEX_USD_PER_CREDIT,
            total: limit * CODEX_USD_PER_CREDIT,
            unit: Unit::Dollars,
            resets_at: None,
        });
    }
    meters
}

fn window_label(secs: i64) -> String {
    if secs >= 6 * 86_400 {
        "week".into()
    } else if secs >= 86_400 {
        format!("{}d", secs / 86_400)
    } else {
        format!("{}h", (secs + 1799) / 3600)
    }
}

/// "max" -> "Max", "business_plus" -> "Business Plus".
fn title_case(s: &str) -> String {
    s.split(['_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude_creds(token: &str, expires: i64) -> Value {
        serde_json::json!({
            "claudeAiOauth": { "accessToken": token, "expiresAt": expires * 1000 }
        })
    }

    #[test]
    fn claude_refresh_succeeds_when_credentials_renew_before_prompt_fails() {
        let now = now_unix();
        let mut credentials = [
            claude_creds("expired", now - 60),
            claude_creds("renewed", now + 3600),
        ]
        .into_iter();
        let result = refresh_claude_token_with(
            || Ok(credentials.next().unwrap()),
            || Err("claude failed (exit code: 1)".into()),
        );
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn claude_refresh_keeps_real_failures() {
        let now = now_unix();
        let before = claude_creds("original", now + 3600);
        for after in [
            Ok(before.clone()),
            Ok(claude_creds("still-expired", now - 60)),
            Ok(claude_creds("", now + 3600)),
            Ok(serde_json::json!({ "claudeAiOauth": { "accessToken": "no-expiry" } })),
            Ok(Value::Null),
            Err(FetchError::new(Problem::Other, "unreadable credentials")),
        ] {
            let mut credentials = [Ok(before.clone()), after].into_iter();
            let result = refresh_claude_token_with(
                || credentials.next().unwrap(),
                || Err("claude failed".into()),
            );
            assert_eq!(result, Err("claude failed".into()));
        }
    }

    #[test]
    fn claude_expired_token_is_an_error_even_with_cached_usage_and_backoff() {
        let now = now_unix();
        for cache_age in [60, 1800] {
            for blocked_until in [0, now + 900] {
                let snapshot = Snapshot {
                    at: now - cache_age,
                    usage: serde_json::json!({ "five_hour": { "utilization": 100 } }),
                    account: None,
                };
                let code = ClaudeCodeState {
                    cache: Some(snapshot.clone()),
                    plan: Some("Pro".into()),
                    ..Default::default()
                };
                let mut state = ClaudeState {
                    last: Some(snapshot),
                    blocked_until,
                    ..Default::default()
                };
                let error = claude_usage(
                    &crate::config::Claude::default(),
                    Ok(claude_creds("expired", now - 60)),
                    code,
                    &mut state,
                )
                .err()
                .expect("cached usage must not hide an expired token");
                assert_eq!(error.problem, Problem::TokenExpired);
                assert_eq!(error.problem.label(), "Token expired");
                assert!(error.detail.contains("Refresh > Claude"));
                assert_eq!(state.last_attempt, 0);
            }
        }
    }

    #[test]
    fn refreshing_a_weekly_meter_does_not_read_transcripts() {
        let mut meters = [Meter {
            label: Some("week".into()),
            used: 25.0,
            total: 100.0,
            unit: Unit::Percent,
            resets_at: Some(1_800_000_000),
        }];
        let query = |meters: &[Meter]| {
            SpendQuery::for_week(meters, |_| panic!("read transcripts during refresh"))
        };
        assert!(query(&meters).is_some());
        meters[0].unit = Unit::Dollars;
        assert!(query(&meters).is_none());
        meters[0].unit = Unit::Percent;
        meters[0].resets_at = None;
        assert!(query(&meters).is_none());
    }

    #[test]
    fn account_switch_resets_backoff_and_distrusts_older_statusline() {
        let mut state = ClaudeState::default();
        // The first account seen trusts the statusline file as it is.
        assert!(note_account(&mut state, Some("a"), 500));
        assert_eq!(state.account_since, 0);
        assert!(!note_account(&mut state, Some("a"), 600));
        assert!(!note_account(&mut state, None, 600));
        state.blocked_until = 5000;
        state.last_attempt = 900;
        // Switched to B, noticed at 1000: A's backoff no longer applies, and
        // statusline files written before 1000 may be A's.
        assert!(note_account(&mut state, Some("b"), 1000));
        assert_eq!(state.account_since, 1000);
        assert_eq!((state.blocked_until, state.last_attempt), (0, 0));
    }

    #[test]
    fn manual_renewal_uses_local_dates_and_rejects_expired_or_invalid_dates() {
        use chrono::{Local, NaiveDate, TimeZone};
        let today = NaiveDate::from_ymd_opt(2026, 9, 12).unwrap();
        let cycle = manual_claude_cycle("2026-10-12", today).unwrap();
        assert_eq!(cycle.verb, "renews");
        assert_eq!(
            Local.timestamp_opt(cycle.at, 0).unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 10, 12).unwrap()
        );
        assert!(manual_claude_cycle("2026-09-12", today).is_ok());
        assert_eq!(
            manual_claude_cycle("2026-09-12", today)
                .unwrap()
                .countdown(today),
            "today"
        );
        assert_eq!(
            manual_claude_cycle("2026-09-14", today)
                .unwrap()
                .countdown(today),
            "2d"
        );
        assert!(!cycle.when().contains("12am"));
        for date in ["2026-09-11", "2026-02-30", "2026-9-15", "invalid", ""] {
            assert!(manual_claude_cycle(date, today).is_err(), "{date}");
        }
    }

    #[test]
    fn copilot_entitlement_takes_precedence_over_unlimited() {
        for unlimited in [false, true] {
            let json = serde_json::json!({
                "quota_snapshots": {
                    "premium_interactions": {
                        "unlimited": unlimited,
                        "entitlement": 150_000,
                        "credits_used": 0,
                        "remaining": 150_000
                    }
                }
            });
            let meters = copilot_meters(&json).unwrap();
            assert_eq!(meters.len(), 1);
            assert_eq!(meters[0].label, None);
            assert_eq!(meters[0].unit, Unit::Dollars);
            assert_eq!(meters[0].summary(), "$0 / $1,500");
        }
    }

    #[test]
    fn copilot_unlimited_without_entitlement() {
        let json = serde_json::json!({
            "quota_snapshots": {
                "premium_interactions": { "unlimited": true, "entitlement": 0 }
            }
        });
        let meters = copilot_meters(&json).unwrap();
        assert_eq!(meters[0].label.as_deref(), Some("unlimited"));
        assert_eq!(meters[0].total, 0.0);
    }

    #[test]
    fn copilot_personal_is_a_monthly_percentage_and_free_is_absent() {
        let json = serde_json::json!({ "copilot_plan": "individual_pro", "quota_snapshots": { "premium_interactions": { "entitlement": 1500, "remaining": 1125 } } });
        let meters = copilot_meters(&json).unwrap();
        assert_eq!(meters[0].label.as_deref(), Some("mo"));
        assert_eq!(meters[0].unit, Unit::Percent);
        assert_eq!(meters[0].percent(), 25.0);
        for free in [
            serde_json::json!({ "copilot_plan": "free" }),
            serde_json::json!({ "copilot_plan": "individual", "access_type_sku": "copilot_free" }),
        ] {
            assert!(matches!(copilot_meters(&free), Err(e) if e.problem == Problem::NotAvailable));
        }
    }

    #[test]
    fn codex_personal_keeps_fractional_windows_and_excludes_business_spend() {
        let mut json = serde_json::json!({ "plan_type": "prolite", "rate_limit": { "primary_window": { "used_percent": 71.37, "limit_window_seconds": 604800, "reset_at": 1789462965 } }, "spend_control": { "individual_limit": { "used": "1250", "limit": "12500" } } });
        assert!(codex_personal(&json));
        let meters = codex_meters(&json);
        assert_eq!(meters.len(), 1);
        assert_eq!(meters[0].used, 71.37);
        assert_eq!(meters[0].resets_at, Some(1789462965));
        json["plan_type"] = serde_json::json!("business");
        assert!(!codex_personal(&json));
        let meters = codex_meters(&json);
        assert_eq!(meters[1].summary(), "$50 / $500");
    }

    #[test]
    fn copilot_without_quota_is_not_available() {
        let json = serde_json::json!({ "quota_snapshots": {} });
        assert!(matches!(
            copilot_meters(&json),
            Err(e) if e.problem == Problem::NotAvailable
        ));
    }

    #[test]
    fn missing_credentials_file_is_not_available() {
        let path = std::env::temp_dir().join("usage-widget-test-missing.json");
        assert!(matches!(
            read_json_file(&path, "log in"),
            Err(e) if e.problem == Problem::NotAvailable
        ));
    }

    #[test]
    fn formatting() {
        assert_eq!(whole_percent(71.37), None);
        assert_eq!(whole_percent(87.0), Some(87.0));
        assert_eq!(whole_percent(55.00000000000001), Some(55.0));
        assert_eq!(money(62_440.0 * COPILOT_USD_PER_CREDIT), "624.40");
        assert_eq!(money(12_500.0 * CODEX_USD_PER_CREDIT), "500");
        assert_eq!(money(518.94), "518.94");
        assert_eq!(money(1000.0), "1,000");
        assert_eq!(money(12_345.5), "12,345.50");
        assert_eq!(window_label(18_000), "5h");
        assert_eq!(window_label(604_800), "week");
    }

    fn labels(meters: &[Meter]) -> Vec<(&str, f64, Option<i64>)> {
        meters
            .iter()
            .map(|m| (m.label.as_deref().unwrap_or(""), m.used, m.resets_at))
            .collect()
    }

    #[test]
    fn claude_windows_and_scoped_caps() {
        let json = serde_json::json!({
            "five_hour": { "utilization": 0.0, "resets_at": "2026-09-11T13:40:00.838217+00:00" },
            "seven_day": { "utilization": 53.0, "resets_at": "2026-09-15T20:00:00.838238+00:00" },
            "seven_day_opus": null,
            "extra_usage": { "monthly_limit": null, "used_credits": null },
            "limits": [
                { "kind": "session", "percent": 0, "scope": null },
                { "kind": "weekly_all", "percent": 53, "scope": null },
                {
                    "kind": "weekly_scoped",
                    "percent": 100,
                    "resets_at": "2026-09-15T19:59:59.838420+00:00",
                    "scope": { "model": { "display_name": "Fable" }, "surface": null }
                }
            ],
            "spend": { "used": { "amount_minor": 0, "exponent": 2 }, "limit": null }
        });
        assert_eq!(
            labels(&claude_meters(&json)),
            [
                ("5h", 0.0, Some(1_789_134_000)),
                ("week", 53.0, Some(1_789_502_400)),
                ("fable wk", 100.0, Some(1_789_502_399)),
            ]
        );
    }

    #[test]
    fn codex_weekly_only() {
        let json = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 65,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 346322,
                    "reset_at": 1789462965
                },
                "secondary_window": null
            },
            "spend_control": { "individual_limit": null }
        });
        assert_eq!(
            labels(&codex_meters(&json)),
            [("week", 65.0, Some(1_789_462_965))]
        );
    }

    /// Extraction keeps whatever precision a service sends; rounding happens only
    /// when the widget formats the number.
    #[test]
    fn fractional_percents_survive_extraction() {
        use serde_json::json;
        let codex = codex_meters(&json!({
            "rate_limit": { "primary_window": { "used_percent": 71.37, "limit_window_seconds": 604800 } }
        }));
        assert_eq!(codex[0].used, 71.37);

        let mut claude = claude_meters(&json!({ "five_hour": { "utilization": 33.25 } }));
        assert_eq!(claude[0].used, 33.25);
        apply_statusline(
            &mut claude,
            &json!({ "five_hour": { "used_percentage": 12.34 } }),
            0,
        );
        assert_eq!(claude[0].used, 12.34);
    }

    #[test]
    fn statusline_overrides_windows() {
        use serde_json::json;
        let mut meters = claude_meters(&json!({
            "five_hour": { "utilization": 3.0, "resets_at": "2026-09-11T13:40:00Z" },
            "seven_day": { "utilization": 53.0, "resets_at": "2026-09-15T20:00:00Z" },
            "limits": [{
                "kind": "weekly_scoped",
                "percent": 100,
                "scope": { "model": { "display_name": "Fable" } }
            }]
        }));
        apply_statusline(
            &mut meters,
            &json!({
                "five_hour": { "used_percentage": 41.5, "resets_at": 1_789_134_000 },
                "seven_day": { "used_percentage": 60, "resets_at": 1_789_502_400_000_i64 }
            }),
            0,
        );
        assert_eq!(
            labels(&meters),
            [
                ("5h", 41.5, Some(1_789_134_000)),
                ("week", 60.0, Some(1_789_502_400)),
                ("fable wk", 100.0, None),
            ]
        );

        let mut only = Vec::new();
        apply_statusline(
            &mut only,
            &json!({ "seven_day": { "used_percentage": 7 } }),
            0,
        );
        assert_eq!(labels(&only), [("week", 7.0, None)]);

        // A window that has since reset keeps the older reading instead.
        let mut reset = claude_meters(&json!({ "five_hour": { "utilization": 3.0 } }));
        apply_statusline(
            &mut reset,
            &json!({ "five_hour": { "used_percentage": 90, "resets_at": 1_000 } }),
            2_000,
        );
        assert_eq!(reset[0].used, 3.0);
    }

    #[test]
    fn claude_staleness_names_old_meters() {
        let now = now_unix();
        let labels = ["5h", "week", "fable wk"];
        let note = |live, snap, labels: &[&str]| claude_staleness(now, live, snap, labels);
        assert_eq!(note(Some(now - 5), Some(now - 60), &labels), None);
        // Fresh statusline, old full response: only the caps are old.
        assert_eq!(
            note(Some(now - 5), Some(now - 1800), &labels).as_deref(),
            Some("fable wk 30m old")
        );
        assert_eq!(note(Some(now - 5), Some(now - 1800), &["5h", "week"]), None);
        // No statusline, or an old one: everything is as old as the newest source.
        assert_eq!(
            note(None, Some(now - 1800), &labels).as_deref(),
            Some("30m old")
        );
        assert_eq!(
            note(Some(now - 1800), Some(now - 3600), &labels).as_deref(),
            Some("30m old")
        );
    }

    #[test]
    fn monthly_spend_hides_age_but_keeps_stale_errors() {
        let now = now_unix();
        for total in [0.0, 100.0] {
            let meters = claude_meters(&serde_json::json!({
                "extra_usage": { "used_credits": 10, "monthly_limit": total }
            }));
            assert!(spend_meter(&meters).is_some());
            let note =
                |at, blocked, problem| claude_note(now, None, Some(at), &meters, blocked, problem);
            assert_eq!(note(now - 1800, 0, None), None);
            assert_eq!(note(now - 60, now + 900, None), None);
            assert_eq!(note(now - 60, 0, Some("offline".into())), None);
            assert!(
                note(now - 1800, now + 900, None)
                    .unwrap()
                    .starts_with("rate limited")
            );
            assert_eq!(
                note(now - 1800, 0, Some("offline".into())).as_deref(),
                Some("offline")
            );
        }
        let mixed = claude_meters(&serde_json::json!({
            "five_hour": { "utilization": 20 },
            "extra_usage": { "used_credits": 10, "monthly_limit": 100 }
        }));
        assert!(spend_meter(&mixed).is_none());
        assert_eq!(
            claude_note(now, None, Some(now - 1800), &mixed, 0, None).as_deref(),
            Some("30m old")
        );
    }

    #[test]
    fn renewal_looked_up_for_another_organization_is_dropped() {
        let config = crate::config::Claude::default();
        let mut state = ClaudeState {
            renewal: Some((
                0,
                Cycle {
                    verb: "renews".into(),
                    at: 1,
                    date_only: true,
                },
            )),
            renewal_org: Some("a".into()),
            renewal_attempt: 5,
            ..Default::default()
        };
        let (cycle, _) = claude_renewal(&config, &mut state, 10, &[], Some("a"), None);
        assert!(cycle.is_none()); // browser_cookies is off
        assert!(state.renewal.is_some());
        claude_renewal(&config, &mut state, 10, &[], Some("b"), None);
        assert!(state.renewal.is_none());
        assert_eq!(state.renewal_attempt, 0);
    }

    #[test]
    fn renewal_looked_up_for_another_plan_is_dropped() {
        let config = crate::config::Claude::default();
        let cycle = Cycle {
            verb: "renews".into(),
            at: 1,
            date_only: false,
        };
        let mut state = ClaudeState {
            renewal: Some((0, cycle)),
            renewal_plan: Some("Max 5x".into()),
            renewal_attempt: 5,
            ..Default::default()
        };
        claude_renewal(&config, &mut state, 10, &[], None, Some("Max 5x"));
        assert!(state.renewal.is_some());
        claude_renewal(&config, &mut state, 10, &[], None, Some("Max 20x"));
        assert!(state.renewal.is_none());
        assert_eq!(state.renewal_attempt, 0);
    }

    #[test]
    fn monthly_spend_skips_manual_and_browser_renewal() {
        for total in [0.0, 100.0] {
            for date in ["invalid", "2099-01-01"] {
                let config = crate::config::Claude {
                    browser_cookies: true,
                    renewal_date: Some(date.into()),
                    ..Default::default()
                };
                let mut state = ClaudeState {
                    renewal: Some((
                        0,
                        Cycle {
                            verb: "renews".into(),
                            at: 1,
                            date_only: true,
                        },
                    )),
                    ..Default::default()
                };
                let meters = claude_meters(&serde_json::json!({
                    "extra_usage": { "used_credits": 10, "monthly_limit": total }
                }));
                let (cycle, error) =
                    claude_renewal(&config, &mut state, now_unix(), &meters, None, None);
                assert!(cycle.is_none());
                assert!(error.is_none());
                assert_eq!(state.renewal_attempt, 0);
            }
        }
    }

    #[test]
    fn claude_call_gating() {
        let now = 1_000_000;
        let idle = ClaudeState::default();
        assert!(!claude_should_call(true, now, Some(now - 60), &idle));
        assert!(!claude_should_call(
            true,
            now,
            Some(now - CLAUDE_POLL_SECS + 1),
            &idle
        ));
        assert!(claude_should_call(
            true,
            now,
            Some(now - CLAUDE_POLL_SECS),
            &idle
        ));
        assert!(claude_should_call(true, now, None, &idle));
        assert!(!claude_should_call(false, now, None, &idle));
        let blocked = ClaudeState {
            blocked_until: now + 60,
            ..Default::default()
        };
        assert!(!claude_should_call(true, now, None, &blocked));
        let recent = ClaudeState {
            last_attempt: now - 60,
            ..Default::default()
        };
        assert!(!claude_should_call(true, now, None, &recent));
    }

    #[test]
    fn claude_user_agent_names_claude_code() {
        assert_eq!(claude_user_agent(Some("2.1.300")), "claude-code/2.1.300");
        let fallback = format!("claude-code/{CLAUDE_CODE_VERSION}");
        assert_eq!(claude_user_agent(None), fallback);
        assert_eq!(claude_user_agent(Some("2.1.x")), fallback);
        assert_eq!(claude_user_agent(Some("")), fallback);
    }

    #[test]
    fn plan_names() {
        use serde_json::json;
        let claude = |sub: &str, tier: &str| {
            claude_plan(&json!({ "subscriptionType": sub, "rateLimitTier": tier }))
        };
        assert_eq!(
            claude("max", "default_claude_max_5x").as_deref(),
            Some("Max 5x")
        );
        assert_eq!(
            claude("max", "default_claude_max_20x").as_deref(),
            Some("Max 20x")
        );
        assert_eq!(claude("pro", "default_claude_ai").as_deref(), Some("Pro"));
        // Claude Code's profile names the kind "claude_pro" / "claude_max".
        assert_eq!(
            plan_name("claude_pro", Some("default_claude_ai")).as_deref(),
            Some("Pro")
        );
        assert_eq!(
            plan_name("claude_max", Some("default_claude_max_20x")).as_deref(),
            Some("Max 20x")
        );
        assert_eq!(claude("", "").as_deref(), None);

        let copilot = |plan: &str, sku: &str| {
            copilot_plan(&json!({ "copilot_plan": plan, "access_type_sku": sku }))
        };
        assert_eq!(
            copilot("enterprise", "copilot_enterprise_seat_quota").as_deref(),
            Some("Enterprise")
        );
        assert_eq!(
            copilot("individual", "copilot_pro_plus_monthly").as_deref(),
            Some("Pro+")
        );
        assert_eq!(
            copilot("individual", "monthly_subscriber").as_deref(),
            Some("Pro")
        );

        let codex = |plan: &str| codex_plan(&json!({ "plan_type": plan }));
        assert_eq!(codex("prolite").as_deref(), Some("Pro 100"));
        assert_eq!(codex("pro").as_deref(), Some("Pro 200"));
        assert_eq!(codex("promax").as_deref(), Some("Pro 500"));
        assert_eq!(codex("plus").as_deref(), Some("Plus"));
    }
}
