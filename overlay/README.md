# AMF Overlay

AMF Remote in a small always-on-top Windows window, so you can see which
agent needs you, and answer it, without leaving a fullscreen game or app.

> **Experimental.** The overlay, its read-aloud voices and the natural voice are new and still changing; expect rough edges, and settings or hotkeys may change between releases.

It's an ordinary window that shows the page AMF already serves for
[AMF Remote](../docs/remote-control.md), in its compact overlay layout. It
never reads, hooks or sends input to another program, which is what keeps
it within games' terms of service. In-game overlays like Discord's work
differently: they draw inside the game.

## Build

From Linux or WSL:

```sh
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64        # the Windows linker
overlay/build-windows.sh          # or: overlay/build-windows.sh /mnt/c/Tools/amf-overlay
```

This writes `amf-overlay.exe` and `WebView2Loader.dll` to `overlay/dist/`.
Keep the two files together. The DLL is Microsoft's redistributable
WebView2 loader. The page itself renders in the WebView2 runtime that ships
with Windows 11 and current Edge.

This crate is outside AMF's Cargo workspace and has its own lockfile, so
it doesn't affect `amf` builds.

## Run

1. Start AMF and its Remote server (`Ctrl+Space C`). Under WSL2,
   `localhost` on Windows reaches it, so no tunnel is needed.
2. Run `amf-overlay.exe`. The first time, press `Ctrl+Space Q` in AMF and
   type the six-digit code into the overlay to pair it. It stays paired.
3. Move and size the window where you want it, then lock it.
4. In the game, use windowed fullscreen (borderless). Exclusive fullscreen
   covers every other window.

### Another computer

**Computers → Add or choose** (also **Switch computer** on the page), or
`Ctrl+Shift+H`, opens the **Computers** screen: this computer, the computers on your
tailnet (with whether AMF answers on each), the last few you used, or a new
address. The tailnet list needs Tailscale installed and signed in on Windows;
phones are left out. The other computer needs AMF with its Remote server on
and an address this PC can reach, normally its
[Tailscale](../docs/remote-control.md) one (`name.tailnet.ts.net`; Windows
itself must be on the tailnet, not only WSL). Pair it once with
`Ctrl+Space Q` there; each computer keeps its own pairing. The choice is
remembered for the next launch unless you pass `--url`.

### Several at once

The overlay stays connected to up to four computers. Pick one from the
**Computers** menu, or press `Ctrl+Shift+Y` (`--next-key`) to flip to the next,
which works while locked. Switching is instant and each stays where you left
it. The menu shows how many agents need you on each, and its title counts the
ones you aren't looking at (`Computers (2)`). Only the computer on screen reads
aloud or asks for new summaries. They're reconnected at the next launch.
**Close this connection** drops one without unpairing; connecting a fifth drops
the one you looked at longest ago.

**Unpair this computer** (Menu) removes the pairing for the one on screen. **Full view** shows the
whole AMF Remote page in the overlay window, and **Compact view** goes back.
If the other computer's AMF is too old for these buttons, `Ctrl+Shift+H` still
works.

The window's menu bar (while unlocked) has **Menu** (**Full / compact view**,
**Lock**, read-aloud stop/replay, **Reload**, **Hide**, **Unpair**, **Quit**)
and **Computers** (the connected ones, **Add or choose**, **Next computer**,
**Close this connection**), so you don't need to remember a hotkey.

| Hotkey | Does |
| --- | --- |
| `Ctrl+Shift+O` | Show or hide the overlay |
| `Ctrl+Shift+R` | Stop reading the summary aloud, or read it again. Works locked, when the buttons can't be clicked |
| `Ctrl+Shift+H` | Choose which computer to show (see below). Unlocks the overlay |
| `Ctrl+Shift+Y` | Flip to the next connected computer. Works locked |
| `Ctrl+Shift+K` | Lock or unlock. Locked, it's a heads-up display: the background disappears, the cards float over the game at 80% opacity, the controls are hidden, and clicks pass through to the game. Unlock to click, type or move it. |

Unlocked, the overlay is a solid panel with a title bar. The see-through
look is for locked mode: Windows can only make a click-through window
transparent with a color key and one overall opacity, and it ignores the
color key while the title bar is showing.

The `⋯` menu beside the Brief/Simple/Full switch holds Prompts, History,
Refresh and Wrap, and its **Text size** `A−`/`A+` resizes the whole overlay
(the brief, the reply box, the menu itself and the Simple terminal). The size
is remembered. Esc closes the menu, or goes back from a submenu.

**Read aloud ›** opens a submenu that speaks each new brief with the Windows
voices (free, nothing leaves your computer). Pick from its dropdowns: *Read*
(off, only when the agent needs you, or every new summary) and *Voice*; it
also has a speed and a test line. It doesn't read the brief that is on screen
as you open a session unless you switch **Read on open** on in the same
submenu (off by default). Refresh reads its result. While a brief is read,
the word being spoken is highlighted (exact with the Windows voices; with the
natural voice the sentence is exact and the word within it is estimated), and
**▶ Read** under the brief reads it again while **■ Stop** ends it. The Read
button shows whenever read-aloud isn't off. Locked, the overlay is
click-through, so use `Ctrl+Shift+R` instead: it stops the reading, or reads
the brief again if nothing is being read. Unlock to change the
settings; it keeps speaking while locked. The Windows voices are basic:
switch **Natural voice** on in that submenu (it's off until you do) and AMF
installs and runs the free Kokoro model for you (see
[Better voices](../docs/remote-control.md#better-voices-for-read-aloud)).

Paste a screenshot with `Ctrl+V` in a session (unlock the overlay first:
locked, it can't take keyboard focus). The image is added to the agent's
input, and you type your message and send it. AMF puts the image on its
own computer's clipboard to do this, so it replaces what was there. Text on
the clipboard still pastes as text.

Each row lists the feature's live sessions (`Claude 1`, `Claude 2`, …).
Click one to open it; clicking the row opens the one you used last.

A session opens in **Brief**: a few readable lines on what the agent is
doing or asking, instead of a terminal too small to read. You can still
type replies. The Esc/Tab/arrow quick keys are phone-only: with a mouse and keyboard they are hidden (use Full for raw keys). It refreshes a few seconds after the
agent's screen stops changing (at most every 20 seconds), and **Refresh**
asks now. Each brief is a short headless run on your desktop with the
session's harness (Claude's fast model for Claude); an unchanged screen
reuses the last one. **Simple** and **Full** show the terminal. Locked, the
brief stays on screen as part of the HUD.

The taskbar entry shows how many agents need you, for example
`(2) AMF Remote`. When an agent newly needs you, the overlay's edge pulses
amber once.

Only one overlay runs at a time: launching it again brings the running one
forward, even if it was hidden.

Clicking the overlay takes keyboard focus away from the game. Click back
into the game, or lock the overlay, before you play.

### Options

```text
--url <url>         AMF Remote address (default http://localhost:47800/).
                    ?overlay=1 is added if missing.
--show-key <keys>   Show/hide hotkey (default ctrl+shift+KeyO)
--lock-key <keys>   Lock hotkey (default ctrl+shift+KeyK)
--read-key <keys>   Stop or replay reading aloud (default ctrl+shift+KeyR)
--home-key <keys>   Choose a computer (default ctrl+shift+KeyH)
--next-key <keys>   Next connected computer (default ctrl+shift+KeyY)
--opacity <0.2-1>   Opacity while locked (default 0.8)
```

If another app already holds one of the keys, the overlay says so and runs
without it.

Keys use W3C key code names: `alt+shift+F9`, `ctrl+Backquote`. Pick
combinations your game doesn't use. While the overlay runs, Windows sends
those keys to the overlay, not the game. To pass options, make a shortcut
to the exe and add them to its **Target**.

The pairing token, WebView2 profile and window position are kept in
`%LOCALAPPDATA%\AMF Overlay`. Delete that folder to reset it.
