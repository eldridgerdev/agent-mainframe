mod ai_review_cache;
mod debug_log;
pub mod design_review;
pub mod editors;
pub mod learning;
mod migrations;
pub(crate) mod model_evidence;
pub mod plan_interviews;
pub mod pr_comment_triage;
pub mod pr_investigations;
mod pr_review_cache;
pub mod pr_review_drafts;
mod pr_terminal_state;
pub mod prompt_overrides;
pub mod prompt_templates;
pub mod remote_devices;
pub mod remote_push;
pub(crate) mod screenshot_evidence;
mod session_status;
pub mod store;
pub mod todos;
mod token_cache;
pub mod unsent_prompts;

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use std::env;
use std::path::{Path, PathBuf};

use crate::worktree::WorktreeManager;

pub struct AmfDb {
    conn: Connection,
    pub path: PathBuf,
}

impl AmfDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        migrations::run(&conn)?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// Open an existing database for reading only.
    ///
    /// [`Self::open`] is a write: it creates `~/.config/amf/`, creates the file,
    /// switches the journal to WAL, and applies any pending migration. That is
    /// right for launching AMF and wrong for `amf doctor`, which promises to
    /// change nothing — a diagnostic that has to modify the thing it inspects
    /// can't report on it honestly, and on an older schema it would silently
    /// upgrade the database out from under whatever AMF version the user is
    /// still running.
    ///
    /// So: no `CREATE` flag (a missing database is an error, not a new file),
    /// no migrations, no journal change, and `SQLITE_OPEN_READ_ONLY` — which
    /// matters beyond intent. A read-write handle, even one that runs no
    /// `INSERT`, checkpoints the write-ahead log into the main file when it is
    /// the last connection to close, rewriting the very bytes the command
    /// promised not to touch. A read-only handle cannot, so `doctor` leaves the
    /// file identical. `query_only` is belt and braces on top.
    ///
    /// The cost is that a WAL database whose shared-memory index is missing —
    /// a writer died without checkpointing — cannot be read at all. That is
    /// reported like a missing database (advice about the machine, nothing
    /// about the store), which is the right trade for a command whose only
    /// promise is that it changes nothing.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        if !path.exists() {
            anyhow::bail!("no AMF database at {}", path.display());
        }
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA query_only=ON;")?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// Open `path`, seeding or merging legacy stores first if needed.
    ///
    /// Merge priority:
    /// 1. Import a legacy worktree-local `amf.db`.
    /// 2. Import a legacy worktree-local `projects.json`.
    /// 3. Import from the global `~/.config/amf/projects.json`.
    pub fn open_or_seed(path: &Path, _global_path: &Path) -> Result<Self> {
        let legacy_store = load_legacy_worktree_store();

        if !path.exists() {
            if let Some(store) = legacy_store {
                let db = AmfDb::open(path)?;
                db.save_store(&store)?;
                return Ok(db);
            }

            seed_from_json(path, Vec::new());
            return Self::open(path);
        }

        if let Some(store) = legacy_store {
            let db = Self::open(path)?;
            let mut merged = db.load_store()?;
            merged.merge_from(store);
            db.save_store(&merged)?;
        }

        Self::open(path)
    }

    pub fn load_store(&self) -> Result<crate::project::ProjectStore> {
        store::load(&self.conn)
    }

    /// The `store_meta` version currently on disk, with no store data: a
    /// cheap "has anyone written since?" probe before paying for a full
    /// [`Self::load_store_versioned`].
    pub fn current_store_version(&self) -> Result<u64> {
        store::current_version(&self.conn)
    }

    /// [`Self::load_store`] plus the store version it was read at. Use this
    /// (not `load_store`) for a load that will later save through
    /// [`Self::save_store_checked`] — see `store::load_versioned`.
    pub fn load_store_versioned(&self) -> Result<(crate::project::ProjectStore, u64)> {
        store::load_versioned(&self.conn)
    }

    /// Unconditional full-replace save, for the one-time seed/merge at
    /// [`Self::open_or_seed`] time — nothing else holds a loaded version to
    /// race against yet. Application code saving a live, previously-loaded
    /// store must use [`Self::save_store_checked`] instead so a concurrent
    /// writer (the GUI, the TUI, or another AMF process) is detected rather
    /// than silently overwritten; see `store::save`'s doc comment.
    ///
    /// Returns the version this save committed, read inside the same write
    /// transaction, so it is the version of *this* data and not of a write
    /// that landed after it.
    pub fn save_store(&self, store: &crate::project::ProjectStore) -> Result<u64> {
        store::save(&self.conn, store)
    }

    /// Cross-process-safe save: succeeds only if nothing has saved since
    /// `expected_version` (from [`Self::load_store_versioned`], or a
    /// previous save's returned version) was read. See `store::save_checked`.
    pub fn save_store_checked(
        &self,
        store: &crate::project::ProjectStore,
        expected_version: u64,
    ) -> Result<store::SaveOutcome> {
        store::save_checked(&self.conn, store, expected_version)
    }

    /// Fresh from disk, not the in-memory `ProjectStore` snapshot — see
    /// `db::prompt_templates` for why templates are read/written directly.
    pub fn load_prompt_templates(&self) -> Result<Vec<crate::prompt_library::PromptTemplate>> {
        prompt_templates::load(&self.conn)
    }

    pub fn insert_prompt_template(
        &self,
        template: &crate::prompt_library::PromptTemplate,
    ) -> Result<()> {
        prompt_templates::insert(&self.conn, template)
    }

    pub fn update_prompt_template(
        &self,
        template: &crate::prompt_library::PromptTemplate,
    ) -> Result<()> {
        prompt_templates::update(&self.conn, template)
    }

    pub fn delete_prompt_template(&self, id: &str) -> Result<()> {
        prompt_templates::delete(&self.conn, id)
    }

    pub(crate) fn prompt_template_snapshot(
        &self,
        id: &str,
    ) -> Result<Option<prompt_templates::Snapshot>> {
        prompt_templates::snapshot(&self.conn, id)
    }

    pub(crate) fn mutate_prompt_template(
        &self,
        id: &str,
        revision: &str,
        mutation: prompt_templates::Mutation,
    ) -> Result<Option<String>> {
        prompt_templates::mutate(&self.conn, id, revision, mutation)
    }

    pub fn upsert_pr_review_draft(&self, draft: &pr_review_drafts::PrReviewDraft) -> Result<()> {
        pr_review_drafts::upsert(&self.conn, draft)
    }

    pub fn load_pr_review_draft(
        &self,
        repo_key: &str,
        pr_number: u32,
    ) -> Result<Option<pr_review_drafts::PrReviewDraft>> {
        pr_review_drafts::load(&self.conn, repo_key, pr_number)
    }

    pub fn load_pr_review_drafts_for_repo(
        &self,
        repo_key: &str,
    ) -> Result<Vec<pr_review_drafts::PrReviewDraft>> {
        pr_review_drafts::load_for_repo(&self.conn, repo_key)
    }

    pub fn delete_pr_review_draft(&self, repo_key: &str, pr_number: u32) -> Result<()> {
        pr_review_drafts::delete(&self.conn, repo_key, pr_number)
    }

    pub fn load_unsent_prompts_for_workdir(
        &self,
        workdir: &Path,
    ) -> Result<Vec<unsent_prompts::UnsentPrompt>> {
        unsent_prompts::load_for_workdir(&self.conn, workdir)
    }

    pub fn insert_unsent_prompt(
        &self,
        id: &str,
        workdir: &Path,
        label: &str,
        body: &str,
        created_at: &DateTime<Utc>,
    ) -> Result<()> {
        unsent_prompts::insert(&self.conn, id, workdir, label, body, created_at)
    }

    pub fn delete_unsent_prompt(&self, id: &str) -> Result<()> {
        unsent_prompts::delete(&self.conn, id)
    }

    pub fn delete_unsent_prompts_for_workdir(&self, workdir: &Path) -> Result<()> {
        unsent_prompts::delete_for_workdir(&self.conn, workdir)
    }

    pub fn load_token_cache(&self) -> Result<Vec<crate::token_tracking::DbTokenCacheEntry>> {
        token_cache::load(&self.conn)
    }

    pub fn save_token_cache(
        &self,
        entries: &[crate::token_tracking::DbTokenCacheEntry],
    ) -> Result<()> {
        token_cache::save(&self.conn, entries)
    }

    pub fn evict_stale_token_cache(&self) -> Result<()> {
        token_cache::evict_stale(&self.conn)
    }

    /// Cached normalized PR review for `(pr_number, head_sha)`, or `None` on miss.
    pub fn load_pr_review_cache(
        &self,
        pr_number: u32,
        head_sha: &str,
    ) -> Result<Option<crate::app::pr_review::PrReview>> {
        pr_review_cache::load(&self.conn, pr_number, head_sha)
    }

    pub fn save_pr_review_cache(&self, review: &crate::app::pr_review::PrReview) -> Result<()> {
        pr_review_cache::save(&self.conn, review)
    }

    pub fn delete_pr_review_cache(&self, pr_number: u32, head_sha: &str) -> Result<()> {
        pr_review_cache::delete(&self.conn, pr_number, head_sha)
    }

    pub fn evict_stale_pr_review_cache(&self) -> Result<()> {
        pr_review_cache::evict_stale(&self.conn)
    }

    /// Every cached terminal (merged/closed) PR, keyed by `(repo, branch)`.
    /// Loaded once at startup to seed the dashboard badge before the first
    /// sweep runs.
    pub fn load_all_pr_terminal_state(
        &self,
    ) -> Result<std::collections::HashMap<(String, String), crate::github::TerminalPr>> {
        pr_terminal_state::load_all(&self.conn)
    }

    /// Persist one branch's terminal PR state. Called by the sweep on every
    /// positive lookup — cheap, since it never needs to happen again for that
    /// branch.
    pub fn save_pr_terminal_state(
        &self,
        repo: &str,
        branch: &str,
        pr: &crate::github::TerminalPr,
    ) -> Result<()> {
        pr_terminal_state::save(&self.conn, repo, branch, pr)
    }

    /// Remove the terminal PR cached for a deleted feature's repository and
    /// branch so a future feature can safely reuse the branch name.
    pub fn delete_pr_terminal_state(&self, repo: &str, branch: &str) -> Result<()> {
        pr_terminal_state::delete(&self.conn, repo, branch)
    }

    /// Local triage rows for `pr_number` as `comment_id -> TriageRow`,
    /// across every head SHA (triage survives a push).
    pub fn load_pr_comment_triage(
        &self,
        pr_number: u32,
    ) -> Result<std::collections::HashMap<u64, pr_comment_triage::TriageRow>> {
        pr_comment_triage::load(&self.conn, pr_number)
    }

    /// Upsert a comment's triage state/note. `batch_id` is sticky — `Some`
    /// stamps combined-batch membership, `None` leaves any existing membership
    /// in place (see [`pr_comment_triage::upsert`]).
    pub fn save_pr_comment_triage(
        &self,
        pr_number: u32,
        head_sha: &str,
        comment_id: u64,
        state: crate::app::pr_review::TriageState,
        note: Option<&str>,
        batch_id: Option<&str>,
    ) -> Result<()> {
        pr_comment_triage::upsert(
            &self.conn, pr_number, head_sha, comment_id, state, note, batch_id,
        )
    }

    /// Comment ids sharing `batch_id` in `pr_number` — the siblings of a
    /// combined-batch fix.
    pub fn pr_comment_triage_batch_siblings(
        &self,
        pr_number: u32,
        batch_id: &str,
    ) -> Result<Vec<u64>> {
        pr_comment_triage::batch_sibling_ids(&self.conn, pr_number, batch_id)
    }

    /// Persist the shared fix cost across a batch's sibling rows (first writer
    /// wins). Returns rows updated.
    pub fn set_pr_comment_batch_fix_cost(
        &self,
        pr_number: u32,
        batch_id: &str,
        cost: &str,
    ) -> Result<usize> {
        pr_comment_triage::set_batch_fix_cost(&self.conn, pr_number, batch_id, cost)
    }

    pub fn begin_pr_comment_reply_draft(
        &self,
        pr_number: u32,
        comment_id: u64,
        request_id: &str,
        base_head_sha: &str,
        provenance: Option<&str>,
    ) -> Result<()> {
        pr_comment_triage::begin_reply_draft(
            &self.conn,
            pr_number,
            comment_id,
            request_id,
            base_head_sha,
            provenance,
        )
    }

    pub fn snapshot_pr_comment_reply_draft(
        &self,
        pr_number: u32,
        comment_id: u64,
    ) -> Result<Option<pr_comment_triage::ReplyDraftSnapshot>> {
        pr_comment_triage::snapshot_reply_draft(&self.conn, pr_number, comment_id)
    }

    pub fn restore_pr_comment_reply_draft(
        &self,
        pr_number: u32,
        comment_id: u64,
        request_id: &str,
        prior: Option<&pr_comment_triage::ReplyDraftSnapshot>,
    ) -> Result<()> {
        pr_comment_triage::restore_reply_draft(&self.conn, pr_number, comment_id, request_id, prior)
    }

    pub fn capture_pr_comment_reply_draft(
        &self,
        pr_number: u32,
        comment_id: u64,
        request_id: &str,
        body: &str,
    ) -> Result<bool> {
        pr_comment_triage::capture_reply_draft(&self.conn, pr_number, comment_id, request_id, body)
    }

    #[cfg(test)]
    pub fn load_pr_comment_reply_draft(
        &self,
        pr_number: u32,
        comment_id: u64,
    ) -> Result<Option<String>> {
        Ok(
            pr_comment_triage::load_reply_draft(&self.conn, pr_number, comment_id)?
                .map(|row| row.body),
        )
    }

    pub fn load_pr_comment_reply_draft_row(
        &self,
        pr_number: u32,
        comment_id: u64,
    ) -> Result<Option<pr_comment_triage::ReplyDraftRow>> {
        pr_comment_triage::load_reply_draft(&self.conn, pr_number, comment_id)
    }

    pub fn clear_pr_comment_reply_draft(&self, pr_number: u32, comment_id: u64) -> Result<()> {
        pr_comment_triage::clear_reply_draft(&self.conn, pr_number, comment_id)
    }

    pub fn evict_stale_pr_comment_triage(&self) -> Result<()> {
        pr_comment_triage::evict_stale(&self.conn)
    }

    /// Cached AI-review findings for `(pr_number, head_sha)`, or `None` on miss.
    pub fn load_ai_review_cache(
        &self,
        pr_number: u32,
        head_sha: &str,
    ) -> Result<Option<crate::app::ai_review::AiReviewCacheEntry>> {
        ai_review_cache::load(&self.conn, pr_number, head_sha)
    }

    pub fn save_ai_review_cache(
        &self,
        pr_number: u32,
        head_sha: &str,
        entry: &crate::app::ai_review::AiReviewCacheEntry,
    ) -> Result<()> {
        ai_review_cache::save(&self.conn, pr_number, head_sha, entry)
    }

    pub fn evict_stale_ai_review_cache(&self) -> Result<()> {
        ai_review_cache::evict_stale(&self.conn)
    }

    pub fn append_log_entry(&self, entry: &crate::debug::LogEntry) -> Result<()> {
        debug_log::append(&self.conn, entry)
    }

    pub fn load_recent_log(&self, limit: usize) -> Result<Vec<crate::debug::LogEntry>> {
        debug_log::load_recent(&self.conn, limit)
    }

    #[allow(dead_code)] // exercised only by unit tests
    pub fn load_session_status(&self, session_id: &str) -> Result<Option<String>> {
        session_status::load(&self.conn, session_id)
    }

    /// Returns `(status_text, file_mtime_nanos)` for the cached entry.
    /// `file_mtime_nanos` is `None` when the row was written without a mtime
    /// (e.g. from an IPC push or the old schema).
    pub fn load_session_status_with_mtime(
        &self,
        session_id: &str,
    ) -> Result<Option<(String, Option<u64>)>> {
        session_status::load_with_mtime(&self.conn, session_id)
    }

    pub fn upsert_session_status(
        &self,
        session_id: &str,
        feature_id: &str,
        status_text: &str,
        file_mtime_nanos: Option<u64>,
    ) -> Result<()> {
        session_status::upsert(
            &self.conn,
            session_id,
            feature_id,
            status_text,
            file_mtime_nanos,
        )
    }

    pub fn delete_session_status(&self, session_id: &str) -> Result<()> {
        session_status::delete_session(&self.conn, session_id)
    }

    pub fn delete_feature_statuses(&self, feature_id: &str) -> Result<()> {
        session_status::delete_feature(&self.conn, feature_id)
    }
}

/// Editors AMF launched for a feature (see `db/editors.rs`), tracked so
/// stopping the feature can reclaim them.
impl AmfDb {
    #[allow(clippy::too_many_arguments)]
    pub fn record_launched_editor(
        &self,
        feature_id: &str,
        session_id: Option<&str>,
        kind: editors::EditorKind,
        pid: i64,
        worktree_path: &Path,
        dedicated: bool,
        command: &str,
    ) -> Result<editors::LaunchedEditor> {
        editors::record_launch(
            &self.conn,
            feature_id,
            session_id,
            kind,
            pid,
            worktree_path,
            dedicated,
            command,
        )
    }

    pub fn launched_editors_for_feature(
        &self,
        feature_id: &str,
    ) -> Result<Vec<editors::LaunchedEditor>> {
        editors::list_for_feature(&self.conn, feature_id)
    }

    pub fn all_launched_editors(&self) -> Result<Vec<editors::LaunchedEditor>> {
        editors::list_all(&self.conn)
    }

    pub fn set_launched_editor_owner(
        &self,
        id: &str,
        pid: i64,
        dedicated: bool,
        proc_started_at: &str,
    ) -> Result<()> {
        editors::set_owner(&self.conn, id, pid, dedicated, proc_started_at)
    }

    pub fn delete_launched_editor(&self, id: &str) -> Result<()> {
        editors::delete(&self.conn, id)
    }

    pub fn delete_launched_editors_for_feature(&self, feature_id: &str) -> Result<()> {
        editors::delete_for_feature(&self.conn, feature_id)
    }
}

/// Devices paired to the Remote Control companion app (see
/// `docs/backlog/remote-control-companion-app-plan.md`, Epic 2): pairing
/// mints them, the server's auth table is built from them, and the paired
/// devices view revokes them.
impl AmfDb {
    pub fn create_remote_device(
        &self,
        name: &str,
        token_hash: &str,
    ) -> Result<remote_devices::RemoteDevice> {
        remote_devices::create(&self.conn, name, token_hash)
    }

    #[cfg(test)]
    pub fn find_remote_device_by_id(
        &self,
        id: &str,
    ) -> Result<Option<remote_devices::RemoteDevice>> {
        remote_devices::find_by_id(&self.conn, id)
    }

    #[cfg(test)]
    pub fn find_remote_device_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<remote_devices::RemoteDevice>> {
        remote_devices::find_by_token_hash(&self.conn, token_hash)
    }

    pub fn list_remote_devices(&self) -> Result<Vec<remote_devices::RemoteDevice>> {
        remote_devices::list_all(&self.conn)
    }

    pub fn touch_remote_device_last_seen(&self, id: &str) -> Result<()> {
        remote_devices::touch_last_seen(&self.conn, id)
    }

    pub fn revoke_remote_device(&self, id: &str) -> Result<()> {
        remote_devices::revoke(&self.conn, id)
    }
}

/// Web Push state for the Remote Control PWA.
impl AmfDb {
    pub fn upsert_push_subscription(
        &self,
        subscription: &remote_push::PushSubscription,
    ) -> Result<()> {
        remote_push::upsert(&self.conn, subscription)
    }

    pub fn list_active_push_subscriptions(&self) -> Result<Vec<remote_push::PushSubscription>> {
        remote_push::list_active(&self.conn)
    }

    pub fn delete_push_subscription(&self, endpoint: &str) -> Result<()> {
        remote_push::delete(&self.conn, endpoint)
    }

    pub fn vapid_private_key(&self) -> Result<Option<String>> {
        remote_push::vapid_private_key(&self.conn)
    }

    pub fn claim_vapid_private_key(&self, key: &str) -> Result<String> {
        remote_push::claim_vapid_private_key(&self.conn, key)
    }
}

/// Scoped TODO list persistence (worktree / project / global).
#[allow(dead_code)]
impl AmfDb {
    /// The TODO list for `scope`, or `None` if that scope has no list yet.
    pub fn todo_list(&self, scope: &todos::TodoScope) -> Result<Option<todos::TodoList>> {
        todos::load_list(&self.conn, scope)
    }

    /// A TODO list by its own id, whatever scope it is in.
    pub fn todo_list_by_id(&self, list_id: &str) -> Result<Option<todos::TodoList>> {
        todos::load_list_by_id(&self.conn, list_id)
    }

    /// Return the scope's TODO list, creating one hosted by `feature_id` if
    /// none exists.
    pub fn load_or_create_todo_list(
        &self,
        scope: &todos::TodoScope,
        feature_id: Option<&str>,
    ) -> Result<todos::TodoList> {
        todos::load_or_create_list(&self.conn, scope, feature_id)
    }

    /// Create the scope's TODO list under `feature_id`; errors if one exists.
    pub fn create_todo_list(
        &self,
        scope: &todos::TodoScope,
        feature_id: Option<&str>,
    ) -> Result<todos::TodoList> {
        todos::create_list(&self.conn, scope, feature_id)
    }

    /// Move a TODO into another list, appending it there and keeping its links.
    pub fn move_todo(&self, todo_id: &str, target_list_id: &str) -> Result<()> {
        todos::move_todo(&self.conn, todo_id, target_list_id)
    }

    /// Copy a TODO into another list as an unstarted item.
    pub fn copy_todo(&self, todo_id: &str, target_list_id: &str) -> Result<Option<todos::Todo>> {
        todos::copy_todo(&self.conn, todo_id, target_list_id)
    }

    pub fn set_todo_carry_over(&self, list_id: &str, carry_over: Option<&str>) -> Result<()> {
        todos::set_carry_over(&self.conn, list_id, carry_over)
    }

    pub fn set_todo_list_host_feature(&self, list_id: &str, feature_id: &str) -> Result<()> {
        todos::set_host_feature(&self.conn, list_id, feature_id)
    }

    pub fn delete_todo_list(&self, list_id: &str) -> Result<()> {
        todos::delete_list(&self.conn, list_id)
    }

    /// Delete every list belonging to a project — its project-scoped list and
    /// each of its worktree lists — when the project is deleted.
    pub fn delete_todo_lists_for_project(&self, project_id: &str) -> Result<()> {
        todos::delete_lists_for_project(&self.conn, project_id)
    }

    /// Delete the worktree-scoped list at `workdir`, if any.
    pub fn delete_worktree_todo_list(&self, project_id: &str, workdir: &str) -> Result<()> {
        todos::delete_worktree_list(&self.conn, project_id, workdir)
    }

    pub fn todos(&self, list_id: &str) -> Result<Vec<todos::Todo>> {
        todos::list_todos(&self.conn, list_id)
    }

    /// Look up a single TODO by id without knowing which list currently
    /// holds it (it may have been moved/copied since the caller last saw it).
    pub fn find_todo_by_id(&self, todo_id: &str) -> Result<Option<todos::Todo>> {
        todos::find_todo_by_id(&self.conn, todo_id)
    }

    /// Resolve a TODO by its stable id together with the scope of the list
    /// that currently owns it.  This follows TODO moves automatically.
    pub fn resolve_todo_by_id(&self, todo_id: &str) -> Result<Option<todos::ResolvedTodo>> {
        todos::resolve_todo_by_id(&self.conn, todo_id)
    }

    pub fn add_todo(
        &self,
        list_id: &str,
        title: &str,
        body: Option<&str>,
        priority: todos::TodoPriority,
    ) -> Result<todos::Todo> {
        todos::add_todo(&self.conn, list_id, title, body, priority)
    }

    pub fn update_todo(&self, todo: &todos::Todo) -> Result<()> {
        todos::update_todo(&self.conn, todo)
    }

    pub fn update_todo_fields_if(
        &self,
        todo_id: &str,
        list_id: &str,
        base: &todos::TodoFields,
        new: &todos::TodoFields,
    ) -> Result<bool> {
        todos::update_todo_fields_if(&self.conn, todo_id, list_id, base, new)
    }

    pub fn set_todo_carry_over_if(
        &self,
        list_id: &str,
        base: Option<&str>,
        new: Option<&str>,
    ) -> Result<bool> {
        todos::set_carry_over_if(&self.conn, list_id, base, new)
    }

    pub fn delete_todo(&self, todo_id: &str) -> Result<()> {
        todos::delete_todo(&self.conn, todo_id)
    }

    pub fn clear_todo_linked_feature(&self, feature_id: &str) -> Result<()> {
        todos::clear_linked_feature(&self.conn, feature_id)
    }

    pub fn clear_todo_linked_feature_for_todo(&self, todo_id: &str) -> Result<()> {
        todos::clear_linked_feature_for_todo(&self.conn, todo_id)
    }

    /// Clear the link only while it still names `feature_id`.
    pub fn clear_todo_linked_feature_if(&self, todo_id: &str, feature_id: &str) -> Result<bool> {
        todos::clear_linked_feature_if(&self.conn, todo_id, feature_id)
    }

    pub fn set_todo_linked_feature(&self, todo_id: &str, feature_id: &str) -> Result<()> {
        todos::set_linked_feature(&self.conn, todo_id, feature_id)
    }

    pub fn set_todo_agent_session(&self, todo_id: &str, session_id: &str) -> Result<()> {
        todos::set_agent_session(&self.conn, todo_id, session_id)
    }

    pub fn clear_todo_agent_session(&self, todo_id: &str) -> Result<()> {
        todos::clear_agent_session(&self.conn, todo_id)
    }

    pub fn todo_agent_session_associations(&self) -> Result<Vec<(String, String)>> {
        todos::agent_session_associations(&self.conn)
    }

    pub fn clear_missing_todo_agent_sessions(&self) -> Result<usize> {
        todos::clear_missing_agent_sessions(&self.conn)
    }

    pub fn set_todo_work_state(&self, todo_id: &str, work: &todos::TodoWorkState) -> Result<()> {
        todos::set_work_state(&self.conn, todo_id, work)
    }

    pub fn reserve_todo_agent_launch(&self, todo_id: &str) -> Result<bool> {
        todos::reserve_agent_launch(&self.conn, todo_id)
    }

    pub fn associate_reserved_todo_agent_session(
        &self,
        todo_id: &str,
        session_id: &str,
    ) -> Result<bool> {
        todos::associate_reserved_agent_session(&self.conn, todo_id, session_id)
    }

    pub fn rollback_reserved_todo_agent_launch(
        &self,
        todo_id: &str,
        launched_session: Option<&str>,
    ) -> Result<bool> {
        todos::rollback_reserved_agent_launch(&self.conn, todo_id, launched_session)
    }

    pub fn reorder_todos(&self, ordered_ids: &[String]) -> Result<()> {
        todos::reorder_todos(&self.conn, ordered_ids)
    }
}

/// Learning Mode sessions and their anchored Q&A history (see
/// `docs/backlog/learning-mode-plan.md`). The overlay lands in later epics, so
/// parts of this are written before anything reads them.
#[allow(dead_code)]
impl AmfDb {
    /// The project's learning session, or `None` if it has never opened
    /// Learning Mode.
    pub fn learning_session(&self, project_id: &str) -> Result<Option<learning::LearningSession>> {
        learning::load_session(&self.conn, project_id)
    }

    /// Return the project's learning session, creating one hosted by
    /// `feature_id` if it has none.
    pub fn load_or_create_learning_session(
        &self,
        project_id: &str,
        feature_id: &str,
        title: &str,
        harness: &crate::project::AgentKind,
        level: learning::LearningLevel,
    ) -> Result<learning::LearningSession> {
        learning::load_or_create_session(&self.conn, project_id, feature_id, title, harness, level)
    }

    pub fn create_learning_session(
        &self,
        project_id: &str,
        feature_id: &str,
        title: &str,
        harness: &crate::project::AgentKind,
        level: learning::LearningLevel,
    ) -> Result<learning::LearningSession> {
        learning::create_session(&self.conn, project_id, feature_id, title, harness, level)
    }

    /// Persist a session's harness / level / onboarding flag.
    pub fn update_learning_session(&self, session: &learning::LearningSession) -> Result<()> {
        learning::update_session(&self.conn, session)
    }

    /// Persist the harness / level the user picked mid-session.
    pub fn set_learning_session_settings(
        &self,
        session_id: &str,
        harness: &crate::project::AgentKind,
        level: learning::LearningLevel,
    ) -> Result<()> {
        learning::set_session_settings(&self.conn, session_id, harness, level)
    }

    /// Whether the first-open help overlay has already been shown.
    pub fn learning_session_onboarding_seen(&self, session_id: &str) -> Result<bool> {
        learning::onboarding_seen(&self.conn, session_id)
    }

    pub fn set_learning_onboarding_seen(&self, session_id: &str) -> Result<()> {
        learning::set_onboarding_seen(&self.conn, session_id)
    }

    pub fn delete_learning_session(&self, session_id: &str) -> Result<()> {
        learning::delete_session(&self.conn, session_id)
    }

    /// Drop a deleted project's learning history, since there is no FK cascade
    /// from `projects`.
    pub fn delete_learning_sessions_for_project(&self, project_id: &str) -> Result<()> {
        learning::delete_sessions_for_project(&self.conn, project_id)
    }

    /// Run several Design Review writes as one `BEGIN IMMEDIATE` transaction,
    /// so a failure partway leaves nothing behind. `f` must not start its own.
    pub fn design_review_transaction<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let value = f(self)?;
        tx.commit()?;
        Ok(value)
    }

    /// Insert an ingested Design Review decision unless its uid is known.
    pub fn insert_design_decision_if_absent(
        &self,
        decision: &design_review::DesignDecision,
    ) -> Result<bool> {
        design_review::insert_decision_if_absent(&self.conn, decision)
    }

    pub fn design_decisions_for_feature(
        &self,
        feature_id: &str,
    ) -> Result<Vec<design_review::DesignDecision>> {
        design_review::list_decisions_for_feature(&self.conn, feature_id)
    }

    pub fn design_review_outbox_cursor(
        &self,
        feature_id: &str,
    ) -> Result<crate::design_review::outbox::OutboxCursor> {
        design_review::outbox_cursor(&self.conn, feature_id)
    }

    pub fn set_design_review_outbox_cursor(
        &self,
        project_id: &str,
        feature_id: &str,
        cursor: &crate::design_review::outbox::OutboxCursor,
    ) -> Result<()> {
        design_review::set_outbox_cursor(&self.conn, project_id, feature_id, cursor)
    }

    pub fn design_review_latest_round(
        &self,
        feature_id: &str,
    ) -> Result<Option<design_review::DesignReviewRound>> {
        design_review::latest_round(&self.conn, feature_id)
    }

    pub fn design_review_rounds(
        &self,
        feature_id: &str,
    ) -> Result<Vec<design_review::DesignReviewRound>> {
        design_review::rounds_for_feature(&self.conn, feature_id)
    }

    pub fn design_review_round(
        &self,
        round_id: &str,
    ) -> Result<Option<design_review::DesignReviewRound>> {
        design_review::round_by_id(&self.conn, round_id)
    }

    pub fn insert_design_review_round(
        &self,
        round: &design_review::DesignReviewRound,
    ) -> Result<()> {
        design_review::insert_round(&self.conn, round)
    }

    pub fn design_review_items(
        &self,
        round_id: &str,
    ) -> Result<Vec<design_review::DesignReviewItem>> {
        design_review::list_items(&self.conn, round_id)
    }

    pub fn insert_design_review_item(&self, item: &design_review::DesignReviewItem) -> Result<()> {
        design_review::insert_item(&self.conn, item)
    }

    pub fn update_design_review_item_layout(
        &self,
        item: &design_review::DesignReviewItem,
    ) -> Result<()> {
        design_review::update_item_layout(&self.conn, item)
    }

    pub fn set_design_review_item_state(
        &self,
        item_id: &str,
        state: &str,
        now: &str,
    ) -> Result<()> {
        design_review::set_item_state(&self.conn, item_id, state, now)
    }

    pub fn set_design_review_item_label(&self, item_id: &str, label: &str) -> Result<()> {
        design_review::set_item_label(&self.conn, item_id, label)
    }

    pub fn set_design_review_item_reply(
        &self,
        item_id: &str,
        kind: &str,
        reply: &str,
        now: &str,
    ) -> Result<()> {
        design_review::set_item_reply(&self.conn, item_id, kind, reply, now)
    }

    pub fn design_review_item_by_label(
        &self,
        feature_id: &str,
        label: &str,
    ) -> Result<Option<design_review::DesignReviewItem>> {
        design_review::find_item_by_label(&self.conn, feature_id, label)
    }

    pub fn design_review_round_verdict(&self, round_id: &str) -> Result<Option<String>> {
        design_review::round_verdict(&self.conn, round_id)
    }

    pub fn design_review_turn_exists(&self, turn_id: &str) -> Result<bool> {
        design_review::turn_exists(&self.conn, turn_id)
    }

    pub fn mark_design_decision_superseded(&self, feature_id: &str, seq: i64) -> Result<bool> {
        design_review::mark_decision_superseded(&self.conn, feature_id, seq)
    }

    pub fn accept_open_design_decisions(&self, feature_id: &str) -> Result<usize> {
        design_review::accept_open_decisions(&self.conn, feature_id)
    }

    pub fn finish_design_review_round(
        &self,
        round_id: &str,
        verdict: &str,
        brief: Option<&str>,
        destination: Option<&str>,
        now: &str,
    ) -> Result<()> {
        design_review::finish_round(&self.conn, round_id, verdict, brief, destination, now)
    }

    pub fn set_design_review_round_snapshot(
        &self,
        round_id: &str,
        head_commit: Option<&str>,
        diff_fingerprint: Option<&str>,
    ) -> Result<()> {
        design_review::set_round_snapshot(&self.conn, round_id, head_commit, diff_fingerprint)
    }

    pub fn design_review_round_finished_at(&self, round_id: &str) -> Result<Option<String>> {
        design_review::round_finished_at(&self.conn, round_id)
    }

    pub fn design_review_developer_reply_turns(
        &self,
        round_id: &str,
    ) -> Result<Vec<(String, String)>> {
        design_review::developer_reply_turns(&self.conn, round_id)
    }

    /// The item's thread with those of the items it was carried from.
    pub fn design_review_thread(&self, item_id: &str) -> Result<design_review::ThreadChain> {
        design_review::thread_chain(&self.conn, item_id)
    }

    pub fn design_review_turns(
        &self,
        item_id: &str,
    ) -> Result<Vec<design_review::DesignReviewTurn>> {
        design_review::list_turns(&self.conn, item_id)
    }

    pub fn append_design_review_turn(&self, turn: &design_review::DesignReviewTurn) -> Result<()> {
        design_review::append_turn(&self.conn, turn)
    }

    pub fn complete_design_review_turn(
        &self,
        turn_id: &str,
        body: &str,
        status: &str,
        usage_id: Option<i64>,
    ) -> Result<bool> {
        design_review::complete_turn(&self.conn, turn_id, body, status, usage_id)
    }

    pub fn fail_orphaned_design_review_presenter_turns(
        &self,
        feature_id: &str,
        live: &[&str],
        body: &str,
    ) -> Result<usize> {
        design_review::fail_orphaned_presenter_turns(&self.conn, feature_id, live, body)
    }

    pub fn design_review_item_exists(&self, item_id: &str) -> Result<bool> {
        design_review::item_exists(&self.conn, item_id)
    }

    /// The newest packet section artifact (by id) of `section`.
    pub fn latest_design_review_artifact(
        &self,
        feature_id: &str,
        section: &str,
    ) -> Result<Option<design_review::DesignReviewArtifact>> {
        design_review::latest_artifact(&self.conn, feature_id, section)
    }

    pub fn design_review_usage(
        &self,
        feature_id: &str,
    ) -> Result<Vec<crate::design_review::usage::UsageRow>> {
        design_review::list_usage(&self.conn, feature_id)
    }

    /// The cached packet section for exactly these inputs.
    pub fn design_review_artifact(
        &self,
        feature_id: &str,
        section: &str,
        input_hash: &str,
    ) -> Result<Option<design_review::Artifact>> {
        design_review::artifact(&self.conn, feature_id, section, input_hash)
    }

    pub fn design_review_artifact_by_id(&self, id: i64) -> Result<Option<design_review::Artifact>> {
        design_review::artifact_by_id(&self.conn, id)
    }

    pub fn insert_design_review_artifact(
        &self,
        artifact: &design_review::NewArtifact<'_>,
    ) -> Result<i64> {
        design_review::insert_artifact(&self.conn, artifact)
    }

    /// Append one Design Review ledger row; returns its id.
    pub fn insert_design_review_usage(
        &self,
        row: &crate::token_cost::ledger::LedgerRow,
        feature_id: &str,
        project_id: &str,
    ) -> Result<i64> {
        design_review::insert_usage(&self.conn, row, feature_id, project_id)
    }

    pub fn list_design_review_usage(
        &self,
        feature_id: &str,
    ) -> Result<Vec<design_review::UsageRecord>> {
        design_review::list_usage_records(&self.conn, feature_id)
    }

    /// Replace the feature's estimated capture rows with `rows`, in one
    /// transaction. Capture estimates are recomputed, so this is the ledger's
    /// one exception to append-only. Measured rows and every other phase are
    /// untouched.
    pub fn replace_design_review_capture_rows(
        &self,
        rows: &[crate::token_cost::ledger::LedgerRow],
        feature_id: &str,
        project_id: &str,
    ) -> Result<()> {
        self.design_review_transaction(|db| {
            design_review::delete_estimated_capture_usage(&db.conn, feature_id)?;
            for row in rows {
                design_review::insert_usage(&db.conn, row, feature_id, project_id)?;
            }
            Ok(())
        })
    }

    pub fn design_review_usage_record(
        &self,
        id: i64,
    ) -> Result<Option<design_review::UsageRecord>> {
        design_review::usage(&self.conn, id)
    }

    pub fn insert_design_review_window(
        &self,
        window: &design_review::DesignReviewWindow,
    ) -> Result<()> {
        design_review::insert_window(&self.conn, window)
    }

    pub fn open_design_review_windows(
        &self,
        feature_id: &str,
    ) -> Result<Vec<design_review::DesignReviewWindow>> {
        design_review::open_windows_for_feature(&self.conn, feature_id)
    }

    pub fn design_review_windows_for_feature(
        &self,
        feature_id: &str,
    ) -> Result<Vec<design_review::DesignReviewWindow>> {
        design_review::windows_for_feature(&self.conn, feature_id)
    }

    pub fn open_design_review_windows_for_session(
        &self,
        amf_session_id: &str,
    ) -> Result<Vec<design_review::DesignReviewWindow>> {
        design_review::open_windows_for_session(&self.conn, amf_session_id)
    }

    pub fn design_review_window(
        &self,
        id: &str,
    ) -> Result<Option<design_review::DesignReviewWindow>> {
        design_review::window_by_id(&self.conn, id)
    }

    pub fn append_design_review_window_claude_session(
        &self,
        id: &str,
        claude_session_id: &str,
    ) -> Result<()> {
        design_review::append_window_claude_session(&self.conn, id, claude_session_id)
    }

    /// Close a window that never reached the developer (`not-sent`): its
    /// pending turns fail with `body`, and each `(item id, state)` in
    /// `restore` gets that state back (stamped `closed_at`), in one
    /// transaction.
    pub fn abort_design_review_window(
        &self,
        window: &design_review::DesignReviewWindow,
        closed_at: chrono::DateTime<chrono::Utc>,
        body: &str,
        restore: &[(String, String)],
    ) -> Result<()> {
        self.design_review_transaction(|db| {
            design_review::close_window(&db.conn, &window.id, closed_at, "not-sent")?;
            design_review::fail_window_turns(&db.conn, &window.turn_ids, body)?;
            let now = closed_at.format("%Y-%m-%d %H:%M:%S%.3f").to_string();
            for (item_id, state) in restore {
                design_review::set_item_state(&db.conn, item_id, state, &now)?;
            }
            Ok(())
        })
    }

    /// Close a window with the ledger rows measured for it, in one
    /// transaction: insert every row, set `closed_at` and `close_reason`, and
    /// complete the window's pending turns (`done`, `usage_id` the first
    /// inserted row, body followed by `note`). Returns the inserted row ids,
    /// or `None` (nothing written) when the window was already closed.
    pub fn close_design_review_window(
        &self,
        window: &design_review::DesignReviewWindow,
        closed_at: chrono::DateTime<chrono::Utc>,
        reason: &str,
        rows: &[crate::token_cost::ledger::LedgerRow],
        note: &str,
    ) -> Result<Option<Vec<i64>>> {
        self.design_review_transaction(|db| {
            if !design_review::close_window(&db.conn, &window.id, closed_at, reason)? {
                return Ok(None);
            }
            let mut ids = Vec::with_capacity(rows.len());
            for row in rows {
                ids.push(design_review::insert_usage(
                    &db.conn,
                    row,
                    &window.feature_id,
                    &window.project_id,
                )?);
            }
            design_review::settle_window_turns(
                &db.conn,
                &window.turn_ids,
                "done",
                note,
                ids.first().copied(),
            )?;
            Ok(Some(ids))
        })
    }

    /// Archive the feature's current Design Review under `archive_key`
    /// ([`design_review::archive_review`]). Returns the decisions archived.
    pub fn archive_design_review(
        &self,
        feature_id: &str,
        archive_key: &str,
        closed_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<usize> {
        design_review::archive_review(&self.conn, feature_id, archive_key, closed_at)
    }

    /// Spend on the feature's archived reviews.
    pub fn design_review_archived_spend(
        &self,
        feature_id: &str,
    ) -> Result<crate::design_review::usage::EarlierSpend> {
        design_review::archived_spend(&self.conn, feature_id)
    }

    /// Whether the feature has an archived review (with `tag`, when given).
    pub fn design_review_has_archive(&self, feature_id: &str, tag: Option<&str>) -> Result<bool> {
        design_review::has_archived_review(&self.conn, feature_id, tag)
    }

    /// Drop a deleted project's Design Review history. Feature deletion keeps
    /// it: accepted decisions are project memory.
    pub fn delete_design_review_for_project(&self, project_id: &str) -> Result<()> {
        design_review::delete_for_project(&self.conn, project_id)
    }

    pub fn learning_qa(&self, session_id: &str) -> Result<Vec<learning::LearningQa>> {
        learning::list_qa(&self.conn, session_id)
    }

    pub fn upsert_learning_qa(&self, qa: &learning::LearningQa) -> Result<()> {
        learning::upsert_qa(&self.conn, qa)
    }

    /// Record a finished run against one row by id, without the whole row.
    pub fn finish_learning_qa(
        &self,
        qa_id: &str,
        answer: Option<&str>,
        status: crate::app::LearningQaStatus,
        error: Option<&str>,
    ) -> Result<bool> {
        learning::finish_qa(&self.conn, qa_id, answer, status, error)
    }

    /// Delete one Q&A row; its follow-up thread cascades away with it.
    pub fn delete_learning_qa(&self, qa_id: &str) -> Result<()> {
        learning::delete_qa(&self.conn, qa_id)
    }
}

/// Plan-interview drafts and accepted transcripts. The re-run pre-fill that
/// reads accepted transcripts is still ahead (see
/// `docs/backlog/plan-mode-interview-plan.md`, Epic 5), so part of this is
/// written but not yet read.
#[allow(dead_code)]
impl AmfDb {
    /// The feature's in-progress interview, if it has one to resume.
    pub fn plan_interview_draft(
        &self,
        feature_id: &str,
    ) -> Result<Option<plan_interviews::PlanInterviewRecord>> {
        plan_interviews::load(
            &self.conn,
            feature_id,
            plan_interviews::PlanInterviewStage::Draft,
        )
    }

    /// The interview behind the feature's last accepted plan, used to pre-fill
    /// a re-run.
    pub fn plan_interview_final(
        &self,
        feature_id: &str,
    ) -> Result<Option<plan_interviews::PlanInterviewRecord>> {
        plan_interviews::load(
            &self.conn,
            feature_id,
            plan_interviews::PlanInterviewStage::Final,
        )
    }

    /// Insert or overwrite the interview at `record.stage`.
    pub fn save_plan_interview(&self, record: &plan_interviews::PlanInterviewRecord) -> Result<()> {
        plan_interviews::save(&self.conn, record)
    }

    /// Export durable preflight lifecycle data for quality and cost analysis.
    pub fn export_plan_preflight_evaluation(&self, feature_id: &str) -> Result<String> {
        plan_interviews::export_preflight_evaluation(&self.conn, feature_id)
    }

    /// Promote the draft filed under `draft_feature_id` to the accepted
    /// transcript of `final_feature_id`. `false` when there was no draft to
    /// promote. The keys differ only for a feature-creation interview, whose
    /// draft predates the feature id it is finalized under.
    pub fn finalize_plan_interview_draft(
        &self,
        draft_feature_id: &str,
        final_feature_id: &str,
        plan: &str,
    ) -> Result<bool> {
        plan_interviews::finalize_draft(&self.conn, draft_feature_id, final_feature_id, plan)
    }

    /// Discard the feature's in-progress interview, keeping any accepted
    /// transcript.
    pub fn delete_plan_interview_draft(&self, feature_id: &str) -> Result<()> {
        plan_interviews::delete(
            &self.conn,
            feature_id,
            plan_interviews::PlanInterviewStage::Draft,
        )
    }

    /// Drop both stages when the feature is deleted; there is no FK cascade.
    pub fn delete_plan_interviews_for_feature(&self, feature_id: &str) -> Result<()> {
        plan_interviews::delete_for_feature(&self.conn, feature_id)
    }

    #[cfg(test)]
    fn count_plan_interviews(&self, feature_id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM plan_interviews WHERE feature_id = ?1",
            rusqlite::params![feature_id],
            |row| row.get(0),
        )?)
    }
}

/// PR Triage "Investigate" findings: a read-only headless investigation of one
/// review comment, persisted per `(project id, PR#, comment id)` and reloaded
/// with the triage overlay. The persistence layer lands ahead of its UI
/// consumers (later `AMF_PLAN.md` tasks), so this is allowed to be unused for
/// now — mirroring the todo / learning blocks above.
#[allow(dead_code)]
impl AmfDb {
    /// Every persisted investigation for one PR in one project, oldest first.
    pub fn load_pr_investigations(
        &self,
        project_id: &str,
        pr_number: u32,
    ) -> Result<Vec<pr_investigations::PrInvestigation>> {
        pr_investigations::load_by_pr(&self.conn, project_id, pr_number)
    }

    /// Insert or update one investigation, keyed by `(project_id, PR#, comment id)`.
    pub fn upsert_pr_investigation(&self, inv: &pr_investigations::PrInvestigation) -> Result<()> {
        pr_investigations::upsert(&self.conn, inv)
    }

    /// Record a finished run against one investigation by key (for a run that
    /// outlived the overlay). Returns whether a row matched.
    pub fn finish_pr_investigation(
        &self,
        project_id: &str,
        pr_number: u32,
        comment_id: u64,
        answer: Option<&str>,
        status: pr_investigations::PrInvestigationStatus,
        error: Option<&str>,
    ) -> Result<bool> {
        pr_investigations::finish(
            &self.conn, project_id, pr_number, comment_id, answer, status, error,
        )
    }

    /// Set just the status of one investigation (the `dismiss` action).
    pub fn set_pr_investigation_status(
        &self,
        project_id: &str,
        pr_number: u32,
        comment_id: u64,
        status: pr_investigations::PrInvestigationStatus,
    ) -> Result<bool> {
        pr_investigations::set_status(&self.conn, project_id, pr_number, comment_id, status)
    }

    pub fn delete_pr_investigation(
        &self,
        project_id: &str,
        pr_number: u32,
        comment_id: u64,
    ) -> Result<()> {
        pr_investigations::delete(&self.conn, project_id, pr_number, comment_id)
    }

    /// Drop every investigation for a project (called on project deletion —
    /// there is no FK cascade).
    pub fn delete_pr_investigations_for_project(&self, project_id: &str) -> Result<()> {
        pr_investigations::delete_for_project(&self.conn, project_id)
    }
}

/// Feature- and global-scope headless prompt overrides (see
/// `db/prompt_overrides.rs`). Project scope is an `amf.json` `prompt_overrides`
/// map, resolved in `src/prompts/`, not here.
#[allow(dead_code)]
impl AmfDb {
    /// Every persisted feature/global prompt override.
    pub fn prompt_overrides(&self) -> Result<Vec<prompt_overrides::PromptOverride>> {
        prompt_overrides::load_all(&self.conn)
    }

    /// Load the persisted overrides into an editable in-memory view.
    pub fn load_prompt_overrides(&self) -> Result<prompt_overrides::PromptOverrides> {
        prompt_overrides::PromptOverrides::load(Some(&self.conn))
    }

    /// Insert or replace one override; the template is stored verbatim.
    pub fn upsert_prompt_override(
        &self,
        prompt_id: &str,
        scope: &prompt_overrides::OverrideScope,
        harness: Option<&crate::project::AgentKind>,
        template: &str,
    ) -> Result<()> {
        prompt_overrides::upsert(&self.conn, prompt_id, scope, harness, template)
    }

    /// Delete one override; `true` if a row was removed.
    pub fn delete_prompt_override(
        &self,
        prompt_id: &str,
        scope: &prompt_overrides::OverrideScope,
        harness: Option<&crate::project::AgentKind>,
    ) -> Result<bool> {
        prompt_overrides::delete(&self.conn, prompt_id, scope, harness)
    }

    /// Drop every feature-scope override for a checkout being deleted.
    pub fn delete_prompt_overrides_for_workdir(&self, workdir: &str) -> Result<()> {
        prompt_overrides::delete_for_workdir(&self.conn, workdir)
    }
}

fn seed_from_json(db_path: &Path, extra_candidates: Vec<PathBuf>) {
    let mut json_candidates: Vec<PathBuf> = vec![
        db_path
            .parent()
            .map(|p| p.join("projects.json"))
            .unwrap_or_default(),
        dirs::config_dir()
            .unwrap_or_default()
            .join("amf")
            .join("projects.json"),
        dirs::config_dir()
            .unwrap_or_default()
            .join("claude-super-vibeless")
            .join("projects.json"),
    ];
    json_candidates.splice(0..0, extra_candidates);

    for json_path in json_candidates {
        if json_path.exists() {
            if let Ok(store) = crate::project::ProjectStore::load(&json_path)
                && let Ok(db) = AmfDb::open(db_path)
            {
                let _ = db.save_store(&store);
            }
            return;
        }
    }
}

fn load_legacy_worktree_store() -> Option<crate::project::ProjectStore> {
    let current_dir = env::current_dir().ok()?;
    if !WorktreeManager::is_worktree(&current_dir) {
        return None;
    }

    let root = WorktreeManager::repo_root(&current_dir).ok()?;
    let db_path = root.join(".amf").join("amf.db");
    let json_path = root.join(".amf").join("projects.json");

    let mut merged: Option<crate::project::ProjectStore> = None;

    if json_path.exists()
        && let Ok(store) = crate::project::ProjectStore::load(&json_path)
    {
        merged = Some(store);
    }

    if db_path.exists()
        && let Ok(source_db) = AmfDb::open(&db_path)
        && let Ok(store) = source_db.load_store()
    {
        match &mut merged {
            Some(existing) => existing.merge_from(store),
            None => merged = Some(store),
        }
    }

    merged
}

#[cfg(test)]
mod read_only_tests {
    use super::*;

    /// `amf doctor` promises to change nothing, so its handle must not create
    /// the database, migrate it, or switch its journal mode.
    #[test]
    fn a_read_only_handle_refuses_to_create_the_database() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("missing").join("amf.db");

        assert!(AmfDb::open_read_only(&path).is_err());
        assert!(!path.exists(), "doctor must not create the database");
        assert!(
            !path.parent().unwrap().exists(),
            "doctor must not create ~/.config/amf either"
        );
    }

    #[test]
    fn a_read_only_handle_neither_migrates_nor_writes() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        // A database at an older schema: opening it normally would upgrade it
        // out from under whatever AMF version the user is still running.
        {
            let conn = Connection::open(tmp.path()).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL, description TEXT NOT NULL);
                 INSERT INTO schema_version VALUES (3, datetime('now'), 'seed');",
            )
            .unwrap();
        }

        let db = AmfDb::open_read_only(tmp.path()).unwrap();
        let version: i64 = db
            .conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 3, "the schema must be left exactly as it was");

        assert!(
            db.conn
                .execute("INSERT INTO schema_version VALUES (99, 'now', 'x')", [])
                .is_err(),
            "query_only must reject writes"
        );

        let journal: String = db
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_ne!(
            journal.to_lowercase(),
            "wal",
            "the journal mode must not be switched by a read"
        );
    }

    /// The subtle half: a read-write handle that runs no statement at all still
    /// rewrites the database, because closing the last connection to a WAL
    /// database checkpoints the log into the main file. Only a genuinely
    /// read-only handle leaves the bytes alone.
    #[test]
    fn reading_a_wal_database_leaves_its_bytes_untouched() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("amf.db");

        // A writer left open, so the log is still un-checkpointed while the
        // read happens — the state `amf doctor` finds while AMF is running.
        let writer = AmfDb::open(&path).unwrap();
        writer
            .save_store(&crate::project::ProjectStore::empty())
            .unwrap();
        assert!(
            path.with_extension("db-wal").exists(),
            "expected an un-checkpointed write-ahead log"
        );
        let before = std::fs::read(&path).unwrap();

        {
            let reader = AmfDb::open_read_only(&path).unwrap();
            reader.load_store().unwrap();
        }

        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "the read must not checkpoint the log into the database file"
        );
        drop(writer);
    }
}
