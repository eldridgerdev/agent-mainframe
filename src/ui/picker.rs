use chrono::{Local, TimeZone};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};

use crate::app::attention::AttentionRow;
use crate::app::{
    AntigravitySessionPickerState, BookmarkPickerState, ClaudeSessionPickerState,
    CodexSessionPickerState, CommandAction, CommandPickerState, MarkdownFilePickerState,
    OpencodeSessionPickerState, PendingInput, SessionPickerState, SessionSwitcherState,
    SyntaxLanguagePickerState, SyntaxOperationAction,
};
use crate::custom_session_icons::resolve_custom_session_icon;
use crate::project::SessionKind;
use crate::theme::Theme;
use crate::usage::{UsageData, format_usage_summary, usage_windows_for_session_kind};

use super::dashboard::centered_rect;

/// The needs-attention overlay (`i`).
///
/// Rows come pre-ordered from `App::attention_rows`: questions first, then
/// completions, then generic waits, then whatever pending inputs the attention
/// layer could not explain. Each row is labelled with its state rather than
/// with the agent's message — AMF deliberately does not capture the question
/// text, so the label is all there is to say without opening the session.
pub fn draw_notification_picker(
    frame: &mut Frame,
    rows: &[AttentionRow],
    pending: &[PendingInput],
    selected: usize,
    nerd_font: bool,
    theme: &Theme,
) {
    let area = centered_rect(60, 50, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let title = format!(" Needs Attention ({}) ", rows.len());
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.warning.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if rows.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  Nothing needs attention.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);

    let items: Vec<ListItem> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let is_selected = i == selected;
            let input = row.pending_index().and_then(|index| pending.get(index));

            // An attention row knows its own feature; a bare pending input
            // carries the names it was filed under.
            let (proj, feat) = match row {
                AttentionRow::Attention { entry, .. } => {
                    (entry.project_name.as_str(), entry.feature_name.as_str())
                }
                AttentionRow::Pending(_) => (
                    input
                        .and_then(|i| i.project_name.as_deref())
                        .unwrap_or("unknown"),
                    input
                        .and_then(|i| i.feature_name.as_deref())
                        .unwrap_or("unknown"),
                ),
            };

            // What the row is asking for. An explained stop shows its state;
            // an unexplained one falls back to the pending input's own
            // description, which is what the overlay always showed.
            let (detail, detail_style) = match row.state() {
                Some(state) => (
                    format!("{} {}", state.glyph(nerd_font), state.label()),
                    Style::default()
                        .fg(state.color(theme))
                        .add_modifier(Modifier::BOLD),
                ),
                None => {
                    let input_detail = input.map(|input| {
                        if input.message.len() > 50 {
                            format!("{}...", &input.message[..47])
                        } else if input.message.is_empty() {
                            input.notification_type.clone()
                        } else {
                            input.message.clone()
                        }
                    });
                    (
                        input_detail.unwrap_or_else(|| "pending".to_string()),
                        Style::default().fg(theme.text_muted.to_color()),
                    )
                }
            };

            let line = Line::from(vec![
                Span::styled(
                    format!("  {} ", proj),
                    Style::default()
                        .fg(theme.project_title.to_color())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("/ {} ", feat),
                    Style::default().fg(theme.feature_title.to_color()),
                ),
                Span::styled("- ", Style::default().fg(theme.text_muted.to_color())),
                Span::styled(detail, detail_style),
            ]);

            if is_selected {
                ListItem::new(line).style(Style::default().bg(theme.effective_selection_bg()))
            } else {
                ListItem::new(line)
            }
        })
        .collect();

    let list = List::new(items);
    let mut list_state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled(
            "  j/k or \u{2191}/\u{2193}",
            Style::default().fg(theme.warning.to_color()),
        ),
        Span::styled(
            " navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " select  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("x", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " dismiss  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
    ]));
    frame.render_widget(hints, chunks[1]);
}

pub fn draw_command_picker(frame: &mut Frame, state: &CommandPickerState, theme: &Theme) {
    let area = centered_rect(50, 50, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let title = format!(" Custom Commands ({}) ", state.commands.len());
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if state.commands.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No custom commands found.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);

    let mut items: Vec<ListItem> = Vec::new();
    let mut current_source = String::new();
    let mut selected_row = None;

    for (i, cmd) in state.commands.iter().enumerate() {
        if cmd.source != current_source {
            if !current_source.is_empty() {
                items.push(ListItem::new(Line::from("")));
            }
            current_source = cmd.source.clone();
            items.push(ListItem::new(Line::from(Span::styled(
                format!("  {} Commands", cmd.source),
                Style::default()
                    .fg(theme.primary.to_color())
                    .add_modifier(Modifier::BOLD),
            ))));
        }

        let is_selected = i == state.selected;
        let prefix = match cmd.action {
            CommandAction::SlashCommand => "/",
            CommandAction::Local { .. } => "*",
            CommandAction::CodexLiveDemo(_) => "*",
        };
        let line = Line::from(vec![
            Span::styled(
                format!("    {prefix}"),
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled(
                &cmd.name,
                if is_selected {
                    Style::default()
                        .fg(theme.text.to_color())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.text.to_color())
                },
            ),
        ]);

        if is_selected {
            selected_row = Some(items.len());
            items.push(
                ListItem::new(line).style(Style::default().bg(theme.effective_selection_bg())),
            );
        } else {
            items.push(ListItem::new(line));
        }
    }

    let list = List::new(items);
    let mut list_state = ListState::default().with_selected(selected_row);
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled(
            "  j/k or \u{2191}/\u{2193}",
            Style::default().fg(theme.warning.to_color()),
        ),
        Span::styled(
            " navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(" run  ", Style::default().fg(theme.text_muted.to_color())),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
    ]));
    frame.render_widget(hints, chunks[1]);
}

pub fn draw_syntax_language_picker(
    frame: &mut Frame,
    state: &SyntaxLanguagePickerState,
    throbber_state: &throbber_widgets_tui::ThrobberState,
    theme: &Theme,
) {
    let installed = state
        .languages
        .iter()
        .filter(|row| {
            matches!(
                row.status,
                crate::highlight::HighlightInstallState::Installed
            )
        })
        .count();
    // 68% x 58% is 54 columns by 14 rows at 80x24: too narrow for a row and
    // only six rows tall. Use most of a small terminal instead.
    let screen = frame.area();
    let area = centered_rect(
        if screen.width < 100 { 96 } else { 68 },
        if screen.height < 30 { 84 } else { 58 },
        screen,
    );
    crate::ui::draw_modal_overlay(frame, area, theme);

    let title = format!(
        " Syntax Parsers: {}/{} installed ",
        installed,
        state.languages.len()
    );
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.info.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .split(inner);

    let status_line = if let Some(operation) = &state.operation {
        let verb = match operation.action {
            SyntaxOperationAction::Install => "Installing",
            SyntaxOperationAction::Uninstall => "Removing",
        };
        let throbber = throbber_widgets_tui::Throbber::default()
            .throbber_style(
                Style::default()
                    .fg(theme.warning.to_color())
                    .add_modifier(Modifier::BOLD),
            )
            .throbber_set(throbber_widgets_tui::BRAILLE_EIGHT_DOUBLE)
            .use_type(throbber_widgets_tui::WhichUse::Spin);
        let spinner = throbber.to_symbol_span(throbber_state);
        let detail = operation
            .last_output
            .clone()
            .unwrap_or_else(|| "Working...".to_string());
        let elapsed = operation.started_at.elapsed().as_secs();
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    format!("  {} {}  ", verb, operation.language.picker_title()),
                    Style::default()
                        .fg(theme.warning.to_color())
                        .add_modifier(Modifier::BOLD),
                ),
                spinner,
                Span::styled(
                    format!("  {}s elapsed", elapsed),
                    Style::default().fg(theme.text_muted.to_color()),
                ),
            ]),
            Line::from(vec![
                Span::styled("  ", Style::default()),
                Span::styled(detail, Style::default().fg(theme.text_muted.to_color())),
            ]),
        ])
    } else if let Some(notice) = &state.notice {
        let color = if notice.starts_with("Error:") {
            theme.danger.to_color()
        } else {
            theme.success.to_color()
        };
        Paragraph::new(Line::from(Span::styled(
            format!("  {}", notice),
            Style::default().fg(color),
        )))
    } else {
        Paragraph::new(Line::from(Span::styled(
            "  Install only the tree-sitter parsers this workspace actually needs.",
            Style::default().fg(theme.text_muted.to_color()),
        )))
    };
    frame.render_widget(status_line.wrap(Wrap { trim: false }), chunks[0]);

    let items: Vec<ListItem> = state
        .languages
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let is_selected = i == state.selected;
            let is_operating = state
                .operation
                .as_ref()
                .is_some_and(|op| op.language == row.language);

            let (badge_label, badge_style) = if is_operating {
                (
                    match state.operation.as_ref().map(|op| op.action) {
                        Some(SyntaxOperationAction::Install) => " INSTALLING ",
                        Some(SyntaxOperationAction::Uninstall) => " REMOVING ",
                        None => " WORKING ",
                    },
                    Style::default()
                        .fg(theme.effective_bg())
                        .bg(theme.warning.to_color())
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                match row.status {
                    crate::highlight::HighlightInstallState::Installed => (
                        " INSTALLED ",
                        Style::default()
                            .fg(theme.effective_bg())
                            .bg(theme.success.to_color())
                            .add_modifier(Modifier::BOLD),
                    ),
                    crate::highlight::HighlightInstallState::Available => (
                        // Not installed is the default; a repeated badge on
                        // every row is noise, and so is the gap it left.
                        "",
                        Style::default(),
                    ),
                    crate::highlight::HighlightInstallState::Broken => (
                        " BROKEN ",
                        Style::default()
                            .fg(theme.effective_bg())
                            .bg(theme.danger.to_color())
                            .add_modifier(Modifier::BOLD),
                    ),
                }
            };

            // Fit the row to the list: the description is the part that gives
            // way (with an ellipsis, or not at all), so no word is cut mid-row.
            let name = row.language.picker_title();
            let marker = if is_selected { "  > " } else { "    " };
            let separator = if badge_label.is_empty() { "" } else { " " };
            let list_width = chunks[1].width as usize;
            let fixed = marker.chars().count()
                + badge_label.chars().count()
                + separator.len()
                + name.chars().count();
            let extensions = truncate_text(
                &format!("  {}  ", row.language.extension_summary()),
                list_width.saturating_sub(fixed),
            );
            let remaining = list_width.saturating_sub(fixed + extensions.chars().count());
            let description = if remaining >= 6 {
                truncate_text(row.language.picker_description(), remaining)
            } else {
                String::new()
            };

            let line = Line::from(vec![
                Span::styled(marker, Style::default().fg(theme.warning.to_color())),
                Span::styled(badge_label, badge_style),
                Span::styled(separator, Style::default()),
                Span::styled(
                    name,
                    if is_selected {
                        Style::default()
                            .fg(theme.text.to_color())
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text.to_color())
                    },
                ),
                Span::styled(extensions, Style::default().fg(theme.primary.to_color())),
                Span::styled(
                    description,
                    Style::default().fg(theme.text_muted.to_color()),
                ),
            ]);

            if is_selected {
                ListItem::new(line).style(Style::default().bg(theme.effective_selection_bg()))
            } else {
                ListItem::new(line)
            }
        })
        .collect();

    frame.render_widget(List::new(items), chunks[1]);

    let hints = if state.operation.is_some() {
        Paragraph::new(Line::from(vec![
            Span::styled("  wait", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                " for the current parser operation to finish",
                Style::default().fg(theme.text_muted.to_color()),
            ),
        ]))
    } else {
        Paragraph::new(flow_hints(
            &[
                ("j/k or \u{2191}/\u{2193}", "navigate"),
                ("Enter/i", "install or reinstall"),
                ("x", "uninstall"),
                ("r", "refresh"),
                ("Esc", "cancel"),
            ],
            chunks[2].width as usize,
            Style::default().fg(theme.warning.to_color()),
            Style::default().fg(theme.text_muted.to_color()),
        ))
    };
    frame.render_widget(hints, chunks[2]);
}

/// Lay `(key, label)` hints out over as many lines as `width` needs, moving a
/// whole hint to the next line rather than letting the terminal split it
/// ("r" at the end of one line, "refresh" at the start of the next).
fn flow_hints(
    hints: &[(&str, &str)],
    width: usize,
    key_style: Style,
    label_style: Style,
) -> Vec<Line<'static>> {
    const INDENT: &str = "  ";
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut spans: Vec<Span<'static>> = vec![Span::raw(INDENT)];
    let mut used = INDENT.chars().count();
    let mut line_has_hint = false;
    for (key, label) in hints {
        let separator = if line_has_hint { 2 } else { 0 };
        let cost = separator + key.chars().count() + 1 + label.chars().count();
        if line_has_hint && used + cost > width {
            lines.push(Line::from(std::mem::replace(
                &mut spans,
                vec![Span::raw(INDENT)],
            )));
            used = INDENT.chars().count();
            line_has_hint = false;
        }
        if line_has_hint {
            spans.push(Span::raw("  "));
            used += 2;
        }
        spans.push(Span::styled((*key).to_string(), key_style));
        spans.push(Span::styled(format!(" {label}"), label_style));
        used += key.chars().count() + 1 + label.chars().count();
        line_has_hint = true;
    }
    lines.push(Line::from(spans));
    lines
}

pub fn draw_markdown_file_picker(
    frame: &mut Frame,
    state: &MarkdownFilePickerState,
    theme: &Theme,
) {
    let mut visible_matches: Vec<(usize, usize)> = state
        .files
        .iter()
        .enumerate()
        .filter(|(_, path)| {
            !state.plan_only
                || crate::markdown::markdown_view_relative_label(
                    path,
                    &state.workdir,
                    state.repo_root.as_deref(),
                )
                .to_ascii_lowercase()
                .contains("plan")
        })
        .filter_map(|(idx, path)| {
            crate::app::util::markdown_file_picker_score(
                path,
                &state.workdir,
                state.repo_root.as_deref(),
                &state.query,
            )
            .map(|score| (idx, score))
        })
        .collect();
    visible_matches.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let visible_indices: Vec<usize> = visible_matches.into_iter().map(|(idx, _)| idx).collect();
    let visible_count = visible_indices.len();
    let selected_visible = visible_indices
        .iter()
        .position(|&idx| idx == state.selected)
        .or_else(|| (!visible_indices.is_empty()).then_some(0));
    let showing_repo_root = state.repo_root.is_some();
    let area = if showing_repo_root {
        centered_rect(70, 60, frame.area())
    } else {
        centered_rect(62, 52, frame.area())
    };
    crate::ui::draw_modal_overlay(frame, area, theme);

    let selecting_plan = matches!(
        state.purpose,
        crate::app::MarkdownFilePickerPurpose::SelectPlan { .. }
    );
    let title = if selecting_plan {
        format!(
            " Select Current Plan — Worktree Markdown ({}/{}) ",
            visible_count,
            state.files.len()
        )
    } else if showing_repo_root {
        format!(
            " Markdown Files: Worktree + Repo Root ({}/{}) ",
            visible_count,
            state.files.len()
        )
    } else {
        format!(" Markdown Files ({}/{}) ", visible_count, state.files.len())
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.info.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(if showing_repo_root {
            vec![
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ]
        } else {
            vec![
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(2),
            ]
        })
        .split(inner);

    if showing_repo_root {
        let legend = Paragraph::new(Line::from(vec![
            Span::styled(
                "  WORKTREE",
                Style::default()
                    .fg(theme.warning.to_color())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " = current feature dir    ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled(
                "REPO ROOT",
                Style::default()
                    .fg(theme.info.to_color())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " = main repo dir",
                Style::default().fg(theme.text_muted.to_color()),
            ),
        ]));
        frame.render_widget(legend, chunks[0]);
    }

    let query_chunk = if showing_repo_root {
        chunks[1]
    } else {
        chunks[0]
    };
    let list_chunk = if showing_repo_root {
        chunks[2]
    } else {
        chunks[1]
    };
    let hint_chunk = if showing_repo_root {
        chunks[3]
    } else {
        chunks[2]
    };

    let query_line = if state.search_active {
        let query_text = if state.query.is_empty() {
            "Type to filter markdown files"
        } else {
            &state.query
        };
        let query_style = if state.query.is_empty() {
            Style::default().fg(theme.text_muted.to_color())
        } else {
            Style::default().fg(theme.text.to_color())
        };
        Paragraph::new(Line::from(vec![
            Span::styled(
                "  / ",
                Style::default()
                    .fg(theme.warning.to_color())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(query_text, query_style),
        ]))
    } else {
        let text = if state.query.is_empty() {
            "  Press / to search".to_string()
        } else {
            format!("  Search: {}", state.query)
        };
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(theme.text_muted.to_color()),
        )))
    };
    frame.render_widget(query_line, query_chunk);

    let items: Vec<ListItem> = visible_indices
        .iter()
        .map(|&idx| {
            let path = &state.files[idx];
            let is_selected = idx == state.selected;
            let scope = crate::markdown::markdown_view_scope(
                path,
                &state.workdir,
                state.repo_root.as_deref(),
            );
            let scope_label = match scope {
                crate::markdown::MarkdownViewScope::Worktree => " WORKTREE ",
                crate::markdown::MarkdownViewScope::RepoRoot => " REPO ROOT ",
                crate::markdown::MarkdownViewScope::Other => " PATH ",
            };
            let scope_style = match scope {
                crate::markdown::MarkdownViewScope::Worktree => Style::default()
                    .fg(theme.effective_bg())
                    .bg(theme.warning.to_color())
                    .add_modifier(Modifier::BOLD),
                crate::markdown::MarkdownViewScope::RepoRoot => Style::default()
                    .fg(theme.effective_bg())
                    .bg(theme.info.to_color())
                    .add_modifier(Modifier::BOLD),
                crate::markdown::MarkdownViewScope::Other => Style::default()
                    .fg(theme.effective_bg())
                    .bg(theme.text_muted.to_color())
                    .add_modifier(Modifier::BOLD),
            };
            let label = crate::markdown::markdown_view_relative_label(
                path,
                &state.workdir,
                state.repo_root.as_deref(),
            );
            let line = Line::from(vec![
                Span::styled(
                    if is_selected { "  > " } else { "    " },
                    Style::default().fg(theme.warning.to_color()),
                ),
                Span::styled(scope_label, scope_style),
                Span::styled(" ", Style::default().fg(theme.text_muted.to_color())),
                Span::styled(
                    label,
                    if is_selected {
                        Style::default()
                            .fg(theme.text.to_color())
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text.to_color())
                    },
                ),
            ]);
            if is_selected {
                ListItem::new(line).style(Style::default().bg(theme.effective_selection_bg()))
            } else {
                ListItem::new(line)
            }
        })
        .collect();

    if items.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No markdown files match the current filter.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, list_chunk);
    } else {
        let list = List::new(items);
        let mut list_state = ListState::default();
        list_state.select(selected_visible);
        frame.render_stateful_widget(list, list_chunk, &mut list_state);
    }

    let hints = if state.search_active {
        Paragraph::new(Line::from(vec![
            Span::styled(
                "  \u{2191}/\u{2193} or Tab/Shift+Tab",
                Style::default().fg(theme.warning.to_color()),
            ),
            Span::styled(
                " navigate  ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                if selecting_plan {
                    " select  "
                } else {
                    " open  "
                },
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled("Backspace", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                " clear filter  ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                " back to selection mode",
                Style::default().fg(theme.text_muted.to_color()),
            ),
        ]))
    } else {
        let mut spans = vec![
            Span::styled(
                "  j/k or \u{2191}/\u{2193}",
                Style::default().fg(theme.warning.to_color()),
            ),
            Span::styled(
                " navigate  ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                if selecting_plan {
                    " select  "
                } else {
                    " open  "
                },
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled("/", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                " search  ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
        ];
        if !selecting_plan {
            spans.push(Span::styled(
                "p",
                Style::default().fg(theme.warning.to_color()),
            ));
            spans.push(Span::styled(
                if state.plan_only {
                    " all-files  "
                } else {
                    " plan-only  "
                },
                Style::default().fg(theme.text_muted.to_color()),
            ));
        }
        spans.push(Span::styled(
            "Esc",
            Style::default().fg(theme.warning.to_color()),
        ));
        spans.push(Span::styled(
            " cancel",
            Style::default().fg(theme.text_muted.to_color()),
        ));
        Paragraph::new(Line::from(spans))
    };
    frame.render_widget(hints, hint_chunk);
}

pub fn draw_bookmark_picker(
    frame: &mut Frame,
    state: &BookmarkPickerState,
    rows: &[String],
    theme: &Theme,
) {
    let area = centered_rect(56, 42, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let block = Block::default()
        .title(" Session Bookmarks ")
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);

    if rows.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No bookmarks. Use Ctrl+Space H in a session.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, chunks[0]);
        let hints = Paragraph::new(Line::from(vec![
            Span::styled("  Esc", Style::default().fg(theme.warning.to_color())),
            Span::styled(" close", Style::default().fg(theme.text_muted.to_color())),
        ]));
        frame.render_widget(hints, chunks[1]);
        return;
    }

    let items: Vec<ListItem> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let is_selected = i == state.selected;
            let line = Line::from(vec![
                Span::styled(
                    if is_selected { "  > " } else { "    " },
                    Style::default().fg(theme.warning.to_color()),
                ),
                Span::styled(
                    row.clone(),
                    if is_selected {
                        Style::default()
                            .fg(theme.text.to_color())
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text.to_color())
                    },
                ),
            ]);

            if is_selected {
                ListItem::new(line).style(Style::default().bg(theme.effective_selection_bg()))
            } else {
                ListItem::new(line)
            }
        })
        .collect();

    let mut list_state = ListState::default().with_selected(Some(state.selected));
    frame.render_stateful_widget(List::new(items), chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled(
            "  j/k or \u{2191}/\u{2193}",
            Style::default().fg(theme.warning.to_color()),
        ),
        Span::styled(
            " navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(" jump  ", Style::default().fg(theme.text_muted.to_color())),
        Span::styled("d", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " remove  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("1-9", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " quick jump  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" close", Style::default().fg(theme.text_muted.to_color())),
    ]));
    frame.render_widget(hints, chunks[1]);
}

pub fn draw_session_switcher(
    frame: &mut Frame,
    state: &SessionSwitcherState,
    nerd_font: bool,
    theme: &Theme,
) {
    // Wider on small terminals so the footer wraps to two rows, not four.
    let area = centered_rect(
        if frame.area().width < 100 { 60 } else { 40 },
        50,
        frame.area(),
    );
    crate::ui::draw_modal_overlay(frame, area, theme);

    let title = format!(" {} / {} ", state.project_name, state.feature_name);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if state.sessions.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No sessions.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(3)])
        .split(inner);

    let items: Vec<ListItem> = state
        .sessions
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let is_selected = i == state.selected;
            let is_current = entry.tmux_window == state.return_window;

            let icon = match entry.kind {
                SessionKind::Claude => Span::styled(
                    "  * ",
                    Style::default().fg(theme.session_icon_claude.to_color()),
                ),
                SessionKind::Opencode => Span::styled(
                    "  * ",
                    Style::default().fg(theme.session_icon_opencode.to_color()),
                ),
                SessionKind::Codex => Span::styled(
                    "  * ",
                    Style::default().fg(theme.session_icon_codex.to_color()),
                ),
                SessionKind::Pi | SessionKind::Antigravity => Span::styled(
                    "  * ",
                    Style::default().fg(theme.session_icon_codex.to_color()),
                ),
                SessionKind::Terminal => Span::styled(
                    "  > ",
                    Style::default().fg(theme.session_icon_terminal.to_color()),
                ),
                SessionKind::Nvim => {
                    let icon = if nerd_font { "  \u{e6ae} " } else { "  ~ " };
                    Span::styled(
                        icon,
                        Style::default().fg(theme.session_icon_nvim.to_color()),
                    )
                }
                SessionKind::Vscode => {
                    let icon = if nerd_font { "  \u{E70C} " } else { "  V " };
                    Span::styled(
                        icon,
                        Style::default().fg(theme.session_icon_vscode.to_color()),
                    )
                }
                SessionKind::Custom => {
                    let raw = if nerd_font {
                        entry
                            .icon_nerd
                            .as_deref()
                            .map(resolve_custom_session_icon)
                            .or(entry.icon.as_deref())
                            .unwrap_or("$")
                    } else {
                        entry.icon.as_deref().unwrap_or("$")
                    };
                    Span::styled(
                        format!("  {} ", raw),
                        Style::default().fg(theme.session_icon_custom.to_color()),
                    )
                }
                SessionKind::Todos => {
                    let icon = if nerd_font { "  \u{f0ae} " } else { "  = " };
                    Span::styled(
                        icon,
                        Style::default().fg(theme.session_icon_custom.to_color()),
                    )
                }
            };

            let name_style = if is_selected {
                Style::default()
                    .fg(theme.text.to_color())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text.to_color())
            };

            let mut spans = vec![icon, Span::styled(&entry.label, name_style)];

            if is_current {
                spans.push(Span::styled(
                    " (current)",
                    Style::default().fg(theme.text_muted.to_color()),
                ));
            }

            let line = Line::from(spans);
            if is_selected {
                ListItem::new(line).style(Style::default().bg(theme.effective_selection_bg()))
            } else {
                ListItem::new(line)
            }
        })
        .collect();

    let list = List::new(items);
    let mut list_state = ListState::default().with_selected(Some(state.selected));
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled(
            "  j/k or \u{2191}/\u{2193}",
            Style::default().fg(theme.warning.to_color()),
        ),
        Span::styled(
            "\u{a0}navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            "\u{a0}select  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("s", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            "\u{a0}new  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("r", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            "\u{a0}rename  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            "\u{a0}cancel",
            Style::default().fg(theme.text_muted.to_color()),
        ),
    ]))
    // Wrap rather than clip: "s new  r" lost its meaning at 120 columns.
    .wrap(ratatui::widgets::Wrap { trim: false });
    frame.render_widget(hints, chunks[1]);
}

pub fn draw_opencode_session_picker(
    frame: &mut Frame,
    state: &OpencodeSessionPickerState,
    theme: &Theme,
) {
    let area = centered_rect(60, 50, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let title = format!(" Opencode Sessions ({}) ", state.sessions.len());
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if state.sessions.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No sessions for this worktree.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);
    let row_width = inner.width as usize;

    let items: Vec<ListItem> = state
        .sessions
        .iter()
        .enumerate()
        .map(|(i, session)| {
            let identifier = session
                .slug
                .as_deref()
                .filter(|slug| !slug.trim().is_empty())
                .map(|slug| truncate_text(slug, 12))
                .unwrap_or_else(|| short_session_id(&session.id));
            session_picker_item(
                theme,
                theme.primary.to_color(),
                row_width,
                i == state.selected,
                session.updated,
                &identifier,
                &session.title,
                theme.info.to_color(),
            )
        })
        .collect();

    let list = List::new(items);
    let mut list_state = ListState::default().with_selected(Some(state.selected));
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled(
            "  j/k or \u{2191}/\u{2193}",
            Style::default().fg(theme.warning.to_color()),
        ),
        Span::styled(
            " navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " select  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
    ]));
    frame.render_widget(hints, chunks[1]);
}

pub fn draw_claude_session_picker(
    frame: &mut Frame,
    state: &ClaudeSessionPickerState,
    theme: &Theme,
) {
    let area = centered_rect(60, 50, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let title = format!(" Claude Sessions ({}) ", state.sessions.len());
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.success.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if state.sessions.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No sessions for this worktree.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);
    let row_width = inner.width as usize;

    let items: Vec<ListItem> = state
        .sessions
        .iter()
        .enumerate()
        .map(|(i, session)| {
            session_picker_item(
                theme,
                theme.success.to_color(),
                row_width,
                i == state.selected,
                session.updated,
                &short_session_id(&session.id),
                &session.title,
                theme.info.to_color(),
            )
        })
        .collect();

    let list = List::new(items);
    let mut list_state = ListState::default().with_selected(Some(state.selected));
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled(
            "  j/k or \u{2191}/\u{2193}",
            Style::default().fg(theme.warning.to_color()),
        ),
        Span::styled(
            " navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " select  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
    ]));
    frame.render_widget(hints, chunks[1]);
}

pub fn draw_codex_session_picker(
    frame: &mut Frame,
    state: &CodexSessionPickerState,
    theme: &Theme,
) {
    draw_saved_session_picker_modal(
        frame,
        theme,
        "Codex Sessions",
        theme.session_icon_codex.to_color(),
        state.selected,
        state
            .sessions
            .iter()
            .map(|s| (s.updated, s.id.as_str(), s.title.as_str())),
    );
}

pub fn draw_antigravity_session_picker(
    frame: &mut Frame,
    state: &AntigravitySessionPickerState,
    theme: &Theme,
) {
    draw_saved_session_picker_modal(
        frame,
        theme,
        "Antigravity Sessions",
        theme.primary.to_color(),
        state.selected,
        state
            .sessions
            .iter()
            .map(|s| (s.updated, s.id.as_str(), s.title.as_str())),
    );
}

fn draw_saved_session_picker_modal<'a>(
    frame: &mut Frame,
    theme: &Theme,
    title_prefix: &str,
    accent: Color,
    selected: usize,
    entries: impl ExactSizeIterator<Item = (i64, &'a str, &'a str)>,
) {
    let area = centered_rect(60, 50, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let title = format!(" {title_prefix} ({}) ", entries.len());
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(accent));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if entries.len() == 0 {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No sessions for this worktree.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);
    let row_width = inner.width as usize;

    let items: Vec<ListItem> = entries
        .enumerate()
        .map(|(i, (updated, id, title))| {
            session_picker_item(
                theme,
                accent,
                row_width,
                i == selected,
                updated,
                &short_session_id(id),
                title,
                theme.info.to_color(),
            )
        })
        .collect();

    let list = List::new(items);
    let mut list_state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled(
            "  j/k or \u{2191}/\u{2193}",
            Style::default().fg(theme.warning.to_color()),
        ),
        Span::styled(
            " navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " select  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
    ]));
    frame.render_widget(hints, chunks[1]);
}

fn draw_session_restore_confirm(frame: &mut Frame, theme: &Theme, agent_name: &str) {
    let area = centered_rect(62, 35, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let text = Paragraph::new(vec![
        Line::from(""),
        Line::from(Span::styled(
            "  Feature is already running.",
            Style::default().fg(theme.warning.to_color()),
        )),
        Line::from(""),
        Line::from(Span::styled(
            format!("  Restart with selected {agent_name} session?"),
            Style::default().fg(theme.text.to_color()),
        )),
        Line::from(Span::styled(
            "  This will kill the current tmux session and start",
            Style::default().fg(theme.text_muted.to_color()),
        )),
        Line::from(Span::styled(
            "  a new one with the session restored.",
            Style::default().fg(theme.text_muted.to_color()),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("  y", Style::default().fg(theme.warning.to_color())),
            Span::styled(
                " restart  ",
                Style::default().fg(theme.text_muted.to_color()),
            ),
            Span::styled("n/Esc", Style::default().fg(theme.warning.to_color())),
            Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
        ]),
    ])
    .block(
        Block::default()
            .title(" Confirm Restart ")
            .borders(Borders::ALL)
            .style(Style::default().bg(theme.effective_bg()))
            .border_style(Style::default().fg(theme.warning.to_color())),
    )
    .wrap(Wrap { trim: false });

    frame.render_widget(text, area);
}

// One picker row's display inputs; kept flat to match the other *_item
// renderers in this file.
#[allow(clippy::too_many_arguments)]
fn session_picker_item(
    theme: &Theme,
    accent: Color,
    row_width: usize,
    is_selected: bool,
    updated: i64,
    identifier: &str,
    title: &str,
    timestamp_color: Color,
) -> ListItem<'static> {
    let marker = if is_selected { "  > " } else { "    " };
    let age = format_session_age(updated);
    let ident = truncate_text(identifier, 12);
    let age_str = format!("{age:>6}");
    let ident_str = format!("  {ident:<12}  ");
    let meta_chars = age_str.chars().count() + ident_str.chars().count();
    let title_width = row_width.saturating_sub(marker.chars().count() + meta_chars);
    let title_style = if is_selected {
        Style::default()
            .fg(theme.text.to_color())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text.to_color())
    };
    let continuation_prefix = format!(
        "{}{}",
        " ".repeat(marker.chars().count()),
        " ".repeat(meta_chars)
    );
    let continuation_width = row_width.saturating_sub(continuation_prefix.chars().count());

    let mut wrapped = wrap_text_to_width(title, title_width.max(1));
    if wrapped.len() > 2 {
        let overflow = wrapped.split_off(1);
        let joined = overflow.join(" ");
        let second_width = continuation_width.max(1);
        wrapped.push(truncate_text(&joined, second_width));
    }
    if wrapped.len() == 2 {
        let second_width = continuation_width.max(1);
        wrapped[1] = truncate_text(&wrapped[1], second_width);
    }

    let first_line = Line::from(vec![
        Span::styled(marker.to_string(), Style::default().fg(accent)),
        Span::styled(age_str, Style::default().fg(timestamp_color)),
        Span::styled(ident_str, Style::default().fg(theme.text_muted.to_color())),
        Span::styled(
            wrapped
                .first()
                .cloned()
                .unwrap_or_else(|| truncate_text(title, title_width.max(1))),
            title_style,
        ),
    ]);

    let mut lines = vec![first_line];
    if let Some(second_line) = wrapped.get(1) {
        lines.push(Line::from(vec![
            Span::raw(continuation_prefix),
            Span::styled(second_line.clone(), title_style),
        ]));
    }

    if is_selected {
        ListItem::new(lines).style(Style::default().bg(theme.effective_selection_bg()))
    } else {
        ListItem::new(lines)
    }
}

fn format_session_age(updated: i64) -> String {
    let Some(updated) = normalize_timestamp(updated) else {
        return "--".to_string();
    };
    let Some(updated_at) = Local.timestamp_opt(updated, 0).single() else {
        return "--".to_string();
    };

    let delta = Local::now().signed_duration_since(updated_at);
    if delta.num_minutes() < 1 {
        "now".to_string()
    } else if delta.num_hours() < 1 {
        format!("{}m", delta.num_minutes())
    } else if delta.num_days() < 1 {
        format!("{}h", delta.num_hours())
    } else if delta.num_days() < 7 {
        format!("{}d", delta.num_days())
    } else {
        updated_at.format("%b %-d").to_string()
    }
}

fn normalize_timestamp(updated: i64) -> Option<i64> {
    if updated <= 0 {
        None
    } else if updated > 1_000_000_000_000 {
        Some(updated / 1000)
    } else {
        Some(updated)
    }
}

fn short_session_id(id: &str) -> String {
    let base = id
        .rsplit('-')
        .next()
        .filter(|part| part.len() >= 6)
        .unwrap_or(id);
    if base.chars().count() <= 10 {
        base.to_string()
    } else {
        base.chars().take(10).collect()
    }
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }

    let mut truncated = text.chars().take(max_chars - 1).collect::<String>();
    truncated.push('…');
    truncated
}

fn wrap_text_to_width(text: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();

    for word in text.split_whitespace() {
        let word_len = word.chars().count();

        if current.is_empty() {
            if word_len <= max_chars {
                current.push_str(word);
            } else {
                let mut chunk = String::new();
                for ch in word.chars() {
                    chunk.push(ch);
                    if chunk.chars().count() == max_chars {
                        lines.push(std::mem::take(&mut chunk));
                    }
                }
                current = chunk;
            }
            continue;
        }

        let projected_len = current.chars().count() + 1 + word_len;
        if projected_len <= max_chars {
            current.push(' ');
            current.push_str(word);
            continue;
        }

        lines.push(std::mem::take(&mut current));
        if word_len <= max_chars {
            current.push_str(word);
        } else {
            let mut chunk = String::new();
            for ch in word.chars() {
                chunk.push(ch);
                if chunk.chars().count() == max_chars {
                    lines.push(std::mem::take(&mut chunk));
                }
            }
            current = chunk;
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }

    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}

pub fn draw_claude_session_confirm(frame: &mut Frame, theme: &Theme) {
    draw_session_restore_confirm(frame, theme, "claude");
}

pub fn draw_codex_session_confirm(frame: &mut Frame, theme: &Theme) {
    draw_session_restore_confirm(frame, theme, "codex");
}

pub fn draw_opencode_session_confirm(frame: &mut Frame, theme: &Theme) {
    draw_session_restore_confirm(frame, theme, "opencode");
}

pub fn draw_antigravity_session_confirm(frame: &mut Frame, theme: &Theme) {
    draw_session_restore_confirm(frame, theme, "antigravity");
}

/// What a built-in session kind is, in a word or two, for the Start Session
/// picker.
pub(crate) fn session_kind_word(kind: &crate::project::SessionKind) -> &'static str {
    use crate::project::SessionKind;
    match kind {
        SessionKind::Claude
        | SessionKind::Opencode
        | SessionKind::Codex
        | SessionKind::Pi
        | SessionKind::Antigravity => "AI agent",
        SessionKind::Terminal => "shell",
        SessionKind::Nvim => "editor in AMF",
        SessionKind::Vscode => "opens VS Code",
        SessionKind::Todos => "TODO list",
        SessionKind::Custom => "custom",
    }
}

pub fn draw_session_picker(
    frame: &mut Frame,
    state: &SessionPickerState,
    usage: &UsageData,
    nerd_font: bool,
    theme: &Theme,
) {
    let area = centered_rect(55, 60, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let total = state.builtin_sessions.len() + state.custom_sessions.len();
    // The count is how many kinds of session this feature can start — not
    // how many are running — so the title says so.
    let title = format!(
        " Start a session \u{00b7} {} option{} ",
        total,
        if total == 1 { "" } else { "s" }
    );
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.primary.to_color()));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if total == 0 {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No sessions available.",
            Style::default().fg(theme.text_muted.to_color()),
        )));
        frame.render_widget(empty, inner);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);

    let mut items: Vec<ListItem> = Vec::new();
    let mut selected_item_idx: Option<usize> = None;

    if !state.builtin_sessions.is_empty() {
        items.push(ListItem::new(Line::from(Span::styled(
            "  Built-in Sessions",
            Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD),
        ))));

        let label_width = state
            .builtin_sessions
            .iter()
            .map(|s| s.label.chars().count())
            .max()
            .unwrap_or(0);
        for (i, session) in state.builtin_sessions.iter().enumerate() {
            let idx = i;
            let is_selected = idx == state.selected;
            let is_disabled = session.disabled.is_some();

            // A word, not a glyph: `*`, `>` and `V` read as markup, and `>`
            // collides with the selection marker beside it.
            let kind_word = session_kind_word(&session.kind);
            let kind_color = match session.kind {
                crate::project::SessionKind::Claude => &theme.session_icon_claude,
                crate::project::SessionKind::Opencode => &theme.session_icon_opencode,
                crate::project::SessionKind::Codex => &theme.session_icon_codex,
                crate::project::SessionKind::Terminal => &theme.session_icon_terminal,
                crate::project::SessionKind::Nvim => &theme.session_icon_nvim,
                crate::project::SessionKind::Vscode => &theme.session_icon_vscode,
                _ => &theme.session_icon_custom,
            };
            let (label_style, msg) = if is_disabled {
                (
                    Style::default().fg(theme.text_muted.to_color()),
                    session.disabled.as_ref(),
                )
            } else if is_selected {
                (
                    Style::default()
                        .fg(theme.text.to_color())
                        .add_modifier(Modifier::BOLD),
                    None,
                )
            } else {
                (Style::default().fg(theme.text.to_color()), None)
            };

            let mut spans = vec![
                if is_selected && !is_disabled {
                    Span::styled("  > ", Style::default().fg(theme.warning.to_color()))
                } else {
                    Span::styled("    ", Style::default().fg(theme.text_muted.to_color()))
                },
                Span::styled(
                    format!("{:<label_w$}", session.label, label_w = label_width),
                    label_style,
                ),
                Span::styled(
                    format!("  {kind_word}"),
                    Style::default().fg(kind_color.to_color()),
                ),
            ];

            if let Some(reason) = msg {
                spans.push(Span::styled(
                    format!(" ({})", reason),
                    Style::default().fg(theme.danger.to_color()),
                ));
            }

            let line = Line::from(spans);

            let usage_summary =
                format_usage_summary(&usage_windows_for_session_kind(&session.kind, usage));
            let text: Text = match usage_summary {
                Some(summary) => {
                    // `text_muted` and the selection background are the
                    // same "darkgray" in the default theme, so the muted
                    // color would be invisible on a highlighted row.
                    let usage_style = if is_selected && !is_disabled {
                        Style::default().fg(theme.text.to_color())
                    } else {
                        Style::default().fg(theme.text_muted.to_color())
                    };
                    Text::from(vec![
                        line,
                        Line::from(Span::styled(format!("      {summary}"), usage_style)),
                    ])
                }
                None => Text::from(line),
            };

            if is_selected && !is_disabled {
                selected_item_idx = Some(items.len());
                items.push(
                    ListItem::new(text).style(Style::default().bg(theme.effective_selection_bg())),
                );
            } else {
                items.push(ListItem::new(text));
            }
        }
    }

    if !state.custom_sessions.is_empty() {
        if !items.is_empty() {
            items.push(ListItem::new(Line::from("")));
        }

        items.push(ListItem::new(Line::from(Span::styled(
            "  Custom Sessions",
            Style::default()
                .fg(theme.secondary.to_color())
                .add_modifier(Modifier::BOLD),
        ))));

        let builtin_len = state.builtin_sessions.len();
        for (i, cfg) in state.custom_sessions.iter().enumerate() {
            let idx = builtin_len + i;
            let is_selected = idx == state.selected;

            let name_style = if is_selected {
                Style::default()
                    .fg(theme.text.to_color())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text.to_color())
            };

            let raw_icon = if nerd_font {
                cfg.icon_nerd
                    .as_deref()
                    .map(resolve_custom_session_icon)
                    .or(cfg.icon.as_deref())
                    .unwrap_or("$")
            } else {
                cfg.icon.as_deref().unwrap_or("$")
            };
            let icon_str = format!("  {} ", raw_icon);

            let mut lines: Vec<Line> = vec![Line::from(vec![
                if is_selected {
                    Span::styled("  > ", Style::default().fg(theme.warning.to_color()))
                } else {
                    Span::styled("    ", Style::default().fg(theme.text_muted.to_color()))
                },
                Span::styled(icon_str, Style::default().fg(theme.secondary.to_color())),
                Span::styled(&cfg.name, name_style),
            ])];

            let subtitle = cfg.description.as_deref().or(cfg.command.as_deref());
            if let Some(text) = subtitle {
                let preview = if text.len() > 50 {
                    format!("{}...", &text[..47])
                } else {
                    text.to_string()
                };
                lines.push(Line::from(Span::styled(
                    format!("      {}", preview),
                    Style::default().fg(if is_selected {
                        theme.text.to_color()
                    } else {
                        theme.text_muted.to_color()
                    }),
                )));
            }

            let item = ListItem::new(lines);
            if is_selected {
                selected_item_idx = Some(items.len());
                items.push(item.style(Style::default().bg(theme.effective_selection_bg())));
            } else {
                items.push(item);
            }
        }
    }

    let list = List::new(items);
    let mut list_state = ListState::default();
    list_state.select(selected_item_idx);
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let hints = Paragraph::new(Line::from(vec![
        Span::styled("  j/k", Style::default().fg(theme.warning.to_color())),
        Span::styled(
            " navigate  ",
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("Enter", Style::default().fg(theme.warning.to_color())),
        Span::styled(" start  ", Style::default().fg(theme.text_muted.to_color())),
        Span::styled("Esc", Style::default().fg(theme.warning.to_color())),
        Span::styled(" cancel", Style::default().fg(theme.text_muted.to_color())),
    ]));
    frame.render_widget(hints, chunks[1]);
}
