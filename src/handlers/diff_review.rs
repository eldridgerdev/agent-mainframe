use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, AppMode};
use crate::claude::ClaudeLauncher;

const PATCH_PAGE_STEP: usize = 20;

fn diff_review_uses_new_file_presentation(app: &App) -> bool {
    matches!(
        &app.mode,
        AppMode::DiffReviewPrompt(state)
            if state.diff_file.as_ref().is_some_and(|file| {
                matches!(
                    file.status,
                    crate::diff::DiffFileStatus::Added | crate::diff::DiffFileStatus::Untracked
                )
            })
    )
}

fn hold_active(app: &App) -> bool {
    matches!(&app.mode, AppMode::DiffReviewPrompt(state) if state.hold_active())
}

pub fn handle_diff_review_key(app: &mut App, key: KeyEvent) -> Result<()> {
    // Ctrl+J/K jump further than j/k, matching the final-review diff viewer.
    let step = super::diff::scroll_step(&key);
    if matches!(
        &app.mode,
        AppMode::DiffReviewPrompt(state) if state.explanation_child.is_some()
    ) {
        return Ok(());
    }

    let editing_feedback = matches!(
        &app.mode,
        AppMode::DiffReviewPrompt(state) if state.editing_feedback
    );

    if editing_feedback {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
            if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                state.reason.clear();
            }
            return Ok(());
        }

        match key.code {
            KeyCode::Esc => {
                if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                    state.editing_feedback = false;
                    state.reason.clear();
                }
            }
            KeyCode::Enter if !hold_active(app) => {
                submit_diff_review(app, true, false)?;
            }
            KeyCode::Backspace => {
                if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                    state.reason.pop();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let AppMode::DiffReviewPrompt(state) = &mut app.mode
                    && state.reason.len() < 200
                {
                    state.reason.push(c);
                }
            }
            _ => {}
        }
        return Ok(());
    }

    if hold_active(app) {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                app.diff_review_scroll_patch_down(step);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                app.diff_review_scroll_patch_up(step);
            }
            KeyCode::PageDown => {
                app.diff_review_scroll_patch_down(PATCH_PAGE_STEP);
            }
            KeyCode::PageUp => {
                app.diff_review_scroll_patch_up(PATCH_PAGE_STEP);
            }
            KeyCode::Home | KeyCode::Char('g') => {
                app.diff_review_scroll_patch_top();
            }
            KeyCode::End | KeyCode::Char('G') => {
                app.diff_review_scroll_patch_bottom();
            }
            _ => {}
        }
        return Ok(());
    }

    match key.code {
        KeyCode::Esc => {
            submit_diff_review(app, false, true)?;
        }
        KeyCode::Enter => {
            submit_diff_review(app, false, false)?;
        }
        KeyCode::Char('e') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            generate_diff_review_explanation(app);
        }
        KeyCode::Char('i') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.open_syntax_language_picker_for_selected_diff_file();
        }
        KeyCode::Char('v') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            if diff_review_uses_new_file_presentation(app) {
                return Ok(());
            }
            let next_layout = match &app.mode {
                AppMode::DiffReviewPrompt(state) => {
                    Some(app.toggled_diff_viewer_layout(&state.layout))
                }
                _ => None,
            };
            if let Some(layout) = next_layout {
                app.persist_diff_viewer_layout(layout.clone());
                if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                    state.layout = layout;
                    state.patch_scroll = 0;
                }
            }
        }
        KeyCode::Char('j') | KeyCode::Down => {
            app.diff_review_scroll_patch_down(step);
        }
        KeyCode::Char('k') | KeyCode::Up => {
            app.diff_review_scroll_patch_up(step);
        }
        KeyCode::PageDown => {
            app.diff_review_scroll_patch_down(PATCH_PAGE_STEP);
        }
        KeyCode::PageUp => {
            app.diff_review_scroll_patch_up(PATCH_PAGE_STEP);
        }
        KeyCode::Home | KeyCode::Char('g') => {
            app.diff_review_scroll_patch_top();
        }
        KeyCode::End | KeyCode::Char('G') => {
            app.diff_review_scroll_patch_bottom();
        }
        KeyCode::Char('q') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            submit_diff_review(app, false, true)?;
        }
        KeyCode::Char('r') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                state.editing_feedback = true;
                state.reason.clear();
            }
        }
        _ => {}
    }
    Ok(())
}

fn submit_diff_review(app: &mut App, reject: bool, skip: bool) -> Result<()> {
    let (
        session_id,
        response_file,
        proceed_signal,
        reason,
        request_id,
        reply_socket,
        return_to_view,
    ) = match &app.mode {
        AppMode::DiffReviewPrompt(state) => (
            state.session_id.clone(),
            state.response_file.clone(),
            state.proceed_signal.clone(),
            state.reason.clone(),
            state.request_id.clone(),
            state.reply_socket.clone(),
            state.return_to_view.clone(),
        ),
        _ => return Ok(()),
    };

    use crate::app::supervised_edits::{EditReviewDecision, EditReviewReply, edit_review_response};
    let decision = if skip {
        EditReviewDecision::Cancel
    } else if reject {
        EditReviewDecision::Reject
    } else {
        EditReviewDecision::Approve
    };
    let response = edit_review_response(decision, &reason);
    // A failed response write leaves the proceed signal untouched, so the
    // hook keeps waiting instead of reading a missing reply as approval.
    if let Err(err) = app.deliver_edit_review_response(
        &EditReviewReply {
            request_id: request_id.as_deref(),
            reply_socket: reply_socket.as_deref(),
            response_file: &response_file,
            proceed_signal: &proceed_signal,
        },
        &response,
    ) {
        app.report_logged_error(
            "diff-review",
            format!("Could not answer the edit review: {err:#}. Review and feedback kept; retry the answer"),
        );
        return Ok(());
    }

    app.mode = match return_to_view {
        Some(view) => AppMode::Viewing(view),
        None => AppMode::Normal,
    };
    app.pending_inputs.retain(|input| {
        let answered_review = match input.notification_type.as_str() {
            "antigravity-diff-review" => {
                input.response_file.as_deref().map(std::path::Path::new)
                    == Some(response_file.as_path())
            }
            "diff-review" | "change-reason" => input.session_id == session_id,
            _ => false,
        };
        !answered_review
    });
    Ok(())
}

pub(crate) fn generate_diff_review_explanation(app: &mut App) {
    let (workdir, relative_path, old_snippet, new_snippet) = match &app.mode {
        AppMode::DiffReviewPrompt(state) => (
            state.workdir.clone(),
            state.relative_path.clone(),
            state.old_snippet.clone(),
            state.new_snippet.clone(),
        ),
        _ => return,
    };

    let call =
        match app.prepare_edit_explanation(&workdir, &relative_path, &old_snippet, &new_snippet) {
            crate::app::edit_explanation::ExplanationPreparation::SavedNote(explanation) => {
                if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                    state.explanation = Some(explanation);
                }
                return;
            }
            crate::app::edit_explanation::ExplanationPreparation::Call(call) => call,
        };
    let prompt = call.prompt;
    if !app.precall_gate(
        crate::app::precall::PrecallAction::ReviewDiffExplain,
        &crate::project::AgentKind::Claude,
        &prompt,
    ) {
        return;
    }

    match ClaudeLauncher::spawn_headless(
        &workdir,
        &prompt,
        crate::headless::ModelSel::new(call.model.as_deref(), call.reasoning),
    ) {
        Ok(child) => {
            if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                state.explanation = None;
                state.explanation_child = Some(child);
            }
        }
        Err(err) => {
            if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
                state.explanation = Some(format!("Explanation unavailable: {err}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::DiffReviewState;
    use crate::app::edit_explanation::find_review_note;
    use crate::diff::{DiffFile, DiffFileStatus};
    use crate::project::ProjectStore;
    use crate::traits::{MockTmuxOps, MockWorktreeOps};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn make_app_with_prompt(workdir: &std::path::Path) -> App {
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
        app.mode = AppMode::DiffReviewPrompt(DiffReviewState {
            session_id: "sess-1".to_string(),
            workdir: workdir.to_path_buf(),
            file_path: workdir.join("src/main.rs").display().to_string(),
            relative_path: "src/main.rs".to_string(),
            change_id: "chg-1".to_string(),
            tool: "edit".to_string(),
            old_snippet: "old".to_string(),
            new_snippet: "new".to_string(),
            diff_file: None,
            diff_error: None,
            patch_scroll: 0,
            reason: String::new(),
            editing_feedback: false,
            layout: crate::app::DiffViewerLayout::Unified,
            explanation: None,
            explanation_child: None,
            response_file: workdir.join("response.json"),
            proceed_signal: workdir.join("proceed"),
            request_id: None,
            reply_socket: None,
            return_to_view: None,
            opened_at: std::time::Instant::now(),
            hold_secs: 0.0,
        });
        app
    }

    fn make_new_file_diff(path: &str) -> DiffFile {
        DiffFile {
            old_path: None,
            path: path.to_string(),
            status: DiffFileStatus::Added,
            additions: 2,
            deletions: 0,
            is_binary: false,
            old_content: None,
            new_content: Some("hello\nworld\n".to_string()),
            patch: String::new(),
            hunks: vec![],
        }
    }

    #[test]
    fn saved_and_explicitly_empty_review_notes_do_not_open_a_call() {
        for body in ["Saved rationale", ""] {
            let dir = TempDir::new().unwrap();
            std::fs::create_dir(dir.path().join(".claude")).unwrap();
            std::fs::write(
                dir.path().join(".claude/review-notes.md"),
                format!("## src/main.rs\n\n{body}\n"),
            )
            .unwrap();
            let mut app = make_app_with_prompt(dir.path());
            generate_diff_review_explanation(&mut app);
            let AppMode::DiffReviewPrompt(state) = &app.mode else {
                panic!("Saved notes must not open a pre-call notice")
            };
            assert_eq!(state.explanation.as_deref(), Some(body));
            assert!(state.explanation_child.is_none());
            // Other review consumers continue ignoring empty sections.
            if body.is_empty() {
                assert!(crate::app::review::load_review_notes(dir.path()).is_empty());
            }
        }
    }

    #[test]
    fn explanation_without_saved_note_still_requires_the_tui_precall_gate() {
        let dir = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(dir.path());
        generate_diff_review_explanation(&mut app);
        assert!(matches!(app.mode, AppMode::PromptPrecall(_)));
        assert!(!dir.path().join("response.json").exists());
        assert!(!dir.path().join("proceed").exists());
    }

    #[test]
    fn find_review_note_matches_titled_and_grouped_headings() {
        let dir = TempDir::new().unwrap();
        let claude = dir.path().join(".claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(
            claude.join("review-notes.md"),
            "## src/main.rs — entrypoint\n\nThe note.\n\n---\n\n### src/lib.rs — lib\n\nLib note.\n",
        )
        .unwrap();

        // The old exact-`## path` matcher missed the titled and grouped forms;
        // the shared parser resolves both.
        assert_eq!(
            find_review_note(dir.path(), "src/main.rs").as_deref(),
            Some("The note.")
        );
        assert_eq!(
            find_review_note(dir.path(), "src/lib.rs").as_deref(),
            Some("Lib note.")
        );
        assert!(find_review_note(dir.path(), "src/none.rs").is_none());
    }

    #[test]
    fn i_opens_syntax_picker_for_review_file() {
        let dir = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(dir.path());

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::SyntaxLanguagePicker(state) => {
                assert_eq!(
                    state.languages[state.selected].language,
                    crate::highlight::HighlightLanguage::Rust
                );
            }
            other => panic!(
                "expected syntax picker, got {:?}",
                std::mem::discriminant(other)
            ),
        }
    }

    #[test]
    fn enter_writes_proceed_review_response() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());

        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();

        let response: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(tmp.path().join("response.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(response["decision"], "proceed");
        assert_eq!(response["type"], "review-response");
    }

    #[test]
    fn reject_writes_review_response_with_feedback() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.editing_feedback = true;
            state.reason = "try a smaller change".to_string();
        }

        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();

        let response: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(tmp.path().join("response.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(response["decision"], "reject");
        assert_eq!(response["reason"], "try a smaller change");
    }

    #[test]
    fn reject_shortcut_enters_feedback_mode() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => {
                assert!(state.editing_feedback);
                assert!(state.reason.is_empty());
            }
            _ => panic!("expected diff review prompt"),
        }
        assert!(!tmp.path().join("response.json").exists());
    }

    #[test]
    fn feedback_mode_treats_e_as_text_not_explain() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.editing_feedback = true;
        }

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => {
                assert_eq!(state.reason, "e");
                assert!(state.explanation.is_none());
            }
            _ => panic!("expected diff review prompt"),
        }
    }

    #[test]
    fn feedback_mode_escape_closes_editor_without_submitting() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.editing_feedback = true;
            state.reason = "draft".to_string();
        }

        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => {
                assert!(!state.editing_feedback);
                assert!(state.reason.is_empty());
            }
            _ => panic!("expected diff review prompt"),
        }
        assert!(!tmp.path().join("response.json").exists());
    }

    #[test]
    fn v_toggles_side_by_side_mode() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        app.config.diff_viewer_layout = crate::app::DiffViewerLayout::Unified;

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => {
                assert_eq!(state.layout, crate::app::DiffViewerLayout::SideBySide);
                assert_eq!(
                    app.config.diff_viewer_layout,
                    crate::app::DiffViewerLayout::SideBySide
                );
            }
            _ => panic!("expected diff review prompt"),
        }

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => {
                assert_eq!(state.layout, crate::app::DiffViewerLayout::Unified);
                assert_eq!(
                    app.config.diff_viewer_layout,
                    crate::app::DiffViewerLayout::Unified
                );
            }
            _ => panic!("expected diff review prompt"),
        }
    }

    #[test]
    fn v_does_not_toggle_layout_for_new_file_review() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        app.config.diff_viewer_layout = crate::app::DiffViewerLayout::SideBySide;
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.layout = crate::app::DiffViewerLayout::SideBySide;
            state.diff_file = Some(make_new_file_diff("src/new.rs"));
        }

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => {
                assert_eq!(state.layout, crate::app::DiffViewerLayout::SideBySide);
                assert_eq!(
                    app.config.diff_viewer_layout,
                    crate::app::DiffViewerLayout::SideBySide
                );
            }
            _ => panic!("expected diff review prompt"),
        }
    }

    #[test]
    fn submit_from_view_returns_to_view_mode() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.return_to_view = Some(crate::app::ViewState::new(
                "my-project".to_string(),
                "my-feature".to_string(),
                "amf-my-feature".to_string(),
                "claude".to_string(),
                "Claude".to_string(),
                crate::project::SessionKind::Claude,
                crate::project::VibeMode::Vibeless,
                false,
            ));
        }

        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();

        assert!(matches!(app.mode, AppMode::Viewing(_)));
    }

    #[test]
    fn delivery_failure_keeps_review_and_feedback_for_retry() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        app.pending_inputs.push(crate::app::PendingInput {
            session_id: "sess-1".to_string(),
            cwd: tmp.path().display().to_string(),
            message: "Review this".to_string(),
            notification_type: "diff-review".to_string(),
            file_path: tmp.path().join("notification.json"),
            target_file_path: Some("src/main.rs".to_string()),
            relative_path: Some("src/main.rs".to_string()),
            change_id: Some("chg-1".to_string()),
            tool: Some("edit".to_string()),
            old_snippet: None,
            new_snippet: None,
            original_file: None,
            proposed_file: None,
            is_new_file: None,
            reason: None,
            response_file: Some(tmp.path().join("response.json").display().to_string()),
            project_name: Some("my-project".to_string()),
            feature_name: Some("my-feature".to_string()),
            proceed_signal: Some(tmp.path().join("proceed").display().to_string()),
            request_id: None,
            reply_socket: None,
        });
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.editing_feedback = true;
            state.reason = "keep this feedback".to_string();
            state.response_file = tmp.path().join("blocked/response.json");
        }
        std::fs::write(tmp.path().join("blocked"), "").unwrap();
        app.pending_inputs[0].response_file = Some(
            tmp.path()
                .join("blocked/response.json")
                .display()
                .to_string(),
        );
        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        app.scan_notifications_forced();
        let AppMode::DiffReviewPrompt(state) = &app.mode else {
            panic!("review must remain open")
        };
        assert_eq!(state.reason, "keep this feedback");
        assert!(state.editing_feedback);
        assert_eq!(app.pending_inputs.len(), 1);
        assert!(!tmp.path().join("proceed").exists());
        assert!(app.message.as_deref().unwrap().contains("retry the answer"));
        std::fs::remove_file(tmp.path().join("blocked")).unwrap();
        std::fs::create_dir(tmp.path().join("blocked")).unwrap();
        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(matches!(app.mode, AppMode::Normal));
        assert!(app.pending_inputs.is_empty());
        assert!(tmp.path().join("proceed").exists());
        let response: serde_json::Value = serde_json::from_slice(
            &std::fs::read(tmp.path().join("blocked/response.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(response["decision"], "reject");
        assert_eq!(response["reason"], "keep this feedback");
    }

    #[test]
    fn submit_clears_pending_review_notifications() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        app.pending_inputs.push(crate::app::PendingInput {
            session_id: "sess-1".to_string(),
            cwd: tmp.path().display().to_string(),
            message: "Review this".to_string(),
            notification_type: "diff-review".to_string(),
            file_path: tmp.path().join("notification.json"),
            target_file_path: Some("src/main.rs".to_string()),
            relative_path: Some("src/main.rs".to_string()),
            change_id: Some("chg-1".to_string()),
            tool: Some("edit".to_string()),
            old_snippet: None,
            new_snippet: None,
            original_file: None,
            proposed_file: None,
            is_new_file: None,
            reason: None,
            response_file: Some(tmp.path().join("response.json").display().to_string()),
            project_name: Some("my-project".to_string()),
            feature_name: Some("my-feature".to_string()),
            proceed_signal: Some(tmp.path().join("proceed").display().to_string()),
            request_id: None,
            reply_socket: None,
        });

        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();

        assert!(app.pending_inputs.is_empty());
    }

    #[test]
    fn scroll_keys_move_diff_review_patch() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.diff_file = Some(DiffFile {
                old_path: Some("src/main.rs".to_string()),
                path: "src/main.rs".to_string(),
                status: DiffFileStatus::Modified,
                additions: 40,
                deletions: 40,
                is_binary: false,
                old_content: None,
                new_content: None,
                patch: (0..120)
                    .map(|idx| format!("line-{idx}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                hunks: vec![],
            });
        }

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        )
        .unwrap();
        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => assert_eq!(state.patch_scroll, 21),
            _ => panic!("expected diff review prompt"),
        }

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
        )
        .unwrap();
        match &app.mode {
            AppMode::DiffReviewPrompt(state) => assert_eq!(state.patch_scroll, 119),
            _ => panic!("expected diff review prompt"),
        }

        handle_diff_review_key(&mut app, KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)).unwrap();
        match &app.mode {
            AppMode::DiffReviewPrompt(state) => assert_eq!(state.patch_scroll, 0),
            _ => panic!("expected diff review prompt"),
        }
    }

    #[test]
    fn toggling_layout_resets_diff_review_scroll() {
        let tmp = TempDir::new().unwrap();
        let mut app = make_app_with_prompt(tmp.path());
        if let AppMode::DiffReviewPrompt(state) = &mut app.mode {
            state.patch_scroll = 17;
        }

        handle_diff_review_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
        )
        .unwrap();

        match &app.mode {
            AppMode::DiffReviewPrompt(state) => {
                assert_eq!(state.layout, crate::app::DiffViewerLayout::SideBySide);
                assert_eq!(state.patch_scroll, 0);
            }
            _ => panic!("expected diff review prompt"),
        }
    }
}
