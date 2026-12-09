use anyhow::Result;
use serde::Deserialize;
use std::path::Path;
use std::process::Command;

use super::session_titles::clean_title_from_text;
use super::setup::{ensure_feature_review_instructions, ensure_notification_hooks};
use super::*;
use crate::project::LaunchOpts;
use crate::token_tracking::{TokenUsageProvider, TokenUsageSource};

impl App {
    pub fn pick_opencode_session(&mut self) {
        let selected = match &self.selection {
            Selection::Feature(pi, fi) | Selection::Session(pi, fi, _) => Some((*pi, *fi)),
            _ => None,
        };
        if let Some((pi, fi)) = selected
            && self.block_if_feature_pending_worktree_script(pi, fi)
        {
            return;
        }

        let workdir = match &self.selection {
            Selection::Feature(pi, fi) => self
                .store
                .projects
                .get(*pi)
                .and_then(|p| p.features.get(*fi))
                .map(|f| f.workdir.clone()),
            Selection::Session(pi, fi, _) => self
                .store
                .projects
                .get(*pi)
                .and_then(|p| p.features.get(*fi))
                .map(|f| f.workdir.clone()),
            _ => None,
        };
        let workdir = match workdir {
            Some(w) => w,
            None => {
                self.message = Some("Select a feature or session first".into());
                return;
            }
        };

        let target_session_id = self.opencode_session_picker_target(&self.selection);

        let sessions = match fetch_opencode_sessions(&workdir) {
            Ok(s) => s,
            Err(e) => {
                self.message = Some(format!("Failed to fetch sessions: {}", e));
                return;
            }
        };

        if sessions.is_empty() {
            self.message = Some("No opencode sessions for this worktree".into());
            return;
        }

        self.mode = AppMode::OpencodeSessionPicker(OpencodeSessionPickerState {
            sessions,
            selected: 0,
            workdir,
            target_session_id,
        });
    }

    /// Resolves which `FeatureSession` an opencode-session restore should
    /// target: the exact session the picker was opened from, or — when
    /// opened from the feature row rather than a session row — the
    /// feature's first opencode-kind session (falling back to its first
    /// session of any kind).
    fn opencode_session_picker_target(&self, selection: &Selection) -> Option<String> {
        let (pi, fi, si) = match selection {
            Selection::Session(pi, fi, si) => (*pi, *fi, Some(*si)),
            Selection::Feature(pi, fi) => (*pi, *fi, None),
            _ => return None,
        };
        let feature = self.store.projects.get(pi)?.features.get(fi)?;
        if let Some(si) = si {
            return feature.sessions.get(si).map(|s| s.id.clone());
        }
        feature
            .sessions
            .iter()
            .find(|s| s.kind == SessionKind::Opencode)
            .or_else(|| feature.sessions.first())
            .map(|s| s.id.clone())
    }

    pub fn cancel_opencode_session_picker(&mut self) {
        self.mode = AppMode::Normal;
    }

    pub fn confirm_opencode_session(&mut self) {
        let session_id = match &self.mode {
            AppMode::OpencodeSessionPicker(state) => {
                state.sessions.get(state.selected).map(|s| s.id.clone())
            }
            _ => return,
        };

        let session_id = match session_id {
            Some(id) => id,
            None => return,
        };

        let feature_running = self.selected_feature().is_some_and(|(_, f)| {
            f.status != ProjectStatus::Stopped && self.tmux.session_exists(&f.tmux_session)
        });

        if feature_running {
            let (workdir, target_session_id) = match &self.mode {
                AppMode::OpencodeSessionPicker(state) => {
                    (state.workdir.clone(), state.target_session_id.clone())
                }
                _ => return,
            };
            self.mode = AppMode::ConfirmingOpencodeSession {
                session_id,
                workdir,
                target_session_id,
            };
        } else {
            let target_session_id = match &self.mode {
                AppMode::OpencodeSessionPicker(state) => state.target_session_id.clone(),
                _ => return,
            };
            self.mode = AppMode::Normal;
            if let Err(e) = self
                .restart_feature_with_opencode_session(&session_id, target_session_id.as_deref())
            {
                self.message = Some(format!("Error: {}", e));
            }
        }
    }

    pub fn cancel_opencode_session_confirm(&mut self) {
        let (workdir, target_session_id) = match &self.mode {
            AppMode::ConfirmingOpencodeSession {
                workdir,
                target_session_id,
                ..
            } => (workdir.clone(), target_session_id.clone()),
            _ => return,
        };

        self.mode = AppMode::OpencodeSessionPicker(OpencodeSessionPickerState {
            sessions: fetch_opencode_sessions(&workdir).unwrap_or_default(),
            selected: 0,
            workdir,
            target_session_id,
        });
    }

    pub fn confirm_and_start_opencode(&mut self) -> Result<()> {
        let (session_id, target_session_id) = match &self.mode {
            AppMode::ConfirmingOpencodeSession {
                session_id,
                target_session_id,
                ..
            } => (session_id.clone(), target_session_id.clone()),
            _ => return Ok(()),
        };

        self.mode = AppMode::Normal;
        self.restart_feature_with_opencode_session(&session_id, target_session_id.as_deref())
    }

    fn restart_feature_with_opencode_session(
        &mut self,
        opencode_session_id: &str,
        target_session_id: Option<&str>,
    ) -> Result<()> {
        let (pi, fi) = match self.selection {
            Selection::Feature(pi, fi) | Selection::Session(pi, fi, _) => (pi, fi),
            _ => return Ok(()),
        };

        let tmux_session = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .map(|f| f.tmux_session.clone());

        let tmux_session = match tmux_session {
            Some(s) => s,
            None => return Ok(()),
        };

        if self.tmux.session_exists(&tmux_session) {
            self.tmux.kill_session(&tmux_session)?;
        }

        self.ensure_feature_running_with_opencode_session(
            pi,
            fi,
            opencode_session_id,
            target_session_id,
        )?;

        let (
            project_name,
            feature_name,
            tmux_session,
            session_window,
            session_label,
            vibe_mode,
            review,
        ) = {
            let project = &self.store.projects[pi];
            let feature = &project.features[fi];

            let si = target_session_id
                .and_then(|id| feature.sessions.iter().position(|s| s.id == id))
                .or_else(|| {
                    feature
                        .sessions
                        .iter()
                        .position(|s| s.kind == SessionKind::Opencode)
                })
                .unwrap_or(0);

            let session = &feature.sessions[si];
            self.selection = Selection::Session(pi, fi, si);
            (
                project.name.clone(),
                feature.name.clone(),
                feature.tmux_session.clone(),
                session.tmux_window.clone(),
                session.label.clone(),
                feature.mode.clone(),
                feature.review,
            )
        };

        let feature = self.store.projects[pi].features.get_mut(fi).unwrap();
        feature.touch();
        feature.status = ProjectStatus::Active;

        let mut view = ViewState::new(
            project_name,
            feature_name,
            tmux_session,
            session_window,
            session_label,
            SessionKind::Opencode,
            vibe_mode,
            review,
        );
        view.show_startup_mask();

        self.save()?;
        self.pane_content.clear();
        self.mode = AppMode::Viewing(view);
        self.refresh_sidebar_for_current_view();
        self.message = Some("Restored opencode session".into());

        Ok(())
    }

    fn ensure_feature_running_with_opencode_session(
        &mut self,
        pi: usize,
        fi: usize,
        opencode_session_id: &str,
        target_session_id: Option<&str>,
    ) -> Result<()> {
        self.sync_sandbox_registry();
        // Same launch this feature's own start would do, reached from the
        // saved-transcript picker: gate it too. The picked session id lives in
        // the picker's state, which the confirmation dialog would replace, so
        // this warns rather than parks.
        let already_running = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .is_some_and(|feature| self.tmux.session_exists(&feature.tmux_session));
        if !already_running {
            if let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi)) {
                super::feature_ops::ensure_workdir_present(feature)?;
            }
            self.gate_launch(StartIntent::Warn("the resumed agent session"));
        }

        let repo = self.store.projects[pi].repo.clone();
        let containerized = self.store.projects[pi].containerized;
        let viewport = self.view_pane_viewport();
        // Resolve before the mutable borrow of `feature` below.
        let rc_allowed = self.remote_control_allowed();
        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => return Ok(()),
        };

        ensure_notification_hooks(
            &feature.workdir,
            &repo,
            &feature.mode,
            &feature.agent,
            feature.is_worktree,
        );
        ensure_feature_review_instructions(&feature.workdir, feature, containerized);

        App::initialize_feature_sessions(feature, false, None);

        if self.tmux.session_exists(&feature.tmux_session) {
            return Ok(());
        }

        // The session the picked transcript resumes into runs even if it was
        // stopped individually; the other stopped sessions stay stopped.
        let resume_target = target_session_id.map(str::to_string).or_else(|| {
            feature
                .sessions
                .iter()
                .find(|session| session.kind == SessionKind::Opencode)
                .map(|session| session.id.clone())
        });
        feature.prepare_sessions_for_start(resume_target.as_deref());
        let first_window = feature
            .first_start_window()
            .unwrap_or(&feature.sessions[0].tmux_window)
            .to_string();

        self.tmux.create_session_with_window(
            &feature.tmux_session,
            &first_window,
            &feature.workdir,
        )?;
        self.tmux
            .set_session_env(&feature.tmux_session, "AMF_SESSION", &feature.tmux_session)?;

        for session in feature
            .sessions_to_start()
            .filter(|session| session.tmux_window != first_window)
        {
            self.tmux.create_window(
                &feature.tmux_session,
                &session.tmux_window,
                &feature.workdir,
            )?;
        }

        let tmux_session = feature.tmux_session.clone();
        let windows: Vec<String> = feature
            .sessions_to_start()
            .map(|session| session.tmux_window.clone())
            .collect();
        App::resize_session_windows_for_viewport(
            self.tmux.as_ref(),
            viewport,
            &tmux_session,
            &windows,
        )?;

        // `sessions_to_start`, mutably: a method borrowing all of `feature`
        // would lock out the fields the loop reads.
        for session in feature
            .sessions
            .iter_mut()
            .filter(|s| s.runs_with_feature())
        {
            if session.kind.is_agent_harness()
                && session.command.is_some()
                && resume_target.as_deref() != Some(session.id.as_str())
            {
                let args = crate::custom_agent::launch_args(
                    session,
                    &feature.workdir,
                    &feature.mode,
                    feature.mode.cli_flags(LaunchOpts::default()),
                );
                crate::custom_agent::launch(
                    self.tmux.as_ref(),
                    &feature.tmux_session,
                    &feature.workdir,
                    session,
                    args,
                )?;
                continue;
            }
            match session.kind {
                SessionKind::Opencode => {
                    if target_session_id.is_none_or(|id| id == session.id) {
                        session.set_token_usage_source_exact(TokenUsageSource {
                            provider: TokenUsageProvider::Opencode,
                            id: opencode_session_id.to_string(),
                        });
                        self.tmux.launch_opencode_with_session(
                            &feature.tmux_session,
                            &session.tmux_window,
                            &session.id,
                            Some(opencode_session_id.to_string()),
                        )?;
                    } else {
                        self.tmux.launch_opencode(
                            &feature.tmux_session,
                            &session.tmux_window,
                            &session.id,
                        )?;
                    }
                }
                SessionKind::Claude => {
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
                    self.tmux.launch_claude(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                        session.claude_session_id.clone(),
                        extra_args,
                    )?;
                }
                SessionKind::Codex => {
                    let codex_args =
                        crate::codex_config::launch_override_args(&feature.workdir, &feature.mode);
                    self.tmux.launch_codex(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                        None,
                        codex_args,
                    )?;
                }
                SessionKind::Pi => {
                    self.tmux.launch_pi(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                    )?;
                }
                SessionKind::Antigravity => {
                    self.tmux.launch_antigravity(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                        None,
                        crate::antigravity::launch_args(&feature.workdir, &feature.mode),
                    )?;
                }
                SessionKind::Nvim => {
                    self.tmux
                        .send_keys(&feature.tmux_session, &session.tmux_window, "nvim")?;
                }
                SessionKind::Terminal => {}
                SessionKind::Vscode => {
                    self.tmux.send_keys(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &format!("code {}", feature.workdir.display()),
                    )?;
                }
                SessionKind::Custom => {
                    if let Some(ref cmd) = session.command {
                        self.tmux.run_shell_command(
                            &feature.tmux_session,
                            &session.tmux_window,
                            cmd,
                        )?;
                    }
                }
                // Native overlay, no tmux window to (re)launch.
                SessionKind::Todos => {}
            }
        }

        self.tmux
            .select_window(&feature.tmux_session, &first_window)?;

        feature.status = ProjectStatus::Idle;
        feature.touch();

        Ok(())
    }
}

pub fn fetch_opencode_sessions(workdir: &std::path::Path) -> Result<Vec<OpencodeSessionInfo>> {
    if let Some(sessions) = fetch_opencode_sessions_from_db(workdir)? {
        return Ok(sessions);
    }

    let output = Command::new("opencode")
        .args(["session", "list", "--format", "json"])
        .output()?;

    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "opencode session list failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let json_str = String::from_utf8_lossy(&output.stdout);
    let sessions: Vec<serde_json::Value> = serde_json::from_str(&json_str)?;

    let dir_str = workdir.to_string_lossy();
    let filtered: Vec<OpencodeSessionInfo> = sessions
        .into_iter()
        .filter(|s| {
            s.get("directory")
                .and_then(|d| d.as_str())
                .map(|d| d == dir_str)
                .unwrap_or(false)
        })
        .filter_map(|s| {
            let id = s.get("id")?.as_str()?.to_string();
            let slug = s
                .get("slug")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            let title = s
                .get("title")
                .and_then(|t| t.as_str())
                .and_then(clean_title_from_text)
                .unwrap_or_else(|| "Untitled".to_string());
            let updated = s.get("updated").and_then(|t| t.as_i64()).unwrap_or(0);
            Some(OpencodeSessionInfo {
                id,
                slug,
                title,
                updated,
            })
        })
        .collect();

    Ok(filtered)
}

#[derive(Deserialize)]
struct OpencodeSessionRow {
    id: String,
    slug: String,
    title: String,
    time_updated: i64,
}

fn fetch_opencode_sessions_from_db(workdir: &Path) -> Result<Option<Vec<OpencodeSessionInfo>>> {
    let Some(home) = dirs::home_dir() else {
        return Ok(None);
    };
    let db_path = home.join(".local/share/opencode/opencode.db");
    if !db_path.is_file() {
        return Ok(None);
    }

    let sql = format!(
        "select id, slug, title, time_updated from session where directory = '{}' and time_archived is null order by time_updated desc;",
        sql_quote(workdir)
    );

    let output = match Command::new("sqlite3")
        .arg(&db_path)
        .arg("-json")
        .arg(sql)
        .output()
    {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    if !output.status.success() {
        return Ok(None);
    }

    let rows: Vec<OpencodeSessionRow> = serde_json::from_slice(&output.stdout)?;
    let sessions = rows
        .into_iter()
        .map(|row| OpencodeSessionInfo {
            id: row.id,
            slug: Some(row.slug),
            title: clean_title_from_text(&row.title).unwrap_or_else(|| "Untitled".to_string()),
            updated: row.time_updated,
        })
        .collect();

    Ok(Some(sessions))
}

fn sql_quote(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}
