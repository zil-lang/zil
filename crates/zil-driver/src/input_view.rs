//! Unified immutable project input snapshot (`InputView`) and diagnostic report
//! contract (`DiagnosticReport`) for multi-file editor/LSP diagnostics and CLI
//! compilation.
//!
//! Design invariants:
//! - Single request consistency: one [`CompilationSession::diagnose`] call reads
//!   the entry file, module discovery probes, directory checks, and all imported
//!   sources exclusively through the supplied immutable `&dyn InputView`.
//! - Zero full-project copying per edit: callers (such as `zil-ide`) can implement
//!   [`InputView`] directly over their `Arc<str>` document store or construct a
//!   lightweight [`OverlayInputView`] referencing `Arc<str>` overlays.
//! - Deletion masking: [`OverlayEntry::Deleted`] hides existing disk files so
//!   unsaved deletions behave identically to on-disk removals.
//! - Complete source indexing: [`DiagnosticReport::sources`] records the exact
//!   [`SourceIdentity`] (including `Arc<str>` text, `origin`, `version`, and
//!   `fingerprint`) of every source read during the request on BOTH success and
//!   failure, enabling exact UTF-16 primary and cross-file related span mapping.
//! - Explicit coverage and outcome semantics: [`DiagnosticOutcome`] and
//!   [`DiagnosticCoverage`] keep `Success`, `SemanticReject`, `Unsupported`,
//!   `Cancelled`, `ResourceLimit`, and `InternalError` strictly distinct so editors
//!   never overwrite valid diagnostics on non-committable failures.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use zil_base::{Diagnostic, FileId, Fingerprint, ModuleId, Phase, ResultCategory};

use crate::CompileReport;

/// Existence classification of a path within an immutable [`InputView`] snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFileState {
    /// Provided by an in-memory unsaved overlay (takes precedence over disk).
    Overlay,
    /// Backed by an existing regular file on disk.
    Disk,
    /// Absent in this snapshot (not on disk, or explicitly masked as deleted).
    Missing,
}

impl InputFileState {
    #[inline]
    pub const fn exists(self) -> bool {
        !matches!(self, Self::Missing)
    }
}

/// Origin of a source text loaded during compilation or diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SourceOrigin {
    Overlay,
    Disk,
    EmbeddedStd,
}

/// Immutable UTF-8 source payload returned by [`InputView::read_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputSource {
    pub text: Arc<str>,
    pub origin: SourceOrigin,
    /// Optional caller-assigned document version (for example, an LSP document version).
    pub version: Option<i32>,
    /// SHA-256 content fingerprint of `text.as_bytes()`.
    pub fingerprint: Fingerprint,
}

impl InputSource {
    pub fn from_arc(text: Arc<str>, origin: SourceOrigin, version: Option<i32>) -> Self {
        let fingerprint = Fingerprint::of(text.as_bytes());
        Self {
            text,
            origin,
            version,
            fingerprint,
        }
    }

    pub fn from_string(text: String, origin: SourceOrigin, version: Option<i32>) -> Self {
        Self::from_arc(Arc::from(text), origin, version)
    }
}

/// Structured read error from [`InputView::read_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputError {
    NotFound,
    NotUtf8,
    ResourceLimit(String),
    Io(String),
}

impl InputError {
    pub(crate) fn into_diagnostic(self, path: &Path) -> Diagnostic {
        match self {
            Self::NotFound => Diagnostic::error(
                Phase::Driver,
                "E-IO",
                None,
                format!("file not found in input snapshot: {}", path.display()),
            ),
            Self::NotUtf8 => Diagnostic::error(
                Phase::Parse,
                "E-UTF8",
                None,
                format!("{} is not valid UTF-8", path.display()),
            ),
            Self::ResourceLimit(msg) => Diagnostic::limit(Phase::Parse, msg, None),
            Self::Io(msg) => Diagnostic::new(
                Phase::Driver,
                ResultCategory::InfraError,
                "E-IO",
                format!("failed to read {}: {msg}", path.display()),
                None,
            ),
        }
    }
}

/// Normalizes a path into a deterministic lookup key without requiring the leaf
/// file to exist on disk.
///
/// If an ancestor directory exists on disk, its real canonical prefix is preserved
/// (so symlinks match `fs::canonicalize`), while non-existent trailing segments
/// are normalized lexically (`.`, `..`).
pub fn normalize_input_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };

    // Lexical normalization first so `..` components collapse cleanly.
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(comp.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }

    // Canonicalize the deepest existing ancestor so symlinked roots (e.g. /tmp -> /private/tmp)
    // unify with `fs::canonicalize` paths on disk.
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = normalized.as_path();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return normalized;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return normalized;
        };
        cur = parent;
    }
    let Ok(mut base) = fs::canonicalize(cur) else {
        return normalized;
    };
    for seg in suffix.into_iter().rev() {
        base.push(seg);
    }
    base
}

/// Safe POSIX inode & kernel-timestamp identity used with a Racy-Git `ctime`
/// margin guard to avoid re-reading unmodified disk files on repeated hot queries.
///
/// Never relies on `(len, mtime)` alone: requires matching `(dev, ino, mode, len,
/// mtime_sec, mtime_nsec, ctime_sec, ctime_nsec)` AND `observed_at - ctime >= 50ms`
/// (more than 12x the Linux `CONFIG_HZ=250` coarse clock tick) on both observation
/// and re-check so same-length edits within the same filesystem timestamp tick,
/// `chmod` changes, `utimensat` backdating, renames, and clock jumps always fall
/// back to full content hashing.
///
/// On non-Unix platforms (where unforgeable POSIX `ctime` is not exposed by `std`),
/// `from_path` always returns `None`, falling back to full content verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskFileStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    len: u64,
    #[cfg(unix)]
    mtime_sec: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime_sec: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(unix)]
    non_racy: bool,
}

impl DiskFileStamp {
    #[cfg(unix)]
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        const RACY_STAT_GUARD: Duration = Duration::from_millis(50);

        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let now = SystemTime::now();
        let ctime_sec = meta.ctime();
        let ctime_nsec = meta.ctime_nsec();
        let non_racy = if ctime_sec >= 0 && (0..1_000_000_000).contains(&ctime_nsec) {
            let ctime = UNIX_EPOCH + Duration::new(ctime_sec as u64, ctime_nsec as u32);
            now.duration_since(ctime)
                .is_ok_and(|age| age >= RACY_STAT_GUARD)
        } else {
            false
        };
        Some(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            mode: meta.mode(),
            len: meta.len(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec,
            ctime_nsec,
            non_racy,
        })
    }

    #[cfg(not(unix))]
    pub(crate) fn from_path(_path: &Path) -> Option<Self> {
        None
    }

    #[cfg(unix)]
    pub(crate) fn same_inode_state(&self, other: &Self) -> bool {
        self.dev == other.dev
            && self.ino == other.ino
            && self.mode == other.mode
            && self.len == other.len
            && self.mtime_sec == other.mtime_sec
            && self.mtime_nsec == other.mtime_nsec
            && self.ctime_sec == other.ctime_sec
            && self.ctime_nsec == other.ctime_nsec
    }

    #[cfg(not(unix))]
    pub(crate) fn same_inode_state(&self, _other: &Self) -> bool {
        false
    }

    #[cfg(unix)]
    pub(crate) const fn is_non_racy(&self) -> bool {
        self.non_racy
    }

    #[cfg(not(unix))]
    pub(crate) const fn is_non_racy(&self) -> bool {
        false
    }

    pub(crate) fn matches_non_racy(&self, current: &Self) -> bool {
        self.is_non_racy() && current.is_non_racy() && self.same_inode_state(current)
    }
}

/// Read-only immutable project input snapshot consumed by [`crate::CompilationSession::diagnose`].
///
/// Every file existence probe, directory probe, module search, and file read during
/// a single diagnosis request goes strictly through this trait.
pub trait InputView: Send + Sync {
    /// Snapshot revision identifier bound to this immutable view.
    fn revision(&self) -> u64;

    /// Normalizes `path` into this view's canonical lookup path (must succeed for
    /// both on-disk files and unsaved in-memory-only files).
    fn canonicalize(&self, path: &Path) -> PathBuf {
        normalize_input_path(path)
    }

    /// Queries whether `path` is overlaid in memory, present on disk, or missing/deleted.
    fn file_state(&self, path: &Path) -> InputFileState;

    /// Queries whether `path` is a directory in this snapshot (including virtual
    /// parent directories implied by overlaid files).
    fn is_dir(&self, path: &Path) -> bool;

    /// Reads the UTF-8 source text of `path`, enforcing `max_bytes`.
    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<InputSource, InputError>;

    /// Optional OS-backed disk file stamp for non-overlaid disk files. Custom or
    /// non-Unix views return `None` to force full content verification.
    fn disk_file_stamp(&self, _path: &Path) -> Option<DiskFileStamp> {
        None
    }
}

/// Zero-overhead filesystem-backed [`InputView`] used by ordinary CLI compilation.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsInputView;

impl FsInputView {
    pub(crate) fn read_disk_file(path: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        let mut file = File::open(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                InputError::NotFound
            } else {
                InputError::Io(e.to_string())
            }
        })?;
        let mut bytes = Vec::new();
        let cap = max_bytes.saturating_add(1);
        file.by_ref()
            .take(cap as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| InputError::Io(e.to_string()))?;
        if bytes.len() > max_bytes {
            return Err(InputError::ResourceLimit(
                "source exceeds max_source_bytes limit".to_owned(),
            ));
        }
        let text = String::from_utf8(bytes).map_err(|_| InputError::NotUtf8)?;
        Ok(InputSource::from_string(text, SourceOrigin::Disk, None))
    }
}

impl InputView for FsInputView {
    fn revision(&self) -> u64 {
        0
    }

    fn file_state(&self, path: &Path) -> InputFileState {
        if path.is_file() {
            InputFileState::Disk
        } else {
            InputFileState::Missing
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        Self::read_disk_file(path, max_bytes)
    }

    fn disk_file_stamp(&self, path: &Path) -> Option<DiskFileStamp> {
        DiskFileStamp::from_path(path)
    }
}

/// One entry in an [`OverlayInputView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayEntry {
    /// Unsaved in-memory file content overriding any file on disk.
    Text {
        text: Arc<str>,
        version: Option<i32>,
    },
    /// Explicit deletion tombstone masking any existing file on disk.
    Deleted,
}

impl OverlayEntry {
    pub fn text(text: impl Into<Arc<str>>, version: Option<i32>) -> Self {
        Self::Text {
            text: text.into(),
            version,
        }
    }
}

/// Lightweight immutable overlay snapshot layering unsaved edits and deletion
/// tombstones over optional disk fallback, sharing `Arc<str>` buffers with zero
/// full-project copying.
#[derive(Clone, Debug)]
pub struct OverlayInputView {
    revision: u64,
    disk_fallback: bool,
    entries: Arc<BTreeMap<PathBuf, OverlayEntry>>,
}

impl OverlayInputView {
    /// Creates an immutable snapshot backed by disk for non-overlaid paths.
    pub fn with_disk_fallback(
        revision: u64,
        overlays: impl IntoIterator<Item = (PathBuf, OverlayEntry)>,
    ) -> Self {
        let mut map = BTreeMap::new();
        for (path, entry) in overlays {
            map.insert(normalize_input_path(&path), entry);
        }
        Self {
            revision,
            disk_fallback: true,
            entries: Arc::new(map),
        }
    }

    /// Creates a pure in-memory snapshot with no disk reads at all.
    pub fn memory_only(
        revision: u64,
        overlays: impl IntoIterator<Item = (PathBuf, OverlayEntry)>,
    ) -> Self {
        let mut map = BTreeMap::new();
        for (path, entry) in overlays {
            map.insert(normalize_input_path(&path), entry);
        }
        Self {
            revision,
            disk_fallback: false,
            entries: Arc::new(map),
        }
    }

    /// Creates a snapshot directly from a pre-normalized `Arc<BTreeMap<...>>` without cloning.
    pub fn from_shared(
        revision: u64,
        disk_fallback: bool,
        entries: Arc<BTreeMap<PathBuf, OverlayEntry>>,
    ) -> Self {
        Self {
            revision,
            disk_fallback,
            entries,
        }
    }
}

impl InputView for OverlayInputView {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn file_state(&self, path: &Path) -> InputFileState {
        let key = normalize_input_path(path);
        match self.entries.get(&key) {
            Some(OverlayEntry::Text { .. }) => InputFileState::Overlay,
            Some(OverlayEntry::Deleted) => InputFileState::Missing,
            None => {
                if self.disk_fallback && key.is_file() {
                    InputFileState::Disk
                } else {
                    InputFileState::Missing
                }
            }
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        let key = normalize_input_path(path);
        // Any live overlaid file nested under `key` implies `key` exists as a directory.
        let has_live_child = self.entries.iter().any(|(p, entry)| {
            matches!(entry, OverlayEntry::Text { .. }) && p != &key && p.starts_with(&key)
        });
        if has_live_child {
            return true;
        }
        self.disk_fallback && key.is_dir()
    }

    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        let key = normalize_input_path(path);
        match self.entries.get(&key) {
            Some(OverlayEntry::Text { text, version }) => {
                if text.len() > max_bytes {
                    return Err(InputError::ResourceLimit(
                        "source exceeds max_source_bytes limit".to_owned(),
                    ));
                }
                Ok(InputSource::from_arc(
                    Arc::clone(text),
                    SourceOrigin::Overlay,
                    *version,
                ))
            }
            Some(OverlayEntry::Deleted) => Err(InputError::NotFound),
            None => {
                if self.disk_fallback {
                    FsInputView::read_disk_file(&key, max_bytes)
                } else {
                    Err(InputError::NotFound)
                }
            }
        }
    }

    fn disk_file_stamp(&self, path: &Path) -> Option<DiskFileStamp> {
        if !self.disk_fallback {
            return None;
        }
        let key = normalize_input_path(path);
        if self.entries.contains_key(&key) {
            return None;
        }
        DiskFileStamp::from_path(&key)
    }
}

/// Result of verifying that every input observed during a single diagnosis
/// request still matches the underlying [`InputView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputConsistencyError {
    /// At least one observed file, existence probe, directory probe, or
    /// missing-candidate probe changed during the request.
    Drift(PathBuf),
    /// A transient I/O error occurred while re-validating an observed file.
    Io(PathBuf, String),
    /// Re-validating an observed file exceeded a configured resource limit.
    ResourceLimit(PathBuf, String),
}

impl InputConsistencyError {
    pub(crate) fn into_diagnostic(self) -> Diagnostic {
        match self {
            Self::Drift(path) => Diagnostic::new(
                Phase::Driver,
                ResultCategory::InfraError,
                "E-INPUT-DRIFT",
                format!(
                    "input snapshot changed during diagnosis: {}",
                    path.display()
                ),
                None,
            ),
            Self::Io(path, msg) => Diagnostic::new(
                Phase::Driver,
                ResultCategory::InfraError,
                "E-IO",
                format!("failed to read {}: {msg}", path.display()),
                None,
            ),
            Self::ResourceLimit(path, msg) => InputError::ResourceLimit(msg).into_diagnostic(&path),
        }
    }
}

#[derive(Default)]
struct RecordedInputState {
    canon: BTreeMap<PathBuf, PathBuf>,
    file_states: BTreeMap<PathBuf, InputFileState>,
    dir_states: BTreeMap<PathBuf, bool>,
    files: BTreeMap<PathBuf, (usize, Result<InputSource, InputError>)>,
    disk_stamps: BTreeMap<PathBuf, Option<DiskFileStamp>>,
}

/// Request-scoped memoizing wrapper around `&dyn InputView`.
///
/// Guarantees that:
/// 1. Repeated `canonicalize`, `file_state`, `is_dir`, `disk_file_stamp`, and
///    `read_file` queries for the same path within a single request observe
///    identical results (even across parallel read workers or multi-root queries).
/// 2. [`Self::verify_consistent`] re-validates ONLY the paths actually observed
///    during this request (`O(|observed|)`, zero full-repo scans) before any
///    diagnostics, semantic snapshots, observed-dependency graphs, or disk
///    caches are committed.
pub(crate) struct RecordedInputView<'a> {
    inner: &'a dyn InputView,
    state: Mutex<RecordedInputState>,
}

/// Public request-scoped memoizing [`InputView`] adapter that deduplicates
/// `canonicalize`, `file_state`, `is_dir`, `disk_file_stamp`, and `read_file`
/// observations across shared dependencies in multi-root queries or coalesced
/// in-flight freshness checks.
pub struct MemoizedInputView<'a> {
    recorded: RecordedInputView<'a>,
}

impl<'a> MemoizedInputView<'a> {
    pub fn new(inner: &'a dyn InputView) -> Self {
        Self {
            recorded: RecordedInputView::new(inner),
        }
    }
}

impl InputView for MemoizedInputView<'_> {
    fn revision(&self) -> u64 {
        self.recorded.revision()
    }

    fn canonicalize(&self, path: &Path) -> PathBuf {
        self.recorded.canonicalize(path)
    }

    fn file_state(&self, path: &Path) -> InputFileState {
        self.recorded.file_state(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.recorded.is_dir(path)
    }

    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        self.recorded.read_file(path, max_bytes)
    }

    fn disk_file_stamp(&self, path: &Path) -> Option<DiskFileStamp> {
        self.recorded.disk_file_stamp(path)
    }
}

impl<'a> RecordedInputView<'a> {
    pub(crate) fn new(inner: &'a dyn InputView) -> Self {
        Self {
            inner,
            state: Mutex::new(RecordedInputState::default()),
        }
    }

    pub(crate) fn observations(&self) -> RecordedObservations {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let verified_stamps: BTreeMap<PathBuf, DiskFileStamp> = guard
            .disk_stamps
            .iter()
            .filter_map(|(k, v)| (*v).map(|stamp| (k.clone(), stamp)))
            .collect();
        RecordedObservations {
            canon: guard.canon.clone(),
            file_states: guard.file_states.clone(),
            dir_states: guard.dir_states.clone(),
            files: guard.files.clone(),
            file_stamps: Mutex::new(verified_stamps),
        }
    }

    pub(crate) fn verify_consistent(&self) -> Result<(), InputConsistencyError> {
        self.observations().verify_against(self.inner)
    }

    /// Cancellation-aware consistency verification: checks `cancel` before and
    /// after every underlying `InputView` observation. Returns `Ok(false)` if
    /// cancelled, `Ok(true)` if consistent.
    pub(crate) fn verify_consistent_with_cancel(
        &self,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> Result<bool, InputConsistencyError> {
        self.observations()
            .verify_against_with_cancel(self.inner, cancel)
    }
}

/// Immutable snapshot of every `InputView` observation made during a request.
/// Reused both for pre-commit drift checking (C3.1/C3.3) and O(|observed|)
/// semantic-query cache hit validation (E7/E10).
#[derive(Debug, Default)]
pub(crate) struct RecordedObservations {
    canon: BTreeMap<PathBuf, PathBuf>,
    file_states: BTreeMap<PathBuf, InputFileState>,
    dir_states: BTreeMap<PathBuf, bool>,
    files: BTreeMap<PathBuf, (usize, Result<InputSource, InputError>)>,
    /// Verified OS disk stamps for observed `SourceOrigin::Disk` files. May be
    /// promoted from racy to non-racy once a subsequent full content read confirms
    /// identical fingerprint after the Racy-Git `ctime` guard has elapsed.
    file_stamps: Mutex<BTreeMap<PathBuf, DiskFileStamp>>,
}

impl Clone for RecordedObservations {
    fn clone(&self) -> Self {
        let stamps = self
            .file_stamps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        Self {
            canon: self.canon.clone(),
            file_states: self.file_states.clone(),
            dir_states: self.dir_states.clone(),
            files: self.files.clone(),
            file_stamps: Mutex::new(stamps),
        }
    }
}

impl RecordedObservations {
    pub(crate) fn verify_against(
        &self,
        input: &dyn InputView,
    ) -> Result<(), InputConsistencyError> {
        let _ = self.verify_against_with_cancel(input, None)?;
        Ok(())
    }

    /// Re-validates every previously observed path against `input` while checking
    /// `cancel` before and after each read. Confirmed drift on any observed input
    /// always takes precedence over transient `Io`/`ResourceLimit` failures on
    /// other files. Returns `Ok(false)` when cancelled, `Ok(true)` when consistent.
    pub(crate) fn verify_against_with_cancel(
        &self,
        input: &dyn InputView,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> Result<bool, InputConsistencyError> {
        let is_cancelled = || cancel.is_some_and(zil_base::CancellationToken::is_cancelled);
        if is_cancelled() {
            return Ok(false);
        }

        for (path, expected) in &self.canon {
            if is_cancelled() {
                return Ok(false);
            }
            if input.canonicalize(path) != *expected {
                if is_cancelled() {
                    return Ok(false);
                }
                return Err(InputConsistencyError::Drift(path.clone()));
            }
            if is_cancelled() {
                return Ok(false);
            }
        }

        for (path, expected_state) in &self.file_states {
            if is_cancelled() {
                return Ok(false);
            }
            let current = input.file_state(path);
            if is_cancelled() {
                return Ok(false);
            }
            if current != *expected_state {
                return Err(InputConsistencyError::Drift(path.clone()));
            }
        }

        for (path, expected_is_dir) in &self.dir_states {
            if is_cancelled() {
                return Ok(false);
            }
            let current = input.is_dir(path);
            if is_cancelled() {
                return Ok(false);
            }
            if current != *expected_is_dir {
                return Err(InputConsistencyError::Drift(path.clone()));
            }
        }

        let mut first_unavailable: Option<InputConsistencyError> = None;
        for (path, (max_bytes, expected_res)) in &self.files {
            if is_cancelled() {
                return Ok(false);
            }
            match expected_res {
                Ok(src) => {
                    if src.origin == SourceOrigin::EmbeddedStd {
                        continue;
                    }
                    let read_res = input.read_file(path, *max_bytes);
                    if is_cancelled() {
                        return Ok(false);
                    }
                    match read_res {
                        Ok(fresh)
                            if fresh.origin == src.origin
                                && fresh.fingerprint == src.fingerprint
                                && fresh.version == src.version => {}
                        Err(InputError::Io(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::Io(path.clone(), msg));
                            }
                        }
                        Err(InputError::ResourceLimit(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::ResourceLimit(path.clone(), msg));
                            }
                        }
                        _ => return Err(InputConsistencyError::Drift(path.clone())),
                    }
                }
                Err(InputError::NotFound) => {
                    let state = input.file_state(path);
                    if is_cancelled() {
                        return Ok(false);
                    }
                    if state != InputFileState::Missing {
                        return Err(InputConsistencyError::Drift(path.clone()));
                    }
                }
                Err(InputError::Io(_)) => {
                    // Already surfaced as a non-committable I/O failure.
                }
                Err(expected_err) => {
                    let read_res = input.read_file(path, *max_bytes);
                    if is_cancelled() {
                        return Ok(false);
                    }
                    match read_res {
                        Err(InputError::Io(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::Io(path.clone(), msg));
                            }
                        }
                        Err(InputError::ResourceLimit(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::ResourceLimit(path.clone(), msg));
                            }
                        }
                        Err(fresh_err) if fresh_err == *expected_err => {}
                        _ => return Err(InputConsistencyError::Drift(path.clone())),
                    }
                }
            }
        }

        if is_cancelled() {
            return Ok(false);
        }
        if let Some(err) = first_unavailable {
            return Err(err);
        }
        Ok(true)
    }

    /// Cache-reuse variant of [`Self::verify_against_with_cancel`] (E7.6/E10):
    /// verifies that every observed canonical path, file state, directory state,
    /// source origin, and content fingerprint still matches `input`.
    ///
    /// - Confirmed `Drift` on ANY observed input always takes precedence over
    ///   transient `Io`/`ResourceLimit` errors on other inputs (never short-circuits
    ///   on the first unreadable/oversized file).
    /// - On Unix, non-overlaid disk files whose recorded 8-tuple [`DiskFileStamp`]
    ///   passes the Racy-Git `ctime` guard (`>= 50ms`) and matches the live `stat`
    ///   skip re-reading file bytes; any racy window, metadata change, permission
    ///   change, or non-Unix/custom view performs full content verification.
    pub(crate) fn verify_for_cache_reuse_with_cancel(
        &self,
        input: &dyn InputView,
        cancel: Option<&zil_base::CancellationToken>,
    ) -> Result<CacheReuseCheck, InputConsistencyError> {
        let is_cancelled = || cancel.is_some_and(zil_base::CancellationToken::is_cancelled);
        if is_cancelled() {
            return Ok(CacheReuseCheck::Cancelled);
        }

        for (path, expected) in &self.canon {
            if is_cancelled() {
                return Ok(CacheReuseCheck::Cancelled);
            }
            if input.canonicalize(path) != *expected {
                if is_cancelled() {
                    return Ok(CacheReuseCheck::Cancelled);
                }
                return Err(InputConsistencyError::Drift(path.clone()));
            }
            if is_cancelled() {
                return Ok(CacheReuseCheck::Cancelled);
            }
        }

        for (path, expected_state) in &self.file_states {
            if is_cancelled() {
                return Ok(CacheReuseCheck::Cancelled);
            }
            let current = input.file_state(path);
            if is_cancelled() {
                return Ok(CacheReuseCheck::Cancelled);
            }
            if current != *expected_state {
                return Err(InputConsistencyError::Drift(path.clone()));
            }
        }

        for (path, expected_is_dir) in &self.dir_states {
            if is_cancelled() {
                return Ok(CacheReuseCheck::Cancelled);
            }
            let current = input.is_dir(path);
            if is_cancelled() {
                return Ok(CacheReuseCheck::Cancelled);
            }
            if current != *expected_is_dir {
                return Err(InputConsistencyError::Drift(path.clone()));
            }
        }

        let mut updated_versions: BTreeMap<PathBuf, Option<i32>> = BTreeMap::new();
        let mut promoted_stamps: Vec<(PathBuf, DiskFileStamp)> = Vec::new();
        let mut first_unavailable: Option<InputConsistencyError> = None;

        for (path, (max_bytes, expected_res)) in &self.files {
            if is_cancelled() {
                return Ok(CacheReuseCheck::Cancelled);
            }
            match expected_res {
                Ok(src) => {
                    if src.origin == SourceOrigin::EmbeddedStd {
                        continue;
                    }
                    let current_stamp = if src.origin == SourceOrigin::Disk {
                        let stamp = input.disk_file_stamp(path);
                        if is_cancelled() {
                            return Ok(CacheReuseCheck::Cancelled);
                        }
                        if let Some(cur) = stamp {
                            let recorded_stamp = self
                                .file_stamps
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .get(path)
                                .copied();
                            if recorded_stamp.is_some_and(|rec| rec.matches_non_racy(&cur)) {
                                continue;
                            }
                        }
                        stamp
                    } else {
                        None
                    };

                    let read_res = input.read_file(path, *max_bytes);
                    if is_cancelled() {
                        return Ok(CacheReuseCheck::Cancelled);
                    }
                    match read_res {
                        Ok(fresh)
                            if fresh.origin == src.origin
                                && fresh.fingerprint == src.fingerprint =>
                        {
                            if fresh.version != src.version {
                                updated_versions.insert(path.clone(), fresh.version);
                            }
                            if src.origin == SourceOrigin::Disk
                                && let Some(before) = current_stamp
                                && let Some(after) = input.disk_file_stamp(path)
                                && before.same_inode_state(&after)
                                && after.is_non_racy()
                            {
                                promoted_stamps.push((path.clone(), after));
                            }
                        }
                        Err(InputError::Io(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::Io(path.clone(), msg));
                            }
                        }
                        Err(InputError::ResourceLimit(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::ResourceLimit(path.clone(), msg));
                            }
                        }
                        _ => return Err(InputConsistencyError::Drift(path.clone())),
                    }
                }
                Err(InputError::NotFound) => {
                    let state = input.file_state(path);
                    if is_cancelled() {
                        return Ok(CacheReuseCheck::Cancelled);
                    }
                    if state != InputFileState::Missing {
                        return Err(InputConsistencyError::Drift(path.clone()));
                    }
                }
                Err(InputError::Io(_)) => {}
                Err(expected_err) => {
                    let read_res = input.read_file(path, *max_bytes);
                    if is_cancelled() {
                        return Ok(CacheReuseCheck::Cancelled);
                    }
                    match read_res {
                        Err(InputError::Io(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::Io(path.clone(), msg));
                            }
                        }
                        Err(InputError::ResourceLimit(msg)) => {
                            if first_unavailable.is_none() {
                                first_unavailable =
                                    Some(InputConsistencyError::ResourceLimit(path.clone(), msg));
                            }
                        }
                        Err(fresh_err) if fresh_err == *expected_err => {}
                        _ => return Err(InputConsistencyError::Drift(path.clone())),
                    }
                }
            }
        }

        if is_cancelled() {
            return Ok(CacheReuseCheck::Cancelled);
        }
        if !promoted_stamps.is_empty() {
            let mut stamps = self
                .file_stamps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (path, stamp) in promoted_stamps {
                stamps.insert(path, stamp);
            }
        }
        if let Some(err) = first_unavailable {
            return Err(err);
        }
        if updated_versions.is_empty() {
            Ok(CacheReuseCheck::Exact)
        } else {
            Ok(CacheReuseCheck::ContentMatchVersions(updated_versions))
        }
    }

    pub(crate) fn with_updated_versions(&self, updated: &BTreeMap<PathBuf, Option<i32>>) -> Self {
        let mut next = self.clone();
        for (path, ver) in updated {
            if let Some((_, Ok(src))) = next.files.get_mut(path) {
                src.version = *ver;
            }
        }
        next
    }

    /// Returns every observed path whose canonical alias, existence, directory status,
    /// or non-overlay file content drifted against `input`, paired with whether the path
    /// currently exists (`true`) or is missing (`false`).
    pub(crate) fn drifted_disk_paths(&self, input: &dyn InputView) -> Vec<(PathBuf, bool)> {
        let mut drifted: BTreeMap<PathBuf, bool> = BTreeMap::new();
        for (path, expected) in &self.canon {
            let current = input.canonicalize(path);
            if current != *expected {
                drifted.insert(path.clone(), input.file_state(&current).exists());
            }
        }
        for (path, expected_state) in &self.file_states {
            let current = input.file_state(path);
            if current != *expected_state {
                drifted.insert(path.clone(), current.exists());
            }
        }
        for (path, expected_is_dir) in &self.dir_states {
            if input.is_dir(path) != *expected_is_dir {
                drifted.insert(path.clone(), input.file_state(path).exists());
            }
        }
        for (path, (max_bytes, expected_res)) in &self.files {
            match expected_res {
                Ok(src) => {
                    if src.origin == SourceOrigin::EmbeddedStd {
                        continue;
                    }
                    if src.origin == SourceOrigin::Disk
                        && let Some(cur) = input.disk_file_stamp(path)
                    {
                        let recorded_stamp = self
                            .file_stamps
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .get(path)
                            .copied();
                        if recorded_stamp.is_some_and(|rec| rec.matches_non_racy(&cur)) {
                            continue;
                        }
                    }
                    match input.read_file(path, *max_bytes) {
                        Ok(fresh)
                            if fresh.origin == src.origin
                                && fresh.fingerprint == src.fingerprint => {}
                        _ => {
                            drifted.insert(path.clone(), input.file_state(path).exists());
                        }
                    }
                }
                Err(InputError::NotFound) => {
                    let current = input.file_state(path);
                    if current != InputFileState::Missing {
                        drifted.insert(path.clone(), current.exists());
                    }
                }
                Err(InputError::Io(_)) => {}
                Err(expected_err) => match input.read_file(path, *max_bytes) {
                    Err(fresh_err) if fresh_err == *expected_err => {}
                    _ => {
                        drifted.insert(path.clone(), input.file_state(path).exists());
                    }
                },
            }
        }
        drifted.into_iter().collect()
    }
}

pub(crate) enum CacheReuseCheck {
    Exact,
    ContentMatchVersions(BTreeMap<PathBuf, Option<i32>>),
    Cancelled,
}

impl InputView for RecordedInputView<'_> {
    fn revision(&self) -> u64 {
        self.inner.revision()
    }

    fn canonicalize(&self, path: &Path) -> PathBuf {
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = guard.canon.get(path) {
                return cached.clone();
            }
        }
        let resolved = self.inner.canonicalize(path);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .canon
            .entry(path.to_path_buf())
            .or_insert(resolved)
            .clone()
    }

    fn file_state(&self, path: &Path) -> InputFileState {
        let key = self.canonicalize(path);
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = guard.file_states.get(&key) {
                return *cached;
            }
        }
        let observed = self.inner.file_state(&key);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard.file_states.entry(key).or_insert(observed)
    }

    fn is_dir(&self, path: &Path) -> bool {
        let key = self.canonicalize(path);
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = guard.dir_states.get(&key) {
                return *cached;
            }
        }
        let observed = self.inner.is_dir(&key);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard.dir_states.entry(key).or_insert(observed)
    }

    fn disk_file_stamp(&self, path: &Path) -> Option<DiskFileStamp> {
        let key = self.canonicalize(path);
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = guard.disk_stamps.get(&key) {
                return *cached;
            }
        }
        let observed = self.inner.disk_file_stamp(&key);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard.disk_stamps.entry(key).or_insert(observed)
    }

    fn read_file(&self, path: &Path, max_bytes: usize) -> Result<InputSource, InputError> {
        let key = self.canonicalize(path);
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((cached_max, cached_res)) = guard.files.get(&key)
                && *cached_max == max_bytes
            {
                return cached_res.clone();
            }
        }
        let stamp_before = self.inner.disk_file_stamp(&key);
        let observed = self.inner.read_file(&key, max_bytes);
        let verified_stamp = match (&observed, stamp_before) {
            (Ok(src), Some(before)) if src.origin == SourceOrigin::Disk => self
                .inner
                .disk_file_stamp(&key)
                .filter(|after| before.same_inode_state(after)),
            _ => None,
        };
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let recorded = match guard.files.get(&key) {
            Some((cached_max, cached_res)) if *cached_max == max_bytes => cached_res.clone(),
            _ => {
                guard
                    .files
                    .insert(key.clone(), (max_bytes, observed.clone()));
                if let Some(stamp) = verified_stamp {
                    guard.disk_stamps.insert(key.clone(), Some(stamp));
                }
                observed
            }
        };
        // Keep `file_states` consistent with `read_file` for any later probe of
        // the same path inside this request.
        match &recorded {
            Ok(src) => {
                let implied = match src.origin {
                    SourceOrigin::Overlay => InputFileState::Overlay,
                    SourceOrigin::Disk | SourceOrigin::EmbeddedStd => InputFileState::Disk,
                };
                guard.file_states.entry(key).or_insert(implied);
            }
            Err(InputError::NotFound) => {
                guard
                    .file_states
                    .entry(key)
                    .or_insert(InputFileState::Missing);
            }
            Err(_) => {}
        }
        recorded
    }
}

/// Exact immutable source identity loaded during a single [`crate::CompilationSession::diagnose`]
/// request. Present on BOTH success and failure reports so primary and cross-file
/// related spans always resolve to exact bytes and UTF-16 positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceIdentity {
    pub file_id: FileId,
    pub module_id: ModuleId,
    pub logical_path: String,
    pub path: PathBuf,
    pub display_path: String,
    pub origin: SourceOrigin,
    pub version: Option<i32>,
    pub fingerprint: Fingerprint,
    pub text: Arc<str>,
}

/// Distinct execution outcome classification for [`DiagnosticReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticOutcome {
    /// Request completed cleanly with no errors.
    Success,
    /// Compiler validly rejected the user's program (parse, CT, type, or safety error).
    SemanticReject,
    /// Program used an unsupported feature/profile.
    Unsupported,
    /// Request was cancelled via [`crate::CancellationToken`].
    Cancelled,
    /// Request exhausted a configured resource or solver budget.
    ResourceLimit,
    /// Internal compiler failure (distinct from user semantic errors).
    InternalError,
}

impl DiagnosticOutcome {
    pub const fn from_result_category(cat: ResultCategory) -> Self {
        match cat {
            ResultCategory::Success => Self::Success,
            ResultCategory::SafeReject => Self::SemanticReject,
            ResultCategory::Unsupported => Self::Unsupported,
            ResultCategory::Cancelled => Self::Cancelled,
            ResultCategory::ResourceLimit => Self::ResourceLimit,
            ResultCategory::InfraError => Self::InternalError,
        }
    }
}

/// Diagnostic replacement scope telling editors how to publish [`DiagnosticReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticCoverage {
    /// Complete diagnosis over the entry and all discovered dependencies; safe to
    /// replace all prior diagnostics owned by this entry (withdrawing cleared ones).
    FullReplacement,
    /// Partial diagnosis (e.g. `stop_after < Stage::Verify`, syntax rejection before
    /// full import discovery, or diagnostics lacking source spans); update only
    /// reported files rather than withdrawing unrelated files.
    PartialReplacement,
    /// Non-committable outcome (`Cancelled`, `ResourceLimit`, `InternalError`);
    /// editor MUST NOT overwrite or clear existing valid diagnostics.
    NonCommittable,
}

/// Result of [`crate::CompilationSession::diagnose`] over an immutable [`InputView`].
#[derive(Clone, Debug)]
pub struct DiagnosticReport {
    pub entry: PathBuf,
    pub revision: u64,
    pub outcome: DiagnosticOutcome,
    pub coverage: DiagnosticCoverage,
    /// Exact immutable source index of every file read during this request
    /// (entry + discovered user/std modules), retained on BOTH success and failure.
    pub sources: BTreeMap<FileId, SourceIdentity>,
    /// Candidate module file paths probed and found missing during import discovery.
    pub probed_missing_paths: BTreeSet<PathBuf>,
    /// Combined snapshot fingerprint of all loaded sources and probed missing paths.
    pub snapshot_fingerprint: Fingerprint,
    /// Underlying compiler report (`diagnostics`, `warnings`, `phase`, `verification_runs`,
    /// `query_events`, incremental reuse stats, telemetry).
    pub report: CompileReport,
}

impl DiagnosticReport {
    #[inline]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.report.diagnostics
    }

    #[inline]
    pub fn warnings(&self) -> &[Diagnostic] {
        &self.report.warnings
    }

    #[inline]
    pub fn source(&self, file_id: FileId) -> Option<&SourceIdentity> {
        self.sources.get(&file_id)
    }

    #[inline]
    pub const fn is_committable(&self) -> bool {
        !matches!(self.coverage, DiagnosticCoverage::NonCommittable)
    }
}
