use crate::debug::{LogLevel, log_to_file, set_user_alert};
use crate::http_client;
use crate::project::AgentKind;
use crate::token_tracking::read_appended_lines;
use chrono::{DateTime, Datelike, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Claude,
    Codex,
    Antigravity,
    Zai,
}

impl Model {
    pub fn label(&self) -> &'static str {
        match self {
            Model::Claude => "claude",
            Model::Codex => "codex",
            Model::Antigravity => "antigravity",
            Model::Zai => "zai",
        }
    }

    pub fn all() -> &'static [Model] {
        &[Model::Claude, Model::Codex, Model::Antigravity, Model::Zai]
    }

    pub fn next(&self) -> Model {
        match self {
            Model::Claude => Model::Codex,
            Model::Codex => Model::Antigravity,
            Model::Antigravity => Model::Zai,
            Model::Zai => Model::Claude,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClaudeUsageData {
    pub today_messages: u64,
    pub today_sessions: u64,
    pub today_tool_calls: u64,
    pub today_tokens: u64,
    pub five_hour_pct: Option<f64>,
    pub seven_day_pct: Option<f64>,
    pub five_hour_resets: Option<String>,
    pub seven_day_resets: Option<String>,
    pub subscription_type: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ZaiUsageData {
    pub today_tokens: u64,
    pub today_calls: u64,
    #[allow(dead_code)] // deserialized from the z.ai usage API, not surfaced yet
    pub monthly_tokens: u64,
    #[allow(dead_code)] // deserialized from the z.ai usage API, not surfaced yet
    pub weekly_tokens: u64,
    #[allow(dead_code)] // deserialized from the z.ai usage API, not surfaced yet
    pub five_hour_tokens: u64,
    pub monthly_token_limit: Option<u64>,
    #[allow(dead_code)] // deserialized from the z.ai usage API, not surfaced yet
    pub monthly_usage_pct: Option<f64>,
    pub weekly_token_limit: Option<u64>,
    pub weekly_usage_pct: Option<f64>,
    pub five_hour_token_limit: Option<u64>,
    pub five_hour_usage_pct: Option<f64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CodexUsageData {
    pub today_tokens: u64,
    pub today_calls: u64,
    pub five_hour_tokens: u64,
    pub five_hour_usage_pct: Option<f64>,
    pub weekly_usage_pct: Option<f64>,
    pub five_hour_resets: Option<String>,
    pub weekly_resets: Option<String>,
    pub plan_type: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AntigravityUsageData {
    pub five_hour_pct: Option<f64>,
    pub seven_day_pct: Option<f64>,
    pub five_hour_resets: Option<String>,
    pub seven_day_resets: Option<String>,
    pub today_messages: u64,
    pub today_tokens: u64,
    pub today_sessions: u64,
    pub available: bool,
}

impl AntigravityUsageData {
    pub fn has_data(&self) -> bool {
        self.five_hour_pct.is_some()
            || self.seven_day_pct.is_some()
            || self.today_messages > 0
            || self.today_tokens > 0
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AntigravityQuotaSnapshot {
    pub five_hour_pct: Option<f64>,
    pub seven_day_pct: Option<f64>,
    pub five_hour_resets: Option<String>,
    pub seven_day_resets: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UsageData {
    pub visible_model: Model,
    pub claude: ClaudeUsageData,
    pub codex: CodexUsageData,
    pub antigravity: AntigravityUsageData,
    pub zai: ZaiUsageData,
}

impl Default for UsageData {
    fn default() -> Self {
        Self {
            visible_model: Model::Claude,
            claude: ClaudeUsageData::default(),
            codex: CodexUsageData::default(),
            antigravity: AntigravityUsageData::default(),
            zai: ZaiUsageData::default(),
        }
    }
}

/// One rate-limit window's remaining headroom, for display in harness
/// pickers. `percent_remaining` is already inverted from the underlying
/// "utilization"/"used" percentages `UsageData` stores.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageWindow {
    pub label: &'static str,
    pub percent_remaining: f64,
    pub reset_at: Option<DateTime<Utc>>,
}

/// Read-only view of all known usage windows for a harness, sourced from
/// the same cached `UsageData` the dashboard status bar reads. Returns an
/// empty vec when the harness has no usage support (OpenCode, Pi) or no
/// data has been fetched yet — callers should omit the harness entirely
/// in that case, never render a placeholder.
pub fn usage_windows_for(agent: &AgentKind, data: &UsageData) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    match agent {
        AgentKind::Claude => {
            if let Some(pct) = data.claude.five_hour_pct {
                windows.push(UsageWindow {
                    label: "5h",
                    percent_remaining: 100.0 - pct,
                    reset_at: data
                        .claude
                        .five_hour_resets
                        .as_deref()
                        .and_then(parse_reset),
                });
            }
            if let Some(pct) = data.claude.seven_day_pct {
                windows.push(UsageWindow {
                    label: "7d",
                    percent_remaining: 100.0 - pct,
                    reset_at: data
                        .claude
                        .seven_day_resets
                        .as_deref()
                        .and_then(parse_reset),
                });
            }
        }
        AgentKind::Codex => {
            if let Some(pct) = data.codex.five_hour_usage_pct {
                windows.push(UsageWindow {
                    label: "5h",
                    percent_remaining: 100.0 - pct,
                    reset_at: data.codex.five_hour_resets.as_deref().and_then(parse_reset),
                });
            }
            if let Some(pct) = data.codex.weekly_usage_pct {
                windows.push(UsageWindow {
                    label: "7d",
                    percent_remaining: 100.0 - pct,
                    reset_at: data.codex.weekly_resets.as_deref().and_then(parse_reset),
                });
            }
        }
        AgentKind::Antigravity => {
            if let Some(pct) = data.antigravity.five_hour_pct {
                windows.push(UsageWindow {
                    label: "5h",
                    percent_remaining: 100.0 - pct,
                    reset_at: data
                        .antigravity
                        .five_hour_resets
                        .as_deref()
                        .and_then(parse_reset),
                });
            }
            if let Some(pct) = data.antigravity.seven_day_pct {
                windows.push(UsageWindow {
                    label: "7d",
                    percent_remaining: 100.0 - pct,
                    reset_at: data
                        .antigravity
                        .seven_day_resets
                        .as_deref()
                        .and_then(parse_reset),
                });
            }
        }
        // No usage/quota API is known for these harnesses today; fail
        // silently rather than guessing at a shape.
        AgentKind::Opencode | AgentKind::Pi => {}
    }
    windows
}

fn parse_reset(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Same as [`usage_windows_for`] but keyed by `SessionKind`, for callers
/// (like the add-session picker) that only have a session kind on hand.
/// Session kinds with no corresponding agent harness (terminal, editor,
/// TODOs, ...) always report empty.
pub fn usage_windows_for_session_kind(
    kind: &crate::project::SessionKind,
    data: &UsageData,
) -> Vec<UsageWindow> {
    use crate::project::SessionKind;
    let agent = match kind {
        SessionKind::Claude => AgentKind::Claude,
        SessionKind::Opencode => AgentKind::Opencode,
        SessionKind::Codex => AgentKind::Codex,
        SessionKind::Pi => AgentKind::Pi,
        SessionKind::Antigravity => AgentKind::Antigravity,
        _ => return Vec::new(),
    };
    usage_windows_for(&agent, data)
}

/// Renders the secondary usage line shown under a harness option in the
/// pickers, e.g. `5h 62% left · resets in 3h   7d 90% left`. Shared by
/// both pickers so the wording/format stays identical. Returns `None`
/// for an empty window list so callers can skip the line entirely rather
/// than rendering a blank one.
pub fn format_usage_summary(windows: &[UsageWindow]) -> Option<String> {
    if windows.is_empty() {
        return None;
    }
    let now = Utc::now();
    let parts: Vec<String> = windows
        .iter()
        .map(|w| {
            let pct = w.percent_remaining.round().clamp(0.0, 100.0) as i64;
            match w.reset_at {
                Some(reset_at) if reset_at > now => {
                    format!(
                        "{} {}% left · resets in {}",
                        w.label,
                        pct,
                        format_reset_duration(reset_at - now)
                    )
                }
                _ => format!("{} {}% left", w.label, pct),
            }
        })
        .collect();
    Some(parts.join("   "))
}

/// Cells in each window's bar in the embedded session sidebar. Sized so the
/// widest line (`7d ` + bar + ` 100% · 23h`) fits the sidebar's ~28 inner
/// columns without wrapping.
pub const SIDEBAR_USAGE_BAR_WIDTH: usize = 10;
/// Filled cell of a usage bar — the same glyph the dashboard status bar draws.
pub const USAGE_BAR_FILLED: char = '┃';
/// Empty cell of a usage bar.
pub const USAGE_BAR_EMPTY: char = '░';

/// Multi-line, bar-shaped variant of [`format_usage_summary`] for the narrow
/// embedded session sidebar: one window per line, drawn like the dashboard
/// status bar's usage bar — percentage **used** — e.g. `5h ┃┃┃┃░░░░░░ 38% · 3h`.
/// The sidebar colours the bar from the percentage, so keep the shape
/// `<label> <bar> <pct>%[ · <reset>]`. Returns `None` for an empty slice so the
/// sidebar omits the whole box rather than rendering an empty one.
pub fn format_sidebar_usage_windows(windows: &[UsageWindow]) -> Option<String> {
    if windows.is_empty() {
        return None;
    }
    let now = Utc::now();
    let lines: Vec<String> = windows
        .iter()
        .map(|w| {
            let used = (100.0 - w.percent_remaining).clamp(0.0, 100.0);
            let filled = ((used / 100.0) * SIDEBAR_USAGE_BAR_WIDTH as f64).round() as usize;
            let bar = format!(
                "{}{}",
                USAGE_BAR_FILLED.to_string().repeat(filled),
                USAGE_BAR_EMPTY
                    .to_string()
                    .repeat(SIDEBAR_USAGE_BAR_WIDTH - filled),
            );
            let pct = used.round() as i64;
            match w.reset_at {
                Some(reset_at) if reset_at > now => format!(
                    "{} {bar} {pct}% · {}",
                    w.label,
                    format_reset_duration(reset_at - now)
                ),
                _ => format!("{} {bar} {pct}%", w.label),
            }
        })
        .collect();
    Some(lines.join("\n"))
}

fn format_reset_duration(remaining: chrono::Duration) -> String {
    let minutes = remaining.num_minutes().max(1);
    if minutes < 60 {
        format!("{minutes}m")
    } else if minutes < 60 * 24 {
        format!("{}h", minutes / 60)
    } else {
        format!("{}d", minutes / (60 * 24))
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatsCache {
    daily_activity: Vec<DailyActivity>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DailyActivity {
    date: String,
    message_count: u64,
    session_count: u64,
    tool_call_count: u64,
}

#[derive(Debug, Deserialize)]
struct ConversationEntry {
    timestamp: Option<String>,
    message: Option<ConversationMessage>,
}

#[derive(Debug, Deserialize)]
struct ConversationMessage {
    usage: Option<ConversationUsage>,
}

#[derive(Debug, Deserialize)]
struct ConversationUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

#[derive(Debug, Deserialize)]
struct RateLimitResponse {
    five_hour: Option<RateLimitWindow>,
    seven_day: Option<RateLimitWindow>,
}

#[derive(Debug, Clone, Deserialize)]
struct RateLimitWindow {
    utilization: f64,
    resets_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credentials {
    claude_ai_oauth: Option<OAuthCreds>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthCreds {
    access_token: String,
    subscription_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CodexSessionEvent {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    event_type: String,
    payload: Option<CodexEventPayload>,
}

#[derive(Debug, Deserialize)]
struct CodexEventPayload {
    #[serde(rename = "type")]
    payload_type: Option<String>,
    info: Option<CodexEventInfo>,
    rate_limits: Option<CodexRateLimits>,
}

#[derive(Debug, Deserialize)]
struct CodexEventInfo {
    total_token_usage: Option<CodexTokenUsage>,
    last_token_usage: Option<CodexTokenUsage>,
}

#[derive(Debug, Deserialize)]
struct CodexTokenUsage {
    total_tokens: Option<u64>,
}

#[derive(Debug, Deserialize, Clone)]
struct CodexRateLimits {
    primary: Option<CodexRateLimitWindow>,
    secondary: Option<CodexRateLimitWindow>,
    plan_type: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
struct CodexRateLimitWindow {
    used_percent: Option<f64>,
    window_minutes: Option<u64>,
    resets_at: Option<i64>,
}

pub struct UsageManager {
    data: Arc<Mutex<UsageData>>,
    last_stats_refresh: Option<Instant>,
    last_oauth_refresh: Option<Instant>,
    last_cycle: Instant,
    cycle_interval_secs: u64,
    zai_enabled: bool,
    codex_enabled: bool,
    zai_monthly_limit: Option<u64>,
    zai_weekly_limit: Option<u64>,
    zai_five_hour_limit: Option<u64>,
    stats_state: Arc<Mutex<StatsRefreshState>>,
    stats_refresh_inflight: Arc<AtomicBool>,
    oauth_refresh_inflight: Arc<AtomicBool>,
    /// Set when the filesystem watcher reported transcript changes that
    /// have not been folded into a stats refresh yet.
    stats_dirty_pending: bool,
    /// Disabled in `new_for_test` so tests never spawn external commands
    /// (`agy`) or make network requests.
    skip_external_refresh: bool,
}

/// Change-detection state owned by the background stats refresh so the
/// main thread never has to walk the filesystem to compute signatures.
#[derive(Default)]
struct StatsRefreshState {
    last_claude_today_signature: Option<u64>,
    last_codex_usage_signature: Option<u64>,
    claude_today: ClaudeTodayCache,
    antigravity_today: crate::antigravity_sessions::AntigravityTodayCache,
}

/// Per-file incremental tallies for today's Claude token count, so each
/// refresh parses only bytes appended since the previous one.
#[derive(Default)]
struct ClaudeTodayCache {
    day: String,
    files: HashMap<PathBuf, ClaudeTodayFileTally>,
}

#[derive(Default)]
struct ClaudeTodayFileTally {
    parsed_through: u64,
    tokens: u64,
}

impl UsageManager {
    pub fn new(
        zai_enabled: bool,
        zai_monthly_limit: Option<u64>,
        zai_weekly_limit: Option<u64>,
        zai_five_hour_limit: Option<u64>,
    ) -> Self {
        let mut data = UsageData::default();
        data.zai.monthly_token_limit = zai_monthly_limit;
        data.zai.weekly_token_limit = zai_weekly_limit;
        data.zai.five_hour_token_limit = zai_five_hour_limit;
        Self {
            data: Arc::new(Mutex::new(data)),
            last_stats_refresh: None,
            last_oauth_refresh: None,
            last_cycle: Instant::now(),
            cycle_interval_secs: 5,
            zai_enabled,
            codex_enabled: true,
            zai_monthly_limit,
            zai_weekly_limit,
            zai_five_hour_limit,
            stats_state: Arc::new(Mutex::new(StatsRefreshState::default())),
            stats_refresh_inflight: Arc::new(AtomicBool::new(false)),
            oauth_refresh_inflight: Arc::new(AtomicBool::new(false)),
            stats_dirty_pending: false,
            skip_external_refresh: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        let mut manager = Self::new(false, None, None, None);
        manager.skip_external_refresh = true;
        manager
    }

    pub fn get_data(&self) -> UsageData {
        self.data.lock().unwrap().clone()
    }

    /// Seed the cached windows, as a refresh would.
    #[cfg(test)]
    pub(crate) fn set_data_for_test(&self, data: UsageData) {
        *self.data.lock().unwrap() = data;
    }

    pub fn stats_refresh_inflight(&self) -> bool {
        self.stats_refresh_inflight.load(Ordering::Acquire)
    }

    pub fn cycle_visible_model(&mut self) {
        let mut data = self.data.lock().unwrap();
        let mut next = data.visible_model;
        for _ in 0..Model::all().len() {
            next = next.next();
            if self.model_enabled(next, &data) {
                data.visible_model = next;
                return;
            }
        }
    }

    pub fn should_cycle(&self) -> bool {
        let data = self.data.lock().unwrap();
        if !self.model_enabled(data.visible_model, &data) {
            return true;
        }
        let enabled_models = Model::all()
            .iter()
            .filter(|&&m| self.model_enabled(m, &data))
            .count();
        enabled_models > 1 && self.last_cycle.elapsed().as_secs() >= self.cycle_interval_secs
    }

    /// `stats_hint` comes from the filesystem watcher: `None` means no
    /// watcher is running (refresh on the legacy 30s interval);
    /// `Some(dirty)` means transcripts did/did not change since the
    /// last check, so the interval becomes a long fallback and work
    /// only happens when something actually changed.
    pub fn refresh(&mut self, stats_hint: Option<bool>) {
        let now = Instant::now();

        if self.should_cycle() {
            self.cycle_visible_model();
            self.last_cycle = now;
        }

        if stats_hint == Some(true) {
            self.stats_dirty_pending = true;
        }
        let watcher_active = stats_hint.is_some();
        let should_refresh_stats = match self.last_stats_refresh {
            None => true,
            Some(t) => {
                let elapsed = now.duration_since(t).as_secs();
                if watcher_active {
                    (self.stats_dirty_pending && elapsed >= 15) || elapsed >= 300
                } else {
                    elapsed >= 30
                }
            }
        };

        // refresh() runs on the main thread every tick: it must only decide
        // whether to spawn, never touch the filesystem. The stats refresh
        // (signature walks + JSONL parsing) grows with the day's transcript
        // volume and used to stall input handling here.
        if should_refresh_stats && !self.stats_refresh_inflight.swap(true, Ordering::SeqCst) {
            self.last_stats_refresh = Some(now);
            self.stats_dirty_pending = false;
            let data = Arc::clone(&self.data);
            let state = Arc::clone(&self.stats_state);
            let inflight = Arc::clone(&self.stats_refresh_inflight);
            let spawn = std::thread::Builder::new()
                .name("usage-stats".to_string())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        refresh_claude_stats(&data, &state);
                        refresh_codex_stats(&data, &state);
                        refresh_antigravity_stats(&data, &state);
                    }));
                    inflight.store(false, Ordering::SeqCst);
                    if result.is_err() {
                        log_to_file(
                            LogLevel::Error,
                            "usage",
                            "usage-stats thread panicked; see panic log entry for details",
                        );
                    }
                });

            if let Err(err) = spawn {
                self.stats_refresh_inflight.store(false, Ordering::SeqCst);
                log_to_file(
                    LogLevel::Error,
                    "usage",
                    &format!("failed to spawn usage-stats thread: {err}"),
                );
            }
        }

        let should_refresh_oauth = !self.skip_external_refresh
            && self
                .last_oauth_refresh
                .map(|t| now.duration_since(t).as_secs() >= 60)
                .unwrap_or(true);

        if should_refresh_oauth && !self.oauth_refresh_inflight.swap(true, Ordering::SeqCst) {
            self.last_oauth_refresh = Some(now);
            let data = Arc::clone(&self.data);
            let inflight = Arc::clone(&self.oauth_refresh_inflight);
            let zai_enabled = self.zai_enabled;
            let monthly = self.zai_monthly_limit;
            let weekly = self.zai_weekly_limit;
            let five_hour = self.zai_five_hour_limit;
            let spawn = std::thread::Builder::new()
                .name("usage-refresh".to_string())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        fetch_rate_limits(&data);
                        fetch_antigravity_rate_limits(&data);
                        if zai_enabled {
                            fetch_zai_usage(&data, monthly, weekly, five_hour);
                        }
                    }));
                    inflight.store(false, Ordering::SeqCst);

                    if result.is_err() {
                        let mut d = data.lock().unwrap();
                        d.claude.last_error = Some("usage refresh thread panicked".to_string());
                        if zai_enabled {
                            d.zai.last_error = Some("usage refresh thread panicked".to_string());
                        }
                        log_to_file(
                            LogLevel::Error,
                            "usage",
                            "usage-refresh thread panicked; see panic log entry for details",
                        );
                        set_user_alert(
                            "Error: Usage refresh failed. Press D for the debug log.".to_string(),
                        );
                    }
                });

            if let Err(err) = spawn {
                self.oauth_refresh_inflight.store(false, Ordering::SeqCst);
                log_to_file(
                    LogLevel::Error,
                    "usage",
                    &format!("failed to spawn usage-refresh thread: {err}"),
                );
                set_user_alert("Error: Usage refresh failed. Press D for the debug log.".into());
            }
        }
    }

    fn model_enabled(&self, model: Model, data: &UsageData) -> bool {
        match model {
            Model::Claude => true,
            Model::Codex => self.codex_enabled,
            Model::Antigravity => data.antigravity.has_data(),
            Model::Zai => self.zai_enabled,
        }
    }
}

/// Runs on the `usage-stats` background thread only — reads the Claude
/// stats cache, walks today's transcripts for a change signature, and
/// recounts tokens when the signature moved.
fn refresh_claude_stats(data: &Arc<Mutex<UsageData>>, state: &Arc<Mutex<StatsRefreshState>>) {
    let Some(claude_dir) = dirs::home_dir().map(|h| h.join(".claude")) else {
        return;
    };

    let stats_path = claude_dir.join("stats-cache.json");
    let Ok(contents) = std::fs::read_to_string(&stats_path) else {
        return;
    };

    let Ok(cache) = serde_json::from_str::<StatsCache>(&contents) else {
        return;
    };

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let today_stats = cache.daily_activity.iter().find(|d| d.date == today);

    {
        let mut data = data.lock().unwrap();
        if let Some(stats) = today_stats {
            data.claude.today_messages = stats.message_count;
            data.claude.today_sessions = stats.session_count;
            data.claude.today_tool_calls = stats.tool_call_count;
        } else {
            data.claude.today_messages = 0;
            data.claude.today_sessions = 0;
            data.claude.today_tool_calls = 0;
        }
    }

    let today_signature = claude_today_signature(&today);
    let signature_changed = {
        let mut state = state.lock().unwrap();
        if state.last_claude_today_signature == Some(today_signature) {
            false
        } else {
            state.last_claude_today_signature = Some(today_signature);
            true
        }
    };
    if signature_changed {
        // Take the per-file cache out for the duration of the parse;
        // only one usage-stats refresh runs at a time (inflight guard).
        let mut cache = std::mem::take(&mut state.lock().unwrap().claude_today);
        let tokens = calculate_claude_today_tokens(&today, &mut cache);
        state.lock().unwrap().claude_today = cache;
        data.lock().unwrap().claude.today_tokens = tokens;
    }
}

/// Runs on the `usage-stats` background thread only — re-parses today's
/// (and yesterday's) Codex transcripts when their signature moved.
fn refresh_codex_stats(data: &Arc<Mutex<UsageData>>, state: &Arc<Mutex<StatsRefreshState>>) {
    let codex_signature = codex_usage_signature();
    let unchanged = state.lock().unwrap().last_codex_usage_signature == Some(codex_signature);
    let stats = if unchanged {
        data.lock().unwrap().codex.clone()
    } else {
        let stats = calculate_codex_usage();
        state.lock().unwrap().last_codex_usage_signature = Some(codex_signature);
        stats
    };

    let sessions_path = codex_sessions_root()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<none>".to_string());
    let summary = format!(
        "codex refresh path={} 5h_pct={:?} 7d_pct={:?} 5h_reset={:?} 7d_reset={:?} plan={:?} today_tokens={} five_hour_tokens={} calls={}",
        sessions_path,
        stats.five_hour_usage_pct,
        stats.weekly_usage_pct,
        stats.five_hour_resets,
        stats.weekly_resets,
        stats.plan_type,
        stats.today_tokens,
        stats.five_hour_tokens,
        stats.today_calls
    );
    log_to_file(LogLevel::Debug, "usage", &summary);

    if stats.five_hour_usage_pct.is_none() && stats.weekly_usage_pct.is_none() {
        log_to_file(
            LogLevel::Debug,
            "usage",
            "codex refresh: no rate-limit percentages found, using token fallback display",
        );
    }

    if unchanged {
        return;
    }

    let mut data = data.lock().unwrap();
    data.codex.today_tokens = stats.today_tokens;
    data.codex.today_calls = stats.today_calls;
    data.codex.five_hour_tokens = stats.five_hour_tokens;
    data.codex.five_hour_usage_pct = stats.five_hour_usage_pct;
    data.codex.weekly_usage_pct = stats.weekly_usage_pct;
    data.codex.five_hour_resets = stats.five_hour_resets.clone();
    data.codex.weekly_resets = stats.weekly_resets.clone();
    data.codex.plan_type = stats.plan_type.clone();
}

/// Runs on the `usage-stats` background thread only — scans today's
/// Antigravity transcripts incrementally via `AntigravityTodayCache`.
fn refresh_antigravity_stats(data: &Arc<Mutex<UsageData>>, state: &Arc<Mutex<StatsRefreshState>>) {
    let mut cache = std::mem::take(&mut state.lock().unwrap().antigravity_today);
    let stats = cache.calculate_today_stats();
    state.lock().unwrap().antigravity_today = cache;

    let mut data = data.lock().unwrap();
    data.antigravity.today_messages = stats.today_messages;
    data.antigravity.today_tokens = stats.today_tokens;
    data.antigravity.today_sessions = stats.today_sessions;
}

#[derive(Debug, Deserialize)]
struct AgyUsageResponse {
    status: Option<String>,
    command: Option<AgyUsageCommand>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageCommand {
    name: Option<String>,
    data: Option<AgyUsageCommandData>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageCommandData {
    #[serde(default)]
    groups: Vec<AgyUsageGroup>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageGroup {
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<AgyUsageBucket>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageBucket {
    window: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

/// Pure parser for `agy usage --json` output. Converts `remaining_fraction`
/// (`0.0..=1.0` remaining) to AMF's used-percentage (`0.0..=100.0` used) and
/// fails soft (`None`) on non-SUCCESS responses, malformed JSON, or empty
/// bucket groups.
pub fn parse_antigravity_usage_json(raw: &str) -> Option<AntigravityQuotaSnapshot> {
    let parsed: AgyUsageResponse = serde_json::from_str(raw).ok()?;
    if parsed.status.as_deref() != Some("SUCCESS") {
        return None;
    }
    let command = parsed.command?;
    if command.name.as_deref().is_some_and(|n| n != "usage") {
        return None;
    }
    let groups = command.data?.groups;
    let group = groups
        .iter()
        .find(|g| {
            !g.buckets.is_empty()
                && g.name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains("gemini"))
        })
        .or_else(|| groups.iter().find(|g| !g.buckets.is_empty()))?;

    let mut snapshot = AntigravityQuotaSnapshot::default();
    for bucket in &group.buckets {
        let Some(window) = bucket.window.as_deref() else {
            continue;
        };
        let used_pct = bucket
            .remaining_fraction
            .filter(|f| f.is_finite())
            .map(|frac| ((1.0 - frac).clamp(0.0, 1.0)) * 100.0);
        let reset_time = bucket
            .reset_time
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        match window {
            "5h" if used_pct.is_some() => {
                snapshot.five_hour_pct = used_pct;
                snapshot.five_hour_resets = reset_time;
            }
            "weekly" if used_pct.is_some() => {
                snapshot.seven_day_pct = used_pct;
                snapshot.seven_day_resets = reset_time;
            }
            _ => {}
        }
    }

    if snapshot.five_hour_pct.is_none() && snapshot.seven_day_pct.is_none() {
        return None;
    }
    Some(snapshot)
}

#[cfg(not(test))]
const ANTIGRAVITY_USAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

fn run_command_with_timeout(
    mut command: std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let read_all = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    };
    let stdout = read_all(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = read_all(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout.join();
            let _ = stderr.join();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("command timed out after {}s", timeout.as_secs()),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    Ok(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn fetch_antigravity_rate_limits(data: &Arc<Mutex<UsageData>>) {
    #[cfg(test)]
    {
        let _ = data;
    }
    #[cfg(not(test))]
    fetch_antigravity_rate_limits_with(data, || {
        let mut cmd = std::process::Command::new(crate::antigravity::BINARY);
        cmd.args(["usage", "--json"]);
        run_command_with_timeout(cmd, ANTIGRAVITY_USAGE_TIMEOUT)
    });
}

fn fetch_antigravity_rate_limits_with<F>(data: &Arc<Mutex<UsageData>>, run: F)
where
    F: FnOnce() -> std::io::Result<std::process::Output>,
{
    let output = match run() {
        Ok(output) => output,
        Err(err) => {
            if err.kind() == std::io::ErrorKind::NotFound {
                data.lock().unwrap().antigravity.available = false;
            }
            log_to_file(
                LogLevel::Debug,
                "usage",
                &format!("antigravity usage: failed to execute agy: {err}"),
            );
            return;
        }
    };

    if !output.status.success() {
        log_to_file(
            LogLevel::Debug,
            "usage",
            &format!("antigravity usage: agy exited with {}", output.status),
        );
        return;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some(snapshot) = parse_antigravity_usage_json(&stdout) else {
        log_to_file(
            LogLevel::Debug,
            "usage",
            "antigravity usage: no quota snapshot parsed from agy output",
        );
        return;
    };

    let mut d = data.lock().unwrap();
    d.antigravity.available = true;
    d.antigravity.five_hour_pct = snapshot.five_hour_pct;
    d.antigravity.seven_day_pct = snapshot.seven_day_pct;
    d.antigravity.five_hour_resets = snapshot.five_hour_resets;
    d.antigravity.seven_day_resets = snapshot.seven_day_resets;
    log_to_file(
        LogLevel::Debug,
        "usage",
        &format!(
            "antigravity usage: parsed windows 5h={:?} 7d={:?}",
            d.antigravity.five_hour_pct, d.antigravity.seven_day_pct
        ),
    );
}

fn fetch_rate_limits(data: &Arc<Mutex<UsageData>>) {
    let Some(claude_dir) = dirs::home_dir().map(|h| h.join(".claude")) else {
        log_to_file(
            LogLevel::Debug,
            "usage",
            "claude oauth usage: home_dir unavailable",
        );
        return;
    };

    let creds_path = claude_dir.join(".credentials.json");
    let Ok(contents) = std::fs::read_to_string(&creds_path) else {
        log_to_file(
            LogLevel::Debug,
            "usage",
            &format!(
                "claude oauth usage: credentials file missing/unreadable at {}",
                creds_path.display()
            ),
        );
        return;
    };

    let Ok(creds) = serde_json::from_str::<Credentials>(&contents) else {
        log_to_file(
            LogLevel::Warn,
            "usage",
            "claude oauth usage: failed to parse credentials JSON",
        );
        return;
    };

    let Some(oauth) = creds.claude_ai_oauth else {
        log_to_file(
            LogLevel::Debug,
            "usage",
            "claude oauth usage: claude_ai_oauth not present in credentials",
        );
        return;
    };

    log_to_file(
        LogLevel::Debug,
        "usage",
        &format!(
            "claude oauth usage: requesting oauth usage endpoint (sub={:?})",
            oauth.subscription_type
        ),
    );

    {
        let mut d = data.lock().unwrap();
        d.claude.subscription_type = oauth.subscription_type;
    }

    let result = http_client::https_agent()
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", &format!("Bearer {}", oauth.access_token))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.1.42")
        .header("Content-Type", "application/json")
        .call();

    match result {
        Ok(mut response) => {
            log_to_file(
                LogLevel::Debug,
                "usage",
                "claude oauth usage: HTTP request succeeded; parsing body",
            );
            let body = match response.body_mut().read_to_string() {
                Ok(b) => b,
                Err(e) => {
                    let mut d = data.lock().unwrap();
                    d.claude.last_error = Some(format!("Read error: {}", e));
                    log_to_file(
                        LogLevel::Warn,
                        "usage",
                        &format!("claude oauth usage: body read error: {e}"),
                    );
                    return;
                }
            };

            match serde_json::from_str::<RateLimitResponse>(&body) {
                Ok(resp) => {
                    let mut d = data.lock().unwrap();
                    d.claude.five_hour_pct = resp.five_hour.as_ref().map(|w| w.utilization);
                    d.claude.five_hour_resets =
                        resp.five_hour.as_ref().and_then(|w| w.resets_at.clone());
                    d.claude.seven_day_pct = resp.seven_day.as_ref().map(|w| w.utilization);
                    d.claude.seven_day_resets =
                        resp.seven_day.as_ref().and_then(|w| w.resets_at.clone());
                    d.claude.last_error = None;
                    log_to_file(
                        LogLevel::Debug,
                        "usage",
                        &format!(
                            "claude oauth usage: parsed windows 5h={:?} 7d={:?}",
                            d.claude.five_hour_pct, d.claude.seven_day_pct
                        ),
                    );
                }
                Err(e) => {
                    let mut d = data.lock().unwrap();
                    d.claude.last_error = Some(format!("Parse error: {}", e));
                    let snippet: String = body.chars().take(240).collect();
                    log_to_file(
                        LogLevel::Warn,
                        "usage",
                        &format!(
                            "claude oauth usage: parse error: {e}; body_prefix={}",
                            snippet.replace('\n', "\\n")
                        ),
                    );
                }
            }
        }
        Err(e) => {
            let mut d = data.lock().unwrap();
            d.claude.last_error = Some(format!("HTTP error: {}", e));
            log_to_file(
                LogLevel::Warn,
                "usage",
                &format!("claude oauth usage: HTTP error: {e}"),
            );
        }
    }
}

fn fetch_zai_usage(
    _data: &Arc<Mutex<UsageData>>,
    _monthly_limit: Option<u64>,
    _weekly_limit: Option<u64>,
    _five_hour_limit: Option<u64>,
) {
}

fn calculate_claude_today_tokens(today: &str, cache: &mut ClaudeTodayCache) -> u64 {
    if cache.day != today {
        cache.files.clear();
        cache.day = today.to_string();
    }

    let Some(projects_dir) = dirs::home_dir().map(|h| h.join(".claude").join("projects")) else {
        return 0;
    };
    if !is_real_dir(&projects_dir) {
        return 0;
    }

    let Ok(proj_entries) = std::fs::read_dir(&projects_dir) else {
        return 0;
    };

    let mut total: u64 = 0;

    for proj_entry in proj_entries.flatten() {
        if !proj_entry
            .file_type()
            .map(|file_type| file_type.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let proj_path = proj_entry.path();

        let Ok(files) = std::fs::read_dir(&proj_path) else {
            continue;
        };

        for file_entry in files.flatten() {
            let file_path = file_entry.path();
            if file_path.extension().map(|e| e != "jsonl").unwrap_or(true) {
                continue;
            }

            // Only read files modified today as a quick filter
            let Ok(meta) = file_entry.metadata() else {
                continue;
            };
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            let mdate = chrono::DateTime::<chrono::Local>::from(mtime)
                .format("%Y-%m-%d")
                .to_string();
            if mdate != today {
                continue;
            }

            let tally = cache.files.entry(file_path.clone()).or_default();
            if meta.len() < tally.parsed_through {
                // Truncated/rotated: recount this file from scratch.
                *tally = ClaudeTodayFileTally::default();
            }

            if let Ok((new_offset, bytes)) = read_appended_lines(&file_path, tally.parsed_through) {
                for line in bytes.split(|&byte| byte == b'\n') {
                    let Ok(entry) = serde_json::from_slice::<ConversationEntry>(line) else {
                        continue;
                    };
                    let Some(ref ts) = entry.timestamp else {
                        continue;
                    };
                    if !ts.starts_with(today) {
                        continue;
                    }
                    if let Some(msg) = entry.message
                        && let Some(usage) = msg.usage
                    {
                        tally.tokens += usage.input_tokens
                            + usage.output_tokens
                            + usage.cache_read_input_tokens
                            + usage.cache_creation_input_tokens;
                    }
                }
                tally.parsed_through = new_offset;
            }

            total += tally.tokens;
        }
    }

    total
}

fn claude_today_signature(today: &str) -> u64 {
    let Some(projects_dir) = dirs::home_dir().map(|h| h.join(".claude").join("projects")) else {
        return 0;
    };

    let mut hasher = DefaultHasher::new();
    today.hash(&mut hasher);
    projects_dir.hash(&mut hasher);

    let Ok(proj_entries) = std::fs::read_dir(&projects_dir) else {
        false.hash(&mut hasher);
        return hasher.finish();
    };
    true.hash(&mut hasher);

    let mut files = Vec::new();
    for proj_entry in proj_entries.flatten() {
        if !proj_entry
            .file_type()
            .map(|file_type| file_type.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let proj_path = proj_entry.path();

        let Ok(entries) = std::fs::read_dir(&proj_path) else {
            continue;
        };
        for file_entry in entries.flatten() {
            let file_path = file_entry.path();
            if file_path.extension().map(|e| e != "jsonl").unwrap_or(true) {
                continue;
            }

            let Ok(metadata) = file_entry.metadata() else {
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            let modified_day = chrono::DateTime::<chrono::Local>::from(modified)
                .format("%Y-%m-%d")
                .to_string();
            if modified_day == today {
                files.push(file_path);
            }
        }
    }

    hash_metadata_for_paths(&mut hasher, files);
    hasher.finish()
}

fn calculate_codex_usage() -> CodexUsageData {
    let Some(sessions_root) = codex_sessions_root() else {
        return CodexUsageData::default();
    };
    if !is_real_dir(&sessions_root) {
        return CodexUsageData::default();
    }

    let now_local = chrono::Local::now();
    let today = now_local.date_naive();
    let yesterday = (now_local - chrono::Duration::days(1)).date_naive();
    let five_hours_ago_utc = chrono::Utc::now() - chrono::Duration::hours(5);

    let mut candidates = Vec::with_capacity(2);
    for day in [today, yesterday] {
        candidates.push(
            sessions_root
                .join(format!("{:04}", day.year()))
                .join(format!("{:02}", day.month()))
                .join(format!("{:02}", day.day())),
        );
    }

    let mut stats = CodexUsageData::default();
    let mut latest_rate_limits_ts: Option<chrono::DateTime<chrono::Utc>> = None;

    for day_dir in candidates {
        if !is_real_dir(&day_dir) {
            continue;
        }

        let Ok(entries) = std::fs::read_dir(day_dir) else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }

            let Ok(contents) = std::fs::read_to_string(path) else {
                continue;
            };

            for line in contents.lines() {
                // Parse each line once: typed first, raw-Value extraction
                // only when the typed parse fails (schema drift).
                let event = match serde_json::from_str::<CodexSessionEvent>(line) {
                    Ok(event) => event,
                    Err(_) => {
                        if let Some((dt_utc, rate_limits)) =
                            extract_rate_limits_from_json_line(line)
                            && latest_rate_limits_ts.is_none_or(|latest| dt_utc > latest)
                        {
                            apply_codex_rate_limits(&mut stats, &rate_limits);
                            latest_rate_limits_ts = Some(dt_utc);
                        }
                        continue;
                    }
                };
                if event.event_type != "event_msg" {
                    continue;
                }

                let Some(payload) = event.payload else {
                    continue;
                };
                if payload.payload_type.as_deref() != Some("token_count") {
                    continue;
                }

                let Some(ts) = event.timestamp else {
                    continue;
                };
                let Ok(dt_fixed) = chrono::DateTime::parse_from_rfc3339(&ts) else {
                    continue;
                };
                let dt_local = dt_fixed.with_timezone(&chrono::Local);
                let dt_utc = dt_fixed.with_timezone(&chrono::Utc);
                // Structured path kept for compatibility with known schema.
                if let Some(rate_limits) = payload.rate_limits.clone()
                    && latest_rate_limits_ts.is_none_or(|latest| dt_utc > latest)
                {
                    apply_codex_rate_limits(&mut stats, &rate_limits);
                    latest_rate_limits_ts = Some(dt_utc);
                }

                let tokens = payload
                    .info
                    .and_then(|info| info.last_token_usage.or(info.total_token_usage))
                    .and_then(|usage| usage.total_tokens)
                    .unwrap_or(0);

                if dt_local.date_naive() == today {
                    stats.today_tokens = stats.today_tokens.saturating_add(tokens);
                    stats.today_calls = stats.today_calls.saturating_add(1);
                }

                if dt_utc >= five_hours_ago_utc {
                    stats.five_hour_tokens = stats.five_hour_tokens.saturating_add(tokens);
                }
            }
        }
    }

    if stats.five_hour_usage_pct.is_none()
        && stats.weekly_usage_pct.is_none()
        && let Some(limits) = find_latest_codex_rate_limits(&sessions_root)
    {
        apply_codex_rate_limits(&mut stats, &limits);
    }

    stats
}

fn codex_usage_signature() -> u64 {
    let Some(sessions_root) = codex_sessions_root() else {
        return 0;
    };

    let now_local = chrono::Local::now();
    let today = now_local.date_naive();
    let yesterday = (now_local - chrono::Duration::days(1)).date_naive();
    let candidate_dirs = [today, yesterday]
        .into_iter()
        .map(|day| {
            sessions_root
                .join(format!("{:04}", day.year()))
                .join(format!("{:02}", day.month()))
                .join(format!("{:02}", day.day()))
        })
        .collect::<Vec<_>>();

    let mut hasher = DefaultHasher::new();
    sessions_root.hash(&mut hasher);
    hash_metadata_for_paths(&mut hasher, candidate_dirs.clone());

    let mut files = Vec::new();
    for day_dir in candidate_dirs {
        if !is_real_dir(&day_dir) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(day_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
    }
    hash_metadata_for_paths(&mut hasher, files);
    hasher.finish()
}

fn hash_metadata_for_paths<I>(hasher: &mut impl Hasher, paths: I)
where
    I: IntoIterator<Item = PathBuf>,
{
    let mut paths = paths.into_iter().collect::<Vec<_>>();
    paths.sort();
    for path in paths {
        path.hash(hasher);
        match std::fs::metadata(&path) {
            Ok(metadata) => {
                true.hash(hasher);
                metadata.len().hash(hasher);
                metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_nanos())
                    .hash(hasher);
            }
            Err(_) => {
                false.hash(hasher);
            }
        }
    }
}

fn apply_codex_rate_limits(stats: &mut CodexUsageData, limits: &CodexRateLimits) {
    for window in [&limits.primary, &limits.secondary].into_iter().flatten() {
        match window.window_minutes {
            Some(300) => {
                stats.five_hour_usage_pct = window.used_percent;
                stats.five_hour_resets = window.resets_at.and_then(format_unix_reset);
            }
            Some(10_080) => {
                stats.weekly_usage_pct = window.used_percent;
                stats.weekly_resets = window.resets_at.and_then(format_unix_reset);
            }
            None
                // Some plans only return one unnamed window; treat it as 5h.
                if stats.five_hour_usage_pct.is_none() => {
                    stats.five_hour_usage_pct = window.used_percent;
                    stats.five_hour_resets = window.resets_at.and_then(format_unix_reset);
                }
            _ => {}
        }
    }

    stats.plan_type = limits.plan_type.clone();
}

fn format_unix_reset(epoch_seconds: i64) -> Option<String> {
    let dt = chrono::Local.timestamp_opt(epoch_seconds, 0).single()?;
    Some(dt.to_rfc3339())
}

/// How many of the most recent day-directories the rate-limit fallback
/// walk may scan. The session tree spans years and hundreds of MB; an
/// unbounded walk here used to re-read all of it.
const CODEX_FALLBACK_WALK_MAX_DAYS: usize = 7;

/// Fallback when today's/yesterday's transcripts contain no rate-limit
/// lines: scan the most recent day-directories (newest first, bounded)
/// for the latest one. The result — even a miss — is cached for the
/// process lifetime; rate limits older than a week are stale anyway.
fn find_latest_codex_rate_limits(sessions_root: &std::path::Path) -> Option<CodexRateLimits> {
    static FALLBACK_RATE_LIMITS: OnceLock<Option<CodexRateLimits>> = OnceLock::new();
    FALLBACK_RATE_LIMITS
        .get_or_init(|| {
            let mut day_dirs = collect_codex_day_dirs(sessions_root);
            // YYYY/MM/DD components are zero-padded, so the
            // lexicographic path order is chronological.
            day_dirs.sort();
            for day_dir in day_dirs
                .into_iter()
                .rev()
                .take(CODEX_FALLBACK_WALK_MAX_DAYS)
            {
                let mut newest: Option<(chrono::DateTime<chrono::Utc>, CodexRateLimits)> = None;
                let Ok(files) = std::fs::read_dir(&day_dir) else {
                    continue;
                };
                for file in files.flatten() {
                    let path = file.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                        continue;
                    }
                    let Ok(contents) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    for line in contents.lines() {
                        if let Some((dt_utc, rate_limits)) = rate_limits_from_codex_line(line)
                            && newest.as_ref().is_none_or(|(prev, _)| dt_utc > *prev)
                        {
                            newest = Some((dt_utc, rate_limits));
                        }
                    }
                }
                // Any hit in a newer day beats everything in older days.
                if let Some((_, limits)) = newest {
                    return Some(limits);
                }
            }
            None
        })
        .clone()
}

fn collect_codex_day_dirs(sessions_root: &std::path::Path) -> Vec<PathBuf> {
    let mut day_dirs = Vec::new();
    let Ok(year_dirs) = std::fs::read_dir(sessions_root) else {
        return day_dirs;
    };
    for year in year_dirs.flatten() {
        if !year
            .file_type()
            .map(|file_type| file_type.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let Ok(month_dirs) = std::fs::read_dir(year.path()) else {
            continue;
        };
        for month in month_dirs.flatten() {
            if !month
                .file_type()
                .map(|file_type| file_type.is_dir())
                .unwrap_or(false)
            {
                continue;
            }
            let Ok(dirs) = std::fs::read_dir(month.path()) else {
                continue;
            };
            for day in dirs.flatten() {
                if day
                    .file_type()
                    .map(|file_type| file_type.is_dir())
                    .unwrap_or(false)
                {
                    day_dirs.push(day.path());
                }
            }
        }
    }
    day_dirs
}

/// Single-parse rate-limit extraction: typed first, raw-`Value` fallback
/// only when the typed parse fails.
fn rate_limits_from_codex_line(
    line: &str,
) -> Option<(chrono::DateTime<chrono::Utc>, CodexRateLimits)> {
    match serde_json::from_str::<CodexSessionEvent>(line) {
        Ok(event) => {
            if event.event_type != "event_msg" {
                return None;
            }
            let payload = event.payload?;
            if payload.payload_type.as_deref() != Some("token_count") {
                return None;
            }
            let rate_limits = payload.rate_limits?;
            let ts = event.timestamp?;
            let dt_utc = chrono::DateTime::parse_from_rfc3339(&ts)
                .ok()?
                .with_timezone(&chrono::Utc);
            Some((dt_utc, rate_limits))
        }
        Err(_) => extract_rate_limits_from_json_line(line),
    }
}

fn codex_sessions_root() -> Option<std::path::PathBuf> {
    let from_dirs = dirs::home_dir().map(|h| h.join(".codex").join("sessions"));
    if from_dirs.as_ref().is_some_and(|p| p.exists()) {
        return from_dirs;
    }

    let from_env = std::env::var("HOME")
        .ok()
        .map(std::path::PathBuf::from)
        .map(|h| h.join(".codex").join("sessions"));
    if from_env.as_ref().is_some_and(|p| p.exists()) {
        return from_env;
    }

    let from_user_home = std::env::var("USER")
        .ok()
        .map(|u| std::path::PathBuf::from("/home").join(u))
        .map(|h| h.join(".codex").join("sessions"));
    if from_user_home.as_ref().is_some_and(|p| p.exists()) {
        return from_user_home;
    }

    from_dirs.or(from_env).or(from_user_home)
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
}

fn extract_rate_limits_from_json_line(
    line: &str,
) -> Option<(chrono::DateTime<chrono::Utc>, CodexRateLimits)> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("type")?.as_str()? != "event_msg" {
        return None;
    }

    let payload = value.get("payload")?;
    if payload.get("type")?.as_str()? != "token_count" {
        return None;
    }

    let rl = payload.get("rate_limits")?;
    if rl.is_null() {
        return None;
    }

    let parse_window = |w: &Value| -> Option<CodexRateLimitWindow> {
        Some(CodexRateLimitWindow {
            used_percent: w.get("used_percent").and_then(|v| v.as_f64()),
            window_minutes: w.get("window_minutes").and_then(|v| v.as_u64()),
            resets_at: w.get("resets_at").and_then(|v| v.as_i64()),
        })
    };

    let limits = CodexRateLimits {
        primary: rl.get("primary").and_then(parse_window),
        secondary: rl.get("secondary").and_then(parse_window),
        plan_type: rl
            .get("plan_type")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    };

    let ts = value.get("timestamp")?.as_str()?;
    let dt_utc = chrono::DateTime::parse_from_rfc3339(ts)
        .ok()?
        .with_timezone(&chrono::Utc);
    Some((dt_utc, limits))
}

#[cfg(test)]
mod usage_window_tests {
    use super::*;

    #[test]
    fn claude_reports_all_known_windows_with_reset_times() {
        let mut data = UsageData::default();
        data.claude.five_hour_pct = Some(38.0);
        data.claude.five_hour_resets = Some("2026-08-26T20:00:00Z".to_string());
        data.claude.seven_day_pct = Some(10.0);
        data.claude.seven_day_resets = Some("2026-08-30T00:00:00Z".to_string());

        let windows = usage_windows_for(&AgentKind::Claude, &data);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].percent_remaining, 62.0);
        assert!(windows[0].reset_at.is_some());
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].percent_remaining, 90.0);
        assert!(windows[1].reset_at.is_some());
    }

    #[test]
    fn missing_window_is_omitted_not_placeholdered() {
        let mut data = UsageData::default();
        data.claude.five_hour_pct = Some(50.0);
        // seven_day_pct left None: unknown, should not appear at all.

        let windows = usage_windows_for(&AgentKind::Claude, &data);

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "5h");
    }

    #[test]
    fn missing_reset_time_still_reports_the_percentage() {
        let mut data = UsageData::default();
        data.claude.five_hour_pct = Some(20.0);
        data.claude.five_hour_resets = None;

        let windows = usage_windows_for(&AgentKind::Claude, &data);

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].percent_remaining, 80.0);
        assert_eq!(windows[0].reset_at, None);
    }

    #[test]
    fn codex_reports_five_hour_and_weekly_windows() {
        let mut data = UsageData::default();
        data.codex.five_hour_usage_pct = Some(25.0);
        data.codex.weekly_usage_pct = Some(70.0);
        data.codex.weekly_resets = Some("2026-09-01T00:00:00Z".to_string());

        let windows = usage_windows_for(&AgentKind::Codex, &data);

        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert_eq!(windows[0].percent_remaining, 75.0);
        assert_eq!(windows[1].label, "7d");
        assert_eq!(windows[1].percent_remaining, 30.0);
        assert!(windows[1].reset_at.is_some());
    }

    #[test]
    fn opencode_and_pi_have_no_usage_source_and_always_report_empty() {
        let mut data = UsageData::default();
        // Even with unrelated fields populated, these harnesses have no
        // known accessor path — must stay empty, not fall through to
        // some other harness's numbers.
        data.claude.five_hour_pct = Some(1.0);
        data.codex.five_hour_usage_pct = Some(1.0);

        assert!(usage_windows_for(&AgentKind::Opencode, &data).is_empty());
        assert!(usage_windows_for(&AgentKind::Pi, &data).is_empty());
    }

    #[test]
    fn no_cached_data_at_all_reports_empty_for_every_harness() {
        let data = UsageData::default();
        for agent in [
            AgentKind::Claude,
            AgentKind::Opencode,
            AgentKind::Codex,
            AgentKind::Pi,
            AgentKind::Antigravity,
        ] {
            assert!(usage_windows_for(&agent, &data).is_empty());
        }
    }

    #[test]
    fn session_kind_mapping_matches_agent_kind_mapping() {
        use crate::project::SessionKind;

        let mut data = UsageData::default();
        data.claude.five_hour_pct = Some(38.0);

        assert_eq!(
            usage_windows_for_session_kind(&SessionKind::Claude, &data),
            usage_windows_for(&AgentKind::Claude, &data)
        );
        assert!(usage_windows_for_session_kind(&SessionKind::Terminal, &data).is_empty());
        assert!(usage_windows_for_session_kind(&SessionKind::Todos, &data).is_empty());
    }

    #[test]
    fn format_usage_summary_omits_when_empty() {
        assert_eq!(format_usage_summary(&[]), None);
    }

    #[test]
    fn format_sidebar_usage_windows_omits_when_empty() {
        assert_eq!(format_sidebar_usage_windows(&[]), None);
    }

    #[test]
    fn format_sidebar_usage_windows_is_one_bar_line_per_window() {
        let windows = vec![
            UsageWindow {
                label: "5h",
                percent_remaining: 62.4,
                reset_at: Some(Utc::now() + chrono::Duration::hours(3)),
            },
            UsageWindow {
                label: "7d",
                percent_remaining: 90.0,
                reset_at: None,
            },
        ];

        let text = format_sidebar_usage_windows(&windows).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        // Percentages are *used*, matching the dashboard bar (62.4% left →
        // 38% used → 4 of 10 cells). The reset clause is a live duration off
        // `Utc::now()`; pin the stable part.
        assert!(lines[0].starts_with("5h ┃┃┃┃░░░░░░ 38% · "));
        assert_eq!(lines[1], "7d ┃░░░░░░░░░ 10%");
    }

    #[test]
    fn format_sidebar_usage_windows_drops_past_reset_and_clamps_exhausted() {
        let windows = vec![UsageWindow {
            label: "5h",
            percent_remaining: -3.0,
            reset_at: Some(Utc::now() - chrono::Duration::minutes(5)),
        }];

        assert_eq!(
            format_sidebar_usage_windows(&windows).unwrap(),
            "5h ┃┃┃┃┃┃┃┃┃┃ 100%"
        );
    }

    #[test]
    fn format_sidebar_usage_windows_clamps_fresh_window_to_empty_bar() {
        // A fresh window the source reports slightly over 100% remaining must
        // not render a negative percentage or underflow the bar.
        let windows = vec![UsageWindow {
            label: "5h",
            percent_remaining: 100.6,
            reset_at: None,
        }];

        assert_eq!(
            format_sidebar_usage_windows(&windows).unwrap(),
            "5h ░░░░░░░░░░ 0%"
        );
    }

    #[test]
    fn format_sidebar_usage_windows_widest_line_fits_the_sidebar() {
        let windows = vec![UsageWindow {
            label: "7d",
            percent_remaining: 0.0,
            reset_at: Some(Utc::now() + chrono::Duration::hours(23)),
        }];

        let text = format_sidebar_usage_windows(&windows).unwrap();
        assert!(text.chars().count() <= 28, "{text:?} is too wide");
    }

    #[test]
    fn format_usage_summary_clamps_percentage_above_100() {
        let windows = vec![UsageWindow {
            label: "7d",
            percent_remaining: 103.2,
            reset_at: None,
        }];

        assert_eq!(format_usage_summary(&windows).unwrap(), "7d 100% left");
    }

    #[test]
    fn format_usage_summary_joins_multiple_windows_with_reset_times() {
        let windows = vec![
            UsageWindow {
                label: "5h",
                percent_remaining: 62.0,
                reset_at: Some(Utc::now() + chrono::Duration::hours(3)),
            },
            UsageWindow {
                label: "7d",
                percent_remaining: 90.0,
                reset_at: None,
            },
        ];

        let summary = format_usage_summary(&windows).unwrap();
        assert!(summary.contains("5h 62% left · resets in"));
        assert!(summary.contains("7d 90% left"));
        assert!(!summary.contains("7d 90% left · resets"));
    }

    #[test]
    fn format_usage_summary_omits_a_reset_time_already_in_the_past() {
        // A stale/clock-skewed reset shouldn't render as a negative or
        // nonsensical duration; just drop the reset clause.
        let windows = vec![UsageWindow {
            label: "5h",
            percent_remaining: 10.0,
            reset_at: Some(Utc::now() - chrono::Duration::minutes(5)),
        }];

        assert_eq!(format_usage_summary(&windows).unwrap(), "5h 10% left");
    }

    #[test]
    fn parse_antigravity_usage_json_parses_real_agy_payload() {
        let raw = r#"{
            "conversation_id": "",
            "status": "SUCCESS",
            "response": "...",
            "duration_seconds": 0,
            "num_turns": 0,
            "usage": {"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "description": "Models within this group: Gemini 4 Hydrogen",
                            "buckets": [
                                {
                                    "id": "gemini-weekly",
                                    "name": "Weekly Limit Remaining",
                                    "window": "weekly",
                                    "remaining_fraction": 0.9915158152580261,
                                    "reset_time": "2026-12-18T17:13:45Z"
                                },
                                {
                                    "id": "gemini-5h",
                                    "name": "Five Hour Limit Remaining",
                                    "window": "5h",
                                    "remaining_fraction": 0.9660632014274597,
                                    "reset_time": "2026-12-11T22:13:45Z"
                                }
                            ]
                        }
                    ]
                }
            }
        }"#;

        let snapshot = parse_antigravity_usage_json(raw).expect("expected valid snapshot");
        let five_h = snapshot.five_hour_pct.expect("expected 5h pct");
        let seven_d = snapshot.seven_day_pct.expect("expected 7d pct");
        assert!((five_h - 3.39367985725403).abs() < 1e-6, "5h={five_h}");
        assert!((seven_d - 0.84841847419739).abs() < 1e-6, "7d={seven_d}");
        assert_eq!(
            snapshot.five_hour_resets.as_deref(),
            Some("2026-12-11T22:13:45Z")
        );
        assert_eq!(
            snapshot.seven_day_resets.as_deref(),
            Some("2026-12-18T17:13:45Z")
        );
    }

    #[test]
    fn parse_antigravity_usage_json_prefers_gemini_group_and_falls_back_to_first_non_empty() {
        let multi_group = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Other Models",
                            "buckets": [
                                { "window": "5h", "remaining_fraction": 0.1, "reset_time": "2026-12-11T20:00:00Z" }
                            ]
                        },
                        {
                            "name": "GEMINI Pro",
                            "buckets": [
                                { "window": "5h", "remaining_fraction": 0.75, "reset_time": "2026-12-11T22:00:00Z" }
                            ]
                        }
                    ]
                }
            }
        }"#;

        let snapshot = parse_antigravity_usage_json(multi_group).unwrap();
        assert!((snapshot.five_hour_pct.unwrap() - 25.0).abs() < 1e-9);
        assert_eq!(
            snapshot.five_hour_resets.as_deref(),
            Some("2026-12-11T22:00:00Z")
        );

        let fallback_group = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        { "name": "Gemini Empty", "buckets": [] },
                        {
                            "name": "Fallback Pool",
                            "buckets": [
                                { "window": "weekly", "remaining_fraction": 0.4 }
                            ]
                        }
                    ]
                }
            }
        }"#;

        let fallback = parse_antigravity_usage_json(fallback_group).unwrap();
        assert_eq!(fallback.five_hour_pct, None);
        assert!((fallback.seven_day_pct.unwrap() - 60.0).abs() < 1e-9);
    }

    #[test]
    fn parse_antigravity_usage_json_fails_soft_on_errors_or_empty_groups() {
        assert_eq!(parse_antigravity_usage_json("not json"), None);
        assert_eq!(
            parse_antigravity_usage_json(
                r#"{"status":"ERROR","command":{"name":"usage","data":{"groups":[]}}}"#
            ),
            None
        );
        assert_eq!(
            parse_antigravity_usage_json(
                r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[]}}}"#
            ),
            None
        );
        assert_eq!(
            parse_antigravity_usage_json(
                r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini","buckets":[]}]}}}"#
            ),
            None
        );
        assert_eq!(
            parse_antigravity_usage_json(
                r#"{"status":"SUCCESS","command":{"name":"status","data":{"groups":[{"name":"Gemini","buckets":[{"window":"5h","remaining_fraction":0.5}]}]}}}"#
            ),
            None
        );
    }

    #[test]
    fn antigravity_usage_windows_match_agent_and_session_kind() {
        use crate::project::SessionKind;

        let mut data = UsageData::default();
        data.antigravity.five_hour_pct = Some(3.39367985725403);
        data.antigravity.five_hour_resets = Some("2026-12-11T22:13:45Z".to_string());
        data.antigravity.seven_day_pct = Some(0.84841847419739);
        data.antigravity.seven_day_resets = Some("2026-12-18T17:13:45Z".to_string());

        let windows = usage_windows_for(&AgentKind::Antigravity, &data);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert!((windows[0].percent_remaining - 96.60632014274597).abs() < 1e-6);
        assert!(windows[0].reset_at.is_some());
        assert_eq!(windows[1].label, "7d");
        assert!((windows[1].percent_remaining - 99.15158152580261).abs() < 1e-6);
        assert!(windows[1].reset_at.is_some());

        assert_eq!(
            usage_windows_for_session_kind(&SessionKind::Antigravity, &data),
            windows
        );
    }

    #[test]
    fn visible_model_rotation_skips_antigravity_when_empty_and_includes_when_populated() {
        let mut mgr = UsageManager::new_for_test();
        assert_eq!(mgr.get_data().visible_model, Model::Claude);

        // With no antigravity data (even if `available` is true), rotation
        // cycles Claude -> Codex -> Claude and skips Antigravity.
        {
            let mut data = mgr.get_data();
            data.antigravity.available = true;
            mgr.set_data_for_test(data);
        }
        mgr.cycle_visible_model();
        assert_eq!(mgr.get_data().visible_model, Model::Codex);
        mgr.cycle_visible_model();
        assert_eq!(mgr.get_data().visible_model, Model::Claude);

        // Once Antigravity has quota or today stats, rotation visits it.
        {
            let mut data = mgr.get_data();
            data.antigravity.five_hour_pct = Some(12.5);
            mgr.set_data_for_test(data);
        }
        mgr.cycle_visible_model();
        assert_eq!(mgr.get_data().visible_model, Model::Codex);
        mgr.cycle_visible_model();
        assert_eq!(mgr.get_data().visible_model, Model::Antigravity);
        mgr.cycle_visible_model();
        assert_eq!(mgr.get_data().visible_model, Model::Claude);
    }

    #[test]
    fn should_cycle_counts_antigravity_when_only_claude_and_antigravity_have_data() {
        let mut mgr = UsageManager::new_for_test();
        mgr.codex_enabled = false;
        mgr.cycle_interval_secs = 0;

        assert!(!mgr.should_cycle());

        let mut data = mgr.get_data();
        data.antigravity.today_messages = 1;
        mgr.set_data_for_test(data);

        assert!(mgr.should_cycle());
        mgr.cycle_visible_model();
        assert_eq!(mgr.get_data().visible_model, Model::Antigravity);

        // If Antigravity loses data (e.g., midnight rollover with no quota),
        // should_cycle() immediately forces a switch back to an enabled model.
        let mut cleared = mgr.get_data();
        cleared.antigravity.today_messages = 0;
        mgr.set_data_for_test(cleared);
        assert!(mgr.should_cycle());
        mgr.cycle_visible_model();
        assert_eq!(mgr.get_data().visible_model, Model::Claude);
    }

    #[test]
    fn run_command_with_timeout_kills_stalled_process() {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("10");
        let err = run_command_with_timeout(cmd, std::time::Duration::from_millis(80))
            .expect_err("stalled command should time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn fetch_antigravity_rate_limits_preserves_quota_on_transient_failure_and_marks_not_found() {
        use std::os::unix::process::ExitStatusExt;

        let data = Arc::new(Mutex::new(UsageData::default()));

        let ok_output = std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"5h","remaining_fraction":0.8,"reset_time":"2026-12-11T22:13:45Z"}]}]}}}"#.to_vec(),
            stderr: Vec::new(),
        };
        fetch_antigravity_rate_limits_with(&data, || Ok(ok_output));
        {
            let d = data.lock().unwrap();
            assert!(d.antigravity.available);
            assert!((d.antigravity.five_hour_pct.unwrap() - 20.0).abs() < 1e-9);
        }

        // Transient non-zero exit preserves cached quota.
        let fail_output = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: b"network error".to_vec(),
        };
        fetch_antigravity_rate_limits_with(&data, || Ok(fail_output));
        {
            let d = data.lock().unwrap();
            assert!(d.antigravity.available);
            assert!((d.antigravity.five_hour_pct.unwrap() - 20.0).abs() < 1e-9);
        }

        // Missing binary marks unavailable.
        fetch_antigravity_rate_limits_with(&data, || {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "agy not found",
            ))
        });
        assert!(!data.lock().unwrap().antigravity.available);
    }
}
