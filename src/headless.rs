use anyhow::{Context, Result};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};

use crate::project::AgentKind;
use crate::resources::limits::HeadlessLease;
use serde::{Deserialize, Serialize};

#[path = "headless/invocation.rs"]
mod invocation;
#[cfg(test)]
use invocation::supports_model_flag;
pub use invocation::{ModelSel, ReasoningLevel, reasoning_args};
use invocation::{assemble_args, assemble_args_with};

#[path = "headless/prompt_limits.rs"]
mod prompt_limits;
#[allow(unused_imports)]
pub use prompt_limits::{
    PROMPT_ESTIMATE_BYTES_PER_TOKEN, PromptTooLong, as_prompt_too_long,
    default_prompt_budget_tokens, estimate_prompt_tokens, is_prompt_too_long_message,
    prompt_too_long_error, will_overflow, will_overflow_with_budget,
};

/// How long an abandoned run gets to exit on `SIGTERM` before it is killed.
/// Spent on a background thread, never on the UI thread.
const ABANDONED_RUN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// A headless harness process whose lifetime outlives the call that started
/// it — the poll-driven runs (Final Review walkthroughs and co-reviews, the
/// changeset overview, the diff-review explanation) that park a `Child` in app
/// state and check on it each tick.
///
/// The concurrency lease rides along with the child instead of being scoped to
/// a function, so a run that is abandoned mid-flight — the reviewer closes the
/// diff viewer, dismisses the overlay, walks away — is cleaned up when the
/// state holding it is dropped.
///
/// **Dropping this kills the run.** `std::process::Child` deliberately does
/// not: dropping its handle detaches the process, which would leave an
/// abandoned harness burning CPU and memory while no longer counting against
/// the limit — exactly the accounting lie the limit exists to prevent. So
/// `Drop` terminates the process *tree* (a harness spawns its own children)
/// and reaps it, and holds the lease until the process is actually gone rather
/// than releasing the slot to a process that is still dying.
///
/// The termination runs on a detached thread because the grace period is
/// measured in seconds and drops happen on the UI thread.
#[derive(Debug)]
pub struct LeasedChild {
    /// `None` only after [`Self::wait_with_output`] has taken the child,
    /// which is the one path where the run finished on its own terms.
    child: Option<Child>,
    lease: Option<HeadlessLease>,
}

impl LeasedChild {
    pub fn new(child: Child) -> Self {
        Self {
            child: Some(child),
            lease: Some(HeadlessLease::acquire()),
        }
    }

    /// Non-blocking status check; `Ok(None)` while the run is still going.
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    /// Collect the finished run's output, releasing the lease afterwards.
    pub fn wait_with_output(mut self) -> std::io::Result<Output> {
        match self.child.take() {
            // `self` still drops here, but with no child left to terminate.
            Some(child) => child.wait_with_output(),
            // Unreachable: this method consumes `self`, so it cannot run
            // twice. An error rather than a fabricated empty success, which
            // would read as "the run produced nothing".
            None => Err(std::io::Error::other("headless run already collected")),
        }
    }
}

impl Drop for LeasedChild {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        // Finished on its own: reaping is all that is left, and `Child`'s own
        // drop cannot do even that.
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }

        let pid = child.id() as i64;
        // The lease travels with the doomed process so the slot frees up when
        // the memory does, not when the handle went out of scope.
        let lease = self.lease.take();
        std::thread::spawn(move || {
            crate::resources::procs::terminate_tree(pid, ABANDONED_RUN_GRACE);
            let _ = child.wait();
            drop(lease);
        });
    }
}

/// Harness-agnostic entry point for one-shot, non-interactive agent work.
///
/// Prompts are always piped over stdin. Besides keeping secrets and large
/// prompts out of process listings, this avoids Linux's 128 KiB per-argument
/// limit for real-world PR diffs.
pub struct HeadlessRunner;

/// Sanitized progress emitted by a headless harness while it works. The
/// provider's raw event payload is deliberately not exposed: it may contain
/// the full prompt, reasoning text, or shell commands. Callers get enough
/// structure to prove the run is alive without leaking review input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadlessProgress {
    Activity(String),
    Usage(HeadlessUsage),
}

/// Usage reported by a single headless harness run. Each counter is optional:
/// an omitted provider field means "unavailable", not zero.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeadlessUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
struct HeadlessCommand {
    binary: String,
    args: Vec<&'static str>,
    /// Args that must stay last (e.g. Codex's trailing `-` stdin marker). An
    /// optional `--model <name>` is inserted between `args` and `trailing`.
    trailing: Vec<&'static str>,
    /// Extra env vars for the spawned process (e.g. Opencode's
    /// `OPENCODE_PERMISSION` deny-all override for restricted runs).
    envs: Vec<(&'static str, &'static str)>,
}

/// Deny-all permission override for Opencode's restricted headless runs.
/// Traced the installed binary's config loader: `OPENCODE_PERMISSION` is
/// merged into the resolved permission set *after* project/global
/// `opencode.json`, so unlike a config-defined agent this can't be
/// re-loosened by repo-controlled config.
const OPENCODE_RESTRICTED_PERMISSION: &str = r#"{"*":"deny"}"#;

/// Read-only tool policy for user-directed plan revisions. The wildcard keeps
/// every unlisted tool (including edit, bash, web, and subagents) denied while
/// the four repository-inspection tools are explicitly enabled.
const OPENCODE_READ_ONLY_PERMISSION: &str =
    r#"{"*":"deny","read":"allow","glob":"allow","grep":"allow","list":"allow"}"#;

/// Session-only `agy --settings` for an unrestricted headless run. agy's
/// default agent mode (`auto`) writes files and runs "safe" commands without
/// asking; the empty mode asks first, and a headless run cannot be asked, so
/// those actions are refused. Measured against agy 1.5.27.
const ANTIGRAVITY_ASK_FIRST_SETTINGS: &str = r#"{"agentMode":""}"#;

/// Session-only `agy --settings` for a restricted (no-tools) headless run.
/// Deny rules apply in every agent mode. The parenthesised form is required:
/// bare tool names did not match in agy 1.5.27.
const ANTIGRAVITY_RESTRICTED_SETTINGS: &str = r#"{"agentMode":"","permissions":{"deny":["read_file(*)","write_file(*)","edit_file(*)","command(*)","read_url(*)","mcp(*)"]}}"#;

/// Why every Antigravity headless run is refused for now. `agy` always loads
/// the workspace's `.agents/hooks.json`, and has no equivalent of Claude's
/// `--safe-mode` or Pi's `--no-extensions`, so even a deny-all run would let
/// a repository's hook commands execute. Epic 3 of
/// `docs/backlog/gemini-antigravity-integration-plan.md` lifts this once the
/// run is isolated from repository configuration.
const ANTIGRAVITY_HEADLESS_UNSUPPORTED: &str = "Antigravity does not support AMF's background (headless) runs yet. Choose Claude, Codex, Opencode or Pi for this action.";

/// Long flags `command_for(Codex)` relies on. Older Codex releases reject
/// some of these with an argument-parse error, so headless availability must
/// probe `codex exec --help` for each — `codex --version` succeeding is not
/// enough.
const CODEX_EXEC_REQUIRED_FLAGS: [&str; 5] = [
    "--sandbox",
    "--ephemeral",
    "--skip-git-repo-check",
    "--color",
    "--json",
];

/// Long flags the Pi plan-interview commands rely on. Pi's headless mode was
/// originally left out of interview selection because its non-interactive and
/// permission contracts had not been verified. Requiring every flag used by
/// the restricted and read-only commands keeps older releases on the existing
/// fallback path instead of launching them with a weaker safety boundary.
const PI_HEADLESS_REQUIRED_FLAGS: [&str; 10] = [
    "--print",
    "--no-session",
    "--no-tools",
    "--tools",
    "--no-extensions",
    "--no-skills",
    "--no-prompt-templates",
    "--no-context-files",
    "--no-approve",
    "--model",
];

/// A flag a headless CLI must advertise in `--help` for structured progress
/// to be trusted. `value`, when set, must appear within
/// [`PROGRESS_FLAG_VALUE_WINDOW`] characters of `flag`'s occurrence — a
/// generic token like `json` or `stream-json` appearing anywhere else in the
/// help text (an unrelated flag, an example, a URL) must not count. The
/// window (rather than requiring the exact same line) tolerates clap-style
/// help that wraps a flag's accepted values onto their own line.
struct ProgressFlag {
    flag: &'static str,
    value: Option<&'static str>,
}

const PROGRESS_FLAG_VALUE_WINDOW: usize = 240;

const CLAUDE_PROGRESS_REQUIRED_FLAGS: [ProgressFlag; 2] = [
    ProgressFlag {
        flag: "--output-format",
        value: Some("stream-json"),
    },
    ProgressFlag {
        flag: "--verbose",
        value: None,
    },
];
const OPENCODE_PROGRESS_REQUIRED_FLAGS: [ProgressFlag; 1] = [ProgressFlag {
    flag: "--format",
    value: Some("json"),
}];
const PI_PROGRESS_REQUIRED_FLAGS: [ProgressFlag; 1] = [ProgressFlag {
    flag: "--mode",
    value: Some("json"),
}];

/// Describe a failed `<cli> --version` probe with the binary, exit status and
/// whatever the CLI printed, so a broken install is diagnosable from the toast.
pub(crate) fn version_check_error(
    cli: &str,
    binary: &str,
    output: &std::process::Output,
) -> anyhow::Error {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let printed = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    let detail: String = printed.lines().take(3).collect::<Vec<_>>().join(" | ");
    let detail: String = detail.chars().take(300).collect();
    anyhow::anyhow!(
        "{cli} CLI failed its version check (`{binary} --version`, {}){}{}",
        output.status,
        if detail.is_empty() { "" } else { ": " },
        detail
    )
}

impl HeadlessRunner {
    pub fn check_available(harness: &AgentKind) -> Result<()> {
        match harness {
            AgentKind::Claude => crate::claude::ClaudeLauncher::check_available(),
            AgentKind::Codex => check_codex_headless_available(),
            AgentKind::Opencode => {
                let output = Command::new("opencode")
                    .arg("--version")
                    .output()
                    .context("opencode CLI not found - is Opencode installed?")?;
                if !output.status.success() {
                    return Err(version_check_error("opencode", "opencode", &output));
                }
                Ok(())
            }
            AgentKind::Pi => crate::pi::PiLauncher::check_available(),
            AgentKind::Antigravity => anyhow::bail!(ANTIGRAVITY_HEADLESS_UNSUPPORTED),
        }
    }

    /// AI Review depends on the harness's structured event mode in addition
    /// to its ordinary headless launcher. Probe that mode before any diff is
    /// fetched or paid work begins so older CLIs fail with an upgrade hint.
    pub fn check_progress_available(harness: &AgentKind) -> Result<()> {
        Self::check_available(harness)?;
        match harness {
            AgentKind::Claude => check_progress_flags(
                &crate::claude::ClaudeLauncher::resolve_binary(),
                &["--help"],
                &CLAUDE_PROGRESS_REQUIRED_FLAGS,
                "Claude",
            ),
            AgentKind::Codex => Ok(()),
            AgentKind::Opencode => check_progress_flags(
                "opencode",
                &["run", "--help"],
                &OPENCODE_PROGRESS_REQUIRED_FLAGS,
                "Opencode",
            ),
            AgentKind::Pi => {
                check_progress_flags("pi", &["--help"], &PI_PROGRESS_REQUIRED_FLAGS, "Pi")
            }
            // `check_available` above already refused it.
            AgentKind::Antigravity => anyhow::bail!(ANTIGRAVITY_HEADLESS_UNSUPPORTED),
        }
    }

    /// `model`, when set, is passed as an explicit `--model <name>` (the
    /// flag name/format every harness shares) so a caller — e.g. PR
    /// Triage's AI review — can pick a model independent of whatever the
    /// feature's interactive session runs.
    ///
    /// `restricted`, when true, forces Claude, Opencode, and Pi into a no-tools
    /// invocation that repo-controlled config (settings files, hooks,
    /// plugins, MCP servers) cannot loosen — for callers whose prompt
    /// carries all the context it needs and expects a plain text answer, not
    /// a repo-exploring agent run. Codex is always sandboxed read-only
    /// already.
    pub fn run<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
        restricted: bool,
    ) -> Result<String> {
        let spec = command_for(harness, restricted);
        run_command(harness, &spec, workdir, prompt, model.into())
    }

    /// Run a repository-aware pass with tools constrained to read-only access.
    /// This is intentionally separate from `run(..., restricted: true)`: most
    /// interview work receives all context in its prompt and needs no tools,
    /// while directed plan feedback may explicitly ask the agent to locate or
    /// verify code before revising the draft.
    pub fn run_read_only<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
    ) -> Result<String> {
        let spec = read_only_command_for(harness)?;
        run_command(harness, &spec, workdir, prompt, model.into())
    }

    /// Review questions have their own cancellation token and deadline. The
    /// command's capabilities, rather than its prompt, enforce read-only access.
    pub(crate) fn run_review_question<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
        cancelled: &std::sync::atomic::AtomicBool,
        timeout: std::time::Duration,
    ) -> Result<String> {
        let spec = read_only_command_for(harness)?;
        anyhow::ensure!(
            headless_command_is_read_only(harness, &spec),
            "Unsupported read-only harness"
        );
        run_cancellable_command(
            harness,
            &spec,
            workdir,
            prompt,
            model.into(),
            cancelled,
            timeout,
        )
    }

    pub(crate) fn run_review_comment_draft<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
        cancelled: &std::sync::atomic::AtomicBool,
        timeout: std::time::Duration,
    ) -> Result<String> {
        // Codex retains its read-only sandbox; other harnesses receive no
        // repository tools because drafting already has all its evidence.
        let mut spec = command_for(harness, true);
        if *harness == AgentKind::Claude {
            spec.args.push("--no-session-persistence");
        }
        anyhow::ensure!(
            headless_command_is_read_only(harness, &spec),
            "Unsupported restricted drafting harness"
        );
        run_cancellable_command(
            harness,
            &spec,
            workdir,
            prompt,
            model.into(),
            cancelled,
            timeout,
        )
    }

    /// Admission checks executable candidates only. Version readiness belongs
    /// to the owned worker, never a GUI-lock-held subprocess.
    pub(crate) fn edit_explanation_available() -> bool {
        let binary = crate::claude::ClaudeLauncher::resolve_binary_with(executable_candidate);
        if binary != "claude" {
            return true;
        }
        claude_on_path().is_some()
    }

    /// A supervised-edit explanation receives no repository tools and cannot
    /// retain a conversation. One budget covers version discovery and the run.
    pub(crate) fn run_edit_explanation(
        workdir: &Path,
        prompt: &str,
        model: ModelSel<'_>,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<String> {
        run_edit_explanation_resolving(
            workdir,
            prompt,
            model,
            cancelled,
            std::time::Duration::from_secs(180),
            |check| {
                let selected = crate::claude::ClaudeLauncher::resolve_binary_with(check);
                let fallback = (selected == "claude").then(claude_on_path).flatten();
                ExplanationBinary { selected, fallback }
            },
        )
    }

    /// [`Self::run_read_only`], plus the user's MCP tools when `mcp` is set
    /// and the harness is Claude — the only harness with an isolation mode
    /// that can still load MCP servers and claude.ai connectors (see
    /// [`claude_mcp_read_only_args`]). Any other harness, or `None`, is plain
    /// `run_read_only`.
    pub fn run_read_only_with_mcp<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
        mcp: Option<&HeadlessMcp>,
    ) -> Result<String> {
        let Some(mcp) = mcp.filter(|_| *harness == AgentKind::Claude) else {
            return Self::run_read_only(harness, workdir, prompt, model);
        };
        let spec = HeadlessCommand {
            binary: crate::claude::ClaudeLauncher::resolve_binary(),
            args: vec![],
            trailing: vec![],
            envs: vec![CLAUDE_MCP_BLOCKING_ENV],
        };
        let extra = claude_mcp_read_only_args(mcp);
        debug_assert!(
            claude_mcp_args_are_read_only(&extra),
            "MCP headless command is not read-only: {extra:?}"
        );
        run_command_with_args(harness, &spec, &extra, workdir, prompt, model.into())
    }

    /// The **strictly read-only** entry the PR-triage "Investigate" flow uses
    /// (`AMF_PLAN.md`). A named seam over [`read_only_command_for`] so the
    /// read-only contract is greppable and cannot be swapped for a
    /// tool-enabled path ([`Self::run`] / [`Self::run_with_progress`]) in a
    /// later refactor without it being obvious. The command it builds cannot
    /// edit files, run shell commands, or apply patches, and repo-controlled
    /// config (settings files, hooks, plugins, MCP servers) cannot loosen it —
    /// so no Vibeless edit-review hook and no worktree write is reachable from
    /// an investigation. `debug_assert`s that the spec really is read-only.
    pub fn run_investigation(harness: &AgentKind, workdir: &Path, prompt: &str) -> Result<String> {
        let spec = read_only_command_for(harness)?;
        debug_assert!(
            headless_command_is_read_only(harness, &spec),
            "investigation headless command for {harness:?} is not read-only: {:?}",
            spec.args
        );
        run_command(harness, &spec, workdir, prompt, ModelSel::default())
    }

    /// Run a headless pass while reporting sanitized provider activity.
    ///
    /// Every built-in harness has a structured event mode. Provider payloads
    /// are reduced to the same sanitized activity/usage contract here; raw
    /// reasoning, commands, tool arguments, and prompt content never leave
    /// this module.
    pub fn run_with_progress<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
        on_progress: impl Fn(HeadlessProgress) + Send + 'static,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<String> {
        let spec = command_for(harness, false);
        run_jsonl_command(
            harness,
            &spec,
            workdir,
            prompt,
            model.into(),
            on_progress,
            Some(cancelled),
        )
    }

    /// [`Self::run`] (`read_only == false`, always restricted: no tools) or
    /// [`Self::run_read_only`] with the same command, but in the harness's
    /// structured event mode, so the reply comes back with the usage the
    /// harness reported. The tool policy is the plain entry's; only the
    /// output format differs. For Claude, `input_tokens` excludes cache reads
    /// (`cached_tokens`); for Codex it includes them.
    pub fn run_with_usage<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
        read_only: bool,
    ) -> Result<(String, HeadlessUsage)> {
        let spec = if read_only {
            read_only_command_for(harness)?
        } else {
            command_for(harness, true)
        };
        run_jsonl_command_with_usage(harness, &spec, workdir, prompt, model.into(), |_| {}, None)
    }

    pub(crate) fn run_cancellable<'a>(
        harness: &AgentKind,
        workdir: &Path,
        prompt: &str,
        model: impl Into<ModelSel<'a>>,
        restricted: bool,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<String> {
        run_cancellable_command(
            harness,
            &command_for(harness, restricted),
            workdir,
            prompt,
            model.into(),
            cancelled,
            std::time::Duration::MAX,
        )
    }

    /// Pick the engine for a plan interview.
    ///
    /// Prefer the feature's harness when the interview-specific availability
    /// check passes — i.e. its CLI is installed and responds, with required
    /// command and safety flags verified for Codex and Pi — then fall back in
    /// a stable order. This does not exercise a real headless run, so a
    /// harness that is installed but misconfigured (e.g. not authenticated)
    /// can still be picked ahead of a working fallback. Pi is selected only
    /// when its CLI advertises the complete restricted/read-only flag set;
    /// older Pi releases retain the stable fallback behavior.
    pub(crate) fn select_configured(
        preferred: &AgentKind,
        allowed: &[AgentKind],
    ) -> Option<AgentKind> {
        select_configured_harness_with(preferred, allowed, |harness| {
            check_interview_available(harness).is_ok()
        })
    }

    pub fn select_for_interview(preferred: &AgentKind) -> Option<AgentKind> {
        select_interview_harness_with(preferred, |harness| {
            check_interview_available(harness).is_ok()
        })
    }
}

fn check_progress_flags(
    binary: &str,
    help_args: &[&str],
    required: &[ProgressFlag],
    display_name: &str,
) -> Result<()> {
    let output = Command::new(binary)
        .args(help_args)
        .output()
        .with_context(|| format!("{display_name} CLI not found"))?;
    if !output.status.success() {
        anyhow::bail!("{display_name} CLI could not describe its headless mode");
    }
    let mut help = String::from_utf8_lossy(&output.stdout).into_owned();
    help.push_str(&String::from_utf8_lossy(&output.stderr));
    let missing = missing_progress_flags(&help, required);
    if !missing.is_empty() {
        anyhow::bail!(
            "installed {display_name} CLI is too old for live headless progress (lacks {}) - upgrade {display_name}",
            missing.join(", ")
        );
    }
    Ok(())
}

fn missing_progress_flags(help: &str, required: &[ProgressFlag]) -> Vec<&'static str> {
    required
        .iter()
        .filter(|req| !flag_advertised(help, req))
        .map(|req| req.flag)
        .collect()
}

/// Whether `help` advertises `req.flag` with `req.value` (if any) nearby.
/// Unlike a plain substring search over the whole text, this ties a generic
/// value token to the specific flag it must belong to.
fn flag_advertised(help: &str, req: &ProgressFlag) -> bool {
    let Some(value) = req.value else {
        return help.contains(req.flag);
    };
    help.match_indices(req.flag).any(|(start, _)| {
        let end = (start + req.flag.len() + PROGRESS_FLAG_VALUE_WINDOW).min(help.len());
        let mut end = end;
        while !help.is_char_boundary(end) {
            end -= 1;
        }
        help[start..end].contains(value)
    })
}

fn check_codex_headless_available() -> Result<()> {
    crate::codex::CodexLauncher::check_available()?;
    let output = Command::new("codex")
        .args(["exec", "--help"])
        .output()
        .context("codex CLI not found - is Codex installed?")?;
    if !output.status.success() {
        anyhow::bail!(
            "installed codex CLI does not support `codex exec` - upgrade Codex to run it headlessly"
        );
    }
    let help = String::from_utf8_lossy(&output.stdout);
    let missing = missing_codex_exec_flags(&help);
    if !missing.is_empty() {
        anyhow::bail!(
            "installed codex CLI is too old for headless runs (`codex exec` lacks {}) - upgrade Codex",
            missing.join(", ")
        );
    }
    Ok(())
}

fn missing_codex_exec_flags(exec_help: &str) -> Vec<&'static str> {
    CODEX_EXEC_REQUIRED_FLAGS
        .iter()
        .copied()
        .filter(|flag| !exec_help.contains(flag))
        .collect()
}

fn check_pi_headless_available() -> Result<()> {
    crate::pi::PiLauncher::check_available()?;
    let output = Command::new("pi")
        .arg("--help")
        .output()
        .context("pi CLI not found - is Pi installed?")?;
    if !output.status.success() {
        anyhow::bail!("installed Pi CLI could not describe its headless mode");
    }
    let mut help = String::from_utf8_lossy(&output.stdout).into_owned();
    help.push_str(&String::from_utf8_lossy(&output.stderr));
    let missing = missing_pi_headless_flags(&help);
    if !missing.is_empty() {
        anyhow::bail!(
            "installed Pi CLI is too old for safe plan interviews (lacks {}) - upgrade Pi",
            missing.join(", ")
        );
    }
    Ok(())
}

fn check_interview_available(harness: &AgentKind) -> Result<()> {
    match harness {
        AgentKind::Pi => check_pi_headless_available(),
        _ => HeadlessRunner::check_available(harness),
    }
}

fn missing_pi_headless_flags(help: &str) -> Vec<&'static str> {
    PI_HEADLESS_REQUIRED_FLAGS
        .iter()
        .copied()
        .filter(|flag| !help_advertises_flag(help, flag))
        .collect()
}

/// Match a complete long-option name rather than a substring: `--models`
/// must not satisfy the `--model` requirement on an older Pi release.
fn help_advertises_flag(help: &str, flag: &str) -> bool {
    help.match_indices(flag).any(|(start, _)| {
        help[start + flag.len()..]
            .chars()
            .next()
            .is_none_or(|next| !matches!(next, 'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_'))
    })
}

/// Exhaustive so introducing a new `AgentKind` forces an explicit decision
/// on whether its headless contract is trusted for interviews.
fn supports_headless_interview(harness: &AgentKind) -> bool {
    match harness {
        AgentKind::Claude | AgentKind::Codex | AgentKind::Opencode | AgentKind::Pi => true,
        // See ANTIGRAVITY_HEADLESS_UNSUPPORTED.
        AgentKind::Antigravity => false,
    }
}

fn interview_candidates(preferred: &AgentKind) -> Vec<AgentKind> {
    let mut candidates = Vec::with_capacity(4);
    if supports_headless_interview(preferred) {
        candidates.push(preferred.clone());
    }
    for fallback in [AgentKind::Claude, AgentKind::Codex, AgentKind::Opencode] {
        if !candidates.contains(&fallback) {
            candidates.push(fallback);
        }
    }
    candidates
}

fn select_configured_harness_with(
    preferred: &AgentKind,
    allowed: &[AgentKind],
    mut available: impl FnMut(&AgentKind) -> bool,
) -> Option<AgentKind> {
    let mut candidates = interview_candidates(preferred);
    if !candidates.contains(&AgentKind::Pi) {
        candidates.push(AgentKind::Pi);
    }
    candidates
        .into_iter()
        .find(|harness| allowed.contains(harness) && available(harness))
}

fn select_interview_harness_with(
    preferred: &AgentKind,
    mut is_available: impl FnMut(&AgentKind) -> bool,
) -> Option<AgentKind> {
    interview_candidates(preferred)
        .into_iter()
        .find(|harness| is_available(harness))
}

/// Checkout roots of projects that run in a container. The host harness is
/// never started in one of these with tools or repo-controlled config enabled:
/// that would run the repository's hooks, MCP servers or plugins on the host,
/// which is exactly what the sandbox exists to prevent. Set by the app.
static UNTRUSTED_ROOTS: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

pub fn set_untrusted_roots(roots: Vec<std::path::PathBuf>) {
    *UNTRUSTED_ROOTS.lock().unwrap() = roots;
}

fn refuse_unrestricted_in_untrusted(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    workdir: &Path,
) -> Result<()> {
    refuse_unsupported_harness(harness)?;
    refuse_unrestricted_in(&UNTRUSTED_ROOTS.lock().unwrap(), harness, spec, workdir)
}

/// Every headless spawn passes through here (via
/// [`refuse_unrestricted_in_untrusted`]), so a harness whose headless runs
/// are not yet safe can never be started by any entry point.
fn refuse_unsupported_harness(harness: &AgentKind) -> Result<()> {
    if *harness == AgentKind::Antigravity {
        anyhow::bail!(ANTIGRAVITY_HEADLESS_UNSUPPORTED);
    }
    Ok(())
}

fn refuse_unrestricted_in(
    roots: &[std::path::PathBuf],
    harness: &AgentKind,
    spec: &HeadlessCommand,
    workdir: &Path,
) -> Result<()> {
    let untrusted = roots.iter().any(|root| workdir.starts_with(root));
    if untrusted && !headless_command_is_read_only(harness, spec) {
        anyhow::bail!(
            "{} was not started: {} belongs to a project that runs in a container, and this run would let the repository's own settings execute on your machine. Use the project's agent session (it runs in the container) instead.",
            harness.display_name(),
            workdir.display()
        );
    }
    Ok(())
}

fn run_command(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    workdir: &Path,
    prompt: &str,
    sel: ModelSel<'_>,
) -> Result<String> {
    run_command_with_args(harness, spec, &[], workdir, prompt, sel)
}

fn run_cancellable_command(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    workdir: &Path,
    prompt: &str,
    sel: ModelSel<'_>,
    cancelled: &std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
) -> Result<String> {
    run_cancellable_command_with_options(
        harness,
        spec,
        workdir,
        prompt,
        sel,
        CancellableOptions {
            cancelled,
            timeout,
            limits: None,
        },
    )
}

struct CancellableOptions<'a> {
    cancelled: &'a std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
    limits: Option<(usize, usize)>,
}

fn read_bounded_pipe(
    mut pipe: impl Read,
    limit: usize,
    overflow: &std::sync::atomic::AtomicBool,
) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = match pipe.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if count == 0 {
            return Ok(bytes);
        }
        let retained = count.min(limit.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&buffer[..retained]);
        if retained < count {
            overflow.store(true, std::sync::atomic::Ordering::Relaxed);
            // Keep draining until the owner terminates the process group.
        }
    }
}

fn run_cancellable_command_with_options(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    workdir: &Path,
    prompt: &str,
    sel: ModelSel<'_>,
    options: CancellableOptions<'_>,
) -> Result<String> {
    let CancellableOptions {
        cancelled,
        timeout,
        limits,
    } = options;
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::Ordering;
    refuse_unrestricted_in_untrusted(harness, spec, workdir)?;
    anyhow::ensure!(!cancelled.load(Ordering::Relaxed), "Question cancelled");
    let args = assemble_args_with(harness, spec, &[], sel);
    let child = Command::new(&spec.binary)
        .args(&args)
        .envs(spec.envs.iter().copied())
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| {
            format!(
                "Could not launch {} for a read-only question",
                harness.display_name()
            )
        })?;
    let mut run = ReviewRunChild {
        child: Some(LeasedChild::new(child)),
        armed: true,
    };
    let child = run.child.as_mut().expect("new run");
    let process = child.child.as_mut().expect("new child");
    let mut stdin = process.stdin.take().context("Question stdin unavailable")?;
    let stdout = process
        .stdout
        .take()
        .context("Question stdout unavailable")?;
    let stderr = process
        .stderr
        .take()
        .context("Question stderr unavailable")?;
    let prompt = prompt.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(prompt.as_bytes()));
    let overflow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let out_overflow = overflow.clone();
    let err_overflow = overflow.clone();
    let (out_limit, err_limit) = limits.unwrap_or((usize::MAX, usize::MAX));
    let reader = std::thread::spawn(move || read_bounded_pipe(stdout, out_limit, &out_overflow));
    let errors = std::thread::spawn(move || read_bounded_pipe(stderr, err_limit, &err_overflow));
    let started = std::time::Instant::now();
    let status = loop {
        anyhow::ensure!(
            !overflow.load(Ordering::Relaxed),
            "Explanation output exceeded its display limit"
        );
        anyhow::ensure!(!cancelled.load(Ordering::Relaxed), "Question cancelled");
        anyhow::ensure!(
            started.elapsed() < timeout,
            "Question timed out; retry when ready"
        );
        // Keep the parent's PID reserved until its pipes drain. If the
        // parent exits before descendants, cancellation still addresses this
        // run's process group without risking a reused PID.
        if writer.is_finished()
            && reader.is_finished()
            && errors.is_finished()
            && let Some(status) = child.try_wait()?
        {
            run.armed = false;
            break status;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    anyhow::ensure!(
        !overflow.load(Ordering::Relaxed),
        "Explanation output exceeded its display limit"
    );
    let stderr = errors
        .join()
        .map_err(|_| anyhow::anyhow!("Question stderr reader stopped"))??;
    if !status.success() && is_prompt_too_long_message(&String::from_utf8_lossy(&stderr)) {
        return Err(prompt_too_long_error(
            harness,
            String::from_utf8_lossy(&stderr).trim(),
        ));
    }
    anyhow::ensure!(
        status.success(),
        "{} question failed: {}",
        harness.display_name(),
        String::from_utf8_lossy(&stderr).trim()
    );
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("Question prompt writer stopped"))??;
    let stdout = reader
        .join()
        .map_err(|_| anyhow::anyhow!("Question output reader stopped"))??;
    let answer = String::from_utf8_lossy(&stdout).trim().to_string();
    anyhow::ensure!(
        !answer.is_empty(),
        "The harness returned an empty answer; retry when ready"
    );
    Ok(answer)
}

/// Dedicated process group for a cancellable review request. The child and
/// concurrency lease stay owned until the group is terminated and reaped.
struct ReviewRunChild {
    child: Option<LeasedChild>,
    armed: bool,
}
impl Drop for ReviewRunChild {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(child) = self.child.take() else {
            return;
        };
        let Some(process) = &child.child else {
            return;
        };
        let group = process.id() as libc::pid_t;
        std::thread::spawn(move || {
            // SAFETY: the unreaped child reserves this dedicated group ID.
            unsafe {
                libc::kill(-group, libc::SIGTERM);
            }
            std::thread::sleep(ABANDONED_RUN_GRACE);
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
            let _ = child.wait_with_output();
        });
    }
}

fn run_command_with_args(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    extra: &[String],
    workdir: &Path,
    prompt: &str,
    sel: ModelSel<'_>,
) -> Result<String> {
    refuse_unrestricted_in_untrusted(harness, spec, workdir)?;
    // Held for the whole run so the concurrency gate sees headless work.
    // Taken here rather than at each call site: every path out of this
    // function — spawn failure, `?`, cancellation, panic — releases it.
    let _lease = crate::resources::limits::HeadlessLease::acquire();
    let args = assemble_args_with(harness, spec, extra, sel);

    let mut child = Command::new(&spec.binary)
        .args(&args)
        .envs(spec.envs.iter().copied())
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "Failed to spawn {} in headless mode",
                harness.display_name()
            )
        })?;

    // Drain output concurrently with the write. A large response can fill
    // stdout before the harness consumes all of a large prompt, otherwise
    // deadlocking a write-then-wait implementation.
    let mut stdin = child
        .stdin
        .take()
        .with_context(|| format!("Failed to open stdin for {}", harness.display_name()))?;
    let prompt = prompt.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(prompt.as_bytes()));

    let output = child
        .wait_with_output()
        .with_context(|| format!("Failed to run {} headlessly", harness.display_name()))?;
    let write_result = writer
        .join()
        .map_err(|_| anyhow::anyhow!("{} prompt writer panicked", harness.display_name()))?;

    // Prefer the provider's exit error over a secondary BrokenPipe from the
    // writer: authentication/quota failures often make a CLI exit before it
    // consumes a large prompt, and its stderr is the actionable diagnosis.
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if is_prompt_too_long_message(detail) {
            return Err(prompt_too_long_error(harness, detail));
        }
        anyhow::bail!(
            "{} headless command failed ({}){}{}",
            harness.display_name(),
            output.status,
            if detail.is_empty() { "" } else { ": " },
            detail
        );
    }
    write_result.with_context(|| format!("Failed to send prompt to {}", harness.display_name()))?;

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

#[derive(Default)]
struct JsonlOutput {
    final_message: Option<String>,
    event_error: Option<String>,
    usage: HeadlessUsage,
}

/// Drain a harness's structured event stream while the child is alive so the
/// UI sees progress immediately. Stderr is drained separately to avoid pipe
/// deadlocks and preserve actionable provider errors on non-zero exit.
fn run_jsonl_command(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    workdir: &Path,
    prompt: &str,
    sel: ModelSel<'_>,
    on_progress: impl Fn(HeadlessProgress) + Send + 'static,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<String> {
    run_jsonl_command_with_usage(harness, spec, workdir, prompt, sel, on_progress, cancelled)
        .map(|(message, _usage)| message)
}

/// [`run_jsonl_command`], also returning the usage the event stream
/// reported (all `None` when it reported none).
fn run_jsonl_command_with_usage(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    workdir: &Path,
    prompt: &str,
    sel: ModelSel<'_>,
    on_progress: impl Fn(HeadlessProgress) + Send + 'static,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(String, HeadlessUsage)> {
    use std::os::unix::process::CommandExt;
    refuse_unrestricted_in_untrusted(harness, spec, workdir)?;
    let check_cancelled = || -> Result<()> {
        anyhow::ensure!(
            !cancelled.is_some_and(|token| token.load(std::sync::atomic::Ordering::Relaxed)),
            "AI review cancelled"
        );
        Ok(())
    };
    check_cancelled()?;
    let args = assemble_jsonl_args(harness, spec, sel);

    let child = Command::new(&spec.binary)
        .args(&args)
        .envs(spec.envs.iter().copied())
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| {
            format!(
                "Failed to spawn {} in headless mode",
                harness.display_name()
            )
        })?;

    let mut run = ReviewRunChild {
        child: Some(LeasedChild::new(child)),
        armed: true,
    };
    let child = run
        .child
        .as_mut()
        .expect("new run")
        .child
        .as_mut()
        .expect("new child");
    let mut stdin = child
        .stdin
        .take()
        .with_context(|| format!("Failed to open stdin for {}", harness.display_name()))?;
    let prompt = prompt.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(prompt.as_bytes()));

    let stdout = child
        .stdout
        .take()
        .with_context(|| format!("Failed to capture stdout for {}", harness.display_name()))?;
    let harness_for_reader = harness.clone();
    let stdout_reader = std::thread::spawn(move || -> Result<JsonlOutput> {
        let mut output = JsonlOutput::default();
        for line in BufReader::new(stdout).lines() {
            let line = line.with_context(|| {
                format!(
                    "Failed to read {} JSONL output",
                    harness_for_reader.display_name()
                )
            })?;
            if line.trim().is_empty() {
                continue;
            }
            let value: serde_json::Value = serde_json::from_str(&line).with_context(|| {
                format!(
                    "{} emitted invalid JSONL output",
                    harness_for_reader.display_name()
                )
            })?;
            apply_jsonl_event(&harness_for_reader, &value, &mut output, &on_progress);
        }
        Ok(output)
    });

    let mut stderr = child
        .stderr
        .take()
        .with_context(|| format!("Failed to capture stderr for {}", harness.display_name()))?;
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });

    let status = loop {
        check_cancelled()?;
        // Reserve the process-group identity until all pipes have drained,
        // including when the parent exits before its descendants.
        if writer.is_finished()
            && stdout_reader.is_finished()
            && stderr_reader.is_finished()
            && let Some(status) = child.try_wait()?
        {
            run.armed = false;
            break status;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let write_result = writer
        .join()
        .map_err(|_| anyhow::anyhow!("{} prompt writer panicked", harness.display_name()))?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("{} stderr reader panicked", harness.display_name()))?
        .with_context(|| format!("Failed to read stderr from {}", harness.display_name()))?;
    let json_output = stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("{} JSONL reader panicked", harness.display_name()))??;

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let mut details = Vec::new();
        if !stderr.trim().is_empty() {
            details.push(stderr.trim().to_string());
        }
        if let Some(error) = &json_output.event_error
            && !error.trim().is_empty()
            && !details.iter().any(|detail| detail == error.trim())
        {
            details.push(error.trim().to_string());
        }
        let detail = details.join("; ");
        if is_prompt_too_long_message(&detail) {
            return Err(prompt_too_long_error(
                harness,
                &format!("{detail} ({status})"),
            ));
        }
        anyhow::bail!(
            "{} headless command failed ({status}){}{}",
            harness.display_name(),
            if detail.is_empty() { "" } else { ": " },
            detail
        );
    }
    write_result.with_context(|| format!("Failed to send prompt to {}", harness.display_name()))?;
    if let Some(message) = json_output.final_message {
        return Ok((message, json_output.usage));
    }
    if let Some(error) = json_output.event_error {
        if is_prompt_too_long_message(&error) {
            return Err(prompt_too_long_error(harness, &error));
        }
        anyhow::bail!(
            "{} headless command failed: {error}",
            harness.display_name()
        );
    }
    anyhow::bail!(
        "{} headless command completed without a final agent message",
        harness.display_name()
    )
}

fn assemble_jsonl_args(
    harness: &AgentKind,
    spec: &HeadlessCommand,
    sel: ModelSel<'_>,
) -> Vec<String> {
    let mut args = assemble_args(harness, spec, sel);
    match harness {
        AgentKind::Claude => {
            if let Some(format) = args
                .windows(2)
                .position(|pair| pair[0] == "--output-format")
            {
                args[format + 1] = "stream-json".to_string();
            }
            args.push("--verbose".to_string());
        }
        AgentKind::Codex => {
            let trailing_len = spec.trailing.len();
            args.insert(
                args.len().saturating_sub(trailing_len),
                "--json".to_string(),
            );
        }
        AgentKind::Opencode => args.extend(["--format".to_string(), "json".to_string()]),
        AgentKind::Pi => args.extend(["--mode".to_string(), "json".to_string()]),
        AgentKind::Antigravity => {
            if let Some(format) = args
                .windows(2)
                .position(|pair| pair[0] == "--output-format")
            {
                args[format + 1] = "stream-json".to_string();
            }
        }
    }
    args
}

fn apply_jsonl_event(
    harness: &AgentKind,
    event: &serde_json::Value,
    output: &mut JsonlOutput,
    on_progress: &impl Fn(HeadlessProgress),
) {
    match harness {
        AgentKind::Claude => apply_claude_json_event(event, output, on_progress),
        AgentKind::Codex => apply_codex_json_event(event, output, on_progress),
        AgentKind::Opencode => apply_opencode_json_event(event, output, on_progress),
        AgentKind::Pi => apply_pi_json_event(event, output, on_progress),
        // Never spawned yet (see ANTIGRAVITY_HEADLESS_UNSUPPORTED); the
        // `init`/`step_update`/`result` parser is Epic 3.
        AgentKind::Antigravity => {}
    }
}

fn apply_codex_json_event(
    event: &serde_json::Value,
    output: &mut JsonlOutput,
    on_progress: &impl Fn(HeadlessProgress),
) {
    match event.get("type").and_then(serde_json::Value::as_str) {
        Some("thread.started") => on_progress(HeadlessProgress::Activity(
            "Codex session started".to_string(),
        )),
        Some("turn.started") => on_progress(HeadlessProgress::Activity(
            "Analyzing the PR diff".to_string(),
        )),
        Some("item.started") | Some("item.completed") => {
            let event_type = event.get("type").and_then(serde_json::Value::as_str);
            let item = event.get("item").unwrap_or(&serde_json::Value::Null);
            let item_type = item.get("type").and_then(serde_json::Value::as_str);
            if item_type == Some("agent_message")
                && event_type == Some("item.completed")
                && let Some(text) = item.get("text").and_then(serde_json::Value::as_str)
            {
                output.final_message = Some(text.to_string());
            }
            let completed = event_type == Some("item.completed");
            let activity = match (item_type, completed) {
                (Some("reasoning"), false) => Some("Reasoning about possible findings"),
                (Some("reasoning"), true) => Some("Completed a reasoning step"),
                (Some("command_execution"), false) => Some("Inspecting the repository"),
                (Some("command_execution"), true) => Some("Completed a repository check"),
                (Some("mcp_tool_call"), false) => Some("Consulting an external tool"),
                (Some("mcp_tool_call"), true) => Some("Completed an external tool call"),
                (Some("web_search"), false) => Some("Searching for supporting context"),
                (Some("web_search"), true) => Some("Completed a context search"),
                (Some("plan"), _) => Some("Updating the review plan"),
                (Some("agent_message"), true) => Some("Drafted the review response"),
                _ => None,
            };
            if let Some(activity) = activity {
                on_progress(HeadlessProgress::Activity(activity.to_string()));
            }
        }
        Some("turn.completed") => {
            let usage = event.get("usage").unwrap_or(&serde_json::Value::Null);
            emit_usage_from(Some(usage), false, output, on_progress);
        }
        Some("turn.failed") | Some("error") => {
            output.event_error = event
                .get("message")
                .or_else(|| event.get("error").and_then(|error| error.get("message")))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
        }
        _ => {}
    }
}

fn apply_claude_json_event(
    event: &serde_json::Value,
    output: &mut JsonlOutput,
    on_progress: &impl Fn(HeadlessProgress),
) {
    match event.get("type").and_then(serde_json::Value::as_str) {
        Some("system") => match event.get("subtype").and_then(serde_json::Value::as_str) {
            Some("init") => on_progress(HeadlessProgress::Activity(
                "Claude session started".to_string(),
            )),
            Some("api_retry") => on_progress(HeadlessProgress::Activity(
                "Retrying the Claude request".to_string(),
            )),
            _ => {}
        },
        Some("assistant") => {
            let content = event
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(serde_json::Value::as_array);
            let activity = content.map(|blocks| {
                if blocks.iter().any(|block| {
                    matches!(
                        block.get("type").and_then(serde_json::Value::as_str),
                        Some("tool_use")
                    )
                }) {
                    "Inspecting the repository"
                } else if blocks.iter().any(|block| {
                    matches!(
                        block.get("type").and_then(serde_json::Value::as_str),
                        Some("thinking") | Some("redacted_thinking")
                    )
                }) {
                    "Reasoning about possible findings"
                } else {
                    "Drafting the review response"
                }
            });
            if let Some(activity) = activity {
                on_progress(HeadlessProgress::Activity(activity.to_string()));
            }
        }
        Some("user") => on_progress(HeadlessProgress::Activity(
            "Completed a repository check".to_string(),
        )),
        Some("result") => {
            if event
                .get("is_error")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                output.event_error = event
                    .get("result")
                    .and_then(serde_json::Value::as_str)
                    .filter(|message| !message.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        let errors = event.get("errors")?.as_array()?;
                        let messages: Vec<_> =
                            errors.iter().filter_map(|error| error.as_str()).collect();
                        let detail = messages.join("; ");
                        (!detail.trim().is_empty()).then_some(detail)
                    })
                    .or_else(|| {
                        event
                            .get("subtype")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string)
                    });
            } else {
                output.final_message = event
                    .get("result")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
            }
            emit_usage_from(event.get("usage"), false, output, on_progress);
            on_progress(HeadlessProgress::Activity(
                "Completed the Claude review".to_string(),
            ));
        }
        _ => {}
    }
}

fn apply_opencode_json_event(
    event: &serde_json::Value,
    output: &mut JsonlOutput,
    on_progress: &impl Fn(HeadlessProgress),
) {
    match event.get("type").and_then(serde_json::Value::as_str) {
        Some("step_start") => on_progress(HeadlessProgress::Activity(
            "Opencode started a review step".to_string(),
        )),
        Some("tool_use") => on_progress(HeadlessProgress::Activity(
            "Completed a repository check".to_string(),
        )),
        Some("reasoning") => on_progress(HeadlessProgress::Activity(
            "Completed a reasoning step".to_string(),
        )),
        Some("text") => {
            // Opencode's `run --format json` emits `text` as incremental
            // chunks of the response rather than one final full-text part,
            // so each chunk is appended, not treated as a full replacement.
            if let Some(text) = event
                .get("part")
                .and_then(|part| part.get("text"))
                .and_then(serde_json::Value::as_str)
            {
                match &mut output.final_message {
                    Some(message) => message.push_str(text),
                    None => output.final_message = Some(text.to_string()),
                }
            }
            on_progress(HeadlessProgress::Activity(
                "Drafted the review response".to_string(),
            ));
        }
        Some("step_finish") => {
            let usage = event.get("part").and_then(|part| part.get("tokens"));
            emit_usage_from(usage, true, output, on_progress);
            on_progress(HeadlessProgress::Activity(
                "Completed an Opencode review step".to_string(),
            ));
        }
        Some("error") => {
            output.event_error = json_error_message(event.get("error"));
        }
        _ => {}
    }
}

fn apply_pi_json_event(
    event: &serde_json::Value,
    output: &mut JsonlOutput,
    on_progress: &impl Fn(HeadlessProgress),
) {
    match event.get("type").and_then(serde_json::Value::as_str) {
        Some("session") => {
            on_progress(HeadlessProgress::Activity("Pi session started".to_string()))
        }
        Some("turn_start") => on_progress(HeadlessProgress::Activity(
            "Analyzing the PR diff".to_string(),
        )),
        Some("tool_execution_start") => on_progress(HeadlessProgress::Activity(
            "Inspecting the repository".to_string(),
        )),
        Some("tool_execution_end") => on_progress(HeadlessProgress::Activity(
            "Completed a repository check".to_string(),
        )),
        Some("message_update") => {
            let update_type = event
                .get("assistantMessageEvent")
                .and_then(|update| update.get("type"))
                .and_then(serde_json::Value::as_str);
            if matches!(update_type, Some("thinking_start") | Some("thinking_delta")) {
                on_progress(HeadlessProgress::Activity(
                    "Reasoning about possible findings".to_string(),
                ));
            }
        }
        Some("message_end") => {
            let Some(message) = event.get("message") else {
                return;
            };
            if message.get("role").and_then(serde_json::Value::as_str) == Some("assistant") {
                if message
                    .get("stopReason")
                    .and_then(serde_json::Value::as_str)
                    == Some("error")
                {
                    output.event_error = message
                        .get("errorMessage")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string);
                }
                if let Some(text) = assistant_message_text(message) {
                    output.final_message = Some(text);
                }
                emit_usage_from(message.get("usage"), true, output, on_progress);
                on_progress(HeadlessProgress::Activity(
                    "Drafted the review response".to_string(),
                ));
            }
        }
        Some("auto_retry_start") => on_progress(HeadlessProgress::Activity(
            "Retrying the Pi request".to_string(),
        )),
        Some("auto_retry_end") => {
            if !event
                .get("success")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true)
            {
                output.event_error = event
                    .get("finalError")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
            }
        }
        Some("compaction_start") => on_progress(HeadlessProgress::Activity(
            "Compacting the Pi review context".to_string(),
        )),
        Some("agent_end") => on_progress(HeadlessProgress::Activity(
            "Completed the Pi review".to_string(),
        )),
        _ => {}
    }
}

fn assistant_message_text(message: &serde_json::Value) -> Option<String> {
    let text = message
        .get("content")?
        .as_array()?
        .iter()
        .filter(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

fn emit_usage_from(
    usage: Option<&serde_json::Value>,
    accumulate: bool,
    output: &mut JsonlOutput,
    on_progress: &impl Fn(HeadlessProgress),
) {
    let Some(usage) = usage else {
        return;
    };
    let input = usage
        .get("input_tokens")
        .or_else(|| usage.get("input"))
        .and_then(serde_json::Value::as_u64);
    let output_tokens = usage
        .get("output_tokens")
        .or_else(|| usage.get("output"))
        .and_then(serde_json::Value::as_u64);
    let cached = usage
        .get("cache_read_input_tokens")
        .or_else(|| usage.get("cached_input_tokens"))
        .or_else(|| usage.get("cache_read"))
        .or_else(|| usage.get("cached"))
        .and_then(serde_json::Value::as_u64);
    let total = usage
        .get("total_tokens")
        .or_else(|| usage.get("total"))
        .and_then(serde_json::Value::as_u64);
    if accumulate {
        output.usage.input_tokens = add_optional(output.usage.input_tokens, input);
        output.usage.output_tokens = add_optional(output.usage.output_tokens, output_tokens);
        output.usage.cached_tokens = add_optional(output.usage.cached_tokens, cached);
        output.usage.total_tokens = add_optional(output.usage.total_tokens, total);
    } else {
        output.usage = HeadlessUsage {
            input_tokens: input,
            output_tokens,
            cached_tokens: cached,
            total_tokens: total,
        };
    }
    on_progress(HeadlessProgress::Usage(output.usage.clone()));
}

fn add_optional(current: Option<u64>, incoming: Option<u64>) -> Option<u64> {
    match (current, incoming) {
        (Some(current), Some(incoming)) => Some(current.saturating_add(incoming)),
        (Some(current), None) => Some(current),
        (None, Some(incoming)) => Some(incoming),
        (None, None) => None,
    }
}

fn json_error_message(error: Option<&serde_json::Value>) -> Option<String> {
    let error = error?;
    error
        .get("data")
        .and_then(|data| data.get("message"))
        .or_else(|| error.get("message"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| error.as_str().map(str::to_string))
}

fn executable_candidate(path: &Path) -> bool {
    path.metadata().is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            metadata.is_file()
        }
    })
}

fn claude_on_path() -> Option<std::path::PathBuf> {
    std::env::var_os("PATH").and_then(|paths| claude_in_paths(std::env::split_paths(&paths)))
}

fn claude_in_paths(
    paths: impl IntoIterator<Item = std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    paths.into_iter().find_map(|path| {
        let candidate = path.join("claude");
        executable_candidate(&candidate)
            .then(|| candidate.canonicalize().ok())
            .flatten()
    })
}

/// A private resolver result keeps tests wholly on owned executable paths.
struct ExplanationBinary {
    selected: String,
    fallback: Option<std::path::PathBuf>,
}

fn explanation_budget(
    cancelled: &std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
) -> Result<std::time::Duration> {
    anyhow::ensure!(
        !cancelled.load(std::sync::atomic::Ordering::Relaxed),
        "Explanation cancelled"
    );
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    anyhow::ensure!(
        !remaining.is_zero(),
        "Explanation timed out; retry when ready"
    );
    Ok(remaining)
}

fn ready_explanation_binary(
    workdir: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
    resolve: impl FnOnce(&mut dyn FnMut(&Path) -> bool) -> ExplanationBinary,
) -> Result<String> {
    let mut available = |path: &Path| {
        let Ok(remaining) = explanation_budget(cancelled, deadline) else {
            return false;
        };
        let version = HeadlessCommand {
            binary: path.to_string_lossy().into_owned(),
            args: vec!["--version"],
            trailing: vec![],
            envs: vec![],
        };
        run_cancellable_command_with_options(
            &AgentKind::Claude,
            &version,
            workdir,
            "",
            ModelSel::default(),
            CancellableOptions {
                cancelled,
                timeout: remaining.min(std::time::Duration::from_secs(2)),
                limits: Some((16 * 1024, 16 * 1024)),
            },
        )
        .is_ok()
    };
    let binary = resolve(&mut available);
    // A timed out/cancelled candidate must never cause a PATH fallback launch.
    explanation_budget(cancelled, deadline)?;
    if binary.selected == "claude" {
        let fallback = binary
            .fallback
            .context("Claude is not installed or executable")?;
        let found = available(&fallback);
        explanation_budget(cancelled, deadline)?;
        anyhow::ensure!(
            found,
            "Claude version readiness failed; check the installed executable and retry"
        );
        return Ok(fallback.to_string_lossy().into_owned());
    }
    Ok(binary.selected)
}

fn run_edit_explanation_resolving(
    workdir: &Path,
    prompt: &str,
    model: ModelSel<'_>,
    cancelled: &std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
    resolve: impl FnOnce(&mut dyn FnMut(&Path) -> bool) -> ExplanationBinary,
) -> Result<String> {
    let deadline = std::time::Instant::now() + timeout;
    explanation_budget(cancelled, deadline)?;
    let binary = ready_explanation_binary(workdir, cancelled, deadline, resolve)?;
    let mut spec = claude_command(binary, true);
    spec.args.push("--no-session-persistence");
    anyhow::ensure!(
        headless_command_is_read_only(&AgentKind::Claude, &spec),
        "Unsupported explanation harness"
    );
    run_cancellable_command_with_options(
        &AgentKind::Claude,
        &spec,
        workdir,
        prompt,
        model,
        CancellableOptions {
            cancelled,
            timeout: explanation_budget(cancelled, deadline)?,
            limits: Some((1024 * 1024, 64 * 1024)),
        },
    )
}

fn claude_command(binary: String, restricted: bool) -> HeadlessCommand {
    let mut args = vec!["-p", "--output-format", "text"];
    if restricted {
        // Safe mode drops repo hooks/MCP/plugins without dropping auth;
        // an empty whitelist cannot inherit a repository settings allow rule.
        args.extend(["--safe-mode", "--tools", ""]);
    }
    HeadlessCommand {
        binary,
        args,
        trailing: vec![],
        envs: vec![],
    }
}

fn command_for(harness: &AgentKind, restricted: bool) -> HeadlessCommand {
    match harness {
        AgentKind::Claude => {
            claude_command(crate::claude::ClaudeLauncher::resolve_binary(), restricted)
        }
        AgentKind::Codex => HeadlessCommand {
            binary: "codex".into(),
            args: vec![
                "exec",
                "--sandbox",
                "read-only",
                "--ephemeral",
                "--skip-git-repo-check",
                "--color",
                "never",
            ],
            // Codex reads the prompt from stdin only when `-` is the final
            // positional arg; an inserted `--model` must land before it.
            trailing: vec!["-"],
            envs: vec![],
        },
        AgentKind::Opencode => {
            let mut args = vec!["run"];
            let mut envs = vec![];
            if restricted {
                // --pure drops external plugins; OPENCODE_PERMISSION is a
                // deny-all override applied after project/global
                // opencode.json (see OPENCODE_RESTRICTED_PERMISSION's doc).
                args.push("--pure");
                envs.push(("OPENCODE_PERMISSION", OPENCODE_RESTRICTED_PERMISSION));
            }
            HeadlessCommand {
                binary: "opencode".into(),
                args,
                trailing: vec![],
                envs,
            }
        }
        AgentKind::Pi => {
            let mut args = vec!["-p", "--no-session"];
            if restricted {
                // --no-tools covers built-in, extension, and custom tools on
                // current Pi releases. Disable all discovered prompt/code
                // resources as a second boundary, and ignore project-local
                // configuration so a repository cannot weaken the run.
                args.extend([
                    "--no-tools",
                    "--no-extensions",
                    "--no-skills",
                    "--no-prompt-templates",
                    "--no-context-files",
                    "--no-approve",
                ]);
            }
            HeadlessCommand {
                binary: "pi".into(),
                args,
                trailing: vec![],
                envs: vec![],
            }
        }
        // Built but never spawned yet: `refuse_unsupported_harness` stops
        // every Antigravity run (see ANTIGRAVITY_HEADLESS_UNSUPPORTED).
        AgentKind::Antigravity => HeadlessCommand {
            binary: crate::antigravity::BINARY.into(),
            args: vec![
                "-p",
                "--disable-slash-commands",
                "--output-format",
                "text",
                "--settings",
                if restricted {
                    ANTIGRAVITY_RESTRICTED_SETTINGS
                } else {
                    ANTIGRAVITY_ASK_FIRST_SETTINGS
                },
            ],
            trailing: vec![],
            envs: vec![],
        },
    }
}

/// Commands used when the model must investigate a repository without being
/// able to alter it.
/// Positive per-harness check that a [`HeadlessCommand`] can only read the
/// repository. Deliberately conservative: absence of an explicit restriction
/// counts as *not* read-only, because e.g. Claude with no `--tools` flag runs
/// its full default toolset (Bash/Edit/Write). Backs the `run_investigation`
/// `debug_assert` and its test.
fn headless_command_is_read_only(harness: &AgentKind, cmd: &HeadlessCommand) -> bool {
    let value_after = |flag: &str| -> Option<&str> {
        cmd.args
            .iter()
            .position(|a| *a == flag)
            .and_then(|i| cmd.args.get(i + 1))
            .copied()
    };
    let no_loose_permission = !cmd.args.windows(2).any(|w| {
        w[0] == "--permission-mode" && matches!(w[1], "acceptEdits" | "bypassPermissions")
    });
    let read_only_tools = |list: &str, allowed: &[&str]| {
        list.split([',', ' '])
            .filter(|t| !t.is_empty())
            .all(|t| allowed.iter().any(|a| a.eq_ignore_ascii_case(t)))
    };
    match harness {
        AgentKind::Claude => {
            cmd.args.contains(&"--safe-mode")
                && value_after("--tools")
                    .is_some_and(|t| read_only_tools(t, &["read", "glob", "grep"]))
                && no_loose_permission
        }
        // Codex's headless command is an ephemeral read-only sandbox.
        AgentKind::Codex => value_after("--sandbox") == Some("read-only"),
        AgentKind::Opencode => {
            cmd.args.contains(&"--pure")
                && cmd.envs.iter().any(|(k, v)| {
                    *k == "OPENCODE_PERMISSION"
                        && (*v == OPENCODE_READ_ONLY_PERMISSION
                            || *v == OPENCODE_RESTRICTED_PERMISSION)
                })
        }
        AgentKind::Pi => {
            (cmd.args.contains(&"--no-tools")
                || value_after("--tools")
                    .is_some_and(|t| read_only_tools(t, &["read", "grep", "find", "ls"])))
                && cmd.args.contains(&"--no-approve")
        }
        // Repository hooks still run, so no agy command counts as read-only.
        AgentKind::Antigravity => false,
    }
}

/// MCP tools a read-only Claude pass may call, as written in the **global**
/// AMF config (`plan_interview_mcp`). Never read from a repository's
/// `amf.json`: an MCP config names programs to execute, which is exactly
/// what the headless isolation flags exist to keep a repository from
/// supplying.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadlessMcpConfig {
    /// Optional absolute (or `~/`-relative) path to an MCP servers JSON file,
    /// in the `{"mcpServers": {...}}` shape Claude Code's `.mcp.json` uses.
    /// Not needed for claude.ai connectors or servers added with
    /// `claude mcp add`, which load on their own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    /// Exact MCP tool names the pass may call, e.g.
    /// `mcp__claude_ai_Asana__get_task`. Wildcards are rejected so a
    /// server's write tools can only be reached by naming them.
    pub allowed_tools: Vec<String>,
}

/// A [`HeadlessMcpConfig`] that passed [`HeadlessMcpConfig::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessMcp {
    pub config: Option<std::path::PathBuf>,
    pub allowed_tools: Vec<String>,
}

impl HeadlessMcpConfig {
    /// Check every tool name and resolve the optional config path. The path
    /// must be absolute after `~/` expansion — a relative one would resolve
    /// against the feature workdir, i.e. a file the repository controls.
    pub fn validate(&self) -> std::result::Result<HeadlessMcp, String> {
        if self.allowed_tools.is_empty() {
            return Err("plan_interview_mcp.allowed_tools is empty".into());
        }
        if let Some(bad) = self
            .allowed_tools
            .iter()
            .find(|tool| !is_exact_mcp_tool_name(tool))
        {
            return Err(format!(
                "plan_interview_mcp.allowed_tools entry {bad:?} is not an exact MCP tool name \
                 (expected mcp__<server>__<tool>, no wildcards)"
            ));
        }
        let config = match self.config.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(raw) => {
                let path = match raw.strip_prefix("~/") {
                    Some(rest) => dirs::home_dir()
                        .ok_or("cannot expand ~ in plan_interview_mcp.config")?
                        .join(rest),
                    None => std::path::PathBuf::from(raw),
                };
                if !path.is_absolute() {
                    return Err(format!(
                        "plan_interview_mcp.config must be an absolute path, got {raw}"
                    ));
                }
                if !path.is_file() {
                    return Err(format!(
                        "MCP config {} is not a readable file",
                        path.display()
                    ));
                }
                Some(path)
            }
        };
        Ok(HeadlessMcp {
            config,
            allowed_tools: self.allowed_tools.clone(),
        })
    }
}

/// `mcp__<server>__<tool>` with only `[A-Za-z0-9_-]` — no `*`, commas,
/// spaces, or parenthesised rule syntax that could widen the allow list.
fn is_exact_mcp_tool_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("mcp__") else {
        return false;
    };
    let Some((server, tool)) = rest.split_once("__") else {
        return false;
    };
    !server.is_empty()
        && !tool.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Makes a `-p` run wait for claude.ai connectors before its first turn.
/// Without it Claude Code connects them "fully async (nonblocking)" and a
/// headless run races them — measured against 2.1.282, roughly half of runs
/// started with no connector tools at all; with it, every run had them.
/// Undocumented upstream, so re-verify on a Claude Code upgrade.
const CLAUDE_MCP_BLOCKING_ENV: (&str, &str) = ("MCP_CONNECTION_NONBLOCKING", "false");

/// Claude's read-only command with the user's MCP tools available.
///
/// `--safe-mode` cannot be used here: verified against Claude Code 2.1.282,
/// it drops *every* MCP server, including claude.ai connectors and one
/// passed via `--mcp-config`. `--strict-mcp-config` is out too, because it
/// also drops claude.ai connectors. The isolation is rebuilt from
/// `--setting-sources ""` instead, verified against a repository carrying a
/// `PreToolUse`/`SessionStart` hook and its own `.mcp.json`: it ignores
/// user/project/local settings files, so no repository hook, permission
/// allow-rule, or `.mcp.json` approval loads, and the repository's server
/// never starts. Also verified on 2.1.282, against a control run without the
/// flag that loaded all three: the repository's `CLAUDE.md`, `.claude/skills/`,
/// and `.claude/agents/` do not load either. What still reaches the model is
/// repository text *as data* — files it opens with `Read`, and the prompt's
/// own `repository_context` excerpt — never as instructions. `--tools` caps the built-in tools to read-only ones but
/// does **not** gate MCP tools — every connected tool is visible — so
/// `dontAsk` plus the exact `--allowedTools` list is what keeps unlisted MCP
/// tools from running.
fn claude_mcp_read_only_args(mcp: &HeadlessMcp) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--output-format",
        "text",
        "--setting-sources",
        "",
        "--tools",
        "Read,Glob,Grep",
        "--permission-mode",
        "dontAsk",
        "--no-session-persistence",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    if let Some(config) = &mcp.config {
        args.push("--mcp-config".into());
        args.push(config.to_string_lossy().into_owned());
    }
    // One comma-joined value: the flag is variadic, and a single token keeps
    // it from swallowing whatever argument follows.
    args.push("--allowedTools".into());
    args.push(mcp.allowed_tools.join(","));
    args
}

/// The positive read-only check for [`claude_mcp_read_only_args`], mirroring
/// [`headless_command_is_read_only`]'s Claude arm with `--setting-sources ""`
/// standing in for `--safe-mode`.
fn claude_mcp_args_are_read_only(args: &[String]) -> bool {
    let value_after = |flag: &str| -> Option<&str> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    };
    let has = |flag: &str| args.iter().any(|a| a == flag);
    value_after("--setting-sources") == Some("")
        && value_after("--tools").is_some_and(|tools| {
            tools
                .split(',')
                .all(|t| ["Read", "Glob", "Grep"].contains(&t))
        })
        && value_after("--permission-mode") == Some("dontAsk")
        && value_after("--allowedTools")
            .is_some_and(|tools| tools.split(',').all(is_exact_mcp_tool_name))
        && !has("--dangerously-skip-permissions")
}

fn read_only_command_for(harness: &AgentKind) -> Result<HeadlessCommand> {
    match harness {
        AgentKind::Claude => Ok(HeadlessCommand {
            binary: crate::claude::ClaudeLauncher::resolve_binary(),
            args: vec![
                "-p",
                "--output-format",
                "text",
                "--safe-mode",
                "--tools",
                "Read,Glob,Grep",
                "--permission-mode",
                "dontAsk",
                "--no-session-persistence",
            ],
            trailing: vec![],
            envs: vec![],
        }),
        // Codex's ordinary headless command is already an ephemeral read-only
        // sandbox, so the same command is the investigation contract.
        AgentKind::Codex => Ok(command_for(harness, false)),
        AgentKind::Opencode => Ok(HeadlessCommand {
            binary: "opencode".into(),
            args: vec!["run", "--pure"],
            trailing: vec![],
            envs: vec![("OPENCODE_PERMISSION", OPENCODE_READ_ONLY_PERMISSION)],
        }),
        AgentKind::Pi => Ok(HeadlessCommand {
            binary: "pi".into(),
            args: vec![
                "-p",
                "--no-session",
                "--tools",
                "read,grep,find,ls",
                "--no-extensions",
                "--no-skills",
                "--no-prompt-templates",
                "--no-context-files",
                "--no-approve",
            ],
            trailing: vec![],
            envs: vec![],
        }),
        AgentKind::Antigravity => anyhow::bail!(ANTIGRAVITY_HEADLESS_UNSUPPORTED),
    }
}

#[cfg(test)]
mod untrusted_root_tests {
    use super::*;

    #[test]
    fn unrestricted_runs_are_refused_inside_untrusted_roots_only() {
        let roots = vec![std::path::PathBuf::from("/code/hostile")];
        let open = command_for(&AgentKind::Claude, false);
        let restricted = command_for(&AgentKind::Claude, true);
        let inside = Path::new("/code/hostile/.worktrees/f");
        let outside = Path::new("/code/mine");

        let err = refuse_unrestricted_in(&roots, &AgentKind::Claude, &open, inside)
            .unwrap_err()
            .to_string();
        assert!(err.contains("runs in a container"), "{err}");
        refuse_unrestricted_in(&roots, &AgentKind::Claude, &open, outside).unwrap();
        // Isolated, no-tools runs stay available: nothing of the repo runs.
        refuse_unrestricted_in(&roots, &AgentKind::Claude, &restricted, inside).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::limits::{in_flight_headless_runs, lock_lease_tests, wait_for_in_flight};

    #[test]
    fn explanation_path_admission_returns_an_absolute_executable_without_launching() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let binary = dir.path().join("claude");
        crate::resources::test_support::write_executable_script(
            &binary,
            r#"#!/bin/sh
touch "$(dirname "$0")/must-not-run"
"#,
        );
        let relative = dir
            .path()
            .strip_prefix(std::env::current_dir().unwrap())
            .unwrap();
        let selected = claude_in_paths([relative.to_path_buf()]).unwrap();
        assert!(selected.is_absolute());
        assert_eq!(selected, binary.canonicalize().unwrap());
        assert!(!dir.path().join("must-not-run").exists());
        assert_eq!(claude_in_paths([dir.path().join("missing")]), None);
    }

    #[test]
    fn bounded_explanation_uses_the_exact_ready_binary_and_restricted_arguments() {
        let _guard = lock_lease_tests();
        let dir = tempfile::tempdir().unwrap();
        let candidate = dir.path().join("selected");
        let fallback = dir.path().join("fallback");
        crate::resources::test_support::write_executable_script(
            &candidate,
            r#"#!/bin/sh
printf '%s\n' "$1" >> calls
if [ "$1" = --version ]; then echo fixture-version; exit; fi
printf '%s\n' "$@" > args
cat > prompt
printf 'ready answer'
"#,
        );
        crate::resources::test_support::write_executable_script(
            &fallback,
            r#"#!/bin/sh
touch unexpected-fallback
exit 1
"#,
        );
        assert!(executable_candidate(&candidate));
        assert!(
            !dir.path().join("calls").exists(),
            "Metadata admission must launch no process"
        );
        let answer = run_edit_explanation_resolving(
            dir.path(),
            "exact approved prompt",
            ModelSel::new(Some("configured-model"), Some(ReasoningLevel::High)),
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Duration::from_secs(5),
            |available| {
                assert!(available(&candidate));
                ExplanationBinary {
                    selected: candidate.to_string_lossy().into_owned(),
                    fallback: Some(fallback),
                }
            },
        )
        .unwrap();
        assert_eq!(answer, "ready answer");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("calls")).unwrap(),
            "--version
-p
"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("prompt")).unwrap(),
            "exact approved prompt"
        );
        let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args.contains(
            "--safe-mode
--tools

"
        ));
        assert!(args.contains("--no-session-persistence"));
        assert!(args.contains(
            "--model
configured-model
--effort
high"
        ));
        assert!(!dir.path().join("unexpected-fallback").exists());
        assert_eq!(
            claude_command("owned".into(), false).args,
            ["-p", "--output-format", "text"]
        );
    }

    #[test]
    fn bounded_explanation_version_timeout_keeps_lease_until_reap_and_never_falls_back() {
        let _guard = lock_lease_tests();
        let baseline = wait_for_in_flight(0);
        let unrelated = crate::resources::test_support::TestChild::new(
            Command::new("sleep").arg("30").spawn().unwrap(),
        );
        let dir = tempfile::tempdir().unwrap();
        let stalled = dir.path().join("stalled-version");
        let fallback = dir.path().join("fallback");
        crate::resources::test_support::write_executable_script(
            &stalled,
            r#"#!/bin/sh
trap '' TERM
echo $$ > version.pid
sleep 30 & wait
"#,
        );
        crate::resources::test_support::write_executable_script(
            &fallback,
            r#"#!/bin/sh
touch unexpected-fallback
echo fallback-version
"#,
        );
        let error = run_edit_explanation_resolving(
            dir.path(),
            "never sent",
            ModelSel::default(),
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Duration::from_millis(120),
            |available| {
                assert!(!available(&stalled));
                ExplanationBinary {
                    selected: "claude".into(),
                    fallback: Some(fallback),
                }
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error}");
        assert!(!dir.path().join("unexpected-fallback").exists());
        let pid: i64 = std::fs::read_to_string(dir.path().join("version.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            in_flight_headless_runs() > baseline,
            "The ignored SIGTERM still owns a lease"
        );
        assert!(wait_for_exit(pid, 5));
        assert_eq!(wait_for_in_flight(baseline), baseline);
        assert!(crate::resources::procs::pid_alive(unrelated.id() as i64));
    }

    #[test]
    fn bounded_explanation_cancels_version_parent_with_descendant_held_pipes() {
        let _guard = lock_lease_tests();
        let baseline = wait_for_in_flight(0);
        let dir = tempfile::tempdir().unwrap();
        let candidate = dir.path().join("version-descendant");
        let fallback = dir.path().join("fallback");
        crate::resources::test_support::write_executable_script(
            &candidate,
            r#"#!/bin/sh
echo $$ > version.pid
sleep 30 &
echo $! > descendant.pid
exit 0
"#,
        );
        crate::resources::test_support::write_executable_script(
            &fallback,
            r#"#!/bin/sh
touch unexpected-fallback
echo fallback-version
"#,
        );
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let token = cancelled.clone();
        let marker = dir.path().join("descendant.pid");
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !marker.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let error = run_edit_explanation_resolving(
            dir.path(),
            "never sent",
            ModelSel::default(),
            &cancelled,
            std::time::Duration::from_secs(5),
            |available| {
                assert!(!available(&candidate));
                ExplanationBinary {
                    selected: "claude".into(),
                    fallback: Some(fallback),
                }
            },
        )
        .unwrap_err();
        canceller.join().unwrap();
        assert!(error.to_string().contains("cancelled"), "{error}");
        assert!(!dir.path().join("unexpected-fallback").exists());
        let pid: i64 = std::fs::read_to_string(dir.path().join("version.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(wait_for_exit(pid, 5));
        assert_eq!(wait_for_in_flight(baseline), baseline);
    }

    #[test]
    fn bounded_explanation_version_output_limits_try_only_the_owned_fallback() {
        let _guard = lock_lease_tests();
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("fallback");
        crate::resources::test_support::write_executable_script(
            &fallback,
            r#"#!/bin/sh
printf '%s\n' "$1" >> fallback-calls
if [ "$1" = --version ]; then echo fixture-version; else cat >/dev/null; echo fallback-answer; fi
"#,
        );
        for stream in ["", " >&2"] {
            let candidate = dir.path().join("noisy-version");
            crate::resources::test_support::write_executable_script(
                &candidate,
                &format!(
                    r#"#!/bin/sh
head -c 32768 /dev/zero | tr '\000' x{stream}
"#
                ),
            );
            let answer = run_edit_explanation_resolving(
                dir.path(),
                "exact",
                ModelSel::default(),
                &std::sync::atomic::AtomicBool::new(false),
                std::time::Duration::from_secs(5),
                |available| {
                    assert!(!available(&candidate));
                    ExplanationBinary {
                        selected: "claude".into(),
                        fallback: Some(fallback.clone()),
                    }
                },
            )
            .unwrap();
            assert_eq!(answer, "fallback-answer");
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("fallback-calls")).unwrap(),
            "--version
-p
--version
-p
"
        );
    }

    #[test]
    fn bounded_explanation_discovers_and_runs_with_one_total_budget() {
        let _guard = lock_lease_tests();
        let dir = tempfile::tempdir().unwrap();
        let candidate = dir.path().join("shared-budget");
        crate::resources::test_support::write_executable_script(
            &candidate,
            r#"#!/bin/sh
if [ "$1" = --version ]; then sleep 1; echo version; else touch ai-started; cat >/dev/null; sleep 2.5; echo late-answer; fi
"#,
        );
        let result = run_edit_explanation_resolving(
            dir.path(),
            "approved",
            ModelSel::default(),
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Duration::from_secs(3),
            |available| {
                assert!(available(&candidate));
                ExplanationBinary {
                    selected: candidate.to_string_lossy().into_owned(),
                    fallback: None,
                }
            },
        );
        assert!(result.unwrap_err().to_string().contains("timed out"));
        assert!(dir.path().join("ai-started").exists());
        // Each phase fits three seconds alone; their combined time does not.
        // A fresh execution budget would incorrectly return late-answer.
    }

    #[test]
    fn bounded_pipe_retries_interrupted_reads_and_retains_only_the_limit() {
        struct InterruptedOnce {
            interrupted: bool,
            bytes: std::io::Cursor<Vec<u8>>,
        }
        impl Read for InterruptedOnce {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                self.bytes.read(buffer)
            }
        }
        let overflow = std::sync::atomic::AtomicBool::new(false);
        let bytes = read_bounded_pipe(
            InterruptedOnce {
                interrupted: false,
                bytes: std::io::Cursor::new(b"abcdef".to_vec()),
            },
            4,
            &overflow,
        )
        .unwrap();
        assert_eq!(bytes, b"abcd");
        assert!(overflow.load(std::sync::atomic::Ordering::Relaxed));
        let overflow = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(
            read_bounded_pipe(&b"abcd"[..], 4, &overflow).unwrap(),
            b"abcd"
        );
        assert!(!overflow.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn bounded_explanation_drains_both_streams_and_reports_each_overflow() {
        let _guard = lock_lease_tests();
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("receiver");
        for (stdout_bytes, stderr_bytes, expected) in [
            (80000, 80000, None),
            (160000, 80000, Some("limit")),
            (80000, 160000, Some("limit")),
        ] {
            crate::resources::test_support::write_executable_script(
                &executable,
                &format!(
                    "#!/bin/sh\n(head -c {stdout_bytes} /dev/zero | tr '\\000' x) &\n(head -c {stderr_bytes} /dev/zero | tr '\\000' e >&2) &\ncat >/dev/null\nwait\n"
                ),
            );
            let spec = HeadlessCommand {
                binary: executable.to_string_lossy().into_owned(),
                args: vec![],
                trailing: vec![],
                envs: vec![],
            };
            let result = run_cancellable_command_with_options(
                &AgentKind::Claude,
                &spec,
                dir.path(),
                &"prompt".repeat(50000),
                ModelSel::default(),
                CancellableOptions {
                    cancelled: &std::sync::atomic::AtomicBool::new(false),
                    timeout: std::time::Duration::from_secs(5),
                    limits: Some((100000, 100000)),
                },
            );
            if let Some(message) = expected {
                assert!(result.unwrap_err().to_string().contains(message));
            } else {
                assert_eq!(result.unwrap().len(), stdout_bytes);
            }
        }
    }

    #[test]
    fn bounded_explanation_deadline_covers_blocked_stdin_and_descendant_pipes() {
        let _guard = lock_lease_tests();
        for script in ["sleep 30", "sleep 30 & exit 0"] {
            let spec = HeadlessCommand {
                binary: "sh".into(),
                args: vec!["-c", script],
                trailing: vec![],
                envs: vec![],
            };
            let result = run_cancellable_command_with_options(
                &AgentKind::Claude,
                &spec,
                Path::new("/tmp"),
                &"blocked prompt".repeat(50000),
                ModelSel::default(),
                CancellableOptions {
                    cancelled: &std::sync::atomic::AtomicBool::new(false),
                    timeout: std::time::Duration::from_millis(70),
                    limits: Some((1000, 1000)),
                },
            );
            assert!(result.unwrap_err().to_string().contains("timed out"));
        }
    }

    #[test]
    fn review_question_commands_keep_each_harness_read_only_and_pipe_the_prompt() {
        let _guard = lock_lease_tests();
        let dir = tempfile::TempDir::new().unwrap();
        let executable = dir.path().join("mock-harness");
        crate::resources::test_support::write_executable_script(
            &executable,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > args\nprintf '%s' \"$OPENCODE_PERMISSION\" > permission\ncat > prompt\nprintf 'mock answer'\n",
        );
        for harness in [
            AgentKind::Claude,
            AgentKind::Codex,
            AgentKind::Opencode,
            AgentKind::Pi,
        ] {
            let mut spec = read_only_command_for(&harness).unwrap();
            assert!(headless_command_is_read_only(&harness, &spec));
            spec.binary = executable.to_str().unwrap().into();
            let result = run_cancellable_command(
                &harness,
                &spec,
                dir.path(),
                "find the unchanged helper",
                ModelSel::default(),
                &std::sync::atomic::AtomicBool::new(false),
                std::time::Duration::from_secs(5),
            )
            .unwrap();
            assert_eq!(result, "mock answer");
            assert_eq!(
                std::fs::read_to_string(dir.path().join("prompt")).unwrap(),
                "find the unchanged helper"
            );
            let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
            match harness {
                AgentKind::Claude => {
                    assert!(args.contains("--safe-mode"));
                    assert!(args.contains("Read,Glob,Grep"));
                }
                AgentKind::Codex => {
                    assert!(args.contains("--sandbox\nread-only"));
                    assert!(args.contains("--ephemeral"));
                }
                AgentKind::Opencode => {
                    assert!(args.contains("--pure"));
                    assert_eq!(
                        std::fs::read_to_string(dir.path().join("permission")).unwrap(),
                        OPENCODE_READ_ONLY_PERMISSION
                    );
                }
                AgentKind::Pi => {
                    assert!(args.contains("read,grep,find,ls"));
                    assert!(args.contains("--no-extensions"));
                }
                AgentKind::Antigravity => unreachable!("not in the harness list above"),
            }
        }
    }

    /// agy always loads the workspace's `.agents/hooks.json`, so until a run
    /// can be isolated from repository configuration no Antigravity headless
    /// run may start, whatever entry point or command it comes through.
    #[test]
    fn antigravity_headless_runs_are_refused_before_spawning() {
        let _guard = lock_lease_tests();
        let dir = tempfile::TempDir::new().unwrap();
        let marker = dir.path().join("spawned");
        let executable = dir.path().join("mock-agy");
        crate::resources::test_support::write_executable_script(
            &executable,
            &format!("#!/bin/sh\ntouch '{}'\nprintf 'answer'\n", marker.display()),
        );
        let harness = AgentKind::Antigravity;
        assert!(HeadlessRunner::check_available(&harness).is_err());
        assert!(!supports_headless_interview(&harness));
        assert!(read_only_command_for(&harness).is_err());
        for restricted in [false, true] {
            let mut spec = command_for(&harness, restricted);
            assert!(!headless_command_is_read_only(&harness, &spec));
            spec.binary = executable.to_str().unwrap().into();
            let err = run_command(&harness, &spec, dir.path(), "hi", ModelSel::default())
                .unwrap_err()
                .to_string();
            assert!(err.contains("Antigravity"), "{err}");
            let err = run_cancellable_command(
                &harness,
                &spec,
                dir.path(),
                "hi",
                ModelSel::default(),
                &std::sync::atomic::AtomicBool::new(false),
                std::time::Duration::from_secs(5),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("Antigravity"), "{err}");
        }
        assert!(!marker.exists(), "an Antigravity headless run was spawned");
    }

    #[test]
    fn antigravity_commands_never_use_agys_auto_mode() {
        for restricted in [false, true] {
            let spec = command_for(&AgentKind::Antigravity, restricted);
            let at = spec.args.iter().position(|a| *a == "--settings").unwrap();
            let settings: serde_json::Value = serde_json::from_str(spec.args[at + 1]).unwrap();
            assert_eq!(settings["agentMode"], "");
            if restricted {
                let deny = settings["permissions"]["deny"].as_array().unwrap();
                for rule in [
                    "read_file(*)",
                    "write_file(*)",
                    "edit_file(*)",
                    "command(*)",
                ] {
                    assert!(deny.iter().any(|r| r == rule), "missing {rule}");
                }
            }
        }
    }

    #[test]
    fn review_question_timeout_and_cancellation_release_only_their_child() {
        struct UnrelatedChild(std::process::Child);
        impl Drop for UnrelatedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let _guard = lock_lease_tests();
        let mut unrelated = UnrelatedChild(Command::new("sleep").arg("30").spawn().unwrap());
        let baseline = wait_for_in_flight(0);
        let spec = HeadlessCommand {
            binary: "sh".into(),
            args: vec!["-c", "sleep 30 & wait"],
            trailing: vec![],
            envs: vec![],
        };
        let result = run_cancellable_command(
            &AgentKind::Claude,
            &spec,
            Path::new("/tmp"),
            "question",
            ModelSel::default(),
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Duration::from_millis(50),
        );
        assert!(result.unwrap_err().to_string().contains("timed out"));
        assert_eq!(wait_for_in_flight(baseline), baseline);
        assert!(unrelated.0.try_wait().unwrap().is_none());
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let token = cancelled.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let result = run_cancellable_command(
            &AgentKind::Claude,
            &spec,
            Path::new("/tmp"),
            "question",
            ModelSel::default(),
            &cancelled,
            std::time::Duration::from_secs(5),
        );
        canceller.join().unwrap();
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(wait_for_in_flight(baseline), baseline);
        assert!(unrelated.0.try_wait().unwrap().is_none());
    }

    #[test]
    fn review_question_launch_exit_and_empty_output_failures_are_actionable() {
        let _guard = lock_lease_tests();
        for (binary, args, expected) in [
            ("amf-no-question-harness", vec![], "Could not launch"),
            (
                "sh",
                vec!["-c", "cat >/dev/null; echo failure >&2; exit 1"],
                "failure",
            ),
            ("sh", vec!["-c", "cat >/dev/null"], "empty answer"),
        ] {
            let spec = HeadlessCommand {
                binary: binary.into(),
                args,
                trailing: vec![],
                envs: vec![],
            };
            let error = run_cancellable_command(
                &AgentKind::Claude,
                &spec,
                Path::new("/tmp"),
                "question",
                ModelSel::default(),
                &std::sync::atomic::AtomicBool::new(false),
                std::time::Duration::from_secs(5),
            )
            .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn a_failed_headless_spawn_releases_its_lease() {
        let _guard = lock_lease_tests();
        // Wait for any lease leaked by an earlier test to drain before reading
        // the baseline. A run abandoned elsewhere in the suite (closing the
        // changeset-overview modal, say) keeps its lease for
        // `ABANDONED_RUN_GRACE` past the end of that test, so capturing the
        // count directly can record a baseline that then falls away underneath
        // the assertion below.
        let base = wait_for_in_flight(0);
        let spec = HeadlessCommand {
            binary: "amf-no-such-headless-binary".into(),
            args: vec!["-p"],
            trailing: vec![],
            envs: vec![],
        };
        let result = run_command(
            &AgentKind::Claude,
            &spec,
            std::path::Path::new("/tmp"),
            "prompt",
            ModelSel::default(),
        );
        assert!(result.is_err(), "spawn of a missing binary must fail");
        assert_eq!(wait_for_in_flight(base), base);
    }

    /// Poll until `pid` is gone, or give up after `secs`.
    fn wait_for_exit(pid: i64, secs: u64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            if !crate::resources::procs::pid_alive(pid) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        !crate::resources::procs::pid_alive(pid)
    }

    #[test]
    fn dropping_an_abandoned_leased_child_kills_the_run_and_releases_its_lease() {
        let _guard = lock_lease_tests();
        // Stands in for a poll-driven run (walkthrough, co-review) that the
        // reviewer walks away from before it finishes. `& wait` gives it a
        // child of its own, the way a real harness has subprocesses: a kill
        // that only reached the top process would leave that behind.
        // Wait for any lease leaked by an earlier test to drain before reading
        // the baseline. A run abandoned elsewhere in the suite (closing the
        // changeset-overview modal, say) keeps its lease for
        // `ABANDONED_RUN_GRACE` past the end of that test, so capturing the
        // count directly can record a baseline that then falls away underneath
        // the assertion below.
        let base = wait_for_in_flight(0);
        let child = Command::new("sh")
            .args(["-c", "sleep 30 & wait"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("sh should be available");
        let pid = child.id() as i64;
        let mut leased = LeasedChild::new(child);
        assert!(in_flight_headless_runs() > base);
        assert!(leased.try_wait().expect("try_wait").is_none());
        // Let the shell fork before the tree is walked.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let tree =
            crate::resources::procs::process_tree(&crate::resources::procs::list_processes(), pid);
        assert!(tree.len() > 1, "expected a subprocess, got {tree:?}");

        drop(leased);

        // The process is really gone, not merely detached and uncounted.
        for pid in &tree {
            assert!(
                wait_for_exit(*pid, 10),
                "pid {pid} survived the abandoned run"
            );
        }
        // And the slot comes back only once it is.
        assert_eq!(wait_for_in_flight(base), base);
    }

    #[test]
    fn dropping_a_finished_leased_child_reaps_it_without_a_kill() {
        let _guard = lock_lease_tests();
        // Wait for any lease leaked by an earlier test to drain before reading
        // the baseline. A run abandoned elsewhere in the suite (closing the
        // changeset-overview modal, say) keeps its lease for
        // `ABANDONED_RUN_GRACE` past the end of that test, so capturing the
        // count directly can record a baseline that then falls away underneath
        // the assertion below.
        let base = wait_for_in_flight(0);
        let child = Command::new("true")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("true should be available");
        let pid = child.id() as i64;
        let leased = LeasedChild::new(child);
        // Give it time to exit. Nothing has reaped it, so it is a zombie and
        // still answers `kill(pid, 0)`.
        std::thread::sleep(std::time::Duration::from_millis(200));

        drop(leased);

        // Dropping reaps it. `Child`'s own drop would have left the zombie
        // behind, which is the other half of what it does not do for us.
        assert!(wait_for_exit(pid, 5), "pid {pid} was never reaped");
        assert_eq!(wait_for_in_flight(base), base);
    }

    #[test]
    fn collecting_a_leased_child_releases_its_lease() {
        let _guard = lock_lease_tests();
        // Wait for any lease leaked by an earlier test to drain before reading
        // the baseline. A run abandoned elsewhere in the suite (closing the
        // changeset-overview modal, say) keeps its lease for
        // `ABANDONED_RUN_GRACE` past the end of that test, so capturing the
        // count directly can record a baseline that then falls away underneath
        // the assertion below.
        let base = wait_for_in_flight(0);
        let child = Command::new("true")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("true should be available");
        let leased = LeasedChild::new(child);
        assert!(in_flight_headless_runs() > base);

        let output = leased.wait_with_output().expect("wait_with_output");
        assert!(output.status.success());
        assert_eq!(wait_for_in_flight(base), base);
    }

    #[test]
    fn every_agent_harness_has_a_headless_command() {
        let claude = command_for(&AgentKind::Claude, false);
        assert!(!claude.binary.is_empty());
        assert_eq!(claude.args, ["-p", "--output-format", "text"]);

        assert_eq!(
            command_for(&AgentKind::Codex, false),
            HeadlessCommand {
                binary: "codex".into(),
                args: vec![
                    "exec",
                    "--sandbox",
                    "read-only",
                    "--ephemeral",
                    "--skip-git-repo-check",
                    "--color",
                    "never",
                ],
                trailing: vec!["-"],
                envs: vec![],
            }
        );
        assert_eq!(
            command_for(&AgentKind::Opencode, false),
            HeadlessCommand {
                binary: "opencode".into(),
                args: vec!["run"],
                trailing: vec![],
                envs: vec![],
            }
        );
        assert_eq!(
            command_for(&AgentKind::Pi, false),
            HeadlessCommand {
                binary: "pi".into(),
                args: vec!["-p", "--no-session"],
                trailing: vec![],
                envs: vec![],
            }
        );
    }

    #[test]
    fn restricted_harnesses_deny_repo_configurable_tool_access() {
        let claude = command_for(&AgentKind::Claude, true);
        assert!(claude.args.contains(&"--safe-mode"));
        let tools_idx = claude
            .args
            .iter()
            .position(|arg| *arg == "--tools")
            .expect("--tools flag present");
        assert_eq!(claude.args[tools_idx + 1], "");

        let opencode = command_for(&AgentKind::Opencode, true);
        assert!(opencode.args.contains(&"--pure"));
        assert_eq!(
            opencode.envs,
            [("OPENCODE_PERMISSION", OPENCODE_RESTRICTED_PERMISSION)]
        );

        // Codex is already sandboxed unconditionally; restricted is a no-op.
        assert_eq!(
            command_for(&AgentKind::Codex, true),
            command_for(&AgentKind::Codex, false)
        );

        let pi = command_for(&AgentKind::Pi, true);
        for flag in [
            "--no-tools",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
            "--no-approve",
        ] {
            assert!(pi.args.contains(&flag), "restricted Pi lacks {flag}");
        }
    }

    #[test]
    fn read_only_commands_allow_inspection_without_edit_or_shell_tools() {
        let claude = read_only_command_for(&AgentKind::Claude).unwrap();
        assert!(claude.args.contains(&"--safe-mode"));
        let tools_idx = claude
            .args
            .iter()
            .position(|arg| *arg == "--tools")
            .unwrap();
        assert_eq!(claude.args[tools_idx + 1], "Read,Glob,Grep");
        assert!(claude.args.contains(&"dontAsk"));

        let codex = read_only_command_for(&AgentKind::Codex).unwrap();
        let sandbox_idx = codex
            .args
            .iter()
            .position(|arg| *arg == "--sandbox")
            .unwrap();
        assert_eq!(codex.args[sandbox_idx + 1], "read-only");

        let opencode = read_only_command_for(&AgentKind::Opencode).unwrap();
        assert!(opencode.args.contains(&"--pure"));
        assert_eq!(
            opencode.envs,
            [("OPENCODE_PERMISSION", OPENCODE_READ_ONLY_PERMISSION)]
        );

        let pi = read_only_command_for(&AgentKind::Pi).unwrap();
        let tools_idx = pi.args.iter().position(|arg| *arg == "--tools").unwrap();
        assert_eq!(pi.args[tools_idx + 1], "read,grep,find,ls");
        assert!(
            !pi.args
                .iter()
                .any(|arg| matches!(*arg, "bash" | "edit" | "write"))
        );
        assert!(pi.args.contains(&"--no-extensions"));
        assert!(pi.args.contains(&"--no-approve"));
    }

    /// The PR-triage "Investigate" contract: `run_investigation`'s command is
    /// read-only for every harness, and the predicate that guards it is not
    /// vacuous — a tool-enabled command fails it.
    #[test]
    fn investigation_headless_command_is_read_only_for_every_harness() {
        for harness in [
            AgentKind::Claude,
            AgentKind::Codex,
            AgentKind::Opencode,
            AgentKind::Pi,
        ] {
            let spec = read_only_command_for(&harness).unwrap();
            assert!(
                headless_command_is_read_only(&harness, &spec),
                "{harness:?} read-only command is not recognised as read-only"
            );
        }

        // Sanity: the *unrestricted* Claude command (no `--tools` cap → full
        // default toolset) is correctly rejected, so the check has teeth.
        assert!(!headless_command_is_read_only(
            &AgentKind::Claude,
            &command_for(&AgentKind::Claude, false)
        ));
        // ...and a hand-built command that re-enables editing is rejected too.
        let loosened = HeadlessCommand {
            binary: "claude".into(),
            args: vec![
                "-p",
                "--safe-mode",
                "--tools",
                "Read,Edit,Bash",
                "--permission-mode",
                "acceptEdits",
            ],
            trailing: vec![],
            envs: vec![],
        };
        assert!(!headless_command_is_read_only(
            &AgentKind::Claude,
            &loosened
        ));
    }

    #[test]
    fn runner_pipes_the_prompt_over_stdin() {
        let spec = HeadlessCommand {
            binary: "sh".into(),
            args: vec!["-c", "read input; printf 'received:%s' \"$input\""],
            trailing: vec![],
            envs: vec![],
        };
        let output = run_command(
            &AgentKind::Codex,
            &spec,
            Path::new("/tmp"),
            "hello",
            ModelSel::default(),
        )
        .expect("fake headless command should succeed");
        assert_eq!(output, "received:hello");
    }

    #[test]
    fn runner_failure_names_the_provider_and_preserves_stderr() {
        let spec = HeadlessCommand {
            binary: "sh".into(),
            args: vec!["-c", "printf 'quota exhausted' >&2; exit 9"],
            trailing: vec![],
            envs: vec![],
        };
        // Large enough that the early exit also breaks the stdin writer. The
        // provider's stderr must win over that secondary pipe error.
        let prompt = "x".repeat(1_000_000);
        let error = run_command(
            &AgentKind::Opencode,
            &spec,
            Path::new("/tmp"),
            &prompt,
            ModelSel::default(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("Opencode headless command failed"));
        assert!(error.contains("quota exhausted"));
    }

    #[test]
    fn cancelling_a_jsonl_review_reaps_its_process_group_and_releases_the_lease() {
        let _guard = lock_lease_tests();
        let baseline = wait_for_in_flight(0);
        let dir = tempfile::TempDir::new().unwrap();
        let spec = HeadlessCommand {
            binary: "sh".into(),
            args: vec![
                "-c",
                "cat > prompt; trap 'wait; exit 0' TERM; sleep 30 & echo $! > descendant; echo $$ > parent; wait",
            ],
            trailing: vec![],
            envs: vec![],
        };
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let token = cancelled.clone();
        let ready = dir.path().join("parent");
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !ready.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let result = run_jsonl_command(
            &AgentKind::Claude,
            &spec,
            dir.path(),
            "review input",
            ModelSel::default(),
            |_| {},
            Some(&cancelled),
        );
        canceller.join().unwrap();
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert!(started.elapsed() < std::time::Duration::from_secs(6));
        for file in ["parent", "descendant"] {
            let pid: i64 = std::fs::read_to_string(dir.path().join(file))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert!(wait_for_exit(pid, 5), "{file} survived cancellation");
        }
        assert_eq!(wait_for_in_flight(baseline), baseline);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("prompt")).unwrap(),
            "review input"
        );
        // A cancelled request never starts a new process, even when the next
        // batch's executable would fail to launch.
        let missing = HeadlessCommand {
            binary: "amf-no-such-review-harness".into(),
            ..spec
        };
        let error = run_jsonl_command(
            &AgentKind::Claude,
            &missing,
            dir.path(),
            "",
            ModelSel::default(),
            |_| {},
            Some(&cancelled),
        )
        .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }

    #[test]
    fn cancellable_review_keeps_prompt_budget_errors_and_successful_jsonl_output() {
        let dir = tempfile::TempDir::new().unwrap();
        let too_large = HeadlessCommand {
            binary: "sh".into(),
            args: vec![
                "-c",
                "cat >/dev/null; echo 'prompt is too long' >&2; exit 7",
            ],
            trailing: vec![],
            envs: vec![],
        };
        let error = run_cancellable_command(
            &AgentKind::Claude,
            &too_large,
            dir.path(),
            "review",
            ModelSel::default(),
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Duration::MAX,
        )
        .unwrap_err();
        assert!(
            as_prompt_too_long(&error).is_some(),
            "adaptive batching must still recognize budget refusals: {error}"
        );
        let success = HeadlessCommand {
            binary: "sh".into(),
            args: vec![
                "-c",
                r#"cat > prompt; printf '%s\n' '{"type":"result","is_error":false,"result":"reviewed"}'"#,
            ],
            trailing: vec![],
            envs: vec![],
        };
        let output = run_jsonl_command(
            &AgentKind::Claude,
            &success,
            dir.path(),
            "review",
            ModelSel::default(),
            |_| {},
            Some(&std::sync::atomic::AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(output, "reviewed");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("prompt")).unwrap(),
            "review"
        );
    }

    #[test]
    fn jsonl_run_returns_the_reported_claude_usage() {
        let dir = tempfile::TempDir::new().unwrap();
        let spec = HeadlessCommand {
            binary: "sh".into(),
            args: vec![
                "-c",
                r#"cat >/dev/null; printf '%s\n' '{"type":"result","is_error":false,"result":"brief","usage":{"input_tokens":120,"output_tokens":30,"cache_read_input_tokens":4000}}'"#,
            ],
            trailing: vec![],
            envs: vec![],
        };
        let (text, usage) = run_jsonl_command_with_usage(
            &AgentKind::Claude,
            &spec,
            dir.path(),
            "prompt",
            ModelSel::default(),
            |_| {},
            None,
        )
        .unwrap();
        assert_eq!(text, "brief");
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.output_tokens, Some(30));
        assert_eq!(usage.cached_tokens, Some(4000));

        let silent = HeadlessCommand {
            binary: "sh".into(),
            args: vec![
                "-c",
                r#"cat >/dev/null; printf '%s\n' '{"type":"result","is_error":false,"result":"ok"}'"#,
            ],
            trailing: vec![],
            envs: vec![],
        };
        let (_, usage) = run_jsonl_command_with_usage(
            &AgentKind::Claude,
            &silent,
            dir.path(),
            "prompt",
            ModelSel::default(),
            |_| {},
            None,
        )
        .unwrap();
        assert_eq!(usage, HeadlessUsage::default(), "nothing reported");
    }

    #[test]
    #[cfg(unix)]
    fn version_check_error_names_binary_status_and_output() {
        use std::os::unix::process::ExitStatusExt;
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: b"error: config is corrupt\nsecond line\n".to_vec(),
        };
        let message = version_check_error("claude", "/opt/claude", &output).to_string();
        assert!(message.contains("/opt/claude --version"), "{message}");
        assert!(message.contains("exit status: 1"), "{message}");
        assert!(
            message.contains("error: config is corrupt | second line"),
            "{message}"
        );

        let silent = std::process::Output {
            status: std::process::ExitStatus::from_raw(9),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        let message = version_check_error("pi", "pi", &silent).to_string();
        assert!(message.ends_with(')'), "{message}");
    }

    #[test]
    fn failed_claude_run_preserves_json_error_without_stderr() {
        for script in [
            r#"printf '%s\n' '{"type":"result","is_error":true,"result":"context window exceeded"}'; exit 7"#,
            r#"printf '%s\n' '{"type":"result","is_error":true,"errors":["context window exceeded"]}'; exit 7"#,
        ] {
            let spec = HeadlessCommand {
                binary: "sh".into(),
                args: vec!["-c", script],
                trailing: vec![],
                envs: vec![],
            };
            let error = run_jsonl_command(
                &AgentKind::Claude,
                &spec,
                Path::new("/tmp"),
                "hello",
                ModelSel::default(),
                |_| {},
                None,
            )
            .unwrap_err();
            assert!(as_prompt_too_long(&error).is_some(), "{error}");
            let error = error.to_string();
            assert!(error.contains("context window exceeded"), "{error}");
            assert!(error.contains("exit status: 7"), "{error}");
        }
    }

    #[test]
    fn model_flag_is_appended_for_supported_harnesses_only() {
        assert!(supports_model_flag(&AgentKind::Claude));
        assert!(supports_model_flag(&AgentKind::Codex));
        assert!(supports_model_flag(&AgentKind::Opencode));
        assert!(supports_model_flag(&AgentKind::Pi));
    }

    #[test]
    fn reasoning_level_maps_to_each_harness_flag() {
        use ReasoningLevel::*;
        assert_eq!(
            reasoning_args(&AgentKind::Claude, XHigh),
            ["--effort", "xhigh"]
        );
        assert_eq!(
            reasoning_args(&AgentKind::Codex, High),
            ["-c", "model_reasoning_effort=\"high\""]
        );
        assert_eq!(
            reasoning_args(&AgentKind::Opencode, Max),
            ["--variant", "max"]
        );
    }

    #[test]
    fn reasoning_level_a_harness_cannot_express_is_dropped() {
        use ReasoningLevel::*;
        assert!(reasoning_args(&AgentKind::Codex, Max).is_empty());
        assert!(reasoning_args(&AgentKind::Claude, Minimal).is_empty());
        assert!(reasoning_args(&AgentKind::Pi, High).is_empty());
    }

    #[test]
    fn assemble_args_keeps_reasoning_before_trailing_stdin_marker() {
        let spec = command_for(&AgentKind::Codex, false);
        let args = assemble_args(
            &AgentKind::Codex,
            &spec,
            ModelSel::new(Some("gpt-5.5"), Some(ReasoningLevel::High)),
        );
        let tail: Vec<&str> = args
            .iter()
            .rev()
            .take(5)
            .rev()
            .map(String::as_str)
            .collect();
        assert_eq!(
            tail,
            [
                "--model",
                "gpt-5.5",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-"
            ]
        );
    }

    #[test]
    fn reasoning_level_serializes_as_its_slug() {
        for level in ReasoningLevel::supported_for(&AgentKind::Claude) {
            let json = serde_json::to_string(level).unwrap();
            assert_eq!(json, format!("\"{}\"", level.slug()));
            assert_eq!(
                serde_json::from_str::<ReasoningLevel>(&json).unwrap(),
                *level
            );
        }
    }

    #[test]
    fn assemble_args_inserts_model_before_trailing_stdin_marker() {
        let spec = command_for(&AgentKind::Codex, false);
        assert_eq!(
            assemble_args(&AgentKind::Codex, &spec, Some("gpt-5.5").into()),
            [
                "exec",
                "--sandbox",
                "read-only",
                "--ephemeral",
                "--skip-git-repo-check",
                "--color",
                "never",
                "--model",
                "gpt-5.5",
                "-",
            ]
        );
    }

    #[test]
    fn codex_json_args_keep_json_and_model_before_stdin_marker() {
        let spec = command_for(&AgentKind::Codex, false);
        assert_eq!(
            assemble_jsonl_args(&AgentKind::Codex, &spec, Some("gpt-5.5").into()),
            [
                "exec",
                "--sandbox",
                "read-only",
                "--ephemeral",
                "--skip-git-repo-check",
                "--color",
                "never",
                "--model",
                "gpt-5.5",
                "--json",
                "-",
            ]
        );
    }

    #[test]
    fn structured_args_enable_each_harness_event_stream() {
        assert_eq!(
            assemble_jsonl_args(
                &AgentKind::Claude,
                &command_for(&AgentKind::Claude, false),
                Some("sonnet").into()
            ),
            [
                "-p",
                "--output-format",
                "stream-json",
                "--model",
                "sonnet",
                "--verbose",
            ]
        );
        assert_eq!(
            assemble_jsonl_args(
                &AgentKind::Opencode,
                &command_for(&AgentKind::Opencode, false),
                ModelSel::default()
            ),
            ["run", "--format", "json"]
        );
        assert_eq!(
            assemble_jsonl_args(
                &AgentKind::Pi,
                &command_for(&AgentKind::Pi, false),
                ModelSel::default()
            ),
            ["-p", "--no-session", "--mode", "json"]
        );
    }

    #[test]
    fn assemble_args_applies_model_flag_for_pi() {
        let spec = command_for(&AgentKind::Pi, false);
        assert_eq!(
            assemble_args(&AgentKind::Pi, &spec, Some("some-model").into()),
            ["-p", "--no-session", "--model", "some-model"]
        );
    }

    #[test]
    fn assemble_args_is_unchanged_when_no_model_requested() {
        let spec = command_for(&AgentKind::Claude, false);
        assert_eq!(
            assemble_args(&AgentKind::Claude, &spec, ModelSel::default()),
            ["-p", "--output-format", "text"]
        );
    }

    #[test]
    fn codex_flag_probe_reports_only_missing_required_flags() {
        let full_help = "Options:\n  --sandbox <MODE>\n  --ephemeral\n  \
                         --skip-git-repo-check\n  --color <WHEN>\n  --json";
        assert!(missing_codex_exec_flags(full_help).is_empty());

        let old_help = "Options:\n  --sandbox <MODE>\n  --color <WHEN>";
        assert_eq!(
            missing_codex_exec_flags(old_help),
            ["--ephemeral", "--skip-git-repo-check", "--json"]
        );
    }

    #[test]
    fn pi_flag_probe_reports_only_missing_required_flags() {
        let full_help = PI_HEADLESS_REQUIRED_FLAGS.join("\n");
        assert!(missing_pi_headless_flags(&full_help).is_empty());

        let old_help = "Options:\n  --print\n  --no-session\n  --model";
        assert_eq!(
            missing_pi_headless_flags(old_help),
            [
                "--no-tools",
                "--tools",
                "--no-extensions",
                "--no-skills",
                "--no-prompt-templates",
                "--no-context-files",
                "--no-approve",
            ]
        );

        let ambiguous_help = "Options:\n  --models <patterns>\n  --no-tools";
        assert!(!help_advertises_flag(ambiguous_help, "--model"));
        assert!(help_advertises_flag(ambiguous_help, "--no-tools"));
    }

    #[test]
    fn pi_required_flags_cover_every_interview_command_flag() {
        for spec in [
            command_for(&AgentKind::Pi, true),
            read_only_command_for(&AgentKind::Pi).unwrap(),
        ] {
            for arg in spec.args.iter().filter(|arg| arg.starts_with("--")) {
                assert!(
                    PI_HEADLESS_REQUIRED_FLAGS.contains(arg),
                    "Pi interview command passes {arg} but availability never checks it"
                );
            }
        }
    }

    #[test]
    fn progress_flag_probe_requires_value_near_its_flag_not_anywhere_in_help() {
        // An older CLI whose --format only supports plain text, but which
        // happens to mention "json" elsewhere, far from --format's own
        // definition (a config file example, an unrelated flag), must not
        // be mistaken for one that supports `--format json`.
        let filler = "x".repeat(300);
        let stale_help = format!(
            "Options:\n  --format <FORMAT>  text or markdown\n{filler}\n  \
             --config <PATH>  e.g. settings.json"
        );
        assert_eq!(
            missing_progress_flags(&stale_help, &OPENCODE_PROGRESS_REQUIRED_FLAGS),
            ["--format"]
        );

        let current_help = "Options:\n  --format <FORMAT>  [possible values: text, json]";
        assert!(missing_progress_flags(current_help, &OPENCODE_PROGRESS_REQUIRED_FLAGS).is_empty());
    }

    #[test]
    fn progress_flag_probe_tolerates_value_wrapped_onto_its_own_line() {
        let wrapped_help = "Options:\n  --output-format <FORMAT>\n          \
                             Output format\n          \
                             [possible values: text, json, stream-json]\n  --verbose";
        assert!(missing_progress_flags(wrapped_help, &CLAUDE_PROGRESS_REQUIRED_FLAGS).is_empty());
    }

    #[test]
    fn codex_required_flags_cover_everything_the_headless_command_passes() {
        let spec = command_for(&AgentKind::Codex, false);
        let args = assemble_jsonl_args(&AgentKind::Codex, &spec, ModelSel::default());
        for flag in CODEX_EXEC_REQUIRED_FLAGS {
            assert!(
                args.iter().any(|arg| arg == flag),
                "probe checks {flag} but the headless command no longer passes it"
            );
        }
        for arg in spec.args.iter().filter(|arg| arg.starts_with("--")) {
            assert!(
                CODEX_EXEC_REQUIRED_FLAGS.contains(arg),
                "headless command passes {arg} but the availability probe never checks it"
            );
        }
    }

    #[test]
    fn codex_json_events_preserve_final_message_and_sanitize_progress() {
        use std::cell::RefCell;

        let progress = RefCell::new(Vec::new());
        let mut output = JsonlOutput::default();
        for event in [
            serde_json::json!({"type": "thread.started", "thread_id": "secret"}),
            serde_json::json!({"type": "turn.started"}),
            serde_json::json!({
                "type": "item.started",
                "item": {
                    "type": "command_execution",
                    "command": "cat super-secret-review-input"
                }
            }),
            serde_json::json!({
                "type": "item.completed",
                "item": {
                    "type": "agent_message",
                    "text": "### src/main.rs:42\nFinding body"
                }
            }),
            serde_json::json!({
                "type": "turn.completed",
                "usage": {"input_tokens": 1200, "output_tokens": 34, "cached_input_tokens": 800, "total_tokens": 2034}
            }),
        ] {
            apply_codex_json_event(&event, &mut output, &|event| {
                progress.borrow_mut().push(event)
            });
        }

        assert_eq!(
            output.final_message.as_deref(),
            Some("### src/main.rs:42\nFinding body")
        );
        assert!(progress.borrow().contains(&HeadlessProgress::Activity(
            "Inspecting the repository".to_string()
        )));
        assert!(
            progress
                .borrow()
                .contains(&HeadlessProgress::Usage(HeadlessUsage {
                    input_tokens: Some(1200),
                    output_tokens: Some(34),
                    cached_tokens: Some(800),
                    total_tokens: Some(2034),
                }))
        );
        let rendered = format!("{:?}", progress.borrow());
        assert!(!rendered.contains("super-secret-review-input"));
        assert!(!rendered.contains("Finding body"));
    }

    #[test]
    fn codex_json_error_event_keeps_actionable_message() {
        let mut output = JsonlOutput::default();
        apply_codex_json_event(
            &serde_json::json!({
                "type": "turn.failed",
                "error": {"message": "context window exceeded"}
            }),
            &mut output,
            &|_| {},
        );
        assert_eq!(
            output.event_error.as_deref(),
            Some("context window exceeded")
        );
    }

    #[test]
    fn claude_stream_events_preserve_result_usage_and_redact_payloads() {
        use std::cell::RefCell;

        let progress = RefCell::new(Vec::new());
        let mut output = JsonlOutput::default();
        for event in [
            serde_json::json!({"type": "system", "subtype": "init"}),
            serde_json::json!({
                "type": "assistant",
                "message": {"content": [{
                    "type": "tool_use",
                    "name": "Bash",
                    "input": {"command": "cat private-diff"}
                }]}
            }),
            serde_json::json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": "### src/lib.rs:7\nFinding body",
                "usage": {"input_tokens": 450, "output_tokens": 21}
            }),
        ] {
            apply_claude_json_event(&event, &mut output, &|event| {
                progress.borrow_mut().push(event)
            });
        }

        assert_eq!(
            output.final_message.as_deref(),
            Some("### src/lib.rs:7\nFinding body")
        );
        assert!(
            progress
                .borrow()
                .contains(&HeadlessProgress::Usage(HeadlessUsage {
                    input_tokens: Some(450),
                    output_tokens: Some(21),
                    ..Default::default()
                }))
        );
        let rendered = format!("{:?}", progress.borrow());
        assert!(!rendered.contains("private-diff"));
        assert!(!rendered.contains("Finding body"));
    }

    #[test]
    fn opencode_events_capture_final_text_and_accumulate_step_usage() {
        let progress = std::cell::RefCell::new(Vec::new());
        let mut output = JsonlOutput::default();
        for event in [
            serde_json::json!({
                "type": "tool_use",
                "part": {"tool": "bash", "state": {"output": "private output"}}
            }),
            serde_json::json!({
                "type": "step_finish",
                "part": {"tokens": {"input": 100, "output": 10}}
            }),
            serde_json::json!({
                "type": "step_finish",
                "part": {"tokens": {"input": 50, "output": 5}}
            }),
            serde_json::json!({
                "type": "text",
                "part": {"text": "### src/main.rs:9\n"}
            }),
            serde_json::json!({
                "type": "text",
                "part": {"text": "Finding"}
            }),
        ] {
            apply_opencode_json_event(&event, &mut output, &|event| {
                progress.borrow_mut().push(event)
            });
        }

        assert_eq!(
            output.final_message.as_deref(),
            Some("### src/main.rs:9\nFinding")
        );
        assert!(
            progress
                .borrow()
                .contains(&HeadlessProgress::Usage(HeadlessUsage {
                    input_tokens: Some(150),
                    output_tokens: Some(15),
                    ..Default::default()
                }))
        );
        assert!(!format!("{:?}", progress.borrow()).contains("private output"));
    }

    #[test]
    fn pi_events_capture_assistant_text_usage_and_redact_tool_details() {
        let progress = std::cell::RefCell::new(Vec::new());
        let mut output = JsonlOutput::default();
        for event in [
            serde_json::json!({"type": "session", "cwd": "/secret/path"}),
            serde_json::json!({
                "type": "tool_execution_start",
                "toolName": "bash",
                "args": {"command": "cat private-diff"}
            }),
            serde_json::json!({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "private reasoning"},
                        {"type": "text", "text": "### src/app.rs:4\nFinding"}
                    ],
                    "usage": {"input": 88, "output": 12}
                }
            }),
        ] {
            apply_pi_json_event(&event, &mut output, &|event| {
                progress.borrow_mut().push(event)
            });
        }

        assert_eq!(
            output.final_message.as_deref(),
            Some("### src/app.rs:4\nFinding")
        );
        assert!(
            progress
                .borrow()
                .contains(&HeadlessProgress::Usage(HeadlessUsage {
                    input_tokens: Some(88),
                    output_tokens: Some(12),
                    ..Default::default()
                }))
        );
        let rendered = format!("{:?}", progress.borrow());
        assert!(!rendered.contains("private-diff"));
        assert!(!rendered.contains("private reasoning"));
    }

    #[test]
    fn pi_terminal_retry_error_is_actionable() {
        let mut output = JsonlOutput::default();
        apply_pi_json_event(
            &serde_json::json!({
                "type": "auto_retry_end",
                "success": false,
                "attempt": 3,
                "finalError": "rate limit did not recover"
            }),
            &mut output,
            &|_| {},
        );
        assert_eq!(
            output.event_error.as_deref(),
            Some("rate limit did not recover")
        );
    }

    #[test]
    fn interview_candidates_prefer_the_feature_harness_then_stable_fallbacks() {
        assert_eq!(
            interview_candidates(&AgentKind::Opencode),
            [AgentKind::Opencode, AgentKind::Claude, AgentKind::Codex]
        );
        assert_eq!(
            interview_candidates(&AgentKind::Codex),
            [AgentKind::Codex, AgentKind::Claude, AgentKind::Opencode]
        );
    }

    #[test]
    fn interview_candidates_prefer_verified_pi_headless_mode() {
        assert_eq!(
            interview_candidates(&AgentKind::Pi),
            [
                AgentKind::Pi,
                AgentKind::Claude,
                AgentKind::Codex,
                AgentKind::Opencode
            ]
        );
    }

    #[test]
    fn analyzer_fallback_never_probes_unconfigured_harnesses() {
        let selected = select_configured_harness_with(
            &AgentKind::Claude,
            &[AgentKind::Codex, AgentKind::Pi],
            |harness| {
                assert!(matches!(harness, AgentKind::Codex | AgentKind::Pi));
                *harness == AgentKind::Pi
            },
        );
        assert_eq!(selected, Some(AgentKind::Pi));
        assert!(
            select_configured_harness_with(&AgentKind::Codex, &[], |_| panic!("must not probe"))
                .is_none()
        );
    }

    #[test]
    fn interview_harness_selection_falls_back_or_returns_static_only() {
        let selected = select_interview_harness_with(&AgentKind::Codex, |harness| {
            harness == &AgentKind::Opencode
        });
        assert_eq!(selected, Some(AgentKind::Opencode));

        let selected = select_interview_harness_with(&AgentKind::Claude, |_| false);
        assert_eq!(selected, None);
    }

    #[test]
    fn estimate_prompt_tokens_rounds_up_by_byte_length() {
        assert_eq!(estimate_prompt_tokens(""), 0);
        assert_eq!(estimate_prompt_tokens("a"), 1);
        assert_eq!(estimate_prompt_tokens("aaaa"), 1);
        assert_eq!(estimate_prompt_tokens("aaaaa"), 2);
        // Multibyte text is measured by bytes, so it estimates higher — the
        // safe direction (splits sooner rather than sending an over-long
        // prompt). "é" is two bytes; ten of them → 20 bytes → 5 tokens.
        assert_eq!(estimate_prompt_tokens(&"é".repeat(10)), 5);
    }

    #[test]
    fn every_harness_has_a_nonzero_default_budget() {
        for harness in AgentKind::ALL {
            assert!(
                default_prompt_budget_tokens(&harness) > 0,
                "{harness:?} needs a positive default prompt budget"
            );
        }
    }

    #[test]
    fn will_overflow_gates_on_the_default_budget() {
        for harness in AgentKind::ALL {
            let budget = default_prompt_budget_tokens(&harness);
            assert!(!will_overflow("a short prompt", &harness));
            // One byte per token-worth over the budget, guaranteed to exceed.
            let huge = "x".repeat((budget + 1) * PROMPT_ESTIMATE_BYTES_PER_TOKEN);
            assert!(
                will_overflow(&huge, &harness),
                "{harness:?} should flag a prompt past its budget"
            );
        }
    }

    #[test]
    fn a_zero_budget_disables_the_gate() {
        let huge = "x".repeat(1_000_000);
        assert!(!will_overflow_with_budget(&huge, 0));
    }

    #[test]
    fn will_overflow_with_budget_compares_estimate_to_budget() {
        // Exactly at the budget is not overflow; one token over is.
        let at_budget = "x".repeat(100 * PROMPT_ESTIMATE_BYTES_PER_TOKEN);
        assert!(!will_overflow_with_budget(&at_budget, 100));
        let over = "x".repeat(100 * PROMPT_ESTIMATE_BYTES_PER_TOKEN + 1);
        assert!(will_overflow_with_budget(&over, 100));
    }

    #[test]
    fn classifies_known_overflow_messages_for_every_harness() {
        // Anthropic / Claude Code (`claude -p`)
        assert!(is_prompt_too_long_message("Prompt is too long"));
        assert!(is_prompt_too_long_message(
            "API Error: 400 {\"type\":\"invalid_request_error\",\"message\":\"prompt is too long: 210000 tokens > 200000 maximum\"}"
        ));
        // OpenAI / Codex (`codex exec`)
        assert!(is_prompt_too_long_message(
            "This model's maximum context length is 272000 tokens. However, your messages resulted in 401000 tokens. Please reduce the length of the messages."
        ));
        assert!(is_prompt_too_long_message(
            "Error code: 400 - {'error': {'code': 'context_length_exceeded'}}"
        ));
        // Providers OpenCode routes to
        assert!(is_prompt_too_long_message(
            "input is too long for requested model"
        ));
        // Generic phrasing that could come back from Pi
        assert!(is_prompt_too_long_message(
            "the request exceeds the context window for this model"
        ));
        // The bare "N tokens > M maximum" shape with no fixed phrase.
        assert!(is_prompt_too_long_message(
            "got 500000 tokens > 200000 maximum"
        ));
    }

    #[test]
    fn does_not_classify_unrelated_failures_as_overflow() {
        assert!(!is_prompt_too_long_message(""));
        assert!(!is_prompt_too_long_message(
            "401 Unauthorized: invalid API key"
        ));
        assert!(!is_prompt_too_long_message(
            "rate limit exceeded, please retry after 20s"
        ));
        assert!(!is_prompt_too_long_message(
            "error: could not connect to the model provider"
        ));
        assert!(!is_prompt_too_long_message(
            "the diff exceeds the maximum number of lines"
        ));
    }

    #[test]
    fn prompt_too_long_error_survives_anyhow_context_wrapping() {
        let err = prompt_too_long_error(
            &AgentKind::Codex,
            "  maximum context length is 272000 tokens  ",
        );
        let typed = as_prompt_too_long(&err).expect("typed error at the root");
        assert_eq!(typed.harness, AgentKind::Codex);
        assert_eq!(typed.detail, "maximum context length is 272000 tokens");

        let wrapped = err.context("batch 3 of 12 failed");
        assert!(
            as_prompt_too_long(&wrapped).is_some(),
            "wrapping with .context() must not hide the typed cause"
        );
    }

    #[test]
    fn a_plain_failure_is_not_seen_as_prompt_too_long() {
        let err = anyhow::anyhow!("Codex headless command failed: 401 Unauthorized");
        assert!(as_prompt_too_long(&err).is_none());
    }

    fn mcp_config(config: &str, tools: &[&str]) -> HeadlessMcpConfig {
        HeadlessMcpConfig {
            config: Some(config.to_string()),
            allowed_tools: tools.iter().map(|t| t.to_string()).collect(),
        }
    }

    #[test]
    fn mcp_config_accepts_an_absolute_file_and_exact_tool_names() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_string_lossy().into_owned();
        let mcp = mcp_config(&path, &["mcp__asana__asana_get_task", "mcp__my-srv__get"])
            .validate()
            .unwrap();
        assert_eq!(mcp.config.as_deref(), Some(file.path()));
        assert_eq!(mcp.allowed_tools.len(), 2);
    }

    #[test]
    fn mcp_config_file_is_optional_for_connector_tools() {
        let tools = vec!["mcp__claude_ai_Asana__get_task".to_string()];
        for config in [None, Some(String::new())] {
            let mcp = HeadlessMcpConfig {
                config,
                allowed_tools: tools.clone(),
            }
            .validate()
            .unwrap();
            assert_eq!(mcp.config, None);
            assert_eq!(mcp.allowed_tools, tools);
        }
    }

    #[test]
    fn mcp_config_rejects_what_would_widen_or_relocate_the_boundary() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_string_lossy().into_owned();
        let ok_tool = ["mcp__asana__asana_get_task"];
        // Relative paths resolve against the (repo-controlled) workdir.
        assert!(mcp_config(".mcp.json", &ok_tool).validate().is_err());
        assert!(
            mcp_config("/definitely/not/here.json", &ok_tool)
                .validate()
                .is_err()
        );
        assert!(mcp_config(&path, &[]).validate().is_err());
        for bad in [
            "mcp__asana__*",
            "mcp__asana",
            "mcp____tool",
            "Bash",
            "mcp__a__b,Bash",
            "mcp__a__b Bash",
            "mcp__a__b(x)",
        ] {
            assert!(
                mcp_config(&path, &[bad]).validate().is_err(),
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn mcp_config_expands_a_home_relative_path() {
        let err = mcp_config("~/amf-test-no-such-mcp.json", &["mcp__a__b"])
            .validate()
            .unwrap_err();
        let home = dirs::home_dir().unwrap();
        assert!(
            err.contains(&home.join("amf-test-no-such-mcp.json").display().to_string()),
            "{err}"
        );
    }

    fn sample_mcp() -> HeadlessMcp {
        HeadlessMcp {
            config: Some(std::path::PathBuf::from("/home/me/.config/amf/mcp.json")),
            allowed_tools: vec![
                "mcp__claude_ai_Asana__get_task".into(),
                "mcp__asana__asana_get_stories_for_task".into(),
            ],
        }
    }

    #[test]
    fn claude_mcp_command_is_read_only_and_isolated_from_repo_config() {
        let args = claude_mcp_read_only_args(&sample_mcp());
        assert!(claude_mcp_args_are_read_only(&args), "{args:?}");
        let value_after = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(value_after("--mcp-config"), "/home/me/.config/amf/mcp.json");
        assert_eq!(
            value_after("--allowedTools"),
            "mcp__claude_ai_Asana__get_task,mcp__asana__asana_get_stories_for_task"
        );
        // Both would silently drop claude.ai connectors.
        assert!(!args.iter().any(|a| a == "--safe-mode"));
        assert!(!args.iter().any(|a| a == "--strict-mcp-config"));

        let connectors_only = claude_mcp_read_only_args(&HeadlessMcp {
            config: None,
            ..sample_mcp()
        });
        assert!(claude_mcp_args_are_read_only(&connectors_only));
        assert!(!connectors_only.iter().any(|a| a == "--mcp-config"));
    }

    #[test]
    fn claude_mcp_read_only_check_rejects_loosened_commands() {
        let base = claude_mcp_read_only_args(&sample_mcp());
        let set = |flag: &str, value: &str| {
            let mut args = base.clone();
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1] = value.to_string();
            args
        };
        let without = |flag: &str| {
            let mut args = base.clone();
            args.retain(|a| a != flag);
            args
        };
        assert!(!claude_mcp_args_are_read_only(&set(
            "--setting-sources",
            "project"
        )));
        assert!(!claude_mcp_args_are_read_only(&without(
            "--setting-sources"
        )));
        assert!(!claude_mcp_args_are_read_only(&set("--tools", "Read,Bash")));
        assert!(!claude_mcp_args_are_read_only(&set(
            "--permission-mode",
            "bypassPermissions"
        )));
        assert!(!claude_mcp_args_are_read_only(&set(
            "--allowedTools",
            "mcp__asana__*"
        )));
        let mut skip = base.clone();
        skip.push("--dangerously-skip-permissions".into());
        assert!(!claude_mcp_args_are_read_only(&skip));
    }

    #[test]
    fn extra_args_land_before_the_model_and_trailing_args() {
        let spec = HeadlessCommand {
            binary: "codex".into(),
            args: vec!["exec"],
            trailing: vec!["-"],
            envs: vec![],
        };
        assert_eq!(
            assemble_args_with(
                &AgentKind::Codex,
                &spec,
                &["--extra".to_string()],
                Some("m").into()
            ),
            ["exec", "--extra", "--model", "m", "-"]
        );
    }
}
