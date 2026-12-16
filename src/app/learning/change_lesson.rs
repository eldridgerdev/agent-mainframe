//! The evidence a "learn this change" lesson is asked against.
//!
//! The lesson runs through the read-only harness, which can read files but
//! cannot run git, so the agent has no way to see what the code looked like
//! before. This module turns the branch snapshot into a plain-text summary —
//! base, changed files, the plan and recorded decisions, then a capped diff —
//! that is captured onto the question row like any other selection. A
//! follow-up reuses the capture, so it argues from the same evidence.
//!
//! Pure: no App, no disk, no git. The caller gathers the inputs.

use crate::diff::{DiffFile, DiffFileStatus};

/// Diff lines carried per file before the rest is summarised as a count.
pub(crate) const CHANGE_DIFF_LINES_PER_FILE: usize = 120;

/// Diff lines carried across the whole summary.
pub(crate) const CHANGE_DIFF_LINES_TOTAL: usize = 600;

/// Changed files named individually; any beyond are counted.
pub(crate) const CHANGE_FILES_LISTED: usize = 200;

/// Recorded decisions named individually; any beyond are counted.
pub(crate) const CHANGE_DECISIONS_LISTED: usize = 20;

/// Upper bound on the summary as it appears in the prompt. Above the parts'
/// own caps so it never truncates a summary built here, but it keeps a stored
/// row from an older build bounded too.
pub(crate) const MAX_CHANGE_SUMMARY_LINES: usize = 1_200;

/// The question the lesson previews. Editable before it is sent.
pub(crate) const CHANGE_LESSON: &str = "Teach me what this branch changed. Pick one behavior a user would notice, compare it before and after, trace how it is implemented and point me to a test that checks it. Then ask me where I would look if it broke.";

/// A Decision Log entry, reduced to what a lesson can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedDecision {
    pub seq: i64,
    pub title: String,
    pub why: String,
    pub rejected: Vec<String>,
    /// `open`, `accepted` or `superseded`.
    pub status: String,
}

/// What [`change_summary`] is built from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ChangeSources<'a> {
    pub branch: &'a str,
    pub base_ref: &'a str,
    /// No base branch resolved: the diff is uncommitted work against `HEAD`.
    pub no_base_branch: bool,
    pub files: &'a [DiffFile],
    /// Repo-relative path of the feature's plan, when one exists.
    pub plan_path: Option<&'a str>,
    pub decisions: &'a [RecordedDecision],
}

/// The summary captured as a change lesson's evidence. `None` when there is
/// nothing changed to teach.
pub(crate) fn change_summary(src: ChangeSources<'_>) -> Option<String> {
    if src.files.is_empty() {
        return None;
    }
    let mut out = String::new();
    if src.no_base_branch {
        out.push_str(&format!(
            "Branch: {} — no base branch was found, so this is the uncommitted work \
             against HEAD.\n",
            src.branch
        ));
    } else {
        out.push_str(&format!(
            "Branch: {}, compared with {}.\n",
            src.branch, src.base_ref
        ));
    }

    let additions: usize = src.files.iter().map(|f| f.additions).sum();
    let deletions: usize = src.files.iter().map(|f| f.deletions).sum();
    out.push_str(&format!(
        "\nChanged files ({}, +{additions} −{deletions}):\n",
        src.files.len()
    ));
    for file in src.files.iter().take(CHANGE_FILES_LISTED) {
        let renamed = match (&file.old_path, &file.status) {
            (Some(old), DiffFileStatus::Renamed) => format!(" (from {old})"),
            _ => String::new(),
        };
        out.push_str(&format!(
            "  {:<9} {}{renamed} (+{} −{})\n",
            status_word(&file.status),
            file.path,
            file.additions,
            file.deletions
        ));
    }
    if src.files.len() > CHANGE_FILES_LISTED {
        out.push_str(&format!(
            "  … {} more files not listed\n",
            src.files.len() - CHANGE_FILES_LISTED
        ));
    }

    out.push('\n');
    match src.plan_path {
        Some(path) => out.push_str(&format!(
            "Plan: {path} records what this work set out to do. Read it for the \
             intended behavior.\n"
        )),
        None => out.push_str("Plan: no plan file was found for this feature.\n"),
    }

    let live: Vec<&RecordedDecision> = src
        .decisions
        .iter()
        .filter(|d| d.status != "superseded")
        .collect();
    if live.is_empty() {
        out.push_str("Recorded decisions: none were recorded for this feature.\n");
    } else {
        out.push_str("Recorded decisions (written by the agent while it worked):\n");
        for d in live.iter().take(CHANGE_DECISIONS_LISTED) {
            out.push_str(&format!(
                "  Decision {} [{}]: {} — {}\n",
                d.seq,
                d.status,
                one_line(&d.title),
                one_line(&d.why)
            ));
            if !d.rejected.is_empty() {
                let rejected: Vec<String> = d.rejected.iter().map(|r| one_line(r)).collect();
                out.push_str(&format!("    Rejected: {}\n", rejected.join("; ")));
            }
        }
        if live.len() > CHANGE_DECISIONS_LISTED {
            out.push_str(&format!(
                "  … {} more decisions not listed\n",
                live.len() - CHANGE_DECISIONS_LISTED
            ));
        }
    }

    out.push_str("\n--- Diff (before → after) ---\n");
    let mut budget = CHANGE_DIFF_LINES_TOTAL;
    let mut omitted_files = 0usize;
    for file in src.files {
        if budget == 0 {
            omitted_files += 1;
            continue;
        }
        out.push_str(&format!("### {}\n", file.path));
        if file.is_binary {
            out.push_str("(binary file — no text diff)\n");
            continue;
        }
        let body: Vec<&str> = file
            .hunks
            .iter()
            .flat_map(|h| std::iter::once(h.header.as_str()).chain(h.lines.iter().map(line_text)))
            .collect();
        if body.is_empty() {
            out.push_str("(no line changes — mode or rename only)\n");
            continue;
        }
        let take = body.len().min(CHANGE_DIFF_LINES_PER_FILE).min(budget);
        for line in &body[..take] {
            out.push_str(line);
            out.push('\n');
        }
        budget -= take;
        if body.len() > take {
            out.push_str(&format!(
                "… {} more diff lines in this file not shown\n",
                body.len() - take
            ));
        }
    }
    if omitted_files > 0 {
        out.push_str(&format!(
            "… diffs for {omitted_files} more files not shown — read the files directly\n"
        ));
    }
    Some(out.trim_end().to_string())
}

fn line_text(line: &crate::diff::DiffLine) -> &str {
    line.text.as_str()
}

fn status_word(status: &DiffFileStatus) -> &'static str {
    match status {
        DiffFileStatus::Added => "added",
        DiffFileStatus::Deleted => "deleted",
        DiffFileStatus::Renamed => "renamed",
        DiffFileStatus::Untracked => "new",
        _ => "modified",
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(patch: &str) -> Vec<DiffFile> {
        crate::diff::parse_unified_diff(patch).unwrap()
    }

    const PATCH: &str = "diff --git a/src/reset.rs b/src/reset.rs
index 1111111..2222222 100644
--- a/src/reset.rs
+++ b/src/reset.rs
@@ -1,2 +1,3 @@
 fn reset() {
-    send();
+    store_token();
+    send();
 }
";

    fn decision(seq: i64, title: &str, status: &str) -> RecordedDecision {
        RecordedDecision {
            seq,
            title: title.into(),
            why: "links must\n expire".into(),
            rejected: vec!["no expiry".into()],
            status: status.into(),
        }
    }

    fn sources<'a>(
        files: &'a [DiffFile],
        decisions: &'a [RecordedDecision],
        plan: Option<&'a str>,
    ) -> ChangeSources<'a> {
        ChangeSources {
            branch: "reset-links",
            base_ref: "origin/main",
            no_base_branch: false,
            files,
            plan_path: plan,
            decisions,
        }
    }

    #[test]
    fn nothing_changed_means_no_lesson() {
        assert_eq!(change_summary(sources(&[], &[], None)), None);
    }

    #[test]
    fn the_summary_names_the_base_files_records_and_diff() {
        let files = files(PATCH);
        let decisions = [
            decision(1, "Store reset tokens", "accepted"),
            decision(2, "Old idea", "superseded"),
        ];
        let text = change_summary(sources(&files, &decisions, Some("AMF_PLAN.md"))).unwrap();
        assert!(
            text.contains("reset-links, compared with origin/main"),
            "{text}"
        );
        assert!(text.contains("modified  src/reset.rs (+2 −1)"), "{text}");
        assert!(text.contains("Plan: AMF_PLAN.md"), "{text}");
        // Recorded reasoning arrives labelled, on one line, rejected options
        // included; a superseded decision is not evidence any more.
        assert!(
            text.contains("Decision 1 [accepted]: Store reset tokens — links must expire"),
            "{text}"
        );
        assert!(text.contains("Rejected: no expiry"), "{text}");
        assert!(!text.contains("Old idea"), "{text}");
        assert!(text.contains("+    store_token();"), "{text}");
        assert!(text.contains("-    send();"), "{text}");
    }

    #[test]
    fn missing_plan_and_decisions_are_stated_not_omitted() {
        let files = files(PATCH);
        let text = change_summary(sources(&files, &[], None)).unwrap();
        assert!(text.contains("no plan file was found"), "{text}");
        assert!(text.contains("none were recorded"), "{text}");
    }

    #[test]
    fn a_base_less_repo_says_the_diff_is_uncommitted_work() {
        let files = files(PATCH);
        let mut src = sources(&files, &[], None);
        src.no_base_branch = true;
        let text = change_summary(src).unwrap();
        assert!(text.contains("uncommitted work against HEAD"), "{text}");
    }

    #[test]
    fn long_diffs_are_capped_and_say_so() {
        let body: String = (0..CHANGE_DIFF_LINES_PER_FILE + 10)
            .map(|i| format!("+line {i}\n"))
            .collect();
        let patch = format!(
            "diff --git a/big.txt b/big.txt\nnew file mode 100644\nindex 0000000..3333333\n\
             --- /dev/null\n+++ b/big.txt\n@@ -0,0 +1,{n} @@\n{body}",
            n = CHANGE_DIFF_LINES_PER_FILE + 10
        );
        let files = files(&patch);
        let text = change_summary(sources(&files, &[], None)).unwrap();
        assert!(
            text.contains("more diff lines in this file not shown"),
            "{text}"
        );
        assert!(!text.contains(&format!("+line {}", CHANGE_DIFF_LINES_PER_FILE + 5)));
        assert!(text.lines().count() < MAX_CHANGE_SUMMARY_LINES);
    }
}
