//! AMF Overlay: AMF Remote in a small always-on-top window, for watching and
//! answering agents beside a fullscreen game or app. See `overlay/README.md`.
//!
//! It is an ordinary top-level window. It never reads, hooks or sends input to
//! another process; the global hotkeys are registered for this window only.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod address;
#[cfg(any(windows, test))]
mod connections;
#[cfg(any(windows, test))]
mod tailscale;

#[cfg(not(windows))]
fn main() {
    eprintln!("AMF Overlay runs on Windows only. Build it with --target x86_64-pc-windows-gnu.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    if let Err(message) = app::run() {
        app::fatal(&message);
    }
}

#[cfg(windows)]
mod app {
    use std::borrow::Cow;
    use std::collections::HashMap;
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::str::FromStr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use global_hotkey::hotkey::HotKey;
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
    use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
    use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
    use tao::window::{Window, WindowBuilder};
    use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

    use crate::address::{self, origin, with_overlay_param};
    use crate::connections::{self, Connections};
    use crate::tailscale::{self, Tailnet};

    const DEFAULT_URL: &str = "http://localhost:47800/?overlay=1";
    const DEFAULT_HOME_KEY: &str = "ctrl+shift+KeyH";
    /// Tells the page it may offer "Switch computer" (this app has the screen).
    /// It also keeps a computer that isn't on screen (`amfBackground`) quiet,
    /// whatever version of AMF served its page. Every page starts out in the
    /// background, so one loading off screen can't pay for a summary or speak
    /// before it's told; the one on screen gets `ARRIVE_SCRIPT` once loaded.
    const INIT_SCRIPT: &str = "document.documentElement.classList.add('overlay-glass');\
        window.amfOverlayApp=true;window.amfBackground=true;\
        (()=>{const s=window.speechSynthesis;if(s){const speak=s.speak.bind(s);\
        s.speak=(u)=>{if(!window.amfBackground)speak(u);};}\
        const play=HTMLMediaElement.prototype.play;HTMLMediaElement.prototype.play=function(){\
        return window.amfBackground?Promise.reject(new Error('background')):play.call(this);};})();";
    /// Run as a computer leaves the screen. A page without `amfForeground`
    /// can't hold its summaries back, so it goes back to its list.
    const LEAVE_SCRIPT: &str = "window.amfBackground=true;\
        if(window.amfStopSpeaking)window.amfStopSpeaking();\
        else if(window.speechSynthesis&&speechSynthesis.speaking)speechSynthesis.cancel();\
        if(!window.amfForeground&&location.hash.startsWith('#/s/'))location.hash='#/';";
    /// Run as a computer comes on screen.
    const ARRIVE_SCRIPT: &str =
        "window.amfBackground=false;window.amfForeground&&window.amfForeground();";
    const DEFAULT_NEXT_KEY: &str = "ctrl+shift+KeyY";
    const DEFAULT_SHOW_KEY: &str = "ctrl+shift+KeyO";
    const DEFAULT_LOCK_KEY: &str = "ctrl+shift+KeyK";
    const DEFAULT_READ_KEY: &str = "ctrl+shift+KeyR";
    /// What the read hotkey asks of the page: stop reading aloud if it is,
    /// else read the brief again (`amfToggleRead` in app.js).
    pub(crate) const TOGGLE_READ_SCRIPT: &str = "window.amfToggleRead&&window.amfToggleRead()";
    /// Window opacity while locked, and while unlocked.
    const DEFAULT_OPACITY: f64 = 0.8;
    const UNLOCKED_ALPHA: u8 = 242;
    /// The page paints its background in exactly this color in the overlay
    /// (`--overlay-key` in app.css) and Windows leaves those pixels out, so
    /// only the panels show over the game. Keep the two in step.
    const KEY_RGB: (u8, u8, u8) = (1, 2, 3);
    const TITLE: &str = "AMF Overlay";
    /// How a second launch finds the running overlay's window.
    /// Menu entries that act on the page. They use only what any AMF with the
    /// overlay layout has, so they work against an older one too.
    const TOGGLE_LAYOUT_SCRIPT: &str = "(()=>{const k='amf-remote-overlay';\
        if(sessionStorage.getItem(k)==='on')sessionStorage.removeItem(k);\
        else sessionStorage.setItem(k,'on');location.reload();})()";
    const DISCONNECT_SCRIPT: &str = "document.getElementById('unpair')?.click()";
    const WINDOW_CLASS: &str = "AMFOverlayWindow";
    const LOCKED_SUFFIX: &str = " · locked";

    const USAGE: &str = "\
AMF Overlay: AMF Remote in a small always-on-top window.

Usage: amf-overlay.exe [options]

  --url <url>         AMF Remote address (default: the computer last chosen,
                      else http://localhost:47800/). ?overlay=1 is added.
  --show-key <keys>   Show or hide the window (default ctrl+shift+KeyO).
  --lock-key <keys>   Lock: frameless, see-through and click-through, so the
                      mouse goes to the game (default ctrl+shift+KeyK).
  --read-key <keys>   Stop reading the summary aloud, or read it again
                      (default ctrl+shift+KeyR).
  --home-key <keys>   Choose which computer to show (default ctrl+shift+KeyH).
  --next-key <keys>   Flip to the next connected computer (ctrl+shift+KeyY).
  --opacity <0.2-1>   Opacity while locked (default 0.8).

Keys use the W3C code names, e.g. alt+shift+F9, ctrl+Backquote.";

    struct Options {
        url: String,
        show_key: HotKey,
        show_key_name: String,
        lock_key: HotKey,
        lock_key_name: String,
        read_key: HotKey,
        read_key_name: String,
        home_key: HotKey,
        home_key_name: String,
        next_key: HotKey,
        next_key_name: String,
        locked_alpha: u8,
    }

    #[derive(Debug, Clone, Copy)]
    enum Action {
        Computers,
        Next,
        Close,
        Layout,
        Disconnect,
        Lock,
        Read,
        Reload,
        Hide,
        Quit,
    }

    impl Action {
        const ALL: [Action; 10] = [
            Action::Computers,
            Action::Next,
            Action::Close,
            Action::Layout,
            Action::Disconnect,
            Action::Lock,
            Action::Read,
            Action::Reload,
            Action::Hide,
            Action::Quit,
        ];

        fn id(self) -> String {
            format!("{self:?}")
        }
    }

    /// "ctrl+shift+KeyK" as a menu shows it: "Ctrl+Shift+K".
    pub(crate) fn key_label(keys: &str) -> String {
        keys.split('+')
            .map(|part| {
                let part = part.strip_prefix("Key").unwrap_or(part);
                let mut chars = part.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("+")
    }

    /// A menu entry for a connected computer is this followed by its origin.
    const GO_PREFIX: &str = "go:";

    // A tab puts the hotkey in the menu's right column. These are labels only:
    // the global hotkeys do the work.
    fn menu_item(action: Action, text: &str, keys: Option<&str>) -> MenuItem {
        let text = match keys {
            Some(keys) => format!("{text}\t{}", key_label(keys)),
            None => text.to_string(),
        };
        MenuItem::with_id(action.id(), text, true, None)
    }

    /// The window's menu bar, so nothing depends on knowing a hotkey. Locked
    /// hides it, along with the title bar. The second menu is the computers,
    /// filled by `fill_computers`.
    fn build_menu(options: &Options) -> Result<(Menu, Submenu), muda::Error> {
        let layout = menu_item(Action::Layout, "Full / compact view", None);
        let disconnect = menu_item(Action::Disconnect, "Unpair this computer\u{2026}", None);
        let lock = menu_item(Action::Lock, "Lock", Some(&options.lock_key_name));
        let read = menu_item(
            Action::Read,
            "Stop / replay read aloud",
            Some(&options.read_key_name),
        );
        let reload = menu_item(Action::Reload, "Reload", None);
        let hide = menu_item(Action::Hide, "Hide", Some(&options.show_key_name));
        let quit = menu_item(Action::Quit, "Quit", None);
        let entries = Submenu::with_items(
            "Menu",
            true,
            &[
                &layout,
                &lock,
                &read,
                &reload,
                &hide,
                &PredefinedMenuItem::separator(),
                &disconnect,
                &quit,
            ],
        )?;
        let computers = Submenu::new("Computers", true);
        let menu = Menu::new();
        menu.append(&entries)?;
        menu.append(&computers)?;
        Ok((menu, computers))
    }

    /// Connected computers, ticked for the one on screen, with how many agents
    /// need you on each. The menu's own title counts the ones off screen.
    fn fill_computers(
        menu: &Submenu,
        connections: &Connections,
        options: &Options,
    ) -> Result<(), muda::Error> {
        while menu.remove_at(0).is_some() {}
        for c in connections.iter() {
            let mut text = connections::name(&c.origin);
            if c.attention > 0 {
                text = format!("{text}\t{} need you", c.attention);
            }
            let on_screen = connections.active() == Some(c.origin.as_str());
            let id = format!("{GO_PREFIX}{}", c.origin);
            menu.append(&CheckMenuItem::with_id(id, text, true, on_screen, None))?;
        }
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&menu_item(
            Action::Computers,
            "Add or choose\u{2026}",
            Some(&options.home_key_name),
        ))?;
        menu.append(&menu_item(
            Action::Next,
            "Next computer",
            Some(&options.next_key_name),
        ))?;
        menu.append(&menu_item(Action::Close, "Close this connection", None))?;
        menu.set_text(match connections.others_attention() {
            0 => "Computers".to_string(),
            n => format!("Computers ({n})"),
        });
        Ok(())
    }

    #[derive(Debug)]
    enum UserEvent {
        HotKey(GlobalHotKeyEvent),
        /// A computer's page changed its title: its origin, and the title.
        Title(String, String),
        /// A computer's page finished loading: its origin.
        PageLoaded(String),
        /// A connected computer picked from the menu.
        Show(String),
        /// From a hotkey, the menu or (for `Computers`) the page.
        Do(Action),
        /// An address chosen on that screen.
        Connect(String),
        /// That screen asked for the tailnet's computers.
        FindDevices,
        Devices(Tailnet),
    }

    pub fn fatal(message: &str) {
        message_box(
            message,
            windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
        );
        std::process::exit(1);
    }

    fn warn(message: &str) {
        message_box(
            message,
            windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
        );
    }

    /// A GUI-subsystem exe has no console, so messages go to a message box.
    fn message_box(message: &str, icon: u32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_OK, MessageBoxW};
        let text = wide(message);
        let caption = wide(TITLE);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_OK | icon,
            )
        };
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn parse_options() -> Result<Options, String> {
        let mut url = None;
        let mut home = DEFAULT_HOME_KEY.to_string();
        let mut next = DEFAULT_NEXT_KEY.to_string();
        let mut show = DEFAULT_SHOW_KEY.to_string();
        let mut lock = DEFAULT_LOCK_KEY.to_string();
        let mut read = DEFAULT_READ_KEY.to_string();
        let mut opacity = DEFAULT_OPACITY;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = |name: &str| {
                args.next()
                    .ok_or(format!("{name} needs a value\n\n{USAGE}"))
            };
            match arg.as_str() {
                "--url" => url = Some(with_overlay_param(&value("--url")?)?),
                "--home-key" => home = value("--home-key")?,
                "--next-key" => next = value("--next-key")?,
                "--show-key" => show = value("--show-key")?,
                "--lock-key" => lock = value("--lock-key")?,
                "--read-key" => read = value("--read-key")?,
                "--opacity" => {
                    let raw = value("--opacity")?;
                    opacity = raw
                        .parse()
                        .map_err(|_| format!("--opacity: not a number: {raw}"))?;
                    if !(0.2..=1.0).contains(&opacity) {
                        return Err("--opacity must be between 0.2 and 1".into());
                    }
                }
                "-h" | "--help" => return Err(USAGE.into()),
                other => return Err(format!("Unknown option: {other}\n\n{USAGE}")),
            }
        }
        let hotkey = |keys: &str, flag: &str| {
            HotKey::from_str(keys).map_err(|e| format!("{flag} {keys}: {e}"))
        };
        // Without --url, reopen the computer that was on screen.
        let url = url.unwrap_or_else(|| {
            load_connected()
                .first()
                .and_then(|o| address::normalize(o).ok())
                .unwrap_or_else(|| DEFAULT_URL.to_string())
        });
        Ok(Options {
            url,
            show_key: hotkey(&show, "--show-key")?,
            show_key_name: show,
            lock_key: hotkey(&lock, "--lock-key")?,
            lock_key_name: lock,
            read_key: hotkey(&read, "--read-key")?,
            read_key_name: read,
            home_key: hotkey(&home, "--home-key")?,
            home_key_name: home,
            next_key: hotkey(&next, "--next-key")?,
            next_key_name: next,
            locked_alpha: (opacity * 255.0).round() as u8,
        })
    }

    fn data_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("AMF Overlay")
    }

    // ---- Recently chosen computers -------------------------------------------

    fn recent_file() -> PathBuf {
        data_dir().join("computers.txt")
    }

    fn load_recent() -> Vec<String> {
        std::fs::read_to_string(recent_file())
            .map(|text| address::parse_recent(&text))
            .unwrap_or_default()
    }

    fn save_recent(origin: &str) {
        let list = address::remember(&load_recent(), origin);
        let _ = std::fs::create_dir_all(data_dir());
        let _ = std::fs::write(recent_file(), list.join("\n"));
    }

    // ---- Tailnet computers -----------------------------------------------------

    /// Runs a console program without flashing a window, giving up after
    /// `timeout`. `None` if it couldn't start.
    fn run_quietly(program: &Path, args: &[&str], timeout: Duration) -> Option<String> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            let _ = send.send(text);
        });
        let text = receive.recv_timeout(timeout).unwrap_or_default();
        let _ = child.kill();
        let _ = child.wait();
        Some(text)
    }

    fn tailscale_status() -> Tailnet {
        let installed = std::env::var_os("ProgramFiles")
            .map(|dir| PathBuf::from(dir).join("Tailscale").join("tailscale.exe"))
            .filter(|path| path.is_file());
        let program = installed.unwrap_or_else(|| PathBuf::from("tailscale.exe"));
        match run_quietly(&program, &["status", "--json"], Duration::from_secs(8)) {
            Some(text) => tailscale::parse_status(&text),
            None => Tailnet::Missing,
        }
    }

    /// Whether AMF Remote answers at `host`, using the curl Windows ships.
    fn amf_answers(host: &str) -> bool {
        let curl = std::env::var_os("SystemRoot")
            .map(|dir| PathBuf::from(dir).join("System32").join("curl.exe"))
            .unwrap_or_else(|| PathBuf::from("curl.exe"));
        let url = format!("https://{host}/health");
        let args = ["-s", "-m", "5", "-o", "NUL", "-w", "%{http_code}", &url];
        run_quietly(&curl, &args, Duration::from_secs(7)).is_some_and(|code| code == "200")
    }

    /// Reports the list as soon as Tailscale answers, then again once each
    /// online computer has been asked for AMF.
    fn find_devices(report: impl Fn(Tailnet)) {
        let found = tailscale_status();
        report(found.clone());
        let Tailnet::Devices(mut devices) = found else {
            return;
        };
        std::thread::scope(|scope| {
            for device in devices.iter_mut().filter(|d| d.online) {
                scope.spawn(|| device.ready = Some(amf_answers(&device.host)));
            }
        });
        report(Tailnet::Devices(devices));
    }

    // ---- Connected computers -------------------------------------------------

    fn connected_file() -> PathBuf {
        data_dir().join("connected.txt")
    }

    fn load_connected() -> Vec<String> {
        std::fs::read_to_string(connected_file())
            .map(|text| connections::parse_saved(&text))
            .unwrap_or_default()
    }

    /// The window's pages: one per connected computer, all running, plus the
    /// Computers screen. Only one is in view; the rest sit just off the left
    /// edge, still "visible" to the browser so they keep saying who needs you.
    struct Pages {
        // WebView2 keeps its profile (and each computer's pairing token) here
        // rather than next to the exe, which may sit on a WSL share.
        context: WebContext,
        proxy: EventLoopProxy<UserEvent>,
        computers: HashMap<String, (WebView, String)>,
        picker: Option<WebView>,
        connections: Connections,
        /// The Computers screen is in view.
        picking: bool,
        locked: bool,
    }

    impl Pages {
        fn builder(&mut self) -> WebViewBuilder<'_> {
            WebViewBuilder::new_with_web_context(&mut self.context)
                .with_devtools(false)
                // Key-colored until the page paints, so it never flashes a box.
                .with_background_color((KEY_RGB.0, KEY_RGB.1, KEY_RGB.2, 255))
                // Mark the page as in the overlay before its own scripts run,
                // so it never flashes opaque.
                .with_initialization_script(INIT_SCRIPT)
                .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        }

        /// A page that may only ever be on `url`'s origin.
        fn computer_page(&mut self, window: &Window, url: &str) -> Result<WebView, wry::Error> {
            let home = origin(url).to_string();
            let (stay, titled, loaded) = (home.clone(), home.clone(), home);
            let (title_proxy, load_proxy, ipc_proxy) =
                (self.proxy.clone(), self.proxy.clone(), self.proxy.clone());
            self.builder()
                .with_url(url)
                .with_bounds(bounds(window, false))
                .with_navigation_handler(move |to| origin(&to) == stay)
                // All a computer's page may ask for is the Computers screen.
                .with_ipc_handler(move |request| {
                    if request.body() == "choose-computer" {
                        let _ = ipc_proxy.send_event(UserEvent::Do(Action::Computers));
                    }
                })
                .with_on_page_load_handler(move |event, _| {
                    if matches!(event, PageLoadEvent::Finished) {
                        let _ = load_proxy.send_event(UserEvent::PageLoaded(loaded.clone()));
                    }
                })
                .with_document_title_changed_handler(move |title| {
                    let _ = title_proxy.send_event(UserEvent::Title(titled.clone(), title));
                })
                .build_as_child(window)
        }

        /// The built-in screen, which alone may say where to connect.
        fn picker_page(&mut self, window: &Window) -> Result<WebView, wry::Error> {
            let ipc_proxy = self.proxy.clone();
            self.builder()
                .with_url(address::CONNECT_URL)
                .with_bounds(bounds(window, false))
                .with_navigation_handler(|to| origin(&to) == origin(address::CONNECT_URL))
                .with_custom_protocol(address::PROTOCOL.into(), |_, _| {
                    let page = address::connect_page(&load_recent());
                    let mut response = wry::http::Response::new(Cow::Owned(page.into_bytes()));
                    response.headers_mut().insert(
                        wry::http::header::CONTENT_TYPE,
                        wry::http::HeaderValue::from_static("text/html; charset=utf-8"),
                    );
                    response
                })
                .with_ipc_handler(move |request| {
                    let message = request.body();
                    if message == "devices" {
                        let _ = ipc_proxy.send_event(UserEvent::FindDevices);
                    } else if let Some(to) = message.strip_prefix("connect:") {
                        let _ = ipc_proxy.send_event(UserEvent::Connect(to.to_string()));
                    }
                })
                .build_as_child(window)
        }

        /// The page in view, if it's a computer's.
        fn current(&self) -> Option<&WebView> {
            if self.picking {
                return None;
            }
            let origin = self.connections.active()?;
            self.computers.get(origin).map(|(page, _)| page)
        }

        fn title(&self) -> &str {
            match self.connections.active() {
                Some(origin) if !self.picking => self
                    .computers
                    .get(origin)
                    .map_or("", |(_, title)| title.as_str()),
                _ => "",
            }
        }

        fn in_view(&self, origin: &str) -> bool {
            !self.picking && self.connections.active() == Some(origin)
        }

        /// Moves the page in view into the window and the rest out of it.
        fn layout(&self, window: &Window) {
            let size = window.inner_size();
            if size.width == 0 || size.height == 0 {
                return; // minimized
            }
            for (origin, (page, _)) in &self.computers {
                let _ = page.set_bounds(bounds(window, self.in_view(origin)));
            }
            if let Some(picker) = &self.picker {
                let _ = picker.set_bounds(bounds(window, self.picking));
            }
        }

        /// Tells the page leaving the screen to hush, and the one arriving to
        /// carry on.
        fn leave(&self) {
            if let Some(page) = self.current() {
                let _ = page.evaluate_script(LEAVE_SCRIPT);
            }
        }

        fn arrive(&self, window: &Window) {
            self.layout(window);
            window.set_title(&window_title(self.title(), self.locked));
            let page = self.current().or(self.picker.as_ref());
            if let Some(page) = page {
                let _ = page.evaluate_script(ARRIVE_SCRIPT);
                if !self.locked {
                    let _ = page.focus();
                }
            }
            self.save();
        }

        fn save(&self) {
            let _ = std::fs::create_dir_all(data_dir());
            let _ = std::fs::write(connected_file(), self.connections.saved());
        }

        /// Put a computer on screen, connecting to it first if needed. A
        /// pasted pairing link (`code=`) is loaded even if already connected.
        fn show(&mut self, window: &Window, url: &str) -> Result<(), wry::Error> {
            let to = origin(url).to_string();
            let page = match self.computers.get(&to) {
                Some((page, _)) => {
                    if url.contains("code=") {
                        page.load_url(url)?;
                    }
                    None
                }
                None => Some(self.computer_page(window, url)?),
            };
            self.leave();
            if let Some(dropped) = self.connections.show(&to) {
                self.computers.remove(&dropped);
            }
            if let Some(page) = page {
                self.computers.insert(to, (page, String::new()));
            }
            self.picking = false;
            self.arrive(window);
            Ok(())
        }

        /// Connect without leaving what's on screen.
        fn restore(&mut self, window: &Window, origin_url: &str) {
            if self.computers.contains_key(origin_url) {
                return;
            }
            let Ok(url) = address::normalize(origin_url) else {
                return;
            };
            if !self.connections.add(origin_url) {
                return;
            }
            match self.computer_page(window, &url) {
                Ok(page) => {
                    self.computers
                        .insert(origin_url.to_string(), (page, String::new()));
                }
                Err(_) => self.connections.close(origin_url),
            }
        }

        fn choose(&mut self, window: &Window) -> Result<(), wry::Error> {
            self.leave();
            match &self.picker {
                // Reload, for an up-to-date list.
                Some(picker) => picker.load_url(address::CONNECT_URL)?,
                None => self.picker = Some(self.picker_page(window)?),
            }
            self.picking = true;
            self.arrive(window);
            Ok(())
        }

        /// Closes the computer on screen. On the Computers screen none is, so
        /// it does nothing rather than close the one hidden behind it.
        fn close_current(&mut self, window: &Window) -> Result<(), wry::Error> {
            if self.picking {
                return Ok(());
            }
            let Some(origin) = self.connections.active().map(str::to_string) else {
                return Ok(());
            };
            self.computers.remove(&origin);
            self.connections.close(&origin);
            if self.connections.active().is_none() {
                return self.choose(window);
            }
            self.picking = false;
            self.arrive(window);
            Ok(())
        }

        fn run_in_current(&self, script: &str) {
            if let Some(page) = self.current() {
                let _ = page.evaluate_script(script);
            }
        }

        fn set_locked_state(&self) {
            let script = page_state_script(self.locked);
            for (page, _) in self.computers.values() {
                let _ = page.evaluate_script(&script);
            }
        }
    }

    /// Filling the window, or the same size just off its left edge.
    fn bounds(window: &Window, in_view: bool) -> Rect {
        let size = window.inner_size();
        let x = if in_view {
            0
        } else {
            -(size.width as i32) - 100
        };
        Rect {
            position: wry::dpi::PhysicalPosition::new(x, 0).into(),
            size: wry::dpi::PhysicalSize::new(size.width, size.height).into(),
        }
    }

    // ---- Window position, remembered between launches -----------------------

    fn geometry_file() -> PathBuf {
        data_dir().join("window.txt")
    }

    fn load_geometry() -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
        let text = std::fs::read_to_string(geometry_file()).ok()?;
        let n: Vec<i64> = text
            .split_whitespace()
            .filter_map(|v| v.parse().ok())
            .collect();
        let [x, y, w, h] = n[..] else { return None };
        if !(200..=10_000).contains(&w) || !(200..=10_000).contains(&h) {
            return None;
        }
        Some((
            PhysicalPosition::new(x as i32, y as i32),
            PhysicalSize::new(w as u32, h as u32),
        ))
    }

    fn save_geometry(window: &Window) {
        let (Ok(pos), size) = (window.outer_position(), window.inner_size()) else {
            return;
        };
        let _ = std::fs::create_dir_all(data_dir());
        let _ = std::fs::write(
            geometry_file(),
            format!("{} {} {} {}", pos.x, pos.y, size.width, size.height),
        );
    }

    /// True if the saved spot still overlaps a monitor (they can be unplugged).
    fn on_a_monitor(window: &Window, pos: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> bool {
        window.available_monitors().any(|m| {
            let (mp, ms) = (m.position(), m.size());
            pos.x + 100 < mp.x + ms.width as i32
                && pos.x + size.width as i32 > mp.x + 100
                && pos.y + 50 < mp.y + ms.height as i32
                && pos.y >= mp.y - 20
        })
    }

    // ---- Locked mode and transparency ------------------------------------------

    /// Unlocked: a normal window with a title bar to move, resize and click.
    /// Locked: frameless and click-through, a heads-up display. The page
    /// hides its controls to match (see `page_state_script`).
    fn set_locked(window: &Window, menu: &Menu, page_title: &str, locked: bool, alpha: u8) {
        let hwnd = window.hwnd();
        // SAFETY: `hwnd` is this live window, which the menu was added to.
        let _ = unsafe {
            if locked {
                menu.hide_for_hwnd(hwnd)
            } else {
                menu.show_for_hwnd(hwnd)
            }
        };
        window.set_decorations(!locked);
        window.set_undecorated_shadow(!locked);
        let _ = window.set_ignore_cursor_events(locked);
        apply_layer(window, alpha);
        window.set_title(&window_title(page_title, locked));
    }

    /// Makes the window layered with a color key and an overall alpha: the
    /// page's key-colored background disappears (and clicks there pass
    /// through), and what's left is drawn at `alpha`.
    ///
    /// Per-pixel transparency isn't an option: click-through needs a layered
    /// window, and Windows composes a layered window with only a color key
    /// and one alpha. tao also rewrites the extended style when it changes
    /// window flags, so this is reapplied after window events.
    fn apply_layer(window: &Window, alpha: u8) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, LWA_COLORKEY, SetLayeredWindowAttributes,
            SetWindowLongPtrW, WS_EX_LAYERED,
        };
        let hwnd = window.hwnd() as windows_sys::Win32::Foundation::HWND;
        let (r, g, b) = KEY_RGB;
        let key = u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16);
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if style & WS_EX_LAYERED as isize == 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as isize);
            }
            SetLayeredWindowAttributes(hwnd, key, alpha, LWA_COLORKEY | LWA_ALPHA);
        }
    }

    fn layer_missing(window: &Window) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_LAYERED,
        };
        let hwnd = window.hwnd() as windows_sys::Win32::Foundation::HWND;
        unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED as isize == 0 }
    }

    /// Run on every page load, so the page knows it's in the overlay window
    /// (`overlay-glass`: paint the key color) and whether it's locked.
    pub(crate) fn page_state_script(locked: bool) -> String {
        format!(
            "(()=>{{const r=document.documentElement;r.classList.add('overlay-glass');\
             r.classList.toggle('overlay-locked',{locked});}})()"
        )
    }

    /// The page title carries the attention count ("(2) AMF Remote"), which
    /// the taskbar shows. A locked window says so, as its title bar is gone.
    pub(crate) fn window_title(page_title: &str, locked: bool) -> String {
        let page = if page_title.is_empty() {
            TITLE
        } else {
            page_title
        };
        if locked {
            format!("{page}{LOCKED_SUFFIX}")
        } else {
            page.to_string()
        }
    }

    // ---- Main loop ----------------------------------------------------------------

    /// One overlay at a time: a second copy would fail to register the
    /// hotkeys. If one is already running, bring its window forward and
    /// return true.
    fn already_running() -> bool {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowW, SW_SHOW, SetForegroundWindow, ShowWindow,
        };
        let name = wide("Local\\AMFOverlaySingleInstance");
        unsafe {
            // Held, never closed, until this process exits.
            let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if mutex.is_null() || GetLastError() != ERROR_ALREADY_EXISTS {
                return false;
            }
            let class = wide(WINDOW_CLASS);
            let hwnd = FindWindowW(class.as_ptr(), std::ptr::null());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
            }
        }
        true
    }

    pub fn run() -> Result<(), String> {
        let options = parse_options()?;
        if already_running() {
            return Ok(());
        }
        let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

        let window = WindowBuilder::new()
            .with_window_classname(WINDOW_CLASS)
            .with_title(TITLE)
            .with_always_on_top(true)
            .with_inner_size(LogicalSize::new(380.0, 640.0))
            .with_min_inner_size(LogicalSize::new(260.0, 240.0))
            .build(&event_loop)
            .map_err(|e| format!("Could not open the window: {e}"))?;
        // Before restoring the size, so the menu bar is counted in it.
        let (menu, computers_menu) =
            build_menu(&options).map_err(|e| format!("Could not build the menu: {e}"))?;
        // SAFETY: the window outlives the menu; both live in the event loop.
        unsafe { menu.init_for_hwnd(window.hwnd()) }
            .map_err(|e| format!("Could not add the menu: {e}"))?;
        // muda wants a `Sync` handler; the proxy alone isn't.
        let menu_proxy = Mutex::new(event_loop.create_proxy());
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let id: &str = event.id.as_ref();
            let wanted = match id.strip_prefix(GO_PREFIX) {
                Some(origin) => Some(UserEvent::Show(origin.to_string())),
                None => Action::ALL
                    .into_iter()
                    .find(|a| event.id == a.id())
                    .map(UserEvent::Do),
            };
            if let Some(wanted) = wanted
                && let Ok(proxy) = menu_proxy.lock()
            {
                let _ = proxy.send_event(wanted);
            }
        })));
        if let Some((pos, size)) = load_geometry()
            && on_a_monitor(&window, pos, size)
        {
            window.set_outer_position(pos);
            window.set_inner_size(size);
        }

        let mut pages = Pages {
            context: WebContext::new(Some(data_dir().join("WebView2"))),
            proxy: event_loop.create_proxy(),
            computers: HashMap::new(),
            picker: None,
            connections: Connections::default(),
            picking: false,
            locked: false,
        };
        let saved = load_connected();
        pages.show(&window, &options.url).map_err(|e| {
            format!(
                "Could not start WebView2: {e}\n\nIt ships with Windows 11 and current Edge; \
                 otherwise install the Evergreen runtime from Microsoft."
            )
        })?;
        // Reconnect to the rest.
        for other in &saved {
            pages.restore(&window, other);
        }
        pages.save();
        let _ = fill_computers(&computers_menu, &pages.connections, &options);

        let hotkeys =
            GlobalHotKeyManager::new().map_err(|e| format!("Hotkeys unavailable: {e}"))?;
        // A key another app already holds is a warning, not a failure: the
        // overlay still works, and the message says how to pick another.
        let taken: Vec<String> = [
            (options.show_key, &options.show_key_name, "--show-key"),
            (options.lock_key, &options.lock_key_name, "--lock-key"),
            (options.read_key, &options.read_key_name, "--read-key"),
            (options.home_key, &options.home_key_name, "--home-key"),
            (options.next_key, &options.next_key_name, "--next-key"),
        ]
        .into_iter()
        .filter(|(key, _, _)| hotkeys.register(*key).is_err())
        .map(|(_, name, flag)| format!("{name} (change it with {flag})"))
        .collect();
        if !taken.is_empty() {
            warn(&format!(
                "Another app already uses this hotkey, so the overlay can't:\n\n{}\n\n\
                 The overlay still runs. To pick another key, make a shortcut to \
                 amf-overlay.exe and add the option to its Target, for example \
                 --lock-key ctrl+alt+KeyL.",
                taken.join("\n")
            ));
        }
        let hotkey_proxy = event_loop.create_proxy();
        GlobalHotKeyEvent::set_event_handler(Some(move |event| {
            let _ = hotkey_proxy.send_event(UserEvent::HotKey(event));
        }));

        apply_layer(&window, UNLOCKED_ALPHA);
        let (show_id, lock_id, read_id, home_id, next_id) = (
            options.show_key.id(),
            options.lock_key.id(),
            options.read_key.id(),
            options.home_key.id(),
            options.next_key.id(),
        );
        let action_proxy = event_loop.create_proxy();
        let device_proxy = event_loop.create_proxy();
        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            // The loop owns these: dropping them would unregister the hotkeys
            // or lose the menu.
            let _ = (&hotkeys, &menu);
            // Which computers, or their counts, changed: redraw their menu.
            let mut menu_stale = false;
            let mut failed = None;
            match event {
                Event::UserEvent(UserEvent::HotKey(e)) if e.state == HotKeyState::Pressed => {
                    let action = [
                        (show_id, Action::Hide),
                        (lock_id, Action::Lock),
                        (read_id, Action::Read),
                        (home_id, Action::Computers),
                        (next_id, Action::Next),
                    ]
                    .into_iter()
                    .find(|(id, _)| *id == e.id);
                    if let Some((_, action)) = action {
                        let _ = action_proxy.send_event(UserEvent::Do(action));
                    }
                }
                Event::UserEvent(UserEvent::Do(action)) => match action {
                    // Ask the window rather than tracking it: a second
                    // launch can show it too (see `already_running`).
                    Action::Hide => {
                        let visible = !window.is_visible();
                        window.set_visible(visible);
                        if visible && !pages.locked {
                            window.set_focus();
                        }
                    }
                    Action::Lock => {
                        pages.locked = !pages.locked;
                        window.set_visible(true);
                        let alpha = locked_alpha(&options, pages.locked);
                        set_locked(&window, &menu, pages.title(), pages.locked, alpha);
                        pages.set_locked_state();
                        pages.layout(&window);
                        save_geometry(&window);
                    }
                    Action::Computers => {
                        // It has to be clickable, so unlock and show.
                        window.set_visible(true);
                        if pages.locked {
                            pages.locked = false;
                            set_locked(&window, &menu, pages.title(), false, UNLOCKED_ALPHA);
                            pages.set_locked_state();
                        }
                        window.set_focus();
                        failed = pages.choose(&window).err();
                        menu_stale = true;
                    }
                    // Works locked. From the Computers screen it goes back to
                    // the computer that was on.
                    Action::Next => {
                        let to = if pages.picking {
                            pages.connections.active().map(str::to_string)
                        } else {
                            pages.connections.next()
                        };
                        if let Some(to) = to {
                            let _ = action_proxy.send_event(UserEvent::Show(to));
                        }
                    }
                    Action::Close => {
                        failed = pages.close_current(&window).err();
                        menu_stale = true;
                    }
                    // Works locked, when the page's buttons can't be clicked.
                    Action::Read => pages.run_in_current(TOGGLE_READ_SCRIPT),
                    Action::Layout => pages.run_in_current(TOGGLE_LAYOUT_SCRIPT),
                    Action::Disconnect => pages.run_in_current(DISCONNECT_SCRIPT),
                    Action::Reload => {
                        if let Some(page) = pages.current() {
                            let _ = page.reload();
                        }
                    }
                    Action::Quit => {
                        save_geometry(&window);
                        *control_flow = ControlFlow::Exit;
                    }
                },
                Event::UserEvent(UserEvent::Show(to)) => {
                    if let Ok(url) = address::normalize(&to) {
                        failed = pages.show(&window, &url).err();
                    }
                    menu_stale = true;
                }
                Event::UserEvent(UserEvent::Connect(to)) => match address::normalize(&to) {
                    Ok(url) => {
                        save_recent(origin(&url));
                        failed = pages.show(&window, &url).err();
                        menu_stale = true;
                    }
                    Err(message) => warn(&message),
                },
                Event::UserEvent(UserEvent::FindDevices) => {
                    let proxy = device_proxy.clone();
                    // Off the UI thread: Tailscale and the checks can be slow.
                    std::thread::spawn(move || {
                        find_devices(|found| {
                            let _ = proxy.send_event(UserEvent::Devices(found));
                        });
                    });
                }
                Event::UserEvent(UserEvent::Devices(found)) => {
                    if let Some(picker) = &pages.picker {
                        let _ = picker.evaluate_script(&tailscale::show_script(&found));
                    }
                }
                Event::UserEvent(UserEvent::PageLoaded(loaded)) => {
                    if let Some((page, _)) = pages.computers.get(&loaded) {
                        let _ = page.evaluate_script(&page_state_script(pages.locked));
                        // It loaded in the background (`INIT_SCRIPT`); bring
                        // it forward if it's the one on screen.
                        if pages.in_view(&loaded) {
                            let _ = page.evaluate_script(ARRIVE_SCRIPT);
                        }
                    }
                }
                Event::UserEvent(UserEvent::Title(from, title)) => {
                    menu_stale = pages.connections.set_title(&from, &title);
                    if let Some((_, current)) = pages.computers.get_mut(&from) {
                        *current = title;
                    }
                    window.set_title(&window_title(pages.title(), pages.locked));
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    save_geometry(&window);
                    *control_flow = ControlFlow::Exit;
                }
                Event::WindowEvent { event, .. } => {
                    if layer_missing(&window) {
                        apply_layer(&window, locked_alpha(&options, pages.locked));
                    }
                    match event {
                        WindowEvent::Resized(_) => pages.layout(&window),
                        WindowEvent::Focused(true) if !pages.locked => {
                            let page = pages.current().or(pages.picker.as_ref());
                            if let Some(page) = page {
                                let _ = page.focus();
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            if menu_stale {
                let _ = fill_computers(&computers_menu, &pages.connections, &options);
            }
            if let Some(error) = failed {
                warn(&format!("Could not open that page: {error}"));
            }
        });
    }

    fn locked_alpha(options: &Options, locked: bool) -> u8 {
        if locked {
            options.locked_alpha
        } else {
            UNLOCKED_ALPHA
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::app::*;

    #[test]
    fn menu_shows_hotkeys_readably() {
        assert_eq!(key_label("ctrl+shift+KeyK"), "Ctrl+Shift+K");
        assert_eq!(key_label("alt+F9"), "Alt+F9");
    }

    #[test]
    fn page_state() {
        assert!(page_state_script(true).contains("toggle('overlay-locked',true)"));
        assert!(page_state_script(false).contains("toggle('overlay-locked',false)"));
    }

    #[test]
    fn read_hotkey_calls_the_page_only_if_it_has_the_hook() {
        // The script must not throw on a page that doesn't define the hook
        // (an older AMF): it checks first.
        assert!(TOGGLE_READ_SCRIPT.starts_with("window.amfToggleRead&&"));
    }

    #[test]
    fn locked_title() {
        assert_eq!(
            window_title("(2) AMF Remote", true),
            "(2) AMF Remote · locked"
        );
        assert_eq!(window_title("", false), "AMF Overlay");
    }
}
