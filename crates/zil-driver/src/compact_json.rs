//! LLM-native compact JSON diagnostic formatting (`--diagnostic-format compact-json`).
//!
//! Emits a concise, deterministic, self-contained JSON report containing only
//! referenced source files (with SHA-256 hashes), structured diagnostics with
//! byte offsets and line/column coordinates, bounded local context, and
//! machine-verifiable suggestions. Zero extra `Verify` calls and zero IDE
//! index construction.

use crate::CompileReport;
use crate::input_view::normalize_input_path;
use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use zil_base::{
    Diagnostic, DiagnosticEdit, DiagnosticIrLocation, DiagnosticOrigin, DiagnosticRelatedLocation,
    DiagnosticSuggestion, FileId, Fingerprint, ResultCategory, Span, SuggestionApplicability,
    json_string,
};

const COMPACT_JSON_SCHEMA_VERSION: u32 = 1;
const MAX_CONTEXT_LINE_CHARS: usize = 240;

/// Configuration for [`render_compact_json`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactJsonOptions {
    /// Optional cap on returned diagnostics (records `truncated: true` when exceeded).
    pub max_diagnostics: Option<usize>,
    /// Number of context lines around each primary/related span (default: 1).
    pub context_lines: usize,
    /// Marks the report as a partial/best-effort check when `true`.
    pub is_partial: bool,
}

impl Default for CompactJsonOptions {
    fn default() -> Self {
        Self {
            max_diagnostics: None,
            context_lines: 1,
            is_partial: false,
        }
    }
}

/// Renders a [`CompileReport`] into the compact LLM-native JSON schema.
pub fn render_compact_json(
    report: &CompileReport,
    options: &CompactJsonOptions,
    source_overrides: Option<&BTreeMap<PathBuf, String>>,
) -> String {
    let ordered = collect_and_dedup_diagnostics(report);
    let total_diagnostics = ordered.len();
    let returned_count = match options.max_diagnostics {
        Some(limit) => total_diagnostics.min(limit),
        None => total_diagnostics,
    };
    let returned = &ordered[..returned_count];
    let truncated = returned_count < total_diagnostics;

    let (check_completeness, ok) = completeness_and_ok(report, options.is_partial);

    let normalized_overrides: Option<BTreeMap<PathBuf, &str>> = source_overrides.map(|map| {
        let mut normalized = BTreeMap::new();
        for (path, text) in map {
            normalized.insert(normalize_input_path(path), text.as_str());
        }
        normalized
    });

    let mut file_table = FileTable::new(report, source_overrides, normalized_overrides.as_ref());
    for &(diag, _) in returned {
        if let Some(span) = diag.span {
            file_table.register(span.file);
        }
        for rel in &diag.related {
            if let Some(span) = rel.span {
                file_table.register(span.file);
            }
        }
        if let Some(details) = diag.details.as_deref() {
            for sug in &details.suggestions {
                for edit in &sug.edits {
                    file_table.register(edit.span.file);
                }
            }
        }
    }

    let mut out = String::with_capacity(512 + returned_count * 256);
    out.push('{');
    let _ = write!(out, "\"schema_version\":{COMPACT_JSON_SCHEMA_VERSION}");
    out.push_str(",\"status\":");
    out.push_str(&json_string(status_slug(report.status)));
    out.push_str(",\"phase\":");
    out.push_str(&json_string(report.phase.as_str()));
    out.push_str(",\"check_completeness\":");
    out.push_str(&json_string(check_completeness));
    let _ = write!(out, ",\"ok\":{ok}");
    let _ = write!(out, ",\"total_diagnostics\":{total_diagnostics}");
    let _ = write!(out, ",\"returned_diagnostics\":{returned_count}");
    let _ = write!(out, ",\"truncated\":{truncated}");

    out.push_str(",\"files\":[");
    for (idx, entry) in file_table.entries.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"id\":{},\"path\":", entry.compact_id);
        out.push_str(&json_string(&entry.path));
        out.push_str(",\"sha256\":");
        push_opt_json_str(&mut out, entry.sha256.as_deref());
        out.push('}');
    }
    out.push(']');

    out.push_str(",\"diagnostics\":[");
    for (idx, &(diag, is_warning)) in returned.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_diagnostic(
            &mut out,
            diag,
            is_warning,
            &file_table,
            options.context_lines,
        );
    }
    out.push_str("]}");
    out
}

fn status_slug(status: ResultCategory) -> &'static str {
    match status {
        ResultCategory::Success => "success",
        ResultCategory::SafeReject => "safe-reject",
        ResultCategory::Unsupported => "unsupported",
        ResultCategory::ResourceLimit => "resource-limit",
        ResultCategory::InfraError => "infra-error",
        ResultCategory::Cancelled => "cancelled",
    }
}

fn completeness_and_ok(report: &CompileReport, is_partial: bool) -> (&'static str, bool) {
    match report.status {
        ResultCategory::Cancelled => ("cancelled", false),
        ResultCategory::ResourceLimit => ("resource_limit", false),
        _ if is_partial => ("partial", false),
        ResultCategory::Success => ("complete", report.diagnostics.is_empty()),
        ResultCategory::SafeReject => ("complete", false),
        ResultCategory::Unsupported | ResultCategory::InfraError => ("incomplete", false),
    }
}

fn collect_and_dedup_diagnostics(report: &CompileReport) -> Vec<(&Diagnostic, bool)> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for diag in &report.diagnostics {
        if diag.is_warning() {
            warnings.push((diag, true));
        } else {
            errors.push((diag, false));
        }
    }
    for warn in &report.warnings {
        warnings.push((warn, true));
    }

    let mut deduped: Vec<(&Diagnostic, bool)> = Vec::with_capacity(errors.len() + warnings.len());
    let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
    for (diag, is_warning) in errors.into_iter().chain(warnings) {
        let hash = hash_diagnostic(diag, is_warning);
        let entry = buckets.entry(hash).or_default();
        let duplicate = entry
            .iter()
            .any(|&idx| deduped[idx].1 == is_warning && deduped[idx].0 == diag);
        if !duplicate {
            entry.push(deduped.len());
            deduped.push((diag, is_warning));
        }
    }
    deduped
}

fn hash_diagnostic(diag: &Diagnostic, is_warning: bool) -> u64 {
    let mut hasher = DefaultHasher::new();
    is_warning.hash(&mut hasher);
    diag.phase.hash(&mut hasher);
    diag.category.hash(&mut hasher);
    diag.code.hash(&mut hasher);
    diag.message.hash(&mut hasher);
    diag.span.hash(&mut hasher);
    diag.notes.hash(&mut hasher);
    diag.related.len().hash(&mut hasher);
    for rel in &diag.related {
        rel.role.as_str().hash(&mut hasher);
        rel.span.hash(&mut hasher);
        if let Some(ir) = rel.ir {
            ir.function.hash(&mut hasher);
            ir.block.hash(&mut hasher);
            ir.instruction.hash(&mut hasher);
        }
        rel.message.hash(&mut hasher);
    }
    if let Some(details) = diag.details.as_deref() {
        details.rule.hash(&mut hasher);
        details.reason.hash(&mut hasher);
        details
            .origin
            .map(DiagnosticOrigin::as_str)
            .hash(&mut hasher);
        details.expected_type.hash(&mut hasher);
        details.found_type.hash(&mut hasher);
        details.parameter_index.hash(&mut hasher);
        details.parameter_name.hash(&mut hasher);
        details.constraint_source.hash(&mut hasher);
        details.missing_items.hash(&mut hasher);
        details.suggestions.len().hash(&mut hasher);
        for sug in &details.suggestions {
            sug.id.hash(&mut hasher);
            sug.message.hash(&mut hasher);
            sug.applicability.as_str().hash(&mut hasher);
            for edit in &sug.edits {
                edit.span.hash(&mut hasher);
                edit.replacement.hash(&mut hasher);
                edit.expected_text.hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

fn derive_rule_slug(code: &str) -> String {
    let trimmed = code.trim();
    let stripped = trimmed
        .strip_prefix("E-")
        .or_else(|| trimmed.strip_prefix("W-"))
        .or_else(|| trimmed.strip_prefix("e-"))
        .or_else(|| trimmed.strip_prefix("w-"))
        .or_else(|| trimmed.strip_prefix("E_"))
        .or_else(|| trimmed.strip_prefix("W_"))
        .unwrap_or(trimmed);
    let mut slug = String::with_capacity(stripped.len());
    let mut prev_dash = true;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "unknown".to_owned()
    } else {
        slug
    }
}

struct LineBounds {
    start: usize,
    content_end: usize,
}

struct LineIndex {
    lines: Vec<LineBounds>,
    display_line_count: usize,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut lines = Vec::new();
        let mut start = 0usize;
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                let content_end = if idx > start && bytes[idx - 1] == b'\r' {
                    idx - 1
                } else {
                    idx
                };
                lines.push(LineBounds { start, content_end });
                start = idx + 1;
            }
        }
        let content_end = if bytes.len() > start && bytes[bytes.len() - 1] == b'\r' {
            bytes.len() - 1
        } else {
            bytes.len()
        };
        lines.push(LineBounds { start, content_end });

        let display_line_count = if text.is_empty() {
            0
        } else if text.ends_with('\n') {
            lines.len().saturating_sub(1)
        } else {
            lines.len()
        };

        Self {
            lines,
            display_line_count,
        }
    }

    fn line_col(&self, text: &str, clamped_offset: usize) -> (usize, usize) {
        let line_idx = self
            .lines
            .partition_point(|line| line.start <= clamped_offset)
            .saturating_sub(1);
        let bounds = &self.lines[line_idx];
        let col_end = clamped_offset.min(bounds.content_end);
        let col = text[bounds.start..col_end].chars().count() + 1;
        (line_idx + 1, col)
    }

    fn line_text<'a>(&self, text: &'a str, one_based_line: usize) -> &'a str {
        let bounds = &self.lines[one_based_line - 1];
        &text[bounds.start..bounds.content_end]
    }

    fn write_context(
        &self,
        out: &mut String,
        text: &str,
        start: (usize, usize),
        end: (usize, usize),
        context_lines: usize,
    ) {
        let (start_line, start_col) = start;
        let (end_line, end_col) = end;
        out.push('[');
        if self.display_line_count == 0 {
            out.push(']');
            return;
        }
        let effective_end = if end_line > start_line && end_col == 1 {
            end_line - 1
        } else {
            end_line
        };
        let anchor_start = start_line.clamp(1, self.display_line_count);
        let anchor_end = effective_end.clamp(anchor_start, self.display_line_count);
        let first = anchor_start.saturating_sub(context_lines).max(1);
        let last = anchor_end
            .saturating_add(context_lines)
            .min(self.display_line_count);
        let max_lines = context_lines.saturating_mul(2).saturating_add(16);
        let total = last - first + 1;

        let mut wrote_any = false;
        let mut emit_line = |ln: usize| {
            if wrote_any {
                out.push(',');
            }
            wrote_any = true;
            let raw_line = self.line_text(text, ln);
            let focus = if ln == anchor_start && ln == anchor_end {
                Some((start_col.max(1), end_col.max(start_col.max(1))))
            } else if ln == anchor_start {
                Some((start_col.max(1), start_col.saturating_add(24)))
            } else if ln == anchor_end {
                Some((1, end_col.max(1)))
            } else {
                None
            };
            let windowed = window_context_line(raw_line, focus);
            let _ = write!(out, "{{\"line\":{ln},\"text\":");
            out.push_str(&json_string(&windowed.text));
            if windowed.truncated {
                let _ = write!(
                    out,
                    ",\"truncated\":true,\"col_start\":{},\"col_end\":{},\"line_length\":{}",
                    windowed.col_start, windowed.col_end, windowed.line_length
                );
            }
            out.push('}');
        };

        if total <= max_lines {
            for ln in first..=last {
                emit_line(ln);
            }
        } else {
            let head = max_lines / 2;
            let tail = max_lines - head;
            for ln in first..first + head {
                emit_line(ln);
            }
            for ln in (last + 1 - tail)..=last {
                emit_line(ln);
            }
        }
        out.push(']');
    }
}

struct WindowedLine<'a> {
    text: Cow<'a, str>,
    truncated: bool,
    /// 1-based inclusive character column of the first raw character shown (excluding any leading `...`).
    col_start: usize,
    /// 1-based inclusive character column of the last raw character shown (excluding any trailing `...`).
    col_end: usize,
    /// Total character count of the original raw line.
    line_length: usize,
}

fn window_context_line(line: &str, focus: Option<(usize, usize)>) -> WindowedLine<'_> {
    let char_offsets: Vec<usize> = line.char_indices().map(|(idx, _)| idx).collect();
    let total_chars = char_offsets.len();
    if total_chars <= MAX_CONTEXT_LINE_CHARS {
        return WindowedLine {
            text: Cow::Borrowed(line),
            truncated: false,
            col_start: 1,
            col_end: total_chars,
            line_length: total_chars,
        };
    }

    // Reserve up to 6 characters for leading/trailing "..." markers while guaranteeing
    // the error focus range stays inside the visible window.
    let (focus_start0, focus_end0) = match focus {
        Some((sc, ec)) => {
            let s0 = sc.saturating_sub(1).min(total_chars.saturating_sub(1));
            let e0 = ec.saturating_sub(1).max(s0).min(total_chars);
            (s0, e0)
        }
        None => (0, 0),
    };

    let base_budget = MAX_CONTEXT_LINE_CHARS.saturating_sub(6).max(16);
    let focus_len = focus_end0.saturating_sub(focus_start0).max(1);
    let mut win_start0 = if focus_len >= base_budget {
        focus_start0
    } else {
        let mid = focus_start0 + focus_len / 2;
        mid.saturating_sub(base_budget / 2)
    };
    if focus_start0 < win_start0 {
        win_start0 = focus_start0;
    }
    let trunc_left = win_start0 > 0;
    let one_side_budget = MAX_CONTEXT_LINE_CHARS.saturating_sub(3).max(16);
    let mut win_end0 = if !trunc_left {
        one_side_budget.min(total_chars)
    } else if win_start0 + one_side_budget >= total_chars {
        win_start0 = total_chars.saturating_sub(one_side_budget);
        total_chars
    } else {
        (win_start0 + base_budget).min(total_chars)
    };
    if focus_start0 < win_start0 {
        win_start0 = focus_start0;
        win_end0 = (win_start0 + base_budget).min(total_chars);
    }
    let trunc_left = win_start0 > 0;
    let trunc_right = win_end0 < total_chars;

    let byte_start = char_offsets[win_start0];
    let byte_end = if win_end0 < total_chars {
        char_offsets[win_end0]
    } else {
        line.len()
    };

    let mut out = String::with_capacity((byte_end - byte_start) + 6);
    if trunc_left {
        out.push_str("...");
    }
    out.push_str(&line[byte_start..byte_end]);
    if trunc_right {
        out.push_str("...");
    }

    WindowedLine {
        text: Cow::Owned(out),
        truncated: true,
        col_start: win_start0 + 1,
        col_end: win_end0,
        line_length: total_chars,
    }
}

fn floor_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx < text.len() && !text.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn clamp_span_offsets(text: &str, span: Span) -> (usize, usize) {
    let start = floor_char_boundary(text, span.start);
    let end = if span.end <= span.start {
        start
    } else {
        ceil_char_boundary(text, span.end).max(start)
    };
    (start, end)
}

struct LoadedFile {
    compact_id: usize,
    path: String,
    sha256: Option<String>,
    text: Option<String>,
    line_index: Option<LineIndex>,
    from_trusted_snapshot: bool,
}

struct FileTable<'a> {
    report: &'a CompileReport,
    source_overrides: Option<&'a BTreeMap<PathBuf, String>>,
    normalized_overrides: Option<&'a BTreeMap<PathBuf, &'a str>>,
    by_raw_id: HashMap<FileId, usize>,
    entries: Vec<LoadedFile>,
}

impl<'a> FileTable<'a> {
    fn new(
        report: &'a CompileReport,
        source_overrides: Option<&'a BTreeMap<PathBuf, String>>,
        normalized_overrides: Option<&'a BTreeMap<PathBuf, &'a str>>,
    ) -> Self {
        Self {
            report,
            source_overrides,
            normalized_overrides,
            by_raw_id: HashMap::new(),
            entries: Vec::new(),
        }
    }

    fn register(&mut self, raw_id: FileId) -> usize {
        if let Some(&compact_id) = self.by_raw_id.get(&raw_id) {
            return compact_id;
        }
        let compact_id = self.entries.len();
        let path_entry = self.report.source_files.get(&raw_id).map(String::as_str);
        let path = match path_entry {
            Some(path_str) => path_str.to_owned(),
            None => format!("<file-{}>", raw_id.0),
        };
        let (text, from_trusted_snapshot) = self.resolve_source_text(raw_id, path_entry);
        let (sha256, line_index) = match text.as_deref() {
            Some(content) => (
                Some(Fingerprint::of(content.as_bytes()).to_hex()),
                Some(LineIndex::new(content)),
            ),
            None => (None, None),
        };
        self.entries.push(LoadedFile {
            compact_id,
            path,
            sha256,
            text,
            line_index,
            from_trusted_snapshot,
        });
        self.by_raw_id.insert(raw_id, compact_id);
        compact_id
    }

    fn get(&self, raw_id: FileId) -> Option<&LoadedFile> {
        self.by_raw_id.get(&raw_id).map(|&idx| &self.entries[idx])
    }

    /// Resolves source text strictly from the immutable compile-time diagnostic
    /// snapshot first; caller-provided `source_overrides` are consulted only as a
    /// display fallback when the report carries no trusted snapshot for `raw_id`.
    /// Never re-reads current disk contents.
    fn resolve_source_text(
        &self,
        raw_id: FileId,
        path_str: Option<&str>,
    ) -> (Option<String>, bool) {
        if let Some(snapshot) = self.report.diagnostic_source(raw_id) {
            return (Some(snapshot.to_owned()), true);
        }
        if let Some(path_str) = path_str {
            let path = Path::new(path_str);
            if let Some(overrides) = self.source_overrides
                && let Some(text) = overrides.get(path)
            {
                return (Some(text.clone()), false);
            }
            if let Some(normalized) = self.normalized_overrides {
                let norm_key = normalize_input_path(path);
                if let Some(&text) = normalized.get(&norm_key) {
                    return (Some(text.to_owned()), false);
                }
            }
        }
        (None, false)
    }
}

fn write_diagnostic(
    out: &mut String,
    diag: &Diagnostic,
    is_warning: bool,
    file_table: &FileTable<'_>,
    context_lines: usize,
) {
    let details = diag.details.as_deref();
    let rule = details
        .and_then(|d| d.rule.as_deref())
        .filter(|r| !r.is_empty())
        .map_or_else(|| Cow::Owned(derive_rule_slug(&diag.code)), Cow::Borrowed);

    out.push('{');
    out.push_str("\"code\":");
    out.push_str(&json_string(&diag.code));
    out.push_str(",\"severity\":");
    out.push_str(&json_string(if is_warning { "warning" } else { "error" }));
    out.push_str(",\"phase\":");
    out.push_str(&json_string(diag.phase.as_str()));
    out.push_str(",\"rule\":");
    out.push_str(&json_string(&rule));
    out.push_str(",\"reason\":");
    push_opt_json_str(out, details.and_then(|d| d.reason.as_deref()));
    out.push_str(",\"origin\":");
    push_opt_json_str(
        out,
        details.and_then(|d| d.origin).map(DiagnosticOrigin::as_str),
    );
    out.push_str(",\"message\":");
    out.push_str(&json_string(&diag.message));
    out.push_str(",\"expected_type\":");
    push_opt_json_str(out, details.and_then(|d| d.expected_type.as_deref()));
    out.push_str(",\"found_type\":");
    push_opt_json_str(out, details.and_then(|d| d.found_type.as_deref()));
    out.push_str(",\"parameter_index\":");
    push_opt_u32(out, details.and_then(|d| d.parameter_index));
    out.push_str(",\"parameter_name\":");
    push_opt_json_str(out, details.and_then(|d| d.parameter_name.as_deref()));
    out.push_str(",\"constraint_source\":");
    push_opt_json_str(out, details.and_then(|d| d.constraint_source.as_deref()));

    out.push_str(",\"missing_items\":[");
    if let Some(items) = details.map(|d| d.missing_items.as_slice()) {
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&json_string(item));
        }
    }
    out.push(']');

    out.push_str(",\"primary\":");
    match diag.span {
        Some(span) => write_primary_span(out, span, file_table, context_lines),
        None => out.push_str("null"),
    }

    out.push_str(",\"related\":[");
    for (idx, rel) in diag.related.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_related(out, rel, file_table, context_lines);
    }
    out.push(']');

    out.push_str(",\"notes\":[");
    for (idx, note) in diag.notes.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&json_string(note));
    }
    out.push(']');

    out.push_str(",\"suggestions\":[");
    if let Some(suggestions) = details.map(|d| d.suggestions.as_slice()) {
        for (idx, suggestion) in suggestions.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            write_suggestion(out, suggestion, file_table);
        }
    }
    out.push_str("]}");
}

fn write_primary_span(
    out: &mut String,
    span: Span,
    file_table: &FileTable<'_>,
    context_lines: usize,
) {
    let Some(file) = file_table.get(span.file) else {
        out.push_str("null");
        return;
    };
    out.push('{');
    let _ = write!(out, "\"file_id\":{}", file.compact_id);
    write_span_coordinates_and_context(out, span, file, None, context_lines, false);
    out.push('}');
}

fn write_related(
    out: &mut String,
    rel: &DiagnosticRelatedLocation,
    file_table: &FileTable<'_>,
    context_lines: usize,
) {
    out.push('{');
    out.push_str("\"role\":");
    out.push_str(&json_string(rel.role.as_str()));
    out.push_str(",\"message\":");
    out.push_str(&json_string(&rel.message));
    match rel
        .span
        .and_then(|span| file_table.get(span.file).map(|f| (span, f)))
    {
        Some((span, file)) => {
            let _ = write!(out, ",\"file_id\":{}", file.compact_id);
            write_span_coordinates_and_context(out, span, file, rel.ir, context_lines, true);
        }
        None => {
            out.push_str(
                ",\"file_id\":null,\"byte_start\":null,\"byte_end\":null,\"line\":null,\"col\":null,\"end_line\":null,\"end_col\":null,\"ir\":",
            );
            write_ir_location(out, rel.ir);
            out.push_str(",\"context\":[]");
        }
    }
    out.push('}');
}

fn write_span_coordinates_and_context(
    out: &mut String,
    span: Span,
    file: &LoadedFile,
    ir: Option<DiagnosticIrLocation>,
    context_lines: usize,
    include_ir: bool,
) {
    match (file.text.as_deref(), file.line_index.as_ref()) {
        (Some(text), Some(index)) => {
            let (byte_start, byte_end) = clamp_span_offsets(text, span);
            let (line, col) = index.line_col(text, byte_start);
            let (end_line, end_col) = index.line_col(text, byte_end);
            let _ = write!(
                out,
                ",\"byte_start\":{byte_start},\"byte_end\":{byte_end},\"line\":{line},\"col\":{col},\"end_line\":{end_line},\"end_col\":{end_col}"
            );
            if include_ir {
                out.push_str(",\"ir\":");
                write_ir_location(out, ir);
            }
            out.push_str(",\"context\":");
            index.write_context(out, text, (line, col), (end_line, end_col), context_lines);
        }
        _ => {
            let byte_start = span.start;
            let byte_end = span.end.max(span.start);
            let _ = write!(
                out,
                ",\"byte_start\":{byte_start},\"byte_end\":{byte_end},\"line\":null,\"col\":null,\"end_line\":null,\"end_col\":null"
            );
            if include_ir {
                out.push_str(",\"ir\":");
                write_ir_location(out, ir);
            }
            out.push_str(",\"context\":[]");
        }
    }
}

fn write_ir_location(out: &mut String, ir: Option<DiagnosticIrLocation>) {
    match ir {
        Some(loc) => {
            let _ = write!(out, "{{\"function\":{},\"block\":", loc.function);
            push_opt_u32(out, loc.block);
            out.push_str(",\"instruction\":");
            push_opt_u32(out, loc.instruction);
            out.push('}');
        }
        None => out.push_str("null"),
    }
}

fn validate_edit_against_snapshot<'a>(
    edit: &'a DiagnosticEdit,
    file_table: &'a FileTable<'_>,
) -> Option<(usize, &'a str, &'a str)> {
    let file = file_table.get(edit.span.file)?;
    if !file.from_trusted_snapshot {
        return None;
    }
    let snapshot_text = file_table.report.diagnostic_source(edit.span.file)?;
    let sha256 = file.sha256.as_deref()?;
    let s = edit.span.start;
    let e = edit.span.end;
    if s > e
        || e > snapshot_text.len()
        || !snapshot_text.is_char_boundary(s)
        || !snapshot_text.is_char_boundary(e)
    {
        return None;
    }
    let slice = &snapshot_text[s..e];
    if let Some(explicit) = edit.expected_text.as_deref()
        && explicit != slice
    {
        return None;
    }
    Some((file.compact_id, sha256, slice))
}

fn write_suggestion(
    out: &mut String,
    suggestion: &DiagnosticSuggestion,
    file_table: &FileTable<'_>,
) {
    let validated: Option<Vec<(usize, &str, &str, &DiagnosticEdit)>> = suggestion
        .edits
        .iter()
        .map(|edit| {
            validate_edit_against_snapshot(edit, file_table)
                .map(|(fid, sha, expected)| (fid, sha, expected, edit))
        })
        .collect();
    let (applicability, edits) = match validated {
        Some(valid) if !valid.is_empty() => (suggestion.applicability, valid),
        Some(_) => (suggestion.applicability, Vec::new()),
        // Immutable snapshot missing or edit precondition mismatched: revoke edits so
        // no machine consumer can ever apply a stale patch.
        None => (SuggestionApplicability::ExplainOnly, Vec::new()),
    };

    out.push('{');
    out.push_str("\"id\":");
    out.push_str(&json_string(&suggestion.id));
    out.push_str(",\"message\":");
    out.push_str(&json_string(&suggestion.message));
    out.push_str(",\"applicability\":");
    out.push_str(&json_string(applicability.as_str()));
    out.push_str(",\"edits\":[");
    for (idx, (file_id, file_sha256, expected_text, edit)) in edits.into_iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('{');
        let _ = write!(out, "\"file_id\":{file_id},\"file_sha256\":");
        out.push_str(&json_string(file_sha256));
        let _ = write!(
            out,
            ",\"byte_start\":{},\"byte_end\":{},\"expected_text\":",
            edit.span.start, edit.span.end
        );
        out.push_str(&json_string(expected_text));
        out.push_str(",\"replacement\":");
        out.push_str(&json_string(&edit.replacement));
        out.push('}');
    }
    out.push_str("]}");
}

fn push_opt_json_str(out: &mut String, value: Option<&str>) {
    match value {
        Some(s) => out.push_str(&json_string(s)),
        None => out.push_str("null"),
    }
}

fn push_opt_u32(out: &mut String, value: Option<u32>) {
    match value {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => out.push_str("null"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DiskCacheStatus, QueryDisposition, QueryEvent};
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zil_base::{DiagnosticRole, Phase};

    #[derive(Clone, Debug, PartialEq)]
    enum JsonValue {
        Null,
        Bool(bool),
        Int(i64),
        Str(String),
        Array(Vec<JsonValue>),
        Object(BTreeMap<String, JsonValue>),
    }

    impl JsonValue {
        fn as_obj(&self) -> &BTreeMap<String, JsonValue> {
            match self {
                Self::Object(map) => map,
                other => panic!("expected JSON object, got {other:?}"),
            }
        }
        fn as_arr(&self) -> &[JsonValue] {
            match self {
                Self::Array(items) => items,
                other => panic!("expected JSON array, got {other:?}"),
            }
        }
        fn as_str(&self) -> &str {
            match self {
                Self::Str(s) => s,
                other => panic!("expected JSON string, got {other:?}"),
            }
        }
        fn as_i64(&self) -> i64 {
            match self {
                Self::Int(n) => *n,
                other => panic!("expected JSON int, got {other:?}"),
            }
        }
        fn as_bool(&self) -> bool {
            match self {
                Self::Bool(b) => *b,
                other => panic!("expected JSON bool, got {other:?}"),
            }
        }
        fn field(&self, key: &str) -> &JsonValue {
            self.as_obj()
                .get(key)
                .unwrap_or_else(|| panic!("missing key `{key}` in {self:?}"))
        }
    }

    struct JsonParser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }

    impl<'a> JsonParser<'a> {
        fn parse_all(input: &'a str) -> JsonValue {
            let mut p = Self {
                bytes: input.as_bytes(),
                pos: 0,
            };
            p.skip_ws();
            let val = p.parse_value();
            p.skip_ws();
            assert_eq!(
                p.pos,
                p.bytes.len(),
                "trailing JSON characters at byte {}: {:?}",
                p.pos,
                &input[p.pos..]
            );
            val
        }

        fn skip_ws(&mut self) {
            while let Some(&b) = self.bytes.get(self.pos) {
                if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        fn parse_value(&mut self) -> JsonValue {
            self.skip_ws();
            match self.bytes.get(self.pos).copied() {
                Some(b'{') => self.parse_object(),
                Some(b'[') => self.parse_array(),
                Some(b'"') => JsonValue::Str(self.parse_string()),
                Some(b't') => {
                    assert!(self.bytes[self.pos..].starts_with(b"true"));
                    self.pos += 4;
                    JsonValue::Bool(true)
                }
                Some(b'f') => {
                    assert!(self.bytes[self.pos..].starts_with(b"false"));
                    self.pos += 5;
                    JsonValue::Bool(false)
                }
                Some(b'n') => {
                    assert!(self.bytes[self.pos..].starts_with(b"null"));
                    self.pos += 4;
                    JsonValue::Null
                }
                Some(b'-' | b'0'..=b'9') => self.parse_int(),
                other => panic!("unexpected JSON byte {other:?} at {}", self.pos),
            }
        }

        fn parse_object(&mut self) -> JsonValue {
            assert_eq!(self.bytes[self.pos], b'{');
            self.pos += 1;
            let mut map = BTreeMap::new();
            self.skip_ws();
            if self.bytes.get(self.pos) == Some(&b'}') {
                self.pos += 1;
                return JsonValue::Object(map);
            }
            loop {
                self.skip_ws();
                let key = self.parse_string();
                self.skip_ws();
                assert_eq!(self.bytes[self.pos], b':');
                self.pos += 1;
                let value = self.parse_value();
                assert!(
                    map.insert(key.clone(), value).is_none(),
                    "duplicate JSON key `{key}`"
                );
                self.skip_ws();
                match self.bytes.get(self.pos).copied() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    other => panic!("expected `,` or `}}` at {}, got {other:?}", self.pos),
                }
            }
            JsonValue::Object(map)
        }

        fn parse_array(&mut self) -> JsonValue {
            assert_eq!(self.bytes[self.pos], b'[');
            self.pos += 1;
            let mut items = Vec::new();
            self.skip_ws();
            if self.bytes.get(self.pos) == Some(&b']') {
                self.pos += 1;
                return JsonValue::Array(items);
            }
            loop {
                items.push(self.parse_value());
                self.skip_ws();
                match self.bytes.get(self.pos).copied() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.pos += 1;
                        break;
                    }
                    other => panic!("expected `,` or `]` at {}, got {other:?}", self.pos),
                }
            }
            JsonValue::Array(items)
        }

        fn parse_string(&mut self) -> String {
            assert_eq!(self.bytes[self.pos], b'"');
            self.pos += 1;
            let mut out = String::new();
            while let Some(&b) = self.bytes.get(self.pos) {
                match b {
                    b'"' => {
                        self.pos += 1;
                        return out;
                    }
                    b'\\' => {
                        self.pos += 1;
                        match self.bytes[self.pos] {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000c}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let hex =
                                    std::str::from_utf8(&self.bytes[self.pos + 1..self.pos + 5])
                                        .unwrap();
                                let cp = u32::from_str_radix(hex, 16).unwrap();
                                out.push(char::from_u32(cp).unwrap());
                                self.pos += 4;
                            }
                            other => panic!("invalid JSON escape `\\{}`", other as char),
                        }
                        self.pos += 1;
                    }
                    0x00..=0x1f => panic!("unescaped control byte {b} in JSON string"),
                    _ => {
                        let rest = std::str::from_utf8(&self.bytes[self.pos..]).unwrap();
                        let ch = rest.chars().next().unwrap();
                        out.push(ch);
                        self.pos += ch.len_utf8();
                    }
                }
            }
            panic!("unterminated JSON string");
        }

        fn parse_int(&mut self) -> JsonValue {
            let start = self.pos;
            if self.bytes[self.pos] == b'-' {
                self.pos += 1;
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            let s = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
            JsonValue::Int(s.parse().unwrap())
        }
    }

    fn base_report(status: ResultCategory, phase: Phase) -> CompileReport {
        CompileReport {
            status,
            phase,
            diagnostics: Vec::new(),
            warnings: Vec::new(),
            artifacts: BTreeMap::from([("ir".to_owned(), PathBuf::from("/tmp/out.ll"))]),
            input_fingerprint: Fingerprint::ZERO,
            seconds: 1.234,
            cache_hit: true,
            commands: vec![vec!["clang".to_owned(), "-O2".to_owned()]],
            native_codegen: None,
            disk_cache: DiskCacheStatus::Hit,
            query_events: vec![QueryEvent {
                phase: Phase::Parse,
                disposition: QueryDisposition::Reused,
            }],
            verification_runs: 1,
            verification_attempts: 1,
            candidate_rejections: 0,
            deployment_checks: 0,
            full_fallback_rebuilds: 0,
            prover_calls: 0,
            external_solver_invocations: 0,
            reused_typeck_fns: 5,
            total_typeck_fns: 10,
            reused_cert_fns: 5,
            incremental_reuse: zil_typeck::IncrementalReuseStats::default(),
            fallback_reason: None,
            source_files: BTreeMap::new(),
            source_snapshots: BTreeMap::new(),
            async_capacity_report: None,
            wasm_receipt: None,
        }
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zil-compact-json-unit-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn renders_full_schema_only_referenced_files_and_omits_telemetry() {
        let dir = temp_dir("full_schema");
        let main_path = dir.join("main.zil");
        let helper_path = dir.join("helper.zil");
        let unused_path = dir.join("unused.zil");

        let main_text = "import helper;\nfn main() -> i32 {\n    let v: i32 = 1;\n    return helper.take(v);\n}\n";
        let helper_text = "pub fn take(x: i32^) -> i32 { return x.*; }\n";
        let unused_text = "pub fn ignored() -> i32 { return 0; }\n";
        fs::write(&main_path, main_text).unwrap();
        fs::write(&helper_path, helper_text).unwrap();
        fs::write(&unused_path, unused_text).unwrap();

        let v_offset = main_text.rfind('v').unwrap();
        let param_start = helper_text.find("x: i32^").unwrap();
        let param_end = param_start + "x: i32^".len();

        let mut diag = Diagnostic::error(
            Phase::Types,
            "E-TYPE-MISMATCH",
            Some(Span::new(FileId(10), v_offset, v_offset + 1)),
            "type mismatch: expected `i32^`, found `i32`",
        )
        .with_reason("missing_shared_borrow")
        .with_origin(DiagnosticOrigin::RootCause)
        .with_expected_found(Some("i32^".into()), Some("i32".into()))
        .with_parameter(0, Some("x".into()))
        .with_constraint_source("call_argument")
        .with_missing_items(vec!["borrow".into()])
        .with_note("borrow the value explicitly with `v^`")
        .with_suggestion(DiagnosticSuggestion {
            id: "insert-shared-borrow".into(),
            message: "borrow `v` explicitly as `v^`".into(),
            applicability: SuggestionApplicability::NeedsConfirmation,
            edits: vec![DiagnosticEdit {
                span: Span::new(FileId(10), v_offset + 1, v_offset + 1),
                replacement: "^".into(),
                expected_text: None,
            }],
        });
        diag.relate(
            DiagnosticRole::Expected,
            Some(Span::new(FileId(20), param_start, param_end)),
            None,
            "parameter `x` expects `i32^` here",
        );

        let mut report = base_report(ResultCategory::SafeReject, Phase::Types);
        report
            .source_files
            .insert(FileId(10), main_path.to_string_lossy().into_owned());
        report
            .source_files
            .insert(FileId(20), helper_path.to_string_lossy().into_owned());
        report
            .source_files
            .insert(FileId(30), unused_path.to_string_lossy().into_owned());
        report.diagnostics.push(diag);
        report.attach_diagnostic_snapshots([
            (FileId(10), main_text),
            (FileId(20), helper_text),
            (FileId(30), unused_text),
        ]);

        let json = render_compact_json(&report, &CompactJsonOptions::default(), None);
        assert!(
            !json.contains('\n'),
            "compact JSON must be minified: {json}"
        );
        for forbidden in [
            "query_events",
            "commands",
            "artifacts",
            "seconds",
            "native_codegen",
            "verification_runs",
            "reused_typeck_fns",
            "unused.zil",
        ] {
            assert!(
                !json.contains(forbidden),
                "compact JSON must never include `{forbidden}`: {json}"
            );
        }

        let parsed = JsonParser::parse_all(&json);
        assert_eq!(parsed.field("schema_version").as_i64(), 1);
        assert_eq!(parsed.field("status").as_str(), "safe-reject");
        assert_eq!(parsed.field("phase").as_str(), "types");
        assert_eq!(parsed.field("check_completeness").as_str(), "complete");
        assert!(!parsed.field("ok").as_bool());
        assert_eq!(parsed.field("total_diagnostics").as_i64(), 1);
        assert_eq!(parsed.field("returned_diagnostics").as_i64(), 1);
        assert!(!parsed.field("truncated").as_bool());

        let files = parsed.field("files").as_arr();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].field("id").as_i64(), 0);
        assert_eq!(files[0].field("path").as_str(), main_path.to_string_lossy());
        assert_eq!(
            files[0].field("sha256").as_str(),
            Fingerprint::of(main_text.as_bytes()).to_hex()
        );
        assert_eq!(files[1].field("id").as_i64(), 1);
        assert_eq!(
            files[1].field("path").as_str(),
            helper_path.to_string_lossy()
        );
        assert_eq!(
            files[1].field("sha256").as_str(),
            Fingerprint::of(helper_text.as_bytes()).to_hex()
        );

        let d0 = &parsed.field("diagnostics").as_arr()[0];
        assert_eq!(d0.field("code").as_str(), "E-TYPE-MISMATCH");
        assert_eq!(d0.field("severity").as_str(), "error");
        assert_eq!(d0.field("phase").as_str(), "types");
        assert_eq!(d0.field("rule").as_str(), "type-mismatch");
        assert_eq!(d0.field("reason").as_str(), "missing_shared_borrow");
        assert_eq!(d0.field("origin").as_str(), "root_cause");
        assert_eq!(d0.field("expected_type").as_str(), "i32^");
        assert_eq!(d0.field("found_type").as_str(), "i32");
        assert_eq!(d0.field("parameter_index").as_i64(), 0);
        assert_eq!(d0.field("parameter_name").as_str(), "x");
        assert_eq!(d0.field("constraint_source").as_str(), "call_argument");
        assert_eq!(d0.field("missing_items").as_arr().len(), 1);
        assert_eq!(d0.field("missing_items").as_arr()[0].as_str(), "borrow");

        let primary = d0.field("primary");
        assert_eq!(primary.field("file_id").as_i64(), 0);
        assert_eq!(primary.field("byte_start").as_i64(), v_offset as i64);
        assert_eq!(primary.field("byte_end").as_i64(), (v_offset + 1) as i64);
        assert_eq!(primary.field("line").as_i64(), 4);
        assert_eq!(primary.field("col").as_i64(), 24);
        assert_eq!(primary.field("end_line").as_i64(), 4);
        assert_eq!(primary.field("end_col").as_i64(), 25);
        let p_ctx = primary.field("context").as_arr();
        assert_eq!(p_ctx.len(), 3);
        assert_eq!(p_ctx[0].field("line").as_i64(), 3);
        assert_eq!(p_ctx[1].field("line").as_i64(), 4);
        assert_eq!(p_ctx[2].field("line").as_i64(), 5);

        let related = d0.field("related").as_arr();
        assert_eq!(related.len(), 1);
        assert_eq!(related[0].field("role").as_str(), "expected");
        assert_eq!(related[0].field("file_id").as_i64(), 1);
        assert_eq!(related[0].field("line").as_i64(), 1);
        assert_eq!(related[0].field("col").as_i64(), 13);
        assert_eq!(related[0].field("end_line").as_i64(), 1);
        assert_eq!(related[0].field("end_col").as_i64(), 20);
        assert_eq!(related[0].field("ir"), &JsonValue::Null);
        assert_eq!(related[0].field("context").as_arr().len(), 1);

        let edit = &d0.field("suggestions").as_arr()[0].field("edits").as_arr()[0];
        assert_eq!(edit.field("file_id").as_i64(), 0);
        assert_eq!(
            edit.field("file_sha256").as_str(),
            Fingerprint::of(main_text.as_bytes()).to_hex()
        );
        assert_eq!(edit.field("byte_start").as_i64(), (v_offset + 1) as i64);
        assert_eq!(edit.field("byte_end").as_i64(), (v_offset + 1) as i64);
        assert_eq!(edit.field("expected_text").as_str(), "");
        assert_eq!(edit.field("replacement").as_str(), "^");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handles_utf8_crlf_clamping_long_lines_and_expected_text_slicing() {
        let long_line = format!("let s = \"{}\";\r\n", "a".repeat(300));
        let text = format!("// 语言\r\n{long_line}let x = 1;\r\n");
        let path = PathBuf::from("/virtual/utf8_crlf.zil");
        let mut overrides = BTreeMap::new();
        overrides.insert(path.clone(), text.clone());

        let line3_x = text.rfind('x').unwrap();
        let mut report = base_report(ResultCategory::SafeReject, Phase::Types);
        report
            .source_files
            .insert(FileId(0), path.to_string_lossy().into_owned());

        // Mid-UTF-8 byte offsets (inside '语' bytes 3..6) and out-of-bounds end.
        let d_utf8 = Diagnostic::error(
            Phase::Types,
            "E-CUSTOM-RULE",
            Some(Span::new(FileId(0), 4, 5)),
            "mid-utf8 span",
        )
        .with_rule("explicit-rule")
        .with_suggestion(DiagnosticSuggestion {
            id: "replace-x".into(),
            message: "replace x".into(),
            applicability: SuggestionApplicability::MachineApplicable,
            edits: vec![DiagnosticEdit {
                span: Span::new(FileId(0), line3_x, line3_x + 1),
                replacement: "y".into(),
                expected_text: None,
            }],
        })
        .with_suggestion(DiagnosticSuggestion {
            id: "invalid-mid-utf8".into(),
            message: "invalid boundary edit".into(),
            applicability: SuggestionApplicability::MachineApplicable,
            edits: vec![DiagnosticEdit {
                // Invalid mid-UTF-8 edit range must revoke the edit atomically without panic.
                span: Span::new(FileId(0), 4, 5),
                replacement: "z".into(),
                expected_text: None,
            }],
        });
        let d_oob = Diagnostic::error(
            Phase::Types,
            "E-OOB",
            Some(Span::new(FileId(0), text.len() + 50, text.len() + 99)),
            "out of bounds",
        );
        report.diagnostics.push(d_utf8);
        report.diagnostics.push(d_oob);
        report.attach_diagnostic_snapshots([(FileId(0), text.as_str())]);

        let json = render_compact_json(&report, &CompactJsonOptions::default(), Some(&overrides));
        let parsed = JsonParser::parse_all(&json);
        let diags = parsed.field("diagnostics").as_arr();
        assert_eq!(diags.len(), 2);

        // First diagnostic: explicit rule preserved, mid-UTF-8 clamped to char boundaries [3..6] ("语").
        assert_eq!(diags[0].field("rule").as_str(), "explicit-rule");
        let p0 = diags[0].field("primary");
        assert_eq!(p0.field("byte_start").as_i64(), 3);
        assert_eq!(p0.field("byte_end").as_i64(), 6);
        assert_eq!(p0.field("line").as_i64(), 1);
        assert_eq!(p0.field("col").as_i64(), 4);
        assert_eq!(p0.field("end_line").as_i64(), 1);
        assert_eq!(p0.field("end_col").as_i64(), 5);

        let ctx0 = p0.field("context").as_arr();
        assert_eq!(ctx0.len(), 2);
        assert_eq!(ctx0[0].field("text").as_str(), "// 语言");
        assert!(!ctx0[0].field("text").as_str().contains('\r'));
        let line2_ctx = ctx0[1].field("text").as_str();
        assert_eq!(line2_ctx.chars().count(), MAX_CONTEXT_LINE_CHARS);
        assert!(line2_ctx.ends_with("..."));

        let sugs = diags[0].field("suggestions").as_arr();
        assert_eq!(sugs.len(), 2);
        let edits0 = sugs[0].field("edits").as_arr();
        assert_eq!(edits0.len(), 1);
        assert_eq!(edits0[0].field("expected_text").as_str(), "x");
        assert_eq!(sugs[1].field("applicability").as_str(), "explain_only");
        assert!(sugs[1].field("edits").as_arr().is_empty());

        // Second diagnostic: OOB clamped safely to EOF without panic.
        let p1 = diags[1].field("primary");
        assert_eq!(p1.field("byte_start").as_i64(), text.len() as i64);
        assert_eq!(p1.field("byte_end").as_i64(), text.len() as i64);
    }

    #[test]
    fn orders_errors_before_warnings_deduplicates_and_truncates() {
        let mut overrides = BTreeMap::new();
        overrides.insert(PathBuf::from("/virtual/a.zil"), "fn a() {}\n".to_owned());
        overrides.insert(PathBuf::from("/virtual/b.zil"), "fn b() {}\n".to_owned());
        overrides.insert(PathBuf::from("/virtual/c.zil"), "fn c() {}\n".to_owned());

        let mut report = base_report(ResultCategory::SafeReject, Phase::Types);
        report
            .source_files
            .insert(FileId(0), "/virtual/a.zil".into());
        report
            .source_files
            .insert(FileId(1), "/virtual/b.zil".into());
        report
            .source_files
            .insert(FileId(2), "/virtual/c.zil".into());

        let warn_a = Diagnostic::warning(
            Phase::Parse,
            "W-PARSE-REDUNDANT-SEMICOLON",
            Some(Span::new(FileId(2), 0, 2)),
            "redundant semicolon",
        );
        let err_1 = Diagnostic::error(
            Phase::Types,
            "E-FIRST",
            Some(Span::new(FileId(0), 0, 2)),
            "first error",
        );
        let err_2 = Diagnostic::error(
            Phase::Types,
            "E-SECOND",
            Some(Span::new(FileId(1), 0, 2)),
            "second error",
        );
        // Push warning before errors, plus duplicate err_1 and duplicate warn_a across both vecs.
        report.diagnostics.push(warn_a.clone());
        report.diagnostics.push(err_1.clone());
        report.diagnostics.push(err_1);
        report.diagnostics.push(err_2);
        report.warnings.push(warn_a);

        // Full (untruncated): errors before warnings, deduplicated to 3 total.
        let full_json =
            render_compact_json(&report, &CompactJsonOptions::default(), Some(&overrides));
        let full = JsonParser::parse_all(&full_json);
        assert_eq!(full.field("total_diagnostics").as_i64(), 3);
        assert_eq!(full.field("returned_diagnostics").as_i64(), 3);
        assert!(!full.field("truncated").as_bool());
        let diags = full.field("diagnostics").as_arr();
        assert_eq!(diags[0].field("code").as_str(), "E-FIRST");
        assert_eq!(diags[0].field("severity").as_str(), "error");
        assert_eq!(diags[1].field("code").as_str(), "E-SECOND");
        assert_eq!(diags[1].field("severity").as_str(), "error");
        assert_eq!(
            diags[2].field("code").as_str(),
            "W-PARSE-REDUNDANT-SEMICOLON"
        );
        assert_eq!(diags[2].field("severity").as_str(), "warning");
        assert_eq!(diags[2].field("rule").as_str(), "parse-redundant-semicolon");

        // Truncated to 1: only file a.zil should appear in `files`!
        let trunc_opts = CompactJsonOptions {
            max_diagnostics: Some(1),
            ..CompactJsonOptions::default()
        };
        let trunc_json = render_compact_json(&report, &trunc_opts, Some(&overrides));
        let trunc = JsonParser::parse_all(&trunc_json);
        assert_eq!(trunc.field("total_diagnostics").as_i64(), 3);
        assert_eq!(trunc.field("returned_diagnostics").as_i64(), 1);
        assert!(trunc.field("truncated").as_bool());
        let trunc_files = trunc.field("files").as_arr();
        assert_eq!(trunc_files.len(), 1);
        assert_eq!(trunc_files[0].field("path").as_str(), "/virtual/a.zil");
    }

    #[test]
    fn check_completeness_and_ok_states_and_unreadable_file_fallback() {
        let cases = [
            (ResultCategory::Success, false, "success", "complete", true),
            (ResultCategory::Success, true, "success", "partial", false),
            (
                ResultCategory::SafeReject,
                false,
                "safe-reject",
                "complete",
                false,
            ),
            (
                ResultCategory::SafeReject,
                true,
                "safe-reject",
                "partial",
                false,
            ),
            (
                ResultCategory::Cancelled,
                false,
                "cancelled",
                "cancelled",
                false,
            ),
            (
                ResultCategory::Cancelled,
                true,
                "cancelled",
                "cancelled",
                false,
            ),
            (
                ResultCategory::ResourceLimit,
                false,
                "resource-limit",
                "resource_limit",
                false,
            ),
            (
                ResultCategory::ResourceLimit,
                true,
                "resource-limit",
                "resource_limit",
                false,
            ),
            (
                ResultCategory::Unsupported,
                false,
                "unsupported",
                "incomplete",
                false,
            ),
            (
                ResultCategory::InfraError,
                false,
                "infra-error",
                "incomplete",
                false,
            ),
        ];

        for (status, is_partial, exp_status, exp_completeness, exp_ok) in cases {
            let report = base_report(status, Phase::Verify);
            let opts = CompactJsonOptions {
                is_partial,
                ..CompactJsonOptions::default()
            };
            let parsed = JsonParser::parse_all(&render_compact_json(&report, &opts, None));
            assert_eq!(parsed.field("status").as_str(), exp_status);
            assert_eq!(
                parsed.field("check_completeness").as_str(),
                exp_completeness
            );
            assert_eq!(parsed.field("ok").as_bool(), exp_ok);
        }

        // Unreadable file must yield sha256: null, context: [], and null line/col without failing.
        let mut missing_report = base_report(ResultCategory::SafeReject, Phase::Parse);
        missing_report
            .source_files
            .insert(FileId(0), "/nonexistent/zil/missing_file.zil".into());
        missing_report.diagnostics.push(Diagnostic::error(
            Phase::Parse,
            "E-PARSE",
            Some(Span::new(FileId(0), 2, 5)),
            "parse error",
        ));
        let parsed = JsonParser::parse_all(&render_compact_json(
            &missing_report,
            &CompactJsonOptions::default(),
            None,
        ));
        assert_eq!(
            parsed.field("files").as_arr()[0].field("sha256"),
            &JsonValue::Null
        );
        let p = parsed.field("diagnostics").as_arr()[0].field("primary");
        assert_eq!(p.field("line"), &JsonValue::Null);
        assert_eq!(p.field("context").as_arr().len(), 0);
    }

    #[test]
    fn canonicalized_override_path_matches_and_output_is_deterministic() {
        let dir = temp_dir("canon_override");
        let file_path = dir.join("entry.zil");
        let disk_text = "fn main() -> i32 { return 0; }\n";
        let unsaved_text = "fn main() -> i32 { return true; }\n";
        fs::write(&file_path, disk_text).unwrap();

        let canonical_path = normalize_input_path(&file_path);
        let non_canonical_key = dir.join(".").join("entry.zil");
        let mut overrides = BTreeMap::new();
        overrides.insert(non_canonical_key, unsaved_text.to_owned());

        let mut report = base_report(ResultCategory::SafeReject, Phase::Types);
        report
            .source_files
            .insert(FileId(0), canonical_path.to_string_lossy().into_owned());
        let true_pos = unsaved_text.find("true").unwrap();
        report.diagnostics.push(Diagnostic::error(
            Phase::Types,
            "E-TYPE-MISMATCH",
            Some(Span::new(FileId(0), true_pos, true_pos + 4)),
            "expected `i32`, found `bool`",
        ));

        let opts = CompactJsonOptions::default();
        let run1 = render_compact_json(&report, &opts, Some(&overrides));
        let run2 = render_compact_json(&report, &opts, Some(&overrides));
        assert_eq!(run1, run2, "compact JSON output must be byte-deterministic");

        let parsed = JsonParser::parse_all(&run1);
        assert_eq!(
            parsed.field("files").as_arr()[0].field("sha256").as_str(),
            Fingerprint::of(unsaved_text.as_bytes()).to_hex()
        );
        assert_ne!(
            parsed.field("files").as_arr()[0].field("sha256").as_str(),
            Fingerprint::of(disk_text.as_bytes()).to_hex()
        );
        assert_eq!(
            parsed.field("diagnostics").as_arr()[0]
                .field("primary")
                .field("context")
                .as_arr()[0]
                .field("text")
                .as_str(),
            "fn main() -> i32 { return true; }"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn includes_edit_only_files_handles_ir_related_spanless_warnings_and_escaping() {
        let mut overrides = BTreeMap::new();
        let file_a = PathBuf::from("/virtual/a.zil");
        let file_b = PathBuf::from("/virtual/b.zil");
        let file_c = PathBuf::from("/virtual/c.zil");
        let text_a = "fn main() -> i32 { return 0; }\n".to_owned();
        let text_b = "fn helper() -> i32 { return 1; }\n".to_owned();
        let text_c = String::new();
        overrides.insert(file_a.clone(), text_a.clone());
        overrides.insert(file_b.clone(), text_b.clone());
        overrides.insert(file_c.clone(), text_c);

        // Diagnostic with primary in file A, edit targeting file B, and IR-only related location.
        let mut diag = Diagnostic::error(
            Phase::Verify,
            "E-BORROW-CONFLICT",
            Some(Span::new(FileId(0), 0, 2)),
            "conflict with \"quotes\" and \\backslash\\\t\x01",
        )
        .with_suggestion(DiagnosticSuggestion {
            id: "edit-in-other-file".into(),
            message: "adjust helper signature".into(),
            applicability: SuggestionApplicability::AssistSkeleton,
            edits: vec![DiagnosticEdit {
                span: Span::new(FileId(1), 0, 2),
                replacement: "pub fn".into(),
                expected_text: None,
            }],
        });
        diag.relate(
            DiagnosticRole::ConflictingAccess,
            None,
            Some(DiagnosticIrLocation {
                function: 3,
                block: Some(2),
                instruction: None,
            }),
            "conflicting IR write",
        );

        let mut report = base_report(ResultCategory::SafeReject, Phase::Verify);
        report
            .source_files
            .insert(FileId(0), "/virtual/a.zil".into());
        report
            .source_files
            .insert(FileId(1), "/virtual/b.zil".into());
        report
            .source_files
            .insert(FileId(2), "/virtual/c.zil".into());
        report.diagnostics.push(diag);
        report.attach_diagnostic_snapshots([
            (FileId(0), text_a.as_str()),
            (FileId(1), text_b.as_str()),
        ]);

        let json = render_compact_json(&report, &CompactJsonOptions::default(), Some(&overrides));
        let parsed = JsonParser::parse_all(&json);
        let files = parsed.field("files").as_arr();
        assert_eq!(
            files.len(),
            2,
            "must include file A (primary) and file B (edit), not file C"
        );
        assert_eq!(files[0].field("path").as_str(), "/virtual/a.zil");
        assert_eq!(files[1].field("path").as_str(), "/virtual/b.zil");

        let d0 = &parsed.field("diagnostics").as_arr()[0];
        assert_eq!(
            d0.field("message").as_str(),
            "conflict with \"quotes\" and \\backslash\\\t\x01"
        );
        let rel = &d0.field("related").as_arr()[0];
        assert_eq!(rel.field("file_id"), &JsonValue::Null);
        assert_eq!(rel.field("byte_start"), &JsonValue::Null);
        assert_eq!(rel.field("ir").field("function").as_i64(), 3);
        assert_eq!(rel.field("ir").field("block").as_i64(), 2);
        assert_eq!(rel.field("ir").field("instruction"), &JsonValue::Null);
        assert_eq!(rel.field("context").as_arr().len(), 0);

        let edit = &d0.field("suggestions").as_arr()[0].field("edits").as_arr()[0];
        assert_eq!(edit.field("file_id").as_i64(), 1);
        assert_eq!(
            edit.field("file_sha256").as_str(),
            Fingerprint::of(text_b.as_bytes()).to_hex()
        );
        assert_eq!(edit.field("expected_text").as_str(), "fn");

        // max_diagnostics: Some(0) drops diagnostics and referenced files while recording truncation.
        let zero_json = render_compact_json(
            &report,
            &CompactJsonOptions {
                max_diagnostics: Some(0),
                ..CompactJsonOptions::default()
            },
            Some(&overrides),
        );
        let zero = JsonParser::parse_all(&zero_json);
        assert_eq!(zero.field("total_diagnostics").as_i64(), 1);
        assert_eq!(zero.field("returned_diagnostics").as_i64(), 0);
        assert!(zero.field("truncated").as_bool());
        assert!(zero.field("files").as_arr().is_empty());
        assert!(zero.field("diagnostics").as_arr().is_empty());

        // Spanless diagnostic yields primary: null and empty files array.
        let mut spanless_report = base_report(ResultCategory::SafeReject, Phase::Driver);
        spanless_report.diagnostics.push(Diagnostic::error(
            Phase::Driver,
            "E-PROJECT-ENTRY",
            None,
            "missing entry",
        ));
        let spanless = JsonParser::parse_all(&render_compact_json(
            &spanless_report,
            &CompactJsonOptions::default(),
            None,
        ));
        assert!(spanless.field("files").as_arr().is_empty());
        assert_eq!(
            spanless.field("diagnostics").as_arr()[0].field("primary"),
            &JsonValue::Null
        );

        // Success with warning in `report.warnings` keeps ok: true while emitting the warning;
        // empty file produces standard empty SHA-256 and empty context.
        let mut warn_report = base_report(ResultCategory::Success, Phase::Verify);
        warn_report
            .source_files
            .insert(FileId(2), "/virtual/c.zil".into());
        warn_report.warnings.push(Diagnostic::warning(
            Phase::Parse,
            "W-EMPTY",
            Some(Span::new(FileId(2), 0, 0)),
            "empty file warning",
        ));
        let warn_parsed = JsonParser::parse_all(&render_compact_json(
            &warn_report,
            &CompactJsonOptions::default(),
            Some(&overrides),
        ));
        assert!(warn_parsed.field("ok").as_bool());
        assert_eq!(warn_parsed.field("check_completeness").as_str(), "complete");
        assert_eq!(warn_parsed.field("total_diagnostics").as_i64(), 1);
        assert_eq!(
            warn_parsed.field("files").as_arr()[0]
                .field("sha256")
                .as_str(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            warn_parsed.field("diagnostics").as_arr()[0]
                .field("primary")
                .field("context")
                .as_arr()
                .len(),
            0
        );

        // Success status with non-empty `report.diagnostics` must report ok: false.
        let mut inconsistent = base_report(ResultCategory::Success, Phase::Types);
        inconsistent.diagnostics.push(Diagnostic::error(
            Phase::Types,
            "E-UNEXPECTED",
            None,
            "diagnostic present",
        ));
        let inconsistent_parsed = JsonParser::parse_all(&render_compact_json(
            &inconsistent,
            &CompactJsonOptions::default(),
            None,
        ));
        assert!(!inconsistent_parsed.field("ok").as_bool());
    }
}
