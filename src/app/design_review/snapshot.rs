//! What the review room reads from git when it opens: the base and head
//! commits, a fingerprint of the diff, and the files the detectors and the
//! "possibly stale" marker compare against. Every part is optional, since a
//! checkout that is not on a named branch has no diff to read.

use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::diff::DiffFile;

#[derive(Debug, Clone, Default)]
pub(crate) struct RoomSnapshot {
    pub base_commit: Option<String>,
    pub head_commit: Option<String>,
    pub fingerprint: Option<String>,
    /// The current diff against the base; `None` when it could not be loaded.
    pub files: Option<Vec<DiffFile>>,
    /// Directories that exist at the base commit, for the new-module detector.
    pub base_dirs: Vec<String>,
    /// Files whose working-tree content differs from the previous round's
    /// head commit, for reopening accepted items. `None` when unknown: there
    /// was no previous head, git could not resolve it, or git failed.
    pub changed_since: Option<Vec<String>>,
}

impl RoomSnapshot {
    pub(crate) fn changed_paths(&self) -> Option<Vec<String>> {
        self.files
            .as_ref()
            .map(|files| files.iter().map(|f| f.path.clone()).collect())
    }
}

/// A stable digest of what the diff changes: each file's path, status and
/// patch, in path order.
pub(crate) fn diff_fingerprint(files: &[DiffFile]) -> String {
    let mut sorted: Vec<&DiffFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut hasher = Sha256::new();
    for file in sorted {
        hasher.update(file.path.as_bytes());
        hasher.update([0]);
        hasher.update(format!("{:?}", file.status).as_bytes());
        hasher.update([0]);
        hasher.update(file.patch.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

fn git(workdir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Files that differ between `commit` and the working tree (so uncommitted
/// edits count), from `git diff --name-only -z --no-renames`, plus untracked
/// files that are not ignored (`git ls-files --others --exclude-standard`),
/// which `git diff` never lists. Without rename detection a rename lists
/// both its old and its new path. `None` when either git call fails, for
/// example because the commit is unreachable.
fn files_changed_since(workdir: &Path, commit: &str) -> Option<Vec<String>> {
    let tracked = git(
        workdir,
        &["diff", "--name-only", "-z", "--no-renames", commit, "--"],
    )?;
    let untracked = git(
        workdir,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "--full-name",
            "-z",
        ],
    )?;
    let mut paths = parse_name_list(&tracked);
    paths.extend(parse_name_list(&untracked));
    Some(paths)
}

/// Split `git ... -z` output (NUL-terminated paths).
fn parse_name_list(output: &str) -> Vec<String> {
    output
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// The base a fresh review diffs against. After "start a new review", the
/// review's first round stores the HEAD it started from (`review_base`): a
/// squash merge leaves the branch's merge-base where it was, so without it
/// the new review's diff would still hold the merged work. The stored commit
/// is used while it is an ancestor of HEAD and newer than the automatic base
/// (merging the default branch in later moves the automatic base past it).
/// `None` means the automatic base. Blocking: runs git.
pub(crate) fn effective_base(workdir: &Path, review_base: Option<&str>) -> Option<String> {
    let stored = review_base.filter(|c| !c.is_empty() && !c.starts_with('-'))?;
    let ancestor = |older: &str, newer: &str| {
        Command::new("git")
            .arg("-C")
            .arg(workdir)
            .args(["merge-base", "--is-ancestor", older, newer])
            .status()
            .is_ok_and(|status| status.success())
    };
    if !ancestor(stored, "HEAD") {
        return None;
    }
    match crate::diff::resolve_base_ref(workdir, None) {
        Ok(auto) if !ancestor(&auto.base_commit, stored) => None,
        _ => Some(stored.to_string()),
    }
}

/// Read the snapshot from `workdir`. `previous_head` is the last round's head
/// commit, when a new round may start; `review_base` is a fresh review's
/// stored base ([`effective_base`]). Never fails: anything git cannot answer
/// stays `None`.
pub(crate) fn load_room_snapshot(
    workdir: &Path,
    previous_head: Option<&str>,
    review_base: Option<&str>,
) -> RoomSnapshot {
    let changed_since = previous_head
        .filter(|head| !head.is_empty() && !head.starts_with('-'))
        .and_then(|head| files_changed_since(workdir, head));
    let head_commit = git(workdir, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let base = effective_base(workdir, review_base);
    let Ok(snapshot) = crate::diff::load_snapshot(workdir, base.as_deref(), false) else {
        return RoomSnapshot {
            head_commit,
            changed_since,
            ..Default::default()
        };
    };
    let base_commit = Some(snapshot.base_commit.clone()).filter(|c| !c.is_empty());
    let base_dirs = base_commit
        .as_deref()
        .and_then(|base| git(workdir, &["ls-tree", "-d", "-r", "--name-only", base]))
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default();
    RoomSnapshot {
        base_commit,
        head_commit,
        fingerprint: Some(diff_fingerprint(&snapshot.files)),
        files: Some(snapshot.files),
        base_dirs,
        changed_since,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::DiffFileStatus;

    fn file(path: &str, patch: &str) -> DiffFile {
        DiffFile {
            old_path: None,
            path: path.into(),
            status: DiffFileStatus::Modified,
            additions: 1,
            deletions: 0,
            is_binary: false,
            old_content: None,
            new_content: None,
            patch: patch.into(),
            hunks: vec![],
        }
    }

    #[test]
    fn name_lists_split_on_nul() {
        assert_eq!(
            parse_name_list("a.rs\0dir/b c.rs\0"),
            vec!["a.rs".to_string(), "dir/b c.rs".to_string()]
        );
        assert!(parse_name_list("").is_empty());
    }

    #[test]
    fn fingerprint_ignores_order_and_tracks_content() {
        let a = vec![file("a.rs", "+1"), file("b.rs", "+2")];
        let b = vec![file("b.rs", "+2"), file("a.rs", "+1")];
        assert_eq!(diff_fingerprint(&a), diff_fingerprint(&b));
        let c = vec![file("a.rs", "+1"), file("b.rs", "+3")];
        assert_ne!(diff_fingerprint(&a), diff_fingerprint(&c));
    }
}
