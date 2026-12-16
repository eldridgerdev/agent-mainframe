# Learning Mode improvements

Help someone who built a project with AI learn to use it, trace a behavior
through the code and eventually make a change independently. A good first
session should work even when the learner doesn't know what to ask.

Keep free exploration available. Lessons should use evidence from the current
checkout, explain uncertainty and leave the decision to contact an agent with
the learner. Learning Mode stays read-only.

## Priorities

| Priority | Goal | Estimated effort | Progress |
| --- | --- | --- | --- |
| 1 | Ground the project tour and simplify onboarding | Small | Implemented |
| 1a | Choose the agent harness from the tour preview | Small | Implemented |
| 2 | Teach me what AI just built | Medium | Implemented |
| 3 | Guided learning paths | Medium to large | Proposed |
| 4 | Open code references from answers | Medium | Proposed |
| 5 | Check my understanding | Medium | Proposed |
| 6 | Explore architecture and execution flows | Large | Proposed |
| 7 | Remember learning progress | Medium | Proposed |
| 8 | Practice in isolation | Large | Proposed |

## Branch workflow

Use `learning-mode-improvements` as the shared integration branch for this
roadmap. Start each improvement from its current remote tip and give the
work its own branch. For example, start 1a with:

```sh
git fetch origin
git switch -c learning-mode-1a-tour-harness origin/learning-mode-improvements
```

Push each topic branch and target `learning-mode-improvements` when opening
a PR. For work reviewed locally, a fast-forward merge is also an option
when the integration branch hasn't advanced. Run the repository's milestone
checks locally before integrating work. The main CI workflow currently
targets PRs into `main` or `master`.

Merge updates from `origin/main` into the integration branch as needed to
resolve conflicts along the way. Once the roadmap work is ready to ship, open a
single PR from `learning-mode-improvements` into `main`.

## Suggested Codex settings for contributors

Use these as starting points when switching tasks in your coding session.
They reflect estimated complexity. Token usage hasn't been benchmarked.

| Task | Model | Reasoning |
| --- | --- | --- |
| 1a. Choose the agent harness from the tour preview | GPT-6.2-Sol | Medium |
| 2. Teach me what AI just built | GPT-6.3-Astra | Medium |
| 3. Guided learning paths | GPT-6.3-Astra | High |
| 4. Open code references from answers | GPT-6.2-Sol | Medium |
| Independent code review | GPT-6.3-Astra | Medium |
| Simple documentation edits | GPT-6-Luna | Low |

**Keep 1a in one session.** The terminal already has a harness picker, and
the preview uses the existing question editor. One agent can connect them
and test that switching preserves the draft without submitting it.

For larger changes, consider subagents when the backend, TUI and GUI can
be developed and tested independently. Agree on the shared interface first
so each agent can work with a smaller slice of the codebase.

## 1. Ground the project tour and simplify onboarding

- Offer a short introduction and an editable tour question. Keep the full
  shortcut reference under `?` and make the tour easy to find again.
- Keep **Start here** available after a question and in projects without
  conventional filenames. Offer real files when they exist.
- Let the agent inspect the repository read-only for whole-project questions.
  Show the scope before submission. Never start a paid call just by browsing.
- Ask for a short explanation of the project, a documented way to try it,
  what success looks like and one concrete path through the code. Cite the
  files behind each step. Say when instructions are missing.

**Try it** with a project that has a README and one that has none. In the
terminal, press `K`, then Enter to preview the question. Tab asks and Esc
cancels. In the desktop reader, choose **Preview tour question** and then
**Ask** or **Clear question**. Check that a learner can ask a follow-up
and find the tour again after reopening.

**Learning outcome to evaluate**

After a tour with a real agent, can a new reader describe the project, try
one documented action and identify the code that handles it? If the steps
are undocumented, can they identify what information is missing?

## 1a. Choose the agent harness from the tour preview

The question editor shows which agent will answer. Press F2 to open the
harness picker, then Enter to choose an agent or Esc to return to the draft.
The `m` picker is also available while browsing. The desktop reader offers
**Answer with**.

**Manual check** — If Claude is out of tokens, a learner can switch to an
available alternative such as Codex, keep their edited question and submit
it once. Changing the harness alone should never send the question.

## 2. Teach me what AI just built

Offer **Learn this change** after an agent finishes. Walk through one changed
behavior from the user's perspective. Compare before and after, trace its
implementation and point to a test. Use the branch diff, plan and recorded
decisions when available. Separate recorded reasoning from inferred tradeoffs.

For a password reset feature, follow a request from the form through token
storage to the test that checks expiry. Ask the learner where they would
look if a valid link were rejected.

**Try it** on a feature branch with committed or uncommitted changes. In the
terminal, press `K`; **Learn this change** sits under **Start here** after
the tour. Enter switches to branch changes and previews the lesson; Tab asks.
In the desktop reader, choose **Learn this change** and then **Preview lesson
question**. Check that a branch with no changes offers no lesson, and that a
follow-up still answers from the same diff after browsing back to the repo
tree.

Not yet built: a prompt on the dashboard when an agent finishes. For now the
offer appears in Learning Mode whenever the branch has changes.

**Learning outcome to evaluate**

After the lesson, can the learner name the behavior that changed, find the
code that implements it and the test that guards it, and say which reasons
were recorded and which the agent inferred?

## 3. Guided learning paths

Offer short, resumable lessons alongside free exploration. Start with a
project overview, local setup, a feature walkthrough or a recent change.
Let readers choose programming experience and familiarity with the codebase
separately. A Python developer learning Rust may need language help but
already understand testing.

Include practical lessons on setup, running, testing, debugging, making a
change and shipping where documented. Explain each command, working directory,
prerequisites, expected result and how to stop. Leave execution to the learner.

## 4. Open code references from answers

Jump from a file, symbol or line reference to the corresponding code and back
to the same point in the answer. Validate targets against the current checkout
and explain stale or ambiguous references. See the
[existing navigation proposal](learning-mode-followups-plan.md).

## 5. Check my understanding

Offer optional exercises with hints and explanations. Ask learners to predict
output, find a function, explain an idea in their own words or identify which
test guards a behavior. Reveal the relevant code and test after an attempt.
Keep it possible to skip without grades or penalties.

## 6. Explore architecture and execution flows

Make each step in a real behavior selectable. For example, trace AMF's `K`
keypress through dashboard input, feature selection, file discovery and
rendering. Open the implementation at any step and invite questions about
the responsibilities of each module.

## 7. Remember learning progress

Offer a project map with a next lesson and a way to resume. Distinguish
reading a topic from practicing it or explaining it independently. Flag
lessons worth revisiting when their underlying code changes.

## 8. Practice in isolation

Give a small challenge such as changing a page size from 20 to 50. Let the
learner find the relevant file, check their reasoning and ask for increasingly
specific hints before revealing the solution. Any hands-on editing would need
a separate, explicitly chosen disposable workspace outside the read-only reader.

## References

- [Shipped Learning Mode plan](learning-mode-plan.md)
- [Feature invariants and implementation notes](../development/features/learning-mode.md)
