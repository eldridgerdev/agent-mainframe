//! Google's Antigravity CLI (`agy`), the harness that serves the Gemini
//! models. Behaviour measured against `agy` 1.5.27 is recorded in
//! `docs/backlog/gemini-antigravity-integration-plan.md`.

use anyhow::{Context, Result};
use std::path::Path;
use std::process::Command;

use crate::project::VibeMode;

/// The Antigravity CLI binary name.
pub(crate) const BINARY: &str = "agy";

pub struct AntigravityLauncher;

impl AntigravityLauncher {
    /// Check that the `agy` CLI is on PATH and runs.
    pub fn check_available() -> Result<()> {
        let output = Command::new(BINARY)
            .arg("--version")
            .output()
            .context("agy CLI not found - is Antigravity CLI installed?")?;

        if !output.status.success() {
            return Err(crate::headless::version_check_error(
                "Antigravity",
                BINARY,
                &output,
            ));
        }
        Ok(())
    }
}

/// Arguments for an interactive `agy` launch in `workdir`.
///
/// Everything AMF configures goes through `--settings`, which applies to this
/// session only and is never written to agy's global `settings.json`:
///
/// - `trustedWorkspaces` skips the interactive "Do you trust the contents of
///   this project?" prompt that `agy` shows in every new directory, so a new
///   worktree starts straight into the agent.
/// - Vibeless sets `agentMode` to `""`, agy's ask-before-acting mode. agy's
///   default is `auto`, which runs edits and "safe" commands unprompted, and
///   `--mode` offers no value for the ask-first mode.
pub(crate) fn launch_args(workdir: &Path, mode: &VibeMode) -> Vec<String> {
    let mut settings = serde_json::Map::new();
    settings.insert(
        "trustedWorkspaces".to_string(),
        serde_json::json!([workdir.to_string_lossy()]),
    );
    if matches!(mode, VibeMode::Vibeless) {
        settings.insert("agentMode".to_string(), serde_json::json!(""));
    }
    let mut args = vec![
        "--settings".to_string(),
        serde_json::Value::Object(settings).to_string(),
    ];
    match mode {
        VibeMode::Vibeless => {}
        VibeMode::Vibe => args.extend(["--mode".to_string(), "accept-edits".to_string()]),
        VibeMode::SuperVibe => args.push("--dangerously-skip-permissions".to_string()),
    }
    args
}

/// The effort levels `agy --effort` accepts, which `agy models` also appends
/// to model slugs (`gemini-4-hydrogen-low`).
const EFFORT_SUFFIXES: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];

/// Whether `model` is an effort-suffixed slug such as `gemini-4-neon-high`.
/// AMF launches the base slug and passes the level with `--effort`, since
/// `agy` rejects a suffixed slug combined with `--effort`.
pub(crate) fn has_effort_suffix(model: &str) -> bool {
    model
        .rsplit_once('-')
        .is_some_and(|(_, last)| EFFORT_SUFFIXES.contains(&last))
}

/// Arguments that resume conversation `id`.
pub(crate) fn resume_args(id: &str) -> [String; 2] {
    ["--conversation".to_string(), id.to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_of(args: &[String]) -> serde_json::Value {
        let at = args.iter().position(|a| a == "--settings").unwrap();
        serde_json::from_str(&args[at + 1]).unwrap()
    }

    #[test]
    fn every_mode_trusts_the_workdir() {
        for mode in [VibeMode::Vibeless, VibeMode::Vibe, VibeMode::SuperVibe] {
            let args = launch_args(Path::new("/repo/.worktrees/feat"), &mode);
            assert_eq!(
                settings_of(&args)["trustedWorkspaces"],
                serde_json::json!(["/repo/.worktrees/feat"])
            );
        }
    }

    #[test]
    fn vibeless_selects_the_ask_first_agent_mode() {
        let args = launch_args(Path::new("/w"), &VibeMode::Vibeless);
        assert_eq!(settings_of(&args)["agentMode"], serde_json::json!(""));
        assert_eq!(args.len(), 2, "no mode flag: {args:?}");
    }

    #[test]
    fn vibe_accepts_edits_and_keeps_agys_mode_setting() {
        let args = launch_args(Path::new("/w"), &VibeMode::Vibe);
        assert!(settings_of(&args).get("agentMode").is_none());
        assert!(args.ends_with(&["--mode".to_string(), "accept-edits".to_string()]));
    }

    #[test]
    fn supervibe_skips_permissions() {
        let args = launch_args(Path::new("/w"), &VibeMode::SuperVibe);
        assert!(settings_of(&args).get("agentMode").is_none());
        assert_eq!(args.last().unwrap(), "--dangerously-skip-permissions");
    }

    #[test]
    fn workdir_with_quotes_stays_valid_json() {
        let args = launch_args(Path::new("/tmp/a \"b\" 'c'"), &VibeMode::Vibeless);
        assert_eq!(
            settings_of(&args)["trustedWorkspaces"][0],
            "/tmp/a \"b\" 'c'"
        );
    }

    #[test]
    fn effort_suffix_is_recognised_only_as_the_last_segment() {
        assert!(has_effort_suffix("gemini-4-neon-high"));
        assert!(has_effort_suffix("gemini-4-hydrogen-xhigh"));
        assert!(!has_effort_suffix("gemini-4-neon"));
        assert!(!has_effort_suffix("gemini-pro-orchestrator-neon"));
        assert!(!has_effort_suffix("highlander"));
    }

    #[test]
    fn resume_uses_conversation_flag() {
        assert_eq!(resume_args("abc"), ["--conversation", "abc"]);
    }
}
