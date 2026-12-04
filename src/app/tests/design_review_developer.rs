//! Design Review L3 (ask the developer) and the developer windows that
//! measure its spend and the refinement brief's, from fixture transcripts.
//! tmux is a recording double; no harness runs.

use super::support::*;
use crate::app::design_review::room::DesignReviewRoom;
use crate::app::*;
use crate::db::design_review::DesignReviewWindow;
use crate::design_review::outbox;
use crate::design_review::record::{
    DecisionKind, DecisionRecord, OutboxLine, ReplyKind, ReplyRecord,
};
use crate::project::{SessionKind, VibeMode};
use crate::token_tracking::SessionTokenTracker;
use crate::traits::{MockTmuxOps, MockWorktreeOps};
use chrono::{DateTime, Duration, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tempfile::{NamedTempFile, TempDir};

const CLAUDE_ID: &str = "claude-1";

fn view() -> ViewState {
    ViewState::new(
        "my-project".into(),
        "my-feat".into(),
        "amf-my-feat".into(),
        "claude".into(),
        "Claude".into(),
        SessionKind::Claude,
        VibeMode::default(),
        false,
    )
}

fn decision(uid: &str, seq: u32) -> OutboxLine {
    OutboxLine::Decision(DecisionRecord {
        uid: uid.into(),
        seq,
        kind: DecisionKind::Architecture,
        title: format!("decision {seq}"),
        why: format!("because {seq}"),
        rejected: vec![],
        ask: None,
        supersedes: None,
        paths: vec![format!("src/{seq}.rs")],
        dirty: Default::default(),
        head: Some("abc123".into()),
        session_id: None,
        harness: "claude".into(),
        ts: "2026-11-13T00:00:00Z".into(),
    })
}

fn reply(uid: &str, label: &str, kind: ReplyKind, text: &str) -> OutboxLine {
    OutboxLine::Reply(ReplyRecord {
        uid: uid.into(),
        label: label.into(),
        kind,
        text: text.into(),
        session_id: Some("s1".into()),
        ts: "2026-11-14T00:00:00Z".into(),
    })
}

fn encode(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// One transcript line in the shape `claude_usage` reads.
fn line(req: &str, model: &str, time: DateTime<Utc>, usage: &str) -> String {
    format!(
        r#"{{"type":"assistant","requestId":"{req}","uuid":"u-{req}","timestamp":"{}","message":{{"id":"m-{req}","model":"{model}","usage":{usage}}}}}"#,
        time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    )
}

const FABLE: &str = "claude-fable-5-2";
const HAIKU: &str = "claude-haiku-5-5";
const BIG_USAGE: &str =
    r#"{"input_tokens":10000,"output_tokens":500,"cache_read_input_tokens":290000}"#;
const SMALL_USAGE: &str =
    r#"{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":1000}"#;

#[derive(Debug, Clone, PartialEq)]
struct Paste {
    session: String,
    window: String,
    text: String,
}

struct Fixture {
    dir: TempDir,
    home: TempDir,
    db_file: NamedTempFile,
    app: App,
    pastes: Arc<Mutex<Vec<Paste>>>,
    keys: Arc<Mutex<Vec<String>>>,
    paste_fails: Arc<AtomicBool>,
}

impl Fixture {
    fn new() -> Self {
        Self::build(true)
    }

    fn without_session() -> Self {
        Self::build(false)
    }

    fn build(with_session: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let mut store = store_with_repo(dir.path().to_path_buf(), ProjectStatus::Idle);
        store.projects[0].features[0].design_review = true;
        if with_session {
            let mut session = make_session("claude", None);
            session.claude_session_id = Some(CLAUDE_ID.to_string());
            store.projects[0].features[0].sessions.push(session);
        }
        let pastes: Arc<Mutex<Vec<Paste>>> = Arc::default();
        let keys: Arc<Mutex<Vec<String>>> = Arc::default();
        let paste_fails = Arc::new(AtomicBool::new(false));
        let mut tmux = MockTmuxOps::new();
        let (sink, fails) = (pastes.clone(), paste_fails.clone());
        tmux.expect_paste_text()
            .returning(move |session, window, text| {
                if fails.load(Ordering::SeqCst) {
                    return Err(anyhow::anyhow!("tmux is down\nsecond line"));
                }
                sink.lock().unwrap().push(Paste {
                    session: session.into(),
                    window: window.into(),
                    text: text.into(),
                });
                Ok(())
            });
        let key_sink = keys.clone();
        tmux.expect_send_key_name().returning(move |_, _, key| {
            key_sink.lock().unwrap().push(key.to_string());
            Ok(())
        });
        let mut app = App::new_for_test(store, Box::new(tmux), Box::new(MockWorktreeOps::new()));
        app.token_tracker = SessionTokenTracker::new(Some(home.path().to_path_buf()), None);
        let db_file = NamedTempFile::new().unwrap();
        app.db = Some(crate::db::AmfDb::open(db_file.path()).unwrap());
        outbox::bind(dir.path(), "feat-1").unwrap();
        let path = outbox::outbox_path(dir.path());
        outbox::append(&path, &decision("u1", 1)).unwrap();
        outbox::append(&path, &decision("u2", 2)).unwrap();
        app.mode = AppMode::Viewing(view());
        Self {
            dir,
            home,
            db_file,
            app,
            pastes,
            keys,
            paste_fails,
        }
    }

    fn open(&mut self) {
        assert!(
            self.app
                .open_design_review(0, 0, view(), Some(Default::default()))
        );
    }

    fn room(&self) -> &DesignReviewRoom {
        match &self.app.mode {
            AppMode::DesignReview(room) => room,
            _ => panic!("expected the review room"),
        }
    }

    fn press(&mut self, code: KeyCode) {
        crate::handlers::handle_key(&mut self.app, KeyEvent::new(code, KeyModifiers::NONE), 40)
            .unwrap();
    }

    fn press_shift(&mut self, c: char) {
        crate::handlers::handle_key(
            &mut self.app,
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT),
            40,
        )
        .unwrap();
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.press(KeyCode::Char(c));
        }
    }

    fn select(&mut self, title: &str) {
        let target = self
            .room()
            .items
            .iter()
            .position(|i| i.title == title)
            .unwrap_or_else(|| panic!("no item titled {title:?}"));
        while self.room().selected != target {
            let key = if self.room().selected < target {
                'j'
            } else {
                'k'
            };
            self.press(KeyCode::Char(key));
        }
    }

    fn item(&self, title: &str) -> crate::db::design_review::DesignReviewItem {
        self.room()
            .items
            .iter()
            .find(|i| i.title == title)
            .unwrap()
            .clone()
    }

    fn ask(&mut self, title: &str, question: &str) {
        self.select(title);
        self.press(KeyCode::Char('s'));
        self.type_text(question);
        self.press(KeyCode::Enter);
        // The L0 answer comes back at once, so the item waits on the reviewer.
        assert_eq!(self.item(title).state, "pending");
    }

    fn toast(&self) -> String {
        self.app
            .toasts
            .last()
            .map(|t| t.message.clone())
            .unwrap_or_default()
    }

    fn settle(&mut self) {
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        loop {
            self.app.poll_design_review_bg();
            if !self.app.design_review_packet.pending() {
                break;
            }
            assert!(Instant::now() < deadline, "background work never settled");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// `D`, wait for the price, and return the confirm line.
    fn price(&mut self) -> String {
        self.press_shift('D');
        self.settle();
        self.room()
            .developer_confirm
            .as_ref()
            .unwrap_or_else(|| panic!("no confirm: {}", self.toast()))
            .summary
            .clone()
    }

    /// `D`, price, then `y`.
    fn send(&mut self) {
        self.price();
        self.press(KeyCode::Char('y'));
    }

    fn transcript_dir(&self) -> std::path::PathBuf {
        self.home
            .path()
            .join(".claude/projects")
            .join(encode(self.dir.path()))
    }

    fn write_transcript(&self, lines: &[String]) {
        let dir = self.transcript_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{CLAUDE_ID}.jsonl")),
            lines.join("\n") + "\n",
        )
        .unwrap();
    }

    fn write_subagent(&self, lines: &[String]) {
        let dir = self.transcript_dir().join(CLAUDE_ID).join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent-a.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn db(&self) -> &crate::db::AmfDb {
        self.app.db.as_ref().unwrap()
    }

    fn windows(&self) -> Vec<DesignReviewWindow> {
        let conn = rusqlite::Connection::open(self.db_file.path()).unwrap();
        let ids: Vec<String> = conn
            .prepare("SELECT id FROM design_review_windows ORDER BY started_at, rowid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        ids.iter()
            .map(|id| self.db().design_review_window(id).unwrap().unwrap())
            .collect()
    }

    fn turn_end(&mut self) {
        self.app.handle_ipc_message_value(serde_json::json!({
            "type": "stop",
            "session_id": "amf-my-feat",
            "cwd": self.dir.path().display().to_string(),
        }));
        self.settle();
    }

    fn developer_replies(&self, lines: &[OutboxLine]) {
        let path = outbox::outbox_path(self.dir.path());
        for l in lines {
            outbox::append(&path, l).unwrap();
        }
    }

    fn usage(&self) -> Vec<crate::db::design_review::UsageRecord> {
        self.db().list_design_review_usage("feat-1").unwrap()
    }

    fn turns(&self, title: &str) -> Vec<crate::db::design_review::DesignReviewTurn> {
        self.db().design_review_turns(&self.item(title).id).unwrap()
    }
}

// ── Marking ──────────────────────────────────────────────────

#[test]
fn three_toggles_an_item_with_an_answered_question_into_the_batch() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.press(KeyCode::Char('3'));
    let id = f.item("Decision 1: decision 1").id;
    assert_eq!(f.room().developer_batch, [id]);
    f.press(KeyCode::Char('3'));
    assert!(f.room().developer_batch.is_empty());
}

#[test]
fn marking_refuses_without_a_question_and_changes_nothing() {
    let mut f = Fixture::new();
    f.open();
    f.select("Decision 1: decision 1");
    f.press(KeyCode::Char('3'));
    assert!(f.room().developer_batch.is_empty());
    assert_eq!(
        f.toast(),
        "Ask a question first (s), then send it to the developer"
    );
    f.press_shift('D');
    assert!(f.room().developer_confirm.is_none() && !f.room().developer_pricing);
}

#[test]
fn marking_refuses_while_the_developer_has_a_pending_turn() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.send();
    f.press(KeyCode::Char('3'));
    assert!(f.room().developer_batch.is_empty());
    assert_eq!(f.toast(), "The developer has not answered this item yet");
}

#[test]
fn marking_refuses_an_eleventh_item() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.press(KeyCode::Char('3'));
    // Fill the batch with ten entries (the cap counts ids, not validity).
    let id = f.room().developer_batch[0].clone();
    for n in 1..10 {
        let room = match &mut f.app.mode {
            AppMode::DesignReview(room) => room,
            _ => unreachable!(),
        };
        room.developer_batch.push(format!("other-{n}-{id}"));
    }
    f.ask("Decision 2: decision 2", "Why two?");
    f.press(KeyCode::Char('3'));
    assert_eq!(f.room().developer_batch.len(), 10);
    assert_eq!(
        f.toast(),
        "At most 10 questions go to the developer at once"
    );
}

#[test]
fn an_approved_room_refuses_to_mark_or_ask() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    match &mut f.app.mode {
        AppMode::DesignReview(room) => room.verdict = Some("approved".into()),
        _ => unreachable!(),
    }
    f.press(KeyCode::Char('3'));
    assert!(f.room().developer_batch.is_empty());
    assert_eq!(f.toast(), "This review is approved and read-only");
    f.press_shift('D');
    assert!(f.room().developer_confirm.is_none());
}

// ── Pricing ──────────────────────────────────────────────────

#[test]
fn d_prices_a_warm_cache_from_the_transcript_and_esc_drops_it() {
    let mut f = Fixture::new();
    f.write_transcript(&[line(
        "r1",
        FABLE,
        Utc::now() - Duration::minutes(1),
        BIG_USAGE,
    )]);
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    let summary = f.price();
    assert!(
        summary.starts_with(
            "Ask the developer (L3), 1 question(s): claude-fable-5-2 · context ~300.0k"
        ),
        "{summary}"
    );
    assert!(summary.contains("cache warm; $3.0"), "{summary}");
    // Nothing is written before the confirm.
    assert!(f.windows().is_empty());
    assert!(f.pastes.lock().unwrap().is_empty());
    assert!(
        f.turns("Decision 1: decision 1")
            .iter()
            .all(|t| t.role != "developer")
    );
    f.press(KeyCode::Char('x')); // other keys wait
    assert!(f.room().developer_confirm.is_some());
    f.press(KeyCode::Esc);
    assert!(f.room().developer_confirm.is_none());
    assert!(f.windows().is_empty());
}

#[test]
fn d_prices_an_expired_cache_and_an_unknown_transcript() {
    let mut f = Fixture::new();
    f.write_transcript(&[line(
        "r1",
        FABLE,
        Utc::now() - Duration::minutes(10),
        BIG_USAGE,
    )]);
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    let summary = f.price();
    assert!(summary.contains("(cache expired)"), "{summary}");
    f.press(KeyCode::Esc);

    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    let summary = f.price();
    assert_eq!(
        summary,
        "Ask the developer (L3), 1 question(s) · cost unknown: no transcript for this session yet"
    );
}

#[test]
fn esc_while_pricing_cancels_and_a_stale_result_is_dropped() {
    let mut f = Fixture::new();
    f.write_transcript(&[line("r1", FABLE, Utc::now(), BIG_USAGE)]);
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.press_shift('D');
    assert!(f.room().developer_pricing);
    f.press(KeyCode::Char('j')); // waits
    f.press(KeyCode::Esc);
    assert!(!f.room().developer_pricing);
    f.settle();
    assert!(f.room().developer_confirm.is_none());
}

#[test]
fn no_live_session_refuses_and_writes_nothing() {
    let mut f = Fixture::without_session();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.press_shift('D');
    assert_eq!(
        f.toast(),
        "The developer's session is not running. Start it, or leave the question for the brief (f)"
    );
    assert!(f.room().developer_confirm.is_none() && !f.room().developer_pricing);
    assert!(f.windows().is_empty());
    assert!(
        f.turns("Decision 1: decision 1")
            .iter()
            .all(|t| t.role != "developer")
    );
}

// ── Sending ──────────────────────────────────────────────────

#[test]
fn sending_labels_the_questions_writes_turns_and_a_window_and_pastes() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.ask("Decision 2: decision 2", "Why two\nlines?");
    // A label another item holds, and one the batched item already has.
    let plan = f.item("Plan drift").id;
    let d2 = f.item("Decision 2: decision 2").id;
    f.db().set_design_review_item_label(&plan, "Q1").unwrap();
    f.db().set_design_review_item_label(&d2, "Q2").unwrap();
    f.open();
    f.select("Decision 1: decision 1");
    f.press(KeyCode::Char('3'));
    f.select("Decision 2: decision 2");
    f.press(KeyCode::Char('3'));
    f.press_shift('D');
    f.settle();
    // No transcript: the price is unknown, still sendable.
    assert!(
        f.room()
            .developer_confirm
            .as_ref()
            .unwrap()
            .summary
            .contains("2 question(s)")
    );
    f.press(KeyCode::Enter);

    assert_eq!(
        f.item("Decision 1: decision 1").label.as_deref(),
        Some("Q3")
    );
    assert_eq!(
        f.item("Decision 2: decision 2").label.as_deref(),
        Some("Q2")
    );
    assert_eq!(f.item("Decision 1: decision 1").state, "question-open");
    assert!(f.room().developer_batch.is_empty());
    assert_eq!(f.toast(), "Asked the developer 2 question(s) as Q3, Q2");

    let pastes = f.pastes.lock().unwrap().clone();
    assert_eq!(pastes.len(), 1);
    assert_eq!(
        (pastes[0].session.as_str(), pastes[0].window.as_str()),
        ("amf-my-feat", "claude")
    );
    let text = &pastes[0].text;
    assert!(text.starts_with("Design review round 1: the reviewer has 2 question(s) for you."));
    assert!(
        text.contains("Q3 [Decision 1: decision 1] Why a table?")
            || text.contains("Q3 [Decision 1]"),
        "{text}"
    );
    assert!(text.contains("Why two lines?"), "{text}");
    assert!(text.contains("amf review reply Q3 --answer"));
    assert!(text.contains("amf review reply Q2 --answer"));
    assert_eq!(*f.keys.lock().unwrap(), ["Enter"]);
    assert!(f.app.awaiting_review_fixes.is_empty());

    for title in ["Decision 1: decision 1", "Decision 2: decision 2"] {
        let dev: Vec<_> = f
            .turns(title)
            .into_iter()
            .filter(|t| t.role == "developer")
            .collect();
        assert_eq!(dev.len(), 1);
        assert_eq!(dev[0].level.as_deref(), Some("L3"));
        assert_eq!(dev[0].status, "pending");
        assert!(
            dev[0].body.starts_with("Asked the developer as Q"),
            "{}",
            dev[0].body
        );
        assert!(
            dev[0]
                .body
                .contains("(model unknown); waiting for its reply.")
        );
    }
    let windows = f.windows();
    assert_eq!(windows.len(), 1);
    let w = &windows[0];
    assert_eq!(
        (w.phase.as_str(), w.task.as_str()),
        ("discuss", "question-L3")
    );
    assert_eq!(w.labels, ["Q3", "Q2"]);
    assert_eq!(w.turn_ids.len(), 2);
    assert_eq!(w.amf_session_id, "session-claude");
    assert_eq!(w.claude_session_ids, [CLAUDE_ID]);
    assert!(w.closed_at.is_none() && w.agenda_item.is_none());
}

#[test]
fn a_failed_paste_marks_the_window_not_sent_and_the_turns_failed() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    let state_before = f.item("Decision 1: decision 1").state;
    f.paste_fails.store(true, Ordering::SeqCst);
    f.send();
    // Nobody was asked: the item keeps waiting on the reviewer.
    assert_eq!(f.item("Decision 1: decision 1").state, state_before);
    assert!(
        f.toast()
            .starts_with("Could not reach the developer's session: tmux is down"),
        "{}",
        f.toast()
    );
    assert!(!f.toast().contains("second line"));
    let windows = f.windows();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].close_reason.as_deref(), Some("not-sent"));
    assert!(windows[0].closed_at.is_some());
    let dev: Vec<_> = f
        .turns("Decision 1: decision 1")
        .into_iter()
        .filter(|t| t.role == "developer")
        .collect();
    assert_eq!(dev[0].status, "failed");
    assert!(
        dev[0]
            .body
            .starts_with("Could not reach the developer's session: tmux is down")
    );
    // The label stays; the question can be asked again.
    assert_eq!(
        f.item("Decision 1: decision 1").label.as_deref(),
        Some("Q1")
    );
    assert!(f.keys.lock().unwrap().is_empty());
}

// ── Windows ──────────────────────────────────────────────────

fn started(f: &Fixture) -> DateTime<Utc> {
    f.windows()[0].started_at
}

#[test]
fn a_reply_and_a_turn_end_close_the_window_with_measured_rows() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.send();
    let t0 = started(&f);
    f.write_transcript(&[
        line("before", FABLE, t0 - Duration::hours(1), SMALL_USAGE),
        line("r1", FABLE, t0 + Duration::seconds(1), BIG_USAGE),
        line("late", FABLE, Utc::now() + Duration::hours(1), SMALL_USAGE),
    ]);
    f.write_subagent(&[line("s1", HAIKU, t0 + Duration::seconds(2), SMALL_USAGE)]);
    f.developer_replies(&[reply("r-1", "Q1", ReplyKind::Answer, "Because tables.")]);

    // A turn end that happens ten minutes after the ask.
    f.app.ingest_design_review_outbox(0, 0);
    f.app
        .check_design_review_windows(0, 0, t0 + Duration::minutes(10));
    f.settle();

    let windows = f.windows();
    assert_eq!(windows[0].close_reason.as_deref(), Some("replied"));
    assert!(windows[0].closed_at.is_some());
    let rows = f.usage();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let by_model = |m: &str| rows.iter().find(|r| r.row.model == m).unwrap();
    let (fable, haiku) = (by_model(FABLE), by_model(HAIKU));
    for r in [fable, haiku] {
        assert_eq!(r.row.agent.as_str(), "developer");
        assert_eq!(r.row.phase.as_str(), "discuss");
        assert_eq!(r.row.task.as_str(), "question-L3");
        assert_eq!(r.row.provenance.as_str(), "measured");
        assert_eq!(r.row.harness, "claude");
        assert_eq!(
            r.row.agenda_item.as_deref(),
            Some(f.item("Decision 1: decision 1").id.as_str())
        );
    }
    // 10k in at $8, 290k read at $0.80, 500 out at $40 (per million).
    assert!(
        (fable.row.cost_usd - (0.08 + 0.232 + 0.02)).abs() < 1e-9,
        "{}",
        fable.row.cost_usd
    );
    // The Haiku subagent call is priced as Haiku: 100 in, 1000 read, 50 out.
    assert!(
        (haiku.row.cost_usd - (0.00001 + 0.00001 + 0.000025)).abs() < 1e-9,
        "{}",
        haiku.row.cost_usd
    );

    let turns = f.turns("Decision 1: decision 1");
    let l3 = turns
        .iter()
        .find(|t| t.level.as_deref() == Some("L3"))
        .unwrap();
    assert_eq!(l3.status, "done");
    assert_eq!(l3.usage_id, Some(rows.iter().map(|r| r.id).min().unwrap()));
    assert!(l3.body.contains("\nMeasured: 2 call(s), "), "{}", l3.body);
    assert!(
        l3.body
            .contains("UTC (includes anything else the session did then)."),
        "{}",
        l3.body
    );
    // The answer landed: the item is back to pending and the reply is a turn.
    assert!(
        turns
            .iter()
            .any(|t| t.role == "developer" && t.level.is_none())
    );
    let stored = f.db().design_review_items(&f.room().round_id).unwrap();
    let d1 = stored
        .iter()
        .find(|i| i.title == "Decision 1: decision 1")
        .unwrap();
    assert_eq!(d1.state, "pending");
}

#[test]
fn a_window_without_transcript_entries_says_so() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.send();
    f.developer_replies(&[reply("r-1", "Q1", ReplyKind::Answer, "Because.")]);
    f.turn_end();
    assert!(f.usage().is_empty());
    let l3 = f
        .turns("Decision 1: decision 1")
        .into_iter()
        .find(|t| t.level.as_deref() == Some("L3"))
        .unwrap();
    assert_eq!(l3.status, "done");
    assert_eq!(l3.usage_id, None);
    assert!(
        l3.body
            .ends_with("No usage was found in the session transcript for this window."),
        "{}",
        l3.body
    );
}

#[test]
fn a_partial_reply_keeps_the_window_open_until_the_rest_arrive() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.ask("Decision 2: decision 2", "Why two?");
    f.select("Decision 1: decision 1");
    f.press(KeyCode::Char('3'));
    f.select("Decision 2: decision 2");
    f.press(KeyCode::Char('3'));
    f.send();
    f.developer_replies(&[reply("r-1", "Q1", ReplyKind::Answer, "One.")]);
    f.turn_end();
    assert!(f.windows()[0].closed_at.is_none());
    f.developer_replies(&[reply("r-2", "Q2", ReplyKind::Answer, "Two.")]);
    f.turn_end();
    assert_eq!(f.windows()[0].close_reason.as_deref(), Some("replied"));
}

#[test]
fn a_window_expires_after_a_day_at_start_plus_24_hours() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.send();
    let t0 = started(&f);
    f.write_transcript(&[
        line("in", FABLE, t0 + Duration::hours(23), SMALL_USAGE),
        line(
            "out",
            FABLE,
            t0 + Duration::hours(24) + Duration::seconds(1),
            SMALL_USAGE,
        ),
    ]);
    f.app
        .check_design_review_windows(0, 0, t0 + Duration::hours(23));
    f.settle();
    assert!(f.windows()[0].closed_at.is_none());
    f.app
        .check_design_review_windows(0, 0, t0 + Duration::hours(30));
    f.settle();
    let w = &f.windows()[0];
    assert_eq!(w.close_reason.as_deref(), Some("expired"));
    assert_eq!(w.closed_at, Some(t0 + Duration::hours(24)));
    assert_eq!(f.usage().len(), 1);
}

#[test]
fn a_new_window_on_the_same_session_supersedes_the_open_one() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.ask("Decision 2: decision 2", "Why two?");
    f.select("Decision 1: decision 1");
    f.send();
    let t0 = started(&f);
    f.write_transcript(&[line(
        "a",
        FABLE,
        t0 + Duration::milliseconds(1),
        SMALL_USAGE,
    )]);
    std::thread::sleep(std::time::Duration::from_millis(20));
    f.select("Decision 2: decision 2");
    f.send();
    f.settle();
    let windows = f.windows();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].close_reason.as_deref(), Some("superseded"));
    assert_eq!(windows[0].closed_at, Some(windows[1].started_at));
    assert!(windows[1].closed_at.is_none());
    assert_eq!(f.usage().len(), 1);
}

// ── Refinement ───────────────────────────────────────────────

fn request_change(f: &mut Fixture, title: &str, text: &str) {
    f.select(title);
    f.press(KeyCode::Char('c'));
    f.type_text(text);
    f.press(KeyCode::Enter);
}

#[test]
fn a_brief_that_does_not_reach_the_live_session_closes_its_window_unsent() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 2: decision 2", "Why two?");
    f.select("Decision 2: decision 2");
    f.send();
    let l3 = f.windows()[0].id.clone();
    request_change(&mut f, "Decision 1: decision 1", "use a table");
    f.paste_fails.store(true, Ordering::SeqCst);
    f.press(KeyCode::Char('f'));
    f.press(KeyCode::Enter); // the live session
    f.press(KeyCode::Enter); // confirm
    f.settle();
    let windows = f.windows();
    assert_eq!(windows.len(), 2);
    let refine = windows.iter().find(|w| w.id != l3).unwrap();
    assert_eq!(refine.close_reason.as_deref(), Some("not-sent"));
    // The L3 window was not superseded by a brief that never arrived.
    let open = windows.iter().find(|w| w.id == l3).unwrap();
    assert!(open.closed_at.is_none());
}

#[test]
fn a_brief_sent_to_the_live_session_opens_a_measured_refine_window() {
    let mut f = Fixture::new();
    f.app.config.final_review_submit_prompt = false;
    f.open();
    request_change(&mut f, "Decision 1: decision 1", "use a table");
    f.press(KeyCode::Char('f'));
    f.press(KeyCode::Enter); // the live session
    f.press(KeyCode::Enter); // confirm
    let windows = f.windows();
    assert_eq!(windows.len(), 1);
    let w = &windows[0];
    assert_eq!(
        (w.phase.as_str(), w.task.as_str()),
        ("refine", "refinement")
    );
    assert_eq!(w.labels, ["C1"]);
    assert!(w.turn_ids.is_empty() && w.agenda_item.is_none());
    assert_eq!(w.amf_session_id, "session-claude");

    let t0 = w.started_at;
    f.write_transcript(&[line("r1", FABLE, t0 + Duration::seconds(1), SMALL_USAGE)]);
    f.app.mode = AppMode::Viewing(view());
    f.developer_replies(&[reply("r-1", "C1", ReplyKind::Done, "done")]);
    f.app.ingest_design_review_outbox(0, 0);
    f.app
        .check_design_review_windows(0, 0, t0 + Duration::minutes(1));
    f.settle();
    assert_eq!(f.windows()[0].close_reason.as_deref(), Some("replied"));
    let rows = f.usage();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].row.phase.as_str(), "refine");
    assert_eq!(rows[0].row.task.as_str(), "refinement");
    assert_eq!(rows[0].row.agent.as_str(), "developer");
    assert_eq!(rows[0].row.agenda_item, None);
}

#[test]
fn a_dedicated_destination_opens_no_window() {
    let mut f = Fixture::new();
    f.open();
    request_change(&mut f, "Decision 1: decision 1", "use a table");
    f.press(KeyCode::Char('f'));
    f.press(KeyCode::Char('j')); // the dedicated row
    f.press(KeyCode::Enter);
    f.press(KeyCode::Enter);
    assert!(f.windows().is_empty());
}

#[test]
fn project_deletion_removes_the_windows() {
    let mut f = Fixture::new();
    f.open();
    f.ask("Decision 1: decision 1", "Why a table?");
    f.send();
    assert_eq!(f.windows().len(), 1);
    f.db().delete_design_review_for_project("proj-1").unwrap();
    assert!(f.windows().is_empty());
}
