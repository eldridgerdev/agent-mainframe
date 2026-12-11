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
fn amf_hook(hooks_dir: &Path, workdir: &Path, diff_review: Option<&str>) -> serde_json::Value {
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
        // Once per turn, `fullyIdle: true`: the turn ended, awaiting review.
        "Stop": [
            command(&script("thinking-stop.sh"), &[]),
            command(&script("notify.sh"), &[]),
            command(&script("attention.sh"), &["completed"]),
        ],
    });
    if let Some(script) = diff_review {
        let mut gate = command(
            Path::new(script),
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
    // Use the staged AMF script, which supports agy's verdict protocol.
    let diff_review = hooks_dir.join("custom-diff-review.sh");
    root[AMF_HOOK_NAME] = amf_hook(
        hooks_dir,
        workdir,
        matches!(mode, VibeMode::Vibeless)
            .then(|| diff_review.to_string_lossy())
            .as_deref(),
    );
    if let Some(parent) = path.parent() {
        let _ = io.create_dir_all(parent);
    }
    let _ = io.write(
        &path,
        serde_json::to_string_pretty(&root).unwrap_or_default() + "\n",
    );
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
pub(super) fn cleanup_hooks_with_io(io: &mut SetupIo, workdir: &Path) {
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
    if root.remove(AMF_HOOK_NAME).is_none() {
        return;
    }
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
    fn hook_commands_quote_script_paths_and_arguments() {
        let hook = amf_hook(Path::new("/opt/amf hooks"), Path::new("/repo"), None);
        let stop = hook["Stop"].as_array().unwrap();
        assert_eq!(
            stop[2]["command"],
            "'/opt/amf hooks/attention.sh' 'completed'"
        );
        assert!(stop.iter().all(|h| h.get("args").is_none()));
    }
}
