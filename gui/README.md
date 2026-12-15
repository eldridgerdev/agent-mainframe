# AMF GUI development preview

This is the Tauri desktop interface for AMF. The `amf` terminal interface
remains available and uses the same project database and tmux sessions.
See [choosing an interface and upgrading](../docs/interfaces.md) for shared
state, concurrent use, staged coverage and independent updates.

For AI-driven native GUI interaction with compact JSON observations and an
isolated database, see the [GUI driver guide](../docs/development/gui-ai-driver.md).

## Adjust text and interface size

Open **Appearance** in the sidebar. **Interface size** scales the whole desktop
interface from 80% to 200%; try 125% or 150% for a laptop display. **Terminal text
size** independently adjusts agent and terminal text from 11px to 28px. Changes
apply immediately, including to attached terminals, and are remembered on this
device across launches. **Reset sizes** restores 100% and 13px. Interface zoom
uses the desktop webview; it is not applied in the Vite browser preview.

## Install a release build

Each AMF release on GitHub includes GUI builds for x86_64 and aarch64 Linux,
and for Apple Silicon Macs, next to the `amf` downloads. They carry the same version number as `amf`.
Pick the file for your machine's architecture: `x86_64-unknown-linux-gnu`
for Intel and AMD, `aarch64-unknown-linux-gnu` for ARM64.

- **Debian/Ubuntu:** download the `.deb`, for example
  `amf-gui-x86_64-unknown-linux-gnu.deb`, and install it with
  `sudo apt install ./amf-gui-x86_64-unknown-linux-gnu.deb`, which also
  installs `tmux`. Launch it from your applications menu or run `amf-gui`.
- **Other distributions:** download the `.AppImage` for your architecture, run
  `chmod +x` on it, and run it. Install `tmux` yourself.

Either way, the harness CLIs you use (`claude`, `codex`, `opencode`, `pi`) must
be on `PATH`. For a Mac, follow [macOS](#macos) below; on Windows, follow
[Windows (WSL2)](#windows-wsl2).

The [Linux package validation guide](../docs/development/linux-package-validation.md)
reproduces rootless installation, independent upgrades in both orders and live
session continuity for the released v0.48.0/v0.49.0 Debian GUI and musl TUI pair.
It uses private install roots and host runtime dependencies; system installer,
AppImage and other platform checks remain open. The released v0.48.0 GNU TUI
requires GLIBC 2.39 and did not launch on the Ubuntu 22.04 validation host; use
the musl TUI there. These release checks do not establish current-source parity.

AppImage's launcher supplies Python paths inside the image even though AMF
ships no Python installation. Current source removes those bundle-owned Python
redirects only from tmux child commands, preserving host search paths and the
GUI's GTK/WebKit environment. Existing servers are not rewritten. The isolated
[`gui-appimage-python.txt`](../scripts/dev/screenshot/scenarios/gui-appimage-python.txt)
starts the source-built GUI with the released launcher's Python redirects before
creating two Python panes, and checks standard-library and host-module imports.
Its native screenshots prove that environment boundary, rather than a rebuilt
release artifact or FUSE installation.

## macOS

Releases include `amf-gui-aarch64-apple-darwin.dmg` for Apple Silicon Macs
(M1 and later). There is no Intel Mac build; build from source on an Intel Mac.

The maintainer doesn't currently have a Mac available to set up and test Apple
Developer ID signing and notarization. CI builds the macOS releases with an
ad-hoc signature, so downloaded builds can show a **"developer cannot be
verified"** warning. Developer ID signing and notarization remain pending.

1. **Install `tmux`,** for example with `brew install tmux`, and install the
   agent CLIs you use.
2. **Open the `.dmg` and drag AMF GUI into Applications.**
3. **Approve it the first time.** The app is not signed with an Apple
   Developer ID yet, so macOS blocks the first launch with a warning that it
   can't verify the app. Close the warning, open **System Settings → Privacy &
   Security**, scroll down and click **Open Anyway** next to AMF GUI, then
   confirm. macOS remembers this, so later launches open normally.

   On a company-managed Mac, **Open Anyway** may be unavailable. See
   [Apple's explanation of these warnings](https://support.apple.com/en-us/102445)
   and the local build option below.

Apps opened from Finder, the Dock or Spotlight don't inherit your shell's
`PATH`, so at startup the GUI asks your login shell (`$SHELL`, usually zsh)
for its `PATH`. As long as `tmux` and your agent CLIs work in a new terminal
window, the GUI will find them. If your shell's startup files take longer than
three seconds, the GUI gives up and keeps the system `PATH`; launch it from a
terminal with `open -a "AMF GUI"` instead.

### Build locally without a Developer ID

You can build and run AMF on your own Mac without a Developer ID certificate or
a paid Apple Developer account. A local build normally avoids the downloaded-app
quarantine involved in that warning. Standard Git clients don't normally
quarantine their checkouts; see
[Apple's developer guidance](https://developer.apple.com/forums/thread/773965).
Company security policies can still restrict locally built programs; a source
build does not guarantee approval on a managed Mac.

Install the current stable Rust toolchain, Node.js **22.12 or later**, `tmux`,
and the agent CLIs you use. For the compiler and macOS SDK, Xcode Command Line
Tools are sufficient; the full Xcode app is not required for this desktop build.
See [Tauri's macOS prerequisites](https://v2.tauri.app/start/prerequisites/#macos).
If the command line tools aren't installed, run:

```sh
xcode-select --install
```

Clone AMF with Git onto the Mac. From the repository root, build and launch a
standalone executable:

```sh
cd gui
npm ci
npm run tauri -- build --no-bundle --ci
../target/release/amf-gui
```

The executable is `target/release/amf-gui` at the repository root. Run it again
from a terminal whenever you want to open the GUI; `tmux` and your agent CLIs
must remain on `PATH`.

For development with automatic rebuilding, run this from `gui/` after
`npm ci` instead:

```sh
npm run tauri dev
```

## Windows (WSL2)

There is no native Windows build. AMF runs every agent session in tmux, and
tmux doesn't run on Windows, so the GUI runs as a Linux app inside WSL2 and
opens as a normal window through WSLg.

You need Windows 11, or Windows 10 version 21H2 or later with the Microsoft
Store version of WSL.

1. **Install WSL2 with Ubuntu.** In PowerShell as administrator, run:

   ```powershell
   wsl --install -d Ubuntu
   ```

   Restart when asked, then open **Ubuntu** from the Start menu and create your
   Linux user. If WSL was already installed, run `wsl --update` instead to get
   a version with WSLg.

2. **Download the GUI inside Ubuntu.** Use the Ubuntu terminal, not Windows,
   so the `.deb` ends up in the Linux file system. On an ARM PC, use
   `aarch64-unknown-linux-gnu` in place of `x86_64-unknown-linux-gnu`.

   ```sh
   curl -LO https://github.com/eldridgerdev/agent-mainframe/releases/latest/download/amf-gui-x86_64-unknown-linux-gnu.deb
   ```

3. **Install it.** This also installs `tmux` and the GUI's runtime libraries:

   ```sh
   sudo apt update
   sudo apt install ./amf-gui-x86_64-unknown-linux-gnu.deb
   ```

4. **Install your agent CLIs inside Ubuntu.** Install `claude`, `codex`,
   `opencode` or `pi` in Ubuntu the same way as on Linux. A CLI installed on the
   Windows side isn't visible to the GUI.

5. **Keep your repositories in the Linux file system,** for example under
   `~/code`, rather than under `/mnt/c`. Git and agents are much slower across
   the Windows boundary, and worktrees are created next to the repository.

6. **Start the GUI.** Run `amf-gui` in the Ubuntu terminal. WSLg usually also
   adds an **AMF GUI** entry to the Windows Start menu, marked with your distro's
   name.

The GUI and `amf` share one database inside WSL (`~/.config/amf/amf.db`), so if
you also use `amf` there, both see the same projects and sessions. The GUI's
terminal includes the icon fonts agent status lines use, so you don't need a
Nerd Font installed in WSL.

## Run from source

Install the current stable Rust toolchain, Node.js 22.12 or later, a C compiler,
`tmux`, and the harness CLIs you intend to use. On Linux, install the system
libraries in [Tauri's Linux prerequisites](https://v2.tauri.app/start/prerequisites/).
On macOS, see [Build locally without a Developer ID](#build-locally-without-a-developer-id)
for prerequisites and a standalone build that doesn't need a signing account.
Run the app from a shell with `tmux` and the harness CLIs on `PATH`:

```sh
cd gui
npm ci
npm run tauri dev
```

For a standalone release-mode binary without an installer, run
`npm run tauri -- build --no-bundle --ci`. The executable is
`target/release/amf-gui` at the repository root. This build still needs
`tmux` and the harness CLIs available at runtime.

On Windows, build from source inside WSL2 the same way, after step 1 of
[Windows (WSL2)](#windows-wsl2).

## Current coverage

The [workflow inventory](../docs/backlog/amf-gui-workflow-inventory.md) labels
each available, limited, and planned GUI workflow. The GUI currently supports
project and feature creation, additional Claude, Codex, OpenCode, Pi, terminal,
Neovim, VS Code, TODOs and configured custom sessions, session terminals, TODO
lists and agent starts,
Full and Quick Plan interviews, and Learning with persisted Q&A and an explicit
editing-agent handoff, plus standalone Git diffs, supervised edits, saved prompt browsing,
dormant-feature stops and a first PR Triage slice, with syntax highlighting in
diffs, reviews and the Learning reader. Continue to use `amf` for workflows
marked Planned.

Both interfaces read the existing `~/.config/amf/amf.db`. The GUI checks for
external workspace and TODO changes every two seconds. Each feature page has
one tab per session; leaving a session's tab detaches the GUI's view and leaves
the tmux agent session running, while Stop ends the feature session. Agent
starts that hit AMF's resource warning ask for explicit approval.

Agent tabs also have a right-hand **Claude Sidebar**, **Codex Sidebar**,
**Opencode Sidebar** or **Pi Sidebar**. Sections follow the TUI's order:
Status, Usage, Context, Plan, Issue, PR Triage, Work, Summary, Prompt, Todos
and Active TODO (OpenCode puts Summary last). Empty sections are omitted;
usage windows exist only for supported accounts, and the plan placeholder
matches the TUI. **Open** reads the current plan, **View** expands the last
prompt and **Reuse** appends it to the unsent composer draft. **Complete**
confirms completion of the session's linked AMF TODO. **Triage** and **Review**
open their existing workflows.

The header's hide button leaves a **Sidebar** rail to restore the panel.
This viewer's preference survives restarts, separately from shared TUI state.
Toggling refits the terminal through its usual tmux resize path and preserves
scrollback and drafts. Colours use overridable `--sb-*` CSS tokens.

The projects sidebar has its own hide button and a narrow restore rail. Its
preference is saved independently of the agent sidebar. In narrow windows the
open projects sidebar uses at most 40% of the window; resizing never overrides
your choice to show or hide it. Both toggles leave the active terminal mounted.
Use **Alt+Shift+P** for projects or **Alt+Shift+A** for the agent sidebar while
focus is on workspace controls. These shortcuts are disabled in terminals,
text inputs, editable content and dialogs, leaving their input untouched.
The agent shortcut applies only while an agent tab is displayed. Native offline
proof: `scripts/dev/screenshot/scenarios/gui-sidebar-visibility.txt`.

To find something in a long projects sidebar, press **/** (outside terminals,
text inputs and dialogs) or click the filter box under **Projects**. It keeps
projects whose name or path match, plus features whose name, nickname, branch
or issue match, opening a collapsed project to show them without changing its
saved collapse state. **Enter** opens the first match and **Escape** clears
the filter (with an empty filter, Enter does nothing). The button beside
**New project** collapses or expands every project shown; while filtering,
projects the filter opened close for that filter only. A whole feature or project row is clickable. Tool links such as
Appearance, Prompt library and Debug log sit under a **Tools** heading that
starts folded; whether it is open is a per-viewer preference.

The GUI runs its own shared collectors: token/cost and context reads, account
usage, transcript/storage prompt/model/todos, plan files, persisted summaries,
issue and PR data, notification files and thinking markers. It does not require
a running TUI. TUI attention reasons, tool-call IPC and Codex live reasoning
are omitted, with an explanatory note. TUI-owned summary/AI-review workers and
IPC-only review activity are not reported as current. The per-field source
matrix is in `src/gui_contract/session_sidebar.rs`. Native offline proof:
`scripts/dev/screenshot/scenarios/gui-session-sidebar.txt`.

**Continue in new session** (the TUI's fresh context) in the Context section opens an editable continuation from
that feature's plan, changed files, summary and known prompt, using the same
builder as TUI leader F. **Start new session** uses the feature's configured
harness and opens a new tab with the continuation as an unsent composer draft;
your original session stays open. Resource warnings require **Start anyway**.
If the source changes while editing, reload context and review the retained
draft before retrying. Cancel creates no session and asks before discarding an
edited continuation. Native offline proof:
`scripts/dev/screenshot/scenarios/gui-fresh-context.txt`.

The sidebar is the TUI dashboard tree. Each project shows its shortened path,
an add-feature hint when it is empty, and any minimized creation-time plan.
Each feature row shows the TUI's status glyph (worktree script, deletion in
this window, waiting for input, agent working, ready, then running/idle/
stopped), its nickname and branch, then badges: `repo`, issue source, PR state
and open threads, token usage, mode, `review`, `plan`, `plan paused · Resume`,
`remote`, age, session count, stopped sessions, the `?` request marker and the
AI summary. The mode badge appears only on expanded feature rows; the mode
remains in the feature tooltip when collapsed. The workdir and full text are
in tooltips. Expanding a feature lists its sessions with kind icon, running
state, the agent context indicator and
the status line; selecting a row opens that tab. Collapse state is the
`collapsed` flag the TUI uses, so it round-trips between interfaces. The GUI
derives context, usage, status text and open PRs with the TUI's own background
collectors (the PR sweep reads GitHub through `gh` every five minutes), and reads
merged/closed PRs, the hooks' thinking markers and waiting notification files
from their shared on-disk forms. The attention reason, a TUI background hook,
TUI deletion, summary generation and AI-review progress exist only inside a
TUI process and are not shown. While a TUI is running, hooks report to it
instead of the shared files, so the GUI can under-report thinking and waiting.

Agent tabs include **Compose prompt** below the terminal. Type or paste locally;
**Enter** adds a line, and **Ctrl/Cmd+Enter** or **Send prompt** sends the whole
message through tmux's bracketed-paste path. Each session keeps its own unsent
draft while this GUI window stays open, including when you switch tabs or leave
the feature page. Failed sends keep the draft for retry. **Clear** clears only
the current session's draft. TODO, planning and Learning handoffs fill this same
composer, appending to any existing draft. Click the terminal whenever you need
to interact directly with the harness; shell and editor tabs use direct input.
Stopped agent tabs also show their editable draft, with sending disabled until
that session starts and its terminal connects.

Scroll a terminal tab with the mouse wheel, a trackpad or **Shift+PageUp** to
read earlier output. In Claude, Codex, Pi and shell tabs, this loads the pane's
tmux history (the same history the TUI's scroll mode shows). While you read,
live output pauses so your place stays put, and a banner says when new output
has arrived below. **PageUp**, **PageDown**, **Home** and **End** then scroll
the history. **Jump to latest**, **Esc**, **Shift+End**, scrolling back to the
bottom or typing returns to the live view. Scrolling never sends keys to the
agent and doesn't use tmux copy-mode, so a TUI viewing the same session is
unaffected. Full-screen programs that use the mouse, such as OpenCode and
Neovim, receive the wheel and scroll their own view. Other full-screen programs
keep no scrollback here, so use their own keys.

Open **Prompt library** in workspace navigation or an agent composer. The current project or feature determines the initial library scope;
you can switch to another scope or just user/global templates. Search matches
names and bodies, with `#tag` filtering. Source badges distinguish user, global,
project and worktree copies. Select a template, fill its text/multiline fields
and configured or inline choices, then review the resolved preview. **Add to
draft** opens the chosen allowed agent session and appends to its unsent text;
it does not start an agent or send a message. Templates and target permissions
are rechecked on insertion. The list refreshes while you browse, and a
selected template edited or deleted elsewhere is deselected with a notice so
you never fill an outdated copy. The preview renders as you type. Cancel
leaves existing composer drafts intact. Create/edit/delete/export library
templates in the TUI; editable prompt overrides have their own desktop manager
(below). Six asserted native
Linux frames now cover all four sources, tag search, required fields, multiline
text and choices, cancellation, external template edits and appending to an
existing unsent Codex draft. Reproduce with
`scripts/dev/screenshot/scenarios/gui-prompt-library.txt`; both offline
receivers are checked to remain empty. Paid-harness and macOS runtime
validation remain open.

Open **Prompt overrides** in workspace navigation to change the prompts AMF
sends for headless AI calls (plan interviews, Final Review walkthroughs and
questions, AI PR review, review memory, Learning answers and session
summaries). It is separate from the prompt library: library templates are text
you insert into an agent draft, while overrides replace AMF's own built-in
prompts. Choose a context (global, a project, or a feature) and the harness to
preview. Each prompt shows the layer in effect, its placeholders, effective
template, built-in default and every stored override. **New override…** or
**Edit** opens a local editor; choose **This feature** (stored in AMF's
database for that checkout), **This project (amf.json)** (committed with the
repo) or **Global**, and a shared or harness-specific template, then **Save
override**. **Clear…** removes exactly one stored override after confirmation.
Escape, switching prompts or contexts ask before discarding unsaved text. The
list refreshes while open. If the TUI, another window or a hand edit changes
that prompt's overrides, saving is blocked until you choose **Reload current
version**, which keeps your text. A malformed `amf.json` is reported and never
overwritten. A pending Final Review or planning AI call offers **Edit prompt**,
which opens the manager on that prompt. The call keeps waiting and uses your
saved override when you continue, though its preview still shows the earlier
text. Native macOS validation remains open.

Use **+** (New session) after a feature page's session tabs to start another
agent, terminal, or Neovim session. You can name it or use the next default name; the new tab opens
when creation succeeds. The picker shows the agents allowed for that project.
It also lists everything else the TUI's session picker offers:

- **VS Code** opens the worktree with `code --new-window`, as the TUI does, and
  is greyed out when `code` isn't on `PATH`. The feature's **VS Code** tab lists
  the windows AMF launched. AMF closes the ones it opened when the feature
  stops, or when you choose **Close windows AMF opened**. A window VS Code
  handed to an instance AMF didn't start is never closed.
- **TODOs** adds the feature's TODOs session; the list itself is always on the
  TODOs tab.
- **Configured sessions** come from the project's `amf.json` (merged with your
  global config). Each shows its icon, description, command, working
  directory, pre-check, on-stop command and whether it opens on create. If the
  `pre_check` fails, the dialog shows its output and nothing is created.
  Sessions with `autolaunch` open their tab straight away; others are added
  without switching tabs.
If tmux exits unexpectedly, the GUI shows the affected features as stopped.
Start a feature to recreate its tmux session; when a saved Claude, Codex, or
OpenCode session is available, the GUI offers to resume it, start fresh, or
choose another saved session.

**Delete feature** asks what to do with unfinished worktree TODOs. If the feature
also hosts the project TODO list, choose a surviving feature to keep that list
or explicitly delete the list and all its TODOs. Both choices are collected
before deletion starts; **Cancel** leaves the feature and lists untouched.
The first surviving feature is selected by default. Deleting the last feature
drops a project list hosted by it, matching the TUI.

When a project's worktree setup asks for an option, **New feature** and the
TODO's new-feature form show that choice before creation. Choose an option to
continue; a failed lookup offers **Retry**. The configured script receives the
choice through `AMF_HOOK_CHOICE`. This works with direct starts, Full and Quick
Plan, and TODO planning. Setup runs before the interview opens; cancelling the
interview keeps the worktree and its setup changes, without saving a plan or
launching an agent. A failed setup still allows planning to continue and shows
a notice.

The TODO new-feature form also offers effective project/global **Feature
presets**. Apply one to fill the branch prefix, harness, mode, review, Chrome
and **Start directly / Quick Plan / Full Plan** choices, then edit those choices
before submitting. The final planning choice determines the route, regardless
of which TODO action opened the form. Project templates override global ones
with the same name; unavailable harnesses are filtered. Remote Control remains
unsupported in desktop: explicitly clear it or select a non-remote template.
Cancel protects edited settings, and pending launches cannot be dismissed or
duplicated. Both planning routes prefill the TODO brief and retain its origin;
the TODO is linked only on acceptance. Cancelling an interview retains its
prepared worktree without reserving the TODO. Direct launches return an unsent
composer draft.

Use **Tools → Learning** on a feature page to browse its files or branch changes and
ask about the project, a file, or a selected range (click, then Shift-click).
Select **Preview tour question** or **Tour this project** under **Start here**
to prepare an editable question. Review it and press **Ask** to send it.
Choose an answering harness and reading level. Answers and follow-ups share
the TUI's Learning history. Project questions and **Deep dive** give the
agent read-only access to the repository. Codex always uses its read-only
repository sandbox. Reading and
asking questions do not open an editing session. **Open editing agent** starts
an agent only when explicitly selected, asks for resource approval when needed,
and opens an editable prompt that you can review before sending. Closing
Learning leaves pending answers running while AMF stays open. Unsent questions
are preserved across refreshes and require explicit discard on close.

Learning also offers starter questions, hunk selection, keeping an answer as an
editable TODO, intent relabelling and restarting a stopped linked editing session.
Learning command and component tests use mocked harness execution; native desktop
Learning interactions and paid-harness runs have not been validated yet.

Use **Changes** on a Git feature to browse all current changes (committed,
staged, unstaged and untracked) or one commit from the feature's history.
The viewer works while the feature is stopped. Filter files, jump between hunks,
switch unified/side-by-side layouts, ignore whitespace, expand context, or
choose a different base ref for current changes. **Refresh** reloads Git's
current contents. Native WSLg captures verify opening from a stopped feature, switching layouts
and context, selecting a commit and displaying a binary notice through real
Rust IPC. Other native interactions and macOS remain unvalidated. Command
tests use isolated Git repositories; component tests mock the IPC calls.

Use **Tools → Final Review** on a Git feature to approve, reject or skip files, undo a
verdict, write whole-file or line/range comments with severity, resolve/reopen
comments, edit suggested replacements, and save overall feedback. Files AMF itself
generated (hook state, local agent settings) fold into an **AMF files** group, as in
Changes, and stay out of the approved/rejected/undecided counts until you open it. Click a line
number to select it; Shift-click another to extend a range in diff order. Use
**Comment on selection** or **Suggest replacement**, or edit a saved thread.
Empty saves clear prose or replacement code while keeping the other part of
the thread. Authoring suggestions saves them for later feedback. **Apply suggestion
locally** offers an explicit confirmation before writing a kept, unresolved
replacement to the checkout. It checks the unchanged reviewed file and the exact
current-side span; deletion-side ranges, lost anchors and AI drafts cannot be
applied. Success resolves the thread, consumes its replacement, refreshes the
diff and clears the changed file's approval and verdict undo. **Applied locally**
lists the persisted application history. A failed source write keeps the suggestion;
a failed progress save retains the already-applied source change and offers
**Retry save**. Closing without saving does not undo source changes.
Lost anchors stay visible and require refresh before editing. Developer notes and saved line threads/suggestions are
shown alongside unified or side-by-side diffs. **Pause review** preserves progress
in the same format the TUI resumes; reopening either interface continues it.
Unsaved form edits require explicit discard before leaving, and failed saves
retain edits with **Retry save**, or **Close without saving** when the save
cannot succeed. **Refresh changes** reloads the diff and clears
approvals and verdict-undo entries for changed patches, and reopening a paused
review drops approvals whose patch changed meanwhile; **Reload
saved review** adopts progress changed in another interface. Edit a given review
in one interface at a time; detected external saves block edits until reload.
**Generate walkthrough**, **Changeset overview** and **AI co-review file** reuse
AMF's Claude review tools. Each new call offers a prompt preview and requires
**Continue AI call**; cancelling runs nothing. Walkthroughs are cached for files
without developer notes, and co-review findings stay AI drafts until **Accept AI
draft** or **Dismiss AI draft**. Accepting a draft uses the same verdict rules
and saved progress as a human line comment.

**Ask about file** or **Ask about selection** opens a local question draft.
Choose an allowed Claude, Codex, OpenCode or Pi harness, then ask explicitly.
The answering harness reads the repository and reviewed diff; follow-ups include
earlier answers for the current review version. Questions, answers and AI notes
stay in memory while this review is open; pause/reopen retains verdicts/comments,
including accepted co-review findings, but starts a new conversation. Failed
questions can be retried, cancelled pre-call notices retain question text, and
closing an unsent question requires explicit discard. Polling never starts a new
AI call. Changed patches, moved/deleted feature targets or external progress edits
discard pending AI results and require refresh/reload before continuing.
**Cancel AI request** releases question and single-process runs; an already-started
batched co-review may finish its current work, but its late findings are discarded.

From an answered question, choose **Draft inline comment** (for questions about
selected lines) or **Draft overall feedback**. The answering harness drafts the
feedback after another prompt preview and confirmation. Edit **AI comment draft**,
then choose **Open comment editor** to check the repository again without another
AI call. Transfer appends to existing feedback, preserves a containing thread's
full range and severity, and refuses ambiguous overlaps. Nothing is saved until
**Save comment** or **Save overall feedback**. Failed transfers retain your edits;
leaving a generated or transferred draft requires explicit discard.

**Review history** opens a read-only round browser. **Current** shows this open
review's verdicts, feedback, resolved threads, AI drafts and prior agent replies;
unsaved form text stays in its editor. Completed rounds appear newest first with
their original feedback, suggestions, check output and agent replies.
**Load older rounds** reads archived history on demand. **Return to review**
or Escape closes the browser and keeps local drafts. Browsing saves no progress
and leaves outstanding save errors available for retry after returning.
Seven asserted native WSLg frames verify Current/completed rounds, archived
history, restored draft text, archive read failures and retry after repair through
real Rust IPC. Source and progress assertions confirm browsing writes neither.
Reproduce with `scripts/dev/screenshot/scenarios/gui-review-history.txt`. Remaining
interactions and macOS validation stay open.

**Pre-finish summary** shows every file verdict, open kept thread and overall
feedback, including files hidden by your filter. Browsing keeps unsaved drafts
and writes no progress. **Apply pending suggestions** requires a separate
confirmation before writing source files through the same batch engine as TUI
finishing. Successful replacements settle their threads, refresh the diff and
clear changed-file approvals; blocked jobs stay open with an explanation. The
review stays open so you can inspect and review changed code again. Failed
progress saves keep the source changes and require **Retry save** before another
application; closing without saving does not undo those source writes.

**Complete review…** in the summary opens a confirmation that lists what the
round records: verdict and comment counts, files without a verdict (recorded as
skipped), any saved apply-on-finish batch, the configured check and PR posting.
Completing works like the TUI finish. It applies that batch, reruns the
configured check (earlier results in the summary are not reused) and records
the round in `.claude/final-review-feedback.md`. It then clears saved progress
and closes the review. While the check runs you can **Cancel completion**;
no feedback round is recorded, and any suggestions already applied remain in
source files. Choose **Complete and hand off to …** to give an actionable
round's "address the feedback" prompt to the selected agent session. The GUI
adds it to the session's composer as an unsent draft, preserving existing text. **Complete without handoff** only saves the feedback. Unsaved or
generated drafts, failed saves, changed patches or saved progress, a changed
check command or agent session, and deleted or moved features are refused
before anything is written. The completion is delivered once. The destination
may be the current session, a dedicated review agent, another feature session or
a new companion worktree.

The summary and batch controls have automated command/component coverage and
an eight-frame native Linux scenario at
`scripts/dev/screenshot/scenarios/gui-review-batch.txt`. It checks filtered-file
summary rows, confirmation/cancellation, whole-batch refusal after an external
edit, bottom-up same-file replacements, a read-only partial failure, approval
invalidation, pause/reopen and retry of only the remaining replacement. Source,
progress and offline-receiver assertions confirm that preparation leaves the
review open and sends no feedback. macOS runtime remains unvalidated.

Question-to-comment drafting has command/component coverage and eight asserted
native WSLg frames from `gui-review-question-drafts.txt`, including edited drafts,
confirmation/cancellation, inline and overall transfer, unsaved protection and
pause/reopen persistence. The capture uses offline Codex and real Rust IPC;
paid-harness execution, other native interactions and macOS validation remain open. Automated
command and component tests cover the new AI controls. Eight asserted native WSLg
frames from `gui-review-ai.txt` also verify prompt preview, walkthrough/overview
output, co-review drafts, local multiline questions and answers, accepted-finding
persistence and changed-patch refusal through real Rust IPC. The isolated scenario
uses offline CLI fixtures; paid-harness runs remain unvalidated. Native WSLg captures verify
opening on a stopped feature, notes and saved line threads, verdict/comment persistence, split layout, unsaved-draft protection,
pause/reopen, changed-patch rejection and approval invalidation after refresh.
The isolated `gui-review-line-comments.txt` scenario also verifies range
selection, line/range comment and replacement editing, split display,
unsaved-suggestion protection, resolution/reopening and restored thread anchors.
The `gui-review-local-suggestions.txt` scenario verifies confirmed local application
and cancellation, source writes and approval invalidation, stale/read-only source
refusals, progress-save retry and restored application history through real Rust IPC.
Remaining native interactions and macOS validation are open.

### Supervised edits

A Vibeless agent's hook holds each file change until AMF answers it. When no
AMF TUI is running, the hook leaves the request on disk and the GUI picks it up:
the feature gets a count in navigation and its oldest waiting edit opens in a
popup over the current page or agent tab. Other dialogs and unsent form input
or agent drafts defer opening; the sidebar explains the delay, and an arrival
notice still offers **Review**. Saved form values do not block opening.
The popup waits for the configured `diff_review_popup_hold_secs` (default
1.5 seconds) before enabling answers, and shows how many more edits are waiting.
A confirmed answer advances within the feature without remounting the popup or
moving focus. Manually opened reviews, and reviews with automatic opening
disabled, stay open after the last answer. Automatically opened reviews close
when their feature has no answerable edits left. Remaining-edit counts use the
current panel queue and all waiting edits in other features. A new popup shows
review data only after a successful hook-file read; a failed read offers retry.
Escape or Close leaves
an edit waiting, restores focus to the prior control or terminal, and keeps its
badges. Reopen it from **Review**, **Supervised edits** on the feature page, or
the Vibeless feature's **⋯** menu. **Automatically open waiting edits** in the
popup disables automatic opening for this GUI installation; it is on by
default and does not change TUI configuration. The panel lists waiting edits with the
hook's captured diff, the agent's stated reason when it gives one, and layout
and context controls. **Approve edit**, **Reject edit** (with optional
feedback, up to 200 characters) and **Cancel edit** each need a second,
explicit confirmation that states what the agent will do; OpenCode, for
example, does not forward rejection feedback and treats cancel as a skip.
Answers name the reviewed revision, so an edit that changed, was answered in
another window, or whose agent stopped waiting is refused rather than answered
twice. Closing with unsent feedback asks before discarding it. AMF never writes
the source itself; the agent does, after reading an approval.

A running TUI receives these requests over its socket and answers them there;
the GUI does not take that socket over. Explaining an edit with AI also stays
in the TUI. `gui-supervised-edits.txt` drives the real Claude hook script with
offline input against an isolated database and checkout.

### Appearance

Open **Appearance** in the projects sidebar to select a theme. The desktop
matches the TUI's configured theme by default (**Match the AMF terminal
app**), checking for changes every three seconds; the TUI's Default theme uses
the system appearance. Choosing **Follow system**, Light, Dark, a catalog theme
or a custom theme creates an independent GUI preference, and choosing **Match
the AMF terminal app** again clears it. The theme list is grouped into
automatic choices, built-in Light and Dark, light and dark TUI catalog themes (AMF, Dracula, Nord,
Catppuccin and Gruvbox variants) and your custom themes. GUI choices never write
the TUI's `config.json`; they are saved in the desktop webview's local storage,
shared between its windows and retained across restarts. If storage is
unavailable, the choice lasts for the current window. Terminal text size is a
stepper from 11 to 28px; interface size scales the whole window.

Built-in dark mode uses
raised slate surfaces, quiet card borders with stronger control outlines, and
secondary text that stays a clear step below primary text, plus status
badges and syntax colors. The terminal shares the dark page background and
updates its palette live when system appearance changes, keeping its attachment
and history. ANSI black and bright black remain dark enough for backgrounds;
xterm adjusts low-contrast foreground text per cell (to 4.5:1) in every
appearance, so ANSI colors tuned for dark terminals stay readable on a light
one. Catalog themes derive desktop roles from the TUI palette rather than
copying it: neutral raised surfaces are mixed from the theme's surface and text
colors, and text, status, border and syntax colors keep their hue but are
lightened or darkened until they meet WCAG AA on every surface they are drawn
on (a test checks every catalog theme). Switching applies
live without resetting terminal history, attachments or composer drafts.

Custom themes are JSON files in `gui-themes/` inside AMF’s configuration
directory, normally `~/.config/amf/gui-themes/` on Linux/WSL. Appearance displays
the actual directory, including macOS and legacy-config resolution. Files reload
within three seconds. Create the directory if needed and save, for example,
`ocean.json`:

```json
{
  "id": "ocean",
  "name": "Ocean",
  "mode": "dark",
  "tokens": { "accent": "#90dce5", "bg-sidebar": "#202e38" },
  "terminal": { "background": "#202e38", "cyan": "#90dce5" }
}
```

`id`, `name` and `mode` are required; `mode` is `light`, `dark` or `system`.
IDs use ASCII letters, digits, hyphens or underscores and appear internally as
`custom:<id>`; duplicate custom IDs are reported. Omitted token and terminal
properties fall back to the selected built-in light/dark palette (or system
appearance), rather than a catalog theme. Colors accept `#RRGGBB` or
`#RRGGBBAA`. Token names omit the leading `--`: supported colors are `bg`,
`bg-sidebar`, `surface`, `surface-2`, `surface-3`, `border`, `border-strong`,
`border-control`, `text`, `text-muted`, `text-faint`, `accent`,
`accent-hover`, `accent-fg`, `accent-soft`, `green`, `amber`, `red`, `purple`,
their `*-soft` variants, `danger-fg`, `warning-fg`, `success-fg`,
`disabled-fg`, `disabled-bg`, the `kind-*` session-type colors (`kind-claude`,
`kind-codex`, `kind-opencode`, `kind-pi`, `kind-nvim`, `kind-vscode`), `backdrop`,
`terminal-bg`, and the `syn-*` and `sb-*` color roles declared in
`src/syntax.css` and `src/sessionSidebar.css` (excluding widths and `sb-accent`,
which belongs to each panel). Terminal keys are `background`, `foreground`,
`cursor`, `cursorAccent`, `selectionBackground`, `selectionForeground`, the
eight ANSI names (`black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`,
`white`) and their `brightBlack` through `brightWhite` variants. A terminal
`background` also colors its surrounding frame, taking precedence over
`terminal-bg`.

Unknown fields, keys and invalid colors are reported in Appearance; a broken
file never prevents startup. A selected file that is removed or becomes invalid
falls back to system appearance while retaining its preference, so fixing the
file restores the theme automatically. Custom colors are used exactly as
written. Roles a file leaves out that are computed from others (text on
filled buttons, control borders, disabled colors) get the same contrast floor
as catalog themes, and Appearance lists any pair the file sets itself that
falls short of AA, such as `text-muted on surface is 2.1:1 (needs 4.5:1)`.
`gui-custom-themes.txt` captures five asserted native WSLg frames of Nord,
Dracula, Catppuccin Latte and a custom Ocean palette. It checks live terminal/
draft continuity, preference restoration after reload, override precedence and
Follow TUI clearing, using isolated data and offline agents. macOS runtime
validation remains pending.

`tests/darkContrast.test.ts` checks body text and badge colors at 4.5:1, borders
and the cursor at 3:1, plus the terminal ANSI palette, selection and rainbow mode
badge. `tests/syntaxContrast.test.ts` checks syntax colors on code-row backgrounds.
`gui-readable-dark-theme.txt` captures nine native before/after views of the
workspace, terminal, dialog, diff and review, plus a light-appearance control,
using private Git/SQLite/tmux fixtures and an offline terminal stand-in.

### Syntax highlighting

Diffs, Final Review and the Learning reader colour source code with the TUI's
own tree-sitter parsers, so both interfaces agree on each file's language
(extension, special file name or shebang) and share one parser install under
`~/.config/amf/tree-sitter`. Each diff line is coloured with its whole file as
context, so a changed line inside a multi-line string or block comment is
classified correctly even when the hunk does not show where it opened. Added,
removed and selected rows keep their backgrounds, and line numbers, selection
and comments work as before.

The file header names the language, or says why a file is plain text: no
supported language, a parser that is not installed or needs repair, or a file
too large to highlight (over 10,000 lines or 1 MiB, or past a 4 MiB budget
for one change set). Binary files stay plain. **Install … parser** does what
the TUI's syntax picker (`i`) does: after you confirm, AMF clones the grammar
from GitHub and compiles it with `cc`; the view reloads with colours when it
finishes. Highlight colours are `--syn-*` CSS tokens in `src/syntax.css`, with
light and dark values that keep 4.5:1 contrast on every code background.
`gui-syntax-highlighting.txt` captures Python, Rust, TypeScript, Markdown and
unknown-extension diffs, a review line comment and the Learning reader in light
and dark.

### Dormant features

Open **Dormant features** in workspace navigation for the TUI's `z` list:
running features whose agent has produced no output for longer than
`dormant_idle_minutes` *and* that nobody has opened for longer than
`dormant_last_accessed_hours`, longest idle first, with each age and timestamp.
Setting either key to `0` switches detection off. Select features and confirm
**Stop** to stop them through the TUI's stop, including editor cleanup when
`kill_editor_on_stop` is on. Each feature is checked again before stopping, and
the result lists what happened to each one: which editor windows were closed,
which were left running and why, and which features were skipped because they
changed. Showing a session's terminal counts as opening the feature, as in the
TUI. **Close editors** beside a feature confirms its tracked windows and closes
only windows AMF opened, with the same process-identity and shared-instance
safeguards as the TUI's `e`. Its feature and agent/shell sessions keep running,
even with automatic `kill_editor_on_stop` cleanup off. Unsaved editor changes
are lost. Newly opened windows refuse an older confirmation; go back, refresh
and confirm the current list. The result reports closed, left-running and
still-opening windows.

**Delete** beside a dormant feature opens the same confirmation as its feature
page, without counting as opening the feature. It stops the sessions, removes
an associated worktree (discarding uncommitted changes but keeping the branch)
and deletes the feature record; an ordinary repository checkout is kept.
Unfinished worktree TODOs and a hosted project TODO list get the same choices
as deletion from a feature page. Every confirmation step rechecks dormancy,
current thresholds, session identity, feature name and checkout. Changed,
opened, active, stopped or deleted features are refused before deletion starts.
Cancel applies no TODO choice and returns to a refreshed dormant list; success
and refusal also return there. A selection ticked for a batch stop is kept
across the dialog. Seven asserted native WSLg frames from
`gui-dormant-delete.txt` verify cancellation through both TODO choices, an
external-open refusal, TODO preservation, worktree deletion and ordinary
checkout preservation using private SQLite, Git and tmux fixtures. macOS
validation remains open.

Four asserted native WSLg frames from `gui-dormancy.txt` verify the list,
confirmation, a confirm-time refusal and editor ownership with stand-in
processes on a private tmux server. Six more frames from
`gui-dormant-editor-close.txt` verify editor-only confirmation, new-window
refusal, refreshed confirmation and ownership results while all feature
sessions keep running and automatic cleanup-on-stop is disabled.

**Context settings** edits the global fallback context-window token limit and
warning/critical percentages shared with the TUI. Leave the token limit blank to
restore harness defaults; otherwise use a positive whole token count. Percentages
must be 1–100, with critical greater than warning. Large token limits remain exact
across saving and reopening. Harness telemetry with its own limit keeps precedence.
Saved thresholds update desktop indicator bands immediately; a changed limit marks
estimated samples stale until the next collection, and in-flight estimates using an
older fallback limit cannot become fresh. Samples whose limit came from telemetry
stay fresh. If the stored values are invalid (a hand-edited critical below warning,
or a zero limit), the dialog opens on them so they can be corrected; they are not
applied until they are. External config edits are picked up automatically within a
few seconds. Save/reload/cancel protect unsaved choices and refuse stale writes,
preserving unrelated config and running sessions. No migration is required.

An already open TUI does not see these edits, and it rewrites the whole config
file from its own copy whenever it saves any setting (theme, config wizard and so
on). That puts its older context, agent-availability and dormancy values back on
disk, and the desktop then adopts the reverted context settings. Restart an open
TUI after saving here, before changing settings in it.

**Agent availability** in workspace navigation edits the global allowed-agent
choices shared with the TUI config wizard. Select at least one of Claude Code,
Codex, OpenCode or Pi, then **Save settings**. Project `amf.json` allowed-agent
settings take precedence, and installed harness availability still applies.
Existing sessions keep running; this does not install or authenticate a harness.
Cancel and reload ask before discarding unsaved choices. Saves preserve unrelated
JSON settings and refuse external config edits until reloaded, sharing the same
revision and writer lock as dormancy settings. New actions in the desktop app
read the saved choices directly, and the New project, New feature and
TODO-to-feature forms offer only the harnesses the chosen project allows.
Restart an already open TUI after saving: it keeps the choices it started with,
and saving settings from it (the config wizard, or a theme change) writes them
back over the desktop change. No database migration is required.

Dormant features → **Settings** edits the global idle-minute and unattended-hour
thresholds. Both must be exceeded for a feature to appear; either value at zero
turns detection off. Saving refreshes the list and clears its selection without
stopping anything. Refresh, confirmed stops and deletion confirmations read
the latest thresholds from `~/.config/amf/config.json`. Restart an already running TUI to apply changed
thresholds there. The form preserves unrelated config keys, refuses malformed
or changed files, retains failed-save drafts and asks before discarding edits.
Reload after a conflict before saving again. Settings saves from desktop windows
are serialized; legacy TUI config writers and manual editors do not share that
lock, so avoid simultaneous config saves. Four asserted native WSLg frames
cover loading, discard protection, stale-save refusal and disabling detection
through real Rust IPC. Reproduce with
[`gui-dormancy-settings.txt`](../scripts/dev/screenshot/scenarios/gui-dormancy-settings.txt).

### GitHub issues

A git project's **Issues** button opens the TUI `g` issue browser. It lists the
open issues of the project's one GitHub remote through `gh api` (reads only;
pull requests are hidden), 25 per page with Previous/Next. Search and the label
filter narrow the loaded page locally. Opening an issue previews it as plain
text next to the TUI's labeled-section agent prompt, which is editable, and a
suggested feature name (`fix-issue-<n>`) and branch (`issue/<n>-<title>`).

Creating is a separate confirmation bound to the preview: the preview carries a
digest of the repository, number, title, body, labels and `updated_at`, and
creation re-reads the issue and refuses (with a **Reload issue** button) when it
changed. A second feature for an issue that already has one needs an explicit
switch. The feature is built by the shared feature-creation engine and is
**created stopped**; "Start the agent now" goes through the resource gate and
asks for approval over a limit, then opens the prompt as an unsent composer
draft. There is no headless AI call here, so no pre-call notice applies.

The GUI never writes to GitHub. Unlike the TUI, which comments on the issue,
the feature records `comment_opt_out` so neither this window nor a later TUI
start posts the "AMF created feature" comment. A missing or signed-out `gh`,
a rate limit and being offline are each reported with their own reason and a
Retry; credentials are redacted from every message. `gui-issue-browser.txt`
drives the native window against an offline `gh` that logs every call and
refuses writes, and asserts no write and no agent session. macOS validation
remains open.

### Review comments (PR Triage)

The desktop app names its pull-request tools by what they do: **Review comments**
(the terminal app's PR Triage) reads and replies to feedback on your PR, **Write a
review** (PR Review) comments on someone else's PR and posts the review, and **PR
workspace** (experimental) shows files, threads and AI findings for one PR together.

**Tools → Review comments** on a Git feature lists the repository's open pull requests (or all
of them), marks the branch's own PR, and opens any PR from the list or by number.
Comments load through the same `gh` fetch and normalization as the TUI's PR
Triage: inline comments with their windowed diff context, review summaries,
conversation and bot comments, review-thread resolution, and AMF's own follow-up
replies collated under the comment they answer. Hide resolved threads, change the
sort, and mark comments done or skipped locally. **Investigate…** runs the shared
read-only investigation (with an optional hypothesis, then follow-ups) on an
allowed harness: a pre-call notice shows the exact prompt and nothing runs until
**Continue AI call**. If the PR changed after the preview, the call is refused and
the updated prompt is shown instead. **Reply: fixed**, **Reply: not needed** and
**Reply with findings** open a local draft; **Review reply…** shows the exact body
(with AMF's attribution) and destination, and only **Post reply to GitHub** writes.
**Resolve thread…**/**Reopen thread…** also ask first. Before writing, AMF re-reads
the PR head and the thread on GitHub and refuses stale targets, keeping your
draft. **Fix agent** selects an existing agent session on this feature (including
stopped sessions). **Prepare fix…** builds the TUI's comment fix prompt, including
completed investigation findings, and opens an editable preview. **Open in agent
composer** rechecks the PR head and session identity, closes triage and appends
the edited prompt to that agent's existing unsent draft. No agent is started or
sent a message, and preparing a draft does not mark the comment Fixing. Edited
text is protected on cancel/close and retained after failures. Dedicated or
companion fix sessions, batch fixes, integration, review memory, AI Review,
keep-as-TODO and fixing-agent reply receipts remain in the TUI. Command and component tests cover
these flows; seven asserted native WSLg frames from `gui-pr-triage.txt` use an
offline `gh` that refuses every write and offline harness fixtures. The
`gui-pr-fix-drafts.txt` native scenario also covers agent picking, the shared
investigation seed, edited-draft protection, stale-head refusal and an unsent
handoff preserving an existing composer draft.

### Debug log

Open **Debug log** in workspace navigation to read the latest 1,000 AMF log
entries, oldest first. The viewer combines shared SQLite history (including
TUI writes) with this GUI process's pending entries. **Refresh log** loads new
entries without reopening; level and context/message filters apply within
that recent window. Failed refreshes label any retained results as the previous
load. Reading and filtering do not clear logs or change running sessions.
When no database is available, the viewer states that it shows only local
process history. File-only background-thread messages remain in
`~/.local/state/amf/debug.log`; this viewer uses the same database reader as
TUI startup rather than parsing that file. Broader settings remain pending.

Native WSLg proof for this viewer is reproducible with
[`gui-debug-log.txt`](../scripts/dev/screenshot/scenarios/gui-debug-log.txt).
Its four asserted frames show recent entries, combined filters, refreshed
shared history and a failed refresh with labeled previous results. It uses
private fixtures and a separate development port, without calling AI agents.
macOS runtime validation remains open.

### Help and keyboard shortcuts

**Help**, pinned at the bottom of the projects sidebar (outside the
collapsible **Tools** group, so it is always visible), opens
**Keyboard shortcuts**, this guide (**Documentation**, in your browser) and
**Show first-run steps again**, which reopens the welcome steps until you pick
a project or another page. Press **?** outside terminals, text inputs and
dialogs to open the shortcut list directly. It groups every key the GUI
handles (sidebar, prompt composer, terminal scrolling, dialogs and menus,
Changes, screenshots), says where each one works, and filters by action,
group or key.

Every shortcut lives in one typed registry, `src/shortcuts.ts`. The dialog,
menu hints (`MenuItem.shortcut` takes a registry id), tooltips and
`aria-keyshortcuts` read from it, so a hint cannot drift from its key. To add
a shortcut:

1. Add one entry to `BASE_SHORTCUTS`: `id`, `keys` (e.g. `"Mod+K"`, `"?"`,
   or a leader sequence such as `"Ctrl+Space G"`), `label`, `group`, `scope`
   and `handler`.
2. For `handler: "dispatch"` (the `workspace` and `global` scopes), call
   `useShortcut(id, handler)` in the component that owns the action; return
   `false` to let the key through. Keys handled by their own component use
   `handler: "external"` and name the file in `source`.
3. Run `npm test`: `tests/Shortcuts.test.tsx` fails when two entries share a
   key in scopes that can be active together, or when one binding starts
   another.

`Mod` is Cmd on macOS and Ctrl elsewhere. A bare character matches what is
typed, case included, so `g` and `G` are different keys, as in the TUI.

## Checks

```sh
cd gui
npm test
npm run build
cd ..
cargo test --workspace --locked
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The release workflow (`.github/workflows/release.yml`) builds the `.deb` and
AppImage for x86_64 and aarch64 Linux and the `.dmg` for Apple Silicon from
each version tag. If a GUI build fails, the `amf` release is still published.
The macOS build is ad-hoc signed, not signed with a Developer ID or notarized.
Developer ID signing, notarization, Intel Mac builds and in-app updates remain
packaging work.

### Session bookmarks

Open **Session bookmarks** in workspace navigation to save an existing session,
open a saved target or remove its bookmark. These are the TUI's shared nine
slots, in insertion order; duplicate additions keep their slot and adding a
tenth evicts the oldest. The picker refreshes shared changes every three seconds
and before actions. Removal uses session identity even if another interface
shifted the slots. Opening a stale target removes it and reports the problem.
Opening keeps unsent composer drafts and never starts a stopped session.

Native Linux proof uses private SQLite/Git/tmux fixtures and offline harnesses:
`scripts/dev/screenshot/scenarios/gui-bookmarks.txt`. macOS runtime validation
remains open.


### Feature rename, ready and summary

**More feature actions → Rename or mark ready…** (or **Rename session…** on
a session tab) opens one panel for the TUI's `r`, `y` and `Z`. A feature rename
sets or clears its nickname and a session rename changes its label, exactly as
the dashboard does: no branch, worktree or tmux window is renamed, and the
dashboard's only validation (a session name cannot be empty) applies; the GUI
additionally refuses line breaks and control characters. Each write echoes the
value the panel last showed, so a change made elsewhere is refused with a
message instead of overwritten, and the panel offers a Reload rather than
adopting it silently. Ready is the same persisted flag as `y`.

Generating a summary first shows the headless pre-call notice (prompt id,
harness and the template text). The call starts only after confirming that exact
prompt and harness; an override saved meanwhile, or a changed harness, shows the
notice again. It reuses the dashboard's `session.summary` path, so a stopped
feature, a missing agent window, or another summary still running is refused with
a reason. The result (or the failure) is reported in the panel.

Native Linux proof uses private SQLite/Git/tmux fixtures and offline harnesses and
never confirms the summary call:
`scripts/dev/screenshot/scenarios/gui-feature-actions.txt`. macOS runtime validation
remains open.


### Steering coach

The TUI's prompt coach (`analyze_prompt`: file scope, acceptance criteria, invariants, validation commands, risks) is available in two places. The **New feature** form has a **Prompt coach (experimental)** switch (off by default, disabled while Quick or Full Plan is chosen, as in the TUI). With it on, creation opens the new feature's agent composer with an empty, unsent draft and the checklist showing. Any agent composer also has a **Steering coach** button (the TUI's leader `s`).

- The analysis is a pure local scan (the `steering_analyze` command): no harness is called, so no pre-call notice applies, and it does not take the GUI mutex or read the repository.
- It is advisory. The panel has no send action and nothing is ever typed into the agent for you; sending stays the composer's explicit Send prompt. The panel closes after that send.
- Each result carries a SHA-256 of the exact text it analyzed. Editing the draft marks the checklist stale (dimmed, with a Re-check button) until it is checked again, so the checklist shown always matches the text it is labeled for. Drafts over 256 KiB are refused with a reason.
- Differences from the TUI: it recomputes live as you type; the GUI re-checks on demand. The TUI's editor is the injection surface (Tab); the GUI keeps its ordinary composer. The coach switch is a frontend choice for the first prompt and is not persisted, as in the TUI.

### Final Review feedback destinations

From **Pre-finish summary**, choose **Choose feedback destination…**. Existing
sessions are selected without starting them. Dedicated review agents and companion
worktrees have a separate preview and **Prepare destination** confirmation,
including any resource warning or worktree setup choice. Cancelling a pending
launch waits for setup to settle and retains created resources for recovery.

Completion always opens feedback as an unsent composer draft, preserving existing
text. Another checkout receives the original reviewed source's feedback path;
its own feedback file is not replaced. Companion worktrees branch from the
confirmed committed HEAD, so uncommitted reviewed changes are not copied.
Open a companion feature and select **Integrate companion…** to preview its
committed changes. Cherry-pick applies the listed commits to the linked source
checkout; push updates its origin branch only if the previewed destination is
unchanged and an existing branch update is fast-forward. The source must be
clean for cherry-pick, and AMF refuses ignored files at incoming paths. A failed
cherry-pick attempts an abort and reports if recovery fails. Changes in the
companion that are not committed remain there. External Git operations are not
locked by the preview, so avoid running concurrent operations in the same
checkouts. An existing PR Triage companion feature (one created from the TUI's
`New feature...` fix target) offers **Integrate fixes…** (the PR number is in its tooltip) on its feature
page, using the same preview and confirmation. A push updates only the PR's
recorded head branch on `origin` and is refused when that branch is missing
(for example a fork PR) or has diverged; a cherry-pick lands on whatever branch
the triage source checkout has out, which the preview names. The workflow makes
no GitHub call and starts no agent. Creating triage companions in the GUI remains
TUI-only. See [feedback destination validation](../docs/development/gui-review-feedback-destinations.md).

### Browse for paths

**New project**'s repository path and the Plan interview's reference document
field have a **Browse…** button that opens the system folder or file picker
(Tauri's dialog plugin; on Linux and WSLg this is the GTK3 file chooser, which
the WebKitGTK prerequisites already install). A chosen folder is checked the
same way as leaving the field, and cancelling the picker leaves the field as it
was. Typing or pasting a path still works, and is the only way in a plain
browser (`npm run dev` without Tauri), where the button is hidden. The app's
capability grants only `dialog:allow-open`: the picker returns a path to the
page and gives it no filesystem access.
