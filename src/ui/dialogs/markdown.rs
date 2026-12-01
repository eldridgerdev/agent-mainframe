use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
};
use std::path::Path;

use crate::app::{MarkdownLoadingState, MarkdownViewerState};
use crate::theme::Theme;
use crate::ui::{Hint, fit_hints};

use super::super::dashboard::centered_rect;

/// Widest line of prose in the standalone viewer.
const READING_COLUMN: usize = 100;

pub fn draw_markdown_viewer(frame: &mut Frame, state: &mut MarkdownViewerState, theme: &Theme) {
    let mut area = frame.area();
    // The session context bar owns the top row; start below it so it does not
    // cover the border and title.
    if state.from_view.is_some() {
        area.y = area.y.saturating_add(1);
        area.height = area.height.saturating_sub(1);
    }
    crate::ui::draw_modal_overlay(frame, area, theme);

    let inner = {
        let block = Block::default()
            .title(" Markdown ")
            .borders(Borders::ALL)
            .style(Style::default().bg(theme.effective_header_bg()))
            .border_style(
                Style::default()
                    .fg(theme.info.to_color())
                    .add_modifier(Modifier::BOLD),
            );
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    };

    if inner.height < 5 {
        return;
    }

    let chunks = {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(2),
            ])
            .split(inner)
    };
    // Two columns of padding each side, a blank row above, and the scrollbar
    // in the last column with a gap before it, level with the text.
    let body = chunks[0];
    let text_area = Rect::new(
        body.x + 2,
        body.y + 1,
        body.width.saturating_sub(4),
        body.height.saturating_sub(1),
    );
    draw_document(
        frame,
        text_area,
        Rect::new(body.x, text_area.y, body.width, text_area.height),
        Some(READING_COLUMN),
        &state.content,
        &state.source_path,
        &mut state.scroll_offset,
        &mut state.rendered_width,
        &mut state.rendered_lines,
        theme,
        Some(&mut state.diagrams),
    );

    // Divider between the document and the footer, joined to the side borders.
    let divider = format!("├{}┤", "─".repeat(usize::from(inner.width)));
    frame.render_widget(
        Paragraph::new(divider).style(
            Style::default()
                .fg(theme.info.to_color())
                .bg(theme.effective_header_bg()),
        ),
        ratatui::layout::Rect::new(area.x, chunks[1].y, area.width, 1),
    );

    draw_footer(
        frame,
        chunks[2],
        state,
        usize::from(text_area.height),
        theme,
    );
}

/// The file and scroll position, then the key hints.
fn draw_footer(
    frame: &mut Frame,
    area: Rect,
    state: &MarkdownViewerState,
    visible_lines: usize,
    theme: &Theme,
) {
    let base = Style::default().bg(theme.effective_header_bg());
    let muted = base.fg(theme.text_muted.to_color());
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    let max_scroll = state.rendered_lines.len().saturating_sub(visible_lines);
    let percent = (state.scroll_offset * 100)
        .checked_div(max_scroll)
        .unwrap_or(100);
    let pan = state.diagrams.pan_status();
    let mut position = String::new();
    if let Some((first, last, total)) = pan {
        position.push_str(&format!("diagram cols {first}-{last} of {total}  "));
    }
    position.push_str(&format!("{percent}% "));

    let top = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(position.len() as u16 + 1),
        ])
        .split(rows[0]);
    frame.render_widget(
        Paragraph::new(format!(" {}", state.title)).style(
            base.fg(theme.secondary.to_color())
                .add_modifier(Modifier::ITALIC),
        ),
        top[0],
    );
    frame.render_widget(
        Paragraph::new(position)
            .alignment(Alignment::Right)
            .style(muted),
        top[1],
    );

    let hint = |key, label, priority| Hint {
        key,
        label,
        priority,
    };
    let mut hints = vec![
        hint("j/k", "scroll", 0),
        hint("Ctrl+j/k", "fast", 6),
        hint("PgUp/PgDn", "page", 4),
        hint("g/G", "top/bottom", 5),
    ];
    if pan.is_some() {
        hints.push(hint("h/l", "pan diagram", 1));
    }
    hints.push(hint(
        "d",
        if state.diagrams.show_source {
            "show diagrams"
        } else {
            "diagram source"
        },
        3,
    ));
    hints.push(hint("r", "refresh", 3));
    hints.push(hint("/", "files", 1));
    if state.return_to_picker.is_some() {
        hints.push(hint("b", "back", 1));
    }
    hints.push(hint("Esc", "close", 0));
    let key_style = base
        .fg(theme.warning.to_color())
        .add_modifier(Modifier::BOLD);
    frame.render_widget(
        Paragraph::new(fit_hints(
            &hints,
            usize::from(rows[1].width),
            key_style,
            muted,
        ))
        .style(base),
        rows[1],
    );
}

/// Render a scrollable markdown document into an existing content area.
/// Shared by the standalone markdown viewer and workflows such as the plan
/// interview review gate that need the same markdown presentation with their
/// own surrounding actions.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_markdown_document(
    frame: &mut Frame,
    area: ratatui::layout::Rect,
    content: &str,
    source_path: &Path,
    scroll_offset: &mut usize,
    rendered_width: &mut u16,
    rendered_lines: &mut Vec<ratatui::text::Line<'static>>,
    theme: &Theme,
    diagrams: Option<&mut crate::mermaid::DiagramDocument>,
) {
    draw_document(
        frame,
        area,
        area,
        None,
        content,
        source_path,
        scroll_offset,
        rendered_width,
        rendered_lines,
        theme,
        diagrams,
    );
}

/// [`draw_markdown_document`] with the scrollbar placed separately and an
/// optional centered reading column.
#[allow(clippy::too_many_arguments)]
fn draw_document(
    frame: &mut Frame,
    area: Rect,
    scrollbar_area: Rect,
    column: Option<usize>,
    content: &str,
    source_path: &Path,
    scroll_offset: &mut usize,
    rendered_width: &mut u16,
    rendered_lines: &mut Vec<Line<'static>>,
    theme: &Theme,
    diagrams: Option<&mut crate::mermaid::DiagramDocument>,
) {
    let visible_lines = area.height as usize;
    // Keep a column free only when the scrollbar is drawn over the text area.
    let reserved = u16::from(scrollbar_area.right() <= area.right());
    let render_width = area.width.saturating_sub(reserved).max(1);
    if *rendered_width != render_width || rendered_lines.is_empty() {
        let width = usize::from(render_width);
        let source = Some(source_path);
        let rendered = match (column, diagrams.as_deref()) {
            (Some(column), diagrams) => crate::markdown::render_markdown_column(
                content, theme, width, column, source, diagrams,
            ),
            (None, Some(diagrams)) => crate::markdown::render_markdown_with_diagrams(
                content, theme, width, source, diagrams,
            ),
            (None, None) => crate::markdown::render_markdown(content, theme, width, source),
        };
        if let Some(diagrams) = diagrams {
            diagrams.set_requests(rendered.diagram_requests);
            // A resize can shrink the range; keep the offset inside it.
            diagrams.pan = diagrams.pan.min(diagrams.max_pan());
        }
        *rendered_lines = rendered.lines;
        *rendered_width = render_width;
    }
    let total_visual_lines = rendered_lines.len();
    let max_scroll = total_visual_lines.saturating_sub(visible_lines);
    *scroll_offset = (*scroll_offset).min(max_scroll);
    let visible = rendered_lines
        .iter()
        .skip(*scroll_offset)
        .take(visible_lines)
        .cloned()
        .collect::<Vec<_>>();
    let paragraph = Paragraph::new(visible).style(Style::default().bg(theme.effective_header_bg()));
    frame.render_widget(paragraph, area);

    if total_visual_lines > visible_lines {
        let scrollbar = Scrollbar::default()
            .orientation(ScrollbarOrientation::VerticalRight)
            .begin_symbol(Some("↑"))
            .end_symbol(Some("↓"));
        let mut scrollbar_state = ScrollbarState::new(total_visual_lines)
            .position(*scroll_offset)
            .viewport_content_length(visible_lines);
        frame.render_stateful_widget(scrollbar, scrollbar_area, &mut scrollbar_state);
    }
}

pub fn draw_markdown_loading(
    frame: &mut Frame,
    state: &MarkdownLoadingState,
    throbber_state: &throbber_widgets_tui::ThrobberState,
    theme: &Theme,
) {
    let area = centered_rect(54, 28, frame.area());
    crate::ui::draw_modal_overlay(frame, area, theme);

    let block = Block::default()
        .title(" Markdown ")
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_header_bg()))
        .border_style(
            Style::default()
                .fg(theme.info.to_color())
                .add_modifier(Modifier::BOLD),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let throbber = throbber_widgets_tui::Throbber::default()
        .style(Style::default().fg(theme.warning.to_color()));
    let spinner = throbber.to_symbol_span(throbber_state);

    let loading = Paragraph::new(vec![
        Line::from(""),
        Line::from(vec![
            spinner,
            Span::styled(
                " Loading markdown...",
                Style::default()
                    .fg(theme.text.to_color())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            state.title.clone(),
            Style::default().fg(theme.text_muted.to_color()),
        )),
    ]);

    frame.render_widget(loading, inner);
}
