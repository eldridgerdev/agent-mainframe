# AMF Remote

Agents stop to ask questions. AMF Remote lets you answer them from your phone
while they keep running on your computer. It's a Progressive Web App that the
`amf` binary serves itself: scan a QR code, add it to your home screen, and
you get a notification when an agent needs you.

![AMF Remote on a phone: the attention dashboard, a live agent session waiting on a permission question, a feature's diff, and its TODO list](../../docs/screenshots/remote-app/showcase.png)

Setup (Tailscale HTTPS, pairing, notifications, security) is in the
[AMF Remote guide](../../docs/remote-control.md). In short: `Ctrl+Space C`
starts the server and `Ctrl+Space Q` shows the pairing QR code.

## What it does

- **Triage at a glance.** Features waiting on you are pinned to the top, with
  the agent's question. Tap one to open that agent's session.
- **Answer in the real terminal.** A readable Simple view with quick keys
  (Esc, Tab, arrows, Ctrl, 1/2/3, y/n; shown on touch devices only) and a reply box, or a Full xterm.js
  terminal. The phone and the desk share the same tmux session. Brief
  shows a few lines on where the agent stands instead (`summarize_session`,
  the `session.brief` prompt), refreshed once the screen settles after a
  change: at most once per 20 seconds on its own, and free when the
  terminal hasn't changed. It's the default in overlay mode.
- **Follow along.** The brief is rendered as word `<span>`s (`renderBriefText`).
  `speakableText` only turns symbols into spaces or punctuation, so the
  spoken words line up one for one with the shown ones; `speak(text,
  {brief: true})` checks that and highlights `children[i]`. The browser's
  `boundary` events give the word; the speech service makes one clip per
  sentence and the word within it is estimated from playback position
  (`wordTimeline`: syllables plus pauses). **Read** replays, **Stop** ends; `window.amfToggleRead()` does either, for
  the overlay app's read hotkey.
- **Session menu.** In overlay mode the session toolbar folds Prompts,
  History, Wrap and text size into one `⋯` menu (its entries click the real,
  hidden buttons), with a **Read aloud ›** submenu (`#om-main` / `#om-speech`
  panes) for the speech settings. Text size sets `--brief-font`
  (`amf-remote-brief-font`) and the terminal font together; the brief, reply
  box and menu all follow it, and only a size the person picked is applied.
  On the phone the menu is there too but `renderOverlayMenu` hides the
  entries the toolbar already has (Prompts, History, Wrap, Refresh, layout):
  its Text size sets only `--brief-font` (default 17px there, 15px in the
  overlay), and entries are 44px tall with 16px+ text so iOS doesn't zoom.
  The voice `<select>` is rebuilt only when its choices change, so a redraw
  doesn't close an open dropdown.
- **Read aloud.** The overlay menu can speak each new brief with the
  browser's `speechSynthesis` (off / when the feature needs attention /
  always), keyed on `needs_attention` from the status feed and never the
  same text twice. Phones play sound only from a tap, so `unlockAudio` speaks
  an empty utterance and plays a silent clip on the first `click`/`touchend`/
  `keydown` while read-aloud is on (not before, or iOS pauses the person's
  music); every clip then reuses that one `<audio>` element. Settings: `amf-remote-speak`, `-speak-rate`,
  `-speak-voice`.
- **Natural voice.** Opt-in per device (`amf-remote-natural`; a service from
  `remote_tts_url` counts as chosen), so nothing installs or starts until the
  menu's **Natural voice** is switched on. That sends `setup_tts` first if
  needed (after a `confirm()` about the ~350 MB download); AMF installs Kokoro on a worker
  thread and the page watches `GET /tts` (`{available, voices, state, detail,
  progress}`). `tts_wanted` says read-aloud is on or off: AMF runs the
  service while it's wanted (10 minute idle limit, refreshed by each
  `POST /tts`). Audio is `POST /tts` (`{text, voice, speed}` → `audio/wav`),
  played a sentence at a time, one ahead; the page falls back to
  `speechSynthesis` when no service answers. `tts_service.rs` owns the
  install and the child process. Voice: `amf-remote-tts-voice`.
- **Paste screenshots.** Ctrl+V with an image on the clipboard, in an open
  agent session, adds it to the session's input (`POST
  /sessions/{id}/image`, a raw body up to 16 MiB, then `paste_image`).
  AMF puts it on its computer's clipboard and presses Ctrl+V in the pane, as
  the desk's compose box does, and sends nothing. Text on the clipboard
  wins, so pasting copied text is unchanged.
- **Review and steer.** Read a feature's diff against its base branch, manage
  worktree/project/global TODOs, start an agent on a TODO, and insert prompts
  from your library.
- **Overlay mode.** `?overlay=1` switches that window to a dense,
  always-dark layout for [AMF Overlay](../../overlay/README.md), the
  always-on-top Windows window. The flag is kept in sessionStorage, so it
  belongs to that window alone.
- **Run the fleet.** Create, start, stop and delete features, and add or
  remove sessions.

| Pairing | Feature | Light mode |
| --- | --- | --- |
| <img src="../../docs/screenshots/remote-app/01-pairing.png" width="240" alt="AMF Remote pairing screen with numbered steps and a six-digit code"> | <img src="../../docs/screenshots/remote-app/03-feature.png" width="240" alt="A feature in AMF Remote: branch, summary, attention reason, sessions and actions"> | <img src="../../docs/screenshots/remote-app/07-home-light.png" width="240" alt="The AMF Remote dashboard in light mode"> |

## Under the hood

| | |
| --- | --- |
| **Installable** | Web app manifest with `any` and full-bleed `maskable` icons, standalone display, and light/dark `theme-color`. |
| **Starts offline** | A network-first service worker gives AMF 4 s, then opens the cached shell, which says "Can't reach AMF" instead of hanging on the splash screen. It never caches API responses or a tunnel's error page. |
| **Push** | Web Push signed with AMF's own VAPID key and end-to-end encrypted to the device. No Firebase project or relay. |
| **Always in sync** | HTML, CSS and JS are compiled into the `amf` binary, so the phone always runs the client that matches the server. |
| **Secure by default** | Pairing uses a one-time QR code that expires after five minutes. Each device gets its own token, stored only as a hash and revocable from the desk. Terminal WebSockets authenticate in their first message, so tokens never appear in URLs. HTTPS comes from Tailscale. |
| **No build step** | Plain HTML, CSS and JavaScript. xterm.js loads only when you first open the Full terminal, pinned with Subresource Integrity. |

## Files

| File | Role |
| --- | --- |
| `index.html` | The app shell: every view, hidden until routed to. |
| `app.js` | Hash routing, `/status` polling, actions, the terminal socket, ANSI rendering, push. |
| `app.css` | Styles. The palette matches agentmainframe.dev, in light and dark. |
| `sw.js` | Service worker: network-first shell cache and push notifications. Bump `CACHE` when the shell's file list changes. |
| `manifest.webmanifest`, `icon-*.png` | Install metadata and icons. |

The server side is `src/remote_server.rs` (HTTP routes and the embedded
asset table), `src/remote_terminal.rs` (terminal frames over WebSocket) and
`src/remote_push.rs` (Web Push). A new file here also needs a `WEB_ASSETS`
entry in `remote_server.rs`, and an entry in `SHELL` in `sw.js` if it should
work offline.

## Screenshots

The images above come from the real files in this folder, loaded in headless
Chromium at phone size, with every request answered from sample data. No AMF
process, tmux session or agent is needed:

```sh
node scripts/dev/screenshot/capture-remote-showcase.cjs <output-dir>
```

Copy the PNGs to `docs/screenshots/remote-app/`, and `showcase.png`,
`01-pairing.png` and `03-feature.png` to `site/static/images/remote/`. Set `AMF_PWA_BROWSER` to use a Chromium you
already have.
