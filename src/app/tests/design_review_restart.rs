//! Design Review "start a new review": archiving the current review, the
//! fresh base, and the offer after the feature's pull request is merged.

use super::design_review_packet::{git, repo};
use super::support::*;
use crate::app::design_review::effective_base_for_test;
use crate::app::design_review::room::DesignReviewRoom;
use crate::app::*;
use crate::design_review::outbox;
use crate::design_review::record::{DecisionKind, DecisionRecord, OutboxLine};
use crate::github::{TerminalPr, TerminalPrState};
use crate::project::{SessionKind, VibeMode};
use crate::traits::{MockTmuxOps, MockWorktreeOps};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;
use tempfile::{NamedTempFile, TempDir};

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

fn press(app: &mut App, code: KeyCode) {
    crate::handlers::handle_key(app, KeyEvent::new(code, KeyModifiers::NONE), 40).unwrap();
}

fn decision(uid: &str, seq: u32) -> OutboxLine {
    OutboxLine::Decision(DecisionRecord {
        uid: uid.into(),
        seq,
        kind: DecisionKind::Architecture,
        title: format!("decision {uid}"),
        why: "because".into(),
        rejected: vec![],
        ask: None,
        supersedes: None,
        paths: vec!["src/lib.rs".into()],
        dirty: Default::default(),
        head: None,
        session_id: None,
        harness: "claude".into(),
        ts: "2026-11-13T00:00:00Z".into(),
    })
}

/// A Design Review feature whose workdir is a git repository, with two
/// decisions in its outbox.
fn setup(dir: &TempDir) -> (NamedTempFile, App) {
    let mut store = store_with_repo(dir.path().to_path_buf(), ProjectStatus::Idle);
    store.projects[0].features[0].design_review = true;
    let mut app = App::new_for_test(
        store,
        Box::new(MockTmuxOps::new()),
        Box::new(MockWorktreeOps::new()),
    );
    let db_file = NamedTempFile::new().unwrap();
    app.db = Some(crate::db::AmfDb::open(db_file.path()).unwrap());
    outbox::bind(dir.path(), "feat-1").unwrap();
    let path = outbox::outbox_path(dir.path());
    outbox::append(&path, &decision("u1", 1)).unwrap();
    outbox::append(&path, &decision("u2", 2)).unwrap();
    app.mode = AppMode::Viewing(view());
    (db_file, app)
}

fn room(app: &App) -> &DesignReviewRoom {
    match &app.mode {
        AppMode::DesignReview(room) => room,
        _ => panic!("expected the review room"),
    }
}

fn titles(app: &App) -> Vec<String> {
    room(app).items.iter().map(|i| i.title.clone()).collect()
}

fn open(app: &mut App) {
    assert!(app.open_design_review(0, 0, view(), None));
}

/// Wait for the background open the restart hands over to.
fn finish_opening(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.design_review_opening.is_some() {
        if app.poll_design_review_opening() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the room never opened"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn count(db_file: &NamedTempFile, query: &str) -> i64 {
    rusqlite::Connection::open(db_file.path())
        .unwrap()
        .query_row(query, [], |r| r.get(0))
        .unwrap()
}

fn head(dir: &Path) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn restart(app: &mut App) {
    press(app, KeyCode::Char('N'));
    assert!(room(app).restart_confirm);
    press(app, KeyCode::Char('y'));
    // The packet's work in flight reports first.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while matches!(app.mode, AppMode::DesignReview(_)) {
        assert!(room(app).restart_waiting);
        app.poll_design_review_bg();
        assert!(
            std::time::Instant::now() < deadline,
            "the restart never ran"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(matches!(app.mode, AppMode::Viewing(_)), "the room reopens");
    finish_opening(app);
}

#[test]
fn starting_a_new_review_archives_the_old_one_and_numbers_from_one() {
    let dir = repo();
    let (db_file, mut app) = setup(&dir);
    open(&mut app);
    assert!(titles(&app).contains(&"Decision 2: decision u2".to_string()));
    press(&mut app, KeyCode::Char('a'));

    // Esc keeps the review.
    press(&mut app, KeyCode::Char('N'));
    press(&mut app, KeyCode::Esc);
    assert!(!room(&app).restart_confirm);
    assert_eq!(room(&app).items.len(), titles(&app).len());

    restart(&mut app);
    assert_eq!(
        titles(&app),
        ["Brief", "Architecture", "Key flow", "Fit", "Plan drift"]
    );
    assert_eq!(room(&app).items[0].state, "pending", "a fresh agenda");
    assert_eq!(room(&app).round, 1);
    assert!(!outbox::outbox_path(dir.path()).exists());

    // Spend: the table is this review's, the total keeps the earlier one.
    assert_eq!(room(&app).usage.earlier.reviews, 1);
    assert!(
        room(&app).cost_total.contains("this review")
            && room(&app).cost_total.contains("all reviews"),
        "{}",
        room(&app).cost_total
    );

    // Everything moved to the archive; nothing was deleted.
    assert_eq!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_decisions WHERE feature_id = 'feat-1'"
        ),
        0
    );
    assert_eq!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_decisions
             WHERE feature_id LIKE 'feat-1~archived~manual~%'"
        ),
        2
    );
    assert_eq!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_review_items
             WHERE feature_id LIKE 'feat-1~archived~%' AND state = 'accepted'"
        ),
        1
    );
    // The fresh review diffs from the HEAD it started at.
    assert_eq!(
        app.design_review_fresh_base("feat-1"),
        Some(head(dir.path()))
    );
    assert_eq!(room(&app).snapshot.files.as_ref().map(Vec::len), Some(0));

    // The agent's next decision is Decision 1 of the new review.
    app.close_design_review();
    outbox::append(&outbox::outbox_path(dir.path()), &decision("u9", 1)).unwrap();
    open(&mut app);
    assert!(titles(&app).contains(&"Decision 1: decision u9".to_string()));
    assert!(!titles(&app).iter().any(|t| t.contains("u1")));

    // Ledger rows written for the archived review count in the total only.
    let archived_round: String = rusqlite::Connection::open(db_file.path())
        .unwrap()
        .query_row(
            "SELECT feature_id FROM design_review_rounds WHERE feature_id LIKE 'feat-1~%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    rusqlite::Connection::open(db_file.path())
        .unwrap()
        .execute(
            "INSERT INTO design_review_usage
             (feature_id, project_id, phase, task, agent, provenance, cost_usd, started_at)
             VALUES (?1, 'p', 'prepare', 'brief', 'scribe', 'measured', 2.5,
                     '2026-12-01T00:00:00Z')",
            [&archived_round],
        )
        .unwrap();
    app.design_review_reload_usage();
    assert_eq!(room(&app).usage.earlier.cost, Some(2.5));
    assert!(
        !room(&app)
            .usage
            .rows
            .iter()
            .any(|r| r.cost_usd == Some(2.5))
    );
    assert!(room(&app).cost_total.ends_with("all reviews"));

    // Deleting the project still removes the archive.
    app.close_design_review();
    let project_id = app.store.projects[0].id.clone();
    app.db
        .as_ref()
        .unwrap()
        .delete_design_review_for_project(&project_id)
        .unwrap();
    assert_eq!(count(&db_file, "SELECT COUNT(*) FROM design_decisions"), 0);
    assert_eq!(
        count(&db_file, "SELECT COUNT(*) FROM design_review_rounds"),
        0
    );
}

#[test]
fn a_merged_pull_request_offers_a_new_review_once() {
    let dir = repo();
    let (db_file, mut app) = setup(&dir);
    app.terminal_prs.insert(
        "feat-1".into(),
        TerminalPr {
            number: 7,
            state: TerminalPrState::Merged,
            at: "2999-01-01T00:00:00Z".into(),
        },
    );
    open(&mut app);
    assert_eq!(room(&app).merged_pr, Some(7));

    restart(&mut app);
    assert_eq!(room(&app).merged_pr, None, "archived for PR #7");
    assert_eq!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_review_rounds
             WHERE feature_id LIKE 'feat-1~archived~pr7~%'"
        ),
        1
    );

    // A review begun after the merge is not offered a restart for it.
    app.close_design_review();
    app.terminal_prs.get_mut("feat-1").unwrap().at = "2000-01-01T00:00:00Z".into();
    open(&mut app);
    assert_eq!(room(&app).merged_pr, None);
}

#[test]
fn a_closed_pull_request_offers_nothing() {
    let dir = repo();
    let (_db, mut app) = setup(&dir);
    app.terminal_prs.insert(
        "feat-1".into(),
        TerminalPr {
            number: 8,
            state: TerminalPrState::Closed,
            at: "2999-01-01T00:00:00Z".into(),
        },
    );
    open(&mut app);
    assert_eq!(room(&app).merged_pr, None);
}

#[test]
fn the_fresh_base_is_used_only_while_it_is_newer_and_reachable() {
    let dir = repo();
    let p = dir.path();
    let start = head(p);
    std::fs::write(p.join("src/lib.rs"), "pub fn b() {}\n").unwrap();
    git(p, &["commit", "-q", "-am", "after the restart"]);
    assert_eq!(
        effective_base_for_test(p, Some(&start)),
        Some(start.clone())
    );
    assert_eq!(effective_base_for_test(p, None), None);

    // A commit HEAD does not contain (history rewritten) is ignored.
    git(p, &["checkout", "-q", "-b", "elsewhere", "main"]);
    std::fs::write(p.join("other.txt"), "x\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", "elsewhere"]);
    let elsewhere = head(p);
    git(p, &["checkout", "-q", "my-feat"]);
    assert_eq!(effective_base_for_test(p, Some(&elsewhere)), None);

    // Once the default branch is merged in past it, the automatic base wins.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("main.txt"), "m\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", "main moves"]);
    git(p, &["checkout", "-q", "my-feat"]);
    git(p, &["merge", "-q", "--no-edit", "main"]);
    assert_eq!(effective_base_for_test(p, Some(&start)), None);
}

#[test]
fn a_new_review_waits_for_the_calls_in_flight() {
    use crate::app::design_review::packet::StaffRunFn;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = repo();
    let (db_file, mut app) = setup(&dir);
    let hold = Arc::new(AtomicBool::new(true));
    let gate = Arc::clone(&hold);
    let runner: StaffRunFn = Arc::new(move |_call| {
        while gate.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Err("held".into())
    });
    app.design_review_packet.set_runner_for_test(runner);
    open(&mut app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.design_review_packet.in_flight_for_test() == 0 {
        app.poll_design_review_bg();
        assert!(std::time::Instant::now() < deadline, "no run started");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    press(&mut app, KeyCode::Char('N'));
    press(&mut app, KeyCode::Char('y'));
    assert!(room(&app).restart_waiting, "the room waits");
    assert_eq!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_decisions WHERE feature_id = 'feat-1'"
        ),
        2,
        "nothing archived yet"
    );

    hold.store(false, Ordering::SeqCst);
    while matches!(app.mode, AppMode::DesignReview(_)) {
        app.poll_design_review_bg();
        assert!(
            std::time::Instant::now() < deadline,
            "the restart never ran"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The held runs' ledger rows belong to the archived review.
    assert_eq!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_review_usage WHERE feature_id = 'feat-1'"
        ),
        0
    );
    assert!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_review_usage WHERE feature_id LIKE 'feat-1~archived~%'"
        ) > 0
    );
    finish_opening(&mut app);
}

#[test]
fn esc_while_waiting_keeps_the_review() {
    let dir = repo();
    let (db_file, mut app) = setup(&dir);
    open(&mut app);
    if let AppMode::DesignReview(room) = &mut app.mode {
        room.restart_waiting = true;
    }
    press(&mut app, KeyCode::Esc);
    assert!(!room(&app).restart_waiting);
    assert!(matches!(app.mode, AppMode::DesignReview(_)));
    assert_eq!(
        count(
            &db_file,
            "SELECT COUNT(*) FROM design_decisions WHERE feature_id = 'feat-1'"
        ),
        2
    );
}
