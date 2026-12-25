//! Layer-2 Formal Verification Driver (`zil prove`).
//!
//! Completely isolated from normal compilation (`compile_path`, `CompileSession`,
//! `zil check`, `zil build`, `zil run`):
//! - Normal compilation NEVER reads `.zilp` sidecars and NEVER invokes `zil-prove`.
//! - `prove_path` / `prove_source` first runs the complete Layer-1 verified pipeline
//!   (`parse -> ct_original -> typeck -> source-fidelity -> solve -> zil-check`),
//!   obtaining a genuine `zil_check::VerifiedModule`.
//! - It then loads optional sibling `.zilp` proof sidecars, enforces the per-module
//!   orphan rule (`lower_spec_module` per paired file), and runs `zil_prove::prove_module`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use zil_base::{Diagnostic, FileId, ModuleId, Phase, ResultCategory, SourceUnit, Span};
use zil_check::{CheckBudget, check_fidelity_with_modules, check_module};
use zil_prove::{ProveOptions, ProvedModule, prove_module};
use zil_solve::{Budget as SolveBudget, solve_module};
use zil_syntax::ast::{FormalItem, Module};
use zil_syntax::formal::parse_zilp_source;
use zil_syntax::parse_with_limits;
use zil_typeck::{Limits as TypeckLimits, ModuleInput, lower_program};

use crate::{
    CompileOptions, body_pipeline::InterpCtEvaluator, embedded_std_source, highest_category,
    project, read_source_unit,
};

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

struct LoadedProveMod {
    logical_path: String,
    fs_path: Option<PathBuf>,
    text: String,
    ast: Module,
    imports: Vec<(String, zil_check::ct_original::CtOriginalImportTarget)>,
}

/// Runs Layer-1 safety verification followed by Layer-2 formal verification (`zil prove`)
/// on a filesystem `.zil` entrypoint, automatically loading transitive imports and
/// sibling `.zilp` sidecar files for user modules.
pub fn prove_path(path: &Path, options: &ProveCliOptions) -> ProveReport {
    let start = Instant::now();
    let source = match read_source_unit(path, FileId(0), ModuleId(0), &options.compile.limits) {
        Ok(u) => u,
        Err(diag) => {
            return ProveReport {
                proved: None,
                phase: diag.phase,
                status: diag.category,
                diagnostics: vec![diag],
                seconds: start.elapsed().as_secs_f64(),
                sidecar_files: Vec::new(),
            };
        }
    };
    let search_root = path.parent().map(Path::to_path_buf);
    let mod_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main")
        .to_owned();
    prove_loaded(
        &mod_name,
        source,
        search_root.as_deref(),
        None,
        options,
        start,
    )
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
    let unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        format!("{module_name}.zil"),
        source_text.to_owned(),
    );
    prove_loaded(module_name, unit, None, sidecar_text, options, start)
}

fn prove_loaded(
    module_name: &str,
    source: SourceUnit,
    search_root: Option<&Path>,
    inline_sidecar: Option<&str>,
    options: &ProveCliOptions,
    start: Instant,
) -> ProveReport {
    let limits = &options.compile.limits;
    let entry_ast = match parse_with_limits(&source, limits).into_result() {
        Ok(ast) => ast,
        Err(diags) => {
            return ProveReport {
                proved: None,
                phase: Phase::Parse,
                status: highest_category(&diags),
                diagnostics: diags,
                seconds: start.elapsed().as_secs_f64(),
                sidecar_files: Vec::new(),
            };
        }
    };

    let mut loaded: Vec<LoadedProveMod> = vec![LoadedProveMod {
        logical_path: String::new(),
        fs_path: fs::canonicalize(&source.path).ok(),
        text: source.text.clone(),
        ast: entry_ast,
        imports: Vec::new(),
    }];
    let mut by_logical: HashMap<String, ModuleId> = HashMap::new();
    by_logical.insert(String::new(), ModuleId(0));

    let mut frontier = 0usize;
    while frontier < loaded.len() {
        let end = loaded.len();
        for idx in frontier..end {
            let raw_imports: Vec<(Vec<String>, String, Span)> = loaded[idx]
                .ast
                .items
                .iter()
                .filter_map(|item| {
                    if let zil_syntax::ast::ItemKind::Import(imp) = &item.kind {
                        let alias = imp
                            .alias
                            .clone()
                            .or_else(|| imp.path.last().cloned())
                            .unwrap_or_default();
                        Some((imp.path.clone(), alias, item.span))
                    } else {
                        None
                    }
                })
                .collect();

            let mut edges = Vec::with_capacity(raw_imports.len());
            for (imp_path, alias, imp_span) in raw_imports {
                if imp_path.len() == 2 && imp_path[0] == "std" && imp_path[1] == "meta" {
                    edges.push((alias, zil_check::ct_original::CtOriginalImportTarget::Meta));
                    continue;
                }
                if imp_path.len() == 2 && imp_path[0] == "std" && imp_path[1] == "syntax" {
                    edges.push((
                        alias,
                        zil_check::ct_original::CtOriginalImportTarget::Syntax,
                    ));
                    continue;
                }
                let logical = imp_path.join(".");
                if let Some(&mid) = by_logical.get(&logical) {
                    edges.push((
                        alias,
                        zil_check::ct_original::CtOriginalImportTarget::Module(mid),
                    ));
                    continue;
                }

                let next_id = loaded.len() as u32;
                let unit_opt = if imp_path.first().map(String::as_str) == Some("std") {
                    embedded_std_source(&imp_path[1..], &options.compile.target).map(
                        |(virtual_path, text)| {
                            (
                                SourceUnit::new(
                                    FileId(next_id),
                                    ModuleId(next_id),
                                    virtual_path,
                                    text.to_string(),
                                ),
                                None,
                            )
                        },
                    )
                } else if let Some(project) = options.compile.project.as_deref()
                    && let Some(importer_path) = loaded[idx].fs_path.as_deref()
                {
                    match project.resolve(importer_path, &imp_path, imp_span).ok() {
                        Some(mod_file) => match read_source_unit(
                            &mod_file,
                            FileId(next_id),
                            ModuleId(next_id),
                            limits,
                        ) {
                            Ok(u) => Some((u, fs::canonicalize(&mod_file).ok())),
                            Err(diag) => {
                                return ProveReport {
                                    proved: None,
                                    phase: diag.phase,
                                    status: diag.category,
                                    diagnostics: vec![diag],
                                    seconds: start.elapsed().as_secs_f64(),
                                    sidecar_files: Vec::new(),
                                };
                            }
                        },
                        None => None,
                    }
                } else if let Some(root_dir) = search_root {
                    match project::resolve_file_module(root_dir, &imp_path, imp_span).ok() {
                        Some(mod_file) => match read_source_unit(
                            &mod_file,
                            FileId(next_id),
                            ModuleId(next_id),
                            limits,
                        ) {
                            Ok(u) => Some((u, fs::canonicalize(&mod_file).ok())),
                            Err(diag) => {
                                return ProveReport {
                                    proved: None,
                                    phase: diag.phase,
                                    status: diag.category,
                                    diagnostics: vec![diag],
                                    seconds: start.elapsed().as_secs_f64(),
                                    sidecar_files: Vec::new(),
                                };
                            }
                        },
                        None => None,
                    }
                } else {
                    None
                };

                let Some((mod_unit, mod_fs_path)) = unit_opt else {
                    continue;
                };
                let mod_ast = match parse_with_limits(&mod_unit, limits).into_result() {
                    Ok(ast) => ast,
                    Err(diags) => {
                        return ProveReport {
                            proved: None,
                            phase: Phase::Parse,
                            status: highest_category(&diags),
                            diagnostics: diags,
                            seconds: start.elapsed().as_secs_f64(),
                            sidecar_files: Vec::new(),
                        };
                    }
                };
                let mid = ModuleId(next_id);
                by_logical.insert(logical.clone(), mid);
                loaded.push(LoadedProveMod {
                    logical_path: logical,
                    fs_path: mod_fs_path,
                    text: mod_unit.text,
                    ast: mod_ast,
                    imports: Vec::new(),
                });
                edges.push((
                    alias,
                    zil_check::ct_original::CtOriginalImportTarget::Module(mid),
                ));
            }
            loaded[idx].imports = edges;
        }
        frontier = end;
    }

    // 1. Run Layer-1 ct_original, typeck, source-fidelity, solve, and zil-check.
    let ast_pairs: Vec<(&str, &Module)> = loaded
        .iter()
        .map(|m| (m.logical_path.as_str(), &m.ast))
        .collect();
    let ct_import_vecs: Vec<Vec<zil_check::ct_original::CtOriginalImport<'_>>> = loaded
        .iter()
        .map(|m| {
            m.imports
                .iter()
                .map(|(alias, target)| zil_check::ct_original::CtOriginalImport {
                    alias: alias.as_str(),
                    target: *target,
                })
                .collect()
        })
        .collect();
    let ct_mods: Vec<zil_check::ct_original::CtOriginalModule<'_>> = loaded
        .iter()
        .zip(ct_import_vecs.iter())
        .map(|(m, imps)| zil_check::ct_original::CtOriginalModule {
            syntax: &m.ast,
            imports: imps.as_slice(),
        })
        .collect();
    let mut ct_meter =
        zil_check::ct_original::CtVerificationMeter::new(limits.max_analysis_steps as u64);
    if let Err(ct_diags) = zil_check::ct_original::verify_ct_original_definitions(
        &ct_mods,
        &[],
        &options.compile.target,
        limits,
        &mut ct_meter,
    ) {
        return ProveReport {
            proved: None,
            phase: Phase::Ct,
            status: highest_category(&ct_diags),
            diagnostics: ct_diags,
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files: Vec::new(),
        };
    }

    let mod_inputs: Vec<ModuleInput<'_>> = loaded
        .iter()
        .map(|m| ModuleInput {
            path: m.logical_path.clone(),
            ast: &m.ast,
        })
        .collect();
    let mut ct = InterpCtEvaluator;
    let typeck_limits = TypeckLimits {
        instances: limits.max_functions,
        ..TypeckLimits::default()
    };
    let lowered = match lower_program(&mod_inputs, typeck_limits, Some(&mut ct)) {
        Ok(l) => l,
        Err(diags) => {
            return ProveReport {
                proved: None,
                phase: Phase::Types,
                status: highest_category(&diags),
                diagnostics: diags,
                seconds: start.elapsed().as_secs_f64(),
                sidecar_files: Vec::new(),
            };
        }
    };

    if let Err(e) = check_fidelity_with_modules(&lowered.module, &lowered.source_map, &ast_pairs) {
        return ProveReport {
            proved: None,
            phase: Phase::Verify,
            status: ResultCategory::SafeReject,
            diagnostics: vec![Diagnostic::error(
                Phase::Verify,
                "E-SOURCE-FIDELITY",
                None,
                format!("fidelity check failed in {:?}: {}", e.function, e.reason),
            )],
            seconds: start.elapsed().as_secs_f64(),
            sidecar_files: Vec::new(),
        };
    }

    let analysis_steps = limits.max_analysis_steps as u64;
    let cert = match solve_module(
        &lowered.module,
        SolveBudget {
            steps: analysis_steps,
        },
    ) {
        Ok(c) => c,
        Err(e) => {
            return ProveReport {
                proved: None,
                phase: Phase::Analyze,
                status: ResultCategory::SafeReject,
                diagnostics: vec![Diagnostic::error(
                    Phase::Analyze,
                    "E-SAFETY-SOLVE",
                    None,
                    format!("solver rejected: {e:?}"),
                )],
                seconds: start.elapsed().as_secs_f64(),
                sidecar_files: Vec::new(),
            };
        }
    };

    let verified = match check_module(
        lowered.module,
        &cert,
        CheckBudget {
            steps: analysis_steps,
        },
    ) {
        Ok(v) => v,
        Err(e) => {
            return ProveReport {
                proved: None,
                phase: Phase::Verify,
                status: ResultCategory::SafeReject,
                diagnostics: vec![Diagnostic::error(
                    Phase::Verify,
                    "E-SAFETY-CHECK",
                    None,
                    format!("checker rejected: {e:?}"),
                )],
                seconds: start.elapsed().as_secs_f64(),
                sidecar_files: Vec::new(),
            };
        }
    };

    // 2. Load optional sibling `.zilp` sidecar files for user modules ONLY and enforce
    //    the per-module orphan rule (`lower_spec_module` per paired module).
    let mut sidecar_files: Vec<PathBuf> = Vec::new();
    let mut all_sidecar_items: Vec<FormalItem> = Vec::new();
    let mut sidecar_errors: Vec<Diagnostic> = Vec::new();

    if let Some(text) = inline_sidecar {
        let sidecar_unit = SourceUnit::new(
            FileId(9_999),
            ModuleId(0),
            format!("{module_name}.zilp"),
            text.to_owned(),
        );
        match parse_zilp_source(&sidecar_unit) {
            Ok(items) => {
                if let Err(errs) = zil_prove::lower_spec_module(module_name, &loaded[0].ast, &items)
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
                    all_sidecar_items.extend(items);
                }
            }
            Err(diags) => {
                sidecar_errors.extend(diags);
            }
        }
    }

    for (idx, m) in loaded.iter().enumerate() {
        let Some(fs_path) = m.fs_path.as_deref() else {
            continue;
        };
        let sidecar_path = fs_path.with_extension("zilp");
        if !sidecar_path.is_file() {
            continue;
        }
        match fs::read_to_string(&sidecar_path) {
            Ok(text) => {
                let sidecar_unit = SourceUnit::new(
                    FileId(10_000 + idx as u32),
                    ModuleId(idx as u32),
                    sidecar_path.display().to_string(),
                    text,
                );
                match parse_zilp_source(&sidecar_unit) {
                    Ok(items) => {
                        let mod_label = if m.logical_path.is_empty() {
                            module_name
                        } else {
                            m.logical_path.as_str()
                        };
                        if let Err(errs) = zil_prove::lower_spec_module(mod_label, &m.ast, &items) {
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
                            all_sidecar_items.extend(items);
                        }
                    }
                    Err(diags) => {
                        sidecar_errors.extend(diags);
                    }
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

    // 3. Merge user modules' unstripped AST items & source text (excluding embedded `std.*`).
    let mut merged_items = Vec::new();
    let mut merged_has_formal = false;
    let mut merged_raw = String::new();
    for m in &loaded {
        let is_user_mod = m.logical_path.is_empty() || !m.logical_path.starts_with("std.");
        if !is_user_mod {
            continue;
        }
        merged_has_formal |= m.ast.has_formal_or_ghost;
        merged_items.extend(m.ast.items.iter().cloned());
        merged_raw.push_str(&m.text);
        merged_raw.push('\n');
    }
    let merged_ast = Module {
        id: loaded[0].ast.id,
        span: loaded[0].ast.span,
        items: merged_items,
        has_formal_or_ghost: merged_has_formal,
    };

    // 4. Execute Layer-2 `zil_prove::prove_module`.
    let proved = prove_module(
        module_name,
        &verified,
        &merged_ast,
        &merged_raw,
        &all_sidecar_items,
        &options.prove,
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
