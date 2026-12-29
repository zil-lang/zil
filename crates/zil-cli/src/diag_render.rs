//! Human-readable (`rustc`-style) and short single-line diagnostic rendering for `zil`.
//!
//! Operates lazily on diagnostics and warnings only, with zero source I/O on clean
//! builds and zero external dependencies.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::IsTerminal;
use std::sync::Arc;
use zil_base::{
    Diagnostic, DiagnosticEdit, DiagnosticRelatedLocation, DiagnosticSuggestion, FileId, Span,
};
use zil_driver::{CompactJsonOptions, CompileReport, render_compact_json};

const MAX_CONTENT_WIDTH: usize = 100;
const MAX_INLINE_MULTILINE_SPAN: usize = 4;

// ANSI SGR sequences (emitted only when color is enabled).
const ANSI_RESET: &str = "\x1b[0m";
const ANSI_BOLD: &str = "\x1b[1m";
const ANSI_BOLD_RED: &str = "\x1b[1;31m";
const ANSI_BOLD_YELLOW: &str = "\x1b[1;33m";
const ANSI_BOLD_BLUE: &str = "\x1b[1;34m";
const ANSI_BOLD_CYAN: &str = "\x1b[1;36m";
const ANSI_BOLD_GREEN: &str = "\x1b[1;32m";

/// Output format for compiler diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiagnosticFormat {
    #[default]
    Human,
    Short,
    Json,
    CompactJson,
}

impl DiagnosticFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "human" => Some(Self::Human),
            "short" => Some(Self::Short),
            "json" => Some(Self::Json),
            "compact-json" => Some(Self::CompactJson),
            _ => None,
        }
    }

    pub const fn is_json(self) -> bool {
        matches!(self, Self::Json | Self::CompactJson)
    }
}

/// Terminal color selection policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorChoice {
    #[default]
    Auto,
    Always,
    Never,
}

impl ColorChoice {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    /// Resolves effective color enablement using `NO_COLOR`, `CLICOLOR_FORCE`,
    /// and whether `stderr` is attached to an interactive terminal.
    pub fn resolve(self) -> bool {
        let is_tty = std::io::stderr().is_terminal();
        let no_color = std::env::var("NO_COLOR").ok();
        let clicolor_force = std::env::var("CLICOLOR_FORCE").ok();
        self.resolve_with(is_tty, no_color.as_deref(), clicolor_force.as_deref())
    }

    /// Pure deterministic color resolution helper.
    pub fn resolve_with(
        self,
        is_terminal: bool,
        no_color: Option<&str>,
        clicolor_force: Option<&str>,
    ) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => {
                if no_color.is_some_and(|v| !v.is_empty()) {
                    return false;
                }
                if clicolor_force.is_some_and(|v| !v.is_empty() && v != "0") {
                    return true;
                }
                is_terminal
            }
        }
    }
}

/// Configuration for diagnostic rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderOptions {
    pub format: DiagnosticFormat,
    pub color: bool,
    pub max_diagnostics: Option<usize>,
    pub context_lines: usize,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            format: DiagnosticFormat::Human,
            color: false,
            max_diagnostics: None,
            context_lines: 1,
        }
    }
}

/// Renders all errors and warnings in a [`CompileReport`].
///
/// Performs zero source file I/O when `report.diagnostics` and `report.warnings`
/// are both empty.
pub fn render_report(report: &CompileReport, options: &RenderOptions) -> String {
    match options.format {
        DiagnosticFormat::Json => report.to_json(),
        DiagnosticFormat::CompactJson => render_compact_json(
            report,
            &CompactJsonOptions {
                max_diagnostics: options.max_diagnostics,
                context_lines: options.context_lines,
                is_partial: false,
            },
            None,
        ),
        DiagnosticFormat::Human | DiagnosticFormat::Short => {
            if report.diagnostics.is_empty() && report.warnings.is_empty() {
                return String::new();
            }
            render_items(
                &report.diagnostics,
                &report.warnings,
                &report.source_files,
                &report.source_snapshots,
                options,
            )
        }
    }
}

/// Renders a standalone slice of diagnostics (for project manifest/lock or CLI errors).
pub fn render_diagnostics(
    diagnostics: &[Diagnostic],
    source_files: &BTreeMap<FileId, String>,
    options: &RenderOptions,
) -> String {
    if diagnostics.is_empty() {
        return String::new();
    }
    let empty_snapshots = BTreeMap::new();
    render_items(diagnostics, &[], source_files, &empty_snapshots, options)
}

#[derive(Clone, Copy)]
struct OrderedDiag<'a> {
    diag: &'a Diagnostic,
    is_warning: bool,
    original_index: usize,
}

fn collect_ordered<'a>(
    diagnostics: &'a [Diagnostic],
    warnings: &'a [Diagnostic],
) -> (Vec<OrderedDiag<'a>>, usize, usize) {
    let mut items = Vec::with_capacity(diagnostics.len() + warnings.len());
    let mut error_count = 0usize;
    let mut warning_count = 0usize;
    for (idx, d) in diagnostics.iter().enumerate() {
        let warn = d.is_warning();
        if warn {
            warning_count += 1;
        } else {
            error_count += 1;
        }
        items.push(OrderedDiag {
            diag: d,
            is_warning: warn,
            original_index: idx,
        });
    }
    let offset = diagnostics.len();
    for (idx, w) in warnings.iter().enumerate() {
        warning_count += 1;
        items.push(OrderedDiag {
            diag: w,
            is_warning: true,
            original_index: offset + idx,
        });
    }

    // Aggregate cleanly: errors before warnings, grouped by first-seen source file,
    // and sorted by source span within each file.
    let mut file_rank: HashMap<FileId, usize> = HashMap::new();
    let mut next_rank = 0usize;
    for item in &items {
        if !item.is_warning
            && let Some(span) = item.diag.span
            && !file_rank.contains_key(&span.file)
        {
            file_rank.insert(span.file, next_rank);
            next_rank += 1;
        }
    }
    for item in &items {
        if let Some(span) = item.diag.span
            && !file_rank.contains_key(&span.file)
        {
            file_rank.insert(span.file, next_rank);
            next_rank += 1;
        }
    }

    items.sort_by_key(|item| {
        let loc_key = match item.diag.span {
            Some(span) => (
                0u8,
                *file_rank.get(&span.file).unwrap_or(&usize::MAX),
                span.start,
                span.end,
            ),
            None => (1u8, usize::MAX, usize::MAX, usize::MAX),
        };
        (item.is_warning, loc_key, item.original_index)
    });

    (items, error_count, warning_count)
}

fn render_items(
    diagnostics: &[Diagnostic],
    warnings: &[Diagnostic],
    source_files: &BTreeMap<FileId, String>,
    source_snapshots: &BTreeMap<FileId, Arc<str>>,
    options: &RenderOptions,
) -> String {
    let (items, error_count, warning_count) = collect_ordered(diagnostics, warnings);
    if items.is_empty() {
        return String::new();
    }

    let limit = options
        .max_diagnostics
        .map_or(items.len(), |max| max.min(items.len()));
    let omitted = items.len().saturating_sub(limit);
    let mut cache = SourceCache::new(source_files, source_snapshots);
    let mut out = String::new();

    match options.format {
        DiagnosticFormat::Short => {
            for item in &items[..limit] {
                render_short_one(&mut out, item.diag, item.is_warning, &mut cache, options);
            }
            if omitted > 0 {
                let word = if omitted == 1 {
                    "diagnostic"
                } else {
                    "diagnostics"
                };
                let _ = writeln!(
                    out,
                    "... and {omitted} more {word} omitted (pass --max-diagnostics to adjust)"
                );
            }
        }
        DiagnosticFormat::Human | DiagnosticFormat::Json | DiagnosticFormat::CompactJson => {
            for (i, item) in items[..limit].iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                render_human_one(&mut out, item.diag, item.is_warning, &mut cache, options);
            }
            if omitted > 0 {
                if limit > 0 {
                    out.push('\n');
                }
                let word = if omitted == 1 {
                    "diagnostic"
                } else {
                    "diagnostics"
                };
                if options.color {
                    let _ = writeln!(
                        out,
                        "{ANSI_BOLD_BLUE}...{ANSI_RESET} and {omitted} more {word} omitted (pass --max-diagnostics to adjust)"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "... and {omitted} more {word} omitted (pass --max-diagnostics to adjust)"
                    );
                }
            }
            if limit > 0 || omitted > 0 {
                out.push('\n');
            }
            render_footer(&mut out, error_count, warning_count, options.color);
        }
    }

    out
}

fn render_footer(out: &mut String, error_count: usize, warning_count: usize, color: bool) {
    if error_count > 0 {
        let err_word = if error_count == 1 { "error" } else { "errors" };
        if color {
            let _ = write!(out, "{ANSI_BOLD_RED}error{ANSI_RESET}{ANSI_BOLD}: ");
        } else {
            out.push_str("error: ");
        }
        let _ = write!(out, "aborting due to {error_count} previous {err_word}");
        if warning_count > 0 {
            let warn_word = if warning_count == 1 {
                "warning"
            } else {
                "warnings"
            };
            let _ = write!(out, "; {warning_count} {warn_word} emitted");
        }
        if color {
            out.push_str(ANSI_RESET);
        }
        out.push('\n');
    } else if warning_count > 0 {
        let warn_word = if warning_count == 1 {
            "warning"
        } else {
            "warnings"
        };
        if color {
            let _ = writeln!(
                out,
                "{ANSI_BOLD_YELLOW}warning{ANSI_RESET}{ANSI_BOLD}: {warning_count} {warn_word} emitted{ANSI_RESET}"
            );
        } else {
            let _ = writeln!(out, "warning: {warning_count} {warn_word} emitted");
        }
    }
}

fn render_short_one(
    out: &mut String,
    diag: &Diagnostic,
    is_warning: bool,
    cache: &mut SourceCache<'_>,
    options: &RenderOptions,
) {
    if let Some(span) = diag.span {
        if let Some((path, line, col)) = cache.resolve_line_col(span) {
            let _ = write!(out, "{path}:{line}:{col}: ");
        } else if let Some(path) = cache.path_for(span.file) {
            let _ = write!(out, "{path}: ");
        }
    }
    write_severity_header(out, diag, is_warning, options.color);
    out.push('\n');
}

fn write_severity_header(out: &mut String, diag: &Diagnostic, is_warning: bool, color: bool) {
    let label = if is_warning { "warning" } else { "error" };
    let sev_ansi = if is_warning {
        ANSI_BOLD_YELLOW
    } else {
        ANSI_BOLD_RED
    };
    if color {
        out.push_str(sev_ansi);
    }
    out.push_str(label);
    if !diag.code.is_empty() {
        out.push('[');
        out.push_str(&diag.code);
        out.push(']');
    }
    if color {
        out.push_str(ANSI_RESET);
        out.push_str(ANSI_BOLD);
    }
    out.push_str(": ");
    out.push_str(&diag.message);
    if color {
        out.push_str(ANSI_RESET);
    }
}

// ---------------------------------------------------------------------------
// Lazy source file cache and line indexing
// ---------------------------------------------------------------------------

struct LoadedSource {
    path: String,
    text: String,
    line_starts: Vec<usize>,
}

impl LoadedSource {
    fn new(path: String, text: String) -> Self {
        let mut line_starts = vec![0];
        for (idx, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self {
            path,
            text,
            line_starts,
        }
    }

    fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Last line index that holds actual file content (excluding an empty
    /// synthetic line after a trailing `\n`).
    fn last_content_line(&self) -> usize {
        if self.text.ends_with('\n') && self.line_starts.len() > 1 {
            self.line_starts.len() - 2
        } else {
            self.line_starts.len().saturating_sub(1)
        }
    }

    fn is_valid_span(&self, span: Span) -> bool {
        span.start <= span.end
            && span.end <= self.text.len()
            && self.text.is_char_boundary(span.start)
            && self.text.is_char_boundary(span.end)
    }

    /// Returns `(line_start_byte, content_end_byte)` with trailing `\n` and `\r` stripped.
    fn line_byte_range(&self, line_idx: usize) -> (usize, usize) {
        let start = self.line_starts[line_idx];
        let mut end = if line_idx + 1 < self.line_starts.len() {
            self.line_starts[line_idx + 1]
        } else {
            self.text.len()
        };
        if end > start && self.text.as_bytes()[end - 1] == b'\n' {
            end -= 1;
        }
        if end > start && self.text.as_bytes()[end - 1] == b'\r' {
            end -= 1;
        }
        (start, end)
    }

    fn line_str(&self, line_idx: usize) -> &str {
        let (start, end) = self.line_byte_range(line_idx);
        &self.text[start..end]
    }

    /// Resolves a byte offset to 0-based line index and 1-based UTF-8 char column.
    fn line_idx_and_col(&self, byte_offset: usize) -> Option<(usize, usize)> {
        if byte_offset > self.text.len() || !self.text.is_char_boundary(byte_offset) {
            return None;
        }
        let line_idx = match self.line_starts.binary_search(&byte_offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let (line_start, content_end) = self.line_byte_range(line_idx);
        let clamped = byte_offset.min(content_end);
        let col = self.text[line_start..clamped].chars().count() + 1;
        Some((line_idx, col))
    }

    /// Resolves a validated span into `(start_line_idx, start_rel_byte, end_line_idx, end_rel_byte)`
    /// trimming a trailing newline at the span's end when spanning multiple lines.
    fn span_lines(&self, span: Span) -> Option<(usize, usize, usize, usize)> {
        if !self.is_valid_span(span) {
            return None;
        }
        let (start_line, _) = self.line_idx_and_col(span.start)?;
        let mut end_byte = span.end;
        if end_byte > span.start && self.text.as_bytes()[end_byte - 1] == b'\n' {
            end_byte -= 1;
            if end_byte > span.start && self.text.as_bytes()[end_byte - 1] == b'\r' {
                end_byte -= 1;
            }
        }
        let (end_line, _) = self.line_idx_and_col(end_byte)?;
        let (s_start, s_end) = self.line_byte_range(start_line);
        let (e_start, e_end) = self.line_byte_range(end_line);
        let start_rel = span.start.clamp(s_start, s_end) - s_start;
        let end_rel = end_byte.clamp(e_start, e_end) - e_start;
        Some((start_line, start_rel, end_line, end_rel))
    }
}

struct SourceCache<'a> {
    source_files: &'a BTreeMap<FileId, String>,
    source_snapshots: &'a BTreeMap<FileId, Arc<str>>,
    loaded: HashMap<FileId, Option<LoadedSource>>,
}

impl<'a> SourceCache<'a> {
    fn new(
        source_files: &'a BTreeMap<FileId, String>,
        source_snapshots: &'a BTreeMap<FileId, Arc<str>>,
    ) -> Self {
        Self {
            source_files,
            source_snapshots,
            loaded: HashMap::new(),
        }
    }

    fn path_for(&self, file: FileId) -> Option<&str> {
        self.source_files.get(&file).map(String::as_str)
    }

    /// Reads strictly from the immutable compile-time diagnostic snapshot.
    /// Never re-reads current disk contents.
    fn get(&mut self, file: FileId) -> Option<&LoadedSource> {
        if !self.loaded.contains_key(&file) {
            let loaded = self.source_snapshots.get(&file).map(|text| {
                let path = self
                    .source_files
                    .get(&file)
                    .cloned()
                    .unwrap_or_else(|| format!("<file-{}>", file.0));
                LoadedSource::new(path, text.as_ref().to_owned())
            });
            self.loaded.insert(file, loaded);
        }
        self.loaded.get(&file).and_then(Option::as_ref)
    }

    fn resolve_line_col(&mut self, span: Span) -> Option<(String, usize, usize)> {
        let src = self.get(span.file)?;
        if !src.is_valid_span(span) {
            return None;
        }
        let (line_idx, col) = src.line_idx_and_col(span.start)?;
        Some((src.path.clone(), line_idx + 1, col))
    }
}

// ---------------------------------------------------------------------------
// Zero-dependency Unicode display width, tab expansion & horizontal windowing
// ---------------------------------------------------------------------------

struct DisplayCluster {
    raw_start: usize,
    raw_end: usize,
    disp_start: usize,
    disp_end: usize,
    col_start: usize,
    col_end: usize,
}

struct ExpandedLine {
    display: String,
    clusters: Vec<DisplayCluster>,
    total_width: usize,
}

impl ExpandedLine {
    fn expand(raw: &str) -> Self {
        let mut display = String::with_capacity(raw.len());
        let mut clusters: Vec<DisplayCluster> = Vec::with_capacity(raw.len());
        let mut col = 0usize;
        let mut after_zwj = false;
        let mut in_ri_pair = false;
        let mut last_was_emoji = false;

        for (byte_idx, ch) in raw.char_indices() {
            let next_byte = byte_idx + ch.len_utf8();
            if ch == '\t' {
                after_zwj = false;
                in_ri_pair = false;
                last_was_emoji = false;
                let spaces = 4 - (col % 4);
                let disp_start = display.len();
                for _ in 0..spaces {
                    display.push(' ');
                }
                let disp_end = display.len();
                clusters.push(DisplayCluster {
                    raw_start: byte_idx,
                    raw_end: next_byte,
                    disp_start,
                    disp_end,
                    col_start: col,
                    col_end: col + spaces,
                });
                col += spaces;
                continue;
            }

            if ch == '\u{200D}' {
                push_combining(&mut display, &mut clusters, ch, byte_idx, next_byte, col);
                after_zwj = true;
                in_ri_pair = false;
                continue;
            }

            if after_zwj {
                after_zwj = false;
                let safe = sanitize_char(ch);
                push_combining(&mut display, &mut clusters, safe, byte_idx, next_byte, col);
                last_was_emoji = is_emoji_base(ch);
                in_ri_pair = false;
                continue;
            }

            if is_variation_selector(ch) {
                if let Some(prev) = clusters.last_mut() {
                    display.push(ch);
                    prev.raw_end = next_byte;
                    prev.disp_end = display.len();
                    if ch == '\u{FE0F}' && prev.col_end - prev.col_start == 1 && last_was_emoji {
                        prev.col_end += 1;
                        col += 1;
                    }
                } else {
                    push_combining(&mut display, &mut clusters, ch, byte_idx, next_byte, col);
                }
                in_ri_pair = false;
                continue;
            }

            if is_skin_tone_modifier(ch) {
                if last_was_emoji && !clusters.is_empty() {
                    push_combining(&mut display, &mut clusters, ch, byte_idx, next_byte, col);
                } else {
                    let disp_start = display.len();
                    display.push(ch);
                    let disp_end = display.len();
                    clusters.push(DisplayCluster {
                        raw_start: byte_idx,
                        raw_end: next_byte,
                        disp_start,
                        disp_end,
                        col_start: col,
                        col_end: col + 2,
                    });
                    col += 2;
                }
                in_ri_pair = false;
                continue;
            }

            if is_regional_indicator(ch) {
                if in_ri_pair && !clusters.is_empty() {
                    push_combining(&mut display, &mut clusters, ch, byte_idx, next_byte, col);
                    in_ri_pair = false;
                } else {
                    let disp_start = display.len();
                    display.push(ch);
                    let disp_end = display.len();
                    clusters.push(DisplayCluster {
                        raw_start: byte_idx,
                        raw_end: next_byte,
                        disp_start,
                        disp_end,
                        col_start: col,
                        col_end: col + 2,
                    });
                    col += 2;
                    in_ri_pair = true;
                }
                last_was_emoji = true;
                continue;
            }

            if is_zero_width(ch) {
                // Omit BOM from visual output while preserving byte range mapping.
                if ch != '\u{FEFF}' {
                    display.push(ch);
                }
                if let Some(prev) = clusters.last_mut() {
                    prev.raw_end = next_byte;
                    prev.disp_end = display.len();
                } else {
                    let pos = display.len();
                    clusters.push(DisplayCluster {
                        raw_start: byte_idx,
                        raw_end: next_byte,
                        disp_start: pos,
                        disp_end: pos,
                        col_start: col,
                        col_end: col,
                    });
                }
                in_ri_pair = false;
                continue;
            }

            in_ri_pair = false;
            if is_control_char(ch) {
                last_was_emoji = false;
                let disp_start = display.len();
                display.push('\u{FFFD}');
                let disp_end = display.len();
                clusters.push(DisplayCluster {
                    raw_start: byte_idx,
                    raw_end: next_byte,
                    disp_start,
                    disp_end,
                    col_start: col,
                    col_end: col + 1,
                });
                col += 1;
                continue;
            }

            let w = char_display_width(ch);
            last_was_emoji = is_emoji_base(ch);
            let disp_start = display.len();
            display.push(ch);
            let disp_end = display.len();
            clusters.push(DisplayCluster {
                raw_start: byte_idx,
                raw_end: next_byte,
                disp_start,
                disp_end,
                col_start: col,
                col_end: col + w,
            });
            col += w;
        }

        Self {
            display,
            clusters,
            total_width: col,
        }
    }

    fn byte_to_col(&self, byte_offset: usize, is_end: bool) -> usize {
        if byte_offset == 0 || self.clusters.is_empty() {
            return 0;
        }
        if !is_end {
            for c in &self.clusters {
                if byte_offset < c.raw_end {
                    return c.col_start;
                }
            }
            self.total_width
        } else {
            for c in &self.clusters {
                if byte_offset <= c.raw_start {
                    return c.col_start;
                }
                if byte_offset <= c.raw_end {
                    return c.col_end;
                }
            }
            self.total_width
        }
    }

    fn first_non_whitespace_col(&self, raw: &str) -> usize {
        let first_non_ws = raw
            .char_indices()
            .find(|&(_, ch)| !ch.is_whitespace())
            .map_or(raw.len(), |(idx, _)| idx);
        self.byte_to_col(first_non_ws, false)
    }

    /// Slices the line horizontally if it exceeds `max_width`, focusing on
    /// `focus` (`Some((col_start, col_end))`) so underlines remain aligned.
    fn window(&self, focus: Option<(usize, usize)>, max_width: usize) -> WindowedLine {
        if self.total_width <= max_width {
            return WindowedLine {
                text: self.display.clone(),
                prefix_width: 0,
                win_col_start: 0,
                win_col_end: self.total_width,
            };
        }

        let ellipsis = "...";
        let ellipsis_w = ellipsis.len();
        let (target_start, need_left, need_right) = match focus {
            None => (0usize, false, true),
            Some((f_start, f_end)) => {
                let f_end = f_end.max(f_start);
                if f_end <= max_width.saturating_sub(ellipsis_w) && f_start < 40 {
                    (0, false, true)
                } else if self.total_width.saturating_sub(f_start)
                    <= max_width.saturating_sub(ellipsis_w)
                    && self.total_width.saturating_sub(f_end) < 40
                {
                    (
                        self.total_width
                            .saturating_sub(max_width.saturating_sub(ellipsis_w)),
                        true,
                        false,
                    )
                } else {
                    let avail = max_width.saturating_sub(ellipsis_w * 2);
                    let span_w = f_end.saturating_sub(f_start).max(1);
                    let lead = if span_w < avail {
                        ((avail - span_w) / 2).min(30)
                    } else {
                        15
                    };
                    let mut ws = f_start.saturating_sub(lead);
                    let tentative_end = ws.saturating_add(avail);
                    if tentative_end >= self.total_width {
                        ws = self
                            .total_width
                            .saturating_sub(max_width.saturating_sub(ellipsis_w));
                        (ws, ws > 0, false)
                    } else {
                        (ws, ws > 0, true)
                    }
                }
            }
        };

        let prefix_w = if need_left { ellipsis_w } else { 0 };
        let suffix_budget = if need_right { ellipsis_w } else { 0 };
        let body_budget = max_width.saturating_sub(prefix_w + suffix_budget).max(1);

        let start_idx = self
            .clusters
            .iter()
            .position(|c| c.col_start >= target_start)
            .unwrap_or(self.clusters.len());
        let actual_col_start = self
            .clusters
            .get(start_idx)
            .map_or(self.total_width, |c| c.col_start);

        let mut end_idx = start_idx;
        let mut actual_col_end = actual_col_start;
        while end_idx < self.clusters.len() {
            let c = &self.clusters[end_idx];
            if c.col_end.saturating_sub(actual_col_start) > body_budget && end_idx > start_idx {
                break;
            }
            actual_col_end = c.col_end;
            end_idx += 1;
        }

        let has_left = actual_col_start > 0;
        let has_right = actual_col_end < self.total_width;

        let disp_start = self
            .clusters
            .get(start_idx)
            .map_or(self.display.len(), |c| c.disp_start);
        let disp_end = if end_idx > start_idx {
            self.clusters[end_idx - 1].disp_end
        } else {
            disp_start
        };

        let mut text = String::with_capacity(disp_end - disp_start + 6);
        if has_left {
            text.push_str(ellipsis);
        }
        text.push_str(&self.display[disp_start..disp_end]);
        if has_right {
            text.push_str(ellipsis);
        }

        WindowedLine {
            text,
            prefix_width: if has_left { ellipsis_w } else { 0 },
            win_col_start: actual_col_start,
            win_col_end: actual_col_end,
        }
    }
}

struct WindowedLine {
    text: String,
    prefix_width: usize,
    win_col_start: usize,
    win_col_end: usize,
}

impl WindowedLine {
    /// Maps an original display column interval `[col_start, col_end)` into
    /// rendered `(offset, width)` within this windowed line.
    fn map_span(&self, col_start: usize, col_end: usize) -> Option<(usize, usize)> {
        if col_start == col_end {
            // Point span (zero-width)
            if col_start < self.win_col_start || col_start > self.win_col_end {
                return None;
            }
            let offset = self.prefix_width + (col_start - self.win_col_start);
            return Some((offset, 1));
        }
        if col_end <= self.win_col_start || col_start >= self.win_col_end {
            return None;
        }
        let cs = col_start.clamp(self.win_col_start, self.win_col_end);
        let ce = col_end.clamp(self.win_col_start, self.win_col_end);
        let offset = self.prefix_width + (cs - self.win_col_start);
        let width = ce.saturating_sub(cs).max(1);
        Some((offset, width))
    }
}

fn push_combining(
    display: &mut String,
    clusters: &mut Vec<DisplayCluster>,
    ch: char,
    raw_start: usize,
    raw_end: usize,
    col: usize,
) {
    let disp_start = display.len();
    display.push(ch);
    let disp_end = display.len();
    if let Some(prev) = clusters.last_mut() {
        prev.raw_end = raw_end;
        prev.disp_end = disp_end;
    } else {
        clusters.push(DisplayCluster {
            raw_start,
            raw_end,
            disp_start,
            disp_end,
            col_start: col,
            col_end: col,
        });
    }
}

fn sanitize_char(ch: char) -> char {
    if is_control_char(ch) { '\u{FFFD}' } else { ch }
}

fn is_control_char(ch: char) -> bool {
    let u = ch as u32;
    u < 0x20 || u == 0x7F || (0x80..=0x9F).contains(&u)
}

fn is_variation_selector(ch: char) -> bool {
    let u = ch as u32;
    (0xFE00..=0xFE0F).contains(&u) || (0xE0100..=0xE01EF).contains(&u)
}

fn is_skin_tone_modifier(ch: char) -> bool {
    let u = ch as u32;
    (0x1F3FB..=0x1F3FF).contains(&u)
}

fn is_regional_indicator(ch: char) -> bool {
    let u = ch as u32;
    (0x1F1E6..=0x1F1FF).contains(&u)
}

fn is_zero_width(ch: char) -> bool {
    let u = ch as u32;
    matches!(
        u,
        0x00AD
            | 0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0711
            | 0x0730..=0x074A
            | 0x0900..=0x0902
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x1160..=0x11FF
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x20D0..=0x20FF
            | 0xD7B0..=0xD7FF
            | 0xFE20..=0xFE2F
            | 0xFEFF
    )
}

fn is_emoji_base(ch: char) -> bool {
    let u = ch as u32;
    matches!(
        u,
        0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x2199
            | 0x21A9..=0x21AA
            | 0x231A..=0x231B
            | 0x2328
            | 0x23CF
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x24C2
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FE
            | 0x2600..=0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1FAFF
    )
}

fn char_display_width(ch: char) -> usize {
    let u = ch as u32;
    if is_wide_codepoint(u) { 2 } else { 1 }
}

fn is_wide_codepoint(u: u32) -> bool {
    matches!(
        u,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E
            | 0x3040..=0x3247
            | 0x3250..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x16FE0..=0x16FFF
            | 0x17000..=0x187FF
            | 0x18800..=0x18DFF
            | 0x1AFF0..=0x1B2FF
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F1E6..=0x1F1FF
            | 0x1F200..=0x1F2FF
            | 0x1F300..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F7E0..=0x1F7EB
            | 0x1F7F0
            | 0x1F900..=0x1F9FF
            | 0x1FA70..=0x1FAFF
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}

// ---------------------------------------------------------------------------
// Human-readable diagnostic renderer
// ---------------------------------------------------------------------------

struct SpanAnnotation {
    span: Span,
    is_primary: bool,
    label: Option<String>,
}

struct LineHighlight {
    col_start: usize,
    col_end: usize,
    is_primary: bool,
    label: Option<String>,
}

struct FileSnippetPlan {
    file_id: FileId,
    is_primary_file: bool,
    arrow_line: usize,
    arrow_col: usize,
    annotations: Vec<SpanAnnotation>,
    max_displayed_line: usize,
}

fn primary_inline_label(diag: &Diagnostic) -> Option<String> {
    let details = diag.details.as_deref()?;
    match (&details.expected_type, &details.found_type) {
        (Some(exp), Some(found)) => Some(format!("expected `{exp}`, found `{found}`")),
        (Some(exp), None) => Some(format!("expected `{exp}`")),
        (None, Some(found)) => Some(format!("found `{found}`")),
        (None, None) => None,
    }
}

fn format_ir_location(ir: zil_base::DiagnosticIrLocation) -> String {
    let mut point = format!("function {}", ir.function);
    if let Some(block) = ir.block {
        let _ = write!(point, ", block {block}");
    }
    if let Some(op) = ir.instruction {
        let _ = write!(point, ", instruction {op}");
    }
    point
}

fn related_label(rel: &DiagnosticRelatedLocation) -> String {
    match rel.ir {
        Some(ir) if rel.span.is_none() => format!(
            "{} ({}): {}",
            rel.role.as_str(),
            format_ir_location(ir),
            rel.message
        ),
        Some(ir) => format!("{} ({})", rel.message, format_ir_location(ir)),
        None => rel.message.clone(),
    }
}

fn render_human_one(
    out: &mut String,
    diag: &Diagnostic,
    is_warning: bool,
    cache: &mut SourceCache<'_>,
    options: &RenderOptions,
) {
    // 1. Header
    write_severity_header(out, diag, is_warning, options.color);
    out.push('\n');

    // 2. Partition primary + related spans into file snippet plans and fallbacks.
    let mut plans: Vec<FileSnippetPlan> = Vec::new();
    let mut primary_fallback_path: Option<String> = None;
    let mut fallback_related: Vec<String> = Vec::new();
    let mut primary_file: Option<FileId> = None;

    if let Some(span) = diag.span {
        primary_file = Some(span.file);
        let resolved = cache.get(span.file).and_then(|src| {
            src.span_lines(span).map(|sl| {
                (
                    src.line_idx_and_col(span.start),
                    sl,
                    src.last_content_line(),
                )
            })
        });
        if let Some((Some((start_line, start_col)), (_, _, end_line, _), last_real)) = resolved {
            let max_line = (end_line + options.context_lines).min(last_real.max(end_line)) + 1;
            plans.push(FileSnippetPlan {
                file_id: span.file,
                is_primary_file: true,
                arrow_line: start_line + 1,
                arrow_col: start_col,
                annotations: vec![SpanAnnotation {
                    span,
                    is_primary: true,
                    label: primary_inline_label(diag),
                }],
                max_displayed_line: max_line,
            });
        } else {
            let fallback = cache
                .path_for(span.file)
                .map_or_else(|| format!("file {}", span.file.0), ToOwned::to_owned);
            primary_fallback_path = Some(fallback);
        }
    }

    for rel in &diag.related {
        let Some(rspan) = rel.span else {
            fallback_related.push(format!(
                "{}: {}",
                rel.role.as_str(),
                match rel.ir {
                    Some(ir) => format!("[{}] {}", format_ir_location(ir), rel.message),
                    None => rel.message.clone(),
                }
            ));
            continue;
        };
        let resolved = cache.get(rspan.file).and_then(|src| {
            src.span_lines(rspan).map(|sl| {
                (
                    src.line_idx_and_col(rspan.start),
                    sl,
                    src.last_content_line(),
                )
            })
        });
        let Some((Some((start_line, start_col)), (_, _, end_line, _), last_real)) = resolved else {
            let path = cache
                .path_for(rspan.file)
                .map_or_else(|| format!("file {}", rspan.file.0), ToOwned::to_owned);
            fallback_related.push(format!(
                "{} ({path}): {}",
                rel.role.as_str(),
                related_label(rel)
            ));
            continue;
        };
        let max_line = (end_line + options.context_lines).min(last_real.max(end_line)) + 1;
        if let Some(existing) = plans.iter_mut().find(|p| p.file_id == rspan.file) {
            existing.max_displayed_line = existing.max_displayed_line.max(max_line);
            existing.annotations.push(SpanAnnotation {
                span: rspan,
                is_primary: false,
                label: Some(related_label(rel)),
            });
        } else {
            plans.push(FileSnippetPlan {
                file_id: rspan.file,
                is_primary_file: false,
                arrow_line: start_line + 1,
                arrow_col: start_col,
                annotations: vec![SpanAnnotation {
                    span: rspan,
                    is_primary: false,
                    label: Some(related_label(rel)),
                }],
                max_displayed_line: max_line,
            });
        }
    }

    // Check suggestion preview line numbers so gutter width aligns across the whole diagnostic.
    let suggestions: &[DiagnosticSuggestion] = diag
        .details
        .as_deref()
        .map_or(&[], |d| d.suggestions.as_slice());
    let mut suggestion_previews: Vec<Option<SuggestionPreview>> =
        Vec::with_capacity(suggestions.len());
    let mut max_line_num = 1usize;
    for p in &plans {
        max_line_num = max_line_num.max(p.max_displayed_line);
    }
    for s in suggestions {
        let preview = build_suggestion_preview(s, cache, primary_file);
        if let Some(ref pv) = preview {
            max_line_num = max_line_num.max(pv.line_num);
        }
        suggestion_previews.push(preview);
    }

    let gutter_w = max_line_num.to_string().len().max(2);
    let pad = " ".repeat(gutter_w);

    // 3. Emit fallback primary location arrow when source couldn't be loaded or was stale.
    if let Some(path) = primary_fallback_path {
        write_arrow(out, &pad, "-->", &path, None, options.color);
    }

    // 4. Emit source snippets (primary file first, then cross-file related blocks).
    let had_snippets = !plans.is_empty();
    for plan in &plans {
        if let Some(src) = cache.get(plan.file_id) {
            let arrow = if plan.is_primary_file { "-->" } else { ":::" };
            write_arrow(
                out,
                &pad,
                arrow,
                &src.path,
                Some((plan.arrow_line, plan.arrow_col)),
                options.color,
            );
            render_file_snippet(
                out,
                src,
                &plan.annotations,
                gutter_w,
                &pad,
                is_warning,
                options,
            );
        }
    }

    let has_tail =
        !fallback_related.is_empty() || !diag.notes.is_empty() || !suggestions.is_empty();
    if had_snippets && has_tail {
        write_gutter_empty(out, &pad, options.color);
    }

    // 5. Fallback related items (unlocated or missing source)
    for rel_text in &fallback_related {
        write_tagged_note(out, &pad, "note", rel_text, options.color);
    }

    // 6. Notes
    for note in &diag.notes {
        write_tagged_note(out, &pad, "note", note, options.color);
    }

    // 7. Suggestions (`= help:` + inline single-line replacement preview)
    for (suggestion, preview) in suggestions.iter().zip(suggestion_previews) {
        write_tagged_note(out, &pad, "help", &suggestion.message, options.color);
        if let Some(pv) = preview {
            render_suggestion_preview(out, &pv, gutter_w, &pad, options.color);
        }
    }
}

fn write_arrow(
    out: &mut String,
    pad: &str,
    arrow: &str,
    path: &str,
    loc: Option<(usize, usize)>,
    color: bool,
) {
    if color {
        let _ = write!(out, "{pad}{ANSI_BOLD_BLUE}{arrow}{ANSI_RESET} {path}");
    } else {
        let _ = write!(out, "{pad}{arrow} {path}");
    }
    if let Some((line, col)) = loc {
        let _ = write!(out, ":{line}:{col}");
    }
    out.push('\n');
}

fn write_gutter_empty(out: &mut String, pad: &str, color: bool) {
    if color {
        let _ = writeln!(out, "{pad} {ANSI_BOLD_BLUE}|{ANSI_RESET}");
    } else {
        let _ = writeln!(out, "{pad} |");
    }
}

fn write_tagged_note(out: &mut String, pad: &str, tag: &str, text: &str, color: bool) {
    let tag_ansi = if tag == "help" {
        ANSI_BOLD_GREEN
    } else {
        ANSI_BOLD_CYAN
    };
    let mut lines = text.split('\n');
    if let Some(first) = lines.next() {
        if color {
            let _ = writeln!(
                out,
                "{pad} {ANSI_BOLD_BLUE}={ANSI_RESET} {tag_ansi}{tag}{ANSI_RESET}: {first}"
            );
        } else {
            let _ = writeln!(out, "{pad} = {tag}: {first}");
        }
    }
    let cont_indent = " ".repeat(tag.len() + 4);
    for rest in lines {
        let _ = writeln!(out, "{pad} {cont_indent}{rest}");
    }
}

fn render_file_snippet(
    out: &mut String,
    src: &LoadedSource,
    annotations: &[SpanAnnotation],
    gutter_w: usize,
    pad: &str,
    is_warning: bool,
    options: &RenderOptions,
) {
    let last_real = src.last_content_line();
    let max_idx = src.line_count().saturating_sub(1);

    // Collect displayed line ranges and per-line highlight entries.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut highlights_by_line: BTreeMap<usize, Vec<LineHighlight>> = BTreeMap::new();

    for ann in annotations {
        let Some((s_line, s_rel, e_line, e_rel)) = src.span_lines(ann.span) else {
            continue;
        };
        let span_line_count = e_line.saturating_sub(s_line) + 1;
        if span_line_count == 1 {
            let raw = src.line_str(s_line);
            let exp = ExpandedLine::expand(raw);
            let col_start = exp.byte_to_col(s_rel, false);
            let col_end = exp.byte_to_col(e_rel, true);
            highlights_by_line
                .entry(s_line)
                .or_default()
                .push(LineHighlight {
                    col_start,
                    col_end,
                    is_primary: ann.is_primary,
                    label: ann.label.clone(),
                });
            let r_start = s_line.saturating_sub(options.context_lines);
            let r_end = s_line
                .saturating_add(options.context_lines)
                .min(last_real.max(s_line))
                .min(max_idx);
            ranges.push((r_start, r_end));
        } else if span_line_count <= MAX_INLINE_MULTILINE_SPAN {
            for line_idx in s_line..=e_line {
                let raw = src.line_str(line_idx);
                let exp = ExpandedLine::expand(raw);
                let (col_start, col_end, label) = if line_idx == s_line {
                    let cs = exp.byte_to_col(s_rel, false);
                    (cs, exp.total_width.max(cs), None)
                } else if line_idx == e_line {
                    let ce = exp.byte_to_col(e_rel, true);
                    let cs = if raw.trim().is_empty() {
                        0
                    } else {
                        exp.first_non_whitespace_col(raw).min(ce)
                    };
                    (cs, ce, ann.label.clone())
                } else if raw.trim().is_empty() {
                    (0, 0, None)
                } else {
                    let cs = exp.first_non_whitespace_col(raw);
                    (cs, exp.total_width.max(cs), None)
                };
                highlights_by_line
                    .entry(line_idx)
                    .or_default()
                    .push(LineHighlight {
                        col_start,
                        col_end,
                        is_primary: ann.is_primary,
                        label,
                    });
            }
            let r_start = s_line.saturating_sub(options.context_lines);
            let r_end = e_line
                .saturating_add(options.context_lines)
                .min(last_real.max(e_line))
                .min(max_idx);
            ranges.push((r_start, r_end));
        } else {
            // Multi-line span > 4 lines: show start line + `...` + end line cleanly.
            let raw_s = src.line_str(s_line);
            let exp_s = ExpandedLine::expand(raw_s);
            let cs_s = exp_s.byte_to_col(s_rel, false);
            let ce_s = exp_s.total_width.max(cs_s);
            highlights_by_line
                .entry(s_line)
                .or_default()
                .push(LineHighlight {
                    col_start: cs_s,
                    col_end: ce_s,
                    is_primary: ann.is_primary,
                    label: None,
                });

            let raw_e = src.line_str(e_line);
            let exp_e = ExpandedLine::expand(raw_e);
            let ce_e = exp_e.byte_to_col(e_rel, true);
            let cs_e = if raw_e.trim().is_empty() {
                0
            } else {
                exp_e.first_non_whitespace_col(raw_e).min(ce_e)
            };
            highlights_by_line
                .entry(e_line)
                .or_default()
                .push(LineHighlight {
                    col_start: cs_e,
                    col_end: ce_e,
                    is_primary: ann.is_primary,
                    label: ann.label.clone(),
                });

            let pre_start = s_line.saturating_sub(options.context_lines);
            ranges.push((pre_start, s_line));
            let post_end = e_line
                .saturating_add(options.context_lines)
                .min(last_real.max(e_line))
                .min(max_idx);
            ranges.push((e_line, post_end));
        }
    }

    // Merge overlapping or contiguous line ranges.
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut()
            && s <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e));
    }

    write_gutter_empty(out, pad, options.color);

    for (hunk_idx, (r_start, r_end)) in merged.iter().enumerate() {
        if hunk_idx > 0 {
            if options.color {
                let _ = writeln!(out, "{ANSI_BOLD_BLUE}...{ANSI_RESET}");
            } else {
                out.push_str("...\n");
            }
        }
        for line_idx in *r_start..=*r_end {
            let raw = src.line_str(line_idx);
            let expanded = ExpandedLine::expand(raw);
            let line_highlights = highlights_by_line.get_mut(&line_idx);

            // Pick focus span for horizontal windowing (primary highlight preferred).
            let focus = line_highlights.as_deref().and_then(|hs| {
                hs.iter()
                    .find(|h| h.is_primary)
                    .or_else(|| hs.first())
                    .map(|h| (h.col_start, h.col_end))
            });
            let windowed = expanded.window(focus, MAX_CONTENT_WIDTH);

            let line_num = line_idx + 1;
            if options.color {
                let _ = writeln!(
                    out,
                    "{ANSI_BOLD_BLUE}{line_num:>gutter_w$} |{ANSI_RESET} {}",
                    windowed.text
                );
            } else {
                let _ = writeln!(out, "{line_num:>gutter_w$} | {}", windowed.text);
            }

            if let Some(hs) = line_highlights {
                // Render primary underline immediately beneath the source line, then secondary.
                hs.sort_by_key(|h| (!h.is_primary, h.col_start, h.col_end));
                for h in hs.iter() {
                    let Some((offset, width)) = windowed.map_span(h.col_start, h.col_end) else {
                        continue;
                    };
                    let marker = if h.is_primary { '^' } else { '-' };
                    let marker_ansi = if h.is_primary {
                        if is_warning {
                            ANSI_BOLD_YELLOW
                        } else {
                            ANSI_BOLD_RED
                        }
                    } else {
                        ANSI_BOLD_BLUE
                    };
                    let spaces = " ".repeat(offset);
                    let carets = std::iter::repeat_n(marker, width).collect::<String>();
                    if options.color {
                        let _ = write!(
                            out,
                            "{pad} {ANSI_BOLD_BLUE}|{ANSI_RESET} {spaces}{marker_ansi}{carets}"
                        );
                        if let Some(label) = &h.label
                            && !label.is_empty()
                        {
                            let _ = write!(out, " {label}");
                        }
                        let _ = writeln!(out, "{ANSI_RESET}");
                    } else {
                        let _ = write!(out, "{pad} | {spaces}{carets}");
                        if let Some(label) = &h.label
                            && !label.is_empty()
                        {
                            let _ = write!(out, " {label}");
                        }
                        out.push('\n');
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Single-line structured suggestion preview
// ---------------------------------------------------------------------------

enum PreviewKind {
    Patched {
        patched_line: String,
        markers: Vec<(usize, usize, char)>,
    },
    DeletionDiff {
        orig_line: String,
        patched_line: String,
        focus_orig: (usize, usize),
    },
}

struct SuggestionPreview {
    other_file_path: Option<String>,
    line_num: usize,
    kind: PreviewKind,
}

fn build_suggestion_preview(
    suggestion: &DiagnosticSuggestion,
    cache: &mut SourceCache<'_>,
    primary_file: Option<FileId>,
) -> Option<SuggestionPreview> {
    if suggestion.edits.is_empty() {
        return None;
    }
    let file = suggestion.edits[0].span.file;
    if suggestion.edits.iter().any(|e| e.span.file != file) {
        return None;
    }
    let src = cache.get(file)?;

    // Validate all edits against the loaded source and ensure single-line non-overlapping edits.
    let mut sorted: Vec<&DiagnosticEdit> = suggestion.edits.iter().collect();
    for edit in &sorted {
        if !src.is_valid_span(edit.span) {
            return None;
        }
        if edit.replacement.contains('\n') || edit.replacement.contains('\r') {
            return None;
        }
        if let Some(expected) = &edit.expected_text
            && &src.text[edit.span.start..edit.span.end] != expected.as_str()
        {
            return None;
        }
    }
    sorted.sort_by_key(|e| (e.span.start, e.span.end));
    for pair in sorted.windows(2) {
        if pair[0].span.end > pair[1].span.start {
            return None;
        }
    }

    let (line_idx, _) = src.line_idx_and_col(sorted[0].span.start)?;
    let (line_start, content_end) = src.line_byte_range(line_idx);
    for edit in &sorted {
        if edit.span.start < line_start || edit.span.end > content_end {
            return None;
        }
    }

    let orig_line = &src.text[line_start..content_end];
    let mut patched = String::with_capacity(orig_line.len() + 16);
    let mut cursor = 0usize;
    let mut markers: Vec<(usize, usize, char)> = Vec::with_capacity(sorted.len());
    let mut all_pure_deletions = true;
    let mut first_orig_start = usize::MAX;
    let mut last_orig_end = 0usize;

    for edit in &sorted {
        let rel_start = edit.span.start - line_start;
        let rel_end = edit.span.end - line_start;
        first_orig_start = first_orig_start.min(rel_start);
        last_orig_end = last_orig_end.max(rel_end);

        patched.push_str(&orig_line[cursor..rel_start]);
        let p_start = patched.len();
        patched.push_str(&edit.replacement);
        let p_end = patched.len();

        let orig_len = rel_end - rel_start;
        let rep_len = edit.replacement.len();
        if rep_len > 0 {
            all_pure_deletions = false;
            let ch = if orig_len == 0 { '+' } else { '~' };
            markers.push((p_start, p_end, ch));
        } else if orig_len > 0 {
            markers.push((p_start, p_start, '-'));
        }
        cursor = rel_end;
    }
    patched.push_str(&orig_line[cursor..]);

    let other_file_path = if primary_file != Some(file) {
        Some(src.path.clone())
    } else {
        None
    };

    let kind = if all_pure_deletions && last_orig_end > first_orig_start {
        PreviewKind::DeletionDiff {
            orig_line: orig_line.to_owned(),
            patched_line: patched,
            focus_orig: (first_orig_start, last_orig_end),
        }
    } else {
        PreviewKind::Patched {
            patched_line: patched,
            markers,
        }
    };

    Some(SuggestionPreview {
        other_file_path,
        line_num: line_idx + 1,
        kind,
    })
}

fn render_suggestion_preview(
    out: &mut String,
    preview: &SuggestionPreview,
    gutter_w: usize,
    pad: &str,
    color: bool,
) {
    if let Some(path) = &preview.other_file_path {
        if color {
            let _ = writeln!(
                out,
                "{pad}{ANSI_BOLD_BLUE}:::{ANSI_RESET} {path}:{}",
                preview.line_num
            );
        } else {
            let _ = writeln!(out, "{pad}::: {path}:{}", preview.line_num);
        }
    }
    write_gutter_empty(out, pad, color);
    let line_num = preview.line_num;
    match &preview.kind {
        PreviewKind::DeletionDiff {
            orig_line,
            patched_line,
            focus_orig,
        } => {
            let exp_orig = ExpandedLine::expand(orig_line);
            let f_start = exp_orig.byte_to_col(focus_orig.0, false);
            let f_end = exp_orig.byte_to_col(focus_orig.1, true);
            let win_orig = exp_orig.window(Some((f_start, f_end)), MAX_CONTENT_WIDTH);
            let exp_patched = ExpandedLine::expand(patched_line);
            let win_patched = exp_patched.window(Some((f_start, f_start)), MAX_CONTENT_WIDTH);
            if color {
                let _ = writeln!(
                    out,
                    "{ANSI_BOLD_BLUE}{line_num:>gutter_w$}{ANSI_RESET} {ANSI_BOLD_RED}-{ANSI_RESET} {}",
                    win_orig.text
                );
                let _ = writeln!(
                    out,
                    "{ANSI_BOLD_BLUE}{line_num:>gutter_w$}{ANSI_RESET} {ANSI_BOLD_GREEN}+{ANSI_RESET} {}",
                    win_patched.text
                );
            } else {
                let _ = writeln!(out, "{line_num:>gutter_w$} - {}", win_orig.text);
                let _ = writeln!(out, "{line_num:>gutter_w$} + {}", win_patched.text);
            }
        }
        PreviewKind::Patched {
            patched_line,
            markers,
        } => {
            let exp = ExpandedLine::expand(patched_line);
            let mut col_markers: Vec<(usize, usize, char)> = Vec::with_capacity(markers.len());
            let mut min_col = usize::MAX;
            let mut max_col = 0usize;
            for &(b_start, b_end, ch) in markers {
                let cs = exp.byte_to_col(b_start, false);
                let ce = exp.byte_to_col(b_end, true);
                min_col = min_col.min(cs);
                max_col = max_col.max(ce);
                col_markers.push((cs, ce, ch));
            }
            let focus = if min_col != usize::MAX {
                Some((min_col, max_col))
            } else {
                None
            };
            let windowed = exp.window(focus, MAX_CONTENT_WIDTH);
            if color {
                let _ = writeln!(
                    out,
                    "{ANSI_BOLD_BLUE}{line_num:>gutter_w$} |{ANSI_RESET} {}",
                    windowed.text
                );
            } else {
                let _ = writeln!(out, "{line_num:>gutter_w$} | {}", windowed.text);
            }

            // Build single marker row for all edits on the patched line.
            let mut row: Vec<char> = Vec::new();
            for (cs, ce, ch) in col_markers {
                if let Some((offset, width)) = windowed.map_span(cs, ce) {
                    let needed = offset + width;
                    if row.len() < needed {
                        row.resize(needed, ' ');
                    }
                    for slot in &mut row[offset..needed] {
                        *slot = ch;
                    }
                }
            }
            if !row.is_empty() {
                let marker_str: String = row.into_iter().collect();
                if color {
                    let trimmed = marker_str.trim_start_matches(' ');
                    let leading = &marker_str[..marker_str.len() - trimmed.len()];
                    let _ = writeln!(
                        out,
                        "{pad} {ANSI_BOLD_BLUE}|{ANSI_RESET} {leading}{ANSI_BOLD_GREEN}{trimmed}{ANSI_RESET}"
                    );
                } else {
                    let _ = writeln!(out, "{pad} | {marker_str}");
                }
            }
        }
    }
}
