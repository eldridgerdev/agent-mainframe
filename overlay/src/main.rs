//! AMF Overlay: AMF Remote in a small always-on-top window, for watching and
//! answering agents beside a fullscreen game or app. See `overlay/README.md`.
//!
//! It is an ordinary top-level window. It never reads, hooks or sends input to
//! another process; the global hotkeys are registered for this window only.

#![cfg_attr(windows, windows_subsystem = "windows")]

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
    use std::path::PathBuf;
    use std::str::FromStr;

    use global_hotkey::hotkey::HotKey;
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
    use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
    use tao::window::{Window, WindowBuilder};
    use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebViewBuilder};

    const DEFAULT_URL: &str = "http://localhost:47800/?overlay=1";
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
    const WINDOW_CLASS: &str = "AMFOverlayWindow";
    const LOCKED_SUFFIX: &str = " · locked";

    const USAGE: &str = "\
AMF Overlay: AMF Remote in a small always-on-top window.

Usage: amf-overlay.exe [options]

  --url <url>         AMF Remote address (default http://localhost:47800/).
                      ?overlay=1 is added if missing.
  --show-key <keys>   Show or hide the window (default ctrl+shift+KeyO).
  --lock-key <keys>   Lock: frameless, see-through and click-through, so the
                      mouse goes to the game (default ctrl+shift+KeyK).
  --read-key <keys>   Stop reading the summary aloud, or read it again
                      (default ctrl+shift+KeyR).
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
        locked_alpha: u8,
    }

    #[derive(Debug)]
    enum UserEvent {
        HotKey(GlobalHotKeyEvent),
        Title(String),
        PageLoaded,
    }

    pub fn fatal(message: &str) {
        message_box(message, windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR);
        std::process::exit(1);
    }

    fn warn(message: &str) {
        message_box(message, windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING);
    }

    /// A GUI-subsystem exe has no console, so messages go to a message box.
    fn message_box(message: &str, icon: u32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_OK, MessageBoxW};
        let text = wide(message);
        let caption = wide(TITLE);
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_OK | icon) };
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn parse_options() -> Result<Options, String> {
        let mut url = DEFAULT_URL.to_string();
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
                "--url" => url = with_overlay_param(&value("--url")?)?,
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
        Ok(Options {
            url,
            show_key: hotkey(&show, "--show-key")?,
            show_key_name: show,
            lock_key: hotkey(&lock, "--lock-key")?,
            lock_key_name: lock,
            read_key: hotkey(&read, "--read-key")?,
            read_key_name: read,
            locked_alpha: (opacity * 255.0).round() as u8,
        })
    }

    /// Accepts http(s) URLs only, and makes sure they ask for the overlay layout.
    pub(crate) fn with_overlay_param(url: &str) -> Result<String, String> {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!("--url must start with http:// or https://: {url}"));
        }
        if url.contains("overlay=") {
            return Ok(url.to_string());
        }
        let (base, hash) = url.split_once('#').unwrap_or((url, ""));
        let sep = if base.contains('?') { '&' } else { '?' };
        let hash = if hash.is_empty() {
            String::new()
        } else {
            format!("#{hash}")
        };
        Ok(format!("{base}{sep}overlay=1{hash}"))
    }

    /// `scheme://host[:port]` of a URL, for keeping the webview on AMF.
    pub(crate) fn origin(url: &str) -> &str {
        let after_scheme = url.find("://").map_or(0, |i| i + 3);
        let end = url[after_scheme..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |i| after_scheme + i);
        &url[..end]
    }

    fn data_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("AMF Overlay")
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
    fn set_locked(window: &Window, page_title: &str, locked: bool, alpha: u8) {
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
        if let Some((pos, size)) = load_geometry()
            && on_a_monitor(&window, pos, size)
        {
            window.set_outer_position(pos);
            window.set_inner_size(size);
        }

        // WebView2 keeps its profile (and AMF Remote's pairing token) here
        // rather than next to the exe, which may sit on a WSL share.
        let mut context = WebContext::new(Some(data_dir().join("WebView2")));
        let allowed_origin = origin(&options.url).to_string();
        let title_proxy = event_loop.create_proxy();
        let load_proxy = event_loop.create_proxy();
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(&options.url)
            .with_devtools(false)
            // Key-colored until the page paints, so it never flashes a box.
            .with_background_color((KEY_RGB.0, KEY_RGB.1, KEY_RGB.2, 255))
            // Mark the page as in the overlay before its own scripts run, so
            // it never flashes opaque.
            .with_initialization_script("document.documentElement.classList.add('overlay-glass');")
            .with_on_page_load_handler(move |event, _| {
                if matches!(event, PageLoadEvent::Finished) {
                    let _ = load_proxy.send_event(UserEvent::PageLoaded);
                }
            })
            // Stay on AMF: no navigating elsewhere, no pop-up windows.
            .with_navigation_handler(move |url| origin(&url) == allowed_origin)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_document_title_changed_handler(move |title| {
                let _ = title_proxy.send_event(UserEvent::Title(title));
            })
            .build(&window)
            .map_err(|e| {
                format!(
                    "Could not start WebView2: {e}\n\nIt ships with Windows 11 and current Edge; \
                     otherwise install the Evergreen runtime from Microsoft."
                )
            })?;

        let hotkeys =
            GlobalHotKeyManager::new().map_err(|e| format!("Hotkeys unavailable: {e}"))?;
        // A key another app already holds is a warning, not a failure: the
        // overlay still works, and the message says how to pick another.
        let taken: Vec<String> = [
            (options.show_key, &options.show_key_name, "--show-key"),
            (options.lock_key, &options.lock_key_name, "--lock-key"),
            (options.read_key, &options.read_key_name, "--read-key"),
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
        let (show_id, lock_id, read_id) = (
            options.show_key.id(),
            options.lock_key.id(),
            options.read_key.id(),
        );
        let mut locked = false;
        let mut page_title = String::new();

        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            // The loop owns these: dropping them would close the page and
            // unregister the hotkeys.
            let _ = (&webview, &hotkeys, &context);
            match event {
                Event::UserEvent(UserEvent::HotKey(e)) if e.state == HotKeyState::Pressed => {
                    // Ask the window rather than tracking it: a second
                    // launch can show it too (see `already_running`).
                    if e.id == show_id {
                        let visible = !window.is_visible();
                        window.set_visible(visible);
                        if visible && !locked {
                            window.set_focus();
                        }
                    } else if e.id == lock_id {
                        locked = !locked;
                        window.set_visible(true);
                        let alpha = if locked {
                            options.locked_alpha
                        } else {
                            UNLOCKED_ALPHA
                        };
                        set_locked(&window, &page_title, locked, alpha);
                        let _ = webview.evaluate_script(&page_state_script(locked));
                        save_geometry(&window);
                    } else if e.id == read_id {
                        // Works locked, when the buttons can't be clicked.
                        let _ = webview.evaluate_script(TOGGLE_READ_SCRIPT);
                    }
                }
                Event::UserEvent(UserEvent::PageLoaded) => {
                    let _ = webview.evaluate_script(&page_state_script(locked));
                }
                Event::UserEvent(UserEvent::Title(title)) => {
                    page_title = title;
                    window.set_title(&window_title(&page_title, locked));
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    save_geometry(&window);
                    *control_flow = ControlFlow::Exit;
                }
                Event::WindowEvent { .. } if layer_missing(&window) => {
                    apply_layer(
                        &window,
                        if locked {
                            options.locked_alpha
                        } else {
                            UNLOCKED_ALPHA
                        },
                    );
                }
                _ => {}
            }
        });
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::app::*;

    #[test]
    fn adds_overlay_param() {
        assert_eq!(
            with_overlay_param("http://localhost:47800").unwrap(),
            "http://localhost:47800?overlay=1"
        );
        assert_eq!(
            with_overlay_param("http://h:1/?a=b#/s/x").unwrap(),
            "http://h:1/?a=b&overlay=1#/s/x"
        );
        assert_eq!(
            with_overlay_param("http://h/?overlay=0").unwrap(),
            "http://h/?overlay=0"
        );
        assert!(with_overlay_param("file:///c:/x").is_err());
    }

    #[test]
    fn origin_of_url() {
        assert_eq!(
            origin("http://localhost:47800/?overlay=1"),
            "http://localhost:47800"
        );
        assert_eq!(
            origin("https://desk.example.ts.net/#/s/1"),
            "https://desk.example.ts.net"
        );
        assert_eq!(origin("http://h:1"), "http://h:1");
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
