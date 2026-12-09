//! Rendering for the Design Review room: an agenda, the selected item's
//! content and its thread, or the Usage tab. Drawing reads the room only;
//! every read from `amf.db` happened when the room loaded or changed.

use std::path::Path;

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};

use super::super::dashboard::centered_rect;
use crate::app::design_review::finish::verdict_label;
use crate::app::design_review::room::{
    DesignReviewRoom, FinishStage, InputKind, RoomPane, RoomTab, header_label, section_badge,
};
use crate::design_review::agenda::{self, ItemState};
use crate::design_review::usage::{self, CALL_COLUMNS, COLUMNS};
use crate::theme::Theme;

/// Shown in help and under the Usage table.
pub const USAGE_ACCURACY_NOTE: &str = "The Usage tab is the accurate figure: it prices every call at its own \
     model's rates. The sidebar's token cost can disagree until issue #863 is fixed.";

pub fn draw_design_review(frame: &mut Frame, room: &mut DesignReviewRoom, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.effective_bg())),
        area,
    );

    let typing = room.input.is_some();
    let banner = room.merged_pr.filter(|_| room.tab == RoomTab::Agenda);
    let mut constraints = vec![Constraint::Length(2)];
    if banner.is_some() {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(3));
    if typing {
        constraints.push(Constraint::Length(3));
    }
    constraints.push(Constraint::Length(2));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    draw_header(frame, chunks[0], room, theme);
    let mut next = 1;
    if let Some(number) = banner {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!(" PR #{number} is merged. "),
                    Style::default()
                        .fg(theme.pr_merged.to_color())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "N starts a new review for the next piece of work; this one is archived.",
                    text_style(theme),
                ),
            ]))
            .style(Style::default().bg(theme.effective_header_bg())),
            chunks[next],
        );
        next += 1;
    }
    match room.tab {
        RoomTab::Agenda => draw_agenda_tab(frame, chunks[next], room, theme),
        RoomTab::Usage => draw_usage_tab(frame, chunks[next], room, theme),
    }
    next += 1;
    if typing {
        draw_input(frame, chunks[next], room, theme);
        next += 1;
    }
    draw_footer(frame, chunks[next], room, theme);
    if room.finish.is_some() {
        draw_finish(frame, room, theme);
    }
    if room.help_open {
        draw_help(frame, theme);
    }
}

/// The finish flow's modal: destination rows, or a confirmation line.
fn draw_finish(frame: &mut Frame, room: &DesignReviewRoom, theme: &Theme) {
    let Some(finish) = &room.finish else {
        return;
    };
    let area = centered_rect(70, 60, frame.area());
    frame.render_widget(Clear, area);
    let hint = |text: &str| Line::from(Span::styled(text.to_string(), muted(theme)));
    let (title, lines) = match &finish.stage {
        FinishStage::Destination(pick) => {
            let mut lines = Vec::new();
            if let Some(brief) = &finish.brief {
                lines.push(Line::from(Span::styled(
                    brief.text.lines().next().unwrap_or_default().to_string(),
                    text_style(theme),
                )));
                lines.push(Line::raw(""));
            }
            lines.push(hint("Where should the brief go?"));
            for (index, row) in pick.rows.iter().enumerate() {
                let marker = if index == pick.selected { "▶ " } else { "  " };
                let mut line = Line::from(Span::styled(
                    format!("{marker}{}", row.label()),
                    text_style(theme),
                ));
                if index == pick.selected {
                    line = line.style(
                        Style::default()
                            .bg(theme.selection.to_color())
                            .add_modifier(Modifier::BOLD),
                    );
                }
                lines.push(line);
            }
            lines.push(Line::raw(""));
            lines.push(hint("j/k choose · Enter next · Esc cancel"));
            (" Send changes ", lines)
        }
        FinishStage::ConfirmSend(pick) => {
            let destination = pick
                .rows
                .get(pick.selected)
                .map(|row| row.label())
                .unwrap_or_default();
            let mut lines = vec![Line::from(Span::styled(
                format!("Send the brief to: {destination}"),
                text_style(theme),
            ))];
            if let Some(brief) = &finish.brief {
                lines.push(Line::raw(""));
                lines.extend(
                    brief
                        .text
                        .lines()
                        .map(|l| Line::from(Span::styled(l.to_string(), text_style(theme)))),
                );
                lines.push(Line::raw(""));
                lines.push(hint(&format!(
                    "about {} tokens; a brief of 2000 or more goes through a file",
                    brief.estimated_tokens()
                )));
            }
            lines.push(hint("Enter send · Esc back"));
            (" Confirm ", lines)
        }
        FinishStage::ConfirmApprove => (
            " Approve ",
            vec![
                Line::from(Span::styled(
                    "Every item is accepted. Approve this design?",
                    text_style(theme),
                )),
                Line::from(Span::styled(
                    format!(
                        "{} open decision(s) will be marked accepted.",
                        finish.open_decisions
                    ),
                    text_style(theme),
                )),
                Line::raw(""),
                hint("Enter approve · Esc cancel"),
            ],
        ),
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(pane_block(title.to_string(), theme))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn text_style(theme: &Theme) -> Style {
    Style::default().fg(theme.text.to_color())
}

fn muted(theme: &Theme) -> Style {
    Style::default().fg(theme.text_muted.to_color())
}

fn state_color(state: ItemState, theme: &Theme) -> ratatui::style::Color {
    match state {
        ItemState::Accepted => theme.success.to_color(),
        ItemState::ChangeRequested => theme.warning.to_color(),
        ItemState::QuestionOpen | ItemState::ReReview => theme.info.to_color(),
        ItemState::Pending => theme.text_muted.to_color(),
    }
}

fn draw_header(frame: &mut Frame, area: Rect, room: &DesignReviewRoom, theme: &Theme) {
    let tab = |label: &'static str, active: bool| {
        let style = if active {
            Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            muted(theme)
        };
        Span::styled(label, style)
    };
    let title = Line::from(vec![
        Span::raw("  "),
        Span::styled(
            header_label(),
            Style::default()
                .fg(theme.primary.to_color())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  ·  Round {}", room.round), text_style(theme)),
        Span::styled(
            room.delta
                .map(|delta| format!("  {}", delta.header(room.round)))
                .unwrap_or_default(),
            muted(theme),
        ),
        Span::styled(
            verdict_label(room.verdict.as_deref())
                .map(|label| format!("  ·  {label}"))
                .unwrap_or_default(),
            Style::default()
                .fg(if room.read_only() {
                    theme.success.to_color()
                } else {
                    theme.warning.to_color()
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  ·  {} (u: usage)", room.cost_total),
            text_style(theme),
        ),
    ]);
    let reviewed = room
        .items
        .iter()
        .filter(|i| ItemState::parse(&i.state) == ItemState::Accepted)
        .count();
    let sub = Line::from(vec![
        Span::raw("  "),
        tab("Agenda", room.tab == RoomTab::Agenda),
        Span::raw("   "),
        tab("Usage", room.tab == RoomTab::Usage),
        Span::styled(
            format!(
                "     {} / {}  ·  {} of {} accepted",
                room.project_name,
                room.feature_name,
                reviewed,
                room.items.len()
            ),
            muted(theme),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(vec![title, sub]).style(Style::default().bg(theme.effective_header_bg())),
        area,
    );
}

/// A box of the Agenda tab. Focus uses the PR workspace's colours: the
/// focused box has a warning-coloured border and a bold title in the same
/// colour, the others a muted border.
fn focus_block<'a>(title: String, focused: bool, theme: &Theme) -> Block<'a> {
    let (border, title_style) = if focused {
        let accent = theme.warning.to_color();
        (
            accent,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        )
    } else {
        (theme.text_muted.to_color(), text_style(theme))
    };
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border))
        .title(Span::styled(title, title_style))
        .style(Style::default().bg(theme.effective_header_bg()))
}

fn pane_block<'a>(title: String, theme: &Theme) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border.to_color()))
        .title(Span::styled(title, text_style(theme)))
        .style(Style::default().bg(theme.effective_header_bg()))
}

fn draw_agenda_tab(frame: &mut Frame, area: Rect, room: &mut DesignReviewRoom, theme: &Theme) {
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(agenda_width(room, area.width)),
            Constraint::Min(20),
        ])
        .split(area);
    draw_agenda(frame, panes[0], room, theme);
    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(62), Constraint::Min(4)])
        .split(panes[1]);
    draw_content(frame, right[0], room, theme);
    draw_thread(frame, right[1], room, theme);
}

/// The agenda box's width: its widest row plus borders, at least
/// [`AGENDA_MIN_WIDTH`] and at most a third of the room. Long detector-hit
/// summaries are truncated rather than widening the box.
fn agenda_width(room: &DesignReviewRoom, total: u16) -> u16 {
    let earlier = room.earlier_accepted_count();
    let widest = room
        .items
        .iter()
        .filter(|item| !room.is_hidden(item))
        .map(|item| {
            let row = AgendaRow::new(room, item);
            3 + row.label.chars().count() + row.decorations()
        })
        .chain((earlier > 0).then(|| earlier_summary("▸", earlier).chars().count()))
        .max()
        .unwrap_or(0);
    let cap = (total / 3).max(AGENDA_MIN_WIDTH);
    (widest as u16 + 2).clamp(AGENDA_MIN_WIDTH, cap)
}

/// The folded row standing for the items accepted in earlier rounds.
fn earlier_summary(glyph: &str, count: usize) -> String {
    format!("{glyph} {count} accepted earlier (z)")
}

/// The narrowest the agenda box gets, borders included.
const AGENDA_MIN_WIDTH: u16 = 22;

/// The parts of one agenda row after its state glyph.
struct AgendaRow<'a> {
    label: &'a str,
    marker: &'static str,
    badge: &'static str,
    dev: &'static str,
    stale: &'static str,
}

impl<'a> AgendaRow<'a> {
    fn new(room: &DesignReviewRoom, item: &'a crate::db::design_review::DesignReviewItem) -> Self {
        Self {
            label: agenda::list_label(&item.kind, &item.title),
            marker: delta_marker(room.round, item),
            badge: room
                .section_state(item)
                .and_then(section_badge)
                .unwrap_or(""),
            dev: if room.developer_batch.contains(&item.id) {
                " → dev"
            } else {
                ""
            },
            stale: item.stale.tag(),
        }
    }

    /// Columns taken by everything after the label.
    fn decorations(&self) -> usize {
        [self.marker, self.badge, self.dev, self.stale]
            .iter()
            .map(|part| part.chars().count())
            .sum()
    }
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(1);
    format!("{}…", text.chars().take(keep).collect::<String>())
}

fn draw_agenda(frame: &mut Frame, area: Rect, room: &mut DesignReviewRoom, theme: &Theme) {
    let focused = room.focus == RoomPane::Agenda;
    let block = focus_block(" Agenda ".to_string(), focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let visible = inner.height as usize;
    if visible == 0 {
        return;
    }
    // Round two and later fold the items that arrived accepted behind one
    // summary row (`None`); round 1 lists every item, as before.
    let earlier = room.earlier_accepted_count();
    let mut rows: Vec<Option<usize>> = Vec::with_capacity(room.items.len() + 1);
    if earlier > 0 {
        rows.push(None);
    }
    rows.extend(
        room.items
            .iter()
            .enumerate()
            .filter(|(_, item)| !room.is_hidden(item))
            .map(|(index, _)| Some(index)),
    );
    let selected_row = rows
        .iter()
        .position(|row| *row == Some(room.selected))
        .unwrap_or(0);
    if selected_row < room.list_scroll {
        room.list_scroll = selected_row;
    } else if selected_row >= room.list_scroll + visible {
        room.list_scroll = selected_row + 1 - visible;
    }
    let width = inner.width as usize;
    let lines: Vec<Line> = rows
        .iter()
        .skip(room.list_scroll)
        .take(visible)
        .map(|row| {
            let Some(index) = *row else {
                let glyph = if room.show_earlier_accepted {
                    "▾"
                } else {
                    "▸"
                };
                return Line::from(Span::styled(
                    truncate(&earlier_summary(glyph, earlier), width),
                    muted(theme),
                ));
            };
            let item = &room.items[index];
            let state = ItemState::parse(&item.state);
            let row = AgendaRow::new(room, item);
            let body = truncate(row.label, width.saturating_sub(3 + row.decorations()));
            let AgendaRow {
                marker,
                badge,
                dev,
                stale,
                ..
            } = row;
            let mut line = Line::from(vec![
                Span::styled(
                    format!("{} ", state.glyph()),
                    Style::default().fg(state_color(state, theme)),
                ),
                Span::styled(body, text_style(theme)),
                Span::styled(marker, Style::default().fg(theme.info.to_color())),
                Span::styled(badge, muted(theme)),
                Span::styled(dev, Style::default().fg(theme.info.to_color())),
                Span::styled(stale, Style::default().fg(theme.warning.to_color())),
            ]);
            if index == room.selected {
                line = line.style(
                    Style::default()
                        .bg(theme.selection.to_color())
                        .add_modifier(Modifier::BOLD),
                );
            }
            line
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The delta agenda's marker on a row: `new` for an item first derived in a
/// later round, `reopened` for an accepted one that is pending again. Empty
/// in round 1.
fn delta_marker(round: i64, item: &crate::db::design_review::DesignReviewItem) -> &'static str {
    use crate::design_review::rounds::CarriedAs;
    if round < 2 {
        return "";
    }
    if item.carried_from.is_none() {
        return " · new";
    }
    let pending = ItemState::parse(&item.state) == ItemState::Pending;
    if pending && CarriedAs::parse(item.carried_as.as_deref()) == Some(CarriedAs::Reopened) {
        return " · reopened";
    }
    ""
}

fn draw_content(frame: &mut Frame, area: Rect, room: &mut DesignReviewRoom, theme: &Theme) {
    let (title, stale) = match room.selected_item() {
        Some(item) => (
            format!(
                " {} · {} ",
                truncate(&item.title, area.width.saturating_sub(24) as usize),
                ItemState::parse(&item.state).label()
            ),
            item.stale.banner(),
        ),
        None => (" Content ".to_string(), None),
    };
    let block = focus_block(title, room.focus == RoomPane::Content, theme);
    let mut inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    if let Some(text) = stale {
        let banner = Rect { height: 1, ..inner };
        frame.render_widget(
            Paragraph::new(Span::styled(
                text,
                Style::default().fg(theme.warning.to_color()),
            )),
            banner,
        );
        inner.y += 1;
        inner.height = inner.height.saturating_sub(1);
    }
    if room.items.is_empty() {
        return;
    }
    super::markdown::draw_markdown_document(
        frame,
        inner,
        &room.content,
        Path::new("design-review.md"),
        &mut room.content_scroll,
        &mut room.content_width,
        &mut room.content_lines,
        theme,
        Some(&mut room.diagrams),
    );
}

/// Lines of a thread, oldest first: a speaker line, the body, a blank line.
fn thread_lines<'a>(room: &DesignReviewRoom, theme: &Theme) -> Vec<Line<'a>> {
    let mut lines = Vec::new();
    let mut round_of_last = None;
    for turn in &room.turns {
        let round = room.turn_rounds.get(&turn.item_id).copied();
        if let (Some(last), Some(now)) = (round_of_last, round)
            && last != now
        {
            lines.push(Line::from(Span::styled(
                format!("── round {now} ──"),
                muted(theme),
            )));
            lines.push(Line::raw(""));
        }
        if round.is_some() {
            round_of_last = round;
        }
        let (speaker, color) = match turn.role.as_str() {
            "reviewer" => ("You".to_string(), theme.primary.to_color()),
            "developer" => ("Developer".to_string(), theme.success.to_color()),
            "record" => (
                format!("Record ({})", turn.level.as_deref().unwrap_or("L0")),
                theme.info.to_color(),
            ),
            other => {
                let mut speaker = match turn.level.as_deref() {
                    Some(level) => format!("{other} ({level})"),
                    None => other.to_string(),
                };
                match turn.status.as_str() {
                    "pending" => speaker.push_str(" · answering…"),
                    "failed" => speaker.push_str(" · failed"),
                    _ => {}
                }
                (speaker, theme.secondary.to_color())
            }
        };
        lines.push(Line::from(Span::styled(
            speaker,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        )));
        for body in turn.body.lines() {
            lines.push(Line::from(Span::styled(
                body.to_string(),
                text_style(theme),
            )));
        }
        lines.push(Line::raw(""));
    }
    lines
}

fn draw_thread(frame: &mut Frame, area: Rect, room: &mut DesignReviewRoom, theme: &Theme) {
    let block = focus_block(
        " Thread ".to_string(),
        room.focus == RoomPane::Thread,
        theme,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    if room.turns.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "No discussion yet. s asks a question, n adds a note, c requests a change.",
                muted(theme),
            ))
            .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }
    let paragraph = Paragraph::new(thread_lines(room, theme)).wrap(Wrap { trim: false });
    let total = paragraph.line_count(inner.width);
    let max_up = total.saturating_sub(inner.height as usize);
    room.thread_scroll = room.thread_scroll.min(max_up);
    let top = (max_up - room.thread_scroll) as u16;
    frame.render_widget(paragraph.scroll((top, 0)), inner);
}

fn draw_input(frame: &mut Frame, area: Rect, room: &DesignReviewRoom, theme: &Theme) {
    let Some(input) = &room.input else {
        return;
    };
    let width = area.width.saturating_sub(4) as usize;
    let shown: String = {
        let chars: Vec<char> = input.text.chars().collect();
        let start = chars.len().saturating_sub(width.saturating_sub(1));
        chars[start..].iter().collect()
    };
    let block = pane_block(format!(" {} ", input.kind.prompt()), theme).border_style(
        Style::default().fg(match input.kind {
            InputKind::RequestChange => theme.warning.to_color(),
            _ => theme.border_focus.to_color(),
        }),
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(shown, text_style(theme)),
            Span::styled("▏", Style::default().fg(theme.primary.to_color())),
        ]))
        .block(block),
        area,
    );
}

fn key_hint<'a>(key: &'a str, label: &'a str, theme: &Theme) -> [Span<'a>; 2] {
    [
        Span::styled(
            format!(" {key}"),
            Style::default()
                .fg(theme.shortcut_text.to_color())
                .bg(theme.shortcut_background.to_color()),
        ),
        Span::styled(format!(" {label} "), muted(theme)),
    ]
}

fn draw_footer(frame: &mut Frame, area: Rect, room: &DesignReviewRoom, theme: &Theme) {
    if let Some(confirm) = &room.confirm {
        let mut spans = vec![Span::styled(
            format!(" {} ", confirm.summary),
            Style::default().fg(theme.warning.to_color()),
        )];
        spans.extend(key_hint("y/Enter", "run", theme));
        spans.extend(key_hint("Esc", "cancel", theme));
        frame.render_widget(
            Paragraph::new(Line::from(spans))
                .wrap(Wrap { trim: true })
                .style(Style::default().bg(theme.effective_header_bg())),
            area,
        );
        return;
    }
    if room.restart_waiting {
        let mut spans = vec![Span::styled(
            " Starting a new review once the calls in flight finish… ".to_string(),
            Style::default().fg(theme.warning.to_color()),
        )];
        spans.extend(key_hint("Esc", "keep this review", theme));
        frame.render_widget(
            Paragraph::new(Line::from(spans))
                .wrap(Wrap { trim: true })
                .style(Style::default().bg(theme.effective_header_bg())),
            area,
        );
        return;
    }
    if room.restart_confirm {
        let mut spans = vec![Span::styled(
            " Start a new review? This review's decisions, rounds, threads and spend are \
             archived, and the agent numbers from Decision 1 again. "
                .to_string(),
            Style::default().fg(theme.warning.to_color()),
        )];
        spans.extend(key_hint("y/Enter", "start", theme));
        spans.extend(key_hint("Esc", "keep this review", theme));
        frame.render_widget(
            Paragraph::new(Line::from(spans))
                .wrap(Wrap { trim: true })
                .style(Style::default().bg(theme.effective_header_bg())),
            area,
        );
        return;
    }
    if room.developer_pricing || room.developer_confirm.is_some() {
        let mut spans = Vec::new();
        match &room.developer_confirm {
            Some(ask) => {
                spans.push(Span::styled(
                    format!(" {} ", ask.summary),
                    Style::default().fg(theme.warning.to_color()),
                ));
                spans.extend(key_hint("y/Enter", "send", theme));
            }
            None => spans.push(Span::styled(
                " Pricing the developer's context… ",
                Style::default().fg(theme.warning.to_color()),
            )),
        }
        spans.extend(key_hint("Esc", "cancel", theme));
        frame.render_widget(
            Paragraph::new(Line::from(spans))
                .wrap(Wrap { trim: true })
                .style(Style::default().bg(theme.effective_header_bg())),
            area,
        );
        return;
    }
    let ask_label = format!("ask developer ({})", room.developer_batch.len());
    let jk = match room.focus {
        RoomPane::Agenda => "move",
        RoomPane::Content | RoomPane::Thread => "scroll",
    };
    let hints: Vec<(&str, &str)> = if room.input.is_some() {
        vec![("Enter", "send"), ("Esc", "cancel"), ("Ctrl+U", "clear")]
    } else if room.finish.is_some() {
        vec![("j/k", "choose"), ("Enter", "next"), ("Esc", "back")]
    } else if room.read_only() && room.tab == RoomTab::Agenda {
        let mut hints = vec![("j/k", jk), ("h/l", "switch box"), ("o", "open files")];
        if room.earlier_accepted_count() > 0 {
            hints.push(("z", "earlier accepted"));
        }
        hints.extend([
            ("N", "new review"),
            ("Tab", "usage"),
            ("?", "help"),
            ("Esc", "close"),
        ]);
        hints
    } else if room.tab == RoomTab::Usage {
        if room.usage.drill.is_some() {
            vec![
                ("j/k", "move"),
                ("Esc", "back to groups"),
                ("y", "copy Markdown"),
            ]
        } else {
            vec![
                ("j/k", "move"),
                ("Enter", "calls"),
                ("g", "group by"),
                ("y", "copy Markdown"),
                ("Tab", "agenda"),
                ("?", "help"),
                ("Esc", "agenda"),
            ]
        }
    } else {
        let mut hints = vec![
            ("j/k", jk),
            ("h/l", "switch box"),
            ("a", "accept"),
            ("n", "note"),
            ("c", "request change"),
            ("s", "ask"),
            ("f", "finish"),
            ("1/2", "ask presenter"),
            ("3", "mark for developer"),
            ("D", &ask_label),
            ("o", "open files"),
        ];
        if room.earlier_accepted_count() > 0 {
            hints.push(("z", "earlier accepted"));
        }
        hints.extend([
            ("N", "new review"),
            ("Tab", "usage"),
            ("?", "help"),
            ("Esc", "close"),
        ]);
        hints
    };
    let mut spans = Vec::new();
    for (key, label) in hints {
        spans.extend(key_hint(key, label, theme));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans))
            .wrap(Wrap { trim: true })
            .style(Style::default().bg(theme.effective_header_bg())),
        area,
    );
}

fn draw_help(frame: &mut Frame, theme: &Theme) {
    let area = centered_rect(78, 80, frame.area());
    frame.render_widget(Clear, area);
    let entry = |key: &str, text: &str| {
        Line::from(vec![
            Span::styled(
                format!("  {key:<12}"),
                Style::default()
                    .fg(theme.primary.to_color())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(text.to_string(), text_style(theme)),
        ])
    };
    let heading = |text: &str| {
        Line::from(Span::styled(
            text.to_string(),
            Style::default()
                .add_modifier(Modifier::BOLD)
                .fg(theme.text.to_color()),
        ))
    };
    let lines = vec![
        heading("Design Review (Claude only for now)"),
        Line::raw(""),
        heading("Agenda"),
        entry(
            "h / l",
            "Focus the previous / next box: agenda, content, thread",
        ),
        entry(
            "j / k",
            "Move through the agenda, or scroll the focused box",
        ),
        entry(
            "Ctrl+D / U",
            "Scroll the focused box a page (PgDn / PgUp too)",
        ),
        entry("[ / ]", "Scroll the thread from any box"),
        entry("← / →", "Pan a wide diagram"),
        entry("m", "Show a diagram's source"),
        entry("a", "Accept the item"),
        entry("n", "Accept with a note"),
        entry("c", "Request a change"),
        entry("s", "Ask a question (answered from the decision's record)"),
        entry("f", "Finish: send changes to the developer, or approve"),
        entry(
            "1",
            "Escalate the latest question to the presenter, no tools (L1)",
        ),
        entry(
            "2",
            "Escalate it to the presenter's read-only deep dive (L2)",
        ),
        entry("", "Both show the estimated cost first; y or Enter runs it"),
        entry(
            "3",
            "Mark the item's latest question for the developer (up to 10)",
        ),
        entry(
            "D",
            "Ask the developer the marked questions (L3), or this item's",
        ),
        entry(
            "",
            "Shows the estimated cost from its transcript first; y or Enter sends",
        ),
        entry(
            "z",
            "Round two and later: show or hide items accepted in earlier rounds",
        ),
        entry("o / Enter", "Open the item's files in the diff viewer"),
        entry(
            "N",
            "Start a new review: archive this one, decisions number from 1",
        ),
        entry("Tab / u", "Open the Usage tab"),
        entry("Esc / q", "Close the room"),
        Line::raw(""),
        heading("Usage"),
        entry("g", "Group by phase, task, agent, model, item or round"),
        entry("Enter", "Open a group's calls"),
        entry("y", "Copy the table as Markdown"),
        entry("r", "Recompute estimates and reload"),
        Line::raw(""),
        Line::from(Span::styled(
            "~ estimated   * price assumed   - unavailable",
            muted(theme),
        )),
        Line::raw(""),
        Line::from(Span::styled(USAGE_ACCURACY_NOTE, text_style(theme))),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(pane_block(" Help ".to_string(), theme))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn pad(cells: &[String], widths: &[usize]) -> String {
    cells
        .iter()
        .zip(widths)
        .enumerate()
        .map(|(i, (cell, w))| {
            if i == 0 {
                format!("{cell:<w$}")
            } else {
                format!("{cell:>w$}")
            }
        })
        .collect::<Vec<_>>()
        .join("  ")
}

fn widths(header: &[&str], rows: &[Vec<String>]) -> Vec<usize> {
    (0..header.len())
        .map(|i| {
            rows.iter()
                .map(|r| r.get(i).map_or(0, |c| c.chars().count()))
                .chain(std::iter::once(header[i].chars().count()))
                .max()
                .unwrap_or(0)
        })
        .collect()
}

fn draw_usage_tab(frame: &mut Frame, area: Rect, room: &mut DesignReviewRoom, theme: &Theme) {
    let block = pane_block(" Usage ".to_string(), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let table = room.usage.table();
    let note = Line::from(Span::styled(USAGE_ACCURACY_NOTE, muted(theme)));

    let totals = usage::review_totals_line(&room.usage.rows, &room.usage.earlier);
    let totals_style = Style::default()
        .fg(theme.text.to_color())
        .add_modifier(Modifier::BOLD);
    if room.usage.rows.is_empty() {
        let mut lines = vec![
            Line::from(Span::styled(
                "No usage recorded yet. Staff runs and developer turns made for the review appear here.",
                muted(theme),
            )),
            Line::raw(""),
        ];
        if let Some(totals) = totals {
            lines.push(Line::from(Span::styled(totals, totals_style)));
            lines.push(Line::raw(""));
        }
        lines.push(note);
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        return;
    }

    let header_style = Style::default()
        .add_modifier(Modifier::BOLD)
        .fg(theme.text.to_color());
    let selection = Style::default().bg(theme.selection.to_color());
    // `head` stays put, `body` scrolls to keep the selection visible, `foot`
    // wraps at the bottom.
    let mut head: Vec<Line> = Vec::new();
    let mut body: Vec<Line> = Vec::new();
    let mut foot: Vec<Line> = vec![Line::raw("")];
    let selected_line;

    if let Some(group) = room.usage.drill.and_then(|g| table.groups.get(g)) {
        head.push(Line::from(Span::styled(
            format!(
                "Calls in {} {}  (Esc for groups)",
                table.grouping.label(),
                group.label
            ),
            text_style(theme),
        )));
        head.push(Line::raw(""));
        let rows: Vec<Vec<String>> = group
            .rows
            .iter()
            .map(|i| usage::call_cells(&room.usage.rows[*i]))
            .collect();
        let w = widths(&CALL_COLUMNS, &rows);
        let header: Vec<String> = CALL_COLUMNS.iter().map(|c| c.to_string()).collect();
        head.push(Line::from(Span::styled(pad(&header, &w), header_style)));
        for (index, row) in rows.iter().enumerate() {
            let mut line = Line::from(Span::styled(pad(row, &w), text_style(theme)));
            if index == room.usage.call_selected {
                line = line.style(selection);
            }
            body.push(line);
        }
        selected_line = room.usage.call_selected;
    } else {
        head.push(Line::from(Span::styled(
            format!("Group by: {}  (g to change)", table.grouping.label()),
            text_style(theme),
        )));
        head.push(Line::raw(""));
        let rows = usage::table_cells(&table);
        let mut header: Vec<&str> = COLUMNS.to_vec();
        header[0] = table.grouping.label();
        let w = widths(&header, &rows);
        let names: Vec<String> = header.iter().map(|c| c.to_string()).collect();
        head.push(Line::from(Span::styled(pad(&names, &w), header_style)));
        let total_index = rows.len() - 1;
        for (index, row) in rows.iter().enumerate() {
            if index == total_index {
                body.push(Line::from(Span::styled(
                    "─".repeat(pad(row, &w).chars().count()),
                    muted(theme),
                )));
            }
            let mut line = Line::from(Span::styled(pad(row, &w), text_style(theme)));
            if index == room.usage.selected && index != total_index {
                line = line.style(selection);
            }
            body.push(line);
        }
        selected_line = room.usage.selected;
        foot.push(Line::from(Span::styled(
            usage::footer_line(&table),
            text_style(theme),
        )));
        foot.push(Line::from(Span::styled(usage::MARKER_LEGEND, muted(theme))));
    }
    if let Some(totals) = totals {
        foot.push(Line::from(Span::styled(totals, totals_style)));
    }
    foot.push(Line::raw(""));
    foot.push(note);

    // The list keeps at least one row; the footer gives way first.
    let foot = Paragraph::new(foot).wrap(Wrap { trim: false });
    let head_height = (head.len() as u16).min(inner.height);
    let foot_height =
        (foot.line_count(inner.width) as u16).min(inner.height.saturating_sub(head_height + 1));
    let body_height = inner.height - head_height - foot_height;
    let [head_area, body_area, foot_area] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(head_height),
            Constraint::Length(body_height),
            Constraint::Length(foot_height),
        ])
        .areas(inner);

    let visible = body_area.height as usize;
    let scroll = &mut room.usage.scroll;
    if selected_line < *scroll {
        *scroll = selected_line;
    } else if visible > 0 && selected_line >= *scroll + visible {
        *scroll = selected_line + 1 - visible;
    }
    *scroll = (*scroll).min(body.len().saturating_sub(visible));

    frame.render_widget(Paragraph::new(head), head_area);
    frame.render_widget(Paragraph::new(body).scroll((*scroll as u16, 0)), body_area);
    frame.render_widget(foot, foot_area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::design_review::DesignReviewItem;
    use crate::design_review::agenda::Staleness;
    use ratatui::{Terminal, backend::TestBackend};

    pub(crate) fn blank_room() -> DesignReviewRoom {
        let item = |position: i64, kind: &str, title: &str, state: &str, stale: Staleness| {
            DesignReviewItem {
                id: format!("i{position}"),
                round_id: "r".into(),
                feature_id: "f".into(),
                project_id: "p".into(),
                position,
                kind: kind.into(),
                ref_key: Some(kind.into()),
                label: None,
                title: title.into(),
                paths: vec![],
                state: state.into(),
                stale,
                reply_kind: None,
                reply: None,
                created_at: "t".into(),
                updated_at: "t".into(),
                carried_from: None,
                carried_as: None,
            }
        };
        let view = crate::app::ViewState::new(
            "proj".into(),
            "feat".into(),
            "s".into(),
            "w".into(),
            "Claude".into(),
            crate::project::SessionKind::Claude,
            crate::project::VibeMode::default(),
            true,
        );
        DesignReviewRoom {
            from_view: view,
            feature_id: "f".into(),
            project_name: "proj".into(),
            feature_name: "feat".into(),
            workdir: std::path::PathBuf::from("/tmp"),
            round: 1,
            round_id: "r".into(),
            verdict: None,
            finish: None,
            items: vec![
                item(0, "brief", "Brief", "accepted", Staleness::Current),
                item(
                    1,
                    "decision",
                    "d1 Outbox file",
                    "pending",
                    Staleness::PossiblyStale,
                ),
                item(
                    2,
                    "unexplained-hit",
                    "Cargo.toml",
                    "pending",
                    Staleness::Retired,
                ),
            ],
            selected: 1,
            list_scroll: 0,
            decisions: vec![],
            turns: vec![],
            turn_rounds: Default::default(),
            show_earlier_accepted: false,
            delta: None,
            content: "# d1 Outbox file\n\n## Why\n\nappend only\n".into(),
            content_scroll: 0,
            content_width: 0,
            content_lines: vec![],
            diagrams: Default::default(),
            thread_scroll: 0,
            tab: RoomTab::Agenda,
            focus: RoomPane::Agenda,
            input: None,
            help_open: false,
            usage: Default::default(),
            cost_total: "—".into(),
            packet: Default::default(),
            confirm: None,
            developer_batch: Vec::new(),
            developer_pricing: false,
            developer_confirm: None,
            merged_pr: None,
            restart_confirm: false,
            restart_waiting: false,
            snapshot: Default::default(),
        }
    }

    fn render(room: &mut DesignReviewRoom, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_design_review(frame, room, &Theme::default()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_merged_pull_request_shows_the_new_review_banner_and_confirm() {
        let mut room = blank_room();
        let screen = render(&mut room, 220, 36);
        assert!(!screen.contains("is merged"), "{screen}");
        assert!(screen.contains("N new review"), "{screen}");

        room.merged_pr = Some(7);
        let screen = render(&mut room, 160, 36);
        assert!(
            screen.contains("PR #7 is merged. N starts a new review"),
            "{screen}"
        );

        room.restart_confirm = true;
        let screen = render(&mut room, 160, 36);
        assert!(screen.contains("Start a new review?"), "{screen}");
        assert!(screen.contains("y/Enter start"), "{screen}");
    }

    #[test]
    fn the_focused_box_uses_the_pr_workspace_focus_colours() {
        let theme = Theme::default();
        let corners = |room: &mut DesignReviewRoom| {
            let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
            terminal
                .draw(|frame| draw_design_review(frame, room, &theme))
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            // Each box's top-left corner: agenda, then the box after it.
            let row: Vec<_> = (0..120).map(|x| buffer[(x, 2)].clone()).collect();
            let starts: Vec<usize> = row
                .iter()
                .enumerate()
                .filter(|(_, cell)| cell.symbol() == "┌")
                .map(|(x, _)| x)
                .collect();
            (row[starts[0]].fg, row[starts[1]].fg)
        };
        let warning = theme.warning.to_color();
        let muted = theme.text_muted.to_color();
        let mut room = blank_room();
        assert_eq!(corners(&mut room), (warning, muted));
        room.focus = RoomPane::Content;
        assert_eq!(corners(&mut room), (muted, warning));
    }

    #[test]
    fn the_agenda_lists_decisions_by_name_and_stays_narrow() {
        let mut room = blank_room();
        room.items[1].title =
            "Decision 1: Target Antigravity CLI (agy), not Gemini CLI, for Gemini/Neon support"
                .into();
        room.items.push(DesignReviewItem {
            kind: "ask".into(),
            title: "Decision 1 asks: Should AMF write .agents/hooks.json when one exists?".into(),
            position: 3,
            ..room.items[1].clone()
        });
        let screen = render(&mut room, 200, 36);
        let row = |label: &str| {
            screen
                .lines()
                .find(|line| line.contains(label))
                .unwrap_or_else(|| panic!("missing {label:?}:\n{screen}"))
                .to_string()
        };
        // The full title is only in the content box's title.
        assert!(!row("○ Decision 1 ").contains("Antigravity"), "{screen}");
        assert!(!row("○ Decision 1 asks").contains("hooks.json"), "{screen}");
        assert!(
            screen.contains("Antigravity"),
            "the content box shows it:\n{screen}"
        );
        // The agenda box ends well short of a third of the 200 columns.
        let brief = row("✓ Brief");
        let edge = brief.chars().skip(1).position(|c| c == '│').unwrap();
        assert!(edge < 40, "agenda {edge} columns wide:\n{screen}");
    }

    #[test]
    fn agenda_tab_shows_header_agenda_content_and_thread() {
        let mut room = blank_room();
        let screen = render(&mut room, 120, 36);
        for want in [
            "Design Review · Claude only for now",
            "Round 1",
            "— (u: usage)",
            "✓ Brief",
            "○ d1 Outbox file",
            "stale?",
            "Possibly stale",
            "append only",
            "No discussion yet",
        ] {
            assert!(screen.contains(want), "missing {want:?}:\n{screen}");
        }
    }

    #[test]
    fn a_retired_item_is_not_called_possibly_stale() {
        let mut room = blank_room();
        room.selected = 2;
        let screen = render(&mut room, 120, 36);
        assert!(screen.contains("off agenda"), "{screen}");
        assert!(screen.contains("No longer on the agenda"), "{screen}");
        assert!(!screen.contains("Possibly stale"), "{screen}");
    }

    #[test]
    fn usage_lists_scroll_to_keep_the_selection_visible() {
        let mut room = blank_room();
        room.tab = RoomTab::Usage;
        room.usage.rows = (0..40)
            .map(|i| usage::UsageRow {
                id: i,
                phase: "prepare".into(),
                task: format!("task-{i:02}"),
                agent: "presenter".into(),
                model: Some(format!("model-{i:02}")),
                cost_usd: Some(0.01),
                started_at: "2026-11-13T10:00:00Z".into(),
                ..Default::default()
            })
            .collect();
        room.usage.grouping = usage::Grouping::Model;
        room.usage.selected = 39;
        let screen = render(&mut room, 120, 24);
        assert!(screen.contains("model-39"), "{screen}");
        assert!(!screen.contains("model-00"), "{screen}");

        room.usage.grouping = usage::Grouping::Agent;
        room.usage.selected = 0;
        room.usage.drill = Some(0);
        room.usage.call_selected = 39;
        let screen = render(&mut room, 120, 24);
        assert!(screen.contains("task-39"), "{screen}");
        assert!(!screen.contains("task-00"), "{screen}");
        room.usage.call_selected = 0;
        let screen = render(&mut room, 120, 24);
        assert!(screen.contains("task-00"), "{screen}");
    }

    #[test]
    fn narrow_terminals_still_draw() {
        let mut room = blank_room();
        let screen = render(&mut room, 60, 20);
        assert!(screen.contains("Design Review"), "{screen}");
    }

    #[test]
    fn usage_tab_and_help_render_the_accuracy_note() {
        let mut room = blank_room();
        room.tab = RoomTab::Usage;
        let screen = render(&mut room, 120, 36);
        assert!(screen.contains("No usage recorded yet"), "{screen}");
        assert!(screen.contains("#863"), "{screen}");
        room.help_open = true;
        let screen = render(&mut room, 120, 40);
        assert!(screen.contains("Group by phase"), "{screen}");
    }

    #[test]
    fn section_items_show_their_packet_state() {
        use crate::app::design_review::packet::{PacketStatus, SectionState};
        let mut room = blank_room();
        room.items[0].state = "pending".into();
        room.packet = PacketStatus {
            sections: vec![("brief", SectionState::Running)],
        };
        let screen = render(&mut room, 120, 36);
        assert!(screen.contains("○ Brief preparing…"), "{screen}");
        room.packet.sections[0].1 = SectionState::Failed("boom".into());
        assert!(render(&mut room, 120, 36).contains("Brief failed"));
        room.packet.sections[0].1 = SectionState::Skipped("no model".into());
        assert!(render(&mut room, 120, 36).contains("Brief skipped"));
        room.packet.sections[0].1 = SectionState::Done;
        let screen = render(&mut room, 120, 36);
        assert!(!screen.contains("Brief preparing") && !screen.contains("Brief failed"));
    }

    #[test]
    fn the_footer_shows_the_escalation_estimate_and_its_confirm_key() {
        use crate::app::design_review::presenter::{Escalation, LadderLevel};
        let mut room = blank_room();
        room.confirm = Some(Escalation {
            level: LadderLevel::L1,
            item_id: "i1".into(),
            staff: crate::design_packet::staff::StaffModel {
                harness: crate::project::AgentKind::Claude,
                model: "sonnet".into(),
                reasoning: None,
            },
            prompt: "p".into(),
            summary: "Ask the presenter (L1): est. $0.01".into(),
        });
        let screen = render(&mut room, 140, 36);
        assert!(
            screen.contains("Ask the presenter (L1): est. $0.01"),
            "{screen}"
        );
        assert!(screen.contains("y/Enter run"), "{screen}");
        room.confirm = None;
        assert!(render(&mut room, 160, 36).contains("ask presenter"));
    }

    fn round_two_room() -> DesignReviewRoom {
        let mut room = blank_room();
        room.round = 2;
        room.items[0].carried_from = Some("old-0".into());
        room.items[0].carried_as = Some("accepted".into());
        room.items[1].carried_from = Some("old-1".into());
        room.items[1].carried_as = Some("reopened".into());
        room.items[2].stale = Staleness::Current;
        room.items[2].carried_from = None;
        room.delta = Some(crate::design_review::rounds::RoundDelta {
            new: 1,
            reopened: 1,
            replied: 2,
        });
        room.selected = 1;
        room
    }

    #[test]
    fn the_agenda_is_wide_enough_for_the_earlier_accepted_row() {
        let mut room = round_two_room();
        for item in &mut room.items {
            item.title = "x".into();
        }
        let screen = render(&mut room, 200, 36);
        assert!(screen.contains("▸ 1 accepted earlier (z)"), "{screen}");
    }

    #[test]
    fn round_two_folds_earlier_accepted_items_behind_a_summary_row() {
        let mut room = round_two_room();
        let screen = render(&mut room, 200, 36);
        for want in [
            "Round 2",
            "(since round 1: 1 new, 1 reopened, 2 replied)",
            "▸ 1 accepted earlier (z)",
            "○ d1 Outbox file · reopened",
            "○ Cargo.toml · new",
            "z earlier accepted",
        ] {
            assert!(screen.contains(want), "missing {want:?}:\n{screen}");
        }
        assert!(!screen.contains("✓ Brief"), "{screen}");

        room.show_earlier_accepted = true;
        let screen = render(&mut room, 200, 36);
        assert!(screen.contains("▾ 1 accepted earlier (z)"), "{screen}");
        assert!(screen.contains("✓ Brief"), "{screen}");
    }

    #[test]
    fn round_one_draws_no_delta_chrome() {
        let mut room = blank_room();
        let screen = render(&mut room, 120, 36);
        for absent in [
            "since round",
            "earlier rounds",
            " · new",
            "reopened",
            "z earlier",
        ] {
            assert!(!screen.contains(absent), "unexpected {absent:?}:\n{screen}");
        }
    }

    #[test]
    fn the_thread_marks_where_the_round_changes() {
        let mut room = round_two_room();
        let turn = |id: &str, item: &str, body: &str| crate::db::design_review::DesignReviewTurn {
            id: id.into(),
            item_id: item.into(),
            round_id: None,
            feature_id: "f".into(),
            project_id: "p".into(),
            seq: 1,
            role: "reviewer".into(),
            level: None,
            body: body.into(),
            status: "done".into(),
            usage_id: None,
            created_at: "t".into(),
        };
        room.turns = vec![
            turn("a", "old-1", "first round words"),
            turn("b", "i1", "second round words"),
        ];
        room.turn_rounds = [("old-1".to_string(), 1), ("i1".to_string(), 2)].into();
        let screen = render(&mut room, 120, 40);
        assert!(screen.contains("── round 2 ──"), "{screen}");
        assert!(!screen.contains("── round 1 ──"), "{screen}");
        let first = screen.find("first round words").unwrap();
        let sep = screen.find("── round 2 ──").unwrap();
        let second = screen.find("second round words").unwrap();
        assert!(first < sep && sep < second, "{screen}");
    }
}
