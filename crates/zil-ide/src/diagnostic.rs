use crate::{Document, EditorSession, Position, ProjectSnapshot};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use zil_base::{Diagnostic, FileId, ModuleId, SourceUnit, Span};
use zil_driver::{
    CompileOptions, CompileReport, DiagnosticReport, SourceIdentity, SourceOrigin, Stage,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CheckKind {
    Parse,
    Verify,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Unlocated {
    NoSpan,
    SourceUnavailable(Option<String>),
    InvalidRange,
}

pub type EditorRange = Result<Range<Position>, Unlocated>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditorDiagnostic {
    /// Preserves the severity, notes, related roles, IR locations and original bytes.
    pub raw: Diagnostic,
    pub range: EditorRange,
    /// One entry for each raw related location, including unlocatable ones.
    pub related: Vec<EditorRange>,
    /// Resolved in this report, since different producers can reuse the same file IDs.
    pub related_paths: Vec<Option<String>>,
}

impl EditorDiagnostic {
    fn project(
        raw: &Diagnostic,
        files: &BTreeMap<FileId, String>,
        inputs: &BTreeMap<FileId, Arc<Document>>,
    ) -> Self {
        let locate = |span: Option<Span>| {
            let span = span.ok_or(Unlocated::NoSpan)?;
            let document = inputs
                .get(&span.file)
                .ok_or_else(|| Unlocated::SourceUnavailable(files.get(&span.file).cloned()))?;
            if span.start > span.end {
                return Err(Unlocated::InvalidRange);
            }
            let start = document
                .position(span.start)
                .ok_or(Unlocated::InvalidRange)?;
            let end = document.position(span.end).ok_or(Unlocated::InvalidRange)?;
            Ok(start..end)
        };
        let (related, related_paths) = raw
            .related
            .iter()
            .map(|item| {
                let origin = item.span.and_then(|span| files.get(&span.file)).cloned();
                (locate(item.span), origin)
            })
            .unzip();
        Self {
            raw: raw.clone(),
            range: locate(raw.span),
            related,
            related_paths,
        }
    }
}

/// Keeps the exact input alive, even when a newer buffer is already open.
pub struct DocumentReport {
    inputs: BTreeMap<FileId, Arc<Document>>,
    compiler: Report,
}

enum Report {
    Single(CompileReport),
    Project(DiagnosticReport),
}

impl ProjectSnapshot {
    /// Bind a compiler source without reopening the file.
    pub fn source_document(&self, src: &SourceIdentity) -> Option<Arc<Document>> {
        match (src.origin, self.input(&src.display_path)) {
            (SourceOrigin::Overlay, crate::FileInput::Buffer(doc))
                if Some(doc.version()) == src.version && doc.text() == &*src.text =>
            {
                self.document(&src.display_path).cloned()
            }
            (SourceOrigin::Disk, crate::FileInput::Disk) => {
                Some(Arc::new(Document::new(0, 0, src.text.to_string())))
            }
            _ => None,
        }
    }
}

impl DocumentReport {
    // Bind only bytes supplied to this compilation. A matching open path alone proves nothing.
    pub(crate) fn from_inputs<'a>(
        compiler: CompileReport,
        inputs: impl IntoIterator<Item = (FileId, &'a str, Arc<Document>)>,
    ) -> Self {
        let inputs = inputs
            .into_iter()
            .filter_map(|(id, path, doc)| {
                (compiler.source_files.get(&id)?.as_str() == path).then_some((id, doc))
            })
            .collect();
        Self {
            compiler: Report::Single(compiler),
            inputs,
        }
    }

    fn from_project(result: DiagnosticReport, snapshot: &ProjectSnapshot) -> Self {
        let mut inputs = BTreeMap::new();
        for d in result.diagnostics().iter().chain(result.warnings()) {
            for span in d
                .span
                .into_iter()
                .chain(d.related.iter().filter_map(|r| r.span))
            {
                let Some(src) = result.source(span.file) else {
                    continue;
                };
                if inputs.contains_key(&span.file)
                    || result.report.source_files.get(&span.file) != Some(&src.display_path)
                {
                    continue;
                }
                let Some(doc) = snapshot.source_document(src) else {
                    continue;
                };
                inputs.insert(span.file, doc);
            }
        }
        Self {
            compiler: Report::Project(result),
            inputs,
        }
    }

    pub fn project(&self) -> Option<&DiagnosticReport> {
        match &self.compiler {
            Report::Project(result) => Some(result),
            Report::Single(_) => None,
        }
    }

    pub fn compiler(&self) -> &CompileReport {
        match &self.compiler {
            Report::Project(result) => &result.report,
            Report::Single(report) => report,
        }
    }

    pub fn diagnostics(&self) -> impl Iterator<Item = EditorDiagnostic> {
        let report = self.compiler();
        report
            .diagnostics
            .iter()
            .chain(&report.warnings)
            .map(|d| EditorDiagnostic::project(d, &report.source_files, &self.inputs))
    }
}

impl EditorSession {
    pub(crate) fn check_project(
        &mut self,
        entry: &str,
        project: &ProjectSnapshot,
        options: &CompileOptions,
    ) -> DocumentReport {
        let result = self
            .compiler
            .diagnose(std::path::Path::new(entry), &project.view(), options);
        DocumentReport::from_project(result, project)
    }

    pub(crate) fn check_project_with_snapshot_hook(
        &mut self,
        entry: &str,
        project: &ProjectSnapshot,
        options: &CompileOptions,
        on_snapshot: &mut dyn FnMut(Arc<zil_driver::SemanticQuerySnapshot>),
    ) -> DocumentReport {
        let result = self.compiler.diagnose_with_snapshot_hook(
            std::path::Path::new(entry),
            &project.view(),
            options,
            &mut |_| {},
            on_snapshot,
        );
        DocumentReport::from_project(result, project)
    }

    pub(crate) fn check_project_with_snapshot_and_phase_hook(
        &mut self,
        entry: &str,
        project: &ProjectSnapshot,
        options: &CompileOptions,
        on_snapshot: &mut dyn FnMut(Arc<zil_driver::SemanticQuerySnapshot>),
        phase: zil_driver::VerifyPhaseTracker,
    ) -> DocumentReport {
        let result = self.compiler.diagnose_with_snapshot_and_phase_hook(
            std::path::Path::new(entry),
            &project.view(),
            options,
            &mut |_| {},
            on_snapshot,
            phase,
        );
        DocumentReport::from_project(result, project)
    }

    /// Single in-memory entry. Parsing stops before import discovery and verification.
    pub fn check_document(
        &mut self,
        path: &str,
        document: Arc<Document>,
        kind: CheckKind,
        options: &CompileOptions,
    ) -> DocumentReport {
        let source = SourceUnit::new(FileId(0), ModuleId(0), path, document.text());
        let compiler = match kind {
            CheckKind::Parse => {
                let parse = CompileOptions {
                    stop_after: Stage::Parse,
                    output: None,
                    ..options.clone()
                };
                self.compiler
                    .compile_source_with_observer(&source, &parse, &mut |_| {})
            }
            CheckKind::Verify => self.analyze(&source, options),
        };
        DocumentReport::from_inputs(compiler, [(source.file_id, path, document)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Workspace;
    use zil_base::{DiagnosticRole, Phase};

    #[test]
    fn projection_preserves_notes_and_unmapped_related_locations() {
        let mut ws = Workspace::default();
        ws.open("a", 1, "中🧪x").unwrap();
        let doc = ws.snapshot("a").unwrap();
        let files = BTreeMap::from([(FileId(0), "a".into()), (FileId(1), "b".into())]);
        let mut raw =
            Diagnostic::warning(Phase::Types, "W", Some(Span::new(FileId(0), 7, 8)), "msg")
                .with_note("help");
        for span in [
            Some(Span::new(FileId(0), 0, 7)),
            Some(Span::new(FileId(1), 0, 3)),
            Some(Span::new(FileId(0), 1, 7)),
            Some(Span::new(FileId(0), 8, 7)),
            None,
        ] {
            raw.relate(DiagnosticRole::Input, span, None, "input");
        }
        let inputs = BTreeMap::from([(FileId(0), doc.clone())]);
        let d = EditorDiagnostic::project(&raw, &files, &inputs);
        assert_eq!(d.raw, raw);
        let a = Some("a".to_owned());
        assert_eq!(
            d.related_paths,
            [a.clone(), Some("b".into()), a.clone(), a, None]
        );
        assert_eq!(
            d.range,
            Ok(doc.position(7).unwrap()..doc.position(8).unwrap())
        );
        assert_eq!(
            d.related,
            [
                Ok(doc.position(0).unwrap()..doc.position(7).unwrap()),
                Err(Unlocated::SourceUnavailable(Some("b".into()))),
                Err(Unlocated::InvalidRange),
                Err(Unlocated::InvalidRange),
                Err(Unlocated::NoSpan),
            ]
        );
        raw.span = Some(Span::new(FileId(1), 0, 1));
        let foreign = EditorDiagnostic::project(&raw, &files, &inputs);
        assert_eq!(
            foreign.range,
            Err(Unlocated::SourceUnavailable(Some("b".into())))
        );
        assert_eq!(foreign.related_paths[0].as_deref(), Some("a"));
        assert!(foreign.related[0].is_ok());
    }
}
