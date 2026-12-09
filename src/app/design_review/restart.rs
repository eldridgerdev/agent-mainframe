//! "Start a new review" (`N` in the room): archive the feature's current
//! review and begin again from the current HEAD, so the next piece of work on
//! the same feature gets a fresh agenda. Offered by the room when the
//! feature's pull request was merged after the review began.
//!
//! Archiving moves the rows to an archive key
//! ([`crate::db::design_review::archive_review`]) rather than deleting them.
//! Nothing here asks the agent: the decision log stays write-only.

use chrono::{DateTime, NaiveDateTime, Utc};

use super::super::{App, AppMode};
use crate::db::design_review::{DesignReviewRound, archive_key};
use crate::design_review::outbox;
use crate::github::TerminalPrState;

/// The archive tag for a review archived because pull request `number` was
/// merged.
pub(crate) fn merged_tag(number: u32) -> String {
    format!("pr{number}")
}

/// Whether a review whose first round began at `round_created` (the
/// database's `%Y-%m-%d %H:%M:%S%.3f` UTC) predates a merge at `merged_at`
/// (GitHub's RFC 3339). Unknown when either does not parse: the offer is
/// shown, since starting a new review is always confirmed first.
pub(crate) fn began_before_merge(round_created: &str, merged_at: &str) -> bool {
    let created = NaiveDateTime::parse_from_str(round_created, "%Y-%m-%d %H:%M:%S%.f")
        .map(|naive| naive.and_utc());
    let merged = DateTime::parse_from_rfc3339(merged_at).map(|at| at.with_timezone(&Utc));
    match (created, merged) {
        (Ok(created), Ok(merged)) => created < merged,
        _ => true,
    }
}

impl App {
    /// The merged pull request to offer a new review for: the feature's PR
    /// is merged, the current review began before the merge, and no review
    /// was archived for that PR yet.
    pub(crate) fn design_review_merged_offer(&self, feature_id: &str) -> Option<u32> {
        let pr = self.terminal_pr_for_feature(feature_id)?;
        if pr.state != TerminalPrState::Merged {
            return None;
        }
        let db = self.db.as_ref()?;
        if db
            .design_review_has_archive(feature_id, Some(&merged_tag(pr.number)))
            .unwrap_or(true)
        {
            return None;
        }
        let first = db
            .design_review_rounds(feature_id)
            .ok()?
            .into_iter()
            .find(|round| round.round == 1)?;
        began_before_merge(&first.created_at, &pr.at).then_some(pr.number)
    }

    /// `N`: ask to start a new review.
    pub fn design_review_begin_restart(&mut self) {
        if let Some(room) = self.design_review_room_mut() {
            room.input = None;
            room.restart_confirm = true;
        }
    }

    pub fn design_review_cancel_restart(&mut self) {
        if let Some(room) = self.design_review_room_mut() {
            room.restart_confirm = false;
        }
    }

    /// `y` on the confirm: start a new review. The packet stops at once (no
    /// new runs start); when calls are still in flight the room waits for
    /// them ([`Self::design_review_restart_if_idle`]), so their ledger rows,
    /// presenter answers and developer windows land in the review they were
    /// made for, before it is archived.
    pub fn design_review_confirm_restart(&mut self) {
        let Some(room) = self.design_review_room_mut() else {
            return;
        };
        room.restart_confirm = false;
        let feature_id = room.feature_id.clone();
        if self.db.is_none() {
            self.push_toast_error("Could not start a new review: no database");
            return;
        }
        self.cancel_design_review_packet(&feature_id);
        self.design_review_packet.developer.cancel_pricing();
        if self.design_review_packet.pending() {
            if let Some(room) = self.design_review_room_mut() {
                room.restart_waiting = true;
            }
            self.log_info(
                "design-review",
                format!("new review of {feature_id} waits for the calls in flight"),
            );
            return;
        }
        self.design_review_restart_now();
    }

    /// Esc while waiting: keep this review and prepare its packet again.
    pub fn design_review_cancel_restart_wait(&mut self) {
        self.design_review_resume_room();
    }

    /// From the poll path: start the confirmed new review once nothing is
    /// left in flight. Returns whether it started.
    pub(crate) fn design_review_restart_if_idle(&mut self) -> bool {
        let waiting = matches!(&self.mode, AppMode::DesignReview(room) if room.restart_waiting);
        if !waiting || self.design_review_packet.pending() {
            return false;
        }
        self.design_review_restart_now();
        true
    }

    /// Leave the room as it was before the confirm: stop waiting and prepare
    /// the packet the confirm stopped.
    fn design_review_resume_room(&mut self) {
        let Some(room) = self.design_review_room_mut() else {
            return;
        };
        room.restart_waiting = false;
        let feature_id = room.feature_id.clone();
        let round = room.round;
        if let Some((pi, fi)) = self.feature_position(&feature_id) {
            self.request_design_review_packet(pi, fi, round);
        }
    }

    fn feature_position(&self, feature_id: &str) -> Option<(usize, usize)> {
        self.store.projects.iter().enumerate().find_map(|(pi, p)| {
            p.features
                .iter()
                .position(|f| f.id == feature_id)
                .map(|fi| (pi, fi))
        })
    }

    /// Archive the current review and reopen the room on a fresh one.
    ///
    /// Order: move the outbox aside in one rename (the agent's next line
    /// starts a new outbox, numbered from Decision 1, so no line can fall
    /// between ingest and reset), ingest the aside file so lines written
    /// since the last turn are archived with the rest, archive in one
    /// transaction, insert round 1 based at the current HEAD, and reopen
    /// through the ordinary background open. When the outbox cannot be moved
    /// or the archive fails, the outbox is put back and the room stays open
    /// on the current review.
    fn design_review_restart_now(&mut self) {
        let AppMode::DesignReview(room) = &self.mode else {
            return;
        };
        let feature_id = room.feature_id.clone();
        let workdir = room.workdir.clone();
        let tag = room
            .merged_pr
            .or_else(|| {
                // `N` without the banner still settles a merge it predates.
                self.design_review_merged_offer(&feature_id)
            })
            .map_or_else(|| "manual".to_string(), merged_tag);
        let Some((pi, fi)) = self.feature_position(&feature_id) else {
            self.close_design_review();
            self.push_toast_warning("This feature no longer exists");
            return;
        };
        let project_id = self.store.projects[pi].id.clone();

        let moved = match outbox::set_aside(&workdir) {
            Ok(moved) => moved,
            Err(err) => {
                self.log_error(
                    "design-review",
                    format!("cannot start a new review: {err:#}"),
                );
                self.push_toast_error("Could not start a new review; see the debug log");
                self.design_review_resume_room();
                return;
            }
        };
        if moved {
            self.ingest_design_review_outbox_file(pi, fi, Some(outbox::aside_path(&workdir)));
        }
        let head = git_head(&workdir);
        let now = crate::db::learning::now_timestamp();
        let key = archive_key(&feature_id, &tag, &now);
        let archived = match self.db.as_ref().map_or_else(
            || Err(anyhow::anyhow!("no database")),
            |db| db.archive_design_review(&feature_id, &key, Utc::now()),
        ) {
            Ok(count) => count,
            Err(err) => {
                self.log_error(
                    "design-review",
                    format!("cannot archive the review: {err:#}"),
                );
                if moved && let Err(err) = outbox::restore_aside(&workdir) {
                    self.log_warn("design-review", format!("{err:#}"));
                }
                self.push_toast_error("Could not start a new review; see the debug log");
                self.design_review_resume_room();
                return;
            }
        };
        let round = DesignReviewRound {
            id: uuid::Uuid::new_v4().to_string(),
            feature_id: feature_id.clone(),
            project_id,
            round: 1,
            base_commit: head.clone(),
            head_commit: head,
            diff_fingerprint: None,
            verdict: None,
            created_at: now,
        };
        if let Some(db) = self.db.as_ref()
            && let Err(err) = db.insert_design_review_round(&round)
        {
            // The archive stands; the next open creates round 1 on the
            // automatic base.
            self.log_warn(
                "design-review",
                format!("cannot store the new round: {err:#}"),
            );
        }
        if let Err(err) = outbox::remove_aside(&workdir) {
            // Harmless: nothing reads the aside file outside a restart.
            self.log_warn("design-review", format!("{err:#}"));
        }
        self.log_info(
            "design-review",
            format!("archived the review of {feature_id} as {key} ({archived} decisions)"),
        );
        self.push_toast_info(format!(
            "New review started; {archived} decision{} archived",
            if archived == 1 { "" } else { "s" }
        ));
        self.close_design_review();
        self.open_design_review_from_view();
    }
}

/// `git rev-parse HEAD` in `workdir`; `None` when git cannot answer.
fn git_head(workdir: &std::path::Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .ok()?;
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !head.is_empty()).then_some(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_begun_before_the_merge_is_offered_a_restart() {
        assert!(began_before_merge(
            "2026-12-01 10:00:00.000",
            "2026-12-02T09:00:00Z"
        ));
        assert!(!began_before_merge(
            "2026-12-03 10:00:00.000",
            "2026-12-02T09:00:00Z"
        ));
        assert!(began_before_merge("garbage", "2026-12-02T09:00:00Z"));
        assert_eq!(merged_tag(12), "pr12");
    }
}
