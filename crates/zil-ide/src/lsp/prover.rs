//! Explicit, cancellable Layer-2 formal verification (`zil prove`) for `zil-lsp`.
//!
//! Runs on a dedicated `zil-prover` worker thread completely isolated from
//! `zil-compiler` and `zil-fast-query` so ordinary editing, diagnostics,
//! hover, definition, completion, references, and rename are NEVER blocked
//! and NEVER invoke formal solvers automatically.

use super::lookup::SharedSnapshots;
use super::protocol::{Client, SendMessage, client_path, disk_uri, file_path};
use lsp_server::{ErrorCode, Notification, Request, RequestId, Response};
use lsp_types::{
    CodeLens, CodeLensParams, Command as LspCommand, Diagnostic, DiagnosticRelatedInformation,
    DiagnosticSeverity, ExecuteCommandParams, Location, NumberOrString, Position, Range, Uri,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::Instant;
use zil_base::{FileId, Fingerprint, ResultCategory, Span};
use zil_driver::{
    CancellationToken, CompileOptions, FailureKind, InputFileState, InputView, ObligationStatus,
    ProveCliOptions, ProveReport, ProveVerdict, SmtSolver, VerificationLevel,
};
use zil_ide::{EditorSession, ProjectSnapshot};

pub struct ProveJob {
    pub task_id: u64,
    pub id: RequestId,
    pub entry_candidates: Vec<String>,
    pub target_path: Option<String>,
    pub revision: u64,
    pub config: Arc<CompileOptions>,
    pub input: ProjectSnapshot,
    pub options: ProveCliOptions,
    pub cancel: CancellationToken,
}

pub struct ProveCompleted {
    pub task_id: u64,
    pub id: RequestId,
    pub entry: String,
    pub revision: u64,
    pub config: Arc<CompileOptions>,
    pub report: ProveReport,
    pub observed: Vec<(PathBuf, Option<Fingerprint>)>,
    pub rejected_reason: Option<String>,
    pub level: VerificationLevel,
    pub solver: SmtSolver,
    pub strict: bool,
    pub elapsed_ms: u64,
    pub cancelled: bool,
}

pub struct ActiveProve {
    pub task_id: u64,
    pub id: RequestId,
    pub cancel: CancellationToken,
}

/// Purely local, zero-solver CodeLens scan for formal verification anchors in `.zil` and `.zilp`.
/// Displays the exact execution scope and omits misleading lenses when a file is unreachable from
/// configured project entries.
pub fn code_lenses(client: &Client, snapshots: &SharedSnapshots, req: Request) -> Response {
    let Ok(params) = serde_json::from_value::<CodeLensParams>(req.params) else {
        return Response::new_err(
            req.id,
            ErrorCode::InvalidParams as i32,
            "invalid codeLens parameters".into(),
        );
    };
    let uri = params.text_document.uri;
    let Ok(path) = file_path(&uri) else {
        return Response::new_ok(req.id, Vec::<CodeLens>::new());
    };
    let comp = companion_zil_path(&path);
    let scope_label = if let Some(entries) = &client.scheduler.entries {
        if entries.contains(&path) {
            let fname = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&path);
            Some(format!("entry: {fname}"))
        } else if entries.contains(&comp) {
            let fname = Path::new(&comp)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&comp);
            Some(format!("entry: {fname}"))
        } else {
            let rev = client.scheduler.workspace.revision();
            let cfg = client.scheduler.workspace.configuration();
            match snapshots.covering_entries(rev, &cfg, entries, &comp) {
                Some(matched) if matched.is_empty() => {
                    return Response::new_ok(req.id, Vec::<CodeLens>::new());
                }
                Some(matched) => {
                    let names: Vec<&str> = matched
                        .iter()
                        .map(|e| {
                            Path::new(e)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(e)
                        })
                        .collect();
                    Some(format!("via {}", names.join(", ")))
                }
                None => Some("project".to_owned()),
            }
        }
    } else {
        let fname = Path::new(&comp)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&comp);
        Some(format!("file: {fname}"))
    };

    let text = match client.scheduler.workspace.snapshot(&path) {
        Ok(doc) => doc.text().to_owned(),
        Err(_) => match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => return Response::new_ok(req.id, Vec::<CodeLens>::new()),
        },
    };
    let lenses = scan_formal_lenses(&text, &uri, scope_label.as_deref());
    Response::new_ok(req.id, lenses)
}

fn scan_formal_lenses(text: &str, uri: &Uri, scope_label: Option<&str>) -> Vec<CodeLens> {
    let mut lenses = Vec::new();
    let mut in_block_comment = false;
    for (line_idx, raw_line) in text.lines().enumerate() {
        let trimmed = strip_leading_block_comments(raw_line, &mut in_block_comment);
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let body = trimmed
            .strip_prefix("pub ")
            .map_or(trimmed, str::trim_start);
        let Some(kind) = match_formal_anchor(body) else {
            continue;
        };
        let after_kw = body[kind.len()..].trim_start();
        let target_name = after_kw
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.')
            .next()
            .filter(|s| !s.is_empty() && *s != "assume");
        let base_title = match target_name {
            Some(name) => format!("Prove {kind} {name}"),
            None => format!("Prove {kind}"),
        };
        let title = match scope_label {
            Some(scope) => format!("{base_title} ({scope})"),
            None => base_title,
        };
        let line_u32 = line_idx as u32;
        lenses.push(CodeLens {
            range: Range::new(Position::new(line_u32, 0), Position::new(line_u32, 0)),
            command: Some(LspCommand {
                title,
                command: "zil.prove".into(),
                arguments: Some(vec![json!({ "uri": uri.as_str() })]),
            }),
            data: None,
        });
    }
    lenses
}

fn match_formal_anchor(s: &str) -> Option<&'static str> {
    for kw in ["#spec", "#inv", "#lemma", "#law", "#protocol", "#proof"] {
        if let Some(rest) = s.strip_prefix(kw)
            && (rest.is_empty()
                || rest.starts_with(char::is_whitespace)
                || rest.starts_with('{')
                || rest.starts_with('('))
        {
            return Some(kw);
        }
    }
    None
}

fn strip_leading_block_comments<'a>(mut line: &'a str, in_block: &mut bool) -> &'a str {
    loop {
        if *in_block {
            if let Some(end) = line.find("*/") {
                line = &line[end + 2..];
                *in_block = false;
                continue;
            }
            return "";
        }
        line = line.trim_start();
        if let Some(rest) = line.strip_prefix("/*") {
            *in_block = true;
            line = rest;
            continue;
        }
        return line;
    }
}

/// Parses either a direct `zil/prove` request or `workspace/executeCommand` (`zil.prove`)
/// into a background [`ProveJob`] with a strictly unique monotonic `task_id`.
pub fn prepare_prove_job(
    client: &Client,
    req: Request,
    task_id: u64,
) -> Result<ProveJob, Response> {
    let raw_params = if req.method == "workspace/executeCommand" {
        let Ok(exec) = serde_json::from_value::<ExecuteCommandParams>(req.params) else {
            return Err(Response::new_err(
                req.id,
                ErrorCode::InvalidParams as i32,
                "invalid executeCommand parameters".into(),
            ));
        };
        exec.arguments.into_iter().next().unwrap_or(Value::Null)
    } else {
        req.params
    };

    let obj = raw_params.as_object();
    let target_uri = obj
        .and_then(|m| {
            m.get("uri")
                .or_else(|| m.get("textDocument").and_then(|d| d.get("uri")))
        })
        .and_then(Value::as_str);

    let target_path = if let Some(raw_uri) = target_uri {
        let Ok(uri) = raw_uri.parse::<Uri>() else {
            return Err(Response::new_err(
                req.id,
                ErrorCode::InvalidParams as i32,
                format!("invalid URI `{raw_uri}`"),
            ));
        };
        match file_path(&uri) {
            Ok(p) => Some(p),
            Err(e) => {
                return Err(Response::new_err(
                    req.id,
                    ErrorCode::InvalidParams as i32,
                    e,
                ));
            }
        }
    } else {
        None
    };

    let level = match obj.and_then(|m| m.get("level")).and_then(Value::as_str) {
        None | Some("smt" | "L3" | "l3" | "L3-smt" | "L3-SMT") => VerificationLevel::Smt,
        Some("runtime" | "L1" | "l1" | "L1-runtime") => VerificationLevel::Runtime,
        Some("bounded" | "L2" | "l2" | "L2-bounded" | "L2-Bounded") => VerificationLevel::Bounded,
        Some("lean" | "L4" | "l4" | "L4-lean" | "L4-Lean") => VerificationLevel::Lean,
        Some(other) => {
            return Err(Response::new_err(
                req.id,
                ErrorCode::InvalidParams as i32,
                format!("unsupported prove level `{other}`"),
            ));
        }
    };

    let solver = match obj.and_then(|m| m.get("solver")).and_then(Value::as_str) {
        None | Some("z3" | "Z3") => SmtSolver::Z3,
        Some("cvc5" | "CVC5") => SmtSolver::Cvc5,
        Some(other) => {
            return Err(Response::new_err(
                req.id,
                ErrorCode::InvalidParams as i32,
                format!("unsupported SMT solver `{other}`"),
            ));
        }
    };

    let strict = obj
        .and_then(|m| m.get("strict"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let lean_bin_override = obj
        .and_then(|m| m.get("leanBin"))
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let export_lean_dir = obj
        .and_then(|m| m.get("exportLeanDir"))
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| {
            (level == VerificationLevel::Lean)
                .then(|| std::env::temp_dir().join(format!("zil-lsp-lean-{}", std::process::id())))
        });

    let entry_candidates = resolve_entry_candidates(client, target_path.as_deref());
    if entry_candidates.is_empty() {
        return Err(Response::new_err(
            req.id,
            ErrorCode::InvalidParams as i32,
            "no ZIL entry file available for formal verification".into(),
        ));
    }

    let cancel = CancellationToken::new();
    let config = client.scheduler.workspace.configuration();
    let mut options = ProveCliOptions {
        compile: CompileOptions {
            cancellation: cancel.clone(),
            ..(*config).clone()
        },
        ..ProveCliOptions::default()
    };
    options.prove.level = level;
    options.prove.solver = solver;
    options.prove.strict = strict;
    options.prove.export_lean_dir = export_lean_dir;
    options.prove.lean_bin_override = lean_bin_override;
    options.prove.cancel = Some(cancel.clone());

    Ok(ProveJob {
        task_id,
        id: req.id,
        entry_candidates,
        target_path,
        revision: client.scheduler.workspace.revision(),
        config,
        input: client.scheduler.workspace.project_snapshot(),
        options,
        cancel,
    })
}

fn companion_zil_path(path: &str) -> String {
    if let Some(stem) = path.strip_suffix(".zilp") {
        format!("{stem}.zil")
    } else {
        path.to_owned()
    }
}

fn companion_zilp_path(path: &Path) -> Option<PathBuf> {
    if path.extension().and_then(|e| e.to_str()) == Some("zil") {
        Some(path.with_extension("zilp"))
    } else {
        None
    }
}

fn resolve_entry_candidates(client: &Client, target_path: Option<&str>) -> Vec<String> {
    let companion = target_path.map(companion_zil_path);
    if let Some(entries) = &client.scheduler.entries {
        if let Some(target) = target_path
            && entries.contains(target)
        {
            return vec![target.to_owned()];
        }
        if let Some(comp) = companion.as_deref()
            && entries.contains(comp)
        {
            return vec![comp.to_owned()];
        }
        return entries.iter().cloned().collect();
    }
    if let Some(comp) = companion {
        return vec![comp];
    }
    client
        .scheduler
        .buffers
        .keys()
        .next()
        .cloned()
        .into_iter()
        .collect()
}

fn collect_observed_proof_inputs(
    report: &ProveReport,
    input: &ProjectSnapshot,
    max_source_bytes: usize,
) -> Vec<(PathBuf, Option<Fingerprint>)> {
    let view = input.view();
    let mut paths: BTreeSet<PathBuf> = BTreeSet::new();
    for src in report.sources.values() {
        if src.logical_path.starts_with("std.") {
            continue;
        }
        let norm = zil_driver::normalize_input_path(&src.path);
        if let Some(sidecar) = companion_zilp_path(&norm) {
            paths.insert(sidecar);
        }
        paths.insert(norm);
    }
    for sidecar in &report.sidecar_files {
        paths.insert(zil_driver::normalize_input_path(sidecar));
    }
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let fp = match view.file_state(&p) {
            InputFileState::Overlay | InputFileState::Disk => view
                .read_file(&p, max_source_bytes)
                .ok()
                .map(|src| Fingerprint::of(src.text.as_bytes())),
            InputFileState::Missing => None,
        };
        out.push((p, fp));
    }
    out
}

pub fn spawn_prover_worker(
    event_tx: SyncSender<super::Event>,
    trace: bool,
) -> io::Result<(mpsc::Sender<ProveJob>, thread::JoinHandle<()>)> {
    let (prove_tx, prove_rx) = mpsc::channel::<ProveJob>();
    let handle = thread::Builder::new()
        .name("zil-prover".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let mut session = EditorSession::new();
            for job in prove_rx {
                let start = Instant::now();
                let level = job.options.prove.level;
                let solver = job.options.prove.solver;
                let strict = job.options.prove.strict;
                let target_match = job.target_path.as_deref().map(companion_zil_path);
                let mut chosen_entry = job.entry_candidates[0].clone();

                let empty_report = |status: ResultCategory| ProveReport {
                    proved: None,
                    diagnostics: Vec::new(),
                    phase: zil_base::Phase::Driver,
                    status,
                    seconds: start.elapsed().as_secs_f64(),
                    sidecar_files: Vec::new(),
                    sources: BTreeMap::new(),
                    verification_runs: 0,
                    prover_calls: 0,
                    external_solver_invocations: 0,
                };

                if job.cancel.is_cancelled() {
                    let completed = ProveCompleted {
                        task_id: job.task_id,
                        id: job.id,
                        entry: chosen_entry,
                        revision: job.revision,
                        config: job.config,
                        report: empty_report(ResultCategory::Cancelled),
                        observed: Vec::new(),
                        rejected_reason: None,
                        level,
                        solver,
                        strict,
                        elapsed_ms: 0,
                        cancelled: true,
                    };
                    if event_tx
                        .send(super::Event::ProveDone(Box::new(completed)))
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }

                let covering_entries: Vec<String> = match target_match.as_deref() {
                    None => vec![job.entry_candidates[0].clone()],
                    Some(comp) => {
                        let comp_path = Path::new(comp);
                        job.entry_candidates
                            .iter()
                            .filter(|cand| {
                                !job.cancel.is_cancelled()
                                    && session.entry_covers_target(
                                        Path::new(cand.as_str()),
                                        &job.input,
                                        &job.options.compile,
                                        comp_path,
                                    )
                            })
                            .cloned()
                            .collect()
                    }
                };

                if job.cancel.is_cancelled() {
                    let completed = ProveCompleted {
                        task_id: job.task_id,
                        id: job.id,
                        entry: chosen_entry,
                        revision: job.revision,
                        config: job.config,
                        report: empty_report(ResultCategory::Cancelled),
                        observed: Vec::new(),
                        rejected_reason: None,
                        level,
                        solver,
                        strict,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        cancelled: true,
                    };
                    if event_tx
                        .send(super::Event::ProveDone(Box::new(completed)))
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }

                if covering_entries.is_empty() {
                    let target_disp = job
                        .target_path
                        .as_deref()
                        .map(|p| client_path(p).into_owned())
                        .unwrap_or_else(|| "<unknown>".to_owned());
                    let completed = ProveCompleted {
                        task_id: job.task_id,
                        id: job.id,
                        entry: chosen_entry,
                        revision: job.revision,
                        config: job.config,
                        report: empty_report(ResultCategory::SafeReject),
                        observed: Vec::new(),
                        rejected_reason: Some(format!(
                            "cannot prove `{target_disp}`: file is not reachable from any configured project entry"
                        )),
                        level,
                        solver,
                        strict,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        cancelled: false,
                    };
                    if event_tx
                        .send(super::Event::ProveDone(Box::new(completed)))
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }

                let mut chosen_report: Option<ProveReport> = None;
                let mut observed_all: BTreeMap<PathBuf, Option<Fingerprint>> = BTreeMap::new();
                let max_bytes = job.options.compile.limits.max_source_bytes;

                for candidate in &covering_entries {
                    if job.cancel.is_cancelled() {
                        break;
                    }
                    let rep = session.prove_project(Path::new(candidate), &job.input, &job.options);
                    for (p, fp) in collect_observed_proof_inputs(&rep, &job.input, max_bytes) {
                        observed_all.insert(p, fp);
                    }
                    let replace = match &chosen_report {
                        None => true,
                        Some(prev) => verdict_severity(&rep) > verdict_severity(prev),
                    };
                    if replace {
                        chosen_entry = candidate.clone();
                        chosen_report = Some(rep);
                    }
                }

                let report =
                    chosen_report.unwrap_or_else(|| empty_report(ResultCategory::Cancelled));
                let rejected_reason = if !job.cancel.is_cancelled()
                    && report.status != ResultCategory::Cancelled
                    && let (Some(raw), Some(comp)) =
                        (job.target_path.as_deref(), target_match.as_deref())
                {
                    let norm_raw = zil_driver::normalize_input_path(Path::new(raw));
                    let norm_comp = zil_driver::normalize_input_path(Path::new(comp));
                    let covered = report.sources.values().any(|s| {
                        let p = zil_driver::normalize_input_path(&s.path);
                        p == norm_raw || p == norm_comp
                    }) || report
                        .sidecar_files
                        .iter()
                        .any(|p| zil_driver::normalize_input_path(p) == norm_raw);
                    if !covered && report.proved.is_some() {
                        Some(format!(
                            "refusing proof attribution: `{}` was not loaded by entry `{}`",
                            client_path(raw),
                            client_path(&chosen_entry)
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let cancelled =
                    job.cancel.is_cancelled() || report.status == ResultCategory::Cancelled;
                let elapsed_ms = start.elapsed().as_millis() as u64;
                if trace {
                    eprintln!(
                        "{}",
                        json!({
                            "event": "prove",
                            "taskId": job.task_id,
                            "entry": client_path(&chosen_entry),
                            "revision": job.revision,
                            "level": level.as_str(),
                            "solver": solver.binary(),
                            "strict": strict,
                            "verdict": report.verdict().map(|v| v.as_str()),
                            "status": report.status.as_str(),
                            "rejected": rejected_reason.is_some(),
                            "cancelled": cancelled,
                            "proverCalls": report.prover_calls,
                            "externalSolvers": report.external_solver_invocations,
                            "elapsedMs": elapsed_ms,
                        })
                    );
                }
                let completed = ProveCompleted {
                    task_id: job.task_id,
                    id: job.id,
                    entry: chosen_entry,
                    revision: job.revision,
                    config: job.config,
                    report,
                    observed: observed_all.into_iter().collect(),
                    rejected_reason,
                    level,
                    solver,
                    strict,
                    elapsed_ms,
                    cancelled,
                };
                if event_tx
                    .send(super::Event::ProveDone(Box::new(completed)))
                    .is_err()
                {
                    return;
                }
            }
        })?;
    Ok((prove_tx, handle))
}

fn verdict_severity(rep: &ProveReport) -> u8 {
    match rep.verdict() {
        Some(ProveVerdict::Failed) => 5,
        None if rep.status != ResultCategory::Cancelled => 4,
        Some(ProveVerdict::Incomplete) => 3,
        Some(ProveVerdict::BoundedPass) => 2,
        Some(ProveVerdict::Proved) => 1,
        Some(ProveVerdict::Cancelled) | None => 0,
    }
}

pub fn finish_prove(
    client: &mut Client,
    active: &mut Option<ActiveProve>,
    completed: ProveCompleted,
    send: &mut SendMessage,
) -> io::Result<()> {
    let is_current_task = active
        .as_ref()
        .is_some_and(|a| a.task_id == completed.task_id);
    if !is_current_task {
        return Ok(());
    }
    *active = None;

    let cur_rev = client.scheduler.workspace.revision();
    let cur_cfg = client.scheduler.workspace.configuration();
    if completed.cancelled
        || completed.revision != cur_rev
        || !Arc::ptr_eq(&completed.config, &cur_cfg)
    {
        send(
            Response::new_err(
                completed.id,
                ErrorCode::RequestCanceled as i32,
                "formal verification cancelled".into(),
            )
            .into(),
        )?;
        return Ok(());
    }

    if let Some(reason) = completed.rejected_reason {
        let _ = client.clear_proof_diagnostics(send)?;
        send(
            Notification::new(
                "zil/proofStatus".into(),
                json!({
                    "status": "Rejected",
                    "reason": reason,
                    "revision": completed.revision,
                }),
            )
            .into(),
        )?;
        send(Response::new_err(completed.id, ErrorCode::InvalidParams as i32, reason).into())?;
        return Ok(());
    }

    let (payload, diags_by_file) = build_prove_output(client, &completed);
    client.publish_proof_diagnostics(
        completed.revision,
        diags_by_file,
        completed.observed,
        send,
    )?;
    send(Notification::new("zil/proofStatus".into(), payload.clone()).into())?;
    send(Response::new_ok(completed.id, payload).into())?;
    Ok(())
}

pub fn invalidate_proofs_with_reason(
    client: &mut Client,
    active: &mut Option<ActiveProve>,
    reason: &str,
    send: &mut SendMessage,
) -> io::Result<()> {
    let mut invalidated = false;
    if let Some(prev) = active.take() {
        prev.cancel.cancel();
        invalidated = true;
        send(
            Response::new_err(
                prev.id,
                ErrorCode::RequestCanceled as i32,
                "formal verification cancelled due to document change".into(),
            )
            .into(),
        )?;
    }
    if client.clear_proof_diagnostics(send)? {
        invalidated = true;
    }
    if invalidated {
        send(
            Notification::new(
                "zil/proofStatus".into(),
                json!({
                    "status": "Invalidated",
                    "reason": reason,
                    "revision": client.scheduler.workspace.revision(),
                }),
            )
            .into(),
        )?;
    }
    Ok(())
}

pub fn cancel_active_prove(
    active: &mut Option<ActiveProve>,
    send: &mut SendMessage,
) -> io::Result<bool> {
    if let Some(prev) = active.take() {
        prev.cancel.cancel();
        send(
            Response::new_err(
                prev.id,
                ErrorCode::RequestCanceled as i32,
                "formal verification cancelled".into(),
            )
            .into(),
        )?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn build_prove_output(
    client: &Client,
    completed: &ProveCompleted,
) -> (Value, BTreeMap<String, Vec<Diagnostic>>) {
    let report = &completed.report;
    let entry_uri = client
        .resolve_uri(&completed.entry)
        .map(|u| u.to_string())
        .unwrap_or_else(|| completed.entry.clone());
    let sidecar_uris: Vec<String> = report
        .sidecar_files
        .iter()
        .map(|p| {
            let s = p.to_string_lossy();
            client
                .resolve_uri(&s)
                .map(|u| u.to_string())
                .unwrap_or_else(|| s.into_owned())
        })
        .collect();

    let mut line_tables: HashMap<FileId, LineTable> = HashMap::new();
    for (&fid, src) in &report.sources {
        line_tables.insert(fid, LineTable::new(&src.text));
    }

    let locate = |span: Option<Span>| -> Option<(String, Uri, Range)> {
        let sp = span?;
        let src = report.sources.get(&sp.file)?;
        let path_str = src.path.to_string_lossy().into_owned();
        let uri = client
            .resolve_uri(&path_str)
            .or_else(|| disk_uri(&path_str))?;
        let table = line_tables.get(&sp.file)?;
        let range = table.span_to_range(sp.start, sp.end)?;
        Some((path_str, uri, range))
    };

    let mut diags_by_file: BTreeMap<String, Vec<Diagnostic>> = BTreeMap::new();
    let mut obligations_json = Vec::new();
    let mut failures_json = Vec::new();
    let mut axioms_json = Vec::new();
    let mut stability_json = Vec::new();
    let mut backend_trust = String::new();

    if let Some(proved) = &report.proved {
        let ledger = &proved.trust_ledger;
        backend_trust = ledger.compiler_backend_trust.clone();

        for ax in &ledger.axioms {
            axioms_json.push(json!({
                "name": ax.name,
                "reason": ax.reason,
                "module": ax.module,
            }));
        }
        for st in &ledger.stability_assumptions {
            stability_json.push(json!({
                "function": st.function,
                "scope": st.scope,
                "source": st.source,
            }));
        }

        for ob in &ledger.obligations {
            let clause_loc = locate(ledger.clause_span(&ob.name));
            let prog_loc = locate(ledger.program_point_span(&ob.name));
            obligations_json.push(json!({
                "name": ob.name,
                "phase": ob.phase,
                "status": ob.status.as_str(),
                "detail": ob.detail,
                "counterexample": ob.counterexample,
                "clauseLocation": clause_loc.as_ref().map(|(_, u, r)| json!({"uri": u.as_str(), "range": r})),
                "programLocation": prog_loc.as_ref().map(|(_, u, r)| json!({"uri": u.as_str(), "range": r})),
            }));

            let incomplete_under_mode = match ob.status {
                ObligationStatus::Truncated
                | ObligationStatus::Unknown
                | ObligationStatus::Timeout
                | ObligationStatus::ToolUnavailable
                | ObligationStatus::Unsupported
                | ObligationStatus::Unproved => true,
                ObligationStatus::ProvedSmtTrusted if completed.strict => true,
                ObligationStatus::BoundedOnly
                    if completed.strict || completed.level >= VerificationLevel::Smt =>
                {
                    true
                }
                _ => false,
            };

            if incomplete_under_mode {
                let (primary_path, primary_range, related) =
                    pick_primary_and_related(&completed.entry, &clause_loc, &prog_loc, &ob.name);
                let code = match ob.status {
                    ObligationStatus::Timeout => "W-PROVE-TIMEOUT",
                    ObligationStatus::ToolUnavailable => "W-PROVE-TOOL-UNAVAILABLE",
                    _ => "W-PROVE-INCOMPLETE",
                };
                let msg = format!(
                    "[{} | {}] {} ({}): {}",
                    completed.level.as_str(),
                    ob.status.as_str(),
                    ob.name,
                    ob.phase,
                    ob.detail
                );
                diags_by_file
                    .entry(primary_path)
                    .or_default()
                    .push(Diagnostic {
                        range: primary_range,
                        severity: Some(DiagnosticSeverity::WARNING),
                        code: Some(NumberOrString::String(code.into())),
                        source: Some("zil-prove".into()),
                        message: msg,
                        related_information: (!related.is_empty()).then_some(related),
                        ..Diagnostic::default()
                    });
            }
        }

        for f in &ledger.failures {
            let clause_loc = locate(ledger.clause_span(&f.obligation));
            let prog_loc = locate(ledger.program_point_span(&f.obligation));
            failures_json.push(json!({
                "obligation": f.obligation,
                "owner": f.owner,
                "clause": f.clause,
                "pathId": f.path_id,
                "phase": f.phase,
                "kind": f.kind.as_str(),
                "reason": f.reason,
                "counterexample": f.counterexample,
                "clauseLocation": clause_loc.as_ref().map(|(_, u, r)| json!({"uri": u.as_str(), "range": r})),
                "programLocation": prog_loc.as_ref().map(|(_, u, r)| json!({"uri": u.as_str(), "range": r})),
            }));

            let (primary_path, primary_range, related) =
                pick_primary_and_related(&completed.entry, &clause_loc, &prog_loc, &f.obligation);
            let code = match f.kind {
                FailureKind::ToolUnavailable => "E-PROVE-TOOL-UNAVAILABLE",
                FailureKind::SolverError => "E-PROVE-SOLVER",
                FailureKind::ProofCheckRejected => "E-PROVE-PROOF-REJECTED",
                FailureKind::SpecOrInputError => "E-PROVE-SPEC",
                FailureKind::TruncatedOrUnknown => "E-PROVE-INCOMPLETE",
                FailureKind::Counterexample
                | FailureKind::KernelViolation
                | FailureKind::ContractViolation
                | FailureKind::VacuousPremise => "E-PROVE-FAILED",
            };
            let mut msg = format!(
                "[{} | {}] {} ({}): {}",
                completed.level.as_str(),
                f.kind.as_str(),
                f.obligation,
                f.phase,
                f.reason
            );
            if let Some(ce) = &f.counterexample {
                msg.push_str("\ncounterexample: ");
                msg.push_str(ce);
            }
            diags_by_file
                .entry(primary_path)
                .or_default()
                .push(Diagnostic {
                    range: primary_range,
                    severity: Some(DiagnosticSeverity::ERROR),
                    code: Some(NumberOrString::String(code.into())),
                    source: Some("zil-prove".into()),
                    message: msg,
                    related_information: (!related.is_empty()).then_some(related),
                    ..Diagnostic::default()
                });
        }
    }

    let verdict = report.verdict();
    let status_str = match verdict {
        Some(ProveVerdict::Proved) => "Proved",
        Some(ProveVerdict::BoundedPass) => "BoundedPass",
        Some(ProveVerdict::Incomplete) => "Incomplete",
        Some(ProveVerdict::Failed) => "Failed",
        Some(ProveVerdict::Cancelled) => "Cancelled",
        None if report.status == ResultCategory::Cancelled => "Cancelled",
        None => "Error",
    };

    let compiler_diags_json: Vec<Value> = report
        .diagnostics
        .iter()
        .map(|d| {
            json!({
                "code": d.code,
                "phase": d.phase.as_str(),
                "category": d.category.as_str(),
                "message": d.message,
            })
        })
        .collect();

    let payload = json!({
        "status": status_str,
        "verdict": verdict.map(|v| v.as_str()),
        "entry": entry_uri,
        "level": completed.level.as_str(),
        "strict": completed.strict,
        "solver": completed.solver.binary(),
        "revision": completed.revision,
        "proverCalls": report.prover_calls,
        "externalSolvers": report.external_solver_invocations,
        "elapsedMs": completed.elapsed_ms,
        "sidecarFiles": sidecar_uris,
        "obligations": obligations_json,
        "failures": failures_json,
        "axioms": axioms_json,
        "stabilityAssumptions": stability_json,
        "compilerBackendTrust": backend_trust,
        "diagnostics": compiler_diags_json,
    });

    (payload, diags_by_file)
}

fn pick_primary_and_related(
    fallback_entry: &str,
    clause_loc: &Option<(String, Uri, Range)>,
    prog_loc: &Option<(String, Uri, Range)>,
    obligation: &str,
) -> (String, Range, Vec<DiagnosticRelatedInformation>) {
    let mut related = Vec::new();
    match (clause_loc, prog_loc) {
        (Some((c_path, _, c_range)), Some((p_path, p_uri, p_range))) => {
            if c_path != p_path || c_range != p_range {
                related.push(DiagnosticRelatedInformation {
                    location: Location::new(p_uri.clone(), *p_range),
                    message: format!("program point checked for `{obligation}`"),
                });
            }
            (c_path.clone(), *c_range, related)
        }
        (Some((c_path, _, c_range)), None) => (c_path.clone(), *c_range, related),
        (None, Some((p_path, _, p_range))) => (p_path.clone(), *p_range, related),
        (None, None) => (
            fallback_entry.to_owned(),
            Range::new(Position::new(0, 0), Position::new(0, 0)),
            related,
        ),
    }
}

struct LineTable<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> LineTable<'a> {
    fn new(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let mut starts = vec![0usize];
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
                starts.push(i + 1);
            }
        }
        Self { text, starts }
    }

    fn offset_to_pos(&self, mut byte: usize) -> Option<Position> {
        byte = byte.min(self.text.len());
        while byte > 0 && !self.text.is_char_boundary(byte) {
            byte -= 1;
        }
        let line_idx = self
            .starts
            .partition_point(|&s| s <= byte)
            .saturating_sub(1);
        let line_start = *self.starts.get(line_idx)?;
        let line_end = self
            .starts
            .get(line_idx + 1)
            .copied()
            .unwrap_or(self.text.len());
        let line_text = self.text[line_start..line_end].trim_end_matches(['\r', '\n']);
        let rel = byte.saturating_sub(line_start).min(line_text.len());
        let character = line_text[..rel].encode_utf16().count() as u32;
        Some(Position::new(line_idx as u32, character))
    }

    fn span_to_range(&self, start: usize, end: usize) -> Option<Range> {
        let s = self.offset_to_pos(start)?;
        let e = self.offset_to_pos(end.max(start))?;
        Some(Range::new(s, e))
    }
}

pub fn handles_execute_command(req: &Request) -> Option<&'static str> {
    if req.method != "workspace/executeCommand" {
        return None;
    }
    let cmd = req.params.get("command").and_then(Value::as_str)?;
    match cmd {
        "zil.prove" => Some("zil.prove"),
        "zil.cancelProve" => Some("zil.cancelProve"),
        _ => None,
    }
}
