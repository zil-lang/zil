use crate::{
    CheckKind, Document, DocumentReport, EditError, EditorDiagnostic, EditorRange, EditorSession,
    ProjectSnapshot, Unlocated, Workspace,
};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zil_base::{Fingerprint, Phase, ResultCategory, Span};
use zil_driver::{
    CancellationToken, CompileOptions, DiagnosticCoverage, DiagnosticOutcome, SourceOrigin, Stage,
};

type Owner = (String, CheckKind);
type Items = Vec<Arc<EditorDiagnostic>>;
type Files = BTreeMap<String, Items>;
type DocumentStamp = Option<(u64, i32)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Complete,
    /// Local parse or incomplete location coverage. Unassigned items remain in the report.
    Partial,
    Cancelled,
    Failed(ResultCategory),
    Stale,
}

// Only accepted reports can replace contributions. Location quality is independent.
#[derive(Clone, Copy)]
enum Coverage {
    Owner,
    ReportedFiles,
}

enum CheckInput {
    Document(Arc<Document>),
    Project(ProjectSnapshot),
}

pub struct CheckRequest {
    owner: Owner,
    input: CheckInput,
    revision: u64,
    config: Arc<CompileOptions>,
    sequence: u64,
    token: CancellationToken,
}

pub struct CheckResponse {
    request: CheckRequest,
    report: DocumentReport,
}

impl CheckResponse {
    pub fn report(&self) -> &DocumentReport {
        &self.report
    }
}

impl CheckRequest {
    /// Parse depends only on its own document and never pins the workspace.
    pub fn project(&self) -> Option<&ProjectSnapshot> {
        match &self.input {
            CheckInput::Project(snapshot) => Some(snapshot),
            CheckInput::Document(_) => None,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn cancellation(&self) -> CancellationToken {
        self.token.clone()
    }

    pub fn config(&self) -> Arc<CompileOptions> {
        self.config.clone()
    }

    /// Can be moved to the worker owning the compiler. Only the editor commits results.
    pub fn run(self, session: &mut EditorSession) -> CheckResponse {
        if self.config.cancellation.is_cancelled() {
            self.token.cancel();
        }
        let options = CompileOptions {
            cancellation: self.token.clone(),
            ..(*self.config).clone()
        };
        let report = match &self.input {
            CheckInput::Project(project) => session.check_project(
                &self.owner.0,
                project,
                &CompileOptions {
                    stop_after: Stage::Verify,
                    output: None,
                    ..options
                },
            ),
            CheckInput::Document(document) => {
                session.check_document(&self.owner.0, document.clone(), self.owner.1, &options)
            }
        };
        CheckResponse {
            request: self,
            report,
        }
    }

    /// Variant of [`Self::run`] that publishes same-revision immutable semantic snapshots
    /// as soon as type-checking completes (prior to Layer-1 verification) so interactive
    /// LSP queries can answer without blocking on `Verify`.
    pub fn run_with_snapshot_hook(
        self,
        session: &mut EditorSession,
        on_snapshot: &mut dyn FnMut(Arc<zil_driver::SemanticQuerySnapshot>),
    ) -> CheckResponse {
        self.run_with_snapshot_and_phase_hook(session, on_snapshot, None)
    }

    /// Variant of [`Self::run_with_snapshot_hook`] that also tracks real-time
    /// execution phases in `phase`.
    pub fn run_with_snapshot_and_phase_hook(
        self,
        session: &mut EditorSession,
        on_snapshot: &mut dyn FnMut(Arc<zil_driver::SemanticQuerySnapshot>),
        phase: Option<zil_driver::VerifyPhaseTracker>,
    ) -> CheckResponse {
        if self.config.cancellation.is_cancelled() {
            self.token.cancel();
        }
        let options = CompileOptions {
            cancellation: self.token.clone(),
            ..(*self.config).clone()
        };
        let report = match &self.input {
            CheckInput::Project(project) => {
                let verify_opts = CompileOptions {
                    stop_after: Stage::Verify,
                    output: None,
                    ..options
                };
                if let Some(tracker) = phase {
                    session.check_project_with_snapshot_and_phase_hook(
                        &self.owner.0,
                        project,
                        &verify_opts,
                        on_snapshot,
                        tracker,
                    )
                } else {
                    session.check_project_with_snapshot_hook(
                        &self.owner.0,
                        project,
                        &verify_opts,
                        on_snapshot,
                    )
                }
            }
            CheckInput::Document(document) => {
                session.check_document(&self.owner.0, document.clone(), self.owner.1, &options)
            }
        };
        CheckResponse {
            request: self,
            report,
        }
    }
}

#[derive(Debug)]
pub struct Publication {
    pub path: String,
    pub revision: u64,
    pub version: Option<i32>,
    pub generation: Option<u64>,
    /// An empty replacement withdraws old diagnostics. It does not certify the program.
    pub diagnostics: Vec<Arc<EditorDiagnostic>>,
}

#[derive(Eq, PartialEq)]
struct ProjectStamp {
    snapshot: Fingerprint,
    // Only disk bytes can certify an identical open. A missed lookup is also an input.
    inputs: BTreeMap<PathBuf, Option<Fingerprint>>,
}

#[derive(Default)]
struct Contribution {
    snapshot: Option<ProjectStamp>,
    files: Files,
}

#[derive(Default)]
pub(crate) struct Publisher {
    config: Arc<CompileOptions>,
    sequence: u64,
    pending: BTreeMap<Owner, (u64, CancellationToken)>,
    ready: BTreeMap<Owner, (Coverage, Files, Option<ProjectStamp>)>,
    contributions: BTreeMap<Owner, Contribution>,
    dirty: BTreeSet<String>,
    sent: BTreeMap<String, (DocumentStamp, Items)>,
}

fn bounds(range: &EditorRange) -> impl Ord + '_ {
    range.as_ref().map(|r| (r.start, r.end))
}

// The primary path is the publication key. File IDs are local to each report.
fn display_order(a: &Arc<EditorDiagnostic>, b: &Arc<EditorDiagnostic>) -> Option<Ordering> {
    if Arc::ptr_eq(a, b) {
        return Some(Ordering::Equal);
    }
    fn bytes(span: Option<Span>) -> Option<(usize, usize)> {
        span.map(|s| (s.start, s.end))
    }
    fn key(d: &EditorDiagnostic) -> impl Ord + '_ {
        let r = &d.raw;
        (
            bounds(&d.range),
            r.category,
            &r.code,
            &r.message,
            r.phase,
            bytes(r.span),
            &r.notes,
            &d.related_paths,
        )
    }
    fn related(d: &EditorDiagnostic) -> impl Iterator<Item = impl Ord> {
        d.raw.related.iter().zip(&d.related).map(|(r, range)| {
            (
                bounds(range),
                bytes(r.span),
                r.role.as_str(),
                &r.message,
                r.ir.map(|at| (at.function, at.block, at.instruction)),
            )
        })
    }
    let order = key(a).cmp(&key(b)).then_with(|| related(a).cmp(related(b)));
    // Unresolved related sources cannot establish equality across reports.
    if order.is_eq() && a.related_paths.contains(&None) {
        return None;
    }
    Some(order)
}

fn same_display(a: &Arc<EditorDiagnostic>, b: &Arc<EditorDiagnostic>) -> bool {
    display_order(a, b) == Some(Ordering::Equal)
}

impl Publisher {
    pub(crate) fn cancel_checks(&mut self, invalidate_parse: impl Fn(&str) -> bool) {
        // Parse stops before import discovery. Verify can depend on any workspace input.
        let affected = |(path, kind): &Owner| *kind == CheckKind::Verify || invalidate_parse(path);
        self.pending.retain(|owner, (_, token)| {
            if affected(owner) {
                token.cancel();
                return false;
            }
            true
        });
        self.ready.retain(|owner, _| !affected(owner));
    }

    pub(crate) fn withdraw_target(&mut self, path: &str) {
        for contribution in self.contributions.values_mut() {
            if contribution.files.remove(path).is_some() {
                self.dirty.insert(path.to_owned());
            }
        }
    }

    pub(crate) fn invalidate(
        &mut self,
        invalidate_parse: impl Fn(&str) -> bool,
        transition: Option<(&str, Option<&str>)>,
    ) {
        self.cancel_checks(&invalidate_parse);
        let mut opened = None;
        self.contributions.retain(|(path, kind), contribution| {
            if *kind == CheckKind::Parse && !invalidate_parse(path) {
                return true;
            }
            if let (Some((file, text)), Some(stamp)) = (transition, &contribution.snapshot) {
                let keep = match stamp.inputs.get(Path::new(file)) {
                    Some(Some(old)) => text.is_some_and(|s| {
                        old == opened.get_or_insert_with(|| Fingerprint::of(s.as_bytes()))
                    }),
                    Some(None) => false,
                    None => path != file && !contribution.files.contains_key(file),
                };
                if keep {
                    // Only the newly opened target needs a document version.
                    if contribution.files.contains_key(file) {
                        self.dirty.insert(file.to_owned());
                    }
                    return true;
                }
            }
            self.dirty.extend(contribution.files.keys().cloned());
            false
        });
    }

    fn replace(
        &mut self,
        owner: Owner,
        coverage: Coverage,
        files: Files,
        snapshot: Option<ProjectStamp>,
    ) {
        self.dirty.extend(files.keys().cloned());
        let current = self.contributions.entry(owner).or_default();
        // A disk edit may reach the compiler before its watcher notification.
        if matches!(coverage, Coverage::Owner) || current.snapshot != snapshot {
            self.dirty.extend(current.files.keys().cloned());
            current.files = files;
            current.snapshot = snapshot;
        } else {
            current.files.extend(files);
        }
    }

    fn merged(&self, path: &str) -> Option<Items> {
        let mut groups = self
            .contributions
            .values()
            .filter_map(|contribution| contribution.files.get(path))
            .peekable();
        groups.peek()?;
        let mut items: Items = groups.flatten().cloned().collect();
        // Stable ties retain owner order when sources are incomparable.
        items.sort_by(|a, b| display_order(a, b).unwrap_or(Ordering::Equal));
        items.dedup_by(|a, b| same_display(a, b));
        Some(items)
    }
}

impl Workspace {
    /// Shared by diagnostics and read-only editor queries for this revision.
    pub fn configuration(&self) -> Arc<CompileOptions> {
        self.publisher.config.clone()
    }

    /// Current merged diagnostics published for `path` (including Layer-1 verify errors).
    pub fn active_diagnostics(&self, path: &str) -> Vec<zil_base::Diagnostic> {
        self.publisher
            .merged(path)
            .map(|items| items.into_iter().map(|d| d.raw.clone()).collect())
            .unwrap_or_default()
    }

    /// Current projected Layer-1 diagnostics and open buffer version for `path`,
    /// used to merge or clear explicit Layer-2 formal proof diagnostics without losing Layer-1 state.
    pub fn active_publication(&self, path: &str) -> (Option<i32>, Vec<Arc<EditorDiagnostic>>) {
        let items = self.publisher.merged(path).unwrap_or_default();
        let has_unbound_source = items
            .iter()
            .any(|d| matches!(d.range, Err(Unlocated::SourceUnavailable(_))));
        let version = self
            .snapshot(path)
            .ok()
            .filter(|_| !has_unbound_source)
            .map(|doc| doc.version());
        (version, items)
    }

    /// Replacing the immutable configuration also invalidates all in-flight results.
    pub fn configure(&mut self, options: CompileOptions) {
        self.publisher.config = Arc::new(options);
        self.advance(|_| true);
    }

    pub fn request(&mut self, path: &str, kind: CheckKind) -> Result<CheckRequest, EditError> {
        let document = self.snapshot(path)?;
        Ok(self.begin(path, kind, CheckInput::Document(document)))
    }

    /// An unopened entry is resolved by the compiler through the same project view as imports.
    pub fn request_project(&mut self, entry: &str) -> Result<CheckRequest, EditError> {
        let input = CheckInput::Project(self.project_snapshot());
        Ok(self.begin(entry, CheckKind::Verify, input))
    }

    fn begin(&mut self, path: &str, kind: CheckKind, input: CheckInput) -> CheckRequest {
        let owner = (path.to_owned(), kind);
        let token = CancellationToken::new();
        let state = &mut self.publisher;
        state.sequence += 1;
        if let Some((_, previous)) = state
            .pending
            .insert(owner.clone(), (state.sequence, token.clone()))
        {
            previous.cancel();
        }
        CheckRequest {
            owner,
            input,
            revision: self.revision(),
            config: self.publisher.config.clone(),
            sequence: self.publisher.sequence,
            token,
        }
    }

    /// Consume a sequence once. Cancellation alone cannot prevent a late successful return.
    pub fn finish(&mut self, response: &CheckResponse) -> Outcome {
        let req = &response.request;
        if (req.owner.1 == CheckKind::Verify && req.revision != self.revision())
            || !Arc::ptr_eq(&req.config, &self.publisher.config)
            || matches!(&req.input, CheckInput::Document(doc)
                if !self.snapshot(&req.owner.0).is_ok_and(|current| Arc::ptr_eq(&current, doc)))
            || self.publisher.pending.get(&req.owner).map(|p| p.0) != Some(req.sequence)
        {
            return Outcome::Stale;
        }
        self.publisher.pending.remove(&req.owner);
        let report = response.report.compiler();
        if req.token.is_cancelled()
            || req.config.cancellation.is_cancelled()
            || report.status == ResultCategory::Cancelled
        {
            return Outcome::Cancelled;
        }
        let coverage = if let Some(result) = response.report.project() {
            if result.revision != req.revision {
                return Outcome::Stale;
            }
            match result.outcome {
                DiagnosticOutcome::Success if report.phase == Phase::Verify => {}
                DiagnosticOutcome::SemanticReject | DiagnosticOutcome::Unsupported
                    if !report.diagnostics.is_empty() => {}
                _ => return Outcome::Failed(report.status),
            }
            match result.coverage {
                DiagnosticCoverage::FullReplacement => Coverage::Owner,
                DiagnosticCoverage::PartialReplacement => Coverage::ReportedFiles,
                DiagnosticCoverage::NonCommittable => return Outcome::Failed(report.status),
            }
        } else {
            match report.status {
                ResultCategory::Success
                    if matches!(
                        (req.owner.1, report.phase),
                        (CheckKind::Parse, Phase::Parse) | (CheckKind::Verify, Phase::Verify)
                    ) => {}
                ResultCategory::SafeReject if !report.diagnostics.is_empty() => {}
                status => return Outcome::Failed(status),
            }
            match req.owner.1 {
                CheckKind::Parse => Coverage::ReportedFiles,
                CheckKind::Verify => Coverage::Owner,
            }
        };
        // The request owns the set. Each primary span selects its own destination.
        let mut files = Files::new();
        let mut located = true;
        for item in response.report.diagnostics() {
            let Some(path) = item
                .raw
                .span
                .and_then(|span| report.source_files.get(&span.file))
            else {
                located = false;
                continue;
            };
            located &= item.range.is_ok() && item.related.iter().all(Result::is_ok);
            files.entry(path.clone()).or_default().push(Arc::new(item));
        }
        if report.diagnostics.is_empty() && report.warnings.is_empty() {
            files.insert(req.owner.0.clone(), Vec::new());
        }
        let snapshot = response.report.project().map(|result| ProjectStamp {
            snapshot: result.snapshot_fingerprint,
            inputs: result
                .sources
                .values()
                .filter(|s| s.origin != SourceOrigin::EmbeddedStd)
                .map(|s| {
                    (
                        s.path.clone(),
                        (s.origin == SourceOrigin::Disk).then_some(s.fingerprint),
                    )
                })
                .chain(
                    result
                        .probed_missing_paths
                        .iter()
                        .cloned()
                        .map(|p| (p, None)),
                )
                .collect(),
        });
        // A watcher may supersede a completed check before the next publish.
        if matches!(coverage, Coverage::ReportedFiles)
            && let Some((_, prior, stamp)) = self.publisher.ready.get_mut(&req.owner)
            && *stamp == snapshot
        {
            prior.extend(files);
        } else {
            self.publisher
                .ready
                .insert(req.owner.clone(), (coverage, files, snapshot));
        }
        match (coverage, located) {
            (Coverage::Owner, true) => Outcome::Complete,
            _ => Outcome::Partial,
        }
    }

    /// Call on the serial event loop at send time. No queued snapshot can outlive an edit.
    pub fn publish(&mut self, mut send: impl FnMut(Publication)) {
        let revision = self.revision();
        for (owner, (coverage, files, snapshot)) in std::mem::take(&mut self.publisher.ready) {
            self.publisher.replace(owner, coverage, files, snapshot);
        }
        for path in std::mem::take(&mut self.publisher.dirty) {
            let current = self.publisher.merged(&path);
            // Imported disk bytes may differ from the open buffer at this path.
            let has_unbound_source = current
                .iter()
                .flatten()
                .any(|d| matches!(d.range, Err(Unlocated::SourceUnavailable(_))));
            let stamp = self
                .snapshot(&path)
                .ok()
                .filter(|_| !has_unbound_source)
                .map(|doc| (doc.generation(), doc.version()));
            let sent = &mut self.publisher.sent;
            let diagnostics = if let Some(items) = current {
                if sent.get(&path).is_some_and(|(id, old)| {
                    *id == stamp
                        && old.len() == items.len()
                        && old.iter().zip(&items).all(|(a, b)| same_display(a, b))
                }) {
                    continue;
                }
                sent.insert(path.clone(), (stamp, items.clone()));
                items
            } else {
                // Do not withdraw results that never reached the client.
                if sent.remove(&path).is_none_or(|(_, old)| old.is_empty()) {
                    continue;
                }
                Vec::new()
            };
            send(Publication {
                path,
                revision,
                version: stamp.map(|(_, version)| version),
                generation: stamp.map(|(generation, _)| generation),
                diagnostics,
            });
        }
    }

    /// Checks observed non-overlay filesystem inputs from committed project checks
    /// against the live filesystem, returning any drifted paths as `(path, DiskChange)`.
    pub fn detect_disk_drift(&self) -> Vec<(String, crate::DiskChange)> {
        use zil_driver::{InputFileState, InputView};
        let snapshot = self.project_snapshot();
        let view = snapshot.view();
        let max_bytes = self.publisher.config.limits.max_source_bytes;
        let mut drifted: BTreeMap<String, crate::DiskChange> = BTreeMap::new();
        let stamps = self
            .publisher
            .contributions
            .values()
            .filter_map(|c| c.snapshot.as_ref())
            .chain(
                self.publisher
                    .ready
                    .values()
                    .filter_map(|(_, _, s)| s.as_ref()),
            );
        for stamp in stamps {
            for (path, expected_fp) in &stamp.inputs {
                let Some(key) = path.to_str() else {
                    continue;
                };
                if self.snapshot(key).is_ok() {
                    continue;
                }
                match expected_fp {
                    Some(fp) => match view.read_file(path, max_bytes) {
                        Ok(src) if src.fingerprint == *fp => {}
                        _ => {
                            let change = if view.file_state(path).exists() {
                                crate::DiskChange::Present
                            } else {
                                crate::DiskChange::Deleted
                            };
                            drifted.insert(key.to_owned(), change);
                        }
                    },
                    None => {
                        if view.file_state(path) != InputFileState::Missing {
                            drifted.insert(key.to_owned(), crate::DiskChange::Present);
                        }
                    }
                }
            }
        }
        drifted.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Edit, Position};
    use zil_base::Diagnostic;

    // Synthetic producer input only. The in-memory driver has no multi-file overlay.
    fn item(column: u32, code: &str) -> Arc<EditorDiagnostic> {
        let at = |character| Position { line: 0, character };
        Arc::new(EditorDiagnostic {
            raw: Diagnostic::error(Phase::Types, code, None, "test"),
            range: Ok(at(column)..at(column + 1)),
            related: vec![],
            related_paths: vec![],
        })
    }

    fn take(ws: &mut Workspace) -> Vec<(String, Vec<String>)> {
        let mut batch = vec![];
        ws.publish(|p| {
            batch.push((
                p.path,
                p.diagnostics.iter().map(|d| d.raw.code.clone()).collect(),
            ))
        });
        batch
    }

    #[test]
    fn joint_report_uses_distinct_input_versions_and_rejects_failed_replacements() {
        use zil_base::{DiagnosticRole, FileId};
        let mut ws = Workspace::default();
        let mut session = EditorSession::new();
        let main = "fn main() -> i32 { 0 }";
        ws.open("main", 2, main).unwrap();
        ws.open("model", 9, "中😀\r\n🙂true").unwrap();
        let mut response = ws
            .request("main", CheckKind::Verify)
            .unwrap()
            .run(&mut session);
        // Simulate compiler-supplied identities and related spans for two in-memory inputs.
        let mut report = response.report.compiler().clone();
        let model = FileId(7);
        report.source_files.insert(model, "model".into());
        report.status = ResultCategory::SafeReject;
        let mut error = Diagnostic::error(
            Phase::Types,
            "E",
            Some(Span::new(model, 13, 17)),
            "bad result",
        );
        error.relate(
            DiagnosticRole::Input,
            Some(Span::new(FileId(0), 3, 7)),
            None,
            "caller",
        );
        report.diagnostics.push(error);
        let inputs = [
            (FileId(0), "main", ws.snapshot("main").unwrap()),
            (model, "model", ws.snapshot("model").unwrap()),
        ];
        let mismatch =
            DocumentReport::from_inputs(report.clone(), [(model, "other", inputs[1].2.clone())]);
        assert_eq!(
            mismatch.diagnostics().next().unwrap().range,
            Err(Unlocated::SourceUnavailable(Some("model".into())))
        );
        response.report = DocumentReport::from_inputs(report, inputs);
        assert_eq!(ws.finish(&response), Outcome::Complete);
        let mut sent = Vec::new();
        ws.publish(|p| sent.push(p));
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].path.as_str(), sent[0].version), ("model", Some(9)));
        let d = &sent[0].diagnostics[0];
        let pos = |line, character| Position { line, character };
        assert_eq!(d.range, Ok(pos(1, 2)..pos(1, 6)));
        assert_eq!(d.related, [Ok(pos(0, 3)..pos(0, 7))]);
        assert_eq!(d.related_paths[0].as_deref(), Some("main"));
        for status in [ResultCategory::ResourceLimit, ResultCategory::InfraError] {
            let mut failed = ws
                .request("main", CheckKind::Verify)
                .unwrap()
                .run(&mut session);
            let mut report = failed.report.compiler().clone();
            report.status = status;
            failed.report = DocumentReport::from_inputs(report, []);
            assert_eq!(ws.finish(&failed), Outcome::Failed(status));
            assert!(take(&mut ws).is_empty());
        }
        let late = ws
            .request("main", CheckKind::Verify)
            .unwrap()
            .run(&mut session);
        ws.close("model").unwrap();
        ws.open("model", 9, "fixed").unwrap();
        assert_eq!(ws.finish(&late), Outcome::Stale);
        assert_eq!(take(&mut ws), [("model".into(), vec![])]);
    }

    #[test]
    fn complete_moves_between_files_partial_only_replaces_covered_files() {
        let mut ws = Workspace::default();
        let mut options = CompileOptions::default();
        options.limits.max_tokens = 1;
        ws.configure(options);
        ws.open("main", 1, "fn main() -> i32 { 1 }").unwrap();
        ws.open("model", 1, "").unwrap();
        let owner = ("main".to_owned(), CheckKind::Verify);
        let main = || ("main".into(), vec![item(2, "A")]);
        let model = || ("model".into(), vec![item(0, "B")]);
        ws.publisher
            .replace(owner.clone(), Coverage::Owner, Files::from([main()]), None);
        assert_eq!(take(&mut ws), [("main".into(), vec!["A".into()])]);
        ws.publisher
            .replace(owner.clone(), Coverage::Owner, Files::from([model()]), None);
        assert_eq!(
            take(&mut ws),
            [("main".into(), vec![]), ("model".into(), vec!["B".into()])]
        );
        ws.publisher.replace(
            owner.clone(),
            Coverage::ReportedFiles,
            Files::from([main()]),
            None,
        );
        assert_eq!(take(&mut ws), [("main".into(), vec!["A".into()])]);
        ws.publisher
            .replace(owner.clone(), Coverage::ReportedFiles, Files::new(), None);
        assert!(take(&mut ws).is_empty());
        let mut session = EditorSession::new();
        for expected in [
            Outcome::Cancelled,
            Outcome::Failed(ResultCategory::ResourceLimit),
        ] {
            let request = ws.request("main", CheckKind::Verify).unwrap();
            if expected == Outcome::Cancelled {
                request.cancellation().cancel();
            }
            assert_eq!(ws.finish(&request.run(&mut session)), expected);
            assert!(take(&mut ws).is_empty());
        }
        ws.publisher
            .replace(owner, Coverage::Owner, Files::new(), None);
        assert_eq!(
            take(&mut ws),
            [("main".into(), vec![]), ("model".into(), vec![])]
        );
    }

    #[test]
    fn changing_only_dependency_withdraws_previous_uri() {
        let mut ws = Workspace::default();
        ws.open("main", 1, "import model;").unwrap();
        ws.open("model", 1, "pub fn read() -> i32 { 1 }").unwrap();
        let owner = ("main".into(), CheckKind::Verify);
        for (version, text, dest) in [
            (2, "pub fn read() -> bool { true }", "main"),
            (3, "pub fn read() -> i32 { true }", "model"),
            (4, "pub fn read() -> i32 { 1 }", ""),
        ] {
            ws.change("model", version, &[Edit { range: None, text }])
                .unwrap();
            let mut files = Files::new();
            if !dest.is_empty() {
                files.insert(dest.into(), vec![item(0, "E")]);
            }
            ws.publisher
                .replace(owner.clone(), Coverage::Owner, files, None);
            let batch = take(&mut ws);
            let expected = match version {
                2 => vec![("main".into(), vec!["E".into()])],
                3 => vec![("main".into(), vec![]), ("model".into(), vec!["E".into()])],
                _ => vec![("model".into(), vec![])],
            };
            assert_eq!(batch, expected);
            assert_eq!(ws.snapshot("main").unwrap().version(), 1);
        }
    }

    #[test]
    fn order_and_dedup_preserve_evidence_and_other_producers() {
        let mut ws = Workspace::default();
        ws.open("a", 1, "").unwrap();
        let check = ("a".into(), CheckKind::Verify);
        let parse = ("a".into(), CheckKind::Parse);
        let file = |items| Files::from([("a".into(), items)]);
        let mut note = item(2, "B");
        Arc::make_mut(&mut note)
            .raw
            .notes
            .push("extra evidence".into());
        ws.publisher.replace(
            check.clone(),
            Coverage::Owner,
            file(vec![item(2, "B"), item(0, "Z"), item(2, "A"), note]),
            None,
        );
        ws.publisher.replace(
            parse.clone(),
            Coverage::ReportedFiles,
            file(vec![item(2, "B")]),
            None,
        );
        assert_eq!(take(&mut ws)[0].1, ["Z", "A", "B", "B"]);
        ws.publisher
            .replace(check, Coverage::Owner, Files::new(), None);
        assert_eq!(take(&mut ws)[0].1, ["B"]);
        ws.publisher
            .replace(parse, Coverage::ReportedFiles, file(vec![]), None);
        assert_eq!(take(&mut ws), [("a".into(), vec![])]);
    }

    #[test]
    fn display_identity_uses_related_sources_ranges_and_evidence() {
        use zil_base::{DiagnosticRole, FileId};

        let make = |id, path: Option<&str>, start, role| {
            let mut d = item(1, "E");
            let value = Arc::make_mut(&mut d);
            value.raw.span = Some(Span::new(FileId(id), 1, 2));
            value.raw.relate(
                role,
                Some(Span::new(FileId(id + 1), start, start + 1)),
                None,
                "origin",
            );
            let path = path.map(str::to_owned);
            value
                .related
                .push(Err(Unlocated::SourceUnavailable(path.clone())));
            value.related_paths.push(path);
            d
        };
        let role = DiagnosticRole::BorrowCreated;
        let a = make(1, Some("source"), 3, role);
        let b = make(7, Some("source"), 3, role);
        assert_ne!(a.raw, b.raw);
        assert!(same_display(&a, &b));
        for different in [
            make(1, Some("other"), 3, role),
            make(1, Some("source"), 4, role),
            make(1, Some("source"), 3, DiagnosticRole::LaterUse),
        ] {
            assert!(!same_display(&a, &different));
        }
        let unknown = make(1, None, 3, role);
        assert!(!same_display(&unknown, &make(1, None, 3, role)));
        assert!(same_display(&unknown, &unknown));
    }
}
