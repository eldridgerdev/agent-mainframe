# Gemini / Antigravity harness integration

- **Status:** In progress (Phase 0 spike and Epics 1–2, 5 done)
- **Owner:** unassigned
- **Relates to:** `AgentKind` (`src/project.rs:107`), hook setup
  (`src/app/setup.rs:1472`), `HeadlessRunner` (`src/headless.rs`),
  [Needs Attention](needs-attention-plan.md),
  [headless prompts note](../development/features/headless-prompts.md),
  site page `site/content/docs/harnesses.md`

Investigated 2026-12-09 from Google's published docs. The same day a
[Phase 0 spike](#phase-0-spike-results) ran `agy` 1.5.27 on a real install,
signed in to an account that only has Gemini 4 Hydrogen (no Neon). Facts
marked **(measured)** come from that run. Everything else comes from the
docs.

## TL;DR

- **"Neon" is a model, not a tool.** Gemini 4 Neon (launched 2026-11-18)
  is Google's coding and agent model. You reach it through the
  **Antigravity CLI** (`agy`), Google's terminal coding agent and its
  equivalent of Claude Code or Codex.
- **Target `agy`, not Gemini CLI.** Google's own Gemini CLI docs say it
  "was replaced by Antigravity CLI on June 18th, 2026" for free and Google
  One users, and that it "has not been optimized for Gemini 4 Neon. To use
  Gemini 4 Neon, please use Antigravity."
- **`agy` can be a full AMF harness, close to Claude Code.** The spike
  showed hooks that:
  - fire in both interactive and headless runs
  - inherit AMF's environment
  - carry the prompt text
  - report questions through the `ask_question` tool

  A per-session `--settings` JSON flag, which is never saved, covers:
  - workspace trust
  - the "ask first" permission mode
  - a working read-only headless policy
- **The remaining gaps compared with Claude Code:**
  - Hooks live in a workspace file (`.agents/hooks.json`) with no local,
    untracked variant.
  - A pending tool approval has no hook of its own.
  - There is no `--append-system-prompt`, so guidance goes in a rule file.
  - There is no per-run MCP flag.
- **Estimated effort:** about the size of the OpenCode integration. There
  are seven epics below. Epic 1 is the bottleneck because it touches every
  `AgentKind` match.

## The Google tool landscape

| Tool | What it is | Neon? | Fit as an AMF harness |
| --- | --- | --- | --- |
| **Antigravity CLI** (`agy`) | First-party terminal coding agent (TUI, `-p` headless, an ACP server). Auth is Google account OAuth (Starter quota, AI Pro/Ultra), a Gemini API key, or ADC. | **Yes**, on AI Pro (paid) and Ultra. A Starter-quota account lists only `gemini-4-hydrogen-*` **(measured)** | **Recommended target** |
| **Gemini CLI** (`gemini`, `@google/gemini-cli`) | Open-source predecessor. Still documented and maintained, but replaced by `agy` for free and Google One users. | **No**: "not optimized for Gemini 4 Neon" | Hooks nearly match Claude's, but it's a dead end for Neon. Deferred. |
| **`gemini-api` CLI** | Open-source Go binary for single API calls (`generate`, `analyze`, `agent run`, media). Bills the API key. | Only with `--model gemini-4-neon` | **Not a harness.** It has no session or TUI. |
| **Antigravity app / IDE** | Desktop agent IDE | Yes | Not terminal-hosted, so not usable from tmux |

**Models.** `agy models` lists effort-suffixed slugs such as
`gemini-4-hydrogen-low`. Neon is `gemini-4-neon-*`, and the Orchestrator
is `gemini-pro-orchestrator-neon`. **(Measured)** The base slug plus
`--effort` works (`--model gemini-4-hydrogen --effort high`). A suffixed
slug combined with `--effort` is rejected as a conflict. AMF should store
the **base slug** and map `ReasoningLevel` to `--effort`, whose values are
`none|low|medium|high|xhigh|max`. Neon reportedly costs $3 input / $15
output per million tokens, from third-party sources only.

## Baseline: what AMF uses from Claude Code

This is the full list of Claude integration points AMF relies on today. It
is the checklist for any new harness.

1. **Launch in tmux.** The command is `env AMF_SESSION=… claude [--resume
   <id>] <flags>` (`src/tmux.rs:1956`). The flags are:
   - `--model` and `--effort`
   - the `VibeMode` flags (`--permission-mode acceptEdits` or
     `--dangerously-skip-permissions`)
   - `--chrome` and `--remote-control`
   - `--append-system-prompt` for screenshot guidance
2. **Lifecycle hooks** in `<worktree>/.claude/settings.local.json`
   (`src/app/setup.rs:1537-1615`):

   | Event | AMF effect |
   | --- | --- |
   | `UserPromptSubmit` | Thinking on, save the latest prompt |
   | `PreToolUse` | Thinking and tool running, clear the notification. In Vibeless mode, also the blocking diff-review gate on `Edit\|Write` |
   | `PostToolUse` | Tool stopped |
   | `Notification` | Attention, classified as a question or a permission request |
   | `Stop` | Thinking off, desktop notify, attention set to "completed" |

   The scripts pipe the harness's stdin JSON to `amf notify`.
   `src/hook_payload.rs:97` reads **`session_id`** from that JSON as the
   provider session id.
3. **Transcripts and usage.** AMF reads
   `~/.claude/projects/<encoded-path>/<id>.jsonl` (`src/transcript.rs:48`)
   for the session picker, titles, token and context tracking, cost
   (`src/token_cost/`, Claude-only), export and fork.
4. **Headless runs.** `claude -p --output-format text|stream-json
   --verbose` gets `--model` and `--effort`. The restricted read-only form
   adds `--safe-mode --tools ""`. The MCP form adds `--setting-sources ""`,
   `--tools Read,Glob,Grep`, `--mcp-config` and `--allowedTools`
   (`src/headless.rs:1742`, `:1986`).
5. **Skills** go in `.claude/skills/amf-*/SKILL.md`
   (`src/app/setup.rs:1285`).
6. **MCP.** Only the plan-interview MCP, headless, and Claude-only
   (`src/app/mod.rs:2279`).
7. **Instruction files.** `CLAUDE.local.md` gets the plan-mode block and
   `CLAUDE.md` gets the review block.
8. **Claude-only features:**
   - Design Review
   - Vibeless diff review and Final Review
   - AI review
   - Remote Control
   - Chrome
   - Plan-interview MCP
   - silent-restart resume
   - conversation export and fork
   - token cost

## Capability matrix

Legend: ✅ equivalent exists · 🟡 partial or workaround · ❌ not
available. **M** marks a row confirmed by the spike.

| AMF need | Claude Code | Antigravity CLI (`agy`) | AMF work for `agy` |
| --- | --- | --- | --- |
| Interactive TUI in tmux | `claude` | ✅ `agy`. It uses the process cwd; `--add-dir` adds more | Launch in the worktree dir (tmux window cwd) |
| Per-session settings | `.claude/settings.local.json` | ✅ **M** `--settings '<json>'`: "Settings for this session only, never saved". The global `settings.json` stayed unchanged | Build one JSON per launch |
| Workspace trust | n/a | 🟡 **M** Interactive `agy` asks "Do you trust the contents of this project?" in every new directory. Headless doesn't ask. `--settings '{"trustedWorkspaces":["<workdir>"]}'` skips the prompt and isn't saved | Always pass the worktree as trusted |
| Model | `--model` | ✅ **M** `--model <base-slug>` | Plain identifier validation |
| Reasoning | `--effort` | ✅ **M** `--effort none\|low\|medium\|high\|xhigh\|max`. Conflicts with a suffixed slug | Map `ReasoningLevel` to `--effort`, with a base slug |
| Vibeless (ask first) | default | ✅ **M** `--settings '{"agentMode":""}'`. **The default mode is now `auto`**, which ran `rm -rf` without asking, so the empty mode must be explicit | Always pass `agentMode: ""` |
| Vibe (accept edits) | `--permission-mode acceptEdits` | ✅ **M** `--mode accept-edits` | flag map |
| SuperVibe | `--dangerously-skip-permissions` | ✅ `--dangerously-skip-permissions` | flag map |
| Plan mode | `CLAUDE.local.md` block | 🟡 `--mode plan` exists. AMF's plan block can go in `AGENTS.md`, which `agy` reads | Reuse the Codex/Pi `AGENTS.md` path |
| Resume by id | `--resume <id>` | ✅ **M** `--conversation <id>` (alias `-r`, `--resume`) restores context | Store the conversation id |
| Extra system prompt | `--append-system-prompt` | ❌ no flag. Use an always-on rule file `.agents/rules/amf-*.md` | Write the rule file and git-exclude it |
| Hook config location | `.claude/settings.local.json` | 🟡 **M** `<workdir>/.agents/hooks.json` (workspace) or global `~/.gemini/config/hooks.json`. There's no local variant, and hooks in settings.json are ignored | Merge AMF's named hook into `.agents/hooks.json` and add it to `.git/info/exclude`. Never write the global file |
| hooks.json shape | n/a | **M** The top-level keys are **hook names**, each holding events. Tool events take `[{"matcher":"…","hooks":[{"type":"command","command":"…","timeout":N}]}]`. Other events list handlers directly: `[{"type":"command","command":"…"}]`. Putting events at the top level is a parse error | Own one key, `"amf"`, so merging is trivial |
| Hook trust | n/a | ✅ **M** Workspace hooks ran with no prompt in an untrusted directory | none |
| Hook env (`AMF_ACTIVE`, `AMF_BIN`, `AMF_SESSION`) | inherited | ✅ **M** inherited. `agy` also sets `ANTIGRAVITY_CONVERSATION_ID` | none |
| Hook stdin | snake_case `session_id` | 🟡 **M** camelCase: `conversationId`, `rootConversationId`, `transcriptPath`, `artifactDirectoryPath`, `workspacePaths`, `modelName`, `hookEventName`, `cwd`, **`lastUserInput`** (on every event) | Alias `conversationId` to `provider_session_id`. Read `lastUserInput` for save-prompt |
| Hooks in headless runs | yes | ✅ **M** all events fire under `-p` | Keep AMF scripts quiet unless `AMF_ACTIVE=1` (they already are) |
| UserPromptSubmit | ✅ | ✅ **M** `PreInvocation` fires per model call (`invocationNum`). Every event carries `lastUserInput`. `SessionStart` fires on the first prompt of a session | Map `PreInvocation` to thinking on; save the prompt from `lastUserInput` |
| PreToolUse / PostToolUse | ✅ | ✅ **M** `toolCall: {id, name, args}`. Tool names include `read_file`, `write_file`, `edit_file`, `run_command`, `ask_question`, `ask_permission`, `call_mcp_tool`, `invoke_subagent`, `browser_*` | Direct map |
| PreToolUse output | allow by default | **M** No output, a non-zero exit, or `{"decision":"allow"}` → the tool runs. **A bare `{}` → denied.** Docs list the values `allow\|auto_approve\|deny\|ask\|force_ask\|deny_unless_prior_grant` | AMF scripts must print nothing. The diff gate prints explicit `allow` or `deny` JSON |
| Diff-review gate | ✅ `Edit\|Write`, 600 s | ✅ `PreToolUse` with matcher `write_file\|edit_file`, timeout in seconds | Port `diff-review` to agy's decision JSON |
| Question | `Notification` | ✅ **M** The model's `ask_question` tool fires `PreToolUse` with `name: "ask_question"`, then shows a picker. No `Stop` fires until it's answered | Map to attention `question`. Better than Codex |
| Waiting on tool approval | `Notification` | 🟡 **M** No hook of its own. `PreToolUse` fires, then the UI shows "Requesting permission for:" and `PostToolUse` comes only after approval. The tmux bell (`"notifications": true`) also rings at the end of every turn, and `window_bell_flag` is sticky, so it can't tell the two apart | Infer it: a `PreToolUse` with no `PostToolUse` and the pane showing `Requesting permission for:` |
| Stop (turn finished) | ✅ | ✅ **M** `Stop` with `terminationReason` (`NO_TOOL_CALL`), `fullyIdle`, `continuationActive`, `executionNum`, `error` | `fullyIdle: true` → completed |
| Transcript on disk | `~/.claude/projects/…/<id>.jsonl` | ✅ **M** `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript_full.jsonl` (also `transcript.jsonl`). One JSON line per step: `step_index`, `source`, `type`, `status`, `created_at`, `content`, `error`; agent steps add `model`, `input_tokens`, `cache_read_tokens`, `output_tokens`, `tool_calls[{name,args}]` | A simple parser. It's undocumented, so it must fail soft |
| Session list (picker) | parse project dir | 🟡 **M** `agy conversations list` prints only a text table (ID, size, modified, status, title). The hook payload gives `transcriptPath` directly | Record the conversation id from hooks. Scan `brain/` for the picker |
| Headless prompt | `claude -p` | ✅ **M** `agy -p`, `--print-timeout`, `--disable-slash-commands`, `--json-schema` | `command_for` branch |
| Headless JSON | `result` | ✅ **M** `{conversation_id, status, response, duration_seconds, num_turns, usage{input_tokens, output_tokens, thinking_tokens, cache_read_tokens, total_tokens}}` | Feed `run_with_usage` |
| Headless streaming | `stream-json --verbose` | ✅ **M** `init{model,cwd,tools[]}`, then `step_update{step_index, state ACTIVE\|DONE, step_type user_input\|agent_response\|tool, tool_name, tool_info{name,parameters,output}, text_delta, usage}`, then `result{…same as JSON…}` | New `apply_jsonl_event` arm |
| Headless read-only (Learning Mode invariant) | `--safe-mode --tools ""` | ✅ **M** `--settings '{"permissions":{"deny":["write_file(*)","edit_file(*)","command(*)"]}}'` lets reads through and denies writes and shell, still finishing `SUCCESS`. Bare names (`"write_file"`) **don't match**. `toolPermission: strict` also denies reads. The default and `auto` modes **write freely** | Pass the deny list (extend it to MCP, web, browser and subagents in Epic 3) |
| Headless MCP (plan interview) | `--mcp-config` | 🟡 no per-run MCP flag. `--settings` may cover MCP keys (not tested) | Keep the Claude-only gate for now |
| Skills | `.claude/skills` | ✅ `.agents/skills/<name>/SKILL.md`, the **same dir AMF already writes for Codex** | Reuse the Codex path |
| Instruction files | `CLAUDE.md` | ✅ `AGENTS.md`, `GEMINI.md`, `.agents/rules/*.md` | Reuse the AGENTS.md path |
| Model listing | discovery probe | ✅ **M** `agy models` (tab-separated `slug\tDisplay name`) | Model picker source. Strip the effort suffix |
| Auth | keychain | OAuth token in `~/.gemini/antigravity-cli/`. A non-TTY run fails with `authentication required` if not logged in | Detect it and say "run `agy` once to log in" |
| Remote control, Chrome | flags | `--remote-control` is a Google product; no Chrome | Out of scope |
| Design Review | `amf decision add` + Claude gate | Possible (a shell command plus a rule file) | Keep the gate (out of scope here) |
| Token cost | `src/token_cost/` | AMF has no non-Claude pricing | none |

**Gemini CLI for reference.** Its hooks map almost 1:1 onto Claude's:
`BeforeAgent`, `AfterAgent`, `BeforeTool`, `AfterTool`, and `Notification`
(type `ToolPermission`). It uses snake_case `session_id` and sets a
`CLAUDE_PROJECT_DIR` alias. Hooks live in `.gemini/settings.json`.
Headless runs use `gemini -p --output-format stream-json`, and sessions
are stored in `~/.gemini/tmp/<hash>/chats/`.

## Phase 0 spike results

The spike ran 2026-12-09 with `agy` 1.5.27 on Linux (WSL2), Starter quota,
model `gemini-4-hydrogen-low`. It used a scratch git repo, a hook that
logged every event's environment and stdin, and a private tmux server.

| # | Question | Answer |
| --- | --- | --- |
| 1 | Do hooks inherit the launch environment? | **Yes.** They also get `ANTIGRAVITY_CONVERSATION_ID`. |
| 2 | Hook semantics | `SessionStart` comes on the first prompt. `PreInvocation` and `PostInvocation` wrap each model call. `PreToolUse` and `PostToolUse` wrap each tool. `Stop` fires once per turn with `fullyIdle: true` and `terminationReason: "NO_TOOL_CALL"`. Every event carries `lastUserInput`. |
| 3 | Workspace hook trust | **No prompt for hooks.** The *interactive* CLI has a folder-trust prompt, which `--settings trustedWorkspaces` skips. A malformed `hooks.json` is logged and ignored, not fatal. |
| 4 | Tool names and gate output | `write_file`, `edit_file`, `run_command`, `read_file`, `ask_question`, and more. No output means allow, and so does a non-zero exit (fail open). **A bare `{}` means deny.** |
| 5 | Read-only headless | **Achievable** with parenthesised deny rules through `--settings` (see the matrix). The default mode writes files in headless runs without asking. |
| 6 | Stream-json fields | Documented in the matrix. |
| 7 | Transcript and listing | Simple step JSONL with usage. `conversations list` is text only. |
| 8 | `--model` and `--effort` | Base slug plus `--effort` works. A suffixed slug plus `--effort` errors. Neon isn't on this account. |
| 9 | Notifications and bell | `"notifications": true` rings the bell for both approvals and turn ends. tmux's bell flag stays set, so it's useless for telling them apart. Use pane text instead. |

Not tested: the Orchestrator model and Neon (account tier), MCP keys in
`--settings`, and `--mode plan` in headless runs.

## What can't be done, or only approximately

1. **Waiting on a tool approval** has no hook of its own. AMF has to
   infer it from a `PreToolUse` with no matching `PostToolUse` plus the
   pane text `Requesting permission for:`. This is the same kind of
   inference AMF already does for Pi, and it breaks if Google changes the
   wording. Questions (`ask_question`) and completion (`Stop`) are both
   exact.
2. **Hooks need a workspace file.** `.agents/hooks.json` may be committed
   by the project. AMF has to:
   - merge its own `"amf"` named hook in instead of overwriting the file
   - add it to `.git/info/exclude` when AMF created it
   - remove its key when the feature is deleted

   AMF skips tracked or unparseable hook files and logs a warning. That
   feature has no AMF hook status or hook-based diff review.
3. **System-prompt injection** (screenshot guidance) only works through
   an always-on rule file. Rule files have a 24 KB per-file and 20K-token
   total budget, which they share with the project's own `AGENTS.md`.
4. **Plan-interview MCP** stays Claude-only until MCP keys in `--settings`
   are proven.
5. **Transcript-derived features** (titles, context %, export, fork,
   picker) depend on an undocumented format that can change in any `agy`
   release. Build them behind a parser that fails soft.
6. **Neon needs AI Pro (paid) or Ultra.** Show `agy`'s model error as-is.
   The spike account didn't list Neon.
7. **Still Claude-only:** Chrome, Remote Control, token cost, Design
   Review, and silent-restart resume (which could be added later with
   `--conversation`).

## Proposed design

- **Naming.** Add `AgentKind::Antigravity`. The slug is `antigravity`
  (lowercase serde, persisted in `amf.db`). The display name is
  "Antigravity (Gemini)".
- **Launch.** Every launch passes one `--settings` JSON with
  `trustedWorkspaces: [workdir]`. The full command:

  ```
  env AMF_SESSION=… agy [--conversation <id>] [--model <base>] [--effort <lvl>]
      --settings '{"trustedWorkspaces":["<workdir>"], …}' <vibe>
  ```

  Vibe settings:

  | Mode | Setting or flag |
  | --- | --- |
  | Vibeless | `agentMode: ""` in the settings JSON |
  | Vibe | `--mode accept-edits` |
  | SuperVibe | `--dangerously-skip-permissions` |
- **Hooks.** A new `ensure_antigravity_hooks_with_io` writes an `"amf"`
  key into `<workdir>/.agents/hooks.json`, merging instead of
  overwriting, and git-excludes the file. The `"amf"` key holds:

  | Event | Command(s) |
  | --- | --- |
  | `PreInvocation` | `thinking-start.sh`, `save-prompt.sh` (prompt from `lastUserInput` on invocation 0) |
  | `PreToolUse` (tools without the `ask_` prefix) | `thinking-start.sh`, `tool-start.sh`, `clear-notify.sh` |
  | `PreToolUse` (`ask_.*`) | `thinking-stop.sh`, `attention.sh question` |
  | `PreToolUse` (`write_file\|edit_file`, Vibeless only) | the diff gate |
  | `PostToolUse` (`*`) | `tool-stop.sh` |
  | `Stop` | `thinking-stop.sh`, `notify.sh`, `attention.sh completed` |

  All non-gate scripts must print nothing, because `{}` denies. In
  `hook_payload.rs`, accept `conversationId` as the provider session id
  and `lastUserInput` as the prompt.
- **Skills and instructions.** Reuse the Codex `.agents/skills` path and
  the Codex/Pi `AGENTS.md` plan-mode path. Screenshot guidance goes in
  `.agents/rules/amf-screenshots.md` (`trigger: always_on`).
- **Headless.**

  | Mode | Command |
  | --- | --- |
  | text | `agy -p --disable-slash-commands --output-format text` |
  | progress | `--output-format stream-json` |
  | usage | `--output-format json` |

  Read-only runs add the `--settings` deny list.

## Progress

Prioritized epics. P0 means needed for a usable harness. Run at most two
implementer agents at once (see the WSL memory limits).

- [x] **Phase 0: Verification spike** (2026-12-09, see results above).
- [x] **Epic 1: Harness plumbing** (P0, done 2026-12-09).
  - [x] `AgentKind::Antigravity`, `SessionKind::Antigravity` and
    `TokenUsageProvider::Antigravity` (slug `antigravity` everywhere it's
    persisted), with every exhaustive and wildcard match site reviewed.
  - [x] `src/antigravity.rs`: binary probe (`agy --version`, used by
    Harness Setup), `launch_args` (session `--settings` with
    `trustedWorkspaces` plus Vibeless `agentMode: ""`, `--mode
    accept-edits`, `--dangerously-skip-permissions`), `resume_args`
    (`--conversation`), and `has_effort_suffix`.
  - [x] `TmuxOps::launch_antigravity` (tmux and container impls), new-session,
    restart and picker dispatch. Feature restart forwards model-analysis
    `--model`/`--effort` args.
  - [x] Model options: base slug only (suffixed slugs rejected),
    `--effort` for interactive and headless levels `low` to `max`.
  - [x] Hooks are **not** written yet. `ensure_notification_hooks` returns
    early (as for Pi) so Claude's hooks never land in an Antigravity
    worktree. Attention reports nothing until Epic 2.
  - [x] Skills go to `.agents/skills`, the plan block goes to `AGENTS.md`,
    and the automation API accepts kind `antigravity`.
  - [x] TUI, GUI and remote-web harness lists, labels, icons and the
    install hint.
  - [x] **Headless runs fail closed.** Every spawn path refuses
    Antigravity in `refuse_unrestricted_in_untrusted`. `check_available`,
    interviews and read-only passes exclude it, because agy always runs the
    workspace's `.agents/hooks.json` and has no `--safe-mode`. Epic 3 lifts
    this.
  - Known risk: older AMF builds read an `antigravity` row in the shared
    `amf.db` as Claude (the same precedent as Pi).
- [x] **Epic 2: Hooks and attention** (P0).
  - Permission polling follows each feature-session ID to its own pane, including
    Antigravity windows attached to another harness's feature. Stop hooks
    report completion only when `fullyIdle` is true.
  - Setup and cleanup recognize AMF's generated hook in either mode before
    touching an existing `amf` entry. Setup reports name conflicts and write failures.
  - Containerized projects exclude Antigravity until their sandbox provides
    both the CLI and access to the hook scripts.
  - [x] Merge and clean up AMF's named hook. Git-exclude files AMF creates.
    Skip tracked or unparseable files and log that hook status is unavailable.
  - [x] Normalize camelCase payloads, including `conversationId` for resume
    and the first invocation's `lastUserInput` for the latest prompt.
  - [x] Map lifecycle events, including `ask_*` tools to question attention.
  - [x] Gate `write_file` and `edit_file` in Vibeless mode with explicit
    decision JSON and AMF's supervised edit viewer. The tool payload probe
    measured `Path` and `Content` for writes, and `Path`, `Target`, and
    `Replacement` for edits. Edits replace every exact match.
  - [x] Infer approval waits from an outstanding tool call and the busy pane's
    `Requesting permission for:` prompt.
  - [x] Cover hook setup, payload normalization, and inferred approval lifecycle.
- [ ] **Epic 3: Headless runner** (P1, parallel with Epic 2). Files:
  `headless.rs`, `headless/invocation.rs`.
  - [ ] Isolate runs from repository configuration (`.agents/hooks.json`,
    rules, MCP). For example, run restricted passes in an empty temp cwd,
    since their prompt carries all context. Then lift
    `refuse_unsupported_harness`.
  - [x] `command_for` and `assemble_jsonl_args` (built in Epic 1, not
    spawned).
  - [ ] Required-flag probes.
  - [ ] `apply_jsonl_event` arm for `init`, `step_update` and `result`,
    plus JSON-envelope usage.
  - [ ] Read-only `--settings` deny policy, extended to MCP, web, browser
    and subagent tools, with a test that proves a write is denied.
  - [ ] Auth-failure message.
- [ ] **Epic 4: Skills and instructions** (P1, small, can ride with
  Epic 2).
  - [ ] `agent_skills_dir` gets `.agents/skills`.
  - [ ] AGENTS.md plan block.
  - [ ] Screenshot rule file.
- [x] **Epic 5: Sessions, transcripts and usage** (P2).
  - [x] `conversation_summaries.db` + `brain/` reader (`src/antigravity_sessions.rs`) for the `S` saved-session picker, GUI session recovery, and sidebar.
  - [x] Transcript parser for title, latest prompt, model, `update_steps` todos, and context %.
  - [x] `token_tracking` provider, `context_collectors` entry, `fswatch` root, `agy usage --json` 5h/weekly quota windows, dashboard usage bar (`[antigravity]`), and TUI/GUI `antigravity_sidebar()` parity.
- [ ] **Follow-up (Viewing-mode refresh while waiting on agents):** When viewing an active Antigravity session waiting on subagents/tools with no user input, elapsed timers only update on keypress; investigate raising the active-view pane refresh cadence without hurting background/idle perf.
- [ ] **Epic 6: Models** (P2). `agy models` discovery with base slugs,
  and `model_evidence` notes.
- [ ] **Epic 7: Docs** (P1, alongside the epics).
  - [ ] Site `harnesses.md` capability matrix and the Needs Attention
    fidelity table.
  - [ ] A feature note for the hooks.json and `--settings` invariants.
  - [x] Document interactive Antigravity support in the unreleased changelog.

Parallelization: Epic 1, then {Epic 2 + Epic 4} alongside Epic 3, then
{Epic 5, Epic 6}. Epic 7 runs throughout.

## Open questions

- Is Gemini CLI worth a second harness for API-key and enterprise users?
  It would be cheap after `agy`. Deferred: it can't run Neon and is being
  phased out.
- Should the Orchestrator (`gemini-pro-orchestrator-neon`) be a normal
  model choice? `--effort` doesn't apply to it.

## Reasoning / when to build

Neon tops the reported coding-agent benchmarks and is included in
consumer Google plans, so some users will want it next to Claude and
Codex in AMF. The spike removed the two risks that would have blocked
status reporting: hooks inherit AMF's environment, and workspace hooks
need no trust step. It also showed that `agy` reports questions more
precisely than Codex does. Ready to build, starting with Epic 1.

## Sources

- Antigravity: [Gemini 4 Neon in Google Antigravity](https://antigravity.google/blog/gemini-4-neon-in-google-antigravity/),
  [Antigravity docs](https://antigravity.google/docs) (install, cli/reference,
  cli/headless, cli/conversations, hooks, settings, mcp, rules, skills, models),
  [Google AI forum announcement](https://discuss.ai.google.dev/t/gemini-4-neon-and-orchestrator-neon-are-now-available-in-google-antigravity/202301)
- Gemini CLI: [hooks](https://geminicli.com/docs/hooks/),
  [hooks reference](https://geminicli.com/docs/hooks/reference/),
  [headless](https://raw.githubusercontent.com/google-gemini/gemini-cli/main/docs/cli/headless.md),
  [session management](https://geminicli.com/docs/cli/session-management/),
  [configuration](https://geminicli.com/docs/reference/configuration/)
- Third-party (unverified, pricing and `gemini-api`):
  [i10x](https://i10x.ai/news/gemini-api-cli-claude-code-codex-gemini-4-neon-setup-caveats),
  [sharkly](https://sharkly.ai/blog/gemini-4-neon-for-coding-agents/)
