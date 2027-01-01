//! End-to-end Body IR compilation pipeline:
//! Source AST -> `zil-typeck` (with `zil-interp` CT) -> `zil-solve` ->
//! `zil-check` (fidelity + certificate) -> `zil-backend-llvm` (LLVM 23 O0/O2).

use std::path::PathBuf;
use zil_backend_llvm::{BodyBuildOptions, Optimization, build_verified_body};
use zil_base::{Diagnostic, FileId, ModuleId, Phase, SourceUnit, Span};
use zil_check::{
    CheckBudget, VerifiedEntryTable, VerifiedModule, check_module_for_target,
    verify_fidelity_and_entries,
};
use zil_interp::{EvalBudget, Value, evaluate};
use zil_ir::body::{FnId, Module};
use zil_solve::{Budget as SolveBudget, solve_module};
use zil_typeck::{ConstEvaluator, CtValue, Limits as TypeckLimits, ModuleInput, lower_program};

#[derive(Clone, Debug)]
pub struct BodyCompileError {
    pub phase: Phase,
    pub message: String,
    pub diagnostics: Vec<Diagnostic>,
}

pub(crate) struct InterpCtEvaluator {
    budget: EvalBudget,
}

impl InterpCtEvaluator {
    pub(crate) fn from_limits(limits: &zil_base::Limits) -> Self {
        Self {
            budget: EvalBudget {
                steps: limits.max_ct_steps,
                call_depth: limits.max_call_depth.min(u32::MAX as usize) as u32,
            },
        }
    }
}

impl ConstEvaluator for InterpCtEvaluator {
    fn eval(&mut self, module: Module, entry: FnId, span: Span) -> Result<CtValue, Diagnostic> {
        let cert = solve_module(&module, SolveBudget { steps: 1_000_000 }).map_err(|errs| {
            if errs
                .iter()
                .any(|e| matches!(e, zil_solve::SolveError::Cancelled))
            {
                Diagnostic::new(
                    Phase::Ct,
                    zil_base::ResultCategory::Cancelled,
                    "E-CANCELLED",
                    "CT verification cancelled",
                    Some(span),
                )
            } else if errs
                .iter()
                .any(|e| matches!(e, zil_solve::SolveError::ResourceLimit { .. }))
            {
                Diagnostic::limit(
                    Phase::Ct,
                    "CT solver exhausted analysis step budget",
                    Some(span),
                )
            } else {
                Diagnostic::error(
                    Phase::Ct,
                    "E-CT-VERIFY",
                    Some(span),
                    format!("CT solver rejected: {errs:?}"),
                )
            }
        })?;
        let ct_target = module.target.target;
        let verified =
            check_module_for_target(module, &cert, ct_target, CheckBudget { steps: 1_000_000 })
                .map_err(|e| match e.kind {
                    zil_check::CheckErrorKind::Cancelled => Diagnostic::new(
                        Phase::Ct,
                        zil_base::ResultCategory::Cancelled,
                        "E-CANCELLED",
                        "CT verification cancelled",
                        Some(span),
                    ),
                    zil_check::CheckErrorKind::ResourceLimit => Diagnostic::limit(
                        Phase::Ct,
                        "CT checker exhausted verification step budget",
                        Some(span),
                    ),
                    _ => Diagnostic::error(
                        Phase::Ct,
                        "E-CT-VERIFY",
                        Some(span),
                        format!("CT checker rejected: {e:?}"),
                    ),
                })?;
        let val = evaluate(&verified, entry, Vec::new(), self.budget).map_err(|e| match e {
            zil_interp::EvalError::ResourceLimit { resource } => Diagnostic::limit(
                Phase::Ct,
                format!("CT evaluation exhausted {resource:?} budget"),
                Some(span),
            ),
            zil_interp::EvalError::Unsupported { what, .. } => Diagnostic::new(
                Phase::Ct,
                zil_base::ResultCategory::Unsupported,
                "E-CT-UNSUPPORTED",
                format!("CT evaluation unsupported: {what}"),
                Some(span),
            ),
            zil_interp::EvalError::Internal { what, .. } => Diagnostic::new(
                Phase::Ct,
                zil_base::ResultCategory::InfraError,
                "E-CT-INTERNAL",
                format!("CT evaluation internal error: {what}"),
                Some(span),
            ),
            other => Diagnostic::error(
                Phase::Ct,
                "E-CT-EVAL",
                Some(span),
                format!("CT evaluation failed: {other:?}"),
            ),
        })?;
        value_to_ct(val, span)
    }
}

fn value_to_ct(val: Value, span: Span) -> Result<CtValue, Diagnostic> {
    match val {
        Value::Unit => Ok(CtValue::Unit),
        Value::Bool(b) => Ok(CtValue::Bool(b)),
        Value::Int { ty, bits } => Ok(CtValue::Int { ty, bits }),
        Value::Float { ty, bits } => Ok(CtValue::Float { ty, bits }),
        Value::Aggregate {
            variant, fields, ..
        } => {
            let mut out = Vec::with_capacity(fields.len());
            for f in fields {
                out.push(value_to_ct(f, span)?);
            }
            Ok(CtValue::Aggregate {
                variant,
                fields: out,
            })
        }
        Value::ErrorUnion { ok, payload, .. } => Ok(CtValue::ErrorUnion {
            ok,
            payload: Box::new(value_to_ct(*payload, span)?),
        }),
        Value::FnRef(_) => Err(Diagnostic::error(
            Phase::Ct,
            "E-CT-RESULT",
            Some(span),
            "CT expression evaluated to non-materializable function pointer",
        )),
    }
}

/// Parses, typechecks (with CT evaluation), solves, and independently verifies
/// (both AST-backed fidelity and certificate soundness) a multi-module program.
pub fn verify_body_program(sources: &[(&str, &str)]) -> Result<VerifiedModule, BodyCompileError> {
    let mut attempts = 0;
    let target = zil_base::ResolvedTarget::host().unwrap_or(zil_base::ResolvedTarget::LinuxX64);
    verify_body_program_for_target_counted(sources, target, &mut attempts).map(|(v, _)| v)
}

/// Internal variant of [`verify_body_program`] targeting an explicit [`zil_base::ResolvedTarget`]
/// and returning both the sealed [`VerifiedModule`] and [`VerifiedEntryTable`].
pub(crate) fn verify_body_program_for_target_counted(
    sources: &[(&str, &str)],
    target: zil_base::ResolvedTarget,
    verification_attempts: &mut usize,
) -> Result<(VerifiedModule, VerifiedEntryTable), BodyCompileError> {
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 16)
        .min(sources.len().max(1));
    let mut parsed = Vec::with_capacity(sources.len());
    if workers <= 1 || sources.len() < 8 {
        for (i, (path, text)) in sources.iter().enumerate() {
            let unit = SourceUnit {
                file_id: FileId(i as u32),
                module_id: ModuleId(i as u32),
                path: format!("{path}.zil"),
                text: (*text).to_string(),
            };
            let ast = zil_syntax::parse(&unit)
                .into_result()
                .map_err(|diags| BodyCompileError {
                    phase: Phase::Parse,
                    message: format!("parse failed with {} diagnostic(s)", diags.len()),
                    diagnostics: diags,
                })?;
            parsed.push((*path, ast));
        }
    } else {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        type ParsedModResult = Result<zil_syntax::ast::Module, Vec<Diagnostic>>;
        let n = sources.len();
        let next = AtomicUsize::new(0);
        let slots: Vec<Mutex<Option<ParsedModResult>>> = (0..n).map(|_| Mutex::new(None)).collect();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        let (path, text) = sources[i];
                        let unit = SourceUnit {
                            file_id: FileId(i as u32),
                            module_id: ModuleId(i as u32),
                            path: format!("{path}.zil"),
                            text: text.to_string(),
                        };
                        let res = zil_syntax::parse(&unit).into_result();
                        if let Ok(mut guard) = slots[i].lock() {
                            *guard = Some(res);
                        }
                    }
                });
            }
        });
        for (i, slot) in slots.into_iter().enumerate() {
            let ast = slot
                .into_inner()
                .ok()
                .flatten()
                .expect("parsed slot")
                .map_err(|diags| BodyCompileError {
                    phase: Phase::Parse,
                    message: format!("parse failed with {} diagnostic(s)", diags.len()),
                    diagnostics: diags,
                })?;
            parsed.push((sources[i].0, ast));
        }
    }
    let inputs: Vec<ModuleInput<'_>> = parsed
        .iter()
        .map(|(path, ast)| ModuleInput {
            path: (*path).to_string(),
            ast,
            resolved_imports: None,
        })
        .collect();
    let ast_refs: Vec<&zil_syntax::ast::Module> = parsed.iter().map(|(_, ast)| ast).collect();

    // Independent universal CT original-definition verification (checks unused
    // CT declarations and every branch directly against parsed AST).
    let by_logical: std::collections::HashMap<&str, ModuleId> = parsed
        .iter()
        .enumerate()
        .map(|(i, (path, _))| (*path, ModuleId(i as u32)))
        .collect();
    let ct_import_owned: Vec<Vec<(String, zil_check::ct_original::CtOriginalImportTarget)>> =
        parsed
            .iter()
            .map(|(_, ast)| {
                ast.items
                    .iter()
                    .filter_map(|item| {
                        let zil_syntax::ast::ItemKind::Import(imp) = &item.kind else {
                            return None;
                        };
                        let alias = imp
                            .alias
                            .clone()
                            .or_else(|| imp.path.last().cloned())
                            .unwrap_or_default();
                        let target =
                            if imp.path.len() == 2 && imp.path[0] == "std" && imp.path[1] == "meta"
                            {
                                zil_check::ct_original::CtOriginalImportTarget::Meta
                            } else if imp.path.len() == 2
                                && imp.path[0] == "std"
                                && imp.path[1] == "syntax"
                            {
                                zil_check::ct_original::CtOriginalImportTarget::Syntax
                            } else {
                                let logical = imp.path.join(".");
                                let mid = *by_logical.get(logical.as_str())?;
                                zil_check::ct_original::CtOriginalImportTarget::Module(mid)
                            };
                        Some((alias, target))
                    })
                    .collect()
            })
            .collect();
    let ct_import_vecs: Vec<Vec<zil_check::ct_original::CtOriginalImport<'_>>> = ct_import_owned
        .iter()
        .map(|edges| {
            edges
                .iter()
                .map(|(alias, target)| zil_check::ct_original::CtOriginalImport {
                    alias: alias.as_str(),
                    target: *target,
                })
                .collect()
        })
        .collect();
    let ct_mods: Vec<zil_check::ct_original::CtOriginalModule<'_>> = ast_refs
        .iter()
        .zip(ct_import_vecs.iter())
        .map(|(syntax, imps)| zil_check::ct_original::CtOriginalModule {
            syntax,
            imports: imps.as_slice(),
        })
        .collect();
    let ct_limits = zil_base::Limits::default();
    let mut ct_meter =
        zil_check::ct_original::CtVerificationMeter::new(ct_limits.max_analysis_steps as u64);
    zil_check::ct_original::verify_ct_original_definitions(
        &ct_mods,
        &[],
        &zil_base::TargetProfile::host_llvm(),
        &ct_limits,
        &mut ct_meter,
    )
    .map_err(|diags| BodyCompileError {
        phase: Phase::Ct,
        message: format!(
            "CT original check failed with {} diagnostic(s)",
            diags.len()
        ),
        diagnostics: diags,
    })?;

    let mut ct = InterpCtEvaluator::from_limits(&ct_limits);
    let lowered = lower_program(
        &inputs,
        TypeckLimits {
            target,
            ..TypeckLimits::default()
        },
        Some(&mut ct),
    )
    .map_err(|diags| BodyCompileError {
        phase: Phase::Types,
        message: format!("typeck failed with {} diagnostic(s)", diags.len()),
        diagnostics: diags,
    })?;

    let ast_pairs: Vec<(&str, &zil_syntax::ast::Module)> =
        parsed.iter().map(|(p, ast)| (*p, ast)).collect();
    let root_mod_path = ast_pairs.first().map(|(p, _)| *p).unwrap_or("");
    zil_check::check_fidelity_with_modules(&lowered.module, &lowered.source_map, &ast_pairs)
        .map_err(|e| BodyCompileError {
            phase: Phase::Verify,
            message: format!("fidelity check failed in {:?}: {}", e.function, e.reason),
            diagnostics: Vec::new(),
        })?;

    let cert = solve_module(&lowered.module, SolveBudget { steps: 1_000_000 }).map_err(|e| {
        let diag = crate::classify_solve_errors(&e).1;
        BodyCompileError {
            phase: Phase::Analyze,
            message: format!("solver rejected: {e:?}"),
            diagnostics: vec![diag],
        }
    })?;

    *verification_attempts += 1;
    let verified = check_module_for_target(
        lowered.module,
        &cert,
        target,
        CheckBudget { steps: 1_000_000 },
    )
    .map_err(|e| {
        let diag = crate::classify_check_error(&e).1;
        BodyCompileError {
            phase: Phase::Verify,
            message: format!("checker rejected: {e:?}"),
            diagnostics: vec![diag],
        }
    })?;
    let entries =
        verify_fidelity_and_entries(&verified, &lowered.source_map, &ast_pairs, root_mod_path)
            .map_err(|e| BodyCompileError {
                phase: Phase::Verify,
                message: format!("fidelity check failed in {:?}: {}", e.function, e.reason),
                diagnostics: Vec::new(),
            })?;
    Ok((verified, entries))
}

/// Verifies a single-file ZIL program and compiles it to a native executable
/// using LLVM 23 clang at the requested optimization level (`O0` or `O2`).
pub fn build_body_source_native(
    path: &str,
    source: &str,
    output: PathBuf,
    optimization: Optimization,
    extra_c_sources: Vec<PathBuf>,
) -> Result<String, BodyCompileError> {
    let verified = verify_body_program(&[(path, source)])?;
    build_verified_body(
        &verified,
        &BodyBuildOptions {
            output,
            optimization,
            backend: zil_backend_llvm::NativeBackend::Clang,
            target: zil_base::TargetProfile::host_llvm(),
            windows: None,
            clang: None,
            wasm_ld: None,
            wasm_entry: None,
            cancel: None,
            extra_c_sources,
            emit_c_main: true,
            entry: None,
            test_harness: false,
            codegen_units: 1,
            codegen_jobs: 1,
            object_cache: None,
            object_cache_max_bytes: None,
            emit_ir_file: true,
            no_heap_async_storage: None,
        },
    )
    .map(|o| o.ir)
    .map_err(|e| BodyCompileError {
        phase: Phase::Codegen,
        message: e.message,
        diagnostics: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn native_o0_and_o2_execute_scalar_closure_and_resource_drop_cleanup() {
        let dir = std::env::temp_dir().join(format!("zil-body-native-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        // C observer tracking resource drop count on both normal and early-error exits.
        let c_path = dir.join("observer.c");
        std::fs::write(
            &c_path,
            r#"
#include <stdint.h>
static int32_t g_drops = 0;
void obs_record_drop(int32_t tag) { g_drops += tag; }
int32_t obs_get_drops(void) { return g_drops; }
"#,
        )
        .expect("write observer.c");

        let zil_src = r#"
extern "C" fn obs_record_drop(tag: i32);
extern "C" fn obs_get_drops() -> i32;

struct Guard {
    tag: i32,
}

impl Drop for Guard {
    fn drop(self~) {
        trust { obs_record_drop(self.tag); }
    }
}

enum ErrKind {
    Fail,
}

fn run_with_early_error(fail: bool) -> i32!ErrKind {
    let g = Guard { tag: 10 };
    if fail {
        return .err(ErrKind.Fail);
    }
    let _ = g.tag;
    return 5;
}

fn main() -> i32 {
    let f = (x: i32) -> i32 => { return x + 7; };
    let base = f(5);
    var a: i32 = 0;
    run_with_early_error(true) match {
        .ok(v) => { a = v; }
        .err(_) => { a = 0; }
    };
    var b: i32 = 0;
    run_with_early_error(false) match {
        .ok(v) => { b = v; }
        .err(_) => { b = 0; }
    };
    var drops: i32 = 0;
    trust { drops = obs_get_drops(); }
    // base=12, a=0, b=5, drops=20 (10 from early-error cleanup + 10 from normal cleanup) => 37
    return base + a + b + drops;
}
"#;

        for (label, opt) in [("o0", Optimization::O0), ("o2", Optimization::O2)] {
            let bin = dir.join(if cfg!(windows) {
                format!("app_{label}.exe")
            } else {
                format!("app_{label}")
            });
            build_body_source_native(
                "native_cleanup",
                zil_src,
                bin.clone(),
                opt,
                vec![c_path.clone()],
            )
            .unwrap_or_else(|e| panic!("native build ({label}) failed: {e:?}"));

            let status = Command::new(&bin)
                .status()
                .unwrap_or_else(|e| panic!("run ({label}) failed: {e}"));
            assert_eq!(
                status.code(),
                Some(37),
                "expected exit code 37 (base=12 + b=5 + drops=20) at {label}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unused_invalid_ct_declaration_is_rejected_by_ct_original() {
        let src = r#"
fn never_called(t: Type) -> i32 {
    return unknown_ct_symbol;
}

fn main() -> i32 {
    return 0;
}
"#;
        let err = verify_body_program(&[("ct_unused", src)])
            .expect_err("unused invalid ct fn must be rejected by ct_original");
        assert_eq!(err.phase, Phase::Ct);
    }

    #[test]
    fn native_o0_and_o2_execute_store_lifo_drop_bytes_mutex_and_thread_scope() {
        let dir =
            std::env::temp_dir().join(format!("zil-body-store-native-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        // C observer recording exact drop order as base-10 digits (e.g., drop 2 then 1 -> 21).
        let c_path = dir.join("lifo_observer.c");
        std::fs::write(
            &c_path,
            r#"
#include <stdint.h>
static int32_t g_seq = 0;
void lifo_drop(int32_t tag) { g_seq = g_seq * 10 + tag; }
int32_t lifo_seq(void) { return g_seq; }
"#,
        )
        .expect("write lifo_observer.c");

        let zil_src = r#"
extern "C" fn lifo_drop(tag: i32);
extern "C" fn lifo_seq() -> i32;

struct Item {
    tag: i32,
}

impl Drop for Item {
    fn drop(self~) {
        trust { lifo_drop(self.tag); }
    }
}

fn fill_store_and_drop() -> i32 {
    var s: Vec<Item> = Vec.new();
    s.reserve(4);
    s.push(Item { tag: 1 });
    s.push(Item { tag: 2 });
    s.push(Item { tag: 3 });
    let n = i32(s.len());
    s.pop();
    return n;
}

fn byte_buf_check() -> i32 {
    var b: Vec<u8> = Vec.new();
    b.reserve(8);
    b.push(u8(10));
    b.push(u8(20));
    b.push(u8(30));
    b.truncate(2);
    let view = b.as_slice();
    return i32(view[0]) + i32(view[1]);
}

fn worker(m: Mutex<i32>^) -> i32 {
    var guard = mutex_lock(m);
    let p = mutex_value(guard~);
    p.* = p.* + 4;
    return p.*;
}

fn main() -> i32 {
    let n = fill_store_and_drop();
    var seq = 0;
    trust {
        seq = lifo_seq();
    }
    let bsum = byte_buf_check();
    var msum = 0;
    mutex_create(6) match {
        .ok(m) => {
            let t = go worker(m^);
            let r2 = 2;
            let r1 = t.wait();
            msum = r1 + r2;
        },
        .err(_) => {
            msum = 0;
        }
    };
    // n=3, seq=312 (Item 3 popped & dropped first, then Store drops remaining 1 then 2 in index order),
    // bsum=30 (10+20), msum=12 (10+2). Return (seq - 300) + bsum + msum + n = 12 + 30 + 12 + 3 = 57.
    return (seq - 300) + bsum + msum + n;
}
"#;

        for (label, opt) in [("O0", Optimization::O0), ("O2", Optimization::O2)] {
            let exe = dir.join(format!(
                "store_native_{label}{}",
                std::env::consts::EXE_SUFFIX
            ));
            build_body_source_native(
                "store_native.zil",
                zil_src,
                exe.clone(),
                opt,
                vec![c_path.clone()],
            )
            .unwrap_or_else(|e| panic!("build failed at {label}: {e:?}"));

            let status = Command::new(&exe)
                .status()
                .unwrap_or_else(|e| panic!("failed to run {label} executable: {e}"));
            assert_eq!(
                status.code(),
                Some(57),
                "expected exit code 57 (seq=312, bsum=30, msum=12, n=3) at {label}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
