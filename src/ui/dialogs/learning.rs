//! Rendering for the Learning Mode overlay
//! (`docs/backlog/learning-mode-plan.md`).
//!
//! Three panes in the Final Review idiom — file list, file/diff content, Q&A
//! history — under a header that always says what the mode is doing and that
//! it is read-only, over a footer that spells its keys out in words rather
//! than a glyph legend. The user this is drawn for has never seen this
//! codebase, so nothing here is left to be inferred from an icon.
//!
//! Modal layers are drawn last, in the same precedence the key handler uses
//! (`crate::handlers::learning`): answer pane, question prompt, the two
//! pickers, then help on top.

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
};
use std::path::Path;

use super::super::dashboard::centered_rect;
use super::editor_view::{count_wrapped_editor_lines, editor_lines, sync_editor_scroll};
use crate::app::learning::STARTER_QUESTIONS;
use crate::app::{
    BrowseScope, LearningAnchor, LearningAnchorDrift, LearningFocus, LearningHarnessPicker,
    LearningListEntry, LearningListGroup, LearningQa, LearningQaIntent, LearningQaStatus,
    LearningQuestionEditor, LearningRunMode, LearningStarterPicker, LearningViewState,
};
use crate::highlight;
use crate::theme::Theme;

/// Above this many lines a file is rendered without syntax highlighting.
/// Highlighting a file re-clones its whole span list every frame, which is a
/// bad trade on something too big to read anyway.
const MAX_HIGHLIGHT_LINES: usize = 4_000;

/// Rows a single Q&A entry occupies in the history pane (headline + question).
const QA_ROW_HEIGHT: usize = 2;

/// Full-screen Learning Mode overlay.
pub fn draw_learning_view(frame: &mut Frame, state: &mut LearningViewState, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    frame.render_widget(
        Block::default().style(Style::default().bg(theme.effective_bg())),
        area,
    );

    // Refusals and confirmations share one line: only the most recent of the
    // two is ever set, since each clears the other.
    let has_error = state.error.is_some() || state.notice.is_some();
    let mut constraints = vec![Constraint::Length(2), Constraint::Min(3)];
    if has_error {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(2));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    draw_header(frame, chunks[0], state, theme);

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(24),
            Constraint::Min(20),
            Constraint::Percentage(30),
        ])
        .split(chunks[1]);
    draw_file_list(frame, panes[0], state, theme);
    draw_content(frame, panes[1], state, theme);
    draw_qa_list(frame, panes[2], state, theme);

    let mut idx = 2;
    if has_error {
        draw_error(frame, chunks[idx], state, theme);
        idx += 1;
    }
    draw_footer(frame, chunks[idx], state, theme);

    // Modal layers, bottom of the stack first.
    if state.answer_open {
        draw_answer(frame, state, theme);
    }
    if state.question.is_some() {
        draw_question(frame, state, theme);
    }
    if state.action_editor.is_some() {
        draw_action_editor(frame, state, theme);
    }
    if let Some(picker) = &state.starter_picker {
        draw_starter_picker(frame, picker, theme);
    }
    if let Some(picker) = &state.harness_picker {
        draw_harness_picker(frame, picker, theme);
    }
    if state.help_open {
        draw_help(frame, state, theme);
    }
    if state.intro_open {
        draw_intro(frame, theme);
    }
}

// ── header / footer ──────────────────────────────────────────

fn draw_header(frame: &mut Frame, area: Rect, state: &LearningViewState, theme: &Theme) {
    let width = usize::from(area.width);
    let muted = Style::default().fg(theme.text_muted.to_color());
    let info = Style::default().fg(theme.info.to_color());
    let mut title = Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "Learning Mode",
            Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled(
            "read-only",
            Style::default()
                .fg(theme.success.to_color())
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    let project = Span::styled(
        format!("  {} / {}", state.project_name, state.feature_name),
        muted,
    );
    if title.width() + project.width() <= width {
        title.spans.insert(2, project);
        let note = Span::styled(" — asking questions here never changes your files", muted);
        if title.width() + note.width() <= width {
            title.push_span(note);
        }
    } else {
        // Keep the read-only badge visible even with a long branch name.
        title.push_span(project);
    }

    let in_flight = state.in_flight_count();
    let settings_line = |compact: bool| {
        let (scope, level) = if compact {
            (state.scope.label(), "Level: ")
        } else {
            (state.scope.description(), "Explaining for: ")
        };
        let mut line = Line::from(vec![
            Span::styled(if compact { "  " } else { "  Showing: " }, muted),
            Span::styled(scope, info),
            Span::styled(" (s)   ", muted),
            Span::styled(level, muted),
            Span::styled(state.level.as_str(), info),
            Span::styled(" (L)   Agent: ", muted),
            Span::styled(state.harness.display_name(), info),
            Span::styled(" (m)", muted),
        ]);
        if in_flight > 0 {
            let pending = if compact {
                format!("   {in_flight} pending")
            } else {
                let plural = if in_flight == 1 { "" } else { "s" };
                format!("   {in_flight} answer{plural} still generating")
            };
            line.push_span(Span::styled(
                pending,
                Style::default()
                    .fg(theme.warning.to_color())
                    .add_modifier(Modifier::BOLD),
            ));
        }
        line
    };
    let mut settings = settings_line(false);
    if settings.width() > width {
        settings = settings_line(true);
    }

    frame.render_widget(Paragraph::new(vec![title, settings]), area);
}

/// The banner line: a refusal in the failure colour, or — when there is none —
/// a confirmation of what the last key actually did, in a colour that doesn't
/// read as something having gone wrong.
fn draw_error(frame: &mut Frame, area: Rect, state: &LearningViewState, theme: &Theme) {
    let (message, color) = match (state.error.as_deref(), state.notice.as_deref()) {
        (Some(error), _) => (error, theme.danger.to_color()),
        (None, Some(notice)) => (notice, theme.info.to_color()),
        (None, None) => return,
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("  {message}"),
            Style::default().fg(color),
        ))),
        area,
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &LearningViewState, theme: &Theme) {
    // Two leading spaces; every line is fitted to what is left so a narrow
    // terminal drops whole hints (lowest value first) instead of cutting one
    // mid-word. Everything dropped stays in the `?` overlay.
    let width = (area.width as usize).saturating_sub(2);
    let hint = |key, label, drop_rank| AnswerHint {
        key,
        label,
        drop_rank,
    };

    let enter_label = match state.focus {
        LearningFocus::Qa => "read the answer",
        _ if matches!(state.selected_entry(), Some(LearningListEntry::ProjectTour)) => {
            "preview tour"
        }
        _ if matches!(
            state.selected_entry(),
            Some(LearningListEntry::ChangeLesson)
        ) =>
        {
            "preview lesson"
        }
        _ if matches!(
            state.selected_entry(),
            Some(LearningListEntry::StartHereHeader)
        ) =>
        {
            "toggle group"
        }
        // On a folder Enter opens or closes it. Saying so costs
        // nothing and it is the discovery path for the tree for anyone who
        // never finds h/l.
        _ if state
            .selected_entry()
            .is_some_and(|e| e.dir_path().is_some()) =>
        {
            "open/close folder"
        }
        _ => "open",
    };
    let mut first = vec![
        hint("Tab", "next pane", Some(3)),
        hint("j/k", "move", Some(4)),
        hint("Enter", enter_label, None),
        hint("e", "explain this to me", None),
        hint("c", "ask for a change", None),
        hint("t", "starter questions", Some(2)),
    ];
    // Only offered once there is an answer to continue from, so the key isn't
    // advertised before it can do anything.
    let has_answer = state.qa.iter().any(|qa| qa.answer.is_some());
    if has_answer {
        first.push(hint("F", "ask a follow-up", Some(1)));
    }
    let mut first = hint_line(fit_hints(first, width), theme);
    if state.question.is_none() && !state.qa.is_empty() {
        let asked = format!("   ({} asked)", state.qa.len());
        // Nice to have: only shown when it fits whole.
        let used: usize = first.spans.iter().map(|s| s.content.chars().count()).sum();
        if used + asked.chars().count() <= width {
            first.spans.push(Span::styled(
                asked,
                Style::default().fg(theme.text_muted.to_color()),
            ));
        }
    }

    let mut second = vec![
        // The two range keys share a hint: spelling both out cost more of the
        // line than the pair is worth.
        hint("v/V", "line range on/off", Some(6)),
        hint("f", "whole file", Some(5)),
        hint("P", "whole project", Some(4)),
    ];
    // `x` needs a diff, so in repo-tree scope it can only ever refuse; don't
    // advertise it there.
    if state.scope == BrowseScope::BranchChanges {
        second.push(hint("x", "this change", Some(3)));
    } else if state
        .entries
        .iter()
        .any(|e| matches!(e, LearningListEntry::Dir { .. }))
    {
        second.push(hint("h/l", "folders", Some(3)));
    }
    if has_answer {
        if state
            .qa
            .get(state.selected_qa)
            .is_some_and(|q| q.run_mode == LearningRunMode::NoTools)
        {
            second.push(hint("D", "ask again, reading the repo", Some(2)));
        }
        second.push(hint("a", "keep as a to-do", Some(1)));
    }
    if state
        .entries
        .first()
        .is_some_and(|e| matches!(e, LearningListEntry::StartHereHeader))
    {
        second.push(hint(
            "z",
            if state.start_here_collapsed {
                "show Start here"
            } else {
                "fold Start here"
            },
            Some(3),
        ));
    }
    second.push(hint("?", "help", None));
    second.push(hint("q", "close", None));
    let second = hint_line(fit_hints(second, width), theme);

    let indent = |mut line: Line<'static>| {
        line.spans.insert(0, Span::raw("  "));
        line
    };
    frame.render_widget(Paragraph::new(vec![indent(first), indent(second)]), area);
}

// ── file list ────────────────────────────────────────────────

fn draw_file_list(frame: &mut Frame, area: Rect, state: &mut LearningViewState, theme: &Theme) {
    let focused = state.focus == LearningFocus::FileList;
    let block = pane_block(" Files ", focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    if state.entries.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                " Nothing to browse here.",
                Style::default().fg(theme.text_muted.to_color()),
            )),
            inner,
        );
        return;
    }

    let visible = inner.height as usize;
    state.list_scroll = keep_in_view(state.list_scroll, state.selected_entry, visible);

    let width = inner.width as usize;
    let lines: Vec<Line> = state
        .entries
        .iter()
        .enumerate()
        .skip(state.list_scroll)
        .take(visible)
        .map(|(i, entry)| {
            file_row(
                entry,
                i == state.selected_entry,
                state.start_here_collapsed,
                width,
                theme,
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);

    draw_scrollbar(
        frame,
        inner,
        state.entries.len(),
        state.list_scroll,
        visible,
    );
}

fn file_row(
    entry: &LearningListEntry,
    selected: bool,
    collapsed: bool,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let (text, color, truncate_from_left) = match entry {
        LearningListEntry::StartHereHeader => (
            format!("{} Start here", if collapsed { "▸" } else { "▾" }),
            theme.warning.to_color(),
            false,
        ),
        LearningListEntry::ProjectTour => (
            // The list pane is only ~25 columns at 120; use the longest wording
            // that fits instead of clipping "Tour this whole proj…".
            [
                "  Tour this whole project",
                "  Tour the project",
                "  Tour project",
                "Tour project",
            ]
            .into_iter()
            .find(|label| label.chars().count() + 2 <= width)
            .unwrap_or("Tour project")
            .to_string(),
            theme.info.to_color(),
            false,
        ),
        LearningListEntry::ChangeLesson => (
            ["  Learn this change", "  Learn the change", "Learn change"]
                .into_iter()
                .find(|label| label.chars().count() + 2 <= width)
                .unwrap_or("Learn change")
                .to_string(),
            theme.info.to_color(),
            false,
        ),
        LearningListEntry::Dir {
            path,
            depth,
            expanded,
            file_count,
            truncated,
        } => {
            // Leaf name only. The full path is the pane title's job — this
            // pane is ~32 columns at a 140-column terminal, which is what made
            // the flat list render `…ude/commands/amf/ai-review.m` for three
            // consecutive rows.
            let name = leaf_name(path);
            let marker = if *expanded { "▾" } else { "▸" };
            let mut label = format!("{}{marker} {name}/", indent(*depth));
            // A closed folder says its size, so skipping one is an informed
            // choice rather than a guess.
            if !*expanded {
                label.push_str(&format!(" ({file_count})"));
            }
            if *truncated > 0 {
                label.push_str(&format!(" +{truncated} not shown"));
            }
            (label, theme.primary.to_color(), false)
        }
        LearningListEntry::File {
            path,
            group: LearningListGroup::StartHere,
            ..
        } => (format!("  {path}"), theme.text.to_color(), true),
        LearningListEntry::File { path, depth, .. } => (
            format!("{}{}", indent(*depth), leaf_name(path)),
            theme.text.to_color(),
            // Branch-changes rows are flat full paths and still want their
            // tail; tree rows are leaf names that already fit.
            *depth == 0,
        ),
    };

    let cursor = if selected { "› " } else { "  " };
    // Columns, not bytes: "›" is three bytes but one cell wide, and counting
    // bytes clipped every row two columns early.
    let avail = width.saturating_sub(cursor.chars().count());
    // Truncating a tree row from the left would eat the indent that says where
    // it sits, so those clip from the right instead.
    let body = if truncate_from_left {
        truncate_left(&text, avail)
    } else {
        truncate_right(&text, avail)
    };
    let style = if selected {
        Style::default()
            .fg(color)
            .bg(theme.effective_selection_bg())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(color)
    };
    Line::from(vec![
        Span::styled(cursor, Style::default().fg(theme.primary.to_color())),
        Span::styled(body, style),
    ])
}

// ── content pane ─────────────────────────────────────────────

fn draw_content(frame: &mut Frame, area: Rect, state: &mut LearningViewState, theme: &Theme) {
    let focused = state.focus == LearningFocus::Content;
    let title = match (&state.content_path, state.anchor) {
        (_, LearningAnchor::Project) => " This whole project ".to_string(),
        (_, LearningAnchor::Change) => " This branch's changes ".to_string(),
        (Some(path), _) => format!(" {path} "),
        (None, _) => " No file selected ".to_string(),
    };
    let block = pane_block(&title, focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // The anchor, spelled out, so the user always knows what a question would
    // be about without reading the highlight.
    let anchor_area = Rect::new(inner.x, inner.y, inner.width, 1);
    let body_area = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(1),
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " Asking about: ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled(
                state.anchor.describe(state.content_path.as_deref()),
                Style::default()
                    .fg(theme.info.to_color())
                    .add_modifier(Modifier::BOLD),
            ),
        ])),
        anchor_area,
    );
    if body_area.height == 0 {
        return;
    }

    if let Some(reason) = state.content_error.clone() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!(" {reason}"),
                Style::default().fg(theme.text_muted.to_color()),
            ))
            .wrap(Wrap { trim: true }),
            body_area,
        );
        return;
    }

    let rows = build_content_rows(state, theme);
    if rows.is_empty() {
        let lesson = match state.selected_entry() {
            Some(LearningListEntry::ProjectTour) => Some((
                "Take a project tour".to_string(),
                "Find out what this project does, how to try it and where one example leads in the code."
                    .to_string(),
            )),
            Some(LearningListEntry::ChangeLesson) => {
                let files = if state.scope == BrowseScope::BranchChanges {
                    state.diff_files.len()
                } else {
                    state.branch_change_count
                };
                let plural = if files == 1 { "" } else { "s" };
                Some((
                    "Learn this change".to_string(),
                    format!(
                        "Walk through one behavior this branch changed ({files} file{plural}): \
                         before and after, the code behind it and a test that checks it. \
                         The lesson uses the plan and recorded decisions when they exist."
                    ),
                ))
            }
            _ => None,
        };
        if let Some((heading, summary)) = lesson {
            let title = Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD);
            let key = Style::default().fg(theme.warning.to_color());
            let next_step = if state.focus == LearningFocus::Qa {
                Line::from(vec![
                    Span::styled("Tab", key),
                    Span::raw("  Return to the file list"),
                ])
            } else {
                Line::from(vec![
                    Span::styled("Enter", key),
                    Span::raw("  Preview the question"),
                ])
            };
            let lines = vec![
                Line::from(""),
                Line::styled(heading, title),
                Line::from(""),
                Line::from(summary),
                Line::from(""),
                next_step,
                Line::from(vec![
                    Span::styled("t", key),
                    Span::raw("      Other starting points"),
                ]),
                Line::from(""),
                Line::styled(
                    "The agent reads project files only when you ask. It cannot edit them.",
                    Style::default().fg(theme.text_muted.to_color()),
                ),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), body_area);
            return;
        }
        let hint = match state.anchor {
            LearningAnchor::Project => {
                "Press t to choose a project question or e to write your own."
            }
            _ => "This file has nothing to show.",
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!(" {hint}"),
                Style::default().fg(theme.text_muted.to_color()),
            ))
            .wrap(Wrap { trim: true }),
            body_area,
        );
        return;
    }

    let visible = body_area.height as usize;
    state.content_scroll = keep_in_view(state.content_scroll, state.cursor_line, visible);
    let shown: Vec<Line> = rows
        .into_iter()
        .skip(state.content_scroll)
        .take(visible)
        .collect();
    frame.render_widget(Paragraph::new(shown), body_area);

    draw_scrollbar(
        frame,
        body_area,
        state.selectable_line_count(),
        state.content_scroll,
        visible,
    );
}

/// One rendered row per selectable content line, with its line number, the
/// selection highlight, and syntax colours where they're available.
fn build_content_rows(state: &LearningViewState, theme: &Theme) -> Vec<Line<'static>> {
    let (start, end) = state.selected_span();
    let selected_range = !matches!(state.anchor, LearningAnchor::Project | LearningAnchor::File);

    match state.scope {
        BrowseScope::RepoTree => {
            let highlighted = highlight_content(state);
            state
                .content
                .iter()
                .enumerate()
                .map(|(i, raw)| {
                    let spans = highlighted
                        .as_ref()
                        .and_then(|text| text.lines.get(i))
                        .map(|line| {
                            line.spans
                                .iter()
                                .map(|span| {
                                    Span::styled(
                                        span.text.clone(),
                                        highlight::style_for_class(span.class, theme),
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_else(|| {
                            vec![Span::styled(
                                raw.clone(),
                                Style::default().fg(theme.text.to_color()),
                            )]
                        });
                    content_row(
                        format!("{:>5} ", i + 1),
                        spans,
                        selected_range && i >= start && i <= end,
                        i == state.cursor_line,
                        theme,
                    )
                })
                .collect()
        }
        BrowseScope::BranchChanges => {
            let Some(file) = state.selected_diff_file() else {
                return Vec::new();
            };
            let locations = file.addressable_lines();
            let texts = file.addressable_line_texts();
            locations
                .iter()
                .enumerate()
                .map(|(i, location)| {
                    let text = texts.get(i).cloned().unwrap_or_default();
                    let (marker, color) = match (location.old_line, location.new_line) {
                        (None, Some(_)) => ("+", theme.success.to_color()),
                        (Some(_), None) => ("-", theme.danger.to_color()),
                        _ => (" ", theme.text.to_color()),
                    };
                    let number = location.new_line.or(location.old_line).unwrap_or(0);
                    content_row(
                        format!("{number:>5} {marker}"),
                        vec![Span::styled(text, Style::default().fg(color))],
                        selected_range && i >= start && i <= end,
                        i == state.cursor_line,
                        theme,
                    )
                })
                .collect()
        }
    }
}

fn content_row(
    gutter: String,
    body: Vec<Span<'static>>,
    in_selection: bool,
    is_cursor: bool,
    theme: &Theme,
) -> Line<'static> {
    let mut spans = vec![Span::styled(
        gutter,
        Style::default().fg(if is_cursor {
            theme.primary.to_color()
        } else {
            theme.text_muted.to_color()
        }),
    )];
    if in_selection {
        // Repaint the row onto the selection background, keeping the syntax
        // foregrounds so highlighted code stays readable inside a range.
        spans.extend(body.into_iter().map(|span| {
            let style = span.style.bg(theme.effective_selection_bg());
            Span::styled(span.content, style)
        }));
    } else {
        spans.extend(body);
    }
    Line::from(spans)
}

fn highlight_content(state: &LearningViewState) -> Option<highlight::HighlightedText> {
    let path = state.content_path.as_deref()?;
    if state.content.len() > MAX_HIGHLIGHT_LINES {
        return None;
    }
    let source = state.content.join("\n");
    Some(highlight::highlight_source(highlight::HighlightRequest {
        path: Some(Path::new(path)),
        language_hint: None,
        source: &source,
    }))
}

// ── Q&A history ──────────────────────────────────────────────

fn draw_qa_list(frame: &mut Frame, area: Rect, state: &mut LearningViewState, theme: &Theme) {
    let focused = state.focus == LearningFocus::Qa;
    let block = pane_block(" Questions ", focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    if state.qa.is_empty() {
        let lines = vec![
            Line::from(Span::styled(
                " No questions yet.",
                Style::default().fg(theme.text_muted.to_color()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " Press e to have something explained,",
                Style::default().fg(theme.text_muted.to_color()),
            )),
            Line::from(Span::styled(
                " or t to pick a starter question.",
                Style::default().fg(theme.text_muted.to_color()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " No question is too basic.",
                Style::default().fg(theme.text_muted.to_color()),
            )),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        return;
    }

    let visible_entries = (inner.height as usize) / QA_ROW_HEIGHT;
    if visible_entries == 0 {
        return;
    }
    state.qa_scroll = keep_in_view(state.qa_scroll, state.selected_qa, visible_entries);

    let width = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    for (i, qa) in state
        .qa
        .iter()
        .enumerate()
        .skip(state.qa_scroll)
        .take(visible_entries)
    {
        let selected = i == state.selected_qa;
        let indented = qa.parent_qa_id.is_some();
        let drift = state.anchor_drift.get(&qa.id).copied();
        lines.push(qa_headline(qa, drift, selected, indented, theme));
        lines.push(qa_question_line(qa, selected, indented, width, theme));
    }
    frame.render_widget(Paragraph::new(lines), inner);

    draw_scrollbar(
        frame,
        inner,
        state.qa.len(),
        state.qa_scroll,
        visible_entries,
    );
}

fn qa_headline(
    qa: &LearningQa,
    drift: Option<LearningAnchorDrift>,
    selected: bool,
    indented: bool,
    theme: &Theme,
) -> Line<'static> {
    let intent_color = match qa.intent {
        LearningQaIntent::Explain => theme.info.to_color(),
        LearningQaIntent::Action => theme.warning.to_color(),
    };
    let status_color = match qa.status {
        LearningQaStatus::Answered => theme.success.to_color(),
        LearningQaStatus::Failed => theme.danger.to_color(),
        _ => theme.warning.to_color(),
    };

    let mut spans = vec![
        Span::styled(
            if selected { "› " } else { "  " },
            Style::default().fg(theme.primary.to_color()),
        ),
        Span::styled(
            if indented { "└ " } else { "" },
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled(
            qa.intent.marker(),
            Style::default()
                .fg(intent_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default()),
        Span::styled(qa.status.word(), Style::default().fg(status_color)),
    ];
    // Ahead of even the acted-on markers: this one says the row's line numbers
    // can't be trusted, and a reader who doesn't see it has no way to tell a
    // stale anchor from an answer that was always wrong.
    if let Some(drift) = drift {
        spans.push(Span::styled(
            format!("  {}", drift.marker()),
            Style::default().fg(if drift.is_lost() {
                theme.danger.to_color()
            } else {
                theme.warning.to_color()
            }),
        ));
    }
    // Markers before provenance: this pane is narrow enough that the headline
    // overflows, and the renderer truncates from the right. "You already acted
    // on this" is worth more than which harness answered, so the harness is
    // what gets dropped.
    if qa.todo_id.is_some() {
        spans.push(Span::styled(
            "  → TODO",
            Style::default().fg(theme.success.to_color()),
        ));
    }
    if qa.spawned_session_id.is_some() {
        spans.push(Span::styled(
            "  → session",
            Style::default().fg(theme.success.to_color()),
        ));
    }
    spans.push(Span::styled(
        format!("  {} · {}", qa.harness.display_name(), qa.run_description()),
        Style::default().fg(theme.text_muted.to_color()),
    ));
    Line::from(spans)
}

fn qa_question_line(
    qa: &LearningQa,
    selected: bool,
    indented: bool,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let indent = if indented { "      " } else { "    " };
    let text = first_line(&qa.question);
    let style = if selected {
        Style::default()
            .fg(theme.text.to_color())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text.to_color())
    };
    Line::from(vec![
        Span::raw(indent),
        Span::styled(
            truncate_right(&text, width.saturating_sub(indent.len())),
            style,
        ),
    ])
}

// ── answer pane ──────────────────────────────────────────────

fn draw_answer(frame: &mut Frame, state: &mut LearningViewState, theme: &Theme) {
    let Some(qa) = state.qa.get(state.selected_qa).cloned() else {
        return;
    };
    let area = centered_rect(86, 86, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let block = Block::default()
        .title(format!(
            " {} · {} ",
            qa.intent.label(),
            qa.anchor.describe(qa.file_path.as_deref())
        ))
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_header_bg()))
        .border_style(
            Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 5 {
        return;
    }

    // The overlay's banner sits behind this pane, so a refusal raised by a key
    // pressed *in here* — `D` on an answer that already read the repo — would
    // otherwise be invisible until the pane is closed, which is precisely the
    // silently-swallowed keypress the mode is meant not to have.
    let banner = match (&state.error, &state.notice) {
        (Some(error), _) => Some((error.clone(), theme.danger.to_color())),
        (None, Some(notice)) => Some((notice.clone(), theme.info.to_color())),
        (None, None) => None,
    };
    // A drifted anchor gets its own line under the header rather than a clause
    // in the title, because the title is where the *stored* range is printed
    // and that is the claim being corrected. Two rows, since the sentence runs
    // past one at any realistic pane width.
    // Built up front so the height below is asked of the very widget that will
    // draw it: character-count ÷ width under-counts word wrapping, and the row
    // it drops is the last one — the clause saying the answer is still good.
    let drift_para = state.drift_for(&qa.id).map(|drift| {
        let text = format!("⚠ {}", drift.describe(qa.anchor.line_range_for_display()));
        Paragraph::new(Span::styled(
            text,
            Style::default().fg(if drift.is_lost() {
                theme.danger.to_color()
            } else {
                theme.warning.to_color()
            }),
        ))
        .style(Style::default().bg(theme.effective_header_bg()))
        .wrap(Wrap { trim: true })
    });
    let mut constraints = vec![Constraint::Length(3)];
    if let Some(para) = &drift_para {
        // Sized to what the paragraph renderer actually wraps to at this width
        // rather than a fixed two rows: the sentence runs to about 160
        // characters, which fits in two at 140 columns and needs three by 80 —
        // and a sentence clipped mid-clause is how "the answer below is
        // unchanged" stops being said at exactly the widths where the
        // reassurance matters most. The only ceiling is what the pane can
        // spare: header, footer, banner, and one row of answer come first,
        // because a drift note that pushed the answer off screen would be
        // trading one silence for another.
        let reserved = 3 + 2 + 1 + u16::from(banner.is_some());
        let max_rows = inner.height.saturating_sub(reserved).max(1);
        let rows = (para.line_count(inner.width) as u16).clamp(1, max_rows);
        constraints.push(Constraint::Length(rows));
    }
    constraints.push(Constraint::Min(1));
    if banner.is_some() {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(2));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);
    let body_chunk = chunks[if drift_para.is_some() { 2 } else { 1 }];
    let footer_chunk = chunks[chunks.len() - 1];
    if let Some((message, color)) = &banner {
        frame.render_widget(
            Paragraph::new(Span::styled(message.clone(), Style::default().fg(*color)))
                .style(Style::default().bg(theme.effective_header_bg()))
                .wrap(Wrap { trim: true }),
            chunks[chunks.len() - 2],
        );
    }
    if let Some(para) = drift_para {
        frame.render_widget(para, chunks[1]);
    }

    let header = Paragraph::new(vec![
        Line::from(Span::styled(
            qa.question.clone(),
            Style::default()
                .fg(theme.text.to_color())
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            answer_provenance(&qa),
            Style::default().fg(theme.text_muted.to_color()),
        )),
    ])
    .style(Style::default().bg(theme.effective_header_bg()))
    .wrap(Wrap { trim: true });
    frame.render_widget(header, chunks[0]);

    match (&qa.answer, &qa.error) {
        (Some(answer), _) => {
            let source = qa
                .file_path
                .clone()
                .unwrap_or_else(|| "answer.md".to_string());
            super::markdown::draw_markdown_document(
                frame,
                body_chunk,
                answer,
                Path::new(&source),
                &mut state.answer_scroll,
                &mut state.answer_rendered_width,
                &mut state.answer_rendered_lines,
                theme,
                None,
            );
        }
        (None, Some(error)) => {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    error.clone(),
                    Style::default().fg(theme.danger.to_color()),
                ))
                .style(Style::default().bg(theme.effective_header_bg()))
                .wrap(Wrap { trim: true }),
                body_chunk,
            );
        }
        (None, None) => {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "Still generating — this stays interactive, so you can keep browsing.",
                    Style::default().fg(theme.text_muted.to_color()),
                ))
                .style(Style::default().bg(theme.effective_header_bg()))
                .wrap(Wrap { trim: true }),
                body_chunk,
            );
        }
    }

    frame.render_widget(
        Paragraph::new(answer_footer(&qa, footer_chunk.width as usize, theme))
            .style(Style::default().bg(theme.effective_header_bg())),
        footer_chunk,
    );
}

/// One key hint in the answer pane's footer: the key and what it does.
struct AnswerHint {
    key: &'static str,
    label: &'static str,
    /// Order this hint is given up in when the line doesn't fit — highest
    /// first. `None` never drops.
    drop_rank: Option<u8>,
}

/// The answer pane's key footer, fitted to `width`.
///
/// Two lines, split by what they are for: what you can *do* with this answer on
/// top, how to move around it underneath. One line stopped being enough once
/// keeping an answer joined following it up, sending it deeper, and re-filing
/// it — the pane is a percentage of the terminal, so at 110 columns it has
/// about 92 inner columns, and a single line of all eight hints wants over 150.
/// Splitting them costs one row of answer text and buys every action being
/// visible where the answer is read, which is where they are reached for.
///
/// Each line is still fitted independently, because a narrow terminal can
/// overrun either: the widget truncates from the right, which would take `Esc
/// back to browsing` off a modal with no other way out. Hints are dropped
/// instead, least useful first — the scrolling keys that duplicate `j/k`, then
/// re-filing, a bookkeeping gesture rather than a way to learn anything, then
/// handing the answer to a live agent. `F`, `D`, `a`, `j/k` and `Esc` are never
/// dropped.
///
/// Hints for keys the selected row would refuse are not shown at all — a
/// deep-dive row cannot be sent deeper, and an unanswered one cannot be
/// followed up or kept — so the footer never advertises a keypress that answers
/// with a banner.
///
/// The two asking keys swap order by intent. On a change request the answer
/// was proposed without the repository open, so checking it against the real
/// code earns its place ahead of continuing the conversation; on an
/// explanation, the next question is the likelier move.
fn answer_footer(qa: &LearningQa, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let follow_up = qa.answer.is_some().then_some(AnswerHint {
        key: "F",
        label: "ask a follow-up",
        drop_rank: None,
    });
    let deep_dive = (!qa.status.is_in_flight() && qa.run_mode == LearningRunMode::NoTools)
        .then_some(AnswerHint {
            key: "D",
            label: "ask again, reading the repo",
            drop_rank: None,
        });
    let asking = match qa.intent {
        LearningQaIntent::Action => [deep_dive, follow_up],
        LearningQaIntent::Explain => [follow_up, deep_dive],
    };
    let mut actions: Vec<AnswerHint> = asking.into_iter().flatten().collect();
    // Offered on an answered row either way: on a row that already produced an
    // item the key opens it rather than making a second, and saying which of
    // the two will happen is the point of the label.
    if qa.answer.is_some() {
        actions.push(AnswerHint {
            key: "a",
            label: match qa.todo_id {
                Some(_) => "open its TODO item",
                None => "keep this as a to-do",
            },
            drop_rank: None,
        });
    }
    // The one key here that leaves the read-only overlay. Offered last because
    // it is the least likely next move while reading, but dropped *after*
    // re-filing: an answer you cannot act on is worth more than a label.
    if !qa.status.is_in_flight() {
        actions.push(AnswerHint {
            key: "S",
            // Terse for a reason: with five hints on the line, the pane's ~118
            // inner columns at a 140-column terminal leave 22 for this one, and
            // going over costs the whole `i` hint.
            label: match qa.spawned_session_id {
                Some(_) => "back to its session",
                None => "hand to a live agent",
            },
            drop_rank: Some(1),
        });
    }
    actions.push(AnswerHint {
        key: "i",
        label: match qa.intent {
            LearningQaIntent::Explain => "file as a change",
            LearningQaIntent::Action => "file as a note",
        },
        drop_rank: Some(2),
    });

    let moving = vec![
        AnswerHint {
            key: "j/k",
            label: "scroll",
            drop_rank: None,
        },
        AnswerHint {
            key: "PgUp/PgDn",
            label: "page",
            drop_rank: Some(1),
        },
        AnswerHint {
            key: "g/G",
            label: "top/bottom",
            drop_rank: Some(2),
        },
        AnswerHint {
            key: "Esc",
            label: "back to browsing",
            drop_rank: None,
        },
    ];

    vec![
        hint_line(fit_hints(actions, width), theme),
        hint_line(fit_hints(moving, width), theme),
    ]
}

/// Drop hints, highest `drop_rank` first, until the line fits `width`.
fn fit_hints(mut hints: Vec<AnswerHint>, width: usize) -> Vec<AnswerHint> {
    // Widths include the two-space gap every hint but the last carries.
    let cost = |hint: &AnswerHint| hint.key.chars().count() + 1 + hint.label.chars().count() + 2;
    let mut total: usize = hints.iter().map(cost).sum::<usize>().saturating_sub(2);
    while total > width {
        let Some(victim) = hints
            .iter()
            .enumerate()
            .filter_map(|(i, hint)| hint.drop_rank.map(|rank| (rank, i)))
            .max()
            .map(|(_, i)| i)
        else {
            break;
        };
        total -= cost(&hints[victim]);
        hints.remove(victim);
    }
    hints
}

fn hint_line(hints: Vec<AnswerHint>, theme: &Theme) -> Line<'static> {
    let key_style = Style::default().fg(theme.warning.to_color());
    let word_style = Style::default().fg(theme.text_muted.to_color());
    let last = hints.len().saturating_sub(1);
    let mut spans = Vec::new();
    for (i, hint) in hints.iter().enumerate() {
        spans.push(Span::styled(hint.key, key_style));
        spans.push(Span::styled(
            if i == last {
                format!(" {}", hint.label)
            } else {
                format!(" {}  ", hint.label)
            },
            word_style,
        ));
    }
    Line::from(spans)
}

// ── question prompt ──────────────────────────────────────────

fn draw_question(frame: &mut Frame, state: &mut LearningViewState, theme: &Theme) {
    let area = centered_rect(72, 46, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let Some(question) = &mut state.question else {
        return;
    };
    let block = Block::default()
        .title(format!(
            " {} · Answer with {} (F2) ",
            question.intent.label(),
            state.harness.display_name()
        ))
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 5 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(" About: ", Style::default().fg(theme.text_muted.to_color())),
                Span::styled(
                    question.anchor.describe(question.file_path.as_deref()),
                    Style::default()
                        .fg(theme.info.to_color())
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(Span::styled(
                match (
                    question.parent_qa_id.is_some(),
                    LearningRunMode::for_question(question.anchor, &state.harness),
                ) {
                    (true, LearningRunMode::DeepDive) => " Follow-up · read-only repository access",
                    (false, LearningRunMode::DeepDive) => {
                        " The agent reads the project (read-only)."
                    }
                    (true, LearningRunMode::NoTools) => {
                        " Following up on the answer you were reading."
                    }
                    (false, LearningRunMode::NoTools) => {
                        " The agent sees this selection and the file around it."
                    }
                },
                Style::default().fg(theme.text_muted.to_color()),
            )),
        ]),
        chunks[0],
    );

    draw_question_editor(frame, chunks[1], question, theme);

    let key = Style::default().fg(theme.warning.to_color());
    let word = Style::default().fg(theme.text_muted.to_color());
    let vim = question.editor.vim_mode();
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(" Tab", key),
                Span::styled(" ask  ", word),
                Span::styled("Esc", key),
                Span::styled(" cancel  ", word),
                Span::styled("Ctrl+P", key),
                Span::styled(" starters  ", word),
                Span::styled("Ctrl+E", key),
                Span::styled(" intent", word),
            ]),
            Line::from(Span::styled(
                match vim {
                    Some(mode) => format!(" vim: {mode:?} (Ctrl+T to leave vim mode)"),
                    None => " Your agent's usual charges apply.".to_string(),
                },
                Style::default().fg(theme.text_muted.to_color()),
            )),
        ]),
        chunks[2],
    );
}

fn draw_question_editor(
    frame: &mut Frame,
    area: Rect,
    question: &mut LearningQuestionEditor,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let lines = editor_lines(
        &question.editor,
        theme,
        "Type your question — plain English is fine.",
    );
    let wrap_width = area.width.saturating_sub(1).max(1) as usize;
    let total = count_wrapped_editor_lines(&lines, wrap_width);
    sync_editor_scroll(
        &question.editor,
        &mut question.scroll,
        &mut question.sync_to_cursor,
        area.height as usize,
        wrap_width,
        total,
    );
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((question.scroll as u16, 0)),
        area,
    );
}

// ── keep this as a to-do ─────────────────────────────────────

/// The confirmation for turning an answer into a TODO item.
///
/// It leads with what pressing Enter will and won't do, in those words: this is
/// the one place in Learning Mode where a keypress writes something, and the
/// user has been told all along that the mode changes nothing. The distinction
/// — a note about the code, not a change to it — has to survive being read
/// quickly.
fn draw_action_editor(frame: &mut Frame, state: &mut LearningViewState, theme: &Theme) {
    let area = centered_rect(72, 60, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let Some(editor) = &mut state.action_editor else {
        return;
    };
    let block = Block::default()
        .title(" Keep this as a to-do ")
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 8 {
        return;
    }

    let mut constraints = vec![
        // A blank row under the promise, so the two lines that draw the line
        // between a note and an edit don't run into the title prompt.
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(1),
    ];
    if editor.error.is_some() {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(1));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);

    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(
                " This adds a note to this project's TODO list.",
                Style::default().fg(theme.text.to_color()),
            )),
            Line::from(Span::styled(
                " It writes a note about your code, not a change to it.",
                Style::default().fg(theme.success.to_color()),
            )),
        ]),
        chunks[0],
    );

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " Title — edit it, the suggestion is only the answer's first line:",
            Style::default().fg(theme.text_muted.to_color()),
        ))),
        chunks[1],
    );

    let lines = editor_lines(&editor.title, theme, "Type a title for this note.");
    let wrap_width = chunks[2].width.saturating_sub(1).max(1) as usize;
    let total = count_wrapped_editor_lines(&lines, wrap_width);
    sync_editor_scroll(
        &editor.title,
        &mut editor.scroll,
        &mut editor.sync_to_cursor,
        chunks[2].height as usize,
        wrap_width,
        total,
    );
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((editor.scroll as u16, 0)),
        chunks[2],
    );

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " The note will say:",
            Style::default().fg(theme.text_muted.to_color()),
        ))),
        chunks[3],
    );
    // Truncated rather than wrapped, and marked where it was cut: the preview
    // is here so nothing about the note is a surprise, and a line clipped
    // silently at the pane edge would read as a note that stops mid-sentence.
    let body_width = chunks[4].width.saturating_sub(1) as usize;
    frame.render_widget(
        Paragraph::new(
            editor
                .body
                .lines()
                .map(|line| {
                    Line::from(Span::styled(
                        format!(" {}", truncate_right(line, body_width)),
                        Style::default().fg(theme.text_muted.to_color()),
                    ))
                })
                .collect::<Vec<_>>(),
        ),
        chunks[4],
    );

    let mut idx = 5;
    if let Some(error) = &editor.error {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {error}"),
                Style::default().fg(theme.danger.to_color()),
            ))),
            chunks[idx],
        );
        idx += 1;
    }

    let key = Style::default().fg(theme.warning.to_color());
    let word = Style::default().fg(theme.text_muted.to_color());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" Enter", key),
            Span::styled(" add it to the list  ", word),
            Span::styled("Esc", key),
            Span::styled(" cancel — nothing is written", word),
        ])),
        chunks[idx],
    );
}

// ── pickers ──────────────────────────────────────────────────

fn draw_starter_picker(frame: &mut Frame, picker: &LearningStarterPicker, theme: &Theme) {
    let screen = frame.area();
    let area = centered_rect(
        if screen.width < 100 { 90 } else { 72 },
        if screen.height < 34 { 82 } else { 58 },
        screen,
    );
    crate::ui::draw_modal_overlay(frame, area, theme);

    let block = Block::default()
        .title(" Starter questions ")
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = vec![
        Line::from(Span::styled(
            " Pick a question to edit before asking.",
            Style::default().fg(theme.text_muted.to_color()),
        )),
        Line::from(""),
    ];
    for (row, index) in picker.indices.iter().enumerate() {
        let Some(preset) = STARTER_QUESTIONS.get(*index) else {
            continue;
        };
        let selected = row == picker.selected;
        let style = if selected {
            Style::default()
                .fg(theme.shortcut_text.to_color())
                .bg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text.to_color())
        };
        lines.push(Line::from(vec![
            Span::styled(if selected { " › " } else { "   " }, style),
            Span::styled(preset.text.to_string(), style),
        ]));
        lines.push(Line::from(Span::styled(
            format!("     {}", preset.intent.label()),
            Style::default().fg(theme.text_muted.to_color()),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(" j/k", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " choose  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " preview  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
    ]));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_harness_picker(frame: &mut Frame, picker: &LearningHarnessPicker, theme: &Theme) {
    let area = centered_rect(52, 40, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let block = Block::default()
        .title(" Which agent answers your questions? ")
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = vec![
        Line::from(Span::styled(
            " Already set to a working default — you never have to change this.",
            Style::default().fg(theme.text_muted.to_color()),
        )),
        Line::from(""),
    ];
    for (index, harness) in picker.harnesses.iter().enumerate() {
        let style = if index == picker.selected {
            Style::default()
                .fg(theme.shortcut_text.to_color())
                .bg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text.to_color())
        };
        lines.push(Line::from(Span::styled(
            format!("  {}", harness.display_name()),
            style,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(" Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " use this one  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " keep what I had",
            Style::default().fg(theme.text_muted.to_color()),
        ),
    ]));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

// ── welcome and help ─────────────────────────────────────────

fn draw_intro(frame: &mut Frame, theme: &Theme) {
    let screen = frame.area();
    let width = screen.width.min(68);
    let height = screen.height.min(13);
    let area = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    crate::ui::draw_modal_overlay(frame, area, theme);
    let key = Style::default().fg(theme.warning.to_color());
    let lines = vec![
        Line::styled(
            " Get to know this project",
            Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
        Line::from(" Take a short tour or explore a file at your own pace."),
        Line::from(" Questions are editable. Only Tab in the editor asks the agent."),
        Line::styled(
            " Learning Mode is read-only. Your files stay unchanged.",
            Style::default().fg(theme.success.to_color()),
        ),
        Line::from(""),
        Line::from(vec![
            Span::styled(" Enter", key),
            Span::raw("   Preview the tour question"),
        ]),
        Line::from(vec![
            Span::styled(" t", key),
            Span::raw("       Choose a starter question"),
        ]),
        Line::from(vec![
            Span::styled(" Esc", key),
            Span::raw("     Browse files"),
        ]),
        Line::from(vec![
            Span::styled(" ?", key),
            Span::raw("       See all shortcuts"),
        ]),
    ];
    let block = Block::default()
        .title(" Learning Mode ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.primary.to_color()));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .style(
                Style::default()
                    .bg(theme.effective_bg())
                    .fg(theme.text.to_color()),
            ),
        area,
    );
}

fn draw_help(frame: &mut Frame, state: &mut LearningViewState, theme: &Theme) {
    let area = centered_rect(78, 84, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let block = Block::default()
        .title(" Learning Mode ")
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(
            Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 3 {
        return;
    }

    let body_area = Rect::new(inner.x, inner.y, inner.width, inner.height - 1);
    let hint_area = Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);

    let lines = help_lines(theme);
    let visible = body_area.height as usize;
    let max_scroll = lines.len().saturating_sub(visible);
    state.help_scroll = state.help_scroll.min(max_scroll);
    let shown: Vec<Line> = lines
        .iter()
        .skip(state.help_scroll)
        .take(visible)
        .cloned()
        .collect();
    frame.render_widget(Paragraph::new(shown), body_area);

    draw_scrollbar(frame, body_area, lines.len(), state.help_scroll, visible);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" j/k", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                " scroll  ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled("Esc/?", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                " start browsing",
                Style::default().fg(theme.text_muted.to_color()),
            ),
        ])),
        hint_area,
    );
}

fn help_lines(theme: &Theme) -> Vec<Line<'static>> {
    let body = Style::default().fg(theme.text.to_color());
    let muted = Style::default().fg(theme.text_muted.to_color());
    let heading = Style::default()
        .fg(theme.primary.to_color())
        .add_modifier(Modifier::BOLD);
    let key = Style::default().fg(theme.warning.to_color());

    let mut lines = vec![
        Line::from(Span::styled(
            " Read code you didn't write, and ask an agent about it.",
            body,
        )),
        Line::from(""),
        Line::from(Span::styled(
            " Nothing here changes your files. The viewer is read-only: you can",
            Style::default().fg(theme.success.to_color()),
        )),
        Line::from(Span::styled(
            " browse and ask anything without risking the project.",
            Style::default().fg(theme.success.to_color()),
        )),
        Line::from(""),
        Line::from(Span::styled(" No question is too basic.", body)),
        Line::from(""),
        Line::from(Span::styled(" Two ways to ask", heading)),
    ];

    for (k, text) in [
        (
            "e",
            "explain this to me — a teaching answer, no changes proposed",
        ),
        (
            "c",
            "ask for a change — a concrete proposal you can act on later",
        ),
        (
            "t",
            "starter questions — presets to edit, for when you're not sure",
        ),
        (
            "F",
            "ask a follow-up — the agent keeps the answer you just read",
        ),
        (
            "D",
            "ask again, letting the agent read the repo — slower, but it checks",
        ),
        (
            "i",
            "re-file an entry as the other kind — the answer itself is kept",
        ),
        (
            "a",
            "keep an answer as a to-do — adds a note to the list, not a change",
        ),
        (
            "S",
            "hand an answer to a live agent — that one can change files",
        ),
    ] {
        lines.push(key_row(k, text, key, body));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Finding your way around",
        heading,
    )));
    for (k, text) in [
        ("j/k", "move the cursor in whichever pane has focus"),
        (
            "Enter",
            "on Tour the project, preview a read-only tour question",
        ),
        (
            "Enter",
            "on Learn this change, preview a lesson on what this branch changed",
        ),
        (
            "Tab",
            "move between the file list, the code, and your questions",
        ),
        (
            "Enter",
            "open or close a folder, open a file, or read an answer",
        ),
        ("l", "open the folder under the cursor, or step into it"),
        ("h", "close the folder, or step out to the one above"),
        ("Z", "open every folder in the project, or fold them all"),
        ("z", "fold or unfold the Start here group"),
    ] {
        lines.push(key_row(k, text, key, body));
    }
    lines.push(Line::from(Span::styled(
        " Folders are for finding files — resting on one changes nothing about",
        muted,
    )));
    lines.push(Line::from(Span::styled(
        " the question you have lined up.",
        muted,
    )));

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " What a question is about",
        heading,
    )));
    for (k, text) in [
        ("v / V", "start a line range / drop back to one line"),
        ("f", "the whole file"),
        ("P", "the whole project"),
        ("x", "the change under the cursor (branch changes only)"),
    ] {
        lines.push(key_row(k, text, key, body));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(" Settings", heading)));
    for (k, text) in [
        (
            "s",
            "switch between all files and just this branch's changes",
        ),
        (
            "L",
            "newcomer answers (terms defined, what to read next) or familiar",
        ),
        (
            "m / F2",
            "switch agents with m while browsing or F2 while editing",
        ),
        ("q / Esc", "close Learning Mode"),
    ] {
        lines.push(key_row(k, text, key, body));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(" Worth knowing", heading)));
    for note in [
        " Explaining and asking for a change are separate, and both optional.",
        " Answers are generated by the agent CLI you picked, so each question",
        " costs whatever that agent costs.",
        " Asking doesn't block anything — keep browsing while an answer arrives.",
        " Most answers only see the code on screen, so they can name files or",
        " lines that don't exist. D re-asks with the repo open, so the agent",
        " can go and check. The first answer is kept either way.",
        " S is the one way out of read-only: it opens a normal agent session,",
        " which can change files. The question is filled in for you, and",
        " nothing is sent until you press Enter on it.",
        " A question remembers the lines it was asked about. When the code",
        " later moves, the entry is marked moved and the answer tells you",
        " where it went; when it's gone, it's marked anchor lost. Either way",
        " the question and the answer are kept exactly as they were.",
    ] {
        lines.push(Line::from(Span::styled(note, muted)));
    }

    lines
}

// ── small helpers ────────────────────────────────────────────

/// Where an answer came from, in one line: who produced it, how much it was
/// allowed to read, and who it was written for.
///
/// The status is carried by the opening verb rather than repeated at the end —
/// "answered by Claude … · answered" said it twice, and said "answered by" of
/// a row that hadn't answered.
fn answer_provenance(qa: &LearningQa) -> String {
    let who = qa.harness.display_name();
    let lead = match qa.status {
        LearningQaStatus::Answered => format!("answered by {who}"),
        LearningQaStatus::Running => format!("{who} is answering"),
        LearningQaStatus::Pending => format!("queued for {who}"),
        LearningQaStatus::Failed => format!("{who} couldn't answer"),
    };
    format!(
        "{lead} · {} · written for a {} reader",
        qa.run_description(),
        qa.level.as_str()
    )
}

/// One `key — what it does` row in the help overlay.
fn key_row(k: &str, text: &str, key: Style, body: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("   {k:<10}"), key),
        Span::styled(text.to_string(), body),
    ])
}

fn pane_block(title: &str, focused: bool, theme: &Theme) -> Block<'static> {
    Block::default()
        .title(title.to_string())
        .borders(Borders::ALL)
        .border_style(if focused {
            Style::default()
                .fg(theme.border_focus.to_color())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.border.to_color())
        })
}

/// Smallest scroll offset that keeps `selected` inside a `visible`-row window.
fn keep_in_view(scroll: usize, selected: usize, visible: usize) -> usize {
    if visible == 0 {
        return scroll;
    }
    if selected < scroll {
        selected
    } else if selected >= scroll + visible {
        selected + 1 - visible
    } else {
        scroll
    }
}

fn draw_scrollbar(frame: &mut Frame, area: Rect, total: usize, position: usize, visible: usize) {
    if total <= visible || area.height == 0 {
        return;
    }
    let scrollbar = Scrollbar::default()
        .orientation(ScrollbarOrientation::VerticalRight)
        .begin_symbol(Some("↑"))
        .end_symbol(Some("↓"));
    let mut scrollbar_state = ScrollbarState::new(total)
        .position(position)
        .viewport_content_length(visible);
    frame.render_stateful_widget(scrollbar, area, &mut scrollbar_state);
}

/// Keep the tail of a path: the filename matters more than the repo root it
/// sits under when the pane is narrow.
/// The last component of a repo-relative path — what a tree row is labelled
/// with, since its ancestors are already on screen above it.
fn leaf_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Two spaces per level. Deep trees are clamped so a long path can't push the
/// name itself off a narrow pane: past the clamp the rows stop stepping right,
/// which is worse than perfect but far better than an empty row.
fn indent(depth: usize) -> String {
    "  ".repeat(depth.min(MAX_INDENT_LEVELS))
}

/// How far tree rows step right before the indent stops growing.
const MAX_INDENT_LEVELS: usize = 6;

fn truncate_left(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(1);
    let mut out = String::from("…");
    out.extend(chars[chars.len() - keep..].iter());
    out
}

fn truncate_right(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return text.to_string();
    }
    let mut out: String = chars[..width.saturating_sub(1)].iter().collect();
    out.push('…');
    out
}

/// A question's first line, for the one-line history row.
fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeping_a_row_in_view_scrolls_only_when_it_has_to() {
        assert_eq!(keep_in_view(0, 3, 10), 0, "already visible");
        assert_eq!(keep_in_view(5, 2, 10), 2, "scrolled past it going up");
        assert_eq!(keep_in_view(0, 12, 10), 3, "just far enough down");
        assert_eq!(keep_in_view(4, 4, 0), 4, "no room to decide anything");
    }

    #[test]
    fn truncation_keeps_the_end_of_a_path_and_the_start_of_a_question() {
        assert_eq!(
            truncate_left("src/app/learning.rs", 40),
            "src/app/learning.rs"
        );
        assert_eq!(truncate_left("src/app/learning.rs", 10), "…arning.rs");
        assert_eq!(
            truncate_right("what does this do?", 40),
            "what does this do?"
        );
        assert_eq!(truncate_right("what does this do?", 10), "what does…");
    }

    #[test]
    fn a_multi_line_question_renders_as_its_first_line() {
        assert_eq!(first_line("  why this?\nand also that\n"), "why this?");
        assert_eq!(first_line(""), "");
    }

    // ── whole-overlay rendering ──────────────────────────────

    use crate::app::{LearningAnchorLoss, LearningLevel, LearningRunMode};
    use crate::project::AgentKind;
    use std::path::PathBuf;

    const ANSWER: &str = "\
## What this does

It walks the tree once, then:

- collects the paths
- drops anything ignored
- sorts what is left

```rust
let files = list_repo_files(workdir)?;
```

### Where to look next

`src/diff.rs` has the git plumbing.
";

    fn state() -> LearningViewState {
        let mut state = LearningViewState::new(
            "proj-1".to_string(),
            0,
            0,
            "amf".to_string(),
            "learning-mode".to_string(),
            PathBuf::from("/tmp/does-not-matter"),
            true,
            AgentKind::Claude,
            LearningLevel::Newcomer,
            "sess-1".to_string(),
        );
        state.content = vec!["fn main() {}".to_string(), "// second".to_string()];
        state.content_path = Some("src/main.rs".to_string());
        state
    }

    fn answered_qa() -> LearningQa {
        LearningQa {
            id: "qa-1".to_string(),
            session_id: "sess-1".to_string(),
            parent_qa_id: None,
            deep_dive_of: None,
            file_path: Some("src/main.rs".to_string()),
            anchor: LearningAnchor::Lines { start: 1, end: 2 },
            selection_text: "fn main() {}".to_string(),
            selection_is_diff: false,
            question: "What does this do?".to_string(),
            intent: LearningQaIntent::Explain,
            level: LearningLevel::Newcomer,
            answer: Some(ANSWER.to_string()),
            harness: AgentKind::Claude,
            run_mode: LearningRunMode::NoTools,
            status: LearningQaStatus::Answered,
            error: None,
            todo_id: None,
            spawned_session_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn render(state: &mut LearningViewState) -> String {
        render_at(state, 140, 44)
    }

    fn render_at(state: &mut LearningViewState, width: u16, height: u16) -> String {
        use ratatui::{Terminal, backend::TestBackend};

        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| draw_learning_view(frame, state, &Theme::default()))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn the_welcome_and_tour_show_how_to_begin_on_small_screens() {
        let mut state = state();
        state.entries = vec![LearningListEntry::ProjectTour];
        state.anchor = LearningAnchor::Project;
        state.content.clear();
        state.content_path = None;
        state.intro_open = true;
        let welcome = render_at(&mut state, 80, 24);
        assert!(welcome.contains("Preview the tour question"));
        assert!(welcome.contains("Browse files"));
        assert!(welcome.contains("See all shortcuts"));
        assert!(!welcome.contains("Two ways to ask"));
        state.intro_open = false;
        let screen = render_at(&mut state, 80, 24);
        assert!(screen.contains("read-only"));
        assert!(screen.contains("Agent: Claude (m)"));
        assert!(!screen.contains("asking questions here"));
        assert!(screen.contains("Take a project tour"));
        assert!(screen.contains("Enter preview tour"));
        assert!(!screen.contains("Nothing to show"));
        let mut qa = answered_qa();
        qa.anchor = LearningAnchor::Project;
        assert!(answer_provenance(&qa).contains("no repository access"));
        qa.run_mode = LearningRunMode::DeepDive;
        state.qa.push(qa);
        assert!(!render(&mut state).contains("D ask again"));
    }

    #[test]
    fn the_change_lesson_row_and_card_say_what_the_lesson_covers() {
        let mut state = state();
        state.scope = BrowseScope::BranchChanges;
        state.entries = vec![LearningListEntry::ChangeLesson];
        state.selected_entry = 0;
        state.anchor = LearningAnchor::Change;
        state.content.clear();
        state.content_path = None;
        let screen = render_at(&mut state, 120, 40);
        assert!(screen.contains("Learn this change"), "{screen}");
        assert!(screen.contains("before and after"), "{screen}");
        assert!(screen.contains("This branch's changes"), "{screen}");
        assert!(screen.contains("Enter preview lesson"), "{screen}");
    }

    #[test]
    fn project_tour_row_is_never_clipped_mid_word_at_80_and_120_columns() {
        for (width, height) in [(80, 30), (120, 40)] {
            let mut state = state();
            state.entries = vec![LearningListEntry::ProjectTour];
            state.selected_entry = 0;
            let screen = render_at(&mut state, width, height);
            assert!(
                screen.contains("Tour the project")
                    || screen.contains("Tour this whole project")
                    || screen.contains("Tour project"),
                "tour row clipped at {width}x{height}: {}",
                screen
                    .chars()
                    .collect::<Vec<_>>()
                    .chunks(width as usize)
                    .take(8)
                    .map(|r| r.iter().collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            assert!(
                !screen.contains("proj\u{2026}"),
                "{width}x{height}: {screen}"
            );
        }
    }

    fn dir_row(path: &str, depth: usize, expanded: bool, file_count: usize) -> LearningListEntry {
        LearningListEntry::Dir {
            path: path.to_string(),
            depth,
            expanded,
            file_count,
            truncated: 0,
        }
    }

    fn tree_file_row(path: &str, depth: usize) -> LearningListEntry {
        LearningListEntry::File {
            path: path.to_string(),
            group: LearningListGroup::Files,
            diff_index: None,
            depth,
        }
    }

    /// The defect Epic 7 exists to fix: the file pane is ~32 columns at a
    /// 140-column terminal, and a flat list rendered the full path there, so
    /// three files in the same folder read as three near-identical truncated
    /// stubs. A tree row shows the leaf name, which fits.
    #[test]
    fn a_deep_file_shows_its_name_not_a_truncated_path() {
        let mut state = state();
        state.entries = vec![
            dir_row("src", 0, true, 3),
            dir_row("src/app", 1, true, 2),
            tree_file_row("src/app/learning.rs", 2),
            tree_file_row("src/app/todos.rs", 2),
        ];
        let rendered = render(&mut state);

        assert!(rendered.contains("learning.rs"), "{rendered}");
        assert!(rendered.contains("todos.rs"), "{rendered}");
        // The full path is gone from the list — it belongs to the pane title,
        // which is where a name that no longer identifies a file gets resolved.
        assert!(
            !rendered.contains("src/app/learning.rs"),
            "the list should not be repeating the whole path"
        );
        // …and the pane title still carries it, since the leaf name alone
        // doesn't say which `learning.rs` this is.
        assert!(rendered.contains("src/main.rs"), "{rendered}");
    }

    /// A closed folder says how much it is hiding, so skipping it is a choice
    /// rather than a guess — and a folder truncated by the per-directory cap
    /// says that too, rather than looking complete.
    #[test]
    fn a_closed_folder_says_what_is_inside_it() {
        let mut state = state();
        state.entries = vec![
            dir_row("src", 0, false, 42),
            LearningListEntry::Dir {
                path: "generated".to_string(),
                depth: 0,
                expanded: true,
                file_count: 9000,
                truncated: 7000,
            },
        ];
        let rendered = render(&mut state);
        assert!(rendered.contains("src/ (42)"), "{rendered}");
        assert!(rendered.contains("+7000 not shown"), "{rendered}");
    }

    /// The plan's standing warning: this footer has truncated `q close` off
    /// the end twice already. The tree hint is added in the slot `x` gave up —
    /// `x` needs a diff and could only refuse in repo-tree scope anyway.
    #[test]
    fn the_tree_hint_fits_the_footer_beside_everything_else() {
        let mut state = state();
        state.entries = vec![dir_row("src", 0, true, 3), tree_file_row("src/main.rs", 1)];
        state.qa.push(answered_qa());

        let rendered = render(&mut state);
        assert!(rendered.contains("h/l folders"), "{rendered}");
        assert!(
            rendered.contains("q close"),
            "the tree hint pushed the way out off the end: {rendered}"
        );
        assert!(
            rendered.contains("D ask again, reading the repo"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("x this change"),
            "a key that can only refuse here should not be advertised here"
        );

        // Branch changes keeps `x` and drops the tree hint: that scope is flat.
        state.scope = BrowseScope::BranchChanges;
        let rendered = render(&mut state);
        assert!(rendered.contains("x this change"), "{rendered}");
        assert!(!rendered.contains("h/l folders"), "{rendered}");
        assert!(rendered.contains("q close"), "{rendered}");
    }

    #[test]
    fn the_footer_drops_whole_hints_at_80_columns_and_keeps_the_way_out() {
        let mut state = state();
        state.entries = vec![dir_row("src", 0, true, 3), tree_file_row("src/main.rs", 1)];
        state.qa.push(answered_qa());
        for (width, wide) in [(80u16, false), (120, true)] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 40)).unwrap();
            terminal
                .draw(|f| draw_learning_view(f, &mut state, &Theme::default()))
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            let rows: Vec<String> = (0..40)
                .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
                .collect();
            let footer = rows[38..].join("\n");
            assert!(footer.contains("q close"), "{width}: {footer}");
            assert!(footer.contains("? help"), "{width}: {footer}");
            assert!(footer.contains("e explain this to me"), "{width}: {footer}");
            // No hint is cut: every label that appears appears whole.
            for (stem, label) in [
                ("starter", "starter questions"),
                ("follow", "ask a follow-up"),
                ("to-do", "keep as a to-do"),
            ] {
                assert!(
                    !footer.contains(stem) || footer.contains(label),
                    "{width}: {label} cut mid-word: {footer}"
                );
            }
            if wide {
                assert!(footer.contains("t starter questions"), "{footer}");
                assert!(footer.contains("a keep as a to-do"), "{footer}");
            }
        }
    }

    /// Enter is the key someone who never finds `h`/`l` will press, so on a
    /// folder it says what it will do there.
    #[test]
    fn the_enter_hint_says_it_opens_a_folder_when_the_cursor_is_on_one() {
        let mut state = state();
        state.entries = vec![dir_row("src", 0, false, 3), tree_file_row("README.md", 0)];
        state.selected_entry = 0;
        assert!(render(&mut state).contains("Enter open/close folder"));

        state.selected_entry = 1;
        let rendered = render(&mut state);
        assert!(rendered.contains("Enter open"), "{rendered}");
        assert!(!rendered.contains("open/close folder"), "{rendered}");
    }

    #[test]
    fn the_header_says_what_the_mode_is_doing_and_that_it_is_read_only() {
        let mut state = state();
        let rendered = render(&mut state);

        assert!(rendered.contains("Learning Mode"));
        assert!(
            rendered.contains("read-only"),
            "the promise has to be visible"
        );
        assert!(rendered.contains("Showing:"), "browse scope");
        assert!(rendered.contains("Explaining for:"), "level");
        assert!(rendered.contains("Agent:"), "harness");
    }

    #[test]
    fn an_in_flight_count_appears_only_while_something_is_generating() {
        let mut state = state();
        assert!(!render(&mut state).contains("still generating"));

        let mut pending = answered_qa();
        pending.status = LearningQaStatus::Running;
        pending.answer = None;
        state.qa.push(pending);

        assert!(render(&mut state).contains("still generating"));
    }

    /// The plan's renderer check: a markdown answer with headings, a list, and
    /// a fenced code block comes out formatted rather than as raw source.
    #[test]
    fn a_markdown_answer_renders_formatted() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;

        let rendered = render(&mut state);

        assert!(rendered.contains("What this does"), "heading text");
        assert!(
            !rendered.contains("## What this does"),
            "the heading markers should be consumed by the renderer, not printed"
        );
        assert!(
            !rendered.contains("```"),
            "the fence markers should not survive into the output"
        );
        assert!(
            rendered.contains("list_repo_files"),
            "the code block's contents still render"
        );
        assert!(rendered.contains("collects the paths"), "list item");
        // The question and its provenance head the pane.
        assert!(rendered.contains("What does this do?"));
        assert!(rendered.contains("answered by"));
    }

    #[test]
    fn the_answer_pane_states_its_provenance_once() {
        let qa = answered_qa();
        let line = answer_provenance(&qa);
        assert_eq!(
            line,
            "answered by Claude · this file only · written for a newcomer reader"
        );
        assert_eq!(
            line.matches("answered").count(),
            1,
            "the status is the opening verb, not also a trailing word: {line}"
        );

        // A row that hasn't answered must not claim it was "answered by".
        for (status, expected) in [
            (LearningQaStatus::Running, "Claude is answering"),
            (LearningQaStatus::Pending, "queued for Claude"),
            (LearningQaStatus::Failed, "Claude couldn't answer"),
        ] {
            let mut pending = answered_qa();
            pending.status = status;
            let line = answer_provenance(&pending);
            assert!(line.starts_with(expected), "{line}");
            assert!(line.ends_with("written for a newcomer reader"), "{line}");
        }
    }

    #[test]
    fn a_long_answer_scrolls_to_its_end() {
        let mut state = state();
        let mut qa = answered_qa();
        // Long enough that the end is well past one screen.
        qa.answer = Some((1..=200).fold(String::new(), |mut acc, i| {
            acc.push_str(&format!("line {i} of the explanation\n\n"));
            acc
        }));
        state.qa.push(qa);
        state.answer_open = true;

        // First render measures the document; `usize::MAX / 2` is what the
        // scroll-to-bottom action stores before the real height is known.
        assert!(render(&mut state).contains("line 1 of the explanation"));

        state.answer_scroll = usize::MAX / 2;
        let rendered = render(&mut state);

        assert!(
            rendered.contains("line 200 of the explanation"),
            "scroll-to-bottom has to land on the last line, not past it"
        );
        assert!(
            state.answer_scroll < usize::MAX / 2,
            "the renderer clamps the stored scroll once it knows the height"
        );
    }

    /// The footer truncates from the right, so a key added to an already-full
    /// line is a key nobody sees — and the one it pushes off is `q close`.
    /// The Start here group and answer actions compete for this line.
    #[test]
    fn the_deep_dive_key_survives_the_footer_at_a_real_width() {
        let mut state = state();
        state.entries = vec![LearningListEntry::StartHereHeader];

        let rendered = render(&mut state);
        assert!(
            !rendered.contains("reading the repo"),
            "not offered before there is an answer to send deeper"
        );
        assert!(rendered.contains("z fold Start here"), "{rendered}");

        state.qa.push(answered_qa());
        let rendered = render(&mut state);
        assert!(
            rendered.contains("D ask again, reading the repo"),
            "{rendered}"
        );
        assert!(
            rendered.contains("F ask a follow-up"),
            "and it didn't push the follow-up key off the first line"
        );
        assert!(
            rendered.contains("q close"),
            "nor the quit key off the second: {rendered}"
        );
    }

    /// The pane is a percentage of the terminal, so its footer has to fit a
    /// narrow one. Truncation would take `Esc` — the only way out of a modal —
    /// off the end, so hints are dropped from the middle instead.
    #[test]
    fn the_answer_footer_keeps_the_way_out_and_the_actions_when_narrow() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;

        // Splitting actions from navigation is what buys room for all of them
        // at an ordinary terminal size.
        let wide = render(&mut state);
        for hint in [
            "F ask a follow-up",
            "D ask again, reading the repo",
            "a keep this as a to-do",
            "S hand to a live agent",
            "i file as a change",
            "j/k scroll",
            "PgUp/PgDn page",
            "g/G top/bottom",
            "Esc back to browsing",
        ] {
            assert!(wide.contains(hint), "missing {hint:?}: {wide}");
        }

        let narrow = render_at(&mut state, 100, 44);
        assert!(
            narrow.contains("Esc back to browsing"),
            "the way out survives first: {narrow}"
        );
        assert!(
            narrow.contains("D ask again, reading the repo"),
            "and so do the actions: {narrow}"
        );
        assert!(narrow.contains("F ask a follow-up"), "{narrow}");
        assert!(narrow.contains("a keep this as a to-do"), "{narrow}");
        assert!(
            narrow.contains("j/k scroll"),
            "the common scroll keys outlive the rarer ones: {narrow}"
        );
        assert!(
            !narrow.contains("i file as a change"),
            "bookkeeping is what gives way: {narrow}"
        );
        assert!(
            !narrow.contains("hand to a live agent"),
            "and then the one action you can still reach from the dashboard: {narrow}"
        );
    }

    /// A footer that offers a key the row will refuse is the same dead keypress
    /// as one that is clipped off the end.
    #[test]
    fn the_answer_footer_only_offers_keys_the_row_can_act_on() {
        let mut dived = state();
        let mut deep = answered_qa();
        deep.run_mode = LearningRunMode::DeepDive;
        dived.qa.push(deep);
        dived.answer_open = true;

        let rendered = render(&mut dived);
        assert!(
            !rendered.contains("ask again, reading the repo"),
            "this one already read it: {rendered}"
        );
        assert!(rendered.contains("F ask a follow-up"), "{rendered}");

        let mut waiting = state();
        let mut running = answered_qa();
        running.answer = None;
        running.status = LearningQaStatus::Running;
        waiting.qa.push(running);
        waiting.answer_open = true;

        let rendered = render(&mut waiting);
        assert!(
            !rendered.contains("ask a follow-up"),
            "nothing to follow up on yet: {rendered}"
        );
        assert!(
            !rendered.contains("ask again, reading the repo"),
            "nor to send deeper: {rendered}"
        );
        assert!(rendered.contains("Esc back to browsing"), "{rendered}");
    }

    /// The answer pane covers the overlay's banner, so a key refused from
    /// inside it — `D` on an answer that already read the repo — has to say so
    /// here or it reads as a dead key.
    #[test]
    fn a_refusal_raised_inside_the_answer_pane_is_visible_there() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;
        state.error = Some("That answer already read the repository.".to_string());

        let rendered = render(&mut state);
        assert!(
            rendered.contains("That answer already read the repository."),
            "{rendered}"
        );
        assert!(
            rendered.contains("Esc back to browsing"),
            "and the key footer is still there, not displaced: {rendered}"
        );
    }

    /// Re-filing has to be visible in the list, or the key did nothing a user
    /// can see.
    #[test]
    fn a_re_filed_entry_carries_the_other_marker() {
        let mut state = state();
        state.qa.push(answered_qa());
        let explained = render(&mut state);
        assert!(explained.contains("explain"), "{explained}");

        state.qa[0].intent = LearningQaIntent::Action;
        let refiled = render(&mut state);
        assert!(refiled.contains("change"), "{refiled}");
        assert!(
            refiled.contains("What does this do?"),
            "the question is untouched: {refiled}"
        );
    }

    /// A change request was proposed without the repository open, so checking
    /// it comes before continuing the conversation; on an explanation the next
    /// question is the likelier move. Ordering is the only thing intent
    /// changes about the actions — both keys work on both.
    #[test]
    fn the_answer_footer_leads_with_what_the_entry_kind_makes_likely() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;

        let explaining = render(&mut state);
        let follow = explaining.find("F ask a follow-up").unwrap();
        let deeper = explaining.find("D ask again").unwrap();
        assert!(follow < deeper, "an explanation leads with F: {explaining}");
        assert!(
            explaining.contains("i file as a change"),
            "and offers the other filing: {explaining}"
        );

        state.qa[0].intent = LearningQaIntent::Action;
        let changing = render(&mut state);
        let follow = changing.find("F ask a follow-up").unwrap();
        let deeper = changing.find("D ask again").unwrap();
        assert!(deeper < follow, "a change request leads with D: {changing}");
        assert!(
            changing.contains("i file as a note"),
            "and offers the way back: {changing}"
        );
    }

    /// An entry that already produced an item can still be acted on — the key
    /// opens that item instead of making a second — so the hint has to say
    /// which of the two will happen.
    #[test]
    fn the_keep_hint_says_whether_it_would_add_or_open() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;
        assert!(render(&mut state).contains("a keep this as a to-do"));

        state.qa[0].todo_id = Some("todo-1".to_string());
        let kept = render(&mut state);
        assert!(kept.contains("a open its TODO item"), "{kept}");
        assert!(
            !kept.contains("a keep this as a to-do"),
            "it would not add a second: {kept}"
        );
    }

    /// Same reasoning as the keep hint: a row that already opened a session
    /// jumps back to it rather than starting a second, so the footer says which
    /// of the two the key will do.
    #[test]
    fn the_escalation_hint_says_whether_it_would_start_or_return() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;
        assert!(render(&mut state).contains("S hand to a live agent"));

        state.qa[0].spawned_session_id = Some("sess-9".to_string());
        let linked = render(&mut state);
        assert!(linked.contains("S back to its session"), "{linked}");
        assert!(
            !linked.contains("S hand to a live agent"),
            "it would not start a second: {linked}"
        );
    }

    /// This is the one keypress in Learning Mode that writes anything, and the
    /// mode has spent every other screen promising that it doesn't. The dialog
    /// has to draw that line itself.
    #[test]
    fn the_keep_confirmation_says_what_it_will_and_will_not_do() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.action_editor = Some(crate::app::LearningActionEditor {
            qa_id: "qa-1".to_string(),
            title: crate::editor::TextEditor::new("Work out why main is empty".to_string()),
            body: "From Learning Mode — src/main.rs:1-2\n\nAsked: What does this do?".to_string(),
            error: None,
            scroll: 0,
            sync_to_cursor: false,
        });

        let rendered = render(&mut state);
        assert!(rendered.contains("TODO list"), "{rendered}");
        assert!(
            rendered.contains("not a change to it"),
            "the line between a note and an edit: {rendered}"
        );
        assert!(
            rendered.contains("Work out why main is empty"),
            "the title is there to be edited: {rendered}"
        );
        assert!(
            rendered.contains("src/main.rs:1-2"),
            "and what gets written is shown, not implied: {rendered}"
        );
        assert!(
            rendered.contains("nothing is written"),
            "walking away has to be the obvious option: {rendered}"
        );
    }

    /// The dialog covers the overlay's banner line, so a refusal raised from
    /// inside it has nowhere else to appear.
    #[test]
    fn a_refusal_raised_inside_the_keep_confirmation_is_visible_there() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.action_editor = Some(crate::app::LearningActionEditor {
            qa_id: "qa-1".to_string(),
            title: crate::editor::TextEditor::new(String::new()),
            body: "From Learning Mode — src/main.rs:1-2".to_string(),
            error: Some("Give it a title first — this is what you'll see later.".to_string()),
            scroll: 0,
            sync_to_cursor: false,
        });

        let rendered = render(&mut state);
        assert!(rendered.contains("Give it a title first"), "{rendered}");
        assert!(
            rendered.contains("Esc cancel"),
            "and the way out is still there: {rendered}"
        );
    }

    /// Index of the first cell of `needle`, counted in cells rather than bytes
    /// so the pane borders don't shift it.
    fn cell_index(buffer: &ratatui::buffer::Buffer, needle: &str) -> Option<usize> {
        let symbols: Vec<&str> = buffer.content().iter().map(|cell| cell.symbol()).collect();
        let want: Vec<String> = needle.chars().map(|c| c.to_string()).collect();
        symbols
            .windows(want.len())
            .position(|window| window.iter().zip(&want).all(|(a, b)| *a == b.as_str()))
    }

    /// The banner line carries both refusals and confirmations. Painting "this
    /// worked" in the failure colour is a small lie, and this mode's reader is
    /// the least equipped to discount it.
    #[test]
    fn a_confirmation_is_not_painted_as_a_failure() {
        use ratatui::{Terminal, backend::TestBackend};

        let theme = Theme::default();
        let mut state = state();
        state.qa.push(answered_qa());
        state.notice = Some("Re-filed as a change request.".to_string());

        let mut terminal = Terminal::new(TestBackend::new(140, 44)).unwrap();
        terminal
            .draw(|frame| draw_learning_view(frame, &mut state, &theme))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();

        let at = cell_index(&buffer, "Re-filed").expect("the confirmation is on screen");
        assert_eq!(buffer.content()[at].fg, theme.info.to_color());

        // An actual refusal still reads as one, and wins the line.
        state.error = Some("That answer already read the repository.".to_string());
        terminal
            .draw(|frame| draw_learning_view(frame, &mut state, &theme))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        assert!(
            cell_index(&buffer, "Re-filed").is_none(),
            "the refusal takes the line"
        );
        let at = cell_index(&buffer, "That answer already").unwrap();
        assert_eq!(buffer.content()[at].fg, theme.danger.to_color());
    }

    #[test]
    fn an_actioned_answer_is_marked_in_the_history() {
        let mut state = state();
        let mut qa = answered_qa();
        qa.todo_id = Some("todo-1".to_string());
        qa.spawned_session_id = Some("sess-9".to_string());
        state.qa.push(qa);

        let rendered = render(&mut state);
        assert!(rendered.contains("TODO"), "actioned marker");
        assert!(rendered.contains("session"), "escalated marker");
    }

    /// A drifted anchor has to be visible in the list, not only once the
    /// answer is opened: the list is where a reader decides which entry to
    /// trust, and the whole failure being fixed is a stale anchor that looks
    /// like an answer that was always wrong.
    #[test]
    fn a_drifted_anchor_is_marked_in_the_history() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.anchor_drift.insert(
            "qa-1".to_string(),
            LearningAnchorDrift::Reanchored { start: 40, end: 44 },
        );
        assert!(render(&mut state).contains("moved"), "the moved marker");

        state.anchor_drift.insert(
            "qa-1".to_string(),
            LearningAnchorDrift::Lost(LearningAnchorLoss::NotFound),
        );
        assert!(
            render(&mut state).contains("anchor lost"),
            "the lost marker"
        );
    }

    /// The marker survives beside the acted-on markers at a real width. The
    /// headline truncates from the right, and this pane is ~32 columns, so a
    /// marker added without checking is a marker nobody sees.
    #[test]
    fn the_drift_marker_survives_beside_the_acted_on_markers() {
        let mut state = state();
        let mut qa = answered_qa();
        qa.todo_id = Some("todo-1".to_string());
        qa.spawned_session_id = Some("sess-9".to_string());
        state.qa.push(qa);
        state.anchor_drift.insert(
            "qa-1".to_string(),
            LearningAnchorDrift::Lost(LearningAnchorLoss::FileGone),
        );

        let rendered = render(&mut state);
        assert!(rendered.contains("anchor lost"), "{rendered}");
    }

    /// Opening the answer says what happened in a sentence, quoting the range
    /// it was stored with — and says the question and answer are untouched,
    /// because "anchor lost" otherwise reads as "this entry is broken".
    #[test]
    fn the_answer_pane_says_where_the_code_went() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;
        state.anchor_drift.insert(
            "qa-1".to_string(),
            LearningAnchorDrift::Reanchored { start: 40, end: 44 },
        );

        let rendered = render(&mut state);
        assert!(rendered.contains("it was lines 1-2"), "{rendered}");
        assert!(rendered.contains("now lines 40-44"), "{rendered}");
        // The answer is still on screen underneath it.
        assert!(rendered.contains("walks the tree once"), "{rendered}");
    }

    /// A lost anchor says so in the pane, and says the answer below survives.
    #[test]
    fn a_lost_anchor_says_the_answer_is_still_there() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;
        state.anchor_drift.insert(
            "qa-1".to_string(),
            LearningAnchorDrift::Lost(LearningAnchorLoss::Ambiguous),
        );

        let rendered = render(&mut state);
        assert!(rendered.contains("more than one place"), "{rendered}");
        assert!(rendered.contains("unchanged"), "{rendered}");
        assert!(rendered.contains("walks the tree once"), "{rendered}");
    }

    /// The longest of the three sentences still finishes at a narrow width.
    /// The clause that gets clipped when the block is a fixed two rows is the
    /// last one — which is the one saying the entry is intact, and the reason
    /// the marker doesn't read as "this answer is broken".
    #[test]
    fn a_narrow_terminal_still_finishes_the_drift_sentence() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;
        state.anchor_drift.insert(
            "qa-1".to_string(),
            LearningAnchorDrift::Lost(LearningAnchorLoss::Ambiguous),
        );

        let rendered = render_at(&mut state, 80, 30);
        assert!(rendered.contains("unchanged"), "{rendered}");
        assert!(rendered.contains("walks the tree once"), "the answer too");
    }

    /// And it finishes at widths where no fixed ceiling would have let it:
    /// character-count ÷ width under-counts word wrapping, so the block has to
    /// be sized by the renderer that draws it rather than by arithmetic that
    /// tops out at four rows.
    #[test]
    fn a_very_narrow_terminal_still_finishes_the_drift_sentence() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;
        state.anchor_drift.insert(
            "qa-1".to_string(),
            LearningAnchorDrift::Lost(LearningAnchorLoss::Ambiguous),
        );

        let rendered = render_at(&mut state, 50, 30);
        assert!(rendered.contains("unchanged"), "{rendered}");
        assert!(rendered.contains("walks the tree once"), "the answer too");
    }

    /// An answer with no drift loses no room to the line that would say so.
    #[test]
    fn an_answer_that_did_not_drift_gives_up_no_space_to_saying_so() {
        let mut state = state();
        state.qa.push(answered_qa());
        state.answer_open = true;

        let rendered = render(&mut state);
        assert!(!rendered.contains("has moved since"), "{rendered}");
        assert!(!rendered.contains("anchor lost"), "{rendered}");
        assert!(rendered.contains("walks the tree once"), "{rendered}");
    }

    #[test]
    fn a_follow_up_renders_indented_under_its_parent() {
        let mut state = state();
        state.qa.push(answered_qa());
        let mut child = answered_qa();
        child.id = "qa-2".to_string();
        child.parent_qa_id = Some("qa-1".to_string());
        child.question = "And why the sort?".to_string();
        state.qa.push(child);

        let rendered = render(&mut state);
        assert!(rendered.contains("And why the sort?"));
        assert!(
            rendered.contains("└"),
            "the thread marker shows the nesting"
        );
    }

    #[test]
    fn the_empty_history_pane_says_how_to_start() {
        let mut state = state();
        let rendered = render(&mut state);
        assert!(rendered.contains("No questions yet"));
        assert!(
            rendered.contains("No question is too basic"),
            "the pane is written for someone who doesn't know what to ask"
        );
    }
}
