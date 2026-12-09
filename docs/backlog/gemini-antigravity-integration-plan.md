# Gemini / Antigravity harness integration

- **Status:** Designing (investigation done, nothing built)
- **Owner:** unassigned
- **Relates to:** `AgentKind` (`src/project.rs:107`), hook setup
  (`src/app/setup.rs:1472`), `HeadlessRunner` (`src/headless.rs`),
  [Needs Attention](needs-attention-plan.md),
  [headless prompts note](../development/features/headless-prompts.md),
  site page `site/content/docs/harnesses.md`

Investigated 2026-12-09 from Google's published docs. Neither `agy` nor
`gemini` was installed, so **nothing here has been run**. The
[Phase 0 spike](#phase-0-verification-spike) lists what must be confirmed
on a real install before building.

## TL;DR

- **"Neon" is a model, not a tool.** Gemini 4 Neon (launched 2026-11-18)
  is Google's coding and agent model. You reach it through the
  **Antigravity CLI** (`agy`), Google's terminal coding agent and its
  equivalent of Claude Code or Codex.
- **Target `agy`, not Gemini CLI.** Google's own Gemini CLI docs say it
  "was replaced by Antigravity CLI on June 18th, 2026" for free and Google
  One users, and that it "has not been optimized for Gemini 4 Neon. To use
  Gemini 4 Neon, please use Antigravity." Gemini CLI's hooks are a closer
  match to Claude's, but it can't run the model people want.
- **`agy` can be a working AMF harness, a bit below Codex.** It has:
  - an interactive TUI
  - `-p` headless mode with `json`/`stream-json` output
  - model and effort flags, permission modes, and resume by id
  - workspace-level hooks, skills, rules and MCP
- **The main gaps compared with Claude Code:**
  - No `Notification` or `UserPromptSubmit` hook. A question can't be told
    apart from a finished turn, and a pending tool approval isn't
    signalled.
  - No local, untracked settings file. `settings.json` is global only.
  - No `--append-system-prompt` and no per-run `--mcp-config`.
  - The on-disk transcript format is undocumented.
- **Estimated effort:** about the size of the OpenCode integration. There
  are seven epics below. Epic 1 is the bottleneck because it touches every
  `AgentKind` match.

## The Google tool landscape

| Tool | What it is | Neon? | Fit as an AMF harness |
| --- | --- | --- | --- |
| **Antigravity CLI** (`agy`) | First-party terminal coding agent (TUI and headless). Auth is Google account OAuth (AI Pro/Ultra subscription), a Gemini API key, or ADC. Open-source status is not stated. | **Yes**, on AI Pro (paid) and Ultra, and through Gemini for business | **Recommended target** |
| **Gemini CLI** (`gemini`, `@google/gemini-cli`) | Open-source predecessor. Still documented and maintained, but replaced by `agy` for free and Google One users. | **No**: "not optimized for Gemini 4 Neon" | Hooks nearly match Claude's, but it's a dead end for Neon. Deferred. |
| **`gemini-api` CLI** | Open-source Go binary for single API calls (`generate`, `analyze`, `agent run`, media). Bills the API key. | Only with `--model gemini-4-neon` | **Not a harness.** It has no session or TUI. At most it's a cheap headless backend, which is out of scope. |
| **Antigravity app / IDE** | Desktop agent IDE | Yes | Not terminal-hosted, so not usable from tmux |

**Models (`agy models`):**

- `gemini-4-neon-{xhigh,high,medium,low}`
- `gemini-4-hydrogen-{…}`
- `gemini-4-carbon-{…}`
- `gemini-4-argon-{…}`
- `gemini-pro-orchestrator-neon`: Neon plans and Hydrogen executes, in
  one conversation. It is sequential, not parallel agents.
- `gemini-3.x` flash and pro models

Neon costs a reported $3 input / $15 output per million tokens. That figure
comes from third-party sources only and is unverified.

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
available · ❓ undocumented, verify in the spike.

| AMF need | Claude Code | Antigravity CLI (`agy`) | Gemini CLI (`gemini`), for reference | AMF work for `agy` |
| --- | --- | --- | --- | --- |
| Interactive TUI in tmux | `claude` | ✅ `agy`. No `--cwd`; it uses the process cwd, plus `--add-dir` | ✅ `gemini` | Launch in the worktree dir (tmux window cwd) |
| Model flag | `--model` | ✅ `--model <slug>`. Docs show both slugs and display names | ✅ `-m` | Plain identifier validation |
| Reasoning | `--effort` | ✅ `--effort low…max`, model-dependent, plus effort-suffixed slugs. Ignored by Orchestrator | 🟡 settings `thinkingLevel` only | Map `ReasoningLevel` to `--effort` |
| Vibeless (ask) | default | ✅ default `request-review` | ✅ `--approval-mode default` | none |
| Vibe (accept edits) | `--permission-mode acceptEdits` | ✅ `--mode accept-edits` | ✅ `--approval-mode auto_edit` | flag map |
| SuperVibe | `--dangerously-skip-permissions` | ✅ `--dangerously-skip-permissions`; `--mode auto` is also listed | ✅ `--approval-mode yolo` | flag map |
| Plan mode | `CLAUDE.local.md` block | 🟡 `--mode plan` exists. AMF's plan block can go in `AGENTS.md`, which `agy` reads, as Codex and Pi already do | ✅ `--approval-mode plan` | Reuse the AGENTS.md path |
| Resume by id | `--resume <id>` | ✅ `--conversation <id>`; also `-c/--continue` | ✅ `--resume <uuid>` | Store the conversation id |
| Extra system prompt | `--append-system-prompt` | ❌ no flag. Use an always-on rule file `.agents/rules/amf-*.md` (24 KB limit) | 🟡 `GEMINI_SYSTEM_MD` (full replacement) | Write the rule file and git-exclude it |
| Hook config location | `.claude/settings.local.json` (local, untracked) | 🟡 `.agents/hooks.json` (workspace, **no local variant**) or global `~/.gemini/config/hooks.json`. Hooks in settings.json are **not** loaded | 🟡 `.gemini/settings.json` (project, no local variant) | Merge into `.agents/hooks.json` and add it to `.git/info/exclude`. Never write the global file (AGENTS.md policy) |
| Hook stdin | snake_case `session_id`, `transcript_path`, `cwd` | 🟡 **camelCase** `conversationId`, `transcriptPath`, `workspacePaths`, `modelName`, `hookEventName`, `cwd` | ✅ snake_case `session_id`, `transcript_path`; also sets `CLAUDE_PROJECT_DIR` | Alias `conversationId` to `provider_session_id` in `hook_payload.rs` |
| Hook env inheritance (`AMF_ACTIVE`, `AMF_BIN`, `AMF_SESSION`) | inherited | ❓ | sets `GEMINI_*` variables, inheritance presumed | Verify. If not inherited, bake the values into the command string |
| UserPromptSubmit (thinking on, save prompt) | ✅ | 🟡 `PreInvocation` may be per model call rather than per user prompt ❓. No prompt text documented | ✅ `BeforeAgent` (has `prompt`) | Use `PreInvocation` for thinking on. Get the prompt from the transcript |
| PreToolUse / PostToolUse | ✅ | ✅ `PreToolUse` / `PostToolUse`, regex `matcher` | ✅ `BeforeTool` / `AfterTool` | Direct map |
| Diff-review gate (blocking PreToolUse) | ✅ `Edit\|Write`, 600 s timeout | 🟡 `PreToolUse` with decision `allow\|deny\|ask\|…`. Timeout is configurable (seconds). Tool names ❓, e.g. `write_file` | ✅ | Port `diff-review` to emit an `agy` decision. Needs the edit tool names |
| Stop (turn finished) | ✅ | ✅ `Stop` with `terminationReason`, `fullyIdle`, `continuationActive` | ✅ `AfterAgent` | `fullyIdle: true` marks completion |
| Notification (question or permission wait) | ✅ | ❌ **no Notification event**. Only `"notifications": true` in global settings, which rings the terminal bell or sends a desktop notification | ✅ `Notification` (`ToolPermission` only) | Same limitation as Codex: "completed" only. Optional fallback in [What can't be done](#what-cant-be-done-or-only-approximately) |
| SessionStart / SessionEnd | unused by AMF | `SessionStart` only | both | Could capture the conversation id early from `SessionStart` |
| Transcript on disk | `~/.claude/projects/…/<id>.jsonl`, schema known | 🟡 `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`. **Schema undocumented**. Conversations live in SQLite | 🟡 `~/.gemini/tmp/<hash>/chats/` JSON | Write a reverse-engineered parser and keep it defensive |
| Session list (picker) | parse project dir | 🟡 `agy conversations list` (output format ❓) or the brain dirs. Scoped to cwd | ✅ `--list-sessions` | Picker and sidebar metadata |
| Headless prompt | `claude -p` | ✅ `agy -p` / `--print`, `--print-timeout`, `--disable-slash-commands`, `--json-schema` | ✅ `gemini -p` | `command_for` branch |
| Headless streaming | `stream-json --verbose` | ✅ `--output-format stream-json` with events `init`, `step_update`, `result` | ✅ `init`/`message`/`tool_use`/`tool_result`/`result` | New `apply_jsonl_event` arm. Event fields ❓ |
| Headless usage | `result.usage` | ✅ JSON envelope `usage{input,output,thinking,cache_read,total}_tokens`, `num_turns`, `status` | 🟡 `stats` (fields undocumented) | Feed `run_with_usage` |
| Headless read-only guarantee (Learning Mode invariant) | `--safe-mode --tools ""` / `--tools Read,Glob,Grep` | 🟡 **No per-run tool allowlist flag documented.** Ungranted approvals are soft-denied in headless (exit 0). `permissions` deny rules are global-settings only. `--sandbox`, `--mode plan` | 🟡 `--approval-mode plan`, `excludeTools` | **Blocker to verify.** Until proven read-only, gate `agy` out of read-only headless passes |
| Headless MCP (plan interview) | `--mcp-config` + `--allowedTools` | ❌ no per-run flag. Workspace `.agents/mcp_config.json` or `agy mcp add` | 🟡 settings `mcpServers` | Keep the Claude-only gate |
| Skills | `.claude/skills` | ✅ `.agents/skills/<name>/SKILL.md`, the **same dir AMF already writes for Codex**. Skills also become `/slash` commands | ✅ `.agents/skills` | Reuse the Codex path |
| Instruction files | `CLAUDE.md` | ✅ `AGENTS.md`, `GEMINI.md`, `.agents/rules/*.md` | ✅ `GEMINI.md` (configurable to `AGENTS.md`) | Reuse the AGENTS.md path |
| Model listing | discovery probe | ✅ `agy models` | aliases | Model picker source |
| Auth / headless login | keychain | Keyring OAuth. A non-TTY run fails with `authentication required` if not logged in | OAuth or API key | Detect it and show an error that says "run `agy` once to log in" |
| Remote control | `--remote-control <name>` | `--remote-control` exists, but it is a different (Google) product | ❌ | Out of scope |
| Chrome | `--chrome` | ❌ | ❌ | none (stays Claude-only) |
| Design Review | `amf decision add` + Claude gate | Technically possible, since it's a shell command plus a rule file | same | Keep the gate (out of scope here) |
| Token cost | `src/token_cost/` | ❌ AMF has no non-Claude pricing anyway | n/a | none |

## What can't be done, or only approximately

1. **Question vs completed vs waiting-on-approval.** `agy` has no
   `Notification` hook, so a session can only report "turn ended"
   (`Stop`). That is the same fidelity gap Codex has
   ([Needs Attention](needs-attention-plan.md)). A pending tool approval
   fires `PreToolUse` and then nothing. There are two possible
   approximations:
   - **tmux bell (cheap, recommended to try).** Have the user set
     `"notifications": true`, or check for it in `amf doctor` instead of
     writing it. `agy` then rings the terminal bell on "approval needed"
     and on "turn finished". AMF can read tmux's `window_bell_flag`. A
     bell while a tool is still running (a `PreToolUse` without its
     `PostToolUse`) means it's waiting on approval. AMF must not edit
     `settings.json` itself because the file is global.
   - **Stall heuristic.** Treat a `PreToolUse` with no `PostToolUse`
     after N seconds as "waiting". This is noisy for long shell commands.
2. **No local or untracked config.** Hooks, rules and MCP live under the
   workspace `.agents/`, which teams may commit. AMF has to:
   - merge into an existing `.agents/hooks.json` instead of overwriting
     it
   - add its own files to `.git/info/exclude`
   - remove its entries cleanly when the feature is deleted

   If the repo already tracks `.agents/hooks.json`, AMF's merge shows up
   as a diff. There is no clean answer. Options: skip the hooks and warn,
   or accept the diff. Settings that only exist in the global
   `settings.json` can't be set per feature at all: `notifications`,
   `permissions`, `statusLine`, `toolPermission`. Use CLI flags or
   `amf doctor` advice instead.
3. **Hook trust.** Gemini CLI fingerprints project hooks and treats
   changed ones as untrusted. `agy` may do the same (❓). If it does, the
   first launch of every worktree could stop on a trust prompt. The spike
   must check this.
4. **System-prompt injection** (screenshot guidance) only works through a
   rule file, not a flag. Rule files have a 24 KB per-file and 20K-token
   total budget, which they share with the project's own `AGENTS.md`.
5. **Strict read-only headless runs.** Until the spike proves a
   combination of flags denies shell and write tools, `agy` must not be
   offered for Learning Mode, Review questions, or other read-only
   passes. Normal headless passes that may write (plan synthesis,
   investigations) are fine.
6. **Plan-interview MCP** stays Claude-only. Writing a workspace
   `mcp_config.json` for a headless call would leak into the interactive
   session.
7. **Transcript-derived features**, such as sidebar titles, context %,
   export, fork and the session picker, depend on an undocumented JSONL
   and SQLite format that can change in any `agy` release. Build them
   behind a parser that fails soft, and treat them as best-effort.
8. **Neon needs a paid plan.** Free and AI Plus accounts get no Neon. AMF
   should show `agy`'s model error as-is and not pre-filter models.
9. **The Claude-only list stays Claude-only:** Chrome, Remote Control,
   token cost, Design Review, and silent-restart resume (which could be
   added later using `--conversation`).

## Proposed design

- **Naming.** Add `AgentKind::Antigravity`. The slug is `antigravity`
  (lowercase serde, persisted in `amf.db`, so choose once). The display
  name is "Antigravity (Gemini)". Name it after the harness, not the
  model, as Codex and OpenCode are. A future `AgentKind::GeminiCli` stays
  possible.
- **Launch.** `env AMF_SESSION=… agy [--conversation <id>] [--model m]
  [--effort e] <vibe flags>` in the worktree window. Vibe flags:
  - Vibeless: none
  - Vibe: `--mode accept-edits`
  - SuperVibe: `--dangerously-skip-permissions`
- **Hooks.** New `ensure_antigravity_hooks_with_io` writes AMF-tagged
  entries into `<workdir>/.agents/hooks.json` (merge, don't clobber) and
  git-excludes it. Event mapping:

  | `agy` event | Script(s) |
  | --- | --- |
  | `PreInvocation` | `thinking-start.sh` |
  | `PreToolUse` | `thinking-start.sh`, `tool-start.sh`, `clear-notify.sh`, plus the diff-review gate in Vibeless |
  | `PostToolUse` | `tool-stop.sh` |
  | `Stop` | `thinking-stop.sh`, `notify.sh`, `attention.sh completed` when `fullyIdle`, otherwise `waiting` |

  The existing scripts already pass stdin through unchanged. The only
  payload change is to read `conversationId` as a second
  provider-session-id key in `hook_payload.rs`.
- **Skills and instructions.** Reuse the Codex `.agents/skills` path and
  the Codex/Pi `AGENTS.md` plan-mode path. Write screenshot guidance as
  `.agents/rules/amf-screenshots.md` with `trigger: always_on`.
- **Headless.**

  | Mode | Command |
  | --- | --- |
  | text | `agy -p --disable-slash-commands --output-format text --model … --effort …` |
  | progress | `--output-format stream-json` |
  | usage | `--output-format json` |

  `agy` gets **no read-only variant** until the spike says otherwise.
  The read-only callers check a capability flag and fall back as they do
  for an unsupported harness.
- **Status fidelity.** Classify it like Codex (completed only) in the
  Needs Attention docs. The bell-based approval signal is a separate,
  optional epic.

## Progress

Prioritized epics. P0 means needed for a usable harness. Run at most two
implementer agents at once (see the WSL memory limits).

- [ ] **Phase 0: Verification spike** (P0, blocks everything, one
  person, about half a day). Done when every ❓ in the matrix has an
  answer.
- [ ] **Epic 1: Harness plumbing** (P0, sequential, touches every
  `AgentKind` match).
  - [ ] Add `AgentKind::Antigravity` and `SessionKind`, with
    slug/display/from_slug round-trip tests.
  - [ ] Binary detection (`src/agy.rs`, mirroring `src/pi.rs`) and an
    `amf doctor` check.
  - [ ] `TmuxOps::launch_antigravity` (tmux and container impls), plus
    the `session_ops.rs:1852` dispatch.
  - [ ] VibeMode, model and effort flags; `ModelChoice::interactive_args`;
    `ReasoningLevel::supported_for`; model validation.
  - [ ] Resume with `--conversation <id>`.
  - [ ] Harness pickers in the TUI and GUI (`gui_settings.rs`,
    `gui_prompt_overrides.rs`, `prompts/`).
- [ ] **Epic 2: Hooks and attention** (P0, after Epic 1, can run in
  parallel with Epic 3). Files: `setup.rs`, `hook_payload.rs`, `scripts/`.
  - [ ] Merge, exclude and clean up `.agents/hooks.json`.
  - [ ] Alias `conversationId` to `provider_session_id`.
  - [ ] Event mapping above. `Stop` with `fullyIdle` means completed.
  - [ ] Diff-review gate port (needs the edit tool names from the
    spike).
  - [ ] Tests mirroring the Codex and OpenCode setup tests.
- [ ] **Epic 3: Headless runner** (P1, parallel with Epic 2). Files:
  `headless.rs`, `headless/invocation.rs`.
  - [ ] `command_for`, `assemble_jsonl_args`, required-flag probes.
  - [ ] `apply_jsonl_event` arm for `init`, `step_update` and `result`,
    plus JSON-envelope usage.
  - [ ] Read-only capability gate (off unless the spike proves it).
  - [ ] Auth-failure message.
- [ ] **Epic 4: Skills and instructions** (P1, small, can ride with
  Epic 2).
  - [ ] `agent_skills_dir` gets `.agents/skills`.
  - [ ] AGENTS.md plan block.
  - [ ] Screenshot rule file.
- [ ] **Epic 5: Sessions, transcripts and usage** (P2, after the spike
  documents the formats).
  - [ ] Conversation list for the picker and sidebar.
  - [ ] Transcript parser for latest prompt, title and context %.
  - [ ] `token_tracking` provider and `context_collectors` entry.
- [ ] **Epic 6: Models** (P2). `agy models` discovery, the model picker
  list, and `model_evidence` notes.
- [ ] **Epic 7: Docs** (P1, alongside the epics).
  - [ ] Site `harnesses.md` capability matrix and the Needs Attention
    fidelity table.
  - [ ] A feature note if the hooks/exclude invariant needs one.
  - [ ] CHANGELOG.
- [ ] **Optional Epic 8: Approval-wait signal via the tmux bell** (P3,
  after Epic 2).

Parallelization: Spike, then Epic 1, then {Epic 2 + Epic 4} alongside
Epic 3, then {Epic 5, Epic 6}. Epic 7 runs throughout.

## Phase 0: verification spike

Install `agy` (`curl -fsSL https://antigravity.google/cli/install.sh |
bash`) and log in with an AI Pro or Ultra account. Then answer these
questions:

1. **Hook environment.** Do hook commands inherit the launching
   process's env (`AMF_ACTIVE`, `AMF_BIN`, `AMF_SESSION`)?
2. **Hook semantics.**
   - When does `PreInvocation` fire: once per user prompt or once per
     model call?
   - Does any event carry the prompt text?
   - What are the exact `Stop` fields and `terminationReason` values?
     Does `Stop` fire when the agent asks a question?
3. **Workspace hook trust.** Does a new or changed `.agents/hooks.json`
   prompt for approval? What exit-code semantics apply?
4. **Tool names** for edit/write/shell, for the diff-review matcher.
   What does a blocking `PreToolUse` look like (decision JSON and
   timeout)?
5. **Read-only headless.** Is there any flag combination
   (`--sandbox`, `--mode plan`, default approval with soft-deny) where
   shell and write tools are reliably denied and the run still succeeds?
   Test with a prompt that tries to write a file and run `touch`.
6. **Stream-json event fields** for `init`, `step_update` and `result`.
7. **Transcript JSONL schema**, `agy conversations list` output, and how
   to map cwd to conversations.
8. **`--model`.** Does it accept slugs such as `gemini-4-neon-high` and
   `--effort` together? What happens with the Orchestrator?
9. **Notifications.** Does `"notifications": true` ring the tmux bell
   (BEL) on an approval prompt? Is it distinguishable from the
   turn-finished bell?

## Open questions

- Should AMF write `.agents/hooks.json` when the repo already tracks one,
  or skip the hooks and warn?
- Is Gemini CLI worth a second harness for API-key and enterprise users
  who don't have Antigravity? Its hook model is nearly 1:1 with Claude's
  (`BeforeAgent`, `AfterAgent`, `BeforeTool`, `AfterTool`, `Notification`;
  snake_case `session_id`; a `CLAUDE_PROJECT_DIR` alias), so it would be
  cheap after `agy`. Deferred: it can't run Neon and is being phased out.
- Should `agy`'s Orchestrator (Neon plans, Hydrogen executes) be exposed
  as a normal model choice? Effort settings don't apply to it.

## Reasoning / when to build

Neon tops the reported coding-agent benchmarks and is included in
consumer Google plans, so some users will want it next to Claude and
Codex in AMF. `agy` is clearly the right integration target. The gaps,
listed in [What can't be done](#what-cant-be-done-or-only-approximately),
cost status fidelity, not core function. Build it after the Phase 0 spike
confirms hook env inheritance and workspace-hook trust behaviour, because
those two decide whether status reporting works at all.

## Sources

- Antigravity: [Gemini 4 Neon in Google Antigravity](https://antigravity.google/blog/gemini-4-neon-in-google-antigravity/),
  [Antigravity docs](https://antigravity.google/docs) (install, cli/reference,
  cli/headless, cli/conversations, hooks, settings, mcp, rules, skills, models),
  [Google AI forum announcement](https://discuss.ai.google.dev/t/gemini-4-neon-and-orchestrator-neon-are-now-available-in-google-antigravity/202301)
- Gemini CLI: [hooks](https://geminicli.com/docs/hooks/),
  [hooks reference](https://geminicli.com/docs/hooks/reference/),
  [headless](https://raw.githubusercontent.com/google-gemini/gemini-cli/main/docs/cli/headless.md),
  [session management](https://geminicli.com/docs/cli/session-management/),
  [configuration](https://geminicli.com/docs/reference/configuration/),
  [custom commands](https://geminicli.com/docs/cli/custom-commands/),
  [skills](https://geminicli.com/docs/cli/skills/)
- Third-party (unverified, pricing and `gemini-api`):
  [i10x](https://i10x.ai/news/gemini-api-cli-claude-code-codex-gemini-4-neon-setup-caveats),
  [sharkly](https://sharkly.ai/blog/gemini-4-neon-for-coding-agents/)
