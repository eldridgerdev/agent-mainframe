mod ai_review;
mod batch_creation;
mod browse;
mod clone_project;
mod compose;
mod config_wizard;
mod context_settings;
mod design_review;
mod dialog;
mod diff;
pub(crate) mod diff_review;
mod dormant;
mod feature_creation;
mod fork;
mod handoff;
mod harness;
mod hooks;
mod input;
mod issue_fixer;
mod learning;
mod model_analysis;
mod mouse;
mod normal;
mod picker;
mod plan_interview;
mod plan_interview_attach;
mod pr_review;
mod pr_workspace;
mod precall;
mod prompt_library;
mod prompt_overrides;
mod remote_pairing;
mod review_destination;
mod review_questions;
mod search;
mod skill_picker;
mod text_field;
mod todos;
mod view;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};

use crate::app::App;

pub use ai_review::{handle_ai_review_key, handle_ai_review_running_key};
pub use browse::handle_browse_path_key;
pub use compose::handle_compose_key;
pub use config_wizard::handle_config_wizard_key;
pub use context_settings::handle_context_settings_key;
pub use design_review::handle_design_review_key;
pub use dialog::{
    handle_create_project_key, handle_debug_log_key, handle_delete_feature_key,
    handle_delete_project_key, handle_help_key, handle_latest_prompt_key,
    handle_markdown_viewer_key, handle_rename_feature_key, handle_rename_session_key,
    handle_resource_confirm_key, handle_session_config_key, handle_steering_prompt_key,
    handle_stopped_session_dialog_key, handle_theme_picker_key,
};
pub use diff::{
    handle_diff_picker_key, handle_diff_viewer_key, handle_diff_viewer_wheel,
    handle_review_harness_pick_key,
};
pub use diff_review::handle_diff_review_key;
pub use dormant::handle_dormant_key;
#[cfg(test)]
pub use feature_creation::handle_create_feature_key;
pub use fork::handle_fork_feature_key;
pub use handoff::handle_fresh_context_prompt_key;
pub use harness::handle_harness_setup_key;
pub use hooks::{handle_deleting_feature_key, handle_hook_prompt_key, handle_running_hook_key};
pub use input::handle_paste;
pub use issue_fixer::{
    handle_issue_browser_key, handle_issue_duplicate_warning_key, handle_issue_setup_key,
};
pub use learning::handle_learning_key;
pub use mouse::handle_mouse;
pub use normal::handle_normal_key;
pub(crate) use normal::{
    DASHBOARD_KEYBINDING_ACTIONS, EXTRA_KEYBINDING_ACTIONS, default_key_for_action,
};
pub use picker::{
    handle_antigravity_session_confirm_key, handle_antigravity_session_picker_key,
    handle_bookmark_picker_key, handle_claude_session_confirm_key,
    handle_claude_session_picker_key, handle_codex_session_confirm_key,
    handle_codex_session_picker_key, handle_command_picker_key, handle_markdown_file_picker_key,
    handle_new_session_name_key, handle_notification_picker_key,
    handle_opencode_session_confirm_key, handle_opencode_session_picker_key,
    handle_session_picker_key, handle_session_switcher_key, handle_syntax_language_picker_key,
};
pub use plan_interview::handle_plan_interview_key;
pub use plan_interview_attach::handle_plan_interview_attach_doc_key;
pub use pr_review::{
    handle_compact_confirm_key, handle_pr_investigation_loading_key, handle_pr_number_prompt_key,
    handle_pr_picker_key, handle_pr_review_key, handle_pr_review_list_key,
    handle_pr_review_loading_key, handle_review_memory_bootstrap_running_key,
    handle_review_memory_compact_review_key, handle_review_memory_compact_running_key,
};
pub use precall::handle_prompt_precall_key;
pub use prompt_library::{
    handle_placeholder_fill_key, handle_prompt_editor_key, handle_prompt_library_key,
};
pub use prompt_overrides::handle_prompt_overrides_key;
pub use remote_pairing::handle_remote_pairing_key;
pub use review_destination::{
    handle_review_destination_pick_key, handle_review_feature_setup_key,
    handle_review_integrate_key,
};
pub use search::handle_search_key;
pub use skill_picker::handle_skill_picker_key;
pub use todos::{
    handle_todo_delete_disposition_key, handle_todo_implement_choice_key,
    handle_todo_quick_capture_key, handle_todo_reference_completion_key,
    handle_todo_spawn_target_key, handle_todos_host_reassign_key, handle_todos_key,
};
pub use view::handle_view_key;

pub fn handle_key(app: &mut App, key: KeyEvent, visible_rows: u16) -> Result<()> {
    let result = if app.pr_workspace.is_some() {
        pr_workspace::handle(app, key, visible_rows)
    } else {
        handle_key_inner(app, key, visible_rows)
    };
    app.reconcile_pr_workspace();
    result
}

fn handle_key_inner(app: &mut App, key: KeyEvent, visible_rows: u16) -> Result<()> {
    use crate::app::AppMode;

    if app.review_questions().is_some_and(|q| q.open) {
        return review_questions::handle(app, key);
    }

    match &app.mode {
        AppMode::Normal => handle_normal_key(app, key),
        AppMode::Todos(_) => handle_todos_key(app, key),
        AppMode::Learning(_) => handle_learning_key(app, key),
        AppMode::DesignReview(_) => handle_design_review_key(app, key),
        AppMode::TodoQuickCapture(_) => handle_todo_quick_capture_key(app, key),
        AppMode::FreshContextPrompt(_) => handle_fresh_context_prompt_key(app, key),
        AppMode::TodosHostReassign(_) => handle_todos_host_reassign_key(app, key.code),
        AppMode::TodoImplementChoice(_) => handle_todo_implement_choice_key(app, key.code),
        AppMode::TodoSpawnTarget(_) => handle_todo_spawn_target_key(app, key.code),
        AppMode::TodoDeleteDisposition(_) => handle_todo_delete_disposition_key(app, key.code),
        AppMode::ConfirmTodoReferenceCompletion(_) => {
            handle_todo_reference_completion_key(app, key.code)
        }
        AppMode::CreatingProject(_) => handle_create_project_key(app, key),
        AppMode::CloneProject(_) => clone_project::handle_clone_project_key(app, key),
        AppMode::CloneRootPrompt(_) => clone_project::handle_clone_root_prompt_key(app, key),
        AppMode::BrowsingPath(_) => handle_browse_path_key(app, key),
        AppMode::PlanInterviewAttachDoc(_) => handle_plan_interview_attach_doc_key(app, key),
        AppMode::CreatingFeature(_) => feature_creation::handle_create_feature_event(app, key),
        AppMode::PlanInterview(_) => handle_plan_interview_key(app, key),
        AppMode::ModelAnalysis(_) => model_analysis::handle_model_analysis_key(app, key),
        AppMode::ModelDefaultsPrototype { .. } => {
            if key.code == KeyCode::Esc || key.code == KeyCode::Char('q') {
                app.mode = AppMode::Normal;
            } else if let AppMode::ModelDefaultsPrototype {
                selected,
                harness,
                benchmark_notice,
                models,
                reasoning,
            } = &mut app.mode
            {
                match key.code {
                    KeyCode::Char('b') => *benchmark_notice = true,
                    KeyCode::Tab => *harness = (*harness + 1) % 4,
                    KeyCode::BackTab => *harness = (*harness + 3) % 4,
                    KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *selected = (*selected + 1).min(3),
                    KeyCode::Left | KeyCode::Char('h') => {
                        models[*harness][*selected] = (models[*harness][*selected] + 2) % 3
                    }
                    KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter => {
                        models[*harness][*selected] = (models[*harness][*selected] + 1) % 3
                    }
                    KeyCode::Char('r') => {
                        reasoning[*harness][*selected] = (reasoning[*harness][*selected] + 1) % 4
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        AppMode::CreatingBatchFeatures(_) => {
            batch_creation::handle_create_batch_features_event(app, key)
        }
        AppMode::DeletingProject(_) => handle_delete_project_key(app, key.code),
        AppMode::DeletingFeature(_, _) => handle_delete_feature_key(app, key.code),
        AppMode::ConfirmingQuit => dialog::handle_confirm_quit_key(app, key.code),
        AppMode::ConfirmingRemoveSession(_) => {
            dialog::handle_confirm_remove_session_key(app, key.code)
        }
        AppMode::ConfirmResourceStart(_) => handle_resource_confirm_key(app, key.code),
        AppMode::Dormant(_) => handle_dormant_key(app, key),
        AppMode::Viewing(_) => handle_view_key(app, key, visible_rows),
        AppMode::Help(_) => handle_help_key(app, key),
        AppMode::SteeringPrompt(_) => handle_steering_prompt_key(app, key),
        AppMode::Compose(_) => handle_compose_key(app, key),
        AppMode::NotificationPicker(_, _) => handle_notification_picker_key(app, key.code),
        AppMode::SessionSwitcher(_) => handle_session_switcher_key(app, key.code),
        AppMode::RenamingSession(_) | AppMode::RenamingFeature(_)
            if text_field::is_clear_key(&key) || text_field::is_unbound_ctrl_chord(&key) =>
        {
            if text_field::is_clear_key(&key) {
                match &mut app.mode {
                    AppMode::RenamingSession(state) => state.input.clear(),
                    AppMode::RenamingFeature(state) => state.input.clear(),
                    _ => {}
                }
            }
            Ok(())
        }
        AppMode::RenamingSession(_) => handle_rename_session_key(app, key.code),
        AppMode::RenamingFeature(_) => handle_rename_feature_key(app, key.code),
        AppMode::SessionConfig(_) => handle_session_config_key(app, key.code),
        AppMode::ProjectAgentConfig(_) => handle_session_config_key(app, key.code),
        AppMode::CommandPicker(_) => handle_command_picker_key(app, key.code),
        AppMode::MarkdownFilePicker(_) => handle_markdown_file_picker_key(app, key),
        AppMode::Searching(_) => handle_search_key(app, key.code),
        AppMode::NamingNewSession(_) => handle_new_session_name_key(app, key.code),
        AppMode::OpencodeSessionPicker(_) => handle_opencode_session_picker_key(app, key.code),
        AppMode::ConfirmingOpencodeSession { .. } => {
            handle_opencode_session_confirm_key(app, key.code)
        }
        AppMode::ClaudeSessionPicker(_) => handle_claude_session_picker_key(app, key.code),
        AppMode::ConfirmingClaudeSession { .. } => handle_claude_session_confirm_key(app, key.code),
        AppMode::CodexSessionPicker(_) => handle_codex_session_picker_key(app, key.code),
        AppMode::ConfirmingCodexSession { .. } => handle_codex_session_confirm_key(app, key.code),
        AppMode::AntigravitySessionPicker(_) => {
            handle_antigravity_session_picker_key(app, key.code)
        }
        AppMode::ConfirmingAntigravitySession { .. } => {
            handle_antigravity_session_confirm_key(app, key.code)
        }
        AppMode::StoppedSessionDialog(_) => handle_stopped_session_dialog_key(app, key),
        AppMode::SessionPicker(_) => handle_session_picker_key(app, key.code),
        AppMode::BookmarkPicker(_) => handle_bookmark_picker_key(app, key.code),
        AppMode::DiffPicker(_) => handle_diff_picker_key(app, key),
        AppMode::DiffViewerLoading(_) => handle_diff_viewer_key(app, key),
        AppMode::DiffViewer(_) => handle_diff_viewer_key(app, key),
        AppMode::PrNumberPrompt(_) => handle_pr_number_prompt_key(app, key),
        AppMode::PrPicker(_) => handle_pr_picker_key(app, key),
        AppMode::PrReviewList(_) => handle_pr_review_list_key(app, key),
        AppMode::IssueBrowser(_) => handle_issue_browser_key(app, key),
        AppMode::IssueSetup(_) => handle_issue_setup_key(app, key),
        AppMode::IssueDuplicateWarning(_) => handle_issue_duplicate_warning_key(app, key),
        AppMode::PrReviewLoading(_) => handle_pr_review_loading_key(app, key),
        AppMode::PrReview(_) => handle_pr_review_key(app, key),
        AppMode::PrInvestigationLoading(_) => handle_pr_investigation_loading_key(app, key),
        AppMode::ReviewMemoryBootstrapRunning(_) => {
            handle_review_memory_bootstrap_running_key(app, key)
        }
        AppMode::ReviewMemoryCompactConfirm(_) => handle_compact_confirm_key(app, key),
        AppMode::ReviewMemoryCompactRunning(_) => {
            handle_review_memory_compact_running_key(app, key)
        }
        AppMode::ReviewMemoryCompactReview(_) => handle_review_memory_compact_review_key(app, key),
        AppMode::AiReview(_) => handle_ai_review_key(app, key),
        AppMode::AiReviewRunning(_) => handle_ai_review_running_key(app, key),
        AppMode::DiffReviewPrompt(_) => handle_diff_review_key(app, key),
        AppMode::RunningHook(_) => handle_running_hook_key(app, key.code),
        AppMode::DeletingFeatureInProgress(_) => handle_deleting_feature_key(app, key.code),
        AppMode::HookPrompt(_) => handle_hook_prompt_key(app, key.code),
        AppMode::LatestPrompt(_) => handle_latest_prompt_key(app, key.code),
        AppMode::PromptLibrary(_) => handle_prompt_library_key(app, key.code),
        AppMode::PromptOverrides(_) => handle_prompt_overrides_key(app, key, visible_rows),
        AppMode::PromptPrecall(_) => handle_prompt_precall_key(app, key),
        AppMode::PromptEditor(_) => handle_prompt_editor_key(app, key),
        AppMode::PlaceholderFill(_) => handle_placeholder_fill_key(app, key),
        AppMode::SkillPicker(_) => handle_skill_picker_key(app, key),
        AppMode::ForkingFeature(_) => handle_fork_feature_key(app, key.code),
        AppMode::ThemePicker(_) => handle_theme_picker_key(app, key.code),
        AppMode::SyntaxLanguagePicker(_) => handle_syntax_language_picker_key(app, key.code),
        AppMode::DebugLog(_) => handle_debug_log_key(app, key.code),
        AppMode::MarkdownLoading(_) => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                app.cancel_markdown_loading();
            }
            Ok(())
        }
        AppMode::MarkdownViewer(_) => handle_markdown_viewer_key(app, key),
        AppMode::HarnessSetup(_) => handle_harness_setup_key(app, key.code),
        AppMode::ConfigWizard(_) => handle_config_wizard_key(app, key),
        AppMode::ReviewHarnessPick(_) => handle_review_harness_pick_key(app, key.code),
        AppMode::ReviewIntegrate(_) => handle_review_integrate_key(app, key.code),
        AppMode::ContextSettings(_) => handle_context_settings_key(app, key),
        AppMode::RemotePairing(_) => handle_remote_pairing_key(app, key),
    }
}
