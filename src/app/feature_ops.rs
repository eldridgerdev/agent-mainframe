use anyhow::Result;
use std::path::{Path, PathBuf};

use super::setup::{
    ensure_feature_review_instructions, ensure_notification_hooks, ensure_plan_mode_instructions,
};
use super::*;
use crate::app::util::read_latest_prompt;
use crate::automation::CreateBatchFeaturesRequest;
use crate::extension::{load_global_extension_config, merge_project_extension_config};
use crate::project::{LaunchOpts, normalized_feature_name, worktree_name};
use crate::tmux::TmuxManager;
use crate::worktree::WorktreeManager;
use state::{BackgroundDeletion, DeleteStage, ForkFeatureState, ForkFeatureStep, PendingStart};

/// Every harness the feature can launch, once each: its primary agent, then
/// the agent sessions added beside it. Generated hooks are per harness, so a
/// mode change or a start has to refresh all of them, not just the primary.
pub(crate) fn feature_harnesses(feature: &Feature) -> Vec<AgentKind> {
    let mut harnesses = vec![feature.agent.clone()];
    for session in &feature.sessions {
        if let Some(agent) = super::session_ops::agent_for_session_kind(&session.kind)
            && !harnesses.contains(&agent)
        {
            harnesses.push(agent);
        }
    }
    harnesses
}

/// Refuse to start a feature whose checkout is gone, and say where it was.
///
/// Called by every launch primitive before any setup: the first thing to
/// touch the directory would otherwise fail with a bare "No such file or
/// directory", and the generated-file writers would recreate the path as an
/// empty, non-git folder that then looks like a checkout.
pub(crate) fn ensure_workdir_present(feature: &Feature) -> Result<()> {
    if feature.workdir.is_dir() {
        return Ok(());
    }
    let what = if feature.is_worktree {
        "worktree"
    } else {
        "working directory"
    };
    anyhow::bail!(
        "the {what} for '{}' is missing: {}. Recreate the checkout at that path, or delete the feature",
        feature.name,
        feature.workdir.display()
    )
}

impl App {
    pub(crate) fn change_feature_vibe_mode(
        &mut self,
        pi: usize,
        fi: usize,
        mode: crate::project::VibeMode,
    ) -> Result<()> {
        let (repo, workdir, harnesses, is_worktree, feature_id, previous_mode) = {
            let feature = self
                .store
                .projects
                .get(pi)
                .and_then(|p| p.features.get(fi))
                .ok_or_else(|| anyhow::anyhow!("Feature no longer exists"))?;
            self.ensure_agent_mode_supported(&feature.agent, &mode)?;
            if feature.mode == mode {
                return Ok(());
            }
            (
                self.store.projects[pi].repo.clone(),
                feature.workdir.clone(),
                feature_harnesses(feature),
                feature.is_worktree,
                feature.id.clone(),
                feature.mode.clone(),
            )
        };
        self.store.projects[pi].features[fi].mode = mode.clone();
        match self.save_reporting_conflict() {
            Ok(true) => {}
            Ok(false) => anyhow::bail!(SAVE_CONFLICT_MESSAGE),
            Err(error) => {
                if let Some((pi, fi)) = self.store.locate_feature_by_id(None, &feature_id) {
                    self.store.projects[pi].features[fi].mode = previous_mode;
                }
                return Err(error);
            }
        }
        for agent in &harnesses {
            ensure_notification_hooks(&workdir, &repo, &mode, agent, is_worktree);
        }
        Ok(())
    }

    pub(crate) fn change_selected_feature_vibe_mode(
        &mut self,
        mode: crate::project::VibeMode,
        from_view: Option<&ViewState>,
    ) -> Result<()> {
        let (pi, fi) = if let Some(view) = from_view {
            self.feature_for_view(view)
                .and_then(|feature| self.store.locate_feature_by_id(None, &feature.id))
                .ok_or_else(|| anyhow::anyhow!("Feature no longer exists"))?
        } else {
            match self.selection {
                Selection::Feature(pi, fi) | Selection::Session(pi, fi, _) => (pi, fi),
                Selection::Project(_) => anyhow::bail!("Select a feature first"),
            }
        };
        self.change_feature_vibe_mode(pi, fi, mode)
    }

    pub(crate) fn feature_tmux_session_is_shared(&self, pi: usize, fi: usize) -> bool {
        let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi)) else {
            return false;
        };
        self.store
            .projects
            .iter()
            .flat_map(|p| &p.features)
            .any(|other| other.id != feature.id && other.tmux_session == feature.tmux_session)
    }

    /// A legacy feature may still have a name such as `amf-main`, shared with
    /// another project. Never treat that other feature's tmux session as ours.
    pub(crate) fn disambiguate_feature_tmux_session(&mut self, pi: usize, fi: usize) -> Result<()> {
        let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi)) else {
            return Ok(());
        };
        let current = feature.tmux_session.clone();
        let feature_id = feature.id.clone();
        let used = |name: &str| {
            self.store
                .projects
                .iter()
                .flat_map(|p| &p.features)
                .any(|f| f.id != feature_id && f.tmux_session == name)
        };
        if !self.feature_tmux_session_is_shared(pi, fi) {
            return Ok(());
        }
        // A genuinely running feature is never the one that gets moved: only a
        // session absent from tmux is safe to rename out from under a collision.
        if self.tmux.session_exists(&current) {
            return Ok(());
        }

        let base = format!("{current}-{feature_id}");
        let mut replacement = base.clone();
        let mut suffix = 2;
        while used(&replacement) || self.tmux.session_exists(&replacement) {
            replacement = format!("{base}-{suffix}");
            suffix += 1;
        }
        self.store.projects[pi].features[fi].tmux_session = replacement.clone();
        if let Err(error) = self.save() {
            self.store.projects[pi].features[fi].tmux_session = current;
            return Err(error);
        }
        // Docker objects are named after the tmux session. The old session is
        // absent from tmux (checked above), so anything still running under
        // its name is a leftover: remove it rather than orphan it.
        if self.store.projects[pi].containerized {
            crate::container::runtime::teardown(&current);
        }
        self.log_warn(
            "tmux",
            format!("Assigned distinct tmux session {replacement} to feature {feature_id}"),
        );
        Ok(())
    }

    /// Whether Remote Control may be enabled for a launch given the current
    /// config and environment (z.ai / third-party provider, Claude Code
    /// version). Mirrors the wizard's availability check so a feature flagged
    /// for Remote Control never passes `--remote-control` to an
    /// incompatible session.
    pub(crate) fn remote_control_allowed(&self) -> bool {
        crate::claude::ClaudeLauncher::remote_control_block_reason(self.config.zai.is_some())
            .is_none()
    }

    pub(crate) fn default_session_name_for_agent(agent: &AgentKind) -> String {
        crate::app::state::default_session_name(agent)
    }

    fn set_create_feature_branch_error(&mut self, error: impl Into<String>) {
        let error = error.into();
        if let AppMode::CreatingFeature(state) = &mut self.mode {
            state.branch_error = Some(error.clone());
            state.step = CreateFeatureStep::Branch;
        }
        self.message = Some(format!("Error: {error}"));
    }

    fn worktree_create_branch_error(branch: &str, error: &anyhow::Error) -> String {
        let detail = error.to_string();
        if detail.contains("Worktree path already exists") {
            format!("A worktree named '{branch}' already exists for this repo")
        } else if detail.contains("already checked out") {
            format!("Branch '{branch}' is already checked out in another worktree")
        } else {
            detail
        }
    }

    pub(crate) fn feature_audit_details(project_name: &str, feature: &Feature) -> String {
        let nickname = feature.nickname.as_deref().unwrap_or("<none>");
        let summary = feature.summary.as_deref().unwrap_or("<none>");
        let nickname = nickname.replace(['\n', '\r'], " ");
        let summary = summary.replace(['\n', '\r'], " ");

        format!(
            "project='{}' feature='{}' id={} branch='{}' workdir={} tmux_session='{}' is_worktree={} sessions={} nickname='{}' summary='{}'",
            project_name,
            feature.name.replace(['\n', '\r'], " "),
            feature.id,
            feature.branch.replace(['\n', '\r'], " "),
            feature.workdir.display(),
            feature.tmux_session.replace(['\n', '\r'], " "),
            feature.is_worktree,
            feature.sessions.len(),
            nickname,
            summary
        )
    }

    fn drain_background_command_output(
        output: &mut String,
        rx: &std::sync::mpsc::Receiver<String>,
    ) {
        while let Ok(line) = rx.try_recv() {
            output.push_str(&line);
            output.push('\n');
        }
    }

    fn delete_failure_is_recoverable(stage: DeleteStage, output: &str) -> bool {
        matches!(stage, DeleteStage::RemovingWorktree)
            && output.lines().any(|line| {
                line.contains("not a working tree")
                    || (line.contains("validation failed, cannot remove working tree")
                        && line.contains(".git")
                        && line.contains("does not exist"))
            })
    }

    fn background_command_error(stage: DeleteStage, code: Option<i32>, output: &str) -> String {
        let fallback = match stage {
            DeleteStage::KillingTmux => "tmux kill-session failed",
            DeleteStage::RemovingWorktree => "git worktree remove failed",
            DeleteStage::Completed => "background command failed",
        };

        if let Some(line) = output.lines().rev().find(|line| !line.trim().is_empty()) {
            format!("{fallback}: {}", line.trim())
        } else if let Some(code) = code {
            format!("{fallback} with code {code}")
        } else {
            fallback.to_string()
        }
    }

    pub fn toggle_feature_ready(&mut self) -> Result<()> {
        let (pi, fi) = match &self.selection {
            Selection::Feature(pi, fi) | Selection::Session(pi, fi, _) => (*pi, *fi),
            _ => return Ok(()),
        };

        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => return Ok(()),
        };

        feature.ready = !feature.ready;
        let name = feature.name.clone();
        let ready = feature.ready;
        self.save()?;
        self.message = Some(if ready {
            format!("Marked '{}' as ready", name)
        } else {
            format!("Marked '{}' as not ready", name)
        });

        Ok(())
    }

    pub fn start_create_feature(&mut self) {
        if self.paused_plan_interview.is_some() {
            self.message = Some(
                "Resume or finish the parked plan interview before creating another feature".into(),
            );
            return;
        }

        let (project_name, project_repo, preferred_agent, is_first, used_workdirs) = match &self
            .selection
        {
            Selection::Project(pi) | Selection::Feature(pi, _) | Selection::Session(pi, _, _) => {
                if let Some(p) = self.store.projects.get(*pi) {
                    let used: Vec<PathBuf> = p.features.iter().map(|f| f.workdir.clone()).collect();
                    (
                        p.name.clone(),
                        p.repo.clone(),
                        p.preferred_agent.clone(),
                        p.features.is_empty(),
                        used,
                    )
                } else {
                    return;
                }
            }
        };

        let worktrees = WorktreeManager::list(&project_repo)
            .unwrap_or_default()
            .into_iter()
            .filter(|wt| wt.path != project_repo && !used_workdirs.contains(&wt.path))
            .collect();

        self.active_extension = self.extension_for_repo(&project_repo);
        let available = self.allowed_agents_for_repo(&project_repo);
        if available.is_empty() {
            self.open_harness_setup(false);
            self.message =
                Some("No harnesses configured. Enable at least one to create a feature.".into());
            return;
        }

        // The stored flag OR a fresh probe, so a `git init` run outside AMF
        // unlocks worktrees without creating a feature first.
        let project_is_git = self.selected_project().is_none_or(|project| project.is_git)
            || self.worktree.repo_root(&project_repo).is_ok();
        let mut state =
            CreateFeatureState::new(project_name, project_repo.clone(), worktrees, is_first);
        let (agent, agent_index) = self.normalize_agent_for_repo(&project_repo, &preferred_agent);
        state.git_available = project_is_git;
        state.containerized = self
            .store
            .find_project(&state.project_name)
            .is_some_and(|project| project.containerized);
        if !project_is_git {
            state.use_worktree = false;
        }
        state.agent = agent;
        state.agent_index = agent_index;
        state.session_name = Self::default_session_name_for_agent(&state.agent);
        state.allowed_agents = available;
        state.feature_presets = self.active_extension.allowed_feature_presets();
        // Remote Control requires claude.ai OAuth and a recent Claude Code.
        // Resolve the reason it's blocked (z.ai / third-party provider /
        // version) so the wizard can show the toggle disabled with context.
        let rc_reason =
            crate::claude::ClaudeLauncher::remote_control_block_reason(self.config.zai.is_some());
        state.remote_control_available = rc_reason.is_none();
        state.remote_control_block_reason = rc_reason;
        // Apply the global default, but never enable when unavailable.
        state.remote_control = self.config.remote_control_default && state.remote_control_available;

        self.mode = AppMode::CreatingFeature(state);
        self.message = None;
    }

    pub fn create_feature(&mut self) -> Result<()> {
        let state = match &self.mode {
            AppMode::CreatingFeature(s) => s,
            _ => return Ok(()),
        };
        let use_existing_worktree = state.source_index == 1 && !state.worktrees.is_empty();
        let selected_worktree = if use_existing_worktree {
            state.worktrees.get(state.worktree_index).cloned()
        } else {
            None
        };
        let project_name = state.project_name.clone();
        let project_repo = state.project_repo.clone();
        let feature_name = state.feature_name.clone();
        let branch = state.branch.clone();
        let worktree_name = worktree_name(&project_name, &branch);
        let mode = state.mode.clone();
        let review = state.review;
        let design_review = state.design_review;
        let plan_mode = state.plan_mode;
        let quick_plan = state.quick_plan;
        let create_terminal = state.create_terminal;
        let session_name = state.session_name.trim().to_string();
        let use_worktree = state.use_worktree;
        let enable_chrome = state.enable_chrome;
        let remote_control = state.remote_control;
        let steering_enabled = state.steering_enabled;
        let todo_origin = state.todo_origin.clone();
        let issue_source = state.issue_source.clone();
        let startup_prompt =
            (!state.task_prompt.trim().is_empty()).then(|| state.task_prompt.clone());
        // Extracted (not read via `state` below) so the borrow of `self.mode`
        // ends here: `self.save()` further down now takes `&mut self`.
        let agent = state.agent.clone();

        if feature_name.as_deref().unwrap_or(&branch).trim().is_empty() {
            self.set_create_feature_branch_error("Feature name cannot be empty");
            return Ok(());
        }
        if session_name.is_empty() {
            self.message = Some("Error: Session name cannot be empty".into());
            return Ok(());
        }
        if !self.allows_agent_for_repo(&project_repo, &agent) {
            self.message = Some(format!(
                "Error: Harness '{}' is not allowed for this workspace",
                agent.display_name()
            ));
            return Ok(());
        }
        if let Err(err) = self.ensure_agent_mode_supported(&agent, &mode) {
            self.message = Some(format!("Error: {}", err));
            return Ok(());
        }

        let stored_is_git = {
            let project = match self.store.find_project(&project_name) {
                Some(p) => p,
                None => {
                    self.message = Some(format!("Error: Project '{}' not found", project_name));
                    return Ok(());
                }
            };

            let normalized_branch =
                normalized_feature_name(feature_name.as_deref().unwrap_or(&branch));
            if project
                .features
                .iter()
                .any(|f| normalized_feature_name(&f.name) == normalized_branch)
            {
                self.set_create_feature_branch_error(format!(
                    "Feature '{}' already exists in '{}'",
                    branch, project_name
                ));
                return Ok(());
            }

            if !use_worktree
                && selected_worktree.is_none()
                && project.features.iter().any(|f| !f.is_worktree)
            {
                self.message =
                    Some("Error: Only one non-worktree feature allowed per project".into());
                return Ok(());
            }

            project.is_git
        };

        let is_git = stored_is_git || self.worktree.repo_root(&project_repo).is_ok();

        if is_git && !stored_is_git {
            if let Some(p) = self.store.find_project_mut(&project_name) {
                p.is_git = true;
            }
            self.save()?;
        }

        if (use_worktree || selected_worktree.is_some()) && !is_git {
            self.message = Some("Error: Worktrees require a git repository".into());
            return Ok(());
        }

        let (workdir, is_worktree) = if let Some(wt) = &selected_worktree {
            (wt.path.clone(), true)
        } else if use_worktree {
            let wt_path = match self.worktree.create(&project_repo, &worktree_name, &branch) {
                Ok(path) => path,
                Err(err) => {
                    self.set_create_feature_branch_error(Self::worktree_create_branch_error(
                        &branch, &err,
                    ));
                    return Ok(());
                }
            };

            let ext = merge_project_extension_config(&self.config.extension, &project_repo);

            if let Some(ref hook_cfg) = ext.lifecycle_hooks.on_worktree_created {
                if let Some(prompt) = hook_cfg.prompt() {
                    self.start_hook_prompt(
                        hook_cfg.script().to_string(),
                        wt_path.clone(),
                        prompt.title.clone(),
                        prompt.options.clone(),
                        HookNext::WorktreeCreated {
                            expected_feature_id: None,
                            project_name,
                            feature_name: feature_name.clone(),
                            branch,
                            mode,
                            review,
                            design_review,
                            plan_mode,
                            quick_plan,
                            agent: agent.clone(),
                            create_terminal,
                            enable_chrome,
                            remote_control,
                            steering_enabled,
                            startup_prompt: startup_prompt.clone(),
                            session_name,
                            todo_origin: todo_origin.clone(),
                            issue_source: issue_source.clone(),
                        },
                    );
                } else {
                    self.start_worktree_hook(
                        None,
                        hook_cfg.script(),
                        wt_path.clone(),
                        project_name,
                        feature_name.clone(),
                        branch,
                        mode,
                        review,
                        design_review,
                        plan_mode,
                        quick_plan,
                        agent.clone(),
                        create_terminal,
                        session_name,
                        enable_chrome,
                        remote_control,
                        steering_enabled,
                        startup_prompt,
                        todo_origin,
                        issue_source,
                        None,
                    );
                }
                return Ok(());
            }

            (wt_path, true)
        } else {
            (project_repo.clone(), false)
        };

        let prepared = PreparedFeatureLaunch {
            model_selection: None,
            project_name: project_name.clone(),
            feature_name,
            branch: branch.clone(),
            workdir,
            is_worktree,
            mode,
            review,
            design_review,
            plan_mode,
            quick_plan,
            agent: agent.clone(),
            create_terminal,
            session_name,
            enable_chrome,
            remote_control,
            steering_enabled,
            hook_succeeded: None,
            startup_prompt,
            todo_origin,
            issue_source,
        };

        self.finish_feature_launch(prepared)
    }

    pub(crate) fn finish_feature_launch(&mut self, prepared: PreparedFeatureLaunch) -> Result<()> {
        if prepared.plan_mode && prepared.quick_plan {
            self.start_quick_plan_interview(prepared);
            return Ok(());
        }
        if prepared.plan_mode {
            self.start_plan_interview(prepared);
            return Ok(());
        }
        self.finish_feature_launch_without_interview(prepared)
    }

    pub(crate) fn finish_feature_launch_without_interview(
        &mut self,
        prepared: PreparedFeatureLaunch,
    ) -> Result<()> {
        self.finish_feature_launch_with_resource_approval(prepared, false)
    }

    /// Finish a launch whose resource confirmation has already been answered.
    /// The approved bit reaches the start primitive so the resumed operation
    /// cannot park again or fall back to the creation-time warning toast.
    pub(crate) fn finish_feature_launch_resource_approved(
        &mut self,
        prepared: PreparedFeatureLaunch,
    ) -> Result<()> {
        self.finish_feature_launch_with_resource_approval(prepared, true)
    }

    fn finish_feature_launch_with_resource_approval(
        &mut self,
        mut prepared: PreparedFeatureLaunch,
        resource_approved: bool,
    ) -> Result<()> {
        prepared.agent.ensure_container_support(
            self.store
                .find_project(&prepared.project_name)
                .is_some_and(|project| project.containerized),
        )?;
        prepared.design_review = self.effective_design_review(
            &prepared.project_name,
            &prepared.agent,
            prepared.design_review,
        );
        if let Some(selection) = &prepared.model_selection {
            self.ensure_agent_mode_supported(&prepared.agent, &prepared.mode)?;
            anyhow::ensure!(
                self.model_analysis_work
                    .launch_args
                    .as_ref()
                    .is_some_and(|v| v.feature_id == selection.feature_id),
                "selected model requires fresh launch validation"
            );
            anyhow::ensure!(
                prepared.agent == *selection.choice.harness(),
                "selected harness changed before launch"
            );
            let project = self
                .store
                .projects
                .iter()
                .find(|p| p.name == prepared.project_name)
                .ok_or_else(|| anyhow::anyhow!("target project was deleted"))?;
            if self
                .model_analysis_work
                .launch_args
                .as_ref()
                .is_some_and(|v| v.retry)
            {
                let expected_kind = match prepared.agent {
                    AgentKind::Claude => SessionKind::Claude,
                    AgentKind::Codex => SessionKind::Codex,
                    AgentKind::Opencode => SessionKind::Opencode,
                    AgentKind::Pi => SessionKind::Pi,
                    AgentKind::Antigravity => SessionKind::Antigravity,
                };
                anyhow::ensure!(
                    project.features.iter().any(|f| f.id == selection.feature_id
                        && f.workdir == prepared.workdir
                        && f.agent == prepared.agent
                        && f.sessions.first().is_some_and(|s| s.kind == expected_kind)),
                    "saved launch target was deleted or changed"
                );
            }
            anyhow::ensure!(
                project.id == selection.project_id
                    && project.repo == selection.repo
                    && self
                        .allowed_agents_for_repo(&project.repo)
                        .contains(&prepared.agent),
                "selected project or harness configuration changed before launch"
            );
        }
        // The feature row and its issue association are one store write. Keep
        // a snapshot so a failed write cannot leave a phantom in-memory row
        // that a retry would mistake for a successful creation.
        let store_before_write = self.store.clone();
        // Taken unconditionally so a seed left behind by an abandoned wizard
        // cannot leak into a later launch; only read below when this launch is
        // a non-plan TODO spawn.
        let todo_spawn_seed = self.pending_todo_spawn_prompt.take();
        let feature_name = prepared
            .feature_name
            .clone()
            .unwrap_or_else(|| prepared.branch.clone());

        let existing_pending = self
            .store
            .projects
            .iter()
            .position(|p| p.name == prepared.project_name)
            .and_then(|pi| {
                self.store.projects[pi]
                    .features
                    .iter()
                    .position(|f| {
                        prepared.model_selection.as_ref().map_or(
                            f.name == feature_name && f.pending_worktree_script,
                            |selection| f.id == selection.feature_id,
                        )
                    })
                    .map(|fi| (pi, fi))
            });

        // Captured explicitly rather than re-derived as "the last feature in
        // the project" below: the `existing_pending` branch can update a
        // feature anywhere in the vector, not only the last one, and another
        // feature may be appended to the project between here and any later
        // lookup.
        let finish_pending = |feature: &mut Feature| {
            feature.workdir = prepared.workdir.clone();
            feature.is_worktree = prepared.is_worktree;
            feature.mode = prepared.mode.clone();
            feature.set_review_mode(prepared.review);
            feature.set_design_review(prepared.design_review);
            feature.plan_mode = prepared.plan_mode;
            feature.agent = prepared.agent.clone();
            feature.enable_chrome = prepared.enable_chrome;
            feature.remote_control = prepared.remote_control;
            feature.issue_source = prepared.issue_source.clone();
            feature.pending_worktree_script = false;
        };
        // What to re-apply if the save below conflicts with another process:
        // the finishing touches to the pending row, or the whole new row.
        let mut new_feature: Option<Feature> = None;
        let target_feature_id = if let Some((pi, fi)) = existing_pending {
            let feature = self
                .store
                .projects
                .get_mut(pi)
                .and_then(|project| project.features.get_mut(fi));
            let target_feature_id = feature.as_ref().map(|feature| feature.id.clone());
            if let Some(feature) = feature {
                finish_pending(feature);
            }
            target_feature_id
        } else {
            let feature = Feature::new_for_project(
                &prepared.project_name,
                feature_name.clone(),
                prepared.branch.clone(),
                prepared.workdir.clone(),
                prepared.is_worktree,
                prepared.mode.clone(),
                prepared.review,
                prepared.plan_mode,
                prepared.agent.clone(),
                prepared.enable_chrome,
                prepared.remote_control,
            );

            let mut feature = feature;
            feature.set_review_mode(prepared.review);
            feature.set_design_review(prepared.design_review);
            if let Some(selection) = &prepared.model_selection {
                feature.id = selection.feature_id.clone();
            }
            feature.issue_source = prepared.issue_source.clone();
            Self::initialize_feature_sessions(
                &mut feature,
                prepared.create_terminal,
                Some(prepared.session_name.clone()),
            );
            let target_feature_id = feature.id.clone();
            new_feature = Some(feature.clone());
            self.store.add_feature(&prepared.project_name, feature);
            Some(target_feature_id)
        };

        // A conflict reloads the store from disk; re-apply this creation to
        // it by id instead of losing the row while its worktree stays behind.
        let saved = self.save_reapplying(|store| {
            let Some(id) = target_feature_id.as_deref() else {
                return true;
            };
            let Some(project) = store.find_project_mut(&prepared.project_name) else {
                return false;
            };
            if let Some(feature) = project.features.iter_mut().find(|f| f.id == id) {
                if new_feature.is_none() {
                    finish_pending(feature);
                }
                return true;
            }
            match &new_feature {
                Some(feature) => {
                    project.features.push(feature.clone());
                    true
                }
                // The pending row was removed elsewhere.
                None => false,
            }
        });
        match saved {
            Ok(ReapplyOutcome::Saved) => {}
            // The store now holds the other writer's state, without this row;
            // restoring the pre-write snapshot would put a stale store back
            // under the new version and clobber that writer on the next save.
            Ok(ReapplyOutcome::TargetGone) => anyhow::bail!(
                "feature was not saved: its project or pending row was removed elsewhere (any created worktree was kept)"
            ),
            Ok(ReapplyOutcome::Conflict) => {
                return Err(anyhow::anyhow!(SAVE_CONFLICT_MESSAGE).context(
                    "feature was not saved: another AMF process kept changing the workspace; retry creation (any created worktree was kept)",
                ));
            }
            Err(error) => {
                self.store = store_before_write;
                anyhow::bail!(
                    "feature was not saved; retry creation (any created worktree was kept): {error}"
                );
            }
        }
        if let Some(feature) = self
            .store
            .find_project(&prepared.project_name)
            .and_then(|project| {
                project
                    .features
                    .iter()
                    .find(|feature| feature.name == feature_name)
            })
        {
            self.log_info(
                "feature_create",
                format!(
                    "Created feature: {}",
                    Self::feature_audit_details(&prepared.project_name, feature)
                ),
            );
        }
        if let Some((pi, fi)) = target_feature_id.as_deref().and_then(|id| {
            self.store
                .projects
                .iter()
                .position(|p| p.name == prepared.project_name)
                .and_then(|pi| {
                    self.store.projects[pi]
                        .features
                        .iter()
                        .position(|f| f.id == id)
                        .map(|fi| (pi, fi))
                })
        }) {
            self.store.projects[pi].collapsed = false;
            self.selection = Selection::Feature(pi, fi);
            self.queue_issue_comment_for_feature(pi, fi);
        }

        self.mode = AppMode::Normal;

        let mut startup_prompt_persisted = false;
        if let Some(prompt) = prepared.startup_prompt.as_deref() {
            startup_prompt_persisted = self.persist_startup_prompt(&prepared.workdir, prompt);
        }

        let mut started = false;
        if let Some((pi, fi)) = target_feature_id.as_deref().and_then(|id| {
            self.store
                .projects
                .iter()
                .position(|p| p.name == prepared.project_name)
                .and_then(|pi| {
                    self.store.projects[pi]
                        .features
                        .iter()
                        .position(|f| f.id == id)
                        .map(|fi| (pi, fi))
                })
        }) {
            // Ordinary automation and creation paths cannot be parked mid-flow,
            // so they leave the feature stopped and explain how to start it.
            // An accepted plan can preserve its state in the resource dialog;
            // confirmation resumes here with approval already granted.
            started = resource_approved || self.autostart_allowed(&feature_name);
            if started {
                // `autostart_allowed` above is this path's gate.
                let mut created = false;
                let start = if prepared.model_selection.is_some() {
                    if self
                        .tmux
                        .session_exists(&self.store.projects[pi].features[fi].tmux_session)
                    {
                        anyhow::bail!(
                            "Selected settings require a fresh launch; stop the existing feature before retrying"
                        );
                    }
                    self.ensure_feature_running_tracking_creation(
                        pi,
                        fi,
                        &mut created,
                        StartIntent::Approved,
                    )
                } else {
                    self.ensure_feature_running(pi, fi, StartIntent::Approved)
                };
                if let Err(error) = start {
                    if created && prepared.model_selection.is_some() {
                        let session = self.store.projects[pi].features[fi].tmux_session.clone();
                        // Best effort: a failed cleanup must not replace the
                        // launch error the user needs to act on.
                        let _ = self.tmux.kill_session(&session);
                    }
                    let retry = if prepared.model_selection.is_some() {
                        "retry with r in model advice"
                    } else {
                        "retry with c"
                    };
                    anyhow::bail!(
                        "feature '{}' was saved but its agent did not start; {retry}: {error}",
                        feature_name
                    );
                }
            }
            self.save()?;
            if started {
                // A non-plan "start an agent in a new feature" spawn from a
                // TODO: link the row to this feature and seed its agent with the
                // TODO. The plan variant is handled by `resume_accepted_plan_launch`.
                if let Some(origin) = prepared.todo_origin.clone().filter(|_| !prepared.plan_mode) {
                    let prompt = todo_spawn_seed.unwrap_or_else(|| {
                        // The normal seed carries the TODO's notes as well as
                        // its title; only fall back to the title-only prompt
                        // when the TODO itself can no longer be found.
                        self.find_todo_by_id(&origin.todo_id)
                            .map(|todo| Self::todo_spawn_prompt(&todo))
                            .unwrap_or_else(|| {
                                format!(
                                    "Please address this TODO item for this feature:\n\n{}",
                                    origin.todo_title.trim()
                                )
                            })
                    });
                    return self.finish_todo_spawn_in_new_feature(&origin, pi, fi, prompt);
                }
                if let Some(prompt) = prepared.startup_prompt {
                    self.selection = Selection::Feature(pi, fi);
                    match self.enter_view_without_auto_compose() {
                        Ok(()) => match self.open_compose_seeded(prompt) {
                            Ok(()) => return Ok(()),
                            Err(error) => {
                                let notice = format!(
                                    "Feature '{}' started, but its prompt was not opened; {}: {error}",
                                    feature_name,
                                    Self::startup_prompt_fallback_note(startup_prompt_persisted)
                                );
                                self.log_warn("feature_create", notice.clone());
                                self.push_toast_warning(notice);
                                return Ok(());
                            }
                        },
                        Err(error) => {
                            let notice = format!(
                                "Feature '{}' started, but its prompt was not opened; {}: {error}",
                                feature_name,
                                Self::startup_prompt_fallback_note(startup_prompt_persisted)
                            );
                            self.log_warn("feature_create", notice.clone());
                            self.push_toast_warning(notice);
                            return Ok(());
                        }
                    }
                } else if prepared.steering_enabled {
                    self.open_startup_steering_prompt(pi, fi)?;
                    return Ok(());
                }
            }
        }

        if !started {
            // `autostart_allowed` already reported why. The feature still
            // exists, so a non-plan TODO spawn should at least link its row to
            // it — the agent seed waits until the user starts the feature.
            if let Some(origin) = prepared
                .todo_origin
                .as_ref()
                .filter(|_| !prepared.plan_mode)
            {
                match target_feature_id.clone() {
                    Some(feature_id) => {
                        if let Some(db) = self.db.as_ref()
                            && let Err(e) = db.set_todo_linked_feature(&origin.todo_id, &feature_id)
                        {
                            self.log_warn(
                                "todos",
                                format!("created feature for TODO but couldn't link it: {e}"),
                            );
                        }
                    }
                    None => self.log_warn(
                        "todos",
                        "created feature for TODO but couldn't locate it to link".to_string(),
                    ),
                }
            }
            return Ok(());
        }

        match prepared.hook_succeeded {
            Some(true) => {
                self.message = Some(format!(
                    "Created and started feature '{}' (hook succeeded)",
                    prepared.branch
                ));
            }
            Some(false) => {
                self.report_logged_error(
                    "hooks",
                    format!(
                        "Created and started feature '{}' but worktree hook failed",
                        prepared.branch
                    ),
                );
            }
            None => {
                self.message = Some(format!("Created and started feature '{}'", prepared.branch));
            }
        }

        Ok(())
    }

    pub(crate) fn initialize_feature_sessions(
        feature: &mut Feature,
        create_terminal: bool,
        session_name: Option<String>,
    ) {
        if !feature.sessions.is_empty() {
            return;
        }

        let session_kind = match feature.agent {
            AgentKind::Claude => SessionKind::Claude,
            AgentKind::Opencode => SessionKind::Opencode,
            AgentKind::Codex => SessionKind::Codex,
            AgentKind::Pi => SessionKind::Pi,
            AgentKind::Antigravity => SessionKind::Antigravity,
        };
        if let Some(session_name) = session_name {
            feature.add_session_named(session_kind, session_name);
        } else {
            feature.add_session(session_kind);
        }
        if create_terminal {
            feature.add_session(SessionKind::Terminal);
        }
    }

    pub(crate) fn persist_startup_prompt(
        &mut self,
        workdir: &std::path::Path,
        prompt: &str,
    ) -> bool {
        let claude_dir = workdir.join(".claude");
        if let Err(err) = std::fs::create_dir_all(&claude_dir) {
            self.log_warn(
                "steering",
                format!("Failed to create .claude dir for startup prompt: {err}"),
            );
            return false;
        }

        let path = claude_dir.join("latest-prompt.txt");
        if let Err(err) = std::fs::write(&path, prompt) {
            self.log_warn(
                "steering",
                format!(
                    "Failed to persist startup prompt at {}: {err}",
                    path.display()
                ),
            );
            return false;
        }
        true
    }

    fn startup_prompt_fallback_note(persisted: bool) -> &'static str {
        if persisted {
            "it was saved to .claude/latest-prompt.txt"
        } else {
            "it could not be saved to .claude/latest-prompt.txt either; the prompt has been lost"
        }
    }

    pub fn open_startup_steering_prompt(&mut self, pi: usize, fi: usize) -> Result<()> {
        self.selection = Selection::Feature(pi, fi);
        self.enter_view_without_auto_compose()?;

        let view = match std::mem::replace(&mut self.mode, AppMode::Normal) {
            AppMode::Viewing(view) => view,
            other => {
                self.mode = other;
                return Ok(());
            }
        };

        let workdir = self.store.projects[pi].features[fi].workdir.clone();
        self.mode = AppMode::SteeringPrompt(SteeringPromptState::new(view, workdir, String::new()));
        self.message =
            Some("Agent started. Write the steering prompt, then press Tab to inject.".into());

        Ok(())
    }

    pub fn open_steering_prompt_from_view(&mut self) -> Result<()> {
        let view = match std::mem::replace(&mut self.mode, AppMode::Normal) {
            AppMode::Viewing(view) => view,
            other => {
                self.mode = other;
                return Ok(());
            }
        };

        let workdir = self
            .store
            .projects
            .iter()
            .find(|project| project.name == view.project_name)
            .and_then(|project| {
                project
                    .features
                    .iter()
                    .find(|feature| feature.name == view.feature_name)
            })
            .map(|feature| feature.workdir.clone());

        let Some(workdir) = workdir else {
            self.mode = AppMode::Viewing(view);
            self.message = Some("Error: Could not resolve feature workdir".into());
            return Ok(());
        };

        let prompt = read_latest_prompt(&workdir).unwrap_or_default();
        let has_existing_prompt = !prompt.is_empty();

        self.mode = AppMode::SteeringPrompt(SteeringPromptState::new(view, workdir, prompt));
        self.message = Some(if has_existing_prompt {
            "Edit the steering prompt, then press Tab to inject.".into()
        } else {
            "Write the steering prompt, then press Tab to inject.".into()
        });

        Ok(())
    }

    pub fn cancel_steering_prompt(&mut self) {
        let view = match std::mem::replace(&mut self.mode, AppMode::Normal) {
            AppMode::SteeringPrompt(state) => state.view,
            other => {
                self.mode = other;
                return;
            }
        };

        self.mode = AppMode::Viewing(view);
        self.message = Some("Steering prompt closed".into());
    }

    pub fn submit_steering_prompt(&mut self) -> Result<()> {
        let state = match std::mem::replace(&mut self.mode, AppMode::Normal) {
            AppMode::SteeringPrompt(state) => state,
            other => {
                self.mode = other;
                return Ok(());
            }
        };

        let prompt = state.editor.text().trim().to_string();
        if prompt.is_empty() {
            self.mode = AppMode::SteeringPrompt(state);
            self.message = Some("Task prompt cannot be empty".into());
            return Ok(());
        }

        self.persist_startup_prompt(&state.workdir, &prompt);
        self.tmux
            .paste_text(&state.view.session, &state.view.window, &prompt)?;
        self.tmux
            .send_key_name(&state.view.session, &state.view.window, "Enter")?;

        self.mode = AppMode::Viewing(state.view);
        self.message = Some("Injected steering prompt".into());
        Ok(())
    }

    /// Bring `(pi, fi)`'s tmux session up, launching its saved agent
    /// harnesses.
    ///
    /// This is where every "start a feature" route converges, so it is where
    /// the resource gate lives: `intent` says what to do if the machine is
    /// already loaded. A call that finds the session already running launches
    /// nothing and is never gated.
    pub(crate) fn ensure_feature_running(
        &mut self,
        pi: usize,
        fi: usize,
        intent: StartIntent,
    ) -> Result<Started> {
        self.ensure_feature_running_with_launch_override(pi, fi, None, false, None, intent)
    }

    /// [`Self::ensure_feature_running`], launching `session_id` on purpose
    /// (the row the user pressed start on): it runs even if it was stopped
    /// individually, and `max_agent_autostart_sessions` never skips its agent.
    /// Its stop flag is cleared only once the start really proceeds, so a
    /// parked or already-running start leaves it as it was.
    pub(crate) fn ensure_feature_running_with_target(
        &mut self,
        pi: usize,
        fi: usize,
        session_id: Option<&str>,
        intent: StartIntent,
    ) -> Result<Started> {
        let target = session_id.map(|session_id| LaunchTarget {
            session_id: session_id.to_string(),
            resume: None,
        });
        self.ensure_feature_running_with_launch_override(pi, fi, target, false, None, intent)
    }

    /// Start a stopped feature for one session's recovery.
    pub(crate) fn ensure_feature_running_for_recovery(
        &mut self,
        pi: usize,
        fi: usize,
        launch: RecoveryLaunch,
        created_session: &mut bool,
        intent: StartIntent,
    ) -> Result<Started> {
        self.ensure_feature_running_with_launch_override(
            pi,
            fi,
            Some(LaunchTarget {
                session_id: launch.session_id,
                resume: Some(launch.resume_id),
            }),
            launch.only_this_agent,
            Some(created_session),
            intent,
        )
    }

    pub(crate) fn ensure_feature_running_tracking_creation(
        &mut self,
        pi: usize,
        fi: usize,
        created_session: &mut bool,
        intent: StartIntent,
    ) -> Result<Started> {
        self.ensure_feature_running_with_launch_override(
            pi,
            fi,
            None,
            false,
            Some(created_session),
            intent,
        )
    }

    fn ensure_feature_running_with_launch_override(
        &mut self,
        pi: usize,
        fi: usize,
        launch_override: Option<LaunchTarget>,
        only_launch_target_agent: bool,
        created_session: Option<&mut bool>,
        intent: StartIntent,
    ) -> Result<Started> {
        let analyzer_args = self
            .model_analysis_work
            .launch_args
            .as_ref()
            .filter(|launch| {
                self.store
                    .projects
                    .get(pi)
                    .and_then(|p| p.features.get(fi))
                    .is_some_and(|f| f.id == launch.feature_id)
            })
            .map(|launch| launch.args.clone())
            .unwrap_or_default();
        self.disambiguate_feature_tmux_session(pi, fi)?;
        // After any rename above: the registry is keyed by tmux session name.
        self.sync_sandbox_registry();
        // Ask before any of the setup below runs, and only when this call will
        // really start something: an already-running session means the harness
        // is already counted, and re-entering its feature must not prompt.
        let existing_session = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .map(|feature| feature.tmux_session.clone());
        let already_running = existing_session
            .as_deref()
            .is_some_and(|session| self.tmux.session_exists(session));
        // Before the gate: a start that cannot succeed must not ask first.
        if !already_running
            && let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi))
        {
            ensure_workdir_present(feature)?;
            if self.store.projects[pi].containerized {
                feature.agent.ensure_container_support(true)?;
                let target = launch_override
                    .as_ref()
                    .map(|target| target.session_id.as_str());
                let all_windows_stopped = feature.sessions_to_start().next().is_none();
                if feature.sessions.iter().any(|session| {
                    session.kind == SessionKind::Antigravity
                        && (target == Some(session.id.as_str())
                            || (!only_launch_target_agent
                                && (session.runs_with_feature() || all_windows_stopped)))
                }) {
                    AgentKind::Antigravity.ensure_container_support(true)?;
                }
            }
        }
        if !already_running && self.gate_launch(intent) == Started::Parked {
            return Ok(Started::Parked);
        }

        let repo = self.store.projects[pi].repo.clone();
        let containerized = self.store.projects[pi].containerized;
        let viewport = self.view_pane_viewport();
        let (agent, mode) = match self.store.projects.get(pi).and_then(|p| p.features.get(fi)) {
            Some(feature) => (feature.agent.clone(), feature.mode.clone()),
            None => return Ok(Started::Yes),
        };
        self.ensure_agent_mode_supported(&agent, &mode)?;
        // Resolve before the mutable borrow of `feature` below.
        let rc_allowed = self.remote_control_allowed();
        let mut screenshot_owners = std::collections::HashMap::new();
        if !already_running {
            for session in &self.store.projects[pi].features[fi].sessions {
                if matches!(session.kind, SessionKind::Claude | SessionKind::Codex)
                    && let Some(owner) = self.screenshot_owner(pi, fi, &session.id)?
                {
                    screenshot_owners.insert(session.id.clone(), owner);
                }
            }
        }
        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => return Ok(Started::Yes),
        };

        for agent in &feature_harnesses(feature) {
            if containerized && !agent.supports_containerized() {
                continue;
            }
            ensure_notification_hooks(
                &feature.workdir,
                &repo,
                &feature.mode,
                agent,
                feature.is_worktree,
            );
        }
        ensure_feature_review_instructions(&feature.workdir, feature, containerized);
        ensure_plan_mode_instructions(&feature.workdir, &feature.agent, feature.plan_mode);

        Self::initialize_feature_sessions(feature, false, None);

        if already_running {
            return Ok(Started::Yes);
        }

        feature.prepare_sessions_for_start(
            launch_override
                .as_ref()
                .map(|target| target.session_id.as_str()),
        );
        // A per-tab recovery leaves the feature's other agents windowless (not
        // an idle shell), so they read as stopped until each is recovered.
        let held_back = |session: &crate::project::FeatureSession| {
            only_launch_target_agent
                && session.kind.is_agent_harness()
                && launch_override
                    .as_ref()
                    .is_some_and(|target| target.session_id != session.id)
        };
        let first_window = feature
            .sessions_to_start()
            .find(|session| !held_back(session))
            .map(|session| session.tmux_window.as_str())
            .or_else(|| feature.first_start_window())
            .unwrap_or(&feature.sessions[0].tmux_window)
            .to_string();

        self.tmux.create_session_with_window(
            &feature.tmux_session,
            &first_window,
            &feature.workdir,
        )?;
        if let Some(created_session) = created_session {
            *created_session = true;
        }
        // Running again: a later disappearance is no longer an expected stop.
        self.user_stopped_features.remove(&feature.id);
        self.tmux
            .set_session_env(&feature.tmux_session, "AMF_SESSION", &feature.tmux_session)?;

        // Sessions stopped individually stay stopped: no window, no harness.
        for session in feature
            .sessions_to_start()
            .filter(|session| session.tmux_window != first_window && !held_back(session))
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
            .filter(|session| !held_back(session))
            .map(|session| session.tmux_window.clone())
            .collect();
        App::resize_session_windows_for_viewport(
            self.tmux.as_ref(),
            viewport,
            &tmux_session,
            &windows,
        )?;

        // Remote Control requires claude.ai OAuth and is incompatible with
        // z.ai / third-party provider sessions and pre-v2.1.51 Claude Code.
        // Suppress the flag when it can't be used.
        let use_remote_control = feature.remote_control && rc_allowed;
        let launch_opts = LaunchOpts {
            enable_chrome: feature.enable_chrome,
            remote_control: use_remote_control,
            session_name: if use_remote_control {
                Some(feature.name.clone())
            } else {
                None
            },
        };
        let extra_args: Vec<String> = feature.mode.cli_flags(launch_opts);
        let max_agent_autostart_sessions = self.config.max_agent_autostart_sessions;
        let unlimited_agent_autostart = max_agent_autostart_sessions == 0;
        let mut launched_agent_sessions = 0usize;
        for session in feature.sessions_to_start() {
            if !analyzer_args.is_empty()
                && session.kind.is_agent_harness()
                && session.id != feature.sessions[0].id
            {
                continue;
            }
            let launch_target = launch_override
                .as_ref()
                .filter(|target| target.session_id == session.id);
            let is_launch_target = launch_target.is_some();
            // `Some` only for a target launched on a chosen conversation;
            // everything else resumes as saved.
            let resume_override = launch_target.and_then(|target| target.resume.clone());

            if held_back(session) {
                continue;
            }

            if session.kind.is_agent_harness()
                && !is_launch_target
                && !unlimited_agent_autostart
                && launched_agent_sessions >= max_agent_autostart_sessions
            {
                crate::debug::log_to_file(
                    crate::debug::LogLevel::Info,
                    "feature_start",
                    &format!(
                        "Skipped auto-launch for saved agent session '{}' ({}) in {}; max_agent_autostart_sessions={}",
                        session.label,
                        session.tmux_window,
                        feature.tmux_session,
                        max_agent_autostart_sessions
                    ),
                );
                continue;
            }

            if session.kind.is_agent_harness()
                && session.command.is_some()
                && resume_override
                    .as_ref()
                    .is_none_or(|resume| resume.is_none())
            {
                let mut args = crate::custom_agent::launch_args(
                    session,
                    &feature.workdir,
                    &feature.mode,
                    extra_args.clone(),
                );
                args.extend(analyzer_args.clone());
                if let Some(owner) = screenshot_owners.get(&session.id) {
                    args = super::screenshots::launch_args(
                        owner,
                        session.kind == SessionKind::Claude,
                        args,
                    )?;
                }
                crate::custom_agent::launch(
                    self.tmux.as_ref(),
                    &feature.tmux_session,
                    &feature.workdir,
                    session,
                    args,
                )?;
                launched_agent_sessions += 1;
                continue;
            }

            match session.kind {
                SessionKind::Claude => {
                    launched_agent_sessions += 1;
                    let resume_id =
                        resume_override.unwrap_or_else(|| session.claude_session_id.clone());
                    self.tmux.launch_claude(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                        resume_id,
                        {
                            let mut args = extra_args.clone();
                            args.extend(analyzer_args.clone());
                            if let Some(owner) = screenshot_owners.get(&session.id) {
                                super::screenshots::launch_args(owner, true, args)?
                            } else {
                                args
                            }
                        },
                    )?;
                }
                SessionKind::Opencode => {
                    launched_agent_sessions += 1;
                    if let Some(resume_id) = resume_override {
                        self.tmux.launch_opencode_with_session(
                            &feature.tmux_session,
                            &session.tmux_window,
                            &session.id,
                            resume_id,
                        )?;
                    } else {
                        self.tmux.launch_opencode(
                            &feature.tmux_session,
                            &session.tmux_window,
                            &session.id,
                        )?;
                    }
                }
                SessionKind::Codex => {
                    launched_agent_sessions += 1;
                    let mut codex_args =
                        crate::codex_config::launch_override_args(&feature.workdir, &feature.mode);
                    codex_args.extend(analyzer_args.clone());
                    // In vibeless mode, launch a diff-review watcher alongside
                    // Codex so each file change can be approved/rejected via
                    // the AMF popup.
                    let watcher_path =
                        crate::project::amf_config_dir().join("codex-diff-review.sh");
                    if matches!(feature.mode, crate::project::VibeMode::Vibeless)
                        && watcher_path.exists()
                    {
                        let cmd = format!(
                            "{} {} {} &",
                            TmuxManager::shell_env_prefix(&[(
                                "AMF_SESSION",
                                &feature.tmux_session
                            )]),
                            watcher_path.display(),
                            feature.workdir.display()
                        );
                        self.tmux.run_shell_command(
                            &feature.tmux_session,
                            &session.tmux_window,
                            &cmd,
                        )?;
                    }
                    self.tmux.launch_codex(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                        resume_override.flatten(),
                        if let Some(owner) = screenshot_owners.get(&session.id) {
                            super::screenshots::launch_args(owner, false, codex_args)?
                        } else {
                            codex_args
                        },
                    )?;
                }
                SessionKind::Pi => {
                    launched_agent_sessions += 1;
                    self.tmux.launch_pi(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                    )?;
                }
                SessionKind::Antigravity => {
                    launched_agent_sessions += 1;
                    let mut args = crate::antigravity::launch_args(&feature.workdir, &feature.mode);
                    // `--model <base> [--effort <level>]` from a model pick.
                    args.extend(analyzer_args.clone());
                    self.tmux.launch_antigravity(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &session.id,
                        resume_override
                            .unwrap_or_else(|| super::session_ops::persisted_resume_id(session)),
                        args,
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
                    // Run pre_check before launching
                    if let Some(ref check) = session.pre_check
                        && !check.is_empty()
                    {
                        let ok = std::process::Command::new("bash")
                            .arg("-c")
                            .arg(check)
                            .current_dir(&feature.workdir)
                            .output()
                            .map(|o| o.status.success())
                            .unwrap_or(false);
                        if !ok {
                            // Skip this session silently
                            // on restart; the tmux window
                            // will show a shell prompt.
                            continue;
                        }
                    }
                    let status_dir =
                        crate::extension::generated_amf_subdir(&feature.workdir, "session-status");
                    let session_id = session.id.clone();
                    let status_dir_str = status_dir.to_string_lossy().into_owned();
                    let env_prefix = TmuxManager::shell_env_prefix(&[
                        ("AMF_SESSION_ID", &session_id),
                        ("AMF_STATUS_DIR", &status_dir_str),
                    ]);
                    let shell_cmd = if let Some(ref cmd) = session.command {
                        format!("{} bash -c '{}'", env_prefix, cmd.replace('\'', "'\\''"),)
                    } else {
                        env_prefix
                    };
                    self.tmux.run_shell_command(
                        &feature.tmux_session,
                        &session.tmux_window,
                        &shell_cmd,
                    )?;
                }
                // Native overlay, no tmux window to launch.
                SessionKind::Todos => {}
            }
        }

        self.tmux
            .select_window(&feature.tmux_session, &first_window)?;

        feature.status = ProjectStatus::Idle;
        feature.touch();

        Ok(Started::Yes)
    }

    pub fn start_feature(&mut self) -> Result<()> {
        let (pi, fi) = match &self.selection {
            Selection::Feature(pi, fi) | Selection::Session(pi, fi, _) => (*pi, *fi),
            _ => return Ok(()),
        };

        if self.block_if_feature_pending_worktree_script(pi, fi) {
            return Ok(());
        }

        let status = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .map(|f| f.status.clone());

        if status != Some(ProjectStatus::Stopped) {
            // The feature is up, but the selected *session* may have been
            // stopped individually (`x` on a session that wasn't the
            // feature's only one) — that session's window can still be
            // brought back on its own.
            if let Selection::Session(pi, fi, si) = self.selection
                && self.restart_stopped_session_window(pi, fi, si)?
            {
                return Ok(());
            }

            if let Some(name) = self
                .store
                .projects
                .get(pi)
                .and_then(|p| p.features.get(fi))
                .map(|f| f.name.clone())
            {
                self.message = Some(format!("Error: '{}' is already running", name));
            }
            return Ok(());
        }

        // Starting a feature launches its agent harness, so it goes through
        // the resource gate. A tripped gate parks the start in a confirmation
        // dialog that replays `begin_start_feature` on confirm.
        if self.gate_start(PendingStart::Feature { pi, fi }) {
            return Ok(());
        }

        self.begin_start_feature(pi, fi)
    }

    /// Start a feature that has already cleared the resource gate: runs the
    /// `on_start` hook (prompting first when it has a prompt) and brings the
    /// tmux session up.
    pub(crate) fn begin_start_feature(&mut self, pi: usize, fi: usize) -> Result<()> {
        // `c` on a session row starts that session with its feature, even
        // one stopped individually. The selection is still the row here when
        // this replays from the resource confirmation. Its stop flag is left
        // alone until the start proceeds, so cancelling the `on_start` picker
        // below keeps the stop.
        let target = match self.selection {
            Selection::Session(spi, sfi, si) if (spi, sfi) == (pi, fi) => {
                self.session_id_at(pi, fi, si)
            }
            _ => None,
        };

        // If on_start has a prompt, show the picker first.
        let on_start = self.active_extension.lifecycle_hooks.on_start.clone();
        if let Some(ref cfg) = on_start
            && let Some(prompt) = cfg.prompt()
        {
            let workdir = self
                .store
                .projects
                .get(pi)
                .and_then(|p| p.features.get(fi))
                .map(|f| f.workdir.clone())
                .unwrap_or_default();
            self.start_hook_prompt(
                cfg.script().to_string(),
                workdir,
                prompt.title.clone(),
                prompt.options.clone(),
                HookNext::StartFeature {
                    pi,
                    fi,
                    session_id: target,
                },
            );
            return Ok(());
        }

        // `start_feature` gated this start before parking or proceeding.
        self.ensure_feature_running_with_target(pi, fi, target.as_deref(), StartIntent::Approved)?;

        // Fire on_start lifecycle hook (plain script) if configured.
        if let Some(ref cfg) = on_start {
            let workdir = self
                .store
                .projects
                .get(pi)
                .and_then(|p| p.features.get(fi))
                .map(|f| f.workdir.clone())
                .unwrap_or_default();
            self.run_lifecycle_hook(cfg.script(), &workdir, None);
        }

        let name = self.store.projects[pi].features[fi].name.clone();
        self.save()?;
        self.message = Some(format!("Started '{}'", name));

        Ok(())
    }

    /// Inner start logic called after a hook prompt is confirmed. The gate
    /// ran back in `start_feature`, before the prompt was raised.
    /// `session_id` is the session row the start was requested from, if any.
    pub fn do_start_feature(
        &mut self,
        pi: usize,
        fi: usize,
        session_id: Option<&str>,
    ) -> Result<()> {
        self.ensure_feature_running_with_target(pi, fi, session_id, StartIntent::Approved)?;
        let name = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .map(|f| f.name.clone())
            .unwrap_or_default();
        self.save()?;
        self.message = Some(format!("Started '{}'", name));
        Ok(())
    }

    pub fn stop_feature(&mut self) -> Result<()> {
        let (pi, fi) = match &self.selection {
            Selection::Feature(pi, fi) | Selection::Session(pi, fi, _) => (*pi, *fi),
            _ => return Ok(()),
        };

        if self.block_if_feature_pending_worktree_script(pi, fi) {
            return Ok(());
        }

        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => return Ok(()),
        };

        if feature.status == ProjectStatus::Stopped {
            self.message = Some(format!("Error: '{}' is already stopped", feature.name));
            return Ok(());
        }

        // Fire on_stop lifecycle hook before killing session.
        // Clone hook and workdir data before mutable borrow.
        let on_stop_hook = self.active_extension.lifecycle_hooks.on_stop.clone();
        let workdir_for_hook = feature.workdir.clone();

        // If on_stop has a prompt, show the picker first.
        if let Some(ref cfg) = on_stop_hook
            && let Some(prompt) = cfg.prompt()
        {
            self.start_hook_prompt(
                cfg.script().to_string(),
                workdir_for_hook,
                prompt.title.clone(),
                prompt.options.clone(),
                HookNext::StopFeature { pi, fi },
            );
            return Ok(());
        }

        if let Some(ref cfg) = on_stop_hook {
            self.run_lifecycle_hook(cfg.script(), &workdir_for_hook, None);
        }

        self.do_stop_feature(pi, fi)?;

        Ok(())
    }

    /// Inner stop logic called after a hook prompt is confirmed.
    pub fn do_stop_feature(&mut self, pi: usize, fi: usize) -> Result<()> {
        self.stop_feature_reporting(pi, fi).map(|_| ())
    }

    /// [`Self::do_stop_feature`], returning what editor cleanup did:
    /// `None` when `kill_editor_on_stop` is off (no editor was examined) or
    /// the feature no longer exists, otherwise the full killed/skipped/pending
    /// report, which the status line only summarizes. The stop itself is the
    /// same one path either way.
    pub(crate) fn stop_feature_reporting(
        &mut self,
        pi: usize,
        fi: usize,
    ) -> Result<Option<crate::app::editor_ops::EditorKillReport>> {
        // Run on_stop for custom sessions before killing tmux.
        if let Some(feature) = self.store.projects.get(pi).and_then(|p| p.features.get(fi)) {
            Self::run_custom_session_on_stop(feature, self.db.as_ref());
        }

        let (tmux_session, workdir, agent) =
            match self.store.projects.get(pi).and_then(|p| p.features.get(fi)) {
                Some(f) => (f.tmux_session.clone(), f.workdir.clone(), f.agent.clone()),
                None => return Ok(None),
            };

        self.tmux.kill_session(&tmux_session)?;
        ensure_plan_mode_instructions(&workdir, &agent, false);

        let feature = match self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            Some(f) => f,
            None => return Ok(None),
        };
        for session in &feature.sessions {
            self.antigravity_tool_calls.remove(&session.id);
            self.ipc_thinking_feature_sessions.remove(&session.id);
            self.ipc_tool_feature_sessions.remove(&session.id);
        }
        feature.status = ProjectStatus::Stopped;
        let name = feature.name.clone();
        let feature_id = feature.id.clone();
        // Remember that this stop was deliberate so reopening a saved agent
        // pane restarts and resumes in one keypress instead of asking whether
        // the session was lost.
        self.user_stopped_features.insert(feature_id.clone());
        self.clear_sidebar_state_for_session(&tmux_session);

        // The tmux session is gone, but the editor AMF opened for this feature
        // is not in tmux — and neither are the language servers under it, which
        // are the heaviest thing the feature was holding.
        let editor_report = self
            .config
            .kill_editor_on_stop
            .then(|| self.kill_tracked_editors(&feature_id));

        self.save()?;
        self.message = Some(
            match editor_report.as_ref().and_then(|report| report.summary()) {
                Some(detail) => format!("Stopped '{}' - {}", name, detail),
                None => format!("Stopped '{}'", name),
            },
        );

        Ok(editor_report)
    }

    /// Run on_stop commands for all custom sessions in a
    /// feature and clean up their status files and DB rows. Fire-and-forget.
    fn run_custom_session_on_stop(feature: &Feature, db: Option<&crate::db::AmfDb>) {
        use crate::project::SessionKind;

        let status_dir = feature.workdir.join(".amf").join("session-status");

        for session in &feature.sessions {
            if session.kind != SessionKind::Custom
                && session.command.is_none()
                && session.on_stop.is_none()
            {
                continue;
            }
            if let Some(ref cmd) = session.on_stop {
                let _ = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(cmd)
                    .current_dir(&feature.workdir)
                    .env("AMF_SESSION_ID", &session.id)
                    .env("AMF_STATUS_DIR", &status_dir)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
            }
            let _ = std::fs::remove_file(status_dir.join(format!("{}.txt", session.id)));
            if let Some(db) = db {
                let _ = db.delete_session_status(&session.id);
            }
        }
    }

    pub fn delete_feature(&mut self) -> Result<()> {
        let (project_name, feature_name) = match &self.mode {
            AppMode::DeletingFeature(pn, fn_) => (pn.clone(), fn_.clone()),
            _ => return Ok(()),
        };

        let feature_id = self
            .store
            .find_project(&project_name)
            .and_then(|project| {
                project
                    .features
                    .iter()
                    .find(|feature| feature.name == feature_name)
            })
            .map(|feature| feature.id.clone());
        if feature_id
            .as_deref()
            .is_some_and(|id| self.paused_plan_interview_belongs_to_feature(id))
        {
            self.mode = AppMode::Normal;
            self.message = Some(
                "Resume or finish the parked plan interview before deleting its feature".into(),
            );
            return Ok(());
        }

        // Deleting the worktree takes its TODO list with it, so unfinished
        // work in that list is settled before anything destructive runs. The
        // prompt is blocking: nothing is killed or removed until it is
        // answered, and cancelling leaves the feature intact.
        if let Some(disposition) = self.pending_todo_disposition(&project_name, &feature_name) {
            self.mode = AppMode::TodoDeleteDisposition(disposition);
            return Ok(());
        }

        let (tmux_session, is_worktree, repo, workdir, agent, audit_details) = if let Some(project) =
            self.store.find_project(&project_name)
            && let Some(feature) = project.features.iter().find(|f| f.name == feature_name)
        {
            // Run on_stop for custom sessions before killing.
            Self::run_custom_session_on_stop(feature, self.db.as_ref());
            (
                feature.tmux_session.clone(),
                feature.is_worktree,
                project.repo.clone(),
                feature.workdir.clone(),
                feature.agent.clone(),
                Self::feature_audit_details(&project_name, feature),
            )
        } else {
            return Ok(());
        };

        self.log_info(
            "feature_delete",
            format!("Delete requested: {}", audit_details),
        );
        ensure_plan_mode_instructions(&workdir, &agent, false);

        let spawned = TmuxManager::spawn_kill_session(&tmux_session)?;
        let (child, output_rx) = match spawned {
            Some(spawned) => (Some(spawned.child), Some(spawned.output_rx)),
            None => (None, None),
        };

        self.mode = AppMode::DeletingFeatureInProgress(DeletingFeatureState {
            project_name,
            feature_name,
            tmux_session,
            is_worktree,
            repo,
            workdir,
            stage: DeleteStage::KillingTmux,
            child,
            output: String::new(),
            output_rx,
            error: None,
        });

        Ok(())
    }

    pub fn poll_deleting_feature(&mut self) -> Result<()> {
        let state = match &mut self.mode {
            AppMode::DeletingFeatureInProgress(s) => s,
            _ => return Ok(()),
        };

        if let Some(ref rx) = state.output_rx {
            Self::drain_background_command_output(&mut state.output, rx);
        }

        if let Some(ref mut child) = state.child {
            let stage = state.stage;
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success()
                        && !Self::delete_failure_is_recoverable(stage, &state.output)
                    {
                        state.error = Some(Self::background_command_error(
                            stage,
                            status.code(),
                            &state.output,
                        ));
                    }
                    state.child = None;
                    state.output_rx = None;
                }
                Ok(None) => return Ok(()),
                Err(e) => {
                    state.error = Some(e.to_string());
                    state.child = None;
                    state.output_rx = None;
                }
            }
        }

        match state.stage {
            DeleteStage::KillingTmux => {
                if state.error.is_some() {
                    state.stage = DeleteStage::Completed;
                } else if state.is_worktree {
                    match WorktreeManager::spawn_remove(&state.repo, &state.workdir) {
                        Ok(spawned) => {
                            state.child = Some(spawned.child);
                            state.output.clear();
                            state.output_rx = Some(spawned.output_rx);
                            state.stage = DeleteStage::RemovingWorktree;
                        }
                        Err(e) => {
                            state.error = Some(e.to_string());
                        }
                    }
                } else {
                    state.stage = DeleteStage::Completed;
                }
            }
            DeleteStage::RemovingWorktree => {
                state.stage = DeleteStage::Completed;
            }
            DeleteStage::Completed => {}
        }

        Ok(())
    }

    pub fn complete_deleting_feature(&mut self) -> Result<()> {
        let (
            project_name,
            feature_name,
            tmux_session,
            repo,
            workdir,
            is_worktree,
            feature_identity,
            had_error,
            error_msg,
        ) = {
            match &self.mode {
                AppMode::DeletingFeatureInProgress(s) => (
                    s.project_name.clone(),
                    s.feature_name.clone(),
                    s.tmux_session.clone(),
                    s.repo.clone(),
                    s.workdir.clone(),
                    s.is_worktree,
                    self.store
                        .find_project(&s.project_name)
                        .and_then(|project| {
                            project
                                .features
                                .iter()
                                .find(|feature| feature.name == s.feature_name)
                                .map(|feature| (feature.id.clone(), feature.branch.clone()))
                        }),
                    s.error.is_some(),
                    s.error.clone(),
                ),
                _ => return Ok(()),
            }
        };

        if had_error {
            self.mode = AppMode::Normal;
            self.report_logged_error(
                "feature_delete",
                format!(
                    "Could not delete feature '{}': {}",
                    feature_name,
                    error_msg.unwrap_or_else(|| "Unknown error".to_string())
                ),
            );
            return Ok(());
        }

        if is_worktree {
            self.screenshot_worktree_deleted(&workdir)?;
        }
        let feature_id = feature_identity.as_ref().map(|(id, _)| id.clone());
        self.clear_sidebar_state_for_session(&tmux_session);
        if let Some(feature_id) = feature_id.as_deref() {
            // The worktree is going away, so an editor still open on it is
            // worth closing rather than leaving pointed at a deleted path.
            if self.config.kill_editor_on_stop {
                self.kill_tracked_editors(feature_id);
            }
            if let Some(db) = self.db.as_ref() {
                let _ = db.delete_feature_statuses(feature_id);
                let _ = db.delete_launched_editors_for_feature(feature_id);
            }
        }
        // Keyed by workdir, not feature id, since that is how a stashed
        // prompt is filed and recalled; unconditional so it fires whether or
        // not the feature had a live worktree todo list to dispose of.
        if let Some(db) = self.db.as_ref() {
            let _ = db.delete_unsent_prompts_for_workdir(&workdir);
        }
        if let Some((feature_id, branch)) = feature_identity.as_ref() {
            self.clear_pr_association_for_deleted_feature(feature_id, &repo, branch);
        }
        self.delete_plan_interviews_for_deleted_feature(&project_name, &feature_name, &feature_id);
        self.clear_todo_links_to_deleted_feature(feature_id.as_deref());
        self.store.remove_feature(&project_name, &feature_name);
        self.save()?;

        if let Some(pi) = self
            .store
            .projects
            .iter()
            .position(|p| p.name == project_name)
        {
            self.selection = Selection::Project(pi);
        }

        // If this feature hosted the project's TODO list, decide the list's
        // fate: silently drop it when no features remain, or open a re-home /
        // delete prompt when siblings survive.
        if self.handle_todos_host_feature_deleted(
            &project_name,
            &feature_name,
            feature_id.as_deref(),
        ) {
            return Ok(());
        }

        self.mode = AppMode::Normal;
        self.message = Some(format!("Deleted feature '{}'", feature_name));
        Ok(())
    }

    pub fn cancel_deleting_feature(&mut self) {
        self.mode = AppMode::Normal;
    }

    pub fn hide_deleting_feature(&mut self) {
        if let AppMode::DeletingFeatureInProgress(state) =
            std::mem::replace(&mut self.mode, AppMode::Normal)
        {
            let key = state.key();
            let bg = BackgroundDeletion::from_deleting_state(state);
            self.background_deletions.insert(key, bg);
            self.message = Some("Deletion moved to background".to_string());
        }
    }

    pub fn is_feature_being_deleted(&self, project_name: &str, feature_name: &str) -> bool {
        let key = format!("{}/{}", project_name, feature_name);
        self.background_deletions.contains_key(&key)
    }

    pub fn poll_background_deletions(&mut self) -> Result<()> {
        let mut completed = Vec::new();

        for (key, deletion) in self.background_deletions.iter_mut() {
            if let Some(ref rx) = deletion.output_rx {
                Self::drain_background_command_output(&mut deletion.output, rx);
            }

            if let Some(ref mut child) = deletion.child {
                let stage = deletion.stage;
                match child.try_wait() {
                    Ok(Some(status)) => {
                        if !status.success()
                            && !Self::delete_failure_is_recoverable(stage, &deletion.output)
                        {
                            deletion.error = Some(Self::background_command_error(
                                stage,
                                status.code(),
                                &deletion.output,
                            ));
                        }
                        deletion.child = None;
                        deletion.output_rx = None;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        deletion.error = Some(e.to_string());
                        deletion.child = None;
                        deletion.output_rx = None;
                    }
                }
            }

            match deletion.stage {
                DeleteStage::KillingTmux => {
                    if deletion.child.is_none() {
                        if deletion.error.is_some() {
                            deletion.stage = DeleteStage::Completed;
                        } else if deletion.is_worktree {
                            match WorktreeManager::spawn_remove(&deletion.repo, &deletion.workdir) {
                                Ok(spawned) => {
                                    deletion.child = Some(spawned.child);
                                    deletion.output.clear();
                                    deletion.output_rx = Some(spawned.output_rx);
                                    deletion.stage = DeleteStage::RemovingWorktree;
                                }
                                Err(e) => {
                                    deletion.error = Some(e.to_string());
                                }
                            }
                        } else {
                            deletion.stage = DeleteStage::Completed;
                        }
                    }
                }
                DeleteStage::RemovingWorktree => {
                    if deletion.child.is_none() {
                        deletion.stage = DeleteStage::Completed;
                    }
                }
                DeleteStage::Completed => {}
            }

            if deletion.stage == DeleteStage::Completed && deletion.child.is_none() {
                completed.push(key.clone());
            }
        }

        for key in completed {
            if let Some(deletion) = self.background_deletions.remove(&key) {
                if deletion.error.is_some() {
                    self.report_logged_error(
                        "feature_delete",
                        format!(
                            "Could not delete feature '{}': {}",
                            deletion.feature_name,
                            deletion
                                .error
                                .unwrap_or_else(|| "Unknown error".to_string())
                        ),
                    );
                } else {
                    self.clear_sidebar_state_for_session(&deletion.tmux_session);
                    // Resolved before the removal below, since that is the only
                    // place the feature's id and branch still exist.
                    let feature_identity = self
                        .store
                        .find_project(&deletion.project_name)
                        .and_then(|project| {
                            project
                                .features
                                .iter()
                                .find(|feature| feature.name == deletion.feature_name)
                                .map(|feature| (feature.id.clone(), feature.branch.clone()))
                        });
                    if deletion.is_worktree {
                        self.screenshot_worktree_deleted(&deletion.workdir)?;
                    }
                    let feature_id = feature_identity.as_ref().map(|(id, _)| id.clone());
                    if let Some((feature_id, branch)) = feature_identity.as_ref() {
                        self.clear_pr_association_for_deleted_feature(
                            feature_id,
                            &deletion.repo,
                            branch,
                        );
                    }
                    self.delete_plan_interviews_for_deleted_feature(
                        &deletion.project_name,
                        &deletion.feature_name,
                        &feature_id,
                    );
                    self.clear_todo_links_to_deleted_feature(feature_id.as_deref());
                    self.store
                        .remove_feature(&deletion.project_name, &deletion.feature_name);
                    let _ = self.save();
                    self.message = Some(format!("Deleted feature '{}'", deletion.feature_name));
                }
            }
        }

        Ok(())
    }

    /// Evict every dashboard cache entry tied to a successfully deleted
    /// feature. The persisted terminal result is keyed by repository + branch,
    /// so it must be removed before that branch name can identify future work.
    pub(crate) fn clear_pr_association_for_deleted_feature(
        &mut self,
        feature_id: &str,
        repo: &Path,
        branch: &str,
    ) {
        self.active_prs.remove(feature_id);
        self.terminal_prs.remove(feature_id);
        self.confirmed_no_terminal_pr.remove(feature_id);

        let Some(db) = self.db.as_ref() else {
            return;
        };
        let repo = repo.to_string_lossy();
        if let Err(error) = db.delete_pr_terminal_state(&repo, branch) {
            self.log_warn(
                "github",
                format!(
                    "failed to clear terminal PR association for deleted feature {feature_id} ({branch}): {error}"
                ),
            );
        }
    }

    pub fn start_fork_feature(&mut self) {
        let (pi, fi) = match &self.selection {
            Selection::Feature(pi, fi) => (*pi, *fi),
            Selection::Session(pi, fi, _) => (*pi, *fi),
            _ => return,
        };

        let (project_id, project_name, project_repo, feature) = match self.store.projects.get(pi) {
            Some(p) => match p.features.get(fi) {
                Some(f) => (p.id.clone(), p.name.clone(), p.repo.clone(), f.clone()),
                None => return,
            },
            None => return,
        };

        let selected_session = match &self.selection {
            Selection::Session(_, _, si) => feature.sessions.get(*si),
            _ => feature
                .sessions
                .iter()
                .find(|session| session.kind == SessionKind::Claude),
        };
        let source_session_id = selected_session.map(|session| session.id.clone());
        let source_session_kind = selected_session.map(|session| session.kind.clone());
        let source_session_window = selected_session.map(|session| session.tmux_window.clone());
        let source_session_stopped = selected_session.map(|session| session.stopped);
        let source_claude_session_id = selected_session.and_then(|session| {
            (session.kind == SessionKind::Claude)
                .then(|| session.claude_session_id.clone())
                .flatten()
        });
        let snapshot = match crate::fork_snapshot::Snapshot::capture(&feature.workdir) {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.show_error(anyhow::anyhow!("Cannot prepare fork: {err:#}"));
                return;
            }
        };
        if !snapshot.is_branch(&feature.branch) {
            self.show_error(anyhow::anyhow!("Fork source checkout is not on recorded branch {:?}; check the source before forking", feature.branch));
            return;
        }
        let (agent, agent_index) = self.normalize_agent_for_repo(&project_repo, &feature.agent);
        self.active_extension = self.extension_for_repo(&project_repo);

        let state = ForkFeatureState {
            project_id,
            source_feature_id: feature.id.clone(),
            source_workdir: feature.workdir.clone(),
            source_agent: feature.agent.clone(),
            source_tmux_session: feature.tmux_session.clone(),
            source_is_worktree: feature.is_worktree,
            source_status: feature.status.clone(),
            source_session_id,
            source_session_kind,
            source_session_window,
            source_session_stopped,
            source_claude_session_id,
            snapshot,
            project_name,
            project_repo,
            source_branch: feature.branch.clone(),
            new_branch: format!("{}-fork", feature.branch),
            step: ForkFeatureStep::Branch,
            agent,
            agent_index,
            mode: feature.mode.clone(),
            review: feature.review,
            design_review: feature.design_review,
            enable_chrome: feature.enable_chrome,
            remote_control: feature.remote_control,
            include_context: true,
        };

        self.mode = AppMode::ForkingFeature(state);
        self.message = None;
    }

    pub fn create_forked_feature(&mut self) -> Result<()> {
        self.refresh_store_if_changed_elsewhere()?;
        let state = match &self.mode {
            AppMode::ForkingFeature(s) => s,
            _ => return Ok(()),
        };

        let project_name = state.project_name.clone();
        let project_repo = state.project_repo.clone();
        let source_branch = state.source_branch.clone();
        let new_branch = state.new_branch.clone();
        let mode = state.mode.clone();
        let review = state.review;
        let design_review = state.design_review;
        let agent = state.agent.clone();
        let enable_chrome = state.enable_chrome;
        let remote_control = state.remote_control;
        let include_context = state.include_context;
        let source_workdir = state.source_workdir.clone();
        let project = self
            .store
            .projects
            .iter()
            .find(|p| p.id == state.project_id)
            .ok_or_else(|| anyhow::anyhow!("Fork source project no longer exists"))?;
        anyhow::ensure!(
            project.name == project_name && project.repo == project_repo,
            "Fork source project changed; prepare again"
        );
        let source = project
            .features
            .iter()
            .find(|f| f.id == state.source_feature_id)
            .ok_or_else(|| anyhow::anyhow!("Fork source feature no longer exists"))?;
        anyhow::ensure!(
            source.workdir == source_workdir
                && source.branch == source_branch
                && source.agent == state.source_agent
                && source.tmux_session == state.source_tmux_session
                && source.is_worktree == state.source_is_worktree
                // Idle/Active flip as the agent works; only liveness matters.
                && (source.status == ProjectStatus::Stopped)
                    == (state.source_status == ProjectStatus::Stopped)
                && source.mode == mode
                && source.review == review
                && source.design_review == design_review
                && source.enable_chrome == enable_chrome
                && source.remote_control == remote_control,
            "Fork source feature changed; prepare again"
        );
        if let Some(session_id) = &state.source_session_id {
            let session = source
                .sessions
                .iter()
                .find(|s| &s.id == session_id)
                .ok_or_else(|| anyhow::anyhow!("Fork source session no longer exists"))?;
            anyhow::ensure!(
                session.claude_session_id == state.source_claude_session_id
                    && Some(&session.kind) == state.source_session_kind.as_ref()
                    && Some(&session.tmux_window) == state.source_session_window.as_ref()
                    && Some(session.stopped) == state.source_session_stopped,
                "Fork source session changed; prepare again"
            );
        }

        if new_branch.is_empty() {
            self.message = Some("Error: Branch name cannot be empty".into());
            return Ok(());
        }

        if !self.allows_agent_for_repo(&project_repo, &agent) {
            self.message = Some(format!(
                "Error: Harness '{}' is not allowed for this workspace",
                agent.display_name()
            ));
            return Ok(());
        }
        if let Err(err) = self.ensure_agent_mode_supported(&agent, &mode) {
            self.message = Some(format!("Error: {}", err));
            return Ok(());
        }

        // Check for duplicate feature name
        if let Some(project) = self.store.find_project(&project_name) {
            if project.features.iter().any(|f| f.name == new_branch) {
                self.message = Some(format!("Error: Feature '{}' already exists", new_branch));
                return Ok(());
            }
        } else {
            self.message = Some(format!("Error: Project '{}' not found", project_name));
            return Ok(());
        }

        state.snapshot.validate()?;
        let context = if include_context {
            crate::fork_snapshot::ensure_context_does_not_collide(&state.snapshot)?;
            let session = state.source_claude_session_id.as_deref().ok_or_else(|| anyhow::anyhow!("No Claude transcript is bound to the selected session; press Tab to fork without context"))?;
            Some(
                crate::transcript::CapturedContext::capture(&source_workdir, session)
                    .map_err(|err| anyhow::anyhow!("{err:#}; press Tab to fork without context"))?,
            )
        } else {
            None
        };
        let settings = crate::fork_snapshot::ProjectSettings::read(&project_repo)?;
        crate::fork_snapshot::ensure_no_generated_collisions(
            &state.snapshot,
            &settings,
            &source_workdir,
            &project_repo,
        )?;
        if let Some(context) = &context {
            context.validate()?;
        }
        settings.verify()?;
        state.snapshot.validate()?;
        let workdir = self.worktree.create_fork_base(
            &project_repo,
            &new_branch,
            &new_branch,
            &state.snapshot.head,
        )?;
        if let Err(err) =
            crate::fork_snapshot::populate(&workdir, &state.snapshot, &settings, context.as_ref())
        {
            // A live agent keeps editing, so a source that moved on is
            // expected; leaving the checkout behind would block retrying.
            // Any other failure may involve content we did not write, so the
            // checkout stays for inspection.
            if !crate::fork_snapshot::is_source_changed(&err) {
                return Err(anyhow::anyhow!(
                    "Fork setup failed: {err:#}. Checkout retained at {}; branch {:?}; no agent started",
                    workdir.display(),
                    new_branch
                ));
            }
            let removed = crate::fork_snapshot::remove_checkout(
                self.worktree.as_ref(),
                &project_repo,
                &workdir,
                &new_branch,
            );
            return Err(match removed {
                Ok(()) => anyhow::anyhow!(
                    "Fork setup failed: {err:#}. Checkout removed; no agent started"
                ),
                Err(cleanup) => anyhow::anyhow!(
                    "Fork setup failed: {err:#}. Cleanup failed ({cleanup:#}); checkout retained at {}; branch {:?}; no agent started",
                    workdir.display(),
                    new_branch
                ),
            });
        }

        // Record the stopped checkout before a hook prompt can be cancelled.
        let mut feature = Feature::new_for_project(
            &project_name,
            new_branch.clone(),
            new_branch.clone(),
            workdir.clone(),
            true,
            mode.clone(),
            review,
            false,
            agent.clone(),
            enable_chrome,
            remote_control,
        );
        feature.set_design_review(self.effective_design_review(
            &project_name,
            &agent,
            design_review,
        ));
        let feature_id = feature.id.clone();
        if !self.store.add_feature(&project_name, feature) {
            anyhow::bail!(
                "Fork checkout retained at {}; branch {:?}; project no longer exists and no agent started",
                workdir.display(),
                new_branch
            );
        }
        match self.save_reporting_conflict() {
            Ok(true) => (),
            Ok(false) => anyhow::bail!(
                "Fork checkout retained at {}; branch {:?}; registration conflicted and no agent started",
                workdir.display(),
                new_branch
            ),
            Err(err) => anyhow::bail!(
                "Fork checkout retained at {}; branch {:?}; registration failed: {err:#}; no agent started",
                workdir.display(),
                new_branch
            ),
        }
        let (pi, fi) = self
            .store
            .locate_feature_by_id(None, &feature_id)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Fork checkout retained at {}; branch {:?}; registered feature disappeared",
                    workdir.display(),
                    new_branch
                )
            })?;
        self.store.projects[pi].collapsed = false;
        self.selection = Selection::Feature(pi, fi);

        // Check for lifecycle hooks
        let global_ext = load_global_extension_config();
        let ext = merge_project_extension_config(&global_ext, &project_repo);

        if let Some(ref hook_cfg) = ext.lifecycle_hooks.on_worktree_created {
            if let Some(prompt) = hook_cfg.prompt() {
                self.start_hook_prompt(
                    hook_cfg.script().to_string(),
                    workdir.clone(),
                    prompt.title.clone(),
                    prompt.options.clone(),
                    HookNext::WorktreeCreated {
                        expected_feature_id: Some(feature_id.clone()),
                        project_name,
                        feature_name: None,
                        branch: new_branch,
                        mode,
                        review,
                        design_review,
                        plan_mode: false,
                        quick_plan: false,
                        agent: agent.clone(),
                        create_terminal: false,
                        session_name: Self::default_session_name_for_agent(&agent),
                        enable_chrome,
                        remote_control,
                        steering_enabled: false,
                        startup_prompt: None,
                        // Not reachable from a TODO: this is the fork/batch path.
                        todo_origin: None,
                        issue_source: None,
                    },
                );
                return Ok(());
            }

            self.start_worktree_hook(
                Some(feature_id.clone()),
                hook_cfg.script(),
                workdir.clone(),
                project_name.clone(),
                None,
                new_branch.clone(),
                mode.clone(),
                review,
                design_review,
                false,
                false,
                agent.clone(),
                false,
                Self::default_session_name_for_agent(&agent),
                enable_chrome,
                remote_control,
                false,
                None,
                // Not reachable from a TODO: this is the fork path.
                None,
                None,
                None,
            );
            return Ok(());
        }

        self.mode = AppMode::Normal;
        if !self.autostart_allowed(&new_branch) {
            self.save()?;
            return Ok(());
        }
        self.ensure_feature_running(pi, fi, StartIntent::Approved)?;
        self.save()?;

        self.message = Some(format!("Forked '{}' -> '{}'", source_branch, new_branch));

        Ok(())
    }

    pub fn start_rename_feature(&mut self) {
        let (pi, fi) = match &self.selection {
            Selection::Feature(pi, fi) => (*pi, *fi),
            _ => return,
        };

        let current_nickname = match self.store.projects.get(pi).and_then(|p| p.features.get(fi)) {
            Some(f) => f.nickname.clone().unwrap_or_default(),
            None => return,
        };

        self.mode = AppMode::RenamingFeature(state::RenameFeatureState {
            project_idx: pi,
            feature_idx: fi,
            input: current_nickname,
        });
    }

    pub fn apply_rename_feature(&mut self) -> Result<()> {
        let (pi, fi, input) = match &self.mode {
            AppMode::RenamingFeature(state) => {
                (state.project_idx, state.feature_idx, state.input.clone())
            }
            _ => return Ok(()),
        };

        if let Some(feature) = self
            .store
            .projects
            .get_mut(pi)
            .and_then(|p| p.features.get_mut(fi))
        {
            if input.is_empty() {
                feature.nickname = None;
            } else {
                feature.nickname = Some(input.clone());
            }
        }

        self.save()?;
        self.mode = AppMode::Normal;

        self.message = if input.is_empty() {
            Some("Nickname cleared".into())
        } else {
            Some(format!("Renamed to '{}'", input))
        };

        Ok(())
    }

    pub fn cancel_rename_feature(&mut self) {
        self.mode = AppMode::Normal;
    }

    pub fn create_batch_features(&mut self) -> Result<()> {
        let state = match &self.mode {
            AppMode::CreatingBatchFeatures(s) => s.clone(),
            _ => return Ok(()),
        };

        let request = CreateBatchFeaturesRequest {
            initial_prompt: None,
            submit_prompt: false,
            workspace_path: PathBuf::from(&state.workspace_path),
            project_name: state.project_name.clone(),
            feature_count: state.feature_count,
            feature_prefix: state.feature_prefix.clone(),
            agent: state.agent.clone(),
            mode: state.mode.clone(),
            review: state.review,
            enable_chrome: state.enable_chrome,
            dry_run: false,
        };

        let result = if state.existing_project {
            self.add_batch_features_to_project(&request)
        } else {
            self.create_batch_features_from_request(&request)
        };
        let response = match result {
            Ok(response) => response,
            Err(err) => {
                self.message = Some(format!("Error: {err}"));
                return Ok(());
            }
        };
        if let Some(pi) = self
            .store
            .projects
            .iter()
            .position(|p| p.name == response.project_name)
        {
            self.selection = Selection::Project(pi);
            self.store.projects[pi].collapsed = false;
        }
        self.mode = AppMode::Normal;
        self.message = Some(response.message);

        Ok(())
    }
}

/// Which session a recovery start is for, and how it comes back.
pub(crate) struct RecoveryLaunch {
    pub session_id: String,
    /// `None` starts a fresh conversation.
    pub resume_id: Option<String>,
    /// Launch no other agent session and give none of them a window, so each
    /// stays stopped until it is recovered on its own (the GUI's per-tab
    /// resume). The TUI passes `false` and brings every session up as an
    /// ordinary start would.
    pub only_this_agent: bool,
}

/// A session a feature start launches on purpose: it runs even if it was
/// stopped individually, and `max_agent_autostart_sessions` never skips it.
pub(crate) struct LaunchTarget {
    session_id: String,
    /// The conversation to launch it on. `None` resumes whatever the session
    /// saved; `Some` (recovery) replaces that, `Some(None)` meaning a fresh
    /// conversation.
    resume: Option<Option<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciles_missing_worktree_remove_failure() {
        assert!(App::delete_failure_is_recoverable(
            DeleteStage::RemovingWorktree,
            "fatal: '/tmp/missing-worktree' is not a working tree",
        ));
    }

    #[test]
    fn reconciles_worktree_with_missing_git_file() {
        assert!(App::delete_failure_is_recoverable(
            DeleteStage::RemovingWorktree,
            "fatal: validation failed, cannot remove working tree: /tmp/repo/.worktrees/broken/.git does not exist",
        ));
    }

    #[test]
    fn preserves_real_worktree_remove_failures() {
        assert!(!App::delete_failure_is_recoverable(
            DeleteStage::RemovingWorktree,
            "fatal: '/tmp/worktree' contains modified or untracked files, use --force to delete it",
        ));
    }

    #[test]
    fn does_not_reconcile_non_worktree_delete_failures() {
        assert!(!App::delete_failure_is_recoverable(
            DeleteStage::KillingTmux,
            "can't find session",
        ));
    }
}
