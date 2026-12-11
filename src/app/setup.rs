use std::io::Write;
use std::path::{Path, PathBuf};

use crate::project::{AgentKind, Feature, ProjectStore, SessionKind, VibeMode};
use crate::theme::ThemeManager;

use super::AppConfig;
mod antigravity;
mod checked_io;
use checked_io::SetupIo;

const NOTIFY_SH: &str = include_str!("../../scripts/notify.sh");
const CLEAR_NOTIFY_SH: &str = include_str!("../../scripts/clear-notify.sh");
const SAVE_PROMPT_SH: &str = include_str!("../../scripts/save-prompt.sh");
const THINKING_START_SH: &str = include_str!("../../scripts/thinking-start.sh");
const THINKING_STOP_SH: &str = include_str!("../../scripts/thinking-stop.sh");
const TOOL_START_SH: &str = include_str!("../../scripts/tool-start.sh");
const TOOL_STOP_SH: &str = include_str!("../../scripts/tool-stop.sh");
const ATTENTION_SH: &str = include_str!("../../scripts/attention.sh");
const CODEX_NOTIFY_SH: &str = include_str!("../../scripts/codex-notify.sh");
const CODEX_DIFF_REVIEW_SH: &str = include_str!("../../scripts/codex-diff-review.sh");
const SET_SESSION_STATUS_SH: &str = include_str!("../../scripts/set-session-status.sh");
const INPUT_REQUEST_JS: &str = include_str!("../../.opencode/plugins/input-request.js");
const CHANGE_TRACKER_JS: &str = include_str!("../../.opencode/plugins/change-tracker.js");
const SIDEBAR_STATE_JS: &str = include_str!("../../.opencode/plugins/sidebar-state.js");
const CUSTOM_DIFF_REVIEW_SH: &str =
    include_str!("../../plugins/diff-review/scripts/custom-diff-review.sh");

const AMF_SKILLS: &[(&str, &str)] = &[
    (
        "add-session",
        include_str!("../../skills/amf-add-session/SKILL.md"),
    ),
    (
        "add-hook",
        include_str!("../../skills/amf-add-hook/SKILL.md"),
    ),
    (
        "add-preset",
        include_str!("../../skills/amf-add-preset/SKILL.md"),
    ),
    (
        "add-prompt",
        include_str!("../../skills/amf-add-prompt/SKILL.md"),
    ),
    (
        "configure",
        include_str!("../../skills/amf-configure/SKILL.md"),
    ),
    (
        "release-notes",
        include_str!("../../skills/amf-release-notes/SKILL.md"),
    ),
    (
        "interact",
        include_str!("../../skills/amf-interact/SKILL.md"),
    ),
    (
        "terminal",
        include_str!("../../skills/amf-terminal/SKILL.md"),
    ),
];
/// Skills Pi gets. It has no legacy AMF configuration skills, so it receives
/// only the portable ones, without changing those existing skill contracts.
fn pi_gets_skill(name: &str) -> bool {
    matches!(name, "interact" | "terminal")
}
// Embed the actual helpers rather than source-checkout paths: managed projects
// may have only an installed AMF binary and its injected assistance files.
const AMF_INTERACTION_ASSETS: &[(&str, &str)] = &[
    (
        "scripts/ai_driver.py",
        include_str!("../../scripts/dev/ai_driver.py"),
    ),
    (
        "scripts/tui-driver/amf-tui-driver.py",
        include_str!("../../scripts/dev/tui-driver/amf-tui-driver.py"),
    ),
    (
        "scripts/gui-driver/amf-gui-driver.py",
        include_str!("../../scripts/dev/gui-driver/amf-gui-driver.py"),
    ),
    (
        "scripts/gui-driver/dom.js",
        include_str!("../../scripts/dev/gui-driver/dom.js"),
    ),
    (
        "references/tui.md",
        include_str!("../../skills/amf-interact/references/tui.md"),
    ),
    (
        "references/gui.md",
        include_str!("../../skills/amf-interact/references/gui.md"),
    ),
];
const CLAUDE_SETTINGS_LOCAL_JSON: &str = "settings.local.json";
const CLAUDE_SETTINGS_JSON: &str = "settings.json";
const CLAUDE_STATE_JSON: &str = "amf-hook-state.json";
const HOOK_REFRESH_STAMP: &str = concat!(env!("CARGO_PKG_VERSION"), ":ai-interaction-skills-v14");
const CLAUDE_MANAGED_SCRIPT_NAMES: &[&str] = &[
    "notify.sh",
    "clear-notify.sh",
    "save-prompt.sh",
    "thinking-start.sh",
    "thinking-stop.sh",
    "tool-start.sh",
    "tool-stop.sh",
    "attention.sh",
];

#[derive(Default)]
struct ClaudeSettingsState {
    permissions_added: Vec<String>,
}

impl ClaudeSettingsState {
    fn load_with_io(io: &mut SetupIo, path: &Path) -> Self {
        let value = io.json(path);
        Self {
            permissions_added: value
                .get("permissions_added")
                .and_then(serde_json::Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| entry.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    fn save_with_io(&self, io: &mut SetupIo, path: &Path) {
        if self.permissions_added.is_empty() {
            let _ = io.remove_file(path);
        } else {
            write_json_object_with_io(
                io,
                path,
                &serde_json::json!({ "permissions_added": self.permissions_added }),
            );
        }
    }
}

fn read_json_object(path: &Path) -> serde_json::Value {
    read_json_object_with_io(&mut SetupIo::default(), path)
}

fn read_json_object_with_io(io: &mut SetupIo, path: &Path) -> serde_json::Value {
    io.json(path)
}

fn write_json_object_with_io(io: &mut SetupIo, path: &Path, value: &serde_json::Value) {
    if let Some(parent) = path.parent() {
        let _ = io.create_dir_all(parent);
    }
    let _ = io.write(
        path,
        serde_json::to_string_pretty(value).unwrap_or_default() + "\n",
    );
}

fn ensure_gitignore_entry_with_io(io: &mut SetupIo, path: &Path, entry: &str) {
    let needs_entry = io
        .read_to_string(path)
        .map(|s| !s.lines().any(|line| line == entry))
        .unwrap_or(true);
    if needs_entry {
        io.append_entry(path, entry);
    }
}

fn claude_managed_commands() -> Vec<String> {
    [
        crate::project::amf_claude_hooks_dir(),
        crate::project::amf_config_dir(),
    ]
    .into_iter()
    .flat_map(|dir| {
        CLAUDE_MANAGED_SCRIPT_NAMES
            .iter()
            .map(move |name| dir.join(name).to_string_lossy().into_owned())
    })
    .collect()
}

#[cfg(test)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn shell_unquote_single(value: &str) -> String {
    value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .map(|value| value.replace("'\\''", "'"))
        .unwrap_or_else(|| value.to_string())
}

#[cfg(test)]
pub(crate) fn claude_hook_command(path: &Path) -> String {
    shell_quote(&path.to_string_lossy())
}

pub(crate) fn claude_exec_hook(path: &Path) -> serde_json::Value {
    serde_json::json!({
        "type": "command",
        "command": path.to_string_lossy(),
        "args": []
    })
}

/// `claude_exec_hook` with arguments — used by `attention.sh`, which takes the
/// event kind (`question` / `completed`) as argv[1] so one script serves every
/// lifecycle event that means "this session stopped".
pub(crate) fn claude_exec_hook_with_args(path: &Path, args: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "type": "command",
        "command": path.to_string_lossy(),
        "args": args
    })
}

pub(crate) fn is_amf_claude_hook_command(command: &str, managed_commands: &[String]) -> bool {
    let normalized = shell_unquote_single(command);
    if managed_commands
        .iter()
        .any(|managed| managed == command || managed == &normalized)
    {
        return true;
    }

    // The config-dir resolver depends on HOME/XDG_CONFIG_HOME and can differ
    // across platforms or across runs (e.g. macOS' Library/Application
    // Support path, or a custom XDG_CONFIG_HOME pointed at an arbitrary
    // directory). `amf_config_dir()` always resolves to `<config root>/amf`
    // regardless of what the config root itself is named, so the only
    // structural invariant we can rely on for a *previous* run's config root
    // is that the immediate parent directory is literally named `amf`.
    // Treat only AMF's known helper names under such a directory as managed
    // so unrelated user hooks with the same basename are preserved.
    let Some((parent, name)) = normalized.rsplit_once('/') else {
        return false;
    };
    let parent = Path::new(parent);
    let is_legacy_config_dir = parent.file_name().and_then(|n| n.to_str()) == Some("amf");
    let is_safe_hook_dir = parent.file_name().and_then(|n| n.to_str()) == Some("hooks")
        && parent
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            == Some(".amf");
    CLAUDE_MANAGED_SCRIPT_NAMES.contains(&name) && (is_legacy_config_dir || is_safe_hook_dir)
}

fn is_unquoted_amf_claude_hook(hook: &serde_json::Value, managed_commands: &[String]) -> bool {
    // Claude's exec form passes `command` directly when `args` is present, so
    // a bare path containing spaces is safe there. Only shell-form commands
    // without `args` need quoting and migration.
    !hook["args"].is_array()
        && hook["command"].as_str().is_some_and(|command| {
            !(command.starts_with('\'') && command.ends_with('\''))
                && is_amf_claude_hook_command(command, managed_commands)
        })
}

fn has_unquoted_amf_claude_hooks(
    settings: &serde_json::Value,
    managed_commands: &[String],
) -> bool {
    settings
        .get("hooks")
        .and_then(|value| value.as_object())
        .is_some_and(|hooks_obj| {
            hooks_obj.values().any(|entries| {
                entries.as_array().is_some_and(|entries| {
                    entries.iter().any(|entry| {
                        entry["hooks"].as_array().is_some_and(|hooks| {
                            hooks
                                .iter()
                                .any(|hook| is_unquoted_amf_claude_hook(hook, managed_commands))
                        })
                    })
                })
            })
        })
}

fn is_amf_claude_hook_entry(entry: &serde_json::Value, managed_commands: &[String]) -> bool {
    entry["hooks"].as_array().is_some_and(|hooks| {
        hooks.iter().any(|hook| {
            hook["command"]
                .as_str()
                .is_some_and(|command| is_amf_claude_hook_command(command, managed_commands))
        })
    })
}

fn remove_amf_claude_hooks(settings: &mut serde_json::Value, managed_commands: &[String]) -> bool {
    let Some(hooks_obj) = settings
        .get_mut("hooks")
        .and_then(|value| value.as_object_mut())
    else {
        return false;
    };

    let mut changed = false;
    for event in [
        "Stop",
        "Notification",
        "PreToolUse",
        "PostToolUse",
        "UserPromptSubmit",
    ] {
        let Some(entries) = hooks_obj
            .get_mut(event)
            .and_then(|value| value.as_array_mut())
        else {
            continue;
        };
        let before = entries.len();
        entries.retain(|entry| !is_amf_claude_hook_entry(entry, managed_commands));
        changed |= entries.len() != before;
    }

    hooks_obj.retain(|_, value| value.as_array().is_none_or(|entries| !entries.is_empty()));

    if hooks_obj.is_empty() {
        settings.as_object_mut().unwrap().remove("hooks");
        changed = true;
    }

    changed
}

/// Rewrite AMF-owned commands in an inherited Claude settings file without
/// replacing its hook layout. Worktrees can inherit `.claude` settings from
/// the root repository, so refreshing only the worktree-local file leaves a
/// stale root command active in Claude.
fn migrate_amf_claude_hooks_to_runtime_dir_with_io(
    io: &mut SetupIo,
    settings_path: &Path,
    managed_commands: &[String],
) -> bool {
    let mut settings = io.json(settings_path);
    let Some(hooks) = settings
        .get_mut("hooks")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return false;
    };

    let runtime_dir = crate::project::amf_claude_hooks_dir();
    let mut changed = false;
    for entries in hooks
        .values_mut()
        .filter_map(serde_json::Value::as_array_mut)
    {
        for entry in entries {
            let Some(commands) = entry
                .get_mut("hooks")
                .and_then(serde_json::Value::as_array_mut)
            else {
                continue;
            };
            for hook in commands {
                let Some(command) = hook.get("command").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                if !is_amf_claude_hook_command(command, managed_commands) {
                    continue;
                }
                let normalized = shell_unquote_single(command);
                let Some(script_name) = Path::new(&normalized).file_name() else {
                    continue;
                };
                let replacement = runtime_dir.join(script_name).to_string_lossy().into_owned();
                let uses_current_command = command == replacement;
                let uses_exec_args = hook
                    .get("args")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty);
                if uses_current_command && uses_exec_args {
                    continue;
                }
                hook["command"] = serde_json::Value::String(replacement);
                hook["args"] = serde_json::json!([]);
                changed = true;
            }
        }
    }

    if changed {
        write_json_object_with_io(io, settings_path, &settings);
    }
    changed
}

fn repair_inherited_repo_claude_hooks_with_io(
    io: &mut SetupIo,
    workdir: &Path,
    repo: &Path,
    is_worktree: bool,
    managed_commands: &[String],
) -> usize {
    if !is_worktree || workdir == repo {
        return 0;
    }

    let claude_dir = repo.join(".claude");
    [CLAUDE_SETTINGS_LOCAL_JSON, CLAUDE_SETTINGS_JSON]
        .into_iter()
        .filter(|name| {
            migrate_amf_claude_hooks_to_runtime_dir_with_io(
                io,
                &claude_dir.join(name),
                managed_commands,
            )
        })
        .count()
}

fn push_claude_hook_entry(settings: &mut serde_json::Value, event: &str, entry: serde_json::Value) {
    let root = settings.as_object_mut().unwrap();
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .unwrap();
    let entries = hooks
        .entry(event.to_string())
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .unwrap();
    entries.push(entry);
}

fn update_claude_permissions_with_io(
    io: &mut SetupIo,
    settings: &mut serde_json::Value,
    state_path: &Path,
    wants_diff_review: bool,
) {
    let mut state = ClaudeSettingsState::load_with_io(io, state_path);

    if wants_diff_review {
        {
            let perms = settings
                .as_object_mut()
                .unwrap()
                .entry("permissions")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
                .unwrap();
            let allow = perms
                .entry("allow")
                .or_insert_with(|| serde_json::json!([]))
                .as_array_mut()
                .unwrap();

            for permission in ["Edit", "Write"] {
                if !allow.iter().any(|value| value.as_str() == Some(permission)) {
                    allow.push(serde_json::json!(permission));
                    if !state
                        .permissions_added
                        .iter()
                        .any(|value| value == permission)
                    {
                        state.permissions_added.push(permission.to_string());
                    }
                }
            }
        }
    } else if let Some(allow) = settings
        .pointer_mut("/permissions/allow")
        .and_then(|value| value.as_array_mut())
    {
        allow.retain(|value| {
            value.as_str().is_none_or(|permission| {
                !state
                    .permissions_added
                    .iter()
                    .any(|added| added == permission)
            })
        });
        state.permissions_added.clear();
    }

    if settings
        .pointer("/permissions/allow")
        .and_then(|value| value.as_array())
        .is_some_and(|allow| allow.is_empty())
        && let Some(permissions) = settings
            .get_mut("permissions")
            .and_then(|value| value.as_object_mut())
    {
        permissions.remove("allow");
    }

    if settings
        .get("permissions")
        .and_then(|value| value.as_object())
        .is_some_and(|permissions| permissions.is_empty())
    {
        settings.as_object_mut().unwrap().remove("permissions");
    }

    state.save_with_io(io, state_path);
}

fn cleanup_claude_settings_file(path: &Path, state_path: Option<&Path>) {
    cleanup_claude_settings_file_with_io(&mut SetupIo::default(), path, state_path)
}

fn cleanup_claude_settings_file_with_io(io: &mut SetupIo, path: &Path, state_path: Option<&Path>) {
    if !path.exists() {
        return;
    }

    let managed_commands = claude_managed_commands();
    let mut settings = read_json_object_with_io(io, path);
    let had_amf_hooks = remove_amf_claude_hooks(&mut settings, &managed_commands);

    if let Some(state_path) = state_path {
        update_claude_permissions_with_io(io, &mut settings, state_path, false);
    } else if had_amf_hooks
        && let Some(allow) = settings
            .pointer_mut("/permissions/allow")
            .and_then(|value| value.as_array_mut())
    {
        allow.retain(|value| value.as_str() != Some("Edit") && value.as_str() != Some("Write"));

        if settings
            .pointer("/permissions/allow")
            .and_then(|value| value.as_array())
            .is_some_and(|entries| entries.is_empty())
            && let Some(permissions) = settings
                .get_mut("permissions")
                .and_then(|value| value.as_object_mut())
        {
            permissions.remove("allow");
        }

        if settings
            .get("permissions")
            .and_then(|value| value.as_object())
            .is_some_and(|permissions| permissions.is_empty())
        {
            settings.as_object_mut().unwrap().remove("permissions");
        }
    }

    if settings.as_object().is_some_and(|root| root.is_empty()) {
        let _ = io.remove_file(path);
    } else {
        write_json_object_with_io(io, path, &settings);
    }
}

/// Atomically write `content` to `path`: stage it in a temp file in the same
/// directory (so the final `rename` stays on one filesystem and is atomic),
/// optionally set its mode, then rename over the target.
///
/// This matters because these files are hook scripts that the agent harness
/// executes. A plain in-place `fs::write` truncates and rewrites the *same*
/// inode, so a shell that is mid-execution reading the script can observe a
/// half-rewritten file and fail with a spurious syntax error. Renaming a fully
/// written temp over the target means a running hook keeps reading the complete
/// old inode while new runs pick up the complete new one — never a mix.
fn write_atomic(path: &Path, content: &str, mode: Option<u32>) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("script");
    // Each invocation owns its staging inode. PID-only names collide when
    // multiple features refresh scripts on parallel worker/test threads.
    let mut builder = tempfile::Builder::new();
    let prefix = format!(".{file_name}.tmp.");
    builder.prefix(&prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut file = builder.tempfile_in(dir)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Write `content` to `path` only when the on-disk content differs.
/// Avoids unnecessary write syscalls when the file is already up to date,
/// which matters because `ensure_notify_scripts` is called once per feature
/// on startup. The write itself is atomic (see `write_atomic`).
fn write_if_changed_with_io(io: &mut SetupIo, path: &Path, content: &str) {
    if io.read_to_string(path).ok().as_deref() == Some(content) {
        return;
    }
    let _ = io.write_atomic(path, content, None);
}

/// Same as `write_if_changed` but also ensures the file is executable.
/// Permissions are only set when the file content was actually rewritten.
#[cfg(all(test, unix))]
fn write_executable_if_changed(path: &Path, content: &str) {
    write_executable_if_changed_with_io(&mut SetupIo::default(), path, content)
}

#[cfg(unix)]
fn write_executable_if_changed_with_io(io: &mut SetupIo, path: &Path, content: &str) {
    if io.read_to_string(path).ok().as_deref() == Some(content) {
        return;
    }
    let _ = io.write_atomic(path, content, Some(0o755));
}

#[cfg(all(test, not(unix)))]
fn write_executable_if_changed(path: &Path, content: &str) {
    write_executable_if_changed_with_io(&mut SetupIo::default(), path, content)
}

#[cfg(not(unix))]
fn write_executable_if_changed_with_io(io: &mut SetupIo, path: &Path, content: &str) {
    write_if_changed_with_io(io, path, content);
}

pub fn ensure_notify_scripts() {
    ensure_notify_scripts_with_io(&mut SetupIo::default())
}

fn ensure_notify_scripts_with_io(io: &mut SetupIo) {
    let config_dir = crate::project::amf_config_dir();
    let claude_hooks_dir = crate::project::amf_claude_hooks_dir();
    let _ = io.create_dir_all(&config_dir);
    let _ = io.create_dir_all(&claude_hooks_dir);
    write_executable_if_changed_with_io(io, &claude_hooks_dir.join("notify.sh"), NOTIFY_SH);
    write_executable_if_changed_with_io(
        io,
        &claude_hooks_dir.join("clear-notify.sh"),
        CLEAR_NOTIFY_SH,
    );
    write_executable_if_changed_with_io(
        io,
        &claude_hooks_dir.join("save-prompt.sh"),
        SAVE_PROMPT_SH,
    );
    write_executable_if_changed_with_io(
        io,
        &claude_hooks_dir.join("thinking-start.sh"),
        THINKING_START_SH,
    );
    write_executable_if_changed_with_io(
        io,
        &claude_hooks_dir.join("thinking-stop.sh"),
        THINKING_STOP_SH,
    );
    write_executable_if_changed_with_io(io, &claude_hooks_dir.join("tool-start.sh"), TOOL_START_SH);
    write_executable_if_changed_with_io(io, &claude_hooks_dir.join("tool-stop.sh"), TOOL_STOP_SH);
    write_executable_if_changed_with_io(io, &claude_hooks_dir.join("attention.sh"), ATTENTION_SH);
    write_executable_if_changed_with_io(
        io,
        &config_dir.join("codex-diff-review.sh"),
        CODEX_DIFF_REVIEW_SH,
    );
    write_executable_if_changed_with_io(io, &config_dir.join("codex-notify.sh"), CODEX_NOTIFY_SH);
    write_executable_if_changed_with_io(
        io,
        &config_dir.join("set-session-status.sh"),
        SET_SESSION_STATUS_SH,
    );
    let plugins_dir = config_dir.join("plugins");
    let _ = io.create_dir_all(&plugins_dir);
    write_if_changed_with_io(io, &plugins_dir.join("input-request.js"), INPUT_REQUEST_JS);
    write_if_changed_with_io(
        io,
        &plugins_dir.join("change-tracker.js"),
        CHANGE_TRACKER_JS,
    );
    write_executable_if_changed_with_io(
        io,
        &claude_hooks_dir.join("custom-diff-review.sh"),
        CUSTOM_DIFF_REVIEW_SH,
    );
}

/// Path of the version-stamp file used to skip hook/plugin refresh when
/// the AMF binary version has not changed since the last startup.
fn hook_refresh_stamp_path() -> std::path::PathBuf {
    crate::project::amf_config_dir().join("last_hook_refresh_version")
}

/// Returns `true` when the stamp matches the current binary version, meaning
/// every feature's hooks and plugins were already refreshed by this exact
/// version of AMF and nothing needs to be rewritten.
fn hooks_already_current() -> bool {
    std::fs::read_to_string(hook_refresh_stamp_path())
        .ok()
        .as_deref()
        == Some(HOOK_REFRESH_STAMP)
}

/// Record that hooks have been refreshed for the current binary version.
fn mark_hooks_current() {
    let _ = std::fs::write(hook_refresh_stamp_path(), HOOK_REFRESH_STAMP);
}

/// Refresh opencode plugins and injected skills in all known feature workdirs,
/// so existing sessions/worktrees pick up fixes without feature recreation.
///
/// Writes the version stamp after running so that subsequent startups
/// on the same binary version skip both this pass and the Claude hooks
/// pass (which runs first and also checks the stamp).
pub fn refresh_opencode_plugins_for_store(store: &ProjectStore) -> usize {
    if hooks_already_current() {
        return 0;
    }
    let mut refreshed = 0usize;
    for project in &store.projects {
        for feature in &project.features {
            refresh_feature_skills(feature);
            if !matches!(feature.agent, AgentKind::Opencode) {
                continue;
            }
            ensure_opencode_plugins(&feature.workdir, &feature.mode);
            refreshed += 1;
        }
    }
    // Both refresh passes are now complete for this version; stamp so the
    // next startup skips both.
    mark_hooks_current();
    refreshed
}

pub fn refresh_claude_hooks_for_store(store: &ProjectStore) -> usize {
    if hooks_already_current() {
        return 0;
    }
    let mut refreshed = 0usize;
    for project in &store.projects {
        for feature in &project.features {
            if !feature_uses_claude(feature) {
                continue;
            }
            ensure_notification_hooks(
                &feature.workdir,
                &project.repo,
                &feature.mode,
                &AgentKind::Claude,
                feature.is_worktree,
            );
            refreshed += 1;
        }
    }
    // Do not write the stamp here; the opencode pass runs next and writes it
    // once both passes are done.  If this store has no opencode features the
    // opencode function still runs (empty loop) and stamps correctly.
    refreshed
}

pub fn repair_unquoted_claude_hooks_for_store(store: &ProjectStore) -> usize {
    let managed_commands = claude_managed_commands();
    let mut repaired = 0usize;
    for project in &store.projects {
        for feature in &project.features {
            if !feature_uses_claude(feature) {
                continue;
            }
            let claude_dir = feature.workdir.join(".claude");
            let has_stale_hook = [CLAUDE_SETTINGS_LOCAL_JSON, CLAUDE_SETTINGS_JSON]
                .into_iter()
                .map(|name| read_json_object(&claude_dir.join(name)))
                .any(|settings| has_unquoted_amf_claude_hooks(&settings, &managed_commands));
            if !has_stale_hook {
                continue;
            }
            ensure_notification_hooks(
                &feature.workdir,
                &project.repo,
                &feature.mode,
                &AgentKind::Claude,
                feature.is_worktree,
            );
            repaired += 1;
        }
    }
    repaired
}

fn feature_uses_claude(feature: &Feature) -> bool {
    matches!(feature.agent, AgentKind::Claude)
        || feature
            .sessions
            .iter()
            .any(|session| matches!(session.kind, SessionKind::Claude))
}

/// Apply one-time, version-gated migrations to a freshly loaded config.
/// Returns `true` if anything changed and the file should be rewritten.
///
/// Each step only runs when `config_version` is below its version, and
/// only rewrites a value that still equals the old default — a user who
/// deliberately set the value after migrating is never clobbered, because
/// the version bump stops the step from firing twice.
pub(crate) fn migrate_app_config(config: &mut AppConfig) -> bool {
    let mut changed = false;

    if config.config_version < 1 {
        // v1: the persistent control-mode (-CC PTY) transport corrupts the
        // agent pane on Unix, so move pre-flip configs to the new direct
        // default. Also shorten the diff-review popup hold from its old 3.0s
        // default to the new 1.5s.
        if config.tmux_control_mode {
            config.tmux_control_mode = false;
            changed = true;
        }
        if (config.diff_review_popup_hold_secs - 3.0).abs() < f64::EPSILON {
            config.diff_review_popup_hold_secs = 1.5;
            changed = true;
        }
    }

    if config.config_version < crate::app::APP_CONFIG_VERSION {
        config.config_version = crate::app::APP_CONFIG_VERSION;
        changed = true;
    }

    changed
}

/// The configuration exactly as it is on disk, touching nothing.
///
/// [`load_config`] is a write path in three ways: it creates `config.json` when
/// it is missing, rewrites it when a key migrates, and pushes the configured
/// theme into opencode's own config. `amf doctor` needs the same settings and
/// must leave all of that alone, so it reads through here instead — migrations
/// are applied in memory only.
pub fn read_config() -> AppConfig {
    read_config_at(&crate::project::amf_config_dir().join("config.json"))
}

fn read_config_at(path: &Path) -> AppConfig {
    let mut config: AppConfig = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    migrate_app_config(&mut config);
    config
}

/// Startup writes only migrated keys into the original document. A newer
/// interface or extension may own fields this binary does not understand.
pub(crate) fn load_config_at(path: &Path) -> AppConfig {
    try_load_config_at(path).unwrap_or_else(|error| {
        // The debug log, not stderr: both interfaces start through here and
        // neither has a terminal to spare. Without this a migration that can
        // never be written reruns in memory on every start, and an unparseable
        // file quietly becomes all defaults.
        crate::debug::log_to_file(
            crate::debug::LogLevel::Warn,
            "config",
            &format!(
                "could not load or migrate {}: {error:#}; using it as read, or defaults if it cannot be parsed",
                path.display()
            ),
        );
        read_config_at(path)
    })
}

fn try_load_config_at(path: &Path) -> anyhow::Result<AppConfig> {
    // The usual start has nothing to migrate, so nothing to write and no lock
    // worth waiting on. Every AMF writer replaces the file by rename, so this
    // unlocked read sees a whole document.
    if let Some((_, mut config)) = read_config_document(path)?
        && !migrate_app_config(&mut config)
    {
        return Ok(config);
    }
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing config directory"))?;
    std::fs::create_dir_all(dir)?;
    let _lock = lock_config(path)?;
    // Read again now that the lock is held, so startup cannot overwrite a
    // settings save made while it was waiting.
    let Some((mut value, mut config)) = read_config_document(path)? else {
        let config = AppConfig::default();
        write_config_document(path, &serde_json::to_value(&config)?)?;
        return Ok(config);
    };
    let before = serde_json::to_value(&config)?;
    if !migrate_app_config(&mut config) {
        return Ok(config);
    }
    merge_config_changes(&mut value, &before, &serde_json::to_value(&config)?);
    write_config_document(path, &value)?;
    Ok(config)
}

/// Persist an explicit settings change. `before` is the config as this process
/// last read or wrote it and `after` the one to save; only the difference is
/// merged into the document on disk, under the lock startup and the desktop
/// settings writer share. Unknown fields survive, and so does a setting some
/// other writer changed while this process was running.
pub(crate) fn save_config_at(
    path: &Path,
    before: &AppConfig,
    after: &AppConfig,
) -> anyhow::Result<()> {
    use anyhow::Context as _;

    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing config directory"))?;
    std::fs::create_dir_all(dir)?;
    let after = serde_json::to_value(after)?;
    let _lock = lock_config(path)?;
    // A document this binary cannot load is left for its owner to repair
    // rather than patched into something that still will not load.
    let Some((mut value, _)) = read_config_document(path)
        .with_context(|| format!("{} is not a usable AMF config", path.display()))?
    else {
        return write_config_document(path, &after);
    };
    let before = serde_json::to_value(before)?;
    if before == after {
        return Ok(());
    }
    merge_config_changes(&mut value, &before, &after);
    write_config_document(path, &value)
}

/// The global config as both the raw document and the typed view of it, or
/// `None` when there is no file yet.
fn read_config_document(path: &Path) -> anyhow::Result<Option<(serde_json::Value, AppConfig)>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        value.is_object(),
        "Global config must contain a JSON object"
    );
    let config = serde_json::from_value(value.clone())?;
    Ok(Some((value, config)))
}

const CONFIG_LOCK_ATTEMPTS: u32 = 20;
const CONFIG_LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

/// Take the lock every writer of this JSON config shares (`config.json`, or a
/// project's `amf.json` for the desktop), giving up after about a second. A
/// healthy holder is done in milliseconds; waiting indefinitely on a stuck one
/// would hang startup, or the UI thread on a settings save, with nothing on
/// screen to say why.
pub(crate) fn lock_config(path: &Path) -> anyhow::Result<std::fs::File> {
    let lock_path = path.with_extension("json.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    for attempt in 1..=CONFIG_LOCK_ATTEMPTS {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) if attempt < CONFIG_LOCK_ATTEMPTS => {
                std::thread::sleep(CONFIG_LOCK_RETRY);
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    anyhow::bail!(
        "{} is still held by another AMF process",
        lock_path.display()
    )
}

/// Copy into `document` only what changed between `before` and `after`, two
/// serializations of the same `AppConfig`. A key neither of them mentions
/// belongs to someone else and is left as found, at any depth. A key `after`
/// dropped (a cleared `skip_serializing_if` field) is removed: left behind, it
/// would load again on the next start with nothing to clear it a second time.
fn merge_config_changes(
    document: &mut serde_json::Value,
    before: &serde_json::Value,
    after: &serde_json::Value,
) {
    let (Some(target), Some(before), Some(after)) = (
        document.as_object_mut(),
        before.as_object(),
        after.as_object(),
    ) else {
        *document = after.clone();
        return;
    };
    for (key, new) in after {
        match (target.get_mut(key), before.get(key)) {
            (_, Some(old)) if old == new => {}
            (Some(existing), Some(old)) => merge_config_changes(existing, old, new),
            _ => {
                target.insert(key.clone(), new.clone());
            }
        }
    }
    for key in before.keys() {
        if !after.contains_key(key) {
            target.remove(key);
        }
    }
}

/// The file a config write has to replace. A config is often a symlink into a
/// dotfiles checkout, and renaming over the link itself would swap it for a
/// regular file and leave the checkout stale.
fn config_write_target(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| match std::fs::read_link(path) {
        // A link whose target does not exist yet: create the target, as a
        // plain write through the link would.
        Ok(link) => path.parent().unwrap_or(Path::new("")).join(link),
        Err(_) => path.to_path_buf(),
    })
}

/// Replace the global config with `value` in one rename, keeping the mode of
/// the file it replaces.
fn write_config_document(path: &Path, value: &serde_json::Value) -> anyhow::Result<()> {
    write_json_document(path, value, path)
}

/// Replace a JSON config with `value` in one rename, through a symlink if
/// `path` is one. The new file takes its mode from `permissions_from`: `path`
/// itself, or the legacy file a first canonical copy is made from.
pub(crate) fn write_json_document(
    path: &Path,
    value: &serde_json::Value,
    permissions_from: &Path,
) -> anyhow::Result<()> {
    let target = config_write_target(path);
    let dir = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing config directory"))?;
    std::fs::create_dir_all(dir)?;
    let existing = std::fs::metadata(permissions_from).ok();
    let mut builder = tempfile::Builder::new();
    // A temp file is private (0600) by default. A config created here gets the
    // umask-default mode a plain create would have given it.
    #[cfg(unix)]
    if existing.is_none() {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut temp = builder.tempfile_in(dir)?;
    if let Some(metadata) = existing {
        temp.as_file().set_permissions(metadata.permissions())?;
    }
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.flush()?;
    temp.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

pub fn load_config() -> AppConfig {
    let config = load_config_at(&crate::project::amf_config_dir().join("config.json"));

    if let Some(ref theme) = config.opencode_theme {
        let _ = update_opencode_theme(theme);
    }

    config
}

pub fn update_opencode_theme(theme: &str) -> anyhow::Result<()> {
    let opencode_config_path = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("opencode")
        .join("opencode.json");

    let mut config: serde_json::Value = if opencode_config_path.exists() {
        std::fs::read_to_string(&opencode_config_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };

    if let Some(obj) = config.as_object_mut() {
        obj.insert("theme".to_string(), serde_json::json!(theme));
    }

    if let Some(parent) = opencode_config_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    std::fs::write(
        &opencode_config_path,
        serde_json::to_string_pretty(&config)?,
    )?;

    Ok(())
}

pub fn remove_old_diff_review_plugin(repo: &Path) {
    remove_old_diff_review_plugin_with_io(&mut SetupIo::default(), repo)
}

fn remove_old_diff_review_plugin_with_io(io: &mut SetupIo, repo: &Path) {
    let settings_path = repo.join(".claude").join(CLAUDE_SETTINGS_LOCAL_JSON);
    if !settings_path.exists() {
        return;
    }

    let mut settings = io.json(&settings_path);

    let changed = settings
        .get_mut("enabledPlugins")
        .and_then(|p| p.as_object_mut())
        .map(|obj| obj.remove("diff-review@claude_vibeless").is_some())
        .unwrap_or(false);

    if !changed {
        return;
    }

    if settings
        .get("enabledPlugins")
        .and_then(|p| p.as_object())
        .is_some_and(|obj| obj.is_empty())
    {
        settings.as_object_mut().unwrap().remove("enabledPlugins");
    }

    if settings.as_object().is_some_and(|obj| obj.is_empty()) {
        let _ = io.remove_file(&settings_path);
    } else {
        let _ = io.write(
            &settings_path,
            serde_json::to_string_pretty(&settings).unwrap_or_default() + "\n",
        );
    }
}

fn ensure_opencode_plugins(workdir: &Path, mode: &VibeMode) {
    ensure_opencode_plugins_with_io(&mut SetupIo::default(), workdir, mode)
}

fn ensure_opencode_plugins_with_io(io: &mut SetupIo, workdir: &Path, mode: &VibeMode) {
    let plugins_dir = workdir.join(".opencode").join("plugins");
    let _ = io.create_dir_all(&plugins_dir);
    if io.can_write() {
        let result = ThemeManager::inject_opencode_themes(workdir).map_err(std::io::Error::other);
        let _ = io.result(workdir, result);
    }

    let bundled_plugins_dir = crate::project::amf_config_dir().join("plugins");
    let bundled_input_request = bundled_plugins_dir.join("input-request.js");
    let dst_input_request = plugins_dir.join("input-request.js");

    let dst_change_tracker = plugins_dir.join("change-tracker.js");
    let dst_sidebar_state = plugins_dir.join("sidebar-state.js");

    // Remove stale script-based diff-review artifacts injected by older
    // versions (the native AMF diff viewer replaced them).
    for stale in [
        "diff-review.js",
        "diff-review.sh",
        "feedback-prompt.sh",
        "explain.sh",
    ] {
        let _ = io.remove_file(plugins_dir.join(stale));
    }
    let _ = io.remove_file(&dst_change_tracker);
    let _ = io.remove_file(&dst_sidebar_state);

    if bundled_input_request.exists() {
        let _ = io.copy(&bundled_input_request, &dst_input_request);
    }
    let _ = io.write(&dst_sidebar_state, SIDEBAR_STATE_JS);

    if matches!(mode, VibeMode::Vibeless) {
        let _ = io.write(&dst_change_tracker, CHANGE_TRACKER_JS);
    }
}

fn ensure_codex_notify_hook_with_io(io: &mut SetupIo, workdir: &Path) {
    let codex_dir = workdir.join(".codex");
    let _ = io.create_dir_all(&codex_dir);

    let hook_path = codex_dir.join("amf-codex-notify.sh");
    let _ = io.write(&hook_path, CODEX_NOTIFY_SH);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = io.set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755));
    }

    let global_hook_path = crate::project::amf_config_dir().join("codex-notify.sh");
    if io.can_write() {
        if io.is_checked() {
            let result =
                crate::codex_config::ensure_user_config_notify_hook_checked(&global_hook_path)
                    .map_err(std::io::Error::other);
            let _ = io.result(&global_hook_path, result);
        } else {
            crate::codex_config::ensure_user_config_notify_hook(&global_hook_path);
        }
    }

    let project_config_path = codex_dir.join("config.toml");
    if project_config_path.exists() {
        let mut config = io.toml(&project_config_path);

        if let Some(table) = config.as_table_mut() {
            table.remove("notify");
            if table.is_empty() {
                let _ = io.remove_file(&project_config_path);
            } else if let Ok(rendered) = toml::to_string_pretty(&config) {
                let _ = io.write(&project_config_path, rendered + "\n");
            }
        }
    }
}

fn agent_skills_dir(workdir: &Path, agent: &AgentKind) -> PathBuf {
    match agent {
        AgentKind::Claude => workdir.join(".claude").join("skills"),
        AgentKind::Opencode => workdir.join(".opencode").join("skills"),
        // Antigravity reads the same workspace `.agents/skills` as Codex.
        AgentKind::Codex | AgentKind::Antigravity => workdir.join(".agents").join("skills"),
        AgentKind::Pi => workdir.join(".pi").join("skills"),
    }
}

pub(super) fn refresh_feature_skills(feature: &Feature) {
    // A removed worktree must not be recreated just to refresh assistance.
    if !feature.workdir.is_dir() {
        return;
    }
    let mut agents = vec![feature.agent.clone()];
    for session in &feature.sessions {
        let agent = match session.kind {
            SessionKind::Claude => AgentKind::Claude,
            SessionKind::Codex => AgentKind::Codex,
            SessionKind::Opencode => AgentKind::Opencode,
            SessionKind::Pi => AgentKind::Pi,
            SessionKind::Antigravity => AgentKind::Antigravity,
            _ => continue,
        };
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    // Pi used to fall through to Claude's setup, which handed it hooks and
    // skills it never read. Take them back on this upgrade pass, unless a
    // Claude session in the same checkout is what they are there for.
    if agents.contains(&AgentKind::Pi) && !agents.contains(&AgentKind::Claude) {
        let claude_dir = feature.workdir.join(".claude");
        cleanup_claude_settings_file(
            &claude_dir.join(CLAUDE_SETTINGS_LOCAL_JSON),
            Some(&claude_dir.join(CLAUDE_STATE_JSON)),
        );
        cleanup_amf_skills(&feature.workdir, &AgentKind::Claude);
    }
    for agent in agents {
        ensure_amf_skills(&feature.workdir, &agent);
    }
}

fn ensure_amf_skills(workdir: &Path, agent: &AgentKind) {
    ensure_amf_skills_with_io(&mut SetupIo::default(), workdir, agent)
}

fn ensure_amf_skills_with_io(io: &mut SetupIo, workdir: &Path, agent: &AgentKind) {
    let skills_dir = agent_skills_dir(workdir, agent);
    for (name, content) in AMF_SKILLS {
        // Pi has no legacy AMF configuration skills. Add only the portable
        // interaction skill, without changing those existing skill contracts.
        if matches!(agent, AgentKind::Pi) && !pi_gets_skill(name) {
            continue;
        }
        let skill_dir = skills_dir.join(format!("amf-{name}"));
        let skill_path = skill_dir.join("SKILL.md");
        let _ = io.create_dir_all(&skill_dir);
        write_if_changed_with_io(io, &skill_path, content);
        if *name == "interact" {
            for (relative, asset) in AMF_INTERACTION_ASSETS {
                let path = skill_dir.join(relative);
                if let Some(parent) = path.parent() {
                    let _ = io.create_dir_all(parent);
                }
                write_if_changed_with_io(io, &path, asset);
            }
        }
    }
    ensure_amf_skills_ignored_with_io(io, workdir, agent, &skills_dir);
}

/// Keep every injected `amf-*` skill out of `git status`. Claude's are covered
/// by the `.claude/.gitignore` AMF already maintains. The other harness
/// directories get one pattern in `.git/info/exclude` rather than a
/// `.gitignore` of their own, which would itself be an untracked file for
/// `git add -A` to commit and would outlive the skills it ignores.
fn ensure_amf_skills_ignored_with_io(
    io: &mut SetupIo,
    workdir: &Path,
    agent: &AgentKind,
    skills_dir: &Path,
) {
    if matches!(agent, AgentKind::Claude) || !io.can_write() {
        return;
    }
    let Ok(relative) = skills_dir.strip_prefix(workdir) else {
        return;
    };
    let relative = relative.to_string_lossy().replace('\\', "/");
    // `**/` rather than an anchored pattern: a workdir may be a subdirectory of
    // its repository, and one entry then serves every worktree.
    let result = crate::worktree::WorktreeManager::exclude_locally_checked(
        workdir,
        &format!("{relative}/amf-interact/"),
        &format!("**/{relative}/amf-*/"),
    )
    .map_err(std::io::Error::other);
    let _ = io.result(workdir, result);
}

fn cleanup_amf_skills(workdir: &Path, agent: &AgentKind) {
    cleanup_amf_skills_with_io(&mut SetupIo::default(), workdir, agent)
}

fn cleanup_amf_skills_with_io(io: &mut SetupIo, workdir: &Path, agent: &AgentKind) {
    let skills_dir = agent_skills_dir(workdir, agent);
    for (name, _) in AMF_SKILLS {
        if matches!(agent, AgentKind::Pi) && !pi_gets_skill(name) {
            continue;
        }
        let _ = io.remove_dir_all(skills_dir.join(format!("amf-{name}")));
    }
}

fn cleanup_claude_notification_hooks_with_io(io: &mut SetupIo, workdir: &Path) {
    let claude_dir = workdir.join(".claude");
    cleanup_claude_settings_file_with_io(
        io,
        &claude_dir.join(CLAUDE_SETTINGS_LOCAL_JSON),
        Some(&claude_dir.join(CLAUDE_STATE_JSON)),
    );
    cleanup_claude_settings_file_with_io(io, &claude_dir.join(CLAUDE_SETTINGS_JSON), None);

    let _ = io.remove_file(claude_dir.join("latest-prompt.txt"));
    let _ = io.remove_dir_all(claude_dir.join("notifications"));
    cleanup_amf_skills_with_io(io, workdir, &AgentKind::Claude);
}

fn cleanup_opencode_plugins_with_io(io: &mut SetupIo, workdir: &Path) {
    let plugins_dir = workdir.join(".opencode").join("plugins");
    let themes_dir = workdir.join(".opencode").join("themes");
    let sidebar_dir = workdir.join(".amf").join("opencode-sidebar");

    for file in [
        "input-request.js",
        "diff-review.js",
        "diff-review.sh",
        "change-tracker.js",
        "sidebar-state.js",
        "feedback-prompt.sh",
        "explain.sh",
    ] {
        let _ = io.remove_file(plugins_dir.join(file));
    }

    for theme in [
        "amf.json",
        "amf-tokyonight.json",
        "amf-catppuccin.json",
        "amf-gruvbox.json",
    ] {
        let _ = io.remove_file(themes_dir.join(theme));
    }

    let _ = io.remove_dir_all(sidebar_dir);
    cleanup_amf_skills_with_io(io, workdir, &AgentKind::Opencode);
}

fn cleanup_codex_notify_hook_with_io(io: &mut SetupIo, workdir: &Path) {
    let codex_dir = workdir.join(".codex");
    let hook_path = codex_dir.join("amf-codex-notify.sh");

    let _ = io.remove_file(&hook_path);
    let project_config_path = codex_dir.join("config.toml");
    if project_config_path.exists() {
        let mut config = io.toml(&project_config_path);

        if let Some(table) = config.as_table_mut() {
            table.remove("notify");
            if table.is_empty() {
                let _ = io.remove_file(&project_config_path);
            } else if let Ok(rendered) = toml::to_string_pretty(&config) {
                let _ = io.write(&project_config_path, rendered + "\n");
            }
        }
    }
    cleanup_amf_skills_with_io(io, workdir, &AgentKind::Codex);
}

#[cfg(test)]
pub fn cleanup_agent_injected_files(workdir: &Path, agent: &AgentKind) {
    cleanup_agent_injected_files_with_io(&mut SetupIo::default(), workdir, agent)
}

fn cleanup_agent_injected_files_with_io(io: &mut SetupIo, workdir: &Path, agent: &AgentKind) {
    match agent {
        AgentKind::Claude => cleanup_claude_notification_hooks_with_io(io, workdir),
        AgentKind::Opencode => cleanup_opencode_plugins_with_io(io, workdir),
        AgentKind::Codex => cleanup_codex_notify_hook_with_io(io, workdir),
        AgentKind::Pi => cleanup_amf_skills_with_io(io, workdir, agent),
        AgentKind::Antigravity => {
            antigravity::cleanup_hooks_with_io(
                io,
                workdir,
                &crate::project::amf_claude_hooks_dir(),
            );
            cleanup_amf_skills_with_io(io, workdir, agent);
        }
    }
}

fn resolve_diff_review_command(workdir: &Path, repo: &Path) -> Option<String> {
    let script_name = "custom-diff-review.sh";
    let script_suffix = ["plugins", "diff-review", "scripts", script_name];
    let amf_root = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent()?.parent().map(PathBuf::from));

    let under_plugins = |base: PathBuf| script_suffix.iter().fold(base, |p, s| p.join(s));
    let mut candidates = vec![
        under_plugins(workdir.to_path_buf()),
        under_plugins(repo.to_path_buf()),
        crate::project::amf_claude_hooks_dir().join(script_name),
    ];
    if let Some(amf_root) = amf_root {
        candidates.push(under_plugins(amf_root));
    }

    candidates
        .into_iter()
        .find(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
}

pub fn ensure_notification_hooks(
    workdir: &Path,
    repo: &Path,
    mode: &VibeMode,
    agent: &AgentKind,
    is_worktree: bool,
) {
    ensure_notification_hooks_with_io(
        &mut SetupIo::default(),
        workdir,
        repo,
        mode,
        agent,
        is_worktree,
    )
}

fn ensure_notification_hooks_with_io(
    io: &mut SetupIo,
    workdir: &Path,
    repo: &Path,
    mode: &VibeMode,
    agent: &AgentKind,
    is_worktree: bool,
) {
    // Feature creation / restart should not depend on startup having
    // already staged the helper scripts into the AMF runtime directory.
    ensure_notify_scripts_with_io(io);
    if io.is_checked() {
        remove_old_diff_review_plugin_with_io(io, repo);
    } else {
        remove_old_diff_review_plugin(repo);
    }

    if matches!(agent, AgentKind::Antigravity) {
        let outcome = antigravity::ensure_hooks_with_io(
            io,
            workdir,
            &crate::project::amf_claude_hooks_dir(),
            mode,
        );
        if outcome != antigravity::HooksOutcome::Written {
            crate::debug::log_to_file(
                crate::debug::LogLevel::Warn,
                "hooks",
                &format!(
                    "Antigravity hooks not written for {} ({outcome:?}); this feature reports no hook status",
                    workdir.display()
                ),
            );
        }
        // AMF's own review and notification files still live under `.claude/`.
        ensure_claude_runtime_ignores_with_io(io, workdir);
        ensure_amf_skills_with_io(io, workdir, agent);
        return;
    }
    if matches!(agent, AgentKind::Pi) {
        // Pi reads no Claude settings, so it gets no hooks. AMF still writes
        // its own review feedback and notification files under `.claude/`
        // whatever the harness, and a Pi feature has always had them ignored.
        ensure_claude_runtime_ignores_with_io(io, workdir);
        ensure_amf_skills_with_io(io, workdir, agent);
        return;
    }
    if matches!(agent, AgentKind::Opencode) {
        ensure_opencode_plugins_with_io(io, workdir, mode);
        ensure_amf_skills_with_io(io, workdir, agent);
        return;
    }
    if matches!(agent, AgentKind::Codex) {
        ensure_codex_notify_hook_with_io(io, workdir);
        ensure_amf_skills_with_io(io, workdir, agent);
        return;
    }

    let claude_dir = workdir.join(".claude");
    let settings_path = claude_dir.join(CLAUDE_SETTINGS_LOCAL_JSON);
    let state_path = claude_dir.join(CLAUDE_STATE_JSON);

    let hooks_dir = crate::project::amf_claude_hooks_dir();
    let managed_commands = claude_managed_commands();
    repair_inherited_repo_claude_hooks_with_io(io, workdir, repo, is_worktree, &managed_commands);
    let notify_path = hooks_dir.join("notify.sh");
    let clear_path = hooks_dir.join("clear-notify.sh");
    let save_prompt_path = hooks_dir.join("save-prompt.sh");
    let thinking_start_path = hooks_dir.join("thinking-start.sh");
    let thinking_stop_path = hooks_dir.join("thinking-stop.sh");
    let tool_start_path = hooks_dir.join("tool-start.sh");
    let tool_stop_path = hooks_dir.join("tool-stop.sh");
    let attention_path = hooks_dir.join("attention.sh");

    let wants_diff_review = matches!(mode, VibeMode::Vibeless);
    let diff_review_cmd = if wants_diff_review {
        resolve_diff_review_command(workdir, repo)
    } else {
        None
    };

    let mut settings = read_json_object_with_io(io, &settings_path);
    remove_amf_claude_hooks(&mut settings, &managed_commands);

    // Stop: clear active thinking + write stop notification. The turn ending
    // is what "completed, awaiting review" means for Claude.
    push_claude_hook_entry(
        &mut settings,
        "Stop",
        serde_json::json!({
            "matcher": "",
            "hooks": [
                claude_exec_hook(&thinking_stop_path),
                claude_exec_hook(&notify_path),
                claude_exec_hook_with_args(&attention_path, &["completed"])
            ]
        }),
    );

    // Notification: Claude raises this for anything it wants to tell the user,
    // only some of which blocks the turn — a permission prompt does, while an
    // idle nudge, an auth success, or a completed elicitation does not. The
    // matcher cannot separate them, so `attention.sh notification` classifies
    // the payload and reports a question only for the blocking ones; the rest
    // report nothing rather than upgrading a standing completion.
    // Attention-only: this deliberately does not run notify.sh, so wiring a
    // previously-unused Claude event cannot change the pending-input flow.
    push_claude_hook_entry(
        &mut settings,
        "Notification",
        serde_json::json!({
            "matcher": "",
            "hooks": [
                claude_exec_hook_with_args(&attention_path, &["notification"])
            ]
        }),
    );

    // PreToolUse: set thinking + tool-running + clear notification,
    // plus diff-review for vibeless mode.
    let mut pre_tool_hooks: Vec<serde_json::Value> = vec![
        claude_exec_hook(&thinking_start_path),
        claude_exec_hook(&tool_start_path),
        claude_exec_hook(&clear_path),
    ];
    if wants_diff_review && let Some(ref dr_cmd) = diff_review_cmd {
        pre_tool_hooks.push(serde_json::json!({
            "type": "command",
            "command": dr_cmd,
            "args": [workdir.to_string_lossy()],
            "timeout": 600
        }));
    }
    push_claude_hook_entry(
        &mut settings,
        "PreToolUse",
        serde_json::json!({
            "matcher": if wants_diff_review && diff_review_cmd.is_some() {
                "Edit|Write"
            } else {
                ""
            },
            "hooks": pre_tool_hooks
        }),
    );

    push_claude_hook_entry(
        &mut settings,
        "PostToolUse",
        serde_json::json!({
            "matcher": "",
            "hooks": [
                claude_exec_hook(&tool_stop_path)
            ]
        }),
    );

    // UserPromptSubmit: set thinking + persist latest prompt.
    push_claude_hook_entry(
        &mut settings,
        "UserPromptSubmit",
        serde_json::json!({
            "matcher": "",
            "hooks": [
                claude_exec_hook(&thinking_start_path),
                claude_exec_hook(&save_prompt_path)
            ]
        }),
    );

    update_claude_permissions_with_io(io, &mut settings, &state_path, wants_diff_review);

    let _ = io.create_dir_all(&claude_dir);
    write_json_object_with_io(io, &settings_path, &settings);
    cleanup_claude_settings_file_with_io(io, &claude_dir.join(CLAUDE_SETTINGS_JSON), None);

    ensure_claude_runtime_ignores_with_io(io, workdir);
    ensure_amf_skills_with_io(io, workdir, agent);
}

/// Gitignore, within `.claude/`, the files AMF itself writes there.
fn ensure_claude_runtime_ignores_with_io(io: &mut SetupIo, workdir: &Path) {
    let claude_dir = workdir.join(".claude");
    let _ = io.create_dir_all(&claude_dir);
    let claude_gitignore = claude_dir.join(".gitignore");
    ensure_gitignore_entry_with_io(io, &claude_gitignore, "notifications/");
    ensure_gitignore_entry_with_io(io, &claude_gitignore, "review-notes.md");
    ensure_gitignore_entry_with_io(io, &claude_gitignore, "review-notes-archive.md");
    ensure_gitignore_entry_with_io(io, &claude_gitignore, "final-review-feedback.md");
    ensure_gitignore_entry_with_io(io, &claude_gitignore, "final-review-feedback-archive.md");
    ensure_gitignore_entry_with_io(io, &claude_gitignore, "latest-prompt.txt");
    ensure_gitignore_entry_with_io(io, &claude_gitignore, "skills/amf-*/");
}

const PLAN_BEGIN: &str = "<!-- AMF:plan-instructions:begin -->";
const PLAN_END: &str = "<!-- AMF:plan-instructions:end -->";
const PLAN_IGNORE_BEGIN: &str = "# AMF:plan-instructions:begin";
const PLAN_IGNORE_END: &str = "# AMF:plan-instructions:end";
const REVIEW_BEGIN: &str = "<!-- AMF:review-instructions:begin -->";
const REVIEW_END: &str = "<!-- AMF:review-instructions:end -->";
const DESIGN_REVIEW_BEGIN: &str = "<!-- AMF:design-review:begin -->";
const DESIGN_REVIEW_END: &str = "<!-- AMF:design-review:end -->";

/// Design Review's always-on instruction (`docs/backlog/design-review-plan.md`
/// §1). Paid for on every turn, so it is capped at
/// [`DESIGN_REVIEW_BLOCK_MAX_BYTES`] by test; flag detail lives in
/// `amf decision add --help` instead.
pub(crate) const DESIGN_REVIEW_BLOCK: &str = concat!(
    "<!-- AMF:design-review:begin -->\n\n",
    "## Design Review\n\n",
    "A reviewer will ask you to explain this work. When you make a choice a\n",
    "teammate would question (architecture, data model, dependency, trade-off,\n",
    "deviation from the plan, known risk), record it once, right then:\n\n",
    "  amf decision add --kind <kind> --title \"<what>\" --why \"<why>\"\n",
    "    [--rejected \"<option>: <reason>\"] [--ask \"<question for reviewer>\"]\n\n",
    "Do not record routine edits. Do not read or write any review file.\n\n",
    "<!-- AMF:design-review:end -->\n",
);
#[cfg(test)]
pub(crate) const DESIGN_REVIEW_BLOCK_MAX_BYTES: usize = 640;

/// Every marker-delimited block AMF writes into a checkout. Add a new one here
/// when adding a managed block, or review questions will treat a checkout AMF
/// itself touched as having local changes.
const MANAGED_BLOCKS: [(&str, &str); 4] = [
    (PLAN_BEGIN, PLAN_END),
    (PLAN_IGNORE_BEGIN, PLAN_IGNORE_END),
    (REVIEW_BEGIN, REVIEW_END),
    (DESIGN_REVIEW_BEGIN, DESIGN_REVIEW_END),
];

/// `s` without any AMF-managed block — what the file would be had AMF never
/// touched it (up to trailing whitespace, which AMF normalises on write).
pub fn strip_amf_managed_blocks(s: &str) -> String {
    MANAGED_BLOCKS
        .iter()
        .fold(s.to_string(), |acc, (begin, end)| {
            strip_between_markers(&acc, begin, end)
        })
}

pub fn ensure_plan_mode_instructions(workdir: &Path, agent: &AgentKind, enabled: bool) {
    ensure_plan_mode_instructions_with_io(&mut SetupIo::default(), workdir, agent, enabled)
}

fn ensure_plan_mode_instructions_with_io(
    io: &mut SetupIo,
    workdir: &Path,
    agent: &AgentKind,
    enabled: bool,
) {
    const BEGIN: &str = PLAN_BEGIN;
    const END: &str = PLAN_END;
    const BLOCK: &str = concat!(
        "<!-- AMF:plan-instructions:begin -->\n\n",
        "## Plan Mode\n\n",
        "This feature has a user-authored plan at `AMF_PLAN.md`.\n\n",
        "Before doing implementation work, read the plan. Treat its decisions ",
        "as settled unless the user says otherwise, and keep its task ",
        "checkboxes and notes current as work progresses.\n\n",
        "<!-- AMF:plan-instructions:end -->\n",
    );
    const AGENTS_IGNORE_BEGIN: &str = PLAN_IGNORE_BEGIN;
    const AGENTS_IGNORE_END: &str = PLAN_IGNORE_END;

    let uses_claude_local = matches!(agent, AgentKind::Claude);
    let md_path = workdir.join(if uses_claude_local {
        "CLAUDE.local.md"
    } else {
        "AGENTS.md"
    });
    let instruction_file_existed = md_path.exists();
    let current = io.read_to_string(&md_path).unwrap_or_default();
    if !io.can_write() {
        return;
    }
    let has_block = current.contains(BEGIN);
    let gitignore_path = workdir.join(".gitignore");

    if uses_claude_local && enabled {
        ensure_gitignore_entry_with_io(io, &gitignore_path, "CLAUDE.local.md");
    } else if enabled && !instruction_file_existed {
        let ignore = io.read_to_string(&gitignore_path).unwrap_or_default();
        if !ignore.lines().any(|line| line == "AGENTS.md") {
            let managed_ignore = format!("{AGENTS_IGNORE_BEGIN}\nAGENTS.md\n{AGENTS_IGNORE_END}\n");
            let content = if ignore.is_empty() {
                managed_ignore
            } else {
                format!("{}\n{}", ignore.trim_end(), managed_ignore)
            };
            let _ = io.write(&gitignore_path, content);
        }
    }

    if enabled {
        // Replace older AMF-managed content as well as injecting a missing
        // block, so upgrades can migrate plan paths and future guidance
        // without leaving restarted agents pointed at stale instructions.
        let unmanaged = if has_block {
            strip_between_markers(&current, BEGIN, END)
        } else {
            current.clone()
        };
        let content = if unmanaged.trim().is_empty() {
            BLOCK.to_string()
        } else {
            format!("{}\n{}", unmanaged.trim_end(), BLOCK)
        };
        if content != current {
            let _ = io.write(&md_path, content);
        }
    } else {
        if has_block {
            let stripped = strip_between_markers(&current, BEGIN, END);
            if stripped.trim().is_empty() {
                let _ = io.remove_file(&md_path);
            } else {
                let _ = io.write(&md_path, format!("{}\n", stripped.trim_end()));
            }
        }

        if !uses_claude_local
            && let Ok(ignore) = io.read_to_string(&gitignore_path)
            && ignore.contains(AGENTS_IGNORE_BEGIN)
        {
            let stripped = strip_between_markers(&ignore, AGENTS_IGNORE_BEGIN, AGENTS_IGNORE_END);
            if stripped.trim().is_empty() {
                let _ = io.remove_file(&gitignore_path);
            } else {
                let _ = io.write(&gitignore_path, format!("{}\n", stripped.trim_end()));
            }
        }
    }
}

pub fn strip_between_markers(s: &str, begin: &str, end: &str) -> String {
    if let (Some(bi), Some(ei)) = (s.find(begin), s.find(end)) {
        let end_pos = ei + end.len();
        // eat trailing newline after end marker
        let end_pos = if s.as_bytes().get(end_pos) == Some(&b'\n') {
            end_pos + 1
        } else {
            end_pos
        };
        // eat leading blank line before begin marker
        let begin_pos = if s[..bi].ends_with("\n\n") {
            bi - 1
        } else {
            bi
        };
        format!("{}{}", &s[..begin_pos], &s[end_pos..])
    } else {
        s.to_string()
    }
}

pub fn ensure_review_claude_md(workdir: &Path, enabled: bool) {
    ensure_review_claude_md_with_io(&mut SetupIo::default(), workdir, enabled)
}

fn ensure_review_claude_md_with_io(io: &mut SetupIo, workdir: &Path, enabled: bool) {
    const BEGIN: &str = REVIEW_BEGIN;
    const END: &str = REVIEW_END;
    const BLOCK: &str = concat!(
        "<!-- AMF:review-instructions:begin -->\n\n",
        "## Review Mode\n\n",
        "You are in **REVIEW MODE**. After each logical batch of related ",
        "changes (not after every Edit/Write), append one section per file ",
        "touched in that batch to `.claude/review-notes.md`: 1-2 sentences ",
        "on what changed and why.\n\n",
        "**Do not read `.claude/review-notes.md` or its archive first — ",
        "just append.** After every turn AMF keeps only your most recent ",
        "note per file and moves the rest to ",
        "`.claude/review-notes-archive.md`, so a later note supersedes an ",
        "earlier one. Use your memory of this session to avoid re-noting an ",
        "unchanged file; if you do re-note one, write the full current ",
        "explanation.\n\n",
        "Use this exact format per file:\n\n",
        "```\n",
        "## <relative-file-path> — <brief title>\n\n",
        "<1-2 sentence explanation>\n\n",
        "---\n",
        "```\n\n",
        "<!-- AMF:review-instructions:end -->\n",
    );

    // CLAUDE.local.md is Claude Code's designated gitignored variant of
    // CLAUDE.md — it is read automatically but never committed.
    let md_path = workdir.join("CLAUDE.local.md");
    let current = io.read_to_string(&md_path).unwrap_or_default();
    if !io.can_write() {
        return;
    }
    let has_block = current.contains(BEGIN);

    // Ensure CLAUDE.local.md is gitignored at the workdir root.
    let gitignore_path = workdir.join(".gitignore");
    ensure_gitignore_entry_with_io(io, &gitignore_path, "CLAUDE.local.md");

    if enabled {
        let claude_dir = workdir.join(".claude");
        let _ = io.create_dir_all(&claude_dir);
        let claude_gitignore = claude_dir.join(".gitignore");
        ensure_gitignore_entry_with_io(io, &claude_gitignore, "review-notes.md");
        ensure_gitignore_entry_with_io(io, &claude_gitignore, "review-notes-archive.md");
        // Capping old notes is housekeeping, so it stays best-effort even
        // under checked I/O: a running feature is already stopped by the time
        // a harness change gets here, and this must not abort the restart.
        if let Err(err) = super::review::archive_review_notes(workdir) {
            crate::debug::log_to_file(
                crate::debug::LogLevel::Warn,
                "review",
                &format!("failed to cap review notes during setup: {err}"),
            );
        }

        // Replace an older AMF-managed block as well as injecting a missing
        // one, so existing Review Mode features receive current retention
        // guidance after an AMF upgrade.
        let unmanaged = if has_block {
            strip_between_markers(&current, BEGIN, END)
        } else {
            current.clone()
        };
        let content = if unmanaged.trim().is_empty() {
            BLOCK.to_string()
        } else {
            format!("{}\n{}", unmanaged.trim_end(), BLOCK)
        };
        if content != current {
            let _ = io.write(&md_path, content);
        }
    } else if has_block {
        let stripped = strip_between_markers(&current, BEGIN, END);
        if stripped.trim().is_empty() {
            let _ = io.remove_file(&md_path);
        } else {
            let _ = io.write(&md_path, format!("{}\n", stripped.trim_end()));
        }
    }
}

/// Write or strip Design Review's instruction block in `CLAUDE.local.md`.
///
/// Writes only when `enabled` and `agent` is Claude (the mode is Claude-only
/// for now; callers pass `enabled` already gated by
/// `design_review_supported`). For any other harness it writes nothing, and
/// whenever it does not write it strips a block left from earlier, so turning
/// the mode off or leaving Claude removes the always-on text.
pub fn ensure_design_review_instructions(workdir: &Path, agent: &AgentKind, enabled: bool) {
    ensure_design_review_instructions_with_io(&mut SetupIo::default(), workdir, agent, enabled)
}

fn ensure_design_review_instructions_with_io(
    io: &mut SetupIo,
    workdir: &Path,
    agent: &AgentKind,
    enabled: bool,
) {
    const BEGIN: &str = DESIGN_REVIEW_BEGIN;
    const END: &str = DESIGN_REVIEW_END;
    let write = enabled && matches!(agent, AgentKind::Claude);
    let md_path = workdir.join("CLAUDE.local.md");
    let current = io.read_to_string(&md_path).unwrap_or_default();
    if !io.can_write() {
        return;
    }
    let has_block = current.contains(BEGIN);

    if write {
        ensure_gitignore_entry_with_io(io, &workdir.join(".gitignore"), "CLAUDE.local.md");
        let unmanaged = if has_block {
            strip_between_markers(&current, BEGIN, END)
        } else {
            current.clone()
        };
        let content = if unmanaged.trim().is_empty() {
            DESIGN_REVIEW_BLOCK.to_string()
        } else {
            format!("{}\n{}", unmanaged.trim_end(), DESIGN_REVIEW_BLOCK)
        };
        if content != current {
            let _ = io.write(&md_path, content);
        }
    } else if has_block {
        let stripped = strip_between_markers(&current, BEGIN, END);
        if stripped.trim().is_empty() {
            let _ = io.remove_file(&md_path);
        } else {
            let _ = io.write(&md_path, format!("{}\n", stripped.trim_end()));
        }
    }
}

/// Write or strip both review instruction blocks for a feature: Review Mode's
/// notes block (only when Design Review is off, since a feature uses one or
/// the other) and Design Review's block (only when the mode is supported for
/// the feature's harness and project). An active Design Review feature also
/// binds the checkout's outbox to itself before its agent starts
/// ([`crate::design_review::outbox::bind`]).
pub fn ensure_feature_review_instructions(workdir: &Path, feature: &Feature, containerized: bool) {
    ensure_review_claude_md(workdir, feature.review_notes_enabled());
    let design_review = feature.design_review
        && crate::design_review::design_review_supported(&feature.agent, containerized);
    ensure_design_review_instructions(workdir, &feature.agent, design_review);
    if design_review {
        // Best-effort: on failure the owner is unchanged and ingest skips the
        // outbox rather than misattributing it.
        let _ = crate::design_review::outbox::bind(workdir, &feature.id);
    }
}

/// Read every user-authored input before stopping a feature. The checked writer
/// reads again when applying changes, so a later read failure cannot overwrite
/// the document with a default value.
pub(super) fn preflight_harness_change_setup(
    workdir: &Path,
    repo: &Path,
    old_agents: &[AgentKind],
    next: &AgentKind,
) -> anyhow::Result<()> {
    let mut io = SetupIo::checked();
    // Every replacement checks the repository legacy plugin settings. Only
    // Claude conversions read its other settings, and only Codex reads TOML.
    io.json(&repo.join(".claude").join(CLAUDE_SETTINGS_LOCAL_JSON));
    if old_agents.contains(&AgentKind::Claude) || matches!(next, AgentKind::Claude) {
        for base in [workdir, repo] {
            for name in [
                CLAUDE_SETTINGS_LOCAL_JSON,
                CLAUDE_SETTINGS_JSON,
                CLAUDE_STATE_JSON,
            ] {
                io.json(&base.join(".claude").join(name));
            }
        }
    }
    if old_agents.contains(&AgentKind::Codex) || matches!(next, AgentKind::Codex) {
        io.toml(&workdir.join(".codex/config.toml"));
    }
    for name in [
        "CLAUDE.local.md",
        "AGENTS.md",
        ".gitignore",
        ".claude/.gitignore",
    ] {
        let _ = io.read_to_string(workdir.join(name));
    }
    io.finish()?;
    if matches!(next, AgentKind::Codex) {
        crate::codex_config::preflight_user_config_notify_hook()?;
    }
    Ok(())
}

pub(crate) fn change_harness_setup(
    feature: &Feature,
    repo: &Path,
    containerized: bool,
    old_agents: &[AgentKind],
    next: &AgentKind,
) -> anyhow::Result<()> {
    // Also protect a stopped feature and races between preflight and stop.
    preflight_harness_change_setup(&feature.workdir, repo, old_agents, next)?;
    let mut io = SetupIo::checked();
    for old in old_agents {
        cleanup_agent_injected_files_with_io(&mut io, &feature.workdir, old);
        ensure_plan_mode_instructions_with_io(&mut io, &feature.workdir, old, false);
    }
    ensure_notification_hooks_with_io(&mut io, &feature.workdir, repo, &feature.mode, next, true);
    ensure_review_claude_md_with_io(&mut io, &feature.workdir, feature.review_notes_enabled());
    ensure_design_review_instructions_with_io(
        &mut io,
        &feature.workdir,
        next,
        feature.design_review && crate::design_review::design_review_supported(next, containerized),
    );
    ensure_plan_mode_instructions_with_io(&mut io, &feature.workdir, next, feature.plan_mode);
    io.finish()
}

#[cfg(test)]
mod atomic_write_tests {
    use super::*;
    use tempfile::TempDir;

    /// The staged temp file must not be left behind after a successful write —
    /// a lingering `.name.tmp.<pid>` would clutter the config dir.
    fn temp_files_in(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.contains(".tmp."))
            .collect()
    }

    #[test]
    fn write_atomic_writes_content_and_leaves_no_temp() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hook.sh");

        write_atomic(&path, "echo hi\n", None).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "echo hi\n");
        assert!(
            temp_files_in(dir.path()).is_empty(),
            "no staging temp file should remain"
        );
    }

    #[test]
    fn write_atomic_parallel_writers_own_their_staging_files() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hook.sh");
        std::thread::scope(|scope| {
            for index in 0..16 {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..20 {
                        write_atomic(path, &format!("writer-{index}\n"), Some(0o755)).unwrap();
                    }
                });
            }
        });
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with("writer-") && content.lines().count() == 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        assert!(temp_files_in(dir.path()).is_empty());
    }

    #[test]
    fn write_atomic_replaces_existing_content() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hook.sh");
        std::fs::write(&path, "old\n").unwrap();

        write_atomic(&path, "new\n", None).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_sets_executable_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hook.sh");

        write_atomic(&path, "#!/bin/sh\n", Some(0o755)).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn write_executable_if_changed_skips_when_unchanged() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hook.sh");
        write_executable_if_changed(&path, "same\n");
        let first = std::fs::metadata(&path).unwrap().modified().unwrap();

        // A second call with identical content must not rewrite the file.
        std::thread::sleep(std::time::Duration::from_millis(10));
        write_executable_if_changed(&path, "same\n");
        let second = std::fs::metadata(&path).unwrap().modified().unwrap();

        assert_eq!(first, second, "unchanged content should not be rewritten");
    }
}
