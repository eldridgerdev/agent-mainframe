//! Single filesystem-watcher worker (architecture item 2 of the
//! performance plan).
//!
//! One `notify` (inotify) watcher observes the filesystem state AMF
//! previously discovered by periodic scanning:
//!
//! - `/tmp/amf-thinking` — thinking marker files
//! - `~/.codex/sessions` — codex transcripts (usage stats)
//! - `~/.claude/projects` — claude transcripts (usage stats)
//! - `~/.gemini/antigravity-cli/brain` — antigravity transcripts (usage stats)
//! - per-feature `.claude` / `.codex` dirs — `latest-prompt.txt`
//! - per-feature `.claude/notifications` dirs and the global
//!   notifications dir — fallback files written by hook scripts when
//!   IPC delivery fails (e.g. the vibeless diff-review popup)
//!
//! Events set dirty flags consumed by the main loop. Latency-sensitive
//! events (thinking, prompts) also write a byte to the wakeup pipe so
//! the loop leaves `poll()` immediately; transcript appends do not —
//! they fire continuously while agents stream, and usage stats are
//! happy to wait for the next tick. The old scan timers remain as
//! long-interval fallbacks in case inotify is unavailable or events
//! are dropped.

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::debug::{LogLevel, log_to_file};

const PROMPT_FILE_NAME: &str = "latest-prompt.txt";

/// Whether an event path belongs to a notification dir: the global
/// notifications dir, a per-feature `.claude/notifications` dir, or a
/// file directly inside one (per-feature dirs are watched
/// non-recursively, so events are at most one level deep).
fn is_notification_path(path: &Path, global_root: &Path) -> bool {
    path.starts_with(global_root)
        || path.ends_with(".claude/notifications")
        || path
            .parent()
            .is_some_and(|dir| dir.ends_with(".claude/notifications"))
}

fn is_usage_transcript_path(
    path: &Path,
    codex_root: Option<&Path>,
    claude_root: Option<&Path>,
    antigravity_root: Option<&Path>,
) -> bool {
    [codex_root, claude_root, antigravity_root]
        .into_iter()
        .flatten()
        .any(|root| path.starts_with(root))
}

/// Dirty state shared between the notify callback thread and the main
/// loop. Consumed (reset) by the `take_*` accessors.
#[derive(Default)]
pub struct FsWatchFlags {
    thinking_dirty: AtomicBool,
    usage_dirty: AtomicBool,
    notifications_dirty: AtomicBool,
    prompt_paths: Mutex<HashSet<PathBuf>>,
}

impl FsWatchFlags {
    pub fn take_thinking_dirty(&self) -> bool {
        self.thinking_dirty.swap(false, Ordering::Relaxed)
    }

    pub fn take_notifications_dirty(&self) -> bool {
        self.notifications_dirty.swap(false, Ordering::Relaxed)
    }

    pub fn take_usage_dirty(&self) -> bool {
        self.usage_dirty.swap(false, Ordering::Relaxed)
    }

    pub fn take_prompt_paths(&self) -> Vec<PathBuf> {
        let mut paths = self.prompt_paths.lock().unwrap();
        if paths.is_empty() {
            Vec::new()
        } else {
            paths.drain().collect()
        }
    }
}

pub struct FsWatcher {
    watcher: RecommendedWatcher,
    pub flags: Arc<FsWatchFlags>,
    watched_prompt_dirs: HashSet<PathBuf>,
}

impl FsWatcher {
    /// Start the watcher. `wakeup_fd` is the write end of the main
    /// loop's wakeup pipe (non-blocking).
    pub fn start(wakeup_fd: Arc<OwnedFd>) -> notify::Result<Self> {
        let flags = Arc::new(FsWatchFlags::default());

        let thinking_root = PathBuf::from("/tmp/amf-thinking");
        let codex_root = dirs::home_dir().map(|home| home.join(".codex").join("sessions"));
        let claude_root = dirs::home_dir().map(|home| home.join(".claude").join("projects"));
        let antigravity_root = crate::antigravity_sessions::default_brain_dir();
        let notification_root = crate::project::amf_config_dir().join("notifications");

        let handler_flags = flags.clone();
        let handler_thinking_root = thinking_root.clone();
        let handler_codex_root = codex_root.clone();
        let handler_claude_root = claude_root.clone();
        let handler_antigravity_root = antigravity_root.clone();
        let handler_notification_root = notification_root.clone();

        let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let Ok(event) = result else {
                return;
            };
            // Access events fire whenever AMF itself reads these files;
            // only content changes matter.
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }

            let mut wake = false;
            for path in &event.paths {
                if path.starts_with(&handler_thinking_root) {
                    handler_flags.thinking_dirty.store(true, Ordering::Relaxed);
                    wake = true;
                } else if is_notification_path(path, &handler_notification_root) {
                    handler_flags
                        .notifications_dirty
                        .store(true, Ordering::Relaxed);
                    wake = true;
                } else if path
                    .file_name()
                    .is_some_and(|name| name == PROMPT_FILE_NAME)
                {
                    handler_flags
                        .prompt_paths
                        .lock()
                        .unwrap()
                        .insert(path.clone());
                    wake = true;
                } else if is_usage_transcript_path(
                    path,
                    handler_codex_root.as_deref(),
                    handler_claude_root.as_deref(),
                    handler_antigravity_root.as_deref(),
                ) {
                    // No wakeup: transcripts append continuously while
                    // agents stream; the next tick picks this up.
                    handler_flags.usage_dirty.store(true, Ordering::Relaxed);
                }
            }

            if wake {
                let byte = 1u8;
                unsafe {
                    libc::write(wakeup_fd.as_raw_fd(), &byte as *const u8 as *const _, 1);
                }
            }
        })?;

        // The thinking and notification dirs may not exist yet; create
        // them so the watches stick (hook scripts create files inside
        // them later).
        for root in [&thinking_root, &notification_root] {
            let _ = std::fs::create_dir_all(root);
            if let Err(e) = watcher.watch(root, RecursiveMode::NonRecursive) {
                log_to_file(
                    LogLevel::Warn,
                    "fswatch",
                    &format!("failed to watch {}: {e}", root.display()),
                );
            }
        }
        for root in [&codex_root, &claude_root, &antigravity_root]
            .into_iter()
            .flatten()
        {
            if root.is_dir()
                && let Err(e) = watcher.watch(root, RecursiveMode::Recursive)
            {
                log_to_file(
                    LogLevel::Warn,
                    "fswatch",
                    &format!("failed to watch {}: {e}", root.display()),
                );
            }
        }

        log_to_file(LogLevel::Info, "fswatch", "filesystem watcher started");

        Ok(Self {
            watcher,
            flags,
            watched_prompt_dirs: HashSet::new(),
        })
    }

    /// Reconcile the per-feature prompt-dir and notification-dir
    /// watches with the current feature set. Cheap to call
    /// periodically: it only touches the watcher when the set actually
    /// changed.
    pub fn sync_prompt_watches<I>(&mut self, feature_workdirs: I)
    where
        I: IntoIterator<Item = PathBuf>,
    {
        let desired: HashSet<PathBuf> = feature_workdirs
            .into_iter()
            .flat_map(|workdir| {
                let claude_dir = workdir.join(".claude");
                let notif_dir = claude_dir.join("notifications");
                if claude_dir.is_dir() {
                    // Hook scripts only mkdir this right before writing
                    // a fallback file; create it up front so the watch
                    // is in place before the first notification lands.
                    let _ = std::fs::create_dir_all(&notif_dir);
                }
                [claude_dir, notif_dir, workdir.join(".codex")]
            })
            .filter(|dir| dir.is_dir())
            .collect();

        if desired == self.watched_prompt_dirs {
            return;
        }

        for stale in self.watched_prompt_dirs.difference(&desired) {
            let _ = self.watcher.unwatch(stale);
        }
        for added in desired.difference(&self.watched_prompt_dirs) {
            if let Err(e) = self.watcher.watch(added, RecursiveMode::NonRecursive) {
                log_to_file(
                    LogLevel::Debug,
                    "fswatch",
                    &format!("failed to watch {}: {e}", added.display()),
                );
            }
        }
        self.watched_prompt_dirs = desired;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_paths_are_classified() {
        let global = PathBuf::from("/home/u/.config/amf/notifications");

        // File in the global notifications dir.
        assert!(is_notification_path(&global.join("abc.json"), &global));
        // The global dir itself (e.g. creation event).
        assert!(is_notification_path(&global, &global));
        // File in a per-feature notifications dir.
        assert!(is_notification_path(
            Path::new("/repo/.claude/notifications/s1-diff-42.json"),
            &global
        ));
        // The per-feature dir itself.
        assert!(is_notification_path(
            Path::new("/repo/.claude/notifications"),
            &global
        ));

        // Other .claude content must not match.
        assert!(!is_notification_path(
            Path::new("/repo/.claude/latest-prompt.txt"),
            &global
        ));
        assert!(!is_notification_path(
            Path::new("/repo/.claude/settings.local.json"),
            &global
        ));
        // A repo dir merely named "notifications" must not match.
        assert!(!is_notification_path(
            Path::new("/repo/notifications/file.json"),
            &global
        ));
    }

    #[test]
    fn notifications_dirty_flag_is_consumed_on_take() {
        let flags = FsWatchFlags::default();
        assert!(!flags.take_notifications_dirty());
        flags.notifications_dirty.store(true, Ordering::Relaxed);
        assert!(flags.take_notifications_dirty());
        assert!(!flags.take_notifications_dirty());
    }

    #[test]
    fn usage_transcript_paths_match_codex_claude_and_antigravity_roots() {
        let codex = Path::new("/home/u/.codex/sessions");
        let claude = Path::new("/home/u/.claude/projects");
        let antigravity = Path::new("/home/u/.gemini/antigravity-cli/brain");

        assert!(is_usage_transcript_path(
            Path::new("/home/u/.codex/sessions/2026/12/11/rollout.jsonl"),
            Some(codex),
            Some(claude),
            Some(antigravity),
        ));
        assert!(is_usage_transcript_path(
            Path::new("/home/u/.claude/projects/repo/sess.jsonl"),
            Some(codex),
            Some(claude),
            Some(antigravity),
        ));
        assert!(is_usage_transcript_path(
            Path::new(
                "/home/u/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript_full.jsonl"
            ),
            Some(codex),
            Some(claude),
            Some(antigravity),
        ));
        assert!(!is_usage_transcript_path(
            Path::new("/home/u/.gemini/antigravity-cli/conversation_summaries.db"),
            Some(codex),
            Some(claude),
            Some(antigravity),
        ));
    }
}
