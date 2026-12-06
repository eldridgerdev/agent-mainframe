//! AMF Remote's image paste (`paste_image`): put a screenshot into an agent
//! session's input, as if it had been pasted with Ctrl+V at the desk.
//!
//! It takes the same route as the desk's compose box: the image goes on the
//! host's clipboard and the session gets a Ctrl+V, which the harness answers
//! with an `[Image #N]` placeholder. Nothing is submitted, so the person
//! adds their message and sends it.
//!
//! On WSL the harness reads the Windows clipboard through PowerShell, which
//! takes seconds, so the main loop only validates the request and a worker
//! thread does the rest. The clipboard is shared, so pastes take turns.

use std::sync::Mutex;

use serde_json::{Value, json};

use crate::project::ProjectStatus;
use crate::remote_server::{IMAGE_MIME_TYPES, ImageBytes, MAX_IMAGE_BYTES};

use super::App;
use super::compose::{count_image_placeholders, wait_for_image_ingested};

type Reply = tokio::sync::oneshot::Sender<Result<Value, String>>;

/// Delivers one image to a pane. A fake in tests.
pub(crate) type ImageDeliverer = fn(&str, &str, &[u8], &str) -> anyhow::Result<()>;

/// One image on the clipboard at a time: two pastes at once would swap
/// each other's image before the harness read it.
static CLIPBOARD: Mutex<()> = Mutex::new(());

fn deliver_to_pane(session: &str, window: &str, data: &[u8], mime: &str) -> anyhow::Result<()> {
    use crate::tmux::TmuxManager;
    let _clipboard = CLIPBOARD.lock().unwrap_or_else(|p| p.into_inner());
    crate::app::util::copy_image_to_clipboard(data, mime)?;
    let baseline = TmuxManager::capture_pane(session, window)
        .map(|pane| count_image_placeholders(&pane))
        .unwrap_or(0);
    TmuxManager::send_key_name(session, window, "C-v")?;
    wait_for_image_ingested(session, window, baseline);
    Ok(())
}

impl App {
    pub(super) fn remote_paste_image(
        &mut self,
        session_id: &str,
        mime: &str,
        data: ImageBytes,
        reply: Reply,
    ) {
        self.remote_paste_image_with(session_id, mime, data, reply, deliver_to_pane);
    }

    pub(super) fn remote_paste_image_with(
        &mut self,
        session_id: &str,
        mime: &str,
        data: ImageBytes,
        reply: Reply,
        deliver: ImageDeliverer,
    ) {
        let (tmux_session, window) = match self.image_target(session_id, mime, &data) {
            Ok(target) => target,
            Err(reason) => {
                let _ = reply.send(Err(reason));
                return;
            }
        };
        let mime = mime.to_string();
        std::thread::spawn(move || {
            let result = deliver(&tmux_session, &window, &data.0, &mime)
                .map(|()| json!("Image added. Type your message and send."))
                .map_err(|e| format!("Couldn't paste the image: {e}"));
            let _ = reply.send(result);
        });
    }

    /// The tmux pane to paste into, or why the paste can't happen.
    fn image_target(
        &self,
        session_id: &str,
        mime: &str,
        data: &ImageBytes,
    ) -> Result<(String, String), String> {
        if !IMAGE_MIME_TYPES.contains(&mime) {
            return Err("That isn't a PNG, JPEG, WebP or GIF image.".into());
        }
        if data.0.is_empty() {
            return Err("The image is empty.".into());
        }
        if data.0.len() > MAX_IMAGE_BYTES {
            return Err("That image is too large.".into());
        }
        for project in &self.store.projects {
            for feature in &project.features {
                let Some(session) = feature.sessions.iter().find(|s| s.id == session_id) else {
                    continue;
                };
                if feature.status == ProjectStatus::Stopped || !session.runs_with_feature() {
                    return Err("That session isn't running.".into());
                }
                if !session.kind.is_agent_harness() {
                    return Err("Images can only be pasted into an agent session.".into());
                }
                return Ok((feature.tmux_session.clone(), session.tmux_window.clone()));
            }
        }
        Err("That session no longer exists.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::SessionKind;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DELIVERED: AtomicUsize = AtomicUsize::new(0);

    fn fake_ok(_: &str, _: &str, data: &[u8], mime: &str) -> anyhow::Result<()> {
        assert_eq!(mime, "image/png");
        DELIVERED.fetch_add(data.len(), Ordering::SeqCst);
        Ok(())
    }

    fn fake_fails(_: &str, _: &str, _: &[u8], _: &str) -> anyhow::Result<()> {
        anyhow::bail!("no clipboard")
    }

    fn png(len: usize) -> ImageBytes {
        ImageBytes(Arc::new(vec![7; len]))
    }

    fn app_with_session(kind: SessionKind, status: ProjectStatus) -> (App, String) {
        let (_db, mut app) = super::super::remote_server::tests::test_app_with_feature_and_db();
        let feature = &mut app.store.projects[0].features[0];
        feature.status = status;
        let id = feature.add_session(kind).id.clone();
        (app, id)
    }

    fn paste(
        app: &mut App,
        id: &str,
        mime: &str,
        data: ImageBytes,
        deliver: ImageDeliverer,
    ) -> Result<Value, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.remote_paste_image_with(id, mime, data, tx, deliver);
        rx.blocking_recv().expect("every paste is answered")
    }

    #[test]
    fn an_image_is_delivered_to_a_running_agent_session() {
        let (mut app, id) = app_with_session(SessionKind::Claude, ProjectStatus::Active);
        let before = DELIVERED.load(Ordering::SeqCst);
        let reply = paste(&mut app, &id, "image/png", png(10), fake_ok).unwrap();
        assert_eq!(reply, "Image added. Type your message and send.");
        assert_eq!(DELIVERED.load(Ordering::SeqCst) - before, 10);
    }

    #[test]
    fn a_delivery_failure_is_reported_with_its_reason() {
        let (mut app, id) = app_with_session(SessionKind::Claude, ProjectStatus::Active);
        let reason = paste(&mut app, &id, "image/png", png(10), fake_fails).unwrap_err();
        assert_eq!(reason, "Couldn't paste the image: no clipboard");
    }

    #[test]
    fn requests_that_cannot_be_pasted_are_refused_before_any_delivery() {
        let (mut app, id) = app_with_session(SessionKind::Claude, ProjectStatus::Active);
        for (mime, data, reason) in [
            (
                "text/html",
                png(10),
                "That isn't a PNG, JPEG, WebP or GIF image.",
            ),
            ("image/png", png(0), "The image is empty."),
            (
                "image/png",
                png(MAX_IMAGE_BYTES + 1),
                "That image is too large.",
            ),
        ] {
            assert_eq!(
                paste(&mut app, &id, mime, data, fake_fails).unwrap_err(),
                reason
            );
        }
        assert_eq!(
            paste(&mut app, "nope", "image/png", png(10), fake_fails).unwrap_err(),
            "That session no longer exists."
        );

        let (mut app, id) = app_with_session(SessionKind::Terminal, ProjectStatus::Active);
        assert_eq!(
            paste(&mut app, &id, "image/png", png(10), fake_fails).unwrap_err(),
            "Images can only be pasted into an agent session."
        );

        let (mut app, id) = app_with_session(SessionKind::Claude, ProjectStatus::Stopped);
        assert_eq!(
            paste(&mut app, &id, "image/png", png(10), fake_fails).unwrap_err(),
            "That session isn't running."
        );
    }

    #[test]
    fn the_json_actions_route_cannot_smuggle_an_image_in() {
        let action: crate::remote_server::RemoteAction = serde_json::from_str(
            r#"{"action":"paste_image","session_id":"s","mime":"image/png","data":[1,2]}"#,
        )
        .unwrap();
        let crate::remote_server::RemoteAction::PasteImage { data, .. } = action else {
            panic!("not a paste");
        };
        assert!(data.0.is_empty(), "bytes only come from the image route");
    }
}
