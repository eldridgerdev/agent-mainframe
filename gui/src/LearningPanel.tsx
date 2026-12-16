import { Fragment, useRef, useState } from "react";
import { AgentSlug, agentName, LearningAction, LearningEntry, LearningView } from "./api";
import Markdown from "./Markdown";
import { ConfirmCallout, Field, Icon, Modal, Spinner } from "./ui";
import { SyntaxBadge, SyntaxCode } from "./SyntaxCode";

/** The question draft stays local across backend polls and navigation. */
export default function LearningPanel({ view, busy, onAct, onLaunch, onClose, hidden = false }: {
  view: LearningView;
  busy: boolean;
  onAct: (action: LearningAction) => Promise<boolean>;
  onLaunch: (qaId: string) => void;
  onClose: () => void;
  hidden?: boolean;
}) {
  const [question, setQuestion] = useState("");
  const questionInput = useRef<HTMLTextAreaElement>(null);
  const [intent, setIntent] = useState("explain");
  const [parentId, setParentId] = useState<string | null>(null);
  const [selectedQa, setSelectedQa] = useState<string | null>(null);
  const [confirmClose, setConfirmClose] = useState(false);
  const [rangeStart, setRangeStart] = useState<number | null>(null);
  const [keepDraft, setKeepDraft] = useState<{ qaId: string; title: string; notes: string } | null>(null);
  const parent = view.qa.find((qa) => qa.id === parentId);
  const projectQuestion = parent ? parent.is_project : view.is_project;
  const changeQuestion = parent ? parent.is_change : view.is_change;
  const showTour = view.scope === "repo_tree" && view.is_project && !view.content_path;
  const showChange = view.is_change && !view.content_path;
  const starters = view.starters.filter((starter) =>
    !(showTour && starter.text === view.tour_question) && !(showChange && starter.text === view.change_question));
  const lessonDrafts = [view.tour_question, view.change_question];
  const answer = view.qa.find((qa) => qa.id === selectedQa) ?? view.qa[view.qa.length - 1];
  const hunkAt = new Map(view.hunks.map((hunk) => [hunk.start, hunk]));
  const inSelection = (line: number) =>
    view.selection ? line >= view.selection[0] && line <= view.selection[1] : rangeStart === line;
  function previewLesson(text: string) {
    // The reader can still be typed into while a selection is in flight.
    const draft = questionInput.current?.value.trim() ?? "";
    if (parent || (draft && !lessonDrafts.includes(draft))) return;
    setIntent("explain");
    setQuestion(text);
    questionInput.current?.focus();
  }
  const previewTour = () => previewLesson(view.tour_question);
  const previewChange = () => previewLesson(view.change_question);
  async function selectEntry(entry: LearningEntry) {
    setRangeStart(null);
    if (!await onAct({ kind: "select_entry", key: entry.key })) return;
    if (entry.kind === "project") previewTour();
    if (entry.kind === "change") previewChange();
    if (entry.kind === "file" && !parent) {
      setQuestion((draft) => lessonDrafts.includes(draft) ? "" : draft);
    }
  }
  async function ask() {
    if (await onAct({ kind: "ask", question, intent, parent_id: parentId })) {
      setQuestion(""); setParentId(null); setSelectedQa(null);
    }
  }
  async function keep() {
    if (!keepDraft) return;
    if (await onAct({ kind: "keep_todo", qa_id: keepDraft.qaId, title: keepDraft.title, notes: keepDraft.notes })) {
      setKeepDraft(null);
    }
  }
  return (
    <Modal hidden={hidden} label="Learning" title={`Learning · ${view.feature_name}`} size="lg"
      subtitle="Read code and ask questions. Opening an editing agent is a separate action."
      dismissable={!busy} onClose={() => question.trim() ? setConfirmClose(true) : onClose()}>
      {confirmClose && <ConfirmCallout label="Discard question and close Learning" className="callout callout-warning">
        <p>Discard this unsent question and close Learning?</p>
        <button className="btn btn-secondary" onClick={() => setConfirmClose(false)}>Keep writing</button>
        <button className="btn btn-danger" disabled={busy} onClick={onClose}>Discard question and close</button>
      </ConfirmCallout>}
      <div className="learning-controls">
        <button className="btn btn-secondary btn-sm" disabled={busy || !view.is_git}
          onClick={() => { setRangeStart(null); void onAct({ kind: "toggle_scope" }); }}>
          {view.scope === "repo_tree" ? "Show branch changes" : "Show repo tree"}
        </button>
        <button className="btn btn-ghost btn-sm" disabled={busy} onClick={() => void onAct({ kind: "refresh" })}>Refresh files</button>
        <Field label="Answer with">
          <select value={view.harness} disabled={busy} onChange={(e) => void onAct({ kind: "settings", harness: e.target.value as AgentSlug, level: view.level })}>
            {view.harnesses.map((h) => <option key={h} value={h}>{agentName(h)}</option>)}
          </select>
        </Field>
        <Field label="Reading level">
          <select value={view.level} disabled={busy} onChange={(e) => void onAct({ kind: "settings", harness: view.harness, level: e.target.value })}>
            <option value="newcomer">Newcomer</option><option value="familiar">Familiar</option>
          </select>
        </Field>
      </div>
      {!view.history_saved && <p role="status">History is in memory only; it will not survive closing AMF.</p>}
      {view.error && <p role="alert">{view.error}</p>}
      {view.notice && <p role="status">{view.notice}</p>}
      <div className="learning-reader">
        <nav className="learning-files" aria-label="Learning files">
          {view.entries.map((entry) => (
            <button key={entry.key} disabled={busy}
              className={`learning-file learning-file-${entry.kind}${entry.key === view.selected_key ? " learning-file-selected" : ""}`}
              aria-current={entry.key === view.selected_key ? "true" : undefined}
              style={{ paddingLeft: 8 + entry.depth * 14 }}
              aria-expanded={entry.kind === "header" || entry.kind === "dir" ? entry.expanded : undefined}
              onClick={() => void selectEntry(entry)}>
              <Icon name={entry.kind === "dir" || entry.kind === "header" ? (entry.expanded ? "chevronDown" : "chevronRight") : entry.kind === "project" ? "compass" : entry.kind === "change" ? "gitCompare" : "file"} size={12} />
              {entry.label}
            </button>
          ))}
        </nav>
        <section className="learning-content" aria-label="Code reader">
          {showTour ? <div className="learning-tour">
            <h3>Get to know this project</h3>
            <p>Find out what it does, how to try it and where to follow one example through the code.</p>
            <p className="muted">The tour reads project files without changing them. You can edit the question before asking, or browse the files at your own pace.</p>
            {parent ? <p className="field-hint">Finish or cancel your follow-up to start a tour.</p>
              : question.trim() ? <button className="btn btn-secondary btn-sm" onClick={() => questionInput.current?.focus()}>Review your question</button>
              : <button className="btn btn-primary btn-sm" disabled={busy} onClick={previewTour}>Preview tour question</button>}
          </div> : showChange ? <div className="learning-tour">
            <h3>Learn what this branch changed</h3>
            <p>Walk through one behavior that changed{view.change_files > 0 ? ` across ${view.change_files} file${view.change_files === 1 ? "" : "s"}` : ""}: what it was like before, what it does now, the code behind it and a test that checks it.</p>
            <p className="muted">The agent reads the diff, the plan and any recorded decisions, and it reads files without changing them. It keeps what was recorded apart from what it infers.</p>
            {parent ? <p className="field-hint">Finish or cancel your follow-up to start the lesson.</p>
              : question.trim() && question !== view.change_question ? <button className="btn btn-secondary btn-sm" onClick={() => questionInput.current?.focus()}>Review your question</button>
              : <button className="btn btn-primary btn-sm" disabled={busy} onClick={previewChange}>Preview lesson question</button>}
          </div> : <>
          <div className="learning-code-header">
            <strong>{view.content_path ?? "This project"}</strong>
            <button className="btn btn-ghost btn-sm" disabled={busy || !view.content_path}
              onClick={() => { setRangeStart(null); void onAct({ kind: "file_anchor" }); }}>Ask about file</button>
            <button className="btn btn-ghost btn-sm" disabled={busy}
              onClick={() => { setRangeStart(null); void onAct({ kind: "project_anchor" }); }}>Ask about project</button>
            <SyntaxBadge info={view.content_path ? view.syntax : null} />
          </div>
          {view.content_error ? <p role="alert">{view.content_error}</p> : view.content.length === 0 ? (
            <p className="learning-empty muted">{view.content_path
              ? "This file is empty. Ask about it, or pick another file on the left."
              : "Pick a file on the left to read it here, or ask a question about the whole project below."}</p>
          ) : (
            <div className="learning-code">
              {view.content.map((line, index) => {
                const hunk = hunkAt.get(index + 1);
                return <Fragment key={index}>
                  {hunk && <button className="learning-hunk" disabled={busy}
                    aria-label={`Select hunk ${hunk.index + 1}`}
                    onClick={() => { setRangeStart(null); void onAct({ kind: "hunk_anchor", index: hunk.index }); }}>
                    Hunk {hunk.index + 1} · rows {hunk.start}–{hunk.end} · Ask about this hunk
                  </button>}
                  <button className={`learning-line${inSelection(index + 1) ? " learning-line-selected" : ""}`}
                    disabled={busy} aria-label={`Select line ${index + 1}`}
                    onClick={(e) => {
                      const line = index + 1;
                      const start = e.shiftKey && rangeStart !== null ? Math.min(rangeStart, line) : line;
                      const end = e.shiftKey && rangeStart !== null ? Math.max(rangeStart, line) : line;
                      if (!e.shiftKey) setRangeStart(line);
                      void onAct({ kind: "lines_anchor", start, end });
                    }}>
                    <span className="learning-line-number">{view.content_line_labels[index]}</span><SyntaxCode text={line || " "} spans={view.content_syntax?.[index]} />
                  </button>
                </Fragment>;
              })}
            </div>
          )}</>}
        </section>
      </div>
      <p className="field-hint">{view.content.length > 0 && <>Click a line, then Shift-click to select a range{view.hunks.length > 0 ? ", or pick a whole hunk" : ""}. </>}Next question: {parent ? parent.anchor : view.anchor}.</p>
      {!parent && starters.length > 0 && <div className="learning-starters" role="group" aria-label="Starter questions">
        <span className="field-hint">Not sure what to ask? Start from one of these, then edit it:</span>
        {starters.map((starter) => (
          <button key={starter.text} type="button" className="btn btn-ghost btn-sm" disabled={busy}
            onClick={() => { setQuestion(starter.text); setIntent(starter.intent); questionInput.current?.focus(); }}>{starter.text}</button>
        ))}
      </div>}
      <form className="learning-question" onSubmit={(e) => { e.preventDefault(); void ask(); }}>
        {parent && <p>Follow-up to: {parent.question} <button type="button" className="link-button" disabled={busy} onClick={() => setParentId(null)}>Cancel follow-up</button></p>}
        <Field label="Question"><textarea ref={questionInput} value={question} onChange={(e) => setQuestion(e.target.value)} rows={3} /></Field>
        <div className="learning-controls">
          <Field label="Question intent"><select value={intent} onChange={(e) => setIntent(e.target.value)}>
            <option value="explain">Explain this to me</option><option value="action">Propose a change</option>
          </select></Field>
          <button className="btn btn-primary" disabled={busy || !question.trim()}>{busy && <Spinner />} Ask {agentName(view.harness)}</button>
          {question.trim() && <button type="button" className="btn btn-ghost btn-sm" disabled={busy} onClick={() => setQuestion("")}>Clear question</button>}
          <span className="field-hint">{view.harness === "codex" ? "Codex reads the repository in a read-only sandbox."
            : changeQuestion ? "The lesson shows the agent this branch's diff and gives it read-only access to the repository."
            : projectQuestion ? "Project questions give the agent read-only access to the repository."
            : "Answers use the selected code. Deep dive lets the agent read the repository."}</span>
        </div>
      </form>
      <div className="learning-history">
        <nav aria-label="Question history">
          {view.qa.map((qa) => <button key={qa.id} className="learning-file" onClick={() => setSelectedQa(qa.id)}>
            {qa.parent_id && "↳ "}{qa.question} <span className="muted">{qa.status}</span>
          </button>)}
        </nav>
        {answer && <section aria-label="Learning answer">
          <h3>{answer.question}</h3><p className="field-hint">{answer.anchor} · {answer.intent === "action" ? "change request" : "explanation"} · {agentName(answer.harness)} · {answer.run_mode} · {answer.status}</p>
          {answer.drift && <p role="status">{answer.drift}</p>}
          {answer.error && <p role="alert">{answer.error}</p>}
          {answer.answer && <Markdown source={answer.answer} />}
          <div className="learning-controls">
            <button className="btn btn-secondary btn-sm" disabled={busy || !answer.answer} onClick={() => { setParentId(answer.id); setIntent(answer.intent); }}>Follow up</button>
            <button className="btn btn-secondary btn-sm" disabled={busy || answer.run_mode === "read the repo" || answer.status === "running" || answer.status === "pending"}
              onClick={() => void onAct({ kind: "deep_dive", qa_id: answer.id })}>Deep dive</button>
            <button className="btn btn-ghost btn-sm" disabled={busy}
              onClick={() => void onAct({ kind: "relabel_intent", qa_id: answer.id })}>
              {answer.intent === "action" ? "Re-file as explanation" : "Re-file as change request"}
            </button>
            {answer.todo_id
              ? <span className="field-hint" role="status">On the TODO list</span>
              : <button className="btn btn-secondary btn-sm" disabled={busy || !view.can_keep_todo || !answer.todo_seed}
                title={view.can_keep_todo ? undefined : "AMF can't reach its database, so there's no TODO list to add to"}
                onClick={() => answer.todo_seed && setKeepDraft({ qaId: answer.id, ...answer.todo_seed })}>Keep as TODO</button>}
            <button className="btn btn-warning btn-sm" disabled={busy || answer.status === "running" || answer.status === "pending" || !!question.trim()} title={question.trim() ? "Send or clear your question before opening an editing agent" : undefined} onClick={() => onLaunch(answer.id)}>
              {answer.spawned_session_id ? "Return to editing agent" : "Open editing agent"}
            </button>
          </div>
          {/* Disabled reasons as visible text, not only a tooltip. */}
          {!answer.todo_id && !view.can_keep_todo && <p className="field-hint">Keep as TODO is unavailable: AMF can't reach its database, so there's no TODO list to add to.</p>}
          {question.trim() && <p className="field-hint">Send or clear your question before opening an editing agent.</p>}
          {keepDraft?.qaId === answer.id && <form className="learning-question" aria-label="Keep as TODO"
            onSubmit={(e) => { e.preventDefault(); void keep(); }}>
            <p className="field-hint">A note about your code, not a change to it. Nothing is written until you save.</p>
            <Field label="TODO title"><input value={keepDraft.title} onChange={(e) => setKeepDraft({ ...keepDraft, title: e.target.value })} /></Field>
            <Field label="TODO notes"><textarea value={keepDraft.notes} rows={6} onChange={(e) => setKeepDraft({ ...keepDraft, notes: e.target.value })} /></Field>
            <div className="learning-controls">
              <button type="button" className="btn btn-ghost btn-sm" disabled={busy} onClick={() => setKeepDraft(null)}>Cancel</button>
              <button className="btn btn-primary btn-sm" disabled={busy || !keepDraft.title.trim()}>Save TODO</button>
            </div>
          </form>}
        </section>}
      </div>
    </Modal>
  );
}
