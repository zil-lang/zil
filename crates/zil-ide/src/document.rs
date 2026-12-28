use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::{Arc, OnceLock};
use zil_driver::{OverlayEntry, OverlayInputView};

/// Zero-based line and UTF-16 code units within the line.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Debug)]
pub struct Edit<'a> {
    /// None replaces the entire document. Ranges refer to the preceding edit's result.
    pub range: Option<Range<Position>>,
    pub text: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditError {
    AlreadyOpen,
    NotOpen,
    StaleVersion,
    EmptyBatch,
    InvalidRange,
}

#[derive(Clone, Debug)]
pub struct Document {
    generation: u64,
    version: i32,
    text: String,
    shared: OnceLock<Arc<str>>,
    starts: Vec<usize>,
}

// Include the empty final line, but never split a CRLF pair.
fn line_breaks(text: &str) -> impl Iterator<Item = usize> + '_ {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().filter_map(|(i, &b)| {
        (b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))).then_some(i + 1)
    })
}

impl Document {
    pub(crate) fn new(generation: u64, version: i32, text: String) -> Self {
        let starts = std::iter::once(0).chain(line_breaks(&text)).collect();
        Self {
            generation,
            version,
            text,
            shared: OnceLock::new(),
            starts,
        }
    }

    pub fn detached(version: i32, text: String) -> Self {
        Self::new(0, version, text)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn version(&self) -> i32 {
        self.version
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    fn line(&self, index: usize) -> Option<&str> {
        let start = *self.starts.get(index)?;
        let end = self
            .starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.text.len());
        Some(self.text[start..end].trim_end_matches(['\r', '\n']))
    }

    /// Reject offsets inside UTF-8 scalars and between the two bytes of CRLF.
    pub fn position(&self, byte: usize) -> Option<Position> {
        let index = self.starts.partition_point(|&start| start <= byte) - 1;
        let prefix = self.line(index)?.get(..byte - self.starts[index])?;
        Some(Position {
            line: index.try_into().ok()?,
            character: prefix.encode_utf16().count().try_into().ok()?,
        })
    }

    /// Reject out-of-bounds columns and the middle of a surrogate pair.
    pub fn offset(&self, position: Position) -> Option<usize> {
        self.resolve_offset(position, false)
    }

    #[cfg(feature = "lsp")]
    pub fn offset_lsp(&self, position: Position) -> Option<usize> {
        self.resolve_offset(position, true)
    }

    fn resolve_offset(&self, position: Position, clamp_column: bool) -> Option<usize> {
        let line = position.line as usize;
        let text = self.line(line)?;
        let mut units = position.character as usize;
        for (i, c) in text.char_indices() {
            if units == 0 {
                return Some(self.starts[line] + i);
            }
            units = units.checked_sub(c.len_utf16())?;
        }
        (units == 0 || clamp_column).then_some(self.starts[line] + text.len())
    }

    fn apply(
        document: &mut Arc<Self>,
        edit: &Edit<'_>,
        clamp_column: bool,
    ) -> Result<(), EditError> {
        let Some(range) = &edit.range else {
            *document = Arc::new(Self::new(
                document.generation,
                document.version,
                edit.text.into(),
            ));
            return Ok(());
        };
        // Clamping both endpoints to the same line end must not hide a reversed range.
        if range.start > range.end {
            return Err(EditError::InvalidRange);
        }
        let start = document
            .resolve_offset(range.start, clamp_column)
            .ok_or(EditError::InvalidRange)?;
        let end = document
            .resolve_offset(range.end, clamp_column)
            .ok_or(EditError::InvalidRange)?;

        // Include the preceding line in case the edit joins a CR to a new LF.
        let doc = Arc::make_mut(document);
        doc.shared.take();
        let first = (range.start.line as usize).saturating_sub(1);
        let after = range.end.line as usize + 1;
        let left = doc.starts[first];
        let right = doc.starts.get(after).copied().unwrap_or(doc.text.len());
        let tail = (after + 1).min(doc.starts.len());
        let shift = |byte: usize| byte - (end - start) + edit.text.len();
        doc.text.replace_range(start..end, edit.text);
        if end - start != edit.text.len() {
            for byte in &mut doc.starts[tail..] {
                *byte = shift(*byte);
            }
        }
        let lines = line_breaks(&doc.text[left..shift(right)]).map(|i| left + i);
        doc.starts.splice(first + 1..tail, lines);
        Ok(())
    }
}

/// Editor inputs only. Disk reads and module resolution belong to the compiler.
#[derive(Clone, Default)]
pub struct ProjectSnapshot {
    revision: u64,
    documents: Arc<BTreeMap<Arc<str>, Arc<Document>>>,
    deleted: Arc<BTreeSet<Arc<str>>>,
}

#[derive(Clone, Copy, Debug)]
pub enum FileInput<'a> {
    Buffer(&'a Document),
    Deleted,
    Disk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskChange {
    Present,
    Deleted,
}

impl ProjectSnapshot {
    // Share immutable text across entries and revisions until this particular buffer changes.
    pub fn view(&self) -> OverlayInputView {
        let deleted = self
            .deleted
            .iter()
            .map(|p| (p.as_ref().into(), OverlayEntry::Deleted));
        let open = self.documents.iter().map(|(p, doc)| {
            let text = doc.shared.get_or_init(|| Arc::from(doc.text()));
            (
                p.as_ref().into(),
                OverlayEntry::text(text.clone(), Some(doc.version())),
            )
        });
        OverlayInputView::with_disk_fallback(self.revision, deleted.chain(open))
    }

    pub(crate) fn document(&self, path: &str) -> Option<&Arc<Document>> {
        self.documents.get(path)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn input(&self, path: &str) -> FileInput<'_> {
        if let Some(doc) = self.documents.get(path) {
            FileInput::Buffer(doc)
        } else if self.deleted.contains(path) {
            FileInput::Deleted
        } else {
            FileInput::Disk
        }
    }

    pub fn documents(&self) -> impl Iterator<Item = (&str, &Document)> {
        self.documents.iter().map(|(path, doc)| (&**path, &**doc))
    }
}

/// One serial editor event stream. Keys are canonical paths supplied by the host.
#[derive(Default)]
pub struct Workspace {
    pub(crate) publisher: crate::publication::Publisher,
    project: ProjectSnapshot,
}

impl Workspace {
    pub fn revision(&self) -> u64 {
        self.project.revision
    }

    pub fn project_snapshot(&self) -> ProjectSnapshot {
        self.project.clone()
    }

    /// One watcher batch advances the workspace once, including newly resolvable files.
    pub fn files_changed(&mut self, changes: &[(String, DiskChange)]) {
        if changes.is_empty() {
            return;
        }
        let deleted = Arc::make_mut(&mut self.project.deleted);
        for (path, change) in changes {
            match change {
                DiskChange::Deleted => {
                    deleted.insert(path.as_str().into());
                }
                DiskChange::Present => {
                    deleted.remove(path.as_str());
                }
            }
        }
        self.project.revision += 1;
        self.publisher.cancel_checks(|_| false);
        for (path, _) in changes {
            if matches!(self.project.input(path), FileInput::Deleted) {
                self.publisher.withdraw_target(path);
            }
        }
    }

    /// Also call for changes to external inputs, including unopened dependencies.
    pub fn invalidate(&mut self) {
        self.advance(|_| false);
    }

    pub(crate) fn advance(&mut self, invalidate_parse: impl Fn(&str) -> bool) {
        self.project.revision += 1;
        self.publisher.invalidate(invalidate_parse, None);
    }

    pub fn snapshot(&self, path: &str) -> Result<Arc<Document>, EditError> {
        self.project
            .documents
            .get(path)
            .cloned()
            .ok_or(EditError::NotOpen)
    }

    pub fn open(
        &mut self,
        path: &str,
        version: i32,
        text: impl Into<String>,
    ) -> Result<(), EditError> {
        if self.project.documents.contains_key(path) {
            return Err(EditError::AlreadyOpen);
        }
        self.project.revision += 1;
        let document = Document::new(self.revision(), version, text.into());
        self.publisher
            .invalidate(|parsed| parsed == path, Some((path, Some(document.text()))));
        Arc::make_mut(&mut self.project.documents).insert(path.into(), Arc::new(document));
        Ok(())
    }

    pub fn change(
        &mut self,
        path: &str,
        version: i32,
        edits: &[Edit<'_>],
    ) -> Result<(), EditError> {
        self.change_inner(path, version, edits, false)
    }

    /// LSP 3.17 Position clamps columns to the line end in each intermediate document.
    #[cfg(feature = "lsp")]
    pub fn change_lsp(
        &mut self,
        path: &str,
        version: i32,
        edits: &[Edit<'_>],
    ) -> Result<(), EditError> {
        self.change_inner(path, version, edits, true)
    }

    fn change_inner(
        &mut self,
        path: &str,
        version: i32,
        edits: &[Edit<'_>],
        clamp_column: bool,
    ) -> Result<(), EditError> {
        let doc = Arc::make_mut(&mut self.project.documents)
            .get_mut(path)
            .ok_or(EditError::NotOpen)?;
        if version <= doc.version {
            return Err(EditError::StaleVersion);
        }
        match edits {
            [] => return Err(EditError::EmptyBatch),
            [edit] => Document::apply(doc, edit, clamp_column)?,
            _ => {
                // Only commit the batch if every range was valid in its own intermediate text.
                let mut next = doc.clone();
                for edit in edits {
                    Document::apply(&mut next, edit, clamp_column)?;
                }
                *doc = next;
            }
        }
        Arc::make_mut(doc).version = version;
        self.advance(|parsed| parsed == path);
        Ok(())
    }

    pub fn close(&mut self, path: &str) -> Result<(), EditError> {
        Arc::make_mut(&mut self.project.documents)
            .remove(path)
            .ok_or(EditError::NotOpen)?;
        let transition = (!self.project.documents.is_empty()).then_some((path, None));
        self.project.revision += 1;
        self.publisher
            .invalidate(|parsed| parsed == path, transition);
        Ok(())
    }
}
