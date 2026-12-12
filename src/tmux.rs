use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
#[cfg(any(target_os = "linux", test))]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering as AtomicOrdering},
    mpsc::{self, Receiver, RecvTimeoutError},
};
use std::time::Duration;

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use uuid::Uuid;

use crate::debug::{LogLevel, log_to_file};
use crate::traits::TmuxOps;

/// The path hooks should run as `$AMF_BIN`, given `current_exe()`.
///
/// On Linux `current_exe()` reads `/proc/self/exe`, which reports a binary
/// replaced while AMF runs (every `cargo build` of a dev checkout) or
/// deleted with its worktree as `<path> (deleted)`. Baking that into a
/// session's environment breaks every hook for the session's lifetime,
/// silently: the scripts swallow the failure. Strip the marker and use the
/// path if a binary sits there again (the rebuilt one); otherwise return
/// `None` so the scripts fall back to `amf` on `PATH`.
///
/// "A binary sits there" is the scripts' own `[ -x ]` test, so a path this
/// accepts is never one they would then discard. Whatever sits at the path
/// is trusted to be amf: it is where this very process was started from, and
/// confirming more would mean running it.
fn usable_cli_binary(exe: PathBuf) -> Option<PathBuf> {
    let path = match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(stripped) => PathBuf::from(stripped),
        None => exe,
    };
    is_executable_file(&path).then_some(path)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// How many lines of tmux history a scroll-back view reads. Shared by the
/// TUI's scroll mode and the GUI's history view so both show the same reach.
pub const SCROLLBACK_HISTORY_LINES: i32 = 10_000;

/// What [`TmuxManager::capture_scrollback`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scrollback {
    /// The pane's program is on the alternate screen, so tmux holds no
    /// history for what it shows.
    AlternateScreen,
    /// History plus the screen, `\n`-separated with SGR escapes, and how
    /// many lines that is.
    History { content: String, lines: usize },
}

/// Mouse reporting a pane's program asked for (DECSET 1000/1002/1003),
/// and the encoding it wants reports in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseReporting {
    Off,
    /// SGR encoding (DECSET 1006): `ESC [ < b ; x ; y M`.
    Sgr,
    /// The original X10-style byte encoding: `ESC [ M b x y`.
    Legacy,
}

/// The cursor and the modes of a pane that decide how a GUI scrolls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneTerminalModes {
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub alternate_screen: bool,
    pub mouse: MouseReporting,
}

impl PaneTerminalModes {
    const FORMAT: &'static str =
        "#{cursor_x} #{cursor_y} #{alternate_on} #{mouse_any_flag} #{mouse_sgr_flag}";

    fn parse(output: &str) -> Option<Self> {
        let fields: Vec<u16> = output
            .split_whitespace()
            .map(|field| field.parse().ok())
            .collect::<Option<_>>()?;
        let [cursor_x, cursor_y, alternate, mouse_any, mouse_sgr] = fields[..] else {
            return None;
        };
        let mouse = match (mouse_any != 0, mouse_sgr != 0) {
            (false, _) => MouseReporting::Off,
            (true, true) => MouseReporting::Sgr,
            (true, false) => MouseReporting::Legacy,
        };
        Some(Self {
            cursor_x,
            cursor_y,
            alternate_screen: alternate != 0,
            mouse,
        })
    }
}

pub struct TmuxManager;

/// AppRun redirects Python into its image even though AMF does not bundle a
/// Python installation. Do not let a newly started tmux server retain those
/// redirects for every shell and harness it launches. Keep host Python paths
/// and leave the GUI's own GTK/WebKit environment untouched.
#[cfg(any(target_os = "linux", test))]
fn configure_tmux_python_environment(
    command: &mut Command,
    app_dir: Option<&OsStr>,
    python_home: Option<&OsStr>,
    python_path: Option<&OsStr>,
) {
    let Some(app_dir) = app_dir.filter(|dir| Path::new(dir).is_absolute()) else {
        return;
    };
    let app_dir = Path::new(app_dir);
    if python_home.is_some_and(|home| Path::new(home) == app_dir.join("usr")) {
        command.env_remove("PYTHONHOME");
    }
    if let Some(python_path) = python_path {
        let mut paths = std::env::split_paths(python_path);
        if paths.next().as_deref() == Some(app_dir.join("usr/share/pyshared").as_path())
            && let Ok(host_paths) = std::env::join_paths(paths)
        {
            command.env("PYTHONPATH", host_paths);
        }
    }
}

static TMUX_CONTROL_MODE_ENABLED: AtomicBool = AtomicBool::new(true);

/// Strip a tmux control-mode line's trailing CR/LF and the `-CC` PTY
/// wrapper's DCS framing (`\eP1000p` ... `\e\`) some tmux versions add
/// around each line when the client is attached to a real PTY (see
/// `TmuxManager::spawn_control_mode_view_client`). Shared by the TUI's
/// control-mode view worker and the GUI terminal transport -- both read
/// lines off the same kind of client and need the same framing removed
/// before matching on `%`-prefixed notifications.
pub(crate) fn sanitize_tmux_control_line(line: &str) -> &str {
    let line = line.trim_end_matches(['\r', '\n']);
    let line = line.strip_prefix("\u{1b}P1000p").unwrap_or(line);
    line.strip_suffix("\u{1b}\\").unwrap_or(line)
}

/// Extract `(pane_id, payload)` from a control-mode `%output`/`%extended-output`
/// notification line, or `None` for any other line. The payload is the
/// notification's own escaped text -- both consumers of this (the TUI's
/// control-mode worker and the GUI terminal transport) use it purely as a
/// dirty-signal for the pane named by `pane_id`, then re-fetch real content
/// via `capture_pane_ansi` (the GUI's `gui_terminal::capture_frame`) rather than decoding
/// this payload directly; see the inline comment on the control stream in
/// `App::run_control_mode_view_worker` (`src/app/mod.rs`) for why.
pub(crate) fn parse_tmux_output_notification(line: &str) -> Option<(&str, &str)> {
    if let Some(rest) = line.strip_prefix("%output ") {
        return rest.split_once(' ');
    }

    let rest = line.strip_prefix("%extended-output ")?;
    let (metadata, payload) = rest.split_once(" : ")?;
    let pane_id = metadata.split_whitespace().next()?;
    Some((pane_id, payload))
}

pub struct SpawnedTmuxCommand {
    pub child: Child,
    pub output_rx: Receiver<String>,
}

pub struct SpawnedTmuxControlClient {
    pub child: Child,
    writer: TmuxInputWriter,
    output_rx: Receiver<String>,
}

impl SpawnedTmuxControlClient {
    pub fn send_command(&mut self, command: &str) -> Result<()> {
        self.writer.write_command(command)
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<String>> {
        match self.output_rx.recv_timeout(timeout) {
            Ok(line) => Ok(Some(line)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                bail!("tmux control client output stream disconnected");
            }
        }
    }

    pub fn try_recv(&self) -> Result<Option<String>> {
        match self.output_rx.try_recv() {
            Ok(line) => Ok(Some(line)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                bail!("tmux control client output stream disconnected");
            }
        }
    }

    pub fn is_running(&mut self) -> Result<bool> {
        Ok(self
            .child
            .try_wait()
            .context("Failed to poll tmux control client process")?
            .is_none())
    }

    pub fn wait_for_token(&mut self, token: &str, timeout: Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if !self.is_running()? {
                bail!("tmux control client exited before acknowledging readiness");
            }

            let now = std::time::Instant::now();
            if now >= deadline {
                bail!("timed out waiting for tmux control client readiness");
            }

            let remaining = deadline.saturating_duration_since(now);
            match self.recv_timeout(remaining.min(Duration::from_millis(25)))? {
                Some(line) => {
                    log_to_file(
                        LogLevel::Debug,
                        "tmux",
                        &format!("tmux control view recv: {line}"),
                    );
                    if line.contains(token) {
                        return Ok(());
                    }
                }
                None => continue,
            }
        }
    }
}

impl Drop for SpawnedTmuxControlClient {
    fn drop(&mut self) {
        let _ = self.send_command("detach-client\n");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct PersistentTmuxInputClient {
    child: Child,
    writer: TmuxInputWriter,
    output_rx: Receiver<String>,
}

impl Drop for PersistentTmuxInputClient {
    fn drop(&mut self) {
        let _ = self.send_command("detach-client\n");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum TmuxInputWriter {
    #[allow(dead_code)] // alternate transport, not constructed currently
    Pipe(std::process::ChildStdin),
    #[cfg(unix)]
    Pty(File),
}

impl TmuxInputWriter {
    fn write_command(&mut self, command: &str) -> Result<()> {
        match self {
            Self::Pipe(stdin) => {
                stdin
                    .write_all(command.as_bytes())
                    .context("Failed to write tmux input command")?;
                stdin.flush().context("Failed to flush tmux input command")
            }
            #[cfg(unix)]
            Self::Pty(writer) => {
                writer
                    .write_all(command.as_bytes())
                    .context("Failed to write tmux PTY input command")?;
                writer
                    .flush()
                    .context("Failed to flush tmux PTY input command")
            }
        }
    }
}

impl PersistentTmuxInputClient {
    fn send_command(&mut self, command: &str) -> Result<()> {
        self.writer.write_command(command)
    }

    fn is_running(&mut self) -> Result<bool> {
        Ok(self
            .child
            .try_wait()
            .context("Failed to poll tmux input client process")?
            .is_none())
    }

    fn wait_for_token(&mut self, token: &str, timeout: Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if !self.is_running()? {
                bail!("tmux input client exited before acknowledging readiness");
            }

            let now = std::time::Instant::now();
            if now >= deadline {
                bail!("timed out waiting for tmux input client readiness");
            }

            let remaining = deadline.saturating_duration_since(now);
            match self
                .output_rx
                .recv_timeout(remaining.min(Duration::from_millis(25)))
            {
                Ok(line) => {
                    log_to_file(
                        LogLevel::Debug,
                        "tmux",
                        &format!("tmux control recv: {line}"),
                    );
                    if line.contains(token) {
                        return Ok(());
                    }
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("tmux input client output stream disconnected");
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TmuxInputTransportMode {
    Direct,
    ControlPty,
}

#[derive(Debug, Clone)]
struct TmuxRuntime {
    binary: OsString,
    socket: Option<PathBuf>,
    manages_private_socket: bool,
}

impl TmuxRuntime {
    fn detect() -> Self {
        let tmux_env = std::env::var("TMUX").ok();
        let socket_override = std::env::var_os("AMF_TMUX_SOCKET").map(PathBuf::from);
        let binary_override = std::env::var_os("AMF_TMUX_BIN");
        Self::detect_from_env(
            tmux_env.as_deref(),
            socket_override,
            binary_override,
            Self::env_flag_enabled("AMF_TMUX_DEDICATED_SOCKET")
                || TMUX_CONTROL_MODE_ENABLED.load(AtomicOrdering::Relaxed),
        )
    }

    fn detect_from_env(
        tmux_env: Option<&str>,
        socket_override: Option<PathBuf>,
        binary_override: Option<OsString>,
        using_dedicated_socket: bool,
    ) -> Self {
        let using_existing_tmux = tmux_env.is_some();
        let inherits_ambient_tmux = using_existing_tmux && !using_dedicated_socket;

        let binary = binary_override
            .or_else(|| {
                if inherits_ambient_tmux {
                    None
                } else {
                    Self::bundled_binary()
                }
            })
            .unwrap_or_else(|| OsString::from("tmux"));

        let (socket, manages_private_socket) = if let Some(socket) = socket_override {
            (Some(socket), false)
        } else if using_dedicated_socket {
            (Some(Self::dedicated_socket_path()), true)
        } else if let Some(socket) = tmux_env.and_then(Self::socket_from_tmux_env) {
            (Some(socket), false)
        } else if using_existing_tmux {
            (None, false)
        } else {
            (Some(Self::private_socket_path()), true)
        };

        Self {
            binary,
            socket,
            manages_private_socket,
        }
    }

    fn env_flag_enabled(key: &str) -> bool {
        std::env::var(key)
            .ok()
            .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "on" | "ON"))
    }

    fn bundled_binary() -> Option<OsString> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        Self::bundled_binary_in(dir)
    }

    fn bundled_binary_in(dir: &Path) -> Option<OsString> {
        for candidate in ["tmux", "tmux-real"] {
            let bundled = dir.join(candidate);
            if bundled.is_file() {
                return Some(bundled.into_os_string());
            }
        }

        None
    }

    fn socket_from_tmux_env(value: &str) -> Option<PathBuf> {
        let socket = value.split(',').next()?.trim();
        if socket.is_empty() {
            None
        } else {
            Some(PathBuf::from(socket))
        }
    }

    #[allow(dead_code)] // exercised only by unit tests
    fn owns_tmux_env_client(&self, tmux_env: Option<&str>) -> bool {
        let Some(tmux_env) = tmux_env else {
            return false;
        };

        match &self.socket {
            Some(socket) => Self::socket_from_tmux_env(tmux_env)
                .is_some_and(|tmux_socket| tmux_socket == *socket),
            None => true,
        }
    }

    fn state_dir() -> PathBuf {
        dirs::state_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("amf")
    }

    fn private_socket_path() -> PathBuf {
        Self::state_dir().join("tmux.sock")
    }

    fn dedicated_socket_path() -> PathBuf {
        Self::state_dir().join("managed-tmux.sock")
    }

    /// Points a test binary at a tmux server of its own. Without this, tests
    /// that drive real tmux (the `gui_terminal` control-client suite) share
    /// whatever server `detect` resolves to -- the user's live AMF socket by
    /// default, and also when run from inside an AMF session, which exports
    /// `AMF_TMUX_SOCKET` -- so a tmux crash they trigger takes the user's
    /// sessions with it (tmux 3.2a segfaults under that suite's control-client
    /// churn). That is also why `AMF_TMUX_SOCKET` is deliberately not honored
    /// here. The socket is per process, so concurrent `cargo test` runs don't
    /// share one either; the server exits on its own once the last test
    /// session is killed.
    #[cfg(test)]
    fn isolated_for_tests(self) -> Self {
        let socket = TmuxManager::isolated_test_socket(std::process::id());
        Self {
            socket: Some(socket),
            manages_private_socket: true,
            ..self
        }
    }

    fn launch_path_override(&self) -> Option<OsString> {
        Self::prepend_binary_dir_to_path(&self.binary)
    }

    fn prepend_binary_dir_to_path(binary: &OsString) -> Option<OsString> {
        let binary_path = PathBuf::from(binary);
        let dir = binary_path.parent()?;
        let current_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![dir.to_path_buf()];

        // Add mise install directories
        if let Some(home) = dirs::home_dir() {
            let mise_base = home.join(".local/share/mise/installs");
            // Add codex and node (dynamically find versions in case they change)
            if let Ok(entries) = std::fs::read_dir(&mise_base) {
                for entry in entries.flatten() {
                    let tool_dir = entry.path();
                    if let Ok(versions) = std::fs::read_dir(&tool_dir) {
                        for version in versions.flatten() {
                            let bin_dir = version.path().join("bin");
                            if bin_dir.exists() {
                                paths.push(bin_dir);
                            }
                        }
                    }
                }
            }
        }

        paths.extend(std::env::split_paths(&current_path));
        std::env::join_paths(paths).ok()
    }
}

impl TmuxManager {
    const CONTROL_CLIENT_TERMINAL_FEATURES_OPTION: &'static str = "terminal-features[99]";
    const CONTROL_CLIENT_TERMINAL_FEATURES: &'static str = "xterm*:hyperlinks";

    pub fn configure_control_mode(enabled: bool) {
        TMUX_CONTROL_MODE_ENABLED.store(enabled, AtomicOrdering::Relaxed);
    }

    fn input_transport_mode() -> TmuxInputTransportMode {
        if let Ok(value) = std::env::var("AMF_TMUX_INPUT_TRANSPORT") {
            match value.trim() {
                "control-pty" | "pty" => return TmuxInputTransportMode::ControlPty,
                _ => return TmuxInputTransportMode::Direct,
            }
        }

        if cfg!(target_os = "macos") {
            return TmuxInputTransportMode::Direct;
        }

        if TmuxRuntime::env_flag_enabled("AMF_EXPERIMENTAL_PERSISTENT_TMUX_INPUT") {
            return TmuxInputTransportMode::ControlPty;
        }

        if TMUX_CONTROL_MODE_ENABLED.load(AtomicOrdering::Relaxed)
            && Self::control_mode_compatible()
        {
            TmuxInputTransportMode::ControlPty
        } else {
            TmuxInputTransportMode::Direct
        }
    }

    pub fn uses_control_pty_input() -> bool {
        Self::input_transport_mode() == TmuxInputTransportMode::ControlPty
    }

    /// tmux version reported by the client binary (`tmux -V`).
    #[cfg(not(test))]
    fn client_version() -> Option<String> {
        let output = Self::command().arg("-V").output().ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let version = stdout.trim().trim_start_matches("tmux").trim();
        (!version.is_empty()).then(|| version.to_string())
    }

    /// tmux version of the server currently running on our socket, if any.
    #[cfg(not(test))]
    fn server_version() -> Option<String> {
        let output = Self::command()
            .args(["display-message", "-p", "#{version}"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (!version.is_empty()).then_some(version)
    }

    fn versions_compatible(client: Option<&str>, server: Option<&str>) -> bool {
        match (client, server) {
            (Some(client), Some(server)) => client == server,
            // No running server: this process will start one with its
            // own binary, so the versions will match.
            _ => true,
        }
    }

    /// A `-CC attach` from a tmux client whose version differs from the
    /// server hangs without producing any output (e.g. a 3.6a client
    /// against a bundled 3.4 server), so every control-mode spawn would
    /// burn its readiness timeout and fall back. Detect the mismatch
    /// once and skip control mode entirely.
    #[cfg(not(test))]
    fn control_mode_compatible() -> bool {
        static COMPAT: OnceLock<bool> = OnceLock::new();
        *COMPAT.get_or_init(|| {
            let client = Self::client_version();
            let server = Self::server_version();
            let compatible = Self::versions_compatible(client.as_deref(), server.as_deref());
            if !compatible {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!(
                        "tmux client version {} does not match server version {} on this socket; disabling control-mode transport (falling back to direct tmux commands)",
                        client.as_deref().unwrap_or("?"),
                        server.as_deref().unwrap_or("?")
                    ),
                );
            }
            compatible
        })
    }

    /// Tests must not depend on the host's running tmux server.
    #[cfg(test)]
    fn control_mode_compatible() -> bool {
        true
    }

    /// Whether long-lived control-mode clients (`-C`/`-CC`) can talk to
    /// the server on our socket. Used by the observer as well as the
    /// input/view transports.
    pub(crate) fn control_clients_compatible() -> bool {
        Self::control_mode_compatible()
    }

    fn cli_binary_override() -> &'static OnceLock<Option<PathBuf>> {
        static CLI_BINARY: OnceLock<Option<PathBuf>> = OnceLock::new();
        &CLI_BINARY
    }

    /// Name the `amf` CLI that sessions' hook scripts run as `$AMF_BIN`
    /// (`amf notify`, the diff-review hooks, ...). Only a host that is *not*
    /// the CLI needs this -- the GUI, whose own executable would open a new
    /// window per hook event. `None` omits `AMF_BIN`, so the scripts fall back
    /// to `amf` on `PATH`. First call wins; call it before launching sessions.
    pub(crate) fn set_cli_binary(path: Option<PathBuf>) {
        let _ = Self::cli_binary_override().set(path);
    }

    fn cli_binary() -> Option<PathBuf> {
        match Self::cli_binary_override().get() {
            Some(path) => path.clone(),
            None => std::env::current_exe().ok().and_then(usable_cli_binary),
        }
    }

    fn runtime() -> &'static TmuxRuntime {
        static RUNTIME: OnceLock<TmuxRuntime> = OnceLock::new();
        RUNTIME.get_or_init(|| {
            #[cfg(not(test))]
            let runtime = TmuxRuntime::detect();
            #[cfg(test)]
            let runtime = TmuxRuntime::detect().isolated_for_tests();
            runtime
        })
    }

    #[cfg(test)]
    pub(crate) fn isolated_test_socket(pid: u32) -> PathBuf {
        std::env::temp_dir()
            .join(format!("amf-test-tmux-{pid}"))
            .join("tmux.sock")
    }

    pub(crate) fn command() -> Command {
        let runtime = Self::runtime();
        let mut command = Command::new(&runtime.binary);
        #[cfg(target_os = "linux")]
        configure_tmux_python_environment(
            &mut command,
            std::env::var_os("APPDIR").as_deref(),
            std::env::var_os("PYTHONHOME").as_deref(),
            std::env::var_os("PYTHONPATH").as_deref(),
        );
        if let Some(socket) = &runtime.socket {
            if let Some(parent) = socket.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            command.arg("-S").arg(socket);
        }
        command.env("AMF_TMUX_BIN", &runtime.binary);
        if let Some(socket) = &runtime.socket {
            command.env("AMF_TMUX_SOCKET", socket);
        }
        command
    }

    pub(crate) fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    fn shell_env_parts(include_path: bool) -> Vec<String> {
        let runtime = Self::runtime();
        let mut parts = vec![format!(
            "AMF_TMUX_BIN={}",
            Self::shell_quote(&runtime.binary.to_string_lossy())
        )];

        if let Some(exe) = Self::cli_binary() {
            parts.push(format!(
                "AMF_BIN={}",
                Self::shell_quote(&exe.to_string_lossy())
            ));
        }

        if let Some(socket) = &runtime.socket {
            parts.push(format!(
                "AMF_TMUX_SOCKET={}",
                Self::shell_quote(&socket.to_string_lossy())
            ));
        }

        if include_path && let Some(path) = runtime.launch_path_override() {
            parts.push(format!(
                "PATH={}",
                Self::shell_quote(&path.to_string_lossy())
            ));
        }

        parts
    }

    fn shell_env_with(extra: &[(&str, &str)]) -> String {
        let mut parts = Self::shell_env_parts(false);
        for (key, value) in extra {
            parts.push(format!("{key}={}", Self::shell_quote(value)));
        }
        format!("env {}", parts.join(" "))
    }

    fn shell_launch_env_with(extra: &[(&str, &str)]) -> String {
        let mut parts = Self::shell_env_parts(true);
        for (key, value) in extra {
            parts.push(format!("{key}={}", Self::shell_quote(value)));
        }
        format!("env {}", parts.join(" "))
    }

    pub fn shell_env_prefix(extra: &[(&str, &str)]) -> String {
        Self::shell_env_with(extra)
    }

    pub(crate) fn agent_launch_env(
        session: &str,
        window: &str,
        feature_session_id: &str,
    ) -> String {
        Self::shell_launch_env_with(&[
            ("AMF_ACTIVE", "1"),
            ("AMF_SESSION", session),
            ("AMF_TMUX_SESSION", session),
            ("AMF_TMUX_WINDOW", window),
            ("AMF_FEATURE_SESSION_ID", feature_session_id),
        ])
    }

    fn agent_launch_command(cmd: String) -> String {
        format!("printf '\\033[2J\\033[H'; {cmd}")
    }

    fn pane_default_terminal() -> Option<String> {
        if let Some(value) = std::env::var_os("AMF_TMUX_DEFAULT_TERMINAL") {
            let value = value.to_string_lossy().trim().to_string();
            return if value.is_empty() { None } else { Some(value) };
        }

        if cfg!(target_os = "macos") {
            // macOS's system terminfo lacks tmux-256color and screen-256color;
            // xterm-256color is in the system terminfo at /usr/share/terminfo/.
            Some("xterm-256color".to_string())
        } else {
            None
        }
    }

    fn should_set_global_default_terminal() -> bool {
        Self::runtime().manages_private_socket
            || std::env::var_os("AMF_TMUX_DEFAULT_TERMINAL").is_some()
    }

    #[allow(dead_code)] // exercised only by unit tests
    fn global_default_terminal_args(
        term: &str,
        bootstrap_session: Option<&str>,
    ) -> Vec<Vec<String>> {
        let mut commands = Vec::new();

        if let Some(bootstrap_session) = bootstrap_session {
            commands.push(vec![
                "new-session".to_string(),
                "-d".to_string(),
                "-s".to_string(),
                bootstrap_session.to_string(),
            ]);
        }

        commands.push(vec![
            "set-option".to_string(),
            "-g".to_string(),
            "default-terminal".to_string(),
            term.to_string(),
        ]);

        if let Some(bootstrap_session) = bootstrap_session {
            commands.push(vec![
                "kill-session".to_string(),
                "-t".to_string(),
                bootstrap_session.to_string(),
            ]);
        }

        commands
    }

    fn set_global_default_terminal_if_needed() -> Result<()> {
        let Some(term) = Self::pane_default_terminal() else {
            return Ok(());
        };
        if !Self::should_set_global_default_terminal() {
            return Ok(());
        }

        let bootstrap_session = Self::runtime()
            .manages_private_socket
            .then(|| format!("__amf-bootstrap-{}", Uuid::new_v4().simple()));

        if let Some(session) = bootstrap_session.as_deref() {
            Self::run_with_private_socket_recovery(
                &["new-session", "-d", "-s", session],
                "Failed to start tmux server for default terminal configuration",
                "tmux new-session failed",
            )?;
        }

        let result = Self::run_with_private_socket_recovery(
            &["set-option", "-g", "default-terminal", &term],
            "Failed to configure tmux default terminal",
            "tmux set-option failed",
        );

        if let Some(session) = bootstrap_session.as_deref() {
            let _ = Self::run(
                &["kill-session", "-t", session],
                "Failed to clean up tmux bootstrap session",
                "tmux kill-session failed",
            );
        }

        result
    }

    fn set_session_default_terminal_if_needed(session: &str) -> Result<()> {
        let Some(term) = Self::pane_default_terminal() else {
            return Ok(());
        };

        Self::run(
            &["set-option", "-t", session, "default-terminal", &term],
            "Failed to configure tmux session default terminal",
            "tmux set-option failed",
        )
    }

    /// tmux argv that declares control-client terminals hyperlink-capable, or
    /// `None` when AMF does not own the tmux server (an external server keeps
    /// whatever the user configured).
    fn control_client_terminal_features_args(manages_private_socket: bool) -> Option<Vec<String>> {
        manages_private_socket.then(|| {
            vec![
                "set-option".to_string(),
                "-g".to_string(),
                Self::CONTROL_CLIENT_TERMINAL_FEATURES_OPTION.to_string(),
                Self::CONTROL_CLIENT_TERMINAL_FEATURES.to_string(),
            ]
        })
    }

    fn configure_control_client_terminal_features() {
        let Some(args) =
            Self::control_client_terminal_features_args(Self::runtime().manages_private_socket)
        else {
            return;
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();

        if let Err(err) = Self::run(
            &args,
            "Failed to configure tmux control-client terminal features",
            "tmux set-option failed",
        ) {
            // Hyperlinks are an enhancement, so an older tmux without
            // terminal-features support must not prevent sessions from
            // starting or being viewed.
            log_to_file(
                LogLevel::Warn,
                "tmux",
                &format!("Could not enable OSC 8 hyperlinks for tmux control clients: {err}"),
            );
        }
    }

    fn output(args: &[&str], context: &str) -> Result<Output> {
        Self::command()
            .args(args)
            .output()
            .with_context(|| context.to_string())
    }

    fn command_error(output: &Output, fallback: &str) -> String {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !stderr.is_empty() {
            return format!("{fallback}: {stderr}");
        }

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !stdout.is_empty() {
            return format!("{fallback}: {stdout}");
        }

        fallback.to_string()
    }

    fn run(args: &[&str], context: &str, failure: &str) -> Result<()> {
        let output = Self::output(args, context)?;
        if output.status.success() {
            Ok(())
        } else {
            bail!("{}", Self::command_error(&output, failure));
        }
    }

    fn load_buffer_from_stdin(text: &str) -> Result<()> {
        let mut child = Self::command()
            .args(["load-buffer", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Failed to set tmux buffer")?;
        // Always reap the child, even if the write fails: tmux exiting early
        // (e.g. no server) surfaces as a broken pipe here, and its stderr is
        // the more useful error.
        let written = child
            .stdin
            .take()
            .map_or(Ok(()), |mut stdin| stdin.write_all(text.as_bytes()));
        let output = child
            .wait_with_output()
            .context("Failed to set tmux buffer")?;
        if !output.status.success() {
            bail!(
                "{}",
                Self::command_error(&output, "tmux load-buffer failed")
            );
        }
        written.context("Failed to write text to tmux load-buffer")
    }

    fn output_indicates_socket_startup_failure(output: &Output) -> bool {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = format!("{stderr}\n{stdout}").to_ascii_lowercase();

        detail.contains("server exited unexpectedly")
            || detail.contains("error connecting to")
            || detail.contains("no server running")
            || detail.contains("couldn't create socket")
    }

    fn private_socket_server_responding() -> bool {
        Self::command()
            .arg("list-sessions")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    fn remove_stale_socket_file(socket: &Path) -> bool {
        let metadata = match fs::symlink_metadata(socket) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };

        #[cfg(unix)]
        if !metadata.file_type().is_socket() {
            log_to_file(
                LogLevel::Warn,
                "tmux",
                &format!(
                    "Refusing to remove AMF tmux socket path because it is not a socket: {}",
                    socket.display()
                ),
            );
            return false;
        }

        match fs::remove_file(socket) {
            Ok(()) => {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!(
                        "Removed stale AMF tmux socket and will retry session start: {}",
                        socket.display()
                    ),
                );
                true
            }
            Err(err) => {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!(
                        "Failed to remove stale AMF tmux socket {}: {err}",
                        socket.display()
                    ),
                );
                false
            }
        }
    }

    fn should_retry_after_private_socket_cleanup(args: &[&str], output: &Output) -> bool {
        if !matches!(args.first().copied(), Some("new-session" | "set-option")) {
            return false;
        }

        let runtime = Self::runtime();
        let Some(socket) = runtime.socket.as_ref() else {
            return false;
        };

        runtime.manages_private_socket
            && socket.exists()
            && Self::output_indicates_socket_startup_failure(output)
            && !Self::private_socket_server_responding()
    }

    fn run_with_private_socket_recovery(args: &[&str], context: &str, failure: &str) -> Result<()> {
        let output = Self::output(args, context)?;
        if output.status.success() {
            return Ok(());
        }

        if Self::should_retry_after_private_socket_cleanup(args, &output)
            && let Some(socket) = Self::runtime().socket.as_ref()
            && Self::remove_stale_socket_file(socket)
        {
            let retry_output = Self::output(args, context)?;
            if retry_output.status.success() {
                return Ok(());
            }
            bail!("{}", Self::command_error(&retry_output, failure));
        }

        bail!("{}", Self::command_error(&output, failure));
    }

    fn stream_child_output<R: Read + Send + 'static>(reader: Option<R>, tx: mpsc::Sender<String>) {
        if let Some(reader) = reader {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(reader);
                let mut buf = [0u8; 8192];
                let mut line = Vec::with_capacity(8192);

                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }

                    for &byte in &buf[..n] {
                        line.push(byte);
                        let is_line_end =
                            matches!(byte, b'\n' | b'\r') || line.ends_with(b"\x1b\\");
                        if is_line_end {
                            let text = String::from_utf8_lossy(&line).into_owned();
                            let _ = tx.send(text);
                            line.clear();
                        }
                    }
                }

                if !line.is_empty() {
                    let text = String::from_utf8_lossy(&line).into_owned();
                    let _ = tx.send(text);
                }
            });
        }
    }

    fn spawn(args: &[&str], context: &str) -> Result<SpawnedTmuxCommand> {
        let mut child = Self::command()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| context.to_string())?;

        let (tx, rx) = mpsc::channel();
        Self::stream_child_output(child.stdout.take(), tx.clone());
        Self::stream_child_output(child.stderr.take(), tx);

        Ok(SpawnedTmuxCommand {
            child,
            output_rx: rx,
        })
    }

    /// A control-mode `refresh-client -A` line for one pane. The `%pane:action`
    /// argument must be quoted: tmux's command parser reads a bare word that
    /// starts with `%` as a directive (`%if`, `%hidden`, ...) unless it is all
    /// digits, so an unquoted `%12:on` is a "parse error: syntax error".
    pub(crate) fn refresh_client_pane_command(pane_id: &str, action: &str) -> String {
        format!(
            "refresh-client -A {}\n",
            Self::tmux_command_quote(&format!("{pane_id}:{action}"))
        )
    }

    // Control-mode commands go through tmux's parser, which expands variables
    // inside double quotes. Escape dollars as well as quotes/backslashes so
    // text and targets reach tmux literally; keep control bytes on one line.
    fn tmux_command_quote(value: &str) -> String {
        let mut quoted = String::with_capacity(value.len() + 2);
        quoted.push('"');
        for ch in value.chars() {
            match ch {
                '\\' => quoted.push_str("\\\\"),
                '"' => quoted.push_str("\\\""),
                '$' => quoted.push_str("\\$"),
                '\n' => quoted.push_str("\\n"),
                '\r' => quoted.push_str("\\r"),
                '\t' => quoted.push_str("\\t"),
                _ => quoted.push(ch),
            }
        }
        quoted.push('"');
        quoted
    }

    fn input_clients() -> &'static Mutex<HashMap<String, PersistentTmuxInputClient>> {
        static INPUT_CLIENTS: OnceLock<Mutex<HashMap<String, PersistentTmuxInputClient>>> =
            OnceLock::new();
        INPUT_CLIENTS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn cleaned_control_sessions() -> &'static Mutex<HashSet<String>> {
        static CLEANED_CONTROL_SESSIONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        CLEANED_CONTROL_SESSIONS.get_or_init(|| Mutex::new(HashSet::new()))
    }

    fn bypassed_control_input_sessions() -> &'static Mutex<HashSet<String>> {
        static BYPASSED_CONTROL_INPUT_SESSIONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        BYPASSED_CONTROL_INPUT_SESSIONS.get_or_init(|| Mutex::new(HashSet::new()))
    }

    fn ensure_stale_control_clients_detached(session: &str) {
        {
            let Ok(mut cleaned) = Self::cleaned_control_sessions().lock() else {
                return;
            };
            if !cleaned.insert(session.to_string()) {
                return;
            }
        }

        let output = match Self::command()
            .args([
                "list-clients",
                "-t",
                session,
                "-F",
                "#{client_name}\t#{client_flags}",
            ])
            .output()
        {
            Ok(output) => output,
            Err(err) => {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!("Failed to list tmux control clients for cleanup: {err}"),
                );
                return;
            }
        };

        if !output.status.success() {
            return;
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut detached = 0usize;
        for line in stdout.lines() {
            let Some((client_name, flags)) = line.split_once('\t') else {
                continue;
            };
            if flags.contains("control-mode")
                && (flags.contains("ignore-size") || flags.contains("no-output"))
            {
                let _ = Self::command()
                    .args(["detach-client", "-t", client_name])
                    .status();
                detached += 1;
            }
        }

        if detached > 0 {
            log_to_file(
                LogLevel::Warn,
                "tmux",
                &format!("Detached {detached} stale tmux control client(s) for session {session}"),
            );
        }
    }

    fn control_client_count(session: &str) -> usize {
        let Ok(output) = Self::command()
            .args(["list-clients", "-t", session, "-F", "#{client_flags}"])
            .output()
        else {
            return 0;
        };

        if !output.status.success() {
            return 0;
        }

        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|flags| flags.contains("control-mode"))
            .count()
    }

    fn should_bypass_control_input(session: &str) -> bool {
        const MAX_CONTROL_CLIENTS_BEFORE_DIRECT_FALLBACK: usize = 16;
        if let Ok(bypassed) = Self::bypassed_control_input_sessions().lock()
            && bypassed.contains(session)
        {
            return true;
        }

        let count = Self::control_client_count(session);
        if count <= MAX_CONTROL_CLIENTS_BEFORE_DIRECT_FALLBACK {
            return false;
        }

        if let Ok(mut bypassed) = Self::bypassed_control_input_sessions().lock() {
            bypassed.insert(session.to_string());
        }

        log_to_file(
            LogLevel::Warn,
            "tmux",
            &format!(
                "Bypassing persistent tmux control input for session {session}; found {count} control clients"
            ),
        );
        true
    }

    fn mark_control_input_bypassed(session: &str, reason: &str) {
        if let Ok(mut bypassed) = Self::bypassed_control_input_sessions().lock() {
            bypassed.insert(session.to_string());
        }
        log_to_file(
            LogLevel::Warn,
            "tmux",
            &format!("Bypassing persistent tmux control input for session {session}: {reason}"),
        );
    }

    #[cfg(unix)]
    fn open_pty(cols: u16, rows: u16) -> Result<(File, File)> {
        let mut master = -1;
        let mut slave = -1;
        #[cfg(target_os = "macos")]
        let mut winsize = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        #[cfg(not(target_os = "macos"))]
        let winsize = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };

        // The TUI always runs on a terminal and seeds the PTY from stdin's
        // attributes. The GUI usually has no terminal on stdin (a desktop
        // launch, or stdin piped by `npm`/`cargo`), where `tcgetattr` fails
        // with ENOTTY; it gets the PTY's own defaults, made raw below.
        let from_stdin = unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut termios) } == 0;
        if from_stdin {
            unsafe { libc::cfmakeraw(&mut termios) };
        }

        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                if from_stdin {
                    &mut termios
                } else {
                    std::ptr::null_mut()
                },
                &mut winsize,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                if from_stdin {
                    &termios
                } else {
                    std::ptr::null()
                },
                &winsize,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error())
                .context("Failed to open PTY for tmux control client");
        }

        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };

        if !from_stdin {
            let fd = slave.as_raw_fd();
            unsafe {
                if libc::tcgetattr(fd, &mut termios) == -1 {
                    return Err(std::io::Error::last_os_error())
                        .context("Failed to read terminal attributes for tmux PTY");
                }
                libc::cfmakeraw(&mut termios);
                if libc::tcsetattr(fd, libc::TCSANOW, &termios) == -1 {
                    return Err(std::io::Error::last_os_error())
                        .context("Failed to set terminal attributes for tmux PTY");
                }
            }
        }

        Ok((master, slave))
    }

    #[cfg(unix)]
    fn spawn_input_client_control_pty(session: &str) -> Result<PersistentTmuxInputClient> {
        Self::configure_control_client_terminal_features();
        Self::ensure_stale_control_clients_detached(session);
        let (master, slave) = Self::open_pty(120, 40)?;
        let reader = master
            .try_clone()
            .context("Failed to clone tmux PTY reader")?;
        let stdin_slave = slave
            .try_clone()
            .context("Failed to clone tmux PTY stdin")?;
        let stdout_slave = slave
            .try_clone()
            .context("Failed to clone tmux PTY stdout")?;
        let slave_fd = slave.as_raw_fd();

        let mut child = Self::command();
        unsafe {
            child
                .args([
                    "-CC",
                    "attach-session",
                    "-f",
                    "no-output,ignore-size",
                    "-t",
                    session,
                ])
                .stdin(Stdio::from(stdin_slave))
                .stdout(Stdio::from(stdout_slave))
                .stderr(Stdio::from(slave))
                .pre_exec(move || {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
        }
        child.env_remove("TMUX").env_remove("TMUX_PANE");
        Self::apply_control_client_term_env(&mut child);

        let child = child
            .spawn()
            .with_context(|| format!("Failed to spawn PTY tmux input client for {session}"))?;

        let (tx, rx) = mpsc::channel();
        Self::stream_child_output(Some(reader), tx);

        let mut client = PersistentTmuxInputClient {
            child,
            writer: TmuxInputWriter::Pty(master),
            output_rx: rx,
        };
        let ready_token = format!("__AMF_INPUT_READY__{}__", std::process::id());
        client.send_command(&format!("display-message -p {ready_token}\n"))?;
        client.wait_for_token(&ready_token, Duration::from_millis(250))?;

        log_to_file(
            LogLevel::Debug,
            "tmux",
            &format!("Spawned ready PTY tmux input client for session {session}"),
        );

        Ok(client)
    }

    pub fn resolve_view_target_ids(session: &str, window: &str) -> Result<(String, String)> {
        let target = format!("{}:{}", session, window);
        let exact_target = format!("={session}:={window}");
        let output = Self::command()
            .args([
                "list-panes",
                "-t",
                &exact_target,
                "-F",
                "#{window_id} #{pane_id} #{pane_active}",
            ])
            .output()
            .context("Failed to resolve tmux view target IDs")?;

        if !output.status.success() {
            bail!("{}", Self::command_error(&output, "tmux list-panes failed"));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout
            .lines()
            .find_map(|line| {
                let mut parts = line.split_whitespace();
                match (parts.next(), parts.next(), parts.next(), parts.next()) {
                    (Some(window_id), Some(pane_id), Some("1"), None)
                        if window_id.starts_with('@') && pane_id.starts_with('%') =>
                    {
                        Some((window_id.to_string(), pane_id.to_string()))
                    }
                    _ => None,
                }
            })
            .ok_or_else(|| anyhow::anyhow!("tmux has no active pane for {target}"))
    }

    #[cfg(unix)]
    pub fn spawn_control_mode_view_client(
        session: &str,
        window: &str,
        pane_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<SpawnedTmuxControlClient> {
        Self::configure_control_client_terminal_features();
        Self::ensure_stale_control_clients_detached(session);
        let (master, slave) = Self::open_pty(cols, rows)?;
        let reader = master
            .try_clone()
            .context("Failed to clone tmux control PTY reader")?;
        let stdin_slave = slave
            .try_clone()
            .context("Failed to clone tmux control PTY stdin")?;
        let stdout_slave = slave
            .try_clone()
            .context("Failed to clone tmux control PTY stdout")?;
        let slave_fd = slave.as_raw_fd();

        let mut child = Self::command();
        unsafe {
            child
                .args(["-CC", "attach-session", "-f", "ignore-size", "-t", session])
                .stdin(Stdio::from(stdin_slave))
                .stdout(Stdio::from(stdout_slave))
                .stderr(Stdio::from(slave))
                .pre_exec(move || {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
        }
        child.env_remove("TMUX").env_remove("TMUX_PANE");
        Self::apply_control_client_term_env(&mut child);

        let child = child.spawn().with_context(|| {
            format!("Failed to spawn PTY tmux control view client for {session}")
        })?;

        let (tx, rx) = mpsc::channel();
        Self::stream_child_output(Some(reader), tx);

        let mut client = SpawnedTmuxControlClient {
            child,
            writer: TmuxInputWriter::Pty(master),
            output_rx: rx,
        };
        let target = format!("{session}:{window}");
        let quoted_target = Self::tmux_command_quote(&target);
        client.send_command(&format!("select-window -t {quoted_target}\n"))?;
        client.send_command(&Self::refresh_client_pane_command(pane_id, "on"))?;
        client.send_command(&format!("refresh-client -C {cols},{rows}\n"))?;
        let ready_token = format!("__AMF_VIEW_READY__{}__", std::process::id());
        client.send_command(&format!("display-message -p {ready_token}\n"))?;
        client.wait_for_token(&ready_token, Duration::from_millis(250))?;

        log_to_file(
            LogLevel::Debug,
            "tmux",
            &format!("Spawned ready PTY tmux control view client for {session}:{window}"),
        );

        Ok(client)
    }

    #[cfg(not(unix))]
    pub fn spawn_control_mode_view_client(
        _session: &str,
        _window: &str,
        _pane_id: &str,
        _cols: u16,
        _rows: u16,
    ) -> Result<SpawnedTmuxControlClient> {
        bail!("tmux PTY control view is only supported on Unix");
    }

    /// Apply a clean terminal environment to a control-mode client process.
    ///
    /// Removes `TERMINFO` and `TERMINFO_DIRS` so the process uses the
    /// compiled-in default terminfo paths rather than any user-set override
    /// (e.g. a Homebrew ncurses path that no longer exists). Sets `TERM` to
    /// `xterm-256color`, which is present in every system terminfo database.
    fn apply_control_client_term_env(cmd: &mut Command) {
        cmd.env_remove("TERMINFO").env_remove("TERMINFO_DIRS");
        cmd.env("TERM", "xterm-256color");
    }

    fn spawn_input_client(session: &str) -> Result<PersistentTmuxInputClient> {
        #[cfg(unix)]
        {
            return Self::spawn_input_client_control_pty(session);
        }

        #[allow(unreachable_code)]
        {
            bail!("tmux PTY control input is only supported on Unix");
        }
    }

    fn remove_input_client(session: &str) {
        if let Ok(mut clients) = Self::input_clients().lock()
            && let Some(mut client) = clients.remove(session)
        {
            let _ = client.child.kill();
        }
    }

    fn send_via_input_client<F>(session: &str, mut send: F) -> Result<()>
    where
        F: FnMut(&mut PersistentTmuxInputClient) -> Result<()>,
    {
        {
            let mut clients = Self::input_clients()
                .lock()
                .expect("tmux input client mutex poisoned");
            let needs_respawn = match clients.get_mut(session) {
                Some(client) => !client.is_running()?,
                None => false,
            };
            if needs_respawn {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!("Respawning dead tmux input client for session {session}"),
                );
                if let Some(mut client) = clients.remove(session) {
                    let _ = client.child.kill();
                }
            }
            let client = match clients.entry(session.to_string()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let client = match Self::spawn_input_client(session) {
                        Ok(client) => client,
                        Err(err) => {
                            Self::mark_control_input_bypassed(session, &err.to_string());
                            return Err(err);
                        }
                    };
                    entry.insert(client)
                }
            };
            if send(client).is_ok() {
                return Ok(());
            }
        }

        Self::remove_input_client(session);

        let mut clients = Self::input_clients()
            .lock()
            .expect("tmux input client mutex poisoned");
        let client = match clients.entry(session.to_string()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let client = match Self::spawn_input_client(session) {
                    Ok(client) => client,
                    Err(err) => {
                        Self::mark_control_input_bypassed(session, &err.to_string());
                        return Err(err);
                    }
                };
                entry.insert(client)
            }
        };
        send(client)
    }

    fn send_literal_direct(session: &str, window: &str, text: &str) -> Result<()> {
        let target = format!("{}:{}", session, window);
        Self::run(
            &["send-keys", "-t", &target, "-l", text],
            "Failed to send literal text to tmux",
            "tmux send-keys failed",
        )
    }

    fn send_key_name_direct(session: &str, window: &str, key_name: &str) -> Result<()> {
        let target = format!("{}:{}", session, window);
        Self::run(
            &["send-keys", "-t", &target, key_name],
            "Failed to send key to tmux",
            "tmux send-keys failed",
        )
    }

    fn send_keys_direct(session: &str, window: &str, keys: &str) -> Result<()> {
        let target = format!("{}:{}", session, window);
        Self::run(
            &["send-keys", "-t", &target, keys, "Enter"],
            "Failed to send keys to tmux",
            "tmux send-keys failed",
        )
    }

    fn write_agent_launch_script(command: &str) -> Result<PathBuf> {
        let path = std::env::temp_dir().join(format!("amf-agent-launch-{}.sh", Uuid::new_v4()));
        let script = format!("#!/bin/sh\nrm -f -- \"$0\"\n{command}\n");
        fs::write(&path, script).with_context(|| {
            format!(
                "Failed to write agent launch script at {}",
                path.to_string_lossy()
            )
        })?;
        Ok(path)
    }

    pub fn run_shell_command(session: &str, window: &str, command: &str) -> Result<()> {
        Self::run_shell_command_via_script_direct(
            session,
            window,
            command,
            "Failed to prepare shell command for tmux",
            "tmux shell command launch failed",
        )
    }

    fn run_shell_command_via_script_direct(
        session: &str,
        window: &str,
        command: &str,
        context: &'static str,
        failure: &'static str,
    ) -> Result<()> {
        let script = Self::write_agent_launch_script(command).context(context)?;
        let command = format!("sh {}", Self::shell_quote(&script.to_string_lossy()));
        Self::send_keys_direct(session, window, &command).with_context(|| failure.to_string())
    }

    /// Check if tmux is available
    pub fn check_available() -> Result<()> {
        let runtime = Self::runtime();
        let output = Self::command().arg("-V").output().with_context(|| {
            format!(
                "tmux is not installed or bundled. Looked for '{}'.",
                runtime.binary.to_string_lossy()
            )
        })?;
        if !output.status.success() {
            bail!(
                "{}",
                Self::command_error(&output, "tmux is not working correctly")
            );
        }
        let socket = runtime
            .socket
            .as_ref()
            .map(|socket| socket.display().to_string())
            .unwrap_or_else(|| "<ambient default>".to_string());
        let ownership = if runtime.manages_private_socket {
            "managed"
        } else {
            "external"
        };
        log_to_file(
            LogLevel::Info,
            "tmux",
            &format!(
                "Using tmux binary '{}' with {ownership} socket {socket}",
                runtime.binary.to_string_lossy()
            ),
        );
        Ok(())
    }

    /// Check if a tmux session exists
    pub fn session_exists(session: &str) -> bool {
        // tmux accepts an unqualified target as a unique prefix. That can
        // make a stopped feature appear to own another feature's session.
        let exact_target = format!("={session}");
        Self::command()
            .args(["has-session", "-t", &exact_target])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// List the window names of a tmux session.
    ///
    /// Empty when the session is gone or tmux cannot be reached, so callers get
    /// the same answer for "no such session" as for "no such window".
    pub fn list_windows(session: &str) -> Vec<String> {
        Self::command()
            .args(["list-windows", "-t", session, "-F", "#{window_name}"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `(session, window, last-activity unix seconds)` for every window on the
    /// server, in one call.
    ///
    /// tmux's own `window_activity` is the cheapest honest answer to "when did
    /// this agent last do anything": it is the time of the window's last
    /// output, it survives AMF restarts, and it needs no pane scraping.
    pub fn window_activity() -> Vec<(String, String, i64)> {
        Self::command()
            .args([
                "list-windows",
                "-a",
                "-F",
                "#{session_name}\t#{window_name}\t#{window_activity}",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| parse_window_activity(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    }

    /// `(session, window, pane pid)` for every pane on the server, in one
    /// call.
    ///
    /// The pid is the pane's *own* process — the shell tmux started there —
    /// not whatever that shell is currently running. Callers that want to know
    /// if something is running look for children of this pid.
    pub fn list_panes() -> Vec<(String, String, i64)> {
        Self::command()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{session_name}\t#{window_name}\t#{pane_pid}",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| parse_pane_list(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    }

    /// Whether a specific window is still present in a tmux session.
    ///
    /// A live session is not a live window: any other window — the terminal, a
    /// dev server — keeps the session alive after one process exits.
    pub fn window_exists(session: &str, window: &str) -> bool {
        Self::list_windows(session).iter().any(|w| w == window)
    }

    /// Create a new tmux session with a Claude Code window and a terminal window
    /// Create a new tmux session with a single named first
    /// window.
    pub fn create_session_with_window(
        session: &str,
        first_window: &str,
        workdir: &Path,
    ) -> Result<()> {
        Self::create_session_with_window_command(session, first_window, workdir, None)
    }

    /// As [`Self::create_session_with_window`], but the first pane runs
    /// `command` (via the shell) instead of the user's login shell.
    pub fn create_session_with_window_command(
        session: &str,
        first_window: &str,
        workdir: &Path,
        command: Option<&str>,
    ) -> Result<()> {
        if Self::session_exists(session) {
            bail!("tmux session '{}' already exists", session);
        }

        let workdir_str = workdir.to_string_lossy();
        Self::set_global_default_terminal_if_needed()?;

        let mut new_session_args = vec![
            "new-session",
            "-d",
            "-s",
            session,
            "-n",
            first_window,
            "-c",
            &workdir_str,
        ];
        new_session_args.extend(command);
        Self::run_with_private_socket_recovery(
            &new_session_args,
            "Failed to create tmux session",
            "tmux new-session failed",
        )?;

        Self::set_session_default_terminal_if_needed(session)?;
        Self::configure_control_client_terminal_features();

        // Set status bar hint
        Self::run(
            &[
                "set-option",
                "-t",
                session,
                "status-right",
                " #[fg=cyan]prefix+s#[default]: sessions ",
            ],
            "Failed to set tmux status hint",
            "tmux set-option failed",
        )?;

        Ok(())
    }

    /// Add a new window to an existing tmux session.
    pub fn create_window(session: &str, window_name: &str, workdir: &Path) -> Result<()> {
        Self::create_window_command(session, window_name, workdir, None)
    }

    /// As [`Self::create_window`], but the pane runs `command` (via the shell)
    /// instead of the user's login shell.
    pub fn create_window_command(
        session: &str,
        window_name: &str,
        workdir: &Path,
        command: Option<&str>,
    ) -> Result<()> {
        let workdir_str = workdir.to_string_lossy();
        Self::set_session_default_terminal_if_needed(session)?;

        let target = format!("{}:", session);
        let mut args = vec![
            "new-window",
            "-t",
            &target,
            "-n",
            window_name,
            "-c",
            &workdir_str,
        ];
        args.extend(command);
        Self::run(
            &args,
            "Failed to create tmux window",
            "tmux new-window failed",
        )?;

        Ok(())
    }

    /// Select a specific window in a tmux session.
    pub fn select_window(session: &str, window: &str) -> Result<()> {
        let target = format!("{}:{}", session, window);
        Self::run(
            &["select-window", "-t", &target],
            "Failed to select tmux window",
            "tmux select-window failed",
        )
    }

    /// Kill a single window in a tmux session.
    ///
    /// If tmux rejects the `session:window` name (for example when duplicate
    /// windows share the same name and make the target ambiguous, or when the
    /// window vanished concurrently), resolve exact `@id` window targets via
    /// `list-windows` and kill one matching window by ID.
    pub fn kill_window(session: &str, window: &str) -> Result<()> {
        let target = format!("{}:{}", session, window);
        match Self::run(
            &["kill-window", "-t", &target],
            "Failed to kill tmux window",
            "tmux kill-window failed",
        ) {
            Ok(()) => Ok(()),
            Err(err) => {
                let ids = Self::window_ids_for_name(session, window);
                let Some(window_id) = ids.last() else {
                    if !Self::window_exists(session, window) {
                        return Ok(());
                    }
                    return Err(err);
                };
                Self::run(
                    &["kill-window", "-t", window_id],
                    "Failed to kill tmux window",
                    "tmux kill-window failed",
                )
            }
        }
    }

    fn window_ids_for_name(session: &str, window: &str) -> Vec<String> {
        let Ok(output) = Self::command()
            .args([
                "list-windows",
                "-t",
                session,
                "-F",
                "#{window_id}\t#{window_name}",
            ])
            .output()
        else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        parse_window_ids_for_name(&String::from_utf8_lossy(&output.stdout), window)
    }
}

fn parse_window_ids_for_name(raw: &str, window: &str) -> Vec<String> {
    raw.lines()
        .filter_map(|line| {
            let (id, name) = line.split_once('\t')?;
            let id = id.trim();
            (name == window && !id.is_empty()).then(|| id.to_string())
        })
        .collect()
}

impl TmuxManager {
    /// List window names for a tmux session.
    /// Launch Claude Code in a specific window of a session
    pub fn launch_claude(
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_session_id: Option<&str>,
        extra_args: &[&str],
    ) -> Result<()> {
        // Use `env` to set AMF_SESSION so PreToolUse/Stop hooks
        // can identify the session. `env VAR=val cmd` works in
        // all shells including fish (unlike `VAR=val cmd`).
        // Use the resolved binary path so a broken auto-update can't
        // cause a crash — resolve_binary() skips any version that
        // exits non-zero on --version.
        let claude_bin = crate::claude::ClaudeLauncher::resolve_binary();
        let mut cmd_str = format!(
            "{} {}",
            Self::agent_launch_env(session, window, feature_session_id),
            Self::shell_quote(&claude_bin)
        );
        if let Some(sid) = resume_session_id {
            cmd_str.push_str(&format!(" --resume {}", Self::shell_quote(sid)));
        }
        for arg in extra_args {
            cmd_str.push(' ');
            cmd_str.push_str(&Self::shell_quote(arg));
        }

        let cmd_str = Self::agent_launch_command(cmd_str);
        Self::run_shell_command_via_script_direct(
            session,
            window,
            &cmd_str,
            "Failed to send claude command to tmux",
            "tmux send-keys failed",
        )
    }

    /// Launch opencode in a specific window of a session
    pub fn launch_opencode(session: &str, window: &str, feature_session_id: &str) -> Result<()> {
        Self::launch_opencode_with_session(session, window, feature_session_id, None)
    }

    /// Launch opencode in a specific window, optionally resuming a session
    pub fn launch_opencode_with_session(
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_session_id: Option<&str>,
    ) -> Result<()> {
        let cmd = match resume_session_id {
            Some(id) => format!(
                "{} opencode -s {}",
                Self::agent_launch_env(session, window, feature_session_id),
                id
            ),
            None => format!(
                "{} opencode",
                Self::agent_launch_env(session, window, feature_session_id)
            ),
        };

        let cmd = Self::agent_launch_command(cmd);
        Self::run_shell_command_via_script_direct(
            session,
            window,
            &cmd,
            "Failed to send opencode command to tmux",
            "tmux send-keys failed",
        )
    }

    /// Launch codex in a specific window of a session
    pub fn launch_codex(
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_session_id: Option<&str>,
        extra_args: &[&str],
    ) -> Result<()> {
        let mut cmd = format!(
            "{} codex",
            Self::agent_launch_env(session, window, feature_session_id)
        );
        for arg in extra_args {
            cmd.push(' ');
            cmd.push_str(&Self::shell_quote(arg));
        }
        if let Some(id) = resume_session_id {
            cmd.push_str(&format!(" resume {}", Self::shell_quote(id)));
        }

        let cmd = Self::agent_launch_command(cmd);
        Self::run_shell_command_via_script_direct(
            session,
            window,
            &cmd,
            "Failed to send codex command to tmux",
            "tmux send-keys failed",
        )
    }

    /// Launch pi in a specific window of a session
    pub fn launch_pi(session: &str, window: &str, feature_session_id: &str) -> Result<()> {
        let cmd = format!(
            "{} pi",
            Self::agent_launch_env(session, window, feature_session_id)
        );

        let cmd = Self::agent_launch_command(cmd);
        Self::run_shell_command_via_script_direct(
            session,
            window,
            &cmd,
            "Failed to send pi command to tmux",
            "tmux send-keys failed",
        )
    }

    /// Launch Antigravity CLI (`agy`) in a specific window of a session.
    /// `extra_args` carry the per-session `--settings` and permission flags
    /// from `antigravity::launch_args`.
    pub fn launch_antigravity(
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_session_id: Option<&str>,
        extra_args: &[&str],
    ) -> Result<()> {
        let mut cmd = format!(
            "{} {}",
            Self::agent_launch_env(session, window, feature_session_id),
            crate::antigravity::BINARY
        );
        if let Some(id) = resume_session_id {
            for arg in crate::antigravity::resume_args(id) {
                cmd.push(' ');
                cmd.push_str(&Self::shell_quote(&arg));
            }
        }
        for arg in extra_args {
            cmd.push(' ');
            cmd.push_str(&Self::shell_quote(arg));
        }

        let cmd = Self::agent_launch_command(cmd);
        Self::run_shell_command_via_script_direct(
            session,
            window,
            &cmd,
            "Failed to send agy command to tmux",
            "tmux send-keys failed",
        )
    }

    /// Set an environment variable in a tmux session so it is
    /// inherited by all processes started in that session.
    pub fn set_session_env(session: &str, key: &str, value: &str) -> Result<()> {
        Self::run(
            &["set-environment", "-t", session, key, value],
            "Failed to set tmux session environment",
            "tmux set-environment failed",
        )
    }

    /// Kill a tmux session
    pub fn kill_session(session: &str) -> Result<()> {
        if !Self::session_exists(session) {
            return Ok(());
        }

        Self::remove_input_client(session);
        Self::run(
            &["kill-session", "-t", session],
            "Failed to kill tmux session",
            "tmux kill-session failed",
        )
    }

    pub fn spawn_kill_session(session: &str) -> Result<Option<SpawnedTmuxCommand>> {
        if !Self::session_exists(session) {
            return Ok(None);
        }

        Ok(Some(Self::spawn(
            &["kill-session", "-t", session],
            "Failed to spawn tmux kill-session",
        )?))
    }

    /// List all amf-* tmux sessions
    pub fn list_sessions() -> Result<Vec<String>> {
        let output = Self::command()
            .args(["list-sessions", "-F", "#{session_name}"])
            .output();

        match output {
            Ok(o) if o.status.success() => {
                let sessions: Vec<String> = String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter(|s| s.starts_with("amf-"))
                    .map(String::from)
                    .collect();
                Ok(sessions)
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Capture the current pane content of a session's window
    pub fn capture_pane(session: &str, window: &str) -> Result<String> {
        let target = format!("{}:{}", session, window);
        let output = Self::command()
            .args(["capture-pane", "-t", &target, "-p"])
            .output()
            .context("Failed to capture pane")?;

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Plain text of the last `lines` lines of a window, scrollback included
    /// and without escape sequences.
    pub fn capture_pane_text_history(session: &str, window: &str, lines: u32) -> Result<String> {
        let target = format!("{}:{}", session, window);
        let start = format!("-{lines}");
        let output = Self::command()
            .args(["capture-pane", "-t", &target, "-p", "-J", "-S", &start])
            .output()
            .context("Failed to capture pane history")?;
        if !output.status.success() {
            anyhow::bail!(
                "tmux capture-pane failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let text = String::from_utf8_lossy(&output.stdout);
        // `-S -N` starts N rows into scrollback and still includes the whole
        // visible pane, so trim to exactly the last `lines` lines.
        let all: Vec<&str> = text.trim_end().lines().collect();
        let keep = all.len().saturating_sub(lines as usize);
        Ok(all[keep..].join("\n"))
    }

    /// Capture pane content with ANSI escape sequences preserved
    pub fn capture_pane_ansi(session: &str, window: &str) -> Result<String> {
        Self::capture_pane_ansi_from_line(session, window, 0, 0)
    }

    /// Capture pane content with ANSI, starting from a specific line offset.
    /// top_skip: number of lines to skip from the top of the visible pane
    /// extra_lines: additional lines to capture from scrollback to fill the gap
    pub fn capture_pane_ansi_from_line(
        session: &str,
        window: &str,
        top_skip: u16,
        extra_lines: u16,
    ) -> Result<String> {
        let target = format!("{}:{}", session, window);
        let total_skip = top_skip as i32 + extra_lines as i32;
        let output = if total_skip > 0 {
            let start = format!("-{}", total_skip);
            Self::command()
                .args(["capture-pane", "-t", &target, "-e", "-p", "-S", &start])
                .output()
                .context("Failed to capture pane with ANSI")?
        } else {
            Self::command()
                .args(["capture-pane", "-t", &target, "-e", "-p"])
                .output()
                .context("Failed to capture pane with ANSI")?
        };

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Cursor position plus the terminal modes a GUI needs to route a
    /// scroll gesture (see [`PaneTerminalModes`]), in one `display-message`.
    pub fn pane_terminal_modes(session: &str, window: &str) -> Result<PaneTerminalModes> {
        let target = format!("{}:{}", session, window);
        let output = Self::command()
            .args([
                "display-message",
                "-t",
                &target,
                "-p",
                PaneTerminalModes::FORMAT,
            ])
            .output()
            .context("Failed to read pane terminal modes")?;
        PaneTerminalModes::parse(&String::from_utf8_lossy(&output.stdout))
            .with_context(|| format!("tmux did not return terminal modes for {target}"))
    }

    /// The scroll-back snapshot shared by the TUI's scroll mode
    /// (`App::toggle_scroll_mode`) and the GUI's history view
    /// (`gui_terminal::TerminalHandle::history`): the last
    /// [`SCROLLBACK_HISTORY_LINES`] lines of tmux history plus the screen.
    ///
    /// A program on the alternate screen (Neovim, OpenCode, `less`) has no
    /// history in tmux -- tmux stops recording while the alternate screen is
    /// up, and what `capture-pane -S` would return is the shell output from
    /// *before* the program started -- so that case is reported rather than
    /// captured. Each interface decides what scrolling means there.
    pub fn capture_scrollback(session: &str, window: &str) -> Result<Scrollback> {
        if Self::is_alternate_screen(session, window) {
            return Ok(Scrollback::AlternateScreen);
        }
        let (content, lines) =
            Self::capture_pane_with_history(session, window, SCROLLBACK_HISTORY_LINES)?;
        Ok(Scrollback::History { content, lines })
    }

    /// Capture pane content with ANSI sequences, including scrollback history
    /// Returns the raw content and the number of lines captured
    pub fn capture_pane_with_history(
        session: &str,
        window: &str,
        history_lines: i32,
    ) -> Result<(String, usize)> {
        let target = format!("{}:{}", session, window);
        let start = format!("-{}", history_lines);
        let output = Self::command()
            .args(["capture-pane", "-t", &target, "-e", "-p", "-S", &start])
            .output()
            .context("Failed to capture pane with history")?;

        let content = String::from_utf8_lossy(&output.stdout).to_string();
        let lines = content.lines().count();
        Ok((content, lines))
    }

    /// Check if the pane is using alternate screen mode (like vim/opencode)
    pub fn is_alternate_screen(session: &str, window: &str) -> bool {
        let target = format!("{}:{}", session, window);
        Self::command()
            .args(["display-message", "-t", &target, "-p", "#{alternate_on}"])
            .output()
            .map(|o| {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                s == "1"
            })
            .unwrap_or(false)
    }

    /// Get the cursor position in a tmux pane (x, y)
    pub fn cursor_position(session: &str, window: &str) -> Result<(u16, u16)> {
        let target = format!("{}:{}", session, window);
        let output = Self::command()
            .args([
                "display-message",
                "-t",
                &target,
                "-p",
                "#{cursor_x} #{cursor_y}",
            ])
            .output()
            .context("Failed to get cursor position")?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let parts: Vec<&str> = stdout.split_whitespace().collect();
        if parts.len() == 2 {
            let x: u16 = parts[0].parse().unwrap_or(0);
            let y: u16 = parts[1].parse().unwrap_or(0);
            Ok((x, y))
        } else {
            Ok((0, 0))
        }
    }

    /// Size and cursor of a window's active pane:
    /// `(cols, rows, cursor_x, cursor_y, cursor_visible)`.
    pub fn pane_geometry(session: &str, window: &str) -> Result<(u16, u16, u16, u16, bool)> {
        let target = format!("{}:{}", session, window);
        let output = Self::command()
            .args([
                "display-message",
                "-t",
                &target,
                "-p",
                "#{pane_width} #{pane_height} #{cursor_x} #{cursor_y} #{cursor_flag}",
            ])
            .output()
            .context("Failed to get pane geometry")?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let parts: Vec<u16> = stdout
            .split_whitespace()
            .filter_map(|part| part.parse().ok())
            .collect();
        match parts[..] {
            [cols, rows, x, y, flag] => Ok((cols, rows, x, y, flag != 0)),
            _ => bail!("tmux did not return pane geometry for {target}"),
        }
    }

    /// Get the current size (cols, rows) of a window's active pane.
    pub fn pane_size(session: &str, window: &str) -> Result<(u16, u16)> {
        let target = format!("{}:{}", session, window);
        let output = Self::command()
            .args([
                "display-message",
                "-t",
                &target,
                "-p",
                "#{pane_width} #{pane_height}",
            ])
            .output()
            .context("Failed to get pane size")?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let parts: Vec<&str> = stdout.split_whitespace().collect();
        if parts.len() == 2
            && let (Ok(w), Ok(h)) = (parts[0].parse::<u16>(), parts[1].parse::<u16>())
        {
            return Ok((w, h));
        }
        bail!("tmux did not return pane size for {target}");
    }

    /// True if a regular (non-control-mode) client is attached to the
    /// session. AMF's own view/input clients attach in control mode, so
    /// they are excluded.
    pub fn has_attached_client(session: &str) -> bool {
        Self::command()
            .args([
                "list-clients",
                "-t",
                session,
                "-F",
                "#{client_control_mode}",
            ])
            .output()
            .map(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .any(|line| line.trim() == "0")
            })
            .unwrap_or(false)
    }

    /// Start piping pane output to a FIFO path.
    /// Returns Ok(()) if the pipe-pane command succeeds.
    pub fn start_pipe_pane(session: &str, window: &str, fifo_path: &Path) -> Result<()> {
        let target = format!("{}:{}", session, window);
        let cmd = format!("cat > {}", Self::shell_quote(&fifo_path.to_string_lossy()));
        Self::run(
            &["pipe-pane", "-t", &target, &cmd],
            "Failed to start pipe-pane",
            "tmux pipe-pane failed",
        )
    }

    /// Stop piping pane output (pass empty command to cancel).
    pub fn stop_pipe_pane(session: &str, window: &str) -> Result<()> {
        let target = format!("{}:{}", session, window);
        Self::run(
            &["pipe-pane", "-t", &target],
            "Failed to stop pipe-pane",
            "tmux pipe-pane cancel failed",
        )
    }

    /// Resize a tmux pane to match the TUI rendering area
    pub fn resize_pane(session: &str, window: &str, cols: u16, rows: u16) -> Result<()> {
        let target = format!("{}:{}", session, window);
        Self::run(
            &[
                "resize-window",
                "-t",
                &target,
                "-x",
                &cols.to_string(),
                "-y",
                &rows.to_string(),
            ],
            "Failed to resize tmux pane",
            "tmux resize-window failed",
        )
    }

    /// Send literal text to a tmux pane (no key name interpretation)
    pub fn send_literal(session: &str, window: &str, text: &str) -> Result<()> {
        if Self::input_transport_mode() == TmuxInputTransportMode::Direct
            || Self::should_bypass_control_input(session)
        {
            return Self::send_literal_direct(session, window, text);
        }

        let target = format!("{}:{}", session, window);
        let quoted_target = Self::tmux_command_quote(&target);
        let quoted_text = Self::tmux_command_quote(text);
        match Self::send_via_input_client(session, |client| {
            client.send_command(&format!("send-keys -t {quoted_target} -l {quoted_text}\n"))
        }) {
            Ok(()) => Ok(()),
            Err(err) => {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!(
                        "Persistent tmux input client failed for {target}; falling back to direct send-keys: {err}"
                    ),
                );
                Self::send_literal_direct(session, window, text).with_context(|| {
                    format!(
                        "Failed to send literal text to tmux target {target} after input client fallback"
                    )
                })
            }
        }
    }

    /// Paste text into a tmux pane using bracketed paste mode.
    /// Uses set-buffer + paste-buffer -p so the inner
    /// application receives proper bracketed paste sequences.
    pub fn paste_text(session: &str, window: &str, text: &str) -> Result<()> {
        let target = format!("{}:{}", session, window);

        // Load text into a tmux paste buffer through stdin, not argv: Linux
        // caps a single argument at 128 KiB (MAX_ARG_STRLEN), so a large
        // paste passed to `set-buffer` fails to spawn with E2BIG.
        Self::load_buffer_from_stdin(text)?;

        // Paste with -p flag for bracketed paste indicators
        Self::run(
            &["paste-buffer", "-t", &target, "-p"],
            "Failed to paste buffer to tmux",
            "tmux paste-buffer failed",
        )
    }

    /// Send a named key (e.g. Enter, Up, BSpace) to a tmux pane
    pub fn send_key_name(session: &str, window: &str, key_name: &str) -> Result<()> {
        if Self::input_transport_mode() == TmuxInputTransportMode::Direct
            || Self::should_bypass_control_input(session)
        {
            return Self::send_key_name_direct(session, window, key_name);
        }

        let target = format!("{}:{}", session, window);
        let quoted_target = Self::tmux_command_quote(&target);
        match Self::send_via_input_client(session, |client| {
            client.send_command(&format!("send-keys -t {quoted_target} {key_name}\n"))
        }) {
            Ok(()) => Ok(()),
            Err(err) => {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!(
                        "Persistent tmux input client failed for {target}; falling back to direct send-keys: {err}"
                    ),
                );
                Self::send_key_name_direct(session, window, key_name).with_context(|| {
                    format!(
                        "Failed to send key to tmux target {target} after input client fallback"
                    )
                })
            }
        }
    }

    /// Send keys to a specific window in a session
    pub fn send_keys(session: &str, window: &str, keys: &str) -> Result<()> {
        if Self::input_transport_mode() == TmuxInputTransportMode::Direct
            || Self::should_bypass_control_input(session)
        {
            return Self::send_keys_direct(session, window, keys);
        }

        let target = format!("{}:{}", session, window);
        let quoted_target = Self::tmux_command_quote(&target);
        let quoted_keys = Self::tmux_command_quote(keys);
        match Self::send_via_input_client(session, |client| {
            client.send_command(&format!(
                "send-keys -t {quoted_target} {quoted_keys} Enter\n"
            ))
        }) {
            Ok(()) => Ok(()),
            Err(err) => {
                log_to_file(
                    LogLevel::Warn,
                    "tmux",
                    &format!(
                        "Persistent tmux input client failed for {target}; falling back to direct send-keys: {err}"
                    ),
                );
                Self::send_keys_direct(session, window, keys).with_context(|| {
                    format!(
                        "Failed to send keys to tmux target {target} after input client fallback"
                    )
                })
            }
        }
    }
}

/// Parse tab-separated `session\twindow\tunix-seconds` rows. Rows tmux could
/// not fill in are dropped rather than defaulted to "now", which would make an
/// idle window look busy.
fn parse_window_activity(raw: &str) -> Vec<(String, String, i64)> {
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let session = parts.next()?.to_string();
            let window = parts.next()?.to_string();
            let activity = parts.next()?.trim().parse().ok()?;
            Some((session, window, activity))
        })
        .collect()
}

/// Parse tab-separated `session\twindow\tpane-pid` rows. A row whose pid tmux
/// could not fill in is dropped: no pid means no way to tell what is running
/// in that pane.
fn parse_pane_list(raw: &str) -> Vec<(String, String, i64)> {
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let session = parts.next()?.to_string();
            let window = parts.next()?.to_string();
            let pane_pid = parts.next()?.trim().parse().ok()?;
            Some((session, window, pane_pid))
        })
        .collect()
}

// ── TmuxOps trait implementation ─────────────────────────────────────────────

impl TmuxOps for TmuxManager {
    fn check_harness_available(&self, kind: &crate::project::AgentKind) -> Result<()> {
        crate::app::App::check_harness_available(kind)
    }

    fn session_exists(&self, session: &str) -> bool {
        TmuxManager::session_exists(session)
    }

    fn window_exists(&self, session: &str, window: &str) -> bool {
        TmuxManager::window_exists(session, window)
    }

    fn list_sessions(&self) -> Result<Vec<String>> {
        TmuxManager::list_sessions()
    }

    fn window_activity(&self) -> Vec<(String, String, i64)> {
        TmuxManager::window_activity()
    }

    fn list_panes(&self) -> Vec<(String, String, i64)> {
        TmuxManager::list_panes()
    }

    fn create_session_with_window(
        &self,
        session: &str,
        first_window: &str,
        workdir: &Path,
    ) -> Result<()> {
        TmuxManager::create_session_with_window(session, first_window, workdir)
    }

    fn create_session_with_command(
        &self,
        session: &str,
        first_window: &str,
        workdir: &Path,
        command: &str,
    ) -> Result<()> {
        TmuxManager::create_session_with_window_command(
            session,
            first_window,
            workdir,
            Some(command),
        )
    }

    fn create_window_with_command(
        &self,
        session: &str,
        window: &str,
        workdir: &Path,
        command: &str,
    ) -> Result<()> {
        TmuxManager::create_window_command(session, window, workdir, Some(command))
    }

    fn set_session_env(&self, session: &str, key: &str, value: &str) -> Result<()> {
        TmuxManager::set_session_env(session, key, value)
    }

    fn create_window(&self, session: &str, window: &str, workdir: &Path) -> Result<()> {
        TmuxManager::create_window(session, window, workdir)
    }

    fn launch_claude(
        &self,
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_id: Option<String>,
        extra_args: Vec<String>,
    ) -> Result<()> {
        let refs: Vec<&str> = extra_args.iter().map(|s| s.as_str()).collect();
        TmuxManager::launch_claude(
            session,
            window,
            feature_session_id,
            resume_id.as_deref(),
            &refs,
        )
    }

    fn launch_opencode(&self, session: &str, window: &str, feature_session_id: &str) -> Result<()> {
        TmuxManager::launch_opencode(session, window, feature_session_id)
    }

    fn launch_opencode_with_session(
        &self,
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_id: Option<String>,
    ) -> Result<()> {
        TmuxManager::launch_opencode_with_session(
            session,
            window,
            feature_session_id,
            resume_id.as_deref(),
        )
    }

    fn launch_codex(
        &self,
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_id: Option<String>,
        extra_args: Vec<String>,
    ) -> Result<()> {
        let refs: Vec<&str> = extra_args.iter().map(|s| s.as_str()).collect();
        TmuxManager::launch_codex(
            session,
            window,
            feature_session_id,
            resume_id.as_deref(),
            &refs,
        )
    }

    fn launch_pi(&self, session: &str, window: &str, feature_session_id: &str) -> Result<()> {
        TmuxManager::launch_pi(session, window, feature_session_id)
    }

    fn launch_antigravity(
        &self,
        session: &str,
        window: &str,
        feature_session_id: &str,
        resume_id: Option<String>,
        extra_args: Vec<String>,
    ) -> Result<()> {
        let refs: Vec<&str> = extra_args.iter().map(|s| s.as_str()).collect();
        TmuxManager::launch_antigravity(
            session,
            window,
            feature_session_id,
            resume_id.as_deref(),
            &refs,
        )
    }

    fn run_shell_command(&self, session: &str, window: &str, command: &str) -> Result<()> {
        TmuxManager::run_shell_command(session, window, command)
    }

    fn send_keys(&self, session: &str, window: &str, keys: &str) -> Result<()> {
        TmuxManager::send_keys(session, window, keys)
    }

    fn send_literal(&self, session: &str, window: &str, text: &str) -> Result<()> {
        TmuxManager::send_literal(session, window, text)
    }

    fn capture_pane(&self, session: &str, window: &str) -> Result<String> {
        TmuxManager::capture_pane(session, window)
    }

    fn capture_pane_history(&self, session: &str, window: &str, lines: u32) -> Result<String> {
        TmuxManager::capture_pane_text_history(session, window, lines)
    }

    fn paste_text(&self, session: &str, window: &str, text: &str) -> Result<()> {
        TmuxManager::paste_text(session, window, text)
    }

    fn send_key_name(&self, session: &str, window: &str, key_name: &str) -> Result<()> {
        TmuxManager::send_key_name(session, window, key_name)
    }

    fn resize_pane(&self, session: &str, window: &str, cols: u16, rows: u16) -> Result<()> {
        TmuxManager::resize_pane(session, window, cols, rows)
    }

    fn select_window(&self, session: &str, window: &str) -> Result<()> {
        TmuxManager::select_window(session, window)
    }

    fn kill_window(&self, session: &str, window: &str) -> Result<()> {
        TmuxManager::kill_window(session, window)
    }

    fn kill_session(&self, session: &str) -> Result<()> {
        TmuxManager::kill_session(session)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        TmuxInputTransportMode, TmuxManager, TmuxRuntime, configure_tmux_python_environment,
    };
    use std::ffi::OsString;
    use std::fs;
    use std::process::{ExitStatus, Output};
    use std::sync::{Mutex, OnceLock};

    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    use tempfile::TempDir;

    fn python_environment(
        app_dir: Option<&str>,
        home: Option<&str>,
        path: Option<&str>,
    ) -> Vec<(OsString, Option<OsString>)> {
        let mut command = std::process::Command::new("tmux");
        configure_tmux_python_environment(
            &mut command,
            app_dir.map(std::ffi::OsStr::new),
            home.map(std::ffi::OsStr::new),
            path.map(std::ffi::OsStr::new),
        );
        command
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(ToOwned::to_owned)))
            .collect()
    }

    #[test]
    fn appimage_python_redirects_are_removed_but_host_search_paths_survive() {
        assert_eq!(
            python_environment(
                Some("/tmp/image"),
                Some("/tmp/image/usr/"),
                Some("/tmp/image/usr/share/pyshared/:/opt/python modules::/host/lib:"),
            ),
            vec![
                ("PYTHONHOME".into(), None),
                (
                    "PYTHONPATH".into(),
                    Some("/opt/python modules::/host/lib:".into())
                ),
            ]
        );
        assert_eq!(
            python_environment(
                Some("/tmp/image"),
                None,
                Some("/tmp/image/usr/share/pyshared/:")
            ),
            vec![("PYTHONPATH".into(), Some("".into()))]
        );
    }

    #[test]
    fn normal_and_custom_python_environments_are_preserved() {
        for app_dir in [None, Some("relative"), Some("/tmp/image")] {
            assert!(
                python_environment(app_dir, Some("/opt/python"), Some("/host/modules:")).is_empty()
            );
        }
        assert!(
            python_environment(
                None,
                Some("/tmp/image/usr"),
                Some("/tmp/image/usr/share/pyshared/:")
            )
            .is_empty()
        );
        assert!(
            python_environment(
                Some("/tmp/image"),
                Some("/tmp/image/usr-other"),
                Some("/tmp/image/usr/share/pyshared-other/:/host/modules"),
            )
            .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn fresh_tmux_server_does_not_export_appimage_python_redirects() {
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tmux.sock");
        let app_dir = dir.path().join("image");
        let home = app_dir.join("usr");
        let path =
            std::env::join_paths([app_dir.join("usr/share/pyshared"), "/host/modules".into()])
                .unwrap();
        let mut start = Command::new(&TmuxManager::runtime().binary);
        start.args(["-f", "/dev/null", "-S"]).arg(&socket);
        start.env_remove("TMUX").env_remove("TMUX_PANE");
        start.env("PYTHONHOME", &home).env("PYTHONPATH", &path);
        configure_tmux_python_environment(
            &mut start,
            Some(app_dir.as_os_str()),
            Some(home.as_os_str()),
            Some(&path),
        );
        struct Server<'a>(&'a std::path::Path);
        impl Drop for Server<'_> {
            fn drop(&mut self) {
                let _ = Command::new(&TmuxManager::runtime().binary)
                    .arg("-S")
                    .arg(self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let _server = Server(&socket);
        let output = start
            .args(["new-session", "-d", "-s", "python-environment", "sleep 30"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = Command::new(&TmuxManager::runtime().binary)
            .arg("-S")
            .arg(&socket)
            .args(["show-environment", "-g", "PYTHONHOME"])
            .output()
            .unwrap();
        assert!(!output.status.success() || output.stdout == b"-PYTHONHOME\n");
        let output = Command::new(&TmuxManager::runtime().binary)
            .arg("-S")
            .arg(&socket)
            .args(["show-environment", "-g", "PYTHONPATH"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"PYTHONPATH=/host/modules\n");
    }

    #[test]
    fn refresh_client_pane_command_quotes_the_percent_pane_id() {
        // Unquoted, tmux parses `%12:on` as a `%`-directive and rejects it.
        assert_eq!(
            TmuxManager::refresh_client_pane_command("%12", "on"),
            "refresh-client -A \"%12:on\"\n"
        );
    }

    /// Use a private server and a raw byte sink: shell quoting or pane echo
    /// could hide input corruption, and the process-wide transport selection
    /// could silently choose direct input instead of the control parser.
    #[cfg(unix)]
    fn assert_literal_input_round_trip(control: bool) {
        use std::io::Write;
        use std::process::{Child, Command, Stdio};
        use std::time::{Duration, Instant};

        struct Server {
            dir: TempDir,
            client: Option<Child>,
        }
        impl Server {
            fn command(&self) -> Command {
                let mut command = Command::new(&TmuxManager::runtime().binary);
                command.arg("-S").arg(self.dir.path().join("tmux.sock"));
                command.env_remove("TMUX").env_remove("TMUX_PANE");
                command
            }
        }
        impl Drop for Server {
            fn drop(&mut self) {
                if let Some(client) = &mut self.client {
                    let _ = client.kill();
                    let _ = client.wait();
                }
                let _ = self.command().arg("kill-server").output();
            }
        }

        let mut server = Server {
            dir: tempfile::tempdir().unwrap(),
            client: None,
        };
        let received = server.dir.path().join("received");
        let ready = server.dir.path().join("ready");
        let done = server.dir.path().join("done");
        let text = "$HOME ${x} $UNSET_AMF_LITERAL_TEST \\ \" ' #{pane_id}\n\r\t\u{1b}[A 世界; display-message injected";
        let fixture = format!(
            "stty raw -echo; touch {}; dd bs=1 count={} of={} 2>/dev/null; touch {}; exec sleep 30",
            TmuxManager::shell_quote(ready.to_str().unwrap()),
            text.len(),
            TmuxManager::shell_quote(received.to_str().unwrap()),
            TmuxManager::shell_quote(done.to_str().unwrap()),
        );
        let output = server
            .command()
            .args([
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "literal",
                "-n",
                "main",
                &fixture,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "raw input sink did not become ready"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        if control {
            let client = server
                .command()
                .args(["-C", "attach-session", "-t", "literal"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            server.client = Some(client);
            let command = format!(
                "send-keys -t {} -l {}\n",
                TmuxManager::tmux_command_quote("literal:main"),
                TmuxManager::tmux_command_quote(text),
            );
            server
                .client
                .as_mut()
                .unwrap()
                .stdin
                .as_mut()
                .unwrap()
                .write_all(command.as_bytes())
                .unwrap();
        } else {
            let output = server
                .command()
                .args(["send-keys", "-t", "literal:main", "-l", text])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        while !done.exists() {
            assert!(
                Instant::now() < deadline,
                "literal input was truncated: {:?}",
                fs::read(&received),
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(fs::read(&received).unwrap(), text.as_bytes());
    }

    #[test]
    #[cfg(unix)]
    fn control_input_preserves_literal_variables_quotes_and_raw_bytes() {
        assert_literal_input_round_trip(true);
    }

    #[test]
    #[cfg(unix)]
    fn direct_input_preserves_literal_variables_quotes_and_raw_bytes() {
        assert_literal_input_round_trip(false);
    }

    #[test]
    fn a_rebuilt_or_deleted_binary_never_becomes_a_dead_amf_bin() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("amf");
        fs::write(&exe, "").unwrap();
        let deleted = std::path::PathBuf::from(format!("{} (deleted)", exe.display()));

        // Not executable: the scripts' `[ -x ]` would discard it, so omit it
        // here too rather than set an AMF_BIN nothing will run.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(super::usable_cli_binary(exe.clone()), None);
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }

        // A live binary is used as-is.
        assert_eq!(super::usable_cli_binary(exe.clone()), Some(exe.clone()));
        // Rebuilt in place: `/proc/self/exe` says "(deleted)", but the path
        // holds the new binary.
        assert_eq!(super::usable_cli_binary(deleted.clone()), Some(exe.clone()));
        // Gone for good (worktree removed): omit it, so hooks use PATH.
        fs::remove_file(&exe).unwrap();
        assert_eq!(super::usable_cli_binary(deleted), None);
        assert_eq!(super::usable_cli_binary(exe), None);
    }

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    struct EnvGuard {
        values: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvGuard {
        fn new(keys: &[&'static str]) -> Self {
            Self {
                values: keys
                    .iter()
                    .map(|key| (*key, std::env::var_os(key)))
                    .collect(),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.values {
                unsafe {
                    if let Some(value) = value {
                        std::env::set_var(key, value);
                    } else {
                        std::env::remove_var(key);
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    fn failure_status() -> ExitStatus {
        ExitStatus::from_raw(1)
    }

    #[cfg(windows)]
    fn failure_status() -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(1)
    }

    fn output_with(stderr: &str, stdout: &str) -> Output {
        Output {
            status: failure_status(),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn bundled_binary_prefers_tmux_then_tmux_real() {
        let _guard = env_lock().lock().unwrap();
        let tempdir = TempDir::new().unwrap();

        fs::write(tempdir.path().join("tmux-real"), "binary").unwrap();
        assert_eq!(
            TmuxRuntime::bundled_binary_in(tempdir.path())
                .unwrap()
                .to_string_lossy(),
            tempdir.path().join("tmux-real").to_string_lossy()
        );

        fs::write(tempdir.path().join("tmux"), "wrapper").unwrap();
        assert_eq!(
            TmuxRuntime::bundled_binary_in(tempdir.path())
                .unwrap()
                .to_string_lossy(),
            tempdir.path().join("tmux").to_string_lossy()
        );
    }

    #[test]
    fn detects_tmux_socket_startup_failures_from_stderr() {
        let output = output_with("server exited unexpectedly", "");
        assert!(TmuxManager::output_indicates_socket_startup_failure(
            &output
        ));
    }

    #[test]
    fn ignores_unrelated_tmux_failures() {
        let output = output_with("can't find pane", "");
        assert!(!TmuxManager::output_indicates_socket_startup_failure(
            &output
        ));
    }

    #[test]
    fn dedicated_socket_mode_ignores_ambient_tmux_socket() {
        let runtime =
            TmuxRuntime::detect_from_env(Some("/tmp/ambient-tmux.sock,1,0"), None, None, true);
        let socket = runtime.socket.as_ref().unwrap();

        assert_eq!(
            socket.file_name().and_then(|name| name.to_str()),
            Some("managed-tmux.sock")
        );
        assert!(runtime.manages_private_socket);
    }

    #[test]
    fn explicit_tmux_socket_overrides_dedicated_socket_mode() {
        let runtime = TmuxRuntime::detect_from_env(
            Some("/tmp/ambient-tmux.sock,1,0"),
            Some(std::path::PathBuf::from("/tmp/amf-explicit.sock")),
            None,
            true,
        );

        assert_eq!(
            runtime.socket.as_ref().unwrap(),
            &std::path::PathBuf::from("/tmp/amf-explicit.sock")
        );
        assert!(!runtime.manages_private_socket);
    }

    #[test]
    fn dedicated_socket_runtime_does_not_claim_outer_tmux_client() {
        let runtime = TmuxRuntime {
            binary: OsString::from("tmux"),
            socket: Some(std::path::PathBuf::from("/tmp/amf-managed.sock")),
            manages_private_socket: true,
        };

        assert!(!runtime.owns_tmux_env_client(Some("/tmp/outer-tmux.sock,1,0")));
    }

    #[test]
    fn runtime_claims_tmux_client_on_same_socket() {
        let runtime = TmuxRuntime {
            binary: OsString::from("tmux"),
            socket: Some(std::path::PathBuf::from("/tmp/amf-managed.sock")),
            manages_private_socket: true,
        };

        assert!(runtime.owns_tmux_env_client(Some("/tmp/amf-managed.sock,1,0")));
    }

    #[test]
    fn control_mode_version_compatibility() {
        assert!(TmuxManager::versions_compatible(Some("3.6a"), Some("3.6a")));
        assert!(!TmuxManager::versions_compatible(Some("3.6a"), Some("3.4")));
        // No running server or unknown client version: assume compatible.
        assert!(TmuxManager::versions_compatible(Some("3.6a"), None));
        assert!(TmuxManager::versions_compatible(None, Some("3.4")));
        assert!(TmuxManager::versions_compatible(None, None));
    }

    #[test]
    fn tmux_input_transport_uses_expected_platform_default() {
        let _lock = env_lock().lock().unwrap();
        let _env = EnvGuard::new(&[
            "AMF_EXPERIMENTAL_PERSISTENT_TMUX_INPUT",
            "AMF_TMUX_INPUT_TRANSPORT",
        ]);
        unsafe {
            std::env::remove_var("AMF_TMUX_INPUT_TRANSPORT");
            std::env::remove_var("AMF_EXPERIMENTAL_PERSISTENT_TMUX_INPUT");
        }
        let expected = if cfg!(target_os = "macos") {
            TmuxInputTransportMode::Direct
        } else {
            TmuxInputTransportMode::ControlPty
        };
        assert_eq!(TmuxManager::input_transport_mode(), expected);
    }

    #[test]
    fn tmux_input_transport_config_can_disable_control_mode() {
        let _lock = env_lock().lock().unwrap();
        let _env = EnvGuard::new(&[
            "AMF_EXPERIMENTAL_PERSISTENT_TMUX_INPUT",
            "AMF_TMUX_INPUT_TRANSPORT",
        ]);
        unsafe {
            std::env::remove_var("AMF_TMUX_INPUT_TRANSPORT");
            std::env::remove_var("AMF_EXPERIMENTAL_PERSISTENT_TMUX_INPUT");
        }
        TmuxManager::configure_control_mode(false);
        assert_eq!(
            TmuxManager::input_transport_mode(),
            TmuxInputTransportMode::Direct
        );
        TmuxManager::configure_control_mode(true);
    }

    /// Minimal stand-in for tmux's `fnmatch`-style terminal-features matching,
    /// enough to check that a pattern such as `xterm*` covers a given `TERM`.
    fn terminal_feature_pattern_matches(pattern: &str, term: &str) -> bool {
        let mut segments = pattern.split('*');
        let first = segments.next().unwrap_or_default();
        let Some(mut rest) = term.strip_prefix(first) else {
            return false;
        };

        let mut saw_wildcard = false;
        for segment in segments {
            saw_wildcard = true;
            if segment.is_empty() {
                continue;
            }
            let Some(index) = rest.find(segment) else {
                return false;
            };
            rest = &rest[index + segment.len()..];
        }

        // A trailing `*` absorbs whatever is left; without one the whole
        // terminal name had to be consumed.
        saw_wildcard || rest.is_empty()
    }

    fn forced_control_client_term() -> String {
        let mut command = std::process::Command::new("tmux");
        TmuxManager::apply_control_client_term_env(&mut command);
        command
            .get_envs()
            .find_map(|(key, value)| (key == "TERM").then_some(value.unwrap()))
            .expect("control clients must force a TERM")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn managed_socket_declares_hyperlinks_for_control_clients() {
        let args = TmuxManager::control_client_terminal_features_args(true)
            .expect("managed socket must configure terminal features");

        assert_eq!(
            args,
            vec![
                "set-option",
                "-g",
                "terminal-features[99]",
                "xterm*:hyperlinks",
            ]
        );
    }

    #[test]
    fn external_tmux_server_terminal_features_are_left_alone() {
        assert!(TmuxManager::control_client_terminal_features_args(false).is_none());
    }

    #[test]
    fn declared_hyperlink_feature_covers_the_forced_control_client_term() {
        let term = forced_control_client_term();
        let spec = TmuxManager::CONTROL_CLIENT_TERMINAL_FEATURES;
        let (pattern, features) = spec
            .split_once(':')
            .expect("terminal-features value is `pattern:feature[:feature...]`");

        assert!(
            terminal_feature_pattern_matches(pattern, &term),
            "pattern `{pattern}` does not match control-client TERM `{term}`"
        );
        assert!(
            features.split(':').any(|feature| feature == "hyperlinks"),
            "spec `{spec}` does not declare the hyperlinks feature"
        );
    }

    #[test]
    fn terminal_feature_pattern_matcher_rejects_unrelated_terminals() {
        assert!(terminal_feature_pattern_matches("xterm*", "xterm-256color"));
        assert!(terminal_feature_pattern_matches("xterm*", "xterm"));
        assert!(!terminal_feature_pattern_matches(
            "xterm*",
            "screen-256color"
        ));
        assert!(!terminal_feature_pattern_matches("xterm", "xterm-256color"));
    }

    #[test]
    fn managed_socket_global_default_terminal_bootstraps_with_new_session_first() {
        let commands = TmuxManager::global_default_terminal_args(
            "screen-256color",
            Some("__amf-bootstrap-test"),
        );

        assert_eq!(
            commands,
            vec![
                vec![
                    "new-session".to_string(),
                    "-d".to_string(),
                    "-s".to_string(),
                    "__amf-bootstrap-test".to_string(),
                ],
                vec![
                    "set-option".to_string(),
                    "-g".to_string(),
                    "default-terminal".to_string(),
                    "screen-256color".to_string(),
                ],
                vec![
                    "kill-session".to_string(),
                    "-t".to_string(),
                    "__amf-bootstrap-test".to_string(),
                ],
            ]
        );
    }

    #[test]
    fn ambient_socket_global_default_terminal_skips_bootstrap_session() {
        let commands = TmuxManager::global_default_terminal_args("screen-256color", None);

        assert_eq!(
            commands,
            vec![vec![
                "set-option".to_string(),
                "-g".to_string(),
                "default-terminal".to_string(),
                "screen-256color".to_string(),
            ]]
        );
    }

    #[cfg(unix)]
    #[test]
    fn removes_stale_socket_files() {
        let temp_dir = TempDir::new().unwrap();
        let socket_path = temp_dir.path().join("tmux.sock");

        let listener = UnixListener::bind(&socket_path).unwrap();
        drop(listener);

        assert!(socket_path.exists());
        assert!(TmuxManager::remove_stale_socket_file(&socket_path));
        assert!(!socket_path.exists());
    }

    #[test]
    fn does_not_remove_regular_files() {
        let temp_dir = TempDir::new().unwrap();
        let socket_path = temp_dir.path().join("tmux.sock");
        fs::write(&socket_path, "not a socket").unwrap();

        assert!(socket_path.exists());
        assert!(!TmuxManager::remove_stale_socket_file(&socket_path));
        assert!(socket_path.exists());
    }

    #[test]
    fn shell_env_prefix_does_not_export_path() {
        let prefix = TmuxManager::shell_env_prefix(&[("AMF_SESSION", "amf-test")]);
        assert!(prefix.starts_with("env "));
        assert!(prefix.contains("AMF_TMUX_BIN="));
        assert!(prefix.contains("AMF_SESSION='amf-test'"));
        assert!(!prefix.contains("PATH="));
    }

    #[test]
    fn agent_launch_env_exports_explicit_session_context() {
        let prefix = TmuxManager::agent_launch_env("amf-test", "codex", "session-123");

        assert!(prefix.starts_with("env "));
        assert!(prefix.contains("AMF_ACTIVE='1'"));
        assert!(prefix.contains("AMF_SESSION='amf-test'"));
        assert!(prefix.contains("AMF_TMUX_SESSION='amf-test'"));
        assert!(prefix.contains("AMF_TMUX_WINDOW='codex'"));
        assert!(prefix.contains("AMF_FEATURE_SESSION_ID='session-123'"));
        assert!(prefix.contains("PATH="));
    }

    #[test]
    fn parses_pane_rows_and_drops_ones_without_a_pid() {
        let raw = "amf-alpha\tclaude\t1234\n\
                   amf-alpha\tterminal\t1235\n\
                   amf-beta\tclaude\t\n\
                   garbage\n";

        assert_eq!(
            super::parse_pane_list(raw),
            vec![
                ("amf-alpha".to_string(), "claude".to_string(), 1234),
                ("amf-alpha".to_string(), "terminal".to_string(), 1235),
            ]
        );
    }

    #[test]
    fn agent_launch_command_clears_shell_echo_before_starting_harness() {
        let cmd = TmuxManager::agent_launch_command("env AMF_SESSION='amf-test' codex".into());

        assert!(cmd.starts_with("printf '\\033[2J\\033[H'; "));
        assert!(cmd.ends_with("env AMF_SESSION='amf-test' codex"));
    }

    #[test]
    fn agent_launch_script_contains_full_command_and_self_removes() {
        let command = "printf '\\033[2J\\033[H'; env AMF_FEATURE_SESSION_ID='session-123' claude";
        let path = TmuxManager::write_agent_launch_script(command).unwrap();
        let script = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_file(&path);

        assert!(script.starts_with("#!/bin/sh\nrm -f -- \"$0\"\n"));
        assert!(script.ends_with("claude\n"));
        assert!(script.contains(command));
    }

    #[test]
    fn pane_default_terminal_can_be_overridden() {
        let _lock = env_lock().lock().unwrap();
        let _guard = EnvGuard::new(&["AMF_TMUX_DEFAULT_TERMINAL"]);
        unsafe {
            std::env::set_var("AMF_TMUX_DEFAULT_TERMINAL", "xterm-256color");
        }

        assert_eq!(
            TmuxManager::pane_default_terminal().as_deref(),
            Some("xterm-256color")
        );
    }

    #[test]
    fn empty_pane_default_terminal_override_disables_override() {
        let _lock = env_lock().lock().unwrap();
        let _guard = EnvGuard::new(&["AMF_TMUX_DEFAULT_TERMINAL"]);
        unsafe {
            std::env::set_var("AMF_TMUX_DEFAULT_TERMINAL", "");
        }

        assert_eq!(TmuxManager::pane_default_terminal(), None);
    }

    #[test]
    fn pane_terminal_modes_parse_cursor_screen_and_mouse_encoding() {
        use super::{MouseReporting, PaneTerminalModes};

        let shell = PaneTerminalModes::parse("4 7 0 0 0\n").unwrap();
        assert_eq!((shell.cursor_x, shell.cursor_y), (4, 7));
        assert!(!shell.alternate_screen);
        assert_eq!(shell.mouse, MouseReporting::Off);

        let full_screen = PaneTerminalModes::parse("0 0 1 1 1").unwrap();
        assert!(full_screen.alternate_screen);
        assert_eq!(full_screen.mouse, MouseReporting::Sgr);
        assert_eq!(
            PaneTerminalModes::parse("0 0 1 1 0").unwrap().mouse,
            MouseReporting::Legacy
        );
        // An SGR flag without any reporting mode asks for nothing.
        assert_eq!(
            PaneTerminalModes::parse("0 0 1 0 1").unwrap().mouse,
            MouseReporting::Off
        );

        assert_eq!(PaneTerminalModes::parse(""), None);
        assert_eq!(PaneTerminalModes::parse("1 2 0 0"), None);
        assert_eq!(PaneTerminalModes::parse("1 2 x 0 0"), None);
    }

    #[test]
    fn parse_window_ids_for_name_finds_duplicate_window_ids() {
        let raw = "@55\tantigravity\n@57\tantigravity\n@58\tantigravity-2\n";
        assert_eq!(
            super::parse_window_ids_for_name(raw, "antigravity"),
            vec!["@55".to_string(), "@57".to_string()]
        );
        assert_eq!(
            super::parse_window_ids_for_name(raw, "antigravity-2"),
            vec!["@58".to_string()]
        );
        assert!(super::parse_window_ids_for_name(raw, "missing").is_empty());
    }
}
