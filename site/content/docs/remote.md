+++
title = "AMF Remote (Phone)"
description = "Answer, review and start agents from your phone with AMF's installable web app."
weight = 85
+++

AMF Remote lets you run AMF from your phone while the agents keep working on
your computer. It is a web app (a PWA) that AMF serves itself. There is
nothing to install from an app store, and the phone always runs the version
that matches the AMF it talks to.

<figure>
  <img src="/images/remote/showcase.png" alt="AMF Remote on a phone: the attention dashboard, a live agent session waiting on a permission question, a feature's diff, and its TODO list">
  <figcaption>The dashboard, a live session, a feature's changes, and its TODOs.</figcaption>
</figure>

From the phone you can:

- see every feature, with the ones waiting on you pinned to the top
- get a push notification when an agent needs you, and tap it to go straight
  to that agent
- read and type into any session: a readable **Simple** view with quick keys
  and a reply box, a **Full** terminal, or a **Brief**, a few lines on where
  the agent stands and what it is asking
- start, stop, create and delete features, and add or remove sessions
- review a feature's changes against its base branch
- manage TODOs, start an agent on one, and insert prompts from your library

The phone and the desk share every session. Typing on one shows on the
other.

## Setup

1. **Start the server.** Press `Ctrl+Space C`, on the dashboard or inside any
   session. It listens on `127.0.0.1:47800`, which only this computer can
   reach.
2. **Give it an HTTPS address.** Installing the app and receiving
   notifications need HTTPS. Install [Tailscale](https://tailscale.com/download)
   on the computer and the phone, turn on MagicDNS and HTTPS Certificates in
   the admin console, then press `t` in the pairing dialog (or run
   `tailscale serve --bg 47800`). Never use `tailscale funnel`, which puts AMF
   on the public internet.
3. **Pair.** Press `Ctrl+Space Q` and scan the QR code with the phone's
   camera. The code is filled in, so tap **Pair**. Codes last five minutes
   and work once.
4. **Install.** In Chrome, use **⋮ → Add to Home screen**, open the app, and
   tap **Turn on notifications**.

<figure>
  <img src="/images/remote/01-pairing.png" alt="The AMF Remote pairing screen with numbered steps and a six-digit code" style="max-width: 320px">
  <figcaption>Pairing. Scanning the QR code fills in the code.</figcaption>
</figure>

Stuck? Press `s` in the pairing dialog for a checklist that is ticked off from
what AMF sees on this computer, or run `amf doctor`. Other tunnels
(cloudflared, ngrok) work too: point them at `127.0.0.1:47800` and set
`remote_public_url` in `config.json`.

## Security

- Each device gets its own secret token at pairing, and AMF stores only a
  hash of it. Press `v` in the pairing dialog to list devices; `d`, `d`
  revokes one immediately.
- Notifications are end-to-end encrypted to the phone and signed with AMF's
  own VAPID key. No Firebase project or AMF relay is involved.
- Anything that would stop to ask a question at the desk (a hook prompt, a
  delete with unfinished TODOs) is refused on the phone, with the reason.

<figure>
  <img src="/images/remote/03-feature.png" alt="A feature in AMF Remote showing its branch, summary, attention reason, sessions and actions" style="max-width: 320px">
  <figcaption>A feature: its sessions, actions, and why it needs you.</figcaption>
</figure>

## Other computers

**Other computers** at the bottom of the phone app's home screen lists the
machines on your tailnet that the serving computer can see, shows which
answer, and opens the one you tap. You can also type an address. Each computer
is paired once, with its own code.

## Desktop overlay (Windows)

> **Experimental.** The overlay, its read-aloud voices and the natural voice are new and still changing; expect rough edges, and settings or hotkeys may change between releases.

**AMF Overlay** puts AMF Remote in a small always-on-top Windows window, so you
can watch agents and answer them beside a fullscreen game or another app
instead of alt-tabbing out. It is an ordinary window that shows the page AMF
already serves. It never reads, hooks or sends input to another program, so
it stays within games' terms of service.

It lists only the agents that need you and the ones running, in a compact,
always-dark layout. A feature with several live sessions shows a chip for
each. The taskbar entry shows how many agents need you, for example
`(2) AMF Remote`, and the window's edge pulses amber once when an agent newly
needs you.

A session opens in **Brief**: a few readable lines on what the agent is doing
or asking, instead of a terminal too small to read. You can still type
replies. Brief refreshes a few seconds after the agent's screen stops
changing, at most every 20 seconds, and **Refresh** asks now. Each brief is a
short headless run on your computer with the session's own harness (Claude's
fast model for Claude). An unchanged screen reuses the last one. **Simple**
and **Full** are one tap away.

| Hotkey | Does |
|---|---|
| `Ctrl+Shift+O` | Show or hide the overlay |
| `Ctrl+Shift+K` | Lock or unlock it |
| `Ctrl+Shift+H` | Choose which computer to show |
| `Ctrl+Shift+Y` | Flip to the next connected computer |
| `Ctrl+Shift+R` | Stop reading the summary aloud, or read it again |

Locked, the overlay is a heads-up display: the background disappears, the
cards float over the game at 80% opacity, the controls are hidden, and clicks
pass through to the game. Unlock to click, type or move it. Use your game's
windowed fullscreen (borderless) mode, because exclusive fullscreen covers
every other window.

To set it up:

1. Build it from Linux or WSL with `overlay/build-windows.sh`. This writes
   `amf-overlay.exe` and `WebView2Loader.dll`, which must stay together.
2. Start AMF and its Remote server (`Ctrl+Space C`). Under WSL2, `localhost`
   on Windows reaches it, so no tunnel is needed.
3. Run `amf-overlay.exe`. The first time, press `Ctrl+Space Q` in AMF and
   type the six-digit code into the overlay. It stays paired.
4. Place and size the window, then lock it.

The `⋯` menu next to the Brief, Simple and Full switch holds Prompts, History,
Refresh and Wrap, and a **Text size** control that resizes the whole overlay,
the menu included, and remembers your choice.

**Read aloud ›** (experimental) in the menu opens a submenu that speaks each new brief with
the Windows voices, which are free and stay on your computer. Use its
dropdowns to choose when to read (off, only when the agent needs you, or
every new summary) and the voice, and set the speed. **Read on open** (off by
default) also reads the summary already there when you open a session. The word being spoken is
highlighted as it's read, **▶ Read** under the summary reads it again, and
**■ Stop** ends it. For a more natural voice,
switch **Natural voice** on in the same submenu. It's off until you do, and
AMF asks before it installs the free
[Kokoro](https://github.com/thewh1teagle/kokoro-onnx) model (about 350 MB,
once) and runs it on your computer only while read-aloud and the natural
voice are on. It needs
Python 3 with venv; the
[full guide](https://github.com/eldridgerdev/agent-mainframe/blob/main/docs/remote-control.md#better-voices-for-read-aloud)
has the details.

The phone app has the same `⋯` menu in a session, beside its own Prompts,
History and text-size buttons: **Text size** for the brief, and **Read
aloud ›** with the same settings, using the phone's voices or the natural
voice. Phones only play sound a tap started, so the first tap after read-aloud
is switched on readies it; after that new summaries are read without one
while the app is open.

The window's menu bar has these actions and the hotkeys' ones. The overlay
stays connected to up to four computers: switch from the **Computers** menu,
which also shows where agents need you.
**Switch computer** opens a screen for pointing the overlay at AMF on another
computer. It lists the computers on your tailnet and whether AMF answers on
each, or takes any other HTTPS address; pair it once and it's remembered. **Disconnect** unpairs from the one on screen, and **Full view**
swaps the compact layout for the whole AMF Remote page.

To show an agent a screenshot, take one (`Win+Shift+S`), unlock the overlay,
and press `Ctrl+V` in the session. The image is added to the agent's input,
and you type your message and send it. AMF puts the image on its own
computer's clipboard to do this, so it replaces what was there.

Clicking the overlay takes keyboard focus from the game, so click back into
the game or lock the overlay before you play. The hotkeys and opacity can be
changed with `--show-key`, `--lock-key`, `--read-key` and `--opacity`; see the
[overlay README](https://github.com/eldridgerdev/agent-mainframe/blob/main/overlay/README.md)
for the build details and every option.

The [full AMF Remote guide](https://github.com/eldridgerdev/agent-mainframe/blob/main/docs/remote-control.md)
covers access-control policies, non-standard Tailscale setups and every
setting.
