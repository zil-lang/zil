#![forbid(unsafe_code)]

//! Stable identities, diagnostics, limits, and byte-compatible SHA-256 fingerprints.

pub mod numeric;
pub mod target;
pub mod telemetry;

pub use target::{
    LAYOUT_RULE_VERSION, ObjectFormat, PointerWidth, RelocModel, ResolvedTarget, RuntimeProfile,
    TargetArch, TargetError, TargetLayout, TargetOs, TrapStrategy, WasmAbiKind, WasmFeatureProfile,
    WasmLinkConfig,
};

mod cancellation;
pub use cancellation::CancellationToken;
mod sha256;
#[cfg(test)]
mod sha256_scalar_reference;
mod source_map;
pub use source_map::*;

use std::fmt;

pub const RULE_VERSION: &str = "ZIL-0.10";
pub const SCHEMA_VERSION: u32 = 50;

// Keep identities untrusted and trivially constructible. They confer no authority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub u32);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub u32);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    pub file: FileId,
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub const fn new(file: FileId, start: usize, end: usize) -> Self {
        Self { file, start, end }
    }
    pub fn join(self, other: Self) -> Self {
        if self.file != other.file {
            return self;
        }
        Self::new(
            self.file,
            self.start.min(other.start),
            self.end.max(other.end),
        )
    }
    pub fn is_valid_for(self, source: &SourceUnit) -> bool {
        self.file == source.file_id
            && self.start <= self.end
            && self.end <= source.text.len()
            && source.text.is_char_boundary(self.start)
            && source.text.is_char_boundary(self.end)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceUnit {
    pub file_id: FileId,
    pub module_id: ModuleId,
    pub path: String,
    pub text: String,
}

impl SourceUnit {
    pub fn new(
        file_id: FileId,
        module_id: ModuleId,
        path: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            file_id,
            module_id,
            path: path.into(),
            text: text.into(),
        }
    }
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(self.text.as_bytes())
    }
    pub fn span(&self) -> Span {
        Span::new(self.file_id, 0, self.text.len())
    }
    pub fn line_column(&self, offset: usize) -> Option<(usize, usize)> {
        if offset > self.text.len() || !self.text.is_char_boundary(offset) {
            return None;
        }
        let prefix = &self.text[..offset];
        Some((
            prefix.bytes().filter(|&x| x == b'\n').count() + 1,
            prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    Lex,
    Parse,
    Expand,
    Types,
    Analyze,
    Verify,
    Lower,
    Codegen,
    Link,
    Run,
    Ct,
    Driver,
}
impl Phase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lex => "lex",
            Self::Parse => "parse",
            Self::Expand => "expand",
            Self::Types => "types",
            Self::Analyze => "analyze",
            Self::Verify => "verify",
            Self::Lower => "lower",
            Self::Codegen => "codegen",
            Self::Link => "link",
            Self::Run => "run",
            Self::Ct => "ct",
            Self::Driver => "driver",
        }
    }
}
impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResultCategory {
    Success,
    SafeReject,
    Unsupported,
    ResourceLimit,
    InfraError,
    Cancelled,
}
impl ResultCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "Success",
            Self::SafeReject => "SafeReject",
            Self::Unsupported => "Unsupported",
            Self::ResourceLimit => "ResourceLimit",
            Self::InfraError => "InfraError",
            Self::Cancelled => "Cancelled",
        }
    }
}
impl fmt::Display for ResultCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A diagnostic can relate several operations to one rule violation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticRole {
    BorrowCreated,
    ConflictingAccess,
    LaterUse,
    Input,
    Result,
    DefinedHere,
    RequiredBy,
    Expected,
    Found,
    CapturedHere,
    SuspensionPoint,
    Contract,
}

impl DiagnosticRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BorrowCreated => "borrow_created",
            Self::ConflictingAccess => "conflicting_access",
            Self::LaterUse => "later_use",
            Self::Input => "input",
            Self::Result => "result",
            Self::DefinedHere => "defined_here",
            Self::RequiredBy => "required_by",
            Self::Expected => "expected",
            Self::Found => "found",
            Self::CapturedHere => "captured_here",
            Self::SuspensionPoint => "suspension_point",
            Self::Contract => "contract",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagnosticIrLocation {
    pub function: u32,
    pub block: Option<u32>,
    pub instruction: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticRelatedLocation {
    pub role: DiagnosticRole,
    pub span: Option<Span>,
    pub ir: Option<DiagnosticIrLocation>,
    pub message: String,
}

fn span_json(span: Option<Span>) -> String {
    span.map_or_else(
        || "null".into(),
        |s| {
            format!(
                "{{\"file\":{},\"start\":{},\"end\":{}}}",
                s.file.0, s.start, s.end
            )
        },
    )
}

impl DiagnosticRelatedLocation {
    fn to_json(&self) -> String {
        let ordinal = |value: Option<u32>| value.map_or_else(|| "null".into(), |n| n.to_string());
        let ir = self.ir.map_or_else(
            || "null".into(),
            |at| {
                format!(
                    "{{\"function\":{},\"block\":{},\"instruction\":{}}}",
                    at.function,
                    ordinal(at.block),
                    ordinal(at.instruction)
                )
            },
        );
        format!(
            "{{\"role\":{},\"span\":{},\"ir\":{},\"message\":{}}}",
            json_string(self.role.as_str()),
            span_json(self.span),
            ir,
            json_string(&self.message)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticOrigin {
    RootCause,
    Derived,
}

impl DiagnosticOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RootCause => "root_cause",
            Self::Derived => "derived",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionApplicability {
    MachineApplicable,
    NeedsConfirmation,
    AssistSkeleton,
    ExplainOnly,
}

impl SuggestionApplicability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MachineApplicable => "machine_applicable",
            Self::NeedsConfirmation => "needs_confirmation",
            Self::AssistSkeleton => "assist_skeleton",
            Self::ExplainOnly => "explain_only",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticEdit {
    pub span: Span,
    pub replacement: String,
    pub expected_text: Option<String>,
}

impl DiagnosticEdit {
    fn to_json(&self) -> String {
        let expected = self
            .expected_text
            .as_deref()
            .map_or_else(|| "null".into(), json_string);
        format!(
            "{{\"span\":{},\"replacement\":{},\"expected_text\":{}}}",
            span_json(Some(self.span)),
            json_string(&self.replacement),
            expected
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticSuggestion {
    pub id: String,
    pub message: String,
    pub applicability: SuggestionApplicability,
    pub edits: Vec<DiagnosticEdit>,
}

impl DiagnosticSuggestion {
    fn to_json(&self) -> String {
        format!(
            "{{\"id\":{},\"message\":{},\"applicability\":{},\"edits\":[{}]}}",
            json_string(&self.id),
            json_string(&self.message),
            json_string(self.applicability.as_str()),
            self.edits
                .iter()
                .map(DiagnosticEdit::to_json)
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}

/// Optional structured metadata carried on diagnostics without allocating on the success path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticDetails {
    pub rule: Option<String>,
    pub reason: Option<String>,
    pub origin: Option<DiagnosticOrigin>,
    pub expected_type: Option<String>,
    pub found_type: Option<String>,
    pub parameter_index: Option<u32>,
    pub parameter_name: Option<String>,
    pub constraint_source: Option<String>,
    pub missing_items: Vec<String>,
    pub suggestions: Vec<DiagnosticSuggestion>,
}

impl DiagnosticDetails {
    pub fn to_json(&self) -> String {
        let opt_str = |v: Option<&str>| v.map_or_else(|| "null".into(), json_string);
        let opt_u32 = |v: Option<u32>| v.map_or_else(|| "null".into(), |n| n.to_string());
        format!(
            "{{\"rule\":{},\"reason\":{},\"origin\":{},\"expected_type\":{},\"found_type\":{},\"parameter_index\":{},\"parameter_name\":{},\"constraint_source\":{},\"missing_items\":[{}],\"suggestions\":[{}]}}",
            opt_str(self.rule.as_deref()),
            opt_str(self.reason.as_deref()),
            opt_str(self.origin.map(DiagnosticOrigin::as_str)),
            opt_str(self.expected_type.as_deref()),
            opt_str(self.found_type.as_deref()),
            opt_u32(self.parameter_index),
            opt_str(self.parameter_name.as_deref()),
            opt_str(self.constraint_source.as_deref()),
            self.missing_items
                .iter()
                .map(|m| json_string(m))
                .collect::<Vec<_>>()
                .join(","),
            self.suggestions
                .iter()
                .map(DiagnosticSuggestion::to_json)
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub phase: Phase,
    pub category: ResultCategory,
    pub code: String,
    pub message: String,
    pub span: Option<Span>,
    pub notes: Vec<String>,
    pub related: Vec<DiagnosticRelatedLocation>,
    pub details: Option<Box<DiagnosticDetails>>,
}
impl Diagnostic {
    pub fn new(
        phase: Phase,
        category: ResultCategory,
        code: impl Into<String>,
        message: impl Into<String>,
        span: Option<Span>,
    ) -> Self {
        Self {
            phase,
            category,
            code: code.into(),
            message: message.into(),
            span,
            notes: Vec::new(),
            related: Vec::new(),
            details: None,
        }
    }
    pub fn error(
        phase: Phase,
        code: impl Into<String>,
        span: Option<Span>,
        message: impl Into<String>,
    ) -> Self {
        Self::new(phase, ResultCategory::SafeReject, code, message, span)
    }
    pub fn warning(
        phase: Phase,
        code: impl Into<String>,
        span: Option<Span>,
        message: impl Into<String>,
    ) -> Self {
        Self::new(phase, ResultCategory::Success, code, message, span)
    }
    pub fn is_warning(&self) -> bool {
        self.category == ResultCategory::Success
    }
    pub fn unsupported(phase: Phase, feature: impl Into<String>, span: Option<Span>) -> Self {
        Self::new(
            phase,
            ResultCategory::Unsupported,
            "E-UNSUPPORTED",
            feature,
            span,
        )
    }
    pub fn limit(phase: Phase, message: impl Into<String>, span: Option<Span>) -> Self {
        Self::new(
            phase,
            ResultCategory::ResourceLimit,
            "E-RESOURCE-LIMIT",
            message,
            span,
        )
    }
    pub fn details_mut(&mut self) -> &mut DiagnosticDetails {
        self.details
            .get_or_insert_with(|| Box::new(DiagnosticDetails::default()))
    }
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
    pub fn with_rule(mut self, rule: impl Into<String>) -> Self {
        self.details_mut().rule = Some(rule.into());
        self
    }
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.details_mut().reason = Some(reason.into());
        self
    }
    pub fn with_origin(mut self, origin: DiagnosticOrigin) -> Self {
        self.details_mut().origin = Some(origin);
        self
    }
    pub fn with_expected_found(mut self, expected: Option<String>, found: Option<String>) -> Self {
        let d = self.details_mut();
        d.expected_type = expected;
        d.found_type = found;
        self
    }
    pub fn with_parameter(mut self, index: u32, name: Option<String>) -> Self {
        let d = self.details_mut();
        d.parameter_index = Some(index);
        d.parameter_name = name;
        self
    }
    pub fn with_constraint_source(mut self, source: impl Into<String>) -> Self {
        self.details_mut().constraint_source = Some(source.into());
        self
    }
    pub fn with_missing_items(mut self, items: Vec<String>) -> Self {
        self.details_mut().missing_items = items;
        self
    }
    pub fn push_suggestion(&mut self, suggestion: DiagnosticSuggestion) {
        self.details_mut().suggestions.push(suggestion);
    }
    pub fn with_suggestion(mut self, suggestion: DiagnosticSuggestion) -> Self {
        self.push_suggestion(suggestion);
        self
    }
    pub fn relate(
        &mut self,
        role: DiagnosticRole,
        span: Option<Span>,
        ir: Option<DiagnosticIrLocation>,
        message: impl Into<String>,
    ) {
        self.related.push(DiagnosticRelatedLocation {
            role,
            span,
            ir,
            message: message.into(),
        });
    }
    pub fn to_json(&self) -> String {
        let details_suffix = self
            .details
            .as_deref()
            .map(|d| format!(",\"details\":{}", d.to_json()))
            .unwrap_or_default();
        format!(
            "{{\"phase\":{},\"category\":{},\"code\":{},\"message\":{},\"span\":{},\"notes\":[{}],\"related\":[{}]{}}}",
            json_string(self.phase.as_str()),
            json_string(self.category.as_str()),
            json_string(&self.code),
            json_string(&self.message),
            span_json(self.span),
            self.notes
                .iter()
                .map(|n| json_string(n))
                .collect::<Vec<_>>()
                .join(","),
            self.related
                .iter()
                .map(DiagnosticRelatedLocation::to_json)
                .collect::<Vec<_>>()
                .join(","),
            details_suffix
        )
    }
}
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.phase, self.category, self.code, self.message
        )
    }
}
pub type CompileResult<T> = Result<T, Vec<Diagnostic>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_source_bytes: usize,
    pub max_tokens: usize,
    pub max_nodes: usize,
    pub max_functions: usize,
    pub max_blocks: usize,
    pub max_instructions: usize,
    pub max_locals: usize,
    pub max_values: usize,
    pub max_analysis_steps: usize,
    pub max_ct_steps: u64,
    pub max_call_depth: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_source_bytes: 16 * 1024 * 1024,
            max_tokens: 1_000_000,
            max_nodes: 1_000_000,
            max_functions: 10_000,
            max_blocks: 100_000,
            max_instructions: 1_000_000,
            max_locals: 100_000,
            max_values: 1_000_000,
            max_analysis_steps: 10_000_000,
            max_ct_steps: 1_000_000,
            max_call_depth: 256,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Endian {
    Little,
    Big,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetProfile {
    pub id: String,
    pub triple: String,
    pub pointer_width: u16,
    pub endian: Endian,
    pub backend: String,
    pub rule_version: String,
    pub checked_arithmetic: bool,
}
impl TargetProfile {
    pub fn linux_x64_llvm() -> Self {
        Self {
            id: "linux-x86_64-llvm".into(),
            triple: "x86_64-unknown-linux-gnu".into(),
            pointer_width: 64,
            endian: Endian::Little,
            backend: "llvm".into(),
            rule_version: RULE_VERSION.into(),
            checked_arithmetic: true,
        }
    }
    pub fn windows_x64_llvm() -> Self {
        Self {
            id: "win64-llvm".into(),
            triple: "x86_64-pc-windows-msvc".into(),
            pointer_width: 64,
            endian: Endian::Little,
            backend: "llvm".into(),
            rule_version: RULE_VERSION.into(),
            checked_arithmetic: true,
        }
    }
    pub fn wasm32_unknown_llvm() -> Self {
        Self {
            id: "wasm32-llvm".into(),
            triple: "wasm32-unknown-unknown".into(),
            pointer_width: 32,
            endian: Endian::Little,
            backend: "llvm".into(),
            rule_version: RULE_VERSION.into(),
            checked_arithmetic: true,
        }
    }
    pub fn resolve(&self) -> Result<ResolvedTarget, TargetError> {
        ResolvedTarget::from_profile(self)
    }
    pub fn is_supported_x64_llvm(&self) -> bool {
        matches!(
            self.resolve(),
            Ok(ResolvedTarget::LinuxX64 | ResolvedTarget::WindowsX64)
        )
    }
    pub fn host_llvm() -> Self {
        let triple = match (std::env::consts::ARCH, std::env::consts::OS) {
            ("x86_64", "linux") => "x86_64-unknown-linux-gnu".into(),
            ("aarch64", "linux") => "aarch64-unknown-linux-gnu".into(),
            ("x86_64", "windows") => "x86_64-pc-windows-msvc".into(),
            ("aarch64", "macos") => "aarch64-apple-darwin".into(),
            (arch, os) => format!("{arch}-unknown-{os}"),
        };
        Self {
            id: "native-llvm".into(),
            triple,
            pointer_width: usize::BITS as u16,
            endian: if cfg!(target_endian = "little") {
                Endian::Little
            } else {
                Endian::Big
            },
            backend: "llvm".into(),
            rule_version: RULE_VERSION.into(),
            checked_arithmetic: true,
        }
    }
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(self.to_json().as_bytes())
    }
    pub fn to_json(&self) -> String {
        format!(
            "{{\"id\":{},\"triple\":{},\"pointer_width\":{},\"endian\":{},\"backend\":{},\"rule_version\":{},\"checked_arithmetic\":{}}}",
            json_string(&self.id),
            json_string(&self.triple),
            self.pointer_width,
            json_string(if self.endian == Endian::Little {
                "little"
            } else {
                "big"
            }),
            json_string(&self.backend),
            json_string(&self.rule_version),
            self.checked_arithmetic
        )
    }
}
impl Default for TargetProfile {
    fn default() -> Self {
        Self::host_llvm()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint(pub [u8; 32]);
impl Fingerprint {
    pub const ZERO: Self = Self([0; 32]);
    pub fn of(bytes: &[u8]) -> Self {
        Self(sha256::digest(bytes))
    }
    pub fn to_hex(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for b in self.0 {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
        out
    }
    pub fn from_hex(text: &str) -> Option<Self> {
        if text.len() != 64 {
            return None;
        }
        let mut bytes = [0; 32];
        for (i, pair) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let digit = |x: u8| match x {
                b'0'..=b'9' => Some(x - b'0'),
                b'a'..=b'f' => Some(x - b'a' + 10),
                b'A'..=b'F' => Some(x - b'A' + 10),
                _ => None,
            };
            bytes[i] = digit(pair[0])? * 16 + digit(pair[1])?;
        }
        Some(Self(bytes))
    }
}
impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Incremental SHA-256 for machine inputs and object bytes. No authority is
/// conferred by a fingerprint. `Hash` encodings are compiler-specific: callers
/// persisting a derived-Hash digest must also bind that compiler's identity.
#[derive(Clone)]
pub struct FingerprintBuilder(sha256::Sha256);
impl FingerprintBuilder {
    pub fn new() -> Self {
        Self(sha256::Sha256::new())
    }
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
    pub fn digest(self) -> Fingerprint {
        Fingerprint(self.0.finish())
    }
}
impl Default for FingerprintBuilder {
    fn default() -> Self {
        Self::new()
    }
}
impl std::hash::Hasher for FingerprintBuilder {
    fn write(&mut self, bytes: &[u8]) {
        self.update(bytes);
    }
    // Hash-derived cache keys use digest(), never this lossy 64-bit interface.
    fn finish(&self) -> u64 {
        u64::from_le_bytes(
            self.clone().digest().0[..8]
                .try_into()
                .expect("eight bytes"),
        )
    }
}

/// Return a complete JSON string literal, including quotes. UTF-8 stays UTF-8.
pub fn json_string(text: &str) -> String {
    use fmt::Write;
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{0}'..='\u{1f}' => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}
pub fn json_escape(text: &str) -> String {
    let quoted = json_string(text);
    quoted[1..quoted.len() - 1].to_owned()
}

/// Three independent deployment build choices (`spec/async.md §10.3`) plus
/// optional bounded-group capacity and static RAM budget verification (`§10.4`).
///
/// Ordinary host builds keep `AsyncDeploymentPolicy::default()` (all checks off,
/// zero compile-time or runtime overhead per `spec/async.md §10.2`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AsyncDeploymentPolicy {
    /// No OS dependency; `blocking(...)` requires `has_blocking_pool == true`.
    pub bare_metal: bool,
    /// Whether the target supplies a blocking thread pool for `blocking(...)`.
    pub has_blocking_pool: bool,
    /// All reachable paths must be free of general-purpose heap allocation.
    pub no_heap: bool,
    /// Every infallible `go` must statically prove capacity in its bounded group.
    pub fallible_capacity: bool,
    /// Optional default bounded task group capacity (in simultaneous task slots).
    pub default_group_capacity: Option<u32>,
    /// Optional static RAM upper-bound budget in bytes (`spec/async.md §10.4`).
    pub ram_budget_bytes: Option<u64>,
    /// Emit structured per-entry layout and RAM upper-bound report.
    pub emit_capacity_report: bool,
}

impl Default for AsyncDeploymentPolicy {
    fn default() -> Self {
        Self {
            bare_metal: false,
            has_blocking_pool: true,
            no_heap: false,
            fallible_capacity: false,
            default_group_capacity: None,
            ram_budget_bytes: None,
            emit_capacity_report: false,
        }
    }
}

impl AsyncDeploymentPolicy {
    pub fn is_active(&self) -> bool {
        self.bare_metal
            || self.no_heap
            || self.fallible_capacity
            || self.default_group_capacity.is_some()
            || self.ram_budget_bytes.is_some()
            || self.emit_capacity_report
    }
}

/// Static layout & concurrency summary for one reachable function (`spec/async.md §10.4`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsyncEntryLayout {
    pub fn_index: u32,
    pub name: String,
    pub suspends: bool,
    pub frame_bytes: u64,
    pub frame_align: u64,
    /// `None` indicates an unbounded peak (e.g., loop spawn without per-iteration wait).
    pub peak_concurrent_spawns: Option<u32>,
    pub bounded_group_capacity: Option<u32>,
}

/// Static BSS pool dimensions emitted by `zil-backend-llvm` when `--no-heap` is active
/// (`spec/async.md §10.3–§10.4`), eliminating runtime `calloc`/`realloc`/`free` for async
/// scopes, bounded task groups, task blocks, and timer shards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NoHeapAsyncStoragePlan {
    pub scope_slots: u64,
    pub group_slots: u64,
    pub default_task_slots: u64,
    pub task_slots: u64,
    pub task_slot_bytes: u64,
}

/// Maximum suspending call-chain depth inlined into parent frames (`spec/async.md §10.4`).
/// Shared between `zil-semantics`/`zil-check` deployment verification and `zil-backend-llvm`
/// frame lowering so `--no-heap` never compiles a reachable call to `@__zil_async_frame_alloc`.
pub const MAX_INLINE_FRAME_DEPTH: usize = 16;

/// Static capacity and RAM upper-bound verification report (`spec/async.md §10.4`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsyncCapacityReport {
    pub entries: Vec<AsyncEntryLayout>,
    pub static_groups_bytes: u64,
    pub static_runtime_tables_bytes: u64,
    pub sync_stack_reserve_bytes: u64,
    pub total_ram_upper_bound: u64,
    pub ram_budget_bytes: Option<u64>,
    pub unverified_chains: Vec<String>,
    pub no_heap_storage: Option<NoHeapAsyncStoragePlan>,
}

impl AsyncCapacityReport {
    pub fn to_json(&self) -> String {
        use fmt::Write;
        let mut out = String::new();
        out.push_str("{\"entries\":[");
        for (i, e) in self.entries.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let peak = match e.peak_concurrent_spawns {
                Some(v) => v.to_string(),
                None => "null".to_string(),
            };
            let cap = match e.bounded_group_capacity {
                Some(v) => v.to_string(),
                None => "null".to_string(),
            };
            let _ = write!(
                out,
                "{{\"fn_index\":{},\"name\":{},\"suspends\":{},\"frame_bytes\":{},\"frame_align\":{},\"peak_concurrent_spawns\":{},\"bounded_group_capacity\":{}}}",
                e.fn_index,
                json_string(&e.name),
                e.suspends,
                e.frame_bytes,
                e.frame_align,
                peak,
                cap,
            );
        }
        let budget = match self.ram_budget_bytes {
            Some(v) => v.to_string(),
            None => "null".to_string(),
        };
        let _ = write!(
            out,
            "],\"static_groups_bytes\":{},\"static_runtime_tables_bytes\":{},\"sync_stack_reserve_bytes\":{},\"total_ram_upper_bound\":{},\"ram_budget_bytes\":{},\"unverified_chains\":[",
            self.static_groups_bytes,
            self.static_runtime_tables_bytes,
            self.sync_stack_reserve_bytes,
            self.total_ram_upper_bound,
            budget,
        );
        for (i, chain) in self.unverified_chains.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&json_string(chain));
        }
        out.push_str("]}");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sha256_known_answers() {
        assert_eq!(
            Fingerprint::of(b"").to_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            Fingerprint::of(b"abc").to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            Fingerprint::of(&vec![b'a'; 1_000_000]).to_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }
    #[test]
    fn json_controls_and_unicode() {
        assert_eq!(json_string("\"\\\n\0汉"), "\"\\\"\\\\\\n\\u0000汉\"");
    }
    #[test]
    fn span_utf8_bounds() {
        let s = SourceUnit::new(FileId(1), ModuleId(1), "test", "中\nx");
        assert!(Span::new(FileId(1), 0, 3).is_valid_for(&s));
        assert!(!Span::new(FileId(1), 1, 3).is_valid_for(&s));
        assert_eq!(s.line_column(4), Some((2, 1)));
    }
}
