use anyhow::Result;

use super::setup::{ensure_feature_review_instructions, ensure_notification_hooks};
use super::util::slugify;
use super::*;
use crate::project::LaunchOpts;
use crate::tmux::TmuxManager;

/// How long to wait for a launched VS Code window to appear as a local
/// process, and how often to look. Generous because a cold VS Code start is
/// several seconds; the wait happens on a background thread, so it costs the
/// UI nothing.
pub(crate) const VSCODE_OWNER_RESOLVE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);
const VSCODE_OWNER_RESOLVE_POLL: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(test)]
thread_local! {
    /// A stand-in `code` executable for this test thread. Unset, tests get a
    /// name that can never resolve, so no test can reach a real VS Code.
    pub(crate) static TEST_VSCODE_CLI: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// The VS Code CLI AMF launches: `code` on `PATH`.
pub(crate) fn vscode_cli() -> std::ffi::OsString {
    #[cfg(test)]
    {
        TEST_VSCODE_CLI
            .with(|cli| cli.borrow().clone())
            .map(std::ffi::OsString::from)
            .unwrap_or_else(|| "amf-test-no-vscode-cli".into())
    }
    #[cfg(not(test))]
    {
        "code".into()
    }
}

/// Whether the VS Code CLI can be run at all: the TUI's startup check.
pub(crate) fn vscode_cli_available() -> bool {
    std::process::Command::new(vscode_cli())
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// A VS Code window AMF just asked for.
#[derive(Debug, Clone)]
pub(crate) struct VscodeLaunch {
    pub workdir: std::path::PathBuf,
    /// The `launched_editors` row tracking it, when a database is attached.
    pub record_id: Option<String>,
}

pub(crate) fn session_kind_for_agent(agent: &AgentKind) -> SessionKind {
    match agent {
        AgentKind::Claude => SessionKind::Claude,
        AgentKind::Opencode => SessionKind::Opencode,
        AgentKind::Codex => SessionKind::Codex,
        AgentKind::Pi => SessionKind::Pi,
        AgentKind::Antigravity => SessionKind::Antigravity,
    }
}

fn label_for_agent(agent: &AgentKind) -> String {
    match agent {
        AgentKind::Claude => "Claude".to_string(),
        AgentKind::Opencode => "Opencode".to_string(),
        AgentKind::Codex => "Codex".to_string(),
        AgentKind::Pi => "Pi".to_string(),
        AgentKind::Antigravity => "Antigravity".to_string(),
    }
}

fn kind_label(kind: &SessionKind) -> &'static str {
    match kind {
        SessionKind::Claude => "Claude",
        SessionKind::Opencode => "Opencode",
        SessionKind::Codex => "Codex",
        SessionKind::Pi => "Pi",
        SessionKind::Antigravity => "Antigravity",
        SessionKind::Terminal => "terminal",
        SessionKind::Nvim => "Neovim",
        SessionKind::Vscode => "VSCode",
        SessionKind::Custom => "custom",
        SessionKind::Todos => "TODOs",
    }
}

/// What [`App::stop_session_at`] did, each carrying the session's label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionStop {
    /// The window was killed and the stop recorded.
    Stopped(String),
    /// The feature is stopped; the stop was recorded for its next start.
    Recorded(String),
    /// Already stopped individually; nothing changed.
    AlreadyStopped(String),
    /// The feature is stopped and this is the only session its start would
    /// bring up; refused, since a start would clear the flag again.
    OnlyRunnable(String),
    /// The feature's last running session: stopping it means stopping the
    /// feature, which the caller does its own way. Nothing changed yet.
    StopsFeature,
    /// No such session, or one with no window to stop (a TODOs overlay).
    NotStoppable,
}

impl SessionStop {
    /// The user-facing sentence for an outcome that is final on its own.
    pub(crate) fn message(&self) -> Option<String> {
        match self {
            Self::Stopped(label) => Some(format!("Stopped '{label}'")),
            Self::Recorded(label) => Some(format!(
                "'{label}' will stay stopped when the feature starts"
            )),
            Self::AlreadyStopped(label) => Some(format!("'{label}' is already stopped")),
            Self::OnlyRunnable(label) => Some(format!(
                "'{label}' is the feature's only session that would start; the feature is already stopped"
            )),
            Self::StopsFeature | Self::NotStoppable => None,
        }
    }
}

pub(crate) fn agent_for_session_kind(kind: &SessionKind) -> Option<AgentKind> {
    match kind {
        SessionKind::Claude => Some(AgentKind::Claude),
        SessionKind::Opencode => Some(AgentKind::Opencode),
        SessionKind::Codex => Some(AgentKind::Codex),
        SessionKind::Pi => Some(AgentKind::Pi),
        SessionKind::Antigravity => Some(AgentKind::Antigravity),
        _ => None,
    }
}

/// The harness whose saved-transcript picker (`S`) covers `kind`, if any.
/// Pi has no resume support, so it has no picker.
fn harness_session_picker_kind(kind: &SessionKind) -> Option<AgentKind> {
    match kind {
        SessionKind::Claude => Some(AgentKind::Claude),
        SessionKind::Codex => Some(AgentKind::Codex),
        SessionKind::Opencode => Some(AgentKind::Opencode),
        _ => None,
    }
}

pub(crate) fn persisted_resume_id(session: &FeatureSession) -> Option<String> {
    let id = match session.kind {
        SessionKind::Claude => session.claude_session_id.clone().or_else(|| {
            session
                .token_usage_source
                .as_ref()
                .filter(|source| {
                    source.provider == crate::token_tracking::TokenUsageProvider::Claude
                })
                .map(|source| source.id.clone())
        }),
        SessionKind::Opencode => session
            .token_usage_source
            .as_ref()
            .filter(|source| source.provider == crate::token_tracking::TokenUsageProvider::Opencode)
            .map(|source| source.id.clone()),
        SessionKind::Codex => session
            .token_usage_source
            .as_ref()
            .filter(|source| source.provider == crate::token_tracking::TokenUsageProvider::Codex)
            .map(|source| source.id.clone()),
        SessionKind::Antigravity => session
            .token_usage_source
            .as_ref()
            .filter(|source| {
                source.provider == crate::token_tracking::TokenUsageProvider::Antigravity
            })
            .map(|source| source.id.clone()),
        _ => None,
    };
    id.filter(|id| !id.trim().is_empty())
}

/// The same saved transcripts used by the TUI's `S` pickers, exposed in a
/// presentation-neutral shape for the GUI recovery dialog.
pub(crate) fn saved_sessions_for_kind(
    kind: &SessionKind,
    workdir: &std::path::Path,
) -> Result<Vec<(String, String, i64)>> {
    match kind {
        SessionKind::Claude => Ok(super::claude_sessions::fetch_claude_sessions(workdir)?
            .into_iter()
            .map(|session| (session.id, session.title, session.updated))
            .collect()),
        SessionKind::Codex => Ok(super::codex_sessions::fetch_codex_sessions(workdir)?
            .into_iter()
            .map(|session| (session.id, session.title, session.updated))
            .collect()),
        SessionKind::Opencode => Ok(super::opencode::fetch_opencode_sessions(workdir)?
            .into_iter()
            .map(|session| (session.id, session.title, session.updated))
            .collect()),
        _ => Ok(Vec::new()),
    }
}

impl App {
    /// Size a new window before launching its program or exposing it in a view.
    ///
    /// Only `create_window` failing is an error. Sizing is cosmetic: when it
    /// fails the failure is logged and the window is kept, because attaching
    /// to it sizes it anyway (the same fallback used when the viewport is
    /// unknown), and dropping the user's new session over it would be worse.
    fn create_session_window_for_viewport(
        tmux: &dyn crate::traits::TmuxOps,
        viewport: Option<(u16, u16)>,
        tmux_session: &str,
        window: &str,
        workdir: &Path,
    ) -> Result<()> {
        tmux.create_window(tmux_session, window, workdir)?;
        if let Err(error) = App::resize_session_windows_for_viewport(
            tmux,
            viewport,
            tmux_session,
            &[window.to_string()],
        ) {
            crate::debug::log_to_file(
                crate::debug::LogLevel::Info,
                "session_window",
                &format!("Could not size new window '{window}' in {tmux_session}: {error}"),
            );
        }
        Ok(())
    }

    /// Intercept opening a persisted agent pane whose tmux session has
    /// disappeared *and* that AMF can offer a real choice about. Returns `true`
    /// when the stopped-session dialog was opened, allowing callers to preserve
    /// their normal running-session behavior.
    ///
    /// Deliberately narrow: the dialog only earns its keypress when the pane
    /// vanished behind the user's back (a crash, a reboot, an external
    /// `tmux kill-server`) *and* AMF holds a saved harness ID, so "resume" and
    /// "clear" actually differ. Everything else — a feature stopped from the
    /// dashboard with `x`, a feature created but never started, a harness with
    /// no resume support such as Pi — falls through to the ordinary start path
    /// it has always used.
    pub fn open_stopped_session_dialog(&mut self) -> Result<bool> {
        let (pi, fi, si) = match self.selection {
            Selection::Session(pi, fi, si) => (pi, fi, si),
            _ => return Ok(false),
        };

        let Some((project_id, feature_id, session_id, tmux_session, kind, has_resume_id)) =
            self.store.projects.get(pi).and_then(|project| {
                project.features.get(fi).and_then(|feature| {
                    feature.sessions.get(si).map(|session| {
                        (
                            project.id.clone(),
                            feature.id.clone(),
                            session.id.clone(),
                            feature.tmux_session.clone(),
                            session.kind.clone(),
                            persisted_resume_id(session).is_some(),
                        )
                    })
                })
            })
        else {
            return Ok(false);
        };

        // Without a saved harness ID both branches start the same clear
        // session, so there is nothing to ask.
        if !kind.is_agent_harness() || !has_resume_id {
            return Ok(false);
        }

        // The user stopped this feature from the dashboard in this run, so its
        // missing tmux session is expected: restart and resume in one keypress
        // the way `x` then `Enter` always has.
        if self.user_stopped_features.contains(&feature_id) {
            return Ok(false);
        }

        if self.tmux.session_exists(&tmux_session) {
            return Ok(false);
        }

        if self.block_if_feature_pending_worktree_script(pi, fi) {
            return Ok(true);
        }

        let mut choices = vec![StoppedSessionChoice::Resume, StoppedSessionChoice::Clear];
        if harness_session_picker_kind(&kind).is_some() {
            choices.push(StoppedSessionChoice::PickSession);
        }
        choices.push(StoppedSessionChoice::Cancel);

        self.mode = AppMode::StoppedSessionDialog(StoppedSessionDialogState {
            project_id,
            feature_id,
            session_id,
            selected: 0,
            choices,
            harness_label: kind_label(&kind).to_string(),
        });
        self.message = None;
        Ok(true)
    }

    pub fn confirm_stopped_session_choice(&mut self, choice: StoppedSessionChoice) {
        if choice == StoppedSessionChoice::Cancel {
            self.mode = AppMode::Normal;
            return;
        }

        let state = match &self.mode {
            AppMode::StoppedSessionDialog(state) => state.clone(),
            _ => return,
        };

        let resolved = self
            .store
            .projects
            .iter()
            .position(|project| project.id == state.project_id)
            .and_then(|pi| {
                self.store.projects[pi]
                    .features
                    .iter()
                    .position(|feature| feature.id == state.feature_id)
                    .map(|fi| (pi, fi))
            })
            .and_then(|(pi, fi)| {
                self.store.projects[pi].features[fi]
                    .sessions
                    .iter()
                    .position(|session| session.id == state.session_id)
                    .map(|si| (pi, fi, si))
            });

        let Some((pi, fi, si)) = resolved else {
            self.show_error(anyhow::anyhow!(
                "The selected session no longer exists; recovery was cancelled"
            ));
            return;
        };

        let (tmux_session, kind, agent, resume_id) = {
            let feature = &self.store.projects[pi].features[fi];
            let session = &feature.sessions[si];
            let Some(agent) = agent_for_session_kind(&session.kind) else {
                self.show_error(anyhow::anyhow!(
                    "The selected session is not an agent session"
                ));
                return;
            };
            (
                feature.tmux_session.clone(),
                session.kind.clone(),
                agent,
                persisted_resume_id(session),
            )
        };

        self.selection = Selection::Session(pi, fi, si);

        // Hand off to the harness's own transcript picker, which lists every
        // saved session on disk (not just the one AMF recorded) and knows how
        // to start a stopped feature against the chosen one.
        if choice == StoppedSessionChoice::PickSession {
            self.mode = AppMode::Normal;
            self.open_harness_session_picker(&kind);
            return;
        }

        let resume_id = match choice {
            StoppedSessionChoice::Resume => {
                let Some(resume_id) = resume_id else {
                    self.show_error(anyhow::anyhow!(
                        "No saved {} session identifier is available to resume",
                        agent.display_name()
                    ));
                    return;
                };
                Some(resume_id)
            }
            StoppedSessionChoice::Clear => None,
            StoppedSessionChoice::PickSession | StoppedSessionChoice::Cancel => unreachable!(),
        };

        // A sync tick or another AMF process may have recreated the tmux
        // session while the dialog was open. In that case, open it without
        // launching a duplicate harness.
        if self.tmux.session_exists(&tmux_session) {
            self.mode = AppMode::Normal;
            if let Err(error) = self.enter_view_without_auto_compose() {
                self.show_error(error);
            }
            return;
        }

        if let Err(error) = self.tmux.check_harness_available(&agent) {
            self.show_error(error);
            return;
        }

        let mut created_session = false;
        if let Err(error) = self.ensure_feature_running_for_recovery(
            pi,
            fi,
            crate::app::feature_ops::RecoveryLaunch {
                session_id: state.session_id.clone(),
                resume_id,
                only_this_agent: false,
            },
            &mut created_session,
            // Mid-recovery: the picked session id lives in a mode the dialog
            // would replace, so warn rather than park and lose it.
            StartIntent::Warn("the recovered agent session"),
        ) {
            // This tmux session was created solely for this recovery attempt.
            // Remove a partially launched session so the same dialog can be
            // reached and retried from a clean stopped state.
            if created_session {
                let _ = self.tmux.kill_session(&tmux_session);
            }
            if let Some(feature) = self
                .store
                .projects
                .get_mut(pi)
                .and_then(|project| project.features.get_mut(fi))
            {
                feature.status = ProjectStatus::Stopped;
            }
            self.show_error(anyhow::anyhow!(
                "Failed to start the {} session: {error:#}",
                agent.display_name()
            ));
            return;
        }

        if choice == StoppedSessionChoice::Clear
            && let Some(session) = self
                .store
                .projects
                .get_mut(pi)
                .and_then(|project| project.features.get_mut(fi))
                .and_then(|feature| feature.sessions.get_mut(si))
        {
            session.claude_session_id = None;
            session.clear_token_usage_source();
        }

        self.mode = AppMode::Normal;
        if let Err(error) = self.enter_view_without_auto_compose() {
            self.show_error(error);
            return;
        }
        if let AppMode::Viewing(view) = &mut self.mode {
            view.show_startup_mask();
        }
        self.message = Some(match choice {
            StoppedSessionChoice::Resume => format!("Resumed {} session", kind_label(&kind)),
            StoppedSessionChoice::Clear => {
                format!("Started clear {} session", kind_label(&kind))
            }
            StoppedSessionChoice::PickSession | StoppedSessionChoice::Cancel => unreachable!(),
        });
    }

    /// Open the saved-transcript picker for `kind` — the same picker `S`
    /// reaches from the dashboard.
    fn open_harness_session_picker(&mut self, kind: &SessionKind) {
        match harness_session_picker_kind(kind) {
            Some(AgentKind::Claude) => self.pick_claude_session(),
            Some(AgentKind::Codex) => self.pick_codex_session(),
            Some(AgentKind::Opencode) => self.pick_opencode_session(),
            _ => {}
        }
    }

    /// Bring `(pi, fi)` up so a new session can be added to it.
    ///
    /// `intent` covers the *feature's own* saved agents, which come up with
    /// the tmux session: adding even a terminal to a stopped feature can start
    /// several harnesses. Callers that already gated the whole operation pass
    /// [`StartIntent::Approved`].
    pub(crate) fn ensure_feature_running_for_new_session(
        &mut self,
        pi: usize,
        fi: usize,
        intent: StartIntent,
    ) -> Result<bool> {
        if self.block_if_feature_pending_worktree_script(pi, fi) {
            anyhow::bail!("feature cannot start while its worktree script is still running");
        }

        self.disambiguate_feature_tmux_session(pi, fi)?;

        let feature_id = self.store.projects[pi].features[fi].id.clone();
        let tmux_session = self
            .store
            .projects
            .get(pi)
            .and_then(|project| project.features.get(fi))
            .map(|feature| feature.tmux_session.clone())
            .ok_or_else(|| anyhow::anyhow!("feature not found"))?;

        let mut created_session = false;
        let result = (|| -> Result<()> {
            if !self.tmux.session_exists(&tmux_session)
                && self.ensure_feature_running_tracking_creation(
                    pi,
                    fi,
                    &mut created_session,
                    intent,
                )? == Started::Parked
            {
                // Callers here are pre-approved or warn-only; none can hand
                // back a parked start after the session picker closes.
                anyhow::bail!("this start cannot wait on a confirmation dialog");
            }

            if !self.tmux.session_exists(&tmux_session) {
                anyhow::bail!("failed to start feature session");
            }

            if let Some(feature) = self
                .store
                .projects
                .get_mut(pi)
                .and_then(|project| project.features.get_mut(fi))
            {
                feature.status = ProjectStatus::Idle;
                feature.touch();
            }
            self.save()
        })();
        if result.is_err() && created_session {
            // The launch belongs to this call. A failed save (including a
            // conflict that reloaded the store) must not leave it running.
            let _ = self.tmux.kill_session(&tmux_session);
            if let Some((pi, fi)) = self.store.locate_feature_by_id(None, &feature_id)
                && self.store.projects[pi].features[fi].tmux_session == tmux_session
            {
                self.store.projects[pi].features[fi].status = ProjectStatus::Stopped;
            }
        }
        result?;
        Ok(created_session)
    }

    /// Open the custom session picker for the currently
    pub fn open_session_picker(&mut self) -> Result<()> {
        use crate::app::BuiltinSessionOption;
        use crate::app::SessionPickerState;

        let (pi, fi) = match &self.selection {
            Selection::Feature(pi, fi) | Selection::Session(pi, fi, _) => (*pi, *fi),
            _ => {
                self.message = Some("Select a feature first".into());
                return Ok(());
            }
        };

        if self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .is_none()
        {
            return Ok(());
        }

        if self.block_if_feature_pending_worktree_script(pi, fi) {
            return Ok(());
        }

        self.reload_extension_config();

        let session_names: Vec<(usize, String)> = self
            .active_extension
            .custom_sessions
            .iter()
            .enumerate()
            .map(|(i, cs)| (i, cs.name.clone()))
            .collect();
        let sessions_count = session_names.len();

        self.log_debug(
            "session_picker",
            format!("Active custom sessions count: {}", sessions_count),
        );
        for (i, name) in session_names {
            self.log_debug("session_picker", format!("  [{}] {}", i, name));
        }

        let project = self.store.projects[pi].clone();

        let vscode_available = self.vscode_available;

        let allowed_agents = self.allowed_agents_for_repo(&project.repo);
        let mut builtin_sessions: Vec<BuiltinSessionOption> = allowed_agents
            .iter()
            .map(|agent| BuiltinSessionOption {
                kind: session_kind_for_agent(agent),
                label: label_for_agent(agent),
                disabled: None,
            })
            .collect();

        builtin_sessions.extend(vec![
            BuiltinSessionOption {
                kind: SessionKind::Terminal,
                label: "Terminal".to_string(),
                disabled: None,
            },
            BuiltinSessionOption {
                kind: SessionKind::Nvim,
                label: "Neovim".to_string(),
                disabled: None,
            },
            BuiltinSessionOption {
                kind: SessionKind::Vscode,
                label: "VSCode".to_string(),
                disabled: if vscode_available {
                    None
                } else {
                    Some("code not found in PATH".to_string())
                },
            },
        ]);

        // One TODOs session per feature; only offer it when this feature has
        // none. Its editor opens on the feature's own worktree list, with the
        // project and global lists reachable as side panes.
        if !project
            .features
            .get(fi)
            .is_some_and(|feature| feature.has_todos_session())
        {
            builtin_sessions.push(BuiltinSessionOption {
                kind: SessionKind::Todos,
                label: "TODOs".to_string(),
                disabled: None,
            });
        }

        let custom_sessions = self.active_extension.custom_sessions.clone();

        let total_sessions = builtin_sessions.len() + custom_sessions.len();
        if total_sessions == 0 {
            self.message = Some("No sessions available".into());
            return Ok(());
        }

        let from_view = if let AppMode::Viewing(ref view) = self.mode {
            Some((*view).clone())
        } else {
            None
        };

        let selected = builtin_sessions
            .iter()
            .position(|session| session.kind == session_kind_for_agent(&project.preferred_agent))
            .unwrap_or(0);

        self.mode = AppMode::SessionPicker(SessionPickerState {
            builtin_sessions,
            custom_sessions,
            selected,
            pi,
            fi,
            from_view,
        });
        Ok(())
    }

    pub fn open_session_picker_from_switcher(&mut self) -> Result<()> {
        use crate::app::{BuiltinSessionOption, SessionPickerState};

        let (project_name, feature_name) = match &self.mode {
            AppMode::SessionSwitcher(state) => {
                (state.project_name.clone(), state.feature_name.clone())
            }
            _ => return Ok(()),
        };

        let pi = self
            .store
            .projects
            .iter()
            .position(|p| p.name == project_name);
        let pi = match pi {
            Some(pi) => pi,
            None => return Ok(()),
        };

        let fi = self.store.projects[pi]
            .features
            .iter()
            .position(|f| f.name == feature_name);
        let fi = match fi {
            Some(fi) => fi,
            None => return Ok(()),
        };

        self.reload_extension_config();

        let project = self.store.projects[pi].clone();

        let vscode_available = self.vscode_available;

        let allowed_agents = self.allowed_agents_for_repo(&project.repo);
        let mut builtin_sessions: Vec<BuiltinSessionOption> = allowed_agents
            .iter()
            .map(|agent| BuiltinSessionOption {
                kind: session_kind_for_agent(agent),
                label: label_for_agent(agent),
                disabled: None,
            })
            .collect();

        builtin_sessions.extend(vec![
            BuiltinSessionOption {
                kind: SessionKind::Terminal,
                label: "Terminal".to_string(),
                disabled: None,
            },
            BuiltinSessionOption {
                kind: SessionKind::Nvim,
                label: "Neovim".to_string(),
                disabled: None,
            },
            BuiltinSessionOption {
                kind: SessionKind::Vscode,
                label: "VSCode".to_string(),
                disabled: if vscode_available {
                    None
                } else {
                    Some("code not found in PATH".to_string())
                },
            },
        ]);

        // One TODOs session per feature; only offer it when this feature has
        // none. Its editor opens on the feature's own worktree list, with the
        // project and global lists reachable as side panes.
        if !project
            .features
            .get(fi)
            .is_some_and(|feature| feature.has_todos_session())
        {
            builtin_sessions.push(BuiltinSessionOption {
                kind: SessionKind::Todos,
                label: "TODOs".to_string(),
                disabled: None,
            });
        }

        let custom_sessions = self.active_extension.custom_sessions.clone();
        let selected = builtin_sessions
            .iter()
            .position(|session| session.kind == session_kind_for_agent(&project.preferred_agent))
            .unwrap_or(0);

        self.mode = AppMode::SessionPicker(SessionPickerState {
            builtin_sessions,
            custom_sessions,
            selected,
            pi,
            fi,
            from_view: None,
        });
        Ok(())
    }

    pub fn add_custom_session_type_named(
        &mut self,
        pi: usize,
        fi: usize,
        config: &crate::extension::CustomSessionConfig,
        label: String,
    ) -> Result<bool> {
        self.validate_custom_session_agent(pi, fi, config)?;
        let intent = if config.agent.is_some() {
            self.gate_launch(StartIntent::Warn("the new agent session"));
            StartIntent::Approved
        } else {
            StartIntent::Warn("this feature's saved agents")
        };
        // Adding a custom session to a stopped
        // feature brings that feature's saved agents up with it. The picker
        // has no state to resume from, so this warns rather than parks.
        self.ensure_feature_running_for_new_session(pi, fi, intent)?;

        let window_hint = config
            .window_name
            .clone()
            .unwrap_or_else(|| slugify(&config.name));

        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => anyhow::bail!("feature not found"),
        };

        let tmux_session = feature.tmux_session.clone();
        let mode = feature.mode.clone();
        let workdir = config
            .working_dir
            .as_ref()
            .map(|rel| feature.workdir.join(rel))
            .unwrap_or_else(|| feature.workdir.clone());

        let session = feature.add_custom_session_named(
            label,
            window_hint,
            config.command.clone(),
            config.on_stop.clone(),
            config.pre_check.clone(),
        );
        if let Some(agent) = &config.agent {
            session.kind = session_kind_for_agent(agent);
        }
        let session_record = session.clone();
        let window = session.tmux_window.clone();

        if self.tmux.session_exists(&tmux_session) {
            self.start_custom_session_window(
                &tmux_session,
                &window,
                &workdir,
                &session_record,
                &mode,
                false,
            )?;
        }

        self.save()?;
        if let Some(text) = &config.initial_prompt {
            self.seed_session_compose_draft(&session_record.id, text);
        }
        Ok(config.autolaunch.unwrap_or(false))
    }

    /// Open a custom session's window and run its command with the status
    /// environment, wrapped via env+bash for shell portability (fish, zsh,
    /// etc.).
    fn start_custom_session_window(
        &self,
        tmux_session: &str,
        window: &str,
        workdir: &std::path::Path,
        session: &FeatureSession,
        mode: &VibeMode,
        check: bool,
    ) -> Result<()> {
        Self::create_session_window_for_viewport(
            self.tmux.as_ref(),
            self.view_pane_viewport(),
            tmux_session,
            window,
            workdir,
        )?;

        if check
            && (crate::extension::CustomSessionConfig {
                pre_check: session.pre_check.clone(),
                ..Default::default()
            })
            .run_pre_check(workdir)
            .is_err()
        {
            return Ok(());
        }

        if session.kind.is_agent_harness() {
            let args = crate::custom_agent::launch_args(
                session,
                workdir,
                mode,
                mode.cli_flags(LaunchOpts::default()),
            );
            let args = self.screenshot_launch_args(
                &session.id,
                session.kind == SessionKind::Claude,
                args,
            )?;
            let command = crate::custom_agent::shell_command(tmux_session, workdir, session, args)?;
            return self.tmux.run_shell_command(tmux_session, window, &command);
        }

        let status_dir = crate::extension::generated_amf_subdir(workdir, "session-status");
        let status_dir_str = status_dir.to_string_lossy().into_owned();
        let env_prefix = TmuxManager::shell_env_prefix(&[
            ("AMF_SESSION_ID", &session.id),
            ("AMF_STATUS_DIR", &status_dir_str),
        ]);
        let shell_cmd = if let Some(cmd) = session.command.as_deref() {
            format!("{} bash -c '{}'", env_prefix, cmd.replace('\'', "'\\''"),)
        } else {
            env_prefix
        };
        self.tmux
            .run_shell_command(tmux_session, window, &shell_cmd)
    }

    /// GUI variant of [`Self::add_custom_session_type_named`]: the caller has
    /// already run the `pre_check` and cleared the resource gate, and needs
    /// the new session's stable ID. A failure closes the new window, and the
    /// feature too when this add is what started it.
    pub(crate) fn add_custom_session_identified(
        &mut self,
        pi: usize,
        fi: usize,
        config: &crate::extension::CustomSessionConfig,
        label: String,
    ) -> Result<String> {
        self.validate_custom_session_agent(pi, fi, config)?;
        self.with_feature_started_for_add(pi, fi, |app| {
            let window_hint = config
                .window_name
                .clone()
                .unwrap_or_else(|| slugify(&config.name));
            let feature = &mut app.store.projects[pi].features[fi];
            let tmux_session = feature.tmux_session.clone();
            let mode = feature.mode.clone();
            let workdir = config
                .working_dir
                .as_ref()
                .map(|rel| feature.workdir.join(rel))
                .unwrap_or_else(|| feature.workdir.clone());
            let session = feature.add_custom_session_named(
                label,
                window_hint,
                config.command.clone(),
                config.on_stop.clone(),
                config.pre_check.clone(),
            );
            if let Some(agent) = &config.agent {
                session.kind = session_kind_for_agent(agent);
            }
            let session_record = session.clone();
            let feature_id = feature.id.clone();

            if let Err(error) = app.start_custom_session_window(
                &tmux_session,
                &session_record.tmux_window,
                &workdir,
                &session_record,
                &mode,
                false,
            ) {
                let _ = app
                    .tmux
                    .kill_window(&tmux_session, &session_record.tmux_window);
                app.store.projects[pi].features[fi]
                    .sessions
                    .retain(|session| session.id != session_record.id);
                return Err(error);
            }

            let feature = &mut app.store.projects[pi].features[fi];
            feature.collapsed = false;
            let si = feature.sessions.len() - 1;
            app.selection = Selection::Session(pi, fi, si);
            app.save_new_builtin_tmux_session(&feature_id, &tmux_session, &session_record)?;
            if let Some(text) = &config.initial_prompt {
                app.seed_session_compose_draft(&session_record.id, text);
            }
            Ok(session_record.id)
        })
    }

    fn validate_custom_session_agent(
        &self,
        pi: usize,
        fi: usize,
        config: &crate::extension::CustomSessionConfig,
    ) -> Result<()> {
        config
            .validate_initial_prompt()
            .map_err(anyhow::Error::msg)?;
        if let Some(agent) = &config.agent {
            let project = &self.store.projects[pi];
            let feature = &project.features[fi];
            if !self.allows_agent_for_repo(&project.repo, agent) {
                anyhow::bail!(
                    "Harness '{}' is not allowed for this workspace",
                    agent.display_name()
                );
            }
            self.tmux.check_harness_available(agent)?;
            let workdir = config
                .working_dir
                .as_ref()
                .map(|dir| feature.workdir.join(dir))
                .unwrap_or_else(|| feature.workdir.clone());
            ensure_notification_hooks(
                &workdir,
                &project.repo,
                &feature.mode,
                agent,
                feature.is_worktree,
            );
        }
        Ok(())
    }

    /// Bring the feature up for an add, then run `add`. When `add` fails and
    /// this call is what started the feature, stop it again: a failed
    /// request (including a save conflict) must not leave an unexpectedly
    /// running feature behind.
    pub(crate) fn with_feature_started_for_add<T>(
        &mut self,
        pi: usize,
        fi: usize,
        add: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let feature_id = self.store.projects[pi].features[fi].id.clone();
        let created_feature_session =
            self.ensure_feature_running_for_new_session(pi, fi, StartIntent::Approved)?;
        let tmux_session = self.store.projects[pi].features[fi].tmux_session.clone();
        let result = add(self);
        if result.is_err() && created_feature_session {
            self.tmux.kill_session(&tmux_session)?;
            if let Some((pi, fi)) = self.store.locate_feature_by_id(None, &feature_id)
                && self.store.projects[pi].features[fi].tmux_session == tmux_session
            {
                let feature = &mut self.store.projects[pi].features[fi];
                feature.status = ProjectStatus::Stopped;
                feature.touch();
                let _ = self.save_reapplying(|store| {
                    let Some((pi, fi)) = store.locate_feature_by_id(None, &feature_id) else {
                        return false;
                    };
                    let feature = &mut store.projects[pi].features[fi];
                    if feature.tmux_session != tmux_session {
                        return false;
                    }
                    feature.status = ProjectStatus::Stopped;
                    feature.touch();
                    true
                })?;
            }
        }
        result
    }

    pub fn add_builtin_session(&mut self, pi: usize, fi: usize, kind: SessionKind) -> Result<()> {
        self.add_builtin_session_named(pi, fi, kind, None)
    }

    pub fn add_builtin_session_with_label(
        &mut self,
        pi: usize,
        fi: usize,
        kind: SessionKind,
        label: String,
    ) -> Result<()> {
        self.add_builtin_session_named(pi, fi, kind, Some(label))
    }

    fn add_builtin_session_named(
        &mut self,
        pi: usize,
        fi: usize,
        kind: SessionKind,
        label: Option<String>,
    ) -> Result<()> {
        // A harness session obviously spends the machine's agent budget. So
        // does a terminal or an editor added to a *stopped* feature: bringing
        // its tmux session up launches every agent it has saved. Only an add
        // that starts nothing — a second window on a feature already running,
        // or the tmux-less TODOs list — goes through without a word.
        if (kind.is_agent_harness() || self.add_would_start_feature(pi, fi, &kind))
            && self.gate_start(PendingStart::BuiltinSession {
                pi,
                fi,
                kind: kind.clone(),
                label: label.clone(),
            })
        {
            return Ok(());
        }

        self.add_builtin_session_unchecked(pi, fi, kind, label)
    }

    /// Whether adding a `kind` session to `(pi, fi)` would bring the
    /// feature's tmux session — and so its saved agents — up.
    pub(crate) fn add_would_start_feature(&self, pi: usize, fi: usize, kind: &SessionKind) -> bool {
        kind.is_tmux_backed()
            && self
                .store
                .projects
                .get(pi)
                .and_then(|project| project.features.get(fi))
                .is_some_and(|feature| {
                    self.feature_tmux_session_is_shared(pi, fi)
                        || !self.tmux.session_exists(&feature.tmux_session)
                })
    }

    /// Add a session that has already cleared the resource gate (or never
    /// needed it).
    pub(crate) fn add_builtin_session_unchecked(
        &mut self,
        pi: usize,
        fi: usize,
        kind: SessionKind,
        label: Option<String>,
    ) -> Result<()> {
        // TODOs is a native overlay with no tmux window, so it must not force
        // the host feature's tmux session to start.
        if kind == SessionKind::Todos {
            return self.add_todos_session_for_picker(pi, fi, label);
        }

        if let Some(agent) = agent_for_session_kind(&kind) {
            agent.ensure_container_support(self.store.projects[pi].containerized)?;
        }
        self.ensure_feature_running_for_new_session(pi, fi, StartIntent::Approved)?;

        match kind {
            SessionKind::Terminal => self
                .add_terminal_session_for_picker(pi, fi, label)
                .map(|_| ()),
            SessionKind::Nvim => self.add_nvim_session_for_picker(pi, fi, label).map(|_| ()),
            SessionKind::Claude
            | SessionKind::Opencode
            | SessionKind::Codex
            | SessionKind::Pi
            | SessionKind::Antigravity => self.add_agent_session_for_picker(pi, fi, kind, label),
            SessionKind::Vscode => self.add_vscode_session_for_picker(pi, fi),
            _ => anyhow::bail!("unsupported session type"),
        }
    }

    /// GUI variant for tmux-backed builtins: the store can reorder on a
    /// conflict retry, so the caller needs the new session's stable ID.
    pub(crate) fn add_builtin_tmux_session_identified(
        &mut self,
        pi: usize,
        fi: usize,
        kind: SessionKind,
        label: String,
    ) -> Result<String> {
        if !matches!(kind, SessionKind::Terminal | SessionKind::Nvim) {
            anyhow::bail!("unsupported builtin tmux session type");
        }
        // The add may start this feature as well as opening a new window;
        // the helper stops it again if the add then fails.
        self.with_feature_started_for_add(pi, fi, |app| match kind {
            SessionKind::Terminal => app.add_terminal_session_for_picker(pi, fi, Some(label)),
            SessionKind::Nvim => app.add_nvim_session_for_picker(pi, fi, Some(label)),
            _ => unreachable!("validated above"),
        })
    }

    /// Add a native TODOs session under the given feature and create the
    /// `todo_lists` row its editor opens on — the feature's worktree list, or
    /// the project list when the feature sits on the repo root. Enforces one
    /// TODOs session per feature. No tmux window is created.
    pub(crate) fn add_todos_session_for_picker(
        &mut self,
        pi: usize,
        fi: usize,
        label: Option<String>,
    ) -> Result<()> {
        let project = match self.store.projects.get(pi) {
            Some(p) => p,
            None => anyhow::bail!("project not found"),
        };
        if project
            .features
            .get(fi)
            .is_some_and(|feature| feature.has_todos_session())
        {
            self.message = Some("This feature already has a TODOs session".into());
            return Ok(());
        }
        let project_id = project.id.clone();

        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => anyhow::bail!("feature not found"),
        };

        let feature_id = feature.id.clone();
        let label = label.unwrap_or_else(|| "TODOs".to_string());
        let session = feature.add_session_named(SessionKind::Todos, label);
        let label = session.label.clone();
        feature.collapsed = false;
        let si = feature.sessions.len() - 1;

        // Create the list this feature's editor opens on — its own worktree
        // list, or the project's at the repo root. (The `feature` borrow above
        // has ended, so `self.db` is free to access.)
        let scope = self.default_todo_scope(pi, fi);
        let list_err = match (&self.db, &scope) {
            (Some(db), Some(scope)) => db
                .load_or_create_todo_list(scope, Some(feature_id.as_str()))
                .err(),
            _ => None,
        };
        if let Some(e) = list_err {
            self.log_warn(
                "todos",
                format!("failed to create todo list for project {project_id}: {e}"),
            );
        }

        self.selection = Selection::Session(pi, fi, si);
        self.save()?;
        self.message = Some(format!("Added '{}'", label));

        Ok(())
    }

    fn add_terminal_session_for_picker(
        &mut self,
        pi: usize,
        fi: usize,
        label: Option<String>,
    ) -> Result<String> {
        let viewport = self.view_pane_viewport();
        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => anyhow::bail!("feature not found"),
        };

        let workdir = feature.workdir.clone();
        let tmux_session = feature.tmux_session.clone();
        let session = match label {
            Some(label) => feature.add_session_named(SessionKind::Terminal, label),
            None => feature.add_session(SessionKind::Terminal),
        };
        let session_record = session.clone();
        let window = session_record.tmux_window.clone();
        let label = session.label.clone();

        if let Err(error) = Self::create_session_window_for_viewport(
            self.tmux.as_ref(),
            viewport,
            &tmux_session,
            &window,
            &workdir,
        ) {
            feature
                .sessions
                .retain(|session| session.id != session_record.id);
            return Err(error);
        }

        feature.collapsed = false;
        let si = feature.sessions.len() - 1;
        let feature_id = feature.id.clone();
        self.selection = Selection::Session(pi, fi, si);
        self.save_new_builtin_tmux_session(&feature_id, &tmux_session, &session_record)?;
        self.message = Some(format!("Added '{}'", label));

        Ok(session_record.id)
    }

    fn add_nvim_session_for_picker(
        &mut self,
        pi: usize,
        fi: usize,
        label: Option<String>,
    ) -> Result<String> {
        if std::process::Command::new("nvim")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            anyhow::bail!("nvim is not installed");
        }

        let viewport = self.view_pane_viewport();
        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => anyhow::bail!("feature not found"),
        };

        let workdir = feature.workdir.clone();
        let tmux_session = feature.tmux_session.clone();
        let session = match label {
            Some(label) => feature.add_session_named(SessionKind::Nvim, label),
            None => feature.add_session(SessionKind::Nvim),
        };
        let session_record = session.clone();
        let window = session_record.tmux_window.clone();
        let label = session.label.clone();

        if let Err(error) = Self::create_session_window_for_viewport(
            self.tmux.as_ref(),
            viewport,
            &tmux_session,
            &window,
            &workdir,
        ) {
            feature
                .sessions
                .retain(|session| session.id != session_record.id);
            return Err(error);
        }
        if let Err(error) = self.tmux.send_keys(&tmux_session, &window, "nvim") {
            let _ = self.tmux.kill_window(&tmux_session, &window);
            feature
                .sessions
                .retain(|session| session.id != session_record.id);
            return Err(error);
        }

        feature.collapsed = false;
        let si = feature.sessions.len() - 1;
        let feature_id = feature.id.clone();
        self.selection = Selection::Session(pi, fi, si);
        self.save_new_builtin_tmux_session(&feature_id, &tmux_session, &session_record)?;
        self.message = Some(format!("Added '{}'", label));

        Ok(session_record.id)
    }

    fn save_new_builtin_tmux_session(
        &mut self,
        feature_id: &str,
        tmux_session: &str,
        session_record: &FeatureSession,
    ) -> Result<()> {
        let outcome = self.save_reapplying(|store| {
            let Some((pi, fi)) = store.locate_feature_by_id(None, feature_id) else {
                return false;
            };
            let feature = &mut store.projects[pi].features[fi];
            if feature.tmux_session != tmux_session {
                return false;
            }
            if !feature
                .sessions
                .iter()
                .any(|session| session.id == session_record.id)
            {
                feature.sessions.push(session_record.clone());
            }
            feature.collapsed = false;
            true
        });
        match outcome {
            Ok(ReapplyOutcome::Saved) => Ok(()),
            Ok(lost @ (ReapplyOutcome::TargetGone | ReapplyOutcome::Conflict)) => {
                let _ = self
                    .tmux
                    .kill_window(tmux_session, &session_record.tmux_window);
                anyhow::bail!(if lost == ReapplyOutcome::TargetGone {
                    "the feature was removed elsewhere while its session opened; the new window was closed"
                } else {
                    crate::app::SAVE_CONFLICT_MESSAGE
                });
            }
            Err(error) => {
                let _ = self
                    .tmux
                    .kill_window(tmux_session, &session_record.tmux_window);
                if let Some((pi, fi)) = self.store.locate_feature_by_id(None, feature_id) {
                    self.store.projects[pi].features[fi]
                        .sessions
                        .retain(|session| session.id != session_record.id);
                }
                Err(error)
            }
        }
    }

    fn add_vscode_session_for_picker(&mut self, pi: usize, fi: usize) -> Result<()> {
        if !vscode_cli_available() {
            self.message = Some("Error: code (VSCode CLI) is not installed".into());
            return Ok(());
        }

        let workdir = self.launch_vscode_window(pi, fi)?.workdir;
        self.message = Some(format!("Opened VSCode in {}", workdir.display()));

        Ok(())
    }

    /// Open the feature's worktree in a new VS Code window and track it —
    /// the TUI picker's launch, shared with the GUI. The caller has already
    /// checked that the CLI runs and started the feature.
    pub(crate) fn launch_vscode_window(&mut self, pi: usize, fi: usize) -> Result<VscodeLaunch> {
        let feature = match self.store.projects.get(pi).and_then(|p| p.features.get(fi)) {
            Some(f) => f,
            None => anyhow::bail!("feature not found"),
        };

        let workdir = feature.workdir.clone();
        let feature_id = feature.id.clone();

        // Windows already open on this worktree, captured *before* the launch:
        // whichever match appears afterwards is the one AMF opened, and that
        // difference is the only proof of ownership worth killing on.
        let before = crate::resources::procs::existing_vscode_windows(&workdir);

        // `--new-window` is what makes the instance AMF's own. Without it the
        // folder is handed to whatever window happens to be running, which AMF
        // must never close on the user's behalf.
        let command = format!("code --new-window {}", workdir.display());
        std::process::Command::new(vscode_cli())
            .arg("--new-window")
            .arg(&workdir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| anyhow::anyhow!("Failed to launch VSCode: {}", e))?;

        let record_id = self.record_vscode_launch(&feature_id, &workdir, &command, before);

        Ok(VscodeLaunch { workdir, record_id })
    }

    /// Record the launch, then resolve which process it produced in the
    /// background.
    ///
    /// The `code` CLI hands the request off and exits immediately, so its own
    /// PID is worthless — the window process shows up seconds later, and on a
    /// remote/WSL setup never shows up locally at all. The record therefore
    /// starts as not-owned and is upgraded only if a new local window is
    /// actually found; anything still not-owned is skipped at stop time.
    ///
    /// Because VS Code is a singleton application, "a new local window" only
    /// exists when this launch is what *started* VS Code. Handing a folder to a
    /// running instance produces a window but no new eligible process, and that
    /// launch stays not-owned for good — correctly, since AMF cannot close that
    /// window without closing the instance around it.
    ///
    /// A launch still resolving when its feature is stopped is not lost: the
    /// stop marks it for reclamation (see
    /// [`crate::app::editor_ops::PendingEditorLaunch`]) and the resolver below
    /// closes the window instead of recording it.
    fn record_vscode_launch(
        &mut self,
        feature_id: &str,
        workdir: &std::path::Path,
        command: &str,
        before: Vec<i64>,
    ) -> Option<String> {
        let db = self.db.as_ref()?;

        // Drop records whose process is gone (closed window, reboot) so
        // repeated launches don't pile up rows for one worktree.
        if let Ok(existing) = db.launched_editors_for_feature(feature_id) {
            for editor in existing {
                if editor.worktree_path == workdir
                    && !crate::resources::procs::pid_alive(editor.pid)
                {
                    let _ = db.delete_launched_editor(&editor.id);
                }
            }
        }

        let record = db.record_launched_editor(
            feature_id,
            None,
            crate::db::editors::EditorKind::Vscode,
            0,
            workdir,
            false,
            command,
        );
        let Ok(record) = record else {
            self.log_warn("editor", "failed to record the VSCode launch".to_string());
            return None;
        };
        let record_id = record.id.clone();

        let db_path = db.path.clone();
        let workdir = workdir.to_path_buf();

        use crate::app::editor_ops::{PendingEditorLaunch, PendingLaunchState, lock_state};
        let state = std::sync::Arc::new(std::sync::Mutex::new(PendingLaunchState::Resolving));
        self.prune_resolved_editor_launches();
        self.pending_editor_launches.push(PendingEditorLaunch {
            feature_id: feature_id.to_string(),
            record_id: record.id.clone(),
            kind: crate::db::editors::EditorKind::Vscode,
            state: state.clone(),
        });

        std::thread::spawn(move || {
            let found = crate::resources::procs::find_new_vscode_window(
                &workdir,
                &before,
                VSCODE_OWNER_RESOLVE_TIMEOUT,
                VSCODE_OWNER_RESOLVE_POLL,
            );
            // Held across the decision *and* the write, so a stop arriving in
            // the middle either claims the launch (and this closes the window)
            // or finds the row already owned (and closes it itself). There is no
            // ordering where the window survives with nobody responsible.
            let mut state = lock_state(&state);
            let reclaim = *state == PendingLaunchState::Reclaim;
            *state = PendingLaunchState::Done;

            let Some(found) = found else {
                // Left not-owned on purpose: a reused window, or a remote one
                // with no local process, is not AMF's to close.
                return;
            };

            if reclaim {
                // The feature was stopped while this window was still opening.
                crate::resources::procs::terminate_tree(
                    found.pid,
                    std::time::Duration::from_secs(2),
                );
                if let Ok(db) = crate::db::AmfDb::open(&db_path) {
                    let _ = db.delete_launched_editor(&record.id);
                }
                return;
            }

            // The process's own start time, recorded now so that a later
            // process inheriting this PID cannot pass the kill-time check.
            let started =
                crate::resources::procs::start_time_for_pid(found.pid).unwrap_or_default();
            if let Ok(db) = crate::db::AmfDb::open(&db_path) {
                let _ = db.set_launched_editor_owner(&record.id, found.pid, true, &started);
            }
        });
        Some(record_id)
    }

    fn add_agent_session_for_picker(
        &mut self,
        pi: usize,
        fi: usize,
        kind: SessionKind,
        label: Option<String>,
    ) -> Result<()> {
        let repo = self.store.projects[pi].repo.clone();
        let containerized = self.store.projects[pi].containerized;
        let project_name = self.store.projects[pi].name.clone();
        let Some(agent) = agent_for_session_kind(&kind) else {
            anyhow::bail!("unsupported agent session type");
        };

        // Resolve before the mutable borrow of `feature` below.
        let rc_allowed = self.remote_control_allowed();

        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => anyhow::bail!("feature not found"),
        };

        let workdir = feature.workdir.clone();
        let tmux_session = feature.tmux_session.clone();
        let feature_name = feature.name.clone();
        let mode = feature.mode.clone();
        let review = feature.review;
        let use_rc = feature.remote_control && rc_allowed;
        let extra_args: Vec<String> = feature.mode.cli_flags(LaunchOpts {
            enable_chrome: feature.enable_chrome,
            remote_control: use_rc,
            session_name: if use_rc {
                Some(feature.name.clone())
            } else {
                None
            },
        });
        ensure_notification_hooks(&workdir, &repo, &mode, &agent, feature.is_worktree);
        ensure_feature_review_instructions(&workdir, feature, containerized);
        let session = match label {
            Some(label) => feature.add_session_named(kind.clone(), label),
            None => feature.add_session(kind.clone()),
        };
        let session_id = session.id.clone();
        let window = session.tmux_window.clone();
        let label = session.label.clone();

        feature.collapsed = false;
        let si = feature.sessions.len() - 1;
        let extra_args = if agent == AgentKind::Claude {
            self.screenshot_launch_args(&session_id, true, extra_args)?
        } else {
            extra_args
        };
        if let Err(error) = Self::create_session_window_for_viewport(
            self.tmux.as_ref(),
            self.view_pane_viewport(),
            &tmux_session,
            &window,
            &workdir,
        ) {
            if let Some(feature) = self
                .store
                .projects
                .get_mut(pi)
                .and_then(|p| p.features.get_mut(fi))
            {
                feature.sessions.retain(|session| session.id != session_id);
            }
            return Err(error);
        }
        match agent {
            AgentKind::Claude => {
                self.tmux
                    .launch_claude(&tmux_session, &window, &session_id, None, extra_args)?;
            }
            AgentKind::Opencode => {
                self.tmux
                    .launch_opencode(&tmux_session, &window, &session_id)?;
            }
            AgentKind::Codex => {
                let codex_args = self.screenshot_launch_args(
                    &session_id,
                    false,
                    crate::codex_config::launch_override_args(&workdir, &mode),
                )?;
                self.tmux
                    .launch_codex(&tmux_session, &window, &session_id, None, codex_args)?;
            }
            AgentKind::Pi => {
                self.tmux.launch_pi(&tmux_session, &window, &session_id)?;
            }
            AgentKind::Antigravity => {
                self.tmux.launch_antigravity(
                    &tmux_session,
                    &window,
                    &session_id,
                    None,
                    crate::antigravity::launch_args(&workdir, &mode),
                )?;
            }
        }

        self.selection = Selection::Session(pi, fi, si);
        let mut view = ViewState::new(
            project_name,
            feature_name,
            tmux_session,
            window,
            label.clone(),
            kind,
            mode,
            review,
        );
        view.show_startup_mask();
        self.mode = AppMode::Viewing(view);
        self.pane_content.clear();
        self.save()?;
        self.message = Some(format!("Added '{}'", label));

        Ok(())
    }

    /// Spin up the dedicated PR-triage agent session: one agent window, labeled
    /// [`crate::app::pr_review::TRIAGE_SESSION_LABEL`], that the PR-triage pane
    /// reuses for every fix in a PR. Runs `harness` (the harness the user picked
    /// for the triage session) or falls back to the project's preferred agent,
    /// with the feature's mode/flags — just like a picker-launched agent session,
    /// but with a fixed label so it can be found-and-reused. Returns the new
    /// session's index in `feature.sessions`.
    pub(crate) fn create_dedicated_review_session(
        &mut self,
        pi: usize,
        fi: usize,
        label: &str,
        harness: Option<AgentKind>,
        intent: StartIntent,
    ) -> Result<usize> {
        self.create_agent_session_labeled(pi, fi, label, harness, intent)
    }

    /// Create an agent-harness session in `(pi, fi)` with a caller-provided
    /// `label`, running `harness` (or the project's preferred agent when
    /// `None`) with the feature's mode/flags — the same launch path a
    /// picker-launched agent session uses. Unlike the picker path this leaves
    /// `self.selection` and `self.message` untouched, so callers can route the
    /// new session wherever they need. Returns the new session's index in
    /// `feature.sessions`.
    pub(crate) fn create_agent_session_labeled(
        &mut self,
        pi: usize,
        fi: usize,
        label: &str,
        harness: Option<AgentKind>,
        intent: StartIntent,
    ) -> Result<usize> {
        self.create_agent_session_labeled_identified(pi, fi, label, harness, intent)
            .map(|(index, _, _)| index)
    }

    /// The same launch as `create_agent_session_labeled`, with stable session
    /// and window identities for adapters that must associate the result with
    /// another persisted record (such as a GUI TODO launch). A save conflict
    /// reloads the store, which can move the feature itself, so a caller
    /// that keeps going after this returns should re-resolve `(pi, fi, si)`
    /// from the session id rather than trust the `pi`/`fi` it passed in.
    pub(crate) fn create_agent_session_labeled_identified(
        &mut self,
        pi: usize,
        fi: usize,
        label: &str,
        harness: Option<AgentKind>,
        intent: StartIntent,
    ) -> Result<(usize, String, String)> {
        // The caller may pin a harness (e.g. the final review prompts for one);
        // otherwise fall back to the project's preferred agent.
        let agent = harness.unwrap_or_else(|| self.store.projects[pi].preferred_agent.clone());
        agent.ensure_container_support(self.store.projects[pi].containerized)?;
        // This always launches a harness, so the gate runs unconditionally --
        // once, here, covering both the new session and any of the feature's
        // own agents that come up with it.
        if self.gate_launch(intent) == Started::Parked {
            // See `ensure_feature_running_for_new_session`: this primitive
            // owes its caller a session index, which a parked start cannot
            // produce.
            anyhow::bail!("this start cannot wait on a confirmation dialog");
        }
        self.ensure_feature_running_for_new_session(pi, fi, StartIntent::Approved)?;

        let repo = self.store.projects[pi].repo.clone();
        let containerized = self.store.projects[pi].containerized;
        let kind = session_kind_for_agent(&agent);

        // Resolve before the mutable borrow of `feature` below.
        let rc_allowed = self.remote_control_allowed();

        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => anyhow::bail!("feature not found"),
        };

        let workdir = feature.workdir.clone();
        let tmux_session = feature.tmux_session.clone();
        let mode = feature.mode.clone();
        let use_rc = feature.remote_control && rc_allowed;
        let extra_args: Vec<String> = feature.mode.cli_flags(LaunchOpts {
            enable_chrome: feature.enable_chrome,
            remote_control: use_rc,
            session_name: if use_rc {
                Some(feature.name.clone())
            } else {
                None
            },
        });
        ensure_notification_hooks(&workdir, &repo, &mode, &agent, feature.is_worktree);
        ensure_feature_review_instructions(&workdir, feature, containerized);

        let feature_id = feature.id.clone();
        let session = feature.add_session_named(kind.clone(), label.to_string());
        let session_record = session.clone();
        let session_id = session.id.clone();
        let window = session.tmux_window.clone();
        feature.collapsed = false;
        let si = feature.sessions.len() - 1;

        // The record above exists before the window and the harness do, so a
        // failure below has to take it back out again. Callers are told the
        // start failed and act on that — some of them offer the key again —
        // and a leftover record would leave a session in the tree that no
        // agent is behind, plus a second one on the next press.
        let launched = self.launch_agent_session_window(
            &agent,
            &tmux_session,
            &window,
            &workdir,
            &mode,
            &session_id,
            extra_args,
            // Brand-new session: nothing to resume yet.
            None,
        );
        if let Err(e) = launched {
            // Best-effort: whether the window exists depends on which step
            // failed, and tmux is already unhappy either way.
            let _ = self.tmux.kill_window(&tmux_session, &window);
            if let Some(feature) = self
                .store
                .projects
                .get_mut(pi)
                .and_then(|p| p.features.get_mut(fi))
            {
                feature.sessions.retain(|s| s.id != session_id);
            }
            return Err(e);
        }

        // The session is up by now. A save that conflicts with another
        // process's write re-adds this record to the refreshed store rather
        // than dropping it, which would leave a live harness with no row
        // behind it. Only when the feature itself is gone (or writers keep
        // winning) is the window torn down and the start reported failed.
        let outcome = self.save_reapplying(|store| {
            let Some((pi, fi)) = store.locate_feature_by_id(None, &feature_id) else {
                return false;
            };
            let feature = &mut store.projects[pi].features[fi];
            if !feature.sessions.iter().any(|s| s.id == session_record.id) {
                feature.sessions.push(session_record.clone());
            }
            feature.collapsed = false;
            true
        });
        match outcome {
            Ok(ReapplyOutcome::Saved) => {}
            Ok(lost @ (ReapplyOutcome::TargetGone | ReapplyOutcome::Conflict)) => {
                let _ = self.tmux.kill_window(&tmux_session, &window);
                anyhow::bail!(if lost == ReapplyOutcome::TargetGone {
                    "the feature was removed elsewhere while its agent started; the new window was closed"
                } else {
                    crate::app::SAVE_CONFLICT_MESSAGE
                });
            }
            // A failed DB write (not a conflict) is not worth tearing a live
            // agent back down for, and returning an error here would tell the
            // caller nothing was started while a harness is running. It is
            // logged and the in-memory store keeps the session; the next save
            // writes it out.
            Err(e) => self.log_warn(
                "session",
                format!("started '{label}' but couldn't save the store: {e}"),
            ),
        }
        // A reload re-pointed indices; resolve this session's own.
        let si = self
            .session_indices_by_id(&session_id)
            .map_or(si, |(_, _, si)| si);
        Ok((si, session_id, window))
    }

    /// Create the tmux window for a new agent session and launch its harness in
    /// it. Split out so the caller can undo the session record as one unit when
    /// any step of it fails.
    ///
    /// `claude_resume_id` is the prior `claude_session_id` to resume, when the
    /// launch is recreating an existing Claude session's window rather than
    /// starting a brand-new one (mirrors `feature_ops.rs`'s whole-feature
    /// restart, which resumes from `session.claude_session_id`).
    #[allow(clippy::too_many_arguments)]
    fn launch_agent_session_window(
        &self,
        agent: &AgentKind,
        tmux_session: &str,
        window: &str,
        workdir: &Path,
        mode: &VibeMode,
        session_id: &str,
        extra_args: Vec<String>,
        resume_id: Option<String>,
    ) -> Result<()> {
        Self::create_session_window_for_viewport(
            self.tmux.as_ref(),
            self.view_pane_viewport(),
            tmux_session,
            window,
            workdir,
        )?;
        match agent {
            AgentKind::Claude => {
                self.tmux.launch_claude(
                    tmux_session,
                    window,
                    session_id,
                    resume_id,
                    self.screenshot_launch_args(session_id, true, extra_args)?,
                )?;
            }
            AgentKind::Opencode if resume_id.is_some() => {
                self.tmux.launch_opencode_with_session(
                    tmux_session,
                    window,
                    session_id,
                    resume_id,
                )?;
            }
            AgentKind::Opencode => {
                self.tmux
                    .launch_opencode(tmux_session, window, session_id)?;
            }
            AgentKind::Codex => {
                let codex_args = self.screenshot_launch_args(
                    session_id,
                    false,
                    crate::codex_config::launch_override_args(workdir, mode),
                )?;
                self.tmux
                    .launch_codex(tmux_session, window, session_id, resume_id, codex_args)?;
            }
            AgentKind::Pi => {
                self.tmux.launch_pi(tmux_session, window, session_id)?;
            }
            AgentKind::Antigravity => {
                self.tmux.launch_antigravity(
                    tmux_session,
                    window,
                    session_id,
                    resume_id,
                    crate::antigravity::launch_args(workdir, mode),
                )?;
            }
        }
        Ok(())
    }

    /// Open the confirm for `d` on a session. Always asks, even for a stopped
    /// session; the prompt says whether an agent is running.
    pub fn open_remove_session_confirm(&mut self) {
        let Selection::Session(pi, fi, si) = self.selection else {
            return;
        };
        let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi)) else {
            return;
        };
        let Some(session) = feature.sessions.get(si) else {
            return;
        };
        let tmux_session_live = self.tmux.session_exists(&feature.tmux_session);
        let window_live = tmux_session_live
            && self
                .tmux
                .window_exists(&feature.tmux_session, &session.tmux_window);
        let agent_running =
            session.kind.is_agent_harness() && session.runs_with_feature() && window_live;
        let closes_tmux_session = tmux_session_live && feature.sessions.len() == 1;
        self.mode = AppMode::ConfirmingRemoveSession(RemoveSessionConfirm {
            label: session.label.clone(),
            agent_running,
            window_live,
            closes_tmux_session,
        });
    }

    /// Permanently delete a session: kill its tmux window and drop it from
    /// `feature.sessions` for good. This is `d`'s behavior on a
    /// `Selection::Session` — for a lighter-weight stop that keeps the
    /// record around, see [`Self::stop_session`].
    pub fn remove_session(&mut self) -> Result<()> {
        let (pi, fi, si) = match &self.selection {
            Selection::Session(pi, fi, si) => (*pi, *fi, *si),
            _ => return Ok(()),
        };
        if let Some(label) = self.remove_session_at(pi, fi, si)? {
            self.selection = Selection::Feature(pi, fi);
            self.message = Some(format!("Removed '{}'", label));
        }
        Ok(())
    }

    /// Remove the session at `(pi, fi, si)` without touching the selection or
    /// the toast, so a background caller (automation) cannot move the user's
    /// cursor. Returns the removed label, or `None` when nothing was there.
    pub(crate) fn remove_session_at(
        &mut self,
        pi: usize,
        fi: usize,
        si: usize,
    ) -> Result<Option<String>> {
        let (tmux_session, workdir, label, on_stop, session_id, is_custom, clear_sidebar) = {
            let feature = match self
                .store
                .projects
                .get_mut(pi)
                .and_then(|p| p.features.get_mut(fi))
            {
                Some(f) => f,
                None => return Ok(None),
            };

            let tmux_session = feature.tmux_session.clone();
            let workdir = feature.workdir.clone();
            let session = match feature.sessions.get(si) {
                Some(s) => s,
                None => return Ok(None),
            };
            let window = session.tmux_window.clone();
            let label = session.label.clone();
            let on_stop = session.on_stop.clone();
            let session_id = session.id.clone();
            let is_custom = session.kind == SessionKind::Custom
                || session.command.is_some()
                || session.on_stop.is_some();

            let clear_sidebar = feature.sessions.len() == 1;
            if self.tmux.session_exists(&tmux_session) {
                let result = if clear_sidebar {
                    self.tmux.kill_session(&tmux_session)
                } else if self.tmux.window_exists(&tmux_session, &window) {
                    self.tmux.kill_window(&tmux_session, &window)
                } else {
                    Ok(())
                };
                result.map_err(|err| {
                    anyhow::anyhow!(
                        "Could not remove session '{label}': {err}. Session retained; try again."
                    )
                })?;
            }

            feature.sessions.remove(si);
            if clear_sidebar {
                feature.status = ProjectStatus::Stopped;
            }

            (
                tmux_session,
                workdir,
                label,
                on_stop,
                session_id,
                is_custom,
                clear_sidebar,
            )
        };

        self.antigravity_tool_calls.remove(&session_id);
        self.ipc_thinking_feature_sessions.remove(&session_id);
        self.ipc_tool_feature_sessions.remove(&session_id);

        // Reference notes an agent left for this terminal go with it.
        let _ = super::terminal_notes::clear_notes(&workdir, &session_id);

        // Run the custom session cleanup after a successful removal.
        if is_custom {
            if let Some(ref cmd) = on_stop {
                let _ = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(cmd)
                    .current_dir(&workdir)
                    .env("AMF_SESSION_ID", &session_id)
                    .env(
                        "AMF_STATUS_DIR",
                        workdir.join(".amf").join("session-status"),
                    )
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
            }

            // Clean up status file and DB entry.
            let status_file = workdir
                .join(".amf")
                .join("session-status")
                .join(format!("{}.txt", session_id));
            let _ = std::fs::remove_file(status_file);
            if let Some(ref db) = self.db {
                let _ = db.delete_session_status(&session_id);
            }
        }

        if clear_sidebar {
            self.clear_sidebar_state_for_session(&tmux_session);
        }

        self.save()?;

        Ok(Some(label))
    }

    /// The id of the session at `(pi, fi, si)`, if there is one.
    pub(crate) fn session_id_at(&self, pi: usize, fi: usize, si: usize) -> Option<String> {
        self.store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .and_then(|f| f.sessions.get(si))
            .map(|s| s.id.clone())
    }

    /// Whether `(pi, fi, si)`'s window is up, as the dashboard reckons it
    /// (the feature running and the session not stopped individually) — or
    /// `None` for a session with no window at all (TODOs), which the
    /// single-session `c` / `x` do nothing to.
    pub(crate) fn session_window_running(&self, pi: usize, fi: usize, si: usize) -> Option<bool> {
        let feature = self.store.projects.get(pi)?.features.get(fi)?;
        let session = feature.sessions.get(si)?;
        session
            .kind
            .is_tmux_backed()
            .then(|| feature.status != ProjectStatus::Stopped && session.runs_with_feature())
    }

    /// Set `(pi, fi, si)`'s individual-stop flag in memory; the caller saves.
    pub(crate) fn set_session_stopped(&mut self, pi: usize, fi: usize, si: usize, stopped: bool) {
        if let Some(session) = self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
            .and_then(|f| f.sessions.get_mut(si))
        {
            session.stopped = stopped;
            if stopped {
                self.antigravity_tool_calls.remove(&session.id);
                self.ipc_thinking_feature_sessions.remove(&session.id);
                self.ipc_tool_feature_sessions.remove(&session.id);
            }
        }
    }

    /// Stop an individual session: kill its tmux window, but keep it in
    /// `feature.sessions` so it stays in the list and can be restarted. This
    /// is `x`'s behavior on a `Selection::Session` — distinct from `d`
    /// (`remove_session`), which deletes the record for good.
    ///
    /// The stop is persisted on the session (`FeatureSession::stopped`), so
    /// the session also stays down when its feature is next started; `c` on
    /// the row brings it back. See [`Self::stop_session_at`] for the cases.
    ///
    /// Stopping the feature's last running session is indistinguishable from
    /// stopping the feature itself (killing the last window ends the tmux
    /// session), so that case is handed off to [`Self::stop_feature`] (which
    /// already accepts a `Session` selection) rather than reimplementing its
    /// lifecycle hook, editor cleanup, etc. here.
    pub fn stop_session(&mut self) -> Result<()> {
        let (pi, fi, si) = match &self.selection {
            Selection::Session(pi, fi, si) => (*pi, *fi, *si),
            _ => return Ok(()),
        };

        match self.stop_session_at(pi, fi, si)? {
            SessionStop::StopsFeature => self.stop_feature(),
            SessionStop::NotStoppable => Ok(()),
            SessionStop::Recorded(label) => {
                self.message = Some(format!(
                    "'{label}' will stay stopped when the feature starts (c on it to start it)"
                ));
                Ok(())
            }
            outcome => {
                self.message = outcome.message();
                Ok(())
            }
        }
    }

    /// The front-end-neutral half of a single-session stop, shared by the
    /// TUI's `x` and the GUI. Kills the window and records the stop, or says
    /// why it didn't.
    ///
    /// - On a stopped feature there is no window; the stop is only recorded,
    ///   so the session stays down when the feature next starts. Unless it is
    ///   the only session that would start: a feature start answers "nothing
    ///   to start" by starting everything, so that flag would not hold.
    /// - On a running feature whose last running session this is, nothing is
    ///   touched and [`SessionStop::StopsFeature`] hands the decision back:
    ///   the TUI runs its full `stop_feature` (hooks and all), the GUI its
    ///   hook-less `do_stop_feature`. The session is left unflagged, so
    ///   starting the feature again brings back what was last running.
    pub(crate) fn stop_session_at(
        &mut self,
        pi: usize,
        fi: usize,
        si: usize,
    ) -> Result<SessionStop> {
        let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi)) else {
            return Ok(SessionStop::NotStoppable);
        };
        let Some(session) = feature.sessions.get(si) else {
            return Ok(SessionStop::NotStoppable);
        };
        if !session.kind.is_tmux_backed() {
            return Ok(SessionStop::NotStoppable);
        }
        let label = session.label.clone();
        if session.stopped {
            return Ok(SessionStop::AlreadyStopped(label));
        }

        let has_other_runnable = feature
            .sessions
            .iter()
            .enumerate()
            .any(|(i, other)| i != si && other.runs_with_feature());

        if feature.status == ProjectStatus::Stopped {
            if !has_other_runnable {
                return Ok(SessionStop::OnlyRunnable(label));
            }
            self.set_session_stopped(pi, fi, si, true);
            self.save()?;
            return Ok(SessionStop::Recorded(label));
        }

        if !has_other_runnable {
            return Ok(SessionStop::StopsFeature);
        }

        let (tmux_session, workdir, window, is_custom, on_stop, session_id) = (
            feature.tmux_session.clone(),
            feature.workdir.clone(),
            session.tmux_window.clone(),
            session.kind == SessionKind::Custom
                || session.command.is_some()
                || session.on_stop.is_some(),
            session.on_stop.clone(),
            session.id.clone(),
        );

        if self.tmux.session_exists(&tmux_session)
            && self.tmux.window_exists(&tmux_session, &window)
        {
            self.tmux
                .kill_window(&tmux_session, &window)
                .map_err(|err| {
                    anyhow::anyhow!(
                        "Could not stop session '{label}': {err}. Session retained; try again."
                    )
                })?;
        }

        // Run the custom session cleanup after a successful stop, same as a
        // full removal does.
        if is_custom {
            if let Some(ref cmd) = on_stop {
                let _ = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(cmd)
                    .current_dir(&workdir)
                    .env("AMF_SESSION_ID", &session_id)
                    .env(
                        "AMF_STATUS_DIR",
                        workdir.join(".amf").join("session-status"),
                    )
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
            }

            let status_file = workdir
                .join(".amf")
                .join("session-status")
                .join(format!("{}.txt", session_id));
            let _ = std::fs::remove_file(status_file);
            if let Some(ref db) = self.db {
                let _ = db.delete_session_status(&session_id);
            }
        }

        self.set_session_stopped(pi, fi, si, true);
        self.save()?;

        Ok(SessionStop::Stopped(label))
    }

    /// Recreate the tmux window for a single session that was stopped
    /// individually (via `x`) while the rest of its feature — and any other
    /// sessions' windows — kept running. This is the multi-session
    /// counterpart to restarting a fully-stopped feature with `c`.
    ///
    /// Recreating an agent-harness window spends the machine's agent budget
    /// exactly like any other launch primitive, so this goes through the
    /// resource gate before calling the unchecked worker below. A tripped
    /// gate parks the restart in `AppMode::ConfirmResourceStart`, replayed by
    /// `confirm_pending_start()` via `PendingStart::RestartSessionWindow`.
    ///
    /// Returns `true` when it actually recreated the window, or parked it on
    /// the resource-gate confirmation; `false` when there was nothing to do
    /// here: the window is already up, the session kind has no tmux window
    /// at all, or the feature's own tmux session is down (in which case the
    /// ordinary whole-feature restart applies instead).
    pub(crate) fn restart_stopped_session_window(
        &mut self,
        pi: usize,
        fi: usize,
        si: usize,
    ) -> Result<bool> {
        if self.restart_stopped_session_window_would_start_agent(pi, fi, si)
            && self.gate_start(PendingStart::RestartSessionWindow { pi, fi, si })
        {
            return Ok(true);
        }

        self.restart_stopped_session_window_unchecked(pi, fi, si)
    }

    /// Whether recreating `(pi, fi, si)`'s window would spawn an agent
    /// harness process — the condition the resource gate cares about, mirrored
    /// from the early-outs in `restart_stopped_session_window_unchecked`
    /// below.
    fn restart_stopped_session_window_would_start_agent(
        &self,
        pi: usize,
        fi: usize,
        si: usize,
    ) -> bool {
        let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi)) else {
            return false;
        };
        if !self.tmux.session_exists(&feature.tmux_session) {
            return false;
        }
        let Some(session) = feature.sessions.get(si) else {
            return false;
        };
        session.kind.is_agent_harness()
            && !self
                .tmux
                .window_exists(&feature.tmux_session, &session.tmux_window)
    }

    /// The restart worker: recreates the window unconditionally, assuming the
    /// resource gate has already been checked (or does not apply).
    pub(crate) fn restart_stopped_session_window_unchecked(
        &mut self,
        pi: usize,
        fi: usize,
        si: usize,
    ) -> Result<bool> {
        self.restart_stopped_session_window_resuming(pi, fi, si, None)
    }

    /// The restart worker with an explicit resume choice for an agent
    /// session: `None` keeps the TUI's default (its recorded Claude
    /// conversation), `Some(Some(id))` resumes that conversation in any
    /// harness, and `Some(None)` starts a fresh one.
    pub(crate) fn restart_stopped_session_window_resuming(
        &mut self,
        pi: usize,
        fi: usize,
        si: usize,
        resume_override: Option<Option<String>>,
    ) -> Result<bool> {
        let Some((tmux_session, workdir, mode, remote_control, enable_chrome, feature_name)) = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .map(|f| {
                (
                    f.tmux_session.clone(),
                    f.workdir.clone(),
                    f.mode.clone(),
                    f.remote_control,
                    f.enable_chrome,
                    f.name.clone(),
                )
            })
        else {
            return Ok(false);
        };

        if !self.tmux.session_exists(&tmux_session) {
            return Ok(false);
        }

        let Some(session) = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .and_then(|f| f.sessions.get(si))
            .cloned()
        else {
            return Ok(false);
        };

        if !session.kind.is_tmux_backed() {
            return Ok(false);
        }
        if self.tmux.window_exists(&tmux_session, &session.tmux_window) {
            // Up after all (recreated from outside AMF): the flag is what is
            // stale, not the window.
            if session.stopped {
                self.set_session_stopped(pi, fi, si, false);
                self.save()?;
            }
            return Ok(false);
        }

        if let Some(agent) = agent_for_session_kind(&session.kind) {
            agent.ensure_container_support(self.store.projects[pi].containerized)?;
        }

        if session.kind.is_agent_harness()
            && session.command.is_some()
            && resume_override
                .as_ref()
                .is_none_or(|resume| resume.is_none())
        {
            self.start_custom_session_window(
                &tmux_session,
                &session.tmux_window,
                &workdir,
                &session,
                &mode,
                true,
            )?;
        } else if let Some(agent) = agent_for_session_kind(&session.kind) {
            let use_rc = remote_control && self.remote_control_allowed();
            let extra_args: Vec<String> = mode.cli_flags(LaunchOpts {
                enable_chrome,
                remote_control: use_rc,
                session_name: if use_rc { Some(feature_name) } else { None },
            });
            self.launch_agent_session_window(
                &agent,
                &tmux_session,
                &session.tmux_window,
                &workdir,
                &mode,
                &session.id,
                extra_args,
                // Recreating an existing session's window: pick up where its
                // prior Claude conversation left off, same as the
                // whole-feature restart in `feature_ops.rs`. Only Claude
                // records one here; an override can resume any harness.
                resume_override.unwrap_or_else(|| session.claude_session_id.clone()),
            )?;
        } else {
            Self::create_session_window_for_viewport(
                self.tmux.as_ref(),
                self.view_pane_viewport(),
                &tmux_session,
                &session.tmux_window,
                &workdir,
            )?;
            match session.kind {
                SessionKind::Nvim => {
                    self.tmux
                        .send_keys(&tmux_session, &session.tmux_window, "nvim")?;
                }
                SessionKind::Vscode => {
                    self.tmux.send_keys(
                        &tmux_session,
                        &session.tmux_window,
                        &format!("code {}", workdir.display()),
                    )?;
                }
                SessionKind::Custom => {
                    let runnable = match &session.pre_check {
                        Some(check) if !check.is_empty() => std::process::Command::new("bash")
                            .arg("-c")
                            .arg(check)
                            .current_dir(&workdir)
                            .output()
                            .map(|o| o.status.success())
                            .unwrap_or(false),
                        _ => true,
                    };
                    if runnable {
                        let status_dir =
                            crate::extension::generated_amf_subdir(&workdir, "session-status");
                        let status_dir_str = status_dir.to_string_lossy().into_owned();
                        let env_prefix = TmuxManager::shell_env_prefix(&[
                            ("AMF_SESSION_ID", &session.id),
                            ("AMF_STATUS_DIR", &status_dir_str),
                        ]);
                        let shell_cmd = if let Some(ref cmd) = session.command {
                            format!("{} bash -c '{}'", env_prefix, cmd.replace('\'', "'\\''"))
                        } else {
                            env_prefix
                        };
                        self.tmux.run_shell_command(
                            &tmux_session,
                            &session.tmux_window,
                            &shell_cmd,
                        )?;
                    }
                }
                // A bare terminal needs nothing beyond the window itself;
                // Todos has no tmux window and never reaches here.
                SessionKind::Terminal | SessionKind::Todos => {}
                SessionKind::Claude
                | SessionKind::Opencode
                | SessionKind::Codex
                | SessionKind::Pi
                | SessionKind::Antigravity => {
                    unreachable!(
                        "agent-harness kinds are handled by launch_agent_session_window above"
                    )
                }
            }
        }

        self.set_session_stopped(pi, fi, si, false);

        self.save()?;
        self.message = Some(format!("Restarted '{}'", session.label));
        Ok(true)
    }
}
