//! Opt-in semantic completion catalog and query engine for E8-B.
//!
//! Design invariants:
//! - Strictly opt-in: built ONLY inside [`crate::semantic_index::SemanticIndex`]
//!   (never allocated or executed on ordinary CLI `check`, `build`, or `prove`).
//! - Zero Layer-1 `zil-check` verification: completion queries operate purely on
//!   the immutable semantic snapshot (including `PartialWithErrors` snapshots).
//! - Single-authority semantics: receiver types come from real type inference
//!   (`ThirFn` + opt-in tolerant member receiver capture), visibility comes from
//!   `Items` (`ModuleScope::publics`, `FieldDecl::public`, `InlineMethodDecl::public`,
//!   `InherentMethodDecl::public`), and dot/member positions come from parser-emitted
//!   `SyntaxNameSpans`.
//! - Cross-entry declaration safety: every declared candidate carries a stable
//!   [`SymbolId`] and [`SymbolLocation`] whose `file` and `selection_span` are valid
//!   byte slices inside the snapshot's source table.

use std::collections::{BTreeMap, HashMap, HashSet};

use zil_base::{FileId, Span};

use crate::semantic_index::{
    SymbolId, SymbolKind, SymbolLocation, SymbolRecord, shift_span, span_contains_inclusive,
};

/// How a completion query was triggered by the caller/editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompletionTrigger {
    /// Manual invocation or typing an identifier prefix.
    #[default]
    Invoked,
    /// Triggered immediately after typing a trigger character (such as `'.'`).
    TriggerCharacter(char),
    /// Re-querying an incomplete completion list.
    Incomplete,
}

/// Visibility classification of a completion candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CompletionVisibility {
    /// Visible across module boundaries (`pub`).
    Public,
    /// Restricted to its declaring module.
    Private,
    /// Function-local binding, parameter, or generic parameter.
    Local,
}

/// Reason a completion query could not be evaluated at the requested cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionUnavailableReason {
    /// Target file is not part of the project snapshot for the requested entry.
    TargetFileNotInProject,
    /// Cursor byte offset exceeds the target file's byte length.
    OffsetOutOfBounds,
    /// Cursor byte offset does not fall on a UTF-8 character boundary.
    OffsetNotCharBoundary,
}

/// One semantic completion candidate returned by the compiler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionCandidate {
    /// Identifier text to insert/replace.
    pub name: String,
    /// Semantic symbol kind (Local, Param, Field, Method, Function, Struct, etc.).
    pub kind: SymbolKind,
    /// Formatted ZIL type (for example `i32`, `Part`, `fn(self^) -> i32`).
    pub ty: String,
    /// Full callable signature when applicable (for example `pub fn read(self^) -> i32`).
    pub signature: Option<String>,
    /// Concise single-line display detail for editor lists (always non-empty).
    pub detail: String,
    /// Visibility of the candidate.
    pub visibility: CompletionVisibility,
    /// Stable collision-free symbol identity when backed by a declaration.
    pub symbol: Option<SymbolId>,
    /// Source declaration location (`file` + `full_span` + `selection_span`) when
    /// backed by a source declaration in the snapshot.
    pub declaration: Option<SymbolLocation>,
    /// Optional container/owner description (for example `"struct Part"`, `"module model"`).
    pub container: Option<String>,
}

/// Result of a semantic completion query at a cursor position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionResult {
    /// Exact single-line byte span in the target file to replace (zero-width right
    /// after `.` or empty identifier; full identifier token span for mid-token edits).
    pub replace_span: Span,
    /// `true` when the result list was truncated by `max_items`.
    pub is_incomplete: bool,
    /// Deterministically ordered semantic candidates (highest relevance first).
    pub items: Vec<CompletionCandidate>,
}

/// Compact internal candidate record stored inside [`CompletionCatalog`] and
/// [`FnCompletionData`].
#[derive(Clone, Debug)]
pub(crate) struct CompletionItemRecord {
    pub(crate) name: String,
    pub(crate) kind: SymbolKind,
    pub(crate) ty: String,
    pub(crate) signature: Option<String>,
    pub(crate) detail: String,
    pub(crate) visibility: CompletionVisibility,
    pub(crate) symbol: Option<SymbolId>,
    pub(crate) location: Option<SymbolLocation>,
    pub(crate) container: Option<String>,
    pub(crate) decl_module: String,
    pub(crate) has_self: bool,
    pub(crate) is_trait_method: bool,
    pub(crate) is_record_variant: bool,
    /// Canonical ADT key (`"{mod_path}::{adt_name}"`) of this item's type (or
    /// return type for functions/methods) after peeling borrow/pointer wrappers.
    pub(crate) adt_key: Option<String>,
    /// Canonical ADT key of the element type when this item is an array, slice, or Vec.
    pub(crate) elem_adt_key: Option<String>,
}

impl CompletionItemRecord {
    fn to_candidate(&self, top_symbols: &BTreeMap<SymbolId, SymbolRecord>) -> CompletionCandidate {
        // Refresh declaration location from current `top_symbols` when available so
        // shifted/reused fragments always report up-to-date spans for top-level items.
        let declaration = self
            .symbol
            .as_ref()
            .and_then(|id| top_symbols.get(id).map(|rec| rec.location.clone()))
            .or_else(|| self.location.clone());
        CompletionCandidate {
            name: self.name.clone(),
            kind: self.kind,
            ty: self.ty.clone(),
            signature: self.signature.clone(),
            detail: self.detail.clone(),
            visibility: self.visibility,
            symbol: self.symbol.clone(),
            declaration,
            container: self.container.clone(),
        }
    }

    fn shifted(&self, old_file: FileId, new_file: FileId, delta: isize) -> Self {
        let mut out = self.clone();
        if let Some(loc) = &mut out.location
            && loc.file == old_file
        {
            loc.file = new_file;
            loc.full_span = shift_span(loc.full_span, old_file, new_file, delta);
            loc.selection_span = shift_span(loc.selection_span, old_file, new_file, delta);
        }
        out
    }
}

/// One imported module alias visible in a file (`import foo.bar [as alias];`).
#[derive(Clone, Debug)]
pub(crate) struct ImportCompletionEntry {
    pub(crate) alias: String,
    pub(crate) target_module_path: String,
    pub(crate) symbol: Option<SymbolId>,
    pub(crate) location: Option<SymbolLocation>,
}

/// Module-level ADT member catalog (fields, variants, inherent & trait methods).
#[derive(Clone, Debug, Default)]
pub(crate) struct AdtCompletionCatalog {
    pub(crate) module_path: String,
    pub(crate) is_enum: bool,
    pub(crate) fields: Vec<CompletionItemRecord>,
    pub(crate) variants: Vec<CompletionItemRecord>,
    pub(crate) methods: Vec<CompletionItemRecord>,
    /// Inherent and trait impl methods on generic ADTs (kept separate from `methods`
    /// so generic completion continues to enforce instantiation-exact filtering while
    /// formal semantic resolution can look up all declared methods on the ADT).
    pub(crate) generic_impl_methods: Vec<CompletionItemRecord>,
}

/// Program-wide completion catalog stored on [`crate::semantic_index::SemanticIndex`].
#[derive(Clone, Debug, Default)]
pub(crate) struct CompletionCatalog {
    /// `FileId` -> canonical dot-separated module path (`""` for entry module).
    pub(crate) file_module_path: BTreeMap<FileId, String>,
    /// Canonical module path -> all declared module-level items in declaration order.
    pub(crate) module_items: BTreeMap<String, Vec<CompletionItemRecord>>,
    /// `FileId` -> imported module aliases visible in that file.
    pub(crate) file_imports: BTreeMap<FileId, Vec<ImportCompletionEntry>>,
    /// Canonical ADT key (`"{mod_path}::{name}"`) -> fields, variants, and methods.
    pub(crate) adt_members: BTreeMap<String, AdtCompletionCatalog>,
}

/// Lexical scope binding recorded on a function fragment.
#[derive(Clone, Debug)]
pub(crate) struct LocalScopeBinding {
    pub(crate) record: CompletionItemRecord,
    pub(crate) scope_span: Span,
    /// Byte offset at which this binding becomes visible (after its initializer).
    pub(crate) available_from: usize,
    /// Lexical block nesting depth (`0` for function parameters / root block).
    pub(crate) depth: u32,
}

impl LocalScopeBinding {
    fn shifted(&self, old_file: FileId, new_file: FileId, delta: isize) -> Self {
        let available_from = if self.scope_span.file == old_file {
            self.available_from
                .checked_add_signed(delta)
                .unwrap_or(self.available_from)
        } else {
            self.available_from
        };
        Self {
            record: self.record.shifted(old_file, new_file, delta),
            scope_span: shift_span(self.scope_span, old_file, new_file, delta),
            available_from,
            depth: self.depth,
        }
    }
}

/// Resolved semantic receiver target for a member completion site (`receiver.`).
#[derive(Clone, Debug)]
pub(crate) enum MemberCompletionTarget {
    /// Module qualifier (`model.`, `model.re()`).
    Module { target_module_path: String },
    /// Value of a struct or enum type (`p.`, `p.va`, `p.re()`, `make().`).
    ValueAdt {
        adt_key: String,
        /// Pre-instantiated member list when the receiver has concrete generic args
        /// (for example `Box<i32>`), formatted with real compiler type substitution.
        instantiated: Option<Vec<CompletionItemRecord>>,
    },
    /// Static type/enum qualifier (`Part.`, `Color.`, `Part.<i32>.`).
    StaticAdt {
        adt_key: String,
        instantiated: Option<Vec<CompletionItemRecord>>,
    },
    /// Tuple value (`tup.0`, `tup.1`).
    Tuple { elem_tys: Vec<String> },
    /// Member expression whose receiver could not be resolved to a known
    /// module, ADT, or tuple (for example `missing.`). Preserving a
    /// parser-anchored site prevents falling back to unrelated lexical locals.
    Unresolved,
}

/// One parser-anchored dot/member expression inside a function body.
#[derive(Clone, Debug)]
pub(crate) struct MemberAccessSite {
    pub(crate) expr_span: Span,
    pub(crate) object_span: Span,
    pub(crate) dot_span: Span,
    pub(crate) member_span: Option<Span>,
    pub(crate) is_call: bool,
    pub(crate) target: MemberCompletionTarget,
}

impl MemberAccessSite {
    fn shifted(&self, old_file: FileId, new_file: FileId, delta: isize) -> Self {
        Self {
            expr_span: shift_span(self.expr_span, old_file, new_file, delta),
            object_span: shift_span(self.object_span, old_file, new_file, delta),
            dot_span: shift_span(self.dot_span, old_file, new_file, delta),
            member_span: self
                .member_span
                .map(|sp| shift_span(sp, old_file, new_file, delta)),
            is_call: self.is_call,
            target: self.target.clone(),
        }
    }
}

/// Per-function completion metadata stored on `FnSemanticFragment` so unchanged
/// functions reuse completion metadata in O(1) alongside E7.6 navigation fragments.
#[derive(Clone, Debug, Default)]
pub(crate) struct FnCompletionData {
    pub(crate) module_path: String,
    pub(crate) body_span: Span,
    pub(crate) generic_params: Vec<CompletionItemRecord>,
    pub(crate) local_bindings: Vec<LocalScopeBinding>,
    pub(crate) member_sites: Vec<MemberAccessSite>,
}

impl FnCompletionData {
    pub(crate) fn finalize(&mut self) {
        self.member_sites
            .sort_by_key(|s| (s.dot_span.start, s.expr_span.start, s.expr_span.end));
    }

    pub(crate) fn shifted(&self, old_file: FileId, new_file: FileId, delta: isize) -> Self {
        Self {
            module_path: self.module_path.clone(),
            body_span: shift_span(self.body_span, old_file, new_file, delta),
            generic_params: self
                .generic_params
                .iter()
                .map(|g| g.shifted(old_file, new_file, delta))
                .collect(),
            local_bindings: self
                .local_bindings
                .iter()
                .map(|b| b.shifted(old_file, new_file, delta))
                .collect(),
            member_sites: self
                .member_sites
                .iter()
                .map(|m| m.shifted(old_file, new_file, delta))
                .collect(),
        }
    }
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

/// Computes the identifier token range `(start, end)` surrounding `byte_offset`
/// on the same line, plus the typed prefix `&text[start..byte_offset]`.
fn identifier_range_at(text: &str, byte_offset: usize) -> (usize, usize) {
    let mut start = byte_offset;
    for (idx, ch) in text[..byte_offset].char_indices().rev() {
        if is_ident_continue(ch) {
            start = idx;
        } else {
            break;
        }
    }
    let mut end = byte_offset;
    for (rel, ch) in text[byte_offset..].char_indices() {
        if is_ident_continue(ch) {
            end = byte_offset + rel + ch.len_utf8();
        } else {
            break;
        }
    }
    if start < end {
        let first = text[start..end].chars().next();
        if first.is_some_and(|c| !is_ident_start(c)) {
            return (byte_offset, byte_offset);
        }
    }
    (start, end)
}

/// Returns `true` if `s` consists solely of whitespace and ZIL comments (`//...` or `/*...*/`).
fn is_trivia_only(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        return false;
    }
    true
}

/// Returns `true` if `byte_offset` lies inside a comment or string/char literal.
fn offset_in_comment_or_string(text: &str, byte_offset: usize) -> bool {
    let bytes = text.as_bytes();
    let limit = byte_offset.min(bytes.len());
    let mut i = 0usize;
    while i < limit {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                if i == limit {
                    return true;
                }
                i += 1;
            }
            if limit <= i && limit > 0 && bytes.get(limit.saturating_sub(1)) != Some(&b'\n') {
                return true;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if limit > start && (depth > 0 || limit < i) {
                return true;
            }
            continue;
        }
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if limit > start && (!closed || limit < i) {
                return true;
            }
            continue;
        }
        if bytes[i] == b'\'' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < bytes.len() && bytes[i] != b'\n' {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if limit > start && (!closed || limit < i) {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
}

/// Returns `true` when the non-trivia token immediately preceding `ident_start` is a
/// single `.` member operator (and not a `..` range operator).
fn preceded_by_member_dot(text: &str, ident_start: usize) -> bool {
    let bytes = text.as_bytes();
    let limit = ident_start.min(bytes.len());
    let mut i = 0usize;
    let mut last_non_trivia: Option<usize> = None;
    let mut prev_non_trivia: Option<usize> = None;
    while i < limit {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if i + 1 < limit && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < limit && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < limit && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < limit && depth > 0 {
                if i + 1 < limit && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < limit && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < limit {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(limit);
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_non_trivia = last_non_trivia;
            last_non_trivia = Some(start);
            continue;
        }
        if bytes[i] == b'\'' {
            let start = i;
            i += 1;
            while i < limit && bytes[i] != b'\n' {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(limit);
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_non_trivia = last_non_trivia;
            last_non_trivia = Some(start);
            continue;
        }
        prev_non_trivia = last_non_trivia;
        last_non_trivia = Some(i);
        i += 1;
    }
    let Some(dot_idx) = last_non_trivia else {
        return false;
    };
    if bytes[dot_idx] != b'.' {
        return false;
    }
    // Reject `..` / `..=` range operators (adjacent `.` bytes).
    if prev_non_trivia.is_some_and(|p| p + 1 == dot_idx && bytes[p] == b'.') {
        return false;
    }
    true
}

fn prefix_match_rank(name: &str, prefix: &str, prefix_lower: &str) -> Option<u8> {
    if prefix.is_empty() {
        return Some(0);
    }
    if name == prefix {
        return Some(0);
    }
    if name.starts_with(prefix) {
        return Some(1);
    }
    if name.to_ascii_lowercase().starts_with(prefix_lower) {
        return Some(2);
    }
    None
}

/// Evaluates semantic completion at `(file, byte_offset)` using the prebuilt
/// [`CompletionCatalog`] and enclosing [`FnCompletionData`] fragments.
#[allow(clippy::too_many_arguments)]
pub(crate) fn query_completion(
    catalog: &CompletionCatalog,
    top_symbols: &BTreeMap<SymbolId, SymbolRecord>,
    enclosing_fns: &[&FnCompletionData],
    file: FileId,
    text: &str,
    byte_offset: usize,
    trigger: CompletionTrigger,
    max_items: Option<usize>,
) -> Result<CompletionResult, CompletionUnavailableReason> {
    if byte_offset > text.len() {
        return Err(CompletionUnavailableReason::OffsetOutOfBounds);
    }
    if !text.is_char_boundary(byte_offset) {
        return Err(CompletionUnavailableReason::OffsetNotCharBoundary);
    }

    let (ident_start, ident_end) = identifier_range_at(text, byte_offset);
    let default_replace = Span::new(file, ident_start, ident_end);

    if offset_in_comment_or_string(text, byte_offset) {
        return Ok(CompletionResult {
            replace_span: Span::new(file, byte_offset, byte_offset),
            is_incomplete: false,
            items: Vec::new(),
        });
    }

    // 1. Check whether the cursor is at a parser-anchored member completion site (`obj.`, `obj.va|x`, `obj.re|()`).
    let mut best_member: Option<(&FnCompletionData, &MemberAccessSite, Span, &str)> = None;
    for fn_data in enclosing_fns {
        for site in &fn_data.member_sites {
            if site.dot_span.file != file || byte_offset < site.dot_span.end {
                continue;
            }
            if let Some(mspan) = site.member_span {
                if byte_offset >= mspan.start && byte_offset <= mspan.end {
                    let prefix = text.get(mspan.start..byte_offset).unwrap_or("");
                    let take = best_member
                        .is_none_or(|(_, prev, _, _)| site.dot_span.end >= prev.dot_span.end);
                    if take {
                        best_member = Some((fn_data, site, mspan, prefix));
                    }
                } else if byte_offset < mspan.start
                    && text
                        .get(site.dot_span.end..byte_offset)
                        .is_some_and(is_trivia_only)
                {
                    let replace = Span::new(file, byte_offset, byte_offset);
                    let take = best_member
                        .is_none_or(|(_, prev, _, _)| site.dot_span.end >= prev.dot_span.end);
                    if take {
                        best_member = Some((fn_data, site, replace, ""));
                    }
                }
            } else if text
                .get(site.dot_span.end..byte_offset)
                .is_some_and(is_trivia_only)
            {
                let replace = Span::new(file, byte_offset, byte_offset);
                let take = best_member
                    .is_none_or(|(_, prev, _, _)| site.dot_span.end >= prev.dot_span.end);
                if take {
                    best_member = Some((fn_data, site, replace, ""));
                }
            }
        }
    }

    if let Some((fn_data, site, replace_span, prefix)) = best_member {
        let caller_mod = &fn_data.module_path;
        let items = collect_member_candidates(
            catalog,
            top_symbols,
            caller_mod,
            &site.target,
            site.is_call,
            prefix,
            max_items,
        );
        return Ok(CompletionResult {
            replace_span,
            is_incomplete: items.1,
            items: items.0,
        });
    }

    // If explicitly triggered on `.` or immediately preceded by a member `.`,
    // do NOT pollute member completion with unrelated lexical variables.
    if matches!(trigger, CompletionTrigger::TriggerCharacter('.'))
        || preceded_by_member_dot(text, ident_start)
    {
        return Ok(CompletionResult {
            replace_span: default_replace,
            is_incomplete: false,
            items: Vec::new(),
        });
    }

    // 2. Lexical completion (locals/params > generic params > module items > imports).
    let prefix = text.get(ident_start..byte_offset).unwrap_or("");
    let prefix_lower = prefix.to_ascii_lowercase();
    let caller_mod = enclosing_fns
        .first()
        .map(|f| f.module_path.as_str())
        .or_else(|| catalog.file_module_path.get(&file).map(String::as_str))
        .unwrap_or("");

    let mut ranked: Vec<(u8, u8, usize, CompletionCandidate)> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut order = 0usize;

    // 2a. Function-local bindings & parameters (innermost scope first, latest shadowing first).
    let mut active_locals: Vec<&LocalScopeBinding> = Vec::new();
    for fn_data in enclosing_fns {
        for b in &fn_data.local_bindings {
            if span_contains_inclusive(b.scope_span, byte_offset) && b.available_from <= ident_start
            {
                active_locals.push(b);
            }
        }
    }
    active_locals.sort_by(|a, b| {
        b.depth
            .cmp(&a.depth)
            .then_with(|| b.available_from.cmp(&a.available_from))
            .then_with(|| a.record.name.cmp(&b.record.name))
    });
    for b in active_locals {
        if !seen_names.insert(b.record.name.clone()) {
            continue;
        }
        if let Some(mrank) = prefix_match_rank(&b.record.name, prefix, &prefix_lower) {
            ranked.push((mrank, 0, order, b.record.to_candidate(top_symbols)));
            order += 1;
        }
    }

    // 2b. Function / host generic parameters in scope.
    for fn_data in enclosing_fns {
        for gp in &fn_data.generic_params {
            if !seen_names.insert(gp.name.clone()) {
                continue;
            }
            if let Some(mrank) = prefix_match_rank(&gp.name, prefix, &prefix_lower) {
                ranked.push((mrank, 1, order, gp.to_candidate(top_symbols)));
                order += 1;
            }
        }
    }

    // 2c. Current module items (both public and private).
    if let Some(mod_items) = catalog.module_items.get(caller_mod) {
        for item in mod_items {
            if !seen_names.insert(item.name.clone()) {
                continue;
            }
            if let Some(mrank) = prefix_match_rank(&item.name, prefix, &prefix_lower) {
                ranked.push((mrank, 2, order, item.to_candidate(top_symbols)));
                order += 1;
            }
        }
    }

    // 2d. Imported module aliases visible in this file.
    if let Some(imports) = catalog.file_imports.get(&file) {
        for imp in imports {
            if !seen_names.insert(imp.alias.clone()) {
                continue;
            }
            if let Some(mrank) = prefix_match_rank(&imp.alias, prefix, &prefix_lower) {
                let display_target = if imp.target_module_path.is_empty() {
                    "main"
                } else {
                    imp.target_module_path.as_str()
                };
                let detail = format!("module {display_target}");
                let declaration = imp.location.clone().or_else(|| {
                    imp.symbol
                        .as_ref()
                        .and_then(|id| top_symbols.get(id).map(|rec| rec.location.clone()))
                });
                ranked.push((
                    mrank,
                    3,
                    order,
                    CompletionCandidate {
                        name: imp.alias.clone(),
                        kind: SymbolKind::Module,
                        ty: detail.clone(),
                        signature: Some(detail.clone()),
                        detail,
                        visibility: CompletionVisibility::Local,
                        symbol: imp.symbol.clone(),
                        declaration,
                        container: None,
                    },
                ));
                order += 1;
            }
        }
    }

    let (items, is_incomplete) = finalize_ranked_candidates(ranked, max_items);
    Ok(CompletionResult {
        replace_span: default_replace,
        is_incomplete,
        items,
    })
}

fn value_adt_member_tier(item: &CompletionItemRecord, is_call: bool) -> u8 {
    match item.kind {
        SymbolKind::Field => {
            if is_call {
                2
            } else {
                0
            }
        }
        SymbolKind::Method if !item.is_trait_method => {
            if is_call {
                0
            } else {
                1
            }
        }
        SymbolKind::Method => {
            if is_call {
                1
            } else {
                2
            }
        }
        SymbolKind::EnumVariant => 3,
        SymbolKind::Module
        | SymbolKind::Import
        | SymbolKind::Function
        | SymbolKind::ForeignFunction
        | SymbolKind::Struct
        | SymbolKind::Enum
        | SymbolKind::Trait
        | SymbolKind::TypeAlias
        | SymbolKind::Const
        | SymbolKind::Param
        | SymbolKind::Local
        | SymbolKind::GenericParam => 4,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_member_candidates(
    catalog: &CompletionCatalog,
    top_symbols: &BTreeMap<SymbolId, SymbolRecord>,
    caller_mod: &str,
    target: &MemberCompletionTarget,
    is_call: bool,
    prefix: &str,
    max_items: Option<usize>,
) -> (Vec<CompletionCandidate>, bool) {
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut ranked: Vec<(u8, u8, usize, CompletionCandidate)> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut order = 0usize;

    match target {
        MemberCompletionTarget::Module { target_module_path } => {
            if let Some(items) = catalog.module_items.get(target_module_path) {
                let same_mod = caller_mod == target_module_path;
                for item in items {
                    if !same_mod && item.visibility != CompletionVisibility::Public {
                        continue;
                    }
                    if !seen_names.insert(item.name.clone()) {
                        continue;
                    }
                    if let Some(mrank) = prefix_match_rank(&item.name, prefix, &prefix_lower) {
                        let tier = match item.kind {
                            SymbolKind::Function | SymbolKind::ForeignFunction => 0,
                            SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Trait
                            | SymbolKind::TypeAlias => 1,
                            SymbolKind::Module
                            | SymbolKind::Import
                            | SymbolKind::Method
                            | SymbolKind::EnumVariant
                            | SymbolKind::Field
                            | SymbolKind::Const
                            | SymbolKind::Param
                            | SymbolKind::Local
                            | SymbolKind::GenericParam => 2,
                        };
                        ranked.push((mrank, tier, order, item.to_candidate(top_symbols)));
                        order += 1;
                    }
                }
            }
        }
        MemberCompletionTarget::ValueAdt {
            adt_key,
            instantiated,
        } => {
            let mut eligible: Vec<(u8, usize, &CompletionItemRecord)> = Vec::new();
            if let Some(items) = instantiated {
                for (idx, item) in items.iter().enumerate() {
                    if item.kind == SymbolKind::EnumVariant && (item.is_record_variant || is_call) {
                        continue;
                    }
                    let visible = item.is_trait_method
                        || caller_mod == item.decl_module
                        || item.visibility == CompletionVisibility::Public;
                    if !visible {
                        continue;
                    }
                    eligible.push((value_adt_member_tier(item, is_call), idx, item));
                }
            } else if let Some(adt) = catalog.adt_members.get(adt_key) {
                let same_adt_mod = caller_mod == adt.module_path;
                let mut decl_idx = 0usize;
                for field in &adt.fields {
                    if same_adt_mod || field.visibility == CompletionVisibility::Public {
                        eligible.push((value_adt_member_tier(field, is_call), decl_idx, field));
                    }
                    decl_idx += 1;
                }
                for method in &adt.methods {
                    if !method.has_self {
                        continue;
                    }
                    let visible = method.is_trait_method
                        || caller_mod == method.decl_module
                        || method.visibility == CompletionVisibility::Public;
                    if visible {
                        eligible.push((value_adt_member_tier(method, is_call), decl_idx, method));
                    }
                    decl_idx += 1;
                }
                if adt.is_enum && !is_call {
                    for variant in &adt.variants {
                        if !variant.is_record_variant {
                            eligible.push((
                                value_adt_member_tier(variant, is_call),
                                decl_idx,
                                variant,
                            ));
                        }
                        decl_idx += 1;
                    }
                }
            }
            // Apply applicability & call-vs-field resolution priority BEFORE deduplicating by name.
            eligible.sort_by_key(|&(tier, idx, _)| (tier, idx));
            for (tier, _, item) in eligible {
                if !seen_names.insert(item.name.clone()) {
                    continue;
                }
                if let Some(mrank) = prefix_match_rank(&item.name, prefix, &prefix_lower) {
                    ranked.push((mrank, tier, order, item.to_candidate(top_symbols)));
                    order += 1;
                }
            }
        }
        MemberCompletionTarget::StaticAdt {
            adt_key,
            instantiated,
        } => {
            if let Some(items) = instantiated {
                for item in items {
                    let visible = item.is_trait_method
                        || caller_mod == item.decl_module
                        || item.visibility == CompletionVisibility::Public;
                    if !visible || !seen_names.insert(item.name.clone()) {
                        continue;
                    }
                    if let Some(mrank) = prefix_match_rank(&item.name, prefix, &prefix_lower) {
                        let tier = match item.kind {
                            SymbolKind::EnumVariant => 0,
                            SymbolKind::Method if !item.is_trait_method => 1,
                            SymbolKind::Method
                            | SymbolKind::Module
                            | SymbolKind::Import
                            | SymbolKind::Function
                            | SymbolKind::ForeignFunction
                            | SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Field
                            | SymbolKind::Trait
                            | SymbolKind::TypeAlias
                            | SymbolKind::Const
                            | SymbolKind::Param
                            | SymbolKind::Local
                            | SymbolKind::GenericParam => 2,
                        };
                        ranked.push((mrank, tier, order, item.to_candidate(top_symbols)));
                        order += 1;
                    }
                }
            } else if let Some(adt) = catalog.adt_members.get(adt_key) {
                if adt.is_enum {
                    for variant in &adt.variants {
                        if !seen_names.insert(variant.name.clone()) {
                            continue;
                        }
                        if let Some(mrank) = prefix_match_rank(&variant.name, prefix, &prefix_lower)
                        {
                            ranked.push((mrank, 0, order, variant.to_candidate(top_symbols)));
                            order += 1;
                        }
                    }
                }
                for method in &adt.methods {
                    if method.has_self {
                        continue;
                    }
                    let visible = method.is_trait_method
                        || caller_mod == method.decl_module
                        || method.visibility == CompletionVisibility::Public;
                    if !visible || !seen_names.insert(method.name.clone()) {
                        continue;
                    }
                    if let Some(mrank) = prefix_match_rank(&method.name, prefix, &prefix_lower) {
                        let tier = if method.is_trait_method { 2 } else { 1 };
                        ranked.push((mrank, tier, order, method.to_candidate(top_symbols)));
                        order += 1;
                    }
                }
            }
        }
        MemberCompletionTarget::Tuple { elem_tys } => {
            for (idx, ty) in elem_tys.iter().enumerate() {
                let name = idx.to_string();
                if let Some(mrank) = prefix_match_rank(&name, prefix, &prefix_lower) {
                    ranked.push((
                        mrank,
                        0,
                        order,
                        CompletionCandidate {
                            name,
                            kind: SymbolKind::Field,
                            ty: ty.clone(),
                            signature: None,
                            detail: ty.clone(),
                            visibility: CompletionVisibility::Public,
                            symbol: None,
                            declaration: None,
                            container: Some("tuple".to_owned()),
                        },
                    ));
                    order += 1;
                }
            }
        }
        MemberCompletionTarget::Unresolved => {}
    }

    finalize_ranked_candidates(ranked, max_items)
}

fn finalize_ranked_candidates(
    mut ranked: Vec<(u8, u8, usize, CompletionCandidate)>,
    max_items: Option<usize>,
) -> (Vec<CompletionCandidate>, bool) {
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.name.cmp(&b.3.name))
    });
    let mut is_incomplete = false;
    if let Some(limit) = max_items
        && ranked.len() > limit
    {
        ranked.truncate(limit);
        is_incomplete = true;
    }
    let items = ranked.into_iter().map(|(_, _, _, c)| c).collect();
    (items, is_incomplete)
}

/// Deduplicates local scope bindings when the same local ID is recorded more than once.
pub(crate) fn dedup_local_bindings(bindings: &mut Vec<LocalScopeBinding>) {
    let mut seen: HashMap<Option<SymbolId>, usize> = HashMap::new();
    let mut out = Vec::with_capacity(bindings.len());
    for b in bindings.drain(..) {
        if let Some(sym) = &b.record.symbol {
            if let Some(&idx) = seen.get(&Some(sym.clone())) {
                // Keep the binding with the larger scope span if duplicated.
                let existing: &LocalScopeBinding = &out[idx];
                if b.scope_span.end.saturating_sub(b.scope_span.start)
                    > existing
                        .scope_span
                        .end
                        .saturating_sub(existing.scope_span.start)
                {
                    out[idx] = b;
                }
                continue;
            }
            seen.insert(Some(sym.clone()), out.len());
        }
        out.push(b);
    }
    *bindings = out;
}
