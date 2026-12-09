# Design Review

Implementation notes for agents and contributors. Source is authoritative
when it disagrees; update this file in the same change. The design and its
phases are in [the plan](../../backlog/design-review-plan.md).

Design Review has two halves. The **Decision Log** (Phase 1, built) has the
agent record the choices a reviewer would question while it works. The
**review room** lays those records out as an agenda, beside the **packet**
(Phase 2, built) that staff models prepare. Phase 3 built the room (agenda,
content, thread, Usage tab), wired it to the packet and added the question
ladder's L0-L2. Phase 4 added refinement: the brief, developer replies,
re-review and approval, the ladder's L3 (ask the developer) and the developer
windows that measure the developer's spend. Round two added new rounds after a
brief, carried items and the delta agenda (see Rounds).

```text
src/design_review/          # pure, no App
├── support.rs   # design_review_supported(), the "unavailable" wording
├── record.rs    # DecisionKind, field caps, DecisionRecord, OutboxLine
├── outbox.rs    # .amf/design-review/outbox.jsonl: append, read_from
└── capture.rs   # `amf decision add` (git-derived head and paths)
src/design_review/agenda.rs # pure: agenda derivation, merge, item states
src/design_review/brief.rs  # pure: labels, brief text, inline-or-file delivery
src/design_review/rounds.rs # pure: round start rule, item carry mapping, delta
src/design_review/usage.rs  # pure: Usage tab aggregation and Markdown copy
src/design_review/capture_cost.rs # pure: estimated capture ledger rows
src/design_review/developer.rs # pure: L3 cost preview and pasted text
src/design_packet/          # pure: staff roles, context builders, input
                            # hash, Mermaid vetting, detectors
src/app/design_review/      # App glue
├── mod.rs           # ingest_design_review_outbox()
├── packet.rs        # prepare_design_review_packet(), poll, status
├── packet_inputs.rs # background git gather, ledger token counts
├── room.rs      # AppMode::DesignReview state, open/close, agenda storage
├── actions.rs   # accept / note / request change / ask, open files
├── presenter.rs # question ladder L1/L2: estimate, confirm, run, fill turn
├── capture_cost.rs # estimated capture rows: worker read, replace, poll
├── usage_tab.rs # ledger reload, grouping, drill-down, copy
├── finish.rs    # `f`: brief + destination + dispatch, or approval
├── developer.rs # question ladder L3 and developer windows (measured spend)
├── replies.rs   # ingest of `amf review reply` lines
├── restart.rs   # `N`: start a new review (archive), merged-PR offer
└── snapshot.rs  # base/head commit, diff fingerprint, changed files
src/handlers/design_review.rs, src/ui/dialogs/design_review.rs  # keys, draw
src/db/design_review.rs     # decisions, outbox offsets, room rows, artifacts,
                            # ledger, project cleanup
src/app/setup.rs            # ensure_design_review_instructions()
```

## Invariants

- **Write-only capture.** The agent records a decision with
  `amf decision add` and never reads a review artifact. The CLI prints
  exactly one line (`Decision <N> recorded`, plus ` (truncated)` when a field was
  cut) and, on error, one line on stderr with a non-zero exit.
- **Outbox, not database, from the agent.** The CLI appends one JSON line to
  `<checkout>/.amf/design-review/outbox.jsonl` with a single `O_APPEND` write
  and never opens `amf.db`, so it works with AMF closed. The directory holds
  its own `*` `.gitignore`, and `.amf/` is AMF-managed in diffs.
- **One owner per outbox.** The outbox is per checkout but decisions belong
  to one feature. `ensure_feature_review_instructions` calls `outbox::bind`
  for an active Design Review feature before its agent starts; it records the
  feature id in `.amf/design-review/owner` and, when another feature (or
  nobody) owned the outbox, deletes it first, so the CLI numbers from Decision 1
  again. Ingest skips an outbox the feature does not own. Two Design Review
  features on one checkout therefore take turns: lines the previous owner
  wrote after its last ingest are dropped when the other binds.
- **Truncate, never reject.** Caps live in `record.rs`: title 80 chars, why
  400, rejected 3 × 160 (extras dropped), ask 200, paths 40. Text is cut on a
  char boundary and ends in `…`.
- **Detectors read code, not diff markers.** `DiffLine::text` from
  `parse_unified_diff` keeps its ` `/`+`/`-` marker; `detectors::code`
  strips it before any detector looks at a line.
- **Paths are per decision.** Each record carries a capture-only `dirty` map
  (path to `git hash-object` blob id or `deleted`, 200 entries, not stored in
  the DB). A later record lists files committed in `prev_head..HEAD` unless
  they were dirty with that same blob, plus dirty files whose blob differs
  from the previous snapshot. The first record uses the merge-base. Path
  lists come from `-z` output, so non-ASCII names are not quoted, and blob
  ids are batched (`ls-tree` with literal pathspecs, `hash-object
  --stdin-paths`), so git runs a fixed number of times per record.
- **Idempotent ingest by uid.** `App::ingest_design_review_outbox` reads
  complete lines from the stored cursor and inserts with `INSERT OR IGNORE`
  on `uid`. The cursor is a byte offset plus the SHA-256 of up to 4 KiB
  before it (`OutboxCursor`); when those bytes changed or the file is
  shorter, the outbox was replaced and reading restarts at 0. A trailing
  partial line waits for the next read; a malformed line is logged
  (`design-review`) and skipped. The cursor is not advanced when an insert
  fails, so the next turn retries.
- **Ingest triggers.** At agent turn end (`stop`, `thinking-stop`,
  `input-request`), beside Review Mode's note archiving in
  `notifications.rs`, only for features with `design_review` on. The review
  room must call it again on open, which also covers harnesses without
  turn-end hooks.
- **Bounded always-on text.** `DESIGN_REVIEW_BLOCK` in `setup.rs`, markers
  included, is at most 640 bytes (test). It is written between
  `AMF:design-review` markers, listed in `MANAGED_BLOCKS`, and stripped when
  the mode is off or unsupported.
- **One gate.** `design_review_supported(agent, containerized)` is true only
  for Claude in a non-containerized project. Every surface asks it, and
  `design_review_unavailable_reason` returns the wording to show
  (`DESIGN_REVIEW_CLAUDE_ONLY`, `DESIGN_REVIEW_CONTAINER_UNAVAILABLE`).
  Container projects are gated off because the sandbox image does not ship
  `amf`.
- **One review mode per feature.** `Feature::set_design_review` and
  `Feature::set_review_mode` clear the other flag. Injection writes Review
  Mode's notes block only when `Feature::review_notes_enabled()`, so Design
  Review wins if both are set. Every call site goes through
  `ensure_feature_review_instructions`.
- **Where the mode is offered.** Every surface shows the Claude-only limit
  instead of a toggle that does nothing:
  - The TUI New Feature form has a last row, `[ ] design review (Claude only
    for now)` (`mode_max_focus()`: 7 on Claude, 5 elsewhere). For another
    harness or a container project the row reads `Design Review: <reason>`
    and cannot be toggled; changing to an unsupported harness unchecks it.
    `CreateFeatureState::toggle_review` / `toggle_design_review` keep the two
    modes exclusive. The compact companion setup (`FeatureSetupState`, PR
    Triage, Final Review, issue fixer) has the same row.
  - Presets resolve through `resolve_preset_review` on every TUI surface (the
    New Feature dialog and the compact companion setup), and the GUI form
    mirrors it: Review Mode wins when a preset sets both, and
    `design_review: true` on an unsupported harness or container project is
    dropped. Either way a warning toast (GUI: inline notice) says so.
  - The GUI New Feature form has a disabled "Design review" switch for any
    harness but Claude (`creationCopy.ts` mirrors the wording). Container
    projects are refused by the server, not pre-checked in the form.
  - Automation `design_review` is refused with an error (nothing created) on
    an unsupported harness, in a container project, or together with
    `review`.
  - `App::effective_design_review` is the one place a creation path turns a
    request into a stored flag (`finish_feature_launch`, hook-pending upsert,
    fork, companion registration), so an unsupported feature is never stored
    with the flag on and never gets the instruction block.
  - `change_feature_harness` (TUI and GUI) clears the flag when the new
    harness is unsupported and toasts "Design Review turned off: <reason>",
    with the reason from `design_review_unavailable_reason`.
  - Batch creation and the GUI's TODO/issue forms do not offer it yet.
- **Decisions are project memory.** The tables have no FK to `projects` or
  `features`, since the store's full-replace save would cascade them away.
  Deleting a feature keeps its decisions. Deleting a project removes every
  Design Review row (`AmfDb::delete_design_review_for_project`).

## Packet

`App::prepare_design_review_packet(pi, fi, round)` is the room's entry; the
room reads progress from `design_review_packet_status(feature_id)` and each
section with `AmfDb::latest_design_review_artifact(feature_id, section)`.

- **Section keys** are `token_cost::ledger::Task` strings: `brief`,
  `architecture`, `key-flow`, `fit`, `unexplained`, `plan-drift`. Every
  artifact's `format` is `markdown`. A diagram section stores exactly one
  fenced ```` ```mermaid ```` block (source, never rendered text, without the
  model's trailing prose); its list fallback is plain Markdown.
- **Off the UI thread.** Preparation ingests the outbox, reads decisions
  (not `superseded`) on the UI thread, then gathers on a worker thread:
  `diff::load_snapshot` against the resolved base, commit subjects since it,
  `git ls-tree -d` of the base at the root and `src/` (for the new-module
  detector) and up to 48 KiB of `AMF_PLAN.md`. `poll_design_review_bg` in
  `cli.rs` collects it and every staff result.
- **Cache by input hash, template included.** Each section's key is
  `design_packet::context::input_hash` over the built context, the resolved
  template text (so a feature, project or global override invalidates only
  its section), the renderer limits and the staff harness, model and
  reasoning. A stored artifact with that hash is reused; nothing runs.
  Renaming `d4` to `Decision 4` in the decision lines changed every context
  once, so artifacts cached before that change were a one-time miss.
- **One ledger row per call.** Every staff call, each diagram attempt and
  every failed or stale call, writes one `design_review_usage` row: phase
  `prepare`, task = section, agent = role, the harness, model and reasoning
  that ran (a level the harness cannot express is recorded empty), round,
  duration. Staff runs use `HeadlessRunner::run_with_usage` (the same tool
  policy as `run`/`run_read_only`, in the structured event mode), so
  reported usage is `measured`: Claude's input excludes its cache reads,
  which go to `cache_read`; Codex's cached share is taken out of input.
  Cache writes are not parsed and stay unavailable. Only a run that reports
  nothing is `estimated` at bytes/4 of prompt and reply. A failed call has
  every count unavailable. A cache hit
  writes a `LedgerRow::cache_hit` row whose `saved_usd` is the cost of the
  row that produced the artifact (`usage_id`), or empty when unknown.
- **Staff runs.** Roles resolve through `design_packet::staff::resolve`
  from `AppConfig::design_review`; no model for the harness marks the
  section `Skipped`. Cartographer sections (`architecture`, `key-flow`,
  `fit`) run read-only, scribe sections run restricted with no tools.
  Each run is a thread; `HeadlessRunner` holds a
  headless lease for it. At most `MAX_PARALLEL_RUNS` (3) run at once, fewer
  when the agent concurrency limit, less harness sessions and other
  headless runs, leaves less room, but never fewer than one. A prompt over
  its role's input cap (only possible with an override) fails the section.
- **Plan drift** waits for the brief (cached or new) and is built from it;
  without `AMF_PLAN.md` it is `Skipped`, and it fails when the brief does.
- **Diagram retry policy.** A diagram reply that fails `diagram::check` is
  retried once with `diagram::retry_prompt`; `diagram::accept` then keeps
  valid source or falls back to a list. A harness error on the first
  attempt fails the section; on the retry, the first reply decides.
- **Stale results are dropped.** One packet is active at a time, with a
  request id. Preparing again (any round or feature) or
  `cancel_design_review_packet` supersedes it; a result with another id
  still writes its ledger row (the spend happened) but never becomes an
  artifact or changes the status. Closing the review room cancels.
  Superseded runs are not killed; they finish and release their leases.
- **Failures** log `log_warn("design-review", ..)`, leave
  `SectionState::Failed(reason)` and no artifact, so the next preparation
  retries them.
- **Tests** install a fake runner with
  `PacketRuntime::set_runner_for_test`; the default runner refuses under
  `cfg(test)`, so no test can launch a paid harness.

## Persistence

`MIGRATION_049` adds `features.design_review` and every table the later
phases need: `design_decisions`, `design_review_rounds`,
`design_review_items`, `design_review_turns`, `design_review_artifacts`,
`design_review_usage` (the token ledger) and
`design_review_outbox_offsets`. `MIGRATION_050` adds the cursor's
`tail_sha256`; a NULL fingerprint re-reads the outbox from 0. `MIGRATION_051`
adds `design_review_windows` (see Developer windows); it has no FK either and
is removed with the project like the other tables. `MIGRATION_052` adds
`design_review_items.carried_from` and `carried_as` (see Rounds); the shared
reversal drops the items table, so it needs no line of its own. Each table
carries `project_id` for cleanup. Ledger token counts are nullable: absent
means unavailable, not zero. The ledger is append-only except estimated
capture rows, which a recompute replaces (see Capture estimates).

## Review room

`AppMode::DesignReview(Box<DesignReviewRoom>)`, opened with leader `y` from a
session view (`Ctrl+Space`, `y`). `y` was the only unused letter in the leader
menu that was not a scroll key (`j`/`k`) and not a Learning/diff key; the
menu entry is in `ui/pane.rs` and the handler is in `handlers/view.rs`. Esc
or `q` returns to the session view. The room creates no session row.

- **Open gate.** `open_design_review` asks the one gate
  (`design_review_unavailable_reason`) and toasts `Design Review is <reason>`;
  a feature without the flag toasts `Design Review is off for this feature`;
  no database also refuses. Nothing is created on a refusal.
- **Open sequence.** Leader `y` runs the gate, then reads the git snapshot
  (`load_room_snapshot`) on a background thread; `poll_design_review_opening`
  opens the room when it arrives, and only if the reviewer is still viewing
  that feature. Opening then ingests the outbox, finds or creates
  round 1 (`design_review_rounds`: base and head commit, diff fingerprint),
  calls `request_design_review_packet(pi, fi, round)`, which converts the
  round to `u32` (an out-of-range round logs and prepares nothing) and calls
  `prepare_design_review_packet`, then derives and stores the agenda. The
  room keeps the snapshot for re-deriving the agenda and for the presenter.
- **Agenda derivation is pure** (`agenda::derive_agenda`): brief,
  architecture, key flow, fit, each non-superseded decision (`Decision <seq>: <title>`),
  the `unexplained` artifact (only when stored), each uncovered detector hit,
  each decision's `--ask` (`Decision <seq> asks: <ask>`), plan drift. Items are matched on
  reopen by `(kind, ref_key)` (section key, decision uid, `<detector>:<path>`)
  in `merge_agenda`: a match keeps id, state and thread and takes the new
  position, title and paths; a new item is `pending`; an item the inputs no
  longer produce stays, after the derived ones, marked `Retired` ("off
  agenda"). The whole agenda is written in one transaction
  (`AmfDb::design_review_transaction`), so a failed open leaves the stored
  order as it was.
- **Staleness** (`agenda::Staleness`, stored in `design_review_items.stale` as
  0 current, 1 possibly stale, 2 retired). Retired and possibly stale have
  separate tags and banners.
- **Possibly stale** is a decision item whose recorded paths have all left the
  current diff (`possibly_stale`). It is unknown (false) without a loadable
  diff and for a decision with no paths.
- **States** (`ItemState`, stored as text in `design_review_items.state`):
  `pending`, `question-open`, `change-requested`, `re-review`, `accepted`.
  `agenda::transition` is the one table: accept and note from pending or
  re-review go to accepted, request change goes to change-requested, ask goes
  to question-open and the answer (`Answered { back_to }`) returns it to the
  state it was asked from, pending or re-review; the caller keeps that state
  while the question is open. `DeveloperReplied` takes change-requested to
  re-review (for `done` and for `pushback` alike); from re-review the
  reviewer accepts (accepted) or requests a change again (change-requested).
  Change-requested accepts no reviewer action, since it waits on the
  developer, and accepted accepts none. Every action writes the database
  first, as one transaction; the room's copy changes only after the commit.
  The room resumes at the first item that `awaits_reviewer` (pending or
  re-review).
- **Threads** are `design_review_turns` (`reviewer`, `record`, `presenter`;
  the developer role is Phase 4). Note, request-change and ask text is a
  reviewer turn.
- **Ask answers at L0** (`actions::answer_question`): it quotes the decision's
  stored why and rejected options as a `record` turn at level `L0`, or says no
  decision is recorded. The presenter levels are below.
- **Content** is Markdown through the shared renderer with Mermaid: a packet
  section shows the newest `design_review_artifacts` row for its key by id
  (`latest_design_review_artifact`) and, when there is none, "Not prepared
  yet" with its packet state: being prepared, failed with the reason, or
  skipped with the reason. A decision, ask or detector hit is rendered from
  its record. Content and thread are re-read on every selection.
- **Agenda list.** A decision or ask row shows only its name (`Decision 1`,
  `Decision 1 asks`; `agenda::list_label`); the full title is in the content
  box's title and body. The agenda box is as wide as its widest row, between
  22 columns and a third of the room, counting the folded
  `▸ N accepted earlier (z)` row; longer rows (detector hits) truncate.
- **Box focus.** The Agenda tab's three boxes (agenda, content, thread) take
  focus (`room.focus`, `RoomPane`; the PR workspace's colours: warning
  border and bold warning title, muted border otherwise); `h`/`l` move it,
  wrapping. `j`/`k`/Up/Down act on the focused box: the agenda moves its
  selection, content scrolls a line, the thread scrolls a line (`k` towards
  older turns). `Ctrl+D`/`Ctrl+U` and PgDn/PgUp page the focused box (the
  content when the agenda is focused); `[`/`]` scroll the thread from any
  box. Item actions (`a`, `n`, `c`, `s`, `1`–`3`, `o`) always apply to the
  selected item, whatever has focus. Left/Right and `H`/`L` pan diagrams.
- **Diagram layout.** The architecture template asks for a top-down
  flowchart with connected parts. The renderer also favors vertical layouts
  for every flowchart (see `docs/mermaid-mvp.md`): disconnected parts stack.
- **Packet in the room.** Closing the room calls
  `cancel_design_review_packet` (runs in flight still reach the ledger).
  `poll_design_review_bg` ends with `design_review_sync_packet`, which copies
  `design_review_packet_status` into `room.packet` (the renderer reads only
  that copy, never the runtime or the database). When a section changes
  state, the selected item reloads if it is that section, so an arriving
  artifact replaces "Not prepared yet"; an `unexplained` section turning
  Done or Cached re-derives and stores the agenda, keeping the selection by
  item id, so its item appears. Returning from the diff viewer syncs too.
  Section items carry a suffix while not ready: ` preparing…`, ` failed`,
  ` skipped` (`room::section_badge`).
- **Open files** (`o`/Enter) opens the ordinary diff viewer on the item's first
  path (`DiffViewerState::focus_path`, which also matches a directory) with
  `return_to` set to the room, so closing the viewer lands back in it.
- **Question ladder L1/L2** (`presenter.rs`). From an item whose thread has
  an answered question (`latest_question`: the last reviewer turn followed by
  a turn with a level, so notes and change requests are never escalated),
  `1` escalates it to the presenter with no tools (L1,
  `design_review.presenter`, 8K cap) and `2` to its read-only deep dive (L2,
  `design_review.presenter_deep`, 24K seed). `1` and `2` were free in the
  room. The prompt is built first: `design_packet::context::presenter_context`
  budgets the question, item title, decision record (or "No decision is
  recorded"), the other decisions' titles, the item's own packet section (the
  brief for non-section items) and the item's linked hunks from the room's
  snapshot, in that priority. The footer then shows
  `estimate_line`: level, model, harness, tools, prompt tokens, an assumed
  reply (600 L1, 1,000 L2) and the estimated dollars at the presenter
  model's `token_cost` rates (`price assumed` for an unknown model, `plus
  what it reads` for L2). `y` or Enter launches; Esc, `n` or `q` drops it;
  other keys wait. No presenter model, an over-cap prompt (only with an
  override), no question or an answer already pending refuse with a toast.
- **Presenter runs reuse the packet's machinery.** `packet::spawn_staff_run`
  (shared with section runs) runs the call through `PacketRuntime`'s runner,
  so the same `HeadlessRunner::run_with_usage` and headless lease apply and
  tests use the same fake; results come back on the runtime's presenter
  channel and `pending()` counts them, so `cli.rs` keeps polling. Each run
  takes a request id from the packet counter. Launching writes a `presenter`
  turn at its level with `status = 'pending'`; the outcome writes one ledger
  row (`staff_usage_row`: phase `discuss`, task `question-L1`/`question-L2`,
  agent `presenter`, item = agenda item id, the room's round) and fills the
  turn (`complete_design_review_turn`) with `done` and an attribution line
  ("Answered by the presenter (model on harness, tools), not the
  developer."), or `failed` and a one-line reason of at most 160 chars, and
  the row's `usage_id`. Presenter runs are not tied to the active packet:
  the answer is stored after the room closes (it was paid for). It is
  dropped, its turn left pending, only when the item no longer exists; the
  ledger row is written either way. `PacketRuntime::presenter_turns` holds
  the turn ids in flight in this process: only those block a new
  escalation. Opening the room marks the feature's other pending presenter
  turns `failed` ("AMF stopped before the answer arrived"), since a run
  does not survive AMF exiting. A late answer from another AMF process
  still overwrites the turn by id. Launching moves the thread to its end;
  an arriving answer keeps the reviewer's scroll position. A room round
  out of `u32` range logs and launches nothing. Both templates tell the
  model to write "not recorded" rather than invent a motive.
- **Question ladder L3, ask the developer** (`app/design_review/developer.rs`,
  pure parts in `design_review/developer.rs`). The developer is the feature's
  own live agent session, resolved as the brief's `live` destination does
  (`fix_session_index(.., ExistingLive, ..)`); its tmux window, AMF session id
  and `claude_session_id` come from there.
  - **Keys.** `3` marks the selected item for the room's developer batch
    (`DesignReviewRoom::developer_batch`, in memory, at most 10, cleared on
    close and after a send); the agenda shows ` → dev` on marked rows. `D`
    prices and confirms the batch, or just the selected item when the batch is
    empty. `y`/Enter sends, Esc/`n`/`q` drops, other keys wait.
  - **Refusals** (warning toast, nothing written): approved room; no answered
    question on the item (`latest_question`); a pending developer L3 turn on
    the item; an eleventh item; no live session at `D` or at send ("The
    developer's session is not running. Start it, or leave the question for the
    brief (f)").
  - **Preview.** The transcript paths are resolved on the UI thread
    (`claude_usage::session_paths`) and `read_window` runs on a worker
    (`DeveloperRuntime`, a request id per result; Esc, a new `D` or closing the
    room drops a stale one; `PacketRuntime::pending` counts it, so `cli.rs`
    keeps polling). `estimate_developer_ask` takes the latest main-thread
    entry (subagents ignored): context = input + cache read + cache writes,
    warm when under 5 minutes old (60 when it wrote a 1-hour cache). Warm is
    priced as `cache_read = context`, cold as a cache write of the context (1h
    rate if that is what it used), both with the pasted prompt as input and 800
    reply tokens, through `price` and `lookup_with`, so long-prompt tiers
    apply. No transcript is "cost unknown" and still sendable; an unknown model
    adds "(price assumed)".
  - **Labels** use `brief::assign_labels`, the rule `build_brief` uses: an
    item's `Q<n>` label is kept, the others take the lowest numbers no other
    item of the round holds.
  - **Send** (one `design_review_transaction`): labels; `Ask` transition when
    valid (an item already `question-open` stays); one `developer` turn per
    item at level `L3`, status `pending`; the window row. Then `paste_text` and
    `Enter`, always submitted (the reviewer confirmed a priced send);
    `AwaitingReviewFix` is not registered, since this is not a fix. A paste
    failure closes the window `not-sent`, fails its turns and returns each
    item to the state it had before the send, in one transaction; the labels
    stay. The text is always inline (10 questions of
    400 chars at most). Replies are ordinary `amf review reply Q<n> --answer`
    lines (no change to ingest): the answer becomes a `review` decision and
    the item returns to pending.
- **Usage tab** (`Tab` or `u`): aggregation is pure
  (`design_review::usage`). Groupings cycle with `g` (phase, task, agent,
  model, item, round). The item grouping keys on the agenda item id; the
  column shows the item's title (`item_label`) when the item is in the open
  round, else its id, so items sharing a title stay separate rows. `In` is
  input plus cache read plus cache write; `Eff` is shown only for a group
  with one model (`-` otherwise, and never for the total);
  `~` marks estimated rows, `*` an assumed price, `-` an unavailable figure.
  The footer is `Premium $x · Staff $y · Saved by cache $z (n sections
  reused)`, premium being agent `developer`. Enter opens a group's calls, `y`
  copies the table as Markdown. The header shows the feature's dollar total
  (`—` when the ledger has none). The Usage tab prices each call at its own
  model's rate, so it is the accurate figure and may disagree with the sidebar
  (#863); help and the tab say so.

## Refinement (Phase 4)

- **Finish (`f`).** Items in `change-requested` and `question-open` (off-agenda
  items excepted) make the brief; the verdict is `changes-requested`. With
  none and every item accepted, `f` confirms approval instead. Undecided
  (pending or re-review) items with nothing to send refuse with a toast.
- **Labels.** `brief::build_brief` numbers changes `C1..` and questions
  `Q1..` in agenda order and keeps a label an item already carries, so
  a second finish of the same round does not renumber. Labels held by the
  round's items outside the brief (accepted, in re-review) are reserved, so a
  new item never takes one and a reply's label names one item. They are
  stored in `design_review_items.label`, which also holds the agenda's `d4`
  and `d4?` labels.
  `merge_agenda` keeps a stored `C<n>`/`Q<n>` label across re-derivation
  (`brief::is_review_label`); nothing reads the stored `d<n>` value (an
  internal key, never shown), since the brief derives its tag from the
  item's decision. Every shown form uses the whole word (`Decision 4`),
  including the content pane headings and the L0 answer.
- **Brief shape** is plan section 5: a counts line, one line per item
  (`C1 [Decision 4: <title>] <request>`, `C2 [unexplained: <summary>] ...`,
  `Q1 [Decision 7] <question>`; the request is the item's newest reviewer
  turn, on one line), then the reply instructions and the supersedes line
  (`--supersedes 4 (the number of the decision it replaces)`). Under
  2_000 estimated tokens (`estimate_tokens_from_bytes`, so 7_996 bytes is
  inline and 8_000 is not) the text is pasted; otherwise it is written to
  `<workdir>/.amf/design-review/round-N.md` (beside the outbox, so the same
  `*` `.gitignore` covers it) and the paste is the counts line plus an
  absolute path to read.
- **Dispatch reuses Final Review.** The room builds the destination rows with
  `App::review_destination_rows` (extracted from
  `open_review_destination_picker`, minus the new-feature row, whose setup is a
  diff-viewer overlay) and pastes through `dispatch_review_feedback`, which
  gained a `prompt_override` (and `ReviewHarnessPickState::prompt`, for the
  "no dedicated session yet" harness pick). Routing, the submit setting
  (`final_review_submit_prompt`) and the "fixes ready" watch are Final
  Review's. Confirmation comes first; the labels, brief, destination
  (`live`, `dedicated:<harness>`, `feature:<id>`), verdict and `finished_at` are
  stored in one transaction before the paste, and a brief-file write failure
  aborts before anything is stored. The dispatch returns to the session view.
- **Rounds** are described in their own section below. Until the start rule
  below holds, finishing again on the same round overwrites its brief and
  keeps the labels.
- **`amf review reply <LABEL> (--done|--pushback|--answer) <text>`** appends
  `{"type":"reply","uid","label","kind","text","session_id","ts"}` to the
  outbox, never opens `amf.db`, prints `C1 reply recorded` (plus
  ` (truncated)` over 400 chars) or one error line with a non-zero exit (not
  `C<n>`/`Q<n>`, or a kind that does not fit the label). The CLI does not know
  the round, so the line carries none. `decision_add` counts decisions only, so
  replies never shift decision numbers, and an outbox of decisions alone still
  parses.
- **Reply ingest** (`replies::apply_reply`, one transaction per reply) finds the
  item by label in the newest round that has it, stores
  `reply_kind`/`reply`, appends a `developer` turn whose id is the reply's
  uid (that is the idempotency check: a re-read is a no-op, even after the
  reviewer has moved the item on) and moves the item per the state machine.
  An `answer` also inserts a decision with `source = 'review'`, kind
  `tradeoff`, title the reviewer's question (80 chars), why the answer, uid
  `review:<reply uid>`, `seq = 0` (the CLI numbers decisions from the outbox, so
  the review's records stay out of that sequence), and returns the question
  to pending. `derive_agenda` skips `review`-source decisions: they are memory,
  not review items. An unknown label, a kind that does not fit it, or a
  reply whose item's round is already approved is logged and skipped, so an
  approved review stays read-only.
- **Supersedes.** Ingest marks the agent decision numbered by a later record's
  `supersedes` (`4`, `d4`, `D4`, `Decision 4`, `decision-4`; parsed
  case-insensitively by `record::parse_decision_ref`, below the record's own
  `seq`) as
  `superseded`; the next agenda derivation retires its item.
- **Approval** sets the round's verdict `approved` and `finished_at` and marks
  every `open` decision of the feature `accepted` (superseded ones are left),
  in one transaction. The header shows the verdict; an approved room is
  read-only (accept, note, change, ask and finish refuse with a toast) when it
  is reopened. Decisions stay in `amf.db` as project memory.
- **Still open:** ADR export. An accepted item that names no paths (the
  brief, a section) is never reopened by a new round, since there is nothing
  to compare against `changed_since`.

## Rounds

Pure rules live in `src/design_review/rounds.rs`; `room.rs` applies them.

- **Start rule.** Opening the room looks at the feature's latest round `R`,
  after the outbox was ingested (so a reply in it counts). A verdict of
  `approved` or none reopens `R` (an approved round stays read-only). A
  `changes-requested` round starts round `R+1` when the snapshot's diff
  fingerprint differs from `R`'s (a snapshot without a fingerprint never
  counts) or a developer reply turn (role `developer`, no level) on `R`'s
  items is at or after `R.finished_at`; both timestamp formats parse. Otherwise
  `R` reopens as before, and finishing it again overwrites its brief. The new
  row takes its base commit, head commit and fingerprint from the snapshot
  and has no verdict. A changes-requested finish overwrites the round's head
  commit and fingerprint with those of the room's snapshot (what the reviewer
  last opened on; a `None` keeps the stored value), so work the developer did
  while the round was under review is not taken for a change since.
- **`changed_since`.** The background snapshot load (never the UI thread) is
  given `R.head_commit` when `R` is `changes-requested` and runs
  `git diff --name-only -z --no-renames <head>` (working tree against that
  commit, so uncommitted edits count, and a rename lists both paths) plus
  `git ls-files --others --exclude-standard --full-name -z` (untracked files,
  which `git diff` never lists). The path list is
  `RoomSnapshot::changed_since`; it is `None` with no previous head, an
  unreachable commit or a git failure. `None` means unknown: accepted items
  stay accepted, and the open logs the reason at info. The comparison is with
  a commit, so uncommitted or untracked files the reviewer already saw count
  as changed: it errs toward reopening.
- **Carry mapping** (`rounds::carry_state`), in one transaction with the round
  insert. Every item of `R` whose stale flag is not `Retired` is copied with a
  new id and the same kind, ref key, label, title, paths, reply and stale
  flag, `carried_from` = its id in `R`. `accepted` stays accepted, or becomes
  `pending` when a path intersects `changed_since`; every other state is
  unchanged. `carried_as` records `accepted` or `reopened` for those, NULL
  otherwise. `derive_and_store_agenda` then runs on the new round, so new
  decisions are new pending items (`carried_from` NULL) and superseded ones
  retire. Labels carry, so `amf review reply C1` after round `R+1` starts
  lands on the newest round holding `C1`, and the brief's label reservation
  still sees them.
- **Thread chain.** `AmfDb::design_review_thread` follows `carried_from`
  (at most 50 hops, never an item twice) and returns the ancestors' turns
  first, with each item's round number. The room keeps both
  (`turns`, `turn_rounds`); the thread draws `── round N ──` where the round
  changes. Writes still go to the current item. Only the item's own turns
  count as a pending developer turn or as its latest question
  (`presenter::latest_question` pairs a reviewer turn with the ladder answer
  after it only within one item), so an unanswered L3 ask on an ancestor
  never blocks the carried item and an earlier round's question is never
  escalated against the new diff.
- **Delta agenda.** In round 2 and later, items with `carried_as = accepted`
  collapse behind one unselectable summary row
  (`▸ N accepted earlier (z)`). `z` toggles them
  (`▾ ...`); the state is in memory and defaults to collapsed.
  Navigation and the resume point skip hidden items, and collapsing moves a
  selection that would disappear. Rows carry `new` (`carried_from` NULL) or
  `reopened` (arrived reopened and still pending). An item the reviewer
  accepts in the round stays listed, and an action that hides the selected
  row moves the selection. The header adds
  `(since round N-1: X new, Y reopened, Z replied)`; replied counts items
  that are not retired with a developer reply since the previous round
  finished. Round 1 draws none of this.
- **Packet reuse.** Prompts are unchanged. Sections are cached per feature by
  input hash, so round `R+1` regenerates only sections whose inputs changed;
  `cache_hit_writes_a_zero_spend_row_and_launches_nothing` (preparing round 2
  with unchanged inputs makes no staff run) pins this.

## New review

`app/design_review/restart.rs`. For a feature that goes on after its work
is merged: the next piece of work gets a fresh agenda.

- **`N` starts a new review**, from any round (approved rooms too), after a
  footer confirm (`y`/Enter starts, Esc/`n`/`q` keeps). The confirm stops
  the packet (no new runs start). While anything is in flight
  (`PacketRuntime::pending`: staff runs, presenter answers, developer
  windows, capture recompute) the room waits (`room.restart_waiting`, footer
  `Starting a new review once the calls in flight finish…`; Esc/`q` keeps
  the review and prepares the packet again), so every ledger row, answer and
  window lands in the review it was made for. `poll_design_review_bg` starts
  the restart once nothing is pending (`design_review_restart_if_idle`).
  The restart moves the outbox aside in one rename
  (`outbox::set_aside`, `outbox.restarting.jsonl`; the owner file stays, so
  the CLI's next line starts a fresh outbox numbered from Decision 1 and no
  line can fall between ingest and reset), ingests the aside file with the
  stored cursor, archives, inserts round 1 with base and head at the current
  HEAD, removes the aside file, then closes the room and reopens it through
  the ordinary background open. When the outbox cannot be moved or the
  archive fails, the outbox is restored (unless the CLI already began a new
  one) and the room stays open on the current review with an error toast; a
  missing database refuses at the confirm.
- **Archive, never delete.** `archive_review` moves every row of the feature
  in the Design Review tables, ledger and developer windows included, to
  `<feature_id>~archived~<tag>~<timestamp>` in one transaction; open windows
  are closed first (`review-restarted`) and the outbox cursor is dropped.
  Every per-feature query then skips them, and the project id is untouched,
  so project deletion still removes them. `tag` is `pr<N>` when the review
  was archived for merged PR `N`, otherwise `manual`. No migration: the
  archive key is the only marker. Ingest cannot bring archived decisions
  back, since their uids stay in the table.
- **Spend across reviews.** The Usage table lists the current review's
  calls. `archived_spend` counts archived reviews (distinct archive keys
  among rounds and ledger rows, so a review archived without a round still
  counts) and sums their ledger cost into `room.usage.earlier`
  (`usage::EarlierSpend`). With at least one, the header shows
  `<this> this review · <all> all reviews` (`usage::header_totals`) and the
  Usage tab adds `This review · Earlier reviews (N) · All reviews`
  (`usage::review_totals_line`), also when the new review has no calls yet.
- **Fresh base.** A feature with an archived review uses its round 1
  `base_commit` (`design_review_fresh_base`) for the room snapshot and the
  packet gather. A squash merge leaves the branch's merge-base where it was,
  so the automatic base would still show the merged work.
  `snapshot::effective_base` uses the stored commit only while it is an
  ancestor of HEAD and the automatic base is an ancestor of it; after a
  rewrite, or once the default branch is merged in past it, the automatic
  base applies.
- **Merged-PR offer.** On open, `design_review_merged_offer` sets
  `room.merged_pr` when the feature's terminal PR
  (`terminal_pr_for_feature`) is merged, no review was archived with
  `pr<N>`, and round 1 began before the merge (`began_before_merge`;
  unparseable times offer). The Agenda tab then shows a one-line banner
  (`PR #N is merged. N starts a new review…`). It is not modal and asks
  nothing of the agent: the decision log stays write-only. `N` without the
  banner still tags `pr<N>` when the offer applies.
- **Limit.** The first decision recorded after a restart takes its paths
  from the merge-base (capture does not know the fresh base), so it may list
  already-merged files.

## Capture estimates

The agent's capture work is not measurable per turn, so its cost is
estimated (`design_review::capture_cost`, pure; glue in
`app/design_review/capture_cost.rs`). Rows have phase `capture`, agent
`developer`, provenance `estimated`, the round open at the call's time (see
**Round** below) and no agenda item.

- **Source.** Main-session Claude transcript entries (`!from_subagent`) at or
  after `feature.created_at`, from every Claude session id AMF knows for the
  feature: each session's current `claude_session_id` plus every id stored on
  its `design_review_windows` (open or closed), deduplicated and resolved with
  `session_paths` against the directory the transcript is filed under: the
  feature's `workdir` for a session's current id, the window's own `workdir`
  for a window's ids. The project's transcript directory is not scanned, since
  AMF's headless staff runs may write there. Subagent entries are excluded,
  because the instruction is not in a subagent's context. The mode can be set
  only at feature creation, so the instruction has been in `CLAUDE.local.md`
  since `created_at`, which is the start of the span.
- **`instruction-carry`.** `estimate_tokens_from_bytes(DESIGN_REVIEW_BLOCK)`
  tokens ride in every call's prompt. Each call is priced as cache reads at
  its own model when it read cache itself, else as input.
- **`decision-record`.** For each agent-source decision (`source = 'agent'`,
  any status): its record bytes (command overhead, kind, title, why, rejected,
  ask, paths as stored) / 4 are written as output at the model of the last
  call at or before its `created_at` (the first call's model when none), and
  carried by every later call, priced like the instruction.
- **Round.** A call belongs to the newest `design_review_rounds` row created
  at or before it; calls before round 1 belong to round 1. A record's write
  goes to the round of its `created_at`, each carry to the carrying call's
  round. Rows therefore keep their round across recomputes: a new round never
  absorbs an earlier round's spend.
- **One row per round and model.** Counts of a model's calls in a round are
  summed into one row with `started_at` the first such call, so the Usage
  tab's call count for a capture group is the number of (round, model) pairs,
  not of API calls.
- **No calls, no rows.** Without a transcript the Usage tab shows no capture
  rows.
- **Replaced on recompute.** The ledger's one exception to append-only:
  `AmfDb::replace_design_review_capture_rows` deletes the feature's rows with
  phase `capture` and provenance `estimated`, then inserts the new ones, in
  one transaction. Measured rows and every other phase are untouched.
- **When.** On room open and on the Usage tab's `r`, for a feature with the
  mode on and a Claude agent. Paths, decisions and the instruction length are
  gathered on the UI thread; the transcripts are read and the rows computed on
  a worker (`CaptureRuntime`, counted by `PacketRuntime::pending`). Results
  carry a request id and only the latest is written, and only while the
  feature still exists (the ledger has no foreign key); the poll reloads the
  Usage tab when the room is open on that feature. A failed write logs a
  warning and shows nothing.

## Developer windows

The developer is the user's own session, so its spend is read from its
transcript, never estimated. A window (`design_review_windows`,
`MIGRATION_051`) is a span of that session: phase/task (`discuss`/`question-L3`
or `refine`/`refinement`), the labels it asked about, the pending turn ids
(L3), the AMF session id, the Claude session ids seen, the workdir and RFC3339
UTC start, close time and reason.

- **Open.** An L3 send, or a refinement brief sent to `live` or
  `feature:<id>` (resolved with `fix_session_index` on that feature, after
  the verdict commits and before the dispatch). A failure to store it logs a
  warning and never blocks the dispatch. A refinement window supersedes
  nothing until the brief reaches an existing agent window
  (`dispatch_review_feedback` returns whether it did); otherwise it closes
  `not-sent`. A new window supersedes every open one on the same AMF
  session, whichever feature opened it: the check reads the feature's own
  windows plus every open window on their sessions
  (`open_design_review_windows_for_session`), and closes another feature's
  window only as superseded. The L3 window's agenda item is set when it
  asked one item, NULL for a batch; a refinement window's is NULL. Its
  `project_id` is the batch items' own.
- **Close** (`App::check_design_review_windows`, `developer.rs`):
  - `replied`: every label has a developer reply on its item (role
    `developer`, level NULL, created since the window opened). Checked only at
    agent turn end, right after the outbox ingest in
    `notifications::after_agent_turn`. The span ends at that moment.
  - `expired`: still open 24 hours after it started; checked at turn end and
    when the room opens. The span ends at start + 24 h.
  - `superseded`: a newer window on the same AMF session is open; the span
    ends at its start.
  - `not-sent`: the L3 paste or the refinement dispatch failed; nothing is
    read.
- **Measuring.** Closing resolves the stored Claude session ids plus the
  session's current `claude_session_id` (appended when new), collects each
  transcript with its subagents and reads the span on a worker thread
  (`read_window`); window ids in flight are tracked so none is dispatched
  twice. The result is written in ONE transaction: one `design_review_usage`
  row per API call (agent `developer`, harness `claude`, the call's own model
  so a Haiku subagent is priced as Haiku, provenance `measured`, the window's
  phase, task, round and item), `closed_at`/`close_reason`, and each pending
  turn completed `done` with `usage_id` the first row (NULL with none) and a
  line `Measured: <n> call(s), <$x> from <HH:MM> to <HH:MM> UTC (includes
  anything else the session did then).` or `No usage was found in the session
  transcript for this window.` If AMF exits mid-read the window stays open and
  is re-checked later.
- **Not measured.** A dedicated destination (its session is not the
  developer's), a session with no transcript, and anything after AMF was closed
  during the closing turn: that window waits and closes as `expired`, so its
  span is the first 24 hours. A `feature:<id>` brief's replies are written to
  that feature's outbox, which this feature does not ingest, so its window
  closes by expiry.
- **Limit.** The span includes anything else the session did in it; the
  Measured line says so. A superseded window left open by an AMF exit is
  re-closed by the same rule, but one whose successor already closed expires
  at 24 hours and may overlap it.
