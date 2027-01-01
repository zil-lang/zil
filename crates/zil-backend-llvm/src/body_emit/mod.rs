//! LLVM 23 opaque-pointer IR emitter directly consuming `zil_check::VerifiedModule`.
//!
//! Only a `VerifiedModule` constructed by `zil_check::check_module` can enter
//! this emitter. Every `InstructionKind`, `Rvalue`, `Terminator`, and `TyKind`
//! is matched exhaustively without wildcard arms.

#![deny(clippy::wildcard_enum_match_arm)]

use std::fmt::Write as _;
use zil_check::VerifiedModule;
use zil_ir::body::{
    AdtKind, AggregateKind, BinOp, Block, Body, Callee, ClosureCallMode, ConstValue, FieldRef,
    FloatTy, FnId, FnRole, Function, InstructionKind, IntTy, IntrinsicOp, Local, Module, OpaqueTy,
    Operand, ParamEnv, Place, PlaceRoot, Projection, Rvalue, ScopeAddr, ScopeExit, Terminator,
    TrapKind, TyId, TyKind, TyTable, UnOp,
};

mod if_convert;
mod intrinsics_async;
mod intrinsics_core;
mod place_assign;
mod runtime;
mod stackless;
mod stackless_rt;
mod stackless_try_join;
mod tbaa;

pub use runtime::{
    prepare_verified_body_units, prepare_verified_body_units_for_wasm32,
    prepare_verified_body_units_with_no_heap, prepare_verified_body_units_with_options,
};
use stackless::*;
use tbaa::*;

/// Semantic return classification for `zil test` harness exit-code conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestExitKind {
    Void,
    Bool,
    Int(&'static str),
}

pub(crate) fn classify_test_value_exit(module: &Module, ty: TyId) -> Option<TestExitKind> {
    let kind = module.tys.get(ty)?;
    match kind {
        TyKind::Unit | TyKind::Never => Some(TestExitKind::Void),
        TyKind::Tuple(items) if items.is_empty() => Some(TestExitKind::Void),
        TyKind::Bool => Some(TestExitKind::Bool),
        TyKind::Int(int_ty) => Some(TestExitKind::Int(llvm_int_ty(
            *int_ty,
            module.target.pointer_width.bits(),
        ))),
        TyKind::Float(_)
        | TyKind::Adt { .. }
        | TyKind::Tuple(_)
        | TyKind::Array { .. }
        | TyKind::Slice(_)
        | TyKind::Ref { .. }
        | TyKind::ScopePtr { .. }
        | TyKind::RawPtr { .. }
        | TyKind::ErrorUnion { .. }
        | TyKind::FnPtr { .. }
        | TyKind::Closure { .. }
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::Param(_)
        | TyKind::Opaque(_) => None,
    }
}

pub(crate) fn validate_test_harness_return_type(
    module: &Module,
    entry_name: &str,
    res_ty: TyId,
) -> Result<(), BodyEmitError> {
    let ok_ty = if let Some(TyKind::ErrorUnion { ok, .. }) = module.tys.get(res_ty) {
        *ok
    } else {
        res_ty
    };
    if classify_test_value_exit(module, ok_ty).is_some() {
        Ok(())
    } else {
        Err(BodyEmitError::new(format!(
            "unsupported test return type for `{entry_name}`: `#[test]` functions must return `()`, `bool`, an integer, or `T!E` where `T` is `()`, `bool`, or an integer"
        )))
    }
}

fn emit_test_int_exit(out: &mut String, val_reg: &str, int_llvm: &str) {
    let _ = writeln!(out, "  %__test_is_zero = icmp eq {int_llvm} {val_reg}, 0");
    let _ = writeln!(
        out,
        "  %__test_in_small = icmp ule {int_llvm} {val_reg}, 125"
    );
    match int_llvm {
        "i8" | "i16" => {
            let _ = writeln!(out, "  %__test_val32 = zext {int_llvm} {val_reg} to i32");
            out.push_str("  %__test_nz = select i1 %__test_in_small, i32 %__test_val32, i32 1\n");
        }
        "i32" => {
            let _ = writeln!(
                out,
                "  %__test_nz = select i1 %__test_in_small, i32 {val_reg}, i32 1"
            );
        }
        "i64" => {
            let _ = writeln!(out, "  %__test_val32 = trunc i64 {val_reg} to i32");
            out.push_str("  %__test_nz = select i1 %__test_in_small, i32 %__test_val32, i32 1\n");
        }
        _ => {
            out.push_str("  %__test_nz = add i32 0, 1\n");
        }
    }
    out.push_str("  %__test_exit = select i1 %__test_is_zero, i32 0, i32 %__test_nz\n");
    out.push_str("  ret i32 %__test_exit\n");
}

/// Explicit Wasm32 freestanding entry-point wrapper specification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WasmEntryEmitSpec {
    pub(crate) fn_id: FnId,
    pub(crate) abi: zil_base::WasmAbiKind,
    pub(crate) input_window_cap: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyEmitError {
    pub message: String,
    pub unsupported: bool,
}

impl BodyEmitError {
    pub(crate) fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            unsupported: false,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn unsupported(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            unsupported: true,
        }
    }
}

/// Emits LLVM 23 opaque-pointer IR for a verified Body IR module as a single unit
/// targeting the host LLVM triple.
///
/// When `emit_c_main` is true and a zero-argument `main` function exists, a C
/// `main()` entry wrapper is emitted that invokes it and returns its `i32`
/// result (or 0 for unit).
pub fn emit_verified_body(
    verified: &VerifiedModule,
    emit_c_main: bool,
) -> Result<String, BodyEmitError> {
    let host = zil_base::TargetProfile::host_llvm();
    emit_verified_body_for_target(verified, emit_c_main, &host.triple)
}

/// Emits LLVM 23 opaque-pointer IR for a verified Body IR module as a single unit
/// for an explicit LLVM target triple (for example `"x86_64-pc-windows-msvc"`).
pub fn emit_verified_body_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    target_triple: &str,
) -> Result<String, BodyEmitError> {
    let mut units = emit_verified_body_units_for_target(verified, emit_c_main, 1, target_triple)?;
    Ok(units.pop().unwrap_or_default())
}

/// Partitions `verified` into `actual_units = requested_units.max(1)`
/// independent LLVM 23 IR modules suitable for parallel per-unit object generation.
///
/// The CGU bucket space depends strictly on `requested_units` (never on total function
/// count or unreachable dead functions) so adding/removing functions or modules never
/// shifts existing modules' bucket assignments. Every unit emits only its referenced
/// external `declare` prototypes and `private` SHA-256 static byte constants.
/// The C `main()` wrapper (when requested) is emitted in unit 0.
pub fn emit_verified_body_units(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
) -> Result<Vec<String>, BodyEmitError> {
    let host = zil_base::TargetProfile::host_llvm();
    emit_verified_body_units_with_entry_for_target(
        verified,
        emit_c_main,
        requested_units,
        None,
        &host.triple,
    )
}

/// Partitions `verified` into independent LLVM 23 IR modules for an explicit target triple.
pub fn emit_verified_body_units_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    target_triple: &str,
) -> Result<Vec<String>, BodyEmitError> {
    emit_verified_body_units_with_entry_for_target(
        verified,
        emit_c_main,
        requested_units,
        None,
        target_triple,
    )
}

/// Pre-partitioned CGU emission plan built from a [`VerifiedModule`].
///
/// Allows computing direct Body-IR object-cache keys via
/// [`PreparedBodyUnits::unit_body_fingerprint`] and lazily emitting LLVM IR
/// ONLY for dirty (cache-miss) CGUs via [`PreparedBodyUnits::emit_unit_ir`].
pub struct PreparedBodyUnits<'a> {
    pub(crate) module: &'a Module,
    pub(crate) target: zil_base::ResolvedTarget,
    pub(crate) wasm_entry: Option<WasmEntryEmitSpec>,
    pub(crate) emit_c_main: bool,
    pub(crate) custom_entry: bool,
    pub(crate) test_harness: bool,
    pub(crate) actual_units: usize,
    pub(crate) single_exe: bool,
    pub(crate) no_heap: bool,
    pub(crate) header: String,
    pub(crate) runtime_defs: String,
    pub(crate) runtime_decls: String,
    pub(crate) foreign_header: String,
    pub(crate) header_fp: zil_base::Fingerprint,
    pub(crate) runtime_defs_fp: zil_base::Fingerprint,
    pub(crate) runtime_decls_fp: zil_base::Fingerprint,
    pub(crate) foreign_header_fp: zil_base::Fingerprint,
    pub(crate) syms: Vec<String>,
    pub(crate) static_syms: Vec<String>,
    pub(crate) main_fn: Option<(FnId, String, TyId)>,
    pub(crate) reach: CodegenReachability,
    pub(crate) unit_of_fn: Vec<usize>,
    pub(crate) unit_fn_lists: Vec<Vec<usize>>,
    pub(crate) closure_fn_by_def: std::collections::HashMap<zil_ir::body::ClosureId, usize>,
    pub(crate) drop_fn_by_adt: std::collections::HashMap<zil_ir::body::AdtId, usize>,
    pub(crate) stackless_suspends: Vec<bool>,
    pub(crate) c_callback_wrappers_needed: Vec<bool>,
}

impl<'a> PreparedBodyUnits<'a> {
    pub fn actual_units(&self) -> usize {
        self.actual_units
    }
}

pub fn emit_verified_body_units_with_entry_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    entry_name: Option<&str>,
    target_triple: &str,
) -> Result<Vec<String>, BodyEmitError> {
    emit_verified_body_units_with_no_heap_for_target(
        verified,
        emit_c_main,
        requested_units,
        entry_name,
        target_triple,
        None,
    )
}

pub fn emit_verified_body_units_with_no_heap_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    entry_name: Option<&str>,
    target_triple: &str,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
) -> Result<Vec<String>, BodyEmitError> {
    emit_verified_body_units_with_options_for_target(
        verified,
        emit_c_main,
        requested_units,
        entry_name,
        target_triple,
        no_heap,
        false,
    )
}

pub fn emit_verified_body_units_with_options_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    entry_name: Option<&str>,
    target_triple: &str,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
    test_harness: bool,
) -> Result<Vec<String>, BodyEmitError> {
    let plan = runtime::prepare_verified_body_units_with_options(
        verified,
        emit_c_main,
        requested_units,
        entry_name,
        target_triple,
        no_heap,
        test_harness,
    )?;
    plan.emit_all_units_ir()
}

impl<'a> PreparedBodyUnits<'a> {
    /// Emits LLVM 23 IR lazily for a single CGU `unit_idx`.
    pub fn emit_unit_ir(&self, unit_idx: usize) -> Result<String, BodyEmitError> {
        let module = self.module;
        let unit_fns = &self.unit_fn_lists[unit_idx];
        let inline_frames = build_unit_inline_frame_plan(
            module,
            unit_fns,
            &self.stackless_suspends,
            &self.closure_fn_by_def,
            &self.syms,
        )?;
        let fn_cfg = FnEmitConfig {
            target: self.target,
            internalize: self.single_exe,
            no_heap: self.no_heap,
            stackless_suspends: &self.stackless_suspends,
            closure_to_fn: &self.closure_fn_by_def,
            inline_frames: &inline_frames,
            syms: &self.syms,
            static_syms: &self.static_syms,
        };
        let mut defs_buf = String::with_capacity(4096);
        let mut refs = UnitRefs::default();

        // 1. Emit definitions owned by this unit in canonical symbol order, recording exact references.
        for &idx in unit_fns {
            let func = &module.functions[idx];
            emit_function(
                module,
                FnId::from_index(idx),
                func,
                fn_cfg,
                &mut refs,
                &mut defs_buf,
            )?;
            defs_buf.push('\n');
            if self
                .c_callback_wrappers_needed
                .get(idx)
                .copied()
                .unwrap_or(false)
            {
                emit_c_callback_wrapper_def(
                    module,
                    func,
                    &self.syms[idx],
                    self.target,
                    self.single_exe,
                    &mut defs_buf,
                )?;
                defs_buf.push('\n');
            }
        }

        // Emit dyn Trait vtables, drop shims, and slot thunks in unit 0.
        if unit_idx == 0 && !module.dyn_impls.is_empty() {
            emit_dyn_vtables(
                module,
                fn_cfg,
                &self.reach.dyn_impls,
                &mut refs,
                &mut defs_buf,
            )?;
        }

        // Emit internal per-type slot destructor thunks referenced by ScopePlace/PoolNew in this CGU.
        if !refs.slot_dtors.is_empty() {
            emit_slot_dtors(module, fn_cfg, &mut refs, &mut defs_buf)?;
        }

        // Emit Wasm32 freestanding ABI export wrappers in unit 0 (external linkage; exported via wasm-ld --export).
        if unit_idx == 0
            && let Some(ref wasm_spec) = self.wasm_entry
        {
            let entry_idx = wasm_spec.fn_id.index();
            let entry_sym = self.syms.get(entry_idx).ok_or_else(|| {
                BodyEmitError::new(format!(
                    "wasm32 entry FnId({}) out of bounds",
                    wasm_spec.fn_id.0
                ))
            })?;
            refs.fns.push(entry_idx);
            match wasm_spec.abi {
                zil_base::WasmAbiKind::ScalarV1 { param_count } => {
                    let mut sig_params = Vec::with_capacity(param_count as usize);
                    let mut call_args = Vec::with_capacity(param_count as usize);
                    for i in 0..param_count {
                        sig_params.push(format!("i32 %p{i}"));
                        call_args.push(format!("i32 %p{i}"));
                    }
                    let _ = writeln!(
                        defs_buf,
                        "define i32 @zil_entry({}) {{\nentry:\n  %res = call i32 @{entry_sym}({})\n  ret i32 %res\n}}",
                        sig_params.join(", "),
                        call_args.join(", "),
                    );
                }
                zil_base::WasmAbiKind::BytesV1 => {
                    let cap = wasm_spec.input_window_cap;
                    let align = zil_base::WasmLinkConfig::INPUT_WINDOW_ALIGN;
                    let _ = writeln!(
                        defs_buf,
                        "@__zil_wasm_input_buf = internal global [{cap} x i8] zeroinitializer, align {align}\n"
                    );
                    defs_buf.push_str(
                        "define i32 @zil_input_ptr() {\nentry:\n  %p = ptrtoint ptr @__zil_wasm_input_buf to i32\n  ret i32 %p\n}\n\n",
                    );
                    let _ = writeln!(
                        defs_buf,
                        "define i32 @zil_input_cap() {{\nentry:\n  ret i32 {cap}\n}}\n"
                    );
                    let _ = writeln!(
                        defs_buf,
                        "define i32 @zil_entry(i32 %len) {{\nentry:\n  %bad = icmp ugt i32 %len, {cap}\n  br i1 %bad, label %reject, label %ok\nreject:\n  ret i32 -1\nok:\n  %len64 = zext i32 %len to i64\n  %s0 = insertvalue {{ ptr, i64 }} undef, ptr @__zil_wasm_input_buf, 0\n  %s1 = insertvalue {{ ptr, i64 }} %s0, i64 %len64, 1\n  %ok_b = call i1 @{entry_sym}({{ ptr, i64 }} %s1)\n  %ret = zext i1 %ok_b to i32\n  ret i32 %ret\n}}"
                    );
                }
            }
        } else if unit_idx == 0
            && self.emit_c_main
            && let Some((main_id, ref sym, res_ty)) = self.main_fn
        {
            refs.fns.push(main_id.index());
            let main_is_stackless = self
                .stackless_suspends
                .get(main_id.index())
                .copied()
                .unwrap_or(false);
            let ret = llvm_ty(module, res_ty)?;
            let mut main_extra_defs = String::new();
            defs_buf.push_str(
                "define i32 @main(i32 %argc, ptr %argv) {\nentry:\n  store i32 %argc, ptr @zil_process_argc\n  store ptr %argv, ptr @zil_process_argv\n",
            );
            let main_stack_frame = if main_is_stackless {
                inline_frames
                    .layout(main_id)
                    .map(|l| (l.frame_ty.clone(), l.frame_align))
            } else {
                None
            };
            let frame_align_sfx = |al: u64| {
                if al > 8 {
                    format!(", align {al}")
                } else {
                    String::new()
                }
            };
            if let Some(TyKind::ErrorUnion { ok, err }) = module.tys.get(res_ty) {
                let ok_ty = *ok;
                let err_ty = *err;
                let ok_llvm = llvm_ty(module, ok_ty)?;
                let ret_storage = llvm_storage_ty(module, res_ty)?;
                let ret_al_sfx = over_align_suffix(module, res_ty)?;
                let ok_slot = error_union_arm_llvm_slot(module, ok_ty, err_ty, true)?;
                let err_slot = error_union_arm_llvm_slot(module, ok_ty, err_ty, false)?;
                let _ = writeln!(defs_buf, "  %r_slot = alloca {ret_storage}{ret_al_sfx}");
                if main_is_stackless {
                    if let Some((ref fty, fal)) = main_stack_frame {
                        let fal_sfx = frame_align_sfx(fal);
                        let _ = writeln!(defs_buf, "  %__mf = alloca {fty}{fal_sfx}");
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_init_{sym}(ptr %__mf)");
                        let _ = writeln!(
                            defs_buf,
                            "  %__mst = call i32 @__zil_async_block_on(ptr %__mf, ptr @__zil_frame_poll_{sym}, ptr %r_slot)"
                        );
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_deinit_{sym}(ptr %__mf)");
                    } else {
                        let _ = writeln!(defs_buf, "  %__mf = call ptr @__zil_frame_new_{sym}()");
                        let _ = writeln!(
                            defs_buf,
                            "  %__mst = call i32 @__zil_async_block_on(ptr %__mf, ptr @__zil_frame_poll_{sym}, ptr %r_slot)"
                        );
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_drop_{sym}(ptr %__mf)");
                    }
                    let _ = writeln!(defs_buf, "  %r = load {ret}, ptr %r_slot");
                } else {
                    let _ = writeln!(defs_buf, "  %r = call {ret} @{sym}()");
                    let _ = writeln!(defs_buf, "  store {ret} %r, ptr %r_slot");
                }
                let _ = writeln!(defs_buf, "  %tag = extractvalue {ret} %r, 0");
                defs_buf.push_str("  br i1 %tag, label %ok_bb, label %err_bb\n");
                defs_buf.push_str("ok_bb:\n");
                if self.test_harness {
                    match classify_test_value_exit(module, ok_ty) {
                        Some(TestExitKind::Void) => {
                            defs_buf.push_str("  ret i32 0\n");
                        }
                        Some(TestExitKind::Bool) => {
                            let _ = writeln!(defs_buf, "  %v = extractvalue {ret} %r, {ok_slot}");
                            defs_buf.push_str("  %__test_exit = select i1 %v, i32 0, i32 1\n");
                            defs_buf.push_str("  ret i32 %__test_exit\n");
                        }
                        Some(TestExitKind::Int(int_llvm)) => {
                            let _ = writeln!(defs_buf, "  %v = extractvalue {ret} %r, {ok_slot}");
                            emit_test_int_exit(&mut defs_buf, "%v", int_llvm);
                        }
                        None => {
                            return Err(BodyEmitError::new(format!(
                                "unsupported test return type for `{sym}`"
                            )));
                        }
                    }
                } else if ok_llvm == "void" {
                    defs_buf.push_str("  ret i32 0\n");
                } else if ok_llvm == "i32" {
                    let _ = writeln!(defs_buf, "  %v = extractvalue {ret} %r, {ok_slot}");
                    if self.custom_entry {
                        defs_buf.push_str("  %ext = sext i32 %v to i64\n");
                        defs_buf.push_str(
                            "  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %ext)\n",
                        );
                        defs_buf.push_str("  ret i32 0\n");
                    } else {
                        defs_buf.push_str("  ret i32 %v\n");
                    }
                } else if ok_llvm == "i64" {
                    let _ = writeln!(defs_buf, "  %v = extractvalue {ret} %r, {ok_slot}");
                    if self.custom_entry {
                        defs_buf.push_str(
                            "  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %v)\n",
                        );
                        defs_buf.push_str("  ret i32 0\n");
                    } else {
                        defs_buf.push_str("  %t = trunc i64 %v to i32\n  ret i32 %t\n");
                    }
                } else {
                    defs_buf.push_str("  ret i32 0\n");
                }
                defs_buf.push_str("err_bb:\n");
                let _ = writeln!(
                    defs_buf,
                    "  %err_ptr = getelementptr inbounds {ret_storage}, ptr %r_slot, i32 0, i32 {err_slot}"
                );
                let empty_body = Body {
                    locals: Vec::new(),
                    blocks: Vec::new(),
                    param_count: 0,
                    result: TyId(0),
                    captures: Vec::new(),
                    closure: None,
                    drop_flags: Vec::new(),
                    param_env: zil_ir::body::ParamEnv::default(),
                };
                {
                    let mut emitter = FnEmitter {
                        module,
                        fn_id: FnId(0),
                        body: &empty_body,
                        target: self.target,
                        no_heap: self.no_heap,
                        is_stackless_frame: false,
                        has_serial_exec: false,
                        stackless_suspends: &self.stackless_suspends,
                        closure_to_fn: &self.closure_fn_by_def,
                        inline_frames: &inline_frames,
                        cur_block_idx: 0,
                        cur_resume_state: None,
                        syms: &self.syms,
                        static_syms: &self.static_syms,
                        refs: &mut refs,
                        out: &mut defs_buf,
                        entry_allocas: None,
                        extra_defs: String::new(),
                        tmp: 0,
                    };
                    emitter.emit_drop_ptr("%err_ptr", err_ty)?;
                    main_extra_defs = emitter.extra_defs;
                }
                defs_buf.push_str("  ret i32 1\n");
            } else if ret == "void" {
                if main_is_stackless {
                    if let Some((ref fty, fal)) = main_stack_frame {
                        let fal_sfx = frame_align_sfx(fal);
                        let _ = writeln!(defs_buf, "  %__mf = alloca {fty}{fal_sfx}");
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_init_{sym}(ptr %__mf)");
                        let _ = writeln!(
                            defs_buf,
                            "  %__mst = call i32 @__zil_async_block_on(ptr %__mf, ptr @__zil_frame_poll_{sym}, ptr null)"
                        );
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_deinit_{sym}(ptr %__mf)");
                    } else {
                        let _ = writeln!(defs_buf, "  %__mf = call ptr @__zil_frame_new_{sym}()");
                        let _ = writeln!(
                            defs_buf,
                            "  %__mst = call i32 @__zil_async_block_on(ptr %__mf, ptr @__zil_frame_poll_{sym}, ptr null)"
                        );
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_drop_{sym}(ptr %__mf)");
                    }
                } else {
                    let _ = writeln!(defs_buf, "  call void @{sym}()");
                }
                defs_buf.push_str("  ret i32 0\n");
            } else {
                if main_is_stackless {
                    let ret_storage = llvm_storage_ty(module, res_ty)?;
                    let ret_al_sfx = over_align_suffix(module, res_ty)?;
                    let _ = writeln!(
                        defs_buf,
                        "  %__mret_slot = alloca {ret_storage}{ret_al_sfx}"
                    );
                    if let Some((ref fty, fal)) = main_stack_frame {
                        let fal_sfx = frame_align_sfx(fal);
                        let _ = writeln!(defs_buf, "  %__mf = alloca {fty}{fal_sfx}");
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_init_{sym}(ptr %__mf)");
                        let _ = writeln!(
                            defs_buf,
                            "  %__mst = call i32 @__zil_async_block_on(ptr %__mf, ptr @__zil_frame_poll_{sym}, ptr %__mret_slot)"
                        );
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_deinit_{sym}(ptr %__mf)");
                    } else {
                        let _ = writeln!(defs_buf, "  %__mf = call ptr @__zil_frame_new_{sym}()");
                        let _ = writeln!(
                            defs_buf,
                            "  %__mst = call i32 @__zil_async_block_on(ptr %__mf, ptr @__zil_frame_poll_{sym}, ptr %__mret_slot)"
                        );
                        let _ =
                            writeln!(defs_buf, "  call void @__zil_frame_drop_{sym}(ptr %__mf)");
                    }
                    let _ = writeln!(defs_buf, "  %r = load {ret}, ptr %__mret_slot");
                } else {
                    let _ = writeln!(defs_buf, "  %r = call {ret} @{sym}()");
                }
                if self.test_harness {
                    match classify_test_value_exit(module, res_ty) {
                        Some(TestExitKind::Void) => {
                            defs_buf.push_str("  ret i32 0\n");
                        }
                        Some(TestExitKind::Bool) => {
                            defs_buf.push_str("  %__test_exit = select i1 %r, i32 0, i32 1\n");
                            defs_buf.push_str("  ret i32 %__test_exit\n");
                        }
                        Some(TestExitKind::Int(int_llvm)) => {
                            emit_test_int_exit(&mut defs_buf, "%r", int_llvm);
                        }
                        None => {
                            return Err(BodyEmitError::new(format!(
                                "unsupported test return type for `{sym}`"
                            )));
                        }
                    }
                } else if ret == "i32" {
                    if self.custom_entry {
                        defs_buf.push_str("  %ext = sext i32 %r to i64\n");
                        defs_buf.push_str(
                            "  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %ext)\n",
                        );
                        defs_buf.push_str("  ret i32 0\n");
                    } else {
                        defs_buf.push_str("  ret i32 %r\n");
                    }
                } else if ret == "i64" {
                    if self.custom_entry {
                        defs_buf.push_str(
                            "  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %r)\n",
                        );
                        defs_buf.push_str("  ret i32 0\n");
                    } else {
                        defs_buf.push_str("  %t = trunc i64 %r to i32\n  ret i32 %t\n");
                    }
                } else if ret == "i1" {
                    defs_buf.push_str("  %t = zext i1 %r to i32\n  ret i32 %t\n");
                } else {
                    defs_buf.push_str("  ret i32 0\n");
                }
            }
            defs_buf.push_str("}\n");
            if !main_extra_defs.is_empty() {
                defs_buf.push_str(&main_extra_defs);
            }
        }

        // 2. Assemble unit with minimal referenced statics and minimal cross-unit decls.
        let mut out = String::with_capacity(
            self.header.len()
                + inline_frames.type_defs.len()
                + self.runtime_defs.len()
                + self.foreign_header.len()
                + defs_buf.len()
                + 512,
        );
        out.push_str(&self.header);
        if unit_idx == 0 && self.reach.uses_vec {
            refs.llvm_intrinsics
                .insert("declare { i64, i1 } @llvm.smul.with.overflow.i64(i64, i64)");
        }
        for decl in &refs.llvm_intrinsics {
            let _ = writeln!(out, "{decl}");
        }
        out.push_str(&inline_frames.type_defs);
        if !refs.statics.is_empty() {
            refs.statics
                .sort_by(|&a, &b| self.static_syms[a].cmp(&self.static_syms[b]));
            let mut emitted_static_syms = std::collections::HashSet::new();
            for &sidx in &refs.statics {
                let ssym = &self.static_syms[sidx];
                if emitted_static_syms.insert(ssym.as_str()) {
                    let bytes = &module.statics[sidx];
                    let escaped = escape_llvm_bytes(bytes);
                    let _ = writeln!(
                        out,
                        "@{ssym} = private unnamed_addr constant [{} x i8] c\"{escaped}\", align 1",
                        bytes.len()
                    );
                }
            }
            out.push('\n');
        }
        if unit_idx == 0 {
            out.push_str(&self.runtime_defs);
        } else {
            out.push_str(&self.runtime_decls);
        }
        out.push_str(&self.foreign_header);

        if self.actual_units > 1 {
            refs.fns.sort_by(|&a, &b| self.syms[a].cmp(&self.syms[b]));
            refs.fns.dedup();
            let mut wrote_decl = false;
            for &idx in &refs.fns {
                if self.reach.fns[idx] && self.unit_of_fn[idx] != unit_idx {
                    if self.stackless_suspends.get(idx).copied().unwrap_or(false) {
                        emit_stackless_function_decls(
                            module,
                            &module.functions[idx],
                            &self.syms[idx],
                            &mut out,
                        )?;
                    } else {
                        emit_function_decl(
                            module,
                            &module.functions[idx],
                            &self.syms[idx],
                            &mut out,
                        )?;
                    }
                    wrote_decl = true;
                }
            }
            if !refs.c_callback_wrappers.is_empty() {
                refs.c_callback_wrappers
                    .sort_by(|&a, &b| self.syms[a].cmp(&self.syms[b]));
                refs.c_callback_wrappers.dedup();
                for &idx in &refs.c_callback_wrappers {
                    if self.reach.fns[idx] && self.unit_of_fn[idx] != unit_idx {
                        emit_c_callback_wrapper_decl(
                            module,
                            &module.functions[idx],
                            &self.syms[idx],
                            self.target,
                            &mut out,
                        )?;
                        wrote_decl = true;
                    }
                }
            }
            if unit_idx != 0 && !refs.dyns.is_empty() {
                refs.dyns.sort_unstable();
                refs.dyns.dedup();
                for &i in &refs.dyns {
                    if !self.reach.dyn_impls[i] {
                        continue;
                    }
                    let dimpl = &module.dyn_impls[i];
                    let n = module
                        .tys
                        .get_dyn(dimpl.dyn_id)
                        .map_or(dimpl.methods.len() + 1, |def| {
                            vtable_slot_offset(def, def.slots.len())
                        });
                    let _ = writeln!(out, "@__zil_vtable_{i} = external constant [{n} x ptr]");
                    wrote_decl = true;
                }
            }
            if wrote_decl {
                out.push('\n');
            }
        }

        out.push_str(&defs_buf);
        refs.tbaa.write_ir(&mut out);
        Ok(out)
    }

    /// Emits LLVM 23 IR for every CGU in parallel.
    pub fn emit_all_units_ir(&self) -> Result<Vec<String>, BodyEmitError> {
        let actual_units = self.actual_units;
        let workers = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .clamp(1, 16)
            .min(actual_units);
        let mut units = Vec::with_capacity(actual_units);
        if workers <= 1 || actual_units <= 2 {
            for unit_idx in 0..actual_units {
                units.push(self.emit_unit_ir(unit_idx)?);
            }
        } else {
            use std::sync::Mutex;
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

            let next_idx = AtomicUsize::new(0);
            let any_failed = AtomicBool::new(false);
            let slots: Vec<Mutex<Option<Result<String, BodyEmitError>>>> =
                (0..actual_units).map(|_| Mutex::new(None)).collect();
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        loop {
                            if any_failed.load(Ordering::Relaxed) {
                                break;
                            }
                            let unit_idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            if unit_idx >= actual_units {
                                break;
                            }
                            let res = self.emit_unit_ir(unit_idx);
                            if res.is_err() {
                                any_failed.store(true, Ordering::Relaxed);
                            }
                            if let Ok(mut guard) = slots[unit_idx].lock() {
                                *guard = Some(res);
                            }
                        }
                    });
                }
            });
            for (unit_idx, slot) in slots.into_iter().enumerate() {
                match slot.into_inner().ok().flatten() {
                    Some(Ok(ir)) => units.push(ir),
                    Some(Err(err)) => return Err(err),
                    None => units.push(self.emit_unit_ir(unit_idx)?),
                }
            }
        }

        Ok(units)
    }
}

#[derive(Default)]
struct UnitRefs {
    fns: Vec<usize>,
    c_callback_wrappers: Vec<usize>,
    dyns: Vec<usize>,
    statics: Vec<usize>,
    slot_dtors: Vec<TyId>,
    llvm_intrinsics: std::collections::BTreeSet<&'static str>,
    tbaa: TbaaTable,
}

/// Target-specific LLVM parameter/return extension attribute for `extern "C"` ABI boundaries.
///
/// Matches Clang's emitted LLVM IR per `ResolvedTarget`:
/// - `LinuxX64` (SysV x86_64) & `Wasm32Unknown`: narrow signed integers (`i8`/`i16`) require
///   `signext`; narrow unsigned integers (`u8`/`u16`) and `bool` (`i1`) require `zeroext` on
///   both parameters and return values.
/// - `WindowsX64` (Win64 x64 MSVC): narrow integers (`i8`/`u8`/`i16`/`u16`) carry no
///   `signext`/`zeroext` attribute; `bool` (`i1`) requires `zeroext`.
pub(super) fn c_abi_ext_attr(
    target: zil_base::ResolvedTarget,
    tys: &TyTable,
    ty: TyId,
) -> Option<&'static str> {
    match tys.get(ty) {
        Some(TyKind::Bool) => Some("zeroext"),
        Some(TyKind::Int(IntTy::I8 | IntTy::I16)) => match target {
            zil_base::ResolvedTarget::LinuxX64 | zil_base::ResolvedTarget::Wasm32Unknown => {
                Some("signext")
            }
            zil_base::ResolvedTarget::WindowsX64 => None,
        },
        Some(TyKind::Int(IntTy::U8 | IntTy::U16)) => match target {
            zil_base::ResolvedTarget::LinuxX64 | zil_base::ResolvedTarget::Wasm32Unknown => {
                Some("zeroext")
            }
            zil_base::ResolvedTarget::WindowsX64 => None,
        },
        _ => None,
    }
}

pub(super) fn c_abi_ret_prefix(
    target: zil_base::ResolvedTarget,
    tys: &TyTable,
    ty: TyId,
) -> &'static str {
    match c_abi_ext_attr(target, tys, ty) {
        Some("signext") => "signext ",
        Some("zeroext") => "zeroext ",
        _ => "",
    }
}

pub(super) fn c_abi_param_suffix(
    target: zil_base::ResolvedTarget,
    tys: &TyTable,
    ty: TyId,
) -> &'static str {
    match c_abi_ext_attr(target, tys, ty) {
        Some("signext") => " signext",
        Some("zeroext") => " zeroext",
        _ => "",
    }
}

pub(super) fn c_abi_sig_needs_ext(
    target: zil_base::ResolvedTarget,
    tys: &TyTable,
    params: &[TyId],
    result: TyId,
) -> bool {
    c_abi_ext_attr(target, tys, result).is_some()
        || params
            .iter()
            .any(|&p| c_abi_ext_attr(target, tys, p).is_some())
}

pub(super) fn c_callback_wrapper_sym(fn_sym: &str) -> String {
    format!("__zil_c_cb_{fn_sym}")
}

/// Resolves the static `FnId` referenced by a `c_callback(fn_name)` operand in Body IR.
pub(super) fn resolve_c_callback_fn_id(
    body: &zil_ir::body::Body,
    cur_block_idx: usize,
    op: &Operand,
) -> Option<FnId> {
    let mut loc = match op {
        Operand::Copy(p) | Operand::Move(p) if p.projections.is_empty() => match p.root {
            PlaceRoot::Local(id) => id,
            PlaceRoot::Capture(_) => return None,
        },
        Operand::Copy(_) | Operand::Move(_) | Operand::Const(_) | Operand::Pooled(_) => {
            return None;
        }
    };
    for _ in 0..8 {
        let mut found_in_cur = None;
        if let Some(block) = body.blocks.get(cur_block_idx) {
            for inst in block.instructions.iter().rev() {
                if let InstructionKind::Assign { dest, value } = &inst.kind
                    && dest.projections.is_empty()
                    && matches!(dest.root, PlaceRoot::Local(id) if id == loc)
                {
                    found_in_cur = Some(value);
                    break;
                }
            }
        }
        let assign_val = found_in_cur.or_else(|| {
            let mut single: Option<&Rvalue> = None;
            for block in &body.blocks {
                for inst in &block.instructions {
                    if let InstructionKind::Assign { dest, value } = &inst.kind
                        && dest.projections.is_empty()
                        && matches!(dest.root, PlaceRoot::Local(id) if id == loc)
                    {
                        if single.is_some() {
                            return None;
                        }
                        single = Some(value);
                    }
                }
            }
            single
        })?;
        match assign_val {
            Rvalue::FnRef(fid) => return Some(*fid),
            Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) if p.projections.is_empty() => {
                match p.root {
                    PlaceRoot::Local(next) => loc = next,
                    PlaceRoot::Capture(_) => return None,
                }
            }
            Rvalue::Use(_)
            | Rvalue::Ref { .. }
            | Rvalue::Reserve { .. }
            | Rvalue::SliceRef { .. }
            | Rvalue::AddrOf { .. }
            | Rvalue::PtrCast { .. }
            | Rvalue::PtrAdd { .. }
            | Rvalue::UnsizeDyn { .. }
            | Rvalue::Aggregate { .. }
            | Rvalue::ErrorUnion { .. }
            | Rvalue::Unary { .. }
            | Rvalue::Binary { .. }
            | Rvalue::Convert { .. }
            | Rvalue::Discriminant(_)
            | Rvalue::ErrorArm(_)
            | Rvalue::Len(_)
            | Rvalue::ForeignFnRef(_)
            | Rvalue::StaticUtf(_) => return None,
        }
    }
    None
}

pub(super) fn compute_c_callback_wrappers_needed(
    module: &Module,
    reachable_fns: &[bool],
    target: zil_base::ResolvedTarget,
) -> Vec<bool> {
    let mut needed = vec![false; module.functions.len()];
    for (idx, func) in module.functions.iter().enumerate() {
        if !reachable_fns.get(idx).copied().unwrap_or(false) {
            continue;
        }
        for (bidx, block) in func.body.blocks.iter().enumerate() {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::CCallback),
                args,
                ..
            } = &block.terminator
                && let Some(arg0) = args.first()
                && let Some(fid) = resolve_c_callback_fn_id(&func.body, bidx, arg0)
                && let Some(target_fn) = module.functions.get(fid.index())
                && c_abi_sig_needs_ext(
                    target,
                    &module.tys,
                    &target_fn.sig.params,
                    target_fn.sig.result,
                )
            {
                needed[fid.index()] = true;
            }
        }
    }
    needed
}

fn emit_c_callback_wrapper_decl(
    module: &Module,
    func: &Function,
    sym: &str,
    target: zil_base::ResolvedTarget,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let wsym = c_callback_wrapper_sym(sym);
    let ret = llvm_ty(module, func.sig.result)?;
    let ret_ext = if ret == "void" {
        ""
    } else {
        c_abi_ret_prefix(target, &module.tys, func.sig.result)
    };
    let mut param_tys = Vec::with_capacity(func.sig.params.len());
    for &pt in &func.sig.params {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            let ext = c_abi_param_suffix(target, &module.tys, pt);
            param_tys.push(format!("{lt}{ext}"));
        }
    }
    let _ = writeln!(
        out,
        "declare {ret_ext}{ret} @{wsym}({})",
        param_tys.join(", ")
    );
    Ok(())
}

fn emit_c_callback_wrapper_def(
    module: &Module,
    func: &Function,
    sym: &str,
    target: zil_base::ResolvedTarget,
    internalize: bool,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let wsym = c_callback_wrapper_sym(sym);
    let ret = llvm_ty(module, func.sig.result)?;
    let ret_ext = if ret == "void" {
        ""
    } else {
        c_abi_ret_prefix(target, &module.tys, func.sig.result)
    };
    let mut param_sigs = Vec::with_capacity(func.sig.params.len());
    let mut call_args = Vec::with_capacity(func.sig.params.len());
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            let ext = c_abi_param_suffix(target, &module.tys, pt);
            param_sigs.push(format!("{lt}{ext} %p{i}"));
            call_args.push(format!("{lt} %p{i}"));
        }
    }
    let linkage = if internalize { "internal " } else { "" };
    let _ = writeln!(
        out,
        "define {linkage}{ret_ext}{ret} @{wsym}({}) {{",
        param_sigs.join(", ")
    );
    out.push_str("entry:\n");
    if ret == "void" {
        let _ = writeln!(out, "  call void @{sym}({})", call_args.join(", "));
        out.push_str("  ret void\n");
    } else {
        let _ = writeln!(out, "  %r = call {ret} @{sym}({})", call_args.join(", "));
        let _ = writeln!(out, "  ret {ret} %r");
    }
    out.push_str("}\n");
    Ok(())
}

fn fn_module_key(name: &str) -> &str {
    let head = name.split("::").next().unwrap_or(name);
    let base = head.split(".__closure_").next().unwrap_or(head);
    base.rsplit_once('.').map_or("", |(m, _)| m)
}

/// Deterministic 64-bit hash (FNV-1a + Murmur3 fmix64 finalizer) for stable
/// module-to-CGU bucketing independent of total module count or import order.
fn stable_module_hash(key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in key.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    h
}

fn compute_stable_fn_symbols(module: &Module) -> Vec<String> {
    let mut sanitized_names: Vec<String> = Vec::with_capacity(module.functions.len());
    let mut counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(module.functions.len());
    for f in &module.functions {
        let s = sanitize_symbol(&f.name);
        *counts.entry(s.clone()).or_insert(0) += 1;
        sanitized_names.push(s);
    }
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(module.functions.len());
    for s in sanitized_names {
        let total = counts[&s];
        if total == 1 {
            out.push(format!("__zil_fn_{s}"));
        } else {
            let ord = seen.entry(s.clone()).or_insert(0);
            let cur = *ord;
            *ord += 1;
            out.push(format!("__zil_fn_{s}_{cur}"));
        }
    }
    out
}

fn compute_stable_static_symbols(module: &Module) -> Vec<String> {
    module
        .statics
        .iter()
        .map(|bytes| {
            let hex = zil_base::Fingerprint::of(bytes).to_hex();
            format!("__zil_str_{hex}")
        })
        .collect()
}

fn sanitize_symbol(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn escape_llvm_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        let _ = write!(out, "\\{b:02X}");
    }
    out
}

fn llvm_int_ty(i: IntTy, pointer_bits: u32) -> &'static str {
    match i {
        IntTy::I8 | IntTy::U8 => "i8",
        IntTy::I16 | IntTy::U16 => "i16",
        IntTy::I32 | IntTy::U32 => "i32",
        IntTy::I64 | IntTy::U64 => "i64",
        IntTy::Isize | IntTy::Usize => {
            if pointer_bits == 32 {
                "i32"
            } else {
                "i64"
            }
        }
    }
}

/// Returns `(inner_ty, llvm_ty_str, zero_const_str)` when `adt`/`args` is a
/// niche-zero `Option<T>` (`T^&?`, `T~&?`, `T@?` native/u32/u16; `zil_scope.md §3.3, §4.4, §11`).
fn niche_zero_option(
    tys: &TyTable,
    adt: zil_ir::body::AdtId,
    args: zil_ir::body::ArgsId,
) -> Option<(TyId, &'static str, &'static str)> {
    if !tys.is_option_adt(adt) {
        return None;
    }
    let ga = tys.get_args(args)?;
    let &inner = ga.tys.first()?;
    match tys.get(inner) {
        Some(TyKind::RawPtr { .. }) => Some((inner, "ptr", "null")),
        Some(TyKind::ScopePtr {
            addr: ScopeAddr::Native,
            pointee,
            ..
        }) if !matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) => {
            Some((inner, "ptr", "null"))
        }
        Some(TyKind::ScopePtr {
            addr: ScopeAddr::U32,
            pointee,
            ..
        }) if !matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) => Some((inner, "i32", "0")),
        Some(TyKind::ScopePtr {
            addr: ScopeAddr::U16,
            pointee,
            ..
        }) if !matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) => Some((inner, "i16", "0")),
        _ => None,
    }
}

fn llvm_ty(module: &Module, id: TyId) -> Result<String, BodyEmitError> {
    llvm_ty_with_layout(
        &module.tys,
        module.target.target.layout(),
        id,
        &mut Vec::new(),
    )
}

fn llvm_storage_ty(module: &Module, id: TyId) -> Result<String, BodyEmitError> {
    llvm_storage_ty_with_layout(
        &module.tys,
        module.target.target.layout(),
        id,
        &mut Vec::new(),
    )
}

#[derive(Clone, Debug)]
pub(super) struct LlvmSeqLayout {
    pub(super) llvm_ty: String,
    pub(super) size: u64,
    pub(super) align: u64,
    pub(super) llvm_abi_align: u64,
    pub(super) llvm_indices: Vec<usize>,
}

pub(super) fn heap_default_align(layout: zil_base::TargetLayout) -> u64 {
    if layout.pointer_bytes() >= 8 { 16 } else { 8 }
}

pub(super) fn type_storage_size_align(
    module: &Module,
    id: TyId,
) -> Result<(u64, u64), BodyEmitError> {
    target_storage_size_align(
        &module.tys,
        module.target.target.layout(),
        id,
        &mut Vec::new(),
    )
}

pub(super) fn type_needs_aligned_heap(module: &Module, id: TyId) -> Result<bool, BodyEmitError> {
    let (_, al) = type_storage_size_align(module, id)?;
    Ok(al > heap_default_align(module.target.target.layout()))
}

pub(super) fn over_align_suffix(module: &Module, id: TyId) -> Result<String, BodyEmitError> {
    let layout = module.target.target.layout();
    let (_, sem_al) = target_storage_size_align(&module.tys, layout, id, &mut Vec::new())?;
    let llvm_al = target_llvm_abi_align(&module.tys, layout, id, &mut Vec::new());
    if sem_al > llvm_al {
        Ok(format!(", align {sem_al}"))
    } else {
        Ok(String::new())
    }
}

fn target_llvm_abi_align(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    id: TyId,
    seen: &mut Vec<TyId>,
) -> u64 {
    let ptr_al = u64::from(layout.pointer_abi_align);
    if seen.contains(&id) {
        return ptr_al;
    }
    seen.push(id);
    let res = match tys.get(id) {
        None | Some(TyKind::Unit | TyKind::Never | TyKind::Bool) => 1,
        Some(TyKind::Int(i)) => match i {
            IntTy::I8 | IntTy::U8 => 1,
            IntTy::I16 | IntTy::U16 => 2,
            IntTy::I32 | IntTy::U32 => 4,
            IntTy::I64 | IntTy::U64 => 8,
            IntTy::Isize | IntTy::Usize => ptr_al,
        },
        Some(TyKind::Float(FloatTy::F32)) => 4,
        Some(TyKind::Float(FloatTy::F64)) => 8,
        Some(TyKind::Ref { pointee, .. }) => match tys.get(*pointee) {
            Some(TyKind::Slice(_)) => layout.slice_size_align().1,
            _ => ptr_al,
        },
        Some(TyKind::ScopePtr { addr, pointee, .. }) => {
            if matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) {
                ptr_al
            } else {
                match addr {
                    ScopeAddr::Native => ptr_al,
                    ScopeAddr::U32 => 4,
                    ScopeAddr::U16 => 2,
                }
            }
        }
        Some(
            TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Param(_)
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. },
        ) => ptr_al,
        Some(TyKind::Slice(_)) => layout.slice_size_align().1,
        Some(TyKind::Opaque(op)) => match op {
            OpaqueTy::Vec { .. } | OpaqueTy::VecIntoIter { .. } => layout.vec_size_align().1,
            OpaqueTy::Cell { inner } => target_llvm_abi_align(tys, layout, *inner, seen),
            OpaqueTy::SyncCell(_) | OpaqueTy::PoolKey { .. } => 8,
            OpaqueTy::Mutex { .. }
            | OpaqueTy::MutexGuard { .. }
            | OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. }
            | OpaqueTy::ScopeArena { .. }
            | OpaqueTy::Pool { .. }
            | OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTask { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::AsyncTaskReservation { .. }
            | OpaqueTy::SerialExec => ptr_al,
        },
        Some(TyKind::Array { element, .. }) => target_llvm_abi_align(tys, layout, *element, seen),
        Some(TyKind::Tuple(elems)) => elems
            .iter()
            .map(|&e| target_llvm_abi_align(tys, layout, e, seen))
            .max()
            .unwrap_or(1),
        Some(TyKind::ErrorUnion { ok, err }) => target_llvm_abi_align(tys, layout, *ok, seen)
            .max(target_llvm_abi_align(tys, layout, *err, seen))
            .max(1),
        Some(TyKind::Adt { adt, args }) => {
            if let Some((_, lt, _)) = niche_zero_option(tys, *adt, *args) {
                match lt {
                    "ptr" => ptr_al,
                    "i32" => 4,
                    "i16" => 2,
                    _ => ptr_al,
                }
            } else if let Some(def) = tys.get_adt(*adt) {
                match def.kind {
                    AdtKind::Record => def
                        .variants
                        .first()
                        .map(|v| {
                            v.fields
                                .iter()
                                .map(|f| {
                                    let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                                    target_llvm_abi_align(tys, layout, fty, seen)
                                })
                                .max()
                                .unwrap_or(1)
                        })
                        .unwrap_or(1),
                    AdtKind::Enum => def
                        .variants
                        .iter()
                        .flat_map(|v| v.fields.iter())
                        .map(|f| {
                            let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                            target_llvm_abi_align(tys, layout, fty, seen)
                        })
                        .max()
                        .unwrap_or(1)
                        .max(4),
                }
            } else {
                ptr_al
            }
        }
        Some(TyKind::Closure { def, args }) => tys
            .closure(*def)
            .map(|cdef| {
                cdef.captures
                    .iter()
                    .map(|&c| {
                        let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                        target_llvm_abi_align(tys, layout, cty, seen)
                    })
                    .max()
                    .unwrap_or(1)
            })
            .unwrap_or(ptr_al),
    };
    seen.pop();
    res
}

fn compute_llvm_seq_layout(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    items: &[TyId],
    min_align: u64,
    empty_byte: bool,
    seen: &mut Vec<TyId>,
) -> Result<LlvmSeqLayout, BodyEmitError> {
    let mut parts: Vec<String> = Vec::with_capacity(items.len() + 2);
    let mut llvm_indices: Vec<usize> = Vec::with_capacity(items.len());
    let mut off = 0u64;
    let mut max_al = 1u64;
    let mut max_llvm_al = 1u64;

    if items.is_empty() && empty_byte {
        parts.push("i8".into());
        off = 1;
    } else {
        for &ft in items {
            let (f_sz, f_al) = target_storage_size_align(tys, layout, ft, seen)?;
            let f_llvm_al = target_llvm_abi_align(tys, layout, ft, seen);
            let f_llvm_ty = llvm_storage_ty_with_layout(tys, layout, ft, seen)?;
            let llvm_off = align_up_u64(off, f_llvm_al);
            let sem_off = align_up_u64(off, f_al);
            if sem_off > llvm_off {
                let pad = sem_off - off;
                parts.push(format!("[{pad} x i8]"));
            }
            llvm_indices.push(parts.len());
            parts.push(f_llvm_ty);
            off = sem_off
                .checked_add(f_sz)
                .ok_or_else(|| BodyEmitError::new("struct layout size overflow"))?;
            max_al = max_al.max(f_al);
            max_llvm_al = max_llvm_al.max(f_llvm_al);
        }
    }

    let final_al = max_al.max(min_align.max(1));
    let final_sz = align_up_u64(off, final_al);
    let llvm_natural_sz = align_up_u64(off, max_llvm_al);
    if final_sz > llvm_natural_sz {
        let tail_pad = final_sz - off;
        parts.push(format!("[{tail_pad} x i8]"));
    }

    let llvm_ty = if parts.is_empty() {
        "{}".to_string()
    } else {
        format!("{{ {} }}", parts.join(", "))
    };
    Ok(LlvmSeqLayout {
        llvm_ty,
        size: final_sz,
        align: final_al,
        llvm_abi_align: max_llvm_al,
        llvm_indices,
    })
}

struct EnumLlvmLayout {
    llvm_ty: String,
    variant_slots: Vec<usize>,
    variant_layouts: Vec<Option<LlvmSeqLayout>>,
}

fn compute_enum_llvm_layout(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    def: &zil_ir::body::AdtDef,
    args: zil_ir::body::ArgsId,
    seen: &mut Vec<TyId>,
) -> Result<EnumLlvmLayout, BodyEmitError> {
    let mut parts: Vec<String> = vec!["i32".to_string()];
    let mut variant_slots: Vec<usize> = Vec::with_capacity(def.variants.len());
    let mut variant_layouts: Vec<Option<LlvmSeqLayout>> = Vec::with_capacity(def.variants.len());
    let mut off = 4u64;
    let mut max_al = 4u64;
    let mut max_llvm_al = 4u64;

    for v in &def.variants {
        if v.fields.is_empty() {
            variant_slots.push(parts.len());
            parts.push("i8".into());
            variant_layouts.push(None);
            off = off
                .checked_add(1)
                .ok_or_else(|| BodyEmitError::new("enum layout overflow"))?;
        } else {
            let ftys: Vec<TyId> = v
                .fields
                .iter()
                .map(|f| tys.subst_lookup(f.ty, args).unwrap_or(f.ty))
                .collect();
            let vlay = compute_llvm_seq_layout(tys, layout, &ftys, 1, true, seen)?;
            let llvm_off = align_up_u64(off, vlay.llvm_abi_align);
            let sem_off = align_up_u64(off, vlay.align);
            if sem_off > llvm_off {
                let pad = sem_off - off;
                parts.push(format!("[{pad} x i8]"));
            }
            variant_slots.push(parts.len());
            parts.push(vlay.llvm_ty.clone());
            off = sem_off
                .checked_add(vlay.size)
                .ok_or_else(|| BodyEmitError::new("enum layout overflow"))?;
            max_al = max_al.max(vlay.align);
            max_llvm_al = max_llvm_al.max(vlay.llvm_abi_align);
            variant_layouts.push(Some(vlay));
        }
    }

    let final_al = max_al.max(u64::from(def.min_align.unwrap_or(1)));
    let final_sz = align_up_u64(off, final_al);
    let llvm_natural_sz = align_up_u64(off, max_llvm_al);
    if final_sz > llvm_natural_sz {
        let tail_pad = final_sz - off;
        parts.push(format!("[{tail_pad} x i8]"));
    }

    Ok(EnumLlvmLayout {
        llvm_ty: format!("{{ {} }}", parts.join(", ")),
        variant_slots,
        variant_layouts,
    })
}

struct ErrorUnionLlvmLayout {
    llvm_ty: String,
    ok_slot: usize,
    err_slot: usize,
}

fn compute_error_union_llvm_layout(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    ok: TyId,
    err: TyId,
    seen: &mut Vec<TyId>,
) -> Result<ErrorUnionLlvmLayout, BodyEmitError> {
    let (osz, oal) = target_storage_size_align(tys, layout, ok, seen)?;
    let (esz, eal) = target_storage_size_align(tys, layout, err, seen)?;
    let o_llvm_al = target_llvm_abi_align(tys, layout, ok, seen);
    let e_llvm_al = target_llvm_abi_align(tys, layout, err, seen);
    let ok_t = llvm_storage_ty_with_layout(tys, layout, ok, seen)?;
    let err_t = llvm_storage_ty_with_layout(tys, layout, err, seen)?;

    let mut parts = vec!["i1".to_string()];
    let mut off = 1u64;
    let o_llvm_off = align_up_u64(off, o_llvm_al);
    let o_sem_off = align_up_u64(off, oal);
    if o_sem_off > o_llvm_off {
        parts.push(format!("[{} x i8]", o_sem_off - off));
    }
    let ok_slot = parts.len();
    parts.push(ok_t);
    off = o_sem_off
        .checked_add(osz)
        .ok_or_else(|| BodyEmitError::new("error union layout overflow"))?;

    let e_llvm_off = align_up_u64(off, e_llvm_al);
    let e_sem_off = align_up_u64(off, eal);
    if e_sem_off > e_llvm_off {
        parts.push(format!("[{} x i8]", e_sem_off - off));
    }
    let err_slot = parts.len();
    parts.push(err_t);
    off = e_sem_off
        .checked_add(esz)
        .ok_or_else(|| BodyEmitError::new("error union layout overflow"))?;

    let max_al = 1u64.max(oal).max(eal);
    let max_llvm_al = 1u64.max(o_llvm_al).max(e_llvm_al);
    let final_sz = align_up_u64(off, max_al);
    let llvm_natural_sz = align_up_u64(off, max_llvm_al);
    if final_sz > llvm_natural_sz {
        parts.push(format!("[{} x i8]", final_sz - off));
    }

    Ok(ErrorUnionLlvmLayout {
        llvm_ty: format!("{{ {} }}", parts.join(", ")),
        ok_slot,
        err_slot,
    })
}

pub(super) fn record_field_llvm_idx(
    module: &Module,
    adt: zil_ir::body::AdtId,
    args: zil_ir::body::ArgsId,
    field_idx: usize,
) -> Result<usize, BodyEmitError> {
    let def = module
        .tys
        .get_adt(adt)
        .ok_or_else(|| BodyEmitError::new("missing ADT"))?;
    let fields = def
        .variants
        .first()
        .map(|v| v.fields.as_slice())
        .unwrap_or(&[]);
    let ftys: Vec<TyId> = fields
        .iter()
        .map(|f| module.tys.subst_lookup(f.ty, args).unwrap_or(f.ty))
        .collect();
    let lay = compute_llvm_seq_layout(
        &module.tys,
        module.target.target.layout(),
        &ftys,
        u64::from(def.min_align.unwrap_or(1)),
        true,
        &mut Vec::new(),
    )?;
    lay.llvm_indices
        .get(field_idx)
        .copied()
        .ok_or_else(|| BodyEmitError::new("record field index out of bounds"))
}

pub(super) fn enum_variant_llvm_slot_and_field(
    module: &Module,
    adt: zil_ir::body::AdtId,
    args: zil_ir::body::ArgsId,
    variant_idx: usize,
    field_idx: usize,
) -> Result<(usize, usize), BodyEmitError> {
    let def = module
        .tys
        .get_adt(adt)
        .ok_or_else(|| BodyEmitError::new("missing ADT"))?;
    let elay = compute_enum_llvm_layout(
        &module.tys,
        module.target.target.layout(),
        def,
        args,
        &mut Vec::new(),
    )?;
    let v_slot = elay
        .variant_slots
        .get(variant_idx)
        .copied()
        .ok_or_else(|| BodyEmitError::new("enum variant index out of bounds"))?;
    let f_slot = elay
        .variant_layouts
        .get(variant_idx)
        .and_then(|opt| opt.as_ref())
        .and_then(|vl| vl.llvm_indices.get(field_idx).copied())
        .ok_or_else(|| BodyEmitError::new("enum variant field index out of bounds"))?;
    Ok((v_slot, f_slot))
}

pub(super) fn enum_variant_llvm_layout(
    module: &Module,
    adt: zil_ir::body::AdtId,
    args: zil_ir::body::ArgsId,
    variant_idx: usize,
) -> Result<(usize, Option<LlvmSeqLayout>), BodyEmitError> {
    let def = module
        .tys
        .get_adt(adt)
        .ok_or_else(|| BodyEmitError::new("missing ADT"))?;
    let elay = compute_enum_llvm_layout(
        &module.tys,
        module.target.target.layout(),
        def,
        args,
        &mut Vec::new(),
    )?;
    let v_slot = elay
        .variant_slots
        .get(variant_idx)
        .copied()
        .ok_or_else(|| BodyEmitError::new("enum variant index out of bounds"))?;
    let v_lay = elay.variant_layouts.into_iter().nth(variant_idx).flatten();
    Ok((v_slot, v_lay))
}

pub(super) fn tuple_field_llvm_idx(
    module: &Module,
    elems: &[TyId],
    field_idx: usize,
) -> Result<usize, BodyEmitError> {
    let lay = compute_llvm_seq_layout(
        &module.tys,
        module.target.target.layout(),
        elems,
        1,
        false,
        &mut Vec::new(),
    )?;
    lay.llvm_indices
        .get(field_idx)
        .copied()
        .ok_or_else(|| BodyEmitError::new("tuple field index out of bounds"))
}

pub(super) fn error_union_arm_llvm_slot(
    module: &Module,
    ok: TyId,
    err: TyId,
    is_ok: bool,
) -> Result<usize, BodyEmitError> {
    let lay = compute_error_union_llvm_layout(
        &module.tys,
        module.target.target.layout(),
        ok,
        err,
        &mut Vec::new(),
    )?;
    Ok(if is_ok { lay.ok_slot } else { lay.err_slot })
}

pub(super) fn error_union_arm_llvm_slot_from_ty(
    module: &Module,
    eu_ty: TyId,
    is_ok: bool,
) -> Result<usize, BodyEmitError> {
    let Some(TyKind::ErrorUnion { ok, err }) = module.tys.get(eu_ty) else {
        return Err(BodyEmitError::new(
            "expected ErrorUnion type for arm slot lookup",
        ));
    };
    error_union_arm_llvm_slot(module, *ok, *err, is_ok)
}

pub(super) fn option_some_llvm_slot(
    module: &Module,
    opt_ty: TyId,
) -> Result<(usize, usize), BodyEmitError> {
    let Some(TyKind::Adt { adt, args }) = module.tys.get(opt_ty) else {
        return Err(BodyEmitError::new(
            "expected Option ADT for Some slot lookup",
        ));
    };
    enum_variant_llvm_slot_and_field(module, *adt, *args, 1, 0)
}

pub(super) fn closure_capture_llvm_layout(
    module: &Module,
    captures: &[TyId],
) -> Result<LlvmSeqLayout, BodyEmitError> {
    compute_llvm_seq_layout(
        &module.tys,
        module.target.target.layout(),
        captures,
        1,
        true,
        &mut Vec::new(),
    )
}

fn llvm_ty_with_layout(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    id: TyId,
    seen: &mut Vec<TyId>,
) -> Result<String, BodyEmitError> {
    let pointer_bits = layout.pointer_width.bits();
    let kind = tys
        .get(id)
        .ok_or_else(|| BodyEmitError::new(format!("missing type {id:?}")))?;
    Ok(match kind {
        TyKind::Unit | TyKind::Never => "void".into(),
        TyKind::Bool => "i1".into(),
        TyKind::Int(i) => llvm_int_ty(*i, pointer_bits).into(),
        TyKind::Float(FloatTy::F32) => "float".into(),
        TyKind::Float(FloatTy::F64) => "double".into(),
        TyKind::Ref { pointee, .. } => match tys.get(*pointee) {
            Some(TyKind::Slice(_)) => "{ ptr, i64 }".into(),
            Some(TyKind::Dyn { .. }) => "{ ptr, ptr }".into(),
            _ => "ptr".into(),
        },
        TyKind::ScopePtr { addr, pointee, .. } => {
            if matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) {
                match addr {
                    ScopeAddr::Native => "{ ptr, ptr }".into(),
                    ScopeAddr::U32 => "{ i32, ptr }".into(),
                    ScopeAddr::U16 => "{ i16, ptr }".into(),
                }
            } else {
                match addr {
                    ScopeAddr::Native => "ptr".into(),
                    ScopeAddr::U32 => "i32".into(),
                    ScopeAddr::U16 => "i16".into(),
                }
            }
        }
        TyKind::RawPtr { .. } => "ptr".into(),
        TyKind::Dyn { .. } | TyKind::BoxDyn { .. } => "{ ptr, ptr }".into(),
        TyKind::Opaque(OpaqueTy::SyncCell(_) | OpaqueTy::PoolKey { .. }) => "i64".into(),
        TyKind::Opaque(OpaqueTy::Cell { inner }) => {
            llvm_storage_ty_with_layout(tys, layout, *inner, seen)?
        }
        TyKind::Opaque(OpaqueTy::Vec { .. } | OpaqueTy::VecIntoIter { .. }) => {
            "{ ptr, i64, i64 }".into()
        }
        TyKind::FnPtr { .. } | TyKind::Opaque(_) => "ptr".into(),
        TyKind::Slice(_) => "{ ptr, i64 }".into(),
        TyKind::Array { element, length } => {
            let elem = llvm_storage_ty_with_layout(tys, layout, *element, seen)?;
            format!("[{length} x {elem}]")
        }
        TyKind::Tuple(items) => {
            if items.is_empty() {
                "void".into()
            } else {
                compute_llvm_seq_layout(tys, layout, items, 1, false, seen)?.llvm_ty
            }
        }
        TyKind::ErrorUnion { ok, err } => {
            compute_error_union_llvm_layout(tys, layout, *ok, *err, seen)?.llvm_ty
        }
        TyKind::Adt { adt, args } => {
            if let Some((_, lt, _)) = niche_zero_option(tys, *adt, *args) {
                return Ok(lt.into());
            }
            let def = tys
                .get_adt(*adt)
                .ok_or_else(|| BodyEmitError::new(format!("missing ADT {adt:?}")))?;
            match def.kind {
                AdtKind::Record => {
                    let fields = def
                        .variants
                        .first()
                        .map(|v| &v.fields)
                        .ok_or_else(|| BodyEmitError::new("ADT has no variant"))?;
                    let ftys: Vec<TyId> = fields
                        .iter()
                        .map(|f| tys.subst_lookup(f.ty, *args).unwrap_or(f.ty))
                        .collect();
                    compute_llvm_seq_layout(
                        tys,
                        layout,
                        &ftys,
                        u64::from(def.min_align.unwrap_or(1)),
                        true,
                        seen,
                    )?
                    .llvm_ty
                }
                AdtKind::Enum => compute_enum_llvm_layout(tys, layout, def, *args, seen)?.llvm_ty,
            }
        }
        TyKind::Closure { def, args } => {
            let cdef = tys
                .closure(*def)
                .ok_or_else(|| BodyEmitError::new(format!("missing closure {def:?}")))?;
            let ctys: Vec<TyId> = cdef
                .captures
                .iter()
                .map(|&cap| tys.subst_lookup(cap, *args).unwrap_or(cap))
                .collect();
            compute_llvm_seq_layout(tys, layout, &ctys, 1, true, seen)?.llvm_ty
        }
        TyKind::Param(_) => {
            return Err(BodyEmitError::new(
                "unmonomorphized generic type parameter in body IR",
            ));
        }
    })
}

fn llvm_storage_ty_with_layout(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    id: TyId,
    seen: &mut Vec<TyId>,
) -> Result<String, BodyEmitError> {
    let t = llvm_ty_with_layout(tys, layout, id, seen)?;
    if t == "void" { Ok("i8".into()) } else { Ok(t) }
}

/// Computes exact `(storage_size, storage_align)` matching LLVM's target data layout
/// for checked 32-bit index offset and linear-memory bounds calculation.
fn target_storage_size_align(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    id: TyId,
    seen: &mut Vec<TyId>,
) -> Result<(u64, u64), BodyEmitError> {
    if matches!(tys.get(id), None | Some(TyKind::Unit | TyKind::Never))
        || matches!(tys.get(id), Some(TyKind::Tuple(v)) if v.is_empty())
    {
        return Ok((1, 1));
    }
    target_ty_size_align(tys, layout, id, seen)
}

fn target_ty_size_align(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    id: TyId,
    seen: &mut Vec<TyId>,
) -> Result<(u64, u64), BodyEmitError> {
    let ptr_sz = u64::from(layout.pointer_bytes());
    let ptr_al = u64::from(layout.pointer_abi_align);
    let fat_ptr = (ptr_sz * 2, ptr_al);
    let slice_lay = layout.slice_size_align();
    let vec_lay = layout.vec_size_align();

    if seen.contains(&id) {
        return Ok((ptr_sz, ptr_al));
    }
    seen.push(id);
    let layout_seq = |items: &[TyId],
                      min_align: u64,
                      seen: &mut Vec<TyId>|
     -> Result<(u64, u64), BodyEmitError> {
        let mut off = 0u64;
        let mut max_al = min_align.max(1);
        for &ft in items {
            let (sz, al) = target_storage_size_align(tys, layout, ft, seen)?;
            max_al = max_al.max(al);
            off = align_up_u64(off, al);
            off = off
                .checked_add(sz)
                .ok_or_else(|| BodyEmitError::new("target type layout size overflow"))?;
        }
        Ok((align_up_u64(off, max_al), max_al))
    };

    let res = match tys.get(id) {
        None | Some(TyKind::Unit | TyKind::Never) => Ok((0, 1)),
        Some(TyKind::Bool) => Ok((1, 1)),
        Some(TyKind::Int(i)) => Ok(match i {
            IntTy::I8 | IntTy::U8 => (1, 1),
            IntTy::I16 | IntTy::U16 => (2, 2),
            IntTy::I32 | IntTy::U32 => (4, 4),
            IntTy::I64 | IntTy::U64 => (8, 8),
            IntTy::Isize | IntTy::Usize => (ptr_sz, ptr_al),
        }),
        Some(TyKind::Float(FloatTy::F32)) => Ok((4, 4)),
        Some(TyKind::Float(FloatTy::F64)) => Ok((8, 8)),
        Some(TyKind::Ref { pointee, .. }) => Ok(match tys.get(*pointee) {
            Some(TyKind::Slice(_)) => slice_lay,
            Some(TyKind::Dyn { .. }) => fat_ptr,
            _ => (ptr_sz, ptr_al),
        }),
        Some(TyKind::ScopePtr { addr, pointee, .. }) => {
            if matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) {
                Ok(fat_ptr)
            } else {
                Ok(match addr {
                    ScopeAddr::Native => (ptr_sz, ptr_al),
                    ScopeAddr::U32 => (4, 4),
                    ScopeAddr::U16 => (2, 2),
                })
            }
        }
        Some(TyKind::RawPtr { .. } | TyKind::FnPtr { .. } | TyKind::Param(_)) => {
            Ok((ptr_sz, ptr_al))
        }
        Some(TyKind::Slice(_)) => Ok(slice_lay),
        Some(TyKind::Dyn { .. } | TyKind::BoxDyn { .. }) => Ok(fat_ptr),
        Some(TyKind::Opaque(op)) => match op {
            OpaqueTy::Vec { .. } | OpaqueTy::VecIntoIter { .. } => Ok(vec_lay),
            OpaqueTy::Cell { inner } => target_storage_size_align(tys, layout, *inner, seen),
            OpaqueTy::SyncCell(_) | OpaqueTy::PoolKey { .. } => Ok((8, 8)),
            OpaqueTy::Mutex { .. }
            | OpaqueTy::MutexGuard { .. }
            | OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. }
            | OpaqueTy::ScopeArena { .. }
            | OpaqueTy::Pool { .. }
            | OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTask { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::AsyncTaskReservation { .. }
            | OpaqueTy::SerialExec => Ok((ptr_sz, ptr_al)),
        },
        Some(TyKind::Array { element, length }) => {
            let (es, ea) = target_storage_size_align(tys, layout, *element, seen)?;
            let stride = align_up_u64(es, ea);
            let total = stride
                .checked_mul(*length as u64)
                .ok_or_else(|| BodyEmitError::new("array layout size overflow"))?;
            Ok((total, ea))
        }
        Some(TyKind::Tuple(elems)) => {
            if elems.is_empty() {
                Ok((0, 1))
            } else {
                layout_seq(elems, 1, seen)
            }
        }
        Some(TyKind::ErrorUnion { ok, err }) => {
            let (osz, oal) = target_storage_size_align(tys, layout, *ok, seen)?;
            let (esz, eal) = target_storage_size_align(tys, layout, *err, seen)?;
            let mut off = 1u64;
            let mut max_al = 1u64.max(oal).max(eal);
            off = align_up_u64(off, oal);
            off = off
                .checked_add(osz)
                .ok_or_else(|| BodyEmitError::new("error union layout overflow"))?;
            off = align_up_u64(off, eal);
            off = off
                .checked_add(esz)
                .ok_or_else(|| BodyEmitError::new("error union layout overflow"))?;
            max_al = max_al.max(1);
            Ok((align_up_u64(off, max_al), max_al))
        }
        Some(TyKind::Adt { adt, args }) => {
            if let Some((_, lt, _)) = niche_zero_option(tys, *adt, *args) {
                Ok(match lt {
                    "ptr" => (ptr_sz, ptr_al),
                    "i32" => (4, 4),
                    "i16" => (2, 2),
                    _ => (ptr_sz, ptr_al),
                })
            } else if let Some(def) = tys.get_adt(*adt) {
                let min_al = u64::from(def.min_align.unwrap_or(1));
                match def.kind {
                    AdtKind::Record => {
                        let fields = def
                            .variants
                            .first()
                            .map(|v| v.fields.as_slice())
                            .unwrap_or(&[]);
                        if fields.is_empty() {
                            Ok((align_up_u64(1, min_al), min_al))
                        } else {
                            let ftys: Vec<TyId> = fields
                                .iter()
                                .map(|f| tys.subst_lookup(f.ty, *args).unwrap_or(f.ty))
                                .collect();
                            layout_seq(&ftys, min_al, seen)
                        }
                    }
                    AdtKind::Enum => {
                        let mut off = 4u64;
                        let mut max_al = 4u64.max(min_al);
                        for v in &def.variants {
                            let (vsz, val) = if v.fields.is_empty() {
                                (1, 1)
                            } else {
                                let ftys: Vec<TyId> = v
                                    .fields
                                    .iter()
                                    .map(|f| tys.subst_lookup(f.ty, *args).unwrap_or(f.ty))
                                    .collect();
                                layout_seq(&ftys, 1, seen)?
                            };
                            max_al = max_al.max(val);
                            off = align_up_u64(off, val);
                            off = off
                                .checked_add(vsz)
                                .ok_or_else(|| BodyEmitError::new("enum layout overflow"))?;
                        }
                        Ok((align_up_u64(off, max_al), max_al))
                    }
                }
            } else {
                Ok((ptr_sz, ptr_al))
            }
        }
        Some(TyKind::Closure { def, args }) => {
            if let Some(cdef) = tys.closure(*def) {
                if cdef.captures.is_empty() {
                    Ok((1, 1))
                } else {
                    let ctys: Vec<TyId> = cdef
                        .captures
                        .iter()
                        .map(|c| tys.subst_lookup(*c, *args).unwrap_or(*c))
                        .collect();
                    layout_seq(&ctys, 1, seen)
                }
            } else {
                Ok((ptr_sz, ptr_al))
            }
        }
    };
    seen.pop();
    res
}

struct FnEmitter<'a> {
    module: &'a Module,
    fn_id: FnId,
    body: &'a Body,
    target: zil_base::ResolvedTarget,
    no_heap: bool,
    is_stackless_frame: bool,
    has_serial_exec: bool,
    stackless_suspends: &'a [bool],
    closure_to_fn: &'a std::collections::HashMap<zil_ir::body::ClosureId, usize>,
    inline_frames: &'a UnitInlineFramePlan,
    cur_block_idx: usize,
    cur_resume_state: Option<u32>,
    syms: &'a [String],
    static_syms: &'a [String],
    refs: &'a mut UnitRefs,
    out: &'a mut String,
    entry_allocas: Option<&'a mut String>,
    extra_defs: String,
    tmp: u32,
}

impl FnEmitter<'_> {
    fn is_windows(&self) -> bool {
        self.target == zil_base::ResolvedTarget::WindowsX64
    }

    fn layout(&self) -> zil_base::TargetLayout {
        self.target.layout()
    }

    fn pointer_bits(&self) -> u32 {
        self.target.layout().pointer_bits()
    }

    fn emit_trap(&mut self) {
        match self.target.trap_strategy() {
            zil_base::TrapStrategy::LlvmTrap => {
                self.refs
                    .llvm_intrinsics
                    .insert("declare void @llvm.trap() noreturn nounwind");
                let _ = writeln!(self.out, "  call void @llvm.trap()");
            }
            zil_base::TrapStrategy::AbortCall => {
                let _ = writeln!(self.out, "  call void @abort()");
            }
        }
    }

    fn emit_stackless_ret_pending(&mut self) {
        if self.has_serial_exec {
            self.out.push_str("  br label %__zil_serial_pending_exit\n");
        } else {
            self.out.push_str("  ret i32 1\n");
        }
    }
}

fn emit_function_decl(
    module: &Module,
    func: &Function,
    sym: &str,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let ret = llvm_ty(module, func.sig.result)?;
    let noalias_flags = eligible_noalias_params(module, func);
    let mut param_tys = Vec::new();
    if func.body.closure.is_some() {
        param_tys.push("ptr".to_string());
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            if noalias_flags.get(i).copied().unwrap_or(false) && lt == "ptr" {
                param_tys.push("ptr noalias".to_string());
            } else {
                param_tys.push(lt);
            }
        }
    }
    let _ = writeln!(out, "declare {ret} @{sym}({})", param_tys.join(", "));
    Ok(())
}

#[derive(Clone, Copy)]
struct FnEmitConfig<'a> {
    target: zil_base::ResolvedTarget,
    internalize: bool,
    no_heap: bool,
    stackless_suspends: &'a [bool],
    closure_to_fn: &'a std::collections::HashMap<zil_ir::body::ClosureId, usize>,
    inline_frames: &'a UnitInlineFramePlan,
    syms: &'a [String],
    static_syms: &'a [String],
}

fn emit_function(
    module: &Module,
    fn_id: FnId,
    func: &Function,
    cfg: FnEmitConfig<'_>,
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    if cfg
        .stackless_suspends
        .get(fn_id.index())
        .copied()
        .unwrap_or(false)
    {
        return emit_stackless_function(module, fn_id, func, cfg, refs, out);
    }
    let sym = &cfg.syms[fn_id.index()];
    let internalize = cfg.internalize;
    let ret = llvm_ty(module, func.sig.result)?;
    let noalias_flags = eligible_noalias_params(module, func);
    let mut param_sigs = Vec::new();
    if func.body.closure.is_some() {
        param_sigs.push("ptr %__env".to_string());
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            if noalias_flags.get(i).copied().unwrap_or(false) && lt == "ptr" {
                param_sigs.push(format!("ptr noalias %p{i}"));
            } else {
                param_sigs.push(format!("{lt} %p{i}"));
            }
        }
    }
    let linkage = if internalize { "internal " } else { "" };
    let _ = writeln!(
        out,
        "define {linkage}{ret} @{sym}({}) {{",
        param_sigs.join(", ")
    );
    out.push_str("entry:\n");
    for (i, local) in func.body.locals.iter().enumerate() {
        let st = llvm_storage_ty(module, local.ty)?;
        let al_sfx = over_align_suffix(module, local.ty)?;
        let _ = writeln!(out, "  %l{i} = alloca {st}{al_sfx}");
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            let _ = writeln!(out, "  store {lt} %p{i}, ptr %l{i}");
        }
    }
    let mut entry_allocas = String::new();
    let mut body_out = String::new();
    let extra = {
        let mut emitter = FnEmitter {
            module,
            fn_id,
            body: &func.body,
            target: cfg.target,
            no_heap: cfg.no_heap,
            is_stackless_frame: false,
            has_serial_exec: false,
            stackless_suspends: cfg.stackless_suspends,
            closure_to_fn: cfg.closure_to_fn,
            inline_frames: cfg.inline_frames,
            cur_block_idx: 0,
            cur_resume_state: None,
            syms: cfg.syms,
            static_syms: cfg.static_syms,
            refs,
            out: &mut body_out,
            entry_allocas: Some(&mut entry_allocas),
            extra_defs: String::new(),
            tmp: 0,
        };
        for (bi, block) in func.body.blocks.iter().enumerate() {
            emitter.cur_block_idx = bi;
            emit_block(&mut emitter, bi, block)?;
        }
        emitter.extra_defs
    };
    out.push_str(&entry_allocas);
    out.push_str("  br label %bb0\n");
    out.push_str(&body_out);
    out.push_str("}\n");
    out.push_str(&extra);
    Ok(())
}

fn emit_block(emitter: &mut FnEmitter<'_>, bi: usize, block: &Block) -> Result<(), BodyEmitError> {
    let _ = writeln!(emitter.out, "bb{bi}:");
    for inst in &block.instructions {
        emitter.emit_instruction(&inst.kind)?;
    }
    if let Terminator::Switch {
        discr,
        arms,
        otherwise,
    } = &block.terminator
        && emitter.try_emit_exclusive_slice_if_convert(bi, discr, arms, *otherwise)?
    {
        return Ok(());
    }
    emitter.emit_terminator(&block.terminator)
}

/// Computes the pointer-slot offset inside `@__zil_vtable_<idx>` for method `slot_idx`.
/// Slot 0 is always the drop shim; each `sync_only` method occupies 1 entry (direct thunk),
/// and each resumable method occupies 3 entries `(start_fn, poll_fn, drop_fn)`.
pub(super) fn vtable_slot_offset(def: &zil_ir::body::DynDef, slot_idx: usize) -> usize {
    1 + def
        .slots
        .iter()
        .take(slot_idx)
        .map(|s| if s.sync_only { 1 } else { 3 })
        .sum::<usize>()
}

/// Resolves the `DynId` of the object operand in `Callee::DynSlot`.
pub(super) fn resolve_dyn_id(
    module: &Module,
    body: &Body,
    object: &Operand,
) -> Option<zil_ir::body::DynId> {
    let place = match object {
        Operand::Copy(p) | Operand::Move(p) => p,
        Operand::Const(_) | Operand::Pooled(_) => return None,
    };
    let cx = BackendPlaceCx {
        body,
        tys: &module.tys,
    };
    let mut ty = zil_ir::body::type_place(place, &cx).ok()?.ty();
    for _ in 0..4 {
        match module.tys.get(ty)? {
            TyKind::Ref { pointee, .. } => ty = *pointee,
            TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. } => return Some(*def),
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Never
            | TyKind::RawPtr { .. }
            | TyKind::Slice(_)
            | TyKind::Array { .. }
            | TyKind::Tuple(_)
            | TyKind::Adt { .. }
            | TyKind::ErrorUnion { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Closure { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => return None,
        }
    }
    None
}

/// Returns `true` iff `Callee::DynSlot { object, slot }` is a resumable (non-`with sync`) slot.
pub(super) fn dyn_slot_suspends(module: &Module, body: &Body, object: &Operand, slot: u32) -> bool {
    let Some(did) = resolve_dyn_id(module, body, object) else {
        return true;
    };
    let Some(def) = module.tys.get_dyn(did) else {
        return true;
    };
    def.slots.get(slot as usize).is_none_or(|s| !s.sync_only)
}

fn emit_dyn_vtables(
    module: &Module,
    cfg: FnEmitConfig<'_>,
    reachable_dyn_impls: &[bool],
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let empty_body = Body {
        locals: Vec::new(),
        blocks: Vec::new(),
        param_count: 0,
        result: TyId(0),
        captures: Vec::new(),
        closure: None,
        drop_flags: Vec::new(),
        param_env: zil_ir::body::ParamEnv::default(),
    };
    let vtable_linkage = if cfg.internalize { "internal " } else { "" };
    let mut emitted_noop_helpers = false;
    for (idx, dimpl) in module.dyn_impls.iter().enumerate() {
        if !reachable_dyn_impls.get(idx).copied().unwrap_or(true) {
            continue;
        }
        let def = module
            .tys
            .get_dyn(dimpl.dyn_id)
            .ok_or_else(|| BodyEmitError::new(format!("missing DynDef {:?}", dimpl.dyn_id)))?;
        if !emitted_noop_helpers && def.slots.iter().any(|s| !s.sync_only) {
            emitted_noop_helpers = true;
            out.push_str(
                "define internal i32 @__zil_dyn_noop_poll(ptr %frame, ptr %out, ptr %cancel) {\n\
                 entry:\n\
                   call void @abort()\n\
                   unreachable\n\
                 }\n\n\
                 define internal void @__zil_dyn_noop_drop(ptr %frame) {\n\
                 entry:\n\
                   ret void\n\
                 }\n\n",
            );
        }
        // 1. Drop shim: destruct concrete value and free heap allocation.
        let drop_sym = format!("__zil_dyn_drop_{idx}");
        let _ = writeln!(out, "define internal void @{drop_sym}(ptr %data) {{");
        let _ = writeln!(out, "entry:");
        let extra_defs = {
            let mut emitter = FnEmitter {
                module,
                fn_id: FnId(0),
                body: &empty_body,
                target: cfg.target,
                no_heap: cfg.no_heap,
                is_stackless_frame: false,
                has_serial_exec: false,
                stackless_suspends: cfg.stackless_suspends,
                closure_to_fn: cfg.closure_to_fn,
                inline_frames: cfg.inline_frames,
                cur_block_idx: 0,
                cur_resume_state: None,
                syms: cfg.syms,
                static_syms: cfg.static_syms,
                refs,
                out,
                entry_allocas: None,
                extra_defs: String::new(),
                tmp: 0,
            };
            emitter.emit_drop_ptr("%data", dimpl.concrete_ty)?;
            emitter.extra_defs
        };
        let free_fn = if type_needs_aligned_heap(module, dimpl.concrete_ty)? {
            "__zil_aligned_free"
        } else {
            "free"
        };
        let _ = writeln!(out, "  call void @{free_fn}(ptr %data)");
        let _ = writeln!(out, "  ret void");
        let _ = writeln!(out, "}}\n");
        if !extra_defs.is_empty() {
            out.push_str(&extra_defs);
        }

        // 2. Method slot thunks.
        let total_entries: usize = 1 + def
            .slots
            .iter()
            .map(|s| if s.sync_only { 1 } else { 3 })
            .sum::<usize>();
        let mut entries = Vec::with_capacity(total_entries);
        entries.push(format!("ptr @{drop_sym}"));
        let concrete_llvm = llvm_ty(module, dimpl.concrete_ty)?;
        for (slot_idx, (slot, &fn_id)) in def.slots.iter().zip(&dimpl.methods).enumerate() {
            refs.fns.push(fn_id.index());
            let target_sym = &cfg.syms[fn_id.index()];
            let ret_llvm = llvm_ty(module, slot.result)?;
            let mut thunk_params = vec!["ptr %data".to_string()];
            let mut call_args = Vec::with_capacity(1 + slot.params.len());
            let mut body_prefix = String::new();
            if slot.receiver.is_some() {
                call_args.push("ptr %data".to_string());
            } else {
                if concrete_llvm != "void" {
                    let _ = writeln!(body_prefix, "  %self_val = load {concrete_llvm}, ptr %data");
                    call_args.push(format!("{concrete_llvm} %self_val"));
                }
                let _ = writeln!(body_prefix, "  call void @{free_fn}(ptr %data)");
            }
            for (pi, &pty) in slot.params.iter().enumerate() {
                let plt = llvm_ty(module, pty)?;
                if plt != "void" {
                    thunk_params.push(format!("{plt} %a{pi}"));
                    call_args.push(format!("{plt} %a{pi}"));
                }
            }
            if slot.sync_only {
                // Direct zero-overhead ABI for `with sync` trait methods.
                let thunk_sym = format!("__zil_dyn_slot_{idx}_{slot_idx}");
                let _ = writeln!(
                    out,
                    "define internal {ret_llvm} @{thunk_sym}({}) {{",
                    thunk_params.join(", ")
                );
                let _ = writeln!(out, "entry:");
                out.push_str(&body_prefix);
                if ret_llvm == "void" {
                    let _ = writeln!(out, "  call void @{target_sym}({})", call_args.join(", "));
                    let _ = writeln!(out, "  ret void");
                } else {
                    let _ = writeln!(
                        out,
                        "  %r = call {ret_llvm} @{target_sym}({})",
                        call_args.join(", ")
                    );
                    let _ = writeln!(out, "  ret {ret_llvm} %r");
                }
                let _ = writeln!(out, "}}\n");
                entries.push(format!("ptr @{thunk_sym}"));
            } else {
                // Resumable vtable slot `(start_fn, poll_fn, drop_fn)`:
                // - Synchronous concrete impls execute inline inside `start_fn` with ZERO heap allocation.
                // - Suspending concrete impls allocate a per-call child frame, poll once, and return
                //   Pending with `*out_child = child` (caller owns and frees frame on completion/cancel).
                let start_sym = format!("__zil_dyn_start_{idx}_{slot_idx}");
                let mut start_params = thunk_params;
                start_params.push("ptr %out_ret".to_string());
                start_params.push("ptr %cancel_ptr".to_string());
                start_params.push("ptr %out_child".to_string());
                let impl_suspends = cfg
                    .stackless_suspends
                    .get(fn_id.index())
                    .copied()
                    .unwrap_or(false);
                let _ = writeln!(
                    out,
                    "define internal i32 @{start_sym}({}) {{",
                    start_params.join(", ")
                );
                let _ = writeln!(out, "entry:");
                out.push_str(&body_prefix);
                if !impl_suspends {
                    if ret_llvm == "void" {
                        let _ =
                            writeln!(out, "  call void @{target_sym}({})", call_args.join(", "));
                    } else {
                        let _ = writeln!(
                            out,
                            "  %r = call {ret_llvm} @{target_sym}({})",
                            call_args.join(", ")
                        );
                        let _ = writeln!(out, "  store {ret_llvm} %r, ptr %out_ret");
                    }
                    out.push_str("  store ptr null, ptr %out_child\n");
                    out.push_str("  ret i32 0\n");
                    out.push_str("}\n\n");
                    entries.push(format!("ptr @{start_sym}"));
                    entries.push("ptr @__zil_dyn_noop_poll".to_string());
                    entries.push("ptr @__zil_dyn_noop_drop".to_string());
                } else {
                    let _ = writeln!(
                        out,
                        "  %ch = call ptr @__zil_frame_new_{target_sym}({})",
                        call_args.join(", ")
                    );
                    let _ = writeln!(
                        out,
                        "  %st = call i32 @__zil_frame_poll_{target_sym}(ptr %ch, ptr %out_ret, ptr %cancel_ptr)"
                    );
                    out.push_str("  %is_pend = icmp eq i32 %st, 1\n");
                    out.push_str("  br i1 %is_pend, label %pend, label %done\n");
                    out.push_str("pend:\n");
                    out.push_str("  store ptr %ch, ptr %out_child\n");
                    out.push_str("  ret i32 1\n");
                    out.push_str("done:\n");
                    let _ = writeln!(out, "  call void @__zil_frame_drop_{target_sym}(ptr %ch)");
                    out.push_str("  store ptr null, ptr %out_child\n");
                    out.push_str("  ret i32 %st\n");
                    out.push_str("}\n\n");
                    entries.push(format!("ptr @{start_sym}"));
                    entries.push(format!("ptr @__zil_frame_poll_{target_sym}"));
                    entries.push(format!("ptr @__zil_frame_drop_{target_sym}"));
                }
            }
        }

        // 3. Static constant vtable global.
        let n = entries.len();
        let _ = writeln!(
            out,
            "@__zil_vtable_{idx} = {vtable_linkage}constant [{n} x ptr] [{}]\n",
            entries.join(", ")
        );
    }
    Ok(())
}

fn emit_slot_dtors(
    module: &Module,
    cfg: FnEmitConfig<'_>,
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let empty_body = Body {
        locals: Vec::new(),
        blocks: Vec::new(),
        param_count: 0,
        result: TyId(0),
        captures: Vec::new(),
        closure: None,
        drop_flags: Vec::new(),
        param_env: ParamEnv::default(),
    };
    let mut emitted = std::collections::BTreeSet::<TyId>::new();
    let mut cursor = 0usize;
    while cursor < refs.slot_dtors.len() {
        let tid = refs.slot_dtors[cursor];
        cursor += 1;
        if !emitted.insert(tid) {
            continue;
        }
        let sym = format!("__zil_slot_dtor_{}", tid.0);
        let mut entry_allocas = String::new();
        let mut body_out = String::new();
        let extra_defs = {
            let mut emitter = FnEmitter {
                module,
                fn_id: FnId(0),
                body: &empty_body,
                target: cfg.target,
                no_heap: cfg.no_heap,
                is_stackless_frame: false,
                has_serial_exec: false,
                stackless_suspends: cfg.stackless_suspends,
                closure_to_fn: cfg.closure_to_fn,
                inline_frames: cfg.inline_frames,
                cur_block_idx: 0,
                cur_resume_state: None,
                syms: cfg.syms,
                static_syms: cfg.static_syms,
                refs,
                out: &mut body_out,
                entry_allocas: Some(&mut entry_allocas),
                extra_defs: String::new(),
                tmp: 0,
            };
            emitter.emit_drop_ptr("%data", tid)?;
            emitter.extra_defs
        };
        let _ = writeln!(out, "define internal void @{sym}(ptr %data) {{");
        let _ = writeln!(out, "entry:");
        out.push_str(&entry_allocas);
        out.push_str(&body_out);
        let _ = writeln!(out, "  ret void");
        let _ = writeln!(out, "}}\n");
        if !extra_defs.is_empty() {
            out.push_str(&extra_defs);
        }
    }
    Ok(())
}

pub(crate) struct CodegenReachability {
    pub(crate) fns: Vec<bool>,
    pub(crate) dyn_impls: Vec<bool>,
    pub(crate) uses_scope_arena: bool,
    pub(crate) uses_compact_arena: bool,
    pub(crate) uses_pool: bool,
    pub(crate) uses_vec: bool,
    pub(crate) uses_stackless_async: bool,
    pub(crate) uses_bounded_async: bool,
    pub(crate) uses_async_io: bool,
    pub(crate) uses_aligned_heap: bool,
}

fn module_has_over_aligned_adt(module: &Module) -> bool {
    let default_al = heap_default_align(module.target.target.layout());
    (0..module.tys.adt_count()).any(|i| {
        module
            .tys
            .adt(zil_ir::body::AdtId::from_index(i))
            .min_align
            .is_some_and(|a| u64::from(a) > default_al)
    })
}

impl CodegenReachability {
    fn all(module: &Module) -> Self {
        let mut uses_scope_arena = false;
        let mut uses_compact_arena = false;
        let mut uses_pool = false;
        let mut uses_vec = false;
        let mut uses_stackless_async = false;
        let mut uses_bounded_async = false;
        let mut uses_async_io = false;
        for f in &module.functions {
            for b in &f.body.blocks {
                if let Terminator::Call {
                    callee: Callee::Intrinsic(op),
                    ..
                } = &b.terminator
                {
                    if matches!(
                        op,
                        IntrinsicOp::ScopeArenaNew {
                            addr: ScopeAddr::Native,
                        } | IntrinsicOp::ScopePlace {
                            addr: ScopeAddr::Native,
                        } | IntrinsicOp::ScopeTryPlace {
                            addr: ScopeAddr::Native,
                        }
                    ) {
                        uses_scope_arena = true;
                    } else if matches!(
                        op,
                        IntrinsicOp::ScopeArenaNew {
                            addr: ScopeAddr::U32 | ScopeAddr::U16,
                        } | IntrinsicOp::ScopePlace {
                            addr: ScopeAddr::U32 | ScopeAddr::U16,
                        } | IntrinsicOp::ScopeTryPlace {
                            addr: ScopeAddr::U32 | ScopeAddr::U16,
                        }
                    ) {
                        uses_compact_arena = true;
                    } else if matches!(op, IntrinsicOp::ScopeArenaReset) {
                        uses_scope_arena = true;
                        uses_compact_arena = true;
                    } else if matches!(
                        op,
                        IntrinsicOp::PoolNew
                            | IntrinsicOp::PoolPut
                            | IntrinsicOp::PoolGet { .. }
                            | IntrinsicOp::PoolRemove
                            | IntrinsicOp::PoolLen
                    ) {
                        uses_pool = true;
                    } else if matches!(op, IntrinsicOp::VecReserve | IntrinsicOp::VecPush) {
                        uses_vec = true;
                    } else if matches!(
                        op,
                        IntrinsicOp::TaskGroupNew
                            | IntrinsicOp::TaskGroupCapacity
                            | IntrinsicOp::TaskGroupAvailable
                            | IntrinsicOp::TaskTryReserve
                            | IntrinsicOp::TaskReserveStart
                    ) {
                        uses_stackless_async = true;
                        uses_bounded_async = true;
                    } else if matches!(op, IntrinsicOp::AsyncIoWait | IntrinsicOp::AsyncIoClose) {
                        uses_stackless_async = true;
                        uses_async_io = true;
                    } else if matches!(
                        op,
                        IntrinsicOp::TaskScopeNew
                            | IntrinsicOp::SerialExecNew
                            | IntrinsicOp::TaskScopeWait
                            | IntrinsicOp::TaskScopeCancelWait
                            | IntrinsicOp::GoSpawn
                            | IntrinsicOp::TaskWait
                            | IntrinsicOp::TaskCancel
                            | IntrinsicOp::SelectRace
                            | IntrinsicOp::TryJoin
                            | IntrinsicOp::AsyncIsCancelled
                            | IntrinsicOp::TaskIsReady
                            | IntrinsicOp::AsyncBlocking
                            | IntrinsicOp::YieldNow
                            | IntrinsicOp::AsyncSleepUntil
                            | IntrinsicOp::AsyncWaitI32
                            | IntrinsicOp::AsyncWakeI32
                            | IntrinsicOp::AsyncWaitI64
                            | IntrinsicOp::AsyncWakeI64
                            | IntrinsicOp::AsyncTaskScopeEpoch
                            | IntrinsicOp::AsyncWaitTaskScope
                    ) {
                        uses_stackless_async = true;
                    }
                }
            }
            for l in &f.body.locals {
                if let Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr })) = module.tys.get(l.ty) {
                    match addr {
                        ScopeAddr::Native => uses_scope_arena = true,
                        ScopeAddr::U32 | ScopeAddr::U16 => uses_compact_arena = true,
                    }
                } else if matches!(
                    module.tys.get(l.ty),
                    Some(TyKind::Opaque(OpaqueTy::Pool { .. }))
                ) {
                    uses_pool = true;
                } else if matches!(
                    module.tys.get(l.ty),
                    Some(TyKind::Opaque(
                        OpaqueTy::AsyncTaskGroup | OpaqueTy::AsyncTaskReservation { .. }
                    ))
                ) {
                    uses_stackless_async = true;
                    uses_bounded_async = true;
                } else if matches!(
                    module.tys.get(l.ty),
                    Some(TyKind::Opaque(
                        OpaqueTy::AsyncTaskScope { .. }
                            | OpaqueTy::AsyncTask { .. }
                            | OpaqueTy::SerialExec
                    ))
                ) {
                    uses_stackless_async = true;
                }
            }
        }
        Self {
            fns: vec![true; module.functions.len()],
            dyn_impls: vec![true; module.dyn_impls.len()],
            uses_scope_arena,
            uses_compact_arena,
            uses_pool,
            uses_vec,
            uses_stackless_async,
            uses_bounded_async,
            uses_async_io,
            uses_aligned_heap: module_has_over_aligned_adt(module),
        }
    }
}

fn compute_codegen_reachability(module: &Module, root: Option<FnId>) -> CodegenReachability {
    let Some(root) = root else {
        return CodegenReachability::all(module);
    };
    let mut closure_to_fn = std::collections::HashMap::new();
    for (idx, f) in module.functions.iter().enumerate() {
        if let Some(cid) = f.body.closure {
            closure_to_fn.insert(cid, FnId::from_index(idx));
        }
    }

    let mut reach = CodegenReachability {
        fns: vec![false; module.functions.len()],
        dyn_impls: vec![false; module.dyn_impls.len()],
        uses_scope_arena: false,
        uses_compact_arena: false,
        uses_pool: false,
        uses_vec: false,
        uses_stackless_async: false,
        uses_bounded_async: false,
        uses_async_io: false,
        uses_aligned_heap: module_has_over_aligned_adt(module),
    };
    let mut visited_tys = std::collections::HashSet::<TyId>::new();
    let mut fn_queue = std::collections::VecDeque::<FnId>::new();
    let mut ty_queue = std::collections::VecDeque::<TyId>::new();

    let enqueue_fn =
        |fid: FnId, reach: &mut CodegenReachability, q: &mut std::collections::VecDeque<FnId>| {
            if let Some(slot) = reach.fns.get_mut(fid.index())
                && !*slot
            {
                *slot = true;
                q.push_back(fid);
            }
        };
    let enqueue_ty = |tid: TyId,
                      visited: &mut std::collections::HashSet<TyId>,
                      q: &mut std::collections::VecDeque<TyId>| {
        if visited.insert(tid) {
            q.push_back(tid);
        }
    };

    enqueue_fn(root, &mut reach, &mut fn_queue);

    while !fn_queue.is_empty() || !ty_queue.is_empty() {
        while let Some(fid) = fn_queue.pop_front() {
            let func = &module.functions[fid.index()];
            enqueue_ty(func.sig.result, &mut visited_tys, &mut ty_queue);
            for &pt in &func.sig.params {
                enqueue_ty(pt, &mut visited_tys, &mut ty_queue);
            }
            for loc in &func.body.locals {
                enqueue_ty(loc.ty, &mut visited_tys, &mut ty_queue);
            }
            for &cap in &func.body.captures {
                enqueue_ty(cap, &mut visited_tys, &mut ty_queue);
            }
            for block in &func.body.blocks {
                for inst in &block.instructions {
                    match &inst.kind {
                        InstructionKind::Assign { value, .. } => match value {
                            Rvalue::FnRef(target) => enqueue_fn(*target, &mut reach, &mut fn_queue),
                            Rvalue::ErrorUnion { ty, .. } => {
                                enqueue_ty(*ty, &mut visited_tys, &mut ty_queue);
                            }
                            Rvalue::Convert { to, .. }
                            | Rvalue::PtrCast { to, .. }
                            | Rvalue::UnsizeDyn { to, .. } => {
                                enqueue_ty(*to, &mut visited_tys, &mut ty_queue);
                            }
                            Rvalue::Aggregate { kind, .. } => match kind {
                                AggregateKind::Closure { def, .. } => {
                                    if let Some(&cfn) = closure_to_fn.get(def) {
                                        enqueue_fn(cfn, &mut reach, &mut fn_queue);
                                    }
                                }
                                AggregateKind::Adt { adt, args, .. } => {
                                    if let Some(drop_fn) = module.drop_fn(*adt) {
                                        enqueue_fn(drop_fn, &mut reach, &mut fn_queue);
                                    }
                                    if let Some(abandon_fn) = module.abandon_fn(*adt) {
                                        enqueue_fn(abandon_fn, &mut reach, &mut fn_queue);
                                    }
                                    if let Some(ga) = module.tys.get_args(*args) {
                                        for &t in &ga.tys {
                                            enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                                        }
                                    }
                                }
                                AggregateKind::Array { element } => {
                                    enqueue_ty(*element, &mut visited_tys, &mut ty_queue);
                                }
                                AggregateKind::Tuple => {}
                            },
                            Rvalue::Use(_)
                            | Rvalue::Ref { .. }
                            | Rvalue::Reserve { .. }
                            | Rvalue::SliceRef { .. }
                            | Rvalue::AddrOf { .. }
                            | Rvalue::PtrAdd { .. }
                            | Rvalue::Unary { .. }
                            | Rvalue::Binary { .. }
                            | Rvalue::Discriminant(_)
                            | Rvalue::ErrorArm(_)
                            | Rvalue::Len(_)
                            | Rvalue::ForeignFnRef(_)
                            | Rvalue::StaticUtf(_) => {}
                        },
                        InstructionKind::Drop { .. }
                        | InstructionKind::Abandon { .. }
                        | InstructionKind::Replace { .. }
                        | InstructionKind::Swap { .. }
                        | InstructionKind::StorageLive(_)
                        | InstructionKind::StorageDead(_)
                        | InstructionKind::ScopeEnter(_)
                        | InstructionKind::ScopeExit { .. }
                        | InstructionKind::UnsafeEnter
                        | InstructionKind::UnsafeExit
                        | InstructionKind::SyncEnter
                        | InstructionKind::SyncExit
                        | InstructionKind::RegisterDefer { .. } => {}
                        InstructionKind::SerialEnter { .. }
                        | InstructionKind::SerialExit { .. } => {
                            reach.uses_stackless_async = true;
                        }
                    }
                }
                match &block.terminator {
                    Terminator::Call { callee, .. } => match callee {
                        Callee::Direct(target) => enqueue_fn(*target, &mut reach, &mut fn_queue),
                        Callee::Intrinsic(op) => match op {
                            IntrinsicOp::ScopeArenaNew {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopePlace {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeTryPlace {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeMergeBegin {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeMergeCommit {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeMergeRollback {
                                addr: ScopeAddr::Native,
                            } => {
                                reach.uses_scope_arena = true;
                            }
                            IntrinsicOp::ScopeArenaNew {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopePlace {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeTryPlace {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeMergeBegin {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeMergeCommit {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeMergeRollback {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            } => {
                                reach.uses_compact_arena = true;
                            }
                            IntrinsicOp::ScopeArenaReset => {
                                reach.uses_scope_arena = true;
                                reach.uses_compact_arena = true;
                            }
                            IntrinsicOp::PoolNew
                            | IntrinsicOp::PoolPut
                            | IntrinsicOp::PoolGet { .. }
                            | IntrinsicOp::PoolRemove
                            | IntrinsicOp::PoolLen => {
                                reach.uses_pool = true;
                            }
                            IntrinsicOp::TaskGroupNew
                            | IntrinsicOp::TaskGroupCapacity
                            | IntrinsicOp::TaskGroupAvailable
                            | IntrinsicOp::TaskTryReserve
                            | IntrinsicOp::TaskReserveStart => {
                                reach.uses_stackless_async = true;
                                reach.uses_bounded_async = true;
                            }
                            IntrinsicOp::AsyncIoWait | IntrinsicOp::AsyncIoClose => {
                                reach.uses_stackless_async = true;
                                reach.uses_async_io = true;
                            }
                            IntrinsicOp::TaskScopeNew
                            | IntrinsicOp::SerialExecNew
                            | IntrinsicOp::TaskScopeWait
                            | IntrinsicOp::TaskScopeCancelWait
                            | IntrinsicOp::GoSpawn
                            | IntrinsicOp::TaskWait
                            | IntrinsicOp::TaskCancel
                            | IntrinsicOp::SelectRace
                            | IntrinsicOp::TryJoin
                            | IntrinsicOp::AsyncIsCancelled
                            | IntrinsicOp::TaskIsReady
                            | IntrinsicOp::AsyncBlocking
                            | IntrinsicOp::YieldNow
                            | IntrinsicOp::AsyncSleepUntil
                            | IntrinsicOp::AsyncWaitI32
                            | IntrinsicOp::AsyncWakeI32
                            | IntrinsicOp::AsyncWaitI64
                            | IntrinsicOp::AsyncWakeI64
                            | IntrinsicOp::AsyncTaskScopeEpoch
                            | IntrinsicOp::AsyncWaitTaskScope => {
                                reach.uses_stackless_async = true;
                            }
                            IntrinsicOp::VecReserve | IntrinsicOp::VecPush => {
                                reach.uses_vec = true;
                            }
                            IntrinsicOp::CellNew
                            | IntrinsicOp::CellGet
                            | IntrinsicOp::CellSet
                            | IntrinsicOp::CellReplace
                            | IntrinsicOp::VecNew
                            | IntrinsicOp::VecLen
                            | IntrinsicOp::VecCapacity
                            | IntrinsicOp::VecTryPush
                            | IntrinsicOp::VecPop
                            | IntrinsicOp::VecTruncate
                            | IntrinsicOp::VecBorrow { .. }
                            | IntrinsicOp::VecSlice { .. }
                            | IntrinsicOp::VecIntoIter
                            | IntrinsicOp::VecIntoIterNext
                            | IntrinsicOp::VecIntoIterLen
                            | IntrinsicOp::MutexCreate
                            | IntrinsicOp::MutexLock
                            | IntrinsicOp::MutexValue
                            | IntrinsicOp::MutexUnlock
                            | IntrinsicOp::SyncLoad
                            | IntrinsicOp::SyncStore
                            | IntrinsicOp::SyncFetchAdd
                            | IntrinsicOp::SyncCompareExchange
                            | IntrinsicOp::BoxDynCreate
                            | IntrinsicOp::SyncInit
                            | IntrinsicOp::ScopedCallback
                            | IntrinsicOp::SyncLoadOrdered(_)
                            | IntrinsicOp::SyncStoreOrdered(_)
                            | IntrinsicOp::SyncFetchAddOrdered(_)
                            | IntrinsicOp::SyncExchangeOrdered(_)
                            | IntrinsicOp::SyncCompareExchangeOrdered { .. }
                            | IntrinsicOp::CNull
                            | IntrinsicOp::CCallback => {}
                        },
                        Callee::DynSlot { object, slot } => {
                            if dyn_slot_suspends(module, &func.body, object, *slot) {
                                reach.uses_stackless_async = true;
                            }
                        }
                        Callee::Indirect(_) | Callee::Closure { .. } | Callee::Foreign(_) => {}
                    },
                    Terminator::Goto { .. }
                    | Terminator::Switch { .. }
                    | Terminator::Return { .. }
                    | Terminator::Assert { .. }
                    | Terminator::Unreachable
                    | Terminator::Trap(_) => {}
                }
            }
        }

        while let Some(tid) = ty_queue.pop_front() {
            let Some(kind) = module.tys.get(tid) else {
                continue;
            };
            match kind {
                TyKind::Adt { adt, args } => {
                    if let Some(drop_fn) = module.drop_fn(*adt) {
                        enqueue_fn(drop_fn, &mut reach, &mut fn_queue);
                    }
                    if let Some(abandon_fn) = module.abandon_fn(*adt) {
                        enqueue_fn(abandon_fn, &mut reach, &mut fn_queue);
                    }
                    if let Some(ga) = module.tys.get_args(*args) {
                        for &t in &ga.tys {
                            enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                        }
                    }
                    if let Some(def) = module.tys.get_adt(*adt) {
                        for v in &def.variants {
                            for f in &v.fields {
                                enqueue_ty(f.ty, &mut visited_tys, &mut ty_queue);
                            }
                        }
                    }
                }
                TyKind::Closure { def, args } => {
                    if let Some(&cfn) = closure_to_fn.get(def) {
                        enqueue_fn(cfn, &mut reach, &mut fn_queue);
                    }
                    if let Some(ga) = module.tys.get_args(*args) {
                        for &t in &ga.tys {
                            enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                        }
                    }
                }
                TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. } => {
                    if let TyKind::BoxDyn {
                        context: Some(ctx), ..
                    } = kind
                    {
                        enqueue_ty(*ctx, &mut visited_tys, &mut ty_queue);
                    }
                    for (idx, dimpl) in module.dyn_impls.iter().enumerate() {
                        if dimpl.dyn_id == *def && !reach.dyn_impls[idx] {
                            reach.dyn_impls[idx] = true;
                            enqueue_ty(dimpl.concrete_ty, &mut visited_tys, &mut ty_queue);
                            for &mfn in &dimpl.methods {
                                enqueue_fn(mfn, &mut reach, &mut fn_queue);
                            }
                        }
                    }
                }
                TyKind::Tuple(elems) => {
                    for &t in elems {
                        enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                    }
                }
                TyKind::Array { element, .. }
                | TyKind::Slice(element)
                | TyKind::Ref {
                    pointee: element, ..
                }
                | TyKind::ScopePtr {
                    pointee: element, ..
                }
                | TyKind::RawPtr {
                    pointee: element, ..
                } => {
                    enqueue_ty(*element, &mut visited_tys, &mut ty_queue);
                }
                TyKind::ErrorUnion { ok, err } => {
                    enqueue_ty(*ok, &mut visited_tys, &mut ty_queue);
                    enqueue_ty(*err, &mut visited_tys, &mut ty_queue);
                }
                TyKind::FnPtr { params, result } => {
                    for &p in params {
                        enqueue_ty(p, &mut visited_tys, &mut ty_queue);
                    }
                    enqueue_ty(*result, &mut visited_tys, &mut ty_queue);
                }
                TyKind::Opaque(op) => match op {
                    OpaqueTy::AsyncTaskScope { .. } | OpaqueTy::SerialExec => {
                        reach.uses_stackless_async = true;
                    }
                    OpaqueTy::AsyncTask { result, .. } => {
                        reach.uses_stackless_async = true;
                        enqueue_ty(*result, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::AsyncTaskGroup => {
                        reach.uses_stackless_async = true;
                        reach.uses_bounded_async = true;
                    }
                    OpaqueTy::AsyncTaskReservation { result, .. } => {
                        reach.uses_stackless_async = true;
                        reach.uses_bounded_async = true;
                        enqueue_ty(*result, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::ScopeArena { addr } => match addr {
                        ScopeAddr::Native => reach.uses_scope_arena = true,
                        ScopeAddr::U32 | ScopeAddr::U16 => reach.uses_compact_arena = true,
                    },
                    OpaqueTy::Pool { element: elem } => {
                        reach.uses_pool = true;
                        enqueue_ty(*elem, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::Vec { element: elem }
                    | OpaqueTy::VecIntoIter { element: elem }
                    | OpaqueTy::Cell { inner: elem }
                    | OpaqueTy::Mutex { payload: elem }
                    | OpaqueTy::MutexGuard { payload: elem, .. } => {
                        enqueue_ty(*elem, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::ForeignCallback { params, result } => {
                        for &p in params {
                            enqueue_ty(p, &mut visited_tys, &mut ty_queue);
                        }
                        enqueue_ty(*result, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::ForeignHandle
                    | OpaqueTy::CWideString
                    | OpaqueTy::CVoid
                    | OpaqueTy::SyncCell(_)
                    | OpaqueTy::PoolKey { .. } => {}
                },
                TyKind::Unit
                | TyKind::Bool
                | TyKind::Never
                | TyKind::Int(_)
                | TyKind::Float(_)
                | TyKind::Param(_) => {}
            }
        }
    }

    reach
}
