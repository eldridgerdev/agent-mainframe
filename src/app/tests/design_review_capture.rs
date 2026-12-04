//! Design Review's estimated capture rows, from fixture transcripts. tmux is
//! a mock; no harness runs.

use super::support::*;
use crate::app::design_review::room::DesignReviewRoom;
use crate::app::setup::DESIGN_REVIEW_BLOCK;
use crate::app::*;
use crate::db::design_review::DesignReviewWindow;
use crate::design_review::outbox;
use crate::design_review::record::{DecisionKind, DecisionRecord, OutboxLine};
use crate::design_review::usage::UsageRow;
use crate::project::{SessionKind, VibeMode};
use crate::token_cost::cost::TokenCounts;
use crate::token_cost::ledger::{
    Agent, LedgerContext, LedgerRow, Phase, Provenance, Task, estimate_tokens_from_bytes,
};
use crate::token_tracking::{SessionTokenTracker, TokenPricingConfig};
use crate::traits::{MockTmuxOps, MockWorktreeOps};
use chrono::{DateTime, Duration, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;
use std::time::Instant;
use tempfile::{NamedTempFile, TempDir};

const CLAUDE_ID: &str = "claude-1";
const FABLE: &str = "claude-fable-5-2";
const HAIKU: &str = "claude-haiku-5-5";
const CACHED: &str = r#"{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":1000}"#;
const COLD: &str = r#"{"input_tokens":100,"output_tokens":50}"#;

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

fn encode(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn line(req: &str, model: &str, time: DateTime<Utc>, usage: &str) -> String {
    format!(
        r#"{{"type":"assistant","requestId":"{req}","uuid":"u-{req}","timestamp":"{}","message":{{"id":"m-{req}","model":"{model}","usage":{usage}}}}}"#,
        time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    )
}

fn decision(uid: &str, seq: u32, at: DateTime<Utc>) -> OutboxLine {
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
        ts: at.to_rfc3339(),
    })
}

struct Fixture {
    dir: TempDir,
    home: TempDir,
    _db_file: NamedTempFile,
    app: App,
    start: DateTime<Utc>,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let mut store = store_with_repo(dir.path().to_path_buf(), ProjectStatus::Idle);
        store.projects[0].features[0].design_review = true;
        let mut session = make_session("claude", None);
        session.claude_session_id = Some(CLAUDE_ID.to_string());
        store.projects[0].features[0].sessions.push(session);
        let start = store.projects[0].features[0].created_at;
        let mut app = App::new_for_test(
            store,
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        app.token_tracker = SessionTokenTracker::new(Some(home.path().to_path_buf()), None);
        let db_file = NamedTempFile::new().unwrap();
        app.db = Some(crate::db::AmfDb::open(db_file.path()).unwrap());
        outbox::bind(dir.path(), "feat-1").unwrap();
        app.mode = AppMode::Viewing(view());
        Self {
            dir,
            home,
            _db_file: db_file,
            app,
            start,
        }
    }

    fn at(&self, seconds: i64) -> DateTime<Utc> {
        self.start + Duration::seconds(seconds)
    }

    fn decide(&self, uid: &str, seq: u32, seconds: i64) {
        outbox::append(
            &outbox::outbox_path(self.dir.path()),
            &decision(uid, seq, self.at(seconds)),
        )
        .unwrap();
    }

    fn open(&mut self) {
        assert!(
            self.app
                .open_design_review(0, 0, view(), Some(Default::default()))
        );
        self.settle();
    }

    fn room(&self) -> &DesignReviewRoom {
        match &self.app.mode {
            AppMode::DesignReview(room) => room,
            _ => panic!("expected the review room"),
        }
    }

    fn press(&mut self, c: char) {
        crate::handlers::handle_key(
            &mut self.app,
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            40,
        )
        .unwrap();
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

    fn transcript(&self, id: &str, lines: &[String]) {
        self.transcript_in(self.dir.path(), id, lines);
    }

    /// A transcript filed under the session cwd `cwd`.
    fn transcript_in(&self, cwd: &Path, id: &str, lines: &[String]) {
        let dir = self.home.path().join(".claude/projects").join(encode(cwd));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
    }

    fn subagent(&self, lines: &[String]) {
        let dir = self
            .home
            .path()
            .join(".claude/projects")
            .join(encode(self.dir.path()))
            .join(CLAUDE_ID)
            .join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent-a.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn usage(&self) -> Vec<UsageRow> {
        self.app
            .db
            .as_ref()
            .unwrap()
            .design_review_usage("feat-1")
            .unwrap()
    }

    fn capture(&self, task: &str) -> Vec<UsageRow> {
        self.usage()
            .into_iter()
            .filter(|r| r.phase == "capture" && r.task == task)
            .collect()
    }

    fn insert(&self, phase: Phase, task: Task, provenance: Provenance) {
        let row = LedgerRow::from_counts(
            LedgerContext {
                phase,
                task,
                agent: Agent::Developer,
                harness: "claude".into(),
                model: FABLE.into(),
                reasoning: String::new(),
                round: 1,
                agenda_item: None,
            },
            TokenCounts {
                input: Some(7),
                ..Default::default()
            },
            provenance,
            None,
            self.start,
            &TokenPricingConfig::default(),
        );
        self.app
            .db
            .as_ref()
            .unwrap()
            .insert_design_review_usage(&row, "feat-1", &self.app.store.projects[0].id)
            .unwrap();
    }
}

fn instruction_tokens() -> u64 {
    estimate_tokens_from_bytes(DESIGN_REVIEW_BLOCK.len())
}

#[test]
fn opening_writes_estimated_capture_rows_priced_per_model() {
    let mut fx = Fixture::new();
    fx.decide("u1", 1, 90);
    fx.decide("u2", 2, 250);
    fx.transcript(
        CLAUDE_ID,
        &[
            line("r1", FABLE, fx.at(60), CACHED),
            line("r2", FABLE, fx.at(120), CACHED),
            line("r3", FABLE, fx.at(180), COLD),
        ],
    );
    fx.subagent(&[line("s1", HAIKU, fx.at(150), CACHED)]);
    fx.open();

    let t = instruction_tokens();
    let carry = fx.capture("instruction-carry");
    assert_eq!(carry.len(), 1, "{carry:?}");
    let carry = &carry[0];
    assert_eq!(carry.agent, "developer");
    assert!(carry.estimated);
    assert_eq!(carry.model.as_deref(), Some(FABLE));
    assert_eq!(carry.cache_read, Some(2 * t));
    assert_eq!(carry.input, Some(t));
    assert_eq!(carry.round, Some(1));

    let records = fx.capture("decision-record");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].model.as_deref(), Some(FABLE));
    assert!(records[0].estimated);
    assert!(records[0].output.unwrap() > 0);
    // d1 is carried by r2 and r3, d2 by none: the subagent's call is ignored.
    assert!(records[0].cache_read.is_some());
    assert!(fx.usage().iter().all(|r| r.model.as_deref() != Some(HAIKU)));
}

#[test]
fn reloading_replaces_the_rows_instead_of_appending() {
    let mut fx = Fixture::new();
    fx.transcript(CLAUDE_ID, &[line("r1", FABLE, fx.at(60), CACHED)]);
    fx.open();
    let t = instruction_tokens();
    assert_eq!(fx.capture("instruction-carry")[0].cache_read, Some(t));
    let before = fx.usage().len();

    fx.transcript(
        CLAUDE_ID,
        &[
            line("r1", FABLE, fx.at(60), CACHED),
            line("r2", FABLE, fx.at(120), CACHED),
        ],
    );
    fx.press('u');
    fx.press('r');
    fx.settle();
    assert_eq!(fx.usage().len(), before);
    assert_eq!(fx.capture("instruction-carry")[0].cache_read, Some(2 * t));
    // The open Usage tab shows the replaced rows.
    assert_eq!(fx.room().usage.rows.len(), before);

    // Reopening does not duplicate them either.
    fx.app.close_design_review();
    fx.app.mode = AppMode::Viewing(view());
    fx.open();
    assert_eq!(fx.usage().len(), before);
}

#[test]
fn a_session_id_stored_only_on_a_closed_window_is_included() {
    let mut fx = Fixture::new();
    fx.transcript("old-1", &[line("r1", FABLE, fx.at(60), CACHED)]);
    let window = DesignReviewWindow {
        id: "w1".into(),
        feature_id: "feat-1".into(),
        project_id: fx.app.store.projects[0].id.clone(),
        round: 1,
        phase: "refine".into(),
        task: "refinement".into(),
        agenda_item: None,
        labels: vec![],
        turn_ids: vec![],
        amf_session_id: "gone".into(),
        claude_session_ids: vec!["old-1".into()],
        workdir: fx.dir.path().to_string_lossy().into_owned(),
        started_at: fx.at(30),
        closed_at: Some(fx.at(100)),
        close_reason: Some("replied".into()),
    };
    fx.app
        .db
        .as_ref()
        .unwrap()
        .insert_design_review_window(&window)
        .unwrap();
    fx.open();
    let carry = fx.capture("instruction-carry");
    assert_eq!(carry.len(), 1);
    assert_eq!(carry[0].cache_read, Some(instruction_tokens()));
}

#[test]
fn a_window_id_resolves_against_the_windows_own_workdir() {
    let mut fx = Fixture::new();
    let elsewhere = TempDir::new().unwrap();
    fx.transcript_in(
        elsewhere.path(),
        "root-1",
        &[line("r1", FABLE, fx.at(60), CACHED)],
    );
    let window = DesignReviewWindow {
        id: "w1".into(),
        feature_id: "feat-1".into(),
        project_id: fx.app.store.projects[0].id.clone(),
        round: 1,
        phase: "refine".into(),
        task: "refinement".into(),
        agenda_item: None,
        labels: vec![],
        turn_ids: vec![],
        amf_session_id: "gone".into(),
        claude_session_ids: vec!["root-1".into()],
        workdir: elsewhere.path().to_string_lossy().into_owned(),
        started_at: fx.at(30),
        closed_at: Some(fx.at(100)),
        close_reason: Some("replied".into()),
    };
    fx.app
        .db
        .as_ref()
        .unwrap()
        .insert_design_review_window(&window)
        .unwrap();
    fx.open();
    let carry = fx.capture("instruction-carry");
    assert_eq!(carry.len(), 1);
    assert_eq!(carry[0].cache_read, Some(instruction_tokens()));
}

#[test]
fn a_result_for_a_deleted_feature_is_not_written() {
    let mut fx = Fixture::new();
    fx.transcript(CLAUDE_ID, &[line("r1", FABLE, fx.at(60), CACHED)]);
    fx.open();
    let before = fx.capture("instruction-carry");
    fx.transcript(
        CLAUDE_ID,
        &[
            line("r1", FABLE, fx.at(60), CACHED),
            line("r2", FABLE, fx.at(120), CACHED),
        ],
    );
    fx.app.refresh_design_review_capture(0, 0);
    fx.app.store.projects[0].features.clear();
    fx.settle();
    assert_eq!(fx.capture("instruction-carry"), before);
}

#[test]
fn no_transcript_means_no_rows_and_no_error() {
    let mut fx = Fixture::new();
    fx.open();
    assert!(fx.usage().is_empty());
    assert!(
        fx.app
            .toasts
            .iter()
            .all(|t| !matches!(t.kind, crate::app::toast::ToastKind::Error)),
        "{:?}",
        fx.app.toasts.iter().map(|t| &t.message).collect::<Vec<_>>()
    );
}

#[test]
fn replacing_leaves_other_rows_alone() {
    let mut fx = Fixture::new();
    fx.insert(Phase::Prepare, Task::Brief, Provenance::Estimated);
    fx.insert(Phase::Refine, Task::Refinement, Provenance::Measured);
    fx.insert(Phase::Capture, Task::DecisionRecord, Provenance::Measured);
    fx.transcript(CLAUDE_ID, &[line("r1", FABLE, fx.at(60), CACHED)]);
    fx.open();
    fx.press('u');
    fx.press('r');
    fx.settle();
    let usage = fx.usage();
    assert_eq!(usage.iter().filter(|r| r.phase == "prepare").count(), 1);
    assert_eq!(usage.iter().filter(|r| r.phase == "refine").count(), 1);
    // The measured capture row stays beside the estimated ones.
    let records: Vec<_> = usage
        .iter()
        .filter(|r| r.task == "decision-record" && r.phase == "capture")
        .collect();
    assert_eq!(records.len(), 1);
    assert!(!records[0].estimated);
    assert_eq!(fx.capture("instruction-carry").len(), 1);
}
