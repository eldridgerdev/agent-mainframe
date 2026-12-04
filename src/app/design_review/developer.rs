//! The question ladder's L3 (ask the developer) and the developer windows
//! that measure its spend.
//!
//! `3` marks the selected item for the room's developer batch, `D` prices the
//! batch against the developer's transcript on a worker thread and shows a
//! confirm, and confirming pastes the questions into the feature's live
//! agent session. The pure pieces (estimate, pasted text) are in
//! `crate::design_review::developer`.
//!
//! Sending (and a refinement brief sent to the live session) opens a
//! `design_review_windows` row. The window closes when every labelled item
//! has a reply (checked at agent turn end), 24 hours after it opened, or when
//! a newer window opens on the same session. Closing reads the session's
//! transcripts for the window on a worker thread and writes one measured
//! ledger row per API call: the developer's spend is read, never estimated.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use chrono::{DateTime, Duration, NaiveDateTime, SubsecRound, TimeZone, Utc};

use crate::app::pr_review::{FixTarget, fix_session_index};
use crate::app::review::FINAL_REVIEW_SESSION_LABEL;
use crate::app::{App, AppMode};
use crate::db::design_review::{DesignReviewTurn, DesignReviewWindow};
use crate::design_review::agenda::{ItemAction, ItemKind, ItemState, transition};
use crate::design_review::brief::{RequestKind, assign_labels, item_tag};
use crate::design_review::developer::{
    DeveloperEstimate, DeveloperQuestion, MAX_BATCH, developer_questions_text,
    estimate_developer_ask,
};
use crate::token_cost::claude_usage::{UsageEntry, read_window, session_paths};
use crate::token_cost::ledger::{
    Agent, LedgerContext, LedgerRow, Phase, Provenance, Task, estimate_tokens_from_bytes,
};
use crate::token_tracking::format_dollar_cost;

use super::actions::READ_ONLY;
use super::presenter::latest_question;
use super::replies::ROLE_DEVELOPER;
use super::room::DesignReviewRoom;

/// The ladder level written on an L3 turn.
pub const LEVEL_L3: &str = "L3";

/// A window open this long closes as `expired`.
const WINDOW_TTL_HOURS: i64 = 24;

const NO_SESSION: &str =
    "The developer's session is not running. Start it, or leave the question for the brief (f)";

/// A developer ask built and priced, waiting for the reviewer to confirm it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeveloperAsk {
    /// The batch, in the order the items were marked.
    pub item_ids: Vec<String>,
    /// The confirm line: question count, model, context and estimated cost.
    pub summary: String,
    /// The developer's model, when the transcript named one.
    pub model: Option<String>,
}

/// The developer's live session, resolved from the feature.
#[derive(Debug, Clone)]
struct DeveloperSession {
    tmux_session: String,
    window: String,
    amf_session_id: String,
    claude_session_id: Option<String>,
    workdir: PathBuf,
}

struct PendingPrice {
    request: u64,
    item_ids: Vec<String>,
    prompt_tokens: u64,
}

struct PriceResult {
    request: u64,
    entries: Vec<UsageEntry>,
}

struct CloseResult {
    window: DesignReviewWindow,
    reason: &'static str,
    end: DateTime<Utc>,
    entries: Vec<UsageEntry>,
}

/// Background work for L3: the pricing read for one ask, and the transcript
/// reads that close windows. Results carry a request id (pricing) or the
/// window id (closing), so a stale one is dropped.
pub(crate) struct DeveloperRuntime {
    next_request: u64,
    pricing: Option<PendingPrice>,
    price_tx: Sender<PriceResult>,
    price_rx: Receiver<PriceResult>,
    /// Window ids whose transcript read is in flight, so none is dispatched
    /// twice.
    closing: HashSet<String>,
    close_tx: Sender<CloseResult>,
    close_rx: Receiver<CloseResult>,
}

impl Default for DeveloperRuntime {
    fn default() -> Self {
        let (price_tx, price_rx) = channel();
        let (close_tx, close_rx) = channel();
        Self {
            next_request: 0,
            pricing: None,
            price_tx,
            price_rx,
            closing: HashSet::new(),
            close_tx,
            close_rx,
        }
    }
}

impl DeveloperRuntime {
    /// True while a result is left for the poll path to collect.
    pub(crate) fn pending(&self) -> bool {
        self.pricing.is_some() || !self.closing.is_empty()
    }

    pub(super) fn cancel_pricing(&mut self) {
        self.pricing = None;
    }
}

/// Parse a turn's `created_at` (`now_timestamp`'s UTC text format).
pub(super) fn parse_turn_time(text: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.3f")
        .ok()
        .map(|naive| Utc.from_utc_datetime(&naive))
}

/// Whether `item` can be marked for the developer. `room` supplies its
/// thread (the selected item's).
fn eligibility(room: &DesignReviewRoom, item_id: &str) -> Result<(), String> {
    if room.read_only() {
        return Err(READ_ONLY.to_string());
    }
    let is_selected = room.selected_item().is_some_and(|i| i.id == item_id);
    if !is_selected {
        return Ok(());
    }
    if latest_question(&room.turns, item_id).is_none() {
        return Err("Ask a question first (s), then send it to the developer".to_string());
    }
    // Only the item's own turns count: a pending ask on an ancestor from an
    // earlier round was never going to be answered for this item.
    if room
        .turns
        .iter()
        .any(|t| t.item_id == item_id && is_pending_developer_turn(t))
    {
        return Err("The developer has not answered this item yet".to_string());
    }
    Ok(())
}

fn is_pending_developer_turn(turn: &DesignReviewTurn) -> bool {
    turn.role == ROLE_DEVELOPER
        && turn.level.as_deref() == Some(LEVEL_L3)
        && turn.status == super::presenter::STATUS_PENDING
}

impl App {
    /// `3`: add the selected item to the developer batch, or take it out.
    pub fn design_review_toggle_developer_mark(&mut self) {
        let outcome = match &self.mode {
            AppMode::DesignReview(room) => {
                let Some(item) = room.selected_item() else {
                    return;
                };
                let marked = room.developer_batch.contains(&item.id);
                if room.read_only() {
                    Err(READ_ONLY.to_string())
                } else if marked {
                    Ok((item.id.clone(), false))
                } else if room.developer_batch.len() >= MAX_BATCH {
                    Err(format!(
                        "At most {MAX_BATCH} questions go to the developer at once"
                    ))
                } else {
                    eligibility(room, &item.id).map(|()| (item.id.clone(), true))
                }
            }
            _ => return,
        };
        match outcome {
            Ok((id, true)) => {
                if let Some(room) = self.design_review_room_mut() {
                    room.developer_batch.push(id);
                }
            }
            Ok((id, false)) => {
                if let Some(room) = self.design_review_room_mut() {
                    room.developer_batch.retain(|marked| *marked != id);
                }
            }
            Err(message) => self.push_toast_warning(message),
        }
    }

    fn project_id_of(&self, feature_id: &str) -> Option<String> {
        let (pi, _) = self.feature_indices_by_id(feature_id)?;
        Some(self.store.projects[pi].id.clone())
    }

    /// The developer's live session for a feature, as the brief's `live`
    /// destination resolves it.
    fn developer_session(&self, feature_id: &str) -> Option<DeveloperSession> {
        let (pi, fi) = self.feature_indices_by_id(feature_id)?;
        self.session_in(pi, fi, FixTarget::ExistingLive)
    }

    fn session_in(&self, pi: usize, fi: usize, target: FixTarget) -> Option<DeveloperSession> {
        let feature = self.store.projects.get(pi)?.features.get(fi)?;
        let si = fix_session_index(feature, target, FINAL_REVIEW_SESSION_LABEL)?;
        let session = &feature.sessions[si];
        Some(DeveloperSession {
            tmux_session: feature.tmux_session.clone(),
            window: session.tmux_window.clone(),
            amf_session_id: session.id.clone(),
            claude_session_id: session.claude_session_id.clone(),
            workdir: feature.workdir.clone(),
        })
    }

    /// The pasted questions and their labels for `items` of the open room,
    /// in agenda order: an item's `Q<n>` label is kept, the others take the
    /// lowest numbers no other item of the round holds (the brief's rule).
    fn developer_batch_questions(
        &self,
        room: &DesignReviewRoom,
        item_ids: &[String],
    ) -> Result<Vec<(String, DeveloperQuestion)>, String> {
        let db = self.db.as_ref().ok_or_else(|| {
            "Design Review needs the AMF database, which is unavailable".to_string()
        })?;
        let batch: Vec<&crate::db::design_review::DesignReviewItem> = room
            .items
            .iter()
            .filter(|item| item_ids.contains(&item.id))
            .collect();
        if batch.len() != item_ids.len() {
            return Err("An item in the batch is no longer on the agenda".to_string());
        }
        let existing: Vec<Option<&str>> = batch.iter().map(|i| i.label.as_deref()).collect();
        let reserved: Vec<String> = room
            .items
            .iter()
            .filter(|item| !item_ids.contains(&item.id))
            .filter_map(|item| item.label.clone())
            .collect();
        let labels = assign_labels(RequestKind::Question, &existing, &reserved);
        let mut out = Vec::new();
        for (item, label) in batch.into_iter().zip(labels) {
            let turns = db
                .design_review_turns(&item.id)
                .map_err(|err| format!("Cannot read the thread of {}: {err}", item.title))?;
            let Some(question) = latest_question(&turns, &item.id) else {
                return Err(format!("{}: ask a question first (s)", item.title));
            };
            if turns.iter().any(is_pending_developer_turn) {
                return Err(format!(
                    "{}: the developer has not answered yet",
                    item.title
                ));
            }
            let decision = room.decision_for(item).map(|d| (d.seq, d.title.as_str()));
            let tag = item_tag(
                ItemKind::parse(&item.kind),
                decision,
                &item.title,
                RequestKind::Question,
            );
            out.push((item.id.clone(), (label, tag, question.to_string())));
        }
        Ok(out)
    }

    /// `D`: price the batch (or the selected item) and ask for confirmation.
    pub fn design_review_begin_developer_ask(&mut self) {
        match self.start_developer_pricing() {
            Ok(()) => {}
            Err(message) => self.push_toast_warning(message),
        }
    }

    fn start_developer_pricing(&mut self) -> Result<(), String> {
        let AppMode::DesignReview(room) = &self.mode else {
            return Ok(());
        };
        if room.read_only() {
            return Err(READ_ONLY.to_string());
        }
        let item_ids: Vec<String> = if room.developer_batch.is_empty() {
            let item = room
                .selected_item()
                .ok_or_else(|| "Nothing selected".to_string())?;
            eligibility(room, &item.id)?;
            vec![item.id.clone()]
        } else {
            room.developer_batch.clone()
        };
        let session = self
            .developer_session(&room.feature_id)
            .ok_or_else(|| NO_SESSION.to_string())?;
        let questions: Vec<DeveloperQuestion> = self
            .developer_batch_questions(room, &item_ids)?
            .into_iter()
            .map(|(_, question)| question)
            .collect();
        let text = developer_questions_text(room.round, &questions);
        let prompt_tokens = estimate_tokens_from_bytes(text.len());

        let paths = session
            .claude_session_id
            .as_deref()
            .and_then(|id| session_paths(&self.token_tracker, &session.workdir, id));
        let Some(paths) = paths else {
            // No transcript to read: the price is unknown, with no worker.
            let estimate = DeveloperEstimate::Unknown;
            let ask = DeveloperAsk {
                summary: estimate.summary(item_ids.len()),
                model: None,
                item_ids,
            };
            if let Some(room) = self.design_review_room_mut() {
                room.developer_confirm = Some(ask);
            }
            return Ok(());
        };

        let runtime = &mut self.design_review_packet.developer;
        runtime.next_request += 1;
        let request = runtime.next_request;
        runtime.pricing = Some(PendingPrice {
            request,
            item_ids,
            prompt_tokens,
        });
        let tx = runtime.price_tx.clone();
        std::thread::spawn(move || {
            let entries = read_window(&paths, DateTime::<Utc>::MIN_UTC, Utc::now());
            let _ = tx.send(PriceResult { request, entries });
        });
        if let Some(room) = self.design_review_room_mut() {
            room.developer_pricing = true;
        }
        Ok(())
    }

    /// Esc while pricing: forget the request; its result is dropped.
    pub fn design_review_cancel_developer_pricing(&mut self) {
        self.design_review_packet.developer.cancel_pricing();
        if let Some(room) = self.design_review_room_mut() {
            room.developer_pricing = false;
        }
    }

    pub fn design_review_cancel_developer_ask(&mut self) {
        if let Some(room) = self.design_review_room_mut() {
            room.developer_confirm = None;
        }
    }

    /// Collect finished pricing reads and window closes. Returns whether
    /// anything changed. Called from `poll_design_review_bg`.
    pub(super) fn poll_design_review_developer(&mut self) -> bool {
        let mut changed = false;
        while let Ok(result) = self.design_review_packet.developer.price_rx.try_recv() {
            changed |= self.finish_developer_pricing(result);
        }
        while let Ok(result) = self.design_review_packet.developer.close_rx.try_recv() {
            changed |= self.finish_window_close(result);
        }
        changed
    }

    fn finish_developer_pricing(&mut self, result: PriceResult) -> bool {
        let runtime = &mut self.design_review_packet.developer;
        let current = runtime
            .pricing
            .as_ref()
            .is_some_and(|pending| pending.request == result.request);
        if !current {
            return false;
        }
        let Some(pending) = runtime.pricing.take() else {
            return false;
        };
        let estimate = estimate_developer_ask(
            &result.entries,
            Utc::now(),
            pending.prompt_tokens,
            &self.config.token_pricing,
        );
        let model = match &estimate {
            DeveloperEstimate::Known { model, .. } => Some(model.clone()),
            DeveloperEstimate::Unknown => None,
        };
        let ask = DeveloperAsk {
            summary: estimate.summary(pending.item_ids.len()),
            item_ids: pending.item_ids,
            model,
        };
        match self.design_review_room_mut() {
            Some(room) if room.developer_pricing => {
                room.developer_pricing = false;
                room.developer_confirm = Some(ask);
                true
            }
            _ => false,
        }
    }

    /// The confirm key: write the labels, turns and window, then paste.
    pub fn design_review_confirm_developer_ask(&mut self) {
        let Some(ask) = self
            .design_review_room_mut()
            .and_then(|room| room.developer_confirm.take())
        else {
            return;
        };
        if let Err(message) = self.send_developer_ask(ask) {
            self.push_toast_warning(message);
        }
    }

    fn send_developer_ask(&mut self, ask: DeveloperAsk) -> Result<(), String> {
        let AppMode::DesignReview(room) = &self.mode else {
            return Ok(());
        };
        if room.read_only() {
            return Err(READ_ONLY.to_string());
        }
        let session = self
            .developer_session(&room.feature_id)
            .ok_or_else(|| NO_SESSION.to_string())?;
        let batch = self.developer_batch_questions(room, &ask.item_ids)?;
        let questions: Vec<DeveloperQuestion> = batch.iter().map(|(_, q)| q.clone()).collect();
        let text = developer_questions_text(room.round, &questions);
        let db = self.db.as_ref().ok_or_else(|| {
            "Design Review needs the AMF database, which is unavailable".to_string()
        })?;
        let now = Utc::now().trunc_subsecs(3);
        let stamp = crate::db::learning::now_timestamp();
        let model_note = ask.model.as_deref().unwrap_or("model unknown");
        let (feature_id, round) = (room.feature_id.clone(), room.round);

        let mut turn_ids = Vec::new();
        let mut turns = Vec::new();
        for (item_id, (label, _, _)) in &batch {
            let Some(item) = room.items.iter().find(|i| &i.id == item_id) else {
                continue;
            };
            let id = uuid::Uuid::new_v4().to_string();
            turn_ids.push(id.clone());
            turns.push((
                item.clone(),
                DesignReviewTurn {
                    id,
                    item_id: item.id.clone(),
                    round_id: Some(item.round_id.clone()),
                    feature_id: item.feature_id.clone(),
                    project_id: item.project_id.clone(),
                    seq: 0,
                    role: ROLE_DEVELOPER.to_string(),
                    level: Some(LEVEL_L3.to_string()),
                    body: format!(
                        "Asked the developer as {label} ({model_note}); waiting for its reply."
                    ),
                    status: super::presenter::STATUS_PENDING.to_string(),
                    usage_id: None,
                    created_at: stamp.clone(),
                },
                label.clone(),
            ));
        }
        // The batch's items carry the project id; the window is deleted with
        // them when the project goes.
        let project_id = turns
            .first()
            .map(|(item, _, _)| item.project_id.clone())
            .ok_or_else(|| "Nothing to ask: no question is selected".to_string())?;
        let labels: Vec<String> = batch
            .iter()
            .map(|(_, (label, _, _))| label.clone())
            .collect();
        let window = DesignReviewWindow {
            id: uuid::Uuid::new_v4().to_string(),
            feature_id: feature_id.clone(),
            project_id,
            round,
            phase: Phase::Discuss.as_str().to_string(),
            task: Task::QuestionL3.as_str().to_string(),
            agenda_item: (batch.len() == 1).then(|| batch[0].0.clone()),
            labels: labels.clone(),
            turn_ids,
            amf_session_id: session.amf_session_id.clone(),
            claude_session_ids: session.claude_session_id.clone().into_iter().collect(),
            workdir: session.workdir.to_string_lossy().into_owned(),
            started_at: now,
            closed_at: None,
            close_reason: None,
        };
        let stored = db.design_review_transaction(|db| {
            for (item, turn, label) in &turns {
                db.set_design_review_item_label(&item.id, label)?;
                if let Ok(next) = transition(ItemState::parse(&item.state), ItemAction::Ask) {
                    db.set_design_review_item_state(&item.id, next.as_str(), &stamp)?;
                }
                db.append_design_review_turn(turn)?;
            }
            db.insert_design_review_window(&window)
        });
        if let Err(err) = stored {
            self.log_error(
                "design-review",
                format!("cannot save the developer ask: {err:#}"),
            );
            self.push_toast_error("Could not save that to the database; nothing was asked");
            return Ok(());
        }

        let pasted = self
            .tmux
            .paste_text(&session.tmux_session, &session.window, &text)
            .and_then(|()| {
                self.tmux
                    .send_key_name(&session.tmux_session, &session.window, "Enter")
            });
        let count = labels.len();
        match pasted {
            Ok(()) => {
                self.push_toast_info(format!(
                    "Asked the developer {count} question(s) as {}",
                    labels.join(", ")
                ));
            }
            Err(err) => {
                let reason = err.to_string();
                let one_line = reason.lines().next().unwrap_or("").trim();
                let body = format!("Could not reach the developer's session: {one_line}");
                // Nobody was asked: the items return to the state they had
                // before the send, so they keep waiting on the reviewer.
                let restore: Vec<(String, String)> = turns
                    .iter()
                    .map(|(item, _, _)| (item.id.clone(), item.state.clone()))
                    .collect();
                if let Some(db) = self.db.as_ref()
                    && let Err(err) =
                        db.abort_design_review_window(&window, Utc::now(), &body, &restore)
                {
                    self.log_error(
                        "design-review",
                        format!("cannot mark the developer ask unsent: {err:#}"),
                    );
                }
                self.log_error("design-review", body.clone());
                self.push_toast_error(body);
            }
        }
        self.design_review_refresh_after_developer_ask();
        self.close_superseded_windows(&feature_id);
        Ok(())
    }

    /// Reload the agenda rows (labels, states) and the selected thread, and
    /// clear the batch.
    fn design_review_refresh_after_developer_ask(&mut self) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        let AppMode::DesignReview(room) = &mut self.mode else {
            return;
        };
        room.developer_batch.clear();
        let items = db.design_review_items(&room.round_id);
        let selected = room.selected_item().map(|i| i.id.clone());
        match items {
            Ok(items) => room.items = items,
            Err(err) => {
                let message = format!("cannot reload the agenda: {err}");
                self.log_warn("design-review", message);
            }
        }
        if let Some(id) = selected {
            self.design_review_reload_thread(&id, true);
        }
    }
}

// Developer windows.

/// Why a window closes, and where its span ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowClose {
    Replied,
    Expired,
    Superseded,
}

impl WindowClose {
    fn as_str(self) -> &'static str {
        match self {
            WindowClose::Replied => "replied",
            WindowClose::Expired => "expired",
            WindowClose::Superseded => "superseded",
        }
    }
}

impl App {
    /// Store a window for a refinement brief about to be pasted into the
    /// developer's session (`live`, or the chosen feature). It supersedes
    /// nothing yet: [`Self::settle_refinement_window`] does that once the
    /// paste is known. A dedicated destination is not measured. A failure to
    /// store the window logs a warning and never blocks the dispatch.
    pub(super) fn open_refinement_window(
        &mut self,
        reviewed_feature_id: &str,
        round: i64,
        labels: Vec<String>,
        target: FixTarget,
        target_feature_id: Option<&str>,
    ) -> Option<DesignReviewWindow> {
        let target_indices = match target {
            FixTarget::ExistingLive => self.feature_indices_by_id(reviewed_feature_id),
            FixTarget::ExistingFeature => {
                target_feature_id.and_then(|id| self.feature_indices_by_id(id))
            }
            _ => None,
        };
        let session = target_indices.and_then(|(pi, fi)| self.session_in(pi, fi, target));
        let Some(session) = session else {
            self.log_info(
                "design-review",
                "refinement brief not measured: its destination is not the developer's live session"
                    .to_string(),
            );
            return None;
        };
        let project_id = self.project_id_of(reviewed_feature_id)?;
        let window = DesignReviewWindow {
            id: uuid::Uuid::new_v4().to_string(),
            feature_id: reviewed_feature_id.to_string(),
            project_id,
            round,
            phase: Phase::Refine.as_str().to_string(),
            task: Task::Refinement.as_str().to_string(),
            agenda_item: None,
            labels,
            turn_ids: Vec::new(),
            amf_session_id: session.amf_session_id,
            claude_session_ids: session.claude_session_id.into_iter().collect(),
            workdir: session.workdir.to_string_lossy().into_owned(),
            started_at: Utc::now().trunc_subsecs(3),
            closed_at: None,
            close_reason: None,
        };
        let db = self.db.as_ref()?;
        match db.insert_design_review_window(&window) {
            Ok(()) => Some(window),
            Err(err) => {
                self.log_warn(
                    "design-review",
                    format!("cannot store the refinement window: {err:#}"),
                );
                None
            }
        }
    }

    /// After the dispatch: a brief that reached the session supersedes what
    /// was open on it; one that did not closes its window `not-sent`, so it
    /// neither measures unrelated spend nor ends another window.
    pub(super) fn settle_refinement_window(&mut self, window: DesignReviewWindow, reached: bool) {
        if reached {
            self.close_superseded_windows(&window.feature_id);
            return;
        }
        let Some(db) = self.db.as_ref() else {
            return;
        };
        let body = "The refinement brief did not reach the developer's session";
        if let Err(err) = db.abort_design_review_window(&window, Utc::now(), body, &[]) {
            self.log_warn(
                "design-review",
                format!("cannot close the unsent refinement window: {err:#}"),
            );
        } else {
            self.log_info("design-review", format!("{body}; not measured"));
        }
    }

    /// Agent turn end: close what can close (a reply for every label, 24
    /// hours gone, or a newer window on the same session).
    pub(crate) fn check_design_review_windows(&mut self, pi: usize, fi: usize, now: DateTime<Utc>) {
        self.check_windows(pi, fi, now, true);
    }

    /// Room open: only the rules that need no reply (expiry, superseded).
    pub(crate) fn expire_design_review_windows(
        &mut self,
        pi: usize,
        fi: usize,
        now: DateTime<Utc>,
    ) {
        self.check_windows(pi, fi, now, false);
    }

    fn close_superseded_windows(&mut self, feature_id: &str) {
        if let Some((pi, fi)) = self.feature_indices_by_id(feature_id) {
            self.check_windows_where(pi, fi, Utc::now(), false, false);
        }
    }

    fn check_windows(&mut self, pi: usize, fi: usize, now: DateTime<Utc>, replies: bool) {
        self.check_windows_where(pi, fi, now, replies, true);
    }

    fn check_windows_where(
        &mut self,
        pi: usize,
        fi: usize,
        now: DateTime<Utc>,
        replies: bool,
        expiry: bool,
    ) {
        let Some(feature_id) = self
            .store
            .projects
            .get(pi)
            .and_then(|p| p.features.get(fi))
            .map(|f| f.id.clone())
        else {
            return;
        };
        let Some(db) = self.db.as_ref() else {
            return;
        };
        // The feature's own windows, plus every open window on the sessions
        // they use: another feature's refinement brief can land on this
        // feature's session (`feature:<id>`), and a window supersedes every
        // open one on its AMF session whoever opened it.
        let open = db.open_design_review_windows(&feature_id).and_then(|own| {
            let mut sessions: Vec<&str> = own.iter().map(|w| w.amf_session_id.as_str()).collect();
            sessions.sort_unstable();
            sessions.dedup();
            let mut on_sessions = Vec::new();
            for session in sessions {
                on_sessions.extend(db.open_design_review_windows_for_session(session)?);
            }
            Ok((own, on_sessions))
        });
        let (own, on_sessions) = match open {
            Ok(open) => open,
            Err(err) => {
                self.log_warn(
                    "design-review",
                    format!("cannot read the developer windows: {err:#}"),
                );
                return;
            }
        };
        let mut candidates = own;
        for window in &on_sessions {
            if !candidates.iter().any(|w| w.id == window.id) {
                candidates.push(window.clone());
            }
        }
        let mut due = Vec::new();
        for window in &candidates {
            if self
                .design_review_packet
                .developer
                .closing
                .contains(&window.id)
            {
                continue;
            }
            // A newer window on the same session ends this one where it began.
            let next = candidates
                .iter()
                .filter(|other| {
                    other.amf_session_id == window.amf_session_id
                        && other.started_at > window.started_at
                })
                .map(|other| other.started_at)
                .min();
            let expires = window.started_at + Duration::hours(WINDOW_TTL_HOURS);
            // Another feature's window is only superseded here; its replies
            // and expiry are checked with that feature.
            let mine = window.feature_id == feature_id;
            let verdict = if let Some(next) = next {
                Some((WindowClose::Superseded, next))
            } else if !mine {
                None
            } else if replies && window_replied(db, window) {
                Some((WindowClose::Replied, now))
            } else if expiry && now >= expires {
                Some((WindowClose::Expired, expires))
            } else {
                None
            };
            if let Some((reason, end)) = verdict {
                due.push((window.clone(), reason, end));
            }
        }
        for (window, reason, end) in due {
            self.dispatch_window_close(window, reason, end);
        }
    }

    /// Resolve the transcripts for a window and read its span on a worker.
    fn dispatch_window_close(
        &mut self,
        window: DesignReviewWindow,
        reason: WindowClose,
        end: DateTime<Utc>,
    ) {
        // The session's current Claude id joins the stored ones (a resumed
        // or restarted session writes a new transcript).
        let current = self.store.projects.iter().find_map(|p| {
            p.features.iter().find_map(|f| {
                f.sessions
                    .iter()
                    .find(|s| s.id == window.amf_session_id)
                    .and_then(|s| s.claude_session_id.clone())
            })
        });
        let mut window = window;
        if let Some(current) = current
            && !window.claude_session_ids.contains(&current)
        {
            if let Some(db) = self.db.as_ref()
                && let Err(err) =
                    db.append_design_review_window_claude_session(&window.id, &current)
            {
                self.log_warn(
                    "design-review",
                    format!("cannot remember the developer's session id: {err:#}"),
                );
            }
            window.claude_session_ids.push(current);
        }
        let workdir = PathBuf::from(&window.workdir);
        let paths: Vec<PathBuf> = window
            .claude_session_ids
            .iter()
            .filter_map(|id| session_paths(&self.token_tracker, &workdir, id))
            .flatten()
            .collect();
        let runtime = &mut self.design_review_packet.developer;
        if !runtime.closing.insert(window.id.clone()) {
            return;
        }
        let tx = runtime.close_tx.clone();
        let reason = reason.as_str();
        std::thread::spawn(move || {
            let entries = read_window(&paths, window.started_at, end);
            let _ = tx.send(CloseResult {
                window,
                reason,
                end,
                entries,
            });
        });
    }

    /// Write a closed window's measured rows and settle its turns.
    fn finish_window_close(&mut self, result: CloseResult) -> bool {
        let CloseResult {
            window,
            reason,
            end,
            entries,
        } = result;
        self.design_review_packet
            .developer
            .closing
            .remove(&window.id);
        let phase = Phase::parse(&window.phase).unwrap_or(Phase::Discuss);
        let task = Task::parse(&window.task).unwrap_or(Task::QuestionL3);
        let rows: Vec<LedgerRow> = entries
            .iter()
            .map(|entry| {
                LedgerRow::from_counts(
                    LedgerContext {
                        phase,
                        task,
                        agent: Agent::Developer,
                        harness: "claude".to_string(),
                        model: entry.model.clone(),
                        reasoning: String::new(),
                        round: u32::try_from(window.round).unwrap_or(0),
                        agenda_item: window.agenda_item.clone(),
                    },
                    entry.counts,
                    Provenance::Measured,
                    None,
                    entry.timestamp,
                    &self.config.token_pricing,
                )
            })
            .collect();
        let note = if rows.is_empty() {
            "No usage was found in the session transcript for this window.".to_string()
        } else {
            let total: f64 = rows.iter().map(|row| row.cost_usd).sum();
            format!(
                "Measured: {} call(s), {} from {} to {} UTC (includes anything else the \
                 session did then).",
                rows.len(),
                format_dollar_cost(total),
                window.started_at.format("%H:%M"),
                end.format("%H:%M"),
            )
        };
        let Some(db) = self.db.as_ref() else {
            return false;
        };
        match db.close_design_review_window(&window, end, reason, &rows, &note) {
            Ok(Some(_)) => {}
            Ok(None) => return false,
            Err(err) => {
                self.log_warn(
                    "design-review",
                    format!("cannot close the developer window: {err:#}"),
                );
                return false;
            }
        }
        self.log_info(
            "design-review",
            format!(
                "closed a developer window ({reason}): {} measured call(s)",
                rows.len()
            ),
        );
        let open_here = matches!(&self.mode, AppMode::DesignReview(room) if room.feature_id == window.feature_id);
        if open_here {
            let selected = match &self.mode {
                AppMode::DesignReview(room) => room.selected_item().map(|i| i.id.clone()),
                _ => None,
            };
            if let Some(id) = selected {
                self.design_review_reload_thread(&id, false);
            }
            self.design_review_reload_usage();
        }
        true
    }
}

/// Every label of the window has a developer reply made since it opened.
fn window_replied(db: &crate::db::AmfDb, window: &DesignReviewWindow) -> bool {
    if window.labels.is_empty() {
        return false;
    }
    let since = window.started_at.trunc_subsecs(3);
    window.labels.iter().all(|label| {
        let Ok(Some(item)) = db.design_review_item_by_label(&window.feature_id, label) else {
            return false;
        };
        db.design_review_turns(&item.id).is_ok_and(|turns| {
            turns.iter().any(|turn| {
                turn.role == ROLE_DEVELOPER
                    && turn.level.is_none()
                    && parse_turn_time(&turn.created_at).is_some_and(|at| at >= since)
            })
        })
    })
}
