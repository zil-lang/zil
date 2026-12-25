//! Layer-2 Formal Verification Driver (`zil prove`).
//!
//! Built directly on top of the shared Layer-1 [`VerifiedProgram`] snapshot:
//! - Ordinary compilation (`zil check`, `zil build`, `zil run`, `zil test`) NEVER
//!   reads `.zilp` sidecars and NEVER invokes `zil-prove`.
//! - `prove_path` / `prove_source` obtain a genuine [`VerifiedProgram`] through
//!   [`CompilationSession::prepare_verified`] (`retain_sources = true`) with zero
//!   duplicated frontend or checker passes.
//! - `prove_verified` consumes an already-prepared [`VerifiedProgram`], loads
//!   per-module sibling `.zilp` sidecars, enforces per-module orphan and sidecar
//!   rules, and passes strictly grouped per-module inputs to `zil_prove::prove_program`
//!   without ever flattening ASTs or source text across modules.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use zil_base::{Diagnostic, FileId, ModuleId, Phase, ResultCategory, SourceUnit};
use zil_prove::{ProveModuleInput, ProveOptions, ProvedModule, prove_program};
use zil_syntax::ast::FormalItem;
use zil_syntax::formal::parse_zilp_source;

use crate::{CompilationSession, CompileOptions, FrontendResult, Stage, VerifiedProgram};

#[derive(Clone, Debug, Default)]
pub struct ProveCliOptions {
    pub prove: ProveOptions,
    pub compile: CompileOptions,
}

#[derive(Clone, Debug)]
pub struct ProveReport {
    pub proved: Option<ProvedModule>,
    pub diagnostics: Vec<Diagnostic>,
    pub phase: Phase,
    pub status: ResultCategory,
    pub seconds: f64,
    pub sidecar_files: Vec<PathBuf>,
}

impl ProveReport {
    pub fn verdict(&self) -> Option<zil_prove::ProveVerdict> {
        self.proved.as_ref().map(ProvedModule::verdict)
    }

    pub fn is_proved(&self) -> bool {
        self.status == ResultCategory::Success
            && self.proved.as_ref().is_some_and(ProvedModule::is_proved)
    }
}

/// Runs Layer-1 safety verification (via the shared [`CompilationSession`] frontend)
/// followed by Layer-2 formal verification (`zil prove`) on a filesystem `.zil`
/// entrypoint, loading transitive imports and per-module sibling `.zilp` sidecars.
pub fn prove_path(path: &Path, options: &ProveCliOptions) -> ProveReport {
    let start = Instant::now();
    let mut compile_opts = options.compile.clone();
    compile_opts.stop_after = Stage::Verify;
    let mod_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main")
        .to_owned();
    let mut session = CompilationSession::new();
    match session.prepare_verified_path(path, &compile_opts, true) {
        FrontendResult::Stopped(report) => ProveReport {
            proved: None,
            diagnostics: report.diagnostics,
            phase: report.phase,
            status: report.status,
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files: Vec::new(),
        },
        FrontendResult::Ready { program, .. } => {
            let mut res = prove_verified(&mod_name, &program, None, &options.prove);
            res.seconds = start.elapsed().as_secs_f64();
            res
        }
    }
}

/// Runs Layer-1 safety verification followed by Layer-2 formal verification on an
/// in-memory `.zil` source string plus optional inline `.zilp` sidecar text.
pub fn prove_source(
    module_name: &str,
    source_text: &str,
    sidecar_text: Option<&str>,
    options: &ProveCliOptions,
) -> ProveReport {
    let start = Instant::now();
    let mut compile_opts = options.compile.clone();
    compile_opts.stop_after = Stage::Verify;
    let unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        format!("{module_name}.zil"),
        source_text.to_owned(),
    );
    let mut session = CompilationSession::new();
    match session.prepare_verified_source_with_observer(&unit, &compile_opts, true, &mut |_| {}) {
        FrontendResult::Stopped(report) => ProveReport {
            proved: None,
            diagnostics: report.diagnostics,
            phase: report.phase,
            status: report.status,
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files: Vec::new(),
        },
        FrontendResult::Ready { program, .. } => {
            let mut res = prove_verified(module_name, &program, sidecar_text, &options.prove);
            res.seconds = start.elapsed().as_secs_f64();
            res
        }
    }
}

/// Runs Layer-2 formal verification directly on an already-prepared Layer-1
/// [`VerifiedProgram`] (built with `retain_sources = true`), avoiding any duplicate
/// parse, typecheck, solve, or safety-check work.
pub fn prove_verified(
    module_name: &str,
    program: &VerifiedProgram,
    inline_sidecar: Option<&str>,
    options: &ProveOptions,
) -> ProveReport {
    let start = Instant::now();
    let Some(sources) = program.sources() else {
        return ProveReport {
            proved: None,
            diagnostics: vec![Diagnostic::error(
                Phase::Driver,
                "E-PROVE-NO-SOURCES",
                None,
                "prove_verified requires a VerifiedProgram prepared with retain_sources = true",
            )],
            phase: Phase::Driver,
            status: ResultCategory::SafeReject,
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files: Vec::new(),
        };
    };

    let user_modules: Vec<_> = sources
        .modules()
        .iter()
        .filter(|m| m.logical_path.is_empty() || !m.logical_path.starts_with("std."))
        .collect();

    let mut sidecar_files: Vec<PathBuf> = Vec::new();
    let mut per_mod_sidecars: Vec<Vec<FormalItem>> = vec![Vec::new(); user_modules.len()];
    let mut sidecar_errors: Vec<Diagnostic> = Vec::new();

    for (idx, m) in user_modules.iter().enumerate() {
        let mod_label = if m.logical_path.is_empty() {
            module_name
        } else {
            m.logical_path.as_str()
        };

        if m.logical_path.is_empty()
            && let Some(text) = inline_sidecar
        {
            let sidecar_unit = SourceUnit::new(
                FileId(9_999),
                m.module_id,
                format!("{module_name}.zilp"),
                text.to_owned(),
            );
            match parse_zilp_source(&sidecar_unit) {
                Ok(items) => {
                    if let Err(errs) =
                        zil_prove::lower_spec_module_with_source(mod_label, &m.ast, &m.text, &items)
                    {
                        for e in errs {
                            sidecar_errors.push(Diagnostic::error(
                                Phase::Verify,
                                "E-PROVE-SIDECAR",
                                e.span,
                                e.message,
                            ));
                        }
                    } else {
                        per_mod_sidecars[idx].extend(items);
                    }
                }
                Err(diags) => sidecar_errors.extend(diags),
            }
        }

        if let Some(fs_path) = m.fs_path.as_deref() {
            let sidecar_path = fs_path.with_extension("zilp");
            if sidecar_path.is_file() {
                match fs::read_to_string(&sidecar_path) {
                    Ok(text) => {
                        let sidecar_unit = SourceUnit::new(
                            FileId(10_000 + idx as u32),
                            m.module_id,
                            sidecar_path.display().to_string(),
                            text,
                        );
                        match parse_zilp_source(&sidecar_unit) {
                            Ok(items) => {
                                if let Err(errs) = zil_prove::lower_spec_module_with_source(
                                    mod_label, &m.ast, &m.text, &items,
                                ) {
                                    for e in errs {
                                        sidecar_errors.push(Diagnostic::error(
                                            Phase::Verify,
                                            "E-PROVE-SIDECAR",
                                            e.span,
                                            format!("{}: {}", sidecar_path.display(), e.message),
                                        ));
                                    }
                                } else {
                                    sidecar_files.push(sidecar_path);
                                    per_mod_sidecars[idx].extend(items);
                                }
                            }
                            Err(diags) => sidecar_errors.extend(diags),
                        }
                    }
                    Err(err) => {
                        sidecar_errors.push(Diagnostic::error(
                            Phase::Driver,
                            "E-PROVE-SIDECAR-IO",
                            None,
                            format!("cannot read {}: {err}", sidecar_path.display()),
                        ));
                    }
                }
            }
        }
    }

    if !sidecar_errors.is_empty() {
        return ProveReport {
            proved: None,
            phase: Phase::Verify,
            status: ResultCategory::SafeReject,
            diagnostics: sidecar_errors,
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files,
        };
    }

    let prove_inputs: Vec<ProveModuleInput<'_>> = user_modules
        .iter()
        .enumerate()
        .map(|(idx, m)| ProveModuleInput {
            logical_path: m.logical_path.as_str(),
            ast: &m.ast,
            raw_source: m.text.as_str(),
            sidecar_items: &per_mod_sidecars[idx],
        })
        .collect();

    let proved = prove_program(
        module_name,
        program.verified_module(),
        &prove_inputs,
        options,
    );
    let status = match proved.verdict() {
        zil_prove::ProveVerdict::Proved | zil_prove::ProveVerdict::BoundedPass => {
            ResultCategory::Success
        }
        zil_prove::ProveVerdict::Incomplete | zil_prove::ProveVerdict::Failed => {
            ResultCategory::SafeReject
        }
    };

    ProveReport {
        proved: Some(proved),
        diagnostics: Vec::new(),
        phase: Phase::Verify,
        status,
        seconds: start.elapsed().as_secs_f64(),
        sidecar_files,
    }
}
