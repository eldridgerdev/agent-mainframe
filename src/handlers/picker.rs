use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};
use serde_json::json;

use crate::app::{
    App, AppMode, CodexDebugCommand, CommandAction, NewSessionNameState, NewSessionTarget,
    Selection,
};
use crate::project::SessionKind;
use crate::tmux::TmuxManager;

fn markdown_file_matches_plan_filter(
    state: &crate::app::MarkdownFilePickerState,
    index: usize,
) -> bool {
    state
        .files
        .get(index)
        .map(|path| {
            crate::markdown::markdown_view_relative_label(
                path,
                &state.workdir,
                state.repo_root.as_deref(),
            )
            .to_ascii_lowercase()
            .contains("plan")
        })
        .unwrap_or(false)
}

fn visible_markdown_file_indices(state: &crate::app::MarkdownFilePickerState) -> Vec<usize> {
    let mut matches: Vec<(usize, usize)> = (0..state.files.len())
        .filter(|&idx| !state.plan_only || markdown_file_matches_plan_filter(state, idx))
        .filter_map(|idx| {
            let path = state.files.get(idx)?;
            let score = crate::app::util::markdown_file_picker_score(
                path,
                &state.workdir,
                state.repo_root.as_deref(),
                &state.query,
            )?;
            Some((idx, score))
        })
        .collect();

    matches.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    matches.into_iter().map(|(idx, _)| idx).collect()
}

fn clamp_markdown_picker_selection(state: &mut crate::app::MarkdownFilePickerState) {
    let visible = visible_markdown_file_indices(state);
    if visible.is_empty() {
        state.selected = 0;
    } else if !visible.contains(&state.selected) {
        state.selected = visible[0];
    }
}

pub fn handle_command_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::CommandPicker(state) = old_mode
                && let Some(view) = state.from_view
            {
                app.mode = AppMode::Viewing(view);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::CommandPicker(ref mut state) = app.mode {
                let len = state.commands.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::CommandPicker(ref mut state) = app.mode {
                let len = state.commands.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::CommandPicker(state) = old_mode {
                let selected_command = state.commands.get(state.selected).cloned();
                let return_view = state.from_view.clone();

                if let Some(command) = selected_command {
                    match command.action {
                        CommandAction::Local { command } => match command {
                            crate::app::LocalCommand::OpenDebugLog => {
                                app.open_debug_log(return_view.clone());
                            }
                            crate::app::LocalCommand::RefreshNotifications => {
                                app.refresh_status_and_notifications();
                                if let Some(view) = return_view.clone() {
                                    app.mode = AppMode::Viewing(view);
                                }
                            }
                            crate::app::LocalCommand::CheckPendingDiffReview => {
                                app.check_pending_diff_review()?;
                                if let Some(view) = return_view.clone()
                                    && matches!(app.mode, AppMode::Normal)
                                {
                                    app.mode = AppMode::Viewing(view);
                                }
                            }
                            crate::app::LocalCommand::PlanInterview => {
                                // The interview owns the whole screen, so it
                                // deliberately does not return to `from_view`.
                                app.start_plan_interview_for_selected_feature();
                            }
                            crate::app::LocalCommand::ChangeVibeMode(mode) => {
                                match app.change_selected_feature_vibe_mode(
                                    mode.clone(),
                                    return_view.as_ref(),
                                ) {
                                    Ok(()) => app.push_toast_success(format!(
                                        "Vibe mode changed to {}; restart agent sessions to apply",
                                        mode.display_name()
                                    )),
                                    Err(err) => app.push_toast_error(err.to_string()),
                                }
                            }
                        },
                        CommandAction::CodexLiveDemo(debug_command) => {
                            if let Some(session_id) =
                                app.command_picker_codex_target(state.from_view.as_ref())
                            {
                                let event = codex_debug_event(debug_command);
                                app.apply_codex_live_event(&session_id, &event);
                                app.push_toast_success(format!(
                                    "Applied '{}'",
                                    command.name.as_str()
                                ));
                            } else {
                                app.push_toast_warning("No Codex session selected");
                            }
                        }
                        CommandAction::SlashCommand => {
                            let command_text = format!("/{}", command.name);

                            let tmux_info = if let Some(ref view) = state.from_view {
                                Some((view.session.clone(), view.window.clone()))
                            } else if let Some((_, feature)) = app.selected_feature() {
                                let window = feature
                                    .sessions
                                    .iter()
                                    .find(|s| {
                                        matches!(
                                            s.kind,
                                            SessionKind::Claude
                                                | SessionKind::Opencode
                                                | SessionKind::Codex
                                                | SessionKind::Antigravity
                                        )
                                    })
                                    .map(|s| s.tmux_window.clone())
                                    .unwrap_or_else(|| "terminal".into());
                                Some((feature.tmux_session.clone(), window))
                            } else {
                                None
                            };

                            if let Some((session, window)) = &tmux_info {
                                let _ = TmuxManager::send_literal(session, window, &command_text);
                                let _ = TmuxManager::send_key_name(session, window, "Enter");
                                app.push_toast_success(format!("Sent '{}'", command_text));
                            } else {
                                app.push_toast_warning("No active session to send to");
                            }
                        }
                    }
                }

                if let Some(mut view) = return_view
                    && matches!(app.mode, AppMode::Normal)
                {
                    if let Some(feature) = app.feature_for_view(&view) {
                        view.note_saved_vibe_mode(&feature.mode);
                    }
                    app.mode = AppMode::Viewing(view);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn codex_debug_event(command: CodexDebugCommand) -> serde_json::Value {
    match command {
        CodexDebugCommand::PlanDemo => json!({
            "type": "plan",
            "thread_id": "thread-demo",
            "payload": {
                "text": "1. Inspect reducer\n2. Patch sidebar\n3. Re-run tests"
            }
        }),
        CodexDebugCommand::WorkChangeReasonDemo => json!({
            "type": "fileChange",
            "payload": {
                "relative_path": "src/app/codex_live.rs",
                "status": "needs-reason",
                "tool": "Edit"
            }
        }),
        CodexDebugCommand::WorkDiffReviewDemo => json!({
            "type": "fileChange",
            "payload": {
                "relative_path": "src/ui/dashboard.rs",
                "status": "needs-review",
                "tool": "Edit",
                "message": "Review the change before continuing."
            }
        }),
        CodexDebugCommand::WorkCommandDemo => json!({
            "type": "commandExecution",
            "payload": {
                "command": "cargo test codex_sidebar -- --nocapture",
                "phase": "running"
            }
        }),
        CodexDebugCommand::WorkFileDemo => json!({
            "type": "fileChange",
            "payload": {
                "relative_path": "src/ui/dashboard.rs",
                "status": "proposed"
            }
        }),
        CodexDebugCommand::WorkInputDemo => json!({
            "type": "requestUserInput",
            "payload": {
                "prompt": "Need approval before applying the patch."
            }
        }),
        CodexDebugCommand::ClearInputDemo => json!({
            "type": "inputResolved"
        }),
    }
}

pub fn handle_syntax_language_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    let operation_running = matches!(
        &app.mode,
        AppMode::SyntaxLanguagePicker(state) if state.operation.is_some()
    );

    if operation_running {
        if matches!(key, KeyCode::Esc | KeyCode::Char('q')) {
            app.push_toast_warning("Wait for the syntax operation to finish");
        }
        return Ok(());
    }

    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.close_syntax_language_picker();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::SyntaxLanguagePicker(state) = &mut app.mode {
                let len = state.languages.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::SyntaxLanguagePicker(state) = &mut app.mode {
                let len = state.languages.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter | KeyCode::Char('i') => {
            app.syntax_picker_install_selected();
        }
        KeyCode::Char('x') | KeyCode::Delete => {
            app.syntax_picker_uninstall_selected();
        }
        KeyCode::Char('r') => {
            app.refresh_syntax_language_picker();
            if let AppMode::SyntaxLanguagePicker(state) = &mut app.mode {
                state.notice = Some("Refreshed syntax parser status".into());
            }
        }
        _ => {}
    }

    Ok(())
}

pub fn handle_markdown_file_picker_key(app: &mut App, key: KeyEvent) -> Result<()> {
    // While filtering, printable keys belong to the query, including the
    // keys that navigate or toggle filters in selection mode.
    if let AppMode::MarkdownFilePicker(state) = &mut app.mode
        && state.search_active
        && !key.modifiers.intersects(
            crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
        )
        && let KeyCode::Char(c) = key.code
    {
        state.query.push(c);
        clamp_markdown_picker_selection(state);
        return Ok(());
    }
    match key {
        KeyEvent {
            code: KeyCode::Esc, ..
        } => {
            if let AppMode::MarkdownFilePicker(state) = &mut app.mode
                && state.search_active
            {
                state.search_active = false;
                return Ok(());
            }

            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::MarkdownFilePicker(state) = old_mode
                && let Some(view) = state.from_view
            {
                app.mode = AppMode::Viewing(view);
            }
        }
        KeyEvent {
            code: KeyCode::Char('q'),
            modifiers,
            ..
        } if modifiers.is_empty() => {
            if let AppMode::MarkdownFilePicker(state) = &mut app.mode
                && state.search_active
            {
                state.query.push('q');
                clamp_markdown_picker_selection(state);
                return Ok(());
            }

            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::MarkdownFilePicker(state) = old_mode
                && let Some(view) = state.from_view
            {
                app.mode = AppMode::Viewing(view);
            }
        }
        KeyEvent {
            code: KeyCode::Down | KeyCode::Tab | KeyCode::Char('j'),
            ..
        } => {
            if let AppMode::MarkdownFilePicker(ref mut state) = app.mode {
                clamp_markdown_picker_selection(state);
                let visible = visible_markdown_file_indices(state);
                if !visible.is_empty() {
                    let pos = visible
                        .iter()
                        .position(|&idx| idx == state.selected)
                        .unwrap_or(0);
                    state.selected = visible[(pos + 1) % visible.len()];
                }
            }
        }
        KeyEvent {
            code: KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k'),
            ..
        } => {
            if let AppMode::MarkdownFilePicker(ref mut state) = app.mode {
                clamp_markdown_picker_selection(state);
                let visible = visible_markdown_file_indices(state);
                if !visible.is_empty() {
                    let pos = visible
                        .iter()
                        .position(|&idx| idx == state.selected)
                        .unwrap_or(0);
                    state.selected = if pos == 0 {
                        *visible.last().unwrap()
                    } else {
                        visible[pos - 1]
                    };
                }
            }
        }
        KeyEvent {
            code: KeyCode::Char('p'),
            modifiers,
            ..
        } if modifiers.is_empty() => {
            if let AppMode::MarkdownFilePicker(state) = &mut app.mode
                && state.search_active
            {
                state.query.push('p');
                clamp_markdown_picker_selection(state);
                return Ok(());
            }

            if let AppMode::MarkdownFilePicker(state) = &app.mode
                && let crate::app::MarkdownFilePickerPurpose::SelectPlan { feature_id } =
                    &state.purpose
            {
                let feature_id = feature_id.clone();
                app.start_plan_interview_for_feature_id(&feature_id);
                return Ok(());
            }

            if let AppMode::MarkdownFilePicker(ref mut state) = app.mode {
                state.plan_only = !state.plan_only;
                clamp_markdown_picker_selection(state);
            }
        }
        KeyEvent {
            code: KeyCode::Char('/'),
            ..
        } => {
            if let AppMode::MarkdownFilePicker(ref mut state) = app.mode {
                if state.search_active {
                    state.query.push('/');
                } else {
                    state.search_active = true;
                    state.query.clear();
                }
                clamp_markdown_picker_selection(state);
            }
        }
        KeyEvent {
            code: KeyCode::Backspace,
            ..
        } => {
            if let AppMode::MarkdownFilePicker(ref mut state) = app.mode
                && state.search_active
            {
                state.query.pop();
                clamp_markdown_picker_selection(state);
            }
        }
        KeyEvent {
            code: KeyCode::Char(c),
            modifiers,
            ..
        } if modifiers.is_empty() => {
            if let AppMode::MarkdownFilePicker(ref mut state) = app.mode
                && state.search_active
            {
                state.query.push(c);
                clamp_markdown_picker_selection(state);
            }
        }
        KeyEvent {
            code: KeyCode::Enter,
            ..
        } => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::MarkdownFilePicker(mut state) = old_mode {
                clamp_markdown_picker_selection(&mut state);
                let visible = visible_markdown_file_indices(&state);
                let path = visible
                    .iter()
                    .find(|&&idx| idx == state.selected)
                    .and_then(|idx| state.files.get(*idx).cloned());
                if let (Some(path), Some(view)) = (path, state.from_view.clone()) {
                    let path = match &state.purpose {
                        crate::app::MarkdownFilePickerPurpose::Browse => path,
                        crate::app::MarkdownFilePickerPurpose::SelectPlan { feature_id } => {
                            match app.persist_selected_plan_path(feature_id, &state.workdir, &path)
                            {
                                Ok(path) => path,
                                Err(error) => {
                                    app.push_toast_error(format!("Could not select plan: {error}"));
                                    app.mode = AppMode::MarkdownFilePicker(state);
                                    return Ok(());
                                }
                            }
                        }
                    };
                    let current_plan = matches!(
                        state.purpose,
                        crate::app::MarkdownFilePickerPurpose::SelectPlan { .. }
                    );
                    let return_to_picker = Some(crate::app::MarkdownFilePickerState {
                        files: state.files,
                        selected: state.selected,
                        plan_only: state.plan_only,
                        search_active: state.search_active,
                        query: state.query,
                        workdir: state.workdir.clone(),
                        repo_root: state.repo_root.clone(),
                        purpose: state.purpose,
                        from_view: Some(view.clone()),
                    });
                    return app.open_markdown_viewer_path(
                        path,
                        state.workdir,
                        state.repo_root,
                        view,
                        return_to_picker,
                        current_plan,
                    );
                }
                app.mode = AppMode::MarkdownFilePicker(state);
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_notification_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            let from_view = match std::mem::replace(&mut app.mode, AppMode::Normal) {
                AppMode::NotificationPicker(_, v) => v,
                other => {
                    app.mode = other;
                    return Ok(());
                }
            };
            if let Some(view) = from_view {
                app.mode = AppMode::Viewing(view);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let len = app.attention_rows().len();
            if let AppMode::NotificationPicker(ref mut idx, _) = app.mode
                && len > 0
            {
                *idx = (*idx + 1) % len;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            let len = app.attention_rows().len();
            if let AppMode::NotificationPicker(ref mut idx, _) = app.mode
                && len > 0
            {
                *idx = if *idx == 0 { len - 1 } else { *idx - 1 };
            }
        }
        KeyCode::Enter => {
            app.handle_notification_select()?;
        }
        KeyCode::Char('x') | KeyCode::Delete => {
            // Dismissing drops both halves of the row: the pending input it
            // dispatches through, if any, and the attention record that
            // explained it. Clearing only one would leave the row on the list
            // wearing the other half's label.
            let idx = match app.mode {
                AppMode::NotificationPicker(idx, _) => idx,
                _ => return Ok(()),
            };
            let Some(row) = app.attention_rows().into_iter().nth(idx) else {
                return Ok(());
            };

            if let Some(pending) = row.pending_index()
                && pending < app.pending_inputs.len()
            {
                let input = app.pending_inputs.remove(pending);
                let _ = std::fs::remove_file(&input.file_path);
            }
            if let crate::app::attention::AttentionRow::Attention { ref entry, .. } = row {
                app.clear_attention(&entry.tmux_session);
            }

            let remaining = app.attention_rows().len();
            if let AppMode::NotificationPicker(ref mut idx, _) = app.mode
                && *idx >= remaining
                && remaining > 0
            {
                *idx = remaining - 1;
            }

            app.push_toast_success("Dismissed");
            if remaining == 0 {
                let from_view = match std::mem::replace(&mut app.mode, AppMode::Normal) {
                    AppMode::NotificationPicker(_, v) => v,
                    other => {
                        app.mode = other;
                        return Ok(());
                    }
                };
                if let Some(view) = from_view {
                    app.mode = AppMode::Viewing(view);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_session_switcher_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.cancel_session_switcher();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::SessionSwitcher(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::SessionSwitcher(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter => {
            app.switch_from_switcher();
        }
        KeyCode::Char('r') => {
            app.start_rename_from_switcher();
        }
        KeyCode::Char('s') => {
            app.open_session_picker_from_switcher()?;
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_opencode_session_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.cancel_opencode_session_picker();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::OpencodeSessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::OpencodeSessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter => {
            app.confirm_opencode_session();
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_claude_session_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.cancel_claude_session_picker();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::ClaudeSessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::ClaudeSessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter => {
            app.confirm_claude_session();
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_codex_session_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.cancel_codex_session_picker();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::CodexSessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::CodexSessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter => {
            app.confirm_codex_session();
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_antigravity_session_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.cancel_antigravity_session_picker();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::AntigravitySessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::AntigravitySessionPicker(ref mut state) = app.mode {
                let len = state.sessions.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter => {
            app.confirm_antigravity_session();
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_claude_session_confirm_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('n') => {
            app.cancel_claude_session_confirm();
        }
        KeyCode::Char('y') => {
            app.confirm_and_start_claude()?;
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_codex_session_confirm_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('n') => {
            app.cancel_codex_session_confirm();
        }
        KeyCode::Char('y') => {
            app.confirm_and_start_codex()?;
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_opencode_session_confirm_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('n') => {
            app.cancel_opencode_session_confirm();
        }
        KeyCode::Char('y') => {
            app.confirm_and_start_opencode()?;
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_antigravity_session_confirm_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('n') => {
            app.cancel_antigravity_session_confirm();
        }
        KeyCode::Char('y') => {
            app.confirm_and_start_antigravity()?;
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_session_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::SessionPicker(state) = old_mode
                && let Some(view) = state.from_view
            {
                app.mode = AppMode::Viewing(view);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::SessionPicker(ref mut state) = app.mode {
                let total = state.builtin_sessions.len() + state.custom_sessions.len();
                if total > 0 {
                    let start = state.selected;
                    loop {
                        state.selected = (state.selected + 1) % total;
                        if state.selected == start {
                            break;
                        }
                        if state.selected < state.builtin_sessions.len() {
                            if state.builtin_sessions[state.selected].disabled.is_none() {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::SessionPicker(ref mut state) = app.mode {
                let total = state.builtin_sessions.len() + state.custom_sessions.len();
                if total > 0 {
                    let start = state.selected;
                    loop {
                        state.selected = if state.selected == 0 {
                            total - 1
                        } else {
                            state.selected - 1
                        };
                        if state.selected == start {
                            break;
                        }
                        if state.selected < state.builtin_sessions.len() {
                            if state.builtin_sessions[state.selected].disabled.is_none() {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        KeyCode::Enter => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::SessionPicker(state) = old_mode {
                let builtin_len = state.builtin_sessions.len();
                if state.selected < builtin_len {
                    let builtin = &state.builtin_sessions[state.selected];
                    if let Some(ref reason) = builtin.disabled {
                        app.push_toast_warning(format!("Cannot start: {}", reason));
                        app.mode = AppMode::SessionPicker(state);
                        return Ok(());
                    }
                    // VSCode and TODOs are added directly, with no name prompt:
                    // VSCode launches an external editor, and TODOs has a fixed
                    // label with at most one per project.
                    if matches!(builtin.kind, SessionKind::Vscode | SessionKind::Todos) {
                        match app.add_builtin_session(state.pi, state.fi, builtin.kind.clone()) {
                            Ok(()) => {
                                app.push_toast_success(format!("Added '{}'", builtin.label));
                            }
                            Err(e) => {
                                app.push_toast_error(e.to_string());
                            }
                        }
                        if let Some(view) = state.from_view {
                            app.mode = AppMode::Viewing(view);
                        }
                        return Ok(());
                    }
                    let input = app
                        .store
                        .projects
                        .get(state.pi)
                        .and_then(|p| p.features.get(state.fi))
                        .map(|feature| feature.next_label(&builtin.kind))
                        .unwrap_or_else(|| builtin.label.clone());
                    app.mode = AppMode::NamingNewSession(NewSessionNameState {
                        project_idx: state.pi,
                        feature_idx: state.fi,
                        target: NewSessionTarget::Builtin(builtin.kind.clone()),
                        input,
                        return_to: state.clone(),
                    });
                } else {
                    let custom_idx = state.selected - builtin_len;
                    if let Some(cfg) = state.custom_sessions.get(custom_idx).cloned() {
                        app.mode = AppMode::NamingNewSession(NewSessionNameState {
                            project_idx: state.pi,
                            feature_idx: state.fi,
                            input: cfg.name.clone(),
                            target: NewSessionTarget::Custom(Box::new(cfg)),
                            return_to: state.clone(),
                        });
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_new_session_name_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::NamingNewSession(state) = old_mode {
                app.mode = AppMode::SessionPicker(state.return_to);
            }
        }
        KeyCode::Enter => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            let AppMode::NamingNewSession(state) = old_mode else {
                return Ok(());
            };

            let label = state.input.trim().to_string();
            if label.is_empty() {
                app.message = Some("Name cannot be empty".into());
                app.push_toast_warning("Name cannot be empty");
                app.mode = AppMode::NamingNewSession(state);
                return Ok(());
            }

            match state.target {
                NewSessionTarget::Builtin(kind) => {
                    match app.add_builtin_session_with_label(
                        state.project_idx,
                        state.feature_idx,
                        kind,
                        label.clone(),
                    ) {
                        // A start parked on the resource warning hasn't added
                        // anything yet; the confirm path reports it instead.
                        Ok(()) if matches!(app.mode, AppMode::ConfirmResourceStart(_)) => {}
                        Ok(()) => app.push_toast_success(format!("Added '{}'", label)),
                        Err(e) => app.push_toast_error(e.to_string()),
                    }
                }
                NewSessionTarget::Custom(cfg) => {
                    let check_dir = app
                        .store
                        .projects
                        .get(state.project_idx)
                        .and_then(|p| p.features.get(state.feature_idx))
                        .map(|f| {
                            cfg.working_dir
                                .as_ref()
                                .map(|rel| f.workdir.join(rel))
                                .unwrap_or_else(|| f.workdir.clone())
                        });
                    let pre_ok = match &check_dir {
                        Some(dir) => cfg.run_pre_check(dir),
                        None => Ok(()),
                    };
                    if let Err(reason) = pre_ok {
                        app.push_toast_warning(format!("{}: {}", cfg.name, reason));
                    } else {
                        match app.add_custom_session_type_named(
                            state.project_idx,
                            state.feature_idx,
                            &cfg,
                            label.clone(),
                        ) {
                            Ok(autolaunch) => {
                                app.push_toast_success(format!("Added '{}'", label));
                                if autolaunch {
                                    if let Some(feature) = app
                                        .store
                                        .projects
                                        .get(state.project_idx)
                                        .and_then(|p| p.features.get(state.feature_idx))
                                    {
                                        let si = feature.sessions.len().saturating_sub(1);
                                        app.selection = Selection::Session(
                                            state.project_idx,
                                            state.feature_idx,
                                            si,
                                        );
                                    }
                                    let _ = app.enter_view();
                                }
                            }
                            Err(e) => app.push_toast_error(e.to_string()),
                        }
                    }
                }
            }

            if matches!(app.mode, AppMode::ConfirmResourceStart(_)) {
                // The add is parked on the resource warning; hand it the view
                // to restore once the warning is answered instead of
                // returning there now.
                app.set_resource_confirm_return_view(state.return_to.from_view);
            } else if !matches!(app.mode, AppMode::Viewing(_))
                && let Some(view) = state.return_to.from_view
            {
                app.mode = AppMode::Viewing(view);
            }
        }
        KeyCode::Backspace => {
            if let AppMode::NamingNewSession(state) = &mut app.mode {
                state.input.pop();
            }
        }
        KeyCode::Char(c) => {
            if let AppMode::NamingNewSession(state) = &mut app.mode {
                state.input.push(c);
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn handle_bookmark_picker_key(app: &mut App, key: KeyCode) -> Result<()> {
    match key {
        KeyCode::Esc | KeyCode::Char('q') => {
            let old_mode = std::mem::replace(&mut app.mode, AppMode::Normal);
            if let AppMode::BookmarkPicker(state) = old_mode
                && let Some(view) = state.from_view
            {
                app.mode = AppMode::Viewing(view);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let AppMode::BookmarkPicker(ref mut state) = app.mode {
                let len = app.store.session_bookmarks.len();
                if len > 0 {
                    state.selected = (state.selected + 1) % len;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let AppMode::BookmarkPicker(ref mut state) = app.mode {
                let len = app.store.session_bookmarks.len();
                if len > 0 {
                    state.selected = if state.selected == 0 {
                        len - 1
                    } else {
                        state.selected - 1
                    };
                }
            }
        }
        KeyCode::Enter => {
            let slot = if let AppMode::BookmarkPicker(state) = &app.mode {
                if app.store.session_bookmarks.is_empty() {
                    app.push_toast_info("No bookmarks yet");
                    return Ok(());
                }
                state.selected + 1
            } else {
                return Ok(());
            };
            app.jump_to_bookmark(slot)?;
        }
        KeyCode::Char('d') | KeyCode::Delete => {
            let slot = if let AppMode::BookmarkPicker(state) = &app.mode {
                if app.store.session_bookmarks.is_empty() {
                    app.push_toast_info("No bookmarks to remove");
                    return Ok(());
                }
                state.selected + 1
            } else {
                return Ok(());
            };
            app.remove_bookmark_slot(slot)?;
            if let AppMode::BookmarkPicker(state) = &mut app.mode {
                let len = app.store.session_bookmarks.len();
                if len == 0 {
                    state.selected = 0;
                } else if state.selected >= len {
                    state.selected = len - 1;
                }
            }
        }
        KeyCode::Char(c @ '1'..='9') => {
            let slot = (c as u8 - b'0') as usize;
            app.jump_to_bookmark(slot)?;
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{CommandEntry, CommandPickerState, MarkdownFilePickerState, ViewState};
    use crate::project::{
        AgentKind, Feature, FeatureSession, Project, ProjectStatus, ProjectStore, SessionKind,
        VibeMode,
    };
    use crate::traits::{MockTmuxOps, MockWorktreeOps};
    use chrono::Utc;
    use crossterm::event::KeyModifiers;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use tempfile::{NamedTempFile, TempDir};

    fn picker_app() -> App {
        let store = ProjectStore {
            version: 5,
            projects: vec![Project::new(
                "demo".into(),
                PathBuf::from("/tmp/demo"),
                true,
                AgentKind::Claude,
            )],
            session_bookmarks: vec![],
            available_harnesses: vec![],
            prompt_templates: Vec::new(),
            extra: HashMap::new(),
        };
        App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        )
    }

    fn picker_view() -> ViewState {
        ViewState::new(
            "demo".into(),
            "feature".into(),
            "amf-feature".into(),
            "claude".into(),
            "Claude 1".into(),
            crate::project::SessionKind::Claude,
            VibeMode::Vibeless,
            false,
        )
    }

    fn codex_picker_app() -> App {
        let now = Utc::now();
        let feature = Feature {
            design_review: false,
            id: "feat-1".into(),
            name: "feature".into(),
            branch: "feature".into(),
            workdir: PathBuf::from("/tmp/demo"),
            is_worktree: false,
            tmux_session: "amf-feature".into(),
            sessions: vec![FeatureSession {
                id: "codex-1".into(),
                kind: SessionKind::Codex,
                label: "Codex".into(),
                tmux_window: "codex".into(),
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
        let store = ProjectStore {
            version: 5,
            projects: vec![Project {
                id: "proj-1".into(),
                name: "demo".into(),
                repo: PathBuf::from("/tmp/demo"),
                collapsed: false,
                features: vec![feature],
                created_at: now,
                preferred_agent: AgentKind::Codex,
                is_git: false,
                containerized: false,
            }],
            session_bookmarks: vec![],
            available_harnesses: vec![],
            prompt_templates: Vec::new(),
            extra: HashMap::new(),
        };

        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.selection = Selection::Feature(0, 0);
        app
    }

    #[test]
    fn markdown_picker_p_starts_the_on_demand_plan_interview_when_selecting_a_plan() {
        let mut app = codex_picker_app();
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![PathBuf::from("/tmp/demo/docs/notes.md")],
            selected: 0,
            plan_only: false,
            search_active: false,
            query: String::new(),
            workdir: PathBuf::from("/tmp/demo"),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::SelectPlan {
                feature_id: "feat-1".into(),
            },
            from_view: Some(picker_view()),
        });

        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::PlanInterview(state) => {
                assert_eq!(state.interview_key, "feat-1");
                assert_eq!(state.workdir, PathBuf::from("/tmp/demo"));
                assert!(state.pending_launch.is_none());
            }
            _ => panic!("expected the plan interview to open"),
        }
    }

    #[test]
    fn markdown_picker_p_does_nothing_when_selecting_a_plan_for_a_missing_feature() {
        let mut app = codex_picker_app();
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![PathBuf::from("/tmp/demo/docs/notes.md")],
            selected: 0,
            plan_only: false,
            search_active: false,
            query: String::new(),
            workdir: PathBuf::from("/tmp/demo"),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::SelectPlan {
                feature_id: "gone".into(),
            },
            from_view: Some(picker_view()),
        });

        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        )
        .unwrap();

        assert!(matches!(app.mode, AppMode::MarkdownFilePicker(_)));
        assert_eq!(app.message.as_deref(), Some("Feature no longer exists"));
    }

    #[test]
    fn markdown_picker_plan_toggle_keeps_only_plan_matches() {
        let mut app = picker_app();
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![
                PathBuf::from("/tmp/demo/docs/guide.md"),
                PathBuf::from("/tmp/demo/.claude/plan.md"),
                PathBuf::from("/tmp/demo/PLAN.md"),
            ],
            selected: 0,
            plan_only: true,
            search_active: false,
            query: String::new(),
            workdir: PathBuf::from("/tmp/demo"),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::Browse,
            from_view: Some(picker_view()),
        });

        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::MarkdownFilePicker(state) => {
                assert!(!state.plan_only);
                assert_eq!(state.selected, 0);
            }
            _ => panic!("expected markdown picker to stay open"),
        }
    }

    #[test]
    fn markdown_picker_navigation_uses_filtered_rows() {
        let mut app = picker_app();
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![
                PathBuf::from("/tmp/demo/docs/guide.md"),
                PathBuf::from("/tmp/demo/.claude/plan.md"),
                PathBuf::from("/tmp/demo/docs/plan-notes.md"),
            ],
            selected: 1,
            plan_only: true,
            search_active: false,
            query: String::new(),
            workdir: PathBuf::from("/tmp/demo"),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::Browse,
            from_view: Some(picker_view()),
        });

        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::MarkdownFilePicker(state) => assert_eq!(state.selected, 2),
            _ => panic!("expected markdown picker to stay open"),
        }
    }

    #[test]
    fn usability_markdown_search_accepts_navigation_letters_and_uppercase() {
        let mut app = picker_app();
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![PathBuf::from("/tmp/demo/jkPLAN.md")],
            selected: 0,
            plan_only: false,
            search_active: true,
            query: String::new(),
            workdir: PathBuf::from("/tmp/demo"),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::Browse,
            from_view: Some(picker_view()),
        });
        for c in "jkPLAN".chars() {
            let modifiers = if c.is_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            handle_markdown_file_picker_key(&mut app, KeyEvent::new(KeyCode::Char(c), modifiers))
                .unwrap();
        }
        assert!(
            matches!(&app.mode, AppMode::MarkdownFilePicker(s) if s.query == "jkPLAN" && !s.plan_only)
        );
    }

    #[test]
    fn markdown_picker_characters_filter_visible_rows() {
        let mut app = picker_app();
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![
                PathBuf::from("/tmp/demo/docs/guide.md"),
                PathBuf::from("/tmp/demo/.claude/plan.md"),
                PathBuf::from("/tmp/demo/docs/notes.md"),
            ],
            selected: 0,
            plan_only: false,
            search_active: false,
            query: String::new(),
            workdir: PathBuf::from("/tmp/demo"),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::Browse,
            from_view: Some(picker_view()),
        });

        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        )
        .unwrap();
        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        )
        .unwrap();
        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
        )
        .unwrap();
        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        )
        .unwrap();
        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::MarkdownFilePicker(state) => {
                assert_eq!(state.query, "plan");
                assert_eq!(state.selected, 1);
            }
            _ => panic!("expected markdown picker to stay open"),
        }
    }

    #[test]
    fn confirming_plan_selection_persists_only_for_its_feature() {
        let first_workdir = TempDir::new().unwrap();
        let second_workdir = TempDir::new().unwrap();
        let selected = first_workdir.path().join("docs/accepted.md");
        std::fs::create_dir_all(selected.parent().unwrap()).unwrap();
        std::fs::write(&selected, "# Accepted\n").unwrap();

        let mut first = Feature::new(
            "feature".into(),
            "feature/one".into(),
            first_workdir.path().to_path_buf(),
            true,
            VibeMode::Vibeless,
            false,
            false,
            AgentKind::Codex,
            false,
            false,
        );
        first.id = "feat-1".into();
        let mut second = Feature::new(
            "other".into(),
            "feature/two".into(),
            second_workdir.path().to_path_buf(),
            true,
            VibeMode::Vibeless,
            false,
            false,
            AgentKind::Codex,
            false,
            false,
        );
        second.id = "feat-2".into();

        let mut project = Project::new(
            "demo".into(),
            first_workdir.path().to_path_buf(),
            true,
            AgentKind::Codex,
        );
        project.features = vec![first, second];
        let store = ProjectStore {
            version: 5,
            projects: vec![project],
            session_bookmarks: vec![],
            available_harnesses: vec![],
            prompt_templates: Vec::new(),
            extra: HashMap::new(),
        };
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        let db_file = NamedTempFile::new().unwrap();
        app.db = Some(crate::db::AmfDb::open(db_file.path()).unwrap());
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![selected.clone()],
            selected: 0,
            plan_only: false,
            search_active: false,
            query: String::new(),
            workdir: first_workdir.path().to_path_buf(),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::SelectPlan {
                feature_id: "feat-1".into(),
            },
            from_view: Some(picker_view()),
        });

        handle_markdown_file_picker_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .unwrap();

        let canonical = selected.canonicalize().unwrap();
        assert_eq!(
            app.store.projects[0].features[0].selected_plan_path,
            Some(canonical.clone())
        );
        assert_eq!(app.store.projects[0].features[1].selected_plan_path, None);
        assert!(matches!(app.mode, AppMode::MarkdownLoading(_)));

        let reloaded = crate::db::AmfDb::open(db_file.path())
            .unwrap()
            .load_store()
            .unwrap();
        assert_eq!(
            reloaded.projects[0].features[0].selected_plan_path,
            Some(canonical)
        );
        assert_eq!(reloaded.projects[0].features[1].selected_plan_path, None);
    }

    #[test]
    fn cancelling_plan_selection_returns_to_the_originating_view() {
        let mut app = picker_app();
        app.mode = AppMode::MarkdownFilePicker(MarkdownFilePickerState {
            files: vec![PathBuf::from("/tmp/demo/accepted.md")],
            selected: 0,
            plan_only: false,
            search_active: false,
            query: String::new(),
            workdir: PathBuf::from("/tmp/demo"),
            repo_root: None,
            purpose: crate::app::MarkdownFilePickerPurpose::SelectPlan {
                feature_id: "feat-1".into(),
            },
            from_view: Some(picker_view()),
        });

        handle_markdown_file_picker_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();

        assert!(matches!(app.mode, AppMode::Viewing(_)));
    }

    /// `picker_app` with the Vibeless Claude feature `picker_view` points at.
    fn claude_feature_picker_app(workdir: &std::path::Path) -> App {
        let mut app = picker_app();
        app.store.projects[0].repo = workdir.to_path_buf();
        app.store.projects[0]
            .features
            .push(Feature::new_for_project(
                "demo",
                "feature".into(),
                "feature".into(),
                workdir.to_path_buf(),
                false,
                VibeMode::Vibeless,
                false,
                false,
                AgentKind::Claude,
                false,
                false,
            ));
        app.selection = Selection::Feature(0, 0);
        app
    }

    fn vibe_mode_command_names(app: &App) -> Vec<String> {
        let AppMode::CommandPicker(state) = &app.mode else {
            panic!("expected command picker");
        };
        state
            .commands
            .iter()
            .filter(|command| command.name.starts_with("change-vibe-mode-"))
            .map(|command| command.name.clone())
            .collect()
    }

    #[test]
    fn command_picker_offers_only_the_vibe_modes_that_would_change_something() {
        let workdir = tempfile::tempdir().unwrap();
        let mut app = claude_feature_picker_app(workdir.path());

        app.open_command_picker(None);
        assert_eq!(
            vibe_mode_command_names(&app),
            ["change-vibe-mode-vibe", "change-vibe-mode-supervibe"],
            "the current mode is not a change"
        );

        // A Codex feature already in Vibe: Vibe is current, Vibeless is not
        // something Codex can run.
        let mut app = codex_picker_app();
        app.store.projects[0].features[0].mode = VibeMode::Vibe;
        app.selection = Selection::Feature(0, 0);

        app.open_command_picker(None);
        assert_eq!(
            vibe_mode_command_names(&app),
            ["change-vibe-mode-supervibe"]
        );
    }

    #[test]
    fn changing_vibe_mode_from_a_live_agent_view_keeps_its_badge_and_marks_the_restart() {
        let workdir = tempfile::tempdir().unwrap();
        let mut app = claude_feature_picker_app(workdir.path());
        app.open_command_picker(Some(picker_view()));
        let AppMode::CommandPicker(state) = &mut app.mode else {
            panic!("expected command picker");
        };
        state.selected = state
            .commands
            .iter()
            .position(|command| command.name == "change-vibe-mode-supervibe")
            .expect("SuperVibe is offered");

        handle_command_picker_key(&mut app, KeyCode::Enter).unwrap();

        assert_eq!(
            app.store.projects[0].features[0].mode,
            VibeMode::SuperVibe,
            "the change is saved"
        );
        let AppMode::Viewing(view) = &app.mode else {
            panic!("expected to return to the view");
        };
        assert_eq!(
            view.vibe_mode,
            VibeMode::Vibeless,
            "the live agent still runs under the mode it was launched with"
        );
        assert_eq!(view.pending_vibe_mode, Some(VibeMode::SuperVibe));
        assert_eq!(
            view.pending_vibe_mode_badge().as_deref(),
            Some("\u{2192} supervibe on restart ")
        );
    }

    #[test]
    fn a_saved_vibe_mode_is_pending_only_while_it_differs_from_the_launched_one() {
        let mut view = picker_view();

        view.note_saved_vibe_mode(&VibeMode::Vibe);
        assert_eq!(view.pending_vibe_mode, Some(VibeMode::Vibe));

        // Changing back to what the agent is running leaves nothing pending.
        view.note_saved_vibe_mode(&VibeMode::Vibeless);
        assert_eq!(view.vibe_mode, VibeMode::Vibeless);
        assert_eq!(view.pending_vibe_mode, None);

        // A terminal has no launch flags to go stale: it just takes the mode.
        let mut terminal = picker_view();
        terminal.session_kind = crate::project::SessionKind::Terminal;
        terminal.note_saved_vibe_mode(&VibeMode::SuperVibe);
        assert_eq!(terminal.vibe_mode, VibeMode::SuperVibe);
        assert_eq!(terminal.pending_vibe_mode, None);
    }

    #[test]
    fn command_picker_debug_demo_updates_live_codex_state_locally() {
        let mut app = codex_picker_app();
        app.mode = AppMode::CommandPicker(CommandPickerState {
            commands: vec![CommandEntry {
                name: "demo-plan".into(),
                source: "AMF Debug".into(),
                path: None,
                action: CommandAction::CodexLiveDemo(CodexDebugCommand::PlanDemo),
            }],
            selected: 0,
            from_view: None,
        });

        handle_command_picker_key(&mut app, KeyCode::Enter).unwrap();

        assert_eq!(
            app.codex_live_thread("amf-feature")
                .unwrap()
                .plan_text
                .as_deref(),
            Some("1. Inspect reducer\n2. Patch sidebar\n3. Re-run tests")
        );
        assert_eq!(
            app.toasts.last().map(|t| t.message.as_str()),
            Some("Applied 'demo-plan'")
        );
        assert!(matches!(app.mode, AppMode::Normal));
    }

    #[test]
    fn command_picker_change_reason_demo_updates_live_codex_state_locally() {
        let mut app = codex_picker_app();
        app.mode = AppMode::CommandPicker(CommandPickerState {
            commands: vec![CommandEntry {
                name: "demo-work-change-reason".into(),
                source: "AMF Debug".into(),
                path: None,
                action: CommandAction::CodexLiveDemo(CodexDebugCommand::WorkChangeReasonDemo),
            }],
            selected: 0,
            from_view: None,
        });

        handle_command_picker_key(&mut app, KeyCode::Enter).unwrap();

        assert_eq!(
            app.codex_live_thread("amf-feature")
                .and_then(|live| live.sidebar_work_text())
                .as_deref(),
            Some(
                "State: waiting for change reason\nFile: src/app/codex_live.rs\nTool: Edit\nRequest: Explain why this change is needed."
            )
        );
        assert_eq!(
            app.toasts.last().map(|t| t.message.as_str()),
            Some("Applied 'demo-work-change-reason'")
        );
        assert!(matches!(app.mode, AppMode::Normal));
    }
}
