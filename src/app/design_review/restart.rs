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

    /// Archive the current review and reopen the room on a fresh one.
    ///
    /// Order: close the room (stops the packet), ingest the outbox so lines
    /// written since the last turn are archived with the rest, archive in one
    /// transaction, reset the outbox so the agent numbers from Decision 1,
    /// then insert round 1 based at the current HEAD and reopen through the
    /// ordinary background open. A failed archive changes nothing.
    pub fn design_review_confirm_restart(&mut self) {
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
        let target = self.store.projects.iter().enumerate().find_map(|(pi, p)| {
            p.features
                .iter()
                .position(|f| f.id == feature_id)
                .map(|fi| (pi, fi, p.id.clone()))
        });
        let Some((pi, fi, project_id)) = target else {
            self.design_review_cancel_restart();
            self.push_toast_warning("This feature no longer exists");
            return;
        };

        self.close_design_review();
        self.ingest_design_review_outbox(pi, fi);
        let head = git_head(&workdir);
        let now = crate::db::learning::now_timestamp();
        let key = archive_key(&feature_id, &tag, &now);
        let Some(db) = self.db.as_ref() else {
            return;
        };
        let archived = match db.archive_design_review(&feature_id, &key, Utc::now()) {
            Ok(count) => count,
            Err(err) => {
                self.log_error(
                    "design-review",
                    format!("cannot archive the review: {err:#}"),
                );
                self.push_toast_error("Could not start a new review; see the debug log");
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
        if let Err(err) = db.insert_design_review_round(&round) {
            // The archive stands; the next open creates round 1 on the
            // automatic base.
            self.log_warn(
                "design-review",
                format!("cannot store the new round: {err:#}"),
            );
        }
        if let Err(err) = outbox::reset(&workdir) {
            // Ingest ignores the old lines (their uids are archived), but the
            // CLI keeps numbering after them.
            self.log_warn("design-review", format!("cannot reset the outbox: {err:#}"));
        }
        self.log_info(
            "design-review",
            format!("archived the review of {feature_id} as {key} ({archived} decisions)"),
        );
        self.push_toast_info(format!(
            "New review started; {archived} decision{} archived",
            if archived == 1 { "" } else { "s" }
        ));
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
