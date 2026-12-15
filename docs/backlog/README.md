# Backlog

Design docs for work that is **not in active development** — whether
planned but not yet started, or started, paused, and not yet finished.
Each file captures the reasoning, shape, and open questions for one
feature so the decision and context survive until someone picks it up
again — and so "why haven't we finished this" has a written answer.

For partially-built work, record **what's done and what's left** so the
next person can resume without re-deriving it. When a doc describes work
that is actively being implemented right now, keep the live plan next to
the code if you prefer, and trim the backlog entry to a pointer.

## Conventions

- One feature per file, named in kebab-case and **ending in `-plan`**
  (e.g. `remote-control-server-mode-plan.md`). The `plan` in the name
  matters: AMF's in-app Markdown viewer filters to files whose path
  contains "plan", so this is what makes a backlog doc show up there.
- Keep each doc **self-contained**: a reader should understand the
  proposal without opening other files, though linking to related plans
  or code is encouraged.
- Start each doc with a short status block (see the template).
- Add the doc to the Index below.

## Status values

- `Backlog` — captured, not scheduled, not started.
- `Designing` — actively being fleshed out.
- `Ready` — design settled, ready to implement.
- `Partial` — implementation started then paused; not finished. Record
  what's done and what's left in the doc.
- `In progress` — actively being implemented right now (consider keeping
  the live plan next to the code and trimming this entry to a pointer).
- `Dropped` — decided against; keep the doc with the reason.

## Template

Use a checklist under **Progress** so the state of each item is explicit
— `[x]` done, `[ ]` not done. Keep it current as work lands so a paused
doc always says exactly what remains.

```markdown
# <Feature name>

- **Status:** Backlog
- **Owner:** <who, or unassigned>
- **Relates to:** <links to shipped features, plans, code, issues>

## Why / problem

## Proposed design

## Progress

- [ ] <implementation item>
- [ ] <implementation item>

## Open questions

## Reasoning / when to build
```

## Index

- [Gemini / Antigravity harness integration](gemini-antigravity-integration-plan.md) —
  _In progress: spike and Epics 1–2 done._ Adds Google's Antigravity CLI
  (`agy`, which serves Gemini 4 Neon) as an AMF harness. A measured spike
  against agy 1.5.27 found hooks that inherit AMF's environment, an exact
  question signal (`ask_question`), and per-session `--settings` for trust,
  the ask-first mode and read-only policy. Epic 1 shipped the harness
  (launch, resume, model and effort, pickers). Hooks, safe headless runs,
  transcripts and models follow.
- [TUI first-run UX sweep](tui-first-run-ux-sweep-plan.md) — _Shipped: all nine epics and the re-run follow-ups; a few cosmetic items remain open._ A
  new-user sweep of the TUI found four P0 problems (Esc on the dashboard quits
  AMF unconfirmed, `d` removes a live session unconfirmed, the diff viewer
  fails on a single-branch repo, non-git projects are accepted silently) plus
  leader-menu clipping, inconsistent wizards, a flat 70-key help and a set of
  polish items. Nine epics with checklists, priorities and parallelization.
- [Docs site feature coverage](docs-site-coverage-plan.md) — _All 7 epics
  shipped._ Audit of `site/content/docs/` against `src/` and `CLAUDE.md`
  turned up shipped features with no site coverage: two (`amf doctor`, the
  automation CLI) already documented in README and just missing a site
  page, plus context-window/usage tracking, a multi-harness capability
  matrix, the `amf.json` project-config schema, session bookmarks/saved-
  transcript resume/Fresh Context handoff, Remote Control, task-prompt
  coaching, plan-interview reference-doc attachment, and combined-batch
  fix-cost disclosure. Landed as three new pages —
  [Choosing a Harness](../../site/content/docs/harnesses.md),
  [Project Config Reference](../../site/content/docs/project-config.md),
  [More Session Tools](../../site/content/docs/session-tools.md) — plus a
  `troubleshooting.md` page and new sections in `attention-and-limits.md`,
  `core-concepts.md`, `prompts-and-todos.md`, `review-and-pr-feedback.md`,
  and `keybindings.md`, all cross-linked. Verifying Epic 1 turned up and
  fixed a separate, pre-existing bug that had the whole site failing to
  build (see [bug backlog](bug-backlog-plan.md)). One follow-up open
  question: nothing was checked against a live `amf` session across all
  four harnesses, only against source.
- [Crate package size](crate-package-size-plan.md) — _Shipped._ The
  published crate was 20MB/703 files (11.1MiB compressed) — over
  crates.io's 10MB compressed cap, which is what turned every publish
  attempt into an opaque `503` instead of a clean rejection. Trimmed via
  a targeted `Cargo.toml` `exclude` list checked against the handful of
  files `src/` actually pulls in via `include_str!`, down to 8.2MiB/1.7MiB
  compressed.
- [Premium-model efficiency options](premium-model-efficiency-options-plan.md) —
  _Backlog._ Planning reference for eight ways AMF could make Astra/Fable more
  affordable, with worked savings calculations, implementation boundaries,
  evaluation criteria, and dependencies for later feature plans. OPT-07 records
  the implemented Claude Code/Codex advice for new, on-demand and TODO Plan
  review, the Expert reviewer picker and existing agent sessions, including
  in-place model/effort changes for exactly identified Codex daemon conversations.
  Persistent stage profiles, other harnesses' live controls, explicit restart/resume
  and outcome evaluation remain open.

- [Project config location](project-config-location-plan.md) — _Shipped._
  Moved hand-authored project config out of the generated
  `.amf/` directory to `amf.json` at the repo root, so `.amf/` is purely
  generated and gitignorable with no force-tracked exception. Legacy
  `.amf/config.json` is still read and migrates on first write; the
  directory gains an injected README explaining what it is.

- [Plan Mode: guided feature discovery](plan-mode-interview-plan.md) —
  _All epics shipped._ Plan mode now runs a native TUI interview: feature
  brief, built-in + per-project question
  banks, AI-adaptive follow-up rounds (headless run of the feature's
  own agent harness, with fallback), then an
  AI-synthesized structured plan behind a user review/edit gate before
  the agent session launches seeded with it. Triggered from the feature
  wizard when plan mode is on, and on-demand for existing features with
  transcripts persisted for re-runs. Six epics: interview engine,
  config templates, AI rounds, synthesis + review gate, on-demand +
  persistence, polish.
- [Feature TODOs](feature-todos-plan.md) — _All epics shipped._ Scoped
  TODO lists added as a `SessionKind::Todos` session via the `s` picker
  (one per feature, native UI, SQLite-backed). A feature's editor opens
  on its own **worktree** list, with the **project** list (`p`) and a
  machine-wide **global** list (`g`) each independently toggled on or off
  as side panes; items move or copy between scopes. Each TODO carries
  priority, notes, and done state. Full editing
  (add/edit/notes/done/priority/reorder/delete
  + a per-list scratchpad), spawning an agent from a TODO with a
  pre-filled composer prompt, "implement next" across the visible
  scopes, plan mode from a TODO, and quick-capture from any session view
  are all in place. Deleting a feature asks what happens to the
  unfinished work in its worktree list.
- [Design Review](design-review-plan.md) — _Designing._ A new mode built
  from scratch: the agent records design and architecture decisions as it
  works through a write-only `amf decision add` call, and a review room
  later presents them with staff-generated Mermaid diagrams as an agenda
  the reviewer can accept, question or send back. Cheap headless models
  prepare the packet and answer questions; the developer's premium session
  pays only for the "why". Claude Code only for now, and the UI says so.
  Includes the audit of Review Mode, a token cost model, and five phases.
- [Learning Mode](learning-mode-plan.md) — _All epics shipped._ A read-only
  overlay (`K`) for studying a project you didn't write: browse the repo as a
  collapsible folder tree or just the branch's changes, anchor a question to a
  file, hunk, line range, or the project as a whole, and get a headless answer
  from the selected harness. Built for a newcomer — nothing mutates the repo,
  answers default to a define-your-terms "newcomer" level, starter
  questions and a "Start here" group give a first move, and follow-ups
  thread. Answers persist per project as anchored notes; making one
  actionable (a TODO) or escalating it into a live agent session are
  explicit, optional gestures. Seven epics: foundations, browsing, asking,
  surface, acting on an answer, hardening, and the file tree. Deferred work
  is tracked separately in
  [Learning Mode follow-ups](learning-mode-followups-plan.md).
- [Learning Mode improvements](learning-mode-improvements.md) tracks the
  priorities for onboarding, understanding AI changes and independent practice.
- [Learning Mode follow-ups](learning-mode-followups-plan.md) — _Backlog._
  Three deferrals from the Learning Mode plan plus a follow-up found through
  use: anchor drift (since fixed), question history scoped to the selected
  file or the whole project with context-aware jumps, alternative mechanisms
  for making an answer actionable (seeded-and-scoped composer, inline
  suggested patch), and turning an answer's "Where to look next" references
  into navigable jumps — which also surfaces the fabricated paths a no-tools
  answer is known to invent.
- [Needs Attention](needs-attention-plan.md) — _In progress._ The
  dashboard says *why* an agent stopped instead of one flat "waiting for
  input": Question, Completed, or an unexplained Waiting, read from the
  harnesses' lifecycle hooks and layered in memory over the persisted
  status. Rows, header count, the `i` list, and the session sidebar all
  read from one ordered query, questions first. Built and shipping; what
  remains is the live four-harness walkthrough and two fidelity gaps —
  Pi reports no signal at all, and Codex cannot separate a question from
  a completion.
- [Bug backlog](bug-backlog-plan.md) — _Backlog._ Running list of known
  bugs not yet scheduled for a fix, one section per bug. Currently
  tracks recently fixed dashboard, sidebar, and composer-pane regressions.
- [Markdown viewer completeness](markdown-viewer-completeness-plan.md) —
  _Backlog._ Fix the Markdown viewer's missing table headers first, then
  tighten coverage for table alignment, uneven rows, prefixed tables,
  inline styling inside table cells, long cells, footnotes, and math.
  Links and image fallbacks remain.
- [Prompt library](prompt-library-plan.md) — _In progress._ Save
  reusable prompts and inject them into a session (compose box when on,
  paste without sending when off). Phases 1–2 have shipped: SQLite-backed
  save & inject, a multi-source picker (`User` / `Project` / `Global` /
  `Worktree` with badges), export to `config.json`, fill-in
  `{{placeholders}}`, and select-menu slots authored inline as
  `{{name|a|b|c}}`. Tags/grouping, an `amf-add-prompt` skill, export/display
  location unification, and showing the on-disk destination path remain.
- [Startup performance](startup-performance-plan.md) — _In progress._
  Parser repair and sidebar concurrency fixes shipped in PR #308;
  indexed Codex transcript access and sequenced startup I/O are
  implemented, with provider consolidation and deeper instrumentation
  still planned.
- [Per-session agent usage](per-session-usage-plan.md) — _Partial._ Split
  usage scopes so feature rows show aggregate feature usage while
  dashboard harness rows and sidebars show usage for the selected agent
  session. Exact provider-session binding and safer inference fallback
  have shipped for Claude, Codex, and opencode; feature-row aggregation
  remains. Pi remains unsupported until it exposes usable per-session
  usage metadata.
- [Token-efficient agent sessions](token-efficiency-plan.md) — _Partial._
  Move AMF from cumulative usage accounting to active usage management:
  provider/model-aware costs, Economy/Balanced/Deep session profiles,
  context-pressure warnings and soft budgets, deliberate
  resume/compact/fresh rotation, bounded cross-provider handoffs,
  token-aware utility inference and caching, removal of the per-edit
  Review Mode note tax, prompt/instruction/output hygiene, and a
  capability recheck/report for fast-moving model, effort, context,
  pricing, CLI, and usage-schema changes. Sequenced from correctness and
  zero-token quick wins through context lifecycle and local efficiency
  analytics.
- [Vim mode](vim-mode-plan.md) — _Partial._ Ranked checklist of vim
  features for the in-house editor (`src/editor.rs`). Tier 1 core editing
  largely shipped; change operators and Tiers 2-3 remain.
- [Remote Control — companion app](remote-control-companion-app-plan.md) —
  _In progress._ Epic 1 (on-demand tokio/axum server skeleton, toggled
  from the dashboard leader menu) has shipped. Monitor and, eventually,
  fully control AMF agent sessions
  (any harness, any feature) from a phone: read-only status/notifications
  first, then answering blocked-agent prompts, then full terminal
  control — over LAN and/or an existing tunnel tool. Client is a Flutter
  native app (iOS + Android) rather than a PWA, paired to AMF via a
  QR-code exchange for a per-device token. A new remote-control
  server (tokio/axum) runs on-demand on its own thread, marshalling all
  App-state access through the existing main-loop channel pattern. Ten
  epics across four priority tiers, with server skeleton, device
  storage, and native-app groundwork startable in parallel from day one.
  Distinct from the shipped per-Claude-session Remote Control below,
  which mirrors to claude.ai/mobile via Anthropic's own infrastructure.
- [Remote Control — server mode](remote-control-server-mode-plan.md) —
  _Backlog._ Spawn new Claude sessions on demand from web/mobile, each
  in its own worktree. Deferred; AMF's role would shift from
  drive-the-agent to provision-and-review.
- [Remote Control — QR code overlay](remote-control-qr-overlay-plan.md) —
  _Backlog._ Render the Remote Control session URL as a scannable QR in
  a TUI overlay. Pays off most with server mode, which prints a stable
  URL.
- [AMF Overlay — desktop overlay](remote-game-overlay-plan.md) —
  _In progress._ Watch and answer agents from a small always-on-top
  Windows window beside a fullscreen game or app. The native app
  (`overlay/`, wry + tao, with show/hide and lock/click-through hotkeys)
  and AMF Remote's compact `?overlay=1` layout are built. A Windows CI
  build and a release asset remain. Records why it isn't an in-game addon,
  an injected overlay or `amf-gui` under WSLg.
- [Expanded keybindings](expanded-keybindings-plan.md) — _Backlog._
  Grow config wizard keybinding support beyond dashboard actions to
  leader commands and other scoped command surfaces.
- [Final review enhancements](final-review-enhancements-plan.md) —
  _Rounds 1–2 shipped; Round 3 partly implemented._ Round 1 follow-ups all landed:
  line-level and multi-line comments, multi-line/markdown feedback and
  notes, on-demand walkthroughs, finish gating, resumable state,
  base-ref selection, file-list filters, review history, re-review
  loop, PR integration, and dispatch-to-a-fresh-harness. A captured
  Round 2 deepens the reviewer workflow: AI co-reviewer first pass,
  suggested-change blocks, severity tags driving the GitHub review
  event, agent-writes-responses-back, resolve/unresolve threads,
  comment re-anchoring, a manual changeset overview, a per-project
  build/test gate, file-level PR comments, and jump-by-hunk / in-diff
  search. Review questions (`Q`) now support read-only repository discovery
  and temporary follow-ups in Final Review and both PR review modes, with
  optional editable inline/general comment conversion. The remaining Round 3
  co-review and workflow enhancements stay in backlog.
- [PR Triage](pr-comment-review-plan.md) — _Shipped._ Triage a
  GitHub PR's comments (inline, review summaries, conversation, bots)
  inside AMF and, per comment, inject a token-minimal fix into the live
  agent session, post an AI-drafted reply, or skip. Token efficiency is
  the core constraint: the TUI fetches/triages with zero agent tokens,
  fix prompts carry only comment + diff hunk + `file:line`, threads are
  cached by head SHA. Split into read-only MVP → fix injection →
  replies/resolution → throughput epics, with a planned Epic E adding an
  AI code review of the diff and a committed `review-memory.md` of common
  findings (bootstrapped from the last N PRs, grown one comment at a time).
  All epics and open questions have now closed — most recently a
  `New feature…` fix target that runs a PR's triage in its own
  worktree-backed feature, with its harness and vibe mode chosen
  independently of the source feature, an explicit `I` step to land
  those commits on the PR, and a cross-project review-memory layer
  (`~/.config/amf/review-memory.md`) that AI review merges on top of each
  repo's own doc, with `g` picking which doc `M` and the bootstrap write to.
  One small backlog item remains: teaching the compact pass (`c`) to prune
  the global doc as well as the project one. A later addition — investigating
  a review comment read-only (`v`) instead of fixing it — shipped in PR #602;
  its deferred polish is tracked in
  [PR Triage — Investigate: follow-ups](pr-triage-investigate-followups-plan.md).
  A follow-on lets the operator attach optional free-form context to the next
  `v` run (`e`): a hypothesis the read-only pass verifies against the PR and
  repo, reviewable in a banner and cleared once consumed (empty box = prior
  behaviour).
- [PR Triage — Investigate: follow-ups](pr-triage-investigate-followups-plan.md)
  — _Backlog._ Ergonomic gaps on the shipped read-only investigation flow:
  offer "Investigation findings" from the `R` reply-kind picker (today it's
  only reachable via the `a` menu); auto-scroll the detail pane to the answer
  when a run finishes; mouse-wheel / `j`-`k` scrolling for the right-side box;
  and a follow-up-thread count on the section header.
- [Screenshot & video review harness](screenshot-review-plan.md) —
  _All epics shipped._ Lets an agent run AMF in an isolated scratch
  instance (private `XDG_CONFIG_HOME`/`XDG_STATE_HOME` + tmux session, no
  Rust changes) and, only when asked, return screenshots proving a
  feature works. A Python + Pillow ANSI→PNG renderer, a tmux driver
  script, scenario/seed examples, and a screenshot skill; GIF on request,
  high-fidelity `vhs` path left as future work.
- [GUI theme contrast and readability](gui-theme-contrast-plan.md) —
  _All 7 epics shipped (#753, #754, #755)._ A
  driver-run WCAG audit of 32 GUI screens across 10 themes, plus a static
  matrix over all 28 catalog themes, found 73 failing elements from six root
  causes. GUI roles are now derived from TUI palettes with a contrast floor
  instead of copied. The built-in palettes, hard-coded colors and opacity
  dimming are tokenized and guarded by tests. xterm corrects contrast in
  every theme. Custom themes report their own low-contrast pairs. Small text
  is at least 11px. The audit is committed as the driver's `audit-contrast`,
  and its final run shows zero non-disabled findings on 36 screens across
  29 themes.
