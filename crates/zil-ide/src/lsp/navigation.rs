use super::{Client, disk_uri, point, range};
use lsp_server::{ErrorCode, Request, RequestId, Response};
use lsp_types::{
    CodeActionParams, DocumentSymbolParams, InlayHintParams, Location,
    OptionalVersionedTextDocumentIdentifier, Position, Range, ReferenceParams, RenameParams,
    SemanticTokensParams, SemanticTokensRangeParams, SignatureHelpParams,
    SymbolKind as LspSymbolKind, TextDocumentEdit, TextDocumentPositionParams, TextEdit,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use zil_base::Diagnostic;
use zil_driver::semantic_query::{
    DocumentSymbolKind, InlayHintKind, InlayHintOptions, SymbolKind as SemanticSymbolKind,
};
use zil_driver::{CancellationToken, CompileOptions, QuickFixApplicability};
use zil_ide::{Document, ProjectSnapshot};

#[derive(PartialEq, Debug)]
pub enum Kind {
    Definition,
    Hover,
    Completion(lsp_types::CompletionTriggerKind),
    References {
        include_declaration: bool,
    },
    PrepareRename,
    Rename {
        new_name: String,
    },
    CodeAction {
        end_offset: usize,
        diagnostics: Arc<Vec<Diagnostic>>,
        only: Option<Vec<String>>,
    },
    SignatureHelp,
    InlayHint {
        end_offset: usize,
        options: InlayHintOptions,
    },
    DocumentSymbol,
    WorkspaceSymbol {
        query: String,
    },
    SemanticTokens {
        range: Option<(usize, usize)>,
    },
}

pub fn code_action_kind_allowed(kind: &str, only: Option<&[String]>) -> bool {
    let Some(list) = only else {
        return true;
    };
    if list.is_empty() {
        return true;
    }
    list.iter().any(|req| {
        req.is_empty()
            || kind == req
            || (kind.starts_with(req.as_str()) && kind.as_bytes().get(req.len()) == Some(&b'.'))
    })
}

pub struct Query {
    id: RequestId,
    pub kind: Kind,
    pub path: String,
    pub offset: usize,
    pub input: ProjectSnapshot,
    pub config: Arc<CompileOptions>,
    pub entries: Option<Arc<BTreeSet<String>>>,
    pub cancel: CancellationToken,
    pub completion: Option<completion::Provider>,
}

impl Query {
    pub fn options(&self) -> CompileOptions {
        CompileOptions {
            cancellation: self.cancel.clone(),
            ..(*self.config).clone()
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedTextEdit {
    pub path: String,
    pub range: Range,
    pub new_text: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedCodeAction {
    pub title: String,
    pub kind: &'static str,
    pub is_preferred: bool,
    pub applicability: QuickFixApplicability,
    pub diagnostic_code: String,
    pub edits: Vec<ProjectedTextEdit>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedSignatureParam {
    pub label: String,
    pub utf16_start: u32,
    pub utf16_end: u32,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedSignatureInfo {
    pub label: String,
    pub parameters: Vec<ProjectedSignatureParam>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedSignatureHelp {
    pub signatures: Vec<ProjectedSignatureInfo>,
    pub active_signature: u32,
    pub active_parameter: u32,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedInlayHint {
    pub position: Position,
    pub label: String,
    pub kind: InlayHintKind,
    pub padding_left: bool,
    pub padding_right: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedDocumentSymbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: DocumentSymbolKind,
    pub range: Range,
    pub selection_range: Range,
    pub children: Vec<ProjectedDocumentSymbol>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectedWorkspaceSymbol {
    pub name: String,
    pub kind: SemanticSymbolKind,
    pub path: String,
    pub range: Range,
    pub container: Option<String>,
}

#[derive(PartialEq, Debug)]
pub enum Hit {
    Definition { path: String, range: Range },
    Hover { label: String, range: Range },
    Completion(completion::Projected),
    References(Vec<(String, Range)>),
    PrepareRename { range: Range, placeholder: String },
    Rename(Vec<ProjectedTextEdit>),
    CodeActions(Vec<ProjectedCodeAction>),
    SignatureHelp(ProjectedSignatureHelp),
    InlayHints(Vec<ProjectedInlayHint>),
    DocumentSymbols(Vec<ProjectedDocumentSymbol>),
    WorkspaceSymbols(Vec<ProjectedWorkspaceSymbol>),
    SemanticTokens(Vec<u32>),
}

#[derive(Clone, Debug)]
pub struct QueryError {
    pub code: ErrorCode,
    pub message: String,
}

impl QueryError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<ErrorCode> for QueryError {
    fn from(code: ErrorCode) -> Self {
        Self {
            code,
            message: "navigation unavailable".into(),
        }
    }
}

pub type Answer = Result<Option<Hit>, QueryError>;

#[derive(Default)]
pub struct Pending(VecDeque<Arc<Query>>);

#[path = "completion.rs"]
pub mod completion;

fn open_document(
    client: &Client,
    uri: &lsp_types::Uri,
    path: String,
) -> Option<(String, Arc<Document>)> {
    let ws = &client.scheduler.workspace;
    if let Ok(doc) = ws.snapshot(&path) {
        return Some((path, doc));
    }
    #[cfg(windows)]
    {
        let key = match path.strip_prefix(r"\\") {
            Some(share) => format!(r"\\?\UNC\{share}"),
            None => format!(r"\\?\{path}"),
        };
        if let Ok(doc) = ws.snapshot(&key) {
            return Some((key, doc));
        }
    }
    // Keep cursor motion off the filesystem, including URI aliases bound at didOpen.
    let mut matched = None;
    let mut ambiguous = false;
    for (key, buffer) in &client.scheduler.buffers {
        if &buffer.uri == uri {
            return Some((key.clone(), ws.snapshot(key).ok()?));
        }
        let Ok(alias) = super::decoded_path(&buffer.uri) else {
            continue;
        };
        if alias == path {
            return Some((key.clone(), ws.snapshot(key).ok()?));
        }
        if cfg!(windows) && alias.eq_ignore_ascii_case(&path) {
            // Case-sensitive Windows directories can contain multiple distinct spellings.
            ambiguous |= matched.replace(key).is_some();
        }
    }
    let key = matched.filter(|_| !ambiguous)?;
    Some((key.clone(), ws.snapshot(key).ok()?))
}

fn cursor(client: &Client, params: TextDocumentPositionParams) -> Result<(String, usize), String> {
    let uri = params.text_document.uri;
    let (path, doc) =
        open_document(client, &uri, super::decoded_path(&uri)?).ok_or("invalid cursor")?;
    let offset = doc
        .offset_lsp(point(params.position))
        .ok_or("invalid cursor")?;
    Ok((path, offset))
}

fn cursor_range(
    client: &Client,
    uri: &lsp_types::Uri,
    r: Range,
) -> Result<(String, usize, usize), String> {
    let (path, doc) =
        open_document(client, uri, super::decoded_path(uri)?).ok_or("invalid document range")?;
    let start = doc
        .offset_lsp(point(r.start))
        .ok_or("invalid range start")?;
    let end = doc.offset_lsp(point(r.end)).ok_or("invalid range end")?;
    Ok((path, start.min(end), start.max(end)))
}

fn clamped_cursor_range(
    client: &Client,
    uri: &lsp_types::Uri,
    r: Range,
) -> Result<(String, usize, usize), String> {
    let (path, doc) =
        open_document(client, uri, super::decoded_path(uri)?).ok_or("invalid document range")?;
    let clamp_pos = |p: Position| -> Result<usize, String> {
        if let Some(off) = doc.offset_lsp(point(p)) {
            return Ok(off);
        }
        // Editors routinely pass viewport end lines past EOF (e.g. line: 999999).
        if doc.offset_lsp(point(Position::new(p.line, 0))).is_none() {
            return Ok(doc.text().len());
        }
        Err("invalid UTF-16 position".into())
    };
    let start = clamp_pos(r.start)?;
    let end = clamp_pos(r.end)?;
    Ok((path, start.min(end), start.max(end)))
}

fn doc_symbol_lsp_kind(kind: DocumentSymbolKind) -> LspSymbolKind {
    match kind {
        DocumentSymbolKind::Function => LspSymbolKind::FUNCTION,
        DocumentSymbolKind::Method => LspSymbolKind::METHOD,
        DocumentSymbolKind::Struct => LspSymbolKind::STRUCT,
        DocumentSymbolKind::Field => LspSymbolKind::FIELD,
        DocumentSymbolKind::Enum => LspSymbolKind::ENUM,
        DocumentSymbolKind::EnumVariant => LspSymbolKind::ENUM_MEMBER,
        DocumentSymbolKind::Interface => LspSymbolKind::INTERFACE,
        DocumentSymbolKind::Impl => LspSymbolKind::OBJECT,
        DocumentSymbolKind::Const => LspSymbolKind::CONSTANT,
        DocumentSymbolKind::TypeAlias => LspSymbolKind::TYPE_PARAMETER,
        DocumentSymbolKind::Module => LspSymbolKind::MODULE,
    }
}

fn semantic_symbol_lsp_kind(kind: SemanticSymbolKind) -> LspSymbolKind {
    match kind {
        SemanticSymbolKind::Module | SemanticSymbolKind::Import => LspSymbolKind::MODULE,
        SemanticSymbolKind::Function | SemanticSymbolKind::ForeignFunction => {
            LspSymbolKind::FUNCTION
        }
        SemanticSymbolKind::Method => LspSymbolKind::METHOD,
        SemanticSymbolKind::Struct => LspSymbolKind::STRUCT,
        SemanticSymbolKind::Enum => LspSymbolKind::ENUM,
        SemanticSymbolKind::EnumVariant => LspSymbolKind::ENUM_MEMBER,
        SemanticSymbolKind::Field => LspSymbolKind::FIELD,
        SemanticSymbolKind::Trait => LspSymbolKind::INTERFACE,
        SemanticSymbolKind::TypeAlias | SemanticSymbolKind::GenericParam => {
            LspSymbolKind::TYPE_PARAMETER
        }
        SemanticSymbolKind::Const => LspSymbolKind::CONSTANT,
        SemanticSymbolKind::Param | SemanticSymbolKind::Local => LspSymbolKind::VARIABLE,
    }
}

fn serialize_document_symbol(sym: &ProjectedDocumentSymbol) -> serde_json::Value {
    let mut obj = json!({
        "name": sym.name,
        "kind": doc_symbol_lsp_kind(sym.kind),
        "range": sym.range,
        "selectionRange": sym.selection_range,
    });
    if let Some(detail) = &sym.detail {
        obj["detail"] = json!(detail);
    }
    if !sym.children.is_empty() {
        obj["children"] = json!(
            sym.children
                .iter()
                .map(serialize_document_symbol)
                .collect::<Vec<_>>()
        );
    }
    obj
}

fn flatten_document_symbols(
    uri: &lsp_types::Uri,
    syms: &[ProjectedDocumentSymbol],
    container: Option<&str>,
    out: &mut Vec<serde_json::Value>,
) {
    for sym in syms {
        let mut obj = json!({
            "name": sym.name,
            "kind": doc_symbol_lsp_kind(sym.kind),
            "location": Location::new(uri.clone(), sym.range),
        });
        if let Some(parent) = container {
            obj["containerName"] = json!(parent);
        }
        out.push(obj);
        if !sym.children.is_empty() {
            flatten_document_symbols(uri, &sym.children, Some(&sym.name), out);
        }
    }
}

fn open_buffer_for_path<'a>(
    client: &'a Client,
    path: &'a str,
) -> Option<(&'a str, &'a lsp_types::Uri)> {
    if let Some(buf) = client.scheduler.buffers.get(path) {
        return Some((path, &buf.uri));
    }
    if let Some(uri) = client.scheduler.sidecar_uris.get(path) {
        return Some((path, uri));
    }
    let norm = zil_driver::normalize_input_path(std::path::Path::new(path));
    let canon = std::fs::canonicalize(path).ok();
    for (key, buf) in &client.scheduler.buffers {
        if zil_driver::normalize_input_path(std::path::Path::new(key)) == norm {
            return Some((key.as_str(), &buf.uri));
        }
        if let Some(ref c) = canon
            && std::fs::canonicalize(key).ok().as_ref() == Some(c)
        {
            return Some((key.as_str(), &buf.uri));
        }
    }
    for (key, uri) in &client.scheduler.sidecar_uris {
        if zil_driver::normalize_input_path(std::path::Path::new(key)) == norm {
            return Some((key.as_str(), uri));
        }
        if let Some(ref c) = canon
            && std::fs::canonicalize(key).ok().as_ref() == Some(c)
        {
            return Some((key.as_str(), uri));
        }
    }
    None
}

fn resolve_uri(client: &Client, path: &str) -> Option<lsp_types::Uri> {
    open_buffer_for_path(client, path)
        .map(|(_, uri)| uri.clone())
        .or_else(|| disk_uri(path))
}

fn build_workspace_edit(
    client: &Client,
    edits: Vec<ProjectedTextEdit>,
) -> Option<serde_json::Value> {
    let mut by_path: BTreeMap<String, Vec<TextEdit>> = BTreeMap::new();
    for edit in edits {
        by_path
            .entry(edit.path)
            .or_default()
            .push(TextEdit::new(edit.range, edit.new_text));
    }
    let mut document_changes: Vec<TextDocumentEdit> = Vec::with_capacity(by_path.len());
    for (path, file_edits) in by_path {
        let (uri, version) = if let Some((buf_key, buf_uri)) = open_buffer_for_path(client, &path) {
            let ver = client
                .scheduler
                .workspace
                .snapshot(buf_key)
                .ok()
                .map(|doc| doc.version());
            (buf_uri.clone(), ver)
        } else {
            (disk_uri(&path)?, None)
        };
        document_changes.push(TextDocumentEdit {
            text_document: OptionalVersionedTextDocumentIdentifier { uri, version },
            edits: file_edits.into_iter().map(lsp_types::OneOf::Left).collect(),
        });
    }
    Some(json!({ "documentChanges": document_changes }))
}

impl Pending {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn get(&self, index: usize) -> Option<&Arc<Query>> {
        self.0.get(index)
    }

    pub fn start(&mut self, client: &Client, req: Request) -> Result<Arc<Query>, Response> {
        let error =
            |code: ErrorCode, msg: &str| Response::new_err(req.id.clone(), code as i32, msg.into());
        let mut entries = client.scheduler.entries.clone();
        let (kind, path, offset) = match req.method.as_str() {
            "textDocument/completion" if client.completion.is_some() => {
                let (trigger, params) = completion::params(req.params)
                    .ok_or_else(|| error(ErrorCode::InvalidParams, "invalid completion request"))?;
                let (path, offset) =
                    cursor(client, params).map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                (Kind::Completion(trigger), path, offset)
            }
            "textDocument/definition" | "textDocument/hover" | "textDocument/prepareRename" => {
                let kind = match req.method.as_str() {
                    "textDocument/hover" => Kind::Hover,
                    "textDocument/prepareRename" => Kind::PrepareRename,
                    _ => Kind::Definition,
                };
                let params = serde_json::from_value(req.params)
                    .map_err(|_| error(ErrorCode::InvalidParams, "invalid document position"))?;
                let (path, offset) =
                    cursor(client, params).map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                (kind, path, offset)
            }
            "textDocument/signatureHelp" => {
                let params: SignatureHelpParams =
                    serde_json::from_value(req.params).map_err(|_| {
                        error(ErrorCode::InvalidParams, "invalid signatureHelp request")
                    })?;
                let (path, offset) = cursor(client, params.text_document_position_params)
                    .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                (Kind::SignatureHelp, path, offset)
            }
            "textDocument/inlayHint" => {
                let params: InlayHintParams = serde_json::from_value(req.params)
                    .map_err(|_| error(ErrorCode::InvalidParams, "invalid inlayHint request"))?;
                let (path, start, end) =
                    clamped_cursor_range(client, &params.text_document.uri, params.range)
                        .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                (
                    Kind::InlayHint {
                        end_offset: end,
                        options: client.inlay_hints,
                    },
                    path,
                    start,
                )
            }
            "textDocument/documentSymbol" => {
                let params: DocumentSymbolParams =
                    serde_json::from_value(req.params).map_err(|_| {
                        error(ErrorCode::InvalidParams, "invalid documentSymbol request")
                    })?;
                let decoded = super::decoded_path(&params.text_document.uri)
                    .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                let (path, _) = open_document(client, &params.text_document.uri, decoded)
                    .ok_or_else(|| error(ErrorCode::InvalidParams, "document not open"))?;
                (Kind::DocumentSymbol, path, 0)
            }
            "workspace/symbol" => {
                let query = match &req.params {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::Object(map) => match map.get("query") {
                        None | Some(serde_json::Value::Null) => String::new(),
                        Some(serde_json::Value::String(s)) => s.clone(),
                        Some(_) => {
                            return Err(error(
                                ErrorCode::InvalidParams,
                                "invalid workspace/symbol query",
                            ));
                        }
                    },
                    _ => {
                        return Err(error(
                            ErrorCode::InvalidParams,
                            "invalid workspace/symbol request",
                        ));
                    }
                };
                if entries.is_none() {
                    let open_keys: BTreeSet<String> = client
                        .scheduler
                        .buffers
                        .keys()
                        .filter(|k| !super::is_proof_sidecar(k))
                        .cloned()
                        .collect();
                    entries = Some(Arc::new(open_keys));
                }
                (Kind::WorkspaceSymbol { query }, String::new(), 0)
            }
            "textDocument/semanticTokens/full" => {
                let params: SemanticTokensParams =
                    serde_json::from_value(req.params).map_err(|_| {
                        error(
                            ErrorCode::InvalidParams,
                            "invalid semanticTokens/full request",
                        )
                    })?;
                let decoded = super::decoded_path(&params.text_document.uri)
                    .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                let (path, _) = open_document(client, &params.text_document.uri, decoded)
                    .ok_or_else(|| error(ErrorCode::InvalidParams, "document not open"))?;
                (Kind::SemanticTokens { range: None }, path, 0)
            }
            "textDocument/semanticTokens/range" => {
                let params: SemanticTokensRangeParams = serde_json::from_value(req.params)
                    .map_err(|_| {
                        error(
                            ErrorCode::InvalidParams,
                            "invalid semanticTokens/range request",
                        )
                    })?;
                let (path, start, end) =
                    clamped_cursor_range(client, &params.text_document.uri, params.range)
                        .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                (
                    Kind::SemanticTokens {
                        range: Some((start, end)),
                    },
                    path,
                    start,
                )
            }
            "textDocument/references" => {
                let params: ReferenceParams = serde_json::from_value(req.params)
                    .map_err(|_| error(ErrorCode::InvalidParams, "invalid references request"))?;
                let (path, offset) = cursor(client, params.text_document_position)
                    .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                (
                    Kind::References {
                        include_declaration: params.context.include_declaration,
                    },
                    path,
                    offset,
                )
            }
            "textDocument/rename" => {
                let params: RenameParams = serde_json::from_value(req.params)
                    .map_err(|_| error(ErrorCode::InvalidParams, "invalid rename request"))?;
                let (path, offset) = cursor(client, params.text_document_position)
                    .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                (
                    Kind::Rename {
                        new_name: params.new_name,
                    },
                    path,
                    offset,
                )
            }
            "textDocument/codeAction" => {
                let params: CodeActionParams = serde_json::from_value(req.params)
                    .map_err(|_| error(ErrorCode::InvalidParams, "invalid codeAction request"))?;
                let (path, start, end) =
                    cursor_range(client, &params.text_document.uri, params.range)
                        .map_err(|e| error(ErrorCode::InvalidParams, &e))?;
                let diagnostics = Arc::new(client.scheduler.workspace.active_diagnostics(&path));
                let only = params
                    .context
                    .only
                    .map(|kinds| kinds.into_iter().map(|k| k.as_str().to_owned()).collect());
                (
                    Kind::CodeAction {
                        end_offset: end,
                        diagnostics,
                        only,
                    },
                    path,
                    start,
                )
            }
            _ => return Err(error(ErrorCode::MethodNotFound, "unsupported query")),
        };
        let ws = &client.scheduler.workspace;
        if self.0.iter().any(|q| q.id == req.id) {
            return Err(error(ErrorCode::InvalidRequest, "request ID in use"));
        }
        if self.0.len() >= 128 {
            return Err(error(ErrorCode::RequestFailed, "navigation queue full"));
        }
        let q = Arc::new(Query {
            id: req.id,
            kind,
            path,
            offset,
            input: ws.project_snapshot(),
            config: ws.configuration(),
            entries,
            cancel: CancellationToken::new(),
            completion: client.completion,
        });
        self.0.push_back(q.clone());
        Ok(q)
    }

    pub fn cancel(&mut self, note: lsp_server::Notification) -> Option<Response> {
        let id: RequestId = serde_json::from_value(note.params.get("id")?.clone()).ok()?;
        let index = self.0.iter().position(|q| q.id == id)?;
        self.0.remove(index)?.cancel.cancel();
        Some(Response::new_err(
            id,
            ErrorCode::RequestCanceled as i32,
            "request cancelled".into(),
        ))
    }

    pub fn clear(
        &mut self,
        reason: ErrorCode,
        send: &mut super::SendMessage,
    ) -> std::io::Result<()> {
        for q in self.0.drain(..) {
            q.cancel.cancel();
            send(
                Response::new_err(q.id.clone(), reason as i32, "navigation superseded".into())
                    .into(),
            )?;
        }
        Ok(())
    }

    pub fn finish(&mut self, client: &Client, q: &Arc<Query>, answer: Answer) -> Option<Response> {
        // Match by exact request instance so a cancelled request can never alias a reused ID,
        // while allowing ready requests behind an unready shared query to finish immediately.
        let idx = self.0.iter().position(|entry| Arc::ptr_eq(entry, q))?;
        self.0.remove(idx);
        let id = q.id.clone();
        let ws = &client.scheduler.workspace;
        if q.input.revision() != ws.revision() || !Arc::ptr_eq(&q.config, &ws.configuration()) {
            return Some(Response::new_err(
                id,
                ErrorCode::ContentModified as i32,
                "workspace changed".into(),
            ));
        }
        if q.cancel.is_cancelled() || q.config.cancellation.is_cancelled() {
            return Some(Response::new_err(
                id,
                ErrorCode::RequestCanceled as i32,
                "request cancelled".into(),
            ));
        }
        Some(match answer {
            Err(err) => Response::new_err(id, err.code as i32, err.message),
            Ok(None) => Response::new_ok(id, ()),
            Ok(Some(Hit::Completion(result))) => Response::new_ok(id, result.list),
            Ok(Some(Hit::Definition { path, range })) => {
                let uri = resolve_uri(client, &path);
                Response::new_ok(id, uri.map(|uri| Location::new(uri, range)))
            }
            Ok(Some(Hit::Hover { label, range })) => Response::new_ok(
                id,
                json!({
                    "contents":{"kind":"plaintext","value":label},"range":range
                }),
            ),
            Ok(Some(Hit::References(locs))) => {
                let items: Vec<Location> = locs
                    .into_iter()
                    .filter_map(|(path, range)| {
                        resolve_uri(client, &path).map(|uri| Location::new(uri, range))
                    })
                    .collect();
                Response::new_ok(id, items)
            }
            Ok(Some(Hit::PrepareRename { range, placeholder })) => Response::new_ok(
                id,
                json!({
                    "range": range,
                    "placeholder": placeholder,
                }),
            ),
            Ok(Some(Hit::Rename(edits))) => match build_workspace_edit(client, edits) {
                Some(ws_edit) => Response::new_ok(id, ws_edit),
                None => Response::new_err(
                    id,
                    ErrorCode::RequestFailed as i32,
                    "failed to resolve URI for workspace edit".into(),
                ),
            },
            Ok(Some(Hit::CodeActions(actions))) => {
                let items: Vec<serde_json::Value> = actions
                    .into_iter()
                    .filter_map(|action| {
                        let edit = build_workspace_edit(client, action.edits)?;
                        let mut data = json!({
                            "applicability": action.applicability.as_str(),
                        });
                        if !action.diagnostic_code.is_empty() {
                            data["diagnosticCode"] = json!(action.diagnostic_code);
                        }
                        Some(json!({
                            "title": action.title,
                            "kind": action.kind,
                            "isPreferred": action.is_preferred
                                && action.applicability == QuickFixApplicability::MachineApplicable,
                            "edit": edit,
                            "data": data,
                        }))
                    })
                    .collect();
                Response::new_ok(id, items)
            }
            Ok(Some(Hit::SignatureHelp(sh))) => {
                let signatures: Vec<serde_json::Value> = sh
                    .signatures
                    .into_iter()
                    .map(|sig| {
                        let params: Vec<serde_json::Value> = sig
                            .parameters
                            .into_iter()
                            .map(|p| {
                                let label = if client.signature_label_offsets {
                                    json!([p.utf16_start, p.utf16_end])
                                } else {
                                    json!(p.label)
                                };
                                json!({ "label": label })
                            })
                            .collect();
                        json!({
                            "label": sig.label,
                            "parameters": params,
                        })
                    })
                    .collect();
                Response::new_ok(
                    id,
                    json!({
                        "signatures": signatures,
                        "activeSignature": sh.active_signature,
                        "activeParameter": sh.active_parameter,
                    }),
                )
            }
            Ok(Some(Hit::InlayHints(hints))) => {
                let items: Vec<serde_json::Value> = hints
                    .into_iter()
                    .map(|h| {
                        let kind = match h.kind {
                            InlayHintKind::Type => 1u32,
                            InlayHintKind::Parameter => 2u32,
                        };
                        json!({
                            "position": h.position,
                            "label": h.label,
                            "kind": kind,
                            "paddingLeft": h.padding_left,
                            "paddingRight": h.padding_right,
                        })
                    })
                    .collect();
                Response::new_ok(id, items)
            }
            Ok(Some(Hit::DocumentSymbols(syms))) => {
                if client.flat_document_symbols {
                    let mut flat = Vec::new();
                    if let Some(uri) = resolve_uri(client, &q.path) {
                        flatten_document_symbols(&uri, &syms, None, &mut flat);
                    }
                    Response::new_ok(id, flat)
                } else {
                    let items: Vec<serde_json::Value> =
                        syms.iter().map(serialize_document_symbol).collect();
                    Response::new_ok(id, items)
                }
            }
            Ok(Some(Hit::WorkspaceSymbols(syms))) => {
                let items: Vec<serde_json::Value> = syms
                    .into_iter()
                    .filter_map(|sym| {
                        let uri = resolve_uri(client, &sym.path)?;
                        let mut obj = json!({
                            "name": sym.name,
                            "kind": semantic_symbol_lsp_kind(sym.kind),
                            "location": Location::new(uri, sym.range),
                        });
                        if let Some(container) = sym.container {
                            obj["containerName"] = json!(container);
                        }
                        Some(obj)
                    })
                    .collect();
                Response::new_ok(id, items)
            }
            Ok(Some(Hit::SemanticTokens(data))) => Response::new_ok(id, json!({ "data": data })),
        })
    }
}

pub fn selection(doc: &Document, bytes: std::ops::Range<usize>) -> Option<Range> {
    (bytes.start <= bytes.end).then_some(())?;
    Some(range(
        &(doc.position(bytes.start)?..doc.position(bytes.end)?),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use zil_ide::{DiskChange, EditorSession};

    fn request(id: i32, method: &str, uri: &lsp_types::Uri, line: u32, character: u32) -> Request {
        Request::new(
            id.into(),
            format!("textDocument/{method}"),
            json!({
                "textDocument":{"uri":uri}, "position":{ "line":line,"character":character }
            }),
        )
    }

    #[test]
    fn cursor_keeps_the_open_binding_across_uri_spellings() {
        let mut client = Client::default();
        let scheduler = &mut client.scheduler;
        let original = "file:///C:/work/alias%20one.zil".parse().unwrap();
        let alias = "file://localhost/C:/work/%61lias%20one.zil"
            .parse()
            .unwrap();
        let bound =
            super::super::file_path(&"file:///C:/work/target.zil".parse().unwrap()).unwrap();
        scheduler.workspace.open(&bound, 1, "中😀x").unwrap();
        scheduler.edited(bound.clone(), original);
        let query = |uri| Pending::default().start(&client, request(1, "hover", uri, 0, 3));
        let q = query(&alias).unwrap();
        assert_eq!(q.path, bound);
        assert_eq!(q.offset, "中😀".len());
        assert!(query(&"file:///C:/other/alias%20one.zil".parse().unwrap()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_cursor_round_trips_local_and_network_keys_without_disk() {
        let mut client = Client::default();
        for (key, plain, uri) in [
            (
                r"\\?\C:\work\雪 #.zil",
                r"C:\work\雪 #.zil",
                "file:///C:/work/%E9%9B%AA%20%23.zil",
            ),
            (
                r"\\?\UNC\host\share\雪 #.zil",
                r"\\host\share\雪 #.zil",
                "file://host/share/%E9%9B%AA%20%23.zil",
            ),
        ] {
            client.scheduler.workspace.open(key, 1, "😀").unwrap();
            let uri: lsp_types::Uri = uri.parse().unwrap();
            assert_eq!(super::super::client_path(key), plain);
            assert_eq!(disk_uri(key), Some(uri.clone()));
            let q = Pending::default()
                .start(&client, request(1, "definition", &uri, 0, 2))
                .unwrap();
            assert_eq!((q.path.as_str(), q.offset), (key, 4));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_cursor_rejects_ambiguous_case_aliases() {
        let mut client = Client::default();
        let upper = r"\\?\C:\work\Main.zil";
        let lower = r"\\?\C:\work\main.zil";
        let alias = "file:///c%3A/work/MAIN.zil".parse().unwrap();
        let ask =
            |client: &Client, uri| Pending::default().start(client, request(1, "hover", uri, 0, 0));
        for key in [upper, lower] {
            client.scheduler.workspace.open(key, 1, "a").unwrap();
            client.scheduler.edited(key.into(), disk_uri(key).unwrap());
            if key == upper {
                assert_eq!(ask(&client, &alias).unwrap().path, upper);
            }
        }
        assert!(ask(&client, &alias).is_err());
        assert_eq!(ask(&client, &disk_uri(lower).unwrap()).unwrap().path, lower);
    }

    #[test]
    fn utf16_projection_uses_the_report_even_if_disk_has_changed() {
        let dir = std::env::temp_dir().join(format!("zil nav 雪😀 # %-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let path = dir.join("main.zil");
        let path = path.to_str().unwrap();
        let dep = dir.join("model.zil");
        let text = "import model;\r\nfn main() -> i32 { /*中😀*/ model.read() }";
        let model = "/*雪😀*/ pub fn read() -> i32 { 7 }";
        std::fs::write(&dep, model).unwrap();
        let uri = disk_uri(path).unwrap();
        let mut c = Client::default();
        c.scheduler.workspace.open(path, 7, text).unwrap();
        let reply = c
            .scheduler
            .workspace
            .request_project(path)
            .unwrap()
            .run(&mut EditorSession::new());
        let result = reply.report().project().unwrap();
        let src = result.sources.values().find(|s| s.path == dep).unwrap();
        std::fs::write(&dep, "changed").unwrap();
        let mut pending = Pending::default();
        let byte = text.find("read").unwrap();
        let col = text[..byte]
            .split_once('\n')
            .unwrap()
            .1
            .encode_utf16()
            .count() as u32;
        let q = pending
            .start(&c, request(1, "definition", &uri, 1, col))
            .unwrap();
        assert_eq!(q.kind, Kind::Definition);
        assert_eq!(q.offset, byte);
        let start = model.find("read").unwrap();
        let doc = q.input.source_document(src).unwrap();
        let target = Hit::Definition {
            path: src.display_path.clone(),
            range: selection(&doc, start..start + 4).unwrap(),
        };
        let reply = pending.finish(&c, &q, Ok(Some(target))).unwrap();
        let loc: Location = serde_json::from_value(reply.response_result.unwrap()).unwrap();
        assert_eq!(
            super::super::file_path(&loc.uri).unwrap(),
            dep.to_str().unwrap()
        );
        assert_eq!(
            (loc.range.start.character, loc.range.end.character),
            (15, 19)
        );
        assert!(selection(&doc, 3..5).is_none());
        let q = pending
            .start(&c, request(2, "hover", &uri, 1, col))
            .unwrap();
        assert_eq!(q.kind, Kind::Hover);
        let value = pending
            .finish(
                &c,
                &q,
                Ok(Some(Hit::Hover {
                    label: "T<&>".into(),
                    range: selection(
                        &c.scheduler.workspace.snapshot(path).unwrap(),
                        byte..byte + 4,
                    )
                    .unwrap(),
                })),
            )
            .unwrap()
            .response_result
            .unwrap();
        assert_eq!(
            value["contents"],
            json!({"kind":"plaintext","value":"T<&>"})
        );
        assert_eq!(value["range"]["start"]["character"], col);
        assert_eq!(value["range"]["end"]["character"], col + 4);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn queued_queries_share_entry_configuration_and_expire_together() {
        let mut c = Client::default();
        let uri = "file:///C:/work/main.zil".parse().unwrap();
        let path = super::super::file_path(&uri).unwrap();
        c.scheduler
            .workspace
            .open(&path, 1, "fn main() -> i32 { 1 }")
            .unwrap();
        c.scheduler.entries = Some(Arc::new(BTreeSet::from([path.clone()])));
        let mut pending = Pending::default();
        let mut queued = vec![];
        for id in [2, 3] {
            let q = pending.start(&c, request(id, "hover", &uri, 0, 4)).unwrap();
            assert_eq!(q.path, path);
            assert!(Arc::ptr_eq(
                q.entries.as_ref().unwrap(),
                c.scheduler.entries.as_ref().unwrap()
            ));
            assert!(Arc::ptr_eq(
                &q.config,
                &c.scheduler.workspace.configuration()
            ));
            queued.push(q);
        }
        c.scheduler.workspace.configure(CompileOptions::default());
        let mut sent = vec![];
        pending
            .clear(ErrorCode::ContentModified, &mut |m| {
                let lsp_server::Message::Response(r) = m else {
                    panic!("expected response")
                };
                assert_eq!(r.response_result.unwrap_err().code, -32801);
                sent.push(r.id);
                Ok(())
            })
            .unwrap();
        assert_eq!(sent, [2.into(), 3.into()]);
        for q in queued {
            assert!(q.cancel.is_cancelled());
            assert!(pending.finish(&c, &q, Ok(None)).is_none());
        }
    }

    #[test]
    fn cancelled_late_and_reopened_queries_cannot_answer_a_reused_id() {
        let mut c = Client::default();
        let uri = "file:///C:/work/main.zil".parse().unwrap();
        let path = super::super::file_path(&uri).unwrap();
        let mut p = Pending::default();
        c.scheduler.workspace.open(&path, 1, "😀").unwrap();
        let start = |p: &mut Pending, c: &Client| {
            p.start(c, request(11, "hover", &uri, 0, u32::MAX)).unwrap()
        };
        for (line, col) in [(0, 1), (1, 0)] {
            assert_eq!(
                p.start(&c, request(11, "hover", &uri, line, col))
                    .err()
                    .unwrap()
                    .response_result
                    .unwrap_err()
                    .code,
                -32602
            );
        }
        let old = start(&mut p, &c);
        assert_eq!(old.offset, 4);
        assert_eq!(
            p.cancel(lsp_server::Notification::new(
                "$/cancelRequest".into(),
                json!({"id":old.id})
            ))
            .unwrap()
            .response_result
            .unwrap_err()
            .code,
            -32800
        );
        assert!(old.cancel.is_cancelled());
        let new = start(&mut p, &c);
        assert!(p.finish(&c, &old, Ok(None)).is_none());
        assert_eq!(
            p.finish(&c, &new, Ok(None))
                .unwrap()
                .response_result
                .unwrap(),
            serde_json::Value::Null
        );
        for reopen in [false, true] {
            let q = start(&mut p, &c);
            let ws = &mut c.scheduler.workspace;
            if reopen {
                ws.close(&path).unwrap();
                ws.open(&path, 1, "😀").unwrap();
            } else {
                ws.files_changed(&[("model.zil".into(), DiskChange::Present)]);
            }

            assert_eq!(
                p.finish(&c, &q, Ok(None))
                    .unwrap()
                    .response_result
                    .unwrap_err()
                    .code,
                -32801
            );
        }
    }
}
