use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
    },
};

use crate::app::{TextSelection, ViewState};
use crate::context_display::format_context_indicator;
use crate::context_tracking::ContextBand;
use crate::project::{SessionKind, VibeMode};
use crate::theme::Theme;

/// The Ctrl+Space menu in a session view: `(group, key, description)`.
///
/// This is the single source of truth for what the menu lists. Entries are
/// rendered under a dim heading per consecutive `group`; consumers that only
/// want the flat key table (e.g. the help overlay) can ignore the first field.
/// Leader key that toggles compose/direct input. Not in `LEADER_COMMANDS`:
/// it is inserted only when the session has a compose box, and help
/// documents it from this constant.
pub(crate) const COMPOSE_TOGGLE_KEY: &str = "e";

pub(crate) const LEADER_COMMANDS: &[(&str, &str, &str)] = &[
    ("Sessions", "q", "Exit view"),
    ("Sessions", "t / T", "Next / prev session"),
    ("Sessions", "w", "Session switcher"),
    ("Sessions", "x", "Stop session"),
    ("Sessions", "b", "Show / hide sidebar"),
    ("Sessions", "v", "Expand / collapse todos"),
    ("Sessions", "o", "Scroll mode"),
    ("Sessions", "r", "Refresh statuses"),
    ("Sessions", "R", "Refresh pane sizing"),
    ("Bookmarks", "h", "Bookmark picker"),
    ("Bookmarks", "H", "Bookmark session"),
    ("Bookmarks", "M", "Unbookmark session"),
    ("Bookmarks", "1-9", "Jump to bookmark slot"),
    ("Bookmarks", "i", "Needs attention"),
    ("Agent", "/", "Command picker"),
    ("Agent", "a", "Local commands"),
    ("Agent", "s", "Steering coach (experimental)"),
    ("Agent", "g", "Generate summary"),
    ("Agent", "l", "Latest prompt"),
    ("Agent", "p", "Prompt library"),
    ("Agent", "E", "Headless prompt overrides"),
    ("Agent", "B", "Model / reasoning advice"),
    ("Agent", "F", "Fresh context"),
    ("Agent", "N", "Quick-capture a TODO"),
    ("Agent", "A", "Manage harnesses"),
    ("Review & plan", "d", "Diff viewer (all changes / commit)"),
    ("Review & plan", "m", "Markdown viewer"),
    ("Review & plan", "n", "Open current plan"),
    ("Review & plan", "u", "Terminal notes from the agent"),
    ("Review & plan", "V", "Check pending diff review"),
    ("Review & plan", "f", "Final review"),
    ("Review & plan", "W", "AI Review"),
    ("Review & plan", "y", "Design Review (Claude only for now)"),
    ("Review & plan", "G", "PR Workspace"),
    ("Review & plan", "U", "PR Triage (legacy)"),
    ("Remote & help", "c", "Copy Claude /rc URL"),
    ("Remote & help", "O", "Open Claude /rc URL"),
    ("Remote & help", "C", "AMF Remote server on / off"),
    ("Remote & help", "Q", "Pair a phone (QR)"),
    ("Remote & help", "D", "Debug log"),
    ("Remote & help", "?", "Help"),
];

/// One row of a command menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MenuRow {
    Heading(String),
    Entry(String, String),
}

/// Rows scrolled per PageUp/PageDown in the leader menu.
pub(crate) const LEADER_MENU_PAGE: usize = 8;

const CLAUDE_SIDEBAR_WIDTH: u16 = 32;
const OPENCODE_SIDEBAR_WIDTH: u16 = 36;
const SIDEBAR_MIN_MAIN_WIDTH: u16 = 72;
pub(crate) const SCROLLBAR_WIDTH: u16 = 1;

pub(crate) use crate::app::agent_sidebar::AgentSidebarData;
use crate::app::agent_sidebar::{
    SidebarSectionKind, SidebarTone, parse_usage_bar_line, sidebar_section_bodies, sidebar_title,
    sidebar_value_tone,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentLayout {
    main: Rect,
    sidebar: Option<Rect>,
}

#[derive(Debug, Clone)]
struct SidebarSection {
    title: &'static str,
    body: String,
    constraint: Constraint,
    /// Band-driven accent for the section header/border. `None` defers to
    /// `sidebar_section_color`; the Context section sets it so a calm reading
    /// and an elevated one differ without a title change.
    accent_band: Option<ContextBand>,
}

impl SidebarSection {
    fn new(title: &'static str, body: String, constraint: Constraint) -> Self {
        Self {
            title,
            body,
            constraint,
            accent_band: None,
        }
    }

    fn with_accent_band(mut self, band: ContextBand) -> Self {
        self.accent_band = Some(band);
        self
    }
}

pub(crate) fn viewing_main_width(view: &ViewState, total_width: u16) -> u16 {
    sidebar_width(view, total_width)
        .map(|sidebar_width| total_width.saturating_sub(sidebar_width))
        .unwrap_or(total_width)
}

fn preferred_sidebar_width(view: &ViewState) -> u16 {
    match view.session_kind {
        SessionKind::Opencode => OPENCODE_SIDEBAR_WIDTH,
        _ => CLAUDE_SIDEBAR_WIDTH,
    }
}

fn sidebar_width(view: &ViewState, total_width: u16) -> Option<u16> {
    view.sidebar_session_kind()?;

    let sidebar_width = preferred_sidebar_width(view);
    if total_width < SIDEBAR_MIN_MAIN_WIDTH + sidebar_width {
        return None;
    }

    Some(sidebar_width)
}

fn split_content_area(content_area: Rect, view: &ViewState) -> ContentLayout {
    let Some(sidebar_width) = sidebar_width(view, content_area.width) else {
        return ContentLayout {
            main: content_area,
            sidebar: None,
        };
    };

    let main_width = content_area.width.saturating_sub(sidebar_width);
    if main_width == 0 {
        return ContentLayout {
            main: content_area,
            sidebar: None,
        };
    }

    ContentLayout {
        main: Rect::new(
            content_area.x,
            content_area.y,
            main_width,
            content_area.height,
        ),
        sidebar: Some(Rect::new(
            content_area.x + main_width,
            content_area.y,
            sidebar_width,
            content_area.height,
        )),
    }
}

fn rainbow_spans(text: &str, theme: &Theme) -> Vec<Span<'static>> {
    let colors = [
        theme.danger.to_color(),
        theme.warning.to_color(),
        theme.success.to_color(),
        theme.primary.to_color(),
        theme.info.to_color(),
        theme.secondary.to_color(),
    ];
    text.chars()
        .enumerate()
        .map(|(i, ch)| {
            let color = colors[i % colors.len()];
            Span::styled(
                ch.to_string(),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )
        })
        .collect()
}

/// The embedded view's needs-attention badge, or `None` when nothing wants
/// looking at. Public so hit-testing can measure exactly what the header
/// renders rather than reimplementing it.
pub fn attention_badge_text(attention_count: usize) -> Option<String> {
    (attention_count > 0).then(|| {
        format!(
            " | {} need{} attention",
            attention_count,
            if attention_count == 1 { "s" } else { "" },
        )
    })
}

/// Header hint for where typed keys go in an agent session: into the compose
/// box, or (with compose switched off) straight to the agent.
fn typing_hint(compose_intercept: Option<bool>) -> Option<&'static str> {
    match compose_intercept? {
        true => Some(" \u{00b7} type to compose "),
        false => Some(" \u{00b7} keys go to the agent (Ctrl+Space e: compose) "),
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // exercised only by unit tests
pub(crate) fn draw(
    frame: &mut Frame,
    view: &ViewState,
    pane_content: &str,
    sidebar_data: Option<&AgentSidebarData>,
    leader_active: bool,
    attention_count: usize,
    tmux_cursor: Option<(u16, u16)>,
    compose_intercept: Option<bool>,
    next_prev_feature: (Option<char>, Option<char>),
    theme: &Theme,
) {
    let throbber_state = throbber_widgets_tui::ThrobberState::default();
    draw_with_lines(
        frame,
        view,
        pane_content,
        &[],
        sidebar_data,
        leader_active,
        attention_count,
        tmux_cursor,
        compose_intercept,
        next_prev_feature,
        &throbber_state,
        theme,
        0,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_with_lines(
    frame: &mut Frame,
    view: &ViewState,
    pane_content: &str,
    pane_lines: &[Line<'static>],
    sidebar_data: Option<&AgentSidebarData>,
    leader_active: bool,
    attention_count: usize,
    tmux_cursor: Option<(u16, u16)>,
    compose_intercept: Option<bool>,
    next_prev_feature: (Option<char>, Option<char>),
    throbber_state: &throbber_widgets_tui::ThrobberState,
    theme: &Theme,
    leader_scroll: usize,
) -> usize {
    let mut leader_max_scroll = 0;
    let area = frame.area();
    let header_area = Rect::new(area.x, area.y, area.width, 1);
    let content_area = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let layout = split_content_area(content_area, view);
    let main_content_area = layout.main;

    // Single line header - minimal info
    let mut header_spans = vec![Span::raw("  ")];

    // Hide project/feature/session info when leader or scroll is active
    if !leader_active && !view.scroll_mode {
        header_spans.push(Span::styled(
            format!("{} ", view.project_name),
            Style::default()
                .fg(theme.project_title.to_color())
                .add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            format!("/{} ", view.feature_name),
            Style::default()
                .fg(theme.warning.to_color())
                .add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            format!("/{} ", view.session_label),
            Style::default().fg(theme.text.to_color()),
        ));
        match view.vibe_mode {
            VibeMode::Vibeless => header_spans.push(Span::styled(
                "[vibeless] ",
                Style::default().fg(theme.mode_vibeless.to_color()),
            )),
            VibeMode::Vibe => header_spans.push(Span::styled(
                "[vibe] ",
                Style::default().fg(theme.mode_vibe.to_color()),
            )),
            VibeMode::SuperVibe => {
                header_spans.push(Span::raw("["));
                header_spans.extend(rainbow_spans("supervibe", theme));
                header_spans.push(Span::raw("] "));
            }
        };
        if let Some(pending) = view.pending_vibe_mode_badge() {
            header_spans.push(Span::styled(
                pending,
                Style::default().fg(theme.warning.to_color()),
            ));
        }
        if view.review {
            header_spans.push(Span::styled(
                "[review] ",
                Style::default().fg(theme.mode_review.to_color()),
            ));
        }
    }

    if view.scroll_mode {
        let scroll_pct = if view.scroll_total_lines > 0 && !view.scroll_passthrough {
            (view.scroll_offset as f64 / view.scroll_total_lines as f64 * 100.0) as u8
        } else {
            0
        };
        let mode_label = if view.scroll_passthrough {
            "APP"
        } else {
            &format!("{}%", scroll_pct)
        };
        header_spans.push(Span::styled(
            format!("| SCROLL COPY {mode_label} "),
            Style::default()
                .fg(theme.shortcut_text.to_color())
                .bg(theme.info.to_color())
                .add_modifier(Modifier::BOLD),
        ));
        let help = if view.scroll_passthrough {
            "wheel/j/k/Ctrl+j/k:PgUp/Dn - q/Esc:exit"
        } else {
            "wheel/j/k/Ctrl+j/k:scroll PgUp/Dn:page - q/Esc:exit"
        };
        header_spans.push(Span::styled(
            help,
            Style::default().fg(theme.secondary.to_color()),
        ));
    } else if leader_active {
        header_spans.push(Span::styled(
            "|LEADER ",
            Style::default()
                .fg(theme.shortcut_text.to_color())
                .bg(theme.shortcut_background.to_color())
                .add_modifier(Modifier::BOLD),
        ));
        header_spans.push(Span::styled(
            "press a command key",
            Style::default().fg(theme.shortcut_background.to_color()),
        ));
    } else {
        header_spans.push(Span::styled(
            "| ",
            Style::default().fg(theme.text_muted.to_color()),
        ));
        header_spans.push(Span::styled(
            "Ctrl+Space",
            Style::default().fg(theme.warning.to_color()),
        ));
        header_spans.push(Span::styled(
            ": commands",
            Style::default().fg(theme.text.to_color()),
        ));
        // Say where typing goes. On a narrow line the project name gives
        // way first (feature and session still identify the view); if even
        // that is not enough, the hint is the part left out.
        if let Some(hint) = typing_hint(compose_intercept) {
            let width = header_area.width as usize;
            let hint_w = hint.chars().count();
            let used: usize = header_spans.iter().map(|s| s.width()).sum();
            let project_w = header_spans.get(1).map_or(0, |s| s.width());
            let fits = if used + hint_w <= width {
                true
            } else if used - project_w + hint_w <= width && header_spans.len() > 2 {
                header_spans.remove(1);
                // The feature span opened with the separator after the project.
                let feature = header_spans[1].clone();
                header_spans[1] = Span::styled(
                    feature.content.trim_start_matches('/').to_string(),
                    feature.style,
                );
                true
            } else {
                false
            };
            if fits {
                header_spans.push(Span::styled(
                    hint,
                    Style::default().fg(theme.text_muted.to_color()),
                ));
            }
        }
    }

    if !view.scroll_mode
        && let Some(text) = attention_badge_text(attention_count)
    {
        header_spans.push(Span::styled(
            text,
            Style::default()
                .fg(theme.danger.to_color())
                .add_modifier(Modifier::BOLD),
        ));
    }

    let header = Paragraph::new(Line::from(header_spans))
        .style(Style::default().bg(theme.effective_header_bg()));
    frame.render_widget(header, header_area);

    if let Some(sidebar_area) = layout.sidebar {
        let fallback_agent_kind = view.sidebar_session_kind().unwrap_or(SessionKind::Claude);
        draw_agent_sidebar(
            frame,
            sidebar_area,
            sidebar_data,
            fallback_agent_kind,
            theme,
        );
    }

    if view.startup_mask_active() {
        draw_startup_loading(frame, main_content_area, view, throbber_state, theme);
    } else if view.scroll_mode && !view.scroll_passthrough {
        let scrollbar_width = SCROLLBAR_WIDTH.min(main_content_area.width);
        let content_width = main_content_area.width.saturating_sub(scrollbar_width);
        let content_area = Rect::new(
            main_content_area.x,
            main_content_area.y,
            content_width,
            main_content_area.height,
        );

        if scrollbar_width > 0 {
            let scrollbar_area = Rect::new(
                main_content_area.x + content_width,
                main_content_area.y,
                scrollbar_width,
                main_content_area.height,
            );
            let scrollbar = Scrollbar::default()
                .orientation(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"));
            let mut scrollbar_state = ScrollbarState::new(view.scroll_total_lines)
                .position(view.scroll_offset)
                .viewport_content_length(main_content_area.height as usize);
            frame.render_stateful_widget(scrollbar, scrollbar_area, &mut scrollbar_state);
        }

        let text = scroll_content_to_lines_with_selection(
            &view.scroll_content,
            view.scroll_offset,
            main_content_area.height,
            content_area.width,
            &view.selection,
            theme,
        );
        let paragraph = Paragraph::new(text).style(
            Style::default()
                .fg(theme.text.to_color())
                .bg(theme.effective_bg()),
        );
        frame.render_widget(paragraph, content_area);
    } else {
        let pane_style = Style::default()
            .fg(theme.text.to_color())
            .bg(theme.effective_bg());
        if view.selection.has_selection || pane_lines.is_empty() {
            let text = ansi_to_ratatui_text_with_selection(
                pane_content,
                main_content_area.width,
                main_content_area.height,
                &view.selection,
                theme,
            );
            let paragraph = Paragraph::new(text).style(pane_style);
            frame.render_widget(paragraph, main_content_area);
        } else {
            // Write the already-rendered lines straight into the frame
            // buffer instead of cloning every line per draw
            // (`pane_lines.to_vec()` was a per-frame allocation of the
            // whole screen's spans).
            let buf = frame.buffer_mut();
            buf.set_style(main_content_area, pane_style);
            for (i, line) in pane_lines
                .iter()
                .take(main_content_area.height as usize)
                .enumerate()
            {
                buf.set_line(
                    main_content_area.x,
                    main_content_area.y + i as u16,
                    line,
                    main_content_area.width,
                );
            }
        }

        if !view.scroll_mode
            && let Some((cursor_x, cursor_y)) = tmux_cursor
        {
            let max_x = main_content_area.width.saturating_sub(1);
            let max_y = main_content_area.height.saturating_sub(1);
            let abs_x = main_content_area.x + cursor_x.min(max_x);
            let abs_y = main_content_area.y + cursor_y.min(max_y);
            let frame_max_x = frame.area().width.saturating_sub(1);
            let frame_max_y = frame.area().height.saturating_sub(1);
            frame.set_cursor_position(Position::new(
                abs_x.min(frame_max_x),
                abs_y.min(frame_max_y),
            ));
        }
    }

    if leader_active {
        leader_max_scroll = draw_leader_menu(
            frame,
            main_content_area,
            theme,
            compose_intercept,
            next_prev_feature,
            leader_scroll,
        );
    }
    leader_max_scroll
}

fn draw_startup_loading(
    frame: &mut Frame,
    area: Rect,
    view: &ViewState,
    throbber_state: &throbber_widgets_tui::ThrobberState,
    theme: &Theme,
) {
    let bg = theme.effective_bg();
    frame.render_widget(Block::default().style(Style::default().bg(bg)), area);

    if area.width < 20 || area.height < 3 {
        return;
    }

    let panel_height = 5.min(area.height);
    let panel_y = area.y + area.height.saturating_sub(panel_height) / 2;
    let panel = Rect::new(area.x, panel_y, area.width, panel_height);
    let harness = match view.session_kind {
        SessionKind::Claude => "Claude",
        SessionKind::Codex => "Codex",
        SessionKind::Opencode => "opencode",
        SessionKind::Pi => "Pi",
        SessionKind::Antigravity => "Antigravity",
        _ => "agent",
    };
    let throbber = throbber_widgets_tui::Throbber::default()
        .throbber_style(Style::default().fg(theme.warning.to_color()))
        .throbber_set(throbber_widgets_tui::BRAILLE_EIGHT_DOUBLE)
        .use_type(throbber_widgets_tui::WhichUse::Spin);
    let spinner = throbber.to_symbol_span(throbber_state);
    let lines = vec![
        Line::from(vec![
            spinner,
            Span::styled(
                format!(" Starting {harness}"),
                Style::default()
                    .fg(theme.text.to_color())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(Span::styled(
            "Preparing the harness...",
            Style::default().fg(theme.secondary.to_color()),
        )),
    ];
    let paragraph = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .style(Style::default().bg(bg))
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, panel);
}

/// Whether the Active TODO section should show its completion keybind. Keep
/// this consistent with the Prompt and Plan sections: the compact chord is
/// always visible whenever the action is available.
fn active_todo_hint_visible(section_title: &str, affordance: bool) -> bool {
    section_title == "Active TODO" && affordance
}

fn draw_agent_sidebar(
    frame: &mut Frame,
    area: Rect,
    data: Option<&AgentSidebarData>,
    fallback_agent_kind: SessionKind,
    theme: &Theme,
) {
    if area.width < 16 || area.height < 8 {
        return;
    }

    let (agent_kind, title, title_color) = data
        .map(|data| {
            let (title, color) = sidebar_title_and_color(&data.agent_kind, theme);
            (data.agent_kind.clone(), title, color)
        })
        .unwrap_or_else(|| {
            let kind = fallback_agent_kind;
            let (title, color) = sidebar_title_and_color(&kind, theme);
            (kind, title, color)
        });

    let block = Block::default()
        .title(Span::styled(
            format!(" {title} "),
            Style::default()
                .fg(title_color)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.border.to_color()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let fallback = AgentSidebarData {
        agent_kind,
        status_text: String::new(),
        usage_text: None,
        model_text: None,
        prompt_text: String::new(),
        work_text: None,
        todos_text: None,
        active_todos_text: None,
        active_todo_affordance: false,
        summary_text: String::new(),
        issue_source_text: None,
        pr_triage_text: None,
        plan_text: String::new(),
        notes_text: None,
        context_snapshot: None,
        context_hint_visible: false,
    };
    let data = data.unwrap_or(&fallback);
    let sections_with_content = sidebar_sections(data, inner.width);
    let constraints = sections_with_content
        .iter()
        .map(|section| section.constraint)
        .collect::<Vec<_>>();

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);
    for (sidebar_section, section) in sections_with_content.iter().zip(sections.iter()) {
        let accent = match sidebar_section.accent_band {
            Some(band) => context_band_color(band, theme),
            None => sidebar_section_color(sidebar_section.title, theme),
        };
        let mut block = Block::default()
            .title_top(Line::from(Span::styled(
                format!(" {} ", sidebar_section.title),
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            )))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(accent));
        if sidebar_section.title == "Prompt" {
            block = block.title_top(
                Line::from(Span::styled(
                    " <leader l> ",
                    Style::default().fg(theme.text_muted.to_color()),
                ))
                .alignment(Alignment::Right),
            );
        }
        if sidebar_section.title == "PR Triage" {
            block = block.title_top(
                Line::from(Span::styled(
                    " <leader G> ",
                    Style::default().fg(theme.text_muted.to_color()),
                ))
                .alignment(Alignment::Right),
            );
        }
        if sidebar_section.title == "Plan" {
            block = block.title_top(
                Line::from(Span::styled(
                    " <leader n> ",
                    Style::default().fg(theme.text_muted.to_color()),
                ))
                .alignment(Alignment::Right),
            );
        }
        if sidebar_section.title == "Terminal Notes" {
            block = block.title_top(
                Line::from(Span::styled(
                    " <leader u> ",
                    Style::default().fg(theme.text_muted.to_color()),
                ))
                .alignment(Alignment::Right),
            );
        }
        if sidebar_section.title == "Context" && data.context_hint_visible {
            block = block.title_top(
                Line::from(Span::styled(
                    " <leader F> ",
                    Style::default().fg(theme.text_muted.to_color()),
                ))
                .alignment(Alignment::Right),
            );
        }
        if active_todo_hint_visible(sidebar_section.title, data.active_todo_affordance) {
            block = block.title_top(
                Line::from(Span::styled(
                    " <leader z> ",
                    Style::default().fg(theme.text_muted.to_color()),
                ))
                .alignment(Alignment::Right),
            );
        }
        let paragraph = Paragraph::new(styled_sidebar_lines(
            sidebar_section.title,
            sidebar_section.body.as_str(),
            theme,
        ))
        .wrap(Wrap { trim: false })
        .style(Style::default().bg(theme.effective_bg()))
        .block(block);
        frame.render_widget(paragraph, *section);
    }
}

fn sidebar_sections(data: &AgentSidebarData, section_width: u16) -> Vec<SidebarSection> {
    // Which sections appear, and in what order, is shared with the desktop
    // GUI (`app::agent_sidebar::sidebar_section_bodies`); only the heights
    // and the Active TODO title clamp are this renderer's.
    sidebar_section_bodies(data)
        .into_iter()
        .map(|(kind, body)| {
            let title = kind.title();
            match kind {
                SidebarSectionKind::Status => {
                    let height = status_section_height(&body, section_width);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::Usage => {
                    let height = usage_section_height(&body, section_width);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::Context => {
                    // The reading is always shown. The fresh-context call to
                    // action lives only in the section's title-top hint
                    // (`<leader F>`), the same place every other sidebar
                    // section advertises its shortcut, so it isn't repeated in
                    // the body.
                    let height = sidebar_section_height(&body, section_width, 1, 3);
                    let section = SidebarSection::new(title, body, Constraint::Length(height));
                    match data.context_snapshot.as_ref() {
                        Some(snapshot) => {
                            section.with_accent_band(format_context_indicator(snapshot).band)
                        }
                        None => section,
                    }
                }
                SidebarSectionKind::Plan => {
                    let height = sidebar_section_height(&body, section_width, 1, 2);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::Notes => {
                    let height = sidebar_section_height(&body, section_width, 1, 4);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::Issue => {
                    let height = sidebar_section_height(&body, section_width, 3, 5);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::PrTriage | SidebarSectionKind::Work => {
                    let height = sidebar_section_height(&body, section_width, 2, 6);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::Summary => {
                    let height = summary_section_height(&body, section_width);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::Prompt => {
                    let height = prompt_section_height(&body, section_width);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::Todos => {
                    let height = sidebar_section_height(&body, section_width, 2, 13);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
                SidebarSectionKind::ActiveTodo => {
                    // The box only needs to name the TODO, not carry its whole
                    // body: clamp the title (the first line) to two wrapped
                    // lines and keep the `State:` row that follows verbatim.
                    let inner_width = section_width.saturating_sub(2).max(1) as usize;
                    let (todo_title, rest) = match body.split_once('\n') {
                        Some((todo_title, rest)) => (todo_title, Some(rest)),
                        None => (body.as_str(), None),
                    };
                    let clamped_title = clamp_to_lines(todo_title, inner_width, 2);
                    let body = match rest {
                        Some(rest) => format!("{clamped_title}\n{rest}"),
                        None => clamped_title,
                    };
                    let height = sidebar_section_height(&body, section_width, 2, 3);
                    SidebarSection::new(title, body, Constraint::Length(height))
                }
            }
        })
        .collect()
}

fn sidebar_title_and_color(agent_kind: &SessionKind, theme: &Theme) -> (&'static str, Color) {
    let color = match agent_kind {
        SessionKind::Claude => theme.session_icon_claude.to_color(),
        SessionKind::Codex => theme.session_icon_codex.to_color(),
        SessionKind::Opencode => theme.session_icon_opencode.to_color(),
        SessionKind::Pi => theme.primary.to_color(),
        SessionKind::Antigravity => theme.secondary.to_color(),
        _ => theme.border.to_color(),
    };
    (sidebar_title(agent_kind), color)
}

fn sidebar_section_color(title: &str, theme: &Theme) -> Color {
    match title {
        "Status" => theme.warning.to_color(),
        "Usage" => theme.usage_low.to_color(),
        "Prompt" => theme.secondary.to_color(),
        "Work" => theme.primary.to_color(),
        "Todos" => theme.success.to_color(),
        "Active TODO" => theme.success.to_color(),
        "Summary" => theme.info.to_color(),
        "PR Triage" => theme.info.to_color(),
        "Plan" => theme.warning.to_color(),
        // The Context section normally carries an explicit band accent; this
        // is only the fallback if that is ever missing.
        "Context" => theme.success.to_color(),
        _ => theme.border.to_color(),
    }
}

/// Band -> accent color for the Context section, matching the session-row
/// indicator styling in `ui::list`.
fn context_band_color(band: ContextBand, theme: &Theme) -> Color {
    match band {
        ContextBand::Normal => theme.success.to_color(),
        ContextBand::Warning => theme.warning.to_color(),
        ContextBand::Critical => theme.danger.to_color(),
    }
}

/// Word-wrap `text` at `width` columns and keep at most `max_lines` of it,
/// appending an ellipsis to the final line when content had to be dropped.
/// Mirrors the word wrapping ratatui applies to the sidebar body closely
/// enough for a fixed-width section.
fn clamp_to_lines(text: &str, width: usize, max_lines: usize) -> String {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();

    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        if !current.is_empty() {
            if current.chars().count() + 1 + word_len <= width {
                current.push(' ');
                current.push_str(word);
                continue;
            }
            lines.push(std::mem::take(&mut current));
        }
        if word_len <= width {
            current.push_str(word);
        } else {
            let mut chunk = String::new();
            for ch in word.chars() {
                chunk.push(ch);
                if chunk.chars().count() == width {
                    lines.push(std::mem::take(&mut chunk));
                }
            }
            current = chunk;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }

    if lines.len() <= max_lines {
        return lines.join("\n");
    }

    lines.truncate(max_lines);
    if let Some(last) = lines.last_mut() {
        let mut trimmed: String = last.chars().take(width.saturating_sub(1)).collect();
        while trimmed.ends_with(' ') {
            trimmed.pop();
        }
        trimmed.push('…');
        *last = trimmed;
    }
    lines.join("\n")
}

fn sidebar_section_height(
    body: &str,
    section_width: u16,
    min_inner_lines: u16,
    max_inner_lines: u16,
) -> u16 {
    let inner_width = section_width.saturating_sub(2).max(1) as usize;
    let inner_lines = body
        .lines()
        .map(|line| {
            let line_width = line.chars().count().max(1);
            line_width.div_ceil(inner_width)
        })
        .sum::<usize>() as u16;
    inner_lines.clamp(min_inner_lines, max_inner_lines) + 2
}

fn prompt_section_height(body: &str, section_width: u16) -> u16 {
    sidebar_section_height(body, section_width, 1, 3)
}

fn status_section_height(body: &str, section_width: u16) -> u16 {
    sidebar_section_height(body, section_width, 1, 8)
}

fn usage_section_height(body: &str, section_width: u16) -> u16 {
    sidebar_section_height(body, section_width, 1, 4)
}

fn summary_section_height(body: &str, section_width: u16) -> u16 {
    sidebar_section_height(body, section_width, 1, 4)
}

fn styled_sidebar_lines<'a>(title: &str, body: &'a str, theme: &Theme) -> Vec<Line<'a>> {
    body.lines()
        .map(|line| {
            if title == "Active TODO" && line.ends_with("State: completed") {
                return Line::from(Span::styled(
                    line.to_string(),
                    Style::default()
                        .fg(theme.success.to_color())
                        .add_modifier(Modifier::DIM),
                ));
            }
            if title == "Usage"
                && let Some(spans) = usage_bar_line_spans(line, theme)
            {
                return Line::from(spans);
            }
            // Progress bar: "████░░░░ 2/5"
            if title == "Todos" && (line.starts_with('█') || line.starts_with('░')) {
                let split = line.find('░').unwrap_or(line.len());
                let (filled, rest) = line.split_at(split);
                return Line::from(vec![
                    Span::styled(
                        filled.to_string(),
                        Style::default().fg(theme.success.to_color()),
                    ),
                    Span::styled(
                        rest.to_string(),
                        Style::default().fg(theme.text_muted.to_color()),
                    ),
                ]);
            }
            // Checkbox lines: "✓ …", "● …", "○ …"
            if title == "Todos" {
                if let Some(rest) = line.strip_prefix("✓ ") {
                    return Line::from(vec![
                        Span::styled(
                            "✓ ".to_string(),
                            Style::default().fg(theme.success.to_color()),
                        ),
                        Span::styled(
                            rest.to_string(),
                            Style::default().fg(theme.text_muted.to_color()),
                        ),
                    ]);
                }
                if let Some(rest) = line.strip_prefix("● ") {
                    return Line::from(vec![
                        Span::styled(
                            "● ".to_string(),
                            Style::default()
                                .fg(theme.info.to_color())
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(rest.to_string(), Style::default().fg(theme.text.to_color())),
                    ]);
                }
                if let Some(rest) = line.strip_prefix("○ ") {
                    return Line::from(vec![
                        Span::styled(
                            "○ ".to_string(),
                            Style::default().fg(theme.text_muted.to_color()),
                        ),
                        Span::styled(rest.to_string(), Style::default().fg(theme.text.to_color())),
                    ]);
                }
                if line.starts_with('+') {
                    return Line::from(Span::styled(
                        line.to_string(),
                        Style::default().fg(theme.text_muted.to_color()),
                    ));
                }
            }
            if let Some((label, value)) = line.split_once(": ") {
                Line::from(vec![
                    Span::styled(
                        format!("{label}: "),
                        Style::default()
                            .fg(sidebar_section_color(title, theme))
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        value.to_string(),
                        sidebar_value_style(title, label, value, theme),
                    ),
                ])
            } else {
                Line::from(Span::styled(
                    line.to_string(),
                    sidebar_value_style(title, "", line, theme),
                ))
            }
        })
        .collect()
}

/// Styles one line of the Usage box (`5h ┃┃┃┃░░░░░░ 38% · 3h`, as written by
/// [`crate::usage::format_sidebar_usage_windows`]) the way the dashboard status
/// bar draws its usage bar: muted label, filled cells and percentage in the
/// utilization colour, empty cells in the scrollbar colour. `None` for a line
/// that is not in that shape, which then falls back to the plain styling.
fn usage_bar_line_spans<'a>(line: &str, theme: &Theme) -> Option<Vec<Span<'a>>> {
    use crate::usage::{USAGE_BAR_EMPTY, USAGE_BAR_FILLED};

    let bar = parse_usage_bar_line(line)?;
    let color = super::status::utilization_color(bar.percent, theme);

    Some(vec![
        Span::styled(
            format!("{} ", bar.label),
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled(
            USAGE_BAR_FILLED.to_string().repeat(bar.filled),
            Style::default().fg(color),
        ),
        Span::styled(
            USAGE_BAR_EMPTY.to_string().repeat(bar.empty),
            Style::default().fg(theme.scrollbar.to_color()),
        ),
        Span::styled(
            format!(" {}%", bar.percent_text),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            bar.reset.to_string(),
            Style::default().fg(theme.text_muted.to_color()),
        ),
    ])
}

fn sidebar_value_style(title: &str, label: &str, value: &str, theme: &Theme) -> Style {
    let (tone, emphasised) = sidebar_value_tone(title, label, value);
    let color = match tone {
        SidebarTone::Plain => theme.text.to_color(),
        SidebarTone::Muted => theme.text_muted.to_color(),
        SidebarTone::StateActive => theme.status_active.to_color(),
        SidebarTone::StateIdle => theme.status_idle.to_color(),
        SidebarTone::StateStopped => theme.status_stopped.to_color(),
        SidebarTone::Waiting => theme.status_waiting.to_color(),
        SidebarTone::Busy | SidebarTone::Generating | SidebarTone::Hint => theme.info.to_color(),
        SidebarTone::PrWorking => theme.warning.to_color(),
        SidebarTone::Ready | SidebarTone::Todo => theme.success.to_color(),
        SidebarTone::Detail => theme.status_detail.to_color(),
    };
    let mut style = Style::default().fg(color);
    if emphasised {
        style = style.add_modifier(Modifier::BOLD);
    }
    style
}

/// Assemble the leader menu rows: grouped, with the dynamic entries
/// (`e` compose toggle, configured next/prev feature keys) slotted in beside
/// the key they belong to.
fn leader_menu_rows(
    compose_intercept: Option<bool>,
    next_prev_feature: (Option<char>, Option<char>),
) -> Vec<MenuRow> {
    let mut entries: Vec<(&str, String, String)> = LEADER_COMMANDS
        .iter()
        .map(|(group, key, desc)| (*group, (*key).to_string(), (*desc).to_string()))
        .collect();
    let insert_after =
        |entries: &mut Vec<(&str, String, String)>, after: &str, key: String, desc: String| {
            let pos = entries.iter().position(|(_, k, _)| k == after);
            let group = pos.map(|p| entries[p].0).unwrap_or("Sessions");
            let at = pos.map(|p| p + 1).unwrap_or(entries.len());
            entries.insert(at, (group, key, desc));
        };
    if let Some(active) = compose_intercept {
        let desc = if active {
            "Direct input (compose off)"
        } else {
            "Enable compose input"
        };
        insert_after(
            &mut entries,
            "s",
            COMPOSE_TOGGLE_KEY.to_string(),
            desc.to_string(),
        );
    }

    // Next/prev feature has no default binding; only advertise it when the
    // user has configured a key for it.
    let (next_key, prev_key) = next_prev_feature;
    let feature_entry = match (next_key, prev_key) {
        (Some(n), Some(p)) => Some((format!("{n} / {p}"), "Next / prev feature")),
        (Some(n), None) => Some((n.to_string(), "Next feature")),
        (None, Some(p)) => Some((p.to_string(), "Prev feature")),
        (None, None) => None,
    };
    if let Some((key, desc)) = feature_entry {
        insert_after(&mut entries, "w", key, desc.to_string());
    }

    let mut rows = Vec::with_capacity(entries.len() + 6);
    let mut current: Option<&str> = None;
    for (group, key, desc) in entries {
        if current != Some(group) {
            rows.push(MenuRow::Heading(group.to_string()));
            current = Some(group);
        }
        rows.push(MenuRow::Entry(key, desc));
    }
    rows
}

/// Draw the session-view leader menu. Returns the largest useful scroll
/// offset so the key handler can clamp against what was actually drawn.
fn draw_leader_menu(
    frame: &mut Frame,
    content_area: Rect,
    theme: &Theme,
    compose_intercept: Option<bool>,
    next_prev_feature: (Option<char>, Option<char>),
    scroll: usize,
) -> usize {
    let rows = leader_menu_rows(compose_intercept, next_prev_feature);
    draw_menu_rows(
        frame,
        content_area,
        " Ctrl+Space commands ",
        &rows,
        theme,
        scroll,
    )
}

/// Flat (ungrouped) command menu. Returns the max scroll offset.
pub(crate) fn draw_command_menu(
    frame: &mut Frame,
    content_area: Rect,
    title: &str,
    commands: &[(&str, &str)],
    theme: &Theme,
    scroll: usize,
) -> usize {
    let rows: Vec<MenuRow> = commands
        .iter()
        .map(|(k, d)| MenuRow::Entry((*k).to_string(), (*d).to_string()))
        .collect();
    draw_menu_rows(frame, content_area, title, &rows, theme, scroll)
}

const MENU_KEY_COL: usize = 6;
const MENU_GAP: usize = 2;

/// Greedy word wrap. A word longer than `width` is split by characters.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        while word.chars().count() > width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            let head: String = word.chars().take(width).collect();
            word = word.chars().skip(width).collect();
            lines.push(head);
        }
        let cur_len = current.chars().count();
        if current.is_empty() {
            current = word;
        } else if cur_len + 1 + word.chars().count() <= width {
            current.push(' ');
            current.push_str(&word);
        } else {
            lines.push(std::mem::take(&mut current));
            current = word;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// Draw a command menu sized to its content and bounded by `content_area`.
/// Descriptions wrap at word boundaries; when the rows still do not fit the
/// menu scrolls (`scroll` is a line offset) and the bottom border says so.
/// Returns the largest valid scroll offset (0 when everything fits or the area
/// is too small to draw anything).
fn draw_menu_rows(
    frame: &mut Frame,
    content_area: Rect,
    title: &str,
    rows: &[MenuRow],
    theme: &Theme,
    scroll: usize,
) -> usize {
    if content_area.width < 30 || content_area.height < 8 {
        return 0;
    }

    // Natural inner width: key column + gap + longest description/heading.
    let natural = rows
        .iter()
        .map(|row| match row {
            MenuRow::Heading(text) => text.chars().count() + 1,
            MenuRow::Entry(key, desc) => {
                key.chars().count().max(MENU_KEY_COL) + MENU_GAP + desc.chars().count()
            }
        })
        .max()
        .unwrap_or(24)
        .max(title.chars().count());
    let max_width = content_area.width.saturating_sub(2).max(1);
    // +2 borders, +1 right padding.
    let width = ((natural + 3) as u16).clamp(30.min(max_width), max_width);
    let inner_width = width.saturating_sub(3) as usize;
    let desc_width = inner_width.saturating_sub(MENU_KEY_COL + MENU_GAP).max(8);

    let key_style = Style::default()
        .fg(theme.info.to_color())
        .add_modifier(Modifier::BOLD);
    let text_style = Style::default().fg(theme.text.to_color());
    let heading_style = Style::default()
        .fg(theme.text.to_color())
        .add_modifier(Modifier::DIM | Modifier::BOLD);

    let mut lines: Vec<Line<'static>> = Vec::new();
    for row in rows {
        match row {
            MenuRow::Heading(text) => {
                lines.push(Line::from(Span::styled(text.clone(), heading_style)));
            }
            MenuRow::Entry(key, desc) => {
                for (i, part) in wrap_words(desc, desc_width).into_iter().enumerate() {
                    let lead = if i == 0 {
                        Span::styled(format!("{:<width$}", key, width = MENU_KEY_COL), key_style)
                    } else {
                        Span::raw(" ".repeat(MENU_KEY_COL))
                    };
                    lines.push(Line::from(vec![
                        lead,
                        Span::raw(" ".repeat(MENU_GAP)),
                        Span::styled(part, text_style),
                    ]));
                }
            }
        }
    }

    let avail = content_area.height.saturating_sub(1);
    let height = (lines.len() as u16 + 2).min(avail);
    let inner_height = height.saturating_sub(2) as usize;
    let max_scroll = lines.len().saturating_sub(inner_height);
    let scroll = scroll.min(max_scroll);

    let x = content_area.x + content_area.width.saturating_sub(width + 1);
    let y = content_area.y + content_area.height.saturating_sub(height + 1);
    let area = Rect::new(x, y, width, height);

    let mut block = Block::default()
        .title(title.to_string())
        .borders(Borders::ALL)
        .style(Style::default().bg(theme.effective_bg()))
        .border_style(Style::default().fg(theme.info.to_color()));
    if max_scroll > 0 {
        let up = if scroll > 0 { "\u{25B2} more " } else { "" };
        let down = if scroll < max_scroll {
            "\u{25BC} more "
        } else {
            ""
        };
        block = block.title_bottom(format!(" {up}{down}\u{b7} j/k scroll \u{b7} Esc "));
    }

    let visible: Vec<Line<'static>> = lines.into_iter().skip(scroll).take(inner_height).collect();
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(visible).block(block), area);
    max_scroll
}

fn scroll_content_to_lines_with_selection(
    content: &str,
    offset: usize,
    rows: u16,
    cols: u16,
    selection: &TextSelection,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let all_lines: Vec<&str> = content.lines().collect();
    let total_lines = all_lines.len();
    let start = offset.min(total_lines);
    let end = (start + rows as usize).min(total_lines);
    let (sel_start_row, sel_start_col, sel_end_row, sel_end_col) = selection.normalized();
    let sel_start_row = sel_start_row as usize;
    let sel_start_col = sel_start_col as usize;
    let sel_end_row = sel_end_row as usize;
    let sel_end_col = sel_end_col as usize;
    let has_selection = selection.has_selection;

    let mut lines = Vec::with_capacity(rows as usize);
    for (visible_row, i) in (start..end).enumerate() {
        let content_row = start + visible_row;
        let line_text = all_lines.get(i).unwrap_or(&"");
        let is_selected_row = has_selection && (sel_start_row..=sel_end_row).contains(&content_row);

        lines.push(render_ansi_line_with_selection(
            line_text,
            cols,
            content_row,
            is_selected_row,
            sel_start_col,
            sel_end_col,
            sel_start_row,
            sel_end_row,
            theme,
        ));
    }
    while lines.len() < rows as usize {
        lines.push(Line::raw(""));
    }
    lines
}

// Selection geometry travels as scalars from the mouse handler; see
// TextSelection::normalized().
#[allow(clippy::too_many_arguments)]
fn render_ansi_line_with_selection(
    line_text: &str,
    cols: u16,
    content_row: usize,
    is_selected_row: bool,
    sel_start_col: usize,
    sel_end_col: usize,
    sel_start_row: usize,
    sel_end_row: usize,
    theme: &Theme,
) -> Line<'static> {
    let measured_width = unicode_width::UnicodeWidthStr::width(line_text);
    let parser_cols = cols
        .max(2)
        .max(measured_width.saturating_add(2).min(u16::MAX as usize) as u16);
    let mut parser = vt100::Parser::new(1, parser_cols, 0);
    let normalized = line_text.replace('\n', "\r\n");
    parser.process(normalized.as_bytes());
    let screen = parser.screen();

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut current_text = String::new();
    let mut current_style = Style::default();

    let line_len = cols as usize;
    let start_col = if is_selected_row && content_row == sel_start_row {
        sel_start_col.min(line_len)
    } else {
        0
    };
    let end_col = if is_selected_row && content_row == sel_end_row {
        sel_end_col.min(line_len)
    } else {
        line_len
    };

    for col in 0..cols {
        let Some(cell) = screen.cell(0, col) else {
            continue;
        };

        let mut style = vt100_cell_to_style(cell);
        let col = col as usize;
        if is_selected_row && col >= start_col && col < end_col {
            style = style
                .bg(theme.effective_selection_bg())
                .fg(theme.text.to_color());
        }

        if style != current_style && !current_text.is_empty() {
            spans.push(Span::styled(
                std::mem::take(&mut current_text),
                current_style,
            ));
        }
        current_style = style;
        current_text.push_str(&cell.contents());
    }

    if !current_text.is_empty() {
        spans.push(Span::styled(current_text, current_style));
    }

    if spans.is_empty() {
        Line::raw("")
    } else {
        Line::from(spans)
    }
}

pub(crate) fn render_vt100_screen(
    screen: &vt100::Screen,
    cols: u16,
    rows: u16,
) -> Vec<Line<'static>> {
    let mut lines = Vec::with_capacity(rows as usize);
    for row in 0..rows {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut current_text = String::new();
        let mut current_style = Style::default();

        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };

            let style = vt100_cell_to_style(cell);
            if style != current_style && !current_text.is_empty() {
                spans.push(Span::styled(
                    std::mem::take(&mut current_text),
                    current_style,
                ));
            }
            current_style = style;
            current_text.push_str(&cell.contents());
        }

        if !current_text.is_empty() {
            spans.push(Span::styled(current_text, current_style));
        }

        lines.push(Line::from(spans));
    }

    lines
}

/// Normalize captured tmux pane text for vt100 parsing. capture-pane
/// output terminates the last line with a newline; processing that
/// final newline in a parser whose height equals the pane scrolls the
/// whole screen up one row, so strip it before converting line
/// endings.
pub(crate) fn normalize_captured_pane(raw: &str) -> String {
    let raw = raw.strip_suffix('\n').unwrap_or(raw);
    raw.replace('\n', "\r\n")
}

pub(crate) fn render_ansi_lines(raw: &str, cols: u16, rows: u16) -> Vec<Line<'static>> {
    let mut parser = vt100::Parser::new(rows, cols, 0);
    let normalized = normalize_captured_pane(raw);
    parser.process(normalized.as_bytes());
    render_vt100_screen(parser.screen(), cols, rows)
}

fn ansi_to_ratatui_text_with_selection<'a>(
    raw: &str,
    cols: u16,
    rows: u16,
    selection: &TextSelection,
    theme: &Theme,
) -> Vec<Line<'a>> {
    let mut parser = vt100::Parser::new(rows, cols, 0);
    let normalized = normalize_captured_pane(raw);
    parser.process(normalized.as_bytes());
    let screen = parser.screen();

    let (sel_start_row, sel_start_col, sel_end_row, sel_end_col) = selection.normalized();
    let has_selection = selection.has_selection;

    let mut lines = Vec::with_capacity(rows as usize);

    for row in 0..rows {
        let mut spans: Vec<Span<'a>> = Vec::new();
        let mut current_text = String::new();
        let mut current_style = Style::default();
        let mut in_selection = false;

        for col in 0..cols {
            let is_selected = has_selection
                && ((row > sel_start_row && row < sel_end_row)
                    || (row == sel_start_row
                        && row == sel_end_row
                        && col >= sel_start_col
                        && col < sel_end_col)
                    || (row == sel_start_row && row < sel_end_row && col >= sel_start_col)
                    || (row > sel_start_row && row == sel_end_row && col < sel_end_col));

            if is_selected != in_selection && !current_text.is_empty() {
                spans.push(Span::styled(
                    std::mem::take(&mut current_text),
                    current_style,
                ));
            }
            in_selection = is_selected;

            let cell = screen.cell(row, col);
            let cell = match cell {
                Some(c) => c,
                None => continue,
            };

            let mut style = vt100_cell_to_style(cell);
            if is_selected {
                style = style
                    .bg(theme.effective_selection_bg())
                    .fg(theme.text.to_color());
            }

            if style != current_style && !current_text.is_empty() {
                spans.push(Span::styled(
                    std::mem::take(&mut current_text),
                    current_style,
                ));
            }
            current_style = style;
            current_text.push_str(&cell.contents());
        }

        if !current_text.is_empty() {
            spans.push(Span::styled(current_text, current_style));
        }

        lines.push(Line::from(spans));
    }

    lines
}

fn vt100_cell_to_style(cell: &vt100::Cell) -> Style {
    let mut style = Style::default();

    if let Some(color) = vt100_color_to_ratatui(cell.fgcolor()) {
        style = style.fg(color);
    }
    if let Some(color) = vt100_color_to_ratatui(cell.bgcolor()) {
        style = style.bg(color);
    }

    if cell.bold() {
        style = style.add_modifier(Modifier::BOLD);
    }
    if cell.italic() {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if cell.underline() {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if cell.inverse() {
        style = style.add_modifier(Modifier::REVERSED);
    }

    style
}

fn vt100_color_to_ratatui(color: vt100::Color) -> Option<ratatui::style::Color> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(i) => Some(ratatui::style::Color::Indexed(i)),
        vt100::Color::Rgb(r, g, b) => Some(ratatui::style::Color::Rgb(r, g, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_tracking::SessionContextSnapshot;
    use ratatui::{Terminal, backend::TestBackend};

    fn sample_view(session_kind: crate::project::SessionKind) -> ViewState {
        let (window, label) = match session_kind {
            crate::project::SessionKind::Claude => ("claude", "Claude"),
            crate::project::SessionKind::Codex => ("codex", "Codex"),
            crate::project::SessionKind::Opencode => ("opencode", "Opencode"),
            crate::project::SessionKind::Terminal => ("terminal", "Terminal"),
            crate::project::SessionKind::Nvim => ("nvim", "Nvim"),
            crate::project::SessionKind::Vscode => ("vscode", "VSCode"),
            crate::project::SessionKind::Pi => ("pi", "Pi"),
            crate::project::SessionKind::Antigravity => ("antigravity", "Antigravity"),
            crate::project::SessionKind::Custom => ("custom", "Custom"),
            crate::project::SessionKind::Todos => ("todos", "TODOs"),
        };
        ViewState::new(
            "proj".into(),
            "feat".into(),
            "amf-feat".into(),
            window.into(),
            label.into(),
            session_kind,
            VibeMode::Vibeless,
            false,
        )
    }

    fn context_snapshot(
        percentage: u8,
        band: crate::context_tracking::ContextBand,
        provenance: crate::context_tracking::ContextProvenance,
        freshness: crate::context_tracking::ContextFreshness,
    ) -> SessionContextSnapshot {
        SessionContextSnapshot {
            used_tokens: u64::from(percentage) * 1_000,
            context_limit: std::num::NonZeroU64::new(100_000).unwrap(),
            percentage: crate::context_tracking::ContextPercentage::clamped(i64::from(percentage)),
            band,
            provenance,
            freshness,
            sampled_at: chrono::Utc::now(),
            checked_at: chrono::Utc::now(),
            reset: crate::context_tracking::ContextResetMetadata::default(),
        }
    }

    #[test]
    fn claude_sidebar_width_is_reserved_when_view_is_wide_enough() {
        let width = viewing_main_width(&sample_view(crate::project::SessionKind::Claude), 120);
        assert_eq!(width, 88);
    }

    #[test]
    fn codex_sidebar_width_is_reserved_when_view_is_wide_enough() {
        let width = viewing_main_width(&sample_view(crate::project::SessionKind::Codex), 120);
        assert_eq!(width, 88);
    }

    #[test]
    fn non_sidebar_sessions_keep_full_width() {
        let width = viewing_main_width(&sample_view(crate::project::SessionKind::Terminal), 120);
        assert_eq!(width, 120);
    }

    #[test]
    fn active_todo_section_is_hidden_when_empty_and_keeps_completed_entries() {
        let mut data = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: String::new(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };
        assert!(
            sidebar_sections(&data, 30)
                .iter()
                .all(|section| section.title != "Active TODO")
        );

        data.issue_source_text =
            Some("Repository: github.com/acme/widget\nIssue: #42\nComment: Posted".to_string());
        let issue = sidebar_sections(&data, 10)
            .into_iter()
            .find(|section| section.title == "Issue")
            .expect("linked issues render even in a narrow sidebar");
        assert!(issue.body.contains("github.com/acme/widget"));
        assert!(issue.body.contains("Issue: #42"));

        data.active_todos_text = Some("Ship it\nState: completed".to_string());
        let active = sidebar_sections(&data, 30)
            .into_iter()
            .find(|section| section.title == "Active TODO")
            .expect("referenced TODOs should render a dedicated section");
        assert!(active.body.ends_with("State: completed"));
    }

    #[test]
    fn active_todo_section_clamps_a_long_title_to_two_lines() {
        let mut data = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: String::new(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: Some(format!("{}\nState: open", "word ".repeat(60).trim())),
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };
        let active = sidebar_sections(&data, 30)
            .into_iter()
            .find(|section| section.title == "Active TODO")
            .expect("a referenced TODO renders a section");
        let title_lines: Vec<&str> = active
            .body
            .lines()
            .take_while(|line| !line.starts_with("State:"))
            .collect();
        assert_eq!(title_lines.len(), 2, "title clamps to two lines");
        assert!(
            title_lines.last().unwrap().ends_with('…'),
            "dropped content is marked"
        );
        assert!(
            active.body.ends_with("State: open"),
            "the State row is kept verbatim"
        );

        // A short title is left untouched.
        data.active_todos_text = Some("Ship it\nState: open".to_string());
        let active = sidebar_sections(&data, 30)
            .into_iter()
            .find(|section| section.title == "Active TODO")
            .unwrap();
        assert_eq!(active.body, "Ship it\nState: open");
    }

    #[test]
    fn active_todo_hint_matches_other_sidebar_keybind_affordances() {
        assert!(active_todo_hint_visible("Active TODO", true));
        // Only the Active TODO section, and only when the affordance is live.
        assert!(!active_todo_hint_visible("Active TODO", false));
        assert!(!active_todo_hint_visible("Prompt", true));
    }

    #[test]
    fn status_section_height_is_compact_for_short_status_text() {
        assert_eq!(status_section_height("Activity: Ready", 30), 3);
        assert_eq!(
            status_section_height("Activity: Ready\nInput: 1.2K tokens", 30),
            4
        );
    }

    #[test]
    fn status_section_height_grows_for_model_line() {
        assert_eq!(
            status_section_height(
                "Activity: Ready\nInput: 1.2K tokens\nOutput: 2.4K tokens\nModel: gpt-5.5",
                30,
            ),
            6
        );
    }

    #[test]
    fn work_section_height_is_compact_for_short_work_text() {
        assert_eq!(
            sidebar_section_height("State: running tool\nTool: Bash", 30, 2, 6),
            4
        );
    }

    #[test]
    fn work_section_uses_measured_height_in_sidebar_layout() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Thinking\nUsage: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some("State: running tool\nTool: cargo test".into()),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        let sections = sidebar_sections(&sidebar, 30);
        let work = sections
            .iter()
            .find(|section| section.title == "Work")
            .unwrap();

        assert!(matches!(work.constraint, Constraint::Length(4)));
    }

    #[test]
    fn usage_lines_are_styled_like_the_dashboard_usage_bar() {
        let theme = Theme::default();
        let lines =
            styled_sidebar_lines("Usage", "5h ┃┃┃┃┃┃┃┃┃░ 85% · 3h\n7d ┃░░░░░░░░░ 10%", &theme);
        let high = crate::ui::status::utilization_color(85.0, &theme);
        let low = crate::ui::status::utilization_color(10.0, &theme);

        let spans = &lines[0].spans;
        let texts: Vec<&str> = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(texts, ["5h ", "┃┃┃┃┃┃┃┃┃", "░", " 85%", " · 3h"]);
        assert_eq!(spans[1].style.fg, Some(high));
        assert_eq!(spans[2].style.fg, Some(theme.scrollbar.to_color()));
        assert_eq!(spans[3].style.fg, Some(high));

        let spans = &lines[1].spans;
        let texts: Vec<&str> = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(texts, ["7d ", "┃", "░░░░░░░░░", " 10%", ""]);
        assert_eq!(spans[1].style.fg, Some(low));
    }

    #[test]
    fn usage_section_sits_directly_under_status_when_present() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Ready".into(),
            usage_text: Some("5h ┃┃┃┃░░░░░░ 38% · 3h\n7d ┃░░░░░░░░░ 10%".into()),
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: "Current: AMF_PLAN.md".into(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        let titles: Vec<&str> = sidebar_sections(&sidebar, 30)
            .iter()
            .map(|section| section.title)
            .collect();

        assert_eq!(titles.first(), Some(&"Status"));
        assert_eq!(titles.get(1), Some(&"Usage"));
    }

    #[test]
    fn usage_section_stays_under_status_with_every_other_section_populated() {
        // The insertion point is right after the Status push and before
        // every other block, so no populated section can wedge between
        // Status and Usage.
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Ready".into(),
            usage_text: Some("5h ┃┃┃┃░░░░░░ 38% · 3h\n7d ┃░░░░░░░░░ 10%".into()),
            model_text: Some("Model: claude".into()),
            prompt_text: "Preview: keep going".into(),
            work_text: Some("State: running tool\nTool: cargo test".into()),
            todos_text: Some("○ one\n○ two".into()),
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: Some("1 open PR".into()),
            plan_text: "Current: AMF_PLAN.md".into(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        let titles: Vec<&str> = sidebar_sections(&sidebar, 30)
            .iter()
            .map(|section| section.title)
            .collect();

        assert_eq!(titles.first(), Some(&"Status"));
        assert_eq!(titles.get(1), Some(&"Usage"));
        // Sanity: the other optional sections really are present, just later.
        assert!(titles.contains(&"Plan"));
        assert!(titles.contains(&"PR Triage"));
        assert!(titles.contains(&"Work"));
        assert!(titles.contains(&"Prompt"));
        assert!(titles.contains(&"Todos"));
    }

    #[test]
    fn usage_section_is_omitted_when_absent() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Ready".into(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        assert!(
            !sidebar_sections(&sidebar, 30)
                .iter()
                .any(|section| section.title == "Usage")
        );
    }

    #[test]
    fn plan_is_a_dedicated_sidebar_section() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Ready".into(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: "Current: docs/accepted.md".into(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        let sections = sidebar_sections(&sidebar, 30);
        let plan = sections
            .iter()
            .find(|section| section.title == "Plan")
            .expect("plan child row should be present");

        assert_eq!(plan.body, "Current: docs/accepted.md");
    }

    #[test]
    fn terminal_notes_section_appears_only_when_there_are_notes() {
        let mut sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Ready".into(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };
        let titles = |data: &AgentSidebarData| {
            sidebar_sections(data, 30)
                .into_iter()
                .map(|s| s.title)
                .collect::<Vec<_>>()
        };
        assert!(!titles(&sidebar).contains(&"Terminal Notes"));
        sidebar.notes_text = Some("   ".into());
        assert!(!titles(&sidebar).contains(&"Terminal Notes"));
        sidebar.notes_text = Some("dev server\ntests".into());
        let sections = sidebar_sections(&sidebar, 30);
        let notes = sections
            .iter()
            .find(|s| s.title == "Terminal Notes")
            .expect("notes section");
        assert_eq!(notes.body, "dev server\ntests");
    }

    #[test]
    fn fresh_context_section_shows_the_reading_with_the_action_only_in_the_title() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Ready".into(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: Some(context_snapshot(
                70,
                crate::context_tracking::ContextBand::Warning,
                crate::context_tracking::ContextProvenance::Direct,
                crate::context_tracking::ContextFreshness::Fresh,
            )),
            context_hint_visible: true,
        };

        let sections = sidebar_sections(&sidebar, 30);
        let context = sections
            .iter()
            .find(|section| section.title == "Context")
            .expect("eligible context should have a dedicated section");

        // The action lives only in the section's title-top hint (`<leader
        // F>`, drawn by `draw_agent_sidebar`); the body stays the bare
        // reading whether or not the hint is eligible.
        assert_eq!(context.body, "Ctx 70% WARNING · 70,000");
        assert_eq!(
            context.accent_band,
            Some(crate::context_tracking::ContextBand::Warning)
        );
    }

    #[test]
    fn context_section_shows_a_bare_reading_in_the_normal_band() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Ready".into(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: Some(context_snapshot(
                42,
                crate::context_tracking::ContextBand::Normal,
                crate::context_tracking::ContextProvenance::Direct,
                crate::context_tracking::ContextFreshness::Fresh,
            )),
            // No warning/critical pressure: the fresh-context call to action
            // is absent, but the reading itself is still shown.
            context_hint_visible: false,
        };

        let context = sidebar_sections(&sidebar, 30)
            .into_iter()
            .find(|section| section.title == "Context")
            .expect("a snapshot always renders a Context section");

        assert_eq!(context.body, "Ctx 42% · 42,000");
        assert!(!context.body.contains("<leader F>"));
        assert_eq!(
            context.accent_band,
            Some(crate::context_tracking::ContextBand::Normal)
        );
    }

    #[test]
    fn context_section_is_absent_without_a_snapshot() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Ready".into(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        assert!(
            sidebar_sections(&sidebar, 30)
                .iter()
                .all(|section| section.title != "Context")
        );
    }

    #[test]
    fn fresh_context_section_wraps_without_disappearing_in_a_narrow_sidebar() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: String::new(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: Some(context_snapshot(
                85,
                crate::context_tracking::ContextBand::Critical,
                crate::context_tracking::ContextProvenance::Estimated,
                crate::context_tracking::ContextFreshness::Stale,
            )),
            context_hint_visible: true,
        };

        let sections = sidebar_sections(&sidebar, 16);
        let context = sections
            .iter()
            .find(|section| section.title == "Context")
            .expect("eligible context should remain present when wrapped");

        assert!(context.body.contains("Ctx ~85% CRITICAL STALE · 85,000"));
    }

    #[test]
    fn work_section_height_grows_with_more_visible_lines() {
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Thinking\nUsage: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some(
                "State: waiting for input\nRequest: Codex finished and is waiting for review on parser wiring.\nQueue: 2 pending\nTool: cargo test codex_sidebar -- --nocapture\nFile: src/ui/pane.rs"
                    .into(),
            ),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        let sections = sidebar_sections(&sidebar, 30);
        let work = sections
            .iter()
            .find(|section| section.title == "Work")
            .unwrap();

        assert!(matches!(work.constraint, Constraint::Length(height) if height > 4));
    }

    #[test]
    fn prompt_section_height_is_compact() {
        assert_eq!(prompt_section_height("Preview: Continue", 30), 3);
    }

    #[test]
    fn prompt_section_height_stays_compact_without_work() {
        assert_eq!(prompt_section_height("Preview: Continue", 30), 3);
    }

    #[test]
    fn summary_section_height_is_compact() {
        assert_eq!(summary_section_height("Short summary", 30), 3);
    }

    #[test]
    fn summary_section_height_stays_compact_without_work() {
        assert_eq!(summary_section_height("Short summary", 30), 3);
    }

    #[test]
    fn claude_sidebar_shell_renders_in_view() {
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Claude);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Waiting for input\nUsage: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Resume the task.".into(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("Claude Sidebar"));
        assert!(rendered.contains("Sidebar ready."));
        assert!(rendered.contains("Waiting for input"));
        assert!(rendered.contains("Resume the task."));
        assert!(!rendered.contains("Session"));
    }

    #[test]
    fn pr_triage_section_renders_in_sidebar_when_present() {
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Claude);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Waiting for input".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Resume the task.".into(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: Some("PR: #321 · 4 open\nStatus: Working".into()),
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("PR Triage"));
        assert!(rendered.contains("PR: #321"));
        assert!(rendered.contains("4 open"));
        assert!(rendered.contains("Working"));
        assert!(rendered.contains("<leader G>"));
    }

    #[test]
    fn pr_triage_section_is_absent_from_sidebar_without_an_active_pr() {
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Claude);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Claude,
            status_text: "Waiting for input".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Resume the task.".into(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(!rendered.contains("PR Triage"));
    }

    #[test]
    fn codex_sidebar_shell_renders_in_view() {
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Thinking\nInput: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: None,
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("Codex Sidebar"));
        assert!(rendered.contains("Codex sidebar ready."));
        assert!(rendered.contains("Continue the"));
    }

    #[test]
    fn codex_sidebar_renders_work_section_when_present() {
        let backend = TestBackend::new(120, 34);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Thinking\nUsage: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some("State: running tool\nTool: cargo test".into()),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("Work"));
        assert!(rendered.contains("cargo test"));
    }

    #[test]
    fn session_header_says_where_typing_goes() {
        let header = |w: u16, kind, compose: Option<bool>| {
            let mut terminal = Terminal::new(TestBackend::new(w, 24)).unwrap();
            let view = sample_view(kind);
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &view,
                        "",
                        None,
                        false,
                        0,
                        None,
                        compose,
                        (None, None),
                        &Theme::default(),
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            (0..w)
                .map(|x| buffer[(x, 0)].symbol().to_string())
                .collect::<String>()
        };
        for w in [80u16, 120] {
            let line = header(w, crate::project::SessionKind::Claude, Some(true));
            assert!(line.contains("proj"), "{w}: {line}");
            assert!(line.contains("Ctrl+Space: commands"), "{w}: {line}");
            assert!(line.contains("type to compose"), "{w}: {line}");
        }
        // Realistic names at 80 columns: the project name gives way so the
        // hint still shows next to the feature and session.
        {
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            let mut view = sample_view(crate::project::SessionKind::Claude);
            view.project_name = "agent-mainframe".into();
            view.feature_name = "first-feature".into();
            view.session_label = "Claude 1".into();
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &view,
                        "",
                        None,
                        false,
                        0,
                        None,
                        Some(true),
                        (None, None),
                        &Theme::default(),
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let line: String = (0..80)
                .map(|x| buffer[(x, 0)].symbol().to_string())
                .collect();
            assert!(line.contains("first-feature /Claude 1"), "{line}");
            assert!(!line.contains("agent-mainframe"), "{line}");
            assert!(line.contains("type to compose"), "{line}");
        }
        let direct = header(120, crate::project::SessionKind::Claude, Some(false));
        assert!(direct.contains("keys go to the agent"), "{direct}");
        // A shell has no compose box, so no typing hint.
        let shell = header(80, crate::project::SessionKind::Terminal, None);
        assert!(shell.contains("Ctrl+Space: commands"));
        assert!(!shell.contains("compose"));
    }

    #[test]
    fn leader_menu_lists_sidebar_toggle_command() {
        let backend = TestBackend::new(120, 60);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Claude);
        let theme = Theme::default();

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    None,
                    true,
                    0,
                    None,
                    Some(false),
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("Ctrl+Space commands"));
        assert!(rendered.contains("Show / hide sidebar"));
        assert!(rendered.contains("Bookmark picker"));
        assert!(rendered.contains("Open current plan"));
        assert!(rendered.contains("Fresh context"));
        assert!(rendered.contains("Jump to bookmark slot"));
        assert!(rendered.contains("Check pending diff review"));
        // compose_intercept is Some(false): the menu offers the way
        // back out of direct mode.
        assert!(rendered.contains("Enable compose input"));
        // Next/prev feature is unbound by default, so it is hidden.
        assert!(!rendered.contains("Next / prev feature"));
        assert!(!rendered.contains("Next feature"));
    }

    /// Draw the leader menu in a `w`x`h` terminal at `scroll`; returns the
    /// rendered rows and the max scroll the draw reported.
    fn render_leader_menu(w: u16, h: u16, scroll: usize) -> (Vec<String>, usize) {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let view = sample_view(crate::project::SessionKind::Claude);
        let theme = Theme::default();
        let throbber = throbber_widgets_tui::ThrobberState::default();
        let mut max = 0;
        terminal
            .draw(|frame| {
                max = draw_with_lines(
                    frame,
                    &view,
                    "hello",
                    &[],
                    None,
                    true,
                    0,
                    None,
                    Some(false),
                    (Some('n'), Some('p')),
                    &throbber,
                    &theme,
                    scroll,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows = buffer
            .content()
            .chunks(w as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect();
        (rows, max)
    }

    #[test]
    fn leader_menu_reaches_every_entry_untruncated_at_common_sizes() {
        for (w, h) in [(80u16, 24u16), (120, 40), (120, 50)] {
            let (_, max) = render_leader_menu(w, h, 0);
            let mut seen = String::new();
            let mut last_frame = Vec::new();
            for scroll in 0..=max {
                let (rows, _) = render_leader_menu(w, h, scroll);
                seen.push_str(&rows.join("\n"));
                seen.push('\n');
                last_frame = rows;
            }
            for (_, key, desc) in LEADER_COMMANDS {
                for word in desc.split_whitespace() {
                    assert!(
                        seen.contains(word),
                        "{w}x{h}: `{word}` of `{desc}` never shown"
                    );
                }
                assert!(seen.contains(key), "{w}x{h}: key `{key}` never shown");
            }
            // The menu is closed by a bottom border on the last scroll
            // position, and the final entry is visible there.
            let text = last_frame.join("\n");
            assert!(text.contains('\u{2514}'), "{w}x{h}: no bottom border");
            assert!(text.contains("Help"), "{w}x{h}: last entry not reachable");
            if max > 0 {
                let (first, _) = render_leader_menu(w, h, 0);
                assert!(
                    first.join("\n").contains("more"),
                    "{w}x{h}: scrollable menu must say there is more"
                );
            }
        }
    }

    #[test]
    fn leader_menu_fits_without_scrolling_when_terminal_is_tall() {
        let (rows, max) = render_leader_menu(120, 52, 0);
        assert_eq!(max, 0);
        let text = rows.join("\n");
        assert!(text.contains("Stop session"));
        assert!(text.contains("Copy Claude /rc URL"));
        assert!(text.contains("Sessions") && text.contains("Review & plan"));
        // And it must scroll at 24 rows.
        assert!(render_leader_menu(80, 24, 0).1 > 0);
    }

    #[test]
    fn leader_menu_wraps_long_descriptions_at_word_boundaries() {
        // 80 wide leaves less room than the longest description needs.
        let (rows, _) = render_leader_menu(80, 50, 0);
        let text = rows.join("\n");
        assert!(text.contains("Diff viewer"));
        assert!(!text.contains("(all changes / commit\n"));
        assert_eq!(wrap_words("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap_words("abcdefgh", 3), vec!["abc", "def", "gh"]);
    }

    #[test]
    fn leader_menu_shows_next_prev_feature_only_when_bound() {
        let theme = Theme::default();
        let view = sample_view(crate::project::SessionKind::Claude);

        let render = |next_prev: (Option<char>, Option<char>)| {
            let backend = TestBackend::new(120, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    draw(
                        frame, &view, "hello", None, true, 0, None, None, next_prev, &theme,
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            buffer
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };

        // Both bound: a combined row using the configured keys.
        let both = render((Some('n'), Some('p')));
        assert!(both.contains("Next / prev feature"));
        assert!(both.contains("n / p"));

        // Only next bound: single row.
        let next_only = render((Some('j'), None));
        assert!(next_only.contains("Next feature"));
        assert!(!next_only.contains("Next / prev feature"));

        // Neither bound: hidden entirely.
        let none = render((None, None));
        assert!(!none.contains("Next feature"));
        assert!(!none.contains("Next / prev feature"));
    }

    #[test]
    fn codex_sidebar_places_work_above_prompt_when_present() {
        let backend = TestBackend::new(120, 34);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Thinking\nUsage: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some("State: running tool\nTool: cargo test".into()),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered = buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        let work_index = rendered.find("Work").unwrap();
        let prompt_index = rendered.find("Prompt").unwrap();

        assert!(work_index < prompt_index);
    }
    #[test]
    fn codex_sidebar_places_summary_above_prompt_when_present() {
        let backend = TestBackend::new(120, 34);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Thinking\nUsage: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some("State: running tool\nTool: cargo test".into()),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered = buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        let summary_index = rendered.find("Summary").unwrap();
        let prompt_index = rendered.find("Prompt").unwrap();

        assert!(summary_index < prompt_index);
    }

    #[test]
    fn codex_sidebar_lets_work_expand_and_keeps_summary_compact() {
        let backend = TestBackend::new(120, 38);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Thinking\nUsage: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some(
                "State: waiting for input\nRequest: Codex finished and is waiting for review on parser wiring.\nQueue: 2 pending\nTool: cargo test codex_sidebar -- --nocapture\nFile: src/ui/pane.rs"
                    .into(),
            ),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Small summary.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("Queue"));
        assert!(rendered.contains("cargo test"));
        assert!(rendered.contains("Small summary."));
    }

    #[test]
    fn codex_sidebar_skips_empty_status_section() {
        let backend = TestBackend::new(120, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: String::new(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some("State: waiting for input\nRequest: Need approval.".into()),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(!rendered.contains("Status"));
        assert!(rendered.contains("Prompt"));
        assert!(rendered.contains("Work"));
    }

    #[test]
    fn codex_sidebar_skips_empty_summary_section() {
        let backend = TestBackend::new(120, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Input: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: "Preview: Continue the refactor.".into(),
            work_text: Some("State: waiting for input\nRequest: Need approval.".into()),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: String::new(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(!rendered.contains("Summary"));
        assert!(rendered.contains("Prompt"));
        assert!(rendered.contains("Work"));
    }

    #[test]
    fn codex_sidebar_skips_empty_prompt_section() {
        let backend = TestBackend::new(120, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();
        let sidebar = AgentSidebarData {
            agent_kind: crate::project::SessionKind::Codex,
            status_text: "Input: 1.2K tokens".into(),
            usage_text: None,
            model_text: None,
            prompt_text: String::new(),
            work_text: Some("State: waiting for input\nRequest: Need approval.".into()),
            todos_text: None,
            active_todos_text: None,
            active_todo_affordance: false,
            summary_text: "Codex sidebar ready.".into(),
            issue_source_text: None,
            pr_triage_text: None,
            plan_text: String::new(),
            notes_text: None,
            context_snapshot: None,
            context_hint_visible: false,
        };

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    Some(&sidebar),
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(!rendered.contains("Prompt"));
        assert!(rendered.contains("Status"));
        assert!(rendered.contains("Work"));
    }

    #[test]
    fn codex_sidebar_without_data_keeps_codex_title_and_skips_placeholder_sections() {
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let view = sample_view(crate::project::SessionKind::Codex);
        let theme = Theme::default();

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "hello",
                    None,
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(rendered.contains("Codex Sidebar"));
        assert!(!rendered.contains("Claude Sidebar"));
        assert!(!rendered.contains("Status"));
        assert!(!rendered.contains("Prompt"));
        assert!(!rendered.contains("Summary"));
    }

    #[test]
    fn scroll_selection_highlights_visible_slice() {
        let theme = Theme::default();
        let selection = TextSelection {
            start_row: 2,
            start_col: 1,
            end_row: 2,
            end_col: 3,
            has_selection: true,
            ..TextSelection::default()
        };

        let lines = scroll_content_to_lines_with_selection(
            "zero\none\ntwo\nthree",
            1,
            3,
            8,
            &selection,
            &theme,
        );

        assert_eq!(lines.len(), 3);
        let line = &lines[1];
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(text, "two");
        assert!(
            line.spans
                .iter()
                .any(|span| span.style.bg == Some(theme.effective_selection_bg()))
        );
    }

    #[test]
    fn scroll_mode_renders_scrollbar_arrows() {
        let backend = TestBackend::new(20, 6);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut view = sample_view(crate::project::SessionKind::Terminal);
        view.scroll_mode = true;
        view.scroll_content = "one\ntwo\nthree\nfour\nfive".into();
        view.scroll_total_lines = 5;
        view.scroll_offset = 1;
        let theme = Theme::default();

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &view,
                    "",
                    None,
                    false,
                    0,
                    None,
                    None,
                    (None, None),
                    &theme,
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
        assert!(rendered.contains("↑"));
        assert!(rendered.contains("↓"));
    }

    #[test]
    fn scroll_renderer_handles_narrow_content_without_panicking() {
        let theme = Theme::default();
        let selection = TextSelection::default();
        let lines = scroll_content_to_lines_with_selection("😊", 0, 1, 1, &selection, &theme);

        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn full_pane_capture_with_trailing_newline_does_not_scroll() {
        // capture-pane terminates the last line with '\n'; when the
        // capture fills the parser exactly, that newline must not
        // scroll the screen (it would shift content one row above the
        // separately-reported cursor position).
        let lines = render_ansi_lines("top\nmid\nbottom\n", 10, 3);

        assert_eq!(lines.len(), 3);
        let row_text =
            |line: &Line<'_>| -> String { line.spans.iter().map(|s| s.content.clone()).collect() };
        assert_eq!(row_text(&lines[0]), "top");
        assert_eq!(row_text(&lines[1]), "mid");
        assert_eq!(row_text(&lines[2]), "bottom");
    }

    #[test]
    fn scroll_renderer_handles_long_colored_lines_without_panicking() {
        let theme = Theme::default();
        let selection = TextSelection::default();
        let lines = scroll_content_to_lines_with_selection(
            "\u{1b}[31mthis is a very long colored line that should not wrap or panic when rendered in scroll mode\u{1b}[0m",
            0,
            1,
            8,
            &selection,
            &theme,
        );

        assert_eq!(lines.len(), 1);
    }
}
