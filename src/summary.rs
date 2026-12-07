use anyhow::Result;
use std::path::Path;

use crate::headless::HeadlessRunner;
use crate::project::AgentKind;
use crate::prompts::{PromptContext, render_template};
use crate::tmux::TmuxManager;

const SUMMARY_MAX_CHARS: usize = 60;
const MIN_CONTENT_LINES: usize = 5;

/// A brief is read in a small window: a few short lines.
pub const BRIEF_MAX_CHARS: usize = 320;
const BRIEF_MAX_LINES: usize = 4;
/// How much of the session the brief model sees, scrollback included.
pub const BRIEF_HISTORY_LINES: u32 = 80;
/// Claude's fast tier. A brief is a small, frequent read; the other harnesses
/// keep their configured default.
const BRIEF_CLAUDE_MODEL: &str = "haiku";

pub struct SummaryManager;

impl SummaryManager {
    /// `template` is the resolved `session.summary` prompt template (built-in
    /// default or a feature/project/global override), obtained on the UI
    /// thread via [`crate::app::App::resolve_headless_template`]; this runs on
    /// a worker thread and only interpolates it.
    pub fn generate_summary(
        tmux_session: &str,
        window: &str,
        workdir: &Path,
        agent: AgentKind,
        template: &str,
    ) -> Result<String> {
        let content = TmuxManager::capture_pane(tmux_session, window)?;

        summarize_content_with(&content, workdir, &agent, template, |h, w, p, m, r| {
            HeadlessRunner::run(h, w, p, m, r)
        })
    }
}

/// The terminal text a brief is made from: trailing blank lines (an idle
/// pane's empty bottom) removed. `None` when there is nothing to read.
pub fn brief_input(content: &str) -> Option<String> {
    let trimmed = content.trim_end();
    (!trimmed.trim().is_empty()).then(|| trimmed.to_string())
}

/// A few readable lines on where a session stands (`session.brief`), for
/// AMF Remote's Brief view. `content` comes from [`brief_input`].
pub fn brief_from_content_with(
    content: &str,
    workdir: &Path,
    agent: &AgentKind,
    template: &str,
    run_headless: impl FnOnce(&AgentKind, &Path, &str, Option<&str>, bool) -> Result<String>,
) -> Result<String> {
    let prompt = render_template(
        template,
        &PromptContext::new()
            .with("harness_name", agent.display_name())
            .with("max_chars", BRIEF_MAX_CHARS.to_string())
            .with("recent_lines", content),
    );
    let model = matches!(agent, AgentKind::Claude).then_some(BRIEF_CLAUDE_MODEL);
    let reply = run_headless(agent, workdir, &prompt, model, true)?;
    let brief = tidy_brief(&reply);
    anyhow::ensure!(!brief.is_empty(), "The model returned an empty brief");
    Ok(brief)
}

/// Estimated USD for one brief run: the prompt (template and terminal text)
/// as input and the reply as output, at the model's built-in rates (Claude's
/// fast tier for Claude, the default rates for other harnesses). It counts
/// text only, by the same bytes-per-token guess the prompt limits use, so it
/// leaves out whatever fixed overhead the harness adds to every run.
pub fn estimate_brief_cost_usd(
    agent: &AgentKind,
    template: &str,
    content: &str,
    brief: &str,
) -> f64 {
    use crate::headless::estimate_prompt_tokens;
    let model = if matches!(agent, AgentKind::Claude) {
        BRIEF_CLAUDE_MODEL
    } else {
        ""
    };
    let rates = crate::token_cost::pricing::lookup(model).rates;
    let input = estimate_prompt_tokens(template) + estimate_prompt_tokens(content);
    let output = estimate_prompt_tokens(brief);
    (input as f64 * rates.input + output as f64 * rates.output) / 1_000_000.0
}

/// At most [`BRIEF_MAX_LINES`] non-empty lines and [`BRIEF_MAX_CHARS`]
/// characters, cut on a character boundary.
fn tidy_brief(reply: &str) -> String {
    let joined = reply
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .take(BRIEF_MAX_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    match joined.char_indices().nth(BRIEF_MAX_CHARS) {
        Some((end, _)) => format!("{}…", joined[..end].trim_end()),
        None => joined,
    }
}

fn summarize_content_with(
    content: &str,
    workdir: &Path,
    agent: &AgentKind,
    template: &str,
    run_headless: impl FnOnce(&AgentKind, &Path, &str, Option<&str>, bool) -> Result<String>,
) -> Result<String> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() < MIN_CONTENT_LINES {
        anyhow::bail!("Content too short for summary");
    }

    let recent_lines: String = lines[lines.len().saturating_sub(50)..].join("\n");

    let prompt = render_template(
        template,
        &PromptContext::new()
            .with("harness_name", agent.display_name())
            .with("max_chars", SUMMARY_MAX_CHARS.to_string())
            .with("recent_lines", recent_lines),
    );

    let summary = run_headless(agent, workdir, &prompt, None, true)?;

    let trimmed = summary.trim().lines().next().unwrap_or("").to_string();

    let truncated = if trimmed.len() > SUMMARY_MAX_CHARS {
        let mut end = SUMMARY_MAX_CHARS;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        trimmed[..end].to_string()
    } else {
        trimmed
    };

    Ok(truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_cost_follows_the_models_rates() {
        let claude = estimate_brief_cost_usd(&AgentKind::Claude, &"a".repeat(4000), "", "");
        // 1000 input tokens at haiku's $0.10 per million.
        assert!((claude - 0.0001).abs() < 1e-9, "{claude}");
        let other = estimate_brief_cost_usd(&AgentKind::Codex, &"a".repeat(4000), "", "");
        assert!(other > claude * 5.0);
    }

    #[test]
    fn summary_uses_the_features_harness_in_restricted_headless_mode() {
        let content = (1..=MIN_CONTENT_LINES)
            .map(|line| format!("session line {line}"))
            .collect::<Vec<_>>()
            .join("\n");

        let summary = summarize_content_with(
            &content,
            Path::new("/tmp/feature"),
            &AgentKind::Codex,
            crate::prompts::PromptId::SessionSummary
                .spec()
                .default_template,
            |agent, workdir, prompt, model, restricted| {
                assert_eq!(agent, &AgentKind::Codex);
                assert_eq!(workdir, Path::new("/tmp/feature"));
                assert_eq!(model, None);
                assert!(restricted);
                assert!(prompt.contains("Summarize this Codex session"));
                assert!(prompt.contains("session line 5"));
                Ok("Implemented harness-aware summaries\nignored second line".into())
            },
        )
        .unwrap();

        assert_eq!(summary, "Implemented harness-aware summaries");
    }

    #[test]
    fn summary_renders_an_override_template_with_the_same_context_tokens() {
        let content = ["session line"; MIN_CONTENT_LINES].join("\n");
        let summary = summarize_content_with(
            &content,
            Path::new("/tmp/feature"),
            &AgentKind::Claude,
            "ONE LINE ONLY for {{harness_name}} <= {{max_chars}}:\n{{recent_lines}}",
            |_, _, prompt, _, _| {
                assert!(prompt.starts_with("ONE LINE ONLY for Claude <= 60:"));
                assert!(prompt.contains("session line"));
                Ok("ok".into())
            },
        )
        .unwrap();
        assert_eq!(summary, "ok");
    }

    #[test]
    fn brief_uses_claudes_fast_model_restricted_and_the_whole_input() {
        let brief = brief_from_content_with(
            "line one\nAllow edit? 1 Yes 2 No",
            Path::new("/tmp/feature"),
            &AgentKind::Claude,
            crate::prompts::PromptId::SessionBrief
                .spec()
                .default_template,
            |agent, _, prompt, model, restricted| {
                assert_eq!(agent, &AgentKind::Claude);
                assert_eq!(model, Some(BRIEF_CLAUDE_MODEL));
                assert!(restricted);
                assert!(prompt.contains("Claude coding agent"));
                assert!(prompt.contains("Allow edit? 1 Yes 2 No"));
                Ok("Wants to edit app.js.\n\n1 Yes · 2 No\n".into())
            },
        )
        .unwrap();
        assert_eq!(brief, "Wants to edit app.js.\n1 Yes · 2 No");
    }

    #[test]
    fn brief_keeps_other_harnesses_on_their_default_model() {
        brief_from_content_with(
            "x",
            Path::new("/w"),
            &AgentKind::Codex,
            "{{recent_lines}}",
            {
                |_, _, _, model, _| {
                    assert_eq!(model, None);
                    Ok("ok".into())
                }
            },
        )
        .unwrap();
    }

    #[test]
    fn brief_is_capped_in_lines_and_characters() {
        assert_eq!(tidy_brief("a\nb\nc\nd\ne"), "a\nb\nc\nd");
        let long = "é".repeat(BRIEF_MAX_CHARS + 10);
        let tidy = tidy_brief(&long);
        assert_eq!(tidy.chars().count(), BRIEF_MAX_CHARS + 1);
        assert!(tidy.ends_with('…'));
        assert!(
            brief_from_content_with(
                "x",
                Path::new("/w"),
                &AgentKind::Pi,
                "t",
                |_, _, _, _, _| { Ok(" \n".into()) }
            )
            .is_err()
        );
    }

    #[test]
    fn brief_input_drops_an_idle_panes_empty_bottom() {
        assert_eq!(brief_input("done\n\n   \n\n").as_deref(), Some("done"));
        assert_eq!(brief_input(" \n\n"), None);
    }

    #[test]
    fn summary_truncation_preserves_utf8_boundaries() {
        let content = ["line"; MIN_CONTENT_LINES].join("\n");
        let generated = format!("{}é", "a".repeat(SUMMARY_MAX_CHARS - 1));

        let summary = summarize_content_with(
            &content,
            Path::new("/tmp/feature"),
            &AgentKind::Pi,
            crate::prompts::PromptId::SessionSummary
                .spec()
                .default_template,
            |_, _, _, _, _| Ok(generated),
        )
        .unwrap();

        assert_eq!(summary, "a".repeat(SUMMARY_MAX_CHARS - 1));
    }
}
