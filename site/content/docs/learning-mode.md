+++
title = "Understanding a Codebase"
description = "Learning Mode: a read-only reader with an agent attached."
weight = 40
+++

Select a feature and press `K` to open Learning Mode. It is a read-only
reader for the project's code with an agent attached: browse the files,
point at the part you don't understand, and ask about it. **Nothing in
Learning Mode changes your files.** The only key that can lead to an edit is
`S`, which hands the answer to an ordinary agent session and says so.

## Take a project tour

On the first visit, press Enter to preview the tour question. Edit it and
press Tab to ask, or press Esc to browse without contacting an agent.
The preview shows which agent will answer. Press F2 to choose another
agent and return to your draft, then press Tab when you're ready to ask.
The tour asks what the project does, how to try it and how one example
works in the code. The agent can read the repository and is asked to cite
the files it checked and point out missing instructions.

You can return to the tour under **Start here** even after asking questions.
This group also lists shortcuts to the README, contribution guide, entry
point and manifest when AMF recognizes them. Press `z` to fold or unfold it.
Press `t` while browsing for starter
questions ("Explain this line by line", "What would break if I deleted
this?") that load into the prompt so you can edit them before asking.

## Learn what the agent just built

When the feature's branch has changes, **Start here** also offers
**Learn this change**. Press Enter on it to see the changed files and
preview a lesson question. The lesson walks through one behavior that changed:
what it was like before, what it does now, the code behind it and a test
that checks it. It ends with a question for you about where you'd look if that
behavior broke.

The agent receives a summary of the diff, the feature's plan and any
decisions the agent recorded while it worked, and it reads the current files
without changing them. Answers keep what was recorded separate from
tradeoffs the agent infers from the code. In branch-changes scope the lesson is
pinned above the changed files, and `t` offers related questions, such as
what the change leaves untested.

<figure>
  <img src="/images/docs/learning-mode-start-here.png" alt="Learning Mode's file pane open on the pinned Start here group, with the read-only banner across the top">
  <figcaption>The pinned Start here group, and the permanent read-only header.</figcaption>
</figure>

## Asking a question

Point at what you want to ask about with `f` (the whole file), `v` (start a
line range), `P` (the whole project), or `x` (the change under the cursor, in
branch-changes scope). Then ask one of two ways:

| Key | Asks for |
| --- | --- |
| `e` | *Explain this to me* — a teaching answer; no change is proposed |
| `c` | *Ask for a change* — a concrete proposal you can act on later |

Answers are written for a **newcomer** by default — terms defined on first
use, ending with what to read next — and `L` switches to **familiar** for
denser answers.

<figure>
  <img src="/images/docs/learning-mode-file-view.png" alt="Learning Mode showing src/main.rs open in the file pane, with the Questions pane on the right prompting to press e or t">
  <figcaption>Pointing at a file with <code>f</code>, ready to ask about it with <code>e</code> or <code>c</code>.</figcaption>
</figure>

## Acting on an answer

| Key | Action |
| --- | --- |
| `F` | Ask a follow-up; the agent keeps the question and answer you just read |
| `D` | Ask again with the repository readable — slower, but it checks |
| `i` | Re-file the entry as the other kind; the answer text is left alone |
| `a` | Keep the answer as a to-do on this feature's TODO list |
| `S` | Hand it to a live agent session, with the prompt filled in and unsent |

Whole-project questions and their follow-ups give the agent read-only
repository access. Codex always has this access. Other agents normally
answer file and line questions from the selected code and nearby context.
Press `D` on one of those answers to ask again with the repository open.
AMF keeps both answers so you can compare them.

<figure>
  <img src="/images/docs/learning-mode-answered.png" alt="An answered Learning Mode question with the action footer showing F ask a follow-up, D ask again reading the repo, a keep as a to-do, and S escalate">
  <figcaption>An answered question, with the follow-up, re-ask, keep-as-TODO, and escalate actions in the footer.</figcaption>
</figure>

Questions and answers are kept per project, so reopening `K` brings back
what you asked before. Press `?` inside Learning Mode for the full key list.
