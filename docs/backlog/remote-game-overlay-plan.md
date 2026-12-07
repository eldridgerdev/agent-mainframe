# AMF Overlay — watch agents from beside a fullscreen game

- **Status:** In progress
- **Owner:** eldridgerdev
- **Relates to:** AMF Remote PWA (`src/remote_web/`, `src/remote_server.rs`,
  [guide](../remote-control.md)); the app in [`overlay/`](../../overlay/README.md);
  [AMF GUI platform investigation](amf-gui-platform-investigation.md)

## Why / problem

You want to keep an eye on agents, and answer them, while a fullscreen app
has the screen: a game (World of Warcraft was the prompt), a video call, a
design tool. Alt-tabbing out of a game to check a terminal is slow and
easy to forget, and the phone app takes your hands off the keyboard.

## Options considered

- **In-game addon (WoW).** Not possible. The addon Lua sandbox has no
  sockets, no process launching and no live file I/O. SavedVariables are
  written only on `/reload` or logout.
- **Injected overlay, like Discord's or Steam's.** These hook the game's
  renderer and draw inside its frames. Blizzard tolerates the big vendors;
  a homemade injector is what anti-cheat flags, and reading memory,
  injecting or sending keystrokes to the client breaks the EULA. Rejected.
- **`amf-gui` under WSLg.** On Windows the GUI is a Linux app shown through
  WSLg, which doesn't reliably pass always-on-top, transparency or
  click-through to the Windows window manager. Rejected.
- **The PWA pinned with a window tool** (PowerToys Always On Top, an
  AutoHotkey script). Works, but needs a third-party install and has no
  click-through. Dropped in favour of the native app.
- **A native always-on-top window showing AMF Remote.** Chosen. It never
  touches the game, so it raises no Terms of Service question.

## Design

### AMF Remote overlay layout (`src/remote_web/`)

- `?overlay=1` turns on overlay mode for that window, and `?overlay=0`
  turns it off. The flag lives in sessionStorage (`amf-remote-overlay`), so
  it survives in-page navigation and reloads but never leaks into an
  ordinary browser tab or the phone app. The parameter is removed from the
  URL once read.
- Overlay home (`#/` in overlay mode) lists only attention rows (with the
  agent's question) and running features. A feature with several live
  sessions shows a chip for each. A row opens the session last opened from
  the overlay for that feature (else its primary one), and Back returns to
  the list. The status feed has no per-session attention, so the overlay
  can't say which session asked.
- Always dark, with tight spacing: a 360px-wide window shows several rows,
  and the session toolbar fits on one row.
- The page title is `(N) AMF Remote` in every mode. In overlay mode the
  window's edge pulses amber once when a feature newly needs you, except
  under reduced motion.
- Pairing in overlay mode defaults the device name to "AMF Overlay".
- A session opens in **Brief** in overlay mode: a few lines from
  `summarize_session` (prompt `session.brief`, the session's harness,
  Claude's `haiku`), instead of a terminal too small to read. The page asks
  when the terminal has changed and then held still for 3 s (the end of a
  turn), at most every 20 s, and on Refresh. AMF caches the last brief per
  session by a hash of the terminal text and prompt template, so an
  unchanged screen costs nothing, and runs one brief per session at a time. The run happens on a
  worker thread; the main loop only captures the pane and resolves the
  prompt.

### Native app (`overlay/`)

- Rust, using `tao` (window) and `wry` (WebView2): the libraries under
  Tauri, without Tauri's config, IPC or frontend build. Standalone crate
  with its own workspace and lockfile, so `amf`'s `--locked` builds are
  untouched.
- Always on top, starting at 380×640. Position and size are saved to
  `%LOCALAPPDATA%\AMF Overlay\window.txt` and restored only if still on a
  monitor.
- Hotkeys (`global-hotkey`, configurable): `Ctrl+Shift+O` show/hide;
  `Ctrl+Shift+K` lock/unlock. Locked means no title bar, click-through
  (`set_ignore_cursor_events`) and the page hides its controls.
- Transparency: click-through needs a layered window, and Windows composes
  a layered window with only a color key and one overall alpha
  (`SetLayeredWindowAttributes`, `LWA_COLORKEY | LWA_ALPHA`), not per pixel.
  The app marks the page `overlay-glass`, the page paints its background in
  the key color `#010203` with solid cards, and those background pixels
  vanish. The cards are drawn at 80% opacity when locked. Windows ignores
  the color key while the title bar shows, so unlocked is a solid panel at
  95%. That matches Discord's model: solid while you interact, a HUD
  otherwise. tao rewrites the extended style when it changes window
  flags, so the layer is reapplied after window events.
- Each webview stays on one AMF: navigation to another origin and pop-ups are
  refused, and devtools are off. The WebView2 profile, and so the pairing
  token, is kept in `%LOCALAPPDATA%\AMF Overlay\WebView2`, not next to the
  exe, which may sit on a WSL share.
- The window title follows the page title, so the taskbar shows the
  attention count; locked windows add "· locked".
- Built from WSL or Linux with the `x86_64-pc-windows-gnu` target and
  MinGW (`overlay/build-windows.sh`). The GNU toolchain can't link
  WebView2's loader statically, so the script copies Microsoft's
  redistributable `WebView2Loader.dll` (from `webview2-com-sys`) next to
  the exe.

### Several computers

- The app owns the choice of computer, because a page belongs to one AMF. Its
  built-in **Computers** screen is the only page that may say where to connect;
  a computer's page can only ask for that screen. It works even when the other
  AMF is unreachable or too old.
- One child webview per computer, up to four. The one in view fills the window
  and the others sit just off its left edge rather than being hidden, so their
  pages keep polling and their titles keep the attention count. Off-screen
  pages are told (`window.amfBackground`) not to speak or request briefs; one
  too old to understand is sent back to its list.
- Each origin keeps its own pairing in the shared WebView2 profile. Connected
  and recent computers are saved beside it.
- The tailnet list comes from `tailscale status --json`: Windows' own for the
  overlay, and the serving AMF's (`GET /computers`) for the phone. A tagged
  AMF computer under the recommended access policy can't see other tagged
  ones, so the phone also takes a typed address.
- A combined list across computers was rejected for now: it needs AMF to
  accept requests from other computers' pages.

## Progress

- [x] Overlay layout in AMF Remote (`?overlay=1`, per-window flag)
- [x] Overlay home: attention plus running rows; Back returns to it
- [x] Compact, always-dark styling; attention count in the title; edge pulse
- [x] Native app: always-on-top window, saved geometry, origin lock
- [x] Show/hide and lock (click-through + opacity) hotkeys
- [x] HUD look when locked: color-keyed background, translucent cards
- [x] A chip per live session on overlay rows; rows remember your last pick
- [x] Brief view: a headless `session.brief` instead of the terminal,
      refreshed when the screen settles; the overlay's default
- [x] `⋯` menu holding Prompts, History, Refresh, Wrap and text size
- [x] Read aloud (experimental): system voices, spoken-word highlight,
      Read and Stop, `Ctrl+Shift+R`
- [x] Natural voice (experimental, opt-in): AMF installs and runs Kokoro
- [x] Paste a screenshot into a session with `Ctrl+V`
- [x] **Read on open** (off by default)
- [x] Menu bar for every action, so no hotkey has to be remembered
- [x] Computers screen: this computer, tailnet machines, recent, typed address
- [x] **Other computers** list in the phone app
- [x] Stay connected to up to four computers, with attention counts
- [ ] Try switching and background counts against a real second computer
- [x] Cross-build script; smoke-tested on Windows 11 (window opens on top,
      lock and unlock change the window styles as intended, clean exit)
- [ ] Use it over a real game session and tune sizes and defaults
- [ ] Windows build in CI and an `amf-overlay` zip on GitHub releases
- [ ] Tray icon (quit and show while hidden), app icon in the exe

## Open questions

- Release as a GitHub release asset, or build-it-yourself only, until
  there's a Windows signing story? An unsigned exe gets SmartScreen's
  warning on first run.
- Should the overlay start AMF's Remote server, or explain how when it
  can't reach it? Today WebView2 shows its own error page until the
  server is up, then **Menu → Reload** or another computer.
- Does Web Push work for the overlay's WebView2 profile? If it does,
  Windows toasts would cover attention while the overlay is hidden.
