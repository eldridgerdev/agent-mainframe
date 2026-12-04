use anyhow::{Result, bail};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

/// A stable fingerprint of a migration's own SQL, stored alongside its
/// `schema_version` row so a later run can tell whether the migration
/// recorded at that version's slot is the one this build expects there.
fn hash_migration_sql(sql: &str) -> String {
    format!("{:x}", Sha256::digest(sql.as_bytes()))
}

/// `amf.db` is a single database shared by every AMF checkout on the
/// machine, keyed only by position in `migrations`. A dev/pre-release build
/// (a WIP branch, a beta) can apply a migration under a version number that
/// a later release reassigns to a different migration — the version counter
/// alone can't tell the two apart, so without this check the mismatched
/// migration silently never runs and the app fails later with a confusing
/// "no such column" deep in an unrelated query. Comparing hashes (not
/// descriptions) avoids false positives from historical migrations whose
/// description text was reworded after the fact without changing their SQL.
fn check_for_migration_drift(conn: &Connection, migrations: &[(&str, &str)]) -> Result<()> {
    let mut stmt =
        conn.prepare("SELECT version, description, sql_hash FROM schema_version ORDER BY version")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    for row in rows {
        let (version, recorded_desc, recorded_hash) = row?;
        let Some(recorded_hash) = recorded_hash else {
            // Recorded before this check existed: no fingerprint to compare.
            continue;
        };
        let Some((expected_desc, expected_sql)) = migrations.get((version - 1) as usize) else {
            // This build doesn't even know about a migration this high — a
            // downgrade, not the drift this check is for.
            continue;
        };
        if recorded_hash != hash_migration_sql(expected_sql) {
            bail!(
                "Database schema drift detected at schema_version {version}: this database \
                 recorded \"{recorded_desc}\" there, but this build of AMF expects \"{expected_desc}\" \
                 in that slot. This usually means a pre-release or development build of AMF ran a \
                 different migration under the same version number before a release renumbered it. \
                 Refusing to start rather than run against a mismatched schema. Back up \
                 ~/.config/amf/amf.db and reconcile schema_version by hand, or ask for help."
            );
        }
    }
    Ok(())
}

pub(super) fn run(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_version (
            version     INTEGER PRIMARY KEY,
            applied_at  TEXT NOT NULL,
            description TEXT NOT NULL
        );",
    )?;

    // Bootstrap out-of-band, like the table above, so the column exists
    // before any migration row is ever inserted and this never has to
    // compete with the numbered migrations for a version slot.
    let has_sql_hash: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('schema_version') WHERE name = 'sql_hash'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false);
    if !has_sql_hash {
        conn.execute_batch("ALTER TABLE schema_version ADD COLUMN sql_hash TEXT;")?;
    }

    let version: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_version",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);

    let migrations: &[(&str, &str)] = &[
        (
            "Initial schema: projects, features, sessions, bookmarks",
            MIGRATION_001,
        ),
        ("Persist token usage cache across restarts", MIGRATION_002),
        (
            "Replace unbounded debug.log file with capped DB table",
            MIGRATION_003,
        ),
        (
            "Replace per-file session-status with DB table",
            MIGRATION_004,
        ),
        (
            "Add file_mtime_nanos to session_status for cache invalidation",
            MIGRATION_005,
        ),
        (
            "Add incremental parse state to token usage cache",
            MIGRATION_006,
        ),
        (
            "Add prompt_templates table for the prompt library",
            MIGRATION_007,
        ),
        (
            "Cache normalized PR reviews keyed by PR# + head SHA",
            MIGRATION_008,
        ),
        (
            "Persist local PR comment triage state (fixing/done/…)",
            MIGRATION_009,
        ),
        (
            "Re-key PR comment triage by PR# + comment id (survive head-SHA changes)",
            MIGRATION_010,
        ),
        (
            "Add todo_lists + todos tables for per-project TODO lists",
            MIGRATION_011,
        ),
        (
            "Cache AI PR-review findings keyed by PR# + head SHA (split from pr_review_cache)",
            MIGRATION_012,
        ),
        (
            "Persist agent-written PR comment reply drafts",
            MIGRATION_013,
        ),
        (
            "Track the pre-fix PR head for accurate reply commit references",
            MIGRATION_014,
        ),
        (
            "Link a companion PR-triage feature back to its PR and source feature",
            MIGRATION_015,
        ),
        (
            "Persist plan-interview drafts and accepted transcripts per feature",
            MIGRATION_016,
        ),
        (
            "Track editors AMF launched per feature so they can be reclaimed on stop",
            MIGRATION_017,
        ),
        (
            "Record the editor process's own start time to survive PID recycling",
            MIGRATION_018,
        ),
        (
            "Add learning_sessions + learning_qa tables for Learning Mode",
            MIGRATION_019,
        ),
        (
            "Record whether a learning Q&A's captured selection is a diff excerpt",
            MIGRATION_020,
        ),
        (
            "Record which learning Q&A a deep dive re-ran, apart from its thread parent",
            MIGRATION_021,
        ),
        (
            "Pin an agent reply draft to the session that generated it",
            MIGRATION_022,
        ),
        (
            "Link a TODO to the feature a plan-mode run created for it",
            MIGRATION_023,
        ),
        (
            "Mark a TODO as actively being worked, apart from its session link",
            MIGRATION_024,
        ),
        (
            "Scope TODO lists to a worktree, a project, or the machine",
            MIGRATION_025,
        ),
        (
            "Cache a branch's terminal (merged/closed) PR state, keyed by repo + branch",
            MIGRATION_026,
        ),
        (
            "Persist a manually selected plan path per feature",
            MIGRATION_027,
        ),
        (
            "Replace TODO completion flags with a three-state status and agent association",
            MIGRATION_028,
        ),
        (
            "Persist TODO-menu launch references on agent sessions",
            MIGRATION_029,
        ),
        (
            "Store per-choice-question custom answers alongside plan-interview answers",
            MIGRATION_030,
        ),
        (
            "Link a companion review feature back to the feature its final review ran from",
            MIGRATION_031,
        ),
        (
            "Add batch_id to PR-comment triage rows for combined-batch fix-cost attribution",
            MIGRATION_032,
        ),
        (
            "Add pr_investigations table for PR Triage's read-only Investigate action",
            MIGRATION_033,
        ),
        (
            "Add prompt_overrides table for editable feature/global headless prompts",
            MIGRATION_034,
        ),
        (
            "Add attached_docs column to plan_interviews for attached reference documents",
            MIGRATION_035,
        ),
        (
            "Persist Expert plan-review briefs and plan fingerprints",
            MIGRATION_036,
        ),
        (
            "Persist Expert plan-review lifecycle status and estimates",
            MIGRATION_037,
        ),
        (
            "Persist the explicit model used for an Expert plan review",
            MIGRATION_038,
        ),
        (
            "Link issue-fixer features to their canonical GitHub issue",
            MIGRATION_039,
        ),
        (
            "Add unsent_prompts table for prompts a failed launch couldn't deliver",
            MIGRATION_040,
        ),
        (
            "Add pr_review_drafts table for manual PR review drafts",
            MIGRATION_041,
        ),
        (
            "Add remote_devices table for Remote Control companion-app pairing",
            MIGRATION_042,
        ),
        (
            "Add Web Push subscriptions + VAPID key for Remote Control",
            MIGRATION_043,
        ),
        ("Project model research provenance", MIGRATION_044),
        (
            "Persist an individually stopped feature session",
            MIGRATION_045,
        ),
        (
            "Repair PR-comment triage tables that missed the PR# + comment re-key",
            MIGRATION_046,
        ),
        (
            "Retain screenshot ownership independently of live sessions",
            MIGRATION_047,
        ),
        (
            "Persist whether a project runs its sessions in a container",
            MIGRATION_048,
        ),
        (
            "Design Review: per-feature flag, decision log, review state and token ledger",
            MIGRATION_049,
        ),
        (
            "Design Review: fingerprint the outbox bytes before the ingest offset",
            MIGRATION_050,
        ),
        (
            "Design Review: developer windows for measured L3 and refinement spend",
            MIGRATION_051,
        ),
        (
            "Design Review: carry agenda items into later rounds",
            MIGRATION_052,
        ),
    ];

    check_for_migration_drift(conn, migrations)?;

    for (i, (desc, sql)) in migrations.iter().enumerate() {
        let target = (i + 1) as i64;
        if version < target {
            // Older migrations include foreign_keys PRAGMAs that cannot run
            // inside a transaction. New migrations commit schema + version
            // together; failure rolls back via Transaction::drop.
            let transaction = if target >= 36 {
                let transaction = rusqlite::Transaction::new_unchecked(
                    conn,
                    rusqlite::TransactionBehavior::Immediate,
                )?;
                let current: i64 = transaction.query_row(
                    "SELECT COALESCE(MAX(version),0) FROM schema_version",
                    [],
                    |row| row.get(0),
                )?;
                if current >= target {
                    // Another AMF instance may have completed this migration
                    // while we waited for the immediate write transaction.
                    transaction.commit()?;
                    continue;
                }
                Some(transaction)
            } else {
                None
            };
            conn.execute_batch(sql)?;
            conn.execute(
                "INSERT INTO schema_version (version, applied_at, description, sql_hash)
                 VALUES (?1, datetime('now'), ?2, ?3)",
                rusqlite::params![target, desc, hash_migration_sql(sql)],
            )?;
            if let Some(transaction) = transaction {
                transaction.commit()?;
            }
        }
    }

    Ok(())
}

const MIGRATION_002: &str = "
CREATE TABLE IF NOT EXISTS token_usage_cache (
    source_provider   TEXT NOT NULL,
    source_id         TEXT NOT NULL,
    signature         INTEGER,
    has_usage         INTEGER NOT NULL DEFAULT 0,
    input_tokens      INTEGER NOT NULL DEFAULT 0,
    output_tokens     INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens  INTEGER NOT NULL DEFAULT 0,
    total_tokens      INTEGER NOT NULL DEFAULT 0,
    updated_at        TEXT NOT NULL,
    PRIMARY KEY (source_provider, source_id)
);
CREATE INDEX IF NOT EXISTS idx_token_cache_updated
    ON token_usage_cache(updated_at);
";

const MIGRATION_003: &str = "
CREATE TABLE IF NOT EXISTS debug_log (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    ts      TEXT NOT NULL,
    level   TEXT NOT NULL,
    context TEXT NOT NULL,
    message TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_debug_log_ts ON debug_log(ts DESC);
CREATE TRIGGER IF NOT EXISTS debug_log_cap
AFTER INSERT ON debug_log
BEGIN
    DELETE FROM debug_log
    WHERE id <= (
        SELECT id FROM debug_log ORDER BY id DESC LIMIT 1 OFFSET 10000
    );
END;
";

const MIGRATION_004: &str = "
CREATE TABLE IF NOT EXISTS session_status (
    session_id  TEXT PRIMARY KEY,
    feature_id  TEXT NOT NULL REFERENCES features(id) ON DELETE CASCADE,
    status_text TEXT NOT NULL DEFAULT '',
    updated_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_status_feature
    ON session_status(feature_id);
";

const MIGRATION_005: &str = "
ALTER TABLE session_status ADD COLUMN file_mtime_nanos INTEGER;
";

const MIGRATION_006: &str = "
ALTER TABLE token_usage_cache ADD COLUMN parse_state TEXT;
";

const MIGRATION_007: &str = "
CREATE TABLE IF NOT EXISTS prompt_templates (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    description  TEXT,
    body         TEXT NOT NULL,
    tags         TEXT NOT NULL DEFAULT '[]',
    placeholders TEXT NOT NULL DEFAULT '[]',
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL,
    sort_order   INTEGER NOT NULL DEFAULT 0
);
";

const MIGRATION_008: &str = "
CREATE TABLE IF NOT EXISTS pr_review_cache (
    pr_number  INTEGER NOT NULL,
    head_sha   TEXT NOT NULL,
    json       TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    PRIMARY KEY (pr_number, head_sha)
);
CREATE INDEX IF NOT EXISTS idx_pr_review_cache_fetched
    ON pr_review_cache(fetched_at);
";

const MIGRATION_009: &str = "
CREATE TABLE IF NOT EXISTS pr_comment_triage (
    pr_number  INTEGER NOT NULL,
    comment_id INTEGER NOT NULL,
    head_sha   TEXT NOT NULL,
    state      TEXT NOT NULL,
    note       TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (pr_number, comment_id, head_sha)
);
CREATE INDEX IF NOT EXISTS idx_pr_comment_triage_updated
    ON pr_comment_triage(updated_at);
";

// Triage is local, per-comment state (done / skipped / fixing). The original
// schema keyed it by `PR# + comment id + head SHA`, which meant a push that
// moved the PR head silently dropped every mark on the next re-resolve. A
// comment's GitHub id is stable across commits, so re-key triage on
// `PR# + comment id` and keep `head_sha` only as an informational record of the
// last SHA a mark was set under. Collapse any per-SHA duplicates from the old
// schema, keeping the most recently updated row per comment (SQLite's
// bare-column-with-MAX() rule pulls the rest of that row's fields).
const MIGRATION_010: &str = "
CREATE TABLE pr_comment_triage_rekeyed (
    pr_number  INTEGER NOT NULL,
    comment_id INTEGER NOT NULL,
    head_sha   TEXT NOT NULL,
    state      TEXT NOT NULL,
    note       TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (pr_number, comment_id)
);
INSERT INTO pr_comment_triage_rekeyed
    (pr_number, comment_id, head_sha, state, note, updated_at)
SELECT pr_number, comment_id, head_sha, state, note, MAX(updated_at)
FROM pr_comment_triage
GROUP BY pr_number, comment_id;
DROP TABLE pr_comment_triage;
ALTER TABLE pr_comment_triage_rekeyed RENAME TO pr_comment_triage;
CREATE INDEX IF NOT EXISTS idx_pr_comment_triage_updated
    ON pr_comment_triage(updated_at);
";

// NOTE: `todo_lists.project_id` / `feature_id` are deliberately plain TEXT
// columns with NO foreign-key reference to projects/features. `store::save`
// does a full `DELETE FROM projects` replace on every save, which would
// cascade-wipe these rows if they were FK-bound. Cleanup on project/feature
// deletion is therefore handled explicitly (see `db/todos.rs`). The
// `todos.list_id -> todo_lists.id` cascade is safe because `todo_lists` is
// never touched by the store full-replace.
const MIGRATION_011: &str = "
CREATE TABLE IF NOT EXISTS todo_lists (
    id          TEXT PRIMARY KEY,
    project_id  TEXT NOT NULL UNIQUE,
    feature_id  TEXT NOT NULL,
    carry_over  TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS todos (
    id                 TEXT PRIMARY KEY,
    list_id            TEXT NOT NULL REFERENCES todo_lists(id) ON DELETE CASCADE,
    title              TEXT NOT NULL,
    body               TEXT,
    priority           TEXT NOT NULL DEFAULT 'med',
    done               INTEGER NOT NULL DEFAULT 0,
    sort_order         INTEGER NOT NULL DEFAULT 0,
    spawned_session_id TEXT,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_todos_list ON todos(list_id);
";

// AI-review findings used to ride inside `pr_review_cache` (as `ai_generated`/
// `ai_published` flags on ordinary `PrComment`s plus a `last_ai_review` field on
// `PrReview`). Split into its own table when AI review became its own workflow
// (see the plan doc's "does AI review belong in this pane" open question) —
// AI-review storage no longer needs to fit the comment-triage row shape at all.
const MIGRATION_012: &str = "
CREATE TABLE IF NOT EXISTS ai_review_cache (
    pr_number  INTEGER NOT NULL,
    head_sha   TEXT NOT NULL,
    json       TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (pr_number, head_sha)
);
CREATE INDEX IF NOT EXISTS idx_ai_review_cache_updated
    ON ai_review_cache(updated_at);
";

// A fix prompt carries a fresh request id for each comment. The agent sends its
// proposed reviewer-facing reply back through AMF's IPC command with that id;
// updating only the matching row prevents a late response from an older fix
// attempt from replacing the current draft.
const MIGRATION_013: &str = "
CREATE TABLE IF NOT EXISTS pr_comment_reply_drafts (
    pr_number  INTEGER NOT NULL,
    comment_id INTEGER NOT NULL,
    request_id TEXT NOT NULL,
    body       TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (pr_number, comment_id)
);
CREATE INDEX IF NOT EXISTS idx_pr_comment_reply_drafts_updated
    ON pr_comment_reply_drafts(updated_at);
";

const MIGRATION_014: &str = "
ALTER TABLE pr_comment_reply_drafts
    ADD COLUMN base_head_sha TEXT NOT NULL DEFAULT '';
";

/// A companion triage feature (PR Triage's `New feature…` fix target) can't be
/// tied back to its PR by branch — it deliberately sits on its own branch so
/// git can check it out alongside the source worktree. The link is stored as a
/// JSON blob rather than four columns: it's read and written whole, and only a
/// small minority of features ever have one.
const MIGRATION_015: &str = "
ALTER TABLE features ADD COLUMN triage_source TEXT;
";

/// A feature keeps at most one in-progress interview draft and one accepted
/// transcript, so the key is `(feature_id, stage)` rather than `feature_id`
/// alone: re-running the interview on a feature that already has an accepted
/// plan must be able to save progress without destroying the plan it is
/// revising.
///
/// `feature_id` is a plain TEXT column with NO foreign key, for the same reason
/// as `todo_lists` (see MIGRATION_011): `store::save` full-replaces `features`
/// on every save, which would cascade-wipe these rows. Cleanup on feature
/// deletion is handled explicitly in `db/plan_interviews.rs`.
///
/// `questions` and `answers` are JSON arrays rather than a child table. They
/// are only ever read and written whole, one interview at a time, and the
/// question shape (`PlanQuestion`, including config-authored select options and
/// the AI round each generated question came from) already has a serde
/// representation worth reusing.
const MIGRATION_016: &str = "
CREATE TABLE IF NOT EXISTS plan_interviews (
    feature_id          TEXT NOT NULL,
    stage               TEXT NOT NULL,
    feature_name        TEXT NOT NULL,
    brief               TEXT NOT NULL,
    questions           TEXT NOT NULL,
    answers             TEXT NOT NULL,
    plan                TEXT,
    ai_rounds_completed INTEGER NOT NULL DEFAULT 0,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (feature_id, stage)
);

CREATE INDEX IF NOT EXISTS idx_plan_interviews_updated
    ON plan_interviews(updated_at);
";

const MIGRATION_001: &str = "
CREATE TABLE IF NOT EXISTS store_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS projects (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    repo            TEXT NOT NULL,
    collapsed       INTEGER NOT NULL DEFAULT 0,
    preferred_agent TEXT NOT NULL DEFAULT 'claude',
    is_git          INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    sort_order      INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS features (
    id                 TEXT PRIMARY KEY,
    project_id         TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name               TEXT NOT NULL,
    branch             TEXT NOT NULL,
    workdir            TEXT NOT NULL,
    is_worktree        INTEGER NOT NULL DEFAULT 0,
    tmux_session       TEXT NOT NULL DEFAULT '',
    mode               TEXT NOT NULL DEFAULT 'vibeless',
    review             INTEGER NOT NULL DEFAULT 0,
    plan_mode          INTEGER NOT NULL DEFAULT 0,
    agent              TEXT NOT NULL DEFAULT 'claude',
    enable_chrome      INTEGER NOT NULL DEFAULT 0,
    status             TEXT NOT NULL DEFAULT 'stopped',
    summary            TEXT,
    summary_updated_at TEXT,
    nickname           TEXT,
    collapsed          INTEGER NOT NULL DEFAULT 1,
    created_at         TEXT NOT NULL,
    last_accessed      TEXT NOT NULL,
    ready              INTEGER NOT NULL DEFAULT 0,
    sort_order         INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_features_project
    ON features(project_id);

CREATE TABLE IF NOT EXISTS feature_sessions (
    id                       TEXT PRIMARY KEY,
    feature_id               TEXT NOT NULL REFERENCES features(id) ON DELETE CASCADE,
    kind                     TEXT NOT NULL,
    label                    TEXT NOT NULL DEFAULT '',
    tmux_window              TEXT NOT NULL DEFAULT '',
    claude_session_id        TEXT,
    token_usage_source       TEXT,
    token_usage_source_match TEXT,
    created_at               TEXT NOT NULL,
    command                  TEXT,
    on_stop                  TEXT,
    pre_check                TEXT,
    sort_order               INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_sessions_feature
    ON feature_sessions(feature_id);
CREATE INDEX IF NOT EXISTS idx_sessions_claude_id
    ON feature_sessions(claude_session_id)
    WHERE claude_session_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS session_bookmarks (
    project_id TEXT NOT NULL,
    feature_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    PRIMARY KEY (project_id, feature_id, session_id)
);
";

/// Editors AMF launched for a feature, so stopping the feature can reclaim
/// them (and the language servers they run) instead of leaving multi-GiB
/// processes behind.
///
/// `feature_id` is a plain TEXT column with NO foreign key, for the same reason
/// as `todo_lists` (see MIGRATION_011): `store::save` full-replaces `features`
/// on every save, which would cascade-wipe these rows. Cleanup on feature
/// deletion is explicit, in `db/editors.rs`.
///
/// `dedicated` records whether AMF opened a window it owns (VS Code launched
/// with `--new-window`) or merely handed a path to an instance that was already
/// running. Only a dedicated launch may ever be killed.
///
/// `command` is the argv AMF spawned, kept as the identity check at kill time:
/// PIDs are recycled, and a bare liveness check would eventually signal an
/// unrelated process. `started_at` is AMF's own launch timestamp, used to
/// report age and to break ties in the report.
const MIGRATION_017: &str = "
CREATE TABLE IF NOT EXISTS launched_editors (
    id            TEXT PRIMARY KEY,
    feature_id    TEXT NOT NULL,
    session_id    TEXT,
    kind          TEXT NOT NULL,
    pid           INTEGER NOT NULL,
    worktree_path TEXT NOT NULL,
    dedicated     INTEGER NOT NULL DEFAULT 0,
    command       TEXT NOT NULL DEFAULT '',
    started_at    TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_launched_editors_feature
    ON launched_editors(feature_id);
";

/// The argv identity check of `MIGRATION_017` is not enough on its own: argv is
/// reproducible, so a recycled PID belonging to a *user-opened* window on the
/// same worktree passes it. `proc_started_at` records when the attributed
/// process itself started (`ps -o lstart=`), which the next holder of that PID
/// cannot match. Empty for rows written before this migration and for launches
/// whose owner was never resolved — both fall back to the argv check alone.
const MIGRATION_018: &str = "
ALTER TABLE launched_editors ADD COLUMN proc_started_at TEXT NOT NULL DEFAULT '';
";

// Learning Mode's Q&A history (see `docs/backlog/learning-mode-plan.md`).
// Shaped after MIGRATION_011's todo tables: `project_id` / `feature_id` are
// plain TEXT with no FK to projects/features (those live in the store tables
// and are rewritten wholesale on save), so cleanup on project deletion is
// explicit — see `learning::delete_sessions_for_project`.
//
// `project_id` is deliberately *not* UNIQUE: whether a project has one
// learning session or many is still open (the plan's "learning-session
// lifecycle" question), and v1's one-per-project behaviour is enforced in
// `load_or_create_session` rather than baked into the schema.
//
// `parent_qa_id` self-references so a follow-up thread dies with the question
// it hangs off, matching the session→Q&A cascade.
const MIGRATION_019: &str = "
CREATE TABLE IF NOT EXISTS learning_sessions (
    id              TEXT PRIMARY KEY,
    project_id      TEXT NOT NULL,
    feature_id      TEXT NOT NULL,
    title           TEXT NOT NULL DEFAULT '',
    harness         TEXT NOT NULL DEFAULT 'claude',
    level           TEXT NOT NULL DEFAULT 'newcomer',
    onboarding_seen INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_learning_sessions_project
    ON learning_sessions(project_id);

CREATE TABLE IF NOT EXISTS learning_qa (
    id                  TEXT PRIMARY KEY,
    learning_session_id TEXT NOT NULL
                        REFERENCES learning_sessions(id) ON DELETE CASCADE,
    parent_qa_id        TEXT REFERENCES learning_qa(id) ON DELETE CASCADE,
    file_path           TEXT,
    anchor_kind         TEXT NOT NULL DEFAULT 'file',
    line_start          INTEGER,
    line_end            INTEGER,
    selection_text      TEXT NOT NULL DEFAULT '',
    question            TEXT NOT NULL,
    intent              TEXT NOT NULL DEFAULT 'explain',
    level               TEXT NOT NULL DEFAULT 'newcomer',
    answer              TEXT,
    harness             TEXT NOT NULL DEFAULT 'claude',
    run_mode            TEXT NOT NULL DEFAULT 'no_tools',
    status              TEXT NOT NULL DEFAULT 'pending',
    error               TEXT,
    todo_id             TEXT,
    spawned_session_id  TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_learning_qa_session
    ON learning_qa(learning_session_id);
CREATE INDEX IF NOT EXISTS idx_learning_qa_parent
    ON learning_qa(parent_qa_id);
";

// Whether a row's captured `selection_text` is a unified-diff excerpt rather
// than plain source.
//
// It cannot be re-derived from the row: a line anchor looks identical whether
// it came from the repo tree or from a diff, and the browse scope that would
// have told them apart isn't stored. Without it a follow-up asked after the
// user browsed elsewhere would present its parent's diff excerpt as ordinary
// numbered source (or the reverse), which is exactly the confusion the `+`/`-`
// markers exist to prevent. Existing rows default to 0: plain source is the
// safer wrong answer, since a marker-free block read as a diff would be.
const MIGRATION_020: &str = "
ALTER TABLE learning_qa
    ADD COLUMN selection_is_diff INTEGER NOT NULL DEFAULT 0;
";

// Which row a deep dive re-ran, kept apart from `parent_qa_id`.
//
// A deep dive is stored under the answer it checks so the pair renders
// together, but it does not *continue* that answer — it replaces it. Ancestor
// traversal has to tell the two apart or a follow-up on a deep dive carries the
// shallow answer (the one that may have invented files) back into the prompt.
// `run_mode` cannot stand in for it: `effective_for` records every Codex row as
// a deep dive, follow-ups included.
//
// No FK: the row it names is always this row's `parent_qa_id` too, so the
// existing self-referencing cascade already takes the pair away together.
// Existing rows default to NULL — "an ordinary follow-up" is the safe reading,
// since it only ever adds context rather than dropping it.
const MIGRATION_021: &str = "
ALTER TABLE learning_qa
    ADD COLUMN deep_dive_of_qa_id TEXT;
";

// Which agent session produced a reply draft, recorded when the fix is injected
// rather than re-derived when the reply dialog opens.
//
// The disclosure posted with an unedited AI draft names a harness, a model and a
// usage estimate. Reading those off the pane's *current* fix target attributes
// the draft to whatever session happens to be selected now: re-opening PR Triage
// resets the target to the default, and removing the session leaves nothing to
// read at all, so a draft written by one agent could be posted under another's
// name — or lose its disclosure entirely.
//
// One JSON column rather than four: it is written and read whole, only rows with
// an agent draft ever have one, and the usage baseline inside it is a struct the
// token tracker owns. NULL is the honest reading for a draft begun before this
// column existed (or with no resolvable session): the metadata is then reported
// as unavailable instead of guessed.
const MIGRATION_022: &str = "
ALTER TABLE pr_comment_reply_drafts
    ADD COLUMN provenance TEXT;
";

/// A TODO can point at a feature that plan mode created for it, separately from
/// `spawned_session_id`, which points at a session inside the TODO's *host*
/// feature. The two are different destinations and a TODO can accumulate both,
/// so this is a new column rather than a reuse of that one.
///
/// Plain TEXT with no FK, like every other id in the todo tables: `store::save`
/// full-replaces `features`, which would cascade-wipe these rows. A feature
/// deleted out from under a TODO is repaired explicitly in `app/feature_ops.rs`.
const MIGRATION_023: &str = "
ALTER TABLE todos
    ADD COLUMN linked_feature_id TEXT;
";

/// A TODO that is actively being worked, recorded rather than derived.
///
/// `spawned_session_id` cannot stand in for it: a session link survives the
/// work being abandoned, is absent for a TODO the user started by hand, and
/// points at a session that may be reused for something else. "Implement next"
/// needs to skip what is already underway *and* be told when it is no longer
/// underway, so the state has to be writable on its own.
///
/// Existing rows default to 0. "Not started" is the safe reading: the worst it
/// costs is offering a TODO whose work is already in flight, which the
/// already-linked prompt then catches, whereas defaulting to 1 would hide every
/// pre-existing TODO from the scan with no way to discover why.
const MIGRATION_024: &str = "
ALTER TABLE todos
    ADD COLUMN in_progress INTEGER NOT NULL DEFAULT 0;
";

/// Give a TODO list a **scope**: the worktree it belongs to, the project it
/// belongs to, or nothing at all (the machine-wide global list).
///
/// This is a table rebuild rather than a set of `ALTER TABLE`s because two of
/// the three changes cannot be expressed any other way in SQLite: dropping the
/// `project_id UNIQUE` constraint (a project now owns one project-scoped list
/// *and* one list per worktree) and relaxing `project_id` / `feature_id` to
/// nullable (the global list has neither).
///
/// The rebuild runs with `foreign_keys` off, and that is load-bearing in both
/// directions. `DROP TABLE todo_lists` with foreign keys on would fire
/// `todos`' `ON DELETE CASCADE` and take every TODO in the database with it;
/// and `ALTER TABLE ... RENAME TO` with them on would rewrite `todos`' own
/// `REFERENCES todo_lists(id)` clause to point at the temporary name. With
/// them off, neither happens and `todos` ends up referencing the rebuilt table
/// under its original name.
///
/// Every existing row is backfilled to `scope = 'project'` with its
/// `carry_over` scratchpad, host feature, and id all preserved — an upgrade
/// leaves the lists people already have exactly where they were, and the new
/// worktree lists start empty.
///
/// The three partial unique indexes are what the old single UNIQUE used to be:
/// one project-scoped list per project, one worktree list per
/// (project, workdir), and exactly one global list on the machine.
const MIGRATION_025: &str = "
PRAGMA foreign_keys=OFF;

CREATE TABLE todo_lists_new (
    id          TEXT PRIMARY KEY,
    project_id  TEXT,
    feature_id  TEXT,
    scope       TEXT NOT NULL DEFAULT 'project',
    workdir     TEXT,
    carry_over  TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

INSERT INTO todo_lists_new
    (id, project_id, feature_id, scope, workdir, carry_over, created_at, updated_at)
SELECT id, project_id, feature_id, 'project', NULL, carry_over, created_at, updated_at
FROM todo_lists;

DROP TABLE todo_lists;
ALTER TABLE todo_lists_new RENAME TO todo_lists;

CREATE UNIQUE INDEX idx_todo_lists_project
    ON todo_lists(project_id) WHERE scope = 'project';
CREATE UNIQUE INDEX idx_todo_lists_worktree
    ON todo_lists(project_id, workdir) WHERE scope = 'worktree';
CREATE UNIQUE INDEX idx_todo_lists_global
    ON todo_lists(scope) WHERE scope = 'global';

PRAGMA foreign_keys=ON;
";

/// A branch's terminal PR state never goes stale — merged and closed never
/// revert — so it is keyed by `(repo, branch)` rather than by feature id:
/// that identity outlives any one feature/worktree pointing at the branch,
/// and a row is looked up again if a deleted feature's branch is ever reused.
/// No foreign key to `todo_lists`/features on purpose, for the same reason.
const MIGRATION_026: &str = "
CREATE TABLE IF NOT EXISTS pr_terminal_state (
    repo       TEXT NOT NULL,
    branch     TEXT NOT NULL,
    pr_number  INTEGER NOT NULL,
    state      TEXT NOT NULL,
    at         TEXT NOT NULL,
    PRIMARY KEY (repo, branch)
);
";

const MIGRATION_027: &str = "
ALTER TABLE features ADD COLUMN selected_plan_path TEXT;
";

/// Replace the two independent lifecycle flags with one exhaustive status and
/// give the TODO-specific agent link an explicit, harness-neutral name.
///
/// Existing completed work stays completed and keeps its session association.
/// Every incomplete row becomes not started with no association, including a
/// row that happened to have the old `in_progress` bit or a historical spawned
/// session. This is the settled migration rule: AMF must not infer that old
/// links still represent active TODO-specific launches.
const MIGRATION_028: &str = "
ALTER TABLE todos
    ADD COLUMN status TEXT NOT NULL DEFAULT 'not_started'
        CHECK (status IN ('not_started', 'in_progress', 'completed'));
ALTER TABLE todos
    ADD COLUMN agent_session_id TEXT;

UPDATE todos
SET status = CASE WHEN done != 0 THEN 'completed' ELSE 'not_started' END,
    agent_session_id = CASE WHEN done != 0 THEN spawned_session_id ELSE NULL END;
";

/// A TODO reference belongs to an AMF agent session, rather than to the TODO's
/// lifecycle/work-state link.  Existing sessions predate this explicit launch
/// provenance and therefore remain unreferenced.
///
/// No index on `todo_id`: sessions are always loaded by `feature_id` and the
/// reverse lookup (clearing references for a deleted TODO) walks the in-memory
/// store, so an index would be dead weight.
const MIGRATION_029: &str = "
ALTER TABLE feature_sessions ADD COLUMN todo_id TEXT;
ALTER TABLE feature_sessions
    ADD COLUMN todo_launched_from_menu INTEGER NOT NULL DEFAULT 0;
";

/// A JSON array, positionally paired with `answers`, holding the free-text
/// custom answer a user attached to each choice question (`null` for a question
/// with none, and for every free-text question). Kept apart from `answers` —
/// which stays the single serialized string every downstream consumer reads —
/// so a resumed or re-run interview can restore the radio selection and the
/// elaboration together instead of a flat string. Existing rows backfill to an
/// empty array, which `load` squares up to the question count.
const MIGRATION_030: &str = "
ALTER TABLE plan_interviews ADD COLUMN custom_answers TEXT NOT NULL DEFAULT '[]';
";

/// The final review's "New feature…" destination creates a companion feature on
/// its own branch, seeded from the reviewed feature's branch head. Like
/// `triage_source` (MIGRATION_015) the link back to the source feature is a
/// whole-read/whole-write JSON blob on a small minority of features, so it's
/// one nullable column rather than three.
const MIGRATION_031: &str = "
ALTER TABLE features ADD COLUMN review_source TEXT;
";

/// When several PR-triage comments are fixed together in one agent batch, each
/// resolved comment records the shared batch id so the fix cost can be
/// attributed to the whole batch, sibling comments can be highlighted, and the
/// posted GitHub replies can note the combined batch.
///
/// `batch_fix_cost` is the preformatted USD figure the batch's single agent run
/// cost, written once when the first sibling is resolved (the reply-draft that
/// the live delta is derived from is deleted on post, so the figure has to be
/// captured durably). Every sibling in the batch reads the same string.
///
/// Both columns are nullable with no backfill: pre-existing triage rows stay
/// `NULL` (not part of any batch), matching the "new batches only" decision. A
/// plain `ALTER TABLE ADD COLUMN` suffices — `pr_comment_triage` has no
/// constraint that needs dropping, so no table rebuild (cf.
/// MIGRATION_014/015/023/029/030).
const MIGRATION_032: &str = "
ALTER TABLE pr_comment_triage ADD COLUMN batch_id TEXT;
ALTER TABLE pr_comment_triage ADD COLUMN batch_fix_cost TEXT;
";

/// PR Triage's Investigate action: a strictly read-only headless investigation
/// of one review comment whose answer persists and reopens with the triage
/// overlay (like Learning Mode Q&A). One row per `(project_id, PR#, comment id)`
/// — Investigate is single-item and never batched, so no shared id is needed.
///
/// Like todo lists and Learning Mode history this data lives *outside* the
/// `ProjectStore` JSON blob, so `project_id` is plain TEXT with no FK to
/// `projects` and cleanup on project deletion is explicit
/// (`delete_pr_investigations_for_project`). The App layer keeps the rows in
/// memory as the source of truth, so the feature works with no DB at all; these
/// rows just make it survive a restart.
///
/// `head_sha` records the PR head the investigation ran against (staleness
/// signal, exactly as `pr_comment_triage` uses it — not part of the identity,
/// so a push doesn't orphan the finding). `answer` is NULL until the run
/// returns; `follow_ups` is a JSON array of `{question, answer, harness,
/// created_at}` turns (Learning Mode `F` re-runs with the prior turn as
/// context). `status` is one of `running` / `complete` / `failed` /
/// `dismissed`; a row is written `running` *before* the blocking call so a
/// crash mid-run is visible on reopen rather than a silent gap.
const MIGRATION_033: &str = "
CREATE TABLE IF NOT EXISTS pr_investigations (
    project_id       TEXT NOT NULL,
    pr_number        INTEGER NOT NULL,
    comment_id       INTEGER NOT NULL,
    head_sha         TEXT NOT NULL DEFAULT '',
    harness          TEXT NOT NULL DEFAULT 'claude',
    context_snapshot TEXT NOT NULL DEFAULT '',
    answer           TEXT,
    follow_ups       TEXT NOT NULL DEFAULT '[]',
    status           TEXT NOT NULL DEFAULT 'running',
    error            TEXT,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    PRIMARY KEY (project_id, pr_number, comment_id)
);

CREATE INDEX IF NOT EXISTS idx_pr_investigations_pr
    ON pr_investigations(project_id, pr_number);
";

/// Feature- and global-scope overrides of AMF's built-in headless prompt
/// templates (see `src/db/prompt_overrides.rs` and `src/prompts/`). Project
/// scope is an `amf.json` `prompt_overrides` map, not a row here.
///
/// One row per `(prompt_id, scope, scope_key, harness)`: `scope` is
/// `feature` or `global`, `scope_key` is the feature's workdir path (`NULL`
/// for global), and `harness` is `NULL` for a template shared across
/// harnesses or the harness's lowercase name for a per-harness override. The
/// uniqueness index folds the two nullable columns through `COALESCE(...,'')`
/// so "no key" and "shared" each collapse to a single row rather than SQLite
/// treating every `NULL` as distinct.
///
/// No foreign key to `features`: the workdir key outlives any feature row
/// (cf. `todos`, `pr_terminal_state`), and cleanup is explicit.
const MIGRATION_034: &str = "
CREATE TABLE IF NOT EXISTS prompt_overrides (
    prompt_id   TEXT NOT NULL,
    scope       TEXT NOT NULL,
    scope_key   TEXT,
    harness     TEXT,
    template    TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_prompt_overrides_identity
    ON prompt_overrides(prompt_id, scope, COALESCE(scope_key, ''), COALESCE(harness, ''));
";

/// A JSON array of absolute paths: the reference documents a feature owner
/// attached to a plan interview so its round / synthesis / critique passes run
/// read-only and can read them. Not per-question, so it is a single scalar
/// column rather than something squared up against the answer count. Existing
/// rows backfill to `'[]'` (no attachments), matching the in-memory default.
const MIGRATION_035: &str = "
ALTER TABLE plan_interviews ADD COLUMN attached_docs TEXT NOT NULL DEFAULT '[]';
";

const MIGRATION_036: &str = "
ALTER TABLE plan_interviews ADD COLUMN expert_brief TEXT;
ALTER TABLE plan_interviews ADD COLUMN preflight_fingerprint TEXT;
";

const MIGRATION_037: &str = "
ALTER TABLE plan_interviews ADD COLUMN preflight_status TEXT;
ALTER TABLE plan_interviews ADD COLUMN preflight_token_estimate INTEGER NOT NULL DEFAULT 0;
";

const MIGRATION_038: &str = "
ALTER TABLE plan_interviews ADD COLUMN preflight_model TEXT;
";

const MIGRATION_039: &str = "
ALTER TABLE features ADD COLUMN issue_source TEXT;
";

/// A prompt AMF computed to seed a session's composer, but couldn't deliver
/// because the launch that would have carried it failed (e.g. the agent limit
/// or a harness spawn error). Scoped by `workdir` rather than a feature id so
/// it survives feature recreation and is found by the same lookup the
/// `Latest Prompt` recall (`leader l`) already does for that checkout — a
/// stashed prompt shows up there once a session exists to view it, and is
/// also saved into the `prompt_templates` library immediately so it is never
/// only reachable through a feature that may never start.
const MIGRATION_040: &str = "
CREATE TABLE IF NOT EXISTS unsent_prompts (
    id         TEXT PRIMARY KEY,
    workdir    TEXT NOT NULL,
    label      TEXT NOT NULL,
    body       TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_unsent_prompts_workdir ON unsent_prompts(workdir);
";

/// Drafts of manual PR reviews ("Review a PR"), one per pull request. Kept
/// here rather than beside the checkout like a feature's final review
/// (`.claude/final-review-progress.json`), because a PR review must never
/// write into the checkout it runs git in.
///
/// - `repo_key` is the base repository as `host/owner/name`.
/// - `base_oid` / `head_oid` / `merge_base_oid` record the revision the draft
///   was last saved at. When the PR has since moved, reopening compares
///   against these.
/// - `progress` is the final review's own `ReviewProgress` JSON (verdicts,
///   line/file comments, general feedback, position), so both kinds of review
///   share one draft format.
/// - `file_fingerprints` maps each path to its diff fingerprint at `head_oid`,
///   for flagging the files a PR update changed.
const MIGRATION_041: &str = "
CREATE TABLE IF NOT EXISTS pr_review_drafts (
    repo_key          TEXT    NOT NULL,
    pr_number         INTEGER NOT NULL,
    base_oid          TEXT    NOT NULL,
    head_oid          TEXT    NOT NULL,
    merge_base_oid    TEXT    NOT NULL,
    status            TEXT    NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'posted')),
    progress          TEXT    NOT NULL,
    file_fingerprints TEXT    NOT NULL DEFAULT '{}',
    updated_at        TEXT    NOT NULL,
    PRIMARY KEY (repo_key, pr_number)
);
";

/// Paired-device registry for the Remote Control companion app (see
/// `docs/backlog/remote-control-companion-app-plan.md`, Epic 2). Only the
/// token's hash is stored — the plaintext per-device token lives on the
/// device itself, minted and hashed during the pairing exchange (Epic 4).
/// `token_hash` is UNIQUE so a lookup by presented token can never
/// ambiguously match more than one device. No foreign key elsewhere: a
/// paired device is independent of any one project/feature.
const MIGRATION_042: &str = "
CREATE TABLE IF NOT EXISTS remote_devices (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL DEFAULT '',
    token_hash   TEXT NOT NULL,
    paired_at    TEXT NOT NULL,
    last_seen_at TEXT,
    revoked      INTEGER NOT NULL DEFAULT 0
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_remote_devices_token_hash
    ON remote_devices(token_hash);
";

/// Web Push for the Remote Control PWA. A subscription is keyed by its push
/// `endpoint` — the browser's own identity for it — so a phone that
/// re-subscribes (or re-pairs and subscribes again) replaces its row rather
/// than adding a second. Each belongs to the paired device that registered
/// it; deleting the device takes its subscriptions with it, and a revoked
/// device's rows are skipped at send time (`list_active`). `remote_push_vapid`
/// is a single row (`id = 1`) holding the server's VAPID signing key: minted
/// once, because rotating it silently invalidates every subscription.
const MIGRATION_043: &str = "
CREATE TABLE IF NOT EXISTS remote_push_subscriptions (
    endpoint   TEXT PRIMARY KEY,
    device_id  TEXT NOT NULL REFERENCES remote_devices(id) ON DELETE CASCADE,
    p256dh     TEXT NOT NULL,
    auth       TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS remote_push_vapid (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    private_key TEXT NOT NULL,
    created_at  TEXT NOT NULL
);
";

const MIGRATION_044: &str = "
CREATE TABLE model_research (
    project_id TEXT NOT NULL,
    repo TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    provenance_json TEXT NOT NULL,
    PRIMARY KEY (project_id, repo, evidence_id)
);
";

/// A session stopped on its own (`x` on its dashboard row) stays stopped
/// across feature restarts and AMF restarts, so the flag lives with the
/// session row rather than in memory. Defaults to running, which is what
/// every existing session was.
const MIGRATION_045: &str = "
ALTER TABLE feature_sessions ADD COLUMN stopped INTEGER NOT NULL DEFAULT 0;
";

/// Re-apply 010's triage re-key for databases that never ran it. A dev build
/// once recorded a different migration in slot 10 of the shared `amf.db`, so
/// when the re-key shipped there the runner saw the slot as taken and skipped
/// it — leaving `PRIMARY KEY (pr_number, comment_id, head_sha)`, against which
/// every triage upsert's `ON CONFLICT(pr_number, comment_id)` fails. Those
/// slots predate `sql_hash`, so the drift check cannot see it.
///
/// An unconditional rebuild is the only way to express "fix the key if it is
/// wrong" in plain SQL, and it is a no-op on a correct table: the `GROUP BY`
/// collapses nothing when the key already holds. Per-SHA duplicates collapse
/// to the most recently updated row, as in 010. The drifted build's own
/// `idx_pr_comment_triage_pr` goes with the old table. `pr_comment_triage` is referenced by no foreign key, so the drop is safe
/// inside the migration transaction.
const MIGRATION_046: &str = "
CREATE TABLE pr_comment_triage_rekeyed (
    pr_number      INTEGER NOT NULL,
    comment_id     INTEGER NOT NULL,
    head_sha       TEXT NOT NULL,
    state          TEXT NOT NULL,
    note           TEXT,
    updated_at     TEXT NOT NULL,
    batch_id       TEXT,
    batch_fix_cost TEXT,
    PRIMARY KEY (pr_number, comment_id)
);
INSERT INTO pr_comment_triage_rekeyed
    (pr_number, comment_id, head_sha, state, note, updated_at, batch_id,
     batch_fix_cost)
SELECT pr_number, comment_id, head_sha, state, note, MAX(updated_at), batch_id,
       batch_fix_cost
FROM pr_comment_triage
GROUP BY pr_number, comment_id;
DROP TABLE pr_comment_triage;
ALTER TABLE pr_comment_triage_rekeyed RENAME TO pr_comment_triage;
CREATE INDEX IF NOT EXISTS idx_pr_comment_triage_updated
    ON pr_comment_triage(updated_at);
";

/// Historical scope ownership survives replacement of the live workspace store.
const MIGRATION_047: &str = "CREATE TABLE screenshot_scopes (scope_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, feature_id TEXT NOT NULL, session_id TEXT NOT NULL, workdir TEXT NOT NULL, owner_json TEXT NOT NULL, retired INTEGER NOT NULL DEFAULT 0); CREATE INDEX screenshot_scopes_session ON screenshot_scopes(project_id,feature_id,session_id,workdir,retired);";

/// Container-mode projects must stay containerized across restarts and
/// conflict reloads; the flag is part of the full-replace store.
const MIGRATION_048: &str =
    "ALTER TABLE projects ADD COLUMN containerized INTEGER NOT NULL DEFAULT 0;";

/// Design Review (`docs/development/features/design-review.md`): the
/// per-feature flag plus every table the mode needs across its phases, so
/// later phases add behaviour without another migration.
///
/// Like Learning Mode, every table is keyed by plain-TEXT `project_id` /
/// `feature_id` with no FK: the store's full-replace save deletes and
/// re-inserts `projects`/`features`, which would cascade away accepted
/// decisions that are meant to outlive their worktree. Project deletion
/// removes them explicitly (`db::design_review::delete_for_project`).
///
/// JSON-array columns (`rejected`, `paths`, `rates`) hold serde_json text.
/// Token counts in the ledger are nullable: absent means unavailable, not 0.
const MIGRATION_049: &str = "
ALTER TABLE features ADD COLUMN design_review INTEGER NOT NULL DEFAULT 0;

CREATE TABLE design_decisions (
    uid         TEXT NOT NULL UNIQUE,
    feature_id  TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    seq         INTEGER NOT NULL,
    kind        TEXT NOT NULL,
    title       TEXT NOT NULL,
    why         TEXT NOT NULL,
    rejected    TEXT NOT NULL DEFAULT '[]',
    ask         TEXT,
    supersedes  TEXT,
    paths       TEXT NOT NULL DEFAULT '[]',
    head        TEXT,
    session_id  TEXT,
    harness     TEXT NOT NULL,
    source      TEXT NOT NULL DEFAULT 'agent',
    status      TEXT NOT NULL DEFAULT 'open',
    created_at  TEXT NOT NULL
);
CREATE INDEX idx_design_decisions_feature ON design_decisions(feature_id, seq);
CREATE INDEX idx_design_decisions_project ON design_decisions(project_id);

CREATE TABLE design_review_rounds (
    id               TEXT PRIMARY KEY,
    feature_id       TEXT NOT NULL,
    project_id       TEXT NOT NULL,
    round            INTEGER NOT NULL,
    base_commit      TEXT,
    head_commit      TEXT,
    diff_fingerprint TEXT,
    verdict          TEXT,
    brief            TEXT,
    destination      TEXT,
    created_at       TEXT NOT NULL,
    finished_at      TEXT,
    UNIQUE (feature_id, round)
);
CREATE INDEX idx_design_review_rounds_project ON design_review_rounds(project_id);

CREATE TABLE design_review_items (
    id          TEXT PRIMARY KEY,
    round_id    TEXT NOT NULL,
    feature_id  TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    position    INTEGER NOT NULL,
    kind        TEXT NOT NULL,
    ref_key     TEXT,
    label       TEXT,
    title       TEXT NOT NULL,
    paths       TEXT NOT NULL DEFAULT '[]',
    state       TEXT NOT NULL DEFAULT 'pending',
    stale       INTEGER NOT NULL DEFAULT 0,
    reply_kind  TEXT,
    reply       TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE INDEX idx_design_review_items_round ON design_review_items(round_id, position);
CREATE INDEX idx_design_review_items_project ON design_review_items(project_id);

CREATE TABLE design_review_turns (
    id          TEXT PRIMARY KEY,
    item_id     TEXT NOT NULL,
    round_id    TEXT,
    feature_id  TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    seq         INTEGER NOT NULL,
    role        TEXT NOT NULL,
    level       TEXT,
    body        TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'done',
    usage_id    INTEGER,
    created_at  TEXT NOT NULL
);
CREATE INDEX idx_design_review_turns_item ON design_review_turns(item_id, seq);
CREATE INDEX idx_design_review_turns_project ON design_review_turns(project_id);

CREATE TABLE design_review_artifacts (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    feature_id  TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    section     TEXT NOT NULL,
    input_hash  TEXT NOT NULL,
    format      TEXT NOT NULL DEFAULT 'markdown',
    body        TEXT NOT NULL,
    usage_id    INTEGER,
    created_at  TEXT NOT NULL,
    UNIQUE (feature_id, section, input_hash)
);
CREATE INDEX idx_design_review_artifacts_project ON design_review_artifacts(project_id);

CREATE TABLE design_review_usage (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    feature_id       TEXT NOT NULL,
    project_id       TEXT NOT NULL,
    phase            TEXT NOT NULL,
    task             TEXT NOT NULL,
    agent            TEXT NOT NULL,
    harness          TEXT,
    model            TEXT,
    reasoning        TEXT,
    round            INTEGER,
    item             TEXT,
    input            INTEGER,
    output           INTEGER,
    cache_read       INTEGER,
    cache_write_5m   INTEGER,
    cache_write_1h   INTEGER,
    reasoning_tokens INTEGER,
    effective_tokens INTEGER,
    cost_usd         REAL,
    rates            TEXT,
    provenance       TEXT NOT NULL,
    price_assumed    INTEGER NOT NULL DEFAULT 0,
    cache_hit        INTEGER NOT NULL DEFAULT 0,
    saved_usd        REAL,
    duration_ms      INTEGER,
    started_at       TEXT NOT NULL
);
CREATE INDEX idx_design_review_usage_feature ON design_review_usage(feature_id, started_at);
CREATE INDEX idx_design_review_usage_project ON design_review_usage(project_id);

CREATE TABLE design_review_outbox_offsets (
    feature_id  TEXT PRIMARY KEY,
    project_id  TEXT NOT NULL,
    byte_offset INTEGER NOT NULL DEFAULT 0,
    updated_at  TEXT NOT NULL
);
CREATE INDEX idx_design_review_outbox_offsets_project
    ON design_review_outbox_offsets(project_id);
";

/// The SHA-256 of the outbox bytes just before `byte_offset`, so ingest
/// notices a replaced outbox that is already longer than the offset. NULL
/// (rows written before this) makes the next ingest re-read from 0, which is
/// safe because ingest is idempotent by uid.
const MIGRATION_050: &str = "
ALTER TABLE design_review_outbox_offsets ADD COLUMN tail_sha256 TEXT;
";

/// One row per span of the developer's session whose spend the ledger measures
/// from its transcript (an L3 ask, or a refinement brief). `labels`,
/// `turn_ids` and `claude_session_ids` are JSON arrays; times are RFC3339 UTC.
/// No foreign keys, like the other Design Review tables.
const MIGRATION_051: &str = "
CREATE TABLE design_review_windows (
    id TEXT PRIMARY KEY,
    feature_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    round INTEGER NOT NULL,
    phase TEXT NOT NULL,
    task TEXT NOT NULL,
    agenda_item TEXT,
    labels TEXT NOT NULL,
    turn_ids TEXT NOT NULL DEFAULT '[]',
    amf_session_id TEXT NOT NULL,
    claude_session_ids TEXT NOT NULL DEFAULT '[]',
    workdir TEXT NOT NULL,
    started_at TEXT NOT NULL,
    closed_at TEXT,
    close_reason TEXT
);
CREATE INDEX idx_design_review_windows_open ON design_review_windows (feature_id, closed_at);
";

/// Round two. `carried_from` is the item's id in the previous round (NULL for
/// an item first derived in its own round). `carried_as` records how a carried
/// item arrived: `accepted` (kept accepted, shown behind the delta agenda's
/// summary row) or `reopened` (was accepted, its files changed since, so it is
/// pending again); NULL otherwise.
const MIGRATION_052: &str = "
ALTER TABLE design_review_items ADD COLUMN carried_from TEXT;
ALTER TABLE design_review_items ADD COLUMN carried_as TEXT;
";

/// Reverses `MIGRATION_049` (and `MIGRATION_050`, which only adds a column to
/// a table this drops), `MIGRATION_051`, and `MIGRATION_052` (whose columns
/// live on a table this drops), for tests that rebuild an older schema by peeling
/// later migrations off a fully migrated database.
#[cfg(test)]
pub(super) const UNDO_MIGRATION_049: &str = "
DROP TABLE design_decisions;
DROP TABLE design_review_rounds;
DROP TABLE design_review_items;
DROP TABLE design_review_turns;
DROP TABLE design_review_artifacts;
DROP TABLE design_review_usage;
DROP TABLE design_review_outbox_offsets;
DROP TABLE design_review_windows;
ALTER TABLE features DROP COLUMN design_review;
";

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, params};

    #[test]
    fn migration_039_preserves_features_and_defaults_issue_source_to_none() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        // 046 rebuilds `pr_comment_triage` (009, re-keyed by 010, extended by 032).
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_032).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (
                version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL,
                description TEXT NOT NULL
             );
             INSERT INTO schema_version VALUES (38, datetime('now'), 'seed');
             INSERT INTO projects (id, name, repo, created_at)
             VALUES ('proj-1', 'project', '/tmp/project', datetime('now'));
             INSERT INTO features (
                id, project_id, name, branch, workdir, status,
                created_at, last_accessed
             ) VALUES (
                'feat-1', 'proj-1', 'existing', 'existing', '/tmp/project',
                'stopped', datetime('now'), datetime('now')
             );",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let row: (String, Option<String>) = conn
            .query_row(
                "SELECT name, issue_source FROM features WHERE id = 'feat-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("existing".to_string(), None));
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 52);
    }

    /// The tables a DB last touched around v018 actually has: 001's base schema,
    /// the todo tables 011 built, the triage table 009 built and 010 re-keyed,
    /// the reply-draft table 013/014 built, and the plan-interviews table 016
    /// built. Fixtures that seed a version this high have to stand up everything
    /// later migrations alter — 022 alters `pr_comment_reply_drafts`, 023 alters
    /// `todos`, 030 alters `plan_interviews`, and 032 alters `pr_comment_triage`.
    fn seed_pre_learning_schema(conn: &Connection) {
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_011).unwrap();
        conn.execute_batch(super::MIGRATION_013).unwrap();
        conn.execute_batch(super::MIGRATION_014).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
    }

    /// A DB last touched before Learning Mode existed (schema version 18)
    /// upgrades in place: only 019 replays, and it lands the two new tables.
    #[test]
    fn migration_019_upgrades_a_pre_learning_database() {
        let conn = Connection::open_in_memory().unwrap();
        seed_pre_learning_schema(&conn);
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (18, datetime('now'), 'seed');",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        // `run` doesn't stop at 019 — it carries on through every later
        // migration, so the DB lands at the newest version, not at 19.
        assert_eq!(version, 52);
        for table in ["learning_sessions", "learning_qa"] {
            let found: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "{table} should exist after migration 019");
        }
    }

    /// Migration 020 adds `selection_is_diff` to rows written before it
    /// existed. They default to 0 — plain source — which is the safe wrong
    /// answer: a marker-free block presented as a diff would confuse the agent,
    /// whereas a diff presented as source is what those rows already got.
    #[test]
    fn migration_020_backfills_existing_qa_rows_as_plain_source() {
        let conn = Connection::open_in_memory().unwrap();
        seed_pre_learning_schema(&conn);
        conn.execute_batch(super::MIGRATION_019).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (19, datetime('now'), 'seed');",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO learning_sessions
                (id, project_id, feature_id, title, created_at, updated_at)
             VALUES ('s1', 'p1', 'f1', 'amf', datetime('now'), datetime('now'));
             INSERT INTO learning_qa
                (id, learning_session_id, question, created_at, updated_at)
             VALUES ('q1', 's1', 'What is this?', datetime('now'), datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let is_diff: i64 = conn
            .query_row(
                "SELECT selection_is_diff FROM learning_qa WHERE id = 'q1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(is_diff, 0, "an existing row is treated as plain source");
    }

    /// Migration 021 adds `deep_dive_of_qa_id` to rows written before it
    /// existed. They come back NULL — "an ordinary follow-up" — so ancestor
    /// traversal over old threads behaves exactly as it did before.
    #[test]
    fn migration_021_leaves_existing_qa_rows_without_a_rerun_origin() {
        let conn = Connection::open_in_memory().unwrap();
        seed_pre_learning_schema(&conn);
        conn.execute_batch(super::MIGRATION_019).unwrap();
        conn.execute_batch(super::MIGRATION_020).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (20, datetime('now'), 'seed');",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO learning_sessions
                (id, project_id, feature_id, title, created_at, updated_at)
             VALUES ('s1', 'p1', 'f1', 'amf', datetime('now'), datetime('now'));
             INSERT INTO learning_qa
                (id, learning_session_id, question, created_at, updated_at)
             VALUES ('q1', 's1', 'What is this?', datetime('now'), datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let origin: Option<String> = conn
            .query_row(
                "SELECT deep_dive_of_qa_id FROM learning_qa WHERE id = 'q1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(origin, None);
    }

    /// A brand-new DB arrives at the same place in one pass.
    #[test]
    fn fresh_database_lands_at_the_latest_version() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 52);
    }

    #[test]
    fn migration_029_leaves_existing_sessions_without_todo_provenance() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        // 030 replays after 029 and alters `plan_interviews`; 032 alters
        // `pr_comment_triage`, so its table (009, re-keyed by 010) is needed too.
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (28, datetime('now'), 'seed');
             INSERT INTO projects (id, name, repo, created_at)
                VALUES ('p1', 'project', '/repo', datetime('now'));
             INSERT INTO features (id, project_id, name, branch, workdir, created_at, last_accessed)
                VALUES ('f1', 'p1', 'feature', 'main', '/repo', datetime('now'), datetime('now'));
             INSERT INTO feature_sessions (id, feature_id, kind, created_at)
                VALUES ('s1', 'f1', 'claude', datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let reference: (Option<String>, i64) = conn
            .query_row(
                "SELECT todo_id, todo_launched_from_menu
                 FROM feature_sessions WHERE id = 's1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(reference, (None, 0));
    }

    /// Migration 030 adds `custom_answers` to plan-interview rows written before
    /// it existed. They backfill to `'[]'`, which `db::plan_interviews::load`
    /// squares up to the question count as "no custom answer anywhere".
    #[test]
    fn migration_030_backfills_plan_interviews_with_an_empty_custom_answers_array() {
        let conn = Connection::open_in_memory().unwrap();
        // 031 replays after 030 and alters `features`, so the base schema has
        // to be present even though this test is about `plan_interviews`; 032
        // alters `pr_comment_triage` (009, re-keyed by 010).
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (29, datetime('now'), 'seed');
             INSERT INTO plan_interviews
                (feature_id, stage, feature_name, brief, questions, answers,
                 ai_rounds_completed, created_at, updated_at)
             VALUES ('f1', 'draft', 'feature', 'brief', '[]', '[]', 0,
                     datetime('now'), datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let custom_answers: String = conn
            .query_row(
                "SELECT custom_answers FROM plan_interviews WHERE feature_id = 'f1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(custom_answers, "[]");
    }

    /// Migration 023 adds `linked_feature_id` to TODOs written before it
    /// existed. They come back NULL — "never planned into a feature" — which is
    /// what every pre-023 TODO actually is, and leaves `spawned_session_id`
    /// (the other, older link) untouched.
    #[test]
    fn migration_023_leaves_existing_todos_unlinked_but_keeps_their_session() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(super::MIGRATION_011).unwrap();
        // 030 replays after 023 and alters `plan_interviews`; 032 alters
        // `pr_comment_triage` (009, re-keyed by 010).
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (22, datetime('now'), 'seed');",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO todo_lists (id, project_id, feature_id, created_at, updated_at)
             VALUES ('l1', 'p1', 'f1', datetime('now'), datetime('now'));
             INSERT INTO todos
                (id, list_id, title, spawned_session_id, created_at, updated_at)
             VALUES ('t1', 'l1', 'ship it', 'sess-1',
                     datetime('now'), datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let (linked, session): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT linked_feature_id, spawned_session_id FROM todos WHERE id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(linked, None, "an existing TODO has no planned feature");
        assert_eq!(
            session.as_deref(),
            Some("sess-1"),
            "the older link survives"
        );
    }

    /// Migration 024 adds `in_progress` to TODOs written before it existed.
    /// They come back false — "nobody has started this" — which keeps every
    /// pre-024 TODO eligible for "implement next" rather than hiding it.
    #[test]
    fn migration_024_leaves_existing_todos_not_in_progress() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(super::MIGRATION_011).unwrap();
        // 030 replays after 024 and alters `plan_interviews`; 032 alters
        // `pr_comment_triage` (009, re-keyed by 010).
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (23, datetime('now'), 'seed');",
        )
        .unwrap();
        // The row has to look like a pre-024 row, which 023 already reached.
        conn.execute_batch(super::MIGRATION_023).unwrap();
        conn.execute_batch(
            "INSERT INTO todo_lists (id, project_id, feature_id, created_at, updated_at)
             VALUES ('l1', 'p1', 'f1', datetime('now'), datetime('now'));
             INSERT INTO todos
                (id, list_id, title, done, spawned_session_id, created_at, updated_at)
             VALUES ('t1', 'l1', 'ship it', 0, 'sess-1',
                     datetime('now'), datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let (in_progress, session): (i64, Option<String>) = conn
            .query_row(
                "SELECT in_progress, spawned_session_id FROM todos WHERE id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(in_progress, 0);
        // The older link is untouched: a pre-existing session is still the
        // TODO's session, it just isn't evidence that work is underway.
        assert_eq!(session.as_deref(), Some("sess-1"));
    }

    #[test]
    fn migration_028_preserves_todo_data_and_normalizes_work_state() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(super::MIGRATION_011).unwrap();
        // 030 replays after 028 and alters `plan_interviews`; 032 alters
        // `pr_comment_triage` (009, re-keyed by 010).
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
        conn.execute_batch(super::MIGRATION_023).unwrap();
        conn.execute_batch(super::MIGRATION_024).unwrap();
        conn.execute_batch(super::MIGRATION_025).unwrap();
        conn.execute_batch(super::MIGRATION_026).unwrap();
        conn.execute_batch(super::MIGRATION_027).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (27, datetime('now'), 'seed');

             INSERT INTO todo_lists
                (id, project_id, feature_id, scope, workdir, carry_over,
                 created_at, updated_at)
             VALUES
                ('lp', 'p1', 'f1', 'project', NULL, 'project scratchpad',
                 '2025-01-01', '2025-01-02'),
                ('lw', 'p1', 'fw', 'worktree', '/repo/.worktrees/w', 'worktree notes',
                 '2025-02-01', '2025-02-02'),
                ('lg', NULL, NULL, 'global', NULL, 'global notes',
                 '2025-03-01', '2025-03-02');

             INSERT INTO todos
                (id, list_id, title, body, priority, done, sort_order,
                 spawned_session_id, linked_feature_id, in_progress,
                 created_at, updated_at)
             VALUES
                ('open', 'lw', 'Open item', 'keep body', 'high', 0, 7,
                 'stale-session', 'linked-feature', 1,
                 '2025-04-01', '2025-04-02'),
                ('done', 'lp', 'Done item', 'done body', 'low', 1, 3,
                 'completed-session', NULL, 0,
                 '2025-05-01', '2025-05-02');",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let open: (String, Option<String>, String, String, i64, String, String) = conn
            .query_row(
                "SELECT status, agent_session_id, body, priority, sort_order,
                        created_at, updated_at
                 FROM todos WHERE id = 'open'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(open.0, "not_started");
        assert_eq!(open.1, None, "incomplete rows lose historical links");
        assert_eq!(
            (&open.2, &open.3, open.4, &open.5, &open.6),
            (
                &"keep body".to_string(),
                &"high".to_string(),
                7,
                &"2025-04-01".to_string(),
                &"2025-04-02".to_string()
            )
        );

        let completed: (String, Option<String>) = conn
            .query_row(
                "SELECT status, agent_session_id FROM todos WHERE id = 'done'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(completed.0, "completed");
        assert_eq!(completed.1.as_deref(), Some("completed-session"));

        type ListSnapshot = (String, Option<String>, Option<String>, Option<String>);
        let lists: Vec<ListSnapshot> = {
            let mut stmt = conn
                .prepare(
                    "SELECT scope, project_id, workdir, carry_over
                     FROM todo_lists ORDER BY id",
                )
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(lists.len(), 3);
        assert!(lists.contains(&(
            "worktree".to_string(),
            Some("p1".to_string()),
            Some("/repo/.worktrees/w".to_string()),
            Some("worktree notes".to_string())
        )));
        assert!(lists.contains(&(
            "project".to_string(),
            Some("p1".to_string()),
            None,
            Some("project scratchpad".to_string())
        )));
        assert!(lists.contains(&(
            "global".to_string(),
            None,
            None,
            Some("global notes".to_string())
        )));
    }

    /// Migration 022 adds `provenance` to reply drafts written before it
    /// existed. They come back NULL, and the reply then discloses AI authorship
    /// with unknown details rather than borrowing another session's.
    #[test]
    fn migration_022_leaves_existing_reply_drafts_without_provenance() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        // 023 replays after 022 here and alters `todos`, so it has to exist;
        // 030 replays too and alters `plan_interviews`; 032 alters
        // `pr_comment_triage` (009, re-keyed by 010).
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_011).unwrap();
        conn.execute_batch(super::MIGRATION_013).unwrap();
        conn.execute_batch(super::MIGRATION_014).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (21, datetime('now'), 'seed');",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO pr_comment_reply_drafts
                (pr_number, comment_id, request_id, body, updated_at, base_head_sha)
             VALUES (7, 11, 'req', 'Fixed the guard.', datetime('now'), 'sha');",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let provenance: Option<String> = conn
            .query_row(
                "SELECT provenance FROM pr_comment_reply_drafts WHERE comment_id = 11",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(provenance, None);
    }

    /// An existing v44 database's sessions all come through 045 as running —
    /// nothing was ever stopped individually before the column existed.
    #[test]
    fn migration_045_defaults_existing_sessions_to_not_stopped() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        conn.execute_batch(super::UNDO_MIGRATION_049).unwrap();
        conn.execute_batch(
            "DROP TABLE screenshot_scopes;
             ALTER TABLE feature_sessions DROP COLUMN stopped;
             ALTER TABLE projects DROP COLUMN containerized; DELETE FROM schema_version WHERE version >= 45;
             INSERT INTO projects (id, name, repo, created_at)
             VALUES ('proj-1', 'project', '/tmp/project', datetime('now'));
             INSERT INTO features (
                id, project_id, name, branch, workdir, status,
                created_at, last_accessed
             ) VALUES (
                'feat-1', 'proj-1', 'existing', 'existing', '/tmp/project',
                'idle', datetime('now'), datetime('now')
             );
             INSERT INTO feature_sessions (id, feature_id, kind, created_at)
             VALUES ('sess-1', 'feat-1', 'codex', datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let stopped: i64 = conn
            .query_row(
                "SELECT stopped FROM feature_sessions WHERE id = 'sess-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stopped, 0);
    }

    /// An existing v40 database, holding data, gains `pr_review_drafts`
    /// without losing anything. (v40 is produced by running every migration
    /// and then peeling off exactly what 041 adds.)
    #[test]
    fn migration_041_adds_pr_review_drafts_to_an_existing_v40_db() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        conn.execute_batch(super::UNDO_MIGRATION_049).unwrap();
        conn.execute_batch(
            "DROP TABLE screenshot_scopes;
             DROP TABLE pr_review_drafts;
             DROP TABLE remote_push_subscriptions;
             DROP TABLE remote_push_vapid;
             DROP TABLE remote_devices;
             DROP TABLE model_research;
             ALTER TABLE feature_sessions DROP COLUMN stopped;
             ALTER TABLE projects DROP COLUMN containerized; DELETE FROM schema_version WHERE version >= 41;
             INSERT INTO unsent_prompts (id, workdir, label, body, created_at)
             VALUES ('p1', '/tmp/w', 'label', 'kept across the migration', '2026-09-25T00:00:00Z');",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let body: String = conn
            .query_row("SELECT body FROM unsent_prompts WHERE id = 'p1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(body, "kept across the migration");
        conn.execute(
            "INSERT INTO pr_review_drafts
                (repo_key, pr_number, base_oid, head_oid, merge_base_oid, progress, updated_at)
             VALUES ('github.com/a/b', 1, 'b', 'h', 'm', '{}', 'now')",
            [],
        )
        .unwrap();
        let (status, fingerprints): (String, String) = conn
            .query_row(
                "SELECT status, file_fingerprints FROM pr_review_drafts",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((status.as_str(), fingerprints.as_str()), ("draft", "{}"));
        // One draft per PR: the same key again is a conflict, not a second row.
        assert!(
            conn.execute(
                "INSERT INTO pr_review_drafts
                    (repo_key, pr_number, base_oid, head_oid, merge_base_oid, progress, updated_at)
                 VALUES ('github.com/a/b', 1, 'b', 'h2', 'm', '{}', 'now')",
                [],
            )
            .is_err()
        );
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 52);
    }

    /// Replaying `run` over an already-migrated DB is a no-op, so a rollback to
    /// an older AMF and back doesn't duplicate or drop anything.
    #[test]
    fn migrations_are_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        super::run(&conn).unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 52);
    }

    /// `amf.db` is shared by every checkout on the machine, keyed only by
    /// position in the migrations list. A dev/pre-release build can apply a
    /// *different* migration under a version number a later release reuses
    /// (this happened for real: a WIP "remote_devices" migration recorded
    /// itself as version 39, then main's own, unrelated version 39 —
    /// `issue_source` — silently never ran because the counter already read
    /// 39). This must fail loudly at startup instead of surfacing later as a
    /// confusing "no such column" deep in an unrelated query.
    #[test]
    fn refuses_to_start_when_a_version_slot_was_recorded_for_a_different_migration() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (
                version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL,
                description TEXT NOT NULL,
                sql_hash TEXT
             );
             INSERT INTO schema_version (version, applied_at, description, sql_hash)
             VALUES (39, datetime('now'), 'Add remote_devices table', 'not-the-real-hash');",
        )
        .unwrap();

        let err = super::run(&conn).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("schema drift") && message.contains("39"),
            "expected a drift error naming version 39, got: {message}"
        );
    }

    /// A database from before this check existed has no `sql_hash` for its
    /// historical rows, and some of those rows' *description* text has
    /// genuinely been reworded over time without changing the migration's
    /// SQL. Neither should trip the drift check — only a hash mismatch
    /// should.
    #[test]
    fn a_missing_sql_hash_is_not_treated_as_drift() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (
                version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL,
                description TEXT NOT NULL
             );
             INSERT INTO schema_version VALUES
                (1, datetime('now'), 'a totally different label than migrations.rs uses today');",
        )
        .unwrap();

        super::run(&conn).unwrap();
    }

    /// `prompt_overrides` stands up on a fresh database and on one seeded at an
    /// older schema version, and its identity index treats a NULL `scope_key`
    /// / `harness` as a single value rather than as distinct rows.
    #[test]
    fn migration_034_creates_prompt_overrides_on_fresh_and_existing_dbs() {
        for seed_version in [None, Some(33)] {
            let conn = Connection::open_in_memory().unwrap();
            if let Some(version) = seed_version {
                // A DB really at v33 has every earlier table; stand up the ones
                // migrations after 034 alter (035 alters `plan_interviews`,
                // 046 rebuilds `pr_comment_triage`).
                conn.execute_batch(super::MIGRATION_001).unwrap();
                conn.execute_batch(super::MIGRATION_016).unwrap();
                conn.execute_batch(super::MIGRATION_009).unwrap();
                conn.execute_batch(super::MIGRATION_010).unwrap();
                conn.execute_batch(super::MIGRATION_032).unwrap();
                conn.execute_batch(
                    "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                        applied_at TEXT NOT NULL, description TEXT NOT NULL);",
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO schema_version VALUES (?1, datetime('now'), 'seed')",
                    params![version],
                )
                .unwrap();
            }

            super::run(&conn).unwrap();

            conn.execute_batch(
                "INSERT INTO prompt_overrides
                    (prompt_id, scope, scope_key, harness, template, created_at, updated_at)
                 VALUES ('session.summary', 'global', NULL, NULL, 't1',
                         datetime('now'), datetime('now'));",
            )
            .unwrap();
            // Same identity (NULL key, NULL harness) — the COALESCE index must reject it.
            let dup = conn.execute_batch(
                "INSERT INTO prompt_overrides
                    (prompt_id, scope, scope_key, harness, template, created_at, updated_at)
                 VALUES ('session.summary', 'global', NULL, NULL, 't2',
                         datetime('now'), datetime('now'));",
            );
            assert!(dup.is_err(), "duplicate global-shared override was allowed");

            // A per-harness row at the same scope is a distinct identity.
            conn.execute_batch(
                "INSERT INTO prompt_overrides
                    (prompt_id, scope, scope_key, harness, template, created_at, updated_at)
                 VALUES ('session.summary', 'global', NULL, 'codex', 't3',
                         datetime('now'), datetime('now'));",
            )
            .unwrap();

            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM prompt_overrides", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 2);
        }
    }

    /// Features written before selected-plan persistence existed acquire a
    /// nullable column. Their meaning is unchanged: no manual plan has been
    /// selected yet.
    #[test]
    fn migration_027_leaves_existing_features_without_a_selected_plan() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(super::MIGRATION_011).unwrap();
        conn.execute_batch(super::MIGRATION_015).unwrap();
        // 030 replays after 027 and alters `plan_interviews`; 032 alters
        // `pr_comment_triage` (009, re-keyed by 010).
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(super::MIGRATION_010).unwrap();
        conn.execute_batch(super::MIGRATION_016).unwrap();
        conn.execute_batch(super::MIGRATION_023).unwrap();
        conn.execute_batch(super::MIGRATION_024).unwrap();
        conn.execute_batch(super::MIGRATION_025).unwrap();
        conn.execute_batch(super::MIGRATION_026).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (26, datetime('now'), 'seed');
             INSERT INTO projects
                (id, name, repo, created_at)
             VALUES ('proj-1', 'project', '/tmp/project', datetime('now'));
             INSERT INTO features
                (id, project_id, name, branch, workdir, status,
                 created_at, last_accessed)
             VALUES ('feat-1', 'proj-1', 'feature', 'feature/plan',
                     '/tmp/project/.worktrees/feature', 'stopped',
                     datetime('now'), datetime('now'));",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let selected_plan_path: Option<String> = conn
            .query_row(
                "SELECT selected_plan_path FROM features WHERE id = 'feat-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(selected_plan_path, None);

        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 52);
    }

    /// Migration 010 re-keys triage on `PR# + comment id`: rows that the old
    /// (head-SHA-keyed) schema recorded once per SHA collapse to a single row
    /// per comment, keeping the most recently updated state.
    #[test]
    fn migration_010_collapses_per_sha_triage_rows() {
        let conn = Connection::open_in_memory().unwrap();
        // Stand up the v009 schema and seed it before 010 runs. The base
        // schema comes along too: later migrations (015 onwards) alter tables
        // 001 created, and this DB is replayed through all of them.
        conn.execute_batch(super::MIGRATION_001).unwrap();
        conn.execute_batch(super::MIGRATION_009).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL, description TEXT NOT NULL);
             INSERT INTO schema_version VALUES (9, datetime('now'), 'seed');",
        )
        .unwrap();

        let insert = "INSERT INTO pr_comment_triage
            (pr_number, comment_id, head_sha, state, note, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
        // Same comment marked under two head SHAs: the newer mark should win.
        conn.execute(
            insert,
            params![
                7,
                1,
                "old",
                "fixing",
                Option::<&str>::None,
                "2026-01-01 00:00:00"
            ],
        )
        .unwrap();
        conn.execute(
            insert,
            params![
                7,
                1,
                "new",
                "done",
                Option::<&str>::None,
                "2026-02-01 00:00:00"
            ],
        )
        .unwrap();
        // A distinct comment is preserved as its own row.
        conn.execute(
            insert,
            params![7, 2, "old", "skipped", Some("nope"), "2026-01-15 00:00:00"],
        )
        .unwrap();

        super::run(&conn).unwrap();

        // Comment 1 collapsed to the newer "done"; comment 2 survived.
        let mut stmt = conn
            .prepare(
                "SELECT comment_id, state, head_sha FROM pr_comment_triage ORDER BY comment_id",
            )
            .unwrap();
        let rows: Vec<(i64, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rows,
            vec![
                (1, "done".to_string(), "new".to_string()),
                (2, "skipped".to_string(), "old".to_string()),
            ]
        );

        // The re-keyed table rejects a second row for an existing comment.
        let dup = conn.execute(
            insert,
            params![
                7,
                1,
                "newer",
                "fixing",
                Option::<&str>::None,
                "2026-03-01 00:00:00"
            ],
        );
        assert!(dup.is_err(), "PK should now be (pr_number, comment_id)");
    }

    /// A database whose slot 10 was taken by a dev build's migration never ran
    /// 010's re-key, so its triage table is still keyed by head SHA and every
    /// upsert failed with "ON CONFLICT clause does not match". 046 repairs it.
    #[test]
    fn migration_046_repairs_triage_table_that_missed_the_rekey() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        conn.execute_batch(super::UNDO_MIGRATION_049).unwrap();
        // Recreate the drifted state: the pre-010 key plus 032's columns, the
        // dev build's index, and 046 not yet applied.
        conn.execute_batch(
            "DROP TABLE pr_comment_triage;
             CREATE TABLE pr_comment_triage (
                 pr_number  INTEGER NOT NULL,
                 comment_id INTEGER NOT NULL,
                 head_sha   TEXT NOT NULL,
                 state      TEXT NOT NULL,
                 note       TEXT,
                 updated_at TEXT NOT NULL, batch_id TEXT, batch_fix_cost TEXT,
                 PRIMARY KEY (pr_number, comment_id, head_sha)
             );
             CREATE INDEX idx_pr_comment_triage_pr
                 ON pr_comment_triage(pr_number, head_sha);
             INSERT INTO pr_comment_triage VALUES
                 (7, 1, 'old', 'fixing', NULL, '2026-01-01 00:00:00', 'b1', '$1'),
                 (7, 1, 'new', 'done', 'kept', '2026-02-01 00:00:00', 'b2', '$2');
             DROP TABLE screenshot_scopes;
             ALTER TABLE projects DROP COLUMN containerized; DELETE FROM schema_version WHERE version >= 46;",
        )
        .unwrap();
        let triage = crate::app::pr_review::TriageState::Skipped;
        assert!(
            crate::db::pr_comment_triage::upsert(&conn, 7, "x", 2, triage, None, None).is_err(),
            "the drifted key should reproduce the upsert failure"
        );

        super::run(&conn).unwrap();

        let rows: Vec<(i64, String, Option<String>, Option<String>)> = conn
            .prepare(
                "SELECT comment_id, state, note, batch_id FROM pr_comment_triage
                 ORDER BY comment_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rows,
            vec![(1, "done".into(), Some("kept".into()), Some("b2".into()))]
        );
        let stray_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_pr_comment_triage_pr'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stray_index, 0);
        crate::db::pr_comment_triage::upsert(&conn, 7, "x", 2, triage, None, None).unwrap();
        crate::db::pr_comment_triage::upsert(&conn, 7, "y", 2, triage, None, None).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pr_comment_triage WHERE comment_id = 2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "a second head SHA updates the row in place");
    }

    /// An existing v49 outbox offset survives 050 with no fingerprint, which
    /// makes the next ingest re-read from 0.
    #[test]
    fn migration_050_adds_a_null_outbox_fingerprint() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        conn.execute_batch(
            "DROP TABLE design_review_windows;
             ALTER TABLE design_review_items DROP COLUMN carried_from;
             ALTER TABLE design_review_items DROP COLUMN carried_as;
             ALTER TABLE design_review_outbox_offsets DROP COLUMN tail_sha256;
             DELETE FROM schema_version WHERE version >= 50;
             INSERT INTO design_review_outbox_offsets
                (feature_id, project_id, byte_offset, updated_at)
             VALUES ('f', 'p', 120, datetime('now'));",
        )
        .unwrap();
        super::run(&conn).unwrap();
        let (offset, sha): (i64, Option<String>) = conn
            .query_row(
                "SELECT byte_offset, tail_sha256 FROM design_review_outbox_offsets",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((offset, sha), (120, None));
    }

    /// An existing v50 database gains the empty windows table, and the
    /// shared reversal peels it off again.
    #[test]
    fn migration_051_adds_the_developer_windows_table_and_reverses() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        conn.execute_batch(
            "DROP TABLE design_review_windows;
             ALTER TABLE design_review_items DROP COLUMN carried_from;
             ALTER TABLE design_review_items DROP COLUMN carried_as;
             DELETE FROM schema_version WHERE version >= 51;",
        )
        .unwrap();
        super::run(&conn).unwrap();
        conn.execute(
            "INSERT INTO design_review_windows
                (id, feature_id, project_id, round, phase, task, labels, amf_session_id,
                 workdir, started_at)
             VALUES ('w1', 'f', 'p', 1, 'discuss', 'question-L3', '[\"Q1\"]', 's',
                     '/tmp', '2026-11-13T00:00:00Z')",
            params![],
        )
        .unwrap();
        let (turns, sessions, closed): (String, String, Option<String>) = conn
            .query_row(
                "SELECT turn_ids, claude_session_ids, closed_at FROM design_review_windows",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (turns.as_str(), sessions.as_str(), closed),
            ("[]", "[]", None)
        );

        conn.execute_batch(super::UNDO_MIGRATION_049).unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'design_review_windows'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    /// An existing v51 database gains the nullable carry columns on its items,
    /// and the shared reversal peels them off with the table.
    #[test]
    fn migration_052_adds_item_carry_columns_and_reverses() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        conn.execute_batch(
            "ALTER TABLE design_review_items DROP COLUMN carried_from;
             ALTER TABLE design_review_items DROP COLUMN carried_as;
             DELETE FROM schema_version WHERE version >= 52;
             INSERT INTO design_review_items
                (id, round_id, feature_id, project_id, position, kind, title, paths,
                 state, created_at, updated_at)
             VALUES ('i1', 'r', 'f', 'p', 0, 'brief', 'Brief', '[]', 'pending', 't', 't');",
        )
        .unwrap();
        super::run(&conn).unwrap();
        let (from, how): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT carried_from, carried_as FROM design_review_items WHERE id = 'i1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((from, how), (None, None));

        conn.execute_batch(super::UNDO_MIGRATION_049).unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'design_review_items'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    /// An existing v48 database keeps its features, each defaulting to
    /// Design Review off, and gains every Design Review table.
    #[test]
    fn migration_049_adds_design_review_flag_and_tables_to_a_v48_db() {
        let conn = Connection::open_in_memory().unwrap();
        super::run(&conn).unwrap();
        conn.execute_batch(super::UNDO_MIGRATION_049).unwrap();
        conn.execute_batch(
            "DELETE FROM schema_version WHERE version >= 49;
             INSERT INTO projects (id, name, repo, created_at)
             VALUES ('proj-1', 'project', '/tmp/project', datetime('now'));
             INSERT INTO features (
                id, project_id, name, branch, workdir, status,
                created_at, last_accessed
             ) VALUES (
                'feat-1', 'proj-1', 'existing', 'existing', '/tmp/project',
                'idle', datetime('now'), datetime('now')
             );",
        )
        .unwrap();

        super::run(&conn).unwrap();

        let flag: i64 = conn
            .query_row(
                "SELECT design_review FROM features WHERE id = 'feat-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(flag, 0);
        for table in [
            "design_decisions",
            "design_review_rounds",
            "design_review_items",
            "design_review_turns",
            "design_review_artifacts",
            "design_review_usage",
            "design_review_outbox_offsets",
        ] {
            let count: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "{table} should exist and be empty");
        }
        // Ledger token counts are nullable: absent means unavailable.
        conn.execute(
            "INSERT INTO design_review_usage
                (feature_id, project_id, phase, task, agent, provenance, started_at)
             VALUES ('feat-1', 'proj-1', 'capture', 'decision-record', 'developer',
                     'estimated', datetime('now'))",
            params![],
        )
        .unwrap();
    }
}
