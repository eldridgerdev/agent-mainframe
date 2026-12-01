use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    highlight::{HighlightRequest, highlight_source, style_for_class},
    mermaid::{DiagramDocument, DiagramResult, DiagramSpec, MAX_DIAGRAMS, MAX_SOURCE_BYTES},
    theme::Theme,
};

const MARKDOWN_VIEW_CANDIDATES: &[&str] = &[
    "AMF_PLAN.md",
    "PLAN.md",
    ".claude/plan.md",
    ".claude/context.md",
    ".claude/review-notes.md",
    ".claude/notes.md",
    "plan.md",
];
const SIDEBAR_PLAN_CANDIDATES: &[&str] = &["AMF_PLAN.md", "PLAN.md", ".claude/plan.md", "plan.md"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownViewScope {
    Worktree,
    RepoRoot,
    Other,
}

#[derive(Clone)]
pub struct RenderedMarkdown {
    pub lines: Vec<Line<'static>>,
    pub(crate) diagram_requests: Vec<DiagramSpec>,
}

#[derive(Clone, Copy)]
enum ListKind {
    Bullet,
    Ordered(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmittedBlockKind {
    Paragraph,
    ListItem,
    Footnote,
    /// H3 and below.
    Heading,
    /// H1 and H2, which draw a rule.
    RuledHeading,
    CodeBlock,
    Table,
    Rule,
}

#[derive(Clone)]
struct Prefix {
    spans: Vec<Span<'static>>,
    width: usize,
}

#[derive(Clone)]
enum InlineNode {
    Text {
        text: String,
        style: Style,
        atomic: bool,
    },
    Break,
}

struct TextBlock {
    kind: TextBlockKind,
    nodes: Vec<InlineNode>,
    first_prefix: Prefix,
    rest_prefix: Prefix,
}

enum TextBlockKind {
    Paragraph { list_item: bool },
    Footnote,
    Heading { level: u8 },
}

struct CodeBlockState {
    language: Option<String>,
    code: String,
    prefix: Prefix,
}

struct TableState {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<TableCell>>,
    current_row: Vec<TableCell>,
    current_cell: TableCell,
    header_rows: usize,
    prefix: Prefix,
}

struct FootnoteState {
    label: String,
    first_block: bool,
}

#[derive(Clone, Default)]
struct TableCell {
    nodes: Vec<InlineNode>,
}

impl TableState {
    fn new(alignments: Vec<Alignment>, prefix: Prefix) -> Self {
        Self {
            alignments,
            rows: Vec::new(),
            current_row: Vec::new(),
            current_cell: TableCell::default(),
            header_rows: 0,
            prefix,
        }
    }

    fn start_cell(&mut self) {
        self.current_cell = TableCell::default();
    }

    fn push_cell_text(&mut self, text: String, style: Style, atomic: bool) {
        if text.is_empty() {
            return;
        }
        self.current_cell.nodes.push(InlineNode::Text {
            text,
            style,
            atomic,
        });
    }

    fn finish_cell(&mut self) {
        self.current_row
            .push(std::mem::take(&mut self.current_cell).trimmed());
    }

    fn start_row(&mut self) {
        self.current_row.clear();
    }

    fn finish_row(&mut self) {
        self.rows.push(std::mem::take(&mut self.current_row));
    }
}

impl TableCell {
    fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn trimmed(mut self) -> Self {
        while matches!(self.nodes.first(), Some(InlineNode::Text { text, .. }) if text.trim().is_empty())
        {
            self.nodes.remove(0);
        }
        while matches!(self.nodes.last(), Some(InlineNode::Text { text, .. }) if text.trim().is_empty())
        {
            self.nodes.pop();
        }

        if let Some(InlineNode::Text { text, .. }) = self.nodes.first_mut() {
            *text = text.trim_start().to_string();
        }
        if let Some(InlineNode::Text { text, .. }) = self.nodes.last_mut() {
            *text = text.trim_end().to_string();
        }

        self
    }
}

pub fn collect_markdown_view_paths(workdir: &Path, repo_root: Option<&Path>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();

    collect_markdown_paths_in_root(workdir, &mut seen, &mut paths);

    if let Some(repo_root) = repo_root
        && repo_root != workdir
    {
        collect_markdown_paths_in_root(repo_root, &mut seen, &mut paths);
    }

    paths
}

pub fn preferred_plan_markdown_path(workdir: &Path, repo_root: Option<&Path>) -> Option<PathBuf> {
    for candidate in SIDEBAR_PLAN_CANDIDATES {
        let path = workdir.join(candidate);
        if path.is_file() {
            return Some(path);
        }
    }

    if let Some(repo_root) = repo_root
        && repo_root != workdir
    {
        for candidate in SIDEBAR_PLAN_CANDIDATES {
            let path = repo_root.join(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    None
}

pub fn read_plan_preview(workdir: &Path, repo_root: Option<&Path>) -> Option<String> {
    let path = preferred_plan_markdown_path(workdir, repo_root)?;
    let content = std::fs::read_to_string(path).ok()?;
    compact_plan_preview(&content)
}

fn compact_plan_preview(content: &str) -> Option<String> {
    const MAX_LINES: usize = 6;
    const MAX_CHARS: usize = 280;

    let mut lines = Vec::new();
    let mut used_chars = 0;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed == "---" {
            continue;
        }

        let normalized = trimmed
            .trim_start_matches('#')
            .trim()
            .trim_end_matches('\r');
        if normalized.is_empty() {
            continue;
        }

        let remaining = MAX_CHARS.saturating_sub(used_chars);
        if remaining == 0 {
            break;
        }

        let normalized_chars = normalized.chars().count();
        let mut line = normalized.to_string();
        if normalized_chars > remaining {
            line = normalized
                .chars()
                .take(remaining.saturating_sub(1))
                .collect::<String>();
            line.push('…');
        }

        used_chars += line.chars().count();
        lines.push(line);

        if lines.len() >= MAX_LINES || normalized_chars > remaining {
            break;
        }
    }

    if lines.is_empty() {
        return None;
    }

    let has_more_content = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && *line != "---")
        .count()
        > lines.len();
    if has_more_content
        && let Some(last) = lines.last_mut()
        && !last.ends_with('…')
    {
        last.push('…');
    }

    Some(lines.join("\n"))
}

fn collect_markdown_paths_in_root(
    root: &Path,
    seen: &mut HashSet<PathBuf>,
    paths: &mut Vec<PathBuf>,
) {
    for candidate in MARKDOWN_VIEW_CANDIDATES
        .iter()
        .map(|candidate| root.join(candidate))
    {
        if candidate.is_file() && seen.insert(candidate.clone()) {
            paths.push(candidate);
        }
    }

    let mut extras = Vec::new();
    collect_markdown_paths_recursive(root, root, &mut extras);
    extras.sort();

    for path in extras {
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    }
}

fn collect_markdown_paths_recursive(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    if !is_real_dir(dir) {
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.filter_map(|entry| entry.ok()) {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            if should_skip_markdown_dir(root, &path) {
                continue;
            }
            collect_markdown_paths_recursive(root, &path, out);
            continue;
        }

        if file_type.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
}

fn should_skip_markdown_dir(root: &Path, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };

    if matches!(name, ".git" | "target" | ".worktrees") {
        return true;
    }

    if name.starts_with('.') && path != root.join(".claude") {
        return true;
    }

    false
}

pub fn markdown_view_label(path: &Path, workdir: &Path, repo_root: Option<&Path>) -> String {
    match markdown_view_scope(path, workdir, repo_root) {
        MarkdownViewScope::Worktree => {
            let relative = path.strip_prefix(workdir).unwrap_or(path);
            if repo_root.is_some() {
                format!("[worktree] {}", relative.display())
            } else {
                relative.display().to_string()
            }
        }
        MarkdownViewScope::RepoRoot => {
            let relative = repo_root
                .and_then(|root| path.strip_prefix(root).ok())
                .unwrap_or(path);
            format!("[repo root] {}", relative.display())
        }
        MarkdownViewScope::Other => path.display().to_string(),
    }
}

pub fn markdown_view_scope(
    path: &Path,
    workdir: &Path,
    repo_root: Option<&Path>,
) -> MarkdownViewScope {
    if path.strip_prefix(workdir).is_ok() {
        return MarkdownViewScope::Worktree;
    }

    if let Some(repo_root) = repo_root
        && path.strip_prefix(repo_root).is_ok()
    {
        return MarkdownViewScope::RepoRoot;
    }

    MarkdownViewScope::Other
}

pub fn markdown_view_relative_label(
    path: &Path,
    workdir: &Path,
    repo_root: Option<&Path>,
) -> String {
    if let Ok(relative) = path.strip_prefix(workdir) {
        return relative.display().to_string();
    }

    if let Some(repo_root) = repo_root
        && let Ok(relative) = path.strip_prefix(repo_root)
    {
        return relative.display().to_string();
    }

    path.display().to_string()
}

pub fn render_markdown(
    markdown: &str,
    theme: &Theme,
    width: usize,
    source_path: Option<&Path>,
) -> RenderedMarkdown {
    render_markdown_inner(markdown, theme, width, source_path, None, None)
}

pub(crate) fn render_markdown_with_diagrams(
    markdown: &str,
    theme: &Theme,
    width: usize,
    source_path: Option<&Path>,
    diagrams: &DiagramDocument,
) -> RenderedMarkdown {
    render_markdown_inner(markdown, theme, width, source_path, Some(diagrams), None)
}

/// Render for a reading pane: prose is capped at `column` cells and centered in
/// `width`. Tables, code and diagrams may grow to the full width when their
/// content needs it.
pub(crate) fn render_markdown_column(
    markdown: &str,
    theme: &Theme,
    width: usize,
    column: usize,
    source_path: Option<&Path>,
    diagrams: Option<&DiagramDocument>,
) -> RenderedMarkdown {
    render_markdown_inner(markdown, theme, width, source_path, diagrams, Some(column))
}

fn render_markdown_inner(
    markdown: &str,
    theme: &Theme,
    width: usize,
    source_path: Option<&Path>,
    diagrams: Option<&DiagramDocument>,
    column: Option<usize>,
) -> RenderedMarkdown {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_MATH);

    let parser = Parser::new_ext(markdown, options);
    let mut renderer = MarkdownRenderer::new(theme, width.max(24), source_path);
    renderer.diagram_document = diagrams;
    if let Some(diagrams) = diagrams {
        diagrams.begin_draw();
    }
    renderer.diagram_width = width;
    if let Some(column) = column {
        renderer.width = renderer.width.min(column.max(24));
        renderer.margin = (renderer.full_width - renderer.width) / 2;
    }
    for event in parser {
        renderer.handle(event);
    }
    renderer.finish()
}

struct MarkdownRenderer<'a> {
    theme: &'a Theme,
    /// Wrap width for prose.
    width: usize,
    /// Widest a table, code block or diagram may grow.
    full_width: usize,
    /// Left padding that centers the prose column.
    margin: usize,
    #[allow(dead_code)] // set during construction, not read yet
    source_path: Option<&'a Path>,
    lines: Vec<Line<'static>>,
    inline_styles: Vec<Style>,
    list_stack: Vec<ListKind>,
    blockquote_depth: usize,
    current_text: Option<TextBlock>,
    current_code: Option<CodeBlockState>,
    current_table: Option<TableState>,
    current_item_prefix: Option<(Prefix, Prefix)>,
    current_footnote: Option<FootnoteState>,
    last_block_kind: Option<EmittedBlockKind>,
    in_table_head: bool,
    diagram_document: Option<&'a DiagramDocument>,
    diagram_width: usize,
    diagram_requests: Vec<DiagramSpec>,
    diagram_count: usize,
}

impl<'a> MarkdownRenderer<'a> {
    fn new(theme: &'a Theme, width: usize, source_path: Option<&'a Path>) -> Self {
        Self {
            theme,
            width,
            full_width: width,
            margin: 0,
            source_path,
            lines: Vec::new(),
            inline_styles: Vec::new(),
            list_stack: Vec::new(),
            blockquote_depth: 0,
            current_text: None,
            current_code: None,
            current_table: None,
            current_item_prefix: None,
            current_footnote: None,
            last_block_kind: None,
            in_table_head: false,
            diagram_document: None,
            diagram_width: width,
            diagram_requests: Vec::new(),
            diagram_count: 0,
        }
    }

    fn handle(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start_tag(tag),
            Event::End(tag) => self.end_tag(tag),
            Event::Text(text) => self.push_text(&text),
            Event::Code(code) => self.push_inline_code(&code),
            Event::InlineHtml(html) | Event::Html(html) => self.push_text(&html),
            Event::SoftBreak => self.push_soft_break(),
            Event::HardBreak => self.push_hard_break(),
            Event::Rule => self.render_rule(),
            Event::TaskListMarker(checked) => self.push_task_marker(checked),
            Event::FootnoteReference(label) => {
                self.push_inline_text(
                    format!("[{}]", label),
                    Style::default()
                        .fg(self.theme.info.to_color())
                        .add_modifier(Modifier::ITALIC),
                    true,
                );
            }
            Event::InlineMath(math) => self.push_math_text(format!("${}$", math), false),
            Event::DisplayMath(math) => self.push_math_text(format!("$${}$$", math), true),
        }
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                self.finish_text_block();
                let (first_prefix, rest_prefix, kind) = self.start_text_block_prefixes();
                self.current_text = Some(TextBlock {
                    kind,
                    nodes: Vec::new(),
                    first_prefix,
                    rest_prefix,
                });
            }
            Tag::Heading { level, .. } => {
                self.finish_text_block();
                let prefix = self.quote_prefix();
                self.current_text = Some(TextBlock {
                    kind: TextBlockKind::Heading {
                        level: heading_level_number(level),
                    },
                    nodes: Vec::new(),
                    first_prefix: prefix.clone(),
                    rest_prefix: prefix,
                });
            }
            Tag::BlockQuote(_) => {
                self.finish_text_block();
                self.blockquote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.finish_text_block();
                let prefix = self.continuation_prefix();
                let language = match kind {
                    CodeBlockKind::Fenced(lang) => {
                        let lang = lang.trim();
                        (!lang.is_empty()).then(|| lang.to_string())
                    }
                    CodeBlockKind::Indented => None,
                };
                self.current_code = Some(CodeBlockState {
                    language,
                    code: String::new(),
                    prefix,
                });
            }
            Tag::List(start) => {
                self.finish_text_block();
                let kind = start.map(ListKind::Ordered).unwrap_or(ListKind::Bullet);
                self.list_stack.push(kind);
            }
            Tag::Item => {
                self.finish_text_block();
                self.current_item_prefix = Some(self.next_item_prefixes());
            }
            Tag::Emphasis => {
                self.inline_styles
                    .push(Style::default().add_modifier(Modifier::ITALIC));
            }
            Tag::Strong => {
                self.inline_styles
                    .push(Style::default().add_modifier(Modifier::BOLD));
            }
            Tag::Strikethrough => {
                self.inline_styles
                    .push(Style::default().add_modifier(Modifier::CROSSED_OUT));
            }
            Tag::Link { .. } => {
                self.inline_styles.push(
                    Style::default()
                        .fg(self.theme.info.to_color())
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Tag::Image { .. } => {
                self.inline_styles.push(
                    Style::default()
                        .fg(self.theme.secondary.to_color())
                        .add_modifier(Modifier::ITALIC),
                );
            }
            Tag::Table(alignments) => {
                self.finish_text_block();
                self.current_table = Some(TableState::new(
                    alignments.to_vec(),
                    self.continuation_prefix(),
                ));
            }
            Tag::TableHead => {
                self.in_table_head = true;
                if let Some(table) = &mut self.current_table {
                    table.start_row();
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.current_table {
                    table.start_row();
                }
            }
            Tag::TableCell => {
                if let Some(table) = &mut self.current_table {
                    table.start_cell();
                }
            }
            Tag::FootnoteDefinition(label) => {
                self.finish_text_block();
                self.current_footnote = Some(FootnoteState {
                    label: label.to_string(),
                    first_block: true,
                });
            }
            _ => {}
        }
    }

    fn end_tag(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) => self.finish_text_block(),
            TagEnd::BlockQuote(_) => {
                self.finish_text_block();
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
            }
            TagEnd::CodeBlock => self.finish_code_block(),
            TagEnd::List(_) => {
                self.finish_text_block();
                self.list_stack.pop();
            }
            TagEnd::Item => {
                self.finish_text_block();
                self.current_item_prefix = None;
            }
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Image => {
                self.inline_styles.pop();
            }
            TagEnd::Table => self.finish_table(),
            TagEnd::TableHead => {
                if let Some(table) = &mut self.current_table {
                    if !table.current_row.is_empty() || !table.current_cell.is_empty() {
                        table.finish_row();
                    }
                    table.header_rows = table.rows.len();
                }
                self.in_table_head = false;
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.current_table {
                    table.finish_row();
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.current_table {
                    table.finish_cell();
                }
            }
            TagEnd::FootnoteDefinition => {
                self.finish_text_block();
                self.current_footnote = None;
            }
            _ => {}
        }
    }

    fn finish(mut self) -> RenderedMarkdown {
        self.finish_text_block();
        self.finish_code_block();
        self.finish_table();
        while matches!(self.lines.last(), Some(line) if line.spans.is_empty()) {
            self.lines.pop();
        }
        if self.lines.is_empty() {
            self.lines.push(Line::from(Span::styled(
                "(empty markdown file)",
                Style::default().fg(self.theme.text_muted.to_color()),
            )));
        }
        RenderedMarkdown {
            lines: self.lines,
            diagram_requests: self.diagram_requests,
        }
    }

    fn push_text(&mut self, text: &str) {
        if let Some(code) = &mut self.current_code {
            code.code.push_str(text);
            return;
        }

        let style = self.current_style();
        if let Some(table) = &mut self.current_table {
            table.push_cell_text(text.to_string(), style, false);
            return;
        }

        self.push_inline_text(text.to_string(), self.current_style(), false);
    }

    fn push_inline_code(&mut self, code: &str) {
        let style = self.inline_code_style();
        if let Some(table) = &mut self.current_table {
            table.push_cell_text(code.to_string(), style, true);
            return;
        }

        self.push_inline_text(code.to_string(), self.inline_code_style(), true);
    }

    fn push_math_text(&mut self, text: String, display: bool) {
        let style = Style::default()
            .fg(self.theme.secondary.to_color())
            .add_modifier(Modifier::ITALIC);
        if let Some(table) = &mut self.current_table {
            table.push_cell_text(text, style, true);
            return;
        }

        if display {
            self.finish_text_block();
        }
        self.ensure_text_block();
        self.push_inline_text(text, style, true);
        if display {
            self.finish_text_block();
        }
    }

    fn push_soft_break(&mut self) {
        if let Some(code) = &mut self.current_code {
            code.code.push('\n');
        } else {
            let style = self.current_style();
            if let Some(table) = &mut self.current_table {
                table.push_cell_text(" ".to_string(), style, false);
                return;
            }
            self.push_inline_text(" ".to_string(), self.current_style(), false);
        }
    }

    fn push_hard_break(&mut self) {
        if let Some(code) = &mut self.current_code {
            code.code.push('\n');
        } else {
            let style = self.current_style();
            if let Some(table) = &mut self.current_table {
                table.push_cell_text(" ".to_string(), style, false);
            } else if let Some(block) = &mut self.current_text {
                block.nodes.push(InlineNode::Break);
            }
        }
    }

    fn push_task_marker(&mut self, checked: bool) {
        let (symbol, color) = if checked {
            ("[✓]", self.theme.success.to_color())
        } else {
            // A single Unicode ballot box is small or faint in many terminal
            // fonts. The explicit, three-column marker is legible everywhere
            // and the primary color keeps an open task from fading into the
            // document's muted text.
            ("[ ]", self.theme.primary.to_color())
        };
        let marker = format!("{symbol} ");

        // A task marker is part of a list item's first line. Keep continuations
        // aligned with its content rather than with the bullet itself.
        self.ensure_text_block();
        if let Some(block) = &mut self.current_text {
            block.rest_prefix = combine_prefixes(
                &block.rest_prefix,
                &raw_prefix(" ".repeat(display_width(&marker))),
            );
        }
        self.push_inline_text(
            marker,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            true,
        );
    }

    fn push_inline_text(&mut self, text: String, style: Style, atomic: bool) {
        if text.is_empty() {
            return;
        }
        // Open the block here rather than expecting every caller to. A tight
        // list item emits its content with no `Tag::Paragraph` around it, so
        // whatever arrives first — inline code, a task marker, a footnote
        // reference — arrives with no block open, and used to be dropped
        // silently. `- `Ok(())` — it worked` rendered as `• — it worked`.
        self.ensure_text_block();
        if let Some(block) = &mut self.current_text {
            block.nodes.push(InlineNode::Text {
                text,
                style,
                atomic,
            });
        }
    }

    fn ensure_text_block(&mut self) {
        if self.current_text.is_some() {
            return;
        }
        let (first_prefix, rest_prefix, kind) = self.start_text_block_prefixes();
        self.current_text = Some(TextBlock {
            kind,
            nodes: Vec::new(),
            first_prefix,
            rest_prefix,
        });
    }

    fn current_style(&self) -> Style {
        let mut style = Style::default().fg(self.theme.text.to_color());
        for extra in &self.inline_styles {
            style = style.patch(*extra);
        }
        style
    }

    fn inline_code_style(&self) -> Style {
        Style::default()
            .fg(self.theme.warning.to_color())
            .bg(inline_code_bg(self.theme))
    }

    /// Pad the lines emitted since `start` into the centered column. A block
    /// wider than the column moves left so it still fits, centered.
    fn center_from(&mut self, start: usize) {
        if self.margin == 0 {
            return;
        }
        let block = &mut self.lines[start..];
        let widest = block.iter().map(Line::width).max().unwrap_or(0);
        let pad = self.margin.min(self.full_width.saturating_sub(widest) / 2);
        if pad == 0 {
            return;
        }
        // Empty lines stay empty: `begin_block` relies on that.
        for line in block.iter_mut().filter(|line| !line.spans.is_empty()) {
            line.spans.insert(0, Span::raw(" ".repeat(pad)));
        }
    }

    fn finish_text_block(&mut self) {
        let Some(block) = self.current_text.take() else {
            return;
        };

        match block.kind {
            TextBlockKind::Paragraph { list_item } => {
                self.begin_block(if list_item {
                    EmittedBlockKind::ListItem
                } else {
                    EmittedBlockKind::Paragraph
                });
                let start = self.lines.len();
                let rendered = wrap_inline_nodes(
                    &block.nodes,
                    self.width,
                    &block.first_prefix,
                    &block.rest_prefix,
                );
                self.lines.extend(rendered);
                self.center_from(start);
            }
            TextBlockKind::Footnote => {
                self.begin_block(EmittedBlockKind::Footnote);
                let start = self.lines.len();
                let rendered = wrap_inline_nodes(
                    &block.nodes,
                    self.width,
                    &block.first_prefix,
                    &block.rest_prefix,
                );
                self.lines.extend(rendered);
                self.center_from(start);
            }
            TextBlockKind::Heading { level } => {
                // H1 and H2 get a rule across the column, heavy and thin.
                let rule = match level {
                    1 => Some(("━", self.theme.primary.to_color())),
                    2 => Some(("─", self.theme.text_muted.to_color())),
                    _ => None,
                };
                self.begin_block(if rule.is_some() {
                    EmittedBlockKind::RuledHeading
                } else {
                    EmittedBlockKind::Heading
                });
                let start = self.lines.len();
                let style = heading_style(level, self.theme);
                let heading_nodes = block
                    .nodes
                    .into_iter()
                    .map(|node| match node {
                        InlineNode::Text {
                            text,
                            style: base,
                            atomic,
                        } => InlineNode::Text {
                            text,
                            style: base.patch(style),
                            atomic,
                        },
                        InlineNode::Break => InlineNode::Break,
                    })
                    .collect::<Vec<_>>();
                let rendered = wrap_inline_nodes(
                    &heading_nodes,
                    self.width,
                    &block.first_prefix,
                    &block.rest_prefix,
                );
                self.lines.extend(rendered);
                if let Some((glyph, color)) = rule {
                    let rule_width = self.width.saturating_sub(block.first_prefix.width).max(6);
                    let mut spans = block.first_prefix.spans.clone();
                    spans.push(Span::styled(
                        glyph.repeat(rule_width),
                        Style::default().fg(color),
                    ));
                    self.lines.push(Line::from(spans));
                }
                self.center_from(start);
            }
        }
    }

    fn finish_code_block(&mut self) {
        if self.current_code.is_none() {
            return;
        }
        self.begin_block(EmittedBlockKind::CodeBlock);
        let start = self.lines.len();
        self.emit_code_block();
        self.center_from(start);
    }

    fn emit_code_block(&mut self) {
        let Some(code) = self.current_code.take() else {
            return;
        };

        let is_mermaid = code
            .language
            .as_deref()
            .and_then(|lang| lang.split_whitespace().next())
            == Some("mermaid");
        if is_mermaid && self.diagram_document.is_some_and(|doc| !doc.show_source) {
            self.diagram_count += 1;
            let width = self.diagram_width.saturating_sub(code.prefix.width + 2);
            let fallback = if self.diagram_count > MAX_DIAGRAMS {
                Some("Diagram limit reached (16 per document)".to_string())
            } else if code.code.len() > MAX_SOURCE_BYTES {
                Some("Diagram exceeds the 16 KiB source limit".to_string())
            } else {
                let spec = DiagramSpec {
                    source: code.code.clone(),
                };
                if !self.diagram_requests.contains(&spec) {
                    self.diagram_requests.push(spec);
                }
                match self.diagram_document.and_then(|doc| doc.result(&code.code)) {
                    Some(DiagramResult::Rendered(lines)) => {
                        let style = Style::default().fg(self.theme.text.to_color());
                        let border = Style::default().fg(self.theme.border_focus.to_color());
                        let natural = lines
                            .iter()
                            .map(|line| unicode_width::UnicodeWidthStr::width(line.as_str()))
                            .max()
                            .unwrap_or(0);
                        let available = self
                            .width
                            .saturating_sub(code.prefix.width)
                            .max(natural + 2)
                            .min(self.diagram_width.saturating_sub(code.prefix.width));
                        let label = if available >= 20 {
                            "mermaid · diagram"
                        } else if available >= 11 {
                            "mermaid"
                        } else {
                            ""
                        };
                        self.lines.push(prefix_line(
                            &code.prefix,
                            vec![Span::styled(
                                format_box_bar("╭─", label, available, '─'),
                                border,
                            )],
                        ));
                        if let Some(doc) = self.diagram_document {
                            doc.note_drawn(natural, width);
                        }
                        // Per-diagram clamp: a narrower diagram never scrolls past its end.
                        let pan = self
                            .diagram_document
                            .map_or(0, |doc| doc.pan)
                            .min(natural.saturating_sub(width));
                        for line in lines {
                            // Connector rows are laid out in display cells; never wrap
                            // them. Wide ones are clipped to the pane and panned.
                            let row = if natural > width {
                                crate::mermaid::clip_columns(line, pan, width)
                            } else {
                                line.clone()
                            };
                            self.lines.push(prefix_line(
                                &code.prefix,
                                vec![Span::styled("│ ", border), Span::styled(row, style)],
                            ));
                        }
                        self.lines.push(prefix_line(
                            &code.prefix,
                            vec![Span::styled(
                                format_box_bar("╰─", "", available, '─'),
                                border,
                            )],
                        ));
                        return;
                    }
                    Some(DiagramResult::Fallback(reason)) => Some(reason.clone()),
                    None => Some("Rendering diagram… (source below)".to_string()),
                }
            };
            if let Some(reason) = fallback {
                let prefix = combine_prefixes(
                    &code.prefix,
                    &styled_prefix(
                        "Mermaid: ".to_string(),
                        Style::default().fg(self.theme.warning.to_color()),
                    ),
                );
                self.lines.extend(wrap_inline_nodes(
                    &[InlineNode::Text {
                        text: reason,
                        style: Style::default().fg(self.theme.warning.to_color()),
                        atomic: false,
                    }],
                    self.width.min(self.diagram_width).max(1),
                    &prefix,
                    &code.prefix,
                ));
            }
        }

        let frame_style = Style::default().fg(self.theme.border_focus.to_color());
        let label_style = Style::default()
            .fg(self.theme.secondary.to_color())
            .add_modifier(Modifier::BOLD);
        let code_bg = self.theme.effective_header_bg();

        // Grow past the prose column only as far as the longest source line.
        let longest = code.code.lines().map(display_width).max().unwrap_or(0);
        let block_width = self
            .width
            .max(code.prefix.width + longest + 2)
            .min(self.full_width);
        let available = block_width.saturating_sub(code.prefix.width).max(10);
        let label = code.language.as_deref().unwrap_or("text");
        let top = format_box_bar("╭─", label, available, '─');
        let bottom = format_box_bar("╰─", "", available, '─');

        self.lines.push(prefix_line(
            &code.prefix,
            vec![Span::styled(top, frame_style.patch(label_style))],
        ));

        let highlighted = highlight_source(HighlightRequest {
            path: None,
            language_hint: code.language.as_deref(),
            source: &code.code,
        });

        let first_line_prefix =
            combine_prefixes(&code.prefix, &styled_prefix("│ ".to_string(), frame_style));
        let rest_line_prefix =
            combine_prefixes(&code.prefix, &styled_prefix("│ ".to_string(), frame_style));

        for highlighted_line in highlighted.lines {
            let mut nodes = Vec::new();
            if highlighted_line.spans.is_empty() {
                nodes.push(InlineNode::Text {
                    text: " ".to_string(),
                    style: Style::default().bg(code_bg),
                    atomic: true,
                });
            } else {
                for span in highlighted_line.spans {
                    nodes.push(InlineNode::Text {
                        text: span.text,
                        style: style_for_class(span.class, self.theme).bg(code_bg),
                        atomic: true,
                    });
                }
            }
            let rendered =
                wrap_inline_nodes(&nodes, block_width, &first_line_prefix, &rest_line_prefix);
            self.lines.extend(rendered);
        }

        self.lines.push(prefix_line(
            &code.prefix,
            vec![Span::styled(bottom, frame_style)],
        ));
    }

    fn finish_table(&mut self) {
        let Some(table) = self.current_table.take() else {
            return;
        };
        if table.rows.is_empty() {
            return;
        }

        self.begin_block(EmittedBlockKind::Table);
        let start = self.lines.len();

        let cols = table
            .rows
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(0)
            .max(table.alignments.len());
        if cols == 0 {
            return;
        }

        let mut rows = table.rows;
        for row in &mut rows {
            while row.len() < cols {
                row.push(TableCell::default());
            }
        }

        let mut widths = vec![3usize; cols];
        for row in &rows {
            for (idx, cell) in row.iter().enumerate() {
                widths[idx] = widths[idx].max(table_cell_width(cell).max(1));
            }
        }

        let border_overhead = cols * 3 + 1;
        let available = self
            .full_width
            .saturating_sub(table.prefix.width)
            .saturating_sub(border_overhead)
            .max(cols * 3);

        while widths.iter().sum::<usize>() > available {
            if let Some((idx, _)) = widths
                .iter()
                .enumerate()
                .filter(|(_, width)| **width > 3)
                .max_by_key(|(_, width)| **width)
            {
                widths[idx] -= 1;
            } else {
                break;
            }
        }

        let top = table_border('┌', '┬', '┐', &widths);
        let mid = table_border('├', '┼', '┤', &widths);
        let bottom = table_border('└', '┴', '┘', &widths);
        let border_style = Style::default().fg(self.theme.border.to_color());

        self.lines.push(prefix_line(
            &table.prefix,
            vec![Span::styled(top, border_style)],
        ));

        for (row_idx, row) in rows.iter().enumerate() {
            let mut line_spans = table.prefix.spans.clone();
            line_spans.push(Span::styled("│", border_style));
            for (col_idx, cell) in row.iter().enumerate() {
                let padding = aligned_padding(
                    table_cell_width(cell).min(widths[col_idx]),
                    widths[col_idx],
                    table
                        .alignments
                        .get(col_idx)
                        .copied()
                        .unwrap_or(Alignment::None),
                );
                let cell_style = if row_idx < table.header_rows {
                    Style::default()
                        .fg(self.theme.primary.to_color())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                line_spans.push(Span::raw(" "));
                line_spans.extend(table_cell_spans(cell, widths[col_idx], padding, cell_style));
                line_spans.push(Span::raw(" "));
                line_spans.push(Span::styled("│", border_style));
            }
            self.lines.push(Line::from(line_spans));

            if row_idx + 1 == table.header_rows && row_idx + 1 < rows.len() {
                self.lines.push(prefix_line(
                    &table.prefix,
                    vec![Span::styled(mid.clone(), border_style)],
                ));
            }
        }

        self.lines.push(prefix_line(
            &table.prefix,
            vec![Span::styled(bottom, border_style)],
        ));
        self.center_from(start);
    }

    fn render_rule(&mut self) {
        self.finish_text_block();
        self.finish_code_block();
        self.finish_table();
        self.begin_block(EmittedBlockKind::Rule);
        let prefix = self.quote_prefix();
        let width = self.width.saturating_sub(prefix.width).max(8);
        let start = self.lines.len();
        self.lines.push(prefix_line(
            &prefix,
            vec![Span::styled(
                "─".repeat(width),
                Style::default().fg(self.theme.text_muted.to_color()),
            )],
        ));
        self.center_from(start);
    }

    fn begin_block(&mut self, kind: EmittedBlockKind) {
        // No separating blank at the top, after an existing blank, between a
        // ruled heading and its section, or between consecutive list items. An
        // unruled heading keeps the blank: it needs the gap before a code
        // block, table or list.
        let skip_blank = self.lines.is_empty()
            || (self.last_block_kind == Some(EmittedBlockKind::RuledHeading)
                && !matches!(
                    kind,
                    EmittedBlockKind::Heading | EmittedBlockKind::RuledHeading
                ))
            || matches!(self.lines.last(), Some(line) if line.spans.is_empty())
            || (self.last_block_kind == Some(EmittedBlockKind::ListItem)
                && kind == EmittedBlockKind::ListItem);
        if !skip_blank {
            self.lines.push(Line::raw(""));
        }
        self.last_block_kind = Some(kind);
    }

    fn quote_prefix(&self) -> Prefix {
        let gutter_style = Style::default().fg(self.theme.secondary.to_color());
        let mut spans = Vec::new();
        for _ in 0..self.blockquote_depth {
            spans.push(Span::styled("│ ", gutter_style));
        }
        Prefix {
            width: self.blockquote_depth * 2,
            spans,
        }
    }

    fn continuation_prefix(&self) -> Prefix {
        if let Some((_, rest)) = &self.current_item_prefix {
            return combine_prefixes(&self.quote_prefix(), rest);
        }
        self.quote_prefix()
    }

    fn current_block_prefixes(&self) -> (Prefix, Prefix, bool) {
        if let Some((first, rest)) = &self.current_item_prefix {
            return (
                combine_prefixes(&self.quote_prefix(), first),
                combine_prefixes(&self.quote_prefix(), rest),
                true,
            );
        }
        let prefix = self.quote_prefix();
        (prefix.clone(), prefix, false)
    }

    fn start_text_block_prefixes(&mut self) -> (Prefix, Prefix, TextBlockKind) {
        if self.current_footnote.is_some() && self.current_item_prefix.is_none() {
            let (first, rest) = self.footnote_prefixes();
            return (first, rest, TextBlockKind::Footnote);
        }

        let (first, rest, list_item) = self.current_block_prefixes();
        (first, rest, TextBlockKind::Paragraph { list_item })
    }

    fn footnote_prefixes(&mut self) -> (Prefix, Prefix) {
        let quote_prefix = self.quote_prefix();
        let Some(footnote) = &mut self.current_footnote else {
            return (quote_prefix.clone(), quote_prefix);
        };

        let label = format!("[{}] ", footnote.label);
        let label_width = display_width(&label);
        let label_style = Style::default()
            .fg(self.theme.info.to_color())
            .add_modifier(Modifier::BOLD);
        let rest = combine_prefixes(&quote_prefix, &raw_prefix(" ".repeat(label_width)));

        if footnote.first_block {
            footnote.first_block = false;
            (
                combine_prefixes(&quote_prefix, &styled_prefix(label, label_style)),
                rest,
            )
        } else {
            (rest.clone(), rest)
        }
    }

    fn next_item_prefixes(&mut self) -> (Prefix, Prefix) {
        let indent = "  ".repeat(self.list_stack.len().saturating_sub(1));
        let marker = match self.list_stack.last_mut() {
            Some(ListKind::Ordered(next)) => {
                let current = *next;
                *next += 1;
                format!("{current}. ")
            }
            _ => "• ".to_string(),
        };
        let marker_width = display_width(&marker);
        let bullet_style = Style::default()
            .fg(self.theme.warning.to_color())
            .add_modifier(Modifier::BOLD);
        let base_indent = raw_prefix(indent.clone());
        let first = combine_prefixes(&base_indent, &styled_prefix(marker, bullet_style));
        let rest = combine_prefixes(&base_indent, &raw_prefix(" ".repeat(marker_width)));
        (first, rest)
    }
}

fn wrap_inline_nodes(
    nodes: &[InlineNode],
    width: usize,
    first_prefix: &Prefix,
    rest_prefix: &Prefix,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut current = first_prefix.spans.clone();
    let mut current_width = first_prefix.width;
    let mut line_has_content = false;
    let mut pending_space = false;
    let mut active_prefix = first_prefix.clone();

    let flush_line = |lines: &mut Vec<Line<'static>>,
                      current: &mut Vec<Span<'static>>,
                      current_width: &mut usize,
                      active_prefix: &mut Prefix,
                      line_has_content: &mut bool,
                      pending_space: &mut bool| {
        lines.push(Line::from(std::mem::take(current)));
        *active_prefix = rest_prefix.clone();
        *current = active_prefix.spans.clone();
        *current_width = active_prefix.width;
        *line_has_content = false;
        *pending_space = false;
    };

    for node in nodes {
        match node {
            InlineNode::Break => {
                flush_line(
                    &mut lines,
                    &mut current,
                    &mut current_width,
                    &mut active_prefix,
                    &mut line_has_content,
                    &mut pending_space,
                );
            }
            InlineNode::Text {
                text,
                style,
                atomic,
            } => {
                if *atomic {
                    push_wrapped_token(
                        text,
                        *style,
                        width,
                        &mut lines,
                        &mut current,
                        &mut current_width,
                        &mut active_prefix,
                        &mut line_has_content,
                        &mut pending_space,
                        rest_prefix,
                    );
                    continue;
                }

                for token in tokenize_text(text) {
                    match token {
                        WrapToken::Space => {
                            pending_space = line_has_content;
                        }
                        WrapToken::Word(word) => {
                            push_wrapped_token(
                                &word,
                                *style,
                                width,
                                &mut lines,
                                &mut current,
                                &mut current_width,
                                &mut active_prefix,
                                &mut line_has_content,
                                &mut pending_space,
                                rest_prefix,
                            );
                        }
                    }
                }
            }
        }
    }

    if line_has_content || lines.is_empty() {
        lines.push(Line::from(current));
    }

    lines
}

// Threads the wrap loop's mutable state through; a struct would need the
// same borrows split anyway.
#[allow(clippy::too_many_arguments)]
fn push_wrapped_token(
    token: &str,
    style: Style,
    width: usize,
    lines: &mut Vec<Line<'static>>,
    current: &mut Vec<Span<'static>>,
    current_width: &mut usize,
    active_prefix: &mut Prefix,
    line_has_content: &mut bool,
    pending_space: &mut bool,
    rest_prefix: &Prefix,
) {
    let mut remaining = token.to_string();
    while !remaining.is_empty() {
        let available_width = width.saturating_sub(*current_width).max(1);
        let leading_space = if *pending_space && *line_has_content {
            1
        } else {
            0
        };
        let token_width = display_width(&remaining);

        if *line_has_content && leading_space + token_width > available_width {
            lines.push(Line::from(std::mem::take(current)));
            *active_prefix = rest_prefix.clone();
            *current = active_prefix.spans.clone();
            *current_width = active_prefix.width;
            *line_has_content = false;
            *pending_space = false;
            continue;
        }

        if *pending_space && *line_has_content {
            current.push(Span::raw(" "));
            *current_width += 1;
        }

        let available_width = width.saturating_sub(*current_width).max(1);
        if token_width <= available_width {
            current.push(Span::styled(remaining.clone(), style));
            *current_width += token_width;
            *line_has_content = true;
            *pending_space = false;
            break;
        }

        let split_at = split_at_width(&remaining, available_width);
        let head = remaining[..split_at].to_string();
        let tail = remaining[split_at..].to_string();

        current.push(Span::styled(head, style));
        *current_width = width;
        *line_has_content = true;
        *pending_space = false;
        lines.push(Line::from(std::mem::take(current)));
        *active_prefix = rest_prefix.clone();
        *current = active_prefix.spans.clone();
        *current_width = active_prefix.width;
        *line_has_content = false;
        remaining = tail;
    }
}

enum WrapToken {
    Space,
    Word(String),
}

fn tokenize_text(text: &str) -> Vec<WrapToken> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_space = false;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if !current.is_empty() {
                if in_space {
                    tokens.push(WrapToken::Space);
                } else {
                    tokens.push(WrapToken::Word(std::mem::take(&mut current)));
                }
            }
            current.clear();
            in_space = true;
            current.push(ch);
        } else {
            if !current.is_empty() && in_space {
                tokens.push(WrapToken::Space);
                current.clear();
            }
            in_space = false;
            current.push(ch);
        }
    }

    if !current.is_empty() {
        if in_space {
            tokens.push(WrapToken::Space);
        } else {
            tokens.push(WrapToken::Word(current));
        }
    }

    tokens
}

fn heading_level_number(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn heading_style(level: u8, theme: &Theme) -> Style {
    match level {
        1 => Style::default()
            .fg(theme.primary.to_color())
            .add_modifier(Modifier::BOLD),
        2 => Style::default()
            .fg(theme.primary.to_color())
            .add_modifier(Modifier::BOLD),
        3 => Style::default()
            .fg(theme.secondary.to_color())
            .add_modifier(Modifier::BOLD),
        _ => Style::default()
            .fg(theme.text.to_color())
            .add_modifier(Modifier::BOLD),
    }
}

/// A background that stands out from the page: the page color moved slightly
/// toward the text color. Themes that cannot be mixed use an RGB selection
/// color; a named or indexed one is terminal-defined and may swamp the text, so
/// those keep the page color, as transparent themes do.
fn inline_code_bg(theme: &Theme) -> Color {
    if theme.transparent {
        return theme.effective_header_bg();
    }
    match (theme.header_background.to_color(), theme.text.to_color()) {
        (Color::Rgb(r, g, b), Color::Rgb(tr, tg, tb)) => {
            let mix = |from: u8, to: u8| ((u16::from(from) * 86 + u16::from(to) * 14) / 100) as u8;
            Color::Rgb(mix(r, tr), mix(g, tg), mix(b, tb))
        }
        _ => match theme.selection.to_color() {
            selection @ Color::Rgb(..) => selection,
            _ => theme.effective_header_bg(),
        },
    }
}

fn format_box_bar(left: &str, label: &str, width: usize, fill: char) -> String {
    let label_text = if label.is_empty() {
        String::new()
    } else {
        format!(" {label} ")
    };
    let label_width = display_width(left) + display_width(&label_text);
    let fill_width = width.saturating_sub(label_width);
    format!("{left}{label_text}{}", fill.to_string().repeat(fill_width))
}

fn table_border(left: char, mid: char, right: char, widths: &[usize]) -> String {
    let mut out = String::new();
    out.push(left);
    for (idx, width) in widths.iter().enumerate() {
        out.push_str(&"─".repeat(*width + 2));
        out.push(if idx + 1 == widths.len() { right } else { mid });
    }
    out
}

fn aligned_padding(content_width: usize, width: usize, alignment: Alignment) -> (usize, usize) {
    if content_width >= width {
        return (0, 0);
    }
    let padding = width - content_width;
    match alignment {
        Alignment::Center => {
            let left = padding / 2;
            let right = padding - left;
            (left, right)
        }
        Alignment::Right => (padding, 0),
        Alignment::Left | Alignment::None => (0, padding),
    }
}

fn table_cell_width(cell: &TableCell) -> usize {
    plain_inline_width(&cell.nodes)
}

fn table_cell_spans(
    cell: &TableCell,
    width: usize,
    padding: (usize, usize),
    base_style: Style,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if padding.0 > 0 {
        spans.push(Span::raw(" ".repeat(padding.0)));
    }
    spans.extend(truncate_inline_nodes(&cell.nodes, width, base_style));
    if padding.1 > 0 {
        spans.push(Span::raw(" ".repeat(padding.1)));
    }
    spans
}

fn truncate_inline_nodes(
    nodes: &[InlineNode],
    width: usize,
    base_style: Style,
) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }

    let mut spans = Vec::new();
    let total_width = plain_inline_width(nodes);
    let truncated = total_width > width;
    let content_width = if truncated {
        width.saturating_sub(1)
    } else {
        width
    };
    let mut remaining = content_width;
    let mut last_style = base_style;

    for node in nodes {
        let InlineNode::Text { text, style, .. } = node else {
            continue;
        };
        let style = style.patch(base_style);
        if remaining == 0 {
            last_style = style;
            break;
        }

        let text_width = display_width(text);
        if text_width <= remaining {
            spans.push(Span::styled(text.clone(), style));
            remaining -= text_width;
            last_style = style;
            continue;
        }

        let split = split_at_width_strict(text, remaining);
        if split > 0 {
            spans.push(Span::styled(text[..split].to_string(), style));
        }
        last_style = style;
        break;
    }

    if truncated {
        spans.push(Span::styled("…", last_style));
    }

    spans
}

fn split_at_width(text: &str, max_width: usize) -> usize {
    if max_width == 0 {
        return text.chars().next().map_or(0, char::len_utf8);
    }

    let mut width = 0;
    let mut split = 0;
    for (idx, ch) in text.char_indices() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width > max_width {
            return if split == 0 {
                idx + ch.len_utf8()
            } else {
                split
            };
        }
        width += ch_width;
        split = idx + ch.len_utf8();
    }
    text.len()
}

fn split_at_width_strict(text: &str, max_width: usize) -> usize {
    let mut width = 0;
    let mut split = 0;
    for (idx, ch) in text.char_indices() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width > max_width {
            return split;
        }
        width += ch_width;
        split = idx + ch.len_utf8();
    }
    text.len()
}

fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn plain_inline_width(nodes: &[InlineNode]) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            InlineNode::Text { text, .. } => display_width(text),
            InlineNode::Break => 1,
        })
        .sum()
}

fn raw_prefix(text: String) -> Prefix {
    let width = display_width(&text);
    Prefix {
        spans: if text.is_empty() {
            Vec::new()
        } else {
            vec![Span::raw(text)]
        },
        width,
    }
}

fn styled_prefix(text: String, style: Style) -> Prefix {
    let width = display_width(&text);
    Prefix {
        spans: if text.is_empty() {
            Vec::new()
        } else {
            vec![Span::styled(text, style)]
        },
        width,
    }
}

fn combine_prefixes(left: &Prefix, right: &Prefix) -> Prefix {
    let mut spans = left.spans.clone();
    spans.extend(right.spans.clone());
    Prefix {
        spans,
        width: left.width + right.width,
    }
}

fn prefix_line(prefix: &Prefix, mut spans: Vec<Span<'static>>) -> Line<'static> {
    let mut line_spans = prefix.spans.clone();
    line_spans.append(&mut spans);
    Line::from(line_spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_path_prefers_plan_then_context() {
        let dir = tempfile::TempDir::new().unwrap();
        let claude_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(claude_dir.join("context.md"), "# Context").unwrap();
        std::fs::write(claude_dir.join("plan.md"), "# Legacy plan").unwrap();
        std::fs::write(dir.path().join("PLAN.md"), "# Repository plan").unwrap();
        std::fs::write(dir.path().join("AMF_PLAN.md"), "# Plan").unwrap();

        let found = collect_markdown_view_paths(dir.path(), None);
        assert_eq!(found.first(), Some(&dir.path().join("AMF_PLAN.md")));
    }

    #[test]
    fn markdown_path_collection_includes_other_markdown_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let claude_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(claude_dir.join("notes.md"), "# Notes").unwrap();
        std::fs::write(dir.path().join("RETRO.md"), "# Retro").unwrap();
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs").join("guide.md"), "# Guide").unwrap();

        let found = collect_markdown_view_paths(dir.path(), None);
        assert!(found.contains(&claude_dir.join("notes.md")));
        assert!(found.contains(&dir.path().join("RETRO.md")));
        assert!(found.contains(&dir.path().join("docs").join("guide.md")));
    }

    #[test]
    fn markdown_path_collection_includes_repo_root_for_worktree() {
        let repo = tempfile::TempDir::new().unwrap();
        let worktree = repo.path().join(".worktrees").join("feature-a");
        let worktree_claude = worktree.join(".claude");
        std::fs::create_dir_all(&worktree_claude).unwrap();
        std::fs::write(worktree_claude.join("plan.md"), "# Worktree Plan").unwrap();
        std::fs::write(repo.path().join("RETRO.md"), "# Repo Retro").unwrap();
        std::fs::create_dir_all(worktree.join("docs")).unwrap();
        std::fs::write(
            worktree.join("docs").join("worktree-guide.md"),
            "# Worktree Guide",
        )
        .unwrap();

        let found = collect_markdown_view_paths(&worktree, Some(repo.path()));
        assert!(found.contains(&worktree_claude.join("plan.md")));
        assert!(found.contains(&repo.path().join("RETRO.md")));
        assert!(found.contains(&worktree.join("docs").join("worktree-guide.md")));
    }

    #[test]
    fn markdown_path_collection_skips_hidden_dirs_and_nested_worktrees() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".opencode")).unwrap();
        std::fs::write(dir.path().join(".opencode").join("hidden.md"), "# Hidden").unwrap();
        std::fs::create_dir_all(dir.path().join(".worktrees").join("other")).unwrap();
        std::fs::write(
            dir.path()
                .join(".worktrees")
                .join("other")
                .join("nested.md"),
            "# Nested",
        )
        .unwrap();

        let found = collect_markdown_view_paths(dir.path(), None);
        assert!(!found.contains(&dir.path().join(".opencode").join("hidden.md")));
        assert!(
            !found.contains(
                &dir.path()
                    .join(".worktrees")
                    .join("other")
                    .join("nested.md")
            )
        );
    }

    #[test]
    fn markdown_view_label_marks_repo_root_files() {
        let repo = tempfile::TempDir::new().unwrap();
        let worktree = repo.path().join(".worktrees").join("feature-a");
        let repo_path = repo.path().join(".claude").join("plan.md");

        assert_eq!(
            markdown_view_label(&repo_path, &worktree, Some(repo.path())),
            "[repo root] .claude/plan.md"
        );
    }

    #[test]
    fn markdown_view_label_marks_worktree_files_when_repo_root_is_present() {
        let repo = tempfile::TempDir::new().unwrap();
        let worktree = repo.path().join(".worktrees").join("feature-a");
        let worktree_path = worktree.join(".claude").join("plan.md");

        assert_eq!(
            markdown_view_label(&worktree_path, &worktree, Some(repo.path())),
            "[worktree] .claude/plan.md"
        );
    }

    #[test]
    fn markdown_view_scope_distinguishes_worktree_from_repo_root() {
        let repo = tempfile::TempDir::new().unwrap();
        let worktree = repo.path().join(".worktrees").join("feature-a");
        let worktree_path = worktree.join(".claude").join("plan.md");
        let repo_path = repo.path().join(".claude").join("context.md");

        assert_eq!(
            markdown_view_scope(&worktree_path, &worktree, Some(repo.path())),
            MarkdownViewScope::Worktree
        );
        assert_eq!(
            markdown_view_scope(&repo_path, &worktree, Some(repo.path())),
            MarkdownViewScope::RepoRoot
        );
    }

    #[test]
    fn preferred_plan_markdown_path_prefers_worktree_before_repo_root() {
        let repo = tempfile::TempDir::new().unwrap();
        let worktree = repo.path().join(".worktrees").join("feature-a");
        std::fs::create_dir_all(worktree.join(".claude")).unwrap();
        std::fs::create_dir_all(repo.path().join(".claude")).unwrap();
        let worktree_plan = worktree.join(".claude").join("plan.md");
        let repo_plan = repo.path().join(".claude").join("plan.md");
        std::fs::write(&worktree_plan, "# Worktree Plan").unwrap();
        std::fs::write(&repo_plan, "# Repo Plan").unwrap();

        assert_eq!(
            preferred_plan_markdown_path(&worktree, Some(repo.path())),
            Some(worktree_plan)
        );
    }

    #[test]
    fn preferred_plan_markdown_path_prefers_amf_plan_over_legacy_candidates() {
        let worktree = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(worktree.path().join(".claude")).unwrap();
        let amf_plan = worktree.path().join("AMF_PLAN.md");
        std::fs::write(&amf_plan, "# Current plan").unwrap();
        std::fs::write(worktree.path().join("PLAN.md"), "# Repository plan").unwrap();
        std::fs::write(
            worktree.path().join(".claude").join("plan.md"),
            "# Legacy plan",
        )
        .unwrap();

        assert_eq!(
            preferred_plan_markdown_path(worktree.path(), None),
            Some(amf_plan)
        );
    }

    #[test]
    fn read_plan_preview_compacts_markdown_content() {
        let dir = tempfile::TempDir::new().unwrap();
        let claude_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("plan.md"),
            "# Plan\n\n1. Inspect reducer\n2. Patch sidebar\n3. Run tests\n",
        )
        .unwrap();

        assert_eq!(
            read_plan_preview(dir.path(), None).as_deref(),
            Some("Plan\n1. Inspect reducer\n2. Patch sidebar\n3. Run tests")
        );
    }

    #[test]
    fn render_markdown_formats_headings_without_literal_hashes() {
        let theme = Theme::default();
        let rendered = render_markdown("# Title\n\nBody text", &theme, 48, None);
        let text = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("Title"));
        assert!(!text.contains("# Title"));
        assert!(text.contains("━━━━"));
    }

    #[test]
    fn render_markdown_wraps_list_items_with_hanging_indent() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "- this is a fairly long list item that should wrap onto another line cleanly",
            &theme,
            28,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert!(strings[0].starts_with("• "), "{strings:#?}");
        assert!(
            strings.iter().skip(1).any(|line| line.starts_with("  ")),
            "{strings:#?}"
        );
    }

    /// A tight list item carries its content with no `Tag::Paragraph` around
    /// it, so whatever comes first arrives before any text block is open.
    /// That used to be dropped on the floor: an item opening with inline code
    /// rendered as a bare bullet, which is exactly how a newcomer-pitched
    /// answer writes itself ("`Ok(())` — it worked").
    #[test]
    fn render_markdown_keeps_whatever_opens_a_list_item() {
        let theme = Theme::default();
        let render = |md: &str| {
            render_markdown(md, &theme, 60, None)
                .lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };

        let bullets = render("- `Ok(())` — it worked\n- `Err(e)` — it failed");
        assert_eq!(
            bullets,
            vec!["• Ok(()) — it worked", "• Err(e) — it failed"],
            "inline code opening a bullet survives"
        );

        assert_eq!(
            render("1. `Ok(())` leading code, ordered"),
            vec!["1. Ok(()) leading code, ordered"],
            "and in an ordered list"
        );

        // A task marker is always the first thing in its item, so it was
        // dropped for the same reason.
        assert_eq!(
            render("- [ ] not done\n- [x] done"),
            vec!["• [ ] not done", "• [✓] done"],
            "task checkboxes survive"
        );

        // Text-first items were never affected; assert they still work.
        assert_eq!(
            render("- plain first, then `Ok(())`"),
            vec!["• plain first, then Ok(())"]
        );
    }

    #[test]
    fn render_markdown_aligns_wrapped_task_list_content() {
        let theme = Theme::default();
        let lines = render_markdown(
            "- [ ] a task with enough words to wrap onto its next line",
            &theme,
            28,
            None,
        )
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>();

        assert_eq!(lines[0], "• [ ] a task with enough");
        assert!(
            lines.iter().skip(1).all(|line| line.starts_with("      ")),
            "wrapped task text should start below the first character after [ ]: {lines:#?}"
        );
    }

    /// The same drop point served footnote bodies, which also start without a
    /// paragraph of their own.
    #[test]
    fn render_markdown_keeps_inline_code_opening_a_footnote_body() {
        let theme = Theme::default();
        let text = render_markdown("Text.[^n]\n\n[^n]: `code` first", &theme, 60, None)
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("code first"), "{text}");
    }

    #[test]
    fn render_markdown_formats_code_blocks_without_fences() {
        let theme = Theme::default();
        let rendered = render_markdown("```rust\nfn main() {}\n```", &theme, 40, None);
        let text = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("rust"), "{text}");
        assert!(text.contains("fn main() {}"), "{text}");
        assert!(!text.contains("```"), "{text}");
        assert!(text.contains("╭─"), "{text}");
        assert!(text.contains("╰─"), "{text}");
    }

    #[test]
    fn render_markdown_shows_footnote_references_and_definitions() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "AMF has notes[^detail].\n\n[^detail]: Render the definition as a footnote.",
            &theme,
            64,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();
        let text = strings.join("\n");

        assert!(text.contains("notes[detail]."), "{text}");
        assert!(
            strings
                .iter()
                .any(|line| line == "[detail] Render the definition as a footnote."),
            "{strings:#?}"
        );
        assert!(!text.contains("[^detail]"), "{text}");
        assert!(!text.contains("[^detail]:"), "{text}");

        let reference_line = rendered
            .lines
            .iter()
            .find(|line| rendered_line_text(line).contains("notes[detail]."))
            .expect("footnote reference line should render");
        let reference = span_for(reference_line, "[detail]");
        assert!(
            reference.style.add_modifier.contains(Modifier::ITALIC),
            "{reference:?}"
        );

        let definition_line = rendered
            .lines
            .iter()
            .find(|line| rendered_line_text(line).starts_with("[detail] "))
            .expect("footnote definition line should render");
        let definition_label = span_for(definition_line, "[detail] ");
        assert!(
            definition_label.style.add_modifier.contains(Modifier::BOLD),
            "{definition_label:?}"
        );
    }

    #[test]
    fn render_markdown_wraps_footnote_definitions_under_label() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "[^long]: This footnote definition is long enough to wrap onto another line cleanly.",
            &theme,
            36,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(strings[0].starts_with("[long] "), "{strings:#?}");
        assert!(
            strings
                .iter()
                .skip(1)
                .any(|line| line.starts_with("       ")),
            "{strings:#?}"
        );
        assert!(
            strings.iter().all(|line| display_width(line) <= 36),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_shows_inline_math_with_delimiters() {
        let theme = Theme::default();
        let rendered = render_markdown("Energy is $E = mc^2$.", &theme, 48, None);
        let line = rendered
            .lines
            .iter()
            .find(|line| rendered_line_text(line).contains("$E = mc^2$"))
            .expect("inline math should render");
        let text = rendered_line_text(line);

        assert!(text.contains("Energy is $E = mc^2$."), "{text}");
        let math = span_for(line, "$E = mc^2$");
        assert_eq!(math.style.fg, Some(theme.secondary.to_color()), "{math:?}");
        assert!(
            math.style.add_modifier.contains(Modifier::ITALIC),
            "{math:?}"
        );
    }

    #[test]
    fn render_markdown_shows_display_math_as_marked_text_block() {
        let theme = Theme::default();
        let rendered = render_markdown("Before\n\n$$x = y + z$$\n\nAfter", &theme, 48, None);
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings.iter().any(|line| line == "$$x = y + z$$"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().all(|line| !line.contains("$$x = y + z$$\n")),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_preserves_math_inside_table_cells() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| Name | Formula |\n| --- | --- |\n| Energy | $E = mc^2$ |",
            &theme,
            64,
            None,
        );
        let row = rendered
            .lines
            .iter()
            .find(|line| rendered_line_text(line).contains("$E = mc^2$"))
            .expect("table math should render");

        let math = span_for(row, "$E = mc^2$");
        assert_eq!(math.style.fg, Some(theme.secondary.to_color()), "{math:?}");
        assert!(
            math.style.add_modifier.contains(Modifier::ITALIC),
            "{math:?}"
        );
    }

    #[test]
    fn render_markdown_formats_tables_as_grid() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| Name | Status |\n| --- | --- |\n| AMF | Ready |",
            &theme,
            40,
            None,
        );
        let text = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("┌"), "{text}");
        assert!(text.contains("│ Name "), "{text}");
        assert!(text.contains("│ Status "), "{text}");
        assert!(text.contains("├"), "{text}");
        assert!(text.contains("│ AMF "), "{text}");
        assert!(text.contains("└"), "{text}");
    }

    #[test]
    fn render_markdown_respects_table_alignment_markers() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| Left | Center | Right |\n| :--- | :----: | ---: |\n| A | B | C |",
            &theme,
            48,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings
                .iter()
                .any(|line| line == "│ A    │   B    │     C │"),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_truncates_aligned_table_cells_at_narrow_width() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| Left | Center | Right |\n| :--- | :----: | ---: |\n| alphabet | bravo | charlie |",
            &theme,
            24,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings
                .iter()
                .any(|line| line == "│ alph… │ bravo │ cha… │"),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_pads_uneven_table_rows() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| One | Two | Three |\n| --- | --- | --- |\n| A | B | C |\n| D | E |\n| F |",
            &theme,
            48,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings.iter().any(|line| line == "│ D   │ E   │       │"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line == "│ F   │     │       │"),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_preserves_empty_table_cells() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| One | Two | Three |\n| --- | --- | --- |\n| A | | C |",
            &theme,
            48,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings.iter().any(|line| line == "│ A   │     │ C     │"),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_preserves_blockquote_table_prefixes() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "> | Name | Status |\n> | --- | --- |\n> | AMF | Ready |",
            &theme,
            40,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings.iter().any(|line| line == "│ ┌──────┬────────┐"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line == "│ │ Name │ Status │"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line == "│ │ AMF  │ Ready  │"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line == "│ └──────┴────────┘"),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_preserves_list_item_table_prefixes() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "- Table:\n  | Name | Status |\n  | --- | --- |\n  | AMF | Ready |",
            &theme,
            40,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings.iter().any(|line| line == "  ┌──────┬────────┐"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line == "  │ Name │ Status │"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line == "  │ AMF  │ Ready  │"),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line == "  └──────┴────────┘"),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_prefixed_tables_respect_available_width() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "> | Left | Center | Right |\n> | :--- | :----: | ---: |\n> | alphabet | bravo | charlie |",
            &theme,
            24,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings
                .iter()
                .filter(|line| line.starts_with("│ "))
                .all(|line| display_width(line) <= 24),
            "{strings:#?}"
        );
        assert!(
            strings
                .iter()
                .any(|line| line == "│ │ alp… │ bra… │ cha… │"),
            "{strings:#?}"
        );
    }

    #[test]
    fn render_markdown_preserves_inline_styles_inside_table_cells() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| Em | Strong | Code | Strike | Link |\n| --- | --- | --- | --- | --- |\n| *em* | **strong** | `code` | ~~gone~~ | [link](https://example.com) |",
            &theme,
            96,
            None,
        );
        let row = rendered
            .lines
            .iter()
            .find(|line| {
                let text = rendered_line_text(line);
                text.contains(" em ")
                    && text.contains(" strong ")
                    && text.contains(" code ")
                    && text.contains(" gone ")
                    && text.contains(" link ")
            })
            .expect("styled table row should render");

        let em = span_for(row, "em");
        assert!(em.style.add_modifier.contains(Modifier::ITALIC), "{em:?}");

        let strong = span_for(row, "strong");
        assert!(
            strong.style.add_modifier.contains(Modifier::BOLD),
            "{strong:?}"
        );

        let code = span_for(row, "code");
        assert_eq!(code.style.bg, Some(inline_code_bg(&theme)), "{code:?}");
        assert_eq!(code.style.fg, Some(theme.warning.to_color()), "{code:?}");

        let strike = span_for(row, "gone");
        assert!(
            strike.style.add_modifier.contains(Modifier::CROSSED_OUT),
            "{strike:?}"
        );

        let link = span_for(row, "link");
        assert!(
            link.style.add_modifier.contains(Modifier::UNDERLINED),
            "{link:?}"
        );
        assert_eq!(link.style.fg, Some(theme.info.to_color()), "{link:?}");
    }

    #[test]
    fn render_markdown_truncates_long_styled_table_cells_without_breaking_borders() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| Name | Notes |\n| --- | --- |\n| AMF | **supercalifragilistic** `implementation` |",
            &theme,
            26,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();
        let row = rendered
            .lines
            .iter()
            .find(|line| rendered_line_text(line).contains("super"))
            .expect("long styled row should render");

        assert!(
            strings.iter().all(|line| display_width(line) <= 26),
            "{strings:#?}"
        );
        assert!(rendered_line_text(row).contains('…'), "{strings:#?}");

        let ellipsis = span_for(row, "…");
        assert!(
            ellipsis.style.add_modifier.contains(Modifier::BOLD),
            "{ellipsis:?}"
        );
    }

    #[test]
    fn render_markdown_truncates_wide_table_cells_to_column_width() {
        let theme = Theme::default();
        let rendered = render_markdown(
            "| A | B |\n| --- | --- |\n| 表表表表表表表表表表 | narrow |",
            &theme,
            24,
            None,
        );
        let strings = rendered
            .lines
            .iter()
            .map(rendered_line_text)
            .collect::<Vec<_>>();

        assert!(
            strings.iter().all(|line| display_width(line) <= 24),
            "{strings:#?}"
        );
        assert!(
            strings.iter().any(|line| line.contains('…')),
            "{strings:#?}"
        );
    }

    /// Render with a 40-cell reading column in a 120-cell pane (margin 40).
    fn column_text(markdown: &str) -> Vec<String> {
        render_markdown_column(markdown, &Theme::default(), 120, 40, None, None)
            .lines
            .iter()
            .map(rendered_line_text)
            .collect()
    }

    fn leading_spaces(line: &str) -> usize {
        line.len() - line.trim_start_matches(' ').len()
    }

    #[test]
    fn render_markdown_column_pads_short_paragraph_by_margin() {
        assert_eq!(
            column_text("Short text."),
            vec![format!("{}Short text.", " ".repeat(40))]
        );
    }

    #[test]
    fn render_markdown_column_shifts_wide_blocks_left_within_full_width() {
        let wide = "x".repeat(80);
        let table = format!("| A |\n| --- |\n| {wide} |");
        let code = format!("```text\n{wide}\n```");

        for markdown in [table, code] {
            let lines = column_text(&markdown);
            let widest = lines.iter().map(|line| display_width(line)).max().unwrap();
            let pad = leading_spaces(&lines[0]);

            assert!(pad > 0 && pad < 40, "pad {pad}: {lines:#?}");
            assert!(widest <= 120, "widest {widest}: {lines:#?}");
            assert!(lines.iter().all(|line| leading_spaces(line) == pad));
            assert!(lines.iter().any(|line| line.contains(&wide)), "{lines:#?}");
        }
    }

    #[test]
    fn render_markdown_column_keeps_prefixes_after_padding() {
        let margin = " ".repeat(40);

        assert_eq!(column_text("- item"), vec![format!("{margin}• item")]);
        assert_eq!(column_text("> quoted"), vec![format!("{margin}│ quoted")]);
    }

    #[test]
    fn render_markdown_column_leaves_separator_lines_empty() {
        let rendered = render_markdown_column(
            "First.\n\nSecond.\n\n```text\ncode\n```",
            &Theme::default(),
            120,
            40,
            None,
            None,
        );
        let blank = rendered
            .lines
            .iter()
            .filter(|line| rendered_line_text(line).trim().is_empty())
            .collect::<Vec<_>>();

        assert_eq!(blank.len(), 2, "{:#?}", rendered.lines);
        assert!(blank.iter().all(|line| line.spans.is_empty()), "{blank:#?}");
    }

    #[test]
    fn center_from_pads_only_non_empty_lines_from_start() {
        let theme = Theme::default();
        let mut renderer = MarkdownRenderer::new(&theme, 40, None);
        renderer.full_width = 120;
        renderer.margin = 40;
        renderer.lines = vec![Line::from("before"), Line::from("text"), Line::raw("")];

        renderer.center_from(1);

        assert_eq!(rendered_line_text(&renderer.lines[0]), "before");
        assert_eq!(leading_spaces(&rendered_line_text(&renderer.lines[1])), 40);
        assert!(renderer.lines[2].spans.is_empty());
    }

    #[test]
    fn render_markdown_separates_only_unruled_headings_from_their_section() {
        let theme = Theme::default();
        for (markdown, gap) in [
            ("# T\n\nBody", false),
            ("## T\n\n- item", false),
            ("### T\n\n- item", true),
            ("### T\n\n```text\ncode\n```", true),
            ("#### T\n\n| A |\n| --- |\n| b |", true),
        ] {
            let lines = render_markdown(markdown, &theme, 48, None).lines;
            assert_eq!(
                lines.iter().any(|line| line.spans.is_empty()),
                gap,
                "{markdown:?}: {lines:#?}"
            );
        }
    }

    #[test]
    fn inline_code_bg_avoids_named_selection_colors() {
        // Both bundled themes with a named text color, so neither can be mixed.
        let default = Theme::load(&crate::theme::ThemeName::Default);
        assert_eq!(inline_code_bg(&default), default.effective_header_bg());

        let amf = Theme::load(&crate::theme::ThemeName::Amf);
        assert_eq!(inline_code_bg(&amf), amf.selection.to_color());
    }

    fn rendered_line_text(line: &Line<'static>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
    }

    fn span_for<'a>(line: &'a Line<'static>, text: &str) -> &'a Span<'static> {
        line.spans
            .iter()
            .find(|span| span.content.as_ref() == text)
            .unwrap_or_else(|| panic!("missing span {text:?} in {line:?}"))
    }
}
