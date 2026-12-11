//! Pure, `App`-independent readers for Antigravity CLI (`agy`) on-disk state:
//! per-session JSONL transcripts under `~/.gemini/antigravity-cli/brain/` and
//! read-only fail-soft queries against `conversation_summaries.db`.

use anyhow::Result;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::token_tracking::read_appended_lines;

/// Tail window read first when searching for the latest context usage or prompt.
const TAIL_READ_BYTES: u64 = 128 * 1024;
/// Tail window read first when extracting sidebar metadata (`model` + `update_steps`).
const SIDEBAR_TAIL_READ_BYTES: u64 = 256 * 1024;
/// Upper file-size bound for full-file streaming fallback during sidebar metadata scan.
const SIDEBAR_FULL_SCAN_CAP_BYTES: u64 = 16 * 1024 * 1024;
/// Fallback tail window when a transcript exceeds `SIDEBAR_FULL_SCAN_CAP_BYTES`.
const SIDEBAR_LARGE_FALLBACK_TAIL_BYTES: u64 = 2 * 1024 * 1024;

const MAX_SUBAGENT_DEPTH: usize = 16;
const MAX_SUBAGENT_COUNT: usize = 256;

const CLAUDE_CONTEXT_WINDOW: u64 = 900_000;
const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

pub(crate) fn default_cli_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".gemini").join("antigravity-cli"))
}

pub(crate) fn default_brain_dir() -> Option<PathBuf> {
    default_cli_dir().map(|dir| dir.join("brain"))
}

pub(crate) fn transcript_path_in(base_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    if !is_valid_conversation_id(conversation_id) {
        return None;
    }
    let logs_dir = base_dir
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs");
    resolve_transcript_in_logs_dir(&logs_dir)
}

pub(crate) fn transcript_paths_for_session_in(base_dir: &Path, root_id: &str) -> Vec<PathBuf> {
    if !is_valid_conversation_id(root_id) {
        return Vec::new();
    }
    let mut paths = Vec::new();
    if let Some(root_path) = transcript_path_in(base_dir, root_id) {
        paths.push(root_path);
    }
    for child_id in child_conversation_ids_in(base_dir, root_id) {
        if let Some(child_path) = transcript_path_in(base_dir, &child_id) {
            paths.push(child_path);
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn resolve_transcript_in_logs_dir(logs_dir: &Path) -> Option<PathBuf> {
    let full = logs_dir.join("transcript_full.jsonl");
    if full.is_file() {
        return Some(full);
    }
    let compact = logs_dir.join("transcript.jsonl");
    if compact.is_file() {
        return Some(compact);
    }
    None
}

fn is_valid_conversation_id(conversation_id: &str) -> bool {
    if conversation_id.is_empty()
        || conversation_id != conversation_id.trim()
        || conversation_id == "."
        || conversation_id.contains("..")
        || conversation_id.contains('/')
        || conversation_id.contains('\\')
        || conversation_id.contains('\0')
    {
        return false;
    }
    let mut components = Path::new(conversation_id).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

// ---------------------------------------------------------------------------
// Conversation index & workspace discovery (fail-soft)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravitySessionInfo {
    pub id: String,
    pub title: String,
    pub updated: i64,
}

pub(crate) fn fetch_sessions_in(
    base_dir: &Path,
    workdir: &Path,
) -> Result<Vec<AntigravitySessionInfo>> {
    let Some(conn) = open_summaries_db(base_dir) else {
        return Ok(Vec::new());
    };

    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, title, preview, last_modified_time, workspace_uris \
         FROM conversation_summaries \
         WHERE COALESCE(parent_conversation_id, '') = ''",
    ) else {
        return Ok(Vec::new());
    };

    let target_workdir = normalize_path(workdir);
    let Ok(rows) = stmt.query_map([], |row| {
        let id: String = row.get(0)?;
        let title: Option<String> = row.get(1).ok();
        let preview: Option<String> = row.get(2).ok();
        let last_modified = sqlite_value_to_timestamp(row.get_ref(3).ok());
        let workspace_uris: Option<String> = row.get(4).ok();
        Ok((id, title, preview, last_modified, workspace_uris))
    }) else {
        return Ok(Vec::new());
    };

    let mut sessions = Vec::new();
    for row in rows.flatten() {
        let (id, raw_title, raw_preview, last_modified, raw_uris) = row;
        if !is_valid_conversation_id(&id) {
            continue;
        }
        let Some(uris_json) = raw_uris.as_deref() else {
            continue;
        };
        if !workspace_uris_match(uris_json, &target_workdir) {
            continue;
        }

        let transcript = transcript_path_in(base_dir, &id);
        let updated = last_modified
            .or_else(|| transcript.as_deref().and_then(file_mtime_secs))
            .unwrap_or(0);

        let title = resolve_session_title(
            raw_title.as_deref(),
            raw_preview.as_deref(),
            transcript.as_deref(),
        );

        sessions.push(AntigravitySessionInfo { id, title, updated });
    }

    sessions.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    Ok(sessions)
}

pub(crate) fn fetch_sessions(workdir: &Path) -> Result<Vec<AntigravitySessionInfo>> {
    let Some(base_dir) = default_cli_dir() else {
        return Ok(Vec::new());
    };
    fetch_sessions_in(&base_dir, workdir)
}

pub(crate) fn discover_conversation_for_workdir_in(
    base_dir: &Path,
    workdir: &Path,
    created_at_secs: i64,
    excluded_ids: &HashSet<String>,
) -> Option<String> {
    let sessions = fetch_sessions_in(base_dir, workdir).ok()?;
    let threshold = created_at_secs.saturating_sub(120);
    let mut closest_match: Option<(String, u64)> = None;
    let mut newest_any: Option<(String, i64)> = None;

    for session in sessions {
        if excluded_ids.contains(&session.id) {
            continue;
        }
        if newest_any
            .as_ref()
            .is_none_or(|(_, ts)| session.updated > *ts)
        {
            newest_any = Some((session.id.clone(), session.updated));
        }
        let distance = session.updated.abs_diff(created_at_secs);
        if session.updated >= threshold
            && closest_match
                .as_ref()
                .is_none_or(|(_, current)| distance < *current)
        {
            closest_match = Some((session.id, distance));
        }
    }

    closest_match
        .map(|(id, _)| id)
        .or_else(|| newest_any.map(|(id, _)| id))
}

pub(crate) fn child_conversation_ids_in(base_dir: &Path, root_id: &str) -> Vec<String> {
    if !is_valid_conversation_id(root_id) {
        return Vec::new();
    }
    let Some(conn) = open_summaries_db(base_dir) else {
        return Vec::new();
    };

    let mut visited = HashSet::new();
    visited.insert(root_id.to_string());
    let mut queue = VecDeque::new();
    queue.push_back((root_id.to_string(), 0usize));
    let mut children = Vec::new();

    while let Some((parent_id, depth)) = queue.pop_front() {
        if depth >= MAX_SUBAGENT_DEPTH || children.len() >= MAX_SUBAGENT_COUNT {
            continue;
        }

        let mut direct_children = Vec::new();
        collect_direct_children(
            &conn,
            "SELECT conversation_id FROM conversation_summaries WHERE parent_conversation_id = ?1",
            &parent_id,
            &mut direct_children,
        );
        collect_direct_children(
            &conn,
            "SELECT conversation_id FROM conversation_parents WHERE parent_id = ?1",
            &parent_id,
            &mut direct_children,
        );

        for child_id in direct_children {
            if !is_valid_conversation_id(&child_id) {
                continue;
            }
            if visited.insert(child_id.clone()) {
                children.push(child_id.clone());
                if children.len() >= MAX_SUBAGENT_COUNT {
                    break;
                }
                queue.push_back((child_id, depth + 1));
            }
        }
    }

    children.sort();
    children
}

fn open_summaries_db(base_dir: &Path) -> Option<Connection> {
    let db_path = base_dir.join("conversation_summaries.db");
    if !db_path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(50));
    Some(conn)
}

fn collect_direct_children(conn: &Connection, sql: &str, parent_id: &str, out: &mut Vec<String>) {
    let Ok(mut stmt) = conn.prepare(sql) else {
        return;
    };
    let Ok(rows) = stmt.query_map(params![parent_id], |row| row.get::<_, String>(0)) else {
        return;
    };
    for id in rows.flatten() {
        out.push(id);
    }
}

fn workspace_uris_match(raw_uris_json: &str, target_workdir: &Path) -> bool {
    let Ok(uris) = serde_json::from_str::<Vec<String>>(raw_uris_json) else {
        return false;
    };
    uris.iter()
        .filter_map(|uri| parse_workspace_uri_to_path(uri))
        .any(|path| normalize_path(&path) == target_workdir)
}

fn parse_workspace_uri_to_path(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("file://") {
        if let Ok(parsed) = url::Url::parse(trimmed)
            && let Ok(path) = parsed.to_file_path()
        {
            return Some(path);
        }
        // Fallback for non-RFC file:// URIs (e.g., raw unencoded spaces).
        let rest = trimmed.strip_prefix("file://")?;
        let decoded = percent_decode(rest);
        if decoded.is_empty() {
            return None;
        }
        return Some(PathBuf::from(decoded));
    }
    Some(PathBuf::from(trimmed))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_session_title(
    raw_title: Option<&str>,
    raw_preview: Option<&str>,
    transcript_path: Option<&Path>,
) -> String {
    if let Some(title) = raw_title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .and_then(single_line_title)
    {
        return title;
    }

    if let Some(preview) = raw_preview
        .and_then(clean_user_prompt)
        .and_then(|cleaned| single_line_title(&cleaned))
    {
        return preview;
    }

    if let Some(prompt) = transcript_path
        .and_then(extract_first_user_prompt)
        .and_then(|cleaned| single_line_title(&cleaned))
    {
        return prompt;
    }

    "Untitled".to_string()
}

fn single_line_title(text: &str) -> Option<String> {
    for raw_line in text.lines() {
        let collapsed = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            return Some(collapsed);
        }
    }
    None
}

fn extract_first_user_prompt(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains("USER_INPUT") {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<UserInputLine>(trimmed) else {
            continue;
        };
        if entry.entry_type.as_deref() == Some("USER_INPUT")
            && let Some(content) = entry.content.as_deref()
            && let Some(cleaned) = clean_user_prompt(content)
        {
            return Some(cleaned);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Incremental token line parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravityTokenDelta {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub step_index: Option<u64>,
    pub model: Option<String>,
    pub created_at_secs: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct PlannerTokenLine {
    #[serde(rename = "type")]
    entry_type: Option<String>,
    step_index: Option<u64>,
    model: Option<String>,
    created_at: Option<String>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

pub(crate) fn parse_transcript_line_tokens(line: &str) -> Option<AntigravityTokenDelta> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains("PLANNER_RESPONSE") {
        return None;
    }
    let entry: PlannerTokenLine = serde_json::from_str(trimmed).ok()?;
    if entry.entry_type.as_deref() != Some("PLANNER_RESPONSE") {
        return None;
    }
    if entry.input_tokens.is_none()
        && entry.cache_read_tokens.is_none()
        && entry.output_tokens.is_none()
    {
        return None;
    }
    let input_tokens = entry.input_tokens.unwrap_or(0);
    let cache_read_tokens = entry.cache_read_tokens.unwrap_or(0);
    let output_tokens = entry.output_tokens.unwrap_or(0);
    if input_tokens == 0 && cache_read_tokens == 0 && output_tokens == 0 {
        return None;
    }

    let model = entry
        .model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let created_at_secs = entry.created_at.as_deref().and_then(parse_timestamp_secs);

    Some(AntigravityTokenDelta {
        input_tokens,
        cache_read_tokens,
        output_tokens,
        step_index: entry.step_index,
        model,
        created_at_secs,
    })
}

// ---------------------------------------------------------------------------
// Context usage reading
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravityContextReading {
    pub used_tokens: u64,
    pub model: Option<String>,
    pub observed_at: Option<i64>,
    pub source_path: PathBuf,
}

pub(crate) fn read_latest_context_usage_in(
    base_dir: &Path,
    conversation_id: &str,
) -> Option<AntigravityContextReading> {
    let path = transcript_path_in(base_dir, conversation_id)?;
    let (tail, covered_full) = read_file_tail_with_coverage(&path, TAIL_READ_BYTES)?;

    let mut latest = latest_context_delta_from_bytes(&tail);
    if latest.is_none() && !covered_full {
        latest = latest_context_delta_full_scan(&path);
    }

    let delta = latest?;
    Some(AntigravityContextReading {
        used_tokens: delta.input_tokens.saturating_add(delta.cache_read_tokens),
        model: delta.model,
        observed_at: delta.created_at_secs,
        source_path: path,
    })
}

pub(crate) fn default_context_window_for_model(model: Option<&str>) -> u64 {
    let is_claude = model
        .map(str::trim)
        .is_some_and(|m| m.to_ascii_lowercase().starts_with("claude-"));
    if is_claude {
        CLAUDE_CONTEXT_WINDOW
    } else {
        DEFAULT_CONTEXT_WINDOW
    }
}

fn latest_context_delta_from_bytes(bytes: &[u8]) -> Option<AntigravityTokenDelta> {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines().rev() {
        if let Some(delta) = parse_transcript_line_tokens(line)
            && delta.input_tokens.saturating_add(delta.cache_read_tokens) > 0
        {
            return Some(delta);
        }
    }
    None
}

fn latest_context_delta_full_scan(path: &Path) -> Option<AntigravityTokenDelta> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut latest = None;
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        if let Some(delta) = parse_transcript_line_tokens(&line)
            && delta.input_tokens.saturating_add(delta.cache_read_tokens) > 0
        {
            latest = Some(delta);
        }
    }
    latest
}

// ---------------------------------------------------------------------------
// Sidebar metadata (`model` + `update_steps` todos) & input signature
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravitySidebarMetadata {
    pub model: Option<String>,
    pub todos_text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct UpdateStepItem {
    title: String,
    status: String,
}

#[derive(Debug, Deserialize)]
struct UpdateStepsArgs {
    #[serde(default)]
    steps: Vec<UpdateStepItem>,
}

#[derive(Debug, Deserialize)]
struct ToolCallEntry {
    name: Option<String>,
    args: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct SidebarScanLine {
    #[serde(rename = "type")]
    entry_type: Option<String>,
    model: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCallEntry>,
}

pub(crate) fn sidebar_metadata_for_session_id_in(
    base_dir: &Path,
    conversation_id: &str,
) -> Option<AntigravitySidebarMetadata> {
    let path = transcript_path_in(base_dir, conversation_id)?;
    let file_len = std::fs::metadata(&path).ok()?.len();

    let (tail, covered_full) = read_file_tail_with_coverage(&path, SIDEBAR_TAIL_READ_BYTES)?;
    let (mut latest_model, mut latest_steps) = scan_sidebar_bytes(&tail);

    if !covered_full && (latest_model.is_none() || latest_steps.is_none()) {
        let (fallback_model, fallback_steps) = if file_len <= SIDEBAR_FULL_SCAN_CAP_BYTES {
            scan_sidebar_full_file(&path)
        } else {
            read_file_tail_with_coverage(&path, SIDEBAR_LARGE_FALLBACK_TAIL_BYTES)
                .map(|(buf, _)| scan_sidebar_bytes(&buf))
                .unwrap_or((None, None))
        };
        if latest_model.is_none() {
            latest_model = fallback_model;
        }
        if latest_steps.is_none() {
            latest_steps = fallback_steps;
        }
    }

    let todos_text = latest_steps.as_deref().and_then(format_update_steps_todos);

    Some(AntigravitySidebarMetadata {
        model: latest_model,
        todos_text,
    })
}

pub(crate) fn sidebar_metadata_for_session_id(
    conversation_id: &str,
) -> Option<AntigravitySidebarMetadata> {
    default_cli_dir().and_then(|dir| sidebar_metadata_for_session_id_in(&dir, conversation_id))
}

pub(crate) fn sidebar_input_signature_in(
    base_dir: &Path,
    workdir: &Path,
    session_id: Option<&str>,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    workdir.hash(&mut hasher);
    session_id.hash(&mut hasher);

    if let Some(id) = session_id {
        match transcript_path_in(base_dir, id) {
            Some(path) => hash_file_metadata(&mut hasher, &path),
            None => false.hash(&mut hasher),
        }
    }

    hasher.finish()
}

pub(crate) fn sidebar_input_signature(workdir: &Path, session_id: Option<&str>) -> u64 {
    match default_cli_dir() {
        Some(base_dir) => sidebar_input_signature_in(&base_dir, workdir, session_id),
        None => {
            let mut hasher = DefaultHasher::new();
            workdir.hash(&mut hasher);
            session_id.hash(&mut hasher);
            hasher.finish()
        }
    }
}

fn scan_sidebar_bytes(bytes: &[u8]) -> (Option<String>, Option<Vec<UpdateStepItem>>) {
    let text = String::from_utf8_lossy(bytes);
    let mut latest_model = None;
    let mut latest_steps = None;
    for line in text.lines() {
        update_sidebar_from_line(line, &mut latest_model, &mut latest_steps);
    }
    (latest_model, latest_steps)
}

fn scan_sidebar_full_file(path: &Path) -> (Option<String>, Option<Vec<UpdateStepItem>>) {
    let Ok(file) = File::open(path) else {
        return (None, None);
    };
    let reader = BufReader::new(file);
    let mut latest_model = None;
    let mut latest_steps = None;
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        update_sidebar_from_line(&line, &mut latest_model, &mut latest_steps);
    }
    (latest_model, latest_steps)
}

fn update_sidebar_from_line(
    line: &str,
    latest_model: &mut Option<String>,
    latest_steps: &mut Option<Vec<UpdateStepItem>>,
) {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || (!trimmed.contains("PLANNER_RESPONSE") && !trimmed.contains("update_steps"))
    {
        return;
    }
    let Ok(entry) = serde_json::from_str::<SidebarScanLine>(trimmed) else {
        return;
    };
    if entry.entry_type.as_deref() == Some("PLANNER_RESPONSE")
        && let Some(model) = entry
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
    {
        *latest_model = Some(model);
    }

    for call in entry.tool_calls {
        if call.name.as_deref() != Some("update_steps") {
            continue;
        }
        let Some(args) = call.args else {
            continue;
        };
        let parsed: Option<UpdateStepsArgs> = match args {
            Value::String(s) => serde_json::from_str(&s).ok(),
            other => serde_json::from_value(other).ok(),
        };
        if let Some(parsed) = parsed {
            let cleaned: Vec<UpdateStepItem> = parsed
                .steps
                .into_iter()
                .filter_map(|step| {
                    let title = step.title.split_whitespace().collect::<Vec<_>>().join(" ");
                    if title.is_empty() {
                        return None;
                    }
                    Some(UpdateStepItem {
                        title,
                        status: step.status.trim().to_ascii_lowercase(),
                    })
                })
                .collect();
            *latest_steps = Some(cleaned);
        }
    }
}

/// Formats `update_steps` entries identically to `claude_sidebar_todos_text`
/// (8-block progress bar + `X/Y`, 5-item sliding window anchored at the first
/// non-completed item with 1 completed item above, `✓`/`●`/`○` prefixes, and
/// `+{remaining} more` overflow line).
fn format_update_steps_todos(steps: &[UpdateStepItem]) -> Option<String> {
    let total = steps.len();
    if total == 0 {
        return None;
    }
    let is_completed = |status: &str| matches!(status, "done" | "skipped");
    let completed = steps.iter().filter(|s| is_completed(&s.status)).count();

    let bar_width = 8usize;
    let filled = (completed * bar_width).checked_div(total).unwrap_or(0);
    let empty = bar_width - filled;
    let mut lines = vec![format!(
        "{}{} {completed}/{total}",
        "█".repeat(filled),
        "░".repeat(empty),
    )];

    let (window_start, window_end) = if total <= 5 {
        (0, total)
    } else {
        let first_active = steps
            .iter()
            .position(|s| !is_completed(&s.status))
            .unwrap_or(total);
        let start = first_active.saturating_sub(1);
        let end = (start + 5).min(total);
        let start = end.saturating_sub(5);
        (start, end)
    };

    for step in &steps[window_start..window_end] {
        let line = match step.status.as_str() {
            "done" | "skipped" => format!("✓ {}", step.title),
            "in_progress" => format!("● {}", step.title),
            "failed" => format!("○ {} (failed)", step.title),
            _ => format!("○ {}", step.title),
        };
        lines.push(line);
    }

    let remaining = total - window_end;
    if remaining > 0 {
        lines.push(format!("+{remaining} more"));
    }

    Some(lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Prompts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravityPromptEntry {
    pub text: String,
    pub timestamp: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct UserInputLine {
    #[serde(rename = "type")]
    entry_type: Option<String>,
    created_at: Option<String>,
    content: Option<String>,
}

pub(crate) fn read_prompts_in(
    base_dir: &Path,
    workdir: &Path,
    preferred_session_id: Option<&str>,
    full: bool,
) -> Vec<AntigravityPromptEntry> {
    let paths: Vec<PathBuf> = if let Some(session_id) = preferred_session_id {
        transcript_path_in(base_dir, session_id)
            .into_iter()
            .collect()
    } else {
        let sessions = fetch_sessions_in(base_dir, workdir).unwrap_or_default();
        if full {
            sessions
                .into_iter()
                .filter_map(|s| transcript_path_in(base_dir, &s.id))
                .collect()
        } else {
            sessions
                .into_iter()
                .find_map(|s| transcript_path_in(base_dir, &s.id))
                .into_iter()
                .collect()
        }
    };

    let mut indexed: Vec<(usize, AntigravityPromptEntry)> = Vec::new();
    let mut seq = 0usize;

    for path in paths {
        let file_prompts = read_prompts_from_transcript(&path, full);
        for entry in file_prompts {
            indexed.push((seq, entry));
            seq += 1;
        }
    }

    // Sort by timestamp descending (latest first), None timestamps at end;
    // break ties by encounter order descending so later prompts come first.
    indexed.sort_by(|(a_seq, a), (b_seq, b)| match (b.timestamp, a.timestamp) {
        (Some(bt), Some(at)) => bt.cmp(&at).then_with(|| b_seq.cmp(a_seq)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b_seq.cmp(a_seq),
    });

    indexed.into_iter().map(|(_, entry)| entry).collect()
}

pub(crate) fn read_prompts(
    workdir: &Path,
    preferred_session_id: Option<&str>,
    full: bool,
) -> Vec<AntigravityPromptEntry> {
    let Some(base_dir) = default_cli_dir() else {
        return Vec::new();
    };
    read_prompts_in(&base_dir, workdir, preferred_session_id, full)
}

fn read_prompts_from_transcript(path: &Path, full: bool) -> Vec<AntigravityPromptEntry> {
    let file_ts = file_mtime_secs(path);
    if !full && let Some((tail, covered_full)) = read_file_tail_with_coverage(path, TAIL_READ_BYTES)
    {
        let tail_text = String::from_utf8_lossy(&tail);
        let prompts = parse_user_prompts_from_text(&tail_text, file_ts);
        if !prompts.is_empty() || covered_full {
            return prompts;
        }
    }

    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut prompts = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        if let Some(entry) = parse_user_prompt_line(&line, file_ts) {
            prompts.push(entry);
        }
    }
    prompts
}

fn parse_user_prompts_from_text(text: &str, file_ts: Option<i64>) -> Vec<AntigravityPromptEntry> {
    text.lines()
        .filter_map(|line| parse_user_prompt_line(line, file_ts))
        .collect()
}

fn parse_user_prompt_line(line: &str, file_ts: Option<i64>) -> Option<AntigravityPromptEntry> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains("USER_INPUT") {
        return None;
    }
    let entry: UserInputLine = serde_json::from_str(trimmed).ok()?;
    if entry.entry_type.as_deref() != Some("USER_INPUT") {
        return None;
    }
    let text = clean_user_prompt(entry.content.as_deref()?)?;
    let timestamp = entry
        .created_at
        .as_deref()
        .and_then(parse_timestamp_secs)
        .or(file_ts);
    Some(AntigravityPromptEntry { text, timestamp })
}

fn clean_user_prompt(raw: &str) -> Option<String> {
    let stripped = strip_xml_blocks(raw, "ADDITIONAL_METADATA");
    let stripped = strip_xml_blocks(&stripped, "USER_SETTINGS_CHANGE");
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }

    let body = if let Some(start) = trimmed.find("<USER_REQUEST>") {
        let after_open = &trimmed[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after_open.rfind("</USER_REQUEST>") {
            &after_open[..end]
        } else {
            after_open
        }
    } else {
        trimmed
    };

    let cleaned = body.trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn strip_xml_blocks(input: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len()..];
        if let Some(end) = after_open.find(&close) {
            rest = &after_open[end + close.len()..];
        } else {
            // Unclosed trailing block: drop everything through end of string.
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// Today's usage scanner (for dashboard bottom bar)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AntigravityTodayStats {
    pub today_messages: u64,
    pub today_tokens: u64,
    pub today_sessions: u64,
}

#[derive(Debug, Default)]
pub(crate) struct AntigravityTodayCache {
    day: Option<NaiveDate>,
    files: HashMap<PathBuf, AntigravityTodayFileTally>,
}

#[derive(Debug, Default)]
struct AntigravityTodayFileTally {
    parsed_through: u64,
    messages: u64,
    tokens: u64,
    seen_steps: HashSet<u64>,
}

#[derive(Debug, Deserialize)]
struct TodayUsageLine {
    #[serde(rename = "type")]
    entry_type: Option<String>,
    step_index: Option<u64>,
    created_at: Option<String>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl AntigravityTodayCache {
    pub(crate) fn calculate_today_stats_in(
        &mut self,
        base_dir: &Path,
        today_local_date: NaiveDate,
    ) -> AntigravityTodayStats {
        if self.day != Some(today_local_date) {
            self.files.clear();
            self.day = Some(today_local_date);
        }

        let brain_dir = base_dir.join("brain");
        if !is_real_dir(&brain_dir) {
            return AntigravityTodayStats::default();
        }
        let Ok(entries) = std::fs::read_dir(&brain_dir) else {
            return AntigravityTodayStats::default();
        };

        let mut stats = AntigravityTodayStats::default();
        let mut seen_files = HashSet::new();

        for entry in entries.flatten() {
            if !entry
                .file_type()
                .map(|file_type| file_type.is_dir())
                .unwrap_or(false)
            {
                continue;
            }
            let logs_dir = entry.path().join(".system_generated").join("logs");
            let Some(file_path) = resolve_transcript_in_logs_dir(&logs_dir) else {
                continue;
            };

            let Ok(meta) = std::fs::metadata(&file_path) else {
                continue;
            };
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            let mdate = DateTime::<Local>::from(mtime).date_naive();
            // Skip files whose last modification is strictly before `today_local_date`:
            // they cannot contain any events recorded on `today_local_date`, while
            // still permitting deterministic tests against earlier target dates.
            if mdate < today_local_date {
                continue;
            }

            seen_files.insert(file_path.clone());
            let tally = self.files.entry(file_path.clone()).or_default();
            if meta.len() < tally.parsed_through {
                *tally = AntigravityTodayFileTally::default();
            }

            if let Ok((new_offset, bytes)) = read_appended_lines(&file_path, tally.parsed_through) {
                for line in bytes.split(|&byte| byte == b'\n') {
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(line_str) = std::str::from_utf8(line) else {
                        continue;
                    };
                    accumulate_today_line(line_str, today_local_date, tally);
                }
                tally.parsed_through = new_offset;
            }

            if tally.messages > 0 || tally.tokens > 0 {
                stats.today_sessions = stats.today_sessions.saturating_add(1);
                stats.today_messages = stats.today_messages.saturating_add(tally.messages);
                stats.today_tokens = stats.today_tokens.saturating_add(tally.tokens);
            }
        }

        self.files.retain(|path, _| seen_files.contains(path));
        stats
    }

    pub(crate) fn calculate_today_stats(&mut self) -> AntigravityTodayStats {
        let Some(base_dir) = default_cli_dir() else {
            return AntigravityTodayStats::default();
        };
        let today = Local::now().date_naive();
        self.calculate_today_stats_in(&base_dir, today)
    }
}

fn accumulate_today_line(
    line: &str,
    today_local_date: NaiveDate,
    tally: &mut AntigravityTodayFileTally,
) {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || (!trimmed.contains("USER_INPUT") && !trimmed.contains("PLANNER_RESPONSE"))
    {
        return;
    }
    let Ok(entry) = serde_json::from_str::<TodayUsageLine>(trimmed) else {
        return;
    };
    let Some(created_at) = entry.created_at.as_deref() else {
        return;
    };
    let Some(dt_utc) = parse_timestamp_utc(created_at) else {
        return;
    };
    if dt_utc.with_timezone(&Local).date_naive() != today_local_date {
        return;
    }

    if let Some(step_index) = entry.step_index
        && !tally.seen_steps.insert(step_index)
    {
        return;
    }

    match entry.entry_type.as_deref() {
        Some("USER_INPUT") => {
            tally.messages = tally.messages.saturating_add(1);
        }
        Some("PLANNER_RESPONSE") => {
            let step_tokens = entry
                .input_tokens
                .unwrap_or(0)
                .saturating_add(entry.cache_read_tokens.unwrap_or(0))
                .saturating_add(entry.output_tokens.unwrap_or(0));
            tally.tokens = tally.tokens.saturating_add(step_tokens);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Shared low-level helpers
// ---------------------------------------------------------------------------

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
}

fn file_mtime_secs(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn hash_file_metadata(hasher: &mut impl Hasher, path: &Path) {
    path.hash(hasher);
    match std::fs::metadata(path) {
        Ok(metadata) => {
            true.hash(hasher);
            metadata.len().hash(hasher);
            metadata
                .modified()
                .ok()
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .hash(hasher);
        }
        Err(_) => false.hash(hasher),
    }
}

/// Reads the last `tail_len` bytes of `path`. Returns `(bytes, covered_full)`
/// where `covered_full` is `true` iff reading began at byte 0. When seeking
/// into the middle of a file, the leading partial line is dropped.
fn read_file_tail_with_coverage(path: &Path, tail_len: u64) -> Option<(Vec<u8>, bool)> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let start = file_len.saturating_sub(tail_len);
    let covered_full = start == 0;
    if !covered_full {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    if !covered_full {
        let skip = buf
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |p| p + 1);
        buf.drain(..skip);
    }
    Some((buf, covered_full))
}

fn sqlite_value_to_timestamp(val: Option<rusqlite::types::ValueRef<'_>>) -> Option<i64> {
    match val? {
        rusqlite::types::ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?;
            parse_timestamp_secs(s)
        }
        rusqlite::types::ValueRef::Integer(n) => Some(normalize_epoch_secs(n)),
        rusqlite::types::ValueRef::Real(f) => Some(normalize_epoch_secs(f as i64)),
        _ => None,
    }
}

fn normalize_epoch_secs(raw: i64) -> i64 {
    if raw.abs() >= 1_000_000_000_000 {
        raw / 1000
    } else {
        raw
    }
}

fn parse_timestamp_utc(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }

    // Handle space-separated RFC3339-like datetimes such as
    // `2026-12-11 17:16:16.890245981+00:00`.
    if let Some((date_part, time_part)) = trimmed.split_once(' ') {
        let with_t = format!("{date_part}T{time_part}");
        if let Ok(dt) = DateTime::parse_from_rfc3339(&with_t) {
            return Some(dt.with_timezone(&Utc));
        }
    }

    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%:z",
        "%Y-%m-%d %H:%M:%S%.f%#z",
        "%Y-%m-%d %H:%M:%S%#z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
    }

    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(naive.and_utc());
        }
    }

    if let Ok(epoch) = trimmed.parse::<i64>() {
        return DateTime::from_timestamp(normalize_epoch_secs(epoch), 0);
    }

    None
}

fn parse_timestamp_secs(raw: &str) -> Option<i64> {
    parse_timestamp_utc(raw).map(|dt| dt.timestamp())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use tempfile::TempDir;

    fn init_summaries_db(base_dir: &Path) -> Connection {
        let db_path = base_dir.join("conversation_summaries.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                step_count INTEGER,
                last_modified_time TEXT,
                workspace_uris TEXT,
                status TEXT,
                agent_name TEXT,
                parent_conversation_id TEXT
            );
            CREATE TABLE conversation_parents (
                conversation_id TEXT PRIMARY KEY,
                parent_id TEXT NOT NULL
            );",
        )
        .unwrap();
        conn
    }

    fn write_transcript(base_dir: &Path, id: &str, filename: &str, content: &str) -> PathBuf {
        let logs_dir = base_dir
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let path = logs_dir.join(filename);
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn rejects_path_traversal_conversation_ids() {
        let tmp = TempDir::new().unwrap();
        write_transcript(tmp.path(), "valid-id", "transcript_full.jsonl", "{}\n");

        for bad in [
            "",
            "   ",
            ".",
            "..",
            "../valid-id",
            "a/b",
            "a\\b",
            "valid..id",
            "valid-id\0",
            " valid-id",
        ] {
            assert!(
                transcript_path_in(tmp.path(), bad).is_none(),
                "expected rejection for {bad:?}"
            );
            assert!(transcript_paths_for_session_in(tmp.path(), bad).is_empty());
            assert!(child_conversation_ids_in(tmp.path(), bad).is_empty());
        }

        assert!(transcript_path_in(tmp.path(), "valid-id").is_some());
    }

    #[test]
    fn transcript_path_prefers_full_and_falls_back_to_compact() {
        let tmp = TempDir::new().unwrap();
        let compact = write_transcript(tmp.path(), "conv-1", "transcript.jsonl", "{}\n");
        assert_eq!(
            transcript_path_in(tmp.path(), "conv-1").as_deref(),
            Some(compact.as_path())
        );

        let full = write_transcript(tmp.path(), "conv-1", "transcript_full.jsonl", "{}\n");
        assert_eq!(
            transcript_path_in(tmp.path(), "conv-1").as_deref(),
            Some(full.as_path())
        );
    }

    #[test]
    fn fetch_sessions_fails_soft_when_db_missing_and_never_creates_it() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("conversation_summaries.db");
        let sessions = fetch_sessions_in(tmp.path(), Path::new("/some/repo")).unwrap();
        assert!(sessions.is_empty());
        assert!(!db_path.exists());
    }

    #[test]
    fn fetch_sessions_matches_workspace_uris_excludes_subagents_and_resolves_titles() {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("my repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let other_dir = tmp.path().join("other");
        std::fs::create_dir_all(&other_dir).unwrap();

        let repo_uri_encoded = format!("file://{}", repo_dir.to_string_lossy().replace(' ', "%20"));
        let repo_uri_trailing = format!("{repo_uri_encoded}/");
        let other_uri = format!("file://{}", other_dir.to_string_lossy());

        let conn = init_summaries_db(tmp.path());
        // Session 1: explicit title, encoded %20 URI
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, 5, ?4, ?5, 'DONE', '', '')",
            params![
                "sess-1",
                "Explicit Title",
                "ignored preview",
                "2026-12-11 17:16:16.890245981+00:00",
                serde_json::json!([repo_uri_encoded]).to_string(),
            ],
        )
        .unwrap();
        // Session 2: empty title, falls back to cleaned preview, trailing slash URI
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, '', ?2, 3, ?3, ?4, 'DONE', '', '')",
            params![
                "sess-2",
                "<USER_REQUEST>\nPreview title line\nsecond line\n</USER_REQUEST>",
                "2026-12-11T17:20:00Z",
                serde_json::json!([repo_uri_trailing]).to_string(),
            ],
        )
        .unwrap();
        // Session 3: empty title & preview, falls back to transcript first USER_INPUT
        write_transcript(
            tmp.path(),
            "sess-3",
            "transcript_full.jsonl",
            "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>\\nTranscript fallback title\\n</USER_REQUEST>\"}\n",
        );
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, '', '', 1, ?2, ?3, 'DONE', '', '')",
            params![
                "sess-3",
                "2026-12-11T17:10:00Z",
                serde_json::json!([repo_uri_encoded]).to_string(),
            ],
        )
        .unwrap();
        // Session 4: no title, no preview, no transcript -> Untitled
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, '', '', 0, ?2, ?3, 'DONE', '', '')",
            params![
                "sess-4",
                "2026-12-11T17:05:00Z",
                serde_json::json!([repo_uri_encoded]).to_string(),
            ],
        )
        .unwrap();
        // Subagent row: must be excluded because parent_conversation_id != ''
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, 'Subagent', '', 2, ?2, ?3, 'DONE', '', 'sess-1')",
            params![
                "sub-1",
                "2026-12-11T17:25:00Z",
                serde_json::json!([repo_uri_encoded]).to_string(),
            ],
        )
        .unwrap();
        // Other workspace: must be excluded
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1, 'Other Repo', '', 2, ?2, ?3, 'DONE', '', '')",
            params![
                "other-1",
                "2026-12-11T17:30:00Z",
                serde_json::json!([other_uri]).to_string(),
            ],
        )
        .unwrap();

        let sessions = fetch_sessions_in(tmp.path(), &repo_dir).unwrap();
        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        let titles: Vec<&str> = sessions.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(ids, vec!["sess-2", "sess-1", "sess-3", "sess-4"]);
        assert_eq!(
            titles,
            vec![
                "Preview title line",
                "Explicit Title",
                "Transcript fallback title",
                "Untitled"
            ]
        );
    }

    #[test]
    fn discover_conversation_matches_closeness_and_exclusions() {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let uri = format!("file://{}", repo_dir.to_string_lossy());
        let uris_json = serde_json::json!([uri]).to_string();

        let conn = init_summaries_db(tmp.path());
        // t = 1000, 1950, 2050, 3000
        for (id, ts) in [
            ("old", 1_700_001_000i64),
            ("near-before", 1_700_001_950i64),
            ("near-after", 1_700_002_020i64),
            ("much-later", 1_700_003_000i64),
        ] {
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?1, '', 1, ?2, ?3, 'DONE', '', '')",
                params![id, ts.to_string(), uris_json],
            )
            .unwrap();
        }

        let created_at = 1_700_002_000i64;
        // Closest within threshold (>= created_at - 120) is near-after (diff 20 vs 50)
        assert_eq!(
            discover_conversation_for_workdir_in(
                tmp.path(),
                &repo_dir,
                created_at,
                &HashSet::new()
            )
            .as_deref(),
            Some("near-after")
        );

        let excluded = HashSet::from(["near-after".to_string()]);
        assert_eq!(
            discover_conversation_for_workdir_in(tmp.path(), &repo_dir, created_at, &excluded)
                .as_deref(),
            Some("near-before")
        );

        // When created_at is far in the future so nothing is >= threshold, falls back to newest_any
        let excluded_all_recent = HashSet::from(["much-later".to_string()]);
        assert_eq!(
            discover_conversation_for_workdir_in(
                tmp.path(),
                &repo_dir,
                1_700_099_000,
                &excluded_all_recent,
            )
            .as_deref(),
            Some("near-after")
        );
    }

    #[test]
    fn child_conversation_ids_handles_recursion_both_tables_and_cycles() {
        let tmp = TempDir::new().unwrap();
        let conn = init_summaries_db(tmp.path());

        // root -> child-a (via conversation_summaries)
        // child-a -> grandchild (via conversation_parents)
        // grandchild -> child-a (cycle!) and grandchild -> root (cycle!)
        // root -> child-b (via conversation_parents)
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id) VALUES ('root', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id) VALUES ('child-a', 'root')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_parents (conversation_id, parent_id) VALUES ('grandchild', 'child-a')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_parents (conversation_id, parent_id) VALUES ('child-b', 'root')",
            [],
        )
        .unwrap();
        // Cycles back to child-a and root
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, parent_conversation_id) VALUES ('loop-node', 'grandchild')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_parents (conversation_id, parent_id) VALUES ('child-a', 'loop-node')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_parents (conversation_id, parent_id) VALUES ('root', 'grandchild')",
            [],
        )
        .unwrap();

        let children = child_conversation_ids_in(tmp.path(), "root");
        assert_eq!(
            children,
            vec!["child-a", "child-b", "grandchild", "loop-node"]
        );

        let p_root = write_transcript(tmp.path(), "root", "transcript_full.jsonl", "{}\n");
        let p_grandchild = write_transcript(tmp.path(), "grandchild", "transcript.jsonl", "{}\n");
        let mut expected = vec![p_root, p_grandchild];
        expected.sort();
        assert_eq!(
            transcript_paths_for_session_in(tmp.path(), "root"),
            expected
        );
    }

    #[test]
    fn parses_disjoint_token_deltas_and_latest_context_usage() {
        let line = r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-11T17:11:50Z","model":"gemini-4-neon-high","input_tokens":11915,"cache_read_tokens":4000,"output_tokens":2310}"#;
        let delta = parse_transcript_line_tokens(line).unwrap();
        assert_eq!(delta.input_tokens, 11_915);
        assert_eq!(delta.cache_read_tokens, 4_000);
        assert_eq!(delta.output_tokens, 2_310);
        assert_eq!(delta.step_index, Some(1));
        assert_eq!(delta.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(
            delta.created_at_secs,
            Some(
                DateTime::parse_from_rfc3339("2026-12-11T17:11:50Z")
                    .unwrap()
                    .timestamp()
            )
        );

        // Non-planner lines ignored
        assert!(
            parse_transcript_line_tokens(
                r#"{"step_index":0,"type":"USER_INPUT","content":"hello"}"#
            )
            .is_none()
        );

        // Context usage uses disjoint input_tokens + cache_read_tokens (excluding output_tokens)
        let tmp = TempDir::new().unwrap();
        let padding = "x".repeat(150 * 1024);
        let content = format!(
            "{line}\n{{\"step_index\":2,\"type\":\"TOOL_RESULT\",\"content\":\"{padding}\"}}\n"
        );
        let path = write_transcript(tmp.path(), "conv-ctx", "transcript_full.jsonl", &content);

        // Tail read (>128KB trailing tool result) falls back to full scan and finds step 1!
        let reading = read_latest_context_usage_in(tmp.path(), "conv-ctx").unwrap();
        assert_eq!(reading.used_tokens, 15_915);
        assert_eq!(reading.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(reading.source_path, path);

        assert_eq!(
            default_context_window_for_model(Some("claude-opus-4-6")),
            900_000
        );
        assert_eq!(
            default_context_window_for_model(Some("gemini-4-neon-high")),
            1_000_000
        );
        assert_eq!(default_context_window_for_model(None), 1_000_000);
    }

    #[test]
    fn sidebar_metadata_extracts_model_and_formats_update_steps_todos() {
        let tmp = TempDir::new().unwrap();
        let transcript = concat!(
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-hydrogen-low\",\"tool_calls\":[{\"name\":\"update_steps\",\"args\":{\"steps\":[{\"title\":\"Old step\",\"status\":\"pending\"}]}}]}\n",
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon-high\",\"tool_calls\":[{\"name\":\"update_steps\",\"args\":{\"steps\":[",
            "{\"title\":\"Step 1\",\"status\":\"done\"},",
            "{\"title\":\"Step 2\",\"status\":\"skipped\"},",
            "{\"title\":\"Step 3\",\"status\":\"in_progress\"},",
            "{\"title\":\"Step 4\",\"status\":\"pending\"},",
            "{\"title\":\"Step 5\",\"status\":\"failed\"},",
            "{\"title\":\"Step 6\",\"status\":\"pending\"},",
            "{\"title\":\"Step 7\",\"status\":\"pending\"}",
            "]}}]}\n"
        );
        write_transcript(tmp.path(), "conv-sb", "transcript_full.jsonl", transcript);

        let meta = sidebar_metadata_for_session_id_in(tmp.path(), "conv-sb").unwrap();
        assert_eq!(meta.model.as_deref(), Some("gemini-4-neon-high"));

        // 2 completed of 7 -> filled = (2 * 8) / 7 = 2 blocks
        // Sliding window of 5 anchored at first non-completed (index 2) with 1 completed above (index 1..6)
        // Remaining = 7 - 6 = 1 -> "+1 more"
        let expected_todos = concat!(
            "██░░░░░░ 2/7\n",
            "✓ Step 2\n",
            "● Step 3\n",
            "○ Step 4\n",
            "○ Step 5 (failed)\n",
            "○ Step 6\n",
            "+1 more"
        );
        assert_eq!(meta.todos_text.as_deref(), Some(expected_todos));

        // Signature changes when transcript grows
        let sig1 = sidebar_input_signature_in(tmp.path(), Path::new("/repo"), Some("conv-sb"));
        let path = transcript_path_in(tmp.path(), "conv-sb").unwrap();
        std::fs::write(&path, format!("{transcript}{{\"type\":\"USER_INPUT\"}}\n")).unwrap();
        let sig2 = sidebar_input_signature_in(tmp.path(), Path::new("/repo"), Some("conv-sb"));
        assert_ne!(sig1, sig2);
    }

    #[test]
    fn read_prompts_strips_tags_metadata_and_respects_full_flag() {
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let uri = format!("file://{}", repo_dir.to_string_lossy());
        let uris_json = serde_json::json!([uri]).to_string();

        let conn = init_summaries_db(tmp.path());
        conn.execute(
            "INSERT INTO conversation_summaries VALUES ('s-old', 'Old', '', 1, '2026-12-11T10:00:00Z', ?1, 'DONE', '', '')",
            params![uris_json],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES ('s-new', 'New', '', 2, '2026-12-11T12:00:00Z', ?1, 'DONE', '', '')",
            params![uris_json],
        )
        .unwrap();

        write_transcript(
            tmp.path(),
            "s-old",
            "transcript_full.jsonl",
            "{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-11T10:00:00Z\",\"content\":\"<USER_REQUEST>\\nFirst session prompt\\n</USER_REQUEST>\"}\n",
        );
        write_transcript(
            tmp.path(),
            "s-new",
            "transcript_full.jsonl",
            concat!(
                "{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-11T12:00:00Z\",\"content\":\"<USER_REQUEST>\\nSecond session prompt 1\\n</USER_REQUEST>\\n<ADDITIONAL_METADATA>\\ncwd: /repo\\n</ADDITIONAL_METADATA>\"}\n",
                "{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-11T12:01:00Z\",\"content\":\"<USER_SETTINGS_CHANGE>\\nmodel: gemini\\n</USER_SETTINGS_CHANGE>\"}\n",
                "{\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-11T12:05:00Z\",\"content\":\"<USER_REQUEST>\\nSecond session prompt 2\\n</USER_REQUEST>\\n<USER_SETTINGS_CHANGE>x</USER_SETTINGS_CHANGE>\\n<ADDITIONAL_METADATA>y</ADDITIONAL_METADATA>\"}\n"
            ),
        );

        // full: false -> newest session only, sorted latest-first
        let recent = read_prompts_in(tmp.path(), &repo_dir, None, false);
        let recent_texts: Vec<&str> = recent.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            recent_texts,
            vec!["Second session prompt 2", "Second session prompt 1"]
        );

        // full: true -> all sessions for workdir, sorted latest-first
        let all = read_prompts_in(tmp.path(), &repo_dir, None, true);
        let all_texts: Vec<&str> = all.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(
            all_texts,
            vec![
                "Second session prompt 2",
                "Second session prompt 1",
                "First session prompt"
            ]
        );

        // preferred_session_id scopes to that session only
        let scoped = read_prompts_in(tmp.path(), &repo_dir, Some("s-old"), true);
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].text, "First session prompt");
    }

    #[test]
    fn today_cache_incremental_truncation_and_date_rollover() {
        let tmp = TempDir::new().unwrap();
        let today_local = Local::now().date_naive();
        let yesterday_local = today_local.pred_opt().unwrap();

        let ts_today = Local
            .from_local_datetime(&today_local.and_hms_opt(12, 0, 0).unwrap())
            .single()
            .unwrap()
            .with_timezone(&Utc)
            .to_rfc3339();
        let ts_yesterday = Local
            .from_local_datetime(&yesterday_local.and_hms_opt(12, 0, 0).unwrap())
            .single()
            .unwrap()
            .with_timezone(&Utc)
            .to_rfc3339();

        let p1 = write_transcript(
            tmp.path(),
            "conv-a",
            "transcript_full.jsonl",
            &format!(
                concat!(
                    "{{\"type\":\"USER_INPUT\",\"created_at\":\"{y}\",\"content\":\"old\"}}\n",
                    "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{y}\",\"input_tokens\":500,\"cache_read_tokens\":100,\"output_tokens\":50}}\n",
                    "{{\"type\":\"USER_INPUT\",\"created_at\":\"{t}\",\"content\":\"hi\"}}\n",
                    "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{t}\",\"input_tokens\":100,\"cache_read_tokens\":200,\"output_tokens\":50}}\n"
                ),
                y = ts_yesterday,
                t = ts_today
            ),
        );

        let mut cache = AntigravityTodayCache::default();
        let s1 = cache.calculate_today_stats_in(tmp.path(), today_local);
        assert_eq!(
            s1,
            AntigravityTodayStats {
                today_messages: 1,
                today_tokens: 350,
                today_sessions: 1,
            }
        );

        // Append more lines + another session -> incremental read picks up only new bytes
        let mut content = std::fs::read_to_string(&p1).unwrap();
        content.push_str(&format!(
            "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{ts_today}\",\"input_tokens\":10,\"cache_read_tokens\":20,\"output_tokens\":30}}\n"
        ));
        std::fs::write(&p1, &content).unwrap();
        write_transcript(
            tmp.path(),
            "conv-b",
            "transcript.jsonl",
            &format!(
                "{{\"type\":\"USER_INPUT\",\"created_at\":\"{ts_today}\",\"content\":\"second\"}}\n"
            ),
        );

        let s2 = cache.calculate_today_stats_in(tmp.path(), today_local);
        assert_eq!(
            s2,
            AntigravityTodayStats {
                today_messages: 2,
                today_tokens: 410,
                today_sessions: 2,
            }
        );

        // Truncate conv-a -> cache detects shrinkage and recounts from byte 0
        std::fs::write(
            &p1,
            format!(
                "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{ts_today}\",\"input_tokens\":5,\"cache_read_tokens\":5,\"output_tokens\":5}}\n"
            ),
        )
        .unwrap();
        let s3 = cache.calculate_today_stats_in(tmp.path(), today_local);
        assert_eq!(
            s3,
            AntigravityTodayStats {
                today_messages: 1,
                today_tokens: 15,
                today_sessions: 2,
            }
        );

        // Date rollover to yesterday -> resets cache and counts only yesterday's lines
        write_transcript(
            tmp.path(),
            "conv-y",
            "transcript_full.jsonl",
            &format!(
                concat!(
                    "{{\"type\":\"USER_INPUT\",\"created_at\":\"{y}\",\"content\":\"old\"}}\n",
                    "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{y}\",\"input_tokens\":500,\"cache_read_tokens\":100,\"output_tokens\":50}}\n"
                ),
                y = ts_yesterday,
            ),
        );
        let s_prev = cache.calculate_today_stats_in(tmp.path(), yesterday_local);
        assert_eq!(
            s_prev,
            AntigravityTodayStats {
                today_messages: 1,
                today_tokens: 650,
                today_sessions: 1,
            }
        );

        // Rolling forward to a future date clears cached tallies cleanly
        let tomorrow_local = today_local.succ_opt().unwrap();
        let s_next = cache.calculate_today_stats_in(tmp.path(), tomorrow_local);
        assert_eq!(s_next, AntigravityTodayStats::default());
    }

    #[test]
    fn corrupt_or_schema_changed_db_fails_soft() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("conversation_summaries.db");

        // Garbage bytes
        std::fs::write(&db_path, b"not a sqlite file").unwrap();
        assert!(
            fetch_sessions_in(tmp.path(), Path::new("/repo"))
                .unwrap()
                .is_empty()
        );
        assert!(child_conversation_ids_in(tmp.path(), "root").is_empty());

        // Valid SQLite DB with unexpected schema
        std::fs::remove_file(&db_path).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (id TEXT);")
            .unwrap();
        drop(conn);

        assert!(
            fetch_sessions_in(tmp.path(), Path::new("/repo"))
                .unwrap()
                .is_empty()
        );
        assert!(child_conversation_ids_in(tmp.path(), "root").is_empty());
    }
}
