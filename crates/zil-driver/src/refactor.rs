//! Semantic references, safe rename, and verified deterministic quick fixes.
//!
//! All refactoring and quick-fix queries operate exclusively over the compiler's
//! own [`SemanticIndex`] and [`InputView`] — never via string search or a second
//! semantic analyzer. Every automated edit (rename and machine-applicable quick fix)
//! checks exact original-text preconditions and is re-verified on an isolated
//! in-memory overlay snapshot before being returned to callers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zil_base::{Diagnostic, FileId, Fingerprint, Limits, ResultCategory, SourceUnit, Span};
use zil_typeck::semantic_index::{ReferenceKind, ResolvedSymbolTarget, SymbolId, SymbolKind};

use crate::input_view::{
    DiagnosticOutcome, FsInputView, InputError, InputFileState, InputSource, InputView,
    SourceOrigin, normalize_input_path,
};
use crate::refactor_formal;
use crate::semantic_query::{SemanticQueryOptions, SemanticQueryOutcome, SemanticQuerySnapshot};
use crate::{CompilationSession, CompileOptions};

/// In-memory overlay layered directly over any base [`InputView`] (preserving all
/// other unsaved buffers and disk fallbacks untouched for temporary re-verification).
struct PatchedInputView<'a> {
    base: &'a dyn InputView,
    revision: u64,
    patched: BTreeMap<PathBuf, InputSource>,
}

impl InputView for PatchedInputView<'_> {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn canonicalize(&self, path: &Path) -> PathBuf {
        let norm = normalize_input_path(path);
        if self.patched.contains_key(&norm) {
            return norm;
        }
        self.base.canonicalize(path)
    }

    fn file_state(&self, path: &Path) -> InputFileState {
        let norm = normalize_input_path(path);
        if self.patched.contains_key(&norm) {
            return InputFileState::Overlay;
        }
        let canon = self.base.canonicalize(path);
        if self.patched.contains_key(&canon) {
            return InputFileState::Overlay;
        }
        self.base.file_state(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.base.is_dir(path)
    }

    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        let norm = normalize_input_path(path);
        if let Some(src) = self.patched.get(&norm) {
            if src.text.len() > max_bytes {
                return Err(InputError::ResourceLimit(format!(
                    "source exceeds max_source_bytes ({max_bytes})"
                )));
            }
            return Ok(src.clone());
        }
        let canon = self.base.canonicalize(path);
        if let Some(src) = self.patched.get(&canon) {
            if src.text.len() > max_bytes {
                return Err(InputError::ResourceLimit(format!(
                    "source exceeds max_source_bytes ({max_bytes})"
                )));
            }
            return Ok(src.clone());
        }
        self.base.read_file(path, max_bytes)
    }
}

/// One verified source edit with an exact expected original text precondition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedTextEdit {
    pub path: PathBuf,
    pub file: FileId,
    pub span: Span,
    pub expected_text: String,
    pub new_text: String,
}

/// One semantic occurrence returned by [`SemanticQuerySnapshot::references_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReference {
    pub path: PathBuf,
    pub file: FileId,
    pub span: Span,
    pub is_declaration: bool,
    pub ref_kind: ReferenceKind,
}

/// Result of resolving semantic references for the symbol at a cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferencesResult {
    pub target: ResolvedSymbolTarget,
    pub declaration_path: PathBuf,
    pub declaration_fingerprint: Fingerprint,
    pub references: Vec<FileReference>,
}

/// Result of validating whether a symbol at a cursor can be safely renamed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrepareRenameResult {
    pub target: ResolvedSymbolTarget,
    pub declaration_path: PathBuf,
    pub declaration_fingerprint: Fingerprint,
    pub file: FileId,
    pub span: Span,
    pub placeholder: String,
}

/// Reason why a prepare-rename or rename request was conservatively rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameRejectReason {
    TargetFileNotInProject,
    NoSymbolAtCursor,
    ReadOnlySymbol(&'static str),
    InvalidIdentifier(String),
    KeywordConflict(String),
    UnchangedName,
    NameCollision(String),
    CrossFileAmbiguity(String),
    PostEditVerificationFailed(String),
    Cancelled,
}

impl RenameRejectReason {
    pub fn message(&self) -> String {
        match self {
            Self::TargetFileNotInProject => "target file is not part of the active project".into(),
            Self::NoSymbolAtCursor => "no renameable symbol at cursor".into(),
            Self::ReadOnlySymbol(why) => format!("symbol cannot be safely renamed: {why}"),
            Self::InvalidIdentifier(name) => format!("`{name}` is not a valid ZIL identifier"),
            Self::KeywordConflict(name) => format!("`{name}` is a reserved ZIL keyword"),
            Self::UnchangedName => "new name is identical to the current symbol name".into(),
            Self::NameCollision(detail) => format!("rename would cause a name collision: {detail}"),
            Self::CrossFileAmbiguity(detail) => format!("ambiguous cross-file rename: {detail}"),
            Self::PostEditVerificationFailed(detail) => {
                format!("rename rejected after temporary-snapshot verification: {detail}")
            }
            Self::Cancelled => "rename cancelled".into(),
        }
    }
}

/// Verified multi-file rename plan ready to apply atomically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenamePlan {
    pub target: ResolvedSymbolTarget,
    pub declaration_path: PathBuf,
    pub declaration_fingerprint: Fingerprint,
    pub new_name: String,
    pub edits: Vec<VerifiedTextEdit>,
}

/// Applicability tier for quick fixes and assisted code generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickFixApplicability {
    /// Verified on an isolated temporary snapshot to resolve the target issue without
    /// introducing new errors or widening safety/mutability/domain/trust permissions.
    MachineApplicable,
    /// Candidate edit whose semantics are likely intended but require user confirmation.
    NeedsConfirmation,
    /// Assisted code skeleton (e.g. missing struct fields, match arms, trait methods)
    /// containing explicit placeholders without fabricated values or catch-alls.
    AssistSkeleton,
    /// Manual guidance only (never auto-applied; carries no text edits).
    ExplainOnly,
}

impl QuickFixApplicability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MachineApplicable => "machine_applicable",
            Self::NeedsConfirmation => "needs_confirmation",
            Self::AssistSkeleton => "assist_skeleton",
            Self::ExplainOnly => "explain_only",
        }
    }
}

/// One deterministic quick fix returned by [`CompilationSession::code_actions_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeActionPlan {
    pub title: String,
    pub kind: &'static str,
    pub diagnostic_code: String,
    pub is_preferred: bool,
    pub applicability: QuickFixApplicability,
    pub edits: Vec<VerifiedTextEdit>,
}

/// Outcome of a session-level refactor query (`references_at` / `prepare_rename_at` / `rename_at`).
#[derive(Clone, Debug)]
pub enum RefactorOutcome<T> {
    Ready {
        snapshot: Arc<SemanticQuerySnapshot>,
        reused_snapshot: bool,
        result: T,
    },
    Rejected {
        snapshot: Arc<SemanticQuerySnapshot>,
        reused_snapshot: bool,
        reason: RenameRejectReason,
    },
    NonCommittable {
        outcome: DiagnosticOutcome,
        diagnostics: Vec<Diagnostic>,
    },
    Cancelled,
}

/// Reserved ZIL keywords and special names that cannot be used as user-defined identifiers.
pub fn is_zil_keyword(name: &str) -> bool {
    matches!(
        name,
        "as" | "break"
            | "const"
            | "continue"
            | "defer"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "go"
            | "if"
            | "impl"
            | "import"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mut"
            | "pub"
            | "return"
            | "select"
            | "self"
            | "Self"
            | "serial"
            | "struct"
            | "sync"
            | "trait"
            | "true"
            | "trust"
            | "type"
            | "unsafe"
            | "var"
            | "where"
            | "while"
            | "with"
            | "_"
            | "bool"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "f32"
            | "f64"
            | "char"
            | "str"
    )
}

/// Validates whether `name` is a syntactically legal, non-keyword ZIL identifier.
pub fn validate_new_identifier(name: &str) -> Result<(), RenameRejectReason> {
    if name.is_empty() {
        return Err(RenameRejectReason::InvalidIdentifier(name.to_owned()));
    }
    if is_zil_keyword(name) {
        return Err(RenameRejectReason::KeywordConflict(name.to_owned()));
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(RenameRejectReason::InvalidIdentifier(name.to_owned()));
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(RenameRejectReason::InvalidIdentifier(name.to_owned()));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(RenameRejectReason::InvalidIdentifier(name.to_owned()));
    }
    Ok(())
}

fn slice_span_text(text: &str, span: Span) -> Option<&str> {
    if span.start <= span.end && span.end <= text.len() {
        text.get(span.start..span.end)
    } else {
        None
    }
}

/// Applies non-overlapping verified text edits to `base_text`, checking exact
/// `expected_text` preconditions on every edit.
pub fn apply_verified_edits_to_text(
    base_text: &str,
    edits: &[VerifiedTextEdit],
) -> Result<String, String> {
    let mut ordered: Vec<&VerifiedTextEdit> = edits.iter().collect();
    ordered.sort_by_key(|e| (e.span.start, e.span.end));
    for w in ordered.windows(2) {
        if w[0].span.end > w[1].span.start {
            return Err(format!(
                "overlapping edits at {}..{} and {}..{}",
                w[0].span.start, w[0].span.end, w[1].span.start, w[1].span.end
            ));
        }
    }
    let mut out = String::with_capacity(base_text.len());
    let mut cursor = 0usize;
    for edit in ordered {
        let Some(actual) = slice_span_text(base_text, edit.span) else {
            return Err(format!(
                "edit span {}..{} out of UTF-8 bounds (len={})",
                edit.span.start,
                edit.span.end,
                base_text.len()
            ));
        };
        if actual != edit.expected_text {
            return Err(format!(
                "expected `{}` at {}..{}, found `{actual}`",
                edit.expected_text, edit.span.start, edit.span.end
            ));
        }
        out.push_str(&base_text[cursor..edit.span.start]);
        out.push_str(&edit.new_text);
        cursor = edit.span.end;
    }
    out.push_str(&base_text[cursor..]);
    Ok(out)
}

fn build_overlay_with_edits<'a>(
    snapshot: &SemanticQuerySnapshot,
    input: &'a dyn InputView,
    edits: &[VerifiedTextEdit],
    max_source_bytes: usize,
) -> Result<(PatchedInputView<'a>, BTreeMap<PathBuf, String>), String> {
    let mut by_path: BTreeMap<PathBuf, Vec<VerifiedTextEdit>> = BTreeMap::new();
    for edit in edits {
        by_path
            .entry(normalize_input_path(&edit.path))
            .or_default()
            .push(edit.clone());
    }
    let mut patched = BTreeMap::new();
    let mut updated_texts = BTreeMap::new();
    for (norm_path, file_edits) in by_path {
        let fid = file_edits[0].file;
        let orig_path = file_edits[0].path.clone();
        let (base_text, next_ver, extra_key): (Arc<str>, Option<i32>, Option<PathBuf>) =
            if let Some(src) = snapshot
                .source(fid)
                .filter(|s| normalize_input_path(&s.path) == norm_path)
            {
                let extra = (src.path != norm_path).then(|| src.path.clone());
                (
                    Arc::clone(&src.text),
                    src.version.map(|v| v.saturating_add(1)),
                    extra,
                )
            } else {
                let loaded = input
                    .read_file(&orig_path, max_source_bytes)
                    .or_else(|_| input.read_file(&norm_path, max_source_bytes))
                    .map_err(|err| {
                        format!("missing source for `{}` ({err:?})", norm_path.display())
                    })?;
                let canon = input.canonicalize(&orig_path);
                let extra = (canon != norm_path).then_some(canon);
                (
                    loaded.text,
                    loaded.version.map(|v| v.saturating_add(1)),
                    extra,
                )
            };
        let next_text = apply_verified_edits_to_text(&base_text, &file_edits)?;
        let input_src =
            InputSource::from_string(next_text.clone(), SourceOrigin::Overlay, next_ver);
        patched.insert(norm_path.clone(), input_src.clone());
        if let Some(extra) = extra_key {
            patched.insert(extra, input_src.clone());
        }
        if orig_path != norm_path {
            patched.insert(orig_path, input_src);
        }
        updated_texts.insert(norm_path, next_text);
    }
    let overlay = PatchedInputView {
        base: input,
        revision: input.revision().saturating_add(1),
        patched,
    };
    Ok((overlay, updated_texts))
}

fn declaration_identity(
    snapshot: &SemanticQuerySnapshot,
    target: &ResolvedSymbolTarget,
) -> Option<(PathBuf, Fingerprint)> {
    let src = snapshot.source(target.record.location.file)?;
    Some((src.path.clone(), src.fingerprint))
}

impl SemanticQuerySnapshot {
    /// Resolves all semantic references for the symbol at `(file, byte_offset)` using
    /// this frozen snapshot (plus inline and on-disk formal contracts) with zero
    /// recompilation and zero Layer-1 verification.
    pub fn references_at(
        &self,
        file: FileId,
        byte_offset: usize,
        include_declaration: bool,
    ) -> Option<ReferencesResult> {
        self.references_with_input(
            &FsInputView,
            Limits::default().max_source_bytes,
            file,
            byte_offset,
            include_declaration,
        )
    }

    /// Resolves all semantic references for the symbol at `(file, byte_offset)` across
    /// both runtime `.zil` files and formal contracts (inline `#spec`/`#inv`/`#proof`
    /// and open or on-disk `.zilp` sidecars read through `input`).
    pub fn references_with_input(
        &self,
        input: &dyn InputView,
        max_source_bytes: usize,
        file: FileId,
        byte_offset: usize,
        include_declaration: bool,
    ) -> Option<ReferencesResult> {
        let (target, raw_refs) =
            self.index()
                .references_at(file, byte_offset, include_declaration)?;
        let (declaration_path, declaration_fingerprint) = declaration_identity(self, &target)?;
        let mut references = Vec::with_capacity(raw_refs.len());
        let mut seen: BTreeSet<(PathBuf, usize, usize)> = BTreeSet::new();
        for r in raw_refs {
            let Some(src) = self.source(r.file) else {
                continue;
            };
            if !seen.insert((normalize_input_path(&src.path), r.span.start, r.span.end)) {
                continue;
            }
            references.push(FileReference {
                path: src.path.clone(),
                file: r.file,
                span: r.span,
                is_declaration: r.is_declaration,
                ref_kind: r.ref_kind,
            });
        }
        if let Ok(formal_occs) = refactor_formal::collect_formal_occurrences(
            self,
            input,
            max_source_bytes,
            &target,
            false,
        ) {
            for occ in formal_occs {
                if seen.insert((
                    normalize_input_path(&occ.path),
                    occ.span.start,
                    occ.span.end,
                )) {
                    references.push(FileReference {
                        path: occ.path,
                        file: occ.file,
                        span: occ.span,
                        is_declaration: false,
                        ref_kind: ReferenceKind::Normal,
                    });
                }
            }
        }
        Some(ReferencesResult {
            target,
            declaration_path,
            declaration_fingerprint,
            references,
        })
    }

    /// Validates whether the symbol at `(file, byte_offset)` can be safely renamed.
    pub fn prepare_rename_at(
        &self,
        file: FileId,
        byte_offset: usize,
    ) -> Result<PrepareRenameResult, RenameRejectReason> {
        let Some(src) = self.source(file) else {
            return Err(RenameRejectReason::TargetFileNotInProject);
        };
        let Some(target) = self.index().symbol_at(file, byte_offset) else {
            return Err(RenameRejectReason::NoSymbolAtCursor);
        };
        if target.ref_kind == ReferenceKind::Synthetic {
            return Err(RenameRejectReason::ReadOnlySymbol(
                "desugared or synthetic operator reference",
            ));
        }
        match target.record.id.kind {
            SymbolKind::Module => {
                return Err(RenameRejectReason::ReadOnlySymbol(
                    "module paths are bound to filesystem layout",
                ));
            }
            SymbolKind::ForeignFunction => {
                return Err(RenameRejectReason::ReadOnlySymbol(
                    "extern FFI symbol name is part of the external C ABI",
                ));
            }
            _ => {}
        }
        if is_zil_keyword(&target.record.name) {
            return Err(RenameRejectReason::ReadOnlySymbol(
                "built-in or reserved keyword",
            ));
        }
        for sym_id in &target.group_symbols {
            if let Some(rec) = self.index().symbol_info(sym_id)
                && let Some(decl_src) = self.source(rec.location.file)
                && decl_src.origin == SourceOrigin::EmbeddedStd
            {
                return Err(RenameRejectReason::ReadOnlySymbol(
                    "symbol is declared in embedded standard library",
                ));
            }
        }
        if let Some(why) = refactor_formal::reject_non_renameable_linkage(self, &target) {
            return Err(RenameRejectReason::ReadOnlySymbol(why));
        }
        let Some(tok) = slice_span_text(&src.text, target.origin_span) else {
            return Err(RenameRejectReason::NoSymbolAtCursor);
        };
        if tok != target.record.name {
            return Err(RenameRejectReason::ReadOnlySymbol(
                "cursor token does not match the symbol identifier",
            ));
        }
        let Some((declaration_path, declaration_fingerprint)) = declaration_identity(self, &target)
        else {
            return Err(RenameRejectReason::NoSymbolAtCursor);
        };
        let span = target.origin_span;
        let placeholder = target.record.name.clone();
        Ok(PrepareRenameResult {
            placeholder,
            target,
            declaration_path,
            declaration_fingerprint,
            file,
            span,
        })
    }

    /// Computes candidate text edits for renaming the symbol at `(file, byte_offset)` to
    /// `new_name` (including inline and on-disk formal contracts) and performs static
    /// same-scope collision checks. Callers MUST follow up with [`verify_rename_plan`]
    /// against an [`InputView`] before applying edits.
    pub fn plan_rename_unverified(
        &self,
        file: FileId,
        byte_offset: usize,
        new_name: &str,
    ) -> Result<RenamePlan, RenameRejectReason> {
        self.plan_rename_with_input(
            &FsInputView,
            Limits::default().max_source_bytes,
            file,
            byte_offset,
            new_name,
        )
    }

    /// Computes candidate text edits for renaming the symbol at `(file, byte_offset)` to
    /// `new_name` across runtime `.zil` files AND formal contracts (inline `#spec`/`#inv`/
    /// `#proof` and open or unopened `.zilp` sidecars read via `input`). Fails closed if
    /// any formal contract cannot be safely parsed or disambiguated.
    pub fn plan_rename_with_input(
        &self,
        input: &dyn InputView,
        max_source_bytes: usize,
        file: FileId,
        byte_offset: usize,
        new_name: &str,
    ) -> Result<RenamePlan, RenameRejectReason> {
        let prep = self.prepare_rename_at(file, byte_offset)?;
        let old_name = &prep.placeholder;
        if new_name == old_name {
            return Err(RenameRejectReason::UnchangedName);
        }
        validate_new_identifier(new_name)?;
        self.check_static_rename_collisions(&prep.target, new_name)?;

        let refs = self
            .index()
            .references_for(&prep.target.canonical_symbol, true);
        if refs.is_empty() {
            return Err(RenameRejectReason::NoSymbolAtCursor);
        }

        let mut edits = Vec::with_capacity(refs.len());
        let mut seen_spans: BTreeSet<(PathBuf, usize, usize)> = BTreeSet::new();
        for occ in refs {
            let Some(src) = self.source(occ.file) else {
                return Err(RenameRejectReason::CrossFileAmbiguity(
                    "occurrence references an unavailable source file".into(),
                ));
            };
            if src.origin == SourceOrigin::EmbeddedStd {
                return Err(RenameRejectReason::ReadOnlySymbol(
                    "occurrence is in embedded standard library",
                ));
            }
            let norm_path = normalize_input_path(&src.path);
            if !seen_spans.insert((norm_path, occ.span.start, occ.span.end)) {
                continue;
            }
            let Some(actual) = slice_span_text(&src.text, occ.span) else {
                return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                    "invalid byte span {}..{} in `{}`",
                    occ.span.start,
                    occ.span.end,
                    src.path.display()
                )));
            };
            if actual != old_name {
                return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                    "expected `{old_name}` in `{}` at {}..{}, found `{actual}`",
                    src.path.display(),
                    occ.span.start,
                    occ.span.end
                )));
            }
            let replacement = match occ.ref_kind {
                ReferenceKind::ShorthandFieldPun => format!("{new_name}: {old_name}"),
                ReferenceKind::ShorthandLocalPun => format!("{old_name}: {new_name}"),
                ReferenceKind::Normal => new_name.to_owned(),
                ReferenceKind::Synthetic => continue,
            };
            edits.push(VerifiedTextEdit {
                path: src.path.clone(),
                file: occ.file,
                span: occ.span,
                expected_text: old_name.clone(),
                new_text: replacement,
            });
        }

        // Collect formal-contract edits across inline `#spec`/`#inv`/`#proof`/`#lemma`
        // and companion `.zilp` sidecars (both open overlays and unopened disk files).
        let formal_occs = refactor_formal::collect_formal_occurrences(
            self,
            input,
            max_source_bytes,
            &prep.target,
            true,
        )?;
        let mut sidecar_texts: BTreeMap<PathBuf, Arc<str>> = BTreeMap::new();
        for occ in formal_occs {
            let norm_path = normalize_input_path(&occ.path);
            if !seen_spans.insert((norm_path.clone(), occ.span.start, occ.span.end)) {
                continue;
            }
            let text_ref: Arc<str> = if !occ.is_sidecar
                && let Some(src) = self.source(occ.file)
            {
                Arc::clone(&src.text)
            } else if let Some(cached) = sidecar_texts.get(&norm_path) {
                Arc::clone(cached)
            } else {
                let loaded = input
                    .read_file(&occ.path, max_source_bytes)
                    .map_err(|err| {
                        RenameRejectReason::PostEditVerificationFailed(format!(
                            "cannot read formal contract `{}`: {err:?}",
                            occ.path.display()
                        ))
                    })?;
                sidecar_texts.insert(norm_path.clone(), Arc::clone(&loaded.text));
                loaded.text
            };
            let Some(actual) = slice_span_text(&text_ref, occ.span) else {
                return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                    "invalid formal byte span {}..{} in `{}`",
                    occ.span.start,
                    occ.span.end,
                    occ.path.display()
                )));
            };
            if actual != old_name {
                return Err(RenameRejectReason::CrossFileAmbiguity(format!(
                    "expected `{old_name}` in formal contract `{}` at {}..{}, found `{actual}`",
                    occ.path.display(),
                    occ.span.start,
                    occ.span.end
                )));
            }
            edits.push(VerifiedTextEdit {
                path: occ.path,
                file: occ.file,
                span: occ.span,
                expected_text: old_name.clone(),
                new_text: new_name.to_owned(),
            });
        }

        // Deterministic order by path, then span start/end.
        edits.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.span.start.cmp(&b.span.start))
                .then_with(|| a.span.end.cmp(&b.span.end))
        });

        Ok(RenamePlan {
            target: prep.target,
            declaration_path: prep.declaration_path,
            declaration_fingerprint: prep.declaration_fingerprint,
            new_name: new_name.to_owned(),
            edits,
        })
    }

    fn check_static_rename_collisions(
        &self,
        target: &ResolvedSymbolTarget,
        new_name: &str,
    ) -> Result<(), RenameRejectReason> {
        let idx = self.index();
        let group: BTreeSet<&SymbolId> = target.group_symbols.iter().collect();
        match target.record.id.kind {
            SymbolKind::Local | SymbolKind::Param | SymbolKind::GenericParam => {
                let decl_loc = &target.record.location;
                for local in idx.local_symbols_at(decl_loc.file, decl_loc.selection_span.start) {
                    if !group.contains(&local.id) && local.name == new_name {
                        return Err(RenameRejectReason::NameCollision(format!(
                            "`{new_name}` is already declared in the same function scope"
                        )));
                    }
                }
            }
            SymbolKind::Field | SymbolKind::EnumVariant => {
                for (id, rec) in idx.all_top_symbols() {
                    if !group.contains(id)
                        && id.kind == target.record.id.kind
                        && id.module_path == target.record.id.module_path
                        && rec.container == target.record.container
                        && rec.name == new_name
                    {
                        return Err(RenameRejectReason::NameCollision(format!(
                            "`{new_name}` already exists in {}",
                            rec.container.as_deref().unwrap_or("container")
                        )));
                    }
                }
            }
            SymbolKind::Method => {
                // Check every container in the equivalence group (the trait + all implementing types).
                let mut containers: BTreeSet<(String, Option<String>)> = BTreeSet::new();
                for gid in &target.group_symbols {
                    if let Some(rec) = idx.symbol_info(gid) {
                        containers.insert((rec.id.module_path.clone(), rec.container.clone()));
                    }
                }
                for (id, rec) in idx.all_top_symbols() {
                    if !group.contains(id)
                        && id.kind == SymbolKind::Method
                        && rec.name == new_name
                        && containers.contains(&(rec.id.module_path.clone(), rec.container.clone()))
                    {
                        return Err(RenameRejectReason::NameCollision(format!(
                            "method `{new_name}` already exists in {}",
                            rec.container.as_deref().unwrap_or("container")
                        )));
                    }
                }
            }
            SymbolKind::Function
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Trait
            | SymbolKind::TypeAlias
            | SymbolKind::Const
            | SymbolKind::Import => {
                for (id, rec) in idx.all_top_symbols() {
                    if !group.contains(id)
                        && id.module_path == target.record.id.module_path
                        && matches!(
                            id.kind,
                            SymbolKind::Function
                                | SymbolKind::Struct
                                | SymbolKind::Enum
                                | SymbolKind::Trait
                                | SymbolKind::TypeAlias
                                | SymbolKind::Const
                                | SymbolKind::Import
                        )
                        && rec.name == new_name
                    {
                        return Err(RenameRejectReason::NameCollision(format!(
                            "top-level declaration `{new_name}` already exists in module `{}`",
                            if id.module_path.is_empty() {
                                "main"
                            } else {
                                id.module_path.as_str()
                            }
                        )));
                    }
                }
            }
            SymbolKind::Module | SymbolKind::ForeignFunction => {}
        }
        Ok(())
    }
}

/// Verifies a planned multi-file rename on an isolated temporary in-memory overlay
/// snapshot (zero mutation to the caller's session or caches):
/// - All original-text preconditions match and edits do not overlap.
/// - Re-parsing & re-typechecking introduces zero new diagnostics.
/// - Every edited runtime occurrence resolves to the same renamed symbol with name `plan.new_name`.
/// - The total runtime reference count of the renamed symbol matches the expected runtime edit count
///   (guaranteeing zero lost references and zero accidental binding capture).
/// - All inline formal contracts and companion `.zilp` sidecars parse cleanly, have zero orphan
///   targets, and pass pure-frontend formal syntax & binding equivalence verification.
pub fn verify_rename_plan(
    snapshot: &SemanticQuerySnapshot,
    entry: &Path,
    input: &dyn InputView,
    options: &CompileOptions,
    plan: &RenamePlan,
) -> Result<(), RenameRejectReason> {
    if options.cancellation.is_cancelled() {
        return Err(RenameRejectReason::Cancelled);
    }
    let max_source_bytes = options.limits.max_source_bytes;
    let (overlay, _) = build_overlay_with_edits(snapshot, input, &plan.edits, max_source_bytes)
        .map_err(RenameRejectReason::PostEditVerificationFailed)?;

    let mut temp_session = CompilationSession::new();
    let query_opts = SemanticQueryOptions::fast(options.clone());
    let new_snap = match temp_session.semantic_query_snapshot(entry, &overlay, &query_opts) {
        SemanticQueryOutcome::Ready { snapshot, .. } => snapshot,
        SemanticQueryOutcome::Cancelled => return Err(RenameRejectReason::Cancelled),
        SemanticQueryOutcome::NonCommittable { diagnostics, .. } => {
            let msg = diagnostics
                .first()
                .map(|d| d.message.clone())
                .unwrap_or_else(|| "temporary verification did not complete".into());
            return Err(RenameRejectReason::PostEditVerificationFailed(msg));
        }
    };

    if snapshot.index().is_type_clean && !new_snap.index().is_type_clean {
        let msg = new_snap
            .diagnostics
            .first()
            .map(|d| format!("{}: {}", d.code, d.message))
            .unwrap_or_else(|| "rename introduced a type error".into());
        return Err(RenameRejectReason::PostEditVerificationFailed(msg));
    }
    if new_snap.diagnostics.len() > snapshot.diagnostics.len() {
        let msg = new_snap
            .diagnostics
            .iter()
            .find(|d| {
                !snapshot
                    .diagnostics
                    .iter()
                    .any(|old| old.code == d.code && old.message == d.message)
            })
            .map(|d| format!("{}: {}", d.code, d.message))
            .unwrap_or_else(|| "rename introduced additional diagnostics".into());
        return Err(RenameRejectReason::PostEditVerificationFailed(msg));
    }

    let inline_formal_spans = refactor_formal::collect_inline_formal_spans(snapshot);

    // Track per-file cumulative byte offset deltas so we can inspect the exact renamed
    // identifier offset in `new_snap`.
    let mut edits_by_path: BTreeMap<PathBuf, Vec<&VerifiedTextEdit>> = BTreeMap::new();
    for edit in &plan.edits {
        edits_by_path
            .entry(normalize_input_path(&edit.path))
            .or_default()
            .push(edit);
    }

    let mut expected_canonical: Option<SymbolId> = None;
    let mut runtime_zil_edit_count = 0usize;
    for (norm_path, mut file_edits) in edits_by_path {
        if norm_path.extension().and_then(|e| e.to_str()) == Some("zilp") {
            continue;
        }
        file_edits.sort_by_key(|e| (e.span.start, e.span.end));
        let Some(new_fid) = new_snap.file_id_for_path(&norm_path) else {
            return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                "edited file `{}` disappeared after rename",
                norm_path.display()
            )));
        };
        let formal_ranges = inline_formal_spans.get(&norm_path);
        let mut delta: isize = 0;
        for edit in file_edits {
            let in_inline_formal = formal_ranges.is_some_and(|ranges| {
                ranges
                    .iter()
                    .any(|r| r.start <= edit.span.start && edit.span.end <= r.end)
            });
            if !in_inline_formal {
                let new_start = (edit.span.start as isize + delta) as usize;
                // In shorthand local pun expansion `old: new`, the renamed token is after `old: `.
                let probe_offset = if let Some(prefix) = edit.new_text.strip_suffix(&plan.new_name)
                {
                    new_start + prefix.len()
                } else {
                    new_start
                };
                let resolved = new_snap
                    .index()
                    .symbol_at(new_fid, probe_offset)
                    .ok_or_else(|| {
                        RenameRejectReason::PostEditVerificationFailed(format!(
                            "renamed symbol failed to resolve in `{}` at byte {probe_offset}",
                            norm_path.display()
                        ))
                    })?;
                if resolved.record.name != plan.new_name {
                    return Err(RenameRejectReason::PostEditVerificationFailed(format!(
                        "post-rename binding resolved to `{}` instead of `{}`",
                        resolved.record.name, plan.new_name
                    )));
                }
                if let Some(ref prev) = expected_canonical {
                    if &resolved.canonical_symbol != prev {
                        return Err(RenameRejectReason::PostEditVerificationFailed(
                            "post-rename occurrences split across different symbol bindings".into(),
                        ));
                    }
                } else {
                    expected_canonical = Some(resolved.canonical_symbol);
                }
                runtime_zil_edit_count += 1;
            }
            delta += edit.new_text.len() as isize - (edit.span.end - edit.span.start) as isize;
        }
    }

    let Some(new_canon) = expected_canonical else {
        return Err(RenameRejectReason::PostEditVerificationFailed(
            "rename plan produced no resolvable runtime symbol edits".into(),
        ));
    };
    let new_refs = new_snap.index().references_for(&new_canon, true);
    let unique_new_spans: BTreeSet<(FileId, usize, usize)> = new_refs
        .iter()
        .map(|r| (r.file, r.span.start, r.span.end))
        .collect();
    if unique_new_spans.len() != runtime_zil_edit_count {
        return Err(RenameRejectReason::PostEditVerificationFailed(format!(
            "reference count changed from {runtime_zil_edit_count} to {} after rename (possible binding capture)",
            unique_new_spans.len()
        )));
    }
    let new_target_group: BTreeSet<SymbolId> = new_snap
        .index()
        .equivalent_symbols(&new_canon)
        .into_iter()
        .collect();

    // Verify full 1-to-1 formal semantic binding equivalence across every edited and
    // unedited formal site (inline + `.zilp`), plus formal spec lowering (zero SMT/Lean).
    refactor_formal::verify_formal_rename_equivalence(
        snapshot,
        input,
        &new_snap,
        &overlay,
        plan,
        &new_target_group,
        max_source_bytes,
    )?;

    Ok(())
}

// ============================================================================
// Verified Deterministic Quick Fixes (`codeAction`)
// ============================================================================

fn levenshtein_bounded(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac.len().abs_diff(bc.len()) > max_dist {
        return None;
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut curr = vec![0usize; bc.len() + 1];
    for (i, &ca) in ac.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &cb) in bc.iter().enumerate() {
            let cost = usize::from(ca != cb);
            let v = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            curr[j + 1] = v;
            row_min = row_min.min(v);
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    (prev[bc.len()] <= max_dist).then_some(prev[bc.len()])
}

fn minimal_diff_edit(
    path: &Path,
    file: FileId,
    old_text: &str,
    new_text: &str,
) -> Option<VerifiedTextEdit> {
    if old_text == new_text {
        return None;
    }
    let ob = old_text.as_bytes();
    let nb = new_text.as_bytes();
    let mut prefix = 0usize;
    let max_prefix = ob.len().min(nb.len());
    while prefix < max_prefix && ob[prefix] == nb[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old_text.is_char_boundary(prefix) || !new_text.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let mut old_end = ob.len();
    let mut new_end = nb.len();
    while old_end > prefix && new_end > prefix && ob[old_end - 1] == nb[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    while old_end < ob.len() && !old_text.is_char_boundary(old_end) {
        old_end += 1;
    }
    while new_end < nb.len() && !new_text.is_char_boundary(new_end) {
        new_end += 1;
    }
    if old_end < prefix || new_end < prefix {
        return None;
    }
    Some(VerifiedTextEdit {
        path: path.to_path_buf(),
        file,
        span: Span::new(file, prefix, old_end),
        expected_text: old_text[prefix..old_end].to_owned(),
        new_text: new_text[prefix..new_end].to_owned(),
    })
}

fn count_trust_keyword(text: &str) -> usize {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| *w == "trust")
        .count()
}

fn spans_overlap(a: Span, b: Span) -> bool {
    a.file == b.file && a.start <= b.end && b.start <= a.end
}

fn map_offset_through_edits(offset: usize, edits: &[&VerifiedTextEdit]) -> usize {
    let mut delta: isize = 0;
    for edit in edits {
        let s = edit.span.start;
        let e = edit.span.end;
        let new_len = edit.new_text.len() as isize;
        let old_len = (e - s) as isize;
        if s == e {
            if s <= offset {
                delta += new_len;
            }
        } else if e <= offset {
            delta += new_len - old_len;
        } else if s < offset {
            let clamped = (s as isize + delta + new_len).max(0) as usize;
            return clamped;
        }
    }
    (offset as isize + delta).max(0) as usize
}

fn map_span_through_edits(
    norm_path: &Path,
    span: Span,
    edits_by_path: &BTreeMap<PathBuf, Vec<&VerifiedTextEdit>>,
) -> (usize, usize) {
    let Some(file_edits) = edits_by_path.get(norm_path) else {
        return (span.start, span.end);
    };
    let ns = map_offset_through_edits(span.start, file_edits);
    let ne = map_offset_through_edits(span.end, file_edits).max(ns);
    (ns, ne)
}

fn semicolon_insertion_offset(text: &str, file: FileId, diag_start: usize) -> usize {
    zil_syntax::fix::semicolon_insertion_offset(text, file, diag_start)
}

#[allow(clippy::too_many_arguments)]
fn verify_quick_fix_with_input(
    snapshot: &SemanticQuerySnapshot,
    entry: &Path,
    input: &dyn InputView,
    options: &CompileOptions,
    target_file: FileId,
    baseline_file_diags: &[Diagnostic],
    target_diag: &Diagnostic,
    edits: &[VerifiedTextEdit],
) -> bool {
    if edits.is_empty() || options.cancellation.is_cancelled() {
        return false;
    }
    let Some(target_path) = snapshot.source(target_file).map(|s| s.path.as_path()) else {
        return false;
    };
    let target_norm_path = normalize_input_path(target_path);
    let Ok((overlay, _)) =
        build_overlay_with_edits(snapshot, input, edits, options.limits.max_source_bytes)
    else {
        return false;
    };
    let mut temp_session = CompilationSession::new();
    let report = temp_session.diagnose(entry, &overlay, options);
    if matches!(
        report.outcome,
        DiagnosticOutcome::Cancelled
            | DiagnosticOutcome::ResourceLimit
            | DiagnosticOutcome::InternalError
    ) {
        return false;
    }

    // Group sorted edits per normalized path so every pre-edit diagnostic span can be
    // mapped to its exact post-edit byte span.
    let mut edits_by_path: BTreeMap<PathBuf, Vec<&VerifiedTextEdit>> = BTreeMap::new();
    for edit in edits {
        edits_by_path
            .entry(normalize_input_path(&edit.path))
            .or_default()
            .push(edit);
    }
    for file_edits in edits_by_path.values_mut() {
        file_edits.sort_by_key(|e| (e.span.start, e.span.end));
    }

    let target_shifted_span = target_diag
        .span
        .map(|s| map_span_through_edits(&target_norm_path, s, &edits_by_path));

    // Collect pre-edit non-target baseline errors across all files with their edit-shifted spans.
    struct PreError<'a> {
        path: Option<PathBuf>,
        code: &'a str,
        message: &'a str,
        shifted_span: Option<(usize, usize)>,
        matched: bool,
    }
    let mut pre_errors: Vec<PreError<'_>> = Vec::new();
    let mut skipped_target = false;
    for d in baseline_file_diags {
        if d.category == ResultCategory::Success {
            continue;
        }
        let is_target = !skipped_target
            && d.code == target_diag.code
            && d.message == target_diag.message
            && d.span == target_diag.span;
        if is_target {
            skipped_target = true;
            continue;
        }
        let shifted = d
            .span
            .map(|s| map_span_through_edits(&target_norm_path, s, &edits_by_path));
        pre_errors.push(PreError {
            path: Some(target_norm_path.clone()),
            code: d.code.as_str(),
            message: d.message.as_str(),
            shifted_span: shifted,
            matched: false,
        });
    }
    for d in &snapshot.diagnostics {
        if d.category == ResultCategory::Success {
            continue;
        }
        let norm_p = d
            .span
            .and_then(|s| snapshot.source(s.file))
            .map(|src| normalize_input_path(&src.path));
        if norm_p.as_ref() == Some(&target_norm_path) {
            continue;
        }
        let shifted = match (d.span, norm_p.as_deref()) {
            (Some(s), Some(p)) => Some(map_span_through_edits(p, s, &edits_by_path)),
            (Some(s), None) => Some((s.start, s.end)),
            (None, _) => None,
        };
        pre_errors.push(PreError {
            path: norm_p,
            code: d.code.as_str(),
            message: d.message.as_str(),
            shifted_span: shifted,
            matched: false,
        });
    }

    // Soundness invariants:
    // 1. Target diagnostic must disappear completely (no error with target code/message
    //    overlapping its shifted span; unlocated target errors must drop count via 1-to-1
    //    matching against `pre_errors`). Independent identical-text errors elsewhere in the
    //    same file are preserved via exact 1-to-1 `(path, shifted_span, code)` matching.
    // 2. Every remaining error across the entire project must correspond 1-to-1 to a
    //    pre-existing non-target error at its edit-shifted span with the same `(path, code)`.
    //    Any brand-new diagnostic (e.g. a type mismatch revealed/introduced by an import)
    //    causes the quick fix to be rejected!
    for d in report.diagnostics() {
        if d.category == ResultCategory::Success {
            continue;
        }
        let d_path = d
            .span
            .and_then(|s| report.sources.get(&s.file))
            .map(|src| normalize_input_path(&src.path));
        let d_span = d.span.map(|s| (s.start, s.end));

        let overlaps_target = d_path.as_ref() == Some(&target_norm_path)
            && matches!(
                (target_shifted_span, d_span),
                (Some((ts, te)), Some((ds, de))) if ds <= te && ts <= de
            );
        if overlaps_target && (d.code == target_diag.code || d.message == target_diag.message) {
            return false;
        }

        let found_pre = pre_errors.iter_mut().find(|pre| {
            !pre.matched
                && pre.path == d_path
                && pre.code == d.code.as_str()
                && (!overlaps_target
                    || (pre.code != target_diag.code.as_str() && pre.message == d.message.as_str()))
                && match (pre.shifted_span, d_span) {
                    (Some(ps), Some(ds)) => ps == ds,
                    (None, None) => pre.message == d.message.as_str(),
                    _ => false,
                }
        });
        let Some(pre) = found_pre else {
            return false;
        };
        pre.matched = true;
    }

    true
}

/// Returns `(best_candidate, is_unambiguous_single_choice)` when a unique closest
/// identifier exists within the edit-distance threshold.
///
/// `is_unambiguous_single_choice` is `true` ONLY when edit distance is 1 AND no other
/// candidate falls within `max_dist` (meaning there is no plausible alternative choice).
fn find_close_name_candidate<'a>(
    needle: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<(String, bool)> {
    if needle.is_empty() {
        return None;
    }
    let max_dist = if needle.len() <= 3 { 1 } else { 2 };
    let mut best: Option<(usize, String)> = None;
    let mut ambiguous = false;
    let mut close_count = 0usize;
    let mut seen = BTreeSet::new();
    for cand in candidates {
        if cand == needle || cand.is_empty() || !seen.insert(cand) {
            continue;
        }
        if let Some(d) = levenshtein_bounded(needle, cand, max_dist) {
            close_count += 1;
            match &best {
                None => {
                    best = Some((d, cand.to_owned()));
                    ambiguous = false;
                }
                Some((bd, _)) if d < *bd => {
                    best = Some((d, cand.to_owned()));
                    ambiguous = false;
                }
                Some((bd, _)) if d == *bd => {
                    ambiguous = true;
                }
                _ => {}
            }
        }
    }
    if ambiguous {
        None
    } else {
        best.map(|(d, name)| (name, d == 1 && close_count == 1))
    }
}

fn extract_ident_at(text: &str, span: Span) -> Option<(Span, &str)> {
    let raw = slice_span_text(text, span)?;
    let head = raw.split('(').next().unwrap_or(raw).trim_end();
    if !head.is_empty() && head.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Some((
            Span::new(span.file, span.start, span.start + head.len()),
            head,
        ));
    }
    // If span is `obj.member` or `obj.member()`, take the trailing identifier segment.
    if let Some(dot) = head.rfind('.') {
        let tail = &head[dot + 1..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            let tail_span = Span::new(span.file, span.start + dot + 1, span.start + head.len());
            return Some((tail_span, tail));
        }
    }
    None
}

fn extract_leading_ident_at(text: &str, span: Span) -> Option<(Span, &str)> {
    let raw = slice_span_text(text, span)?;
    let len = raw
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if len == 0 {
        return None;
    }
    Some((
        Span::new(span.file, span.start, span.start + len),
        &raw[..len],
    ))
}

fn infer_module_path_for_file(snapshot: &SemanticQuerySnapshot, file: FileId) -> String {
    for (id, rec) in snapshot.index().all_top_symbols() {
        if id.kind == SymbolKind::Module && rec.location.file == file {
            return id.module_path.clone();
        }
    }
    String::new()
}

fn collect_in_scope_candidate_names(
    snapshot: &SemanticQuerySnapshot,
    file: FileId,
    offset: usize,
) -> Vec<String> {
    let mod_path = infer_module_path_for_file(snapshot, file);
    let mut names = BTreeSet::new();
    for local in snapshot.index().local_symbols_at(file, offset) {
        names.insert(local.name.clone());
    }
    for (id, rec) in snapshot.index().all_top_symbols() {
        if id.module_path == mod_path
            && matches!(
                id.kind,
                SymbolKind::Function
                    | SymbolKind::Struct
                    | SymbolKind::Enum
                    | SymbolKind::Trait
                    | SymbolKind::TypeAlias
                    | SymbolKind::Const
                    | SymbolKind::Import
            )
        {
            names.insert(rec.name.clone());
        }
    }
    names.into_iter().collect()
}

fn collect_member_candidate_names(
    snapshot: &SemanticQuerySnapshot,
    file: FileId,
    text: &str,
    span: Span,
) -> Vec<String> {
    let mut names = BTreeSet::new();
    let cur_mod = infer_module_path_for_file(snapshot, file);
    // If `prefix.member`, check if `prefix` is a known module alias or imported module.
    let prefix = text[..span.start]
        .trim_end()
        .strip_suffix('.')
        .map(str::trim_end)
        .and_then(|s| {
            s.rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .next()
        });
    if let Some(pfx) = prefix
        && !pfx.is_empty()
    {
        let resolved_mod = snapshot
            .index()
            .all_top_symbols()
            .iter()
            .find_map(|(id, rec)| {
                (id.kind == SymbolKind::Import && id.module_path == cur_mod && rec.name == pfx)
                    .then(|| snapshot.index().import_alias_target(id))
                    .flatten()
                    .map(|target| target.module_path.as_str())
            })
            .unwrap_or(pfx);
        for (id, rec) in snapshot.index().all_top_symbols() {
            if id.module_path == resolved_mod
                && matches!(
                    id.kind,
                    SymbolKind::Function
                        | SymbolKind::Struct
                        | SymbolKind::Enum
                        | SymbolKind::Trait
                        | SymbolKind::TypeAlias
                        | SymbolKind::Const
                )
            {
                names.insert(rec.name.clone());
            }
        }
    }
    for (id, rec) in snapshot.index().all_top_symbols() {
        if matches!(
            id.kind,
            SymbolKind::Field | SymbolKind::Method | SymbolKind::EnumVariant
        ) {
            names.insert(rec.name.clone());
        }
    }
    names.into_iter().collect()
}

fn candidate_import_insertion_offset(text: &str) -> usize {
    let mut offset = 0usize;
    let mut last_import_end = 0usize;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ") {
            last_import_end = offset + line.len();
        } else if !trimmed.is_empty() && !trimmed.starts_with("//") {
            break;
        }
        offset += line.len();
    }
    last_import_end
}

fn find_sibling_module_in_input(file_path: &Path, mod_name: &str, input: &dyn InputView) -> bool {
    let Some(dir) = file_path.parent() else {
        return false;
    };
    let direct = dir.join(format!("{mod_name}.zil"));
    if input.file_state(&direct).exists() {
        return true;
    }
    let nested = dir.join(mod_name).join("mod.zil");
    input.file_state(&nested).exists()
}

/// Generates verified, deterministic quick fixes for diagnostics intersecting `range`
/// in `file`. Never auto-generates edits that widen mutability, widen domain permissions,
/// insert `trust`, change ownership/copying, alter concurrency, or weaken proof conditions.
pub fn code_actions_for_snapshot(
    snapshot: &SemanticQuerySnapshot,
    entry: &Path,
    input: &dyn InputView,
    options: &CompileOptions,
    file: FileId,
    range: Span,
    active_diagnostics: &[Diagnostic],
) -> Vec<CodeActionPlan> {
    if options.cancellation.is_cancelled() {
        return Vec::new();
    }
    let Some(src) = snapshot.source(file) else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    type ActionDedupKey = (String, Vec<(PathBuf, usize, usize, String)>);
    let mut seen_actions: BTreeSet<ActionDedupKey> = BTreeSet::new();
    let mut push_unique = |plan: CodeActionPlan| {
        let key: ActionDedupKey = (
            plan.title.clone(),
            plan.edits
                .iter()
                .map(|e| (e.path.clone(), e.span.start, e.span.end, e.new_text.clone()))
                .collect(),
        );
        if seen_actions.insert(key) {
            actions.push(plan);
        }
    };

    let baseline_file_diags: Vec<Diagnostic> = if active_diagnostics.is_empty() {
        snapshot
            .diagnostics
            .iter()
            .filter(|d| d.span.is_some_and(|s| s.file == file))
            .cloned()
            .collect()
    } else {
        active_diagnostics
            .iter()
            .filter(|d| d.span.is_some_and(|s| s.file == file))
            .cloned()
            .collect()
    };

    // 1. Reusable `zil fix` surface migration rules (strictly excluding any edit that
    //    introduces `trust`, per automated safety policy).
    let unit = SourceUnit::new(
        file,
        src.module_id,
        src.display_path.clone(),
        src.text.to_string(),
    );
    if let Ok(migrated_text) = zil_syntax::fix::migrate_15_to_20_with_limits(&unit, &options.limits)
        && migrated_text != src.text.as_ref()
        && count_trust_keyword(&migrated_text) <= count_trust_keyword(&src.text)
        && let Some(edit) = minimal_diff_edit(&src.path, file, &src.text, &migrated_text)
        && spans_overlap(edit.span, range)
        && let Some(target_diag) = baseline_file_diags
            .iter()
            .find(|d| d.span.is_some_and(|s| spans_overlap(s, range)))
        && verify_quick_fix_with_input(
            snapshot,
            entry,
            input,
            options,
            file,
            &baseline_file_diags,
            target_diag,
            std::slice::from_ref(&edit),
        )
    {
        push_unique(CodeActionPlan {
            title: "Migrate legacy ZIL surface syntax".to_owned(),
            kind: "quickfix",
            diagnostic_code: target_diag.code.clone(),
            is_preferred: true,
            applicability: QuickFixApplicability::MachineApplicable,
            edits: vec![edit],
        });
    }

    for diag in &baseline_file_diags {
        if options.cancellation.is_cancelled() {
            break;
        }
        let Some(dspan) = diag.span else {
            continue;
        };
        if !spans_overlap(dspan, range) {
            continue;
        }

        // 2. Missing semicolon terminator (`E-PARSE-TERMINATOR`).
        if diag.code == "E-PARSE-TERMINATOR" && dspan.start <= src.text.len() {
            let insert_at = semicolon_insertion_offset(&src.text, file, dspan.start);
            let edit = VerifiedTextEdit {
                path: src.path.clone(),
                file,
                span: Span::new(file, insert_at, insert_at),
                expected_text: String::new(),
                new_text: ";".to_owned(),
            };
            if verify_quick_fix_with_input(
                snapshot,
                entry,
                input,
                options,
                file,
                &baseline_file_diags,
                diag,
                std::slice::from_ref(&edit),
            ) {
                push_unique(CodeActionPlan {
                    title: "Insert missing `;`".to_owned(),
                    kind: "quickfix",
                    diagnostic_code: diag.code.clone(),
                    is_preferred: true,
                    applicability: QuickFixApplicability::MachineApplicable,
                    edits: vec![edit],
                });
            }
        }

        // 3. Unresolved identifier / type / field / method / variant:
        //    (a) Cross-file missing `import <mod>;`
        //    (b) Close-name typo fix (in-scope or imported module member)
        if matches!(
            diag.code.as_str(),
            "E-NAME-UNRESOLVED"
                | "E-TYPE-UNKNOWN"
                | "E-UNKNOWN-FIELD"
                | "E-RECORD-UNKNOWN-FIELD"
                | "E-ENUM-VARIANT"
                | "E-UNKNOWN-METHOD"
                | "E-TYPE-FIELD"
                | "E-TYPE-METHOD"
        ) {
            // (a) Missing sibling module import (`import <mod>;`), using the leading segment
            //     so both `model` and `model.read_value()` resolve to `model`.
            if matches!(diag.code.as_str(), "E-NAME-UNRESOLVED" | "E-TYPE-UNKNOWN")
                && let Some((_, leading)) = extract_leading_ident_at(&src.text, dspan)
                && validate_new_identifier(leading).is_ok()
                && find_sibling_module_in_input(&src.path, leading, input)
            {
                let ins = candidate_import_insertion_offset(&src.text);
                let edit = VerifiedTextEdit {
                    path: src.path.clone(),
                    file,
                    span: Span::new(file, ins, ins),
                    expected_text: String::new(),
                    new_text: format!("import {leading};\n"),
                };
                if verify_quick_fix_with_input(
                    snapshot,
                    entry,
                    input,
                    options,
                    file,
                    &baseline_file_diags,
                    diag,
                    std::slice::from_ref(&edit),
                ) {
                    push_unique(CodeActionPlan {
                        title: format!("Add `import {leading};`"),
                        kind: "quickfix",
                        diagnostic_code: diag.code.clone(),
                        is_preferred: true,
                        applicability: QuickFixApplicability::MachineApplicable,
                        edits: vec![edit],
                    });
                }
            }

            if let Some((tok_span, tok)) = extract_ident_at(&src.text, dspan) {
                // (b) Close-name typo fix: stays `NeedsConfirmation` whenever multiple
                //     plausible candidates, edit distance > 1, or cross-type member choice exists.
                let is_member = matches!(
                    diag.code.as_str(),
                    "E-UNKNOWN-FIELD"
                        | "E-RECORD-UNKNOWN-FIELD"
                        | "E-ENUM-VARIANT"
                        | "E-UNKNOWN-METHOD"
                        | "E-TYPE-FIELD"
                        | "E-TYPE-METHOD"
                ) || src.text[..tok_span.start].trim_end().ends_with('.');
                let cand_names = if is_member {
                    collect_member_candidate_names(snapshot, file, &src.text, tok_span)
                } else {
                    collect_in_scope_candidate_names(snapshot, file, tok_span.start)
                };
                if let Some((best, unambiguous_single_choice)) =
                    find_close_name_candidate(tok, cand_names.iter().map(String::as_str))
                {
                    let edit = VerifiedTextEdit {
                        path: src.path.clone(),
                        file,
                        span: tok_span,
                        expected_text: tok.to_owned(),
                        new_text: best.clone(),
                    };
                    if verify_quick_fix_with_input(
                        snapshot,
                        entry,
                        input,
                        options,
                        file,
                        &baseline_file_diags,
                        diag,
                        std::slice::from_ref(&edit),
                    ) {
                        let applicability = if !is_member && unambiguous_single_choice {
                            QuickFixApplicability::MachineApplicable
                        } else {
                            QuickFixApplicability::NeedsConfirmation
                        };
                        push_unique(CodeActionPlan {
                            title: format!("Replace `{tok}` with `{best}`"),
                            kind: "quickfix",
                            diagnostic_code: diag.code.clone(),
                            is_preferred: applicability == QuickFixApplicability::MachineApplicable,
                            applicability,
                            edits: vec![edit],
                        });
                    }
                }
            }
        }

        // 4. Verified compiler-supplied structured suggestions (`^`, `~`, `.*`, `!`).
        //    Strictly respects compiler `SuggestionApplicability` and NEVER promotes
        //    `NeedsConfirmation` to `MachineApplicable` just because compilation succeeds.
        if let Some(details) = diag.details.as_deref() {
            for sug in &details.suggestions {
                if options.cancellation.is_cancelled() {
                    break;
                }
                if sug.edits.is_empty()
                    || matches!(
                        sug.applicability,
                        zil_base::SuggestionApplicability::ExplainOnly
                    )
                {
                    continue;
                }
                let mut verified_edits = Vec::with_capacity(sug.edits.len());
                let mut all_valid = true;
                for e in &sug.edits {
                    if e.span.file != file
                        || e.span.start > e.span.end
                        || e.span.end > src.text.len()
                        || !src.text.is_char_boundary(e.span.start)
                        || !src.text.is_char_boundary(e.span.end)
                    {
                        all_valid = false;
                        break;
                    }
                    let actual = &src.text[e.span.start..e.span.end];
                    if let Some(exp) = &e.expected_text
                        && exp != actual
                    {
                        all_valid = false;
                        break;
                    }
                    verified_edits.push(VerifiedTextEdit {
                        path: src.path.clone(),
                        file,
                        span: e.span,
                        expected_text: actual.to_owned(),
                        new_text: e.replacement.clone(),
                    });
                }
                if !all_valid
                    || !edits_respect_safety_policy(&src.text, &verified_edits)
                    || !verify_quick_fix_with_input(
                        snapshot,
                        entry,
                        input,
                        options,
                        file,
                        &baseline_file_diags,
                        diag,
                        &verified_edits,
                    )
                {
                    continue;
                }
                let mut applicability = match sug.applicability {
                    zil_base::SuggestionApplicability::MachineApplicable => {
                        QuickFixApplicability::MachineApplicable
                    }
                    zil_base::SuggestionApplicability::NeedsConfirmation => {
                        QuickFixApplicability::NeedsConfirmation
                    }
                    zil_base::SuggestionApplicability::AssistSkeleton => {
                        QuickFixApplicability::AssistSkeleton
                    }
                    zil_base::SuggestionApplicability::ExplainOnly => continue,
                };
                if matches!(
                    sug.id.as_str(),
                    "insert-mut-borrow"
                        | "insert-try-propagate"
                        | "propagate-error-union"
                        | "propagate-option"
                ) && applicability == QuickFixApplicability::MachineApplicable
                {
                    applicability = QuickFixApplicability::NeedsConfirmation;
                }
                let kind = if applicability == QuickFixApplicability::AssistSkeleton {
                    "quickfix.assist"
                } else {
                    "quickfix"
                };
                push_unique(CodeActionPlan {
                    title: sug.message.clone(),
                    kind,
                    diagnostic_code: diag.code.clone(),
                    is_preferred: applicability == QuickFixApplicability::MachineApplicable,
                    applicability,
                    edits: verified_edits,
                });
            }

            // 5. Missing struct literal fields (`AssistSkeleton` — never fabricates values).
            if diag.code == "E-RECORD-MISSING-FIELD"
                && !details.missing_items.is_empty()
                && !diag.message.contains("pattern")
                && let Some(edit) = build_missing_struct_fields_skeleton(
                    &src.path,
                    file,
                    &src.text,
                    dspan,
                    &details.missing_items,
                )
                && edits_respect_safety_policy(&src.text, std::slice::from_ref(&edit))
            {
                push_unique(CodeActionPlan {
                    title: format!(
                        "Fill missing struct fields: {}",
                        details.missing_items.join(", ")
                    ),
                    kind: "quickfix.assist",
                    diagnostic_code: diag.code.clone(),
                    is_preferred: false,
                    applicability: QuickFixApplicability::AssistSkeleton,
                    edits: vec![edit],
                });
            }

            // 6. Missing `match` arms (`AssistSkeleton` — explicit concrete patterns, never `_ =>`).
            if diag.code == "E-MATCH-NONEXHAUSTIVE"
                && !details.missing_items.is_empty()
                && !details.missing_items.iter().all(|m| m == "_")
                && let Some((concrete, edit)) = build_missing_match_arms_skeleton(
                    snapshot,
                    &src.path,
                    file,
                    &src.text,
                    dspan,
                    diag,
                    &details.missing_items,
                )
                && edits_respect_safety_policy(&src.text, std::slice::from_ref(&edit))
            {
                push_unique(CodeActionPlan {
                    title: format!("Add missing match arms: {}", concrete.join(", ")),
                    kind: "quickfix.assist",
                    diagnostic_code: diag.code.clone(),
                    is_preferred: false,
                    applicability: QuickFixApplicability::AssistSkeleton,
                    edits: vec![edit],
                });
            }

            // 7. Missing `impl Trait` methods (`AssistSkeleton` using instantiated trait signatures).
            if details.reason.as_deref() == Some("missing_trait_methods")
                && !details.missing_items.is_empty()
                && let Some(edit) = build_missing_trait_methods_skeleton(
                    snapshot,
                    &src.path,
                    file,
                    &src.text,
                    dspan,
                    &details.missing_items,
                )
                && edits_respect_safety_policy(&src.text, std::slice::from_ref(&edit))
            {
                push_unique(CodeActionPlan {
                    title: format!(
                        "Implement missing trait methods: {}",
                        details.missing_items.join(", ")
                    ),
                    kind: "quickfix.assist",
                    diagnostic_code: diag.code.clone(),
                    is_preferred: false,
                    applicability: QuickFixApplicability::AssistSkeleton,
                    edits: vec![edit],
                });
            }

            // 8. `Option<T>` / `T!E` handling skeleton when `!` propagation is not applicable.
            if matches!(
                details.reason.as_deref(),
                Some("option_not_unwrapped" | "error_union_not_handled")
            ) && dspan.start < dspan.end
                && dspan.end <= src.text.len()
                && src.text.is_char_boundary(dspan.start)
                && src.text.is_char_boundary(dspan.end)
            {
                let expr_text = &src.text[dspan.start..dspan.end];
                if !expr_text.contains('\n') && !expr_text.trim().is_empty() {
                    let is_opt = details.reason.as_deref() == Some("option_not_unwrapped");
                    let replacement = if is_opt {
                        format!("({expr_text}) match {{ Some(v) => v, None => /* TODO */ }}")
                    } else {
                        format!("({expr_text}) match {{ .ok(v) => v, .err(e) => /* TODO */ }}")
                    };
                    let edit = VerifiedTextEdit {
                        path: src.path.clone(),
                        file,
                        span: dspan,
                        expected_text: expr_text.to_owned(),
                        new_text: replacement,
                    };
                    if edits_respect_safety_policy(&src.text, std::slice::from_ref(&edit)) {
                        let title = if is_opt {
                            "Handle `Option` explicitly with `match`".to_owned()
                        } else {
                            "Handle error union explicitly with `match`".to_owned()
                        };
                        push_unique(CodeActionPlan {
                            title,
                            kind: "quickfix.assist",
                            diagnostic_code: diag.code.clone(),
                            is_preferred: false,
                            applicability: QuickFixApplicability::AssistSkeleton,
                            edits: vec![edit],
                        });
                    }
                }
            }
        }
    }

    // 9. Explicit local type annotation assist for unannotated `let`/`var` bindings
    //    whose concrete type was uniquely inferred by the compiler.
    if !options.cancellation.is_cancelled()
        && let Some((title, edit)) =
            build_inferred_local_type_annotation_assist(snapshot, &src.path, file, &src.text, range)
        && edits_respect_safety_policy(&src.text, std::slice::from_ref(&edit))
    {
        // Verify that adding the explicit type annotation preserves compilation status.
        if let Ok(patched_text) =
            apply_verified_edits_to_text(&src.text, std::slice::from_ref(&edit))
        {
            let norm_path = normalize_input_path(&src.path);
            let mut patched = BTreeMap::new();
            patched.insert(
                norm_path,
                InputSource::from_string(patched_text, SourceOrigin::Overlay, None),
            );
            let patched_view = PatchedInputView {
                base: input,
                revision: input.revision().saturating_add(1),
                patched,
            };
            let mut tmp_session = CompilationSession::new();
            let tmp_report = tmp_session.diagnose(entry, &patched_view, options);
            let baseline_err_count = snapshot
                .diagnostics
                .iter()
                .filter(|d| d.category != ResultCategory::Success)
                .count();
            let new_err_count = tmp_report
                .diagnostics()
                .iter()
                .filter(|d| d.category != ResultCategory::Success)
                .count();
            if matches!(
                tmp_report.outcome,
                DiagnosticOutcome::Success | DiagnosticOutcome::SemanticReject
            ) && new_err_count <= baseline_err_count
            {
                push_unique(CodeActionPlan {
                    title,
                    kind: "refactor.rewrite",
                    diagnostic_code: String::new(),
                    is_preferred: false,
                    applicability: QuickFixApplicability::NeedsConfirmation,
                    edits: vec![edit],
                });
            }
        }
    }

    actions
}

/// Hard safety gate applied to EVERY generated quick fix and assist edit.
/// Forbids introducing `trust`, widening domain/effect contracts, inserting `_ =>`
/// catch-all arms, or silently changing `let` to `var`.
fn edits_respect_safety_policy(old_text: &str, edits: &[VerifiedTextEdit]) -> bool {
    if edits.is_empty() {
        return false;
    }
    for edit in edits {
        if edit.span.start > edit.span.end
            || edit.span.end > old_text.len()
            || !old_text.is_char_boundary(edit.span.start)
            || !old_text.is_char_boundary(edit.span.end)
        {
            return false;
        }
        if old_text[edit.span.start..edit.span.end] != edit.expected_text {
            return false;
        }
        if edit.new_text.contains("_ =>")
            || edit.new_text.contains("with @")
            || edit.new_text.contains("with trust")
        {
            return false;
        }
        if edit.expected_text.trim() == "let" && edit.new_text.trim() == "var" {
            return false;
        }
    }
    let Ok(new_text) = apply_verified_edits_to_text(old_text, edits) else {
        return false;
    };
    count_trust_keyword(&new_text) <= count_trust_keyword(old_text)
}

fn find_matching_closing_brace(
    text: &str,
    start_search: usize,
    limit_end: usize,
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let end = limit_end.min(bytes.len());
    let mut i = start_search.min(end);
    let mut open_pos = None;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    while i < end {
        let b = bytes[i];
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_block_comment {
            if b == b'*' && i + 1 < end && bytes[i + 1] == b'/' {
                in_block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < end {
            if bytes[i + 1] == b'/' {
                in_line_comment = true;
                i += 2;
                continue;
            }
            if bytes[i + 1] == b'*' {
                in_block_comment = true;
                i += 2;
                continue;
            }
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'{' {
            if depth == 0 {
                open_pos = Some(i);
            }
            depth += 1;
        } else if b == b'}' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                return open_pos.map(|o| (o, i));
            }
        }
        i += 1;
    }
    None
}

fn line_indent_at(text: &str, byte_offset: usize) -> &str {
    let before = &text[..byte_offset.min(text.len())];
    let line_start = before.rfind('\n').map_or(0, |n| n + 1);
    let line = &text[line_start..byte_offset.min(text.len())];
    let ws_len = line
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    &line[..ws_len]
}

fn build_missing_struct_fields_skeleton(
    path: &Path,
    file: FileId,
    text: &str,
    dspan: Span,
    missing: &[String],
) -> Option<VerifiedTextEdit> {
    let (open_brace, close_brace) = find_matching_closing_brace(text, dspan.start, dspan.end)?;
    let inside = &text[open_brace + 1..close_brace];
    let trimmed = inside.trim_end();
    let is_multiline = inside.contains('\n');
    let needs_comma = !trimmed.is_empty() && !trimmed.ends_with(',');
    let new_text = if is_multiline {
        let base_indent = line_indent_at(text, close_brace);
        let field_indent = format!("{base_indent}    ");
        let mut out = String::new();
        if needs_comma {
            out.push(',');
        }
        if !inside.ends_with('\n') && !trimmed.is_empty() {
            out.push('\n');
        }
        for name in missing {
            out.push_str(&format!("{field_indent}{name}: /* TODO */,\n"));
        }
        out.push_str(base_indent);
        out
    } else {
        let mut out = String::new();
        if needs_comma {
            out.push_str(", ");
        } else if !trimmed.is_empty() && !inside.ends_with(' ') {
            out.push(' ');
        }
        let entries: Vec<String> = missing
            .iter()
            .map(|name| format!("{name}: /* TODO */"))
            .collect();
        out.push_str(&entries.join(", "));
        if trimmed.is_empty() {
            out = format!(" {out} ");
        } else {
            out.push(' ');
        }
        out
    };
    let insert_at = open_brace + 1 + trimmed.len();
    let replace_end = close_brace;
    let expected = text.get(insert_at..replace_end)?.to_owned();
    Some(VerifiedTextEdit {
        path: path.to_path_buf(),
        file,
        span: Span::new(file, insert_at, replace_end),
        expected_text: expected,
        new_text,
    })
}

fn qualify_match_arm_pattern(
    snapshot: &SemanticQuerySnapshot,
    file: FileId,
    diag: &Diagnostic,
    pat: &str,
) -> String {
    if pat.starts_with('.')
        || matches!(pat, "true" | "false" | "None")
        || pat.starts_with("Some(")
        || !pat.contains('.')
    {
        return pat.to_owned();
    }
    let imports = snapshot.index().file_imports(file);
    // If `pat` begins with a canonical module path (`model.Color.Green`) that is imported
    // under a local alias (`import model as m;`), rewrite to the in-scope alias (`m.Color.Green`).
    for imp in &imports {
        if !imp.target_module_path.is_empty()
            && imp.alias != imp.target_module_path
            && !imports.iter().any(|o| o.alias == imp.target_module_path)
            && let Some(rest) = pat.strip_prefix(&format!("{}.", imp.target_module_path))
        {
            return format!("{}.{rest}", imp.alias);
        }
    }
    // If `pat` is an unqualified `Enum.Variant...` whose enum is declared in another module,
    // qualify it using the local import alias in `file`.
    let head = pat.split(['(', '{', ' ']).next().unwrap_or(pat);
    if head.matches('.').count() == 1 {
        let cur_mod = snapshot.index().file_module_path(file).unwrap_or("");
        let def_mod = diag.related.iter().find_map(|rel| {
            if rel.role != zil_base::DiagnosticRole::DefinedHere {
                return None;
            }
            let sp = rel.span?;
            let m = snapshot.index().file_module_path(sp.file)?;
            (!m.is_empty() && m != cur_mod).then_some(m)
        });
        if let Some(dm) = def_mod
            && let Some(imp) = imports.iter().find(|i| i.target_module_path == dm)
        {
            return format!("{}.{pat}", imp.alias);
        }
    }
    pat.to_owned()
}

fn build_missing_match_arms_skeleton(
    snapshot: &SemanticQuerySnapshot,
    path: &Path,
    file: FileId,
    text: &str,
    dspan: Span,
    diag: &Diagnostic,
    missing: &[String],
) -> Option<(Vec<String>, VerifiedTextEdit)> {
    let concrete: Vec<String> = missing
        .iter()
        .filter(|m| m.as_str() != "_")
        .map(|m| qualify_match_arm_pattern(snapshot, file, diag, m))
        .collect();
    if concrete.is_empty() {
        return None;
    }
    let (open_brace, close_brace) = find_matching_closing_brace(text, dspan.start, dspan.end)?;
    let inside = &text[open_brace + 1..close_brace];
    let trimmed = inside.trim_end();
    let base_indent = line_indent_at(text, close_brace);
    let arm_indent = format!("{base_indent}    ");
    let needs_comma = !trimmed.is_empty() && !trimmed.ends_with(',');
    let insert_at = open_brace + 1 + trimmed.len();
    let expected = text.get(insert_at..close_brace)?.to_owned();
    let mut new_text = String::new();
    if needs_comma {
        new_text.push(',');
    }
    new_text.push('\n');
    for pat in &concrete {
        new_text.push_str(&format!("{arm_indent}{pat} => /* TODO */,\n"));
    }
    new_text.push_str(base_indent);
    Some((
        concrete,
        VerifiedTextEdit {
            path: path.to_path_buf(),
            file,
            span: Span::new(file, insert_at, close_brace),
            expected_text: expected,
            new_text,
        },
    ))
}

fn build_missing_trait_methods_skeleton(
    snapshot: &SemanticQuerySnapshot,
    path: &Path,
    file: FileId,
    text: &str,
    dspan: Span,
    missing: &[String],
) -> Option<VerifiedTextEdit> {
    let headers = snapshot.instantiated_missing_trait_methods(dspan, missing)?;
    if headers.is_empty() {
        return None;
    }
    let (open_brace, close_brace) = find_matching_closing_brace(text, dspan.start, dspan.end)?;
    let inside = &text[open_brace + 1..close_brace];
    let trimmed = inside.trim_end();
    let base_indent = line_indent_at(text, close_brace);
    let method_indent = format!("{base_indent}    ");
    let body_indent = format!("{method_indent}    ");

    let insert_at = open_brace + 1 + trimmed.len();
    let expected = text.get(insert_at..close_brace)?.to_owned();
    let mut new_text = String::new();
    if !trimmed.is_empty() {
        new_text.push('\n');
    }
    new_text.push('\n');
    for header in headers {
        new_text.push_str(&format!(
            "{method_indent}{header} {{\n{body_indent}/* TODO */\n{method_indent}}}\n"
        ));
    }
    new_text.push_str(base_indent);
    Some(VerifiedTextEdit {
        path: path.to_path_buf(),
        file,
        span: Span::new(file, insert_at, close_brace),
        expected_text: expected,
        new_text,
    })
}

fn build_inferred_local_type_annotation_assist(
    snapshot: &SemanticQuerySnapshot,
    path: &Path,
    file: FileId,
    text: &str,
    range: Span,
) -> Option<(String, VerifiedTextEdit)> {
    let locals = snapshot.index().local_symbols_at(file, range.start);
    let target = locals.into_iter().find(|loc| {
        loc.location.file == file
            && loc.location.selection_span.start <= range.end
            && range.start <= loc.location.selection_span.end
    })?;
    let ty_str = target.ty.as_str();
    if ty_str.is_empty()
        || ty_str.contains('?')
        || ty_str.contains("<error>")
        || ty_str.contains("closure")
        || ty_str.contains("impl ")
    {
        return None;
    }
    let name_span = target.location.selection_span;
    if name_span.end > text.len()
        || !text.is_char_boundary(name_span.start)
        || !text.is_char_boundary(name_span.end)
    {
        return None;
    }
    let before = text[..name_span.start].trim_end();
    if !(before.ends_with("let") || before.ends_with("var")) {
        return None;
    }
    let after = &text[name_span.end..];
    if after.trim_start().starts_with(':') {
        return None;
    }
    let title = format!("Add explicit type annotation `: {ty_str}`");
    let edit = VerifiedTextEdit {
        path: path.to_path_buf(),
        file,
        span: Span::new(file, name_span.end, name_span.end),
        expected_text: String::new(),
        new_text: format!(": {ty_str}"),
    };
    Some((title, edit))
}

impl CompilationSession {
    /// Finds all semantic references for the symbol at `(target_file, byte_offset)` using
    /// the cached or freshly built fast [`SemanticQuerySnapshot`] (zero Layer-1 Verify).
    pub fn references_at(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        target_file: &Path,
        byte_offset: usize,
        include_declaration: bool,
        options: &CompileOptions,
    ) -> RefactorOutcome<ReferencesResult> {
        if options.cancellation.is_cancelled() {
            return RefactorOutcome::Cancelled;
        }
        let query_opts = SemanticQueryOptions::fast(options.clone());
        match self.semantic_query_snapshot(entry, input, &query_opts) {
            SemanticQueryOutcome::Cancelled => RefactorOutcome::Cancelled,
            SemanticQueryOutcome::NonCommittable {
                outcome,
                diagnostics,
            } => RefactorOutcome::NonCommittable {
                outcome,
                diagnostics,
            },
            SemanticQueryOutcome::Ready { snapshot, reused } => {
                let canon_target = input.canonicalize(target_file);
                let Some(fid) = snapshot
                    .file_id_for_path(target_file)
                    .or_else(|| snapshot.file_id_for_path(&canon_target))
                else {
                    return RefactorOutcome::Rejected {
                        snapshot,
                        reused_snapshot: reused,
                        reason: RenameRejectReason::TargetFileNotInProject,
                    };
                };
                match snapshot.references_with_input(
                    input,
                    options.limits.max_source_bytes,
                    fid,
                    byte_offset,
                    include_declaration,
                ) {
                    Some(result) => RefactorOutcome::Ready {
                        snapshot,
                        reused_snapshot: reused,
                        result,
                    },
                    None => RefactorOutcome::Rejected {
                        snapshot,
                        reused_snapshot: reused,
                        reason: RenameRejectReason::NoSymbolAtCursor,
                    },
                }
            }
        }
    }

    /// Validates whether the symbol at `(target_file, byte_offset)` can be safely renamed.
    pub fn prepare_rename_at(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        target_file: &Path,
        byte_offset: usize,
        options: &CompileOptions,
    ) -> RefactorOutcome<PrepareRenameResult> {
        if options.cancellation.is_cancelled() {
            return RefactorOutcome::Cancelled;
        }
        let query_opts = SemanticQueryOptions::fast(options.clone());
        match self.semantic_query_snapshot(entry, input, &query_opts) {
            SemanticQueryOutcome::Cancelled => RefactorOutcome::Cancelled,
            SemanticQueryOutcome::NonCommittable {
                outcome,
                diagnostics,
            } => RefactorOutcome::NonCommittable {
                outcome,
                diagnostics,
            },
            SemanticQueryOutcome::Ready { snapshot, reused } => {
                let canon_target = input.canonicalize(target_file);
                let Some(fid) = snapshot
                    .file_id_for_path(target_file)
                    .or_else(|| snapshot.file_id_for_path(&canon_target))
                else {
                    return RefactorOutcome::Rejected {
                        snapshot,
                        reused_snapshot: reused,
                        reason: RenameRejectReason::TargetFileNotInProject,
                    };
                };
                match snapshot.prepare_rename_at(fid, byte_offset) {
                    Ok(result) => RefactorOutcome::Ready {
                        snapshot,
                        reused_snapshot: reused,
                        result,
                    },
                    Err(reason) => RefactorOutcome::Rejected {
                        snapshot,
                        reused_snapshot: reused,
                        reason,
                    },
                }
            }
        }
    }

    /// Computes and temporary-snapshot-verifies a safe semantic rename plan across
    /// all files in the project rooted at `entry`.
    pub fn rename_at(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        target_file: &Path,
        byte_offset: usize,
        new_name: &str,
        options: &CompileOptions,
    ) -> RefactorOutcome<RenamePlan> {
        if options.cancellation.is_cancelled() {
            return RefactorOutcome::Cancelled;
        }
        let query_opts = SemanticQueryOptions::fast(options.clone());
        match self.semantic_query_snapshot(entry, input, &query_opts) {
            SemanticQueryOutcome::Cancelled => RefactorOutcome::Cancelled,
            SemanticQueryOutcome::NonCommittable {
                outcome,
                diagnostics,
            } => RefactorOutcome::NonCommittable {
                outcome,
                diagnostics,
            },
            SemanticQueryOutcome::Ready { snapshot, reused } => {
                let canon_target = input.canonicalize(target_file);
                let Some(fid) = snapshot
                    .file_id_for_path(target_file)
                    .or_else(|| snapshot.file_id_for_path(&canon_target))
                else {
                    return RefactorOutcome::Rejected {
                        snapshot,
                        reused_snapshot: reused,
                        reason: RenameRejectReason::TargetFileNotInProject,
                    };
                };
                let plan = match snapshot.plan_rename_with_input(
                    input,
                    options.limits.max_source_bytes,
                    fid,
                    byte_offset,
                    new_name,
                ) {
                    Ok(p) => p,
                    Err(reason) => {
                        return RefactorOutcome::Rejected {
                            snapshot,
                            reused_snapshot: reused,
                            reason,
                        };
                    }
                };
                match verify_rename_plan(&snapshot, entry, input, options, &plan) {
                    Ok(()) => RefactorOutcome::Ready {
                        snapshot,
                        reused_snapshot: reused,
                        result: plan,
                    },
                    Err(RenameRejectReason::Cancelled) => RefactorOutcome::Cancelled,
                    Err(reason) => RefactorOutcome::Rejected {
                        snapshot,
                        reused_snapshot: reused,
                        reason,
                    },
                }
            }
        }
    }

    /// Computes and temporary-snapshot-verifies deterministic quick fixes intersecting
    /// `range` in `target_file`.
    #[allow(clippy::too_many_arguments)]
    pub fn code_actions_at(
        &mut self,
        entry: &Path,
        input: &dyn InputView,
        target_file: &Path,
        range_start: usize,
        range_end: usize,
        active_diagnostics: &[Diagnostic],
        options: &CompileOptions,
    ) -> RefactorOutcome<Vec<CodeActionPlan>> {
        if options.cancellation.is_cancelled() {
            return RefactorOutcome::Cancelled;
        }
        let query_opts = SemanticQueryOptions::fast(options.clone());
        match self.semantic_query_snapshot(entry, input, &query_opts) {
            SemanticQueryOutcome::Cancelled => RefactorOutcome::Cancelled,
            SemanticQueryOutcome::NonCommittable {
                outcome,
                diagnostics,
            } => RefactorOutcome::NonCommittable {
                outcome,
                diagnostics,
            },
            SemanticQueryOutcome::Ready { snapshot, reused } => {
                let canon_target = input.canonicalize(target_file);
                let Some(fid) = snapshot
                    .file_id_for_path(target_file)
                    .or_else(|| snapshot.file_id_for_path(&canon_target))
                else {
                    return RefactorOutcome::Rejected {
                        snapshot,
                        reused_snapshot: reused,
                        reason: RenameRejectReason::TargetFileNotInProject,
                    };
                };
                let range = Span::new(fid, range_start, range_end.max(range_start));
                let actions = code_actions_for_snapshot(
                    &snapshot,
                    entry,
                    input,
                    options,
                    fid,
                    range,
                    active_diagnostics,
                );
                if options.cancellation.is_cancelled() {
                    return RefactorOutcome::Cancelled;
                }
                RefactorOutcome::Ready {
                    snapshot,
                    reused_snapshot: reused,
                    result: actions,
                }
            }
        }
    }
}
