//! AMF Remote's Brief view (`summarize_session`): a few readable lines on
//! where one session stands, for a window too small to read the terminal in
//! (the desktop overlay).
//!
//! A brief is a headless run (`session.brief`), so it can't be answered on
//! the main loop the way other `/actions` are. The main loop captures the
//! pane and resolves the prompt, then hands the reply to a worker thread.
//! Two rules keep the cost down while the overlay asks after every turn:
//! - A brief is reused while the terminal text and prompt template it was
//!   made from are unchanged, so asking again costs nothing. Refresh asks for
//!   a `fresh` one, which runs again regardless.
//! - One run per session at a time: a second ask while one runs waits for
//!   it rather than starting another.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use serde_json::{Value, json};

use crate::project::{AgentKind, ProjectStatus};
use crate::prompts::PromptId;
use crate::summary;

use super::App;
use super::session_ops::agent_for_session_kind;

type Reply = tokio::sync::oneshot::Sender<Result<Value, String>>;

/// Runs the headless model: `HeadlessRunner::run`, or a fake in tests.
pub(crate) type BriefGenerator = fn(&AgentKind, &Path, &str, Option<&str>, bool) -> Result<String>;

#[derive(Default)]
struct BriefState {
    /// Session id → (hash of the template and terminal text, the brief made
    /// from them, what making it cost).
    done: HashMap<String, (u64, String, f64)>,
    /// Session id → everyone waiting on the run in flight.
    running: HashMap<String, Vec<Reply>>,
}

/// Shared between the main loop and the brief workers.
#[derive(Default, Clone)]
pub(crate) struct BriefCache(Arc<Mutex<BriefState>>);

impl BriefCache {
    fn lock(&self) -> MutexGuard<'_, BriefState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// What a brief needs to know about its session.
struct BriefTarget {
    tmux_session: String,
    window: String,
    workdir: PathBuf,
    repo: PathBuf,
    /// The session's own harness; the feature's for a plain terminal.
    harness: AgentKind,
}

fn input_hash(template: &str, text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (template, text).hash(&mut hasher);
    hasher.finish()
}

fn run_headless(
    harness: &AgentKind,
    workdir: &Path,
    prompt: &str,
    model: Option<&str>,
    restricted: bool,
) -> Result<String> {
    crate::headless::HeadlessRunner::run(harness, workdir, prompt, model, restricted)
}

impl App {
    pub(super) fn remote_summarize_session(&mut self, session_id: &str, fresh: bool, reply: Reply) {
        self.remote_summarize_session_with(session_id, fresh, reply, run_headless);
    }

    pub(super) fn remote_summarize_session_with(
        &mut self,
        session_id: &str,
        fresh: bool,
        reply: Reply,
        generate: BriefGenerator,
    ) {
        let target = match self.brief_target(session_id) {
            Ok(target) => target,
            Err(reason) => {
                let _ = reply.send(Err(reason));
                return;
            }
        };
        let content = self
            .tmux
            .capture_pane_history(
                &target.tmux_session,
                &target.window,
                summary::BRIEF_HISTORY_LINES,
            )
            .ok()
            .as_deref()
            .and_then(summary::brief_input);
        let Some(content) = content else {
            let _ = reply.send(Err("Nothing on screen yet.".into()));
            return;
        };
        let (template, _) = self.resolve_headless_template(
            PromptId::SessionBrief,
            &target.harness,
            &target.repo,
            &target.workdir,
        );
        // The template too, so editing the prompt override makes a new brief.
        let hash = input_hash(&template, &content);
        {
            let mut state = self.remote_briefs.lock();
            if !fresh
                && let Some((made_from, brief, cost)) = state.done.get(session_id)
                && *made_from == hash
            {
                let _ = reply.send(Ok(
                    json!({ "brief": brief, "cost_usd": cost, "cached": true }),
                ));
                return;
            }
            if let Some(waiting) = state.running.get_mut(session_id) {
                waiting.push(reply);
                return;
            }
            state.running.insert(session_id.to_string(), vec![reply]);
        }

        self.announce_headless_run(PromptId::SessionBrief, &target.harness);
        let cache = self.remote_briefs.clone();
        let session_id = session_id.to_string();
        std::thread::spawn(move || {
            let result = summary::brief_from_content_with(
                &content,
                &target.workdir,
                &target.harness,
                &template,
                generate,
            )
            .map_err(|e| format!("Couldn't summarize the session: {e}"));
            let cost = result.as_ref().map_or(0.0, |brief| {
                summary::estimate_brief_cost_usd(&target.harness, &template, &content, brief)
            });
            let waiting = {
                let mut state = cache.lock();
                if let Ok(brief) = &result {
                    state
                        .done
                        .insert(session_id.clone(), (hash, brief.clone(), cost));
                }
                state.running.remove(&session_id).unwrap_or_default()
            };
            // The run is paid for once, by whoever asked first.
            for (n, reply) in waiting.into_iter().enumerate() {
                let _ = reply.send(
                    result
                        .clone()
                        .map(|brief| json!({ "brief": brief, "cost_usd": cost, "cached": n > 0 })),
                );
            }
        });
    }

    fn brief_target(&self, session_id: &str) -> Result<BriefTarget, String> {
        for project in &self.store.projects {
            for feature in &project.features {
                let Some(session) = feature.sessions.iter().find(|s| s.id == session_id) else {
                    continue;
                };
                if feature.status == ProjectStatus::Stopped || !session.runs_with_feature() {
                    return Err("That session isn't running.".into());
                }
                return Ok(BriefTarget {
                    tmux_session: feature.tmux_session.clone(),
                    window: session.tmux_window.clone(),
                    workdir: feature.workdir.clone(),
                    repo: project.repo.clone(),
                    harness: agent_for_session_kind(&session.kind)
                        .unwrap_or_else(|| feature.agent.clone()),
                });
            }
        }
        Err("That session no longer exists.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::SessionKind;
    use crate::traits::MockTmuxOps;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    fn fake(_: &AgentKind, _: &Path, prompt: &str, _: Option<&str>, _: bool) -> Result<String> {
        RUNS.fetch_add(1, Ordering::SeqCst);
        assert!(prompt.contains("Allow edit?"));
        Ok("Wants to edit app.js.\n1 Yes · 2 No".into())
    }

    fn app_with_session(screen: &'static str, status: ProjectStatus) -> (App, String) {
        let (_db, mut app) = super::super::remote_server::tests::test_app_with_feature_and_db();
        let mut tmux = MockTmuxOps::new();
        tmux.expect_capture_pane_history()
            .returning(move |_, _, _| Ok(screen.to_string()));
        app.tmux = Box::new(tmux);
        let feature = &mut app.store.projects[0].features[0];
        feature.status = status;
        let id = feature.add_session(SessionKind::Claude).id.clone();
        (app, id)
    }

    fn ask(app: &mut App, id: &str) -> Result<Value, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.remote_summarize_session_with(id, false, tx, fake);
        rx.blocking_recv().expect("every ask is answered")
    }

    #[test]
    fn a_brief_is_reused_until_the_screen_or_prompt_changes() {
        let (mut app, id) =
            app_with_session("Allow edit?\n1 Yes 2 No\n\n\n", ProjectStatus::Active);
        let before = RUNS.load(Ordering::SeqCst);
        let first = ask(&mut app, &id).unwrap();
        assert_eq!(first["brief"], "Wants to edit app.js.\n1 Yes · 2 No");
        assert!(first["cost_usd"].as_f64().unwrap() > 0.0);
        let again = ask(&mut app, &id).unwrap();
        assert_eq!(again["brief"], first["brief"]);
        assert_eq!(again["cost_usd"], first["cost_usd"]);
        assert_eq!(again["cached"], true, "a reused brief isn't a new run");
        assert_eq!(
            RUNS.load(Ordering::SeqCst) - before,
            1,
            "the second ask is served from the cache"
        );

        // Refresh runs again on the same screen.
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.remote_summarize_session_with(&id, true, tx, fake);
        assert_eq!(rx.blocking_recv().unwrap().unwrap()["cached"], false);
        assert_eq!(RUNS.load(Ordering::SeqCst) - before, 2);
        assert_eq!(ask(&mut app, &id).unwrap()["cached"], true);

        let template = PromptId::SessionBrief.spec().default_template;
        app.db
            .as_ref()
            .unwrap()
            .upsert_prompt_override(
                PromptId::SessionBrief.as_str(),
                &crate::db::prompt_overrides::OverrideScope::Global,
                None,
                &format!("Be terse.\n{template}"),
            )
            .unwrap();
        assert_eq!(ask(&mut app, &id).unwrap()["cached"], false);
        assert_eq!(
            RUNS.load(Ordering::SeqCst) - before,
            3,
            "an edited prompt makes a new brief"
        );
    }

    #[test]
    fn a_stopped_feature_an_unknown_session_and_an_empty_screen_are_refused() {
        let (mut app, id) = app_with_session("Allow edit?", ProjectStatus::Stopped);
        assert_eq!(
            ask(&mut app, &id).unwrap_err(),
            "That session isn't running."
        );
        assert_eq!(
            ask(&mut app, "nope").unwrap_err(),
            "That session no longer exists."
        );

        let (mut app, id) = app_with_session(" \n\n", ProjectStatus::Idle);
        assert_eq!(ask(&mut app, &id).unwrap_err(), "Nothing on screen yet.");
    }
}
