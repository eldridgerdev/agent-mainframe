//! Design Review round two: when a new round starts, how items carry into it,
//! threads across rounds, the delta agenda and label resolution.

use super::support::*;
use crate::app::design_review::room::DesignReviewRoom;
use crate::app::design_review::{load_room_snapshot_for_test, round_snapshot_for_test};
use crate::app::*;
use crate::db::design_review::DesignReviewTurn;
use crate::design_review::outbox;
use crate::design_review::record::{
    DecisionKind, DecisionRecord, OutboxLine, ReplyKind, ReplyRecord,
};
use crate::project::{SessionKind, VibeMode};
use crate::traits::{MockTmuxOps, MockWorktreeOps};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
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

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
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

/// An app on a Design Review feature with three decisions in its outbox and
/// a live session to send the brief to.
fn setup(dir: &TempDir) -> (NamedTempFile, App) {
    let mut store = store_with_repo(dir.path().to_path_buf(), ProjectStatus::Idle);
    store.projects[0].features[0].design_review = true;
    store.projects[0].features[0]
        .sessions
        .push(make_session("claude", None));
    let mut tmux = MockTmuxOps::new();
    tmux.expect_paste_text().returning(|_, _, _| Ok(()));
    let mut app = App::new_for_test(store, Box::new(tmux), Box::new(MockWorktreeOps::new()));
    app.config.final_review_submit_prompt = false;
    let db_file = NamedTempFile::new().unwrap();
    app.db = Some(crate::db::AmfDb::open(db_file.path()).unwrap());
    outbox::bind(dir.path(), "feat-1").unwrap();
    let path = outbox::outbox_path(dir.path());
    for seq in 1..=3 {
        outbox::append(&path, &decision(&format!("u{seq}"), seq)).unwrap();
    }
    app.mode = AppMode::Viewing(view());
    (db_file, app)
}

fn room(app: &App) -> &DesignReviewRoom {
    match &app.mode {
        AppMode::DesignReview(room) => room,
        _ => panic!("expected the review room"),
    }
}

fn open_with(app: &mut App, fingerprint: Option<&str>, changed: Option<&[&str]>) {
    let snapshot = round_snapshot_for_test(
        fingerprint,
        changed.map(|c| c.iter().map(|p| p.to_string()).collect()),
    );
    assert!(app.open_design_review(0, 0, view(), Some(snapshot)));
}

fn open(app: &mut App) {
    open_with(app, Some("fp1"), None);
}

fn item<'a>(app: &'a App, title: &str) -> &'a crate::db::design_review::DesignReviewItem {
    room(app).items.iter().find(|i| i.title == title).unwrap()
}

fn select(app: &mut App, title: &str) {
    let index = room(app)
        .items
        .iter()
        .position(|i| i.title == title)
        .unwrap();
    app.design_review_room_mut().unwrap().selected = index;
    app.design_review_load_selected();
}

fn act(app: &mut App, title: &str, key: char, text: Option<&str>) {
    select(app, title);
    press(app, KeyCode::Char(key));
    if let Some(text) = text {
        type_text(app, text);
        press(app, KeyCode::Enter);
    }
}

fn send_brief(app: &mut App) {
    press(app, KeyCode::Char('f'));
    assert!(room(app).finish.is_some());
    press(app, KeyCode::Enter);
    press(app, KeyCode::Enter);
}

fn sql<T>(
    db_file: &NamedTempFile,
    query: &str,
    map: impl FnOnce(&rusqlite::Row) -> rusqlite::Result<T>,
) -> T {
    rusqlite::Connection::open(db_file.path())
        .unwrap()
        .query_row(query, [], map)
        .unwrap()
}

fn round_count(db_file: &NamedTempFile) -> i64 {
    sql(db_file, "SELECT COUNT(*) FROM design_review_rounds", |r| {
        r.get(0)
    })
}

/// Round 1 with d2 sent back (C1) and d1 and d3 accepted, then the reviewer
/// leaves the room. d2's label is `C1`.
fn round_one_sent_back(dir: &TempDir) -> (NamedTempFile, App) {
    let (db_file, mut app) = setup(dir);
    open(&mut app);
    act(&mut app, "Decision 1: decision 1", 'a', None);
    act(&mut app, "Decision 3: decision 3", 'a', None);
    act(&mut app, "Brief", 'a', None);
    act(&mut app, "Decision 2: decision 2", 'c', Some("split it"));
    send_brief(&mut app);
    assert!(matches!(app.mode, AppMode::Viewing(_)));
    (db_file, app)
}

fn append_outbox(dir: &TempDir, line: &OutboxLine) {
    outbox::append(&outbox::outbox_path(dir.path()), line).unwrap();
}

// ── When a round starts ──────────────────────────────────────

#[test]
fn nothing_changed_and_no_reply_reopens_the_same_round() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = round_one_sent_back(&dir);
    open(&mut app);
    assert_eq!(room(&app).round, 1);
    assert_eq!(round_count(&db_file), 1);
    assert_eq!(room(&app).delta, None);
}

#[test]
fn a_developer_reply_starts_round_two_and_carries_the_labelled_item() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = round_one_sent_back(&dir);
    append_outbox(&dir, &reply("r1", "C1", ReplyKind::Done, "split it"));
    open(&mut app);

    assert_eq!(room(&app).round, 2);
    assert_eq!(round_count(&db_file), 2);
    let carried = item(&app, "Decision 2: decision 2").clone();
    assert_eq!(carried.label.as_deref(), Some("C1"));
    assert_eq!(carried.state, "re-review");
    assert!(carried.carried_from.is_some());
    assert_eq!(carried.reply.as_deref(), Some("split it"));

    // The round-two item is the one the thread shows, with round one's turns
    // (the change request and the reply) ahead of what is said in round two.
    select(&mut app, "Decision 2: decision 2");
    let db = app.db.as_ref().unwrap();
    db.append_design_review_turn(&DesignReviewTurn {
        id: "t-note".into(),
        item_id: carried.id.clone(),
        round_id: Some(carried.round_id.clone()),
        feature_id: "feat-1".into(),
        project_id: "proj-1".into(),
        seq: 0,
        role: "reviewer".into(),
        level: None,
        body: "looks right".into(),
        status: "done".into(),
        usage_id: None,
        created_at: crate::db::learning::now_timestamp(),
    })
    .unwrap();
    app.design_review_load_selected();
    let room = room(&app);
    let roles: Vec<&str> = room.turns.iter().map(|t| t.role.as_str()).collect();
    assert_eq!(roles, ["reviewer", "developer", "reviewer"]);
    assert_eq!(room.turn_rounds[&room.turns[0].item_id], 1);
    assert_eq!(room.turn_rounds[&room.turns[2].item_id], 2);
    assert!(room.turns[1].body.contains("split it"));
}

#[test]
fn a_changed_diff_starts_round_two_without_a_reply() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = round_one_sent_back(&dir);
    open_with(&mut app, Some("fp2"), None);
    assert_eq!(room(&app).round, 2);
    assert_eq!(round_count(&db_file), 2);
    let (base, fingerprint): (Option<String>, Option<String>) = sql(
        &db_file,
        "SELECT base_commit, diff_fingerprint FROM design_review_rounds WHERE round = 2",
        |r| Ok((r.get(0)?, r.get(1)?)),
    );
    assert_eq!((base, fingerprint.as_deref()), (None, Some("fp2")));
    assert_eq!(
        item(&app, "Decision 2: decision 2").state,
        "change-requested"
    );
}

#[test]
fn an_approved_round_reopens_read_only_even_when_the_diff_changed() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = setup(&dir);
    open(&mut app);
    for index in 0..room(&app).items.len() {
        let title = room(&app).items[index].title.clone();
        act(&mut app, &title, 'a', None);
    }
    press(&mut app, KeyCode::Char('f'));
    press(&mut app, KeyCode::Enter);
    assert_eq!(room(&app).verdict.as_deref(), Some("approved"));
    press(&mut app, KeyCode::Esc);

    open_with(&mut app, Some("other"), Some(&["src/1.rs"]));
    assert_eq!(room(&app).round, 1);
    assert!(room(&app).read_only());
    assert_eq!(round_count(&db_file), 1);
}

// ── Carrying items ───────────────────────────────────────────

#[test]
fn accepted_items_reopen_only_when_their_files_changed() {
    let dir = TempDir::new().unwrap();
    let (_db, mut app) = round_one_sent_back(&dir);
    open_with(&mut app, Some("fp2"), Some(&["src/1.rs"]));

    let d1 = item(&app, "Decision 1: decision 1");
    assert_eq!(
        (d1.state.as_str(), d1.carried_as.as_deref()),
        ("pending", Some("reopened"))
    );
    let d3 = item(&app, "Decision 3: decision 3");
    assert_eq!(
        (d3.state.as_str(), d3.carried_as.as_deref()),
        ("accepted", Some("accepted"))
    );
    assert!(room(&app).is_hidden(item(&app, "Decision 3: decision 3")));
    assert!(room(&app).is_hidden(item(&app, "Brief")));
    assert!(!room(&app).is_hidden(item(&app, "Decision 1: decision 1")));
    assert_eq!(room(&app).earlier_accepted_count(), 2);
}

#[test]
fn unknown_changes_keep_accepted_items_accepted() {
    let dir = TempDir::new().unwrap();
    let (_db, mut app) = round_one_sent_back(&dir);
    open_with(&mut app, Some("fp2"), None);
    assert_eq!(item(&app, "Decision 1: decision 1").state, "accepted");
    assert_eq!(room(&app).earlier_accepted_count(), 3);
}

#[test]
fn an_unreachable_previous_head_leaves_the_changes_unknown() {
    let dir = super::design_review_packet::repo();
    let snapshot = load_room_snapshot_for_test(dir.path(), Some(&"0".repeat(40)));
    assert_eq!(snapshot.changed_since, None);
    let snapshot = load_room_snapshot_for_test(dir.path(), None);
    assert_eq!(snapshot.changed_since, None);
}

#[test]
fn the_previous_head_lists_committed_and_uncommitted_changes() {
    let dir = super::design_review_packet::repo();
    let p = dir.path();
    let head = load_room_snapshot_for_test(p, None).head_commit.unwrap();
    std::fs::write(p.join("src/lib.rs"), "pub fn b() {}\n").unwrap();
    super::design_review_packet::git(p, &["commit", "-q", "-am", "edit lib"]);
    std::fs::write(p.join("src/store/mod.rs"), "pub fn put2() {}\n").unwrap();

    let mut changed = load_room_snapshot_for_test(p, Some(&head))
        .changed_since
        .unwrap();
    changed.sort();
    assert_eq!(changed, ["src/lib.rs", "src/store/mod.rs"]);
}

#[test]
fn renames_list_both_paths_and_untracked_files_count() {
    let dir = super::design_review_packet::repo();
    let p = dir.path();
    let head = load_room_snapshot_for_test(p, None).head_commit.unwrap();
    super::design_review_packet::git(p, &["mv", "src/lib.rs", "src/core.rs"]);
    super::design_review_packet::git(p, &["commit", "-q", "-m", "rename lib"]);
    std::fs::create_dir_all(p.join("src/fresh")).unwrap();
    std::fs::write(p.join("src/fresh/new.rs"), "pub fn n() {}\n").unwrap();

    let mut changed = load_room_snapshot_for_test(p, Some(&head))
        .changed_since
        .unwrap();
    changed.sort();
    assert_eq!(changed, ["src/core.rs", "src/fresh/new.rs", "src/lib.rs"]);
}

#[test]
fn finishing_records_the_diff_the_reviewer_saw() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = setup(&dir);
    open(&mut app);
    // The developer keeps working while round 1 is under review; the
    // reviewer reopens the room on the newer diff and sends it back.
    app.close_design_review();
    open_with(&mut app, Some("fp2"), None);
    assert_eq!(room(&app).round, 1);
    act(&mut app, "Decision 2: decision 2", 'c', Some("split it"));
    send_brief(&mut app);
    let fingerprint: Option<String> = sql(
        &db_file,
        "SELECT diff_fingerprint FROM design_review_rounds WHERE round = 1",
        |r| r.get(0),
    );
    assert_eq!(fingerprint.as_deref(), Some("fp2"));

    // Nothing changed since that open: round 1 reopens.
    open_with(&mut app, Some("fp2"), None);
    assert_eq!(room(&app).round, 1);
    assert_eq!(round_count(&db_file), 1);
}

#[test]
fn a_decision_recorded_after_round_one_is_new_in_round_two() {
    let dir = TempDir::new().unwrap();
    let (_db, mut app) = round_one_sent_back(&dir);
    append_outbox(&dir, &decision("u4", 4));
    append_outbox(&dir, &reply("r1", "C1", ReplyKind::Done, "split it"));
    open_with(&mut app, Some("fp1"), Some(&["src/1.rs"]));

    let new = item(&app, "Decision 4: decision 4");
    assert_eq!(new.carried_from, None);
    assert_eq!(new.state, "pending");
    let room = room(&app);
    let delta = room.delta.unwrap();
    assert_eq!((delta.new, delta.reopened, delta.replied), (1, 1, 1));
    assert_eq!(
        delta.header(room.round),
        "(since round 1: 1 new, 1 reopened, 1 replied)"
    );
}

#[test]
fn a_reply_to_round_twos_brief_lands_on_the_round_two_item() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = round_one_sent_back(&dir);
    append_outbox(&dir, &reply("r1", "C1", ReplyKind::Pushback, "no"));
    open(&mut app);
    assert_eq!(room(&app).round, 2);
    act(&mut app, "Decision 2: decision 2", 'c', Some("still no"));
    send_brief(&mut app);

    // Round two's brief reuses C1; the answer goes to the round-two item.
    append_outbox(&dir, &reply("r2", "C1", ReplyKind::Done, "now yes"));
    open(&mut app);
    assert_eq!(room(&app).round, 3);
    let in_round_three: i64 = sql(
        &db_file,
        "SELECT COUNT(*) FROM design_review_items i JOIN design_review_rounds r
         ON r.id = i.round_id WHERE i.label = 'C1' AND r.round = 3",
        |r| r.get(0),
    );
    assert_eq!(in_round_three, 1);

    let replied_on: (i64, String) = sql(
        &db_file,
        "SELECT r.round, i.state FROM design_review_turns t
         JOIN design_review_items i ON i.id = t.item_id
         JOIN design_review_rounds r ON r.id = i.round_id
         WHERE t.id = 'r2'",
        |r| Ok((r.get(0)?, r.get(1)?)),
    );
    assert_eq!(replied_on.0, 2, "ingested before round three existed");
    assert_eq!(item(&app, "Decision 2: decision 2").state, "re-review");
}

#[test]
fn a_reply_that_arrives_once_round_two_is_open_goes_to_round_two() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = round_one_sent_back(&dir);
    open_with(&mut app, Some("fp2"), None);
    assert_eq!(room(&app).round, 2);
    let round_two_item = item(&app, "Decision 2: decision 2").id.clone();

    append_outbox(&dir, &reply("r1", "C1", ReplyKind::Done, "split"));
    app.ingest_design_review_outbox(0, 0);

    let round_of_turn: i64 = sql(
        &db_file,
        "SELECT r.round FROM design_review_turns t
         JOIN design_review_items i ON i.id = t.item_id
         JOIN design_review_rounds r ON r.id = i.round_id WHERE t.id = 'r1'",
        |r| r.get(0),
    );
    assert_eq!(round_of_turn, 2);
    let state: String = sql(
        &db_file,
        &format!("SELECT state FROM design_review_items WHERE id = '{round_two_item}'"),
        |r| r.get(0),
    );
    assert_eq!(state, "re-review");
}

// ── Threads ──────────────────────────────────────────────────

#[test]
fn a_pending_ask_on_an_ancestor_does_not_block_the_carried_item() {
    let dir = TempDir::new().unwrap();
    let (_db, mut app) = round_one_sent_back(&dir);
    let ancestor = item_id_in_round(&app, "Decision 2: decision 2", 1);
    let db = app.db.as_ref().unwrap();
    let turn_on =
        |item: &str, id: &str, role: &str, level: Option<&str>, status: &str| DesignReviewTurn {
            id: id.into(),
            item_id: item.into(),
            round_id: None,
            feature_id: "feat-1".into(),
            project_id: "proj-1".into(),
            seq: 0,
            role: role.into(),
            level: level.map(str::to_string),
            body: "Why?".into(),
            status: status.into(),
            usage_id: None,
            created_at: crate::db::learning::now_timestamp(),
        };
    let turn = |id: &str, role: &str, level: Option<&str>, status: &str| {
        turn_on(&ancestor, id, role, level, status)
    };
    db.append_design_review_turn(&turn("q", "reviewer", None, "done"))
        .unwrap();
    db.append_design_review_turn(&turn("l0", "record", Some("L0"), "done"))
        .unwrap();
    db.append_design_review_turn(&turn("l3", "developer", Some("L3"), "pending"))
        .unwrap();

    open_with(&mut app, Some("fp2"), None);
    select(&mut app, "Decision 2: decision 2");
    // The pending ask is in the chain but belongs to round one's item.
    assert!(room(&app).turns.iter().any(|t| t.id == "l3"));
    // Round one's question is not this item's: it needs its own.
    app.design_review_toggle_developer_mark();
    let last = app.toasts.last().map(|t| t.message.clone());
    assert!(
        last.as_deref()
            .is_some_and(|m| m.contains("Ask a question first")),
        "{last:?}"
    );
    assert!(room(&app).developer_batch.is_empty());

    let carried = item_id_in_round(&app, "Decision 2: decision 2", 2);
    let db = app.db.as_ref().unwrap();
    db.append_design_review_turn(&turn_on(&carried, "q2", "reviewer", None, "done"))
        .unwrap();
    db.append_design_review_turn(&turn_on(&carried, "a2", "record", Some("L0"), "done"))
        .unwrap();
    select(&mut app, "Decision 2: decision 2");
    app.design_review_toggle_developer_mark();
    let last = app
        .toasts
        .last()
        .map(|t| t.message.clone())
        .unwrap_or_default();
    assert!(
        !last.contains("has not answered"),
        "ancestor turn blocked the item: {last}"
    );
    assert_eq!(room(&app).developer_batch.len(), 1);
}

fn item_id_in_round(app: &App, title: &str, round: i64) -> String {
    let db = app.db.as_ref().unwrap();
    let rounds = db.design_review_rounds("feat-1").unwrap();
    let round = rounds.iter().find(|r| r.round == round).unwrap();
    db.design_review_items(&round.id)
        .unwrap()
        .into_iter()
        .find(|i| i.title == title)
        .unwrap()
        .id
}

// ── The delta agenda ─────────────────────────────────────────

#[test]
fn navigation_skips_collapsed_items_and_z_shows_them() {
    let dir = TempDir::new().unwrap();
    let (_db, mut app) = round_one_sent_back(&dir);
    open_with(&mut app, Some("fp2"), Some(&["src/1.rs"]));

    let visible: Vec<String> = room(&app)
        .items
        .iter()
        .filter(|i| !room(&app).is_hidden(i))
        .map(|i| i.title.clone())
        .collect();
    assert!(!visible.contains(&"Decision 3: decision 3".to_string()));

    // Walk the whole agenda: every stop is a visible item.
    app.design_review_room_mut().unwrap().selected = 0;
    app.design_review_room_mut()
        .unwrap()
        .ensure_selected_visible();
    let mut stops = vec![room(&app).selected_item().unwrap().title.clone()];
    for _ in 0..room(&app).items.len() {
        press(&mut app, KeyCode::Char('j'));
        let title = room(&app).selected_item().unwrap().title.clone();
        if stops.last() != Some(&title) {
            stops.push(title);
        }
    }
    assert_eq!(stops, visible);
    for _ in 0..room(&app).items.len() {
        press(&mut app, KeyCode::Char('k'));
    }
    assert_eq!(room(&app).selected_item().unwrap().title, visible[0]);

    press(&mut app, KeyCode::Char('z'));
    assert!(room(&app).show_earlier_accepted);
    assert!(!room(&app).is_hidden(item(&app, "Decision 3: decision 3")));
    select(&mut app, "Decision 3: decision 3");
    // Collapsing again moves the selection off the item that disappears.
    press(&mut app, KeyCode::Char('z'));
    assert!(!room(&app).show_earlier_accepted);
    assert!(!room(&app).is_hidden(room(&app).selected_item().unwrap()));
}

#[test]
fn round_one_has_no_summary_row_and_ignores_z() {
    let dir = TempDir::new().unwrap();
    let (_db, mut app) = setup(&dir);
    open(&mut app);
    act(&mut app, "Decision 1: decision 1", 'a', None);
    press(&mut app, KeyCode::Char('z'));
    assert!(!room(&app).show_earlier_accepted);
    assert_eq!(room(&app).earlier_accepted_count(), 0);
    assert!(room(&app).items.iter().all(|i| !room(&app).is_hidden(i)));
}

// ── Persistence ──────────────────────────────────────────────

#[test]
fn project_deletion_removes_carried_items_and_their_rounds() {
    let dir = TempDir::new().unwrap();
    let (db_file, mut app) = round_one_sent_back(&dir);
    open_with(&mut app, Some("fp2"), None);
    app.db
        .as_ref()
        .unwrap()
        .delete_design_review_for_project("proj-1")
        .unwrap();
    let left: i64 = sql(
        &db_file,
        "SELECT (SELECT COUNT(*) FROM design_review_items)
              + (SELECT COUNT(*) FROM design_review_rounds)",
        |r| r.get(0),
    );
    assert_eq!(left, 0);
}
