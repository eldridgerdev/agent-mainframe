use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use crossterm::{
    cursor::SetCursorStyle,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Paragraph};
use std::io;
use std::os::unix::io::RawFd;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use crate::app::{ACTIVE_PR_SYNC_INTERVAL, App, load_config};
use crate::tmux::TmuxManager;

// `cli` is no longer the crate root (it moved here from `main.rs` so `amf`
// and the GUI shell can share one library), so every sibling module that
// used to be reachable as a bare name at crate-root scope needs bringing
// into scope explicitly rather than editing every call site below.
use crate::{
    app, automation, db, debug, handlers, hook_payload, ipc, perf, project, resources, tmux, ui,
    upgrade,
};

#[derive(Parser, Debug)]
#[command(name = "amf")]
#[command(version, disable_version_flag = true)]
#[command(
    about = "Run many AI coding agents in parallel",
    long_about = "\
Agent Mainframe (amf) is a terminal UI for running and managing multiple \
concurrent AI coding agent sessions, each in its own tmux session and git \
worktree. Run `amf` with no arguments to launch the dashboard."
)]
struct Cli {
    /// Print version information
    #[arg(short = 'V', long = "version")]
    version: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Upgrade amf to the latest release
    Upgrade,
    /// Report on what AMF is putting on this machine. Read-only: it never
    /// stops a session, kills a process, or writes to the database.
    Doctor {
        /// Emit a structured JSON document instead of the readable report.
        #[arg(long)]
        json: bool,
    },
    /// Run machine-friendly automation actions against a running AMF instance
    Automation {
        #[command(subcommand)]
        command: AutomationCommands,
    },
    /// Send a notification to the running AMF instance via the
    /// IPC socket. Reads the harness's raw hook JSON from stdin and merges in
    /// AMF's session metadata from the environment. Used by hook scripts,
    /// which is why it does the JSON work they would otherwise need `jq` for.
    #[command(hide = true)]
    Notify {
        #[command(flatten)]
        payload: PayloadArgs,
        /// On delivery failure, touch `<DIR>/<session id>` — the `/tmp`
        /// sentinel the sync loop falls back to when the socket is down. The
        /// directory is passed rather than the full path because only this
        /// command knows which session id won.
        #[arg(long = "fallback-touch")]
        fallback_touch: Option<std::path::PathBuf>,
        /// On delivery failure, remove `<DIR>/<session id>` — the clearing
        /// half of `--fallback-touch`.
        #[arg(long = "fallback-remove")]
        fallback_remove: Option<std::path::PathBuf>,
        /// On delivery failure, write this payload field to
        /// `<cwd>/.claude/<name>`.
        #[arg(long = "fallback-write-field", num_args = 2, value_names = ["FIELD", "NAME"])]
        fallback_write_field: Vec<String>,
    },
    /// Send a notification and wait for an IPC response JSON.
    /// Used by review hooks that require a decision.
    #[command(hide = true)]
    NotifyWait {
        /// Timeout in milliseconds while waiting for reply.
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
        #[command(flatten)]
        payload: PayloadArgs,
        /// Exit with this status when the reply says the change was rejected,
        /// so a caller can branch on `$?` instead of parsing the reply JSON.
        #[arg(long = "reject-exit-code")]
        reject_exit_code: Option<u8>,
    },
    /// Build a hook payload and print it instead of sending it, for scripts
    /// that need the JSON as a file — the diff-review plugin both pipes it to
    /// `notify-wait` and drops it in `.claude/notifications/` as the fallback
    /// AMF polls when the socket reply never arrives.
    #[command(name = "hook-payload", hide = true)]
    HookPayload {
        #[command(flatten)]
        payload: PayloadArgs,
    },
    /// Read one field out of a hook's JSON on stdin and print it, so hook
    /// scripts need no JSON parser of their own. Prints nothing and exits 0
    /// when the field is absent — the shell idiom the scripts already use.
    #[command(name = "hook-field", hide = true)]
    HookField {
        /// Dotted path(s) to try in order, e.g. `tool_input.file_path`. The
        /// first that resolves wins, so a caller can spell out the reply
        /// shapes it tolerates in one invocation.
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Return an agent-written PR review reply draft to the running AMF
    /// instance. Reads the reply body from stdin.
    #[command(name = "reply-draft", hide = true)]
    ReplyDraft {
        #[arg(long)]
        pr_number: u32,
        #[arg(long)]
        comment_id: u64,
        #[arg(long)]
        request_id: String,
    },
    /// Write a custom session status into the AMF database.
    /// Used by hook scripts for custom sessions.
    #[command(name = "set-status", hide = true)]
    SetStatus {
        session_id: String,
        status_text: String,
    },
    /// Design Review's Decision Log: record the design choices a reviewer
    /// will ask about. Writes the checkout's outbox; needs no running AMF.
    Decision {
        #[command(subcommand)]
        command: DecisionCommands,
    },
    /// Design Review refinement: answer the items of a review brief. Writes
    /// the checkout's outbox; needs no running AMF.
    Review {
        #[command(subcommand)]
        command: ReviewCommands,
    },
}

#[derive(Subcommand, Debug)]
enum ReviewCommands {
    /// Reply to one brief item, e.g. `amf review reply C1 --done "added a timer"`.
    /// Prints `<label> reply recorded`.
    ///
    /// Give exactly one of --done, --pushback (for a `C` item) or --answer
    /// (for a `Q` item). Replies over 400 characters are truncated, never
    /// rejected; the reply then ends in `(truncated)`.
    #[command(group(
        clap::ArgGroup::new("reply_kind")
            .required(true)
            .args(["done", "pushback", "answer"]),
    ))]
    Reply {
        /// The item's label from the brief: `C<n>` or `Q<n>`.
        label: String,
        /// The change is made; say what changed.
        #[arg(long)]
        done: Option<String>,
        /// The change is declined; say why not.
        #[arg(long)]
        pushback: Option<String>,
        /// The question's answer.
        #[arg(long)]
        answer: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum DecisionCommands {
    /// Record one decision a teammate would question. Prints `Decision <N> recorded`.
    ///
    /// Oversized text is truncated, never rejected; the reply then ends in
    /// `(truncated)`. The commit, changed files and session are filled in
    /// automatically.
    Add {
        /// What kind of choice this is.
        #[arg(long, value_enum)]
        kind: crate::design_review::record::DecisionKind,
        /// What was decided (up to 80 characters).
        #[arg(long)]
        title: String,
        /// Why (up to 400 characters).
        #[arg(long)]
        why: String,
        /// An alternative and why it lost, as `option: reason` (up to 160
        /// characters). Repeatable, up to 3.
        #[arg(long)]
        rejected: Vec<String>,
        /// A question for the reviewer about this choice (up to 200
        /// characters).
        #[arg(long)]
        ask: Option<String>,
        /// The earlier record this one replaces, e.g. `4`.
        #[arg(long)]
        supersedes: Option<String>,
    },
}

/// Flags that shape the IPC payload, shared by `notify` and `notify-wait`.
///
/// These exist so hook scripts do not have to build JSON themselves. Before
/// they did, every script shelled out to `jq` — an undeclared dependency that
/// failed silently, since each script discarded jq's stderr and exited 0.
#[derive(clap::Args, Debug, Clone)]
struct PayloadArgs {
    /// Payload `type`, which is how the dashboard dispatches. Omitted for
    /// hooks that forward the harness's own payload untouched.
    #[arg(long = "type")]
    event_type: Option<String>,
    /// Payload `source`, for diagnostics.
    #[arg(long)]
    source: Option<String>,
    /// Payload `amf_event_kind` — the attention layer's reason-for-stopping.
    #[arg(long = "event-kind")]
    event_kind: Option<String>,
    /// Send nothing unless this field is present and non-empty. Repeatable.
    #[arg(long = "require")]
    require: Vec<String>,
    /// Set a literal string field as `key=value`. Repeatable.
    #[arg(long = "field")]
    field: Vec<String>,
    /// Set a string field from a file's contents as `key=path`. Keeps file
    /// bodies off the command line. Repeatable.
    #[arg(long = "field-from-file")]
    field_from_file: Vec<String>,
    /// Set a JSON boolean field as `key=true|false`, for the fields the
    /// dashboard deserializes into a `bool`. Repeatable.
    #[arg(long = "bool-field")]
    bool_field: Vec<String>,
    /// Recover `prompt` from the harness's transcript shape when the payload
    /// has no top-level prompt (Codex reports messages instead).
    #[arg(long = "derive-prompt")]
    derive_prompt: bool,
}

impl PayloadArgs {
    /// `true` when no flag was given, meaning the caller wants its stdin
    /// forwarded verbatim. `notify-wait` relies on this: the diff-review
    /// plugin builds a complete payload itself and sets `session_id` to the
    /// *provider's* id, which the enrichment would otherwise overwrite.
    fn is_empty(&self) -> bool {
        self.event_type.is_none()
            && self.source.is_none()
            && self.event_kind.is_none()
            && self.require.is_empty()
            && self.field.is_empty()
            && self.field_from_file.is_empty()
            && self.bool_field.is_empty()
            && !self.derive_prompt
    }

    fn into_options(self) -> hook_payload::NotifyOptions {
        // A value may itself contain `=`, so split once on the first.
        fn pairs(entries: Vec<String>) -> Vec<(String, String)> {
            entries
                .iter()
                .filter_map(|entry| entry.split_once('='))
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect()
        }

        hook_payload::NotifyOptions {
            event_type: self.event_type,
            source: self.source,
            event_kind: self.event_kind,
            require: self.require,
            fields: pairs(self.field),
            file_fields: pairs(self.field_from_file),
            bool_fields: pairs(self.bool_field),
            derive_prompt: self.derive_prompt,
        }
    }
}

const CREATE_PROJECT_SCHEMA: &str = "\
Request JSON (all fields optional unless marked required):
  {
    \"path\":            string  (required) existing directory to register
    \"project_name\":    string  (required) AMF-visible name; must not exist yet
    \"preferred_agent\": \"claude\" | \"codex\" | \"opencode\" | \"pi\" | null
    \"dry_run\":         bool    default false; validate only
  }

Example:
  {\"path\": \"/home/me/code/my-repo\", \"project_name\": \"my-repo\"}

Reads the file given by --file, or stdin when omitted or `-`.
See docs/automation/README.md for responses.";

const CREATE_SESSION_SCHEMA: &str = "Request JSON:
  {
    \"project_name\": string existing AMF project (see target below)
    \"feature\": string existing feature name (see target below)
    \"feature_session_id\": string | null any session id in the feature
    \"tmux_session\": string | null the feature's tmux session name
    \"kind\": string (required) claude, codex, opencode, pi, terminal or custom session name
    \"label\": string | null
    \"initial_prompt\": string | null  editable AMF composer draft for an agent
    \"submit_prompt\": bool default false; true pastes into the ready harness and submits
    \"command\": string | null terminal only: text pasted into the new terminal
    \"run\": bool default false, press Enter after command
    \"reuse\": bool default false, terminal only: reuse a live terminal with this label
    \"notes\": string | null terminal only: markdown notes for the user (sidebar, leader u)
    \"dry_run\": bool default false
  }
Target: feature_session_id, else tmux_session, else project_name + feature.
With none of them set, $AMF_FEATURE_SESSION_ID (set inside AMF agent sessions)
selects the caller's own feature.
Reads --file or stdin. See docs/automation/README.md.";

const SESSION_TARGET_HELP: &str = "Target: feature_session_id, else tmux_session, else
project_name + feature. With none set, $AMF_FEATURE_SESSION_ID (set inside AMF
agent sessions) selects the caller's own feature. Select the session with
session_id or label. Reads --file or stdin. See docs/automation/README.md.";

const CREATE_FEATURE_SCHEMA: &str = "\
Request JSON (all fields optional unless marked required):
  {
    \"project_name\":    string  (required) existing AMF project
    \"branch\":          string  (required) branch / feature name
    \"agent\":           \"claude\" | \"codex\" | \"opencode\" | \"pi\"   default \"claude\"
    \"mode\":            \"vibeless\" | \"vibe\" | \"supervibe\"       default \"vibeless\"
    \"review\":          bool    default false
    \"design_review\":   bool    default false; Claude only for now, not with
                       review, not in container projects (refused otherwise)
    \"plan_mode\":       bool    default false
    \"no_start\":        bool    default false
    \"create_terminal\": bool    default false
    \"use_worktree\":    bool | null   null = project default
    \"enable_chrome\":   bool    default false
    \"hook_choice\":     string | null  option for an on_worktree_created hook
    \"existing_worktree\": string | null  path of an existing git worktree to attach
                       as the feature instead of creating one (no hook runs).
                       A \"Worktree path already exists\" error names this fix.
    \"initial_prompt\": string | null  editable AMF composer draft
    \"submit_prompt\": bool    default false; true pastes into the ready harness and submits
    \"dry_run\":         bool    default false; validate only
  }

Example:
  {\"project_name\": \"my-repo\", \"branch\": \"feature-1\", \"agent\": \"codex\"}

Reads the file given by --file, or stdin when omitted or `-`.
See docs/automation/README.md for responses.";

const CREATE_BATCH_FEATURES_SCHEMA: &str = "\
Request JSON (all fields optional unless marked required):
  {
    \"workspace_path\":  string  (required) path inside a git repository
    \"project_name\":    string  (required) new AMF project; must not exist yet
    \"feature_count\":   integer default 3
    \"feature_prefix\":  string  default \"feature\"
    \"agent\":           \"claude\" | \"codex\" | \"opencode\" | \"pi\"   default \"claude\"
    \"mode\":            \"vibeless\" | \"vibe\" | \"supervibe\"       default \"vibeless\"
    \"review\":          bool    default false
    \"enable_chrome\":   bool    default false
    \"initial_prompt\": string | null  editable AMF composer draft
    \"submit_prompt\": bool    default false; true pastes into the ready harness and submits
    \"dry_run\":         bool    default false; validate only
  }

Example:
  {\"workspace_path\": \"/home/me/code/my-repo\", \"project_name\": \"my-batch\", \"feature_count\": 4}

Reads the file given by --file, or stdin when omitted or `-`.
See docs/automation/README.md for responses.";

#[derive(Subcommand, Debug)]
// The shared `Create` prefix is load-bearing: clap derives the public CLI
// subcommand names (`create-project`, `create-feature`, …) from the variants.
#[allow(clippy::enum_variant_names)]
enum AutomationCommands {
    /// Create a single AMF project from JSON input
    #[command(after_help = CREATE_PROJECT_SCHEMA)]
    CreateProject {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Override the JSON payload and perform validation only.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
    },
    /// Add a tracked session to an existing feature from JSON input
    #[command(after_help = CREATE_SESSION_SCHEMA)]
    CreateSession {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Override the JSON payload and perform validation only.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
    },
    /// List a feature's sessions (id, kind, label, running) from JSON input
    #[command(after_help = SESSION_TARGET_HELP)]
    ListSessions {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },
    /// Read a session's recent output. JSON: optional `lines` (default 200, max 5000)
    #[command(after_help = SESSION_TARGET_HELP)]
    CaptureSession {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },
    /// Type into a terminal/custom session. JSON: `text`, `run`, `key` (e.g. C-c)
    #[command(after_help = SESSION_TARGET_HELP)]
    SendSessionInput {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },
    /// Stop and delete a terminal/custom session
    #[command(after_help = SESSION_TARGET_HELP)]
    RemoveSession {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },
    /// Create a single feature/worktree inside an existing AMF project from JSON input
    #[command(after_help = CREATE_FEATURE_SCHEMA)]
    CreateFeature {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Override the JSON payload and perform validation only.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Create the feature without starting live sessions.
        #[arg(long)]
        no_start: bool,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
    },
    /// Create one project with many parallel feature worktrees from JSON input
    #[command(after_help = CREATE_BATCH_FEATURES_SCHEMA)]
    CreateBatchFeatures {
        /// Read request JSON from a file. Omit or pass `-` to read stdin.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Override the JSON payload and perform validation only.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Timeout in milliseconds while waiting for AMF to reply.
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
    },
    /// Seed deterministic completed AI-review findings for a screenshot fixture
    SeedAiReview {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
    },
}

/// Best-effort delivery fallbacks for when the IPC socket is unavailable —
/// AMF not running, or shutting down. These used to live in each hook script
/// after the `amf notify` pipeline failed; they moved here so the scripts need
/// no JSON parsing to work out which session they are writing about.
///
/// Every step is best-effort: a hook must never fail the agent's turn because
/// a sentinel could not be written.
fn run_notify_fallbacks(
    payload: &serde_json::Value,
    touch_dir: Option<&std::path::Path>,
    remove_dir: Option<&std::path::Path>,
    write_field: &[String],
) {
    let session_id = payload
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();

    if !session_id.is_empty() {
        if let Some(dir) = touch_dir {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::File::create(dir.join(session_id));
        }
        if let Some(dir) = remove_dir {
            let _ = std::fs::remove_file(dir.join(session_id));
        }
    }

    // `--fallback-write-field <FIELD> <NAME>`: persist a payload field under
    // the session's `.claude/` so the dashboard can pick it up later.
    if let [field, name] = write_field
        && let Some(value) = payload.get(field).and_then(serde_json::Value::as_str)
        && let Some(cwd) = payload.get("cwd").and_then(serde_json::Value::as_str)
        && !value.is_empty()
        && !cwd.is_empty()
    {
        let dir = std::path::Path::new(cwd).join(".claude");
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::write(dir.join(name), value);
        }
    }
}

fn capture_reply_draft_in_store(
    path: &std::path::Path,
    number: u32,
    comment: u64,
    request: &str,
    body: &str,
) -> Result<()> {
    if !path.is_file() {
        anyhow::bail!("AMF reply-draft store is unavailable");
    }
    let db = db::AmfDb::open(path)?;
    if !db.capture_pr_comment_reply_draft(number, comment, request, body)? {
        anyhow::bail!("Reply draft refused: this fix request is stale or unknown");
    }
    Ok(())
}

/// Set by the SIGINT/SIGTERM/SIGHUP handler; the main loop turns it into an
/// orderly quit so owned children (a running clone) are torn down.
static TERMINATE_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_terminate_signal(_: libc::c_int) {
    TERMINATE_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Route termination signals into [`TERMINATE_REQUESTED`]. Raw mode already
/// delivers Ctrl+C as a key, so this covers `kill`, a closed terminal and
/// the like.
fn install_terminate_handlers() {
    for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        // SAFETY: the handler only stores to an atomic (async-signal-safe).
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_terminate_signal as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

/// `amf decision …`. Runs in an agent's shell, not the TUI, so it prints: one
/// line on stdout on success, one line on stderr and a non-zero exit on error.
fn run_decision_command(command: DecisionCommands) -> ! {
    use crate::design_review::{capture, record::DecisionText};
    let DecisionCommands::Add {
        kind,
        title,
        why,
        rejected,
        ask,
        supersedes,
    } = command;
    let result = std::env::current_dir()
        .context("cannot read the current directory")
        .and_then(|cwd| {
            capture::decision_add(
                &cwd,
                kind,
                DecisionText {
                    title,
                    why,
                    rejected,
                    ask,
                    supersedes,
                },
                std::env::var(capture::SESSION_ENV).ok(),
            )
        });
    match result {
        Ok(ack) => {
            println!("{ack}");
            std::process::exit(0);
        }
        Err(err) => {
            let message = format!("{err:#}").replace('\n', " ");
            eprintln!("amf decision: {message}");
            std::process::exit(1);
        }
    }
}

/// `amf review …`: one line on stdout on success, one line on stderr and a
/// non-zero exit on error, like `amf decision`.
fn run_review_command(command: ReviewCommands) -> ! {
    use crate::design_review::{capture, record::ReplyKind};
    let ReviewCommands::Reply {
        label,
        done,
        pushback,
        answer,
    } = command;
    let (kind, text) = match (done, pushback, answer) {
        (Some(text), None, None) => (ReplyKind::Done, text),
        (None, Some(text), None) => (ReplyKind::Pushback, text),
        (None, None, Some(text)) => (ReplyKind::Answer, text),
        _ => {
            eprintln!("amf review: give exactly one of --done, --pushback or --answer");
            std::process::exit(2);
        }
    };
    let result = std::env::current_dir()
        .context("cannot read the current directory")
        .and_then(|cwd| {
            capture::reply_add(
                &cwd,
                &label,
                kind,
                &text,
                std::env::var(capture::SESSION_ENV).ok(),
            )
        });
    match result {
        Ok(ack) => {
            println!("{ack}");
            std::process::exit(0);
        }
        Err(err) => {
            let message = format!("{err:#}").replace('\n', " ");
            eprintln!("amf review: {message}");
            std::process::exit(1);
        }
    }
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();

    if cli.version && cli.command.is_none() {
        println!("amf {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    if let Some(Commands::Upgrade) = cli.command {
        return upgrade::upgrade();
    }

    if let Some(Commands::Doctor { json }) = cli.command {
        return run_doctor(json);
    }

    if let Some(Commands::Automation { command }) = cli.command {
        return run_automation_command(command);
    }

    if let Some(Commands::ReplyDraft {
        pr_number,
        comment_id,
        request_id,
    }) = cli.command
    {
        use std::io::Read;
        let mut body = String::new();
        std::io::stdin().read_to_string(&mut body)?;
        let body = body.trim();
        if body.is_empty() {
            anyhow::bail!("Reply draft is empty");
        }
        if request_id.trim().is_empty() {
            anyhow::bail!("Reply draft request id is empty");
        }
        let payload = serde_json::json!({
            "type": "pr-reply-draft",
            "pr_number": pr_number,
            "comment_id": comment_id,
            "draft_request_id": request_id,
            "body": body,
        });
        if let Err(ipc_err) = ipc::send(&ipc::socket_path(), &serde_json::to_string(&payload)?) {
            // A standalone GUI does not bind the TUI socket. The same SQLite
            // request-id guard accepts receipts without launching another AMF.
            capture_reply_draft_in_store(
                &project::db_path(),
                pr_number,
                comment_id,
                &request_id,
                body,
            )
            .map_err(|e| {
                e.context(format!(
                    "AMF socket delivery failed first ({ipc_err:#}), then the reply-draft store fallback failed"
                ))
            })?;
        }
        return Ok(());
    }

    if let Some(Commands::Notify {
        payload: payload_args,
        fallback_touch,
        fallback_remove,
        fallback_write_field,
    }) = cli.command
    {
        use std::io::Read;
        let mut stdin = String::new();
        // A hook with nothing on stdin is still worth sending: the session
        // identity comes from the environment, not the pipe.
        let _ = std::io::stdin().read_to_string(&mut stdin);

        let env = hook_payload::HookEnv::from_process_env();
        let Some(payload) = hook_payload::build_payload(&stdin, &env, &payload_args.into_options())
        else {
            // A missing required field or no session identity at all: there is
            // nothing the dashboard could do with this, so it is not an error.
            return Ok(());
        };

        let sent = ipc::send(&ipc::socket_path(), &serde_json::to_string(&payload)?).is_ok();
        if !sent {
            run_notify_fallbacks(
                &payload,
                fallback_touch.as_deref(),
                fallback_remove.as_deref(),
                &fallback_write_field,
            );
        }
        return Ok(());
    }

    if let Some(Commands::HookPayload { payload: args }) = cli.command {
        use std::io::Read;
        let mut stdin = String::new();
        // Usually nothing: the caller supplies every field as a flag.
        let _ = std::io::stdin().read_to_string(&mut stdin);

        let env = hook_payload::HookEnv::from_process_env();
        let Some(payload) = hook_payload::build_payload(&stdin, &env, &args.into_options()) else {
            anyhow::bail!("refusing to build a payload with no session identity");
        };
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(());
    }

    if let Some(Commands::HookField { paths }) = &cli.command {
        use std::io::Read;
        let mut stdin = String::new();
        let _ = std::io::stdin().read_to_string(&mut stdin);

        // Unparseable or absent input is not an error: the caller is a hook
        // script that treats "no value" as "nothing to do".
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(stdin.trim())
            && let Some(text) = hook_payload::field_text(&value, paths)
        {
            print!("{text}");
        }
        return Ok(());
    }

    if let Some(Commands::NotifyWait {
        timeout_ms,
        payload: payload_args,
        reject_exit_code,
    }) = cli.command
    {
        use std::io::Read;
        let mut stdin = String::new();
        std::io::stdin().read_to_string(&mut stdin)?;

        // With no payload flags this stays a verbatim passthrough, which the
        // diff-review plugin depends on — it builds its own payload and sets
        // `session_id` to the provider's id, not the tmux session.
        let payload = if payload_args.is_empty() {
            let trimmed = stdin.trim();
            if trimmed.is_empty() {
                return Ok(());
            }
            trimmed.to_string()
        } else {
            let env = hook_payload::HookEnv::from_process_env();
            let Some(built) =
                hook_payload::build_payload(&stdin, &env, &payload_args.into_options())
            else {
                return Ok(());
            };
            serde_json::to_string(&built)?
        };

        let reply = ipc::send_wait(
            &ipc::socket_path(),
            &payload,
            Duration::from_millis(timeout_ms),
        )?;

        if let Some(code) = reject_exit_code
            && hook_payload::reply_is_reject(&reply)
        {
            std::process::exit(i32::from(code));
        }

        println!(
            "{}",
            serde_json::to_string(&reply).unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }

    if let Some(Commands::Decision { command }) = cli.command {
        run_decision_command(command);
    }

    if let Some(Commands::Review { command }) = cli.command {
        run_review_command(command);
    }

    if let Some(Commands::SetStatus {
        session_id,
        status_text,
    }) = cli.command
    {
        let db_path = project::db_path();
        let db = db::AmfDb::open_or_seed(&db_path, &project::global_db_path())?;
        let store = db.load_store()?;
        let feature_id = store
            .projects
            .iter()
            .flat_map(|project| &project.features)
            .find_map(|feature| {
                feature
                    .sessions
                    .iter()
                    .any(|session| session.id == session_id)
                    .then(|| feature.id.clone())
            })
            .context("session not found in store")?;
        db.upsert_session_status(&session_id, &feature_id, &status_text, None)?;
        // Best-effort IPC push so a running AMF instance updates immediately.
        let json = serde_json::json!({
            "type": "session-status",
            "session_id": session_id,
            "message": status_text,
        });
        let _ = ipc::send(&ipc::socket_path(), &json.to_string());
        return Ok(());
    }

    let config = load_config();
    TmuxManager::configure_control_mode(config.tmux_control_mode);

    if let Err(e) = TmuxManager::check_available() {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }

    debug::install_panic_hook();
    debug::rotate_log_if_needed();

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture,
        SetCursorStyle::SteadyBlock
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| {
        draw_loading(
            frame,
            "Loading AMF...",
            startup_loading_hint(Duration::ZERO),
        )
    })?;

    install_terminate_handlers();
    let result = panic::catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        cleanup_global_hooks();
        app::App::cleanup_stale_thinking_files();

        let db_path = project::db_path();
        let mut app = App::new(db_path)?;
        app.log_startup();

        // Check for VS Code availability in the background so it doesn't
        // block startup.  The result is applied once ready.
        let vscode_check_rx = {
            let (tx, rx) = std::sync::mpsc::channel::<bool>();
            std::thread::spawn(move || {
                let available = std::process::Command::new("code")
                    .arg("--version")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok();
                let _ = tx.send(available);
            });
            rx
        };

        if !app.store.has_any_harnesses() {
            app.open_harness_setup(true);
        }

        // Start IPC socket server for push-based hook notifications.
        let socket = ipc::socket_path();
        match ipc::start_with_wakeup(&socket, Some(app.view_wakeup_tx())) {
            Ok(guard) => {
                app.log_info("ipc", format!("Socket listening at {}", socket.display()));
                app.ipc = Some(guard);
            }
            Err(e) => {
                app.log_warn(
                    "ipc",
                    format!(
                        "Could not start IPC socket, \
                         falling back to file polling: {e}"
                    ),
                );
            }
        }

        let result = run_loop(&mut terminal, &mut app, vscode_check_rx);
        // Kill a mid-flight clone's process group and remove the directory
        // it owns before the process exits (a panic unwinds through the
        // handle's own Drop instead).
        app.shutdown_clone_job();
        result
    }));

    debug::flush_log_writer();
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableBracketedPaste,
        DisableMouseCapture,
        SetCursorStyle::DefaultUserShape,
        LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;

    match result {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!(
            "AMF panicked; see {}",
            debug::global_log_path().display()
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn startup_loading_message(
    sync_statuses_pending: bool,
    session_status_pending: bool,
    usage_pending: bool,
    claude_hooks_pending: bool,
    opencode_plugins_pending: bool,
    sidebar_warm_pending: bool,
    session_status_bg_pending: bool,
) -> &'static str {
    if sync_statuses_pending {
        "Checking managed sessions..."
    } else if session_status_pending || session_status_bg_pending {
        "Reading session status..."
    } else if usage_pending {
        "Refreshing usage..."
    } else if claude_hooks_pending {
        "Refreshing Claude hooks..."
    } else if opencode_plugins_pending {
        "Refreshing opencode plugins..."
    } else if sidebar_warm_pending {
        "Preparing dashboard..."
    } else {
        "Loading AMF..."
    }
}

fn startup_loading_hint(elapsed: Duration) -> &'static str {
    const HINT_ROTATION_SECS: u64 = 4;
    const HINTS: &[&str] = &[
        "Tip: Ctrl+Space then R refreshes pane sizing if the view looks wrong.",
        "Tip: Press D on the dashboard to open the debug log.",
        "Tip: Ctrl+Space opens view-mode commands while inside a session.",
    ];

    let index = (elapsed.as_secs() / HINT_ROTATION_SECS) as usize % HINTS.len();
    HINTS[index]
}

fn startup_loading_pending(
    sync_statuses_pending: bool,
    session_status_pending: bool,
    claude_hooks_pending: bool,
    opencode_plugins_pending: bool,
) -> bool {
    sync_statuses_pending
        || session_status_pending
        || claude_hooks_pending
        || opencode_plugins_pending
}

fn startup_sidebar_can_warm(session_status_inflight: bool, usage_stats_inflight: bool) -> bool {
    !session_status_inflight && !usage_stats_inflight
}

fn draw_loading(frame: &mut Frame, message: &str, hint: &str) {
    let area = frame.area();
    frame.render_widget(Block::default(), area);

    let width = area.width.min(48);
    let height = 7u16.min(area.height);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );

    let text = vec![
        Line::from(Span::styled(
            "AMF",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            message.to_string(),
            Style::default().fg(Color::Gray),
        )),
        Line::from(""),
        Line::from(Span::styled(
            hint.to_string(),
            Style::default().fg(Color::DarkGray),
        )),
    ];
    let paragraph = Paragraph::new(text).alignment(Alignment::Center);
    frame.render_widget(paragraph, rect);
}

/// [`read_json_input`] for requests whose every field is optional: an
/// interactive stdin (nothing piped) or an empty body means `{}`.
fn read_json_input_or_empty(file: Option<&PathBuf>) -> Result<String> {
    use std::io::IsTerminal;

    let reads_stdin = file.is_none_or(|path| path.as_os_str() == "-");
    if reads_stdin && std::io::stdin().is_terminal() {
        return Ok("{}".to_string());
    }
    let payload = read_json_payload(file)?;
    Ok(if payload.is_empty() {
        "{}".to_string()
    } else {
        payload
    })
}

fn read_json_input(file: Option<&PathBuf>) -> Result<String> {
    let payload = read_json_payload(file)?;
    if payload.is_empty() {
        anyhow::bail!("Automation request payload is empty");
    }
    Ok(payload)
}

/// Read and trim the request body; empty is returned as-is for the caller to
/// judge.
fn read_json_payload(file: Option<&PathBuf>) -> Result<String> {
    use std::io::Read;

    let mut payload = String::new();
    match file {
        Some(path) if path.as_os_str() != "-" => {
            payload = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read {}", path.display()))?;
        }
        _ => {
            std::io::stdin()
                .read_to_string(&mut payload)
                .context("Failed to read automation JSON from stdin")?;
        }
    }

    Ok(payload.trim().to_string())
}

/// `amf doctor`. Runs entirely outside the TUI, so printing to stdout is the
/// right thing here — the no-`println!` rule is about corrupting the terminal
/// while ratatui owns it.
///
/// Read-only by construction, down to how the database is opened: `doctor` uses
/// [`db::AmfDb::open_read_only`], which will not create the file, will not
/// migrate the schema, and will not switch the journal mode — the ordinary
/// `open` does all three, which would make "nothing was changed" untrue before
/// the first check even ran. A database that does not exist yet, or that cannot
/// be read, degrades to a report without the store rather than to a write.
fn run_doctor(json: bool) -> Result<()> {
    use resources::doctor;

    // `load_config` would create `config.json` on a machine that has none, and
    // rewrite it on a key migration. Read it instead.
    let config = app::setup::read_config();
    let db_path = project::db_path();
    let db = match db::AmfDb::open_read_only(&db_path) {
        Ok(db) => Some(db),
        Err(err) => {
            if !json {
                println!(
                    "Note: {} ({err}) - reporting on the machine only.\n",
                    db_path.display()
                );
            }
            None
        }
    };
    let store = match db.as_ref().map(|db| db.load_store()) {
        Some(Ok(store)) => store,
        Some(Err(err)) => {
            if !json {
                println!(
                    "Note: could not read the AMF store ({err}) - run amf once to migrate it.\n"
                );
            }
            project::ProjectStore::empty()
        }
        None => project::ProjectStore::empty(),
    };

    let tmux_sessions = tmux::TmuxManager::list_sessions().unwrap_or_default();
    let live = resources::limits::LiveHarnesses::probe(&tmux::TmuxManager);
    let editors = db
        .as_ref()
        .and_then(|db| db.all_launched_editors().ok())
        .unwrap_or_default();
    let worktrees = doctor::worktrees_on_disk(&store);
    let tailscale = crate::tailscale::TailscaleCli::new(
        config.remote_tailscale_cli.as_deref(),
        config.remote_tailscale_socket.as_deref(),
    )
    .probe(crate::tailscale::bind_port(&config.remote_bind));
    let paired_devices = db
        .as_ref()
        .and_then(|db| db.list_remote_devices().ok())
        .map_or(0, |devices| devices.iter().filter(|d| !d.revoked).count());

    let report = doctor::diagnose(&doctor::Inputs {
        config: &config,
        store: &store,
        live: &live,
        tmux_sessions: &tmux_sessions,
        memory: resources::mem::probe(),
        is_wsl: doctor::detect_wsl(),
        worktrees: &worktrees,
        editors: &editors,
        pid_alive: &doctor::pid_alive,
        tailscale: &tailscale,
        paired_devices,
        uplink: doctor::probe_uplink(),
    });

    if json {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.render());
    }
    // Advice, not a verdict: findings never fail the command.
    Ok(())
}

fn env_feature_session_id() -> Option<String> {
    std::env::var(automation::FEATURE_SESSION_ID_ENV).ok()
}

fn parse_session_request<T: serde::de::DeserializeOwned>(
    file: Option<&PathBuf>,
    action: &str,
) -> Result<T> {
    // An empty body means "all defaults", so `amf automation list-sessions`
    // works with no input from inside an agent session.
    let payload = read_json_input_or_empty(file)?;
    serde_json::from_str(&payload).with_context(|| format!("Invalid {action} JSON payload"))
}

fn send_session_automation(payload: serde_json::Value, timeout_ms: u64) -> Result<()> {
    let socket = ipc::socket_path();
    let outbound = serde_json::to_string(&payload)?;
    let reply = ipc::send_wait(&socket, &outbound, Duration::from_millis(timeout_ms))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&reply).unwrap_or_else(|_| "{}".to_string())
    );
    Ok(())
}

fn run_automation_command(command: AutomationCommands) -> Result<()> {
    match command {
        AutomationCommands::CreateProject {
            file,
            dry_run,
            timeout_ms,
        } => {
            let payload = read_json_input(file.as_ref())?;
            let mut request: automation::CreateProjectRequest =
                serde_json::from_str(&payload).context("Invalid create_project JSON payload")?;
            if dry_run {
                request.dry_run = true;
            }

            let socket = ipc::socket_path();
            let outbound = serde_json::to_string(&request.ipc_payload())?;
            let reply = ipc::send_wait(&socket, &outbound, Duration::from_millis(timeout_ms))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_else(|_| "{}".to_string())
            );
            Ok(())
        }
        AutomationCommands::CreateSession {
            file,
            dry_run,
            timeout_ms,
        } => {
            let payload = read_json_input(file.as_ref())?;
            let mut request: automation::CreateSessionRequest =
                serde_json::from_str(&payload).context("Invalid create_session JSON payload")?;
            if dry_run {
                request.dry_run = true;
            }
            if request.target().is_empty() {
                request.feature_session_id = std::env::var(automation::FEATURE_SESSION_ID_ENV).ok();
            }

            let socket = ipc::socket_path();
            let outbound = serde_json::to_string(&request.ipc_payload())?;
            let reply = ipc::send_wait(&socket, &outbound, Duration::from_millis(timeout_ms))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_else(|_| "{}".to_string())
            );
            Ok(())
        }
        AutomationCommands::ListSessions { file, timeout_ms } => {
            let mut request: automation::ListSessionsRequest =
                parse_session_request(file.as_ref(), "list_sessions")?;
            request.target.fill_from_env(env_feature_session_id());
            send_session_automation(request.ipc_payload(), timeout_ms)
        }
        AutomationCommands::CaptureSession { file, timeout_ms } => {
            let mut request: automation::CaptureSessionRequest =
                parse_session_request(file.as_ref(), "capture_session")?;
            request.target.fill_from_env(env_feature_session_id());
            send_session_automation(request.ipc_payload(), timeout_ms)
        }
        AutomationCommands::SendSessionInput { file, timeout_ms } => {
            let mut request: automation::SendSessionInputRequest =
                parse_session_request(file.as_ref(), "send_session_input")?;
            request.target.fill_from_env(env_feature_session_id());
            send_session_automation(request.ipc_payload(), timeout_ms)
        }
        AutomationCommands::RemoveSession { file, timeout_ms } => {
            let mut request: automation::RemoveSessionRequest =
                parse_session_request(file.as_ref(), "remove_session")?;
            request.target.fill_from_env(env_feature_session_id());
            send_session_automation(request.ipc_payload(), timeout_ms)
        }
        AutomationCommands::CreateFeature {
            file,
            dry_run,
            no_start,
            timeout_ms,
        } => {
            let payload = read_json_input(file.as_ref())?;
            let mut request: automation::CreateFeatureRequest =
                serde_json::from_str(&payload).context("Invalid create_feature JSON payload")?;
            if dry_run {
                request.dry_run = true;
            }

            request.no_start |= no_start;

            let socket = ipc::socket_path();
            let outbound = serde_json::to_string(&request.ipc_payload())?;
            let reply = ipc::send_wait(&socket, &outbound, Duration::from_millis(timeout_ms))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_else(|_| "{}".to_string())
            );
            Ok(())
        }
        AutomationCommands::CreateBatchFeatures {
            file,
            dry_run,
            timeout_ms,
        } => {
            let payload = read_json_input(file.as_ref())?;
            let mut request: automation::CreateBatchFeaturesRequest =
                serde_json::from_str(&payload)
                    .context("Invalid create_batch_features JSON payload")?;
            if dry_run {
                request.dry_run = true;
            }

            let socket = ipc::socket_path();
            let outbound = serde_json::to_string(&request.ipc_payload())?;
            let reply = ipc::send_wait(&socket, &outbound, Duration::from_millis(timeout_ms))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_else(|_| "{}".to_string())
            );
            Ok(())
        }
        AutomationCommands::SeedAiReview { file, timeout_ms } => {
            let payload = read_json_input(file.as_ref())?;
            let request: automation::SeedAiReviewRequest =
                serde_json::from_str(&payload).context("Invalid seed_ai_review JSON payload")?;
            let socket = ipc::socket_path();
            let outbound = serde_json::to_string(&request.ipc_payload())?;
            let reply = ipc::send_wait(&socket, &outbound, Duration::from_millis(timeout_ms))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&reply).unwrap_or_else(|_| "{}".to_string())
            );
            Ok(())
        }
    }
}

/// Merges AMF thinking-detection hooks into ~/.claude/settings.json.
///
/// Uses Claude Code's PreToolUse / Stop hooks to touch / remove a
/// sentinel file at /tmp/amf-thinking/<AMF_SESSION> so the dashboard
/// can show a throbber without polling tmux pane content.
///
/// The function is idempotent: it only appends entries when they are
/// not already present, and silently skips on any I/O error.
/// Removes any AMF-managed hook entries that were previously
/// injected into the global ~/.claude/settings.json.
/// Hook management now happens in the per-worktree local
/// settings via `ensure_notification_hooks`.
fn cleanup_global_hooks() {
    let home = match std::env::var("HOME") {
        Ok(h) => h,
        Err(_) => return,
    };
    let settings_path = std::path::PathBuf::from(&home)
        .join(".claude")
        .join("settings.json");
    let extra_cmds = [format!("{home}/.config/amf/notify.sh")];
    let extra: Vec<&str> = extra_cmds.iter().map(|s| s.as_str()).collect();
    cleanup_hooks_at(&settings_path, &extra);
}

/// Inner logic for `cleanup_global_hooks`, factored out for
/// testability.  `extra_cmds` are host-specific command
/// strings (e.g. absolute paths) to remove in addition to
/// the static AMF commands.
pub fn cleanup_hooks_at(settings_path: &std::path::Path, extra_cmds: &[&str]) {
    use serde_json::Value;

    let mut root: Value = match std::fs::read_to_string(settings_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(v) => v,
        None => return,
    };

    let Some(hooks_obj) = root.get_mut("hooks").and_then(|h| h.as_object_mut()) else {
        return;
    };

    // Static commands previously injected by AMF globally.
    let static_cmds: &[&str] = &[
        "[ -n \"$AMF_SESSION\" ] && mkdir -p /tmp/amf-thinking && touch \"/tmp/amf-thinking/$AMF_SESSION\" || true",
        "[ -n \"$AMF_SESSION\" ] && rm -f \"/tmp/amf-thinking/$AMF_SESSION\" || true",
        "/tmp/debug-hook.sh",
    ];

    let mut changed = false;
    for event_arr in hooks_obj.values_mut() {
        let Some(arr) = event_arr.as_array_mut() else {
            continue;
        };
        let before = arr.len();
        arr.retain(|entry| {
            !entry["hooks"].as_array().is_some_and(|hs| {
                hs.iter().any(|h| {
                    h["command"].as_str().is_some_and(|c| {
                        static_cmds.contains(&c)
                            || extra_cmds.contains(&c)
                            || app::setup::is_amf_claude_hook_command(c, &[])
                    })
                })
            })
        });
        if arr.len() != before {
            changed = true;
        }
    }

    // Drop empty event arrays.
    hooks_obj.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));

    if !changed {
        return;
    }

    if let Ok(serialized) = serde_json::to_string_pretty(&root) {
        let _ = std::fs::write(settings_path, serialized + "\n");
    }
}

/// Minimal deadline registry for the event loop: every periodic
/// subsystem contributes its next-due instant and the loop sleeps in
/// `poll()` until the earliest one (or an fd event: stdin, snapshot
/// wakeup, IPC wakeup). New periodic work must register here, making
/// its scheduling cost explicit — zero work while idle is the default.
#[derive(Default)]
struct LoopDeadlines {
    next: Option<Instant>,
}

impl LoopDeadlines {
    fn register(&mut self, due_at: Instant) {
        self.next = Some(match self.next {
            Some(current) => current.min(due_at),
            None => due_at,
        });
    }

    fn register_after(&mut self, since: Instant, interval: Duration) {
        self.register(since + interval);
    }

    /// Time to sleep until the earliest deadline. The floor guards
    /// against a busy spin when a due task is deferred (e.g. background
    /// sync during active view input); the cap bounds how stale
    /// anything not represented by a deadline or fd can get.
    fn sleep_duration(&self, now: Instant, floor: Duration, cap: Duration) -> Duration {
        self.next
            .map(|due_at| due_at.saturating_duration_since(now))
            .unwrap_or(cap)
            .clamp(floor, cap)
    }
}

/// Hand the terminal to `$VISUAL`/`$EDITOR` for one file, then take it back.
///
/// The teardown/restore pair mirrors `run()`'s setup exactly, so the editor
/// runs on a terminal in the state it would have had if AMF were never
/// started. Failures are reported through `app.message` rather than bubbling
/// up: a missing editor should not end the session — but the screen is always
/// restored first, since returning to a half-torn-down terminal is worse than
/// any editor error.
fn run_pending_editor<B: Backend + io::Write>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    request: app::PendingEditorOpen,
) -> Result<()> {
    let display_path = request.path.display().to_string();
    let invocation = match app::review::resolve_editor_command(&display_path, request.line) {
        Ok(invocation) => invocation,
        Err(reason) => {
            app.message = Some(reason);
            return Ok(());
        }
    };

    // Fingerprint before handing over so an edit can trigger a diff reload —
    // the reviewer went in to look, but may well come out having changed
    // something, and a stale diff underneath the comments is a trap.
    let before = std::fs::metadata(&request.path)
        .ok()
        .and_then(|meta| meta.modified().ok().map(|time| (meta.len(), time)));

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableBracketedPaste,
        DisableMouseCapture,
        SetCursorStyle::DefaultUserShape,
        LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;

    let (program, args) = invocation;
    app.log_info(
        "review",
        format!("Opening {display_path} in {program} {}", args.join(" ")),
    );
    let status = std::process::Command::new(&program)
        .args(&args)
        .current_dir(&request.workdir)
        .status();

    enable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture,
        SetCursorStyle::SteadyBlock
    )?;
    terminal.hide_cursor()?;
    terminal.clear()?;

    match status {
        Err(err) => {
            app.log_error("review", format!("Could not run {program}: {err}"));
            app.message = Some(format!("Could not run {program}: {err}"));
        }
        Ok(status) if !status.success() => {
            app.message = Some(format!("{program} exited with {status}"));
        }
        Ok(_) => {
            let after = std::fs::metadata(&request.path)
                .ok()
                .and_then(|meta| meta.modified().ok().map(|time| (meta.len(), time)));
            if before != after {
                app.message = Some(format!("{} changed — reloading diff", request.display));
                app.refresh_diff_viewer();
            } else {
                app.message = Some(format!("Closed {}", request.display));
            }
        }
    }

    Ok(())
}

// The `io::Write` bound is what lets `run_pending_editor` drive the terminal's
// alternate screen / raw mode through the backend, the same way `run` does.
fn run_loop<B: Backend + io::Write>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    vscode_check_rx: std::sync::mpsc::Receiver<bool>,
) -> Result<()> {
    let mut last_sync = std::time::Instant::now();
    let mut last_thinking_sync = std::time::Instant::now();
    let mut last_file_log_flush = std::time::Instant::now();
    let mut last_log_rotation_check = std::time::Instant::now();
    let mut last_notification_prune = std::time::Instant::now();
    // Clear out notification files abandoned by previous runs before the
    // first scan, so a directory grown large over days does not slow the
    // initial reconciliation.
    app.prune_stale_notifications();
    let mut last_usage_debug: Option<(Option<i64>, Option<i64>, u64, u64)> = None;
    let mut last_claude_usage_debug: Option<String> = None;
    let mut last_resize: Option<(u16, u16, String, String)> = None;
    let mut force_redraw = true;
    let startup_grace_until = Instant::now() + app.config.input_request_wait_duration();
    let mut startup_task_spacing_until = Instant::now();
    let mut startup_sync_statuses_pending = true;
    let mut startup_session_status_pending = true;
    let mut startup_usage_pending = true;
    let mut startup_claude_hooks_pending = true;
    let mut startup_opencode_plugins_pending = true;
    let mut startup_sidebar_warm_pending = true;
    // Another process (the desktop GUI, a second TUI, `amf` automation) can
    // commit to the shared store at any time. Picking that up here keeps the
    // next local save from conflicting on it; a one-row `store_meta` read is
    // cheap, but there is no reason to issue it every frame either.
    const STORE_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
    let mut last_store_refresh_check = Instant::now();
    const ANIMATED_REDRAW_INTERVAL: Duration = Duration::from_millis(125);
    const VIEW_IDLE_REFRESH_QUIET_PERIOD: Duration = Duration::from_millis(150);
    // Thinking sync is event-driven via the filesystem watcher; this
    // is only the safety-net cadence when the watcher is running.
    const THINKING_SYNC_FALLBACK_INTERVAL: Duration = Duration::from_secs(2);
    // Status sync is event-driven via the tmux observer; this is only
    // the safety-net cadence when the observer is running.
    const STATUSES_SYNC_FALLBACK_INTERVAL: Duration = Duration::from_secs(30);
    let wakeup_rx_fd: Option<RawFd> = app.view_wakeup_rx_fd();
    let startup_loading_started_at = Instant::now();
    let mut last_view_refresh_request = Instant::now();
    // Backoff for pane-size drift corrections: if drift reappears right
    // after we fixed it, something else (another AMF instance, a user
    // attached elsewhere) is also resizing the pane, and fighting it
    // every few seconds garbles the agent's screen on each SIGWINCH.
    const DRIFT_CORRECTION_BACKOFF: Duration = Duration::from_secs(30);
    let mut last_drift_correction: Option<Instant> = None;
    // Terminal resizes arrive as a stream while a window is dragged or
    // re-tiled; forwarding each one to tmux lands a SIGWINCH mid-frame
    // in the agent pane, and every reflow can bake blended rows into
    // its scrollback. Wait for the viewport to hold still before
    // resizing the pane.
    const VIEWPORT_RESIZE_DEBOUNCE: Duration = Duration::from_millis(250);
    let mut last_viewport_dims: Option<(u16, u16)> = None;
    let mut viewport_stable_since = Instant::now();
    // Periodic re-anchor bounce for Claude panes. Two-phase so the main
    // thread never sleeps: shrink the pane one row, then restore it a
    // later iteration once `VIEW_REANCHOR_BOUNCE_DWELL` has passed. The
    // restore tuple is `(session, window, cols, full_rows, shrunk_at)`.
    let mut last_reanchor_bounce = Instant::now();
    let mut pending_reanchor_restore: Option<(String, String, u16, u16, Instant)> = None;
    let mut last_statuses_sync = std::time::Instant::now();
    // Independent of `last_statuses_sync`/`is_viewing`: the ambient PR badge
    // and PR Triage sidebar box are meant to stay live *while* the user is
    // inside a session, so this cadence must not be gated on being back on
    // the dashboard the way tmux status reconciliation is.
    // Backdated so the first badge sweep lands seconds after launch rather
    // than a full interval later. Lengthening the interval to 5 minutes
    // (`ACTIVE_PR_SYNC_INTERVAL`) also, unintentionally, made a freshly opened
    // dashboard sit blank for 5 minutes before any PR badge appeared; it used
    // to be 30 seconds. The interval governs how often badges *refresh*, not
    // how long the user waits to see one at all.
    let mut last_active_pr_sync = std::time::Instant::now()
        .checked_sub(ACTIVE_PR_SYNC_INTERVAL.saturating_sub(Duration::from_secs(5)))
        .unwrap_or_else(std::time::Instant::now);
    let mut last_redraw_signature = app.redraw_signature();

    loop {
        // Carried over from the end of the previous iteration so the
        // signature is hashed only once per loop.
        let loop_state_signature = last_redraw_signature;
        let is_viewing = matches!(app.mode, app::AppMode::Viewing(_));
        // The compose box keeps the live pane visible behind it, so the
        // pane-refresh paths must stay active while composing too.
        let pane_live = is_viewing || matches!(app.mode, app::AppMode::Compose(_));
        let animating = app.has_visible_animation();

        let size = terminal.size()?;
        let visible_rows = size.height.saturating_sub(3);
        app.viewport_cols = size.width;
        app.viewport_rows = visible_rows;
        app.viewport_total_rows = size.height;
        if last_viewport_dims != Some((size.width, size.height)) {
            last_viewport_dims = Some((size.width, size.height));
            viewport_stable_since = Instant::now();
        }

        app.throbber_state.calc_next();
        if app.tick_toasts() {
            force_redraw = true;
        }

        if matches!(app.mode, app::AppMode::RunningHook(_))
            && let Err(e) = app.poll_running_hook()
        {
            app.show_error(e);
        }

        if matches!(app.mode, app::AppMode::DeletingFeatureInProgress(_))
            && let Err(e) = app.poll_deleting_feature()
        {
            app.show_error(e);
        }

        force_redraw |= app.poll_pr_workspace_bg();

        if matches!(app.mode, app::AppMode::DiffReviewPrompt(_))
            && let Err(e) = app.poll_diff_review_explanation()
        {
            app.show_error(e);
        }

        if matches!(app.mode, app::AppMode::DiffViewer(_))
            && let Err(e) = app.poll_review_walkthrough()
        {
            app.show_error(e);
        }

        if matches!(app.mode, app::AppMode::DiffViewer(_))
            && let Err(e) = app.poll_co_review()
        {
            app.show_error(e);
        }

        if matches!(app.mode, app::AppMode::DiffViewer(_))
            && let Err(e) = app.poll_changeset_overview()
        {
            app.show_error(e);
        }

        if matches!(app.mode, app::AppMode::DiffViewer(_))
            && let Err(e) = app.poll_final_review_check()
        {
            app.show_error(e);
        }

        if matches!(app.mode, app::AppMode::SyntaxLanguagePicker(_))
            && let Err(e) = app.poll_syntax_language_picker()
        {
            app.show_error(e);
        }

        if matches!(app.mode, app::AppMode::HarnessSetup(_)) {
            app.poll_harness_checks();
        }

        if !app.background_deletions.is_empty()
            && let Err(e) = app.poll_background_deletions()
        {
            app.show_error(e);
        }

        if !app.background_hooks.is_empty()
            && let Err(e) = app.poll_background_hooks()
        {
            app.show_error(e);
        }

        if app.has_active_sidebar() {
            force_redraw |= app.poll_codex_sidebar_metadata();
        }

        if app.session_status_bg.is_some() {
            let started_at = Instant::now();
            if app.poll_session_status_bg() {
                app.perf
                    .record_duration("startup.sync_session_status_applied", started_at.elapsed());
                force_redraw = true;
            }
        }

        if app.active_pr_bg.is_some() && app.poll_active_pr_bg() {
            force_redraw = true;
        }

        if !app.pr_workspace_owns_engines()
            && app.pr_review_work.fetch_pending()
            && app.poll_pr_review_bg()
        {
            force_redraw = true;
        }

        if app.pr_review_work.review_list_pending() && app.poll_pr_review_list_bg() {
            force_redraw = true;
        }

        if app.pr_review_work.review_open_pending() && app.poll_pr_review_open_bg() {
            force_redraw = true;
        }

        if !app.pr_workspace_owns_engines()
            && app.pr_review_work.review_post_pending()
            && app.poll_pr_review_post_bg()
        {
            force_redraw = true;
        }

        if app.issue_work.pending() && app.poll_issue_browser_bg() {
            force_redraw = true;
        }

        if app.issue_comment_work.pending() && app.poll_issue_comment_bg() {
            force_redraw = true;
        }

        if !app.pr_workspace_owns_engines()
            && app.pr_review_work.investigation_pending()
            && app.poll_pr_investigation_bg()
        {
            force_redraw = true;
        }

        if app.model_analysis_work.pending() && app.poll_model_analysis() {
            force_redraw = true;
        }

        if app.plan_interview_ai_bg.is_some() && app.poll_plan_interview_ai_bg() {
            force_redraw = true;
        }

        if app.plan_interview_synthesis_bg.is_some() && app.poll_plan_interview_synthesis_bg() {
            force_redraw = true;
        }

        if app.plan_interview_critique_bg.is_some() && app.poll_plan_interview_critique_bg() {
            force_redraw = true;
        }

        if app.plan_interview_directed_feedback_bg.is_some()
            && app.poll_plan_interview_directed_feedback_bg()
        {
            force_redraw = true;
        }

        if app.plan_interview_investigation_bg.is_some()
            && app.poll_plan_interview_investigation_bg()
        {
            force_redraw = true;
        }

        if app.review_memory_bootstrap_bg.is_some() && app.poll_review_memory_bootstrap_bg() {
            force_redraw = true;
        }

        if app.review_memory_compact_bg.is_some() && app.poll_review_memory_compact_bg() {
            force_redraw = true;
        }

        if !app.pr_workspace_owns_engines()
            && app.memory_ai_summary_bg.is_some()
            && app.poll_memory_ai_summary_bg()
        {
            force_redraw = true;
        }

        if !app.pr_workspace_owns_engines()
            && app.ai_review_run.is_pending()
            && app.poll_ai_pr_review_bg()
        {
            force_redraw = true;
        }

        if !app.pr_workspace_owns_engines()
            && app.ai_review_triage_refresh_bg.is_some()
            && app.poll_ai_review_triage_refresh_bg()
        {
            force_redraw = true;
        }

        if !app.pr_workspace_owns_engines()
            && app.codex_models_cli_bg.is_some()
            && app.poll_codex_models_cli_bg()
        {
            force_redraw = true;
        }

        // Learning Mode answers arrive one per finished question, and several
        // can be in flight at once, so this drains rather than polling a
        // single-shot slot.
        if app.poll_learning_answers_bg() {
            force_redraw = true;
        }
        if app.design_review_opening.is_some() && app.poll_design_review_opening() {
            force_redraw = true;
        }
        // Design Review packet: gathered inputs and staff runs.
        if app.design_review_packet.pending() && app.poll_design_review_bg() {
            force_redraw = true;
        }
        if !app.pr_workspace_owns_engines() && app.poll_review_questions() {
            force_redraw = true;
        }
        force_redraw |= app.poll_markdown_diagrams();

        if app.poll_clone_preflight() {
            force_redraw = true;
        }
        if app.poll_clone_progress() {
            force_redraw = true;
        }
        if app.sync_clone_project_mode() {
            force_redraw = true;
        }

        if app.poll_remote_server_bg() {
            force_redraw = true;
        }
        // Not gated on the server toggle: see `app/remote_push.rs`.
        app.poll_remote_push();
        app.poll_tts_service();

        if app.latest_prompt_menu_bg.is_some() && app.poll_latest_prompt_menu_bg() {
            force_redraw = true;
        }

        if last_store_refresh_check.elapsed() >= STORE_REFRESH_INTERVAL {
            last_store_refresh_check = Instant::now();
            match app.refresh_store_if_changed_elsewhere() {
                Ok(true) => force_redraw = true,
                Ok(false) => {}
                // Logged, not shown: a transient read failure retries in a
                // second, and the save path still detects the conflict.
                Err(e) => {
                    app.log_warn("store", format!("couldn't check for external changes: {e}"))
                }
            }
        }

        // Apply the one-shot VS Code availability check when it resolves.
        if let Ok(available) = vscode_check_rx.try_recv() {
            app.vscode_available = available;
        }

        if let Some(alert) = debug::take_user_alert() {
            app.push_toast_info(alert);
            force_redraw = true;
        }

        if app.leader_active && app.leader_timed_out() {
            app.deactivate_leader();
            force_redraw = true;
        }

        let startup_tasks_pending = startup_sync_statuses_pending
            || startup_session_status_pending
            || startup_usage_pending
            || startup_claude_hooks_pending
            || startup_opencode_plugins_pending
            || startup_sidebar_warm_pending;
        // Usage parsing and sidebar warming remain startup-owned so periodic
        // refreshes do not overlap them, but they run behind the interactive
        // dashboard rather than extending the blocking loading screen.
        let startup_loading = startup_loading_pending(
            startup_sync_statuses_pending,
            startup_session_status_pending,
            startup_claude_hooks_pending,
            startup_opencode_plugins_pending,
        );

        let poll_duration = if startup_loading {
            Duration::ZERO
        } else {
            let now = Instant::now();
            let mut deadlines = LoopDeadlines::default();
            deadlines.register_after(last_sync, Duration::from_secs(5));
            let thinking_fallback = if app.fs_watcher.is_some() {
                THINKING_SYNC_FALLBACK_INTERVAL
            } else {
                Duration::from_millis(500)
            };
            deadlines.register_after(last_thinking_sync, thinking_fallback);
            deadlines.register_after(last_file_log_flush, Duration::from_secs(1));
            deadlines.register_after(last_active_pr_sync, ACTIVE_PR_SYNC_INTERVAL);
            if !is_viewing {
                let statuses_fallback = if app.tmux_observer.is_some() {
                    STATUSES_SYNC_FALLBACK_INTERVAL
                } else {
                    Duration::from_secs(5)
                };
                deadlines.register_after(last_statuses_sync, statuses_fallback);
            }
            // Only the persistent control-mode view worker drifts and needs
            // the periodic reseed; the direct (pipe/capture) path rebuilds a
            // fresh parser per frame and self-heals, so its refresh timestamp
            // never updates and this deadline would otherwise floor the poll.
            if pane_live && app.config.view_auto_refresh && TmuxManager::uses_control_pty_input() {
                deadlines
                    .register_after(last_view_refresh_request, app::VIEW_DRIFT_RESEED_INTERVAL);
            }
            if animating {
                deadlines.register_after(now, ANIMATED_REDRAW_INTERVAL);
            }
            if app.review_question_work.job.is_some() {
                deadlines.register_after(now, ANIMATED_REDRAW_INTERVAL);
            }
            if app.markdown_diagrams_pending() {
                deadlines.register_after(now, Duration::from_millis(50));
            }
            if app.leader_active
                && let Some(activated_at) = app.leader_activated_at
            {
                deadlines.register(
                    activated_at + Duration::from_secs(app.config.leader_timeout_seconds.max(1)),
                );
            }
            // The view-mode resize check is not fd-driven (libc::poll cannot
            // observe SIGWINCH), so keep its worst-case latency at 250ms;
            // outside the libc::poll path crossterm's own poll wakes on
            // resize. Compose mode shares the libc::poll path.
            let cap = if pane_live {
                Duration::from_millis(250)
            } else {
                Duration::from_millis(500)
            };
            deadlines.sleep_duration(now, Duration::from_millis(50), cap)
        };
        let mut handled_user_events = false;

        // In view mode, multiplex stdin and the snapshot-wakeup pipe so we
        // unblock the moment a new frame arrives rather than waiting for the
        // full poll_duration.  Outside view mode (or when no pipe is
        // available) fall back to the standard crossterm path.
        let has_terminal_events = if pane_live && !startup_loading {
            if let Some(wfd) = wakeup_rx_fd {
                // crossterm may already hold buffered events internally, in
                // which case fd 0 shows no data — never sleep in libc::poll
                // while events are pending.
                if event::poll(Duration::ZERO)? {
                    true
                } else {
                    let mut fds = [
                        libc::pollfd {
                            fd: 0,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: wfd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let timeout_ms = poll_duration.as_millis() as libc::c_int;
                    unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
                    if fds[1].revents & libc::POLLIN != 0 {
                        // Drain fully (read end is non-blocking) so bytes
                        // accumulated while not polling can't keep the
                        // pipe permanently readable.
                        let mut buf = [0u8; 1024];
                        while unsafe { libc::read(wfd, buf.as_mut_ptr() as *mut _, buf.len()) } > 0
                        {
                        }
                    }
                    event::poll(Duration::ZERO)?
                }
            } else {
                event::poll(poll_duration)?
            }
        } else {
            event::poll(poll_duration)?
        };

        if has_terminal_events {
            let mut events = vec![event::read()?];

            // Drain all pending events before drawing once — without
            // this, fast typing or key repeat in compose mode pays a
            // full frame draw per keystroke and falls behind. The diff
            // viewers opt in too, so holding j/k scrolls in step with the
            // key rather than replaying a backlog after it is released.
            let coalesce_keys = matches!(
                app.mode,
                app::AppMode::DiffViewer(_) | app::AppMode::DiffReviewPrompt(_)
            );
            if pane_live || startup_loading || coalesce_keys {
                while event::poll(Duration::ZERO)? {
                    events.push(event::read()?);
                }
            }

            for ev in events {
                if startup_loading {
                    match ev {
                        Event::Key(key) => {
                            if key.kind == KeyEventKind::Release {
                                continue;
                            }
                            if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc)
                                || (matches!(key.code, KeyCode::Char('c'))
                                    && key.modifiers.contains(KeyModifiers::CONTROL))
                            {
                                app.should_quit = true;
                                force_redraw = true;
                            }
                        }
                        Event::Resize(_, _) => {
                            last_resize = None;
                            force_redraw = true;
                        }
                        _ => {}
                    }
                    continue;
                }

                handled_user_events = true;
                match ev {
                    Event::Key(key) => {
                        if key.kind == KeyEventKind::Release {
                            continue;
                        }
                        if pane_live {
                            app.note_view_activity();
                        }
                        app.perf.increment_counter("event.key");
                        app.perf.note_input_for_next_draw();
                        let started_at = Instant::now();
                        if let Err(e) = handlers::handle_key(app, key, visible_rows) {
                            app.show_error(e);
                        }
                        app.perf
                            .record_duration("main.handle_key", started_at.elapsed());
                    }
                    Event::Mouse(mouse) => {
                        if pane_live {
                            app.note_view_activity();
                        }
                        app.perf.increment_counter("event.mouse");
                        let started_at = Instant::now();
                        if let Err(e) = handlers::handle_mouse(app, mouse, visible_rows) {
                            app.show_error(e);
                        }
                        app.perf
                            .record_duration("main.handle_mouse", started_at.elapsed());
                    }
                    Event::Paste(text) => {
                        if pane_live {
                            app.note_view_activity();
                        }
                        app.perf.increment_counter("event.paste");
                        app.perf.note_input_for_next_draw();
                        let started_at = Instant::now();
                        if let Err(e) = handlers::handle_paste(app, &text) {
                            app.show_error(e);
                        }
                        app.perf
                            .record_duration("main.handle_paste", started_at.elapsed());
                    }
                    Event::Resize(_, _) => {
                        last_resize = None;
                        force_redraw = true;
                    }
                    _ => {}
                }
            }
        }

        if TERMINATE_REQUESTED.load(std::sync::atomic::Ordering::SeqCst) {
            app.should_quit = true;
        }
        if app.should_quit {
            app.flush_pending_debug_log_entries();
            return Ok(());
        }

        // The reviewer asked for `$EDITOR`. Only the main loop can do this: it
        // owns raw mode and the alternate screen, which have to come down
        // before the editor gets the terminal and go back up afterwards.
        if let Some(request) = app.pending_editor.take() {
            run_pending_editor(terminal, app, request)?;
            force_redraw = true;
        }

        if app.has_pending_view_input()
            && let Err(e) = app.flush_view_input_batch()
        {
            app.show_error(e);
        }

        if pane_live
            && app.config.view_auto_refresh
            && TmuxManager::uses_control_pty_input()
            && !startup_loading
            && !handled_user_events
            && last_view_refresh_request.elapsed() >= app::VIEW_DRIFT_RESEED_INTERVAL
            && app
                .last_view_activity_at
                .is_none_or(|last| last.elapsed() >= VIEW_IDLE_REFRESH_QUIET_PERIOD)
        {
            // The pane can be resized behind our back (another client
            // attaching to the session, a second AMF instance, etc.).
            // last_resize only tracks sizes we set ourselves, so
            // reconcile against the actual pane size here; otherwise
            // every snapshot is parsed at the wrong geometry and the
            // view stays garbled until restart.
            let drift_target = match &app.mode {
                app::AppMode::Viewing(view) => Some((
                    view.session.clone(),
                    view.window.clone(),
                    ui::viewing_main_width(view, size.width),
                )),
                app::AppMode::Compose(state) => Some((
                    state.view.session.clone(),
                    state.view.window.clone(),
                    ui::viewing_main_width(&state.view, size.width),
                )),
                _ => None,
            };
            if let Some((session, window, expected_cols)) = drift_target {
                let expected_rows = size.height.saturating_sub(1);
                if let Ok(actual) = TmuxManager::pane_size(&session, &window)
                    && actual != (expected_cols, expected_rows)
                    && !TmuxManager::has_attached_client(&session)
                {
                    let in_backoff = last_drift_correction
                        .is_some_and(|at| at.elapsed() < DRIFT_CORRECTION_BACKOFF);
                    if in_backoff {
                        app.log_debug(
                            "tmux",
                            format!(
                                "pane size drift for {session}:{window} (actual {}x{}, expected {expected_cols}x{expected_rows}) within correction backoff; leaving it alone",
                                actual.0, actual.1
                            ),
                        );
                    } else {
                        app.log_warn(
                            "tmux",
                            format!(
                                "pane size drift for {session}:{window} (actual {}x{}, expected {expected_cols}x{expected_rows}), resizing",
                                actual.0, actual.1
                            ),
                        );
                        let _ = TmuxManager::resize_pane(
                            &session,
                            &window,
                            expected_cols,
                            expected_rows,
                        );
                        last_drift_correction = Some(Instant::now());
                    }
                }
            }
            app.request_view_snapshot_refresh();
            last_view_refresh_request = Instant::now();
        }

        let defer_background_sync = app.should_defer_view_background_sync();

        // Feature-status reconciliation is event-driven via the tmux
        // observer (%sessions-changed); the interval is only a fallback.
        // Without an observer, keep the legacy 5s cadence.
        let statuses_fallback = if app.tmux_observer.is_some() {
            STATUSES_SYNC_FALLBACK_INTERVAL
        } else {
            Duration::from_secs(5)
        };
        if !handled_user_events
            && !is_viewing
            && !startup_tasks_pending
            && (app.take_sessions_dirty() || last_statuses_sync.elapsed() >= statuses_fallback)
        {
            let started_at = Instant::now();
            app.sync_statuses();
            app.perf
                .record_duration("sync.statuses", started_at.elapsed());
            last_statuses_sync = Instant::now();
            force_redraw = true;
        }

        // Unlike the block above, this runs while viewing/composing too —
        // see `last_active_pr_sync`'s comment. It has its own, much longer
        // cadence: both `gh pr view` and the review-thread query are GraphQL,
        // billed against a small hourly point budget, and they run once per
        // feature (see `ACTIVE_PR_SYNC_INTERVAL`).
        if !handled_user_events
            && !startup_tasks_pending
            && last_active_pr_sync.elapsed() >= ACTIVE_PR_SYNC_INTERVAL
        {
            app.sync_active_prs_background();
            last_active_pr_sync = Instant::now();
        }

        if !handled_user_events
            && last_sync.elapsed() >= Duration::from_secs(5)
            && !defer_background_sync
            && !startup_tasks_pending
        {
            // Kick off a background refresh only when the previous one has
            // finished; results are applied each tick via poll_session_status_bg.
            if app.session_status_bg.is_none() {
                let session_status_started_at = Instant::now();
                app.sync_session_status_background();
                app.perf.record_duration(
                    "sync.session_status_bg_start",
                    session_status_started_at.elapsed(),
                );
            }
            app.refresh_fs_watch_paths();
            let usage_refresh_started_at = Instant::now();
            let usage_stats_hint = app.usage_stats_hint();
            app.usage.refresh(usage_stats_hint);
            app.perf
                .record_duration("usage.refresh", usage_refresh_started_at.elapsed());
            let usage = app.usage.get_data();
            let key = (
                usage.codex.five_hour_usage_pct.map(|v| v.round() as i64),
                usage.codex.weekly_usage_pct.map(|v| v.round() as i64),
                usage.codex.today_tokens,
                usage.codex.today_calls,
            );
            if last_usage_debug != Some(key) {
                app.log_debug(
                    "usage",
                    format!(
                        "codex 5h_pct={:?} 7d_pct={:?} today_tokens={} calls={} 5h_tokens={}",
                        usage.codex.five_hour_usage_pct,
                        usage.codex.weekly_usage_pct,
                        usage.codex.today_tokens,
                        usage.codex.today_calls,
                        usage.codex.five_hour_tokens
                    ),
                );
                last_usage_debug = Some(key);
            }
            let claude_summary = format!(
                "claude 5h_pct={:?} 7d_pct={:?} 5h_reset={:?} 7d_reset={:?} sub={:?} err={:?} today_msgs={} today_tokens={}",
                usage.claude.five_hour_pct,
                usage.claude.seven_day_pct,
                usage.claude.five_hour_resets,
                usage.claude.seven_day_resets,
                usage.claude.subscription_type,
                usage.claude.last_error,
                usage.claude.today_messages,
                usage.claude.today_tokens
            );
            if last_claude_usage_debug.as_ref() != Some(&claude_summary) {
                app.log_debug("usage", claude_summary.clone());
                if let Some(err) = &usage.claude.last_error {
                    app.log_warn("usage", format!("claude usage error: {err}"));
                }
                last_claude_usage_debug = Some(claude_summary);
            }
            last_sync = std::time::Instant::now();
            force_redraw = true;
        }

        let mut ipc_activity = false;
        if app.ipc.is_some() {
            // Drain all buffered socket messages each iteration.
            ipc_activity = app.drain_ipc_messages();
        }

        force_redraw |= app.handle_prompt_file_events();

        // Event-driven scan of fallback notification files: only runs
        // when the watcher saw a change inside a notifications dir
        // (e.g. a diff-review hook fell back to file delivery because
        // IPC was unavailable). No polling happens otherwise.
        if app.take_notifications_dirty() {
            let started_at = Instant::now();
            let notifications_changed = app.scan_notifications_forced();
            app.perf
                .record_duration("scan.notifications", started_at.elapsed());
            force_redraw |= notifications_changed;
        }

        // With the filesystem watcher running, thinking sync is driven
        // by marker-file events and IPC activity; the interval is only
        // a fallback. Without a watcher, keep the legacy 500ms cadence.
        let thinking_fallback = if app.fs_watcher.is_some() {
            THINKING_SYNC_FALLBACK_INTERVAL
        } else {
            Duration::from_millis(500)
        };
        if !handled_user_events
            && (app.take_thinking_dirty()
                || ipc_activity
                || last_thinking_sync.elapsed() >= thinking_fallback)
        {
            let started_at = Instant::now();
            let thinking_changed = app.sync_thinking_status();
            app.perf
                .record_duration("sync.thinking_status", started_at.elapsed());
            last_thinking_sync = std::time::Instant::now();
            force_redraw |= thinking_changed;
        }

        if app.summary_rx.is_some() {
            let summary_poll_started_at = Instant::now();
            if let Err(e) = app.poll_summary_result() {
                app.show_error(e);
            }
            app.perf
                .record_duration("summary.poll_result", summary_poll_started_at.elapsed());
        }

        force_redraw |= app.poll_compose_clipboard_paste();
        force_redraw |= app.poll_compose_submit();

        if app.has_active_sidebar() {
            force_redraw |= app.poll_sidebar_load_results();
        }

        if app.should_flush_pending_debug_log_entries() {
            app.flush_pending_debug_log_entries();
        }

        if last_file_log_flush.elapsed() >= Duration::from_secs(1) {
            debug::flush_log_writer();
            last_file_log_flush = Instant::now();
            if last_log_rotation_check.elapsed() >= Duration::from_secs(3600) {
                debug::rotate_log_if_needed();
                last_log_rotation_check = Instant::now();
            }
            if last_notification_prune.elapsed() >= Duration::from_secs(3600) {
                app.prune_stale_notifications();
                last_notification_prune = Instant::now();
            }
        }
        let startup_grace_active = is_viewing && Instant::now() < startup_grace_until;
        let can_run_startup_task = startup_tasks_pending
            && !handled_user_events
            && !defer_background_sync
            && !startup_grace_active
            && Instant::now() >= startup_task_spacing_until;

        if can_run_startup_task {
            if startup_sync_statuses_pending {
                let started_at = Instant::now();
                app.sync_statuses();
                app.sync_active_prs_background();
                app.perf
                    .record_duration("startup.sync_statuses", started_at.elapsed());
                startup_sync_statuses_pending = false;
                force_redraw = true;
            } else if startup_session_status_pending {
                let started_at = Instant::now();
                app.sync_session_status_background();
                app.perf
                    .record_duration("startup.sync_session_status_bg_start", started_at.elapsed());
                startup_session_status_pending = false;
                // Results applied asynchronously via poll_session_status_bg().
            } else if startup_claude_hooks_pending {
                let started_at = Instant::now();
                let refreshed = app::setup::refresh_claude_hooks_for_store(&app.store);
                app.perf
                    .record_duration("startup.refresh_claude_hooks", started_at.elapsed());
                app.log_info(
                    "setup",
                    format!("Refreshed Claude hooks for {refreshed} feature(s)"),
                );
                startup_claude_hooks_pending = false;
            } else if startup_opencode_plugins_pending {
                let started_at = Instant::now();
                let refreshed = app::setup::refresh_opencode_plugins_for_store(&app.store);
                app.perf
                    .record_duration("startup.refresh_opencode_plugins", started_at.elapsed());
                app.log_info(
                    "setup",
                    format!("Refreshed opencode plugins for {refreshed} feature(s)"),
                );
                startup_opencode_plugins_pending = false;
            } else if startup_usage_pending && app.session_status_bg.is_none() {
                let started_at = Instant::now();
                app.usage.refresh(None);
                app.perf
                    .record_duration("startup.usage_refresh", started_at.elapsed());
                startup_usage_pending = false;
                force_redraw = true;
            } else if startup_sidebar_warm_pending
                && startup_sidebar_can_warm(
                    app.session_status_bg.is_some(),
                    app.usage.stats_refresh_inflight(),
                )
            {
                let started_at = Instant::now();
                app.schedule_sidebar_loads_for_all_features();
                app.perf
                    .record_duration("startup.schedule_sidebar_warm", started_at.elapsed());
                startup_sidebar_warm_pending = false;
            }

            startup_task_spacing_until = if startup_loading {
                Instant::now()
            } else {
                Instant::now() + Duration::from_millis(250)
            };
        }

        let live_view_for_sizing = match &app.mode {
            app::AppMode::Viewing(view) => Some(view.clone()),
            app::AppMode::Compose(state) => Some(state.view.clone()),
            _ => None,
        };
        if let Some(view) = live_view_for_sizing.as_ref() {
            // The view content area is the full terminal minus the
            // 1-row header (see ui/pane.rs); the pane, the vt100
            // parser, and the rendered area must all share these
            // dimensions or captured output reflows incorrectly.
            let content_rows = size.height.saturating_sub(1);
            let content_cols = ui::viewing_main_width(view, size.width);
            let current_resize = (
                content_cols,
                content_rows,
                view.session.clone(),
                view.window.clone(),
            );

            let mut dims_applied = last_resize.as_ref() == Some(&current_resize);
            if !dims_applied {
                // Resize immediately when switching to a different
                // session/window; debounce when only the dimensions
                // changed (mid-drag) so the agent pane gets a single
                // SIGWINCH once the viewport settles.
                let same_target = last_resize.as_ref().is_some_and(|(_, _, session, window)| {
                    session == &view.session && window == &view.window
                });
                if !same_target || viewport_stable_since.elapsed() >= VIEWPORT_RESIZE_DEBOUNCE {
                    let _ = TmuxManager::resize_pane(
                        &view.session,
                        &view.window,
                        content_cols,
                        content_rows,
                    );
                    last_resize = Some(current_resize);
                    app.request_view_snapshot_refresh();
                    force_redraw = true;
                    dims_applied = true;
                }
            }
            // Store the rendering dimensions (content area in pane.rs)
            // for mouse selection alignment — but only once the pane has
            // actually been resized to them, so the snapshot worker is
            // not restarted for every intermediate drag size.
            if dims_applied {
                app.pane_content_cols = content_cols;
                app.pane_content_rows = content_rows;
            }
        }

        // Periodic re-anchor bounce for live Claude panes. Claude Code's
        // incremental renderer drifts its input-box anchor over time and
        // leaves stale cells in the real tmux grid (input text bleeds into
        // the divider above it); AMF can only display that grid
        // faithfully, so the fix is to force a full agent repaint. A
        // SIGWINCH pair (shrink one row, then restore) does it. Two-phase
        // so the main thread never sleeps: shrink now, restore a later
        // iteration once the dwell has elapsed and tmux has delivered the
        // first SIGWINCH. This repairs Claude's actual tmux grid, so it is
        // required for both direct and control-mode transports. See
        // VIEW_REANCHOR_BOUNCE_INTERVAL.
        if let Some((session, window, cols, full_rows, shrunk_at)) =
            pending_reanchor_restore.clone()
        {
            if shrunk_at.elapsed() >= app::VIEW_REANCHOR_BOUNCE_DWELL {
                let _ = TmuxManager::resize_pane(&session, &window, cols, full_rows);
                app.request_view_snapshot_refresh();
                // Reveal the repainted pane only after Claude Code has had
                // time to redraw at full height; until then keep showing
                // the last good frame so the bounce stays invisible.
                app.freeze_view_display(app::VIEW_REANCHOR_REVEAL_DELAY);
                pending_reanchor_restore = None;
                last_reanchor_bounce = Instant::now();
            }
        } else if pane_live
            && app.config.view_auto_refresh
            && !app.has_pending_view_input()
            && viewport_stable_since.elapsed() >= VIEWPORT_RESIZE_DEBOUNCE
            && last_reanchor_bounce.elapsed() >= app::VIEW_REANCHOR_BOUNCE_INTERVAL
            && let Some((session, window, cols, full_rows)) = app.reanchor_bounce_target()
        {
            let _ = TmuxManager::resize_pane(
                &session,
                &window,
                cols,
                full_rows.saturating_sub(1).max(1),
            );
            // Freeze the display through the shrink and until the restore
            // phase re-freezes for the precise reveal. Generous bound so a
            // delayed restore still can't strand the freeze.
            app.freeze_view_display(
                app::VIEW_REANCHOR_BOUNCE_DWELL
                    + app::VIEW_REANCHOR_REVEAL_DELAY
                    + Duration::from_millis(250),
            );
            pending_reanchor_restore = Some((session, window, cols, full_rows, Instant::now()));
        }

        app.ensure_view_snapshot_worker();
        let (pane_refreshed, cursor_refreshed) = app.drain_view_snapshots();

        let current_redraw_signature = app.redraw_signature();
        let state_changed = current_redraw_signature != loop_state_signature;
        last_redraw_signature = current_redraw_signature;
        let needs_redraw = force_redraw
            || handled_user_events && !is_viewing
            || pane_refreshed
            || cursor_refreshed
            || state_changed
            || animating && !handled_user_events;

        if needs_redraw {
            let draw_started_at = Instant::now();
            if startup_loading {
                let message = startup_loading_message(
                    startup_sync_statuses_pending,
                    startup_session_status_pending,
                    startup_usage_pending,
                    startup_claude_hooks_pending,
                    startup_opencode_plugins_pending,
                    startup_sidebar_warm_pending,
                    app.session_status_bg.is_some(),
                );
                let hint = startup_loading_hint(startup_loading_started_at.elapsed());
                terminal.draw(|frame| draw_loading(frame, message, hint))?;
            } else {
                terminal.draw(|frame| ui::draw(frame, app))?;
            }
            app.perf
                .record_duration("ui.draw", draw_started_at.elapsed());
            app.perf.note_draw_completed();
            force_redraw = false;

            if !startup_loading && app.diff_viewer_loading() {
                let started_at = Instant::now();
                app.complete_diff_viewer_loading();
                app.perf
                    .record_duration("diff_viewer.load_snapshot", started_at.elapsed());
                force_redraw = true;
            }

            if !startup_loading && app.markdown_loading() {
                let started_at = Instant::now();
                app.complete_markdown_loading();
                app.perf
                    .record_duration("markdown.load", started_at.elapsed());
                force_redraw = true;
            }
        }

        // Always drain (keeps interval sample buffers bounded), but only
        // persist the summaries when profiling is explicitly enabled.
        let summary_lines = app.perf.take_due_summary_lines();
        if perf::perf_logging_enabled() {
            for line in summary_lines {
                app.log_debug("perf", line);
            }
        }

        if app.should_quit {
            app.flush_pending_debug_log_entries();
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Cli, Commands, DecisionCommands, ReviewCommands, cleanup_hooks_at, startup_loading_pending,
        startup_sidebar_can_warm,
    };
    use clap::Parser;
    use std::collections::BTreeSet;
    use std::fs;
    use tempfile::TempDir;

    fn schema_keys(help: &str) -> BTreeSet<String> {
        help.lines()
            .filter_map(|l| l.strip_prefix("    \""))
            .filter_map(|l| l.split_once("\":").map(|(k, _)| k.to_string()))
            .collect()
    }

    fn json_keys(value: &serde_json::Value) -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    }

    /// The help text is hand-written, so pin its field list to the request
    /// struct (via its serialized `Default`) and to the shipped template.
    #[test]
    fn automation_help_schemas_match_request_structs_and_templates() {
        use crate::automation::{
            CreateBatchFeaturesRequest, CreateFeatureRequest, CreateProjectRequest,
        };
        let cases = [
            (
                "create-session",
                super::CREATE_SESSION_SCHEMA,
                serde_json::to_value(crate::automation::CreateSessionRequest::default()).unwrap(),
                include_str!("../docs/automation/create-session.template.json"),
            ),
            (
                "create-project",
                super::CREATE_PROJECT_SCHEMA,
                serde_json::to_value(CreateProjectRequest::default()).unwrap(),
                include_str!("../docs/automation/create-project.template.json"),
            ),
            (
                "create-feature",
                super::CREATE_FEATURE_SCHEMA,
                serde_json::to_value(CreateFeatureRequest::default()).unwrap(),
                include_str!("../docs/automation/create-feature.template.json"),
            ),
            (
                "create-batch-features",
                super::CREATE_BATCH_FEATURES_SCHEMA,
                serde_json::to_value(CreateBatchFeaturesRequest::default()).unwrap(),
                include_str!("../docs/automation/create-batch-features.template.json"),
            ),
        ];
        for (name, help, default, template) in cases {
            let documented = schema_keys(help);
            assert_eq!(documented, json_keys(&default), "{name}: help vs struct");
            let template: serde_json::Value = serde_json::from_str(template).unwrap();
            assert_eq!(documented, json_keys(&template), "{name}: help vs template");
        }
    }

    fn write_settings(dir: &TempDir, json: &str) -> std::path::PathBuf {
        let path = dir.path().join("settings.json");
        fs::write(&path, json).unwrap();
        path
    }

    fn read_settings(path: &std::path::Path) -> serde_json::Value {
        let s = fs::read_to_string(path).unwrap();
        serde_json::from_str(&s).unwrap()
    }

    #[test]
    fn reply_draft_fallback_requires_existing_store_and_current_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amf.db");
        assert!(super::capture_reply_draft_in_store(&path, 7, 101, "request", "Fixed").is_err());
        assert!(!path.exists());
        let db = crate::db::AmfDb::open(&path).unwrap();
        db.begin_pr_comment_reply_draft(7, 101, "current", "head", None)
            .unwrap();
        assert!(super::capture_reply_draft_in_store(&path, 7, 101, "old", "Wrong").is_err());
        super::capture_reply_draft_in_store(
            &path,
            7,
            101,
            "current",
            "Fixed through standalone GUI",
        )
        .unwrap();
        assert_eq!(
            db.load_pr_comment_reply_draft(7, 101).unwrap().as_deref(),
            Some("Fixed through standalone GUI")
        );
    }

    #[test]
    fn decision_add_cli_parses_repeatable_rejected_and_kind() {
        let cli = Cli::try_parse_from([
            "amf",
            "decision",
            "add",
            "--kind",
            "tradeoff",
            "--title",
            "Outbox",
            "--why",
            "No DB writes",
            "--rejected",
            "a: x",
            "--rejected",
            "b: y",
            "--ask",
            "fresh enough?",
        ])
        .unwrap();
        let Some(Commands::Decision {
            command:
                DecisionCommands::Add {
                    kind,
                    rejected,
                    ask,
                    supersedes,
                    ..
                },
        }) = cli.command
        else {
            panic!("expected decision add");
        };
        assert_eq!(kind, crate::design_review::record::DecisionKind::Tradeoff);
        assert_eq!(rejected, ["a: x", "b: y"]);
        assert_eq!(ask.as_deref(), Some("fresh enough?"));
        assert_eq!(supersedes, None);
        assert!(
            Cli::try_parse_from([
                "amf", "decision", "add", "--kind", "bogus", "--title", "t", "--why", "w"
            ])
            .is_err()
        );
    }

    #[test]
    fn review_reply_cli_takes_exactly_one_reply_kind() {
        let cli = Cli::try_parse_from(["amf", "review", "reply", "C1", "--done", "added"]).unwrap();
        let Some(Commands::Review {
            command:
                ReviewCommands::Reply {
                    label,
                    done,
                    pushback,
                    answer,
                },
        }) = cli.command
        else {
            panic!("expected review reply");
        };
        assert_eq!(label, "C1");
        assert_eq!(done.as_deref(), Some("added"));
        assert_eq!((pushback, answer), (None, None));
        assert!(Cli::try_parse_from(["amf", "review", "reply", "Q1", "--answer", "a"]).is_ok());
        assert!(Cli::try_parse_from(["amf", "review", "reply", "C1"]).is_err());
        assert!(
            Cli::try_parse_from([
                "amf",
                "review",
                "reply",
                "C1",
                "--done",
                "a",
                "--pushback",
                "b"
            ])
            .is_err()
        );
    }

    #[test]
    fn reply_draft_cli_parses_the_prompt_handoff_arguments() {
        let cli = Cli::try_parse_from([
            "amf",
            "reply-draft",
            "--pr-number",
            "42",
            "--comment-id",
            "9001",
            "--request-id",
            "request-123",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::ReplyDraft {
                pr_number: 42,
                comment_id: 9001,
                request_id,
            }) if request_id == "request-123"
        ));
    }

    #[test]
    fn background_startup_work_does_not_hold_loading_screen() {
        assert!(!startup_loading_pending(false, false, false, false));
        assert!(startup_loading_pending(true, false, false, false));
        assert!(startup_loading_pending(false, true, false, false));
        assert!(startup_loading_pending(false, false, true, false));
        assert!(startup_loading_pending(false, false, false, true));
    }

    #[test]
    fn sidebar_warm_waits_for_transcript_jobs() {
        assert!(!startup_sidebar_can_warm(true, false));
        assert!(!startup_sidebar_can_warm(false, true));
        assert!(!startup_sidebar_can_warm(true, true));
        assert!(startup_sidebar_can_warm(false, false));
    }

    #[test]
    fn removes_static_amf_thinking_commands() {
        let dir = TempDir::new().unwrap();
        let path = write_settings(
            &dir,
            r#"{
            "hooks": {
                "PreToolUse": [{"matcher":"","hooks":[
                    {"type":"command","command":"[ -n \"$AMF_SESSION\" ] && mkdir -p /tmp/amf-thinking && touch \"/tmp/amf-thinking/$AMF_SESSION\" || true"}
                ]}],
                "Stop": [{"matcher":"","hooks":[
                    {"type":"command","command":"[ -n \"$AMF_SESSION\" ] && rm -f \"/tmp/amf-thinking/$AMF_SESSION\" || true"}
                ]}]
            }
        }"#,
        );

        cleanup_hooks_at(&path, &[]);

        let s = read_settings(&path);
        assert!(
            s["hooks"].get("PreToolUse").is_none(),
            "PreToolUse should be gone"
        );
        assert!(s["hooks"].get("Stop").is_none(), "Stop should be gone");
    }

    #[test]
    fn removes_extra_cmd_path() {
        let dir = TempDir::new().unwrap();
        let path = write_settings(
            &dir,
            r#"{
            "hooks": {
                "Stop": [{"matcher":"","hooks":[
                    {"type":"command","command":"/home/user/.config/amf/notify.sh"}
                ]}]
            }
        }"#,
        );

        cleanup_hooks_at(&path, &["/home/user/.config/amf/notify.sh"]);

        let s = read_settings(&path);
        assert!(
            s["hooks"].get("Stop").is_none(),
            "Stop entry for notify.sh should be removed"
        );
    }

    #[test]
    fn removes_unquoted_macos_amf_hook() {
        let dir = TempDir::new().unwrap();
        let path = write_settings(
            &dir,
            r#"{
            "hooks": {
                "PostToolUse": [{"matcher":"","hooks":[
                    {"type":"command","command":"/Users/me/Library/Application Support/amf/tool-stop.sh"}
                ]}]
            }
        }"#,
        );

        cleanup_hooks_at(&path, &[]);

        let s = read_settings(&path);
        assert!(
            s["hooks"].get("PostToolUse").is_none(),
            "stale global macOS PostToolUse hook should be removed"
        );
    }

    #[test]
    fn preserves_non_amf_hooks() {
        let dir = TempDir::new().unwrap();
        let path = write_settings(
            &dir,
            r#"{
            "hooks": {
                "Stop": [
                    {"matcher":"","hooks":[{"type":"command","command":"/my/custom/hook.sh"}]},
                    {"matcher":"","hooks":[{"type":"command","command":"[ -n \"$AMF_SESSION\" ] && rm -f \"/tmp/amf-thinking/$AMF_SESSION\" || true"}]}
                ]
            }
        }"#,
        );

        cleanup_hooks_at(&path, &[]);

        let s = read_settings(&path);
        let stop = s["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1, "only the AMF entry should be removed");
        assert_eq!(
            stop[0]["hooks"][0]["command"].as_str().unwrap(),
            "/my/custom/hook.sh"
        );
    }

    #[test]
    fn idempotent_when_nothing_to_remove() {
        let dir = TempDir::new().unwrap();
        let json = r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"/my/hook.sh"}]}]}}"#;
        let path = write_settings(&dir, json);

        cleanup_hooks_at(&path, &[]);
        let after = fs::read_to_string(&path).unwrap();

        // File should be unchanged (function returns early without writing).
        let v1: serde_json::Value = serde_json::from_str(json).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&after).unwrap();
        assert_eq!(v1, v2);
    }

    #[test]
    fn no_op_when_file_missing() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nonexistent.json");
        // Should not panic.
        cleanup_hooks_at(&path, &[]);
    }

    #[test]
    fn removes_debug_hook() {
        let dir = TempDir::new().unwrap();
        let path = write_settings(
            &dir,
            r#"{
            "hooks": {
                "Stop": [{"matcher":"","hooks":[
                    {"type":"command","command":"/tmp/debug-hook.sh"}
                ]}]
            }
        }"#,
        );

        cleanup_hooks_at(&path, &[]);

        let s = read_settings(&path);
        assert!(
            s["hooks"].get("Stop").is_none(),
            "debug-hook.sh entry should be removed"
        );
    }
}
