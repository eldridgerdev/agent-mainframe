//! A managed local speech service for AMF Remote's read-aloud: installs
//! Kokoro (a free, CPU-only neural voice) on request, runs it while
//! read-aloud is wanted, and stops it afterwards.
//!
//! The overlay's menu drives it: `SetupTts` installs (after the person agrees
//! to the ~350 MB download), `TtsWanted` says read-aloud is on or off. The
//! page learns the state from `GET /tts`, which reads [`SharedTts`].
//!
//! Lifetimes: the service is a child of AMF, killed when its guard drops
//! (`std::process::Child` would only detach), when read-aloud has been idle
//! for [`IDLE_STOP`], or when AMF stops wanting it. It also exits by itself
//! when AMF's end of its stdin closes, so a crashed AMF leaves nothing behind.
//! Every side effect goes through [`TtsOps`], so tests use fakes.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;

/// The service script, shipped inside AMF so an installed AMF needs no
/// checkout. Written next to the model before every start.
pub const SCRIPT: &str = include_str!("../scripts/tts/kokoro-tts.py");

const MODEL_BASE: &str =
    "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0";
pub const MODEL_FILE: &str = "kokoro-v1.0.onnx";
pub const VOICES_FILE: &str = "voices-v1.0.bin";
const SCRIPT_FILE: &str = "kokoro-tts.py";
/// How long the service keeps running with nobody asking it to speak.
pub const IDLE_STOP: Duration = Duration::from_secs(10 * 60);
/// A service that died isn't restarted for this long, so a broken install
/// doesn't spin.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsState {
    /// `remote_tts_url` points at a service the person runs themselves.
    External,
    NotInstalled,
    Installing,
    /// Installed and stopped.
    Installed,
    /// Running, or loading its model: `GET /tts` says which, by asking it.
    Starting,
    Failed,
}

/// What the server thread reports and uses; the main loop writes it.
#[derive(Debug, Clone)]
pub struct TtsShared {
    /// Where the service listens, when there is one.
    pub url: Option<String>,
    pub state: TtsState,
    /// Why it failed, or what the install is doing.
    pub detail: String,
    /// Install progress, 0..=1.
    pub progress: Option<f32>,
    /// The last time the page asked for speech: keeps it running.
    pub last_used: Option<Instant>,
}

#[derive(Clone)]
pub struct SharedTts(Arc<Mutex<TtsShared>>);

impl SharedTts {
    pub fn new(state: TtsState, url: Option<String>) -> Self {
        Self(Arc::new(Mutex::new(TtsShared {
            url,
            state,
            detail: String::new(),
            progress: None,
            last_used: None,
        })))
    }

    pub fn lock(&self) -> MutexGuard<'_, TtsShared> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A running service. Dropping it stops it.
pub trait RunningService: Send {
    /// Why it stopped, if it has.
    fn exited(&mut self) -> Option<String>;
}

/// Everything that touches the machine.
pub trait TtsOps: Send + Sync {
    /// Run a program to completion with `AMF_KOKORO_DIR` set.
    fn run(&self, program: &Path, args: &[&str], dir: &Path) -> Result<(), String>;
    /// Download `url` to `dest`, reporting `(bytes so far, total if known)`.
    fn download(
        &self,
        url: &str,
        dest: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<(), String>;
    fn free_port(&self) -> Option<u16>;
    fn spawn_service(&self, dir: &Path, port: u16) -> Result<Box<dyn RunningService>, String>;
}

pub fn default_dir() -> PathBuf {
    std::env::var_os("AMF_KOKORO_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/share/amf/kokoro")))
        .unwrap_or_else(|| PathBuf::from(".amf-kokoro"))
}

fn venv_python(dir: &Path) -> PathBuf {
    dir.join("venv/bin/python")
}

/// Whether the model, voices and Python environment are all there.
pub fn is_installed(dir: &Path) -> bool {
    let present = |name: &str| dir.join(name).metadata().is_ok_and(|m| m.len() > 0);
    present(MODEL_FILE) && present(VOICES_FILE) && venv_python(dir).exists()
}

/// Install Kokoro into `dir`. `report(progress, what)` is called as it goes.
pub fn install(
    dir: &Path,
    ops: &dyn TtsOps,
    report: &mut dyn FnMut(f32, &str),
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let python = venv_python(dir);
    if !python.exists() {
        report(0.02, "Setting up Python…");
        let venv = dir.join("venv");
        ops.run(
            Path::new("python3"),
            &["-m", "venv", &venv.to_string_lossy()],
            dir,
        )?;
    }
    report(0.08, "Installing speech packages…");
    ops.run(
        &python,
        &[
            "-m",
            "pip",
            "install",
            "--quiet",
            "--upgrade",
            "kokoro-onnx",
        ],
        dir,
    )?;
    // The model is nearly all of the download: weight the bar by size.
    for (file, from, to) in [(MODEL_FILE, 0.14, 0.9), (VOICES_FILE, 0.9, 0.96)] {
        let dest = dir.join(file);
        if dest.metadata().is_ok_and(|m| m.len() > 0) {
            continue;
        }
        let part = dir.join(format!("{file}.part"));
        report(from, "Downloading the voice model…");
        let result = ops.download(
            &format!("{MODEL_BASE}/{file}"),
            &part,
            &mut |done, total| {
                if let Some(total) = total.filter(|t| *t > 0) {
                    report(
                        from + (to - from) * (done as f32 / total as f32).min(1.0),
                        "Downloading the voice model…",
                    );
                }
            },
        );
        if let Err(e) = result {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        std::fs::rename(&part, &dest).map_err(|e| format!("Couldn't save {file}: {e}"))?;
    }
    report(0.97, "Checking that it works…");
    write_script(dir)?;
    ops.run(
        &python,
        &[&dir.join(SCRIPT_FILE).to_string_lossy(), "--list-voices"],
        dir,
    )
    .map_err(|e| format!("The voice model didn't load: {e}"))?;
    Ok(())
}

fn write_script(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join(SCRIPT_FILE), SCRIPT)
        .map_err(|e| format!("Couldn't write the speech script: {e}"))
}

pub struct TtsManager {
    dir: PathBuf,
    ops: Arc<dyn TtsOps>,
    pub shared: SharedTts,
    child: Option<Box<dyn RunningService>>,
    wanted_until: Option<Instant>,
    failed_at: Option<Instant>,
    install: Option<Receiver<Result<(), String>>>,
}

impl TtsManager {
    pub fn new(dir: PathBuf, ops: Arc<dyn TtsOps>, external_url: Option<String>) -> Self {
        let state = if external_url.is_some() {
            TtsState::External
        } else if is_installed(&dir) {
            TtsState::Installed
        } else {
            TtsState::NotInstalled
        };
        Self {
            shared: SharedTts::new(
                state,
                external_url.map(|u| u.trim_end_matches('/').to_string()),
            ),
            dir,
            ops,
            child: None,
            wanted_until: None,
            failed_at: None,
            install: None,
        }
    }

    /// A manager that can't install or run anything: for tests.
    #[cfg(test)]
    pub fn disabled() -> Self {
        struct Refuse;
        impl TtsOps for Refuse {
            fn run(&self, _: &Path, _: &[&str], _: &Path) -> Result<(), String> {
                Err("disabled".into())
            }
            fn download(
                &self,
                _: &str,
                _: &Path,
                _: &mut dyn FnMut(u64, Option<u64>),
            ) -> Result<(), String> {
                Err("disabled".into())
            }
            fn free_port(&self) -> Option<u16> {
                None
            }
            fn spawn_service(&self, _: &Path, _: u16) -> Result<Box<dyn RunningService>, String> {
                Err("disabled".into())
            }
        }
        Self::new(
            PathBuf::from("/nonexistent/amf-tts"),
            Arc::new(Refuse),
            None,
        )
    }

    /// Start installing, on a worker thread. The person has agreed to the
    /// download by the time this is called.
    pub fn begin_install(&mut self) -> Result<String, String> {
        let state = self.shared.lock().state;
        match state {
            TtsState::External => return Err("A speech service is set in config.json.".into()),
            TtsState::Installing => return Ok("Already installing.".into()),
            TtsState::Installed | TtsState::Starting => {
                return Ok("The natural voice is already installed.".into());
            }
            TtsState::NotInstalled | TtsState::Failed => {}
        }
        {
            let mut shared = self.shared.lock();
            shared.state = TtsState::Installing;
            shared.detail = "Starting…".into();
            shared.progress = Some(0.0);
        }
        let (tx, rx) = channel();
        self.install = Some(rx);
        let (dir, ops, shared) = (self.dir.clone(), self.ops.clone(), self.shared.clone());
        std::thread::spawn(move || {
            let result = install(&dir, ops.as_ref(), &mut |progress, what| {
                let mut shared = shared.lock();
                shared.progress = Some(progress);
                shared.detail = what.to_string();
            });
            let _ = tx.send(result);
        });
        Ok("Installing the natural voice…".into())
    }

    /// Read-aloud is on (keep the service up for a while) or off (stop it).
    pub fn set_wanted(&mut self, wanted: bool, now: Instant) {
        if wanted {
            self.wanted_until = Some(now + IDLE_STOP);
        } else {
            self.wanted_until = None;
            self.shared.lock().last_used = None;
        }
    }

    /// Called every main-loop tick: finish an install, notice a dead service,
    /// stop an idle one, start a wanted one.
    pub fn tick(&mut self, now: Instant) {
        self.finish_install(now);
        if self.shared.lock().state == TtsState::External {
            return;
        }
        if let Some(child) = &mut self.child
            && let Some(why) = child.exited()
        {
            self.child = None;
            self.fail(why, now);
        }
        let wanted = self.is_wanted(now);
        if self.child.is_some() && !wanted {
            self.child = None; // dropping it stops it
            let mut shared = self.shared.lock();
            shared.url = None;
            shared.state = TtsState::Installed;
        } else if self.child.is_none() && wanted && self.can_start(now) {
            self.start(now);
        }
    }

    fn is_wanted(&self, now: Instant) -> bool {
        let used = self.shared.lock().last_used.map(|t| t + IDLE_STOP);
        [self.wanted_until, used]
            .into_iter()
            .flatten()
            .any(|until| now < until)
    }

    fn can_start(&self, now: Instant) -> bool {
        match self.shared.lock().state {
            TtsState::Installed => true,
            TtsState::Failed => {
                is_installed(&self.dir)
                    && self
                        .failed_at
                        .is_none_or(|at| now.duration_since(at) >= RETRY_AFTER_FAILURE)
            }
            _ => false,
        }
    }

    fn start(&mut self, now: Instant) {
        let Some(port) = self.ops.free_port() else {
            return self.fail("No free port for the speech service.".into(), now);
        };
        if let Err(e) = write_script(&self.dir) {
            return self.fail(e, now);
        }
        match self.ops.spawn_service(&self.dir, port) {
            Ok(child) => {
                self.child = Some(child);
                let mut shared = self.shared.lock();
                shared.url = Some(format!("http://127.0.0.1:{port}"));
                shared.state = TtsState::Starting;
                shared.detail.clear();
            }
            Err(e) => self.fail(e, now),
        }
    }

    fn fail(&mut self, detail: String, now: Instant) {
        self.failed_at = Some(now);
        let mut shared = self.shared.lock();
        shared.url = None;
        shared.state = TtsState::Failed;
        shared.detail = detail;
        shared.progress = None;
    }

    fn finish_install(&mut self, now: Instant) {
        let Some(rx) = &self.install else { return };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("Setup stopped unexpectedly.".into()),
        };
        self.install = None;
        match outcome {
            Ok(()) => {
                let mut shared = self.shared.lock();
                shared.state = TtsState::Installed;
                shared.detail.clear();
                shared.progress = None;
            }
            Err(e) => {
                self.fail(e, now);
                // A failed install isn't a failed start: allow trying again.
                self.failed_at = None;
            }
        }
    }
}

/// The real thing.
pub struct SystemTtsOps;

struct SystemService {
    child: Child,
    /// Held open: the service exits when this closes.
    _stdin: Option<ChildStdin>,
    log: PathBuf,
}

impl RunningService for SystemService {
    fn exited(&mut self) -> Option<String> {
        let status = self.child.try_wait().ok().flatten()?;
        let tail = std::fs::read_to_string(&self.log).unwrap_or_default();
        let tail: Vec<&str> = tail.lines().rev().take(3).collect();
        Some(format!(
            "The speech service stopped ({status}). {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" ")
        ))
    }
}

impl Drop for SystemService {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The last lines of a failed program's output, for a message.
fn tail_of(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(4)..].join(" ")
}

impl TtsOps for SystemTtsOps {
    fn run(&self, program: &Path, args: &[&str], dir: &Path) -> Result<(), String> {
        let output = Command::new(program)
            .args(args)
            .env("AMF_KOKORO_DIR", dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    format!(
                        "{} isn't installed. Install Python 3.9 or newer with venv (Debian/Ubuntu: sudo apt install python3-venv).",
                        program.display()
                    )
                } else {
                    format!("Couldn't run {}: {e}", program.display())
                }
            })?;
        if output.status.success() {
            return Ok(());
        }
        let tail = tail_of(&output.stderr);
        let hint = if tail.contains("ensurepip") {
            " Debian/Ubuntu: sudo apt install python3-venv."
        } else {
            ""
        };
        Err(format!("{} failed: {tail}{hint}", program.display()))
    }

    fn download(
        &self,
        url: &str,
        dest: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<(), String> {
        let mut response = ureq::get(url)
            .config()
            .timeout_global(Some(Duration::from_secs(60 * 60)))
            .build()
            .call()
            .map_err(|e| format!("Couldn't download {url}: {e}"))?;
        let total = response.body().content_length();
        let mut reader = response.body_mut().as_reader();
        let mut file = std::fs::File::create(dest)
            .map_err(|e| format!("Couldn't write {}: {e}", dest.display()))?;
        let mut buffer = vec![0u8; 256 * 1024];
        let (mut done, mut reported) = (0u64, 0u64);
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|e| format!("The download was interrupted: {e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n])
                .map_err(|e| format!("Couldn't write {}: {e}", dest.display()))?;
            done += n as u64;
            // The bar moves about every percent, not every chunk.
            if done - reported >= 2 * 1024 * 1024 {
                reported = done;
                progress(done, total);
            }
        }
        progress(done, total);
        if let Some(total) = total
            && done != total
        {
            return Err(format!(
                "The download was cut short ({done} of {total} bytes)."
            ));
        }
        Ok(())
    }

    fn free_port(&self) -> Option<u16> {
        std::net::TcpListener::bind("127.0.0.1:0")
            .ok()?
            .local_addr()
            .ok()
            .map(|a| a.port())
    }

    fn spawn_service(&self, dir: &Path, port: u16) -> Result<Box<dyn RunningService>, String> {
        use std::os::unix::process::CommandExt;
        let log = dir.join("service.log");
        let stderr = std::fs::File::create(&log)
            .map_err(|e| format!("Couldn't write {}: {e}", log.display()))?;
        let mut child = Command::new(venv_python(dir))
            .arg(dir.join(SCRIPT_FILE))
            .args(["--serve", "--port", &port.to_string(), "--watch-stdin"])
            .env("AMF_KOKORO_DIR", dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(stderr)
            // Its own process group, so a signal aimed at AMF's terminal
            // doesn't reach it separately; AMF stops it on the way out.
            .process_group(0)
            .spawn()
            .map_err(|e| format!("Couldn't start the speech service: {e}"))?;
        let stdin = child.stdin.take();
        Ok(Box::new(SystemService {
            child,
            _stdin: stdin,
            log,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct FakeOps {
        runs: Mutex<Vec<String>>,
        downloads: Mutex<Vec<String>>,
        spawned: AtomicUsize,
        stopped: Arc<AtomicBool>,
        died: Arc<AtomicBool>,
        fail_run: Mutex<Option<&'static str>>,
        fail_spawn: AtomicBool,
    }

    struct FakeService {
        stopped: Arc<AtomicBool>,
        died: Arc<AtomicBool>,
    }

    impl RunningService for FakeService {
        fn exited(&mut self) -> Option<String> {
            self.died
                .load(Ordering::SeqCst)
                .then(|| "it died".to_string())
        }
    }

    impl Drop for FakeService {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    impl TtsOps for FakeOps {
        fn run(&self, program: &Path, args: &[&str], dir: &Path) -> Result<(), String> {
            let line = format!(
                "{} {}",
                program.file_name().unwrap().to_string_lossy(),
                args.join(" ")
            );
            self.runs.lock().unwrap().push(line.clone());
            if let Some(marker) = *self.fail_run.lock().unwrap()
                && line.contains(marker)
            {
                return Err(format!("{marker} failed"));
            }
            // `python3 -m venv` makes the environment the next steps use.
            if args.first() == Some(&"-m") && args.get(1) == Some(&"venv") {
                let bin = dir.join("venv/bin");
                std::fs::create_dir_all(&bin).unwrap();
                std::fs::write(bin.join("python"), "").unwrap();
            }
            Ok(())
        }
        fn download(
            &self,
            url: &str,
            dest: &Path,
            progress: &mut dyn FnMut(u64, Option<u64>),
        ) -> Result<(), String> {
            self.downloads.lock().unwrap().push(url.to_string());
            progress(50, Some(100));
            std::fs::write(dest, b"data").unwrap();
            Ok(())
        }
        fn free_port(&self) -> Option<u16> {
            Some(4321)
        }
        fn spawn_service(&self, _: &Path, _: u16) -> Result<Box<dyn RunningService>, String> {
            if self.fail_spawn.load(Ordering::SeqCst) {
                return Err("no python".into());
            }
            self.spawned.fetch_add(1, Ordering::SeqCst);
            self.stopped.store(false, Ordering::SeqCst);
            self.died.store(false, Ordering::SeqCst);
            Ok(Box::new(FakeService {
                stopped: self.stopped.clone(),
                died: self.died.clone(),
            }))
        }
    }

    fn manager(ops: &Arc<FakeOps>) -> (TtsManager, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let manager = TtsManager::new(dir.path().join("kokoro"), ops.clone(), None);
        (manager, dir)
    }

    fn install_and_wait(manager: &mut TtsManager, now: Instant) {
        manager.begin_install().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while manager.shared.lock().state == TtsState::Installing {
            manager.tick(now);
            assert!(Instant::now() < deadline, "install never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn nothing_installed_is_reported_and_an_install_runs_each_step_once() {
        let ops = Arc::new(FakeOps::default());
        let (mut manager, dir) = manager(&ops);
        assert_eq!(manager.shared.lock().state, TtsState::NotInstalled);
        install_and_wait(&mut manager, Instant::now());
        assert_eq!(manager.shared.lock().state, TtsState::Installed);
        assert!(is_installed(&dir.path().join("kokoro")));
        let runs = ops.runs.lock().unwrap().clone();
        assert!(runs[0].starts_with("python3 -m venv"), "{runs:?}");
        assert!(
            runs[1].contains("pip install --quiet --upgrade kokoro-onnx"),
            "{runs:?}"
        );
        assert!(
            runs[2].contains("kokoro-tts.py --list-voices"),
            "checked: {runs:?}"
        );
        let downloads = ops.downloads.lock().unwrap().clone();
        assert_eq!(downloads.len(), 2);
        assert!(downloads[0].ends_with(MODEL_FILE) && downloads[1].ends_with(VOICES_FILE));
        assert!(
            dir.path().join("kokoro/kokoro-tts.py").exists(),
            "script is written"
        );

        // Installing again is a no-op, and a second run needs no downloads.
        assert!(manager.begin_install().unwrap().contains("already"));
    }

    #[test]
    fn a_failed_step_is_reported_with_its_reason_and_can_be_retried() {
        let ops = Arc::new(FakeOps::default());
        *ops.fail_run.lock().unwrap() = Some("pip install");
        let (mut manager, _dir) = manager(&ops);
        install_and_wait(&mut manager, Instant::now());
        {
            let shared = manager.shared.lock();
            assert_eq!(shared.state, TtsState::Failed);
            assert!(
                shared.detail.contains("pip install failed"),
                "{}",
                shared.detail
            );
        }
        assert!(
            ops.downloads.lock().unwrap().is_empty(),
            "stopped at the failed step"
        );

        *ops.fail_run.lock().unwrap() = None;
        install_and_wait(&mut manager, Instant::now());
        assert_eq!(manager.shared.lock().state, TtsState::Installed);
    }

    #[test]
    fn the_service_runs_only_while_wanted_and_stops_when_idle() {
        let ops = Arc::new(FakeOps::default());
        let (mut manager, _dir) = manager(&ops);
        let t0 = Instant::now();
        install_and_wait(&mut manager, t0);

        manager.tick(t0);
        assert_eq!(
            ops.spawned.load(Ordering::SeqCst),
            0,
            "not wanted: not started"
        );

        manager.set_wanted(true, t0);
        manager.tick(t0);
        assert_eq!(ops.spawned.load(Ordering::SeqCst), 1);
        {
            let shared = manager.shared.lock();
            assert_eq!(shared.state, TtsState::Starting);
            assert_eq!(shared.url.as_deref(), Some("http://127.0.0.1:4321"));
        }
        manager.tick(t0 + Duration::from_secs(60));
        assert_eq!(
            ops.spawned.load(Ordering::SeqCst),
            1,
            "still running, not restarted"
        );

        // Speech keeps it alive past the idle limit...
        manager.shared.lock().last_used = Some(t0 + Duration::from_secs(9 * 60));
        manager.tick(t0 + IDLE_STOP + Duration::from_secs(1));
        assert!(
            !ops.stopped.load(Ordering::SeqCst),
            "recent speech keeps it up"
        );

        // ...and with none, it stops and its URL goes.
        manager.tick(t0 + IDLE_STOP + Duration::from_secs(9 * 60 + 1));
        assert!(ops.stopped.load(Ordering::SeqCst), "idle: stopped");
        let shared = manager.shared.lock();
        assert_eq!(
            (shared.state, shared.url.clone()),
            (TtsState::Installed, None)
        );
    }

    #[test]
    fn turning_read_aloud_off_stops_it_at_once_and_dropping_the_manager_stops_it_too() {
        let ops = Arc::new(FakeOps::default());
        let (mut manager, _dir) = manager(&ops);
        let t0 = Instant::now();
        install_and_wait(&mut manager, t0);
        manager.set_wanted(true, t0);
        manager.tick(t0);
        manager.set_wanted(false, t0);
        manager.tick(t0);
        assert!(ops.stopped.load(Ordering::SeqCst));

        manager.set_wanted(true, t0);
        manager.tick(t0);
        assert!(!ops.stopped.load(Ordering::SeqCst));
        drop(manager);
        assert!(
            ops.stopped.load(Ordering::SeqCst),
            "AMF quitting stops the service"
        );
    }

    #[test]
    fn a_service_that_dies_is_reported_and_not_restarted_in_a_loop() {
        let ops = Arc::new(FakeOps::default());
        let (mut manager, _dir) = manager(&ops);
        let t0 = Instant::now();
        install_and_wait(&mut manager, t0);
        manager.set_wanted(true, t0);
        manager.tick(t0);
        ops.died.store(true, Ordering::SeqCst);
        manager.tick(t0 + Duration::from_secs(1));
        {
            let shared = manager.shared.lock();
            assert_eq!(shared.state, TtsState::Failed);
            assert!(shared.detail.contains("it died"));
            assert_eq!(shared.url, None);
        }
        manager.tick(t0 + Duration::from_secs(5));
        assert_eq!(ops.spawned.load(Ordering::SeqCst), 1, "no restart for 30 s");
        manager.tick(t0 + RETRY_AFTER_FAILURE + Duration::from_secs(2));
        assert_eq!(ops.spawned.load(Ordering::SeqCst), 2, "then one more try");
    }

    #[test]
    fn a_service_that_cannot_start_reports_why() {
        let ops = Arc::new(FakeOps::default());
        let (mut manager, _dir) = manager(&ops);
        let t0 = Instant::now();
        install_and_wait(&mut manager, t0);
        ops.fail_spawn.store(true, Ordering::SeqCst);
        manager.set_wanted(true, t0);
        manager.tick(t0);
        let shared = manager.shared.lock();
        assert_eq!(
            (shared.state, shared.detail.as_str()),
            (TtsState::Failed, "no python")
        );
    }

    #[test]
    fn an_external_service_is_left_alone() {
        let ops = Arc::new(FakeOps::default());
        let dir = tempfile::tempdir().unwrap();
        let mut manager = TtsManager::new(
            dir.path().join("kokoro"),
            ops.clone(),
            Some("http://127.0.0.1:8880/".into()),
        );
        assert_eq!(manager.shared.lock().state, TtsState::External);
        assert_eq!(
            manager.shared.lock().url.as_deref(),
            Some("http://127.0.0.1:8880")
        );
        assert!(manager.begin_install().is_err());
        manager.set_wanted(true, Instant::now());
        manager.tick(Instant::now());
        assert_eq!(ops.spawned.load(Ordering::SeqCst), 0);
    }

    fn alive(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn the_real_guard_ends_the_child_on_drop_and_notices_a_child_that_exits() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        // `python` is the shell and the "script" is data it reads, so nothing
        // freshly written is ever executed: exec-ing a file another thread
        // still has open for writing fails with ETXTBSY, which flakes the
        // parallel suite.
        std::os::unix::fs::symlink("/bin/sh", bin.join("python")).unwrap();
        // Stands in for the service: records its pid, then runs until killed
        // (or until told to exit).
        std::fs::write(
            dir.path().join(SCRIPT_FILE),
            "echo $$ > \"$AMF_KOKORO_DIR/pid\"\n[ -e \"$AMF_KOKORO_DIR/quit\" ] && exit 3\nexec sleep 60\n",
        )
        .unwrap();
        let read_pid = || -> i32 {
            for _ in 0..200 {
                if let Ok(text) = std::fs::read_to_string(dir.path().join("pid"))
                    && let Ok(pid) = text.trim().parse()
                {
                    return pid;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the stand-in never started");
        };

        let service = SystemTtsOps.spawn_service(dir.path(), 4321).unwrap();
        let pid = read_pid();
        assert!(alive(pid));
        drop(service);
        assert!(!alive(pid), "dropping the guard stops the service");

        // One that exits on its own is reported, with the log's last lines.
        std::fs::remove_file(dir.path().join("pid")).unwrap();
        std::fs::write(dir.path().join("quit"), "").unwrap();
        let mut service = SystemTtsOps.spawn_service(dir.path(), 4321).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let why = loop {
            if let Some(why) = service.exited() {
                break why;
            }
            assert!(Instant::now() < deadline, "exit never noticed");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(why.contains("stopped"), "{why}");
    }
}
