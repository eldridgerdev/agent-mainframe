//! Estimated capture rows: the always-on instruction and the decision records
//! riding in the developer's context. Paths, decisions and the instruction
//! length are gathered on the UI thread, the transcripts are read and the rows
//! computed on a worker, and the poll replaces the feature's estimated capture
//! rows in one transaction. The arithmetic is pure and lives in
//! `crate::design_review::capture_cost`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use chrono::{DateTime, Utc};

use super::developer::parse_turn_time;
use crate::app::setup::DESIGN_REVIEW_BLOCK;
use crate::app::{App, AppMode};
use crate::design_review::capture_cost::{CaptureContext, capture_rows, decision_record_bytes};
use crate::design_review::feature_design_review_active;
use crate::token_cost::claude_usage::{read_window, session_paths};
use crate::token_cost::ledger::LedgerRow;

struct CaptureResult {
    request: u64,
    feature_id: String,
    project_id: String,
    rows: Vec<LedgerRow>,
}

/// The one recompute in flight. A newer request supersedes it: only a result
/// carrying the latest request id is written.
pub(crate) struct CaptureRuntime {
    next_request: u64,
    pending: Option<u64>,
    tx: Sender<CaptureResult>,
    rx: Receiver<CaptureResult>,
}

impl Default for CaptureRuntime {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            next_request: 0,
            pending: None,
            tx,
            rx,
        }
    }
}

impl CaptureRuntime {
    /// True while a result is left for the poll path to collect.
    pub(crate) fn pending(&self) -> bool {
        self.pending.is_some()
    }
}

impl App {
    /// Recompute the feature's estimated capture rows in the background, each
    /// call tagged with the round open at its time. Does nothing for a feature
    /// without Design Review on a Claude agent, or without the database.
    pub(crate) fn refresh_design_review_capture(&mut self, pi: usize, fi: usize) {
        let Some(db) = self.db.as_ref() else {
            return;
        };
        let Some(project) = self.store.projects.get(pi) else {
            return;
        };
        let Some(feature) = project.features.get(fi) else {
            return;
        };
        if !feature_design_review_active(project, feature) {
            return;
        }
        let (feature_id, project_id) = (feature.id.clone(), project.id.clone());
        let since = feature.created_at;

        // Every Claude session id AMF knows for the feature, with the
        // directory its transcript is filed under: each session's current id
        // (the feature's workdir) and the ids stored on its windows (the
        // window's own workdir).
        let mut ids: Vec<(String, String)> = Vec::new();
        let mut remember = |id: &str, workdir: &str| {
            if !ids.iter().any(|(known, dir)| known == id && dir == workdir) {
                ids.push((id.to_string(), workdir.to_string()));
            }
        };
        let feature_workdir = feature.workdir.to_string_lossy().into_owned();
        for session in &feature.sessions {
            if let Some(id) = &session.claude_session_id {
                remember(id, &feature_workdir);
            }
        }
        match db.design_review_windows_for_feature(&feature_id) {
            Ok(windows) => {
                for w in &windows {
                    for id in &w.claude_session_ids {
                        remember(id, &w.workdir);
                    }
                }
            }
            Err(err) => {
                self.log_warn(
                    "design-review",
                    format!("cannot read the developer windows for capture estimates: {err:#}"),
                );
                return;
            }
        }
        let decisions: Vec<(DateTime<Utc>, usize)> =
            match db.design_decisions_for_feature(&feature_id) {
                Ok(list) => list
                    .iter()
                    .filter(|d| d.source == "agent")
                    .filter_map(|d| {
                        let at = DateTime::parse_from_rfc3339(&d.created_at).ok()?;
                        let bytes = decision_record_bytes(
                            &d.kind,
                            &d.title,
                            &d.why,
                            &d.rejected,
                            d.ask.as_deref(),
                            &d.paths,
                        );
                        Some((at.with_timezone(&Utc), bytes))
                    })
                    .collect(),
                Err(err) => {
                    self.log_warn(
                        "design-review",
                        format!("cannot read the decisions for capture estimates: {err:#}"),
                    );
                    return;
                }
            };
        let rounds: Vec<(u32, DateTime<Utc>)> = match db.design_review_rounds(&feature_id) {
            Ok(list) => list
                .iter()
                .filter_map(|r| {
                    Some((
                        u32::try_from(r.round).ok()?,
                        parse_turn_time(&r.created_at)?,
                    ))
                })
                .collect(),
            Err(err) => {
                self.log_warn(
                    "design-review",
                    format!("cannot read the rounds for capture estimates: {err:#}"),
                );
                return;
            }
        };
        let mut paths: Vec<PathBuf> = Vec::new();
        for (id, workdir) in &ids {
            for path in session_paths(&self.token_tracker, Path::new(workdir), id)
                .into_iter()
                .flatten()
            {
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        let fallback = self.config.token_pricing.clone();

        let runtime = &mut self.design_review_packet.capture;
        runtime.next_request += 1;
        let request = runtime.next_request;
        runtime.pending = Some(request);
        let tx = runtime.tx.clone();
        std::thread::spawn(move || {
            let entries = read_window(&paths, since, DateTime::<Utc>::MAX_UTC);
            let rows = capture_rows(
                &entries,
                DESIGN_REVIEW_BLOCK.len(),
                &decisions,
                since,
                &CaptureContext { rounds },
                &fallback,
            );
            let _ = tx.send(CaptureResult {
                request,
                feature_id,
                project_id,
                rows,
            });
        });
    }

    pub(super) fn poll_design_review_capture(&mut self) -> bool {
        let mut changed = false;
        while let Ok(result) = self.design_review_packet.capture.rx.try_recv() {
            if self.design_review_packet.capture.pending != Some(result.request) {
                continue;
            }
            self.design_review_packet.capture.pending = None;
            // A feature deleted while the worker ran gets no rows: the ledger
            // has no foreign key, so nothing would remove them.
            if self.feature_indices_by_id(&result.feature_id).is_none() {
                continue;
            }
            let Some(db) = self.db.as_ref() else {
                continue;
            };
            if let Err(err) = db.replace_design_review_capture_rows(
                &result.rows,
                &result.feature_id,
                &result.project_id,
            ) {
                self.log_warn(
                    "design-review",
                    format!("cannot store the capture estimates: {err:#}"),
                );
                continue;
            }
            let open_here = matches!(
                &self.mode,
                AppMode::DesignReview(room) if room.feature_id == result.feature_id
            );
            if open_here {
                self.design_review_reload_usage();
            }
            changed = true;
        }
        changed
    }

    /// The Usage tab's `r`: recompute the capture estimates (the reload
    /// follows when they arrive) and re-read the ledger now.
    pub fn design_review_refresh_usage(&mut self) {
        let target = match &self.mode {
            AppMode::DesignReview(room) => self.feature_indices_by_id(&room.feature_id),
            _ => None,
        };
        if let Some((pi, fi)) = target {
            self.refresh_design_review_capture(pi, fi);
        }
        self.design_review_reload_usage();
    }
}
