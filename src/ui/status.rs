use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use crate::app::{
    App, AppMode, ConfigWizardStep, CreateFeatureState, CreateFeatureStep,
    DASHBOARD_SESSION_FILTER_ENABLED, Selection, SessionFilter,
};
use crate::editor::VimMode;
use crate::project::SessionKind;
use crate::theme::Theme;
use crate::usage::Model;

/// Accent for a usage percentage (used, not remaining). Shared with the
/// session sidebar's Usage bars so both surfaces change colour together.
pub(crate) fn utilization_color(pct: f64, theme: &Theme) -> Color {
    if pct >= 80.0 {
        theme.usage_high.to_color()
    } else if pct >= 50.0 {
        theme.usage_medium.to_color()
    } else {
        theme.usage_low.to_color()
    }
}

fn usage_bar_spans<'a>(label: &'a str, pct: f64, bar_width: usize, theme: &Theme) -> Vec<Span<'a>> {
    let color = utilization_color(pct, theme);
    let filled = ((pct / 100.0) * bar_width as f64).round() as usize;
    let empty = bar_width.saturating_sub(filled);

    vec![
        Span::styled(
            format!("{} ", label),
            Style::default().fg(theme.text_muted.to_color()),
        ),
        Span::styled("┃".repeat(filled), Style::default().fg(color)),
        Span::styled(
            "░".repeat(empty),
            Style::default().fg(theme.scrollbar.to_color()),
        ),
        Span::styled(
            format!(" {:.0}%", pct),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ]
}

fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn shorten_path(path: &std::path::Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// The dashboard's one-line key strip for the selected row: a few keys that
/// matter on that row, an optional lead sentence for an empty project or
/// feature, and `? help` last so it is always there. Every key here has a row
/// in `help::DASHBOARD_KEYS` (a test holds the two together).
pub(crate) struct KeyStrip {
    /// Alternating text / key fragments, e.g. `["Press ", "n", " to add a feature"]`.
    pub lead: Option<&'static [&'static str]>,
    pub keys: Vec<(&'static str, &'static str)>,
    pub note: Option<&'static str>,
}

pub(crate) fn dashboard_key_strip(app: &App) -> KeyStrip {
    const HELP: (&str, &str) = ("?", "help");
    let mut lead = None;
    let mut note = None;
    let keys = match app.selection {
        _ if app.store.projects.is_empty() => {
            lead = Some(&["Press ", "N", " to add a project"][..]);
            vec![("q", "quit"), HELP]
        }
        Selection::Session(pi, fi, si) => {
            let mut keys = vec![("Enter", "open")];
            // Offer whichever of start/stop applies; neither for a session
            // with no tmux window (TODOs), which `c` and `x` do nothing to.
            match app.session_window_running(pi, fi, si) {
                Some(true) => keys.push(("x", "stop")),
                Some(false) => keys.push(("c", "start")),
                None => {}
            }
            keys.extend([("r", "rename"), ("d", "remove"), ("s", "add session"), HELP]);
            keys
        }
        Selection::Feature(pi, fi) if app.feature_is_pending_worktree_script(pi, fi) => {
            note = Some("worktree script still running");
            vec![("Enter", "expand"), ("d", "delete"), HELP]
        }
        Selection::Feature(pi, fi) => {
            let no_sessions = app
                .store
                .projects
                .get(pi)
                .and_then(|p| p.features.get(fi))
                .is_some_and(|f| f.sessions.is_empty());
            if no_sessions {
                lead = Some(&["Press ", "s", " to add a session"][..]);
                vec![("c", "start"), ("d", "delete"), HELP]
            } else {
                vec![
                    ("Enter", "expand"),
                    ("s", "add session"),
                    ("c", "start"),
                    ("x", "stop"),
                    ("r", "rename"),
                    ("d", "delete"),
                    HELP,
                ]
            }
        }
        Selection::Project(pi) => {
            let no_features = app
                .store
                .projects
                .get(pi)
                .is_some_and(|p| p.features.is_empty());
            if no_features {
                lead = Some(&["Press ", "n", " to add a feature"][..]);
                vec![("N", "new project"), ("d", "delete"), HELP]
            } else {
                vec![
                    ("n", "new feature"),
                    ("Enter", "expand/collapse"),
                    ("g", "issues"),
                    ("u", "harness"),
                    ("d", "delete"),
                    HELP,
                ]
            }
        }
    };
    KeyStrip { lead, keys, note }
}

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let theme = &app.theme;
    let key_style = || Style::default().fg(theme.warning.to_color());
    let hint_style = || Style::default().fg(theme.text_muted.to_color());

    let filter_spans =
        if DASHBOARD_SESSION_FILTER_ENABLED && app.session_filter != SessionFilter::All {
            vec![
                Span::styled(" [", hint_style()),
                Span::styled(
                    app.session_filter.display_name(),
                    Style::default().fg(theme.primary.to_color()),
                ),
                Span::styled("] ", hint_style()),
            ]
        } else {
            vec![]
        };

    let keybinds = match &app.mode {
        AppMode::Normal => {
            let strip = dashboard_key_strip(app);
            let mut spans = filter_spans;
            if let Some(lead) = strip.lead {
                spans.push(Span::raw(" "));
                for (i, part) in lead.iter().enumerate() {
                    if i % 2 == 1 {
                        spans.push(Span::styled(*part, key_style()));
                    } else {
                        spans.push(Span::styled(
                            *part,
                            Style::default().fg(theme.info.to_color()),
                        ));
                    }
                }
                spans.push(Span::styled("  \u{00b7}  ", hint_style()));
            } else {
                spans.push(Span::raw(" "));
            }
            for (i, (key, label)) in strip.keys.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::raw("  "));
                }
                spans.push(Span::styled(*key, key_style()));
                spans.push(Span::raw(format!(" {label}")));
            }
            if let Some(note) = strip.note {
                spans.push(Span::styled(
                    format!("  {note}"),
                    Style::default().fg(theme.info.to_color()),
                ));
            }
            Line::from(spans)
        }
        AppMode::Compose(state) => Line::from(vec![
            Span::styled("Enter", key_style()),
            Span::raw(" send  "),
            Span::styled("Shift+Enter", key_style()),
            Span::raw(" newline  "),
            Span::styled("Tab", key_style()),
            Span::raw(" complete  "),
            Span::styled(
                if matches!(state.editor.vim_mode(), Some(VimMode::Normal)) {
                    "i / a / o"
                } else {
                    "Esc"
                },
                key_style(),
            ),
            Span::raw(
                if matches!(state.editor.vim_mode(), Some(VimMode::Normal)) {
                    " edit  "
                } else {
                    " close  "
                },
            ),
            Span::styled("Ctrl+V", key_style()),
            Span::raw(" paste  "),
            Span::styled("Ctrl+T", key_style()),
            Span::raw(if state.editor.vim_mode().is_some() {
                " vim off  "
            } else {
                " vim on  "
            }),
            Span::styled("Ctrl+Q", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::SteeringPrompt(state) => Line::from(vec![
            Span::styled("Tab", key_style()),
            Span::raw(" inject  "),
            Span::styled(
                if matches!(state.editor.vim_mode(), Some(VimMode::Normal)) {
                    "i / a / o"
                } else {
                    "Esc"
                },
                key_style(),
            ),
            Span::raw(
                if matches!(state.editor.vim_mode(), Some(VimMode::Normal)) {
                    " edit  "
                } else {
                    " normal  "
                },
            ),
            Span::styled("Ctrl+T", key_style()),
            Span::raw(if state.editor.vim_mode().is_some() {
                " vim off  "
            } else {
                " vim on  "
            }),
            Span::styled("Ctrl+Q", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::CreatingFeature(state) => {
            if CreateFeatureState::is_form_step(&state.step) {
                let last = state.step == CreateFeatureStep::SessionName;
                Line::from(vec![
                    Span::styled("Tab", key_style()),
                    Span::raw(" field  "),
                    Span::styled("Enter", key_style()),
                    Span::raw(if last { " create  " } else { " next field  " }),
                    Span::styled("Ctrl+S", key_style()),
                    Span::raw(" create  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" back"),
                ])
            } else {
                Line::from(vec![
                    Span::styled("Enter", key_style()),
                    Span::raw(" select  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" back"),
                ])
            }
        }
        AppMode::CreatingProject(_)
        | AppMode::CreatingBatchFeatures(_)
        | AppMode::RenamingSession(_)
        | AppMode::RenamingFeature(_)
        | AppMode::BrowsingPath(_)
        | AppMode::PlanInterviewAttachDoc(_) => Line::from(vec![
            Span::styled("Enter", key_style()),
            Span::raw(" confirm  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::CloneRootPrompt(state) => {
            if state.editing.is_some() {
                Line::from(vec![
                    Span::styled("Enter", key_style()),
                    Span::raw(" use this folder  "),
                    Span::styled("Ctrl+U", key_style()),
                    Span::raw(" clear  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" back"),
                ])
            } else {
                Line::from(vec![
                    Span::styled("c/Enter", key_style()),
                    Span::raw(" create it  "),
                    Span::styled("d", key_style()),
                    Span::raw(" choose another folder  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" back to form"),
                ])
            }
        }
        AppMode::CloneProject(_) => Line::from(vec![
            Span::styled("Enter", key_style()),
            Span::raw(" start  "),
            Span::styled("r", key_style()),
            Span::raw(" re-check  "),
            Span::styled("c", key_style()),
            Span::raw(" copy fix  "),
            Span::styled("Esc", key_style()),
            Span::raw(" back/cancel"),
        ]),
        AppMode::DeletingProject(_)
        | AppMode::DeletingFeature(_, _)
        | AppMode::ConfirmingQuit
        | AppMode::ConfirmingRemoveSession(_) => Line::from(vec![
            Span::styled("y", key_style()),
            Span::raw(" confirm  "),
            Span::styled("n/Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ConfigWizard(state) => match state.step {
            ConfigWizardStep::CategoryPicker => Line::from(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" navigate  "),
                Span::styled("Enter", key_style()),
                Span::raw(" select  "),
                Span::styled("Esc", key_style()),
                Span::raw(" cancel  "),
                Span::styled("Ctrl+Q", key_style()),
                Span::raw(" close"),
            ]),
            ConfigWizardStep::ScopePicker => Line::from(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" navigate  "),
                Span::styled("Enter", key_style()),
                Span::raw(" select  "),
                Span::styled("Esc", key_style()),
                Span::raw(" back  "),
                Span::styled("Ctrl+Q", key_style()),
                Span::raw(" close"),
            ]),
            ConfigWizardStep::ItemList => Line::from(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" navigate  "),
                Span::styled("Enter", key_style()),
                Span::raw(" select  "),
                Span::styled("Ctrl+S", key_style()),
                Span::raw(" save  "),
                Span::styled("Esc", key_style()),
                Span::raw(" back  "),
                Span::styled("Ctrl+Q", key_style()),
                Span::raw(" close"),
            ]),
            ConfigWizardStep::EditItem => {
                if state.input_mode {
                    Line::from(vec![
                        Span::styled("Type", key_style()),
                        Span::raw(" text  "),
                        Span::styled("Enter/Esc", key_style()),
                        Span::raw(" stop editing  "),
                        Span::styled("Tab", key_style()),
                        Span::raw(" next field  "),
                        Span::styled("Ctrl+Q", key_style()),
                        Span::raw(" close"),
                    ])
                } else {
                    Line::from(vec![
                        Span::styled("j/k", key_style()),
                        Span::raw(" move  "),
                        Span::styled("Tab", key_style()),
                        Span::raw(" next  "),
                        Span::styled("Enter", key_style()),
                        Span::raw(" edit/toggle/select  "),
                        Span::styled("Esc", key_style()),
                        Span::raw(" back  "),
                        Span::styled("Ctrl+Q", key_style()),
                        Span::raw(" close"),
                    ])
                }
            }
            ConfigWizardStep::ConfirmSave => Line::from(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" scroll  "),
                Span::styled("Enter", key_style()),
                Span::raw(" save  "),
                Span::styled("Esc", key_style()),
                Span::raw(" back  "),
                Span::styled("q", key_style()),
                Span::raw(" cancel  "),
                Span::styled("Ctrl+Q", key_style()),
                Span::raw(" close"),
            ]),
        },
        AppMode::Todos(state) => match &state.launch {
            Some(crate::app::TodoLaunchStep::Choice { .. }) => Line::from(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" choose  "),
                Span::styled("Enter", key_style()),
                Span::raw(" confirm  "),
                Span::styled("Esc", key_style()),
                Span::raw(" back to list"),
            ]),
            Some(crate::app::TodoLaunchStep::Destination { .. }) => Line::from(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" choose  "),
                Span::styled("Enter", key_style()),
                Span::raw(" start interview  "),
                Span::styled("Esc", key_style()),
                Span::raw(" back"),
            ]),
            None => Line::from(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" navigate  "),
                Span::styled("Esc/q", key_style()),
                Span::raw(" close"),
            ]),
        },
        AppMode::TodoQuickCapture(_) => Line::from(vec![
            Span::styled("Enter", key_style()),
            Span::raw(" add TODO  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::FreshContextPrompt(_) => Line::from(vec![
            Span::styled("Enter", key_style()),
            Span::raw(" start session  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::TodoImplementChoice(_) => Line::from(vec![
            Span::styled("j/k", key_style()),
            Span::raw(" choose  "),
            Span::styled("Enter", key_style()),
            Span::raw(" confirm  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::TodoSpawnTarget(_) => Line::from(vec![
            Span::styled("j/k", key_style()),
            Span::raw(" choose feature  "),
            Span::styled("Enter", key_style()),
            Span::raw(" start  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::TodoDeleteDisposition(_) => Line::from(vec![
            Span::styled("j/k", key_style()),
            Span::raw(" choose  "),
            Span::styled("Enter", key_style()),
            Span::raw(" confirm  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel the deletion"),
        ]),
        AppMode::TodosHostReassign(_) => Line::from(vec![
            Span::styled("j/k", key_style()),
            Span::raw(" choose  "),
            Span::styled("Enter", key_style()),
            Span::raw(" confirm  "),
            Span::styled("Esc", key_style()),
            Span::raw(" keep list"),
        ]),
        AppMode::Help(_) => Line::from(vec![
            Span::styled(" Esc/q/?", key_style()),
            Span::raw(" close help  "),
            Span::styled("/", key_style()),
            Span::raw(" search"),
        ]),
        AppMode::CommandPicker(_) => Line::from(vec![
            Span::styled("j/k or \u{2191}/\u{2193}", key_style()),
            Span::raw(" navigate  "),
            Span::styled("D", key_style()),
            Span::raw(" local  "),
            Span::styled("Enter", key_style()),
            Span::raw(" execute  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::DiffPicker(_) => Line::from(vec![
            Span::styled("j/k or \u{2191}/\u{2193}", key_style()),
            Span::raw(" choose scope  "),
            Span::styled("Enter", key_style()),
            Span::raw(" view  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::Searching(_) => Line::from(vec![
            Span::styled("↑/↓ or Tab/Shift+Tab", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter", key_style()),
            Span::raw(" jump  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::NotificationPicker(_, _)
        | AppMode::SessionSwitcher(_)
        | AppMode::OpencodeSessionPicker(_)
        | AppMode::ClaudeSessionPicker(_)
        | AppMode::CodexSessionPicker(_)
        | AppMode::AntigravitySessionPicker(_)
        | AppMode::StoppedSessionDialog(_)
        | AppMode::SessionPicker(_)
        | AppMode::BookmarkPicker(_) => Line::from(vec![
            Span::styled("j/k or \u{2191}/\u{2193}", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter", key_style()),
            Span::raw(" select  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::NamingNewSession(_) => Line::from(vec![
            Span::styled("Enter", key_style()),
            Span::raw(" create  "),
            Span::styled("Esc", key_style()),
            Span::raw(" back"),
        ]),
        AppMode::ConfirmingOpencodeSession { .. }
        | AppMode::ConfirmingClaudeSession { .. }
        | AppMode::ConfirmingCodexSession { .. }
        | AppMode::ConfirmingAntigravitySession { .. } => Line::from(vec![
            Span::styled("y", key_style()),
            Span::raw(" restart  "),
            Span::styled("n/Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::DiffReviewPrompt(state) => {
            if state.explanation_child.is_some() {
                Line::from(Span::styled(
                    "Generating explanation...",
                    Style::default().fg(theme.info.to_color()),
                ))
            } else if state.hold_active() {
                let secs = state.hold_remaining_secs().ceil() as u64;
                Line::from(vec![
                    Span::styled(
                        format!("Hold {secs}s"),
                        Style::default().fg(theme.warning.to_color()),
                    ),
                    Span::styled(
                        " — keys locked briefly",
                        Style::default().fg(theme.text_muted.to_color()),
                    ),
                ])
            } else if state.editing_feedback {
                Line::from(vec![
                    Span::styled("Enter", key_style()),
                    Span::raw(" submit reject  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" back  "),
                    Span::styled("Ctrl+U", key_style()),
                    Span::raw(" clear"),
                ])
            } else {
                Line::from(vec![
                    Span::styled("Enter", key_style()),
                    Span::raw(" approve  "),
                    Span::styled("e", Style::default().fg(theme.info.to_color())),
                    Span::raw(" explain  "),
                    Span::styled("v", key_style()),
                    Span::raw(" layout  "),
                    Span::styled("r", Style::default().fg(theme.danger.to_color())),
                    Span::raw(" feedback  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" cancel"),
                ])
            }
        }
        AppMode::Viewing(view) => {
            let mut spans = Vec::new();
            if view.session_kind.is_agent_harness() {
                if app.compose_intercept_active(view) {
                    spans.push(Span::styled(
                        "[compose] ",
                        Style::default().fg(theme.success.to_color()),
                    ));
                } else {
                    spans.push(Span::styled(
                        "[direct] ",
                        Style::default().fg(theme.warning.to_color()),
                    ));
                }
            }
            spans.extend(vec![
                Span::styled("Ctrl+Space", key_style()),
                Span::raw(" commands  "),
                Span::styled("Ctrl+Q", key_style()),
                Span::raw(" exit view"),
            ]);
            let labels = app.bookmark_status_labels();
            if !labels.is_empty() {
                spans.push(Span::raw("  "));
                spans.push(Span::styled("marks ", hint_style()));
                for (idx, label) in labels.iter().enumerate() {
                    spans.push(Span::styled(
                        label.clone(),
                        Style::default().fg(theme.info.to_color()),
                    ));
                    if idx + 1 < labels.len() {
                        spans.push(Span::raw(" "));
                    }
                }
            }
            Line::from(spans)
        }
        AppMode::RunningHook(state) => {
            if state.child.is_some() {
                Line::from(Span::styled(
                    "Running hook...",
                    Style::default().fg(theme.info.to_color()),
                ))
            } else {
                Line::from(vec![
                    Span::styled("Enter", key_style()),
                    Span::raw(" continue  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" skip"),
                ])
            }
        }
        AppMode::DeletingFeatureInProgress(state) => {
            if state.child.is_some() {
                Line::from(Span::styled(
                    "Deleting feature...",
                    Style::default().fg(theme.warning.to_color()),
                ))
            } else if state.error.is_some() {
                Line::from(vec![
                    Span::styled("Enter", key_style()),
                    Span::raw(" acknowledge"),
                ])
            } else {
                Line::from(Span::styled("Press any key to continue...", hint_style()))
            }
        }
        AppMode::HookPrompt(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" move  "),
            Span::styled("Enter", key_style()),
            Span::raw(" confirm  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::LatestPrompt(state) => {
            let mut spans = Vec::new();
            if !state.prompts.is_empty() {
                spans.extend(vec![
                    Span::styled(" Tab", key_style()),
                    Span::raw("/"),
                    Span::styled("Enter", key_style()),
                    Span::raw(" inject  "),
                    Span::styled("y", key_style()),
                    Span::raw(" copy  "),
                    Span::styled("j/k", key_style()),
                    Span::raw(" nav  "),
                ]);
            }
            spans.extend(vec![
                Span::styled(" Esc", key_style()),
                Span::styled("/q", key_style()),
                Span::raw(" close"),
            ]);
            Line::from(spans)
        }
        AppMode::PromptLibrary(_) => Line::from(vec![
            Span::styled(" Enter", key_style()),
            Span::raw(" inject  "),
            Span::styled("n", key_style()),
            Span::raw(" new  "),
            Span::styled("e", key_style()),
            Span::raw(" edit  "),
            Span::styled("d", key_style()),
            Span::raw(" delete  "),
            Span::styled("/", key_style()),
            Span::raw(" search  "),
            Span::styled("Esc", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::PromptOverrides(state) => {
            if state.help_open {
                Line::from(vec![
                    Span::styled(" Esc", key_style()),
                    Span::raw(" close help"),
                ])
            } else if state.edit.is_some() {
                Line::from(vec![
                    Span::styled(" Ctrl+S", key_style()),
                    Span::raw(" continue  "),
                    Span::styled("Ctrl+T", key_style()),
                    Span::raw(" vim  "),
                    Span::styled("Ctrl+Q", key_style()),
                    Span::raw(" cancel"),
                ])
            } else {
                Line::from(vec![
                    Span::styled(" Enter/e", key_style()),
                    Span::raw(" edit  "),
                    Span::styled("d", key_style()),
                    Span::raw(" clear override  "),
                    Span::styled("a", key_style()),
                    Span::raw(if state.show_all {
                        " overridden only  "
                    } else {
                        " show all  "
                    }),
                    Span::styled("?", key_style()),
                    Span::raw(" help  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" close"),
                ])
            }
        }
        AppMode::PromptPrecall(_) => Line::from(vec![
            Span::styled(" v", key_style()),
            Span::raw(" view prompt  "),
            Span::styled("e", key_style()),
            Span::raw(" edit  "),
            Span::styled("Enter", key_style()),
            Span::raw(" continue  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::PromptEditor(_) => Line::from(vec![
            Span::styled(" Tab", key_style()),
            Span::raw(" switch field  "),
            Span::styled("Ctrl+S", key_style()),
            Span::raw(" save  "),
            Span::styled("Ctrl+K", key_style()),
            Span::raw(" skill  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::PlaceholderFill(_) => Line::from(vec![
            Span::styled(" Tab", key_style()),
            Span::raw(" next  "),
            Span::styled("Shift+Tab", key_style()),
            Span::raw(" prev  "),
            Span::styled("Ctrl+S", key_style()),
            Span::raw(" inject  "),
            Span::styled("Ctrl+K", key_style()),
            Span::raw(" skill  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::SkillPicker(_) => Line::from(vec![
            Span::styled(" type", key_style()),
            Span::raw(" filter  "),
            Span::styled("\u{2191}/\u{2193}", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter", key_style()),
            Span::raw(" insert  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::DiffViewer(_) => {
            let mut spans = vec![Span::styled(" Tab", key_style()), Span::raw(" focus  ")];
            if app.diff_viewer_selected_file_is_new() {
                spans.push(Span::styled(
                    " new file uses unified view  ",
                    Style::default().fg(theme.info.to_color()),
                ));
            } else {
                spans.push(Span::styled("v", key_style()));
                spans.push(Span::raw(" layout  "));
            }
            spans.extend(vec![
                Span::styled("j/k", key_style()),
                Span::raw(" move  "),
                Span::styled("PgUp/PgDn", key_style()),
                Span::raw(" scroll  "),
                Span::styled("r", key_style()),
                Span::raw(" refresh  "),
                Span::styled("Esc", key_style()),
                Span::raw(" close"),
            ]);
            Line::from(spans)
        }
        AppMode::DiffViewerLoading(_) => Line::from(vec![
            Span::raw(" Loading branch diff...  "),
            Span::styled("Esc", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::PrNumberPrompt(_) => Line::from(vec![
            Span::raw(" PR Triage: enter PR number (experimental)  "),
            Span::styled("Enter", key_style()),
            Span::raw(" load  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::PrPicker(_) => Line::from(vec![
            Span::raw(" PR Triage: pick a PR (experimental)  "),
            Span::styled("j/k", key_style()),
            Span::raw(" move  "),
            Span::styled("Enter", key_style()),
            Span::raw(" open  "),
            Span::styled("#", key_style()),
            Span::raw(" number  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::PrReviewList(_) => Line::from(vec![
            Span::raw(" Review a PR  "),
            Span::styled("j/k", key_style()),
            Span::raw(" move  "),
            Span::styled("Enter", key_style()),
            Span::raw(" review  "),
            Span::styled("r", key_style()),
            Span::raw(" reload  "),
            Span::styled("Tab", key_style()),
            Span::raw(" triage  "),
            Span::styled("Esc", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::PrReviewLoading(_) => Line::from(vec![
            Span::raw(" Loading PR Triage comments (experimental)...  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::PrInvestigationLoading(_) => Line::from(vec![
            Span::raw(" Investigating a review comment (read-only)...  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ReviewMemoryBootstrapRunning(_) => Line::from(vec![
            Span::raw(" Bootstrapping review memory (experimental)...  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ReviewMemoryCompactConfirm(_) => Line::from(vec![
            Span::raw(" Compact review memory (experimental)  "),
            Span::styled("Enter", key_style()),
            Span::raw(" run  "),
            Span::styled("g", key_style()),
            Span::raw(" project/global  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ReviewMemoryCompactRunning(_) => Line::from(vec![
            Span::raw(" Compacting review memory (experimental)...  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ReviewMemoryCompactReview(_) => Line::from(vec![
            Span::raw(" Review compacted memory doc (experimental)  "),
            Span::styled("Enter/w", key_style()),
            Span::raw(" write  "),
            Span::styled("e", key_style()),
            Span::raw(" edit  "),
            Span::styled("Esc", key_style()),
            Span::raw(" discard"),
        ]),
        AppMode::AiReviewRunning(_) => Line::from(vec![
            Span::raw(" Running AI review (experimental)...  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::PrReview(_) => Line::from(vec![
            Span::raw(" PR Triage  "),
            Span::styled(" j/k", key_style()),
            Span::raw(" move  "),
            Span::styled("g", key_style()),
            Span::raw(" other PR  "),
            Span::styled("Esc/q", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::AiReview(_) => Line::from(vec![
            Span::raw(" AI Review (experimental)  "),
            Span::styled(" j/k", key_style()),
            Span::raw(" move  "),
            Span::styled("A", key_style()),
            Span::raw(" regenerate  "),
            Span::styled("W", key_style()),
            Span::raw(" post  "),
            Span::styled("Esc/q", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::MarkdownLoading(_) => Line::from(vec![
            Span::raw(" Loading markdown...  "),
            Span::styled("Esc", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::MarkdownViewer(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" scroll  "),
            Span::styled("PgUp/PgDn", key_style()),
            Span::raw(" page  "),
            Span::styled("/", key_style()),
            Span::raw(" files  "),
            Span::styled("r", key_style()),
            Span::raw(" refresh  "),
            Span::styled("Esc", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::MarkdownFilePicker(state) => {
            let selecting_plan = matches!(
                state.purpose,
                crate::app::MarkdownFilePickerPurpose::SelectPlan { .. }
            );
            let mut spans = vec![
                Span::styled(" j/k", key_style()),
                Span::raw(" navigate  "),
                Span::styled("/", key_style()),
                Span::raw(" search  "),
            ];
            spans.push(Span::styled("p", key_style()));
            spans.push(Span::raw(if selecting_plan {
                " new plan  "
            } else {
                " plan  "
            }));
            spans.push(Span::styled("Enter", key_style()));
            spans.push(Span::raw(if selecting_plan {
                " select  "
            } else {
                " open  "
            }));
            spans.push(Span::styled("Esc", key_style()));
            spans.push(Span::raw(" cancel"));
            Line::from(spans)
        }
        AppMode::ForkingFeature(_) => Line::from(vec![
            Span::styled(" Enter", key_style()),
            Span::raw(" confirm  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ThemePicker(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter", key_style()),
            Span::raw(" apply  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::SyntaxLanguagePicker(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter/i", key_style()),
            Span::raw(" install  "),
            Span::styled("x", key_style()),
            Span::raw(" remove  "),
            Span::styled("r", key_style()),
            Span::raw(" refresh  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::SessionConfig(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter", key_style()),
            Span::raw(" apply  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ProjectAgentConfig(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter", key_style()),
            Span::raw(" apply  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::DebugLog(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" scroll  "),
            Span::styled("c", key_style()),
            Span::raw(" clear  "),
            Span::styled("/", key_style()),
            Span::raw(" actions  "),
            Span::styled("Esc", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::HarnessSetup(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" move  "),
            Span::styled("Enter/Space", key_style()),
            Span::raw(" toggle  "),
            Span::styled("c", key_style()),
            Span::raw(" save  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ReviewHarnessPick(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" navigate  "),
            Span::styled("Enter", key_style()),
            Span::raw(" run fixes here  "),
            Span::styled("q/Esc", key_style()),
            Span::raw(" skip"),
        ]),
        AppMode::ReviewIntegrate(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" choose  "),
            Span::styled("Enter", key_style()),
            Span::raw(" run  "),
            Span::styled("q/Esc", key_style()),
            Span::raw(" close"),
        ]),
        // The plan interview is a full-viewport modal: `draw_plan_interview_dialog`
        // runs after this bar and clears the whole frame, so nothing written
        // here reaches the screen. Its per-phase hints — including which
        // actions spend tokens — live in the dialog's own footer, which is the
        // only copy a user ever sees. This line exists to keep the match
        // exhaustive, not to duplicate them.
        AppMode::ModelAnalysis(_) => {
            Line::from(" ↑/↓ choose · Enter apply · r retry · Esc return to plan ")
        }
        AppMode::PlanInterview(_) => Line::from(vec![
            Span::styled(" Esc", key_style()),
            Span::raw(" cancel plan interview"),
        ]),
        // Prototype-only overlay; its footer lives in the dialog itself.
        AppMode::ModelDefaultsPrototype { .. } => Line::from(" Prototype · Esc close "),
        // Learning Mode is a full-viewport overlay with its own footer, so
        // like the plan interview this arm only keeps the match exhaustive.
        AppMode::Learning(_) => Line::from(vec![
            Span::styled(" Esc", key_style()),
            Span::raw(" close Learning Mode"),
        ]),
        AppMode::DesignReview(_) => Line::from(vec![
            Span::styled(" Esc", key_style()),
            Span::raw(" close Design Review"),
        ]),
        AppMode::Dormant(_) => Line::from(vec![
            Span::styled(" Enter", key_style()),
            Span::raw(" open  "),
            Span::styled("x", key_style()),
            Span::raw(" stop  "),
            Span::styled("e", key_style()),
            Span::raw(" close editor  "),
            Span::styled("d", key_style()),
            Span::raw(" delete  "),
            Span::styled("q", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::ConfirmResourceStart(_) => Line::from(vec![
            Span::styled(" y", key_style()),
            Span::raw(" start anyway  "),
            Span::styled("n/Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ConfirmTodoReferenceCompletion(_) => Line::from(vec![
            Span::styled(" y/Enter", key_style()),
            Span::raw(" complete TODO  "),
            Span::styled("n/Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::ContextSettings(_) => Line::from(vec![
            Span::styled(" Tab", key_style()),
            Span::raw(" next field  "),
            Span::styled("Enter", key_style()),
            Span::raw(" save  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::RemotePairing(state) => {
            let paired = matches!(state.status, crate::app::PairingDialogStatus::Paired { .. });
            if matches!(state.view, crate::app::PairingDialogView::Setup { .. }) {
                Line::from(vec![
                    Span::styled(" j/k", key_style()),
                    Span::raw(" scroll  "),
                    Span::styled("t", key_style()),
                    Span::raw(" serve  "),
                    Span::styled("c", key_style()),
                    Span::raw(" copy policy  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" back"),
                ])
            } else if paired {
                Line::from(vec![
                    Span::styled(" Enter/Esc", key_style()),
                    Span::raw(" close"),
                ])
            } else {
                Line::from(vec![
                    Span::styled(" r", key_style()),
                    Span::raw(" new code  "),
                    Span::styled("s", key_style()),
                    Span::raw(" setup  "),
                    Span::styled("Esc", key_style()),
                    Span::raw(" cancel"),
                ])
            }
        }
        AppMode::IssueBrowser(_) => Line::from(vec![
            Span::styled(" h/l", key_style()),
            Span::raw(" page  "),
            Span::styled("r", key_style()),
            Span::raw(" refresh  "),
            Span::styled("Esc", key_style()),
            Span::raw(" close"),
        ]),
        AppMode::IssueSetup(_) => Line::from(vec![
            Span::styled(" j/k", key_style()),
            Span::raw(" move  "),
            Span::styled("h/l", key_style()),
            Span::raw(" change  "),
            Span::styled("Enter", key_style()),
            Span::raw(" create  "),
            Span::styled("Esc", key_style()),
            Span::raw(" cancel"),
        ]),
        AppMode::IssueDuplicateWarning(_) => Line::from(vec![
            Span::styled("Enter/y", key_style()),
            Span::raw(" create another  "),
            Span::styled("Esc/n", key_style()),
            Span::raw(" return"),
        ]),
    };

    let message_line = if let Some(ref msg) = app.message {
        let color = if msg.starts_with("Error:") {
            theme.danger.to_color()
        } else {
            theme.success.to_color()
        };
        Line::from(Span::styled(msg.as_str(), Style::default().fg(color)))
    } else {
        match &app.selection {
            Selection::Project(pi) if *pi < app.store.projects.len() => {
                let project = &app.store.projects[*pi];
                Line::from(vec![
                    Span::styled(
                        format!(" {}", project.name),
                        Style::default()
                            .fg(theme.project_title.to_color())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  preferred: {}", project.preferred_agent.display_name()),
                        Style::default().fg(theme.primary.to_color()),
                    ),
                    Span::styled(format!("  {}", shorten_path(&project.repo)), hint_style()),
                ])
            }
            Selection::Feature(pi, fi)
                if *pi < app.store.projects.len()
                    && *fi < app.store.projects[*pi].features.len() =>
            {
                let feature = &app.store.projects[*pi].features[*fi];
                let branch_info = if feature.branch.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", feature.branch)
                };
                Line::from(vec![
                    Span::styled(
                        format!(" {}", feature.name),
                        Style::default()
                            .fg(theme.feature_title.to_color())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(branch_info, Style::default().fg(theme.warning.to_color())),
                    Span::styled(
                        format!("  {}", shorten_path(&feature.workdir)),
                        hint_style(),
                    ),
                ])
            }
            Selection::Session(pi, fi, si)
                if *pi < app.store.projects.len()
                    && *fi < app.store.projects[*pi].features.len()
                    && *si < app.store.projects[*pi].features[*fi].sessions.len() =>
            {
                let feature = &app.store.projects[*pi].features[*fi];
                let session = &feature.sessions[*si];
                let kind_label = match session.kind {
                    SessionKind::Claude => "claude",
                    SessionKind::Opencode => "opencode",
                    SessionKind::Codex => "codex",
                    SessionKind::Pi => "pi",
                    SessionKind::Antigravity => "antigravity",
                    SessionKind::Terminal => "terminal",
                    SessionKind::Nvim => "nvim",
                    SessionKind::Vscode => "vscode",
                    SessionKind::Custom => "custom",
                    SessionKind::Todos => "todos",
                };
                Line::from(vec![
                    Span::styled(
                        format!(" {} ({})", session.label, kind_label),
                        Style::default()
                            .fg(theme.text.to_color())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("  {}", feature.name), hint_style()),
                    Span::styled(
                        format!("  {}", shorten_path(&feature.workdir)),
                        hint_style(),
                    ),
                ])
            }
            _ => {
                let project_count = app.store.projects.len();
                let feature_count: usize =
                    app.store.projects.iter().map(|p| p.features.len()).sum();
                Line::from(Span::styled(
                    format!(
                        " {} project{}, {} feature{}",
                        project_count,
                        if project_count == 1 { "" } else { "s" },
                        feature_count,
                        if feature_count == 1 { "" } else { "s" },
                    ),
                    hint_style(),
                ))
            }
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border.to_color()));
    let inner = block.inner(area);

    let status = Paragraph::new(vec![message_line, keybinds]).block(block);
    frame.render_widget(status, area);

    // Feedback needs the full line; usage otherwise paints over its right edge.
    if app.message.is_some() {
        return;
    }

    let usage = app.usage.get_data();
    let mut right_spans: Vec<Span> = Vec::new();

    let model_label = Span::styled(
        format!("[{}] ", usage.visible_model.label()),
        Style::default()
            .fg(theme.secondary.to_color())
            .add_modifier(Modifier::BOLD),
    );
    right_spans.push(model_label);

    match usage.visible_model {
        Model::Claude => {
            if let Some(pct5) = usage.claude.five_hour_pct {
                right_spans.extend(usage_bar_spans("5h", pct5, 15, theme));
                right_spans.push(Span::raw(" "));
            }

            if let Some(pct7) = usage.claude.seven_day_pct {
                right_spans.extend(usage_bar_spans("7d", pct7, 15, theme));
                right_spans.push(Span::raw(" "));
            } else if let Some(ref err) = usage.claude.last_error {
                right_spans.push(Span::styled(
                    format!("{} ", err),
                    Style::default().fg(theme.danger.to_color()),
                ));
                right_spans.push(Span::raw(" "));
            }

            right_spans.push(Span::styled(
                format!("{} msgs ", usage.claude.today_messages),
                hint_style(),
            ));

            if usage.claude.today_tokens > 0 {
                let tok = usage.claude.today_tokens;
                let tok_str = if tok >= 1_000_000 {
                    format!("{:.1}M tok ", tok as f64 / 1_000_000.0)
                } else if tok >= 1_000 {
                    format!("{:.1}K tok ", tok as f64 / 1_000.0)
                } else {
                    format!("{} tok ", tok)
                };
                right_spans.push(Span::styled(
                    tok_str,
                    Style::default().fg(theme.info.to_color()),
                ));
            }
        }
        Model::Codex => {
            if let Some(pct5) = usage.codex.five_hour_usage_pct {
                right_spans.extend(usage_bar_spans("5h", pct5, 15, theme));
                right_spans.push(Span::raw(" "));
            }

            if let Some(pct7) = usage.codex.weekly_usage_pct {
                right_spans.extend(usage_bar_spans("7d", pct7, 15, theme));
                right_spans.push(Span::raw(" "));
            } else if usage.codex.five_hour_tokens > 0 {
                right_spans.push(Span::styled(
                    format!("5h {} ", format_tokens(usage.codex.five_hour_tokens)),
                    Style::default().fg(theme.warning.to_color()),
                ));
            }

            if usage.codex.today_tokens > 0 {
                right_spans.push(Span::styled(
                    format!("{} tok ", format_tokens(usage.codex.today_tokens)),
                    Style::default().fg(theme.info.to_color()),
                ));
            }

            right_spans.push(Span::styled(
                format!("{} calls ", usage.codex.today_calls),
                hint_style(),
            ));
        }
        Model::Antigravity => {
            if let Some(pct5) = usage.antigravity.five_hour_pct {
                right_spans.extend(usage_bar_spans("5h", pct5, 15, theme));
                right_spans.push(Span::raw(" "));
            }

            if let Some(pct7) = usage.antigravity.seven_day_pct {
                right_spans.extend(usage_bar_spans("7d", pct7, 15, theme));
                right_spans.push(Span::raw(" "));
            }

            right_spans.push(Span::styled(
                format!("{} msgs ", usage.antigravity.today_messages),
                hint_style(),
            ));

            if usage.antigravity.today_tokens > 0 {
                right_spans.push(Span::styled(
                    format!("{} tok ", format_tokens(usage.antigravity.today_tokens)),
                    Style::default().fg(theme.info.to_color()),
                ));
            }
        }
        Model::Zai => {
            if let Some(pct) = usage.zai.five_hour_usage_pct {
                right_spans.extend(usage_bar_spans("5h", pct, 15, theme));
                right_spans.push(Span::raw(" "));
            }

            if let Some(pct) = usage.zai.weekly_usage_pct {
                right_spans.extend(usage_bar_spans("7d", pct, 15, theme));
                right_spans.push(Span::raw(" "));
            } else if usage.zai.today_tokens > 0 {
                right_spans.push(Span::styled(
                    format!("{} ", format_tokens(usage.zai.today_tokens)),
                    Style::default().fg(theme.info.to_color()),
                ));
            }

            right_spans.push(Span::styled(
                format!("{} calls ", usage.zai.today_calls),
                hint_style(),
            ));
        }
    }

    let right_width: u16 = right_spans
        .iter()
        .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()) as u16)
        .sum();
    let max_right_width = inner.width.saturating_sub(1);
    let right_width = right_width.min(max_right_width);
    if right_width == 0 {
        return;
    }
    let right_area = Rect {
        x: inner
            .x
            .saturating_add(inner.width.saturating_sub(right_width)),
        y: inner.y,
        width: right_width,
        height: 1,
    };
    let right = Paragraph::new(Line::from(right_spans));
    frame.render_widget(right, right_area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::ProjectStore;
    use crate::traits::{MockTmuxOps, MockWorktreeOps};
    use crate::usage::UsageData;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn status_bar_renders_antigravity_usage_bars_and_today_totals() {
        let app = App::new_for_test(
            ProjectStore::empty(),
            Box::new(MockTmuxOps::new()),
            Box::new(MockWorktreeOps::new()),
        );
        let mut usage = UsageData {
            visible_model: Model::Antigravity,
            ..UsageData::default()
        };
        usage.antigravity.available = true;
        usage.antigravity.five_hour_pct = Some(20.0);
        usage.antigravity.seven_day_pct = Some(55.0);
        usage.antigravity.today_messages = 14;
        usage.antigravity.today_tokens = 25_400;
        app.usage.set_data_for_test(usage);

        let mut terminal = Terminal::new(TestBackend::new(140, 4)).unwrap();
        terminal
            .draw(|frame| draw(frame, &app, Rect::new(0, 0, 140, 4)))
            .unwrap();
        let buf = terminal.backend().buffer();
        let row1: String = (0..140).map(|x| buf[(x, 1)].symbol()).collect();

        assert!(row1.contains("[antigravity]"), "row1={row1:?}");
        assert!(row1.contains("5h ┃┃┃░░░░░░░░░░░░ 20%"), "row1={row1:?}");
        assert!(row1.contains("7d ┃┃┃┃┃┃┃┃░░░░░░░ 55%"), "row1={row1:?}");
        assert!(row1.contains("14 msgs"), "row1={row1:?}");
        assert!(row1.contains("25.4K tok"), "row1={row1:?}");
    }
}
