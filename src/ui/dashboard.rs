use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

use crate::app::{App, AppMode, CreateFeatureStep, RenameReturnTo};
use crate::project::{SessionKind, VibeMode};

pub(crate) const DASHBOARD_LEADER_COMMANDS: &[(&str, &str)] = &[
    ("i", "Pending inputs"),
    ("?", "Help"),
    ("/", "Command picker"),
    ("a", "Local commands"),
    ("A", "Manage harnesses"),
    ("c", "Config wizard"),
    ("b", "Model defaults (experimental)"),
    ("m", "Compact review memory"),
    ("h", "Bookmarks"),
    ("H", "Bookmark current session"),
    ("M", "Remove bookmark"),
    ("1-9", "Jump to bookmark"),
    ("r", "Refresh statuses"),
    ("C", "AMF Remote server on / off"),
    ("Q", "Pair a phone (QR)"),
    ("G", "PR Workspace"),
    ("U", "PR Triage / Review (legacy)"),
];

/// The ambient `[PR #N · M open]` badge span shown in the top-right corner
/// of a live session — shared by both `AppMode::Viewing` and
/// `AppMode::Compose` (composing is just Viewing plus an input overlay; the
/// session underneath, and its PR, don't change). Shown as a sidebar box
/// instead (`pr_triage_sidebar_text`) once the sidebar is visible, so the
/// two never compete for the same header space.
fn pr_triage_badge_span(app: &App, view: &crate::app::ViewState) -> Option<Span<'static>> {
    if view.sidebar_visible {
        return None;
    }
    let feature = app.feature_for_view(view)?;
    if let Some(pr) = app.active_pr_for_feature(&feature.id) {
        let working = app
            .dedicated_review_session_working_for_workdir(&feature.workdir)
            .unwrap_or(false);
        let ai_review_running = app.ai_review_running_for_workdir(&feature.workdir);
        let mut label = match pr.unresolved_threads {
            Some(0) => format!(" [PR #{} · 0 open", pr.number),
            Some(count) => format!(" [PR #{} · {} open", pr.number, count),
            None => format!(" [PR #{}", pr.number),
        };
        if pr.is_draft {
            label.push_str(" · DRAFT");
        }
        if working {
            label.push_str(" · ● working");
        }
        if ai_review_running {
            label.push_str(" · AI review");
        }
        label.push_str("] ");
        let color = if working || ai_review_running {
            app.theme.warning.to_color()
        } else if pr.unresolved_threads == Some(0) {
            app.theme.success.to_color()
        } else {
            app.theme.info.to_color()
        };
        return Some(Span::styled(
            label,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    }
    // No open PR: a merged or closed one is finished work, not "no PR" —
    // show that instead of nothing (D3 in AMF_PLAN.md).
    let pr = app.terminal_pr_for_feature(&feature.id)?;
    let color = match pr.state {
        crate::github::TerminalPrState::Merged => app.theme.pr_merged.to_color(),
        crate::github::TerminalPrState::Closed => app.theme.pr_closed.to_color(),
    };
    Some(Span::styled(
        format!(" [PR #{} {}] ", pr.number, pr.state.label()),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    ))
}

/// Render a right-aligned row of badge spans flush with the top of `area`.
fn draw_badge_row(frame: &mut Frame, area: Rect, badge_spans: Vec<Span<'static>>) {
    if badge_spans.is_empty() {
        return;
    }
    let total: u16 = badge_spans
        .iter()
        .map(|s| s.content.chars().count() as u16)
        .sum();
    let label_width = total.min(area.width);
    let badge_area = Rect::new(
        area.x + area.width.saturating_sub(label_width),
        area.y,
        label_width,
        1,
    );
    frame.render_widget(Paragraph::new(Line::from(badge_spans)), badge_area);
}

/// The embedded view's sidebar content. Assembly lives in
/// `app::agent_sidebar`, shared with the desktop GUI; this resolves the
/// viewed feature and session and supplies the TUI's own runtime signals.
fn build_agent_sidebar_data(
    app: &App,
    view: &crate::app::ViewState,
) -> Option<super::pane::AgentSidebarData> {
    let sidebar_kind = view.sidebar_session_kind()?;

    let (project, feature) = app.store.projects.iter().find_map(|project| {
        project
            .features
            .iter()
            .find(|feature| feature.tmux_session == view.session)
            .map(|feature| (project, feature))
    })?;

    let session = feature
        .sessions
        .iter()
        .find(|session| session.tmux_window == view.window)
        .or_else(|| {
            feature
                .sessions
                .iter()
                .find(|session| session.kind == sidebar_kind)
        });

    let runtime = app.tui_sidebar_runtime(project, feature, &view.session);
    app.assemble_agent_sidebar(feature, session, &sidebar_kind, &runtime)
        .map(|assembly| assembly.data)
}

fn draw_view_pane(
    frame: &mut Frame,
    app: &App,
    view: &crate::app::ViewState,
    leader_active: bool,
    show_tmux_cursor: bool,
) {
    let sidebar_data = build_agent_sidebar_data(app, view);
    let tmux_cursor = if show_tmux_cursor {
        app.tmux_cursor
    } else {
        None
    };
    let compose_intercept = view
        .session_kind
        .is_agent_harness()
        .then(|| app.compose_intercept_active(view));

    let next_prev_feature = (
        app.active_extension
            .keybindings
            .get("next_feature")
            .copied(),
        app.active_extension
            .keybindings
            .get("prev_feature")
            .copied(),
    );

    let leader_max = super::pane::draw_with_lines(
        frame,
        view,
        &app.pane_content,
        &app.pane_lines,
        sidebar_data.as_ref(),
        leader_active,
        app.attention_rows().len(),
        tmux_cursor,
        compose_intercept,
        next_prev_feature,
        &app.throbber_state,
        &app.theme,
        app.leader_scroll,
    );
    app.leader_max_scroll.set(leader_max);
}

fn draw_view_context_bar(
    frame: &mut Frame,
    view: &crate::app::ViewState,
    theme: &crate::theme::Theme,
) {
    draw_context_bar(
        frame,
        &view.project_name,
        &view.feature_name,
        Some(&view.session_label),
        Some(&view.vibe_mode),
        view.review,
        theme,
    );
}

fn draw_feature_context_bar(
    frame: &mut Frame,
    project_name: &str,
    feature_name: &str,
    theme: &crate::theme::Theme,
) {
    draw_context_bar(frame, project_name, feature_name, None, None, false, theme);
}

fn draw_mode_context_bar(frame: &mut Frame, mode: &AppMode, theme: &crate::theme::Theme) {
    if let Some(view) = mode_view_context(mode) {
        draw_view_context_bar(frame, view, theme);
    }
}

fn mode_view_context(mode: &AppMode) -> Option<&crate::app::ViewState> {
    match mode {
        AppMode::Viewing(view) => Some(view),
        AppMode::Help(state) => state.from_view.as_ref(),
        AppMode::NotificationPicker(_, from_view) => from_view.as_ref(),
        AppMode::CommandPicker(state) => state.from_view.as_ref(),
        AppMode::BookmarkPicker(state) => state.from_view.as_ref(),
        AppMode::DiffPicker(state) => Some(&state.from_view),
        AppMode::DiffViewerLoading(state) | AppMode::DiffViewer(state) => Some(&state.from_view),
        AppMode::SteeringPrompt(state) => Some(&state.view),
        AppMode::Compose(state) => Some(&state.view),
        AppMode::TodoQuickCapture(state) => Some(&state.view),
        AppMode::FreshContextPrompt(state) => Some(&state.view),
        AppMode::SessionPicker(state) => state.from_view.as_ref(),
        AppMode::DiffReviewPrompt(state) => state.return_to_view.as_ref(),
        AppMode::LatestPrompt(state) => Some(&state.view),
        AppMode::PromptLibrary(state) => state.from_view.as_ref(),
        AppMode::PromptOverrides(state) => state.from_view.as_ref(),
        AppMode::PromptPrecall(pending) => mode_view_context(pending.prior_mode.as_ref()),
        AppMode::PromptEditor(state) => mode_view_context(state.return_to.as_ref()),
        AppMode::PlaceholderFill(state) => state.from_view.as_ref(),
        AppMode::SkillPicker(state) => mode_view_context(state.return_to.as_ref()),
        AppMode::DebugLog(state) => state.from_view.as_ref(),
        AppMode::MarkdownLoading(state) => state.from_view.as_ref(),
        AppMode::MarkdownViewer(state) => state.from_view.as_ref(),
        AppMode::MarkdownFilePicker(state) => state.from_view.as_ref(),
        _ => None,
    }
}

fn draw_context_bar(
    frame: &mut Frame,
    project_name: &str,
    feature_name: &str,
    session_label: Option<&str>,
    vibe_mode: Option<&VibeMode>,
    review: bool,
    theme: &crate::theme::Theme,
) {
    let viewport = frame.area();
    if viewport.width == 0 || viewport.height == 0 {
        return;
    }

    let area = Rect::new(viewport.x, viewport.y, viewport.width, 1);
    frame.render_widget(Clear, area);
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.effective_bg())),
        area,
    );

    let mut spans = vec![Span::raw("  ")];
    spans.push(Span::styled(
        project_name,
        Style::default()
            .fg(theme.project_title.to_color())
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        format!(" / {feature_name}"),
        Style::default()
            .fg(theme.warning.to_color())
            .add_modifier(Modifier::BOLD),
    ));
    if let Some(session_label) = session_label {
        spans.push(Span::styled(
            format!(" / {session_label}"),
            Style::default().fg(theme.text.to_color()),
        ));
    }
    if let Some(vibe_mode) = vibe_mode {
        let (label, color) = match vibe_mode {
            VibeMode::Vibeless => (" [vibeless]", theme.mode_vibeless.to_color()),
            VibeMode::Vibe => (" [vibe]", theme.mode_vibe.to_color()),
            VibeMode::SuperVibe => (" [supervibe]", theme.mode_supervibe.to_color()),
        };
        spans.push(Span::styled(label, Style::default().fg(color)));
    }
    if review {
        spans.push(Span::styled(
            " [review]",
            Style::default().fg(theme.mode_review.to_color()),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    frame.render_widget(Clear, frame.area());
    frame.render_widget(
        Block::default().style(Style::default().bg(app.theme.effective_bg())),
        frame.area(),
    );

    if super::dialogs::pr_workspace::draw(frame, app) {
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }

    match &app.mode {
        AppMode::IssueBrowser(state) => {
            super::dialogs::draw_issue_browser(frame, state, &app.theme);
            super::draw_toasts(frame, &app.toasts, &app.theme, 1);
            return;
        }
        AppMode::IssueSetup(state) => {
            super::dialogs::draw_issue_setup(frame, state, &app.theme);
            super::draw_toasts(frame, &app.toasts, &app.theme, 1);
            return;
        }
        AppMode::IssueDuplicateWarning(state) => {
            super::dialogs::draw_issue_duplicate_warning(frame, state, &app.theme);
            super::draw_toasts(frame, &app.toasts, &app.theme, 1);
            return;
        }
        _ => {}
    }

    // The PR-review family of full-screen modes (loading/picker/pane/running
    // views) each `return` before reaching the shared `draw_toasts` call near
    // the end of this function, so every one of them draws its own — a
    // success/warning/error toast pushed while any of these is showing
    // (e.g. the AI review's "found N findings" / error result landing while
    // the user is back in the pane) would otherwise never appear, silently
    // swallowed until the mode changes.
    if let AppMode::PrReviewLoading(state) = &app.mode {
        super::dialogs::draw_pr_review_loading(frame, state, &app.throbber_state, &app.theme);
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if let AppMode::PrInvestigationLoading(state) = &app.mode {
        super::dialogs::draw_pr_investigation_loading(
            frame,
            state,
            &app.throbber_state,
            &app.theme,
        );
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if matches!(app.mode, AppMode::PrReview(_)) {
        let fix_session_usage = app.pr_review_fix_session_usage();
        let triage_session_usage = app.pr_review_triage_session_usage();
        let dedicated_session_working = app.pr_review_dedicated_session_working();
        // Resolved here, before the `&mut app.mode` borrow: the companion
        // feature's name/harness/mode live on the store, not the pane state.
        let triage_feature_summary = app.pr_review_triage_feature_summary();
        let ai_review_status = match &app.mode {
            AppMode::PrReview(state) => app.ai_review_triage_status(state),
            _ => crate::app::ai_review::AiReviewTriageStatus::NotRun,
        };
        // Same pattern: resolved off `app` before the `&mut app.mode` borrow —
        // but only while the "add to memory" dialog is actually open, since
        // `repo_for_project_path` shells out to git and this runs every frame.
        let memory_paths = match &app.mode {
            AppMode::PrReview(state) if state.memory_add.is_some() => {
                let repo = app.repo_for_project_path(&state.workdir);
                Some(app.review_memory_paths(&repo))
            }
            _ => None,
        };
        if let AppMode::PrReview(state) = &mut app.mode {
            super::dialogs::draw_pr_review(
                frame,
                state,
                &app.theme,
                super::dialogs::PrReviewUsage {
                    cumulative: fix_session_usage.as_ref(),
                    visit: triage_session_usage.as_ref(),
                    pricing: &app.config.token_pricing,
                },
                dedicated_session_working,
                &ai_review_status,
                triage_feature_summary.as_deref(),
                memory_paths.as_ref(),
            );
        }
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if matches!(app.mode, AppMode::AiReview(_)) {
        let ai_review_running = app.ai_review_run.is_pending();
        let finding_fix_costs = app.ai_review_finding_fix_costs();
        if let AppMode::AiReview(state) = &mut app.mode {
            super::dialogs::draw_ai_review(
                frame,
                state,
                &app.theme,
                ai_review_running,
                &app.throbber_state,
                &finding_fix_costs,
            );
        }
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if let AppMode::PrPicker(state) = &app.mode {
        let repo = app.repo_for_project_path(&state.workdir);
        let memory_paths = app.review_memory_paths(&repo);
        super::dialogs::draw_pr_picker(frame, state, &app.theme, &memory_paths);
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if let AppMode::PrReviewList(state) = &app.mode {
        super::dialogs::draw_pr_review_list(frame, state, &app.theme);
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if let AppMode::ReviewMemoryBootstrapRunning(state) = &app.mode {
        super::dialogs::draw_review_memory_bootstrap_running(
            frame,
            state,
            &app.throbber_state,
            &app.theme,
        );
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if let AppMode::ReviewMemoryCompactRunning(state) = &app.mode {
        super::dialogs::draw_review_memory_compact_running(
            frame,
            state,
            &app.throbber_state,
            &app.theme,
        );
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if matches!(app.mode, AppMode::ReviewMemoryCompactReview(_)) {
        if let AppMode::ReviewMemoryCompactReview(state) = &mut app.mode {
            super::dialogs::draw_review_memory_compact_review(frame, state, &app.theme);
        }
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }
    if let AppMode::AiReviewRunning(state) = &app.mode {
        super::dialogs::draw_ai_review_running(frame, state, &app.throbber_state, &app.theme);
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }

    if let AppMode::Todos(state) = &app.mode {
        super::dialogs::draw_todos_view_with_visibility(
            frame,
            state,
            &app.theme,
            app.config.nerd_font,
            app.todo_project_visible,
            app.todo_global_visible,
        );
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }

    if let AppMode::Learning(state) = &mut app.mode {
        super::dialogs::draw_learning_view(frame, state, &app.theme);
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }

    if let AppMode::DesignReview(room) = &mut app.mode {
        super::dialogs::draw_design_review(frame, room, &app.theme);
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }

    if matches!(app.mode, AppMode::Viewing(_)) {
        // `message` is shared by dashboard status bars and dialog validation,
        // but pane view should not leave AMF-owned text painted over the
        // harness. Promote any such feedback to a timed toast before drawing.
        app.promote_message_to_toast();
    }

    if let AppMode::Viewing(view) = &app.mode {
        let area = frame.area();
        draw_view_pane(frame, app, view, app.leader_active, true);
        // Top-right status badges for agent sessions. Remote Control is
        // Claude-only; the direct-input hint applies to every harness.
        if view.session_kind.is_agent_harness() {
            use ratatui::style::{Modifier, Style};
            use ratatui::text::Span;
            let mut badge_spans: Vec<Span> = Vec::new();
            if view.session_kind == SessionKind::Claude
                && crate::app::remote_control::detect_remote_control(&app.pane_content).active
            {
                badge_spans.push(Span::styled(
                    " [remote ●] ",
                    Style::default()
                        .fg(app.theme.success.to_color())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if !app.compose_intercept_active(view) {
                badge_spans.push(Span::styled(
                    " [direct input — leader+e: compose] ",
                    Style::default()
                        .fg(app.theme.warning.to_color())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if let Some(stash) = &app.pr_review_return
                && stash.session == view.session
                && stash.window == view.window
            {
                badge_spans.push(Span::styled(
                    " [Ctrl+Space P: back to PR Triage] ",
                    Style::default()
                        .fg(app.theme.info.to_color())
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if let Some(span) = pr_triage_badge_span(app, view) {
                badge_spans.push(span);
            }
            draw_badge_row(frame, area, badge_spans);
        }
        super::draw_toasts(frame, &app.toasts, &app.theme, 1);
        return;
    }

    if let AppMode::SessionSwitcher(state) = &app.mode {
        let return_kind = state
            .sessions
            .iter()
            .find(|entry| entry.tmux_window == state.return_window)
            .map(|entry| entry.kind.clone())
            .unwrap_or(crate::project::SessionKind::Terminal);
        let temp_view = crate::app::ViewState::new(
            state.project_name.clone(),
            state.feature_name.clone(),
            state.tmux_session.clone(),
            state.return_window.clone(),
            state.return_label.clone(),
            return_kind,
            state.vibe_mode.clone(),
            state.review,
        );
        draw_view_pane(frame, app, &temp_view, false, false);
        super::picker::draw_session_switcher(frame, state, app.config.nerd_font, &app.theme);
        return;
    }

    if let AppMode::Help(state) = &app.mode
        && let Some(view) = &state.from_view
    {
        let scroll = state.scroll_offset;
        let query = state.query.clone();
        let searching = state.searching;
        draw_view_pane(frame, app, view, false, false);
        let scroll = super::dialogs::draw_help(frame, scroll, &query, searching, &app.theme);
        if let AppMode::Help(state) = &mut app.mode {
            state.scroll_offset = scroll;
        }
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::NotificationPicker(selected, Some(view)) = &app.mode {
        draw_view_pane(frame, app, view, false, false);
        super::picker::draw_notification_picker(
            frame,
            &app.attention_rows(),
            &app.pending_inputs,
            *selected,
            app.config.nerd_font,
            &app.theme,
        );
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::LatestPrompt(state) = &app.mode {
        draw_view_pane(frame, app, &state.view, false, false);
        super::dialogs::draw_latest_prompt_dialog(frame, state, app.message.as_deref(), &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::PromptLibrary(state) = &app.mode
        && let Some(view) = &state.from_view
    {
        draw_view_pane(frame, app, view, false, false);
        super::dialogs::draw_prompt_library(frame, state, app.message.as_deref(), &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::DiffPicker(state) = &app.mode {
        draw_view_pane(frame, app, &state.from_view, false, false);
        super::dialogs::draw_diff_picker(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    let diff_from_view = if let AppMode::DiffViewer(state) = &app.mode {
        Some(state.from_view.clone())
    } else {
        None
    };
    if let Some(view) = diff_from_view.as_ref() {
        draw_view_pane(frame, app, view, false, false);
    }
    if let AppMode::DiffViewer(state) = &mut app.mode {
        super::dialogs::draw_diff_viewer(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::DiffViewerLoading(state) = &app.mode {
        draw_view_pane(frame, app, &state.from_view, false, false);
        super::dialogs::draw_diff_viewer_loading(frame, state, &app.throbber_state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::MarkdownLoading(state) = &app.mode {
        if let Some(view) = state.from_view.clone() {
            draw_view_pane(frame, app, &view, false, false);
        }
        super::dialogs::draw_markdown_loading(frame, state, &app.throbber_state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    let markdown_from_view = if let AppMode::MarkdownViewer(state) = &app.mode {
        state.from_view.clone()
    } else {
        None
    };
    if let Some(view) = markdown_from_view.as_ref() {
        draw_view_pane(frame, app, view, false, false);
    }
    if let AppMode::MarkdownViewer(state) = &mut app.mode {
        super::dialogs::draw_markdown_viewer(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }
    let compose_from_view = if let AppMode::Compose(state) = &app.mode {
        Some(state.view.clone())
    } else {
        None
    };
    if let Some(view) = compose_from_view.as_ref() {
        draw_view_pane(frame, app, view, false, false);
    }
    if let AppMode::Compose(state) = &mut app.mode {
        super::dialogs::draw_compose_dialog(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        // `draw_mode_context_bar` clears and redraws the whole top row for
        // its breadcrumb, so the ambient PR badge — the compose box itself
        // lives at the bottom of the frame, leaving the top-right corner
        // free — has to be drawn after it, not before, or it gets wiped.
        // Composing doesn't change which session (or PR) is underneath, so
        // reuse the same badge `Viewing` shows.
        if let Some(view) = compose_from_view.as_ref()
            && view.session_kind.is_agent_harness()
            && let Some(span) = pr_triage_badge_span(app, view)
        {
            draw_badge_row(frame, frame.area(), vec![span]);
        }
        return;
    }

    let quick_capture_from_view = if let AppMode::TodoQuickCapture(state) = &app.mode {
        Some(state.view.clone())
    } else {
        None
    };
    if let Some(view) = quick_capture_from_view.as_ref() {
        draw_view_pane(frame, app, view, false, false);
    }
    if let AppMode::TodoQuickCapture(state) = &app.mode {
        super::dialogs::draw_todo_quick_capture_dialog(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    let fresh_context_prompt_from_view = if let AppMode::FreshContextPrompt(state) = &app.mode {
        Some(state.view.clone())
    } else {
        None
    };
    if let Some(view) = fresh_context_prompt_from_view.as_ref() {
        draw_view_pane(frame, app, view, false, false);
    }
    if let AppMode::FreshContextPrompt(state) = &app.mode {
        super::dialogs::draw_fresh_context_prompt_dialog(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    let steering_from_view = if let AppMode::SteeringPrompt(state) = &app.mode {
        Some(state.view.clone())
    } else {
        None
    };
    if let Some(view) = steering_from_view.as_ref() {
        draw_view_pane(frame, app, view, false, false);
    }
    if let AppMode::SteeringPrompt(state) = &mut app.mode {
        super::dialogs::draw_steering_prompt_dialog(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::CommandPicker(state) = &app.mode
        && state.from_view.is_some()
    {
        let view = state.from_view.as_ref().unwrap();
        draw_view_pane(frame, app, view, false, false);
        super::picker::draw_command_picker(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::SyntaxLanguagePicker(state) = &app.mode {
        super::picker::draw_syntax_language_picker(frame, state, &app.throbber_state, &app.theme);
        return;
    }

    if let AppMode::MarkdownFilePicker(state) = &app.mode
        && state.from_view.is_some()
    {
        let view = state.from_view.as_ref().unwrap();
        draw_view_pane(frame, app, view, false, false);
        super::picker::draw_markdown_file_picker(frame, state, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::BookmarkPicker(state) = &app.mode
        && state.from_view.is_some()
    {
        let view = state.from_view.as_ref().unwrap();
        draw_view_pane(frame, app, view, false, false);
        let rows = app.bookmark_picker_rows();
        super::picker::draw_bookmark_picker(frame, state, &rows, &app.theme);
        draw_mode_context_bar(frame, &app.mode, &app.theme);
        return;
    }

    if let AppMode::RenamingSession(state) = &app.mode
        && let RenameReturnTo::SessionSwitcher(ref sw) = state.return_to
    {
        let return_kind = sw
            .sessions
            .iter()
            .find(|entry| entry.tmux_window == sw.return_window)
            .map(|entry| entry.kind.clone())
            .unwrap_or(crate::project::SessionKind::Terminal);
        let temp_view = crate::app::ViewState::new(
            sw.project_name.clone(),
            sw.feature_name.clone(),
            sw.tmux_session.clone(),
            sw.return_window.clone(),
            sw.return_label.clone(),
            return_kind,
            sw.vibe_mode.clone(),
            sw.review,
        );
        draw_view_pane(frame, app, &temp_view, false, false);
        super::dialogs::draw_rename_session_dialog(frame, state, &app.theme);
        draw_view_context_bar(frame, &temp_view, &app.theme);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            // Two inner rows: the selection / feedback line, then the keys.
            Constraint::Length(4),
        ])
        .split(frame.area());

    let (attention_counts, unexplained_pending) = app.attention_badge_counts();
    super::header::draw(
        frame,
        chunks[0],
        &std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        env!("CARGO_PKG_VERSION"),
        unexplained_pending,
        attention_counts,
        &app.theme,
    );
    super::list::draw(frame, app, chunks[1]);
    super::status::draw(frame, app, chunks[2]);

    if app.leader_active {
        let max = super::pane::draw_command_menu(
            frame,
            frame.area(),
            " Ctrl+Space commands ",
            DASHBOARD_LEADER_COMMANDS,
            &app.theme,
            app.leader_scroll,
        );
        app.leader_max_scroll.set(max);
    }

    if let AppMode::ModelDefaultsPrototype {
        selected,
        harness,
        benchmark_notice,
        models,
        reasoning,
    } = &app.mode
    {
        super::dialogs::draw_model_defaults_prototype(
            frame,
            *selected,
            *harness,
            *benchmark_notice,
            &models[*harness],
            &reasoning[*harness],
            &app.theme,
        );
        return;
    }
    if let AppMode::ModelAnalysis(state) = &app.mode {
        super::dialogs::draw_model_analysis(frame, state, app.message.as_deref(), &app.theme);
        return;
    }

    let model_advice = app.model_analysis_available();
    if let AppMode::PlanInterview(state) = &mut app.mode {
        super::dialogs::draw_plan_interview_dialog(
            frame,
            state,
            app.message.as_deref(),
            &app.theme,
            &app.throbber_state,
            model_advice,
        );
        return;
    }

    match &app.mode {
        AppMode::CreatingProject(state) => {
            let allowed_agents = app.create_project_agent_choices(state);
            super::dialogs::draw_create_project_dialog(
                frame,
                state,
                allowed_agents.as_slice(),
                app.message.as_deref(),
                &app.theme,
            );
        }
        AppMode::CloneProject(view) => {
            let snapshot = app.clone_project_snapshot();
            super::dialogs::draw_clone_project_dialog(frame, view, &snapshot, &app.theme);
        }
        AppMode::CloneRootPrompt(state) => {
            super::dialogs::draw_clone_root_prompt(frame, state, &app.theme);
        }
        AppMode::CreatingFeature(state) => {
            if state.step == CreateFeatureStep::ConfirmSuperVibe {
                super::dialogs::draw_confirm_supervibe_dialog(frame, &app.theme);
            } else {
                let usage = app.usage.get_data();
                super::dialogs::draw_create_feature_dialog(
                    frame,
                    state,
                    state.feature_presets.as_slice(),
                    state.allowed_agents.as_slice(),
                    &usage,
                    &app.theme,
                );
            }
        }
        AppMode::ConfirmResourceStart(state) => {
            super::dialogs::draw_resource_confirm_dialog(frame, state, &app.theme);
        }
        AppMode::Dormant(state) => {
            super::dialogs::draw_dormant_view(
                frame,
                state,
                app.config.dormant_idle_minutes,
                app.config.dormant_last_accessed_hours,
                &app.theme,
            );
        }
        AppMode::ModelAnalysis(_) => unreachable!("model analysis handled above"),
        AppMode::ModelDefaultsPrototype { .. } => unreachable!("prototype handled above"),
        AppMode::PlanInterview(_) => unreachable!("plan interview handled above"),
        AppMode::CreatingBatchFeatures(state) => {
            super::dialogs::draw_create_batch_features_dialog(
                frame,
                state,
                app.message.as_deref(),
                &app.theme,
            );
        }
        AppMode::DeletingProject(name) => {
            super::dialogs::draw_delete_project_confirm(frame, name, &app.theme);
        }
        AppMode::DeletingFeature(project_name, feature_name) => {
            super::dialogs::draw_delete_feature_confirm(
                frame,
                project_name,
                feature_name,
                &app.theme,
            );
        }
        AppMode::ConfirmingQuit => {
            super::dialogs::draw_confirm_quit(frame, &app.theme);
        }
        AppMode::ConfirmingRemoveSession(state) => {
            super::dialogs::draw_confirm_remove_session(frame, state, &app.theme);
        }
        AppMode::BrowsingPath(state) => {
            super::dialogs::draw_browse_path_dialog(frame, state, &app.theme);
        }
        AppMode::PlanInterviewAttachDoc(state) => {
            super::dialogs::draw_plan_interview_attach_doc_dialog(frame, state, &app.theme);
        }
        _ => {}
    }

    if let AppMode::PrNumberPrompt(state) = &app.mode {
        super::dialogs::draw_pr_number_prompt(frame, state, &app.theme);
    }

    if let AppMode::TodosHostReassign(state) = &app.mode {
        super::dialogs::draw_todos_host_reassign_dialog(frame, state, &app.theme);
    }

    // Drawn the same way from either surface: `draw_modal_overlay` clears the
    // viewport, so what the key was pressed in never shows through.
    if let AppMode::TodoImplementChoice(state) = &app.mode {
        super::dialogs::draw_todo_implement_choice_dialog(frame, state, &app.theme);
    }

    if let AppMode::TodoSpawnTarget(state) = &app.mode {
        super::dialogs::draw_todo_spawn_target_dialog(frame, state, &app.theme);
    }

    if let AppMode::TodoDeleteDisposition(state) = &app.mode {
        super::dialogs::draw_todo_delete_disposition_dialog(frame, state, &app.theme);
    }

    if let AppMode::ConfirmTodoReferenceCompletion(state) = &app.mode {
        super::dialogs::draw_todo_reference_completion_dialog(frame, state, &app.theme);
    }

    if let AppMode::RenamingSession(state) = &app.mode {
        super::dialogs::draw_rename_session_dialog(frame, state, &app.theme);
    }

    if let AppMode::RenamingFeature(state) = &app.mode {
        super::dialogs::draw_rename_feature_dialog(frame, state, &app.theme);
    }

    if let AppMode::SessionConfig(state) = &app.mode {
        super::dialogs::draw_session_config_dialog(frame, state, &app.theme);
    }

    if let AppMode::ProjectAgentConfig(state) = &app.mode {
        super::dialogs::draw_project_agent_config_dialog(frame, state, &app.theme);
    }

    if let AppMode::Help(state) = &app.mode
        && state.from_view.is_none()
    {
        let scroll = state.scroll_offset;
        let query = state.query.clone();
        let scroll = super::dialogs::draw_help(frame, scroll, &query, state.searching, &app.theme);
        if let AppMode::Help(state) = &mut app.mode {
            state.scroll_offset = scroll;
        }
    }

    if let AppMode::NotificationPicker(selected, None) = &app.mode {
        super::picker::draw_notification_picker(
            frame,
            &app.attention_rows(),
            &app.pending_inputs,
            *selected,
            app.config.nerd_font,
            &app.theme,
        );
    }

    if let AppMode::CommandPicker(state) = &app.mode {
        super::picker::draw_command_picker(frame, state, &app.theme);
    }

    if let AppMode::Searching(state) = &app.mode {
        super::dialogs::draw_search_dialog(frame, state, &app.theme);
    }

    if let AppMode::OpencodeSessionPicker(state) = &app.mode {
        super::picker::draw_opencode_session_picker(frame, state, &app.theme);
    }

    if matches!(app.mode, AppMode::ConfirmingOpencodeSession { .. }) {
        super::picker::draw_opencode_session_confirm(frame, &app.theme);
    }

    if let AppMode::ClaudeSessionPicker(state) = &app.mode {
        super::picker::draw_claude_session_picker(frame, state, &app.theme);
    }

    if matches!(app.mode, AppMode::ConfirmingClaudeSession { .. }) {
        super::picker::draw_claude_session_confirm(frame, &app.theme);
    }

    if let AppMode::CodexSessionPicker(state) = &app.mode {
        super::picker::draw_codex_session_picker(frame, state, &app.theme);
    }

    if matches!(app.mode, AppMode::ConfirmingCodexSession { .. }) {
        super::picker::draw_codex_session_confirm(frame, &app.theme);
    }

    if let AppMode::AntigravitySessionPicker(state) = &app.mode {
        super::picker::draw_antigravity_session_picker(frame, state, &app.theme);
    }

    if matches!(app.mode, AppMode::ConfirmingAntigravitySession { .. }) {
        super::picker::draw_antigravity_session_confirm(frame, &app.theme);
    }

    if let AppMode::StoppedSessionDialog(state) = &app.mode {
        super::dialogs::draw_stopped_session_dialog(frame, state, &app.theme);
    }

    if let AppMode::SessionPicker(state) = &app.mode {
        let usage = app.usage.get_data();
        super::picker::draw_session_picker(frame, state, &usage, app.config.nerd_font, &app.theme);
    }

    if let AppMode::NamingNewSession(state) = &app.mode {
        super::dialogs::draw_new_session_name_dialog(frame, state, &app.theme);
    }

    if let AppMode::BookmarkPicker(state) = &app.mode {
        let rows = app.bookmark_picker_rows();
        super::picker::draw_bookmark_picker(frame, state, &rows, &app.theme);
    }

    if let AppMode::DiffReviewPrompt(state) = &app.mode {
        super::dialogs::draw_diff_review_dialog(frame, state, &app.throbber_state, &app.theme);
    }

    if let AppMode::RunningHook(state) = &app.mode {
        super::dialogs::draw_running_hook_dialog(frame, state, &app.throbber_state, &app.theme);
    }

    if let AppMode::DeletingFeatureInProgress(state) = &app.mode {
        super::dialogs::draw_deleting_feature_dialog(frame, state, &app.throbber_state, &app.theme);
    }

    if let AppMode::HookPrompt(state) = &app.mode {
        super::dialogs::draw_hook_prompt_dialog(frame, state, &app.theme);
    }

    if let AppMode::ForkingFeature(state) = &app.mode {
        let allowed_agents = app.active_extension.allowed_agents();
        super::dialogs::draw_fork_feature_dialog(
            frame,
            state,
            allowed_agents.as_slice(),
            &app.theme,
        );
    }

    if let AppMode::ThemePicker(state) = &app.mode {
        super::dialogs::draw_theme_picker(
            frame,
            state,
            &app.config.theme,
            &app.theme,
            app.config.transparent_background,
        );
    }

    if let AppMode::ReviewHarnessPick(state) = &app.mode {
        super::dialogs::draw_review_harness_pick(frame, state, &app.theme);
    }

    if let AppMode::ReviewIntegrate(state) = &app.mode {
        super::dialogs::draw_review_integrate(frame, state, &app.theme);
    }

    if let AppMode::DebugLog(state) = &app.mode {
        super::dialogs::draw_debug_log(
            frame,
            &app.debug_log,
            state.scroll_offset,
            state.hide_perf_logs,
            &app.theme,
        );
    }

    if let AppMode::HarnessSetup(state) = &app.mode {
        super::dialogs::draw_harness_setup_dialog(frame, state, &app.throbber_state, &app.theme);
    }

    if let AppMode::PromptLibrary(state) = &app.mode {
        super::dialogs::draw_prompt_library(frame, state, app.message.as_deref(), &app.theme);
    }

    if let AppMode::PromptEditor(state) = &app.mode {
        super::dialogs::draw_prompt_editor(frame, state, &app.theme);
    }

    if let AppMode::PromptOverrides(state) = &app.mode {
        super::dialogs::draw_prompt_overrides(frame, state, &app.theme);
    }

    if let AppMode::PromptPrecall(pending) = &app.mode {
        super::dialogs::draw_prompt_precall(frame, pending, &app.theme);
    }

    if let AppMode::ReviewMemoryCompactConfirm(state) = &app.mode {
        let repo = app.repo_for_project_path(&state.workdir);
        let memory_paths = app.review_memory_paths(&repo);
        super::dialogs::draw_compact_confirm(
            frame,
            &state.confirm,
            memory_paths.for_scope(state.confirm.scope),
            &app.theme,
        );
    }

    if let AppMode::PlaceholderFill(state) = &app.mode {
        super::dialogs::draw_placeholder_fill(frame, state, &app.theme);
    }

    if let AppMode::SkillPicker(state) = &app.mode {
        super::dialogs::draw_skill_picker(frame, state, &app.theme);
    }

    if let AppMode::ConfigWizard(state) = &mut app.mode {
        super::dialogs::draw_config_wizard_dialog(frame, state, &app.theme);
    }

    if let AppMode::ContextSettings(state) = &app.mode {
        super::dialogs::draw_context_settings_dialog(frame, state, &app.theme);
    }

    if let AppMode::RemotePairing(state) = &app.mode {
        super::dialogs::draw_remote_pairing_dialog(frame, app, state);
    }

    draw_mode_context_bar(frame, &app.mode, &app.theme);
    match &app.mode {
        AppMode::DeletingFeatureInProgress(state) => {
            draw_feature_context_bar(frame, &state.project_name, &state.feature_name, &app.theme);
        }
        AppMode::RunningHook(state) => {
            draw_feature_context_bar(frame, &state.project_name, &state.branch, &app.theme);
        }
        AppMode::HookPrompt(state) => match &state.next {
            crate::app::HookNext::WorktreeCreated {
                project_name,
                branch,
                ..
            } => draw_feature_context_bar(frame, project_name, branch, &app.theme),
            crate::app::HookNext::StartFeature { pi, fi, .. }
            | crate::app::HookNext::StopFeature { pi, fi } => {
                if let Some(project) = app.store.projects.get(*pi)
                    && let Some(feature) = project.features.get(*fi)
                {
                    draw_feature_context_bar(frame, &project.name, &feature.name, &app.theme);
                }
            }
        },
        _ => {}
    }

    super::draw_toasts(frame, &app.toasts, &app.theme, chunks[2].height);
}

pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::agent_sidebar::*;
    use crate::project::TokenUsageSourceMatch;

    // The pre-extraction signatures, over the TUI's runtime signals.
    fn pr_triage_sidebar_text(app: &App, feature: &Feature) -> Option<String> {
        let project = app
            .store
            .projects
            .iter()
            .find(|p| p.features.iter().any(|f| f.id == feature.id))
            .unwrap();
        let runtime = app.tui_sidebar_runtime(project, feature, &feature.tmux_session);
        crate::app::agent_sidebar::pr_triage_sidebar_text(app, feature, &runtime)
    }

    fn fallback_sidebar_work_text(
        app: &App,
        project: &Project,
        feature: &Feature,
        view: &ViewState,
    ) -> Option<String> {
        let runtime = app.tui_sidebar_runtime(project, feature, &view.session);
        crate::app::agent_sidebar::fallback_sidebar_work_text(&runtime)
    }

    #[allow(dead_code)]
    fn pending_diff_review_work_text(
        app: &App,
        project: &Project,
        feature: &Feature,
    ) -> Option<String> {
        let runtime = app.tui_sidebar_runtime(project, feature, &feature.tmux_session);
        crate::app::agent_sidebar::pending_diff_review_work_text(&runtime.pending_inputs)
    }
    use crate::app::{App, PendingInput, ViewState};
    use crate::project::FeatureSession;
    use crate::project::{
        AgentKind, Feature, Project, ProjectStatus, ProjectStore, SessionKind, VibeMode,
    };
    use crate::token_tracking::{TokenUsageProvider, TokenUsageSource};
    use crate::traits::{MockTmuxOps, MockWorktreeOps};
    use ratatui::layout::Rect;
    use ratatui::{Terminal, backend::TestBackend};
    use std::collections::HashMap;
    use std::path::PathBuf;

    // ── centered_rect ─────────────────────────────────────────

    #[test]
    fn centered_rect_50_percent() {
        let area = Rect::new(0, 0, 100, 100);
        let result = centered_rect(50, 50, area);
        // Middle slice should be 50% of 100 = 50 in each dim
        assert_eq!(result.width, 50);
        assert_eq!(result.height, 50);
        // Should start at 25% offset
        assert_eq!(result.x, 25);
        assert_eq!(result.y, 25);
    }

    #[test]
    fn centered_rect_80_60_percent() {
        let area = Rect::new(0, 0, 100, 100);
        let result = centered_rect(80, 60, area);
        assert_eq!(result.width, 80);
        assert_eq!(result.height, 60);
        assert_eq!(result.x, 10);
        assert_eq!(result.y, 20);
    }

    #[test]
    fn centered_rect_fits_within_area() {
        let area = Rect::new(10, 5, 80, 40);
        let result = centered_rect(60, 50, area);
        // Result must be inside the original area
        assert!(result.x >= area.x);
        assert!(result.y >= area.y);
        assert!(result.x + result.width <= area.x + area.width);
        assert!(result.y + result.height <= area.y + area.height);
    }

    #[test]
    fn centered_rect_100_percent_fills_area() {
        let area = Rect::new(0, 0, 80, 40);
        let result = centered_rect(100, 100, area);
        assert_eq!(result.width, area.width);
        assert_eq!(result.height, area.height);
    }

    #[test]
    fn sidebar_usage_is_split_into_labeled_lines() {
        assert_eq!(
            format_sidebar_usage("16.0k in · 2.0k out · 21.8k eff · $0.07"),
            "Input: 16.0k tokens\nOutput: 2.0k tokens\nEffective: 21.8k tokens\nCost: $0.07"
        );
    }

    #[test]
    fn sidebar_usage_falls_back_when_format_is_unknown() {
        assert_eq!(
            format_sidebar_usage("tokens unavailable"),
            "Usage: tokens unavailable"
        );
    }

    #[test]
    fn expired_toasts_do_not_leave_stale_cells_behind() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.toasts.push(crate::app::Toast::new(
            "toast should disappear",
            crate::app::toast::ToastKind::Info,
        ));

        terminal
            .draw(|frame| draw(frame, &mut app))
            .expect("first draw");
        let first_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(first_rendered.contains("toast should disappear"));

        app.toasts.clear();
        terminal
            .draw(|frame| draw(frame, &mut app))
            .expect("second draw");
        let second_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(!second_rendered.contains("toast should disappear"));
    }

    #[test]
    fn viewing_mode_promotes_status_message_to_toast() {
        let mut app = App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.mode = crate::app::AppMode::Viewing(ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            "claude".into(),
            "Claude".into(),
            SessionKind::Claude,
            VibeMode::default(),
            false,
        ));
        app.message = Some("Transient pane feedback".into());

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| draw(frame, &mut app))
            .expect("draw pane view");

        assert!(app.message.is_none());
        assert_eq!(
            app.toasts.last().map(|toast| toast.message.as_str()),
            Some("Transient pane feedback")
        );
        let bottom_row = terminal
            .backend()
            .buffer()
            .content()
            .chunks(100)
            .last()
            .unwrap()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(!bottom_row.contains("Transient pane feedback"));
    }

    fn codex_feature_session(session_id: &str) -> FeatureSession {
        FeatureSession {
            id: "session-1".into(),
            kind: SessionKind::Codex,
            label: "Codex".into(),
            tmux_window: "codex".into(),
            claude_session_id: None,
            todo_reference: None,
            token_usage_source: Some(TokenUsageSource {
                provider: TokenUsageProvider::Codex,
                id: session_id.into(),
            }),
            token_usage_source_match: Some(TokenUsageSourceMatch::Exact),
            created_at: chrono::Utc::now(),
            command: None,
            on_stop: None,
            pre_check: None,
            status_text: None,
            token_usage: None,
            stopped: false,
        }
    }

    fn sidebar_usage_session(
        id: &str,
        kind: SessionKind,
        window: &str,
        label: &str,
        status_text: &str,
    ) -> FeatureSession {
        FeatureSession {
            id: id.into(),
            kind,
            label: label.into(),
            tmux_window: window.into(),
            claude_session_id: None,
            todo_reference: None,
            token_usage_source: None,
            token_usage_source_match: None,
            created_at: chrono::Utc::now(),
            command: None,
            on_stop: None,
            pre_check: None,
            status_text: Some(status_text.into()),
            token_usage: None,
            stopped: false,
        }
    }

    fn sidebar_usage_app(kind: SessionKind) -> App {
        let now = chrono::Utc::now();
        let feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![
                sidebar_usage_session(
                    "session-1",
                    kind.clone(),
                    "agent-1",
                    "Agent 1",
                    "1.0k in · 100 out · 1.5k eff · $0.01",
                ),
                sidebar_usage_session(
                    "session-2",
                    kind.clone(),
                    "agent-2",
                    "Agent 2",
                    "2.0k in · 200 out · 3.0k eff · $0.02",
                ),
            ],
            collapsed: false,
            mode: VibeMode::Vibeless,
            review: false,
            plan_mode: false,
            agent: AgentKind::Claude,
            enable_chrome: false,
            remote_control: false,
            pending_worktree_script: false,
            ready: false,
            status: ProjectStatus::Idle,
            created_at: now,
            last_accessed: now,
            summary: None,
            summary_updated_at: None,
            nickname: None,
            selected_plan_path: None,
            triage_source: None,
            review_source: None,
            issue_source: None,
        };
        App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![Project {
                    id: "proj-1".into(),
                    name: "demo".into(),
                    repo: PathBuf::from("/tmp/demo"),
                    collapsed: false,
                    features: vec![feature],
                    created_at: now,
                    preferred_agent: AgentKind::Claude,
                    is_git: false,
                    containerized: false,
                }],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        )
    }

    fn sidebar_usage_view(kind: SessionKind, window: &str, label: &str) -> ViewState {
        ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            window.into(),
            label.into(),
            kind,
            VibeMode::Vibeless,
            false,
        )
    }

    fn sidebar_context(
        used_tokens: u64,
        provenance: crate::context_tracking::ContextProvenance,
    ) -> crate::context_tracking::SessionContextState {
        let now = chrono::Utc::now();
        let mut state = crate::context_tracking::SessionContextState::default();
        state
            .accept_sample(
                crate::context_tracking::ContextUsageSample {
                    used_tokens,
                    context_limit: Some(100_000),
                    provenance,
                    sampled_at: now,
                    checked_at: now,
                    reset: crate::context_tracking::ContextResetMetadata::default(),
                },
                crate::context_tracking::ContextThresholds::default(),
            )
            .unwrap();
        state
    }

    #[test]
    fn select_sidebar_prompt_prefers_session_specific_prompt() {
        assert_eq!(
            select_sidebar_prompt(Some("session prompt"), Some("fallback prompt")),
            Some("session prompt".to_string())
        );
    }

    #[test]
    fn sidebar_prompt_text_falls_back_when_codex_session_prompt_is_missing() {
        let prompt = sidebar_prompt_text(None, Some("fallback prompt"));

        assert!(prompt.contains("fallback prompt"));
        assert!(!prompt.contains("leader l"));
        assert!(!prompt.contains("Preview:"));
    }

    #[test]
    fn sidebar_prompt_text_is_empty_when_no_prompt_is_available() {
        assert_eq!(sidebar_prompt_text(None, None), "");
    }

    #[test]
    fn sidebar_prompt_text_truncates_long_prompt_preview() {
        let prompt = sidebar_prompt_text(
            Some(
                "This is a much longer prompt preview that should be shortened once it crosses the sidebar limit for prompt text.",
            ),
            None,
        );

        assert_eq!(prompt, "This is a much longer prompt preview that shoul…");
    }

    #[test]
    fn compact_sidebar_text_truncates_summary_text() {
        let compacted = compact_sidebar_text(
            "This is a longer summary that should be shortened once it crosses the sidebar limit.",
            40,
        );

        assert_eq!(compacted, "This is a longer summary that should be…");
    }

    #[test]
    fn sidebar_status_activity_text_omits_activity_when_work_is_present() {
        assert_eq!(sidebar_status_activity_text(true, "Ready".into()), None);
        assert_eq!(
            sidebar_status_activity_text(false, "Ready".into()),
            Some("Ready".to_string())
        );
    }

    #[test]
    fn compose_sidebar_status_text_omits_missing_usage_lines() {
        assert_eq!(compose_sidebar_status_text(None, None, None), "");
        assert_eq!(
            compose_sidebar_status_text(Some("Ready".into()), None, None),
            "Activity: Ready"
        );
        assert_eq!(
            compose_sidebar_status_text(None, Some("Input: 1.2K tokens".into()), None),
            "Input: 1.2K tokens"
        );
    }

    #[test]
    fn append_model_status_line_adds_model_when_present() {
        assert_eq!(
            append_model_status_line("Activity: Ready".into(), Some("Model: gpt-5.5")),
            "Activity: Ready\nModel: gpt-5.5"
        );
        assert_eq!(
            append_model_status_line("Activity: Ready".into(), None),
            "Activity: Ready"
        );
    }

    #[test]
    fn compose_sidebar_summary_text_omits_missing_summary() {
        assert_eq!(compose_sidebar_summary_text(None, None), "");
        assert_eq!(
            compose_sidebar_summary_text(None, Some("Short summary".into())),
            "Short summary"
        );
    }

    #[test]
    fn format_codex_usage_source_confidence_omits_exact_match_label() {
        let session = codex_feature_session("sess-current");
        assert_eq!(
            format_codex_usage_source_confidence(&SessionKind::Codex, Some(&session)),
            None
        );
    }

    #[test]
    fn sidebar_usage_follows_selected_agent_window() {
        for kind in [
            SessionKind::Claude,
            SessionKind::Codex,
            SessionKind::Opencode,
        ] {
            let app = sidebar_usage_app(kind.clone());
            let first = build_agent_sidebar_data(
                &app,
                &sidebar_usage_view(kind.clone(), "agent-1", "Agent 1"),
            )
            .unwrap();
            let second =
                build_agent_sidebar_data(&app, &sidebar_usage_view(kind, "agent-2", "Agent 2"))
                    .unwrap();

            assert!(first.status_text.contains("Input: 1.0k tokens"));
            assert!(!first.status_text.contains("Input: 2.0k tokens"));
            assert!(second.status_text.contains("Input: 2.0k tokens"));
            assert!(!second.status_text.contains("Input: 1.0k tokens"));
        }
    }

    #[test]
    fn sidebar_data_resolves_direct_estimated_stale_and_reset_context_for_selected_session() {
        let mut app = sidebar_usage_app(SessionKind::Codex);
        let direct = sidebar_context(70_000, crate::context_tracking::ContextProvenance::Direct);
        let mut estimated = sidebar_context(
            85_000,
            crate::context_tracking::ContextProvenance::Estimated,
        );
        estimated.mark_unavailable(chrono::Utc::now());
        app.context_states.insert("session-1".into(), direct);
        app.context_states.insert("session-2".into(), estimated);
        app.context_hint_states.sync_all(&app.context_states);

        let first = build_agent_sidebar_data(
            &app,
            &sidebar_usage_view(SessionKind::Codex, "agent-1", "Agent 1"),
        )
        .unwrap();
        assert_eq!(
            first
                .context_snapshot
                .as_ref()
                .map(|snapshot| snapshot.provenance),
            Some(crate::context_tracking::ContextProvenance::Direct)
        );
        assert!(first.context_hint_visible);

        let second = build_agent_sidebar_data(
            &app,
            &sidebar_usage_view(SessionKind::Codex, "agent-2", "Agent 2"),
        )
        .unwrap();
        let second_snapshot = second.context_snapshot.as_ref().unwrap();
        assert_eq!(
            second_snapshot.provenance,
            crate::context_tracking::ContextProvenance::Estimated
        );
        assert_eq!(
            second_snapshot.freshness,
            crate::context_tracking::ContextFreshness::Stale
        );
        assert!(second.context_hint_visible);

        app.context_states.remove("session-2");
        app.context_hint_states.sync_all(&app.context_states);
        let unavailable = build_agent_sidebar_data(
            &app,
            &sidebar_usage_view(SessionKind::Codex, "agent-2", "Agent 2"),
        )
        .unwrap();
        assert!(unavailable.context_snapshot.is_none());
        assert!(!unavailable.context_hint_visible);

        let reset_event = crate::context_tracking::ContextResetEvent {
            reason: crate::context_tracking::ContextResetReason::Compaction,
            detected_at: chrono::Utc::now(),
        };
        app.context_states
            .get_mut("session-1")
            .unwrap()
            .begin_reset(None, reset_event);
        app.context_hint_states.sync_all(&app.context_states);
        let reset_pending = build_agent_sidebar_data(
            &app,
            &sidebar_usage_view(SessionKind::Codex, "agent-1", "Agent 1"),
        )
        .unwrap();
        assert!(reset_pending.context_snapshot.is_none());
        assert!(!reset_pending.context_hint_visible);
    }

    #[test]
    fn plan_sidebar_data_is_available_only_for_agent_harness_views() {
        for kind in [
            SessionKind::Claude,
            SessionKind::Codex,
            SessionKind::Opencode,
            SessionKind::Pi,
        ] {
            let app = sidebar_usage_app(kind.clone());
            let sidebar =
                build_agent_sidebar_data(&app, &sidebar_usage_view(kind, "agent-1", "Agent 1"))
                    .expect("agent harness should have sidebar data");
            assert_eq!(sidebar.plan_text, "No plan selected");
        }

        for kind in [
            SessionKind::Terminal,
            SessionKind::Nvim,
            SessionKind::Vscode,
            SessionKind::Todos,
            SessionKind::Custom,
        ] {
            let app = sidebar_usage_app(kind.clone());
            assert!(
                build_agent_sidebar_data(&app, &sidebar_usage_view(kind, "agent-1", "Agent 1"))
                    .is_none()
            );
        }
    }

    #[test]
    fn issue_source_is_included_in_agent_sidebar_data() {
        let mut app = sidebar_usage_app(SessionKind::Codex);
        app.store.projects[0].features[0].issue_source = Some(crate::project::IssueSource {
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            repository: "widget".to_string(),
            number: 42,
            comment_status: crate::project::IssueCommentStatus::Posted,
            comment_opt_out: false,
        });

        let sidebar = build_agent_sidebar_data(
            &app,
            &sidebar_usage_view(SessionKind::Codex, "agent-1", "Agent 1"),
        )
        .unwrap();
        assert_eq!(
            sidebar.issue_source_text.as_deref(),
            Some("Repository: github.com/acme/widget\nIssue: #42\nComment: Posted")
        );
    }

    #[test]
    fn plan_sidebar_label_reflects_the_background_loaded_effective_plan() {
        // The effective plan is resolved off the render thread by the
        // sidebar-load pipeline (see `App::sidebar_effective_plan_cache`),
        // not by `build_agent_sidebar_data` itself — populate the cache the
        // way `poll_sidebar_load_results` would to exercise that plumbing.
        let mut app = sidebar_usage_app(SessionKind::Codex);
        app.sidebar_effective_plan_cache.insert(
            "amf-feature".to_string(),
            "Current: AMF_PLAN.md".to_string(),
        );

        let sidebar = build_agent_sidebar_data(
            &app,
            &sidebar_usage_view(SessionKind::Codex, "agent-1", "Agent 1"),
        )
        .unwrap();

        assert_eq!(sidebar.plan_text, "Current: AMF_PLAN.md");
    }

    #[test]
    fn format_codex_usage_source_confidence_uses_inferred_match_label() {
        let mut session = codex_feature_session("sess-current");
        session.token_usage_source_match = Some(TokenUsageSourceMatch::Inferred);

        assert_eq!(
            format_codex_usage_source_confidence(&SessionKind::Codex, Some(&session)),
            Some("Usage source: inferred workdir match".to_string())
        );
    }

    fn store_with_claude_feature() -> (ProjectStore, Feature) {
        let now = chrono::Utc::now();
        let mut feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![],
            collapsed: false,
            mode: VibeMode::Vibeless,
            review: false,
            plan_mode: false,
            agent: AgentKind::Claude,
            enable_chrome: false,
            remote_control: false,
            pending_worktree_script: false,
            ready: false,
            status: ProjectStatus::Active,
            created_at: now,
            last_accessed: now,
            summary: None,
            summary_updated_at: None,
            nickname: None,
            selected_plan_path: None,
            triage_source: None,
            review_source: None,
            issue_source: None,
        };
        feature.add_session_named(SessionKind::Claude, "Claude 1".to_string());
        let project = Project {
            id: "proj-1".into(),
            name: "demo".into(),
            repo: PathBuf::from("/tmp/demo"),
            collapsed: false,
            features: vec![feature.clone()],
            created_at: now,
            preferred_agent: AgentKind::Claude,
            is_git: false,
            containerized: false,
        };
        (
            ProjectStore {
                version: 5,
                projects: vec![project],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            feature,
        )
    }

    #[test]
    fn pr_triage_sidebar_text_is_none_without_an_active_pr() {
        let (store, feature) = store_with_claude_feature();
        let app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );

        assert!(pr_triage_sidebar_text(&app, &feature).is_none());
    }

    #[test]
    fn issue_sidebar_text_shows_canonical_repository_and_number_only_when_linked() {
        let (_, mut feature) = store_with_claude_feature();
        assert!(issue_source_sidebar_text(&feature).is_none());

        feature.issue_source = Some(crate::project::IssueSource {
            host: "github.example.com".to_string(),
            owner: "acme".to_string(),
            repository: "widget".to_string(),
            number: 42,
            comment_status: crate::project::IssueCommentStatus::Failed(
                "request timed out".to_string(),
            ),
            comment_opt_out: false,
        });
        assert_eq!(
            issue_source_sidebar_text(&feature).as_deref(),
            Some("Repository: github.example.com/acme/widget\nIssue: #42\nComment: Failed")
        );
    }

    #[test]
    fn pr_triage_sidebar_text_reports_pr_open_count_and_no_line_without_a_count() {
        let (store, feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.active_prs.insert(
            feature.id.clone(),
            crate::app::ActivePrStatus {
                is_draft: false,
                branch: "feature".to_string(),
                head_sha: "abc123".to_string(),
                number: 321,
                unresolved_threads: Some(4),
            },
        );

        assert_eq!(
            pr_triage_sidebar_text(&app, &feature),
            Some("PR: #321 · 4 open".to_string())
        );

        app.active_prs
            .get_mut(&feature.id)
            .unwrap()
            .unresolved_threads = None;
        assert_eq!(
            pr_triage_sidebar_text(&app, &feature),
            Some("PR: #321".to_string())
        );

        app.active_prs.get_mut(&feature.id).unwrap().is_draft = true;
        assert_eq!(
            pr_triage_sidebar_text(&app, &feature),
            Some("PR: #321 · DRAFT".to_string())
        );
    }

    #[test]
    fn pr_triage_sidebar_text_adds_working_and_ai_review_lines() {
        let (mut store, _) = store_with_claude_feature();
        let dedicated_id = store.projects[0].features[0]
            .add_session_named(
                SessionKind::Claude,
                crate::app::pr_review::TRIAGE_SESSION_LABEL.to_string(),
            )
            .id
            .clone();
        let feature = store.projects[0].features[0].clone();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.active_prs.insert(
            feature.id.clone(),
            crate::app::ActivePrStatus {
                is_draft: false,
                branch: "feature".to_string(),
                head_sha: "abc123".to_string(),
                number: 321,
                unresolved_threads: Some(4),
            },
        );

        app.handle_ipc_message_value(serde_json::json!({
            "type": "thinking-start",
            "session_id": feature.tmux_session,
            "amf_feature_session_id": dedicated_id,
        }));
        assert_eq!(
            pr_triage_sidebar_text(&app, &feature),
            Some("PR: #321 · 4 open\nStatus: Working".to_string())
        );

        let pr = crate::github::PrRef {
            number: 321,
            head_sha: "abc123".to_string(),
            url: "https://github.com/o/r/pull/321".to_string(),
            owner: "o".to_string(),
            repo: "r".to_string(),
            head_ref: "main".to_string(),
        };
        let origin = crate::app::AiReviewState {
            questions: Default::default(),
            workdir: feature.workdir.clone(),
            pr,
            findings: Vec::new(),
            summary: None,
            attribution: None,
            selected: 0,
            detail_scroll: 0,
            detail_content_lines: 0,
            last_run: None,
            harness: None,
            harness_pick: None,
            harness_pick_origin: None,
            model: None,
            model_picked: false,
            reasoning: None,
            model_pick: None,
            finding_editor: None,
            post_confirm: None,
            marked: Default::default(),
            memory_status: None,
        };
        let (_tx, rx) = std::sync::mpsc::channel();
        app.ai_review_run.set_receiver_for_test(Some(rx));
        app.ai_review_run.set_origin_for_test(Some(origin));
        assert_eq!(
            pr_triage_sidebar_text(&app, &feature),
            Some("PR: #321 · 4 open\nStatus: Working\nAI review: Running".to_string())
        );
    }

    fn render_viewing_mode_with_active_pr(sidebar_visible: bool) -> String {
        let (store, feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.active_prs.insert(
            feature.id.clone(),
            crate::app::ActivePrStatus {
                is_draft: false,
                branch: "feature".to_string(),
                head_sha: "abc123".to_string(),
                number: 321,
                unresolved_threads: Some(4),
            },
        );
        let mut view = ViewState::new(
            "demo".to_string(),
            "feature".to_string(),
            feature.tmux_session.clone(),
            "claude".to_string(),
            "Claude".to_string(),
            SessionKind::Claude,
            VibeMode::default(),
            false,
        );
        view.sidebar_visible = sidebar_visible;
        app.mode = crate::app::AppMode::Viewing(view);

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    }

    #[test]
    fn viewing_mode_shows_ambient_pr_badge_when_sidebar_is_hidden() {
        let rendered = render_viewing_mode_with_active_pr(false);

        assert!(rendered.contains("PR #321"));
        assert!(rendered.contains("4 open"));
        assert!(!rendered.contains("PR Triage"));
    }

    #[test]
    fn ambient_pr_badge_marks_a_draft_pr() {
        let (store, feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.active_prs.insert(
            feature.id.clone(),
            crate::app::ActivePrStatus {
                is_draft: true,
                branch: "feature".to_string(),
                head_sha: "abc123".to_string(),
                number: 321,
                unresolved_threads: Some(4),
            },
        );
        let mut view = ViewState::new(
            "demo".to_string(),
            "feature".to_string(),
            feature.tmux_session.clone(),
            "claude".to_string(),
            "Claude".to_string(),
            SessionKind::Claude,
            VibeMode::default(),
            false,
        );
        view.sidebar_visible = false;

        let span = pr_triage_badge_span(&app, &view).expect("badge");
        assert_eq!(span.content.as_ref(), " [PR #321 · 4 open · DRAFT] ");
    }

    #[test]
    fn viewing_mode_shows_pr_triage_sidebar_box_instead_of_badge_when_sidebar_is_visible() {
        let rendered = render_viewing_mode_with_active_pr(true);

        assert!(rendered.contains("PR Triage"));
        assert!(rendered.contains("PR: #321"));
        assert!(rendered.contains("4 open"));
        assert!(!rendered.contains("[PR #321"));
    }

    fn pr_review_state_with_branches(
        pr_head_ref: &str,
        checked_out: &str,
    ) -> crate::app::PrReviewState {
        let pr = crate::github::PrRef {
            number: 321,
            head_sha: "abc123".to_string(),
            url: "https://github.com/o/r/pull/321".to_string(),
            owner: "o".to_string(),
            repo: "r".to_string(),
            head_ref: pr_head_ref.to_string(),
        };
        let review = crate::app::pr_review::normalize(pr, vec![], vec![], vec![], vec![]);
        crate::app::PrReviewState {
            workdir: PathBuf::from("/tmp/demo"),
            review,
            selected: 0,
            detail_scroll: 0,
            detail_content_lines: 0,
            hide_resolved: false,
            sort_mode: crate::app::pr_review::PrSortMode::default(),
            fix_target: crate::app::pr_review::FixTarget::default(),
            fix_target_picked: false,
            usage_baselines: HashMap::new(),
            review_harness: None,
            dedicated_session_label: crate::app::pr_review::TRIAGE_SESSION_LABEL.to_string(),
            harness_pick: None,
            new_feature_setup: None,
            integrate: None,
            fix_confirm: None,
            fix_vim_enabled: false,
            mark_pick: None,
            reply_kind_pick: None,
            reply: None,
            memory_add: None,
            marked: std::collections::HashSet::new(),
            pending_batch: false,
            checked_out_branch: Some(checked_out.to_string()),
            pending_ai_review_findings: 0,
            ai_review_last_run: None,
            investigations: Vec::new(),
            investigation_harness_pick: None,
            investigation_action_pick: None,
            investigation_follow_up: None,
            pending_follow_up: None,
            investigation_context: Default::default(),
        }
    }

    #[test]
    fn pr_review_pane_shows_ai_review_running_badge_for_its_own_workdir() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        let mut state = pr_review_state_with_branches("main", "main");
        state.pending_ai_review_findings = 3;
        state.ai_review_last_run = Some(crate::app::ai_review::AiReviewRun {
            ran_at: chrono::Local::now(),
            outcome: crate::app::ai_review::AiReviewRunOutcome::Error("cached failure".to_string()),
        });
        let workdir = state.workdir.clone();
        app.mode = crate::app::AppMode::PrReview(state);

        let pr = crate::github::PrRef {
            number: 321,
            head_sha: "abc123".to_string(),
            url: "https://github.com/o/r/pull/321".to_string(),
            owner: "o".to_string(),
            repo: "r".to_string(),
            head_ref: "main".to_string(),
        };
        let (_tx, rx) = std::sync::mpsc::channel();
        app.ai_review_run.set_receiver_for_test(Some(rx));
        app.ai_review_run
            .set_origin_for_test(Some(crate::app::AiReviewState {
                questions: Default::default(),
                workdir,
                pr,
                findings: Vec::new(),
                summary: None,
                attribution: None,
                selected: 0,
                detail_scroll: 0,
                detail_content_lines: 0,
                last_run: None,
                harness: None,
                harness_pick: None,
                harness_pick_origin: None,
                model: None,
                model_picked: false,
                reasoning: None,
                model_pick: None,
                finding_editor: None,
                post_confirm: None,
                marked: Default::default(),
                memory_status: None,
            }));

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(rendered.contains("AI review running"));
        assert!(!rendered.contains("AI review pending"));
        assert!(!rendered.contains("AI review failed"));
    }

    #[test]
    fn pr_review_pane_omits_ai_review_badge_when_nothing_is_running() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.mode = crate::app::AppMode::PrReview(pr_review_state_with_branches("main", "main"));

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(!rendered.contains("AI review running"));
        assert!(!rendered.contains("AI review pending"));
    }

    #[test]
    fn pr_review_pane_shows_completed_pending_ai_review_count() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        let mut state = pr_review_state_with_branches("main", "main");
        state.pending_ai_review_findings = 3;
        app.mode = crate::app::AppMode::PrReview(state);

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(rendered.contains("AI review pending: 3"));
    }

    #[test]
    fn pr_review_pane_shows_completed_zero_finding_result() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        let mut state = pr_review_state_with_branches("main", "main");
        state.ai_review_last_run = Some(crate::app::ai_review::AiReviewRun {
            ran_at: chrono::Local::now(),
            outcome: crate::app::ai_review::AiReviewRunOutcome::Findings(0),
        });
        app.mode = crate::app::AppMode::PrReview(state);

        let backend = TestBackend::new(160, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(rendered.contains("[AI review: no findings (now)]"));
    }

    #[test]
    fn pr_review_pane_shows_failed_result_without_error_details() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        let mut state = pr_review_state_with_branches("main", "main");
        state.ai_review_last_run = Some(crate::app::ai_review::AiReviewRun {
            ran_at: chrono::Local::now(),
            outcome: crate::app::ai_review::AiReviewRunOutcome::Error(
                "sensitive worker detail".to_string(),
            ),
        });
        app.mode = crate::app::AppMode::PrReview(state);

        let backend = TestBackend::new(160, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(rendered.contains("[AI review failed (now)]"));
        assert!(!rendered.contains("sensitive worker detail"));
    }

    #[test]
    fn pending_findings_take_precedence_over_cached_zero_result() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        let mut state = pr_review_state_with_branches("main", "main");
        state.pending_ai_review_findings = 2;
        state.ai_review_last_run = Some(crate::app::ai_review::AiReviewRun {
            ran_at: chrono::Local::now(),
            outcome: crate::app::ai_review::AiReviewRunOutcome::Findings(0),
        });
        app.mode = crate::app::AppMode::PrReview(state);

        let backend = TestBackend::new(160, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(rendered.contains("AI review pending: 2"));
        assert!(!rendered.contains("no findings"));
    }

    #[test]
    fn pr_review_pane_shows_branch_mismatch_banner_when_workdir_branch_differs() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.mode =
            crate::app::AppMode::PrReview(pr_review_state_with_branches("main", "other-branch"));

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(rendered.contains("reviewing PR for branch"));
        assert!(rendered.contains("other-branch"));
    }

    #[test]
    fn pr_review_pane_hides_branch_mismatch_banner_when_branches_match() {
        let (store, _feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.mode = crate::app::AppMode::PrReview(pr_review_state_with_branches("main", "main"));

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(!rendered.contains("reviewing PR for branch"));
    }

    #[test]
    fn compose_mode_still_shows_the_ambient_pr_badge_with_sidebar_hidden() {
        let (store, feature) = store_with_claude_feature();
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.active_prs.insert(
            feature.id.clone(),
            crate::app::ActivePrStatus {
                is_draft: false,
                branch: "feature".to_string(),
                head_sha: "abc123".to_string(),
                number: 321,
                unresolved_threads: Some(4),
            },
        );
        let mut view = ViewState::new(
            "demo".to_string(),
            "feature".to_string(),
            feature.tmux_session.clone(),
            "claude".to_string(),
            "Claude".to_string(),
            SessionKind::Claude,
            VibeMode::default(),
            false,
        );
        view.sidebar_visible = false;
        assert!(
            pr_triage_badge_span(&app, &view).is_some(),
            "expected a badge span before entering Compose mode"
        );
        app.mode = crate::app::AppMode::Compose(crate::app::ComposeState::new(
            view,
            feature.workdir.clone(),
            String::new(),
            Vec::new(),
        ));

        let backend = TestBackend::new(140, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(rendered.contains("PR #321"));
        assert!(rendered.contains("4 open"));
    }

    #[test]
    fn fallback_sidebar_work_text_prefers_pending_input_message() {
        let now = chrono::Utc::now();
        let feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![codex_feature_session("sess-current")],
            collapsed: false,
            mode: VibeMode::Vibeless,
            review: false,
            plan_mode: false,
            agent: AgentKind::Codex,
            enable_chrome: false,
            remote_control: false,
            pending_worktree_script: false,
            ready: false,
            status: ProjectStatus::Idle,
            created_at: now,
            last_accessed: now,
            summary: None,
            summary_updated_at: None,
            nickname: None,
            selected_plan_path: None,
            triage_source: None,
            review_source: None,
            issue_source: None,
        };
        let project = Project {
            id: "proj-1".into(),
            name: "demo".into(),
            repo: PathBuf::from("/tmp/demo"),
            collapsed: false,
            features: vec![feature.clone()],
            created_at: now,
            preferred_agent: AgentKind::Codex,
            is_git: false,
            containerized: false,
        };
        let mut app = App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![project.clone()],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.pending_inputs.push(PendingInput {
            session_id: "amf-feature".into(),
            cwd: "/tmp/demo".into(),
            message: "Need approval before applying the patch.".into(),
            notification_type: "input-request".into(),
            file_path: PathBuf::new(),
            target_file_path: None,
            relative_path: None,
            change_id: None,
            tool: None,
            old_snippet: None,
            new_snippet: None,
            original_file: None,
            proposed_file: None,
            is_new_file: None,
            reason: None,
            response_file: None,
            project_name: Some("demo".into()),
            feature_name: Some("feature".into()),
            proceed_signal: None,
            request_id: None,
            reply_socket: None,
        });

        let view = ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            "codex".into(),
            "Codex".into(),
            SessionKind::Codex,
            VibeMode::Vibeless,
            false,
        );

        assert_eq!(
            fallback_sidebar_work_text(&app, &project, &feature, &view).as_deref(),
            Some("State: waiting for input\nRequest: Need approval before applying the patch.")
        );
    }

    #[test]
    fn pending_diff_review_updates_claude_sidebar_work_text() {
        let now = chrono::Utc::now();
        let feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![FeatureSession {
                id: "session-1".into(),
                kind: SessionKind::Claude,
                label: "Claude".into(),
                tmux_window: "claude".into(),
                claude_session_id: Some("claude-session".into()),
                todo_reference: None,
                token_usage_source: None,
                token_usage_source_match: None,
                created_at: now,
                command: None,
                on_stop: None,
                pre_check: None,
                status_text: None,
                token_usage: None,
                stopped: false,
            }],
            collapsed: false,
            mode: VibeMode::Vibeless,
            review: false,
            plan_mode: false,
            agent: AgentKind::Claude,
            enable_chrome: false,
            remote_control: false,
            pending_worktree_script: false,
            ready: false,
            status: ProjectStatus::Idle,
            created_at: now,
            last_accessed: now,
            summary: None,
            summary_updated_at: None,
            nickname: None,
            selected_plan_path: None,
            triage_source: None,
            review_source: None,
            issue_source: None,
        };
        let project = Project {
            id: "proj-1".into(),
            name: "demo".into(),
            repo: PathBuf::from("/tmp/demo"),
            collapsed: false,
            features: vec![feature.clone()],
            created_at: now,
            preferred_agent: AgentKind::Claude,
            is_git: false,
            containerized: false,
        };
        let mut app = App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![project],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.pending_inputs.push(PendingInput {
            session_id: "amf-feature".into(),
            cwd: "/tmp/demo".into(),
            message: "Review the change before continuing.".into(),
            notification_type: "diff-review".into(),
            file_path: PathBuf::new(),
            target_file_path: Some("src/main.rs".into()),
            relative_path: Some("src/main.rs".into()),
            change_id: None,
            tool: Some("Edit".into()),
            old_snippet: None,
            new_snippet: None,
            original_file: None,
            proposed_file: None,
            is_new_file: None,
            reason: None,
            response_file: None,
            project_name: Some("demo".into()),
            feature_name: Some("feature".into()),
            proceed_signal: None,
            request_id: None,
            reply_socket: None,
        });

        let view = ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            "claude".into(),
            "Claude".into(),
            SessionKind::Claude,
            VibeMode::Vibeless,
            false,
        );

        let sidebar = build_agent_sidebar_data(&app, &view).unwrap();
        assert_eq!(
            sidebar.work_text.as_deref(),
            Some(
                "State: waiting for diff review\nRequest: Review the change before continuing.\nHint: use leader V if the review prompt is not appearing."
            )
        );
    }

    #[test]
    fn pending_change_reason_updates_claude_sidebar_work_text() {
        let now = chrono::Utc::now();
        let feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![FeatureSession {
                id: "session-1".into(),
                kind: SessionKind::Claude,
                label: "Claude".into(),
                tmux_window: "claude".into(),
                claude_session_id: Some("claude-session".into()),
                todo_reference: None,
                token_usage_source: None,
                token_usage_source_match: None,
                created_at: now,
                command: None,
                on_stop: None,
                pre_check: None,
                status_text: None,
                token_usage: None,
                stopped: false,
            }],
            collapsed: false,
            mode: VibeMode::Vibeless,
            review: false,
            plan_mode: false,
            agent: AgentKind::Claude,
            enable_chrome: false,
            remote_control: false,
            pending_worktree_script: false,
            ready: false,
            status: ProjectStatus::Idle,
            created_at: now,
            last_accessed: now,
            summary: None,
            summary_updated_at: None,
            nickname: None,
            selected_plan_path: None,
            triage_source: None,
            review_source: None,
            issue_source: None,
        };
        let project = Project {
            id: "proj-1".into(),
            name: "demo".into(),
            repo: PathBuf::from("/tmp/demo"),
            collapsed: false,
            features: vec![feature.clone()],
            created_at: now,
            preferred_agent: AgentKind::Claude,
            is_git: false,
            containerized: false,
        };
        let mut app = App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![project],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.pending_inputs.push(PendingInput {
            session_id: "amf-feature".into(),
            cwd: "/tmp/demo".into(),
            message: "".into(),
            notification_type: "change-reason".into(),
            file_path: PathBuf::new(),
            target_file_path: Some("src/main.rs".into()),
            relative_path: Some("src/main.rs".into()),
            change_id: None,
            tool: Some("Edit".into()),
            old_snippet: None,
            new_snippet: None,
            original_file: None,
            proposed_file: None,
            is_new_file: None,
            reason: None,
            response_file: None,
            project_name: Some("demo".into()),
            feature_name: Some("feature".into()),
            proceed_signal: None,
            request_id: None,
            reply_socket: None,
        });

        let view = ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            "claude".into(),
            "Claude".into(),
            SessionKind::Claude,
            VibeMode::Vibeless,
            false,
        );

        let sidebar = build_agent_sidebar_data(&app, &view).unwrap();
        assert_eq!(
            sidebar.work_text.as_deref(),
            Some(
                "State: waiting for change reason\nRequest: Explain why this change is needed.\nHint: use leader V if the review prompt is not appearing."
            )
        );
    }

    #[test]
    fn pending_diff_review_updates_opencode_sidebar_work_text() {
        let now = chrono::Utc::now();
        let feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![FeatureSession {
                id: "session-1".into(),
                kind: SessionKind::Opencode,
                label: "Opencode".into(),
                tmux_window: "opencode".into(),
                claude_session_id: None,
                todo_reference: None,
                token_usage_source: None,
                token_usage_source_match: None,
                created_at: now,
                command: None,
                on_stop: None,
                pre_check: None,
                status_text: None,
                token_usage: None,
                stopped: false,
            }],
            collapsed: false,
            mode: VibeMode::Vibeless,
            review: false,
            plan_mode: false,
            agent: AgentKind::Opencode,
            enable_chrome: false,
            remote_control: false,
            pending_worktree_script: false,
            ready: false,
            status: ProjectStatus::Idle,
            created_at: now,
            last_accessed: now,
            summary: None,
            summary_updated_at: None,
            nickname: None,
            selected_plan_path: None,
            triage_source: None,
            review_source: None,
            issue_source: None,
        };
        let project = Project {
            id: "proj-1".into(),
            name: "demo".into(),
            repo: PathBuf::from("/tmp/demo"),
            collapsed: false,
            features: vec![feature.clone()],
            created_at: now,
            preferred_agent: AgentKind::Opencode,
            is_git: false,
            containerized: false,
        };
        let mut app = App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![project],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.pending_inputs.push(PendingInput {
            session_id: "amf-feature".into(),
            cwd: "/tmp/demo".into(),
            message: "Review the change before continuing.".into(),
            notification_type: "diff-review".into(),
            file_path: PathBuf::new(),
            target_file_path: Some("src/main.rs".into()),
            relative_path: Some("src/main.rs".into()),
            change_id: None,
            tool: Some("Edit".into()),
            old_snippet: None,
            new_snippet: None,
            original_file: None,
            proposed_file: None,
            is_new_file: None,
            reason: None,
            response_file: None,
            project_name: Some("demo".into()),
            feature_name: Some("feature".into()),
            proceed_signal: None,
            request_id: None,
            reply_socket: None,
        });

        let view = ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            "opencode".into(),
            "Opencode".into(),
            SessionKind::Opencode,
            VibeMode::Vibeless,
            false,
        );

        let sidebar = build_agent_sidebar_data(&app, &view).unwrap();
        assert_eq!(
            sidebar.work_text.as_deref(),
            Some(
                "State: waiting for diff review\nRequest: Review the change before continuing.\nHint: use leader V if the review prompt is not appearing."
            )
        );
    }

    #[test]
    fn build_agent_sidebar_data_still_builds_for_codex_with_plan_sources_present() {
        let now = chrono::Utc::now();
        let feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![codex_feature_session("sess-current")],
            collapsed: false,
            mode: VibeMode::Vibeless,
            review: false,
            plan_mode: false,
            agent: AgentKind::Codex,
            enable_chrome: false,
            remote_control: false,
            pending_worktree_script: false,
            ready: false,
            status: ProjectStatus::Idle,
            created_at: now,
            last_accessed: now,
            summary: None,
            summary_updated_at: None,
            nickname: None,
            selected_plan_path: None,
            triage_source: None,
            review_source: None,
            issue_source: None,
        };
        let project = Project {
            id: "proj-1".into(),
            name: "demo".into(),
            repo: PathBuf::from("/tmp/demo"),
            collapsed: false,
            features: vec![feature],
            created_at: now,
            preferred_agent: AgentKind::Codex,
            is_git: false,
            containerized: false,
        };
        let mut app = App::new_for_test(
            ProjectStore {
                version: 5,
                projects: vec![project],
                session_bookmarks: vec![],
                available_harnesses: vec![],
                prompt_templates: Vec::new(),
                extra: HashMap::new(),
            },
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.sidebar_model_cache
            .insert("amf-feature".into(), "Model: gpt-5.5".into());
        app.sidebar_plan_cache
            .insert("amf-feature".into(), "Plan\n1. Inspect\n2. Patch".into());
        app.apply_codex_live_event(
            "amf-feature",
            &serde_json::json!({
                "type": "plan",
                "payload": { "text": "1. Inspect\n2. Patch" }
            }),
        );

        let view = ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            "codex".into(),
            "Codex".into(),
            SessionKind::Codex,
            VibeMode::Vibeless,
            false,
        );

        let sidebar = build_agent_sidebar_data(&app, &view).unwrap();
        assert_eq!(sidebar.agent_kind, SessionKind::Codex);
        assert!(sidebar.status_text.contains("Model: gpt-5.5"));
    }
}
