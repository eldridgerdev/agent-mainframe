//! AMF's lifecycle hooks for Antigravity CLI (`agy`).
//!
//! agy reads hooks only from `<workspace>/.agents/hooks.json` (or the global
//! `~/.gemini/config/hooks.json`, which AMF never writes). Its top-level keys
//! are *hook names*, each holding events; AMF owns exactly one name,
//! [`AMF_HOOK_NAME`], and leaves every other key alone. Behaviour measured
//! against agy 1.5.27 is in
//! `docs/backlog/gemini-antigravity-integration-plan.md`.
//!
//! Measured rules this file depends on:
//! - A tool matcher must match the **whole** tool name (`read` does not match
//!   `read_file`), and RE2 has no lookahead, so "every tool but the `ask_*`
//!   ones" is spelled out as [`NON_QUESTION_TOOLS`].
//! - A `PreToolUse` hook that prints `{}` **denies** the tool. The AMF scripts
//!   print nothing, which lets it run.
//! - Hooks inherit the launch environment (`AMF_ACTIVE`, `AMF_BIN`,
//!   `AMF_SESSION`), so the shared scripts work unchanged; `hook_payload`
//!   maps agy's camelCase fields onto the names they read.

use std::path::Path;
use std::process::{Command, Stdio};

use super::SetupIo;
use crate::project::VibeMode;

/// The hook name AMF owns inside `.agents/hooks.json`.
pub(super) const AMF_HOOK_NAME: &str = "amf";

/// The workspace hook file, relative to the workdir.
pub(super) const HOOKS_FILE: &str = ".agents/hooks.json";

/// Every tool name that does not start with `ask_`. The `ask_*` tools
/// (`ask_question`, `ask_permission`, `ask_custom_permission`) block on the
/// user, so they report a question instead of "busy"; keeping the two
/// matchers disjoint means no ordering between hook groups can let a `clear`
/// wipe the question.
const NON_QUESTION_TOOLS: &str = "^([^a].*|a([^s].*)?|as([^k].*)?|ask([^_].*)?)$";
const QUESTION_TOOLS: &str = "ask_.*";

/// A hook handler running `script` with `args`. agy hooks take a single
/// command string (no `args` array), so arguments are shell-quoted into it.
fn command(script: &Path, args: &[&str]) -> serde_json::Value {
    let mut line = crate::tmux::TmuxManager::shell_quote(&script.to_string_lossy());
    for arg in args {
        line.push(' ');
        line.push_str(&crate::tmux::TmuxManager::shell_quote(arg));
    }
    serde_json::json!({ "type": "command", "command": line })
}

/// The `"amf"` hook: events mapped onto the scripts Claude's hooks use.
fn amf_hook(hooks_dir: &Path, workdir: &Path, vibeless: bool) -> serde_json::Value {
    let script = |name: &str| hooks_dir.join(name);
    let mut hook = serde_json::json!({
        // Every model call. `hook_payload` sets `prompt` only on a turn's
        // first call (`invocationNum` 0), so save-prompt reports once a turn.
        "PreInvocation": [
            command(&script("thinking-start.sh"), &[]),
            command(&script("save-prompt.sh"), &[]),
        ],
        "PreToolUse": [
            {
                "matcher": NON_QUESTION_TOOLS,
                "hooks": [
                    command(&script("thinking-start.sh"), &[]),
                    command(&script("tool-start.sh"), &[]),
                    command(&script("clear-notify.sh"), &[]),
                ]
            },
            {
                "matcher": QUESTION_TOOLS,
                "hooks": [
                    command(&script("thinking-stop.sh"), &[]),
                    command(&script("attention.sh"), &["question"]),
                ]
            }
        ],
        "PostToolUse": [
            {
                "matcher": "*",
                "hooks": [command(&script("tool-stop.sh"), &[])]
            }
        ],
        // hook_payload forwards Stop only when `fullyIdle` is true.
        "Stop": [
            command(&script("thinking-stop.sh"), &[]),
            command(&script("notify.sh"), &[]),
            command(&script("attention.sh"), &["completed"]),
        ],
    });
    if vibeless {
        let mut gate = command(
            &script("custom-diff-review.sh"),
            &["--antigravity", &workdir.to_string_lossy()],
        );
        gate["timeout"] = serde_json::json!(600);
        hook["PreToolUse"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "matcher": "write_file|edit_file",
                "hooks": [gate],
            }));
    }
    hook
}

/// Recognize existing AMF installs in either mode. An edited entry is
/// treated as user-owned, even if it still contains some AMF handlers.
fn is_amf_hook(value: &serde_json::Value, hooks_dir: &Path, workdir: &Path) -> bool {
    [false, true]
        .into_iter()
        .any(|vibeless| *value == amf_hook(hooks_dir, workdir, vibeless))
}

/// Whether `relative` is tracked in `workdir`'s repository. AMF never edits
/// a committed hook file: its key would show up in the team's diff.
fn is_tracked(workdir: &Path, relative: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["ls-files", "--error-unmatch", "--", relative])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// What [`ensure_hooks_with_io`] did, for logging and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HooksOutcome {
    Written,
    /// The project commits its own `.agents/hooks.json`; AMF left it alone,
    /// so this feature reports no hook status.
    SkippedTracked,
    /// The existing file is not a JSON object; AMF will not overwrite it.
    SkippedUnreadable,
    SkippedNameConflict,
    WriteFailed,
}

/// Write AMF's hook into `<workdir>/.agents/hooks.json`, preserving every
/// other hook in the file.
pub(super) fn ensure_hooks_with_io(
    io: &mut SetupIo,
    workdir: &Path,
    hooks_dir: &Path,
    mode: &VibeMode,
) -> HooksOutcome {
    let path = workdir.join(HOOKS_FILE);
    if is_tracked(workdir, HOOKS_FILE) {
        return HooksOutcome::SkippedTracked;
    }
    let existed = path.exists();
    let mut root = match io.read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(value @ serde_json::Value::Object(_)) => value,
            _ => return HooksOutcome::SkippedUnreadable,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(_) => return HooksOutcome::SkippedUnreadable,
    };
    if !io.can_write() {
        return HooksOutcome::SkippedUnreadable;
    }
    if root
        .get(AMF_HOOK_NAME)
        .is_some_and(|value| !is_amf_hook(value, hooks_dir, workdir))
    {
        return HooksOutcome::SkippedNameConflict;
    }
    root[AMF_HOOK_NAME] = amf_hook(hooks_dir, workdir, matches!(mode, VibeMode::Vibeless));
    if let Some(parent) = path.parent()
        && io.create_dir_all(parent).is_err()
    {
        return HooksOutcome::WriteFailed;
    }
    if io
        .write(
            &path,
            serde_json::to_string_pretty(&root).unwrap_or_default() + "\n",
        )
        .is_err()
    {
        return HooksOutcome::WriteFailed;
    }
    // Hide only a file AMF created. A user's own untracked hooks file stays
    // visible to `git status`, with AMF's key merged in.
    if !existed {
        let result = crate::worktree::WorktreeManager::exclude_locally_checked(
            workdir,
            HOOKS_FILE,
            &format!("**/{HOOKS_FILE}"),
        )
        .map_err(std::io::Error::other);
        let _ = io.result(workdir, result);
    }
    HooksOutcome::Written
}

/// Remove AMF's hook, and the file when nothing else is left in it.
pub(super) fn cleanup_hooks_with_io(io: &mut SetupIo, workdir: &Path, hooks_dir: &Path) {
    if is_tracked(workdir, HOOKS_FILE) {
        return;
    }
    let path = workdir.join(HOOKS_FILE);
    let Ok(text) = io.read_to_string(&path) else {
        return;
    };
    let Ok(serde_json::Value::Object(mut root)) = serde_json::from_str(&text) else {
        return;
    };
    if !root
        .get(AMF_HOOK_NAME)
        .is_some_and(|value| is_amf_hook(value, hooks_dir, workdir))
    {
        return;
    }
    root.remove(AMF_HOOK_NAME);
    if root.is_empty() {
        let _ = io.remove_file(&path);
    } else {
        let _ = io.write(
            &path,
            serde_json::to_string_pretty(&serde_json::Value::Object(root)).unwrap_or_default()
                + "\n",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// agy (Go, RE2) compares a matcher against the whole tool name; the
    /// `regex` crate shares RE2's syntax, so anchor it the same way.
    fn matches_whole(pattern: &str, name: &str) -> bool {
        regex::Regex::new(&format!("^(?:{pattern})$"))
            .unwrap()
            .is_match(name)
    }

    #[test]
    fn question_and_general_tool_matchers_are_disjoint_and_complete() {
        for name in [
            "read_file",
            "write_file",
            "edit_file",
            "run_command",
            "a",
            "as",
            "ask",
            "asking",
            "ask_question",
            "ask_permission",
            "ask_custom_permission",
            "browser_click_element",
        ] {
            let general = matches_whole(NON_QUESTION_TOOLS, name);
            let question = matches_whole(QUESTION_TOOLS, name);
            assert!(general != question, "{name}: exactly one group must match");
            assert_eq!(question, name.starts_with("ask_"), "{name}");
        }
    }

    #[test]
    fn complement_regex_is_the_measured_one() {
        // This exact pattern was run against agy 1.5.27: it matched
        // `read_file` and did not fire for `ask_question`. Changing it needs
        // a new measurement, not just a unit test.
        assert_eq!(
            NON_QUESTION_TOOLS,
            "^([^a].*|a([^s].*)?|as([^k].*)?|ask([^_].*)?)$"
        );
        assert_eq!(QUESTION_TOOLS, "ask_.*");
    }

    #[test]
    fn gate_returns_explicit_verdicts_even_when_inactive_or_input_is_invalid() {
        let scratch = tempfile::tempdir().unwrap();
        for (active, expected) in [("0", "allow"), ("1", "deny")] {
            let output = Command::new("bash")
                .args([
                    "-c",
                    super::super::CUSTOM_DIFF_REVIEW_SH,
                    "gate",
                    "--antigravity",
                ])
                .current_dir(scratch.path())
                .env("AMF_ACTIVE", active)
                .env("AMF_BIN", "/bin/false")
                .env("AMF_SESSION", "amf-test")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
                serde_json::json!({"decision": expected}),
            );
        }
    }

    #[test]
    fn user_hook_with_amf_name_survives_setup_and_cleanup() {
        let workspace = tempfile::tempdir().unwrap();
        let hooks_dir = Path::new("/opt/amf hooks");
        let path = workspace.path().join(HOOKS_FILE);
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        let content = r#"{"amf":{"Stop":[{"type":"command","command":"./my-hook.sh"}]}}"#;
        std::fs::write(&path, content).unwrap();
        let mut io = SetupIo::default();

        assert_eq!(
            ensure_hooks_with_io(&mut io, workspace.path(), hooks_dir, &VibeMode::Vibeless),
            HooksOutcome::SkippedNameConflict,
        );
        cleanup_hooks_with_io(&mut io, workspace.path(), hooks_dir);
        assert_eq!(std::fs::read_to_string(path).unwrap(), content);
    }

    #[test]
    fn failed_write_is_reported_with_default_setup_io() {
        let workspace = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            workspace.path().join("missing"),
            workspace.path().join(".agents"),
        )
        .unwrap();

        assert_eq!(
            ensure_hooks_with_io(
                &mut SetupIo::default(),
                workspace.path(),
                Path::new("/opt/amf hooks"),
                &VibeMode::Vibe,
            ),
            HooksOutcome::WriteFailed,
        );
    }

    #[test]
    fn hook_commands_quote_script_paths_and_arguments() {
        let hook = amf_hook(Path::new("/opt/amf hooks"), Path::new("/repo"), false);
        let stop = hook["Stop"].as_array().unwrap();
        assert_eq!(
            stop[2]["command"],
            "'/opt/amf hooks/attention.sh' 'completed'"
        );
        assert!(stop.iter().all(|h| h.get("args").is_none()));
    }
}
