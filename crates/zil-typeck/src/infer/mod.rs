//! infer: name resolution inside bodies and type inference, producing THIR.
//!
//! Inference is equality-based: every expression gets a type, possibly an
//! inference variable, and constraints are solved by unification as they
//! arise. Unsuffixed literals carry kinded variables that default at the
//! end. `finalize` then zonks every type and applies the typing rules that
//! need closed types (operator domains, literal ranges, bounds).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use crate::diag;
use crate::items::{
    ALLOC_ERROR_ADT, BareScopeDefault, ConstRef, FnDecl, ForeignDeclInfo, ItemRef, Items,
    LocalScopeBinding, ModIdx, VariantShape, resolve_type_in_body, scalar_type,
};
use crate::literal;
use crate::thir::*;
use crate::ty::{AdtRef, ClosureRef, OpaqueKind, ScopeAddrSpec, Ty, TyData, Types, VarKind};
use zil_base::{Diagnostic, Span};
use zil_ir::body::{
    AdtKind, BinOp, ClosureCallMode, ClosureKind, FloatTy, IntTy, IntrinsicOp, Mutability,
    ScopeAddr, UnOp,
};
use zil_syntax::ast;

mod async_go;
mod builtins;
mod call;
mod capture;
mod chain;
mod combinators;
mod expr;
pub(crate) mod finalize;
mod region_diag;
mod scope_prov;
mod stmt;

use async_go::{GoParentCallFrame, TaskScopeFrame};
use capture::*;
use chain::*;
pub use finalize::check_defer_suspend_effects;
use finalize::*;
pub(crate) use finalize::{
    check_defer_suspend_effects_with_seeds, compute_may_suspend_for_cancel_with_seeds,
    resolve_closure_for_suspend,
};

/// A concrete or parameter-bound scope resolved within a function body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedScope {
    target: ScopeTarget,
    region: Option<u32>,
    addr: ScopeAddrSpec,
}

#[derive(Clone, Copy)]
struct CallableRegionContext<'r> {
    region_map: &'r [Option<u32>],
    resolved_scopes: &'r [Option<ResolvedScope>],
}

/// Flow-maintained provenance for a local variable carrying a scope pointer or wrapper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalScopeProv {
    Known(ResolvedScope),
    /// Poisoned by conflicting reassignment, unknown source, or mutable borrow (`~`/`~&`).
    Unknown,
}

/// Active default-scope or named-block scope frame (`zil_scope.md §6.2`).
#[derive(Clone, Debug)]
#[allow(dead_code)]
struct ScopeFrame {
    label: Option<String>,
    region: Option<u32>,
    addr: ScopeAddrSpec,
    target: Option<ScopeTarget>,
    lazy_arena_local: Option<LocalId>,
    is_loop_iter: bool,
    is_closure_scope: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureFieldProj {
    RecordField(AdtRef, u32),
    TupleField(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureSource {
    Local(LocalId),
    LocalField(LocalId, CaptureFieldProj),
    OuterCapture(u32),
}

struct CaptureEntry {
    source: CaptureSource,
    orig_ty: Ty,
    by_value: bool,
    reborrow_mut: bool,
    mutable: bool,
    mutated: bool,
    consumed: bool,
    field_ty: Ty,
}

#[derive(Default)]
struct ClosureUsage {
    mutated: std::collections::HashSet<String>,
    moved: std::collections::HashSet<String>,
    given: std::collections::HashSet<String>,
    called: std::collections::HashSet<String>,
    whole_used: std::collections::HashSet<String>,
    mutated_fields: std::collections::HashSet<(String, String)>,
    direct_methods: Vec<(String, String)>,
    value_field_paths: Vec<(String, Vec<String>)>,
}

struct CaptureEnv {
    /// Visible locals in the immediately enclosing function or closure: `(name, local, ty, mutable)`.
    outer: Vec<(String, LocalId, Ty, bool)>,
    move_capture: bool,
    usage: ClosureUsage,
    captures: Vec<CaptureEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CallableSource {
    Direct,
    FnPtr,
    RefShared,
    RefMut,
}

pub struct FnCx<'c, 'a, 'e> {
    items: &'c Items<'a>,
    types: &'c mut Types,
    diags: &'c mut Vec<Diagnostic>,
    completed_thir: &'c mut [Option<Rc<ThirFn>>],
    ct: Option<&'e mut dyn crate::ConstEvaluator>,
    limits: crate::build::Limits,
    fn_ref: FnRef,
    decl: &'c FnDecl<'a>,
    current_module: ModIdx,
    current_self_ty: Option<Ty>,
    isolated_type_params: Option<Vec<(String, Ty)>>,
    const_eval_stack: Vec<ConstRef>,
    field_default_eval_stack: Vec<(AdtRef, u32, u32)>,
    opaque_return: Option<ClosureRef>,
    opaque_return_ty: Option<Ty>,
    generic_names: Vec<String>,
    ret_ty: Ty,
    locals: Vec<LocalInfo>,
    scopes: Vec<Vec<(String, LocalId)>>,
    closures: Vec<ThirClosure>,
    capture_stack: Vec<CaptureEnv>,
    break_targets: Vec<BreakTarget>,
    defer_depth: u32,
    in_unsafe: u32,
    in_sync_depth: u32,
    in_serial_depth: u32,
    in_meta_block_depth: u32,
    in_isolated_expr_depth: u32,
    /// Stack of active default scopes (`§6.2`): function scope, loop iterations, closures, `struct @S` literals.
    scope_frames: Vec<ScopeFrame>,
    /// Stack of active labeled block scopes (`blk: { ... }`), which do not override the default scope.
    named_block_scopes: Vec<ScopeFrame>,
    /// Maps a local holding a `ScopePtr` (or `Option<ScopePtr>` / single-region wrapper) to
    /// its statically known or conservatively poisoned (`Unknown`) scope provenance.
    local_ptr_scopes: HashMap<LocalId, LocalScopeProv>,
    /// Explicit type-annotation scope overrides (e.g. `let x: Node@c0? = Option.None`)
    /// seeded into the post-finalization scope provenance fixpoint.
    explicit_scope_overrides: HashMap<LocalId, ResolvedScope>,
    /// One-shot target scope override for `let a: Node@p = ring()` / `return ring()`.
    override_target_scope: Option<ResolvedScope>,
    /// Stack of active lexical task-scope frames (`zil_async.md §4.1`).
    task_scope_frames: Vec<TaskScopeFrame>,
    /// `true` while inferring a `select` candidate expression (forbids `return`/`!`; `zil_async.md §7.2`).
    in_select_candidate: bool,
    /// Compiler-internal hidden pipeline LHS locals keyed by unparseable NUL-prefixed tokens
    /// so pipeline lowering never enters `self.scopes` or shadows user identifiers.
    hidden_pipe_locals: HashMap<String, LocalId>,
    /// Deferred `Copy` checks for `[v; N]` array repeat element types (checked after unification,
    /// including when `N == 0` or `N == 1`).
    array_repeat_copy_checks: Vec<(Ty, Span)>,
    /// Stack of active `go <call>` parent/child evaluation frames (`spec/async.md §65`).
    go_parent_frames: Vec<GoParentCallFrame>,
    /// Opt-in receiver type recorder populated ONLY during `infer_fn_tolerant_with_receivers`
    /// so incomplete or unknown member accesses (`p.`, `p.va`, `p.re()`, `make().`) still
    /// retain the compiler-inferred receiver `Ty`. Always `None` during ordinary compilation.
    tolerant_member_receivers: Option<HashMap<Span, Ty>>,
    /// Type inference variables that unified/coerced against `TyData::Error` due to an
    /// earlier error in this function; maps each poisoned variable to the root-cause span
    /// so downstream `E-TYPE-INFERENCE` diagnostics are classified as `DiagnosticOrigin::Derived`.
    poisoned_vars: HashMap<crate::ty::VarId, Span>,
    /// Active callable-bound signature hints (`where F: Fn*(...) -> ...`) attached to
    /// generic inference variables while checking arguments of a generic call or fields
    /// of a generic record/variant literal.
    callable_var_hints: Vec<CallableVarHint>,
}

/// Expected callable parameter/return signature carried by a generic inference variable
/// from a `where F: Fn*(...) -> ...` bound.
#[derive(Clone, Debug)]
struct CallableVarHint {
    target: Ty,
    params: Vec<Ty>,
    result: Option<Ty>,
}

/// Explicit, zero-allocation provenance for an expected type at a coercion site.
/// Constructed on every coercion site with copyable IDs/spans only; formatting
/// and diagnostic enrichment happen strictly on the cold error path.
#[derive(Clone, Copy, Debug)]
pub(super) enum ExpectedOrigin {
    Unknown,
    FunctionReturn {
        ret_span: Option<Span>,
    },
    ClosureReturn {
        ret_span: Option<Span>,
    },
    CallArg {
        callee: FnRef,
        param_idx: u32,
        arg_pos: u32,
        is_receiver: bool,
    },
    ForeignArg {
        callee: ForeignRef,
        param_idx: u32,
    },
    TraitMethodArg {
        trait_ref: crate::ty::TraitRef,
        method_idx: u32,
        param_idx: u32,
    },
    IndirectCallArg {
        param_idx: u32,
    },
    LocalAnnotation {
        type_span: Span,
    },
    AssignTarget {
        target_span: Span,
        target_is_borrow: bool,
    },
    StructField {
        adt: AdtRef,
        variant: u32,
        field_idx: u32,
    },
    VariantArg {
        adt: AdtRef,
        variant: u32,
        field_idx: u32,
    },
    Condition {
        kind: &'static str,
    },
    IfElseBranch {
        then_span: Span,
    },
    MatchArm {
        first_arm_span: Span,
    },
    BreakValue {
        prev_span: Option<Span>,
    },
    ArrayElement {
        first_span: Option<Span>,
    },
    UnitContext,
    FallbackValue {
        lhs_span: Option<Span>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BreakTargetKind {
    Loop,
    WhileOrFor,
    Block,
    MetaBlock,
}

#[derive(Clone, Debug)]
pub(super) struct BreakTarget {
    pub(super) label: Option<String>,
    pub(super) kind: BreakTargetKind,
    pub(super) expected: Option<Ty>,
    pub(super) break_ty: Option<Ty>,
    pub(super) break_span: Option<Span>,
    pub(super) has_break: bool,
}

impl BreakTarget {
    pub(super) fn loop_target(label: Option<String>, expected: Option<Ty>) -> Self {
        Self {
            label,
            kind: BreakTargetKind::Loop,
            expected,
            break_ty: None,
            break_span: None,
            has_break: false,
        }
    }
    pub(super) fn while_or_for(label: Option<String>, unit: Ty) -> Self {
        Self {
            label,
            kind: BreakTargetKind::WhileOrFor,
            expected: None,
            break_ty: Some(unit),
            break_span: None,
            has_break: false,
        }
    }
    pub(super) fn labeled_block(label: String, expected: Option<Ty>, is_meta: bool) -> Self {
        Self {
            label: Some(label),
            kind: if is_meta {
                BreakTargetKind::MetaBlock
            } else {
                BreakTargetKind::Block
            },
            expected,
            break_ty: None,
            break_span: None,
            has_break: false,
        }
    }
    pub(super) fn allows_value(&self) -> bool {
        !matches!(self.kind, BreakTargetKind::WhileOrFor)
    }
    pub(super) fn allows_continue(&self) -> bool {
        matches!(
            self.kind,
            BreakTargetKind::Loop | BreakTargetKind::WhileOrFor
        )
    }
}

/// Infers one function body against its declared signature.
#[allow(clippy::too_many_arguments)]
pub fn infer_fn<'a>(
    items: &Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
    completed_thir: &mut [Option<Rc<ThirFn>>],
    ct: Option<&mut dyn crate::ConstEvaluator>,
    limits: crate::build::Limits,
    f: FnRef,
) -> Option<ThirFn> {
    infer_fn_inner(
        items,
        types,
        diags,
        completed_thir,
        ct,
        limits,
        f,
        false,
        None,
    )
}

/// Opt-in best-effort variant used exclusively by `semantic_index` for IDE
/// semantic snapshots: retains zonked THIR even when the function body has
/// local type errors so navigation/hover continue working around errors.
/// Never called by ordinary compilation or verification paths.
#[cfg(feature = "ide")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn infer_fn_tolerant<'a>(
    items: &Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
    completed_thir: &mut [Option<Rc<ThirFn>>],
    ct: Option<&mut dyn crate::ConstEvaluator>,
    limits: crate::build::Limits,
    f: FnRef,
) -> Option<ThirFn> {
    infer_fn_inner(
        items,
        types,
        diags,
        completed_thir,
        ct,
        limits,
        f,
        true,
        None,
    )
}

/// Opt-in best-effort variant that also returns zonked compiler-inferred
/// receiver types for member expressions (`p.`, `p.va`, `p.re()`, `make().`)
/// whose outer member/call expression errored (E8 completion).
#[cfg(feature = "ide")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn infer_fn_tolerant_with_receivers<'a>(
    items: &Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
    completed_thir: &mut [Option<Rc<ThirFn>>],
    ct: Option<&mut dyn crate::ConstEvaluator>,
    limits: crate::build::Limits,
    f: FnRef,
) -> (Option<ThirFn>, HashMap<Span, Ty>) {
    let mut receivers = HashMap::new();
    let thir = infer_fn_inner(
        items,
        types,
        diags,
        completed_thir,
        ct,
        limits,
        f,
        true,
        Some(&mut receivers),
    );
    (thir, receivers)
}

#[allow(clippy::too_many_arguments)]
fn infer_fn_inner<'a>(
    items: &Items<'a>,
    types: &mut Types,
    diags: &mut Vec<Diagnostic>,
    completed_thir: &mut [Option<Rc<ThirFn>>],
    ct: Option<&mut dyn crate::ConstEvaluator>,
    limits: crate::build::Limits,
    f: FnRef,
    retain_on_error: bool,
    receivers_out: Option<&mut HashMap<Span, Ty>>,
) -> Option<ThirFn> {
    let decl = items.func(f);
    let errors_before = diags.len();
    let capture_receivers = receivers_out.is_some();
    let mut cx = FnCx {
        items,
        types,
        diags,
        completed_thir,
        ct,
        limits,
        fn_ref: f,
        decl,
        current_module: decl.module,
        current_self_ty: decl.self_ty,
        isolated_type_params: None,
        const_eval_stack: Vec::new(),
        field_default_eval_stack: Vec::new(),
        opaque_return: None,
        opaque_return_ty: None,
        generic_names: decl.generics.iter().map(|g| g.name.clone()).collect(),
        ret_ty: decl.result,
        locals: Vec::new(),
        scopes: vec![Vec::new()],
        closures: Vec::new(),
        capture_stack: Vec::new(),
        break_targets: Vec::new(),
        defer_depth: 0,
        in_unsafe: 0,
        in_sync_depth: 0,
        in_serial_depth: 0,
        in_meta_block_depth: 0,
        in_isolated_expr_depth: 0,
        scope_frames: Vec::new(),
        named_block_scopes: Vec::new(),
        local_ptr_scopes: HashMap::new(),
        explicit_scope_overrides: HashMap::new(),
        override_target_scope: None,
        task_scope_frames: Vec::new(),
        in_select_candidate: false,
        hidden_pipe_locals: HashMap::new(),
        go_parent_frames: Vec::new(),
        array_repeat_copy_checks: Vec::new(),
        tolerant_member_receivers: capture_receivers.then(HashMap::new),
        poisoned_vars: HashMap::new(),
        callable_var_hints: Vec::new(),
    };
    if decl.name == "main"
        && decl.self_ty.is_none()
        && decl.params.is_empty()
        && decl.generics.is_empty()
    {
        let rt = cx.types.shallow(decl.result);
        let ok_ty = if let TyData::ErrorUnion { ok, .. } = *cx.types.data(rt) {
            cx.types.shallow(ok)
        } else {
            rt
        };
        let valid_entry = matches!(
            cx.types.data(ok_ty),
            TyData::Unit
                | TyData::Int(zil_ir::body::IntTy::I32 | zil_ir::body::IntTy::I64)
                | TyData::Error
        );
        if !valid_entry {
            cx.error(
                "E-ENTRY-SIGNATURE",
                decl.ast.span,
                "`main` entry return type must be `()`, `i32`, or a supported error union `()!E` / `i32!E`",
            );
        }
    }
    let mut params = Vec::new();
    for (idx, p) in decl.params.iter().enumerate() {
        let allow_self = idx == 0 && p.name == "self" && decl.self_ty.is_some();
        let lid = cx.declare_with_self_policy(&p.name, p.ty, p.mutable, p.span, allow_self);
        params.push(lid);
        // Record `ScopePtr` parameter scope targets so `x@h` and compact `h.f` work.
        if let Some(rs) = cx.scope_from_param_ty(p.ty) {
            cx.local_ptr_scopes.insert(lid, LocalScopeProv::Known(rs));
        }
    }
    // Initialize root default scope frame (`zil_scope.md §6.2`):
    // 1. Unique result-only scope parameter (`fn ring() -> Node@`, `fn chain<@r>(n: i32) -> Node@r?`).
    // 2. `self~` (or owned `self`) receiver of a `struct @S`.
    // 3. Otherwise, the function's own lazy native call scope.
    let root_frame = if let Some(r_idx) = decl.result_scope_param {
        ScopeFrame {
            label: decl.region_params.get(r_idx as usize).cloned(),
            region: Some(r_idx),
            addr: ScopeAddrSpec::Param(r_idx),
            target: Some(ScopeTarget::ParamArena(r_idx)),
            lazy_arena_local: None,
            is_loop_iter: false,
            is_closure_scope: false,
        }
    } else if let Some((self_local, adt, is_ref, addr)) = cx.self_scope_struct_receiver(&params) {
        ScopeFrame {
            label: Some("self".to_string()),
            region: None,
            addr: ScopeAddrSpec::Concrete(addr),
            target: Some(ScopeTarget::StructLocal {
                local: self_local,
                adt,
                is_ref,
            }),
            lazy_arena_local: None,
            is_loop_iter: false,
            is_closure_scope: false,
        }
    } else {
        ScopeFrame {
            label: None,
            region: None,
            addr: ScopeAddrSpec::NATIVE,
            target: None,
            lazy_arena_local: None,
            is_loop_iter: false,
            is_closure_scope: false,
        }
    };
    cx.scope_frames.push(root_frame);
    cx.push_default_task_scope(None);

    let mut body = match &decl.ast.body {
        ast::FunctionBody::Block(b) => cx.fn_block(b, decl.result, true),
        ast::FunctionBody::Expression(e) => {
            let saved_override = cx.override_target_scope;
            if let Some(r_idx) = decl.result_scope_param {
                cx.override_target_scope = Some(ResolvedScope {
                    target: ScopeTarget::ParamArena(r_idx),
                    region: Some(r_idx),
                    addr: ScopeAddrSpec::Param(r_idx),
                });
            }
            let value = cx.infer_expected(e, decl.result);
            cx.override_target_scope = saved_override;
            let ret_span = decl.ast.return_type.as_ref().map(|r| r.span);
            let value = cx.coerce_value_with(
                value,
                decl.result,
                e.span,
                ExpectedOrigin::FunctionReturn { ret_span },
            );
            let span = e.span;
            let ty = cx.types.never();
            Expr {
                kind: ExprKind::Return(Some(Box::new(value))),
                ty,
                span,
            }
        }
        ast::FunctionBody::Declaration => {
            cx.diags
                .push(diag::unsupported("body-less declarations", decl.ast.span));
            return None;
        }
    };
    body = cx.pop_and_wrap_task_scope(body);
    if let Some(root) = cx.scope_frames.pop()
        && let Some(arena_local) = root.lazy_arena_local
    {
        body = cx.wrap_with_arena_init(arena_local, root.addr, body);
    }
    let unit = cx.types.unit();
    if !cx.types.is_never(body.ty) && decl.result != unit {
        cx.diags.push(
            diag::error(
                diag::MISSING_RETURN,
                decl.ast.span,
                format!("`{}` can finish without returning a value", decl.name),
            )
            .with_reason("missing_return")
            .with_origin(zil_base::DiagnosticOrigin::RootCause),
        );
    }
    if matches!(cx.types.data(decl.result), TyData::OpaqueReturn { .. })
        && cx.opaque_return_ty.is_none()
        && cx.diags.len() == errors_before
    {
        cx.diags.push(
            diag::error(
                diag::TYPE_INFERENCE,
                decl.ast.span,
                format!(
                    "opaque return type `#Trait` on `{}` requires at least one concrete return value",
                    decl.name
                ),
            )
            .with_reason("opaque_return_unconstrained")
            .with_origin(zil_base::DiagnosticOrigin::RootCause),
        );
    }
    let explicit_scope_overrides = cx.explicit_scope_overrides;
    let array_repeat_copy_checks = std::mem::take(&mut cx.array_repeat_copy_checks);
    let collected_receivers = cx.tolerant_member_receivers.take();
    let mut thir = ThirFn {
        locals: cx.locals,
        params,
        body,
        closures: cx.closures,
        opaque_return: cx.opaque_return,
        opaque_return_ty: cx.opaque_return_ty,
    };
    let flush_receivers = |types: &mut Types,
                           collected: Option<HashMap<Span, Ty>>,
                           out: Option<&mut HashMap<Span, Ty>>| {
        if let (Some(src), Some(dst)) = (collected, out) {
            for (sp, ty) in src {
                let resolved = types.zonk(ty).unwrap_or_else(|| types.shallow(ty));
                dst.insert(sp, resolved);
            }
        }
    };
    if diags.len() > errors_before {
        if retain_on_error {
            flush_receivers(types, collected_receivers, receivers_out);
            return Some(thir);
        }
        return None;
    }
    let explicit_direct = decl.ast.with_contract.as_ref().is_some_and(|c| {
        c.items
            .iter()
            .any(|item| matches!(item, ast::ContractItem::Sync(_)))
    });
    Finalizer {
        items,
        types,
        diags,
        generics: &decl.generics,
        layout: limits.target.layout(),
        explicit_direct,
        reported_inference: false,
        reported_linear_generic: std::collections::HashSet::new(),
    }
    .function(&mut thir);
    for (elem_ty, sp) in array_repeat_copy_checks {
        let resolved = types
            .zonk(elem_ty)
            .unwrap_or_else(|| types.shallow(elem_ty));
        if !matches!(types.data(resolved), TyData::Error | TyData::Var(_))
            && !items.is_copy_in_env(resolved, &decl.generics, types)
        {
            diags.push(
                diag::error(
                    diag::TYPE_MISMATCH,
                    sp,
                    "array repeat literal `[v; N]` requires a `Copy` element type",
                )
                .with_reason("array_repeat_requires_copy")
                .with_origin(zil_base::DiagnosticOrigin::RootCause),
            );
        }
    }
    if diags.len() == errors_before {
        scope_prov::reconcile_thir_scope_provenance(
            items,
            types,
            &mut thir,
            &explicit_scope_overrides,
        );
        flush_receivers(types, collected_receivers, receivers_out);
        Some(thir)
    } else if retain_on_error {
        flush_receivers(types, collected_receivers, receivers_out);
        Some(thir)
    } else {
        None
    }
}

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    fn declare(&mut self, name: &str, ty: Ty, mutable: bool, span: Span) -> LocalId {
        self.declare_with_self_policy(name, ty, mutable, span, false)
    }

    fn declare_with_self_policy(
        &mut self,
        name: &str,
        ty: Ty,
        mutable: bool,
        span: Span,
        allow_self: bool,
    ) -> LocalId {
        if name == "self" && !allow_self {
            self.error(
                "E-RECEIVER-RESERVED-NAME",
                span,
                "`self` is a reserved receiver name and cannot be bound here",
            );
        } else if name == "Some" || name == "None" {
            self.error(
                diag::NAME_DUPLICATE,
                span,
                format!(
                    "cannot bind variable named `{name}`; `Some` and `None` are pre-imported `Option` constructors (rename the binding)"
                ),
            );
        }
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(LocalInfo {
            name: name.to_string(),
            ty,
            mutable,
            span,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.push((name.to_string(), id));
        }
        id
    }

    fn declare_hidden(&mut self, name: &str, ty: Ty, mutable: bool, span: Span) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(LocalInfo {
            name: name.to_string(),
            ty,
            mutable,
            span,
        });
        id
    }

    fn lookup_local(&self, name: &str) -> Option<LocalId> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.iter().rev().find(|(n, _)| n == name).map(|(_, l)| *l))
    }

    #[cold]
    #[inline(never)]
    fn default_reason_for_code(code: &str) -> Option<&'static str> {
        match code {
            diag::NAME_UNRESOLVED => Some("unknown_name"),
            diag::NAME_DUPLICATE => Some("duplicate_name"),
            diag::TYPE_MISMATCH => Some("type_mismatch"),
            diag::TYPE_INFERENCE => Some("unresolved_type_var"),
            diag::TYPE_ARGUMENT => Some("type_argument_arity"),
            diag::GENERIC_BOUND => Some("unsatisfied_bound"),
            diag::CALL_ARITY => Some("call_arity"),
            diag::PIPE_NOT_UNARY => Some("pipe_not_unary"),
            diag::LITERAL_RANGE => Some("literal_out_of_range"),
            diag::FLOAT_LITERAL => Some("invalid_float_literal"),
            diag::NUMERIC_CONVERSION => Some("invalid_numeric_conversion"),
            diag::OPERATOR_TYPE => Some("operator_type"),
            diag::UNKNOWN_FIELD => Some("unknown_member"),
            diag::RECORD_MISSING_FIELD => Some("missing_struct_fields"),
            diag::RECORD_DUPLICATE_FIELD => Some("duplicate_struct_field"),
            diag::RECORD_UNKNOWN_FIELD => Some("unknown_struct_field"),
            diag::ENUM_VARIANT => Some("unknown_variant"),
            diag::ENUM_ARITY => Some("enum_variant_arity"),
            diag::MATCH_ARITY => Some("match_pattern_arity"),
            diag::MATCH_NONEXHAUSTIVE => Some("missing_match_arms"),
            diag::PATTERN_REFUTABLE => Some("refutable_pattern"),
            diag::ASSIGN_IMMUTABLE => Some("assign_immutable"),
            diag::ASSIGN_TARGET => Some("not_a_place"),
            diag::MISSING_RETURN => Some("missing_return"),
            diag::LOOP_CONTROL => Some("invalid_loop_control"),
            diag::ARRAY_LENGTH => Some("invalid_array_length"),
            diag::FFI_DECLARATION => Some("invalid_ffi_declaration"),
            diag::FFI_UNSAFE => Some("ffi_requires_trust"),
            diag::TRUST_REQUIRED => Some("trust_required"),
            diag::DROP_BINDING => Some("invalid_drop_binding"),
            diag::DROP_DUPLICATE => Some("duplicate_drop"),
            diag::DROP_SIGNATURE => Some("invalid_drop_signature"),
            diag::RESOURCE_TYPE => Some("invalid_resource_type"),
            diag::ERROR_INJECTION => Some("error_injection"),
            diag::TRY_NOT_ERROR => Some("try_operand_not_fallible"),
            diag::TRY_RETURN_TYPE => Some("try_return_type"),
            diag::TRY_ERROR_TYPE => Some("try_error_type_mismatch"),
            diag::UNUSED_ERROR_UNION => Some("unused_error_union"),
            diag::MUST_USE => Some("must_use_ignored"),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn error(&mut self, code: &str, span: Span, message: impl Into<String>) {
        let mut d =
            diag::error(code, span, message).with_origin(zil_base::DiagnosticOrigin::RootCause);
        if let Some(reason) = Self::default_reason_for_code(code) {
            d = d.with_reason(reason);
        }
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn poison_vars_in(&mut self, ty: Ty, cause_span: Span, depth: u32) {
        if depth > 32 {
            return;
        }
        let t = self.types.shallow(ty);
        match self.types.data(t).clone() {
            TyData::Var(v) => {
                self.poisoned_vars.entry(v).or_insert(cause_span);
            }
            TyData::Adt { args, .. } => {
                for a in args {
                    self.poison_vars_in(a, cause_span, depth + 1);
                }
            }
            TyData::Tuple(elems) | TyData::Union { members: elems, .. } => {
                for e in elems {
                    self.poison_vars_in(e, cause_span, depth + 1);
                }
            }
            TyData::Array { element, .. }
            | TyData::Slice(element)
            | TyData::Ref {
                pointee: element, ..
            }
            | TyData::ScopePtr {
                pointee: element, ..
            }
            | TyData::RawPtr {
                pointee: element, ..
            } => {
                self.poison_vars_in(element, cause_span, depth + 1);
            }
            TyData::ArrayConst { element, length } => {
                self.poison_vars_in(element, cause_span, depth + 1);
                self.poison_vars_in(length, cause_span, depth + 1);
            }
            TyData::ErrorUnion { ok, err } => {
                self.poison_vars_in(ok, cause_span, depth + 1);
                self.poison_vars_in(err, cause_span, depth + 1);
            }
            TyData::FnPtr { params, result, .. }
            | TyData::Closure { params, result, .. }
            | TyData::ImplCallable { params, result, .. }
            | TyData::DynCallable { params, result, .. } => {
                for p in params {
                    self.poison_vars_in(p, cause_span, depth + 1);
                }
                self.poison_vars_in(result, cause_span, depth + 1);
            }
            TyData::Opaque(kind) => match kind {
                OpaqueKind::Mutex(inner)
                | OpaqueKind::MutexGuard(inner)
                | OpaqueKind::Pool(inner)
                | OpaqueKind::Cell(inner)
                | OpaqueKind::Vec(inner)
                | OpaqueKind::VecIntoIter(inner)
                | OpaqueKind::AsyncTask { result: inner, .. } => {
                    self.poison_vars_in(inner, cause_span, depth + 1);
                }
                OpaqueKind::ForeignCallback { params, result } => {
                    for p in params {
                        self.poison_vars_in(p, cause_span, depth + 1);
                    }
                    self.poison_vars_in(result, cause_span, depth + 1);
                }
                OpaqueKind::AsyncTaskReservation {
                    type_args,
                    params,
                    result,
                    ..
                } => {
                    for a in type_args {
                        self.poison_vars_in(a, cause_span, depth + 1);
                    }
                    for p in params {
                        self.poison_vars_in(p, cause_span, depth + 1);
                    }
                    self.poison_vars_in(result, cause_span, depth + 1);
                }
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup => {}
            },
            TyData::OpaqueReturn { owner_args, .. } => {
                for a in owner_args {
                    self.poison_vars_in(a, cause_span, depth + 1);
                }
            }
            TyData::Dyn {
                trait_args,
                assoc_bindings,
                ..
            }
            | TyData::BoxDyn {
                trait_args,
                assoc_bindings,
                ..
            } => {
                for a in trait_args {
                    self.poison_vars_in(a, cause_span, depth + 1);
                }
                for (_, at) in assoc_bindings {
                    self.poison_vars_in(at, cause_span, depth + 1);
                }
            }
            TyData::Assoc { base, .. } => {
                self.poison_vars_in(base, cause_span, depth + 1);
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Error => {}
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn find_earlier_error_span(&self, span: Span) -> Option<Span> {
        self.diags.iter().rev().find_map(|d| {
            let ds = d.span?;
            (ds.file == span.file && ds.start <= span.end && span.start <= ds.end).then_some(ds)
        })
    }

    #[cold]
    #[inline(never)]
    pub(super) fn report_type_inference_error(
        &mut self,
        var: crate::ty::VarId,
        span: Span,
        msg: &'static str,
    ) {
        if let Some(cause_span) = self.poisoned_vars.get(&var).copied() {
            let mut d = diag::error(diag::TYPE_INFERENCE, span, msg)
                .with_reason("type_inference_after_error")
                .with_origin(zil_base::DiagnosticOrigin::Derived);
            d.relate(
                zil_base::DiagnosticRole::Input,
                Some(cause_span),
                None,
                "earlier error prevented inferring this type",
            );
            self.diags.push(d);
        } else {
            self.diags.push(
                diag::error(diag::TYPE_INFERENCE, span, msg)
                    .with_reason("unresolved_type_var")
                    .with_origin(zil_base::DiagnosticOrigin::RootCause),
            );
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn report_assign_target_after_error(&mut self, span: Span, err_expr_span: Span) {
        let mut d = diag::error(diag::ASSIGN_TARGET, span, "only a place can be assigned")
            .with_reason("assign_target_after_error")
            .with_origin(zil_base::DiagnosticOrigin::Derived);
        let cause = self
            .find_earlier_error_span(err_expr_span)
            .unwrap_or(err_expr_span);
        if cause != Span::default() {
            d.relate(
                zil_base::DiagnosticRole::Input,
                Some(cause),
                None,
                "target expression failed to type-check here",
            );
        }
        self.diags.push(d);
    }

    fn unsupported(&mut self, feature: &str, span: Span) {
        self.diags.push(diag::unsupported(feature, span));
    }

    fn scope_from_param_ty(&self, ty: Ty) -> Option<ResolvedScope> {
        let t = self.types.shallow(ty);
        if let TyData::ScopePtr {
            scope: Some(r),
            addr,
            ..
        } = self.types.data(t)
        {
            return Some(ResolvedScope {
                target: ScopeTarget::ParamArena(*r),
                region: Some(*r),
                addr: *addr,
            });
        }
        if let TyData::Adt {
            adt: AdtRef(0),
            args,
            ..
        } = self.types.data(t)
            && args.len() == 1
        {
            return self.scope_from_param_ty(args[0]);
        }
        if let TyData::Adt {
            adt,
            regions,
            scope_addrs,
            ..
        } = self.types.data(t)
            && *adt != AdtRef(0)
            && regions.len() == 1
            && let Some(r) = regions[0]
        {
            let addr = scope_addrs
                .first()
                .copied()
                .unwrap_or(ScopeAddrSpec::Param(r));
            return Some(ResolvedScope {
                target: ScopeTarget::ParamArena(r),
                region: Some(r),
                addr,
            });
        }
        None
    }

    fn self_scope_struct_receiver(
        &self,
        params: &[LocalId],
    ) -> Option<(LocalId, AdtRef, bool, ScopeAddr)> {
        let &self_lid = params.first()?;
        if self.locals[self_lid.0 as usize].name != "self" {
            return None;
        }
        let sty = self.types.shallow(self.locals[self_lid.0 as usize].ty);
        if let TyData::Ref {
            mutable: true,
            pointee,
            ..
        } = self.types.data(sty)
        {
            if let TyData::Adt { adt, .. } = self.types.data(self.types.shallow(*pointee))
                && let Some(addr) = self.items.adt(*adt).scope_addr
            {
                return Some((self_lid, *adt, true, addr));
            }
            return None;
        }
        if let TyData::Adt { adt, .. } = self.types.data(sty) {
            return self
                .items
                .adt(*adt)
                .scope_addr
                .map(|addr| (self_lid, *adt, false, addr));
        }
        None
    }

    fn self_scope_struct_any(&self) -> Option<(LocalId, AdtRef, bool, ScopeAddr)> {
        let self_lid = self.lookup_local("self")?;
        let sty = self.types.shallow(self.locals[self_lid.0 as usize].ty);
        if let TyData::Ref { pointee, .. } = self.types.data(sty) {
            if let TyData::Adt { adt, .. } = self.types.data(self.types.shallow(*pointee))
                && let Some(addr) = self.items.adt(*adt).scope_addr
            {
                return Some((self_lid, *adt, true, addr));
            }
            return None;
        }
        if let TyData::Adt { adt, .. } = self.types.data(sty) {
            return self
                .items
                .adt(*adt)
                .scope_addr
                .map(|addr| (self_lid, *adt, false, addr));
        }
        None
    }

    fn wrap_with_arena_init(
        &mut self,
        arena_local: LocalId,
        addr: ScopeAddrSpec,
        inner: Expr,
    ) -> Expr {
        let span = inner.span;
        let inner_ty = inner.ty;
        let arena_ty = self.locals[arena_local.0 as usize].ty;
        let init_stmt = Stmt::Let {
            pattern: Pat {
                kind: PatKind::Binding(arena_local),
                ty: arena_ty,
                span,
            },
            init: Expr {
                kind: ExprKind::ScopeArenaNew { addr },
                ty: arena_ty,
                span,
            },
        };
        let stmts = if let ExprKind::Block(mut existing) = inner.kind {
            existing.insert(0, init_stmt);
            existing
        } else {
            vec![init_stmt, Stmt::Expr(inner)]
        };
        Expr {
            kind: ExprKind::Block(stmts),
            ty: inner_ty,
            span,
        }
    }

    fn current_bare_scope(&self) -> Option<BareScopeDefault> {
        if let Some(ov) = self.override_target_scope {
            return Some(BareScopeDefault {
                scope: ov.region,
                addr: ov.addr,
            });
        }
        self.scope_frames.last().map(|f| BareScopeDefault {
            scope: f.region,
            addr: f.addr,
        })
    }

    fn local_scope_bindings(&self) -> Vec<LocalScopeBinding> {
        let mut out = Vec::new();
        for f in &self.named_block_scopes {
            if let Some(lbl) = &f.label {
                out.push(LocalScopeBinding {
                    name: lbl.clone(),
                    region: f.region,
                    addr: f.addr,
                });
            }
        }
        for f in &self.scope_frames {
            if let Some(lbl) = &f.label {
                out.push(LocalScopeBinding {
                    name: lbl.clone(),
                    region: f.region,
                    addr: f.addr,
                });
            }
        }
        for scope in &self.scopes {
            for (name, lid) in scope {
                let ty = self.types.shallow(self.locals[lid.0 as usize].ty);
                if let TyData::Adt { adt, .. } = self.types.data(ty) {
                    if let Some(addr) = self.items.adt(*adt).scope_addr {
                        out.push(LocalScopeBinding {
                            name: name.clone(),
                            region: None,
                            addr: ScopeAddrSpec::Concrete(addr),
                        });
                    }
                } else if let TyData::Ref { pointee, .. } = self.types.data(ty) {
                    if let TyData::Adt { adt, .. } = self.types.data(self.types.shallow(*pointee))
                        && let Some(addr) = self.items.adt(*adt).scope_addr
                    {
                        out.push(LocalScopeBinding {
                            name: name.clone(),
                            region: None,
                            addr: ScopeAddrSpec::Concrete(addr),
                        });
                    }
                } else if let TyData::ScopePtr { scope, addr, .. } = self.types.data(ty) {
                    out.push(LocalScopeBinding {
                        name: name.clone(),
                        region: *scope,
                        addr: *addr,
                    });
                }
            }
        }
        out
    }

    fn materialize_frame_target(
        &mut self,
        frame_idx: usize,
        is_named_block: bool,
        span: Span,
    ) -> ResolvedScope {
        let frame = if is_named_block {
            &self.named_block_scopes[frame_idx]
        } else {
            &self.scope_frames[frame_idx]
        };
        if let Some(target) = frame.target {
            return ResolvedScope {
                target,
                region: frame.region,
                addr: frame.addr,
            };
        }
        let addr = frame.addr;
        let region = frame.region;
        let arena_name = match &frame.label {
            Some(lbl) => format!("__scope_arena_local_{lbl}"),
            None => "__scope_arena_local".to_string(),
        };
        let arena_ty = self
            .types
            .intern(TyData::Opaque(OpaqueKind::ScopeArena(addr)));
        let lid = self.declare_hidden(&arena_name, arena_ty, true, span);
        let target = ScopeTarget::LocalArena(lid);
        let frame_mut = if is_named_block {
            &mut self.named_block_scopes[frame_idx]
        } else {
            &mut self.scope_frames[frame_idx]
        };
        frame_mut.target = Some(target);
        frame_mut.lazy_arena_local = Some(lid);
        ResolvedScope {
            target,
            region,
            addr,
        }
    }

    fn ensure_default_scope(&mut self, span: Span) -> ResolvedScope {
        if let Some(ov) = self.override_target_scope {
            return ov;
        }
        let idx = self.scope_frames.len().saturating_sub(1);
        self.materialize_frame_target(idx, false, span)
    }

    fn resolve_named_scope_target(&mut self, name: &str, span: Span) -> Option<ResolvedScope> {
        // 0. Active labeled merge scope frame `lbl: @g { ... }` (innermost wins).
        if let Some(idx) = self
            .scope_frames
            .iter()
            .rposition(|f| f.label.as_deref() == Some(name))
        {
            return Some(self.materialize_frame_target(idx, false, span));
        }
        // 1. Named block label `blk: { ... }` (innermost wins).
        if let Some(idx) = self
            .named_block_scopes
            .iter()
            .rposition(|f| f.label.as_deref() == Some(name))
        {
            return Some(self.materialize_frame_target(idx, true, span));
        }
        // 2. Local variable: `struct @S` (by value or `&mut S`) or `ScopePtr` handle `h`.
        if let Some(lid) = self.lookup_local(name) {
            let ty = self.types.shallow(self.locals[lid.0 as usize].ty);
            let td = self.types.data(ty).clone();
            if let TyData::Adt { adt, .. } = td {
                if let Some(addr) = self.items.adt(adt).scope_addr {
                    return Some(ResolvedScope {
                        target: ScopeTarget::StructLocal {
                            local: lid,
                            adt,
                            is_ref: false,
                        },
                        region: None,
                        addr: ScopeAddrSpec::Concrete(addr),
                    });
                }
            } else if let TyData::Ref {
                mutable, pointee, ..
            } = td
            {
                let ref_scope =
                    if let TyData::Adt { adt, .. } = self.types.data(self.types.shallow(pointee)) {
                        self.items.adt(*adt).scope_addr.map(|addr| (*adt, addr))
                    } else {
                        None
                    };
                if let Some((adt, addr)) = ref_scope {
                    if !mutable {
                        self.error(
                            diag::ASSIGN_IMMUTABLE,
                            span,
                            format!(
                                "cannot place into shared scope reference `{name}` (requires `~`)"
                            ),
                        );
                    }
                    return Some(ResolvedScope {
                        target: ScopeTarget::StructLocal {
                            local: lid,
                            adt,
                            is_ref: true,
                        },
                        region: None,
                        addr: ScopeAddrSpec::Concrete(addr),
                    });
                }
            } else if let TyData::ScopePtr { scope, addr, .. } = td {
                if let Some(&LocalScopeProv::Known(rs)) = self.local_ptr_scopes.get(&lid) {
                    return Some(rs);
                }
                if let Some(r_idx) = scope {
                    return Some(ResolvedScope {
                        target: ScopeTarget::ParamArena(r_idx),
                        region: Some(r_idx),
                        addr,
                    });
                }
                let def = self.ensure_default_scope(span);
                return Some(def);
            }
        }
        // 3. Function `<@r>` scope parameter.
        if let Some(r_idx) = self.decl.region_params.iter().rposition(|r| r == name) {
            return Some(ResolvedScope {
                target: ScopeTarget::ParamArena(r_idx as u32),
                region: Some(r_idx as u32),
                addr: ScopeAddrSpec::Param(r_idx as u32),
            });
        }
        None
    }

    fn resolve_scope_target(
        &mut self,
        scope_ref: Option<&ast::ScopeRef>,
        span: Span,
    ) -> Option<ResolvedScope> {
        let Some(sr) = scope_ref else {
            return Some(self.ensure_default_scope(span));
        };
        let Some(name) = sr.as_single_name() else {
            self.error(
                diag::NAME_UNRESOLVED,
                span,
                format!("unsupported scope target `{}`", sr.path.join(".")),
            );
            return None;
        };
        if let Some(rs) = self.resolve_named_scope_target(name, span) {
            Some(rs)
        } else {
            self.error(
                diag::NAME_UNRESOLVED,
                span,
                format!("unknown scope target `{name}`"),
            );
            None
        }
    }

    fn extract_type_ref_scope_override(
        &mut self,
        t: &ast::TypeRef,
        span: Span,
    ) -> Option<ResolvedScope> {
        if let ast::TypeKind::ScopePtr {
            scope: Some(sr), ..
        } = &t.kind
        {
            return sr
                .as_single_name()
                .and_then(|n| self.resolve_named_scope_target(n, span));
        }
        if let ast::TypeKind::Optional { ty }
        | ast::TypeKind::Group(ty)
        | ast::TypeKind::ErrorUnion { ok: ty, .. } = &t.kind
        {
            return self.extract_type_ref_scope_override(ty, span);
        }
        None
    }

    /// Best-effort deduction of the backing scope target for an expression of type `ScopePtr`
    /// (or `Option<ScopePtr>`), used for `x@h` and compact `ScopeDeref`.
    fn infer_expr_scope(&self, e: &Expr) -> Option<ResolvedScope> {
        if let ExprKind::UnsizeDyn { expr, .. } = &e.kind {
            return self.infer_expr_scope(expr);
        }
        if let ExprKind::ScopePlace { target, addr, .. }
        | ExprKind::ScopeTryPlace { target, addr, .. }
        | ExprKind::ScopeMerge { target, addr, .. } = &e.kind
        {
            let region = match target {
                ScopeTarget::ParamArena(r) => Some(*r),
                ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
            };
            return Some(ResolvedScope {
                target: *target,
                region,
                addr: *addr,
            });
        }
        if let ExprKind::Local(lid) = &e.kind {
            if let Some(&prov) = self.local_ptr_scopes.get(lid) {
                return match prov {
                    LocalScopeProv::Known(rs) => Some(rs),
                    LocalScopeProv::Unknown => None,
                };
            }
            let ty = self.types.shallow(self.locals[lid.0 as usize].ty);
            if let TyData::Adt { adt, .. } = self.types.data(ty)
                && let Some(addr) = self.items.adt(*adt).scope_addr
            {
                return Some(ResolvedScope {
                    target: ScopeTarget::StructLocal {
                        local: *lid,
                        adt: *adt,
                        is_ref: false,
                    },
                    region: None,
                    addr: ScopeAddrSpec::Concrete(addr),
                });
            }
            if let TyData::Ref { pointee, .. } = self.types.data(ty)
                && let TyData::Adt { adt, .. } = self.types.data(self.types.shallow(*pointee))
                && let Some(addr) = self.items.adt(*adt).scope_addr
            {
                return Some(ResolvedScope {
                    target: ScopeTarget::StructLocal {
                        local: *lid,
                        adt: *adt,
                        is_ref: true,
                    },
                    region: None,
                    addr: ScopeAddrSpec::Concrete(addr),
                });
            }
            return None;
        }
        if let ExprKind::Field { base, adt, .. } = &e.kind {
            if let Some(addr) = self.items.adt(*adt).scope_addr {
                if let ExprKind::Local(lid) = base.kind {
                    return Some(ResolvedScope {
                        target: ScopeTarget::StructLocal {
                            local: lid,
                            adt: *adt,
                            is_ref: false,
                        },
                        region: None,
                        addr: ScopeAddrSpec::Concrete(addr),
                    });
                }
                if let ExprKind::Deref(inner) = &base.kind
                    && let ExprKind::Local(lid) = inner.kind
                {
                    return Some(ResolvedScope {
                        target: ScopeTarget::StructLocal {
                            local: lid,
                            adt: *adt,
                            is_ref: true,
                        },
                        region: None,
                        addr: ScopeAddrSpec::Concrete(addr),
                    });
                }
            }
            return self.infer_expr_scope(base);
        }
        if let ExprKind::ScopeDeref { ptr, arena, addr } = &e.kind {
            if let Some(t) = arena {
                let region = match t {
                    ScopeTarget::ParamArena(r) => Some(*r),
                    ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
                };
                return Some(ResolvedScope {
                    target: *t,
                    region,
                    addr: *addr,
                });
            }
            return self.infer_expr_scope(ptr);
        }
        if let ExprKind::Call {
            callee,
            scope_args,
            scope_addrs,
            ..
        } = &e.kind
        {
            let r_idx = self.items.func(*callee).result_scope_param?;
            let target = scope_args
                .iter()
                .find(|(ri, _, _)| *ri == r_idx)
                .map(|(_, t, _)| *t)?;
            let addr = scope_addrs
                .get(r_idx as usize)
                .copied()
                .unwrap_or(ScopeAddrSpec::NATIVE);
            let region = match target {
                ScopeTarget::ParamArena(r) => Some(r),
                ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
            };
            return Some(ResolvedScope {
                target,
                region,
                addr,
            });
        }
        if let ExprKind::Try(inner)
        | ExprKind::Deref(inner)
        | ExprKind::Borrow { place: inner, .. }
        | ExprKind::TupleField { base: inner, .. }
        | ExprKind::Index { base: inner, .. } = &e.kind
        {
            return self.infer_expr_scope(inner);
        }
        if let ExprKind::Intrinsic {
            op:
                zil_ir::body::IntrinsicOp::VecBorrow { .. }
                | zil_ir::body::IntrinsicOp::VecPop
                | zil_ir::body::IntrinsicOp::VecSlice { .. }
                | zil_ir::body::IntrinsicOp::VecIntoIter
                | zil_ir::body::IntrinsicOp::VecIntoIterNext,
            args,
        } = &e.kind
        {
            return args.first().and_then(|a| self.infer_expr_scope(a));
        }
        if let ExprKind::Adt {
            adt: AdtRef(0),
            variant: 1,
            fields,
            ..
        } = &e.kind
        {
            return fields.first().and_then(|f| self.infer_expr_scope(f));
        }
        if let ExprKind::Adt { adt, fields, .. } = &e.kind
            && *adt != AdtRef(0)
            && self.items.adt(*adt).region_params == 1
        {
            let mut agreed: Option<ResolvedScope> = None;
            for f in fields {
                if let Some(rs) = self.infer_expr_scope(f) {
                    match agreed {
                        None => agreed = Some(rs),
                        Some(prev) if prev.target == rs.target && prev.addr == rs.addr => {}
                        Some(_) => return None,
                    }
                } else if self.ty_may_carry_scope(f.ty) {
                    return None;
                }
            }
            if agreed.is_some() {
                return agreed;
            }
        }
        if let ExprKind::Block(stmts) = &e.kind {
            return stmts.last().and_then(|s| {
                if let Stmt::Expr(inner) = s {
                    self.infer_expr_scope(inner)
                } else {
                    None
                }
            });
        }
        if let ExprKind::If {
            then, otherwise, ..
        } = &e.kind
        {
            let mut agreed: Option<ResolvedScope> = None;
            let branches: [Option<&Expr>; 2] = [Some(then.as_ref()), otherwise.as_deref()];
            for b in branches.into_iter().flatten() {
                if self.types.is_never(b.ty) {
                    continue;
                }
                if matches!(
                    b.kind,
                    ExprKind::Adt {
                        adt: AdtRef(0),
                        variant: 0,
                        ..
                    }
                ) {
                    continue;
                }
                if let Some(rs) = self.infer_expr_scope(b) {
                    match agreed {
                        None => agreed = Some(rs),
                        Some(prev) if prev.target == rs.target && prev.addr == rs.addr => {}
                        Some(_) => return None,
                    }
                } else if self.ty_may_carry_scope(b.ty) {
                    return None;
                }
            }
            return agreed;
        }
        if let ExprKind::Match { arms, .. } = &e.kind {
            let mut agreed: Option<ResolvedScope> = None;
            for a in arms {
                if self.types.is_never(a.body.ty) {
                    continue;
                }
                if matches!(
                    a.body.kind,
                    ExprKind::Adt {
                        adt: AdtRef(0),
                        variant: 0,
                        ..
                    }
                ) {
                    continue;
                }
                if let Some(rs) = self.infer_expr_scope(&a.body) {
                    match agreed {
                        None => agreed = Some(rs),
                        Some(prev) if prev.target == rs.target && prev.addr == rs.addr => {}
                        Some(_) => return None,
                    }
                } else if self.ty_may_carry_scope(a.body.ty) {
                    return None;
                }
            }
            return agreed;
        }
        None
    }

    fn root_direct_local_for_prov(e: &Expr) -> Option<LocalId> {
        if let ExprKind::Local(lid) = &e.kind {
            Some(*lid)
        } else if let ExprKind::Field { base, .. }
        | ExprKind::TupleField { base, .. }
        | ExprKind::Index { base, .. } = &e.kind
        {
            Self::root_direct_local_for_prov(base)
        } else {
            None
        }
    }

    fn local_has_fixed_scope(&self, lid: LocalId) -> bool {
        let Some(info) = self.locals.get(lid.0 as usize) else {
            return false;
        };
        let ty = self.types.shallow(info.ty);
        if let TyData::Adt { adt, .. } = self.types.data(ty)
            && self.items.adt(*adt).scope_addr.is_some()
        {
            return true;
        }
        if let TyData::Ref { pointee, .. } = self.types.data(ty)
            && let TyData::Adt { adt, .. } = self.types.data(self.types.shallow(*pointee))
            && self.items.adt(*adt).scope_addr.is_some()
        {
            return true;
        }
        matches!(
            self.scope_from_param_ty(ty),
            Some(ResolvedScope {
                target: ScopeTarget::ParamArena(_),
                ..
            })
        )
    }

    pub(super) fn poison_place_scope(&mut self, place: &Expr) {
        if let Some(lid) = Self::root_direct_local_for_prov(place)
            && !self.local_has_fixed_scope(lid)
        {
            self.local_ptr_scopes.insert(lid, LocalScopeProv::Unknown);
        }
    }

    pub(super) fn update_assign_place_scope(&mut self, place: &Expr, rhs: &Expr) {
        let Some(lid) = Self::root_direct_local_for_prov(place) else {
            return;
        };
        if self.local_has_fixed_scope(lid) {
            return;
        }
        if matches!(
            rhs.kind,
            ExprKind::Adt {
                adt: AdtRef(0),
                variant: 0,
                ..
            }
        ) {
            return;
        }
        let rhs_scope = self.infer_expr_scope(rhs);
        let next = match (self.local_ptr_scopes.get(&lid).copied(), rhs_scope) {
            (Some(LocalScopeProv::Known(prev)), Some(rs))
                if prev.target == rs.target && prev.addr == rs.addr =>
            {
                LocalScopeProv::Known(prev)
            }
            (None, Some(rs)) => LocalScopeProv::Known(rs),
            _ => LocalScopeProv::Unknown,
        };
        self.local_ptr_scopes.insert(lid, next);
    }

    fn ty_may_carry_scope(&self, ty: Ty) -> bool {
        let fty = self.types.shallow(ty);
        matches!(
            self.types.data(fty),
            TyData::ScopePtr { .. } | TyData::Adt { .. } | TyData::Ref { .. } | TyData::Tuple(_)
        ) && !matches!(
            self.types.data(fty),
            TyData::Adt { regions, args, .. } if regions.is_empty() && args.is_empty()
        )
    }

    fn resolve_scope_deref_arena(
        &self,
        ptr_expr: &Expr,
        scope: Option<u32>,
        addr: ScopeAddrSpec,
    ) -> Option<ScopeTarget> {
        if let Some(rs) = self.infer_expr_scope(ptr_expr) {
            return Some(rs.target);
        }
        if let Some(r_idx) = scope {
            return Some(ScopeTarget::ParamArena(r_idx));
        }
        if let Some((lid, adt, is_ref, s_addr)) = self.self_scope_struct_any()
            && self.types.shallow_scope_addr(addr) == ScopeAddrSpec::Concrete(s_addr)
        {
            return Some(ScopeTarget::StructLocal {
                local: lid,
                adt,
                is_ref,
            });
        }
        for f in self.scope_frames.iter().rev() {
            if let Some(t) = f.target
                && self.types.shallow_scope_addr(f.addr) == self.types.shallow_scope_addr(addr)
            {
                return Some(t);
            }
        }
        None
    }

    fn in_isolated_module_context<F>(
        &mut self,
        target_mod: ModIdx,
        target_self_ty: Option<Ty>,
        target_type_params: Vec<(String, Ty)>,
        extra_scope_frame: Option<ScopeFrame>,
        f: F,
    ) -> Expr
    where
        F: FnOnce(&mut Self) -> Expr,
    {
        let saved_mod = self.current_module;
        let saved_self_ty = self.current_self_ty;
        let saved_isolated_params = self.isolated_type_params.replace(target_type_params);
        let saved_opaque_return = self.opaque_return.take();
        let saved_opaque_return_ty = self.opaque_return_ty.take();
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_cap = std::mem::take(&mut self.capture_stack);
        let saved_break_targets = std::mem::take(&mut self.break_targets);
        let saved_defer = self.defer_depth;
        let saved_unsafe = self.in_unsafe;
        let saved_sync = self.in_sync_depth;
        let saved_serial = self.in_serial_depth;
        let saved_meta_block = self.in_meta_block_depth;
        let saved_select_cand = self.in_select_candidate;
        let saved_isolated_depth = self.in_isolated_expr_depth;
        let saved_scope_frames = std::mem::take(&mut self.scope_frames);
        let saved_named_blocks = std::mem::take(&mut self.named_block_scopes);
        let saved_override = self.override_target_scope.take();
        let saved_task_scopes = std::mem::take(&mut self.task_scope_frames);
        let saved_hidden_pipe = std::mem::take(&mut self.hidden_pipe_locals);
        let saved_go_parents = std::mem::take(&mut self.go_parent_frames);

        self.current_module = target_mod;
        self.current_self_ty = target_self_ty;
        self.scopes.push(Vec::new());
        self.defer_depth = 0;
        self.in_unsafe = 0;
        self.in_sync_depth = 0;
        self.in_serial_depth = 0;
        self.in_meta_block_depth = 0;
        self.in_select_candidate = false;
        self.in_isolated_expr_depth = saved_isolated_depth + 1;
        let has_extra_scope = extra_scope_frame.is_some();
        if let Some(frame) = extra_scope_frame {
            self.scope_frames.push(frame);
        } else {
            self.scope_frames.push(ScopeFrame {
                label: None,
                region: None,
                addr: ScopeAddrSpec::NATIVE,
                target: None,
                lazy_arena_local: None,
                is_loop_iter: false,
                is_closure_scope: false,
            });
        }
        self.push_default_task_scope(None);

        let mut expr = f(self);

        expr = self.pop_and_wrap_task_scope(expr);
        if !has_extra_scope
            && let Some(frame) = self.scope_frames.pop()
            && let Some(aid) = frame.lazy_arena_local
        {
            expr = self.wrap_with_arena_init(aid, frame.addr, expr);
        }

        self.current_module = saved_mod;
        self.current_self_ty = saved_self_ty;
        self.isolated_type_params = saved_isolated_params;
        self.opaque_return = saved_opaque_return;
        self.opaque_return_ty = saved_opaque_return_ty;
        self.scopes = saved_scopes;
        self.capture_stack = saved_cap;
        self.break_targets = saved_break_targets;
        self.defer_depth = saved_defer;
        self.in_unsafe = saved_unsafe;
        self.in_sync_depth = saved_sync;
        self.in_serial_depth = saved_serial;
        self.in_meta_block_depth = saved_meta_block;
        self.in_select_candidate = saved_select_cand;
        self.in_isolated_expr_depth = saved_isolated_depth;
        self.scope_frames = saved_scope_frames;
        self.named_block_scopes = saved_named_blocks;
        self.override_target_scope = saved_override;
        self.task_scope_frames = saved_task_scopes;
        self.hidden_pipe_locals = saved_hidden_pipe;
        self.go_parent_frames = saved_go_parents;
        expr
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_field_default(
        &mut self,
        adt: AdtRef,
        variant: u32,
        field_idx: u32,
        args: &[Ty],
        adt_ty: Ty,
        def_expr: &ast::Expr,
        expected_ty: Ty,
        extra_scope_frame: Option<ScopeFrame>,
        callsite_span: Span,
    ) -> Expr {
        let key = (adt, variant, field_idx);
        if self.field_default_eval_stack.contains(&key) {
            let decl = self.items.adt(adt);
            let adt_name = decl.name.clone();
            let field_name = decl.variants[variant as usize].fields[field_idx as usize]
                .name
                .clone();
            self.error(
                diag::NAME_UNRESOLVED,
                callsite_span,
                format!("cyclic default value for field `{adt_name}.{field_name}`"),
            );
            return self.err_expr(callsite_span);
        }
        let decl = self.items.adt(adt);
        let target_mod = decl.module;
        let type_params: Vec<(String, Ty)> = decl
            .generics
            .iter()
            .zip(args.iter().copied())
            .map(|(name, ty)| (name.clone(), ty))
            .collect();
        self.field_default_eval_stack.push(key);
        let expr = self.in_isolated_module_context(
            target_mod,
            Some(adt_ty),
            type_params,
            extra_scope_frame,
            |cx| cx.infer_expected(def_expr, expected_ty),
        );
        self.field_default_eval_stack.pop();
        expr
    }

    fn infer_const_ref(&mut self, cid: ConstRef, span: Span) -> Expr {
        if self.const_eval_stack.contains(&cid) {
            self.error(
                diag::NAME_UNRESOLVED,
                span,
                format!("cyclic constant `{}`", self.items.const_decl(cid).name),
            );
            return self.err_expr(span);
        }
        let info = self.items.const_decl(cid);
        let Some(value_ast) = info.value else {
            self.error(
                diag::NAME_UNRESOLVED,
                span,
                format!("constant `{}` has no value", info.name),
            );
            return self.err_expr(span);
        };
        let target_mod = info.module;
        let expected_ty = info.ty;
        self.const_eval_stack.push(cid);
        let mut expr = self.in_isolated_module_context(target_mod, None, Vec::new(), None, |cx| {
            if let Some(ty) = expected_ty {
                cx.infer_expected(value_ast, ty)
            } else {
                cx.infer(value_ast)
            }
        });
        if let Some(ty) = expected_ty {
            expr = self.coerce_value(expr, ty, span);
        }
        expr.span = span;
        self.const_eval_stack.pop();
        expr
    }

    fn infer_slice_borrow(
        &mut self,
        object: &ast::Expr,
        start: Option<&ast::Expr>,
        end: Option<&ast::Expr>,
        inclusive: bool,
        mutable: bool,
        span: Span,
    ) -> Expr {
        let base = self.infer(object);
        let base = self.auto_deref(base);
        if mutable && is_place(&base.kind) {
            self.check_mutable_place(&base, "borrowed exclusively");
        }
        let usize_ty = self.types.int(IntTy::Usize);
        let start = start.map(|e| {
            let idx = self.infer(e);
            let idx = self.scalar_read(idx);
            let it = self.types.shallow(idx.ty);
            if let TyData::Var(_) = self.types.data(it) {
                let _ = self.types.unify(idx.ty, usize_ty);
            } else if !matches!(self.types.data(it), TyData::Int(_) | TyData::Error) {
                self.error(diag::OPERATOR_TYPE, e.span, "slice bounds must be integers");
            }
            Box::new(idx)
        });
        let end = end.map(|e| {
            let idx = self.infer(e);
            let idx = self.scalar_read(idx);
            let it = self.types.shallow(idx.ty);
            if let TyData::Var(_) = self.types.data(it) {
                let _ = self.types.unify(idx.ty, usize_ty);
            } else if !matches!(self.types.data(it), TyData::Int(_) | TyData::Error) {
                self.error(diag::OPERATOR_TYPE, e.span, "slice bounds must be integers");
            }
            Box::new(idx)
        });
        let bt = self.types.shallow(base.ty);
        let elem = if let TyData::Array { element, .. }
        | TyData::ArrayConst { element, .. }
        | TyData::Slice(element) = *self.types.data(bt)
        {
            element
        } else if matches!(self.types.data(bt), TyData::Error) {
            self.types.error()
        } else {
            self.error(
                diag::OPERATOR_TYPE,
                span,
                "only arrays and slices can be sliced",
            );
            self.types.error()
        };
        let slice_ty = self.types.intern(TyData::Slice(elem));
        let ty = self.types.intern(TyData::Ref {
            region: None,
            mutable,
            pointee: slice_ty,
        });
        Expr {
            kind: ExprKind::SliceBorrow {
                mutable,
                place: Box::new(base),
                start,
                end,
                inclusive,
            },
            ty,
            span,
        }
    }

    pub(super) fn resolve_continue_target(&mut self, label: Option<&str>, span: Span) -> usize {
        if self.break_targets.is_empty() {
            self.error(diag::LOOP_CONTROL, span, "`continue` outside a loop");
            return 0;
        }
        let Some(name) = label else {
            for (up, slot) in self.break_targets.iter().rev().enumerate() {
                if slot.allows_continue() {
                    return up;
                }
            }
            self.error(diag::LOOP_CONTROL, span, "`continue` outside a loop");
            return 0;
        };
        for (up, slot) in self.break_targets.iter().rev().enumerate() {
            if slot.label.as_deref() == Some(name) {
                if !slot.allows_continue() {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        format!("cannot `continue` labeled block `{name}`; `continue` only targets loops"),
                    );
                }
                return up;
            }
        }
        self.error(
            diag::LOOP_CONTROL,
            span,
            format!("unknown loop label `{name}` for `continue`"),
        );
        0
    }

    pub(super) fn infer_break(
        &mut self,
        label: Option<&str>,
        value: Option<&ast::Expr>,
        span: Span,
    ) -> Expr {
        let never = self.types.never();
        let unit = self.types.unit();
        let found = match label {
            None => self
                .break_targets
                .iter()
                .rev()
                .enumerate()
                .find(|(_, slot)| slot.allows_continue())
                .map(|(up, _)| (up, self.break_targets.len() - 1 - up)),
            Some(name) => self
                .break_targets
                .iter()
                .rev()
                .enumerate()
                .find(|(_, slot)| slot.label.as_deref() == Some(name))
                .map(|(up, _)| (up, self.break_targets.len() - 1 - up)),
        };
        let Some((up, idx)) = found else {
            match label {
                None => self.error(diag::LOOP_CONTROL, span, "`break` outside a loop"),
                Some(name) => self.error(
                    diag::LOOP_CONTROL,
                    span,
                    format!("unknown label `{name}` for `break`"),
                ),
            }
            if let Some(v) = value {
                let _ = self.infer(v);
            }
            return self.err_expr(span);
        };
        let allows_value = self.break_targets[idx].allows_value();
        if value.is_some() && !allows_value {
            self.error(
                diag::LOOP_CONTROL,
                span,
                "cannot `break` with a value from `while` or `for`; use `loop` or a labeled block `label: { ... }`",
            );
            if let Some(v) = value {
                let _ = self.infer(v);
            }
            self.break_targets[idx].has_break = true;
            return Expr {
                kind: ExprKind::Break(up, None),
                ty: never,
                span,
            };
        }
        let target_expected = self.break_targets[idx]
            .expected
            .or(self.break_targets[idx].break_ty);
        let prev_break_span = self.break_targets[idx].break_span;
        let (val_opt, val_ty) = match value {
            Some(v) => {
                let mut e = match target_expected {
                    Some(exp) => {
                        let x = self.infer_expected(v, exp);
                        self.coerce_value_with(
                            x,
                            exp,
                            v.span,
                            ExpectedOrigin::BreakValue {
                                prev_span: prev_break_span,
                            },
                        )
                    }
                    None => self.infer(v),
                };
                if let Some(prev) = self.break_targets[idx].break_ty
                    && !self.types.is_never(e.ty)
                    && target_expected != Some(prev)
                {
                    e = self.coerce_value_with(
                        e,
                        prev,
                        v.span,
                        ExpectedOrigin::BreakValue {
                            prev_span: prev_break_span,
                        },
                    );
                }
                let ty = e.ty;
                (Some(Box::new(e)), ty)
            }
            None => {
                if allows_value && let Some(exp) = target_expected {
                    let u = Expr {
                        kind: ExprKind::Lit(Lit::Unit),
                        ty: unit,
                        span,
                    };
                    let coerced = self.coerce_value_with(
                        u,
                        exp,
                        span,
                        ExpectedOrigin::BreakValue {
                            prev_span: prev_break_span,
                        },
                    );
                    let ty = coerced.ty;
                    let opt = if matches!(coerced.kind, ExprKind::Lit(Lit::Unit)) {
                        None
                    } else {
                        Some(Box::new(coerced))
                    };
                    (opt, ty)
                } else {
                    (None, unit)
                }
            }
        };
        self.break_targets[idx].has_break = true;
        if self.break_targets[idx].break_ty.is_none() && !self.types.is_never(val_ty) {
            self.break_targets[idx].break_ty = Some(val_ty);
            self.break_targets[idx].break_span = Some(value.map_or(span, |v| v.span));
        }
        Expr {
            kind: ExprKind::Break(up, val_opt),
            ty: never,
            span,
        }
    }

    pub(super) fn infer_collection_for(
        &mut self,
        label: Option<&String>,
        pattern: &ast::Pattern,
        iterable: &ast::Expr,
        body: &ast::Block,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        let never = self.types.never();
        let usize_ty = self.types.int(IntTy::Usize);
        let i64_ty = self.types.int(IntTy::I64);
        let mut iter_expr = self.infer(iterable);
        let mut iter_ty = self.types.shallow(iter_expr.ty);
        let mut data = self.types.data(iter_ty).clone();

        // Desugar `for x in vec` / `for x in vec^` / `for x in vec~` into a shared
        // slice borrow `[T]^` via `VecSlice` so iteration is non-consuming and holds
        // a shared borrow on the `Vec` for the duration of the loop.
        let vec_elem_and_ref: Option<(Ty, Expr)> = match &data {
            TyData::Opaque(OpaqueKind::Vec(elem_ty)) => {
                let elem_ty = *elem_ty;
                let vec_ref_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: iter_ty,
                });
                let vec_ref = Expr {
                    kind: ExprKind::Borrow {
                        mutable: false,
                        place: Box::new(iter_expr.clone()),
                        two_phase: false,
                    },
                    ty: vec_ref_ty,
                    span: iterable.span,
                };
                Some((elem_ty, vec_ref))
            }
            TyData::Ref {
                mutable, pointee, ..
            } => {
                let p_ty = self.types.shallow(*pointee);
                if let TyData::Opaque(OpaqueKind::Vec(elem_ty)) = *self.types.data(p_ty) {
                    let vec_ref = if *mutable {
                        let vec_ref_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable: false,
                            pointee: p_ty,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable: false,
                                place: Box::new(Expr {
                                    kind: ExprKind::Deref(Box::new(iter_expr.clone())),
                                    ty: p_ty,
                                    span: iterable.span,
                                }),
                                two_phase: false,
                            },
                            ty: vec_ref_ty,
                            span: iterable.span,
                        }
                    } else {
                        iter_expr.clone()
                    };
                    Some((elem_ty, vec_ref))
                } else {
                    None
                }
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => None,
        };
        if let Some((elem_ty, vec_ref)) = vec_elem_and_ref {
            let slice_ty = self.types.intern(TyData::Slice(elem_ty));
            let slice_ref_ty = self.types.intern(TyData::Ref {
                region: None,
                mutable: false,
                pointee: slice_ty,
            });
            iter_expr = Expr {
                kind: ExprKind::Intrinsic {
                    op: IntrinsicOp::VecSlice {
                        mutability: Mutability::Shared,
                    },
                    args: vec![vec_ref],
                },
                ty: slice_ref_ty,
                span: iterable.span,
            };
            iter_ty = slice_ref_ty;
            data = self.types.data(iter_ty).clone();
        }

        // Case 1: Array `[T; N]`, `[T; N]^`, `[T; N]~`, Slice `[T]`, `[T]^`, `[T]~` (and `Vec<T>` via `VecSlice`).
        let seq_info: Option<(Ty, Option<u32>, bool)> =
            if let TyData::Array { element, length } = data {
                Some((element, Some(length), false))
            } else if let TyData::Slice(element) = data {
                Some((element, None, false))
            } else if let TyData::Ref { pointee, .. } = data {
                let p = self.types.data(self.types.shallow(pointee));
                if let TyData::Array { element, length } = *p {
                    Some((element, Some(length), true))
                } else if let TyData::Slice(element) = *p {
                    Some((element, None, true))
                } else {
                    None
                }
            } else {
                None
            };
        if let Some((elem_ty, fixed_len, needs_deref)) = seq_info {
            self.scopes.push(Vec::new());
            let src_local = self.declare("__for_src", iter_ty, false, iterable.span);
            let idx_local = self.declare("__for_idx", usize_ty, true, iterable.span);
            let len_local = self.declare("__for_len", usize_ty, false, iterable.span);

            let src_place = Expr {
                kind: ExprKind::Local(src_local),
                ty: iter_ty,
                span: iterable.span,
            };
            let idx_place = Expr {
                kind: ExprKind::Local(idx_local),
                ty: usize_ty,
                span: iterable.span,
            };
            let len_place = Expr {
                kind: ExprKind::Local(len_local),
                ty: usize_ty,
                span: iterable.span,
            };
            let base_place = if needs_deref {
                let inner_ty = if let TyData::Ref { pointee, .. } = *self.types.data(iter_ty) {
                    pointee
                } else {
                    iter_ty
                };
                Expr {
                    kind: ExprKind::Deref(Box::new(src_place.clone())),
                    ty: inner_ty,
                    span: iterable.span,
                }
            } else {
                src_place.clone()
            };
            let len_init = if let Some(n) = fixed_len {
                Expr {
                    kind: ExprKind::Lit(Lit::Int(i128::from(n))),
                    ty: usize_ty,
                    span: iterable.span,
                }
            } else {
                Expr {
                    kind: ExprKind::Convert {
                        operand: Box::new(Expr {
                            kind: ExprKind::Len(Box::new(base_place.clone())),
                            ty: i64_ty,
                            span: iterable.span,
                        }),
                    },
                    ty: usize_ty,
                    span: iterable.span,
                }
            };
            let cond = Expr {
                kind: ExprKind::Binary {
                    op: BinOp::Ge,
                    lhs: Box::new(idx_place.clone()),
                    rhs: Box::new(len_place),
                },
                ty: self.types.bool(),
                span: iterable.span,
            };
            let break_stmt = Stmt::Expr(Expr {
                kind: ExprKind::If {
                    cond: Box::new(cond),
                    then: Box::new(Expr {
                        kind: ExprKind::Block(vec![Stmt::Expr(Expr {
                            kind: ExprKind::Break(0, None),
                            ty: never,
                            span: iterable.span,
                        })]),
                        ty: unit,
                        span: iterable.span,
                    }),
                    otherwise: None,
                },
                ty: unit,
                span: iterable.span,
            });
            self.scopes.push(Vec::new());
            let pat = self.pattern(pattern, elem_ty, false);
            let bind_stmt = Stmt::Let {
                pattern: pat,
                init: Expr {
                    kind: ExprKind::Index {
                        base: Box::new(base_place),
                        index: Box::new(idx_place.clone()),
                    },
                    ty: elem_ty,
                    span: iterable.span,
                },
            };
            let inc_stmt = Stmt::Expr(Expr {
                kind: ExprKind::Assign {
                    place: Box::new(idx_place),
                    op: Some(BinOp::Add),
                    value: Box::new(Expr {
                        kind: ExprKind::Lit(Lit::Int(1)),
                        ty: usize_ty,
                        span: iterable.span,
                    }),
                },
                ty: unit,
                span: iterable.span,
            });
            self.break_targets
                .push(BreakTarget::while_or_for(label.cloned(), unit));
            self.push_iter_scope();
            let body_expr = self.block(body);
            let (body_expr, arena_init) = self.finish_iter_body(body_expr);
            self.break_targets.pop();
            self.scopes.pop();
            let loop_expr = Expr {
                kind: ExprKind::Loop(Box::new(Expr {
                    kind: ExprKind::Block(vec![
                        break_stmt,
                        bind_stmt,
                        inc_stmt,
                        Stmt::Expr(body_expr),
                    ]),
                    ty: unit,
                    span: body.span,
                })),
                ty: unit,
                span,
            };
            let loop_expr = if let Some((aid, addr)) = arena_init {
                self.wrap_with_arena_init(aid, addr, loop_expr)
            } else {
                loop_expr
            };
            self.scopes.pop();
            let outer_block = Expr {
                kind: ExprKind::Block(vec![
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(src_local),
                            ty: iter_ty,
                            span: iterable.span,
                        },
                        init: iter_expr,
                    },
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(idx_local),
                            ty: usize_ty,
                            span: iterable.span,
                        },
                        init: Expr {
                            kind: ExprKind::Lit(Lit::Int(0)),
                            ty: usize_ty,
                            span: iterable.span,
                        },
                    },
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(len_local),
                            ty: usize_ty,
                            span: iterable.span,
                        },
                        init: len_init,
                    },
                    Stmt::Expr(loop_expr),
                ]),
                ty: unit,
                span,
            };
            return outer_block;
        }

        // Case 3: Any type with a `.next(&mut self) -> Option<T>` method (e.g. `std.iter`).
        self.scopes.push(Vec::new());
        let it_local = self.declare("__for_it", iter_ty, true, iterable.span);
        let diags_before = self.diags.len();
        let next_callee = ast::Expr {
            kind: ast::ExprKind::Member {
                object: Box::new(ast::Expr {
                    kind: ast::ExprKind::Name("__for_it".to_string()),
                    span: iterable.span,
                    semantic: ast::SemanticContextMarker::default(),
                }),
                member: ast::MemberName::Name("next".to_string()),
            },
            span: iterable.span,
            semantic: ast::SemanticContextMarker::default(),
        };
        let next_call = self.call(&next_callee, &[], iterable.span);
        let next_ty = self.types.shallow(next_call.ty);
        if self.diags.len() == diags_before
            && let TyData::Adt { adt, args, .. } = self.types.data(next_ty).clone()
            && adt == AdtRef(0)
            && args.len() == 1
        {
            let elem_ty = args[0];
            self.scopes.push(Vec::new());
            let pat = self.pattern(pattern, elem_ty, false);
            self.break_targets
                .push(BreakTarget::while_or_for(label.cloned(), unit));
            self.push_iter_scope();
            let body_expr = self.block(body);
            let (body_expr, arena_init) = self.finish_iter_body(body_expr);
            self.break_targets.pop();
            self.scopes.pop();
            let match_expr = Expr {
                kind: ExprKind::Match {
                    scrutinee: Box::new(next_call),
                    arms: vec![
                        Arm {
                            pattern: Pat {
                                kind: PatKind::Adt {
                                    adt: AdtRef(0),
                                    variant: 1, // Option.Some(pat)
                                    args: args.clone(),
                                    fields: vec![pat],
                                },
                                ty: next_ty,
                                span: pattern.span,
                            },
                            guard: None,
                            guard_refs: Vec::new(),
                            body: body_expr,
                            span: body.span,
                        },
                        Arm {
                            pattern: Pat {
                                kind: PatKind::Adt {
                                    adt: AdtRef(0),
                                    variant: 0, // Option.None
                                    args,
                                    fields: Vec::new(),
                                },
                                ty: next_ty,
                                span: iterable.span,
                            },
                            guard: None,
                            guard_refs: Vec::new(),
                            body: Expr {
                                kind: ExprKind::Break(0, None),
                                ty: never,
                                span: iterable.span,
                            },
                            span: iterable.span,
                        },
                    ],
                },
                ty: unit,
                span,
            };
            let loop_expr = Expr {
                kind: ExprKind::Loop(Box::new(match_expr)),
                ty: unit,
                span,
            };
            let loop_expr = if let Some((aid, addr)) = arena_init {
                self.wrap_with_arena_init(aid, addr, loop_expr)
            } else {
                loop_expr
            };
            // `zil_scope.md §5.1` / `spec/async.md §8`: if the owned iterator implements
            // `std.iter.Close`, `for` invokes `Close::close(self)` on every control-flow exit.
            // Borrowed iterators (`TyData::Ref`) and types without `impl std.iter.Close` are
            // never auto-closed.
            let iter_is_owned = !matches!(self.types.data(iter_ty), TyData::Ref { .. });
            let loop_expr = if iter_is_owned {
                match self.items.resolve_std_iter_close_checked(
                    iter_ty,
                    &self.decl.generics,
                    self.types,
                ) {
                    crate::items::TraitMatchOutcome::Matched((close_fn, type_args)) => Expr {
                        kind: ExprKind::ForClose {
                            iter_local: it_local,
                            iter_ty,
                            close_fn: Some(close_fn),
                            args: type_args,
                            scope_addrs: Vec::new(),
                            body: Box::new(loop_expr),
                        },
                        ty: unit,
                        span,
                    },
                    crate::items::TraitMatchOutcome::NotMatched => Expr {
                        kind: ExprKind::ForClose {
                            iter_local: it_local,
                            iter_ty,
                            close_fn: None,
                            args: Vec::new(),
                            scope_addrs: Vec::new(),
                            body: Box::new(loop_expr),
                        },
                        ty: unit,
                        span,
                    },
                    crate::items::TraitMatchOutcome::DepthExceeded => {
                        self.diags.push(diag::limit(
                            "trait resolution depth limit exceeded while resolving `std.iter.Close` for `for` loop iterator",
                            span,
                        ));
                        loop_expr
                    }
                }
            } else {
                loop_expr
            };
            self.scopes.pop();
            let outer_block = Expr {
                kind: ExprKind::Block(vec![
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(it_local),
                            ty: iter_ty,
                            span: iterable.span,
                        },
                        init: iter_expr,
                    },
                    Stmt::Expr(loop_expr),
                ]),
                ty: unit,
                span,
            };
            return outer_block;
        }
        self.diags.truncate(diags_before);
        self.scopes.pop();
        self.error(
            diag::OPERATOR_TYPE,
            span,
            "for-in requires a range, array, slice, Vec, or iterator with `next() -> Option<T>`",
        );
        self.err_expr(span)
    }

    fn err_expr(&mut self, span: Span) -> Expr {
        let ty = self.types.error();
        Expr {
            kind: ExprKind::Lit(Lit::Unit),
            ty,
            span,
        }
    }

    fn normalize(&mut self, ty: Ty) -> Ty {
        self.items
            .normalize_ty_in_env(ty, &self.decl.generics, self.types)
    }

    #[cold]
    #[inline(never)]
    fn report_private_item_error(&mut self, path: &[String], item: ItemRef, span: Span) {
        let kind = self.items.item_kind_label(item);
        let joined = path.join(".");
        let leaf = path.last().map(String::as_str).unwrap_or(&joined);
        let mut d = diag::error(
            "E-VISIBILITY",
            span,
            format!("{kind} `{joined}` is private"),
        )
        .with_reason("private_item")
        .with_origin(zil_base::DiagnosticOrigin::RootCause)
        .with_note(format!(
            "mark `{leaf}` as `pub` in its defining module if it should be accessible here"
        ));
        if let Some(decl_span) = self.items.item_decl_span(item) {
            d.relate(
                zil_base::DiagnosticRole::DefinedHere,
                Some(decl_span),
                None,
                format!("private {kind} `{joined}` declared here"),
            );
        }
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_coerce_error(
        &mut self,
        got: Ty,
        exp: Ty,
        span: Span,
        value_kind: &ExprKind,
        origin: ExpectedOrigin,
    ) {
        let got_plain = crate::ty_fmt::format_ty(self.items, self.types, got, &self.decl.generics);
        let exp_plain = crate::ty_fmt::format_ty(self.items, self.types, exp, &self.decl.generics);
        let region_info =
            region_diag::analyze_region_mismatch(self, got, exp, &got_plain, &exp_plain);
        let (got_str, exp_str) = match &region_info {
            Some(info) => (info.got_str.clone(), info.exp_str.clone()),
            None if got_plain == exp_plain => {
                let got_q = crate::ty_fmt::format_ty_qualified(
                    self.items,
                    self.types,
                    got,
                    &self.decl.generics,
                );
                let exp_q = crate::ty_fmt::format_ty_qualified(
                    self.items,
                    self.types,
                    exp,
                    &self.decl.generics,
                );
                if got_q != exp_q {
                    (got_q, exp_q)
                } else {
                    (got_plain, exp_plain)
                }
            }
            None => (got_plain, exp_plain),
        };
        let is_placeholder = |s: &str| s.len() == 1 && s.starts_with('?');
        let has_concrete_names =
            got_str != exp_str && !is_placeholder(&got_str) && !is_placeholder(&exp_str);
        let msg = if has_concrete_names {
            format!(
                "the value does not have the expected type: expected `{exp_str}`, found `{got_str}`"
            )
        } else {
            "the value does not have the expected type".to_string()
        };
        let mut d = diag::error(diag::TYPE_MISMATCH, span, msg)
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
        if !is_placeholder(&exp_str) || !is_placeholder(&got_str) {
            d = d.with_expected_found(
                (!is_placeholder(&exp_str)).then(|| exp_str.clone()),
                (!is_placeholder(&got_str)).then(|| got_str.clone()),
            );
        }

        // Attach strictly verified expectation provenance (never guess from type equality).
        match origin {
            ExpectedOrigin::Unknown => {}
            ExpectedOrigin::FunctionReturn { ret_span } => {
                d = d.with_constraint_source("function_return");
                if let Some(rspan) = ret_span
                    && rspan != span
                {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(rspan),
                        None,
                        format!("expected `{exp_str}` because of return type"),
                    );
                }
            }
            ExpectedOrigin::ClosureReturn { ret_span } => {
                d = d.with_constraint_source("closure_return");
                if let Some(rspan) = ret_span
                    && rspan != span
                {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(rspan),
                        None,
                        format!("expected `{exp_str}` because of closure return type"),
                    );
                }
            }
            ExpectedOrigin::CallArg {
                callee,
                param_idx,
                arg_pos,
                is_receiver,
            } => {
                let fdecl = self.items.func(callee);
                let fname = fdecl.name.clone();
                let fn_span = fdecl.ast.span;
                let pinfo = fdecl.params.get(param_idx as usize);
                let pname = pinfo.map(|p| p.name.clone());
                let pspan = pinfo.map(|p| p.span).unwrap_or(fn_span);
                d = d
                    .with_constraint_source(if is_receiver {
                        "method_receiver"
                    } else {
                        "call_argument"
                    })
                    .with_parameter(arg_pos, pname.clone());
                if pspan != span {
                    let rel_msg = if is_receiver {
                        format!("receiver of `{fname}` expects `{exp_str}` here")
                    } else if let Some(pn) = pname {
                        format!("parameter `{pn}` of `{fname}` expects `{exp_str}` here")
                    } else {
                        format!(
                            "argument #{} of `{fname}` expects `{exp_str}` here",
                            arg_pos + 1
                        )
                    };
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(pspan),
                        None,
                        rel_msg,
                    );
                }
            }
            ExpectedOrigin::ForeignArg { callee, param_idx } => {
                let fdecl = self.items.foreign(callee);
                let fname = fdecl.name.clone();
                let fspan = fdecl.span;
                d = d
                    .with_constraint_source("foreign_call_argument")
                    .with_parameter(param_idx, None);
                if fspan != span {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(fspan),
                        None,
                        format!(
                            "extern function `{fname}` expects `{exp_str}` for argument #{}",
                            param_idx + 1
                        ),
                    );
                }
            }
            ExpectedOrigin::TraitMethodArg {
                trait_ref,
                method_idx,
                param_idx,
            } => {
                let tr = self.items.trait_decl(trait_ref);
                let tname = tr.name.clone();
                let m = tr.methods.get(method_idx as usize);
                let mname = m.map(|m| m.name.clone()).unwrap_or_default();
                let mspan = m.map(|m| m.span).unwrap_or(tr.span);
                d = d
                    .with_constraint_source("trait_method_argument")
                    .with_parameter(param_idx, None);
                if mspan != span {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(mspan),
                        None,
                        format!(
                            "trait method `{tname}.{mname}` expects `{exp_str}` for argument #{}",
                            param_idx + 1
                        ),
                    );
                }
            }
            ExpectedOrigin::IndirectCallArg { param_idx } => {
                d = d
                    .with_constraint_source("call_argument")
                    .with_parameter(param_idx, None);
            }
            ExpectedOrigin::LocalAnnotation { type_span } => {
                d = d.with_constraint_source("local_annotation");
                if type_span != span {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(type_span),
                        None,
                        format!("expected `{exp_str}` due to this type annotation"),
                    );
                }
            }
            ExpectedOrigin::AssignTarget { target_span, .. } => {
                d = d.with_constraint_source("assign_target");
                if target_span != span {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(target_span),
                        None,
                        format!("expected `{exp_str}` because of assignment target type"),
                    );
                }
            }
            ExpectedOrigin::StructField {
                adt,
                variant,
                field_idx,
            } => {
                let decl = self.items.adt(adt);
                let adt_name = decl.name.clone();
                let adt_span = decl.span;
                let f = decl
                    .variants
                    .get(variant as usize)
                    .and_then(|v| v.fields.get(field_idx as usize));
                let fname = f.map(|f| f.name.clone());
                let fspan = f
                    .and_then(|f| f.span)
                    .or((adt_span != Span::default()).then_some(adt_span));
                d = d.with_constraint_source("struct_field");
                if let Some(ref name) = fname {
                    d.details_mut().parameter_name = Some(name.clone());
                }
                if let Some(sp) = fspan
                    && sp != span
                {
                    let label = match fname {
                        Some(name) => {
                            format!("field `{name}` of `{adt_name}` expects `{exp_str}` here")
                        }
                        None => format!("struct `{adt_name}` declared here"),
                    };
                    d.relate(zil_base::DiagnosticRole::Expected, Some(sp), None, label);
                }
            }
            ExpectedOrigin::VariantArg {
                adt,
                variant,
                field_idx,
            } => {
                let decl = self.items.adt(adt);
                let adt_name = decl.name.clone();
                let adt_span = decl.span;
                let v = decl.variants.get(variant as usize);
                let vname = v.map(|v| v.name.clone()).unwrap_or_default();
                let fspan = v
                    .and_then(|v| v.fields.get(field_idx as usize))
                    .and_then(|f| f.span)
                    .or((adt_span != Span::default()).then_some(adt_span));
                d = d
                    .with_constraint_source("variant_field")
                    .with_parameter(field_idx, None);
                if let Some(sp) = fspan
                    && sp != span
                {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(sp),
                        None,
                        format!("variant `{adt_name}.{vname}` expects `{exp_str}` here"),
                    );
                }
            }
            ExpectedOrigin::Condition { kind } => {
                d = d
                    .with_constraint_source("condition")
                    .with_note(format!("{kind} condition must evaluate to `bool`"));
            }
            ExpectedOrigin::IfElseBranch { then_span } => {
                d = d.with_constraint_source("if_branch");
                if then_span != span {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(then_span),
                        None,
                        format!("`if` branch has type `{exp_str}` here"),
                    );
                }
            }
            ExpectedOrigin::MatchArm { first_arm_span } => {
                d = d.with_constraint_source("match_arm");
                if first_arm_span != span {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(first_arm_span),
                        None,
                        format!("earlier `match` arm has type `{exp_str}` here"),
                    );
                }
            }
            ExpectedOrigin::BreakValue { prev_span } => {
                d = d.with_constraint_source("break_value");
                if let Some(ps) = prev_span
                    && ps != span
                {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(ps),
                        None,
                        format!("expected `{exp_str}` because of earlier `break` value"),
                    );
                }
            }
            ExpectedOrigin::ArrayElement { first_span } => {
                d = d.with_constraint_source("array_element");
                if let Some(fs) = first_span
                    && fs != span
                {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(fs),
                        None,
                        format!("array element type `{exp_str}` inferred here"),
                    );
                }
            }
            ExpectedOrigin::UnitContext => {
                d = d
                    .with_constraint_source("unit_context")
                    .with_note("expected `()` in statement position; add `;` to discard the value");
            }
            ExpectedOrigin::FallbackValue { lhs_span } => {
                d = d.with_constraint_source("fallback_value");
                if let Some(ls) = lhs_span
                    && ls != span
                {
                    d.relate(
                        zil_base::DiagnosticRole::Expected,
                        Some(ls),
                        None,
                        format!("fallback value must match inner type `{exp_str}` here"),
                    );
                }
            }
        }

        // Context-accurate cause classification and ZIL-native suggestions.
        let got_data = self.types.data(got).clone();
        let exp_data = self.types.data(exp).clone();
        if let TyData::Ref {
            mutable: got_mut,
            pointee: got_pt,
            ..
        } = &got_data
        {
            let pt = self.normalize(*got_pt);
            let exp_mut_pointee = if let TyData::Ref {
                mutable: true,
                pointee: exp_pt,
                ..
            } = &exp_data
                && !*got_mut
            {
                Some(self.normalize(*exp_pt))
            } else {
                None
            };
            if let Some(ep) = exp_mut_pointee
                && self.types.can_unify(pt, ep)
            {
                d = d
                    .with_reason("shared_for_mut_borrow")
                    .with_note("expected an exclusive borrow `~`, found a shared borrow `^`; borrow mutably with `~`");
            } else if self.types.can_unify(pt, exp) {
                d = d
                    .with_reason("missing_deref")
                    .with_note("use explicit `.*` to read the target of a borrow (e.g. `expr.*`)")
                    .with_suggestion(zil_base::DiagnosticSuggestion {
                        id: "insert-deref".into(),
                        message: "dereference the borrow with `.*`".into(),
                        applicability: zil_base::SuggestionApplicability::NeedsConfirmation,
                        edits: vec![zil_base::DiagnosticEdit {
                            span: Span::new(span.file, span.end, span.end),
                            replacement: ".*".into(),
                            expected_text: Some(String::new()),
                        }],
                    });
            }
        } else if let TyData::Ref {
            mutable: exp_mut,
            pointee: exp_pt,
            ..
        } = &exp_data
        {
            let ep = self.normalize(*exp_pt);
            if self.types.can_unify(got, ep) {
                if let ExpectedOrigin::AssignTarget {
                    target_span,
                    target_is_borrow: true,
                } = origin
                {
                    d = d
                        .with_reason("assign_through_borrow")
                        .with_note(
                            "assigning through a borrow requires explicit `.*` on the left-hand side (e.g. `p.* = value;`)",
                        )
                        .with_suggestion(zil_base::DiagnosticSuggestion {
                            id: "deref-assign-target".into(),
                            message: "dereference the assignment target with `.*`".into(),
                            applicability: zil_base::SuggestionApplicability::NeedsConfirmation,
                            edits: vec![zil_base::DiagnosticEdit {
                                span: Span::new(
                                    target_span.file,
                                    target_span.end,
                                    target_span.end,
                                ),
                                replacement: ".*".into(),
                                expected_text: Some(String::new()),
                            }],
                        });
                } else {
                    let suffix = if *exp_mut { "~" } else { "^" };
                    let kind_label = if *exp_mut {
                        "an exclusive borrow"
                    } else {
                        "a shared borrow"
                    };
                    let reason = if *exp_mut {
                        "missing_mut_borrow"
                    } else {
                        "missing_shared_borrow"
                    };
                    let local_info = if let ExprKind::Local(lid) = value_kind {
                        self.locals.get(lid.0 as usize)
                    } else {
                        None
                    };
                    let local_name = local_info
                        .map(|info| info.name.as_str())
                        .filter(|n| !n.is_empty() && !n.starts_with("__"));
                    let immutable_local = *exp_mut && local_info.is_some_and(|info| !info.mutable);
                    d = d.with_reason(reason);
                    if immutable_local {
                        let name = local_name.unwrap_or("value");
                        d = d.with_note(format!(
                            "expected {kind_label} `{exp_str}`; `{name}` is immutable — declare it with `var` before borrowing `{name}~`"
                        ));
                    } else if is_place(value_kind) {
                        let example = local_name
                            .map(|n| format!("`{n}{suffix}`"))
                            .unwrap_or_else(|| format!("`expr{suffix}`"));
                        d = d
                            .with_note(format!(
                                "expected {kind_label} `{exp_str}`; borrow the value explicitly with {example}"
                            ))
                            .with_suggestion(zil_base::DiagnosticSuggestion {
                                id: if *exp_mut {
                                    "insert-mut-borrow".into()
                                } else {
                                    "insert-shared-borrow".into()
                                },
                                message: if let Some(n) = local_name {
                                    format!("borrow `{n}` explicitly as `{n}{suffix}`")
                                } else {
                                    format!("borrow the expression with `{suffix}`")
                                },
                                applicability: zil_base::SuggestionApplicability::NeedsConfirmation,
                                edits: vec![zil_base::DiagnosticEdit {
                                    span: Span::new(span.file, span.end, span.end),
                                    replacement: suffix.into(),
                                    expected_text: Some(String::new()),
                                }],
                            });
                    } else {
                        d = d.with_note(format!(
                            "expected {kind_label} `{exp_str}`; bind the value to a local before borrowing with `{suffix}`"
                        ));
                    }
                }
            }
        } else if let TyData::Adt {
            adt: AdtRef(0),
            args,
            ..
        } = &got_data
            && args.len() == 1
        {
            let inner = self.normalize(args[0]);
            if self.types.can_unify(inner, exp) {
                let fn_ret = self.normalize(self.ret_ty);
                let can_propagate_opt =
                    matches!(self.types.data(fn_ret), TyData::Adt { adt: AdtRef(0), .. });
                d = d.with_reason("option_not_unwrapped");
                if can_propagate_opt {
                    d = d
                        .with_note(format!(
                            "`{got_str}` may be `None`; propagate with `!`, provide a fallback with `?? <default>`, or handle `Some(v)` and `None` with `match`"
                        ))
                        .with_suggestion(zil_base::DiagnosticSuggestion {
                            id: "propagate-option".into(),
                            message: "propagate `None` with `!`".into(),
                            applicability: zil_base::SuggestionApplicability::NeedsConfirmation,
                            edits: vec![zil_base::DiagnosticEdit {
                                span: Span::new(span.file, span.end, span.end),
                                replacement: "!".into(),
                                expected_text: Some(String::new()),
                            }],
                        });
                } else {
                    d = d
                        .with_note(format!(
                            "`{got_str}` may be `None`; provide a fallback with `?? <default>` or handle `Some(v)` and `None` with `match`"
                        ))
                        .with_suggestion(zil_base::DiagnosticSuggestion {
                            id: "unwrap-option".into(),
                            message:
                                "provide a fallback with `?? <default>` or match `Some(v)` / `None`"
                                    .into(),
                            applicability: zil_base::SuggestionApplicability::ExplainOnly,
                            edits: Vec::new(),
                        });
                }
            }
        } else if let TyData::Adt {
            adt: AdtRef(0),
            args,
            ..
        } = &exp_data
            && args.len() == 1
        {
            let inner = self.normalize(args[0]);
            if self.types.can_unify(got, inner) {
                d = d.with_reason("missing_some_wrap").with_note(format!(
                    "wrap the value in `Some(...)` to produce `{exp_str}`"
                ));
            }
        } else if let TyData::ErrorUnion { ok, err } = &got_data {
            let ok_norm = self.normalize(*ok);
            if self.types.can_unify(ok_norm, exp) {
                let fn_ret = self.normalize(self.ret_ty);
                let can_propagate = if let TyData::ErrorUnion { err: fn_err, .. } =
                    self.types.data(fn_ret).clone()
                {
                    let err_norm = self.normalize(*err);
                    let fn_err_norm = self.normalize(fn_err);
                    self.types.can_unify(err_norm, fn_err_norm)
                        || matches!(
                            self.types.data(fn_err_norm).clone(),
                            TyData::Union { members, .. }
                                if members.iter().any(|&m| self.types.can_unify(err_norm, m))
                        )
                } else {
                    false
                };
                d = d.with_reason("error_union_not_handled");
                if can_propagate {
                    d = d
                        .with_note(
                            "propagate the error with `!` (e.g. `expr!`) or handle `.ok(v)` and `.err(e)` explicitly with `match`",
                        )
                        .with_suggestion(zil_base::DiagnosticSuggestion {
                            id: "propagate-error-union".into(),
                            message: "propagate the error with `!`".into(),
                            applicability: zil_base::SuggestionApplicability::NeedsConfirmation,
                            edits: vec![zil_base::DiagnosticEdit {
                                span: Span::new(span.file, span.end, span.end),
                                replacement: "!".into(),
                                expected_text: Some(String::new()),
                            }],
                        });
                } else {
                    d = d
                        .with_note(
                            "the enclosing function does not return a compatible error union; handle `.ok(v)` and `.err(e)` explicitly with `match`",
                        )
                        .with_suggestion(zil_base::DiagnosticSuggestion {
                            id: "match-error-union".into(),
                            message: "handle `.ok(v)` and `.err(e)` explicitly with `match`".into(),
                            applicability: zil_base::SuggestionApplicability::ExplainOnly,
                            edits: Vec::new(),
                        });
                }
            }
        } else if matches!(
            (&got_data, &exp_data),
            (TyData::Int(_), TyData::Int(_)) | (TyData::Float(_), TyData::Float(_))
        ) {
            d = d
                .with_reason("numeric_conversion")
                .with_note(format!(
                    "ZIL does not implicitly convert between `{got_str}` and `{exp_str}`; use explicit `{exp_str}(...)` if conversion is intended"
                ));
        }

        if let Some(info) = &region_info
            && d.details
                .as_deref()
                .and_then(|det| det.reason.as_deref())
                .is_none()
        {
            region_diag::attach_region_mismatch_details(self, &mut d, info, span, Some(&origin));
        }

        if d.details
            .as_deref()
            .and_then(|det| det.reason.as_deref())
            .is_none()
        {
            d = d.with_reason("type_mismatch");
        }

        self.diags.push(d);
    }

    fn coerce(&mut self, value: &Expr, expected: Ty, span: Span) {
        self.coerce_with(value, expected, span, ExpectedOrigin::Unknown);
    }

    fn coerce_with(&mut self, value: &Expr, expected: Ty, span: Span, origin: ExpectedOrigin) {
        let got = self.normalize(value.ty);
        let exp = self.normalize(expected);
        let got_err = self.types.is_error(got);
        let exp_err = self.types.is_error(exp);
        if got_err && !exp_err {
            self.poison_vars_in(exp, span, 0);
        } else if exp_err && !got_err {
            self.poison_vars_in(got, span, 0);
        }
        if self.types.coerce(got, exp).is_err() {
            self.report_coerce_error(got, exp, span, &value.kind, origin);
        }
    }

    /// Dereferences an address, `ScopePtr`, `Managed` carrier or `Desc` base
    /// of a member or index access.
    fn auto_deref(&mut self, mut base: Expr) -> Expr {
        loop {
            let bt = self.types.shallow(base.ty);
            let td = self.types.data(bt).clone();
            if let TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } = td
            {
                let arena = self.resolve_scope_deref_arena(&base, scope, addr);
                let span = base.span;
                base = Expr {
                    kind: ExprKind::ScopeDeref {
                        ptr: Box::new(base),
                        arena,
                        addr,
                    },
                    ty: pointee,
                    span,
                };
                continue;
            }
            let inner = if let TyData::Ref { pointee, .. } = td {
                pointee
            } else {
                return base;
            };
            let span = base.span;
            base = Expr {
                kind: ExprKind::Deref(Box::new(base)),
                ty: inner,
                span,
            };
        }
    }

    /// Extracts the effective callable signature and calling capability of `ty`,
    /// implementing closure borrow forwarding (`F^: Fn^`, `F~: Fn^ | Fn~`, never
    /// forwarding `Fn` once) and plain `FnPtr` satisfying `Fn^` (`spec/traits.md §2.1, §2.4`).
    pub(super) fn callable_view(
        &self,
        ty: Ty,
    ) -> Option<(ClosureKind, Vec<Ty>, Ty, CallableSource)> {
        let t = self.types.shallow(ty);
        match self.types.data(t).clone() {
            TyData::Closure {
                kind,
                params,
                result,
                ..
            }
            | TyData::ImplCallable {
                kind,
                params,
                result,
                ..
            } => Some((kind, params, result, CallableSource::Direct)),
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                ..
            } => (!requires_trust).then_some((
                ClosureKind::Fn,
                params,
                result,
                CallableSource::FnPtr,
            )),
            TyData::Param(idx) => self
                .decl
                .generics
                .get(idx as usize)
                .and_then(|g| g.callable.clone())
                .map(|(k, ps, r)| (k, ps, r, CallableSource::Direct)),
            TyData::Ref {
                mutable, pointee, ..
            } => {
                let (inner_k, params, result, _) = self.callable_view(pointee)?;
                if !mutable {
                    // Shared borrow `F^` forwards `Fn^` only; never `Fn~` or consuming `Fn`.
                    if inner_k == ClosureKind::Fn {
                        Some((ClosureKind::Fn, params, result, CallableSource::RefShared))
                    } else {
                        None
                    }
                } else {
                    // Exclusive borrow `F~` forwards `Fn^` and `Fn~`; never consuming `Fn`.
                    match inner_k {
                        ClosureKind::Fn => {
                            Some((ClosureKind::Fn, params, result, CallableSource::RefMut))
                        }
                        ClosureKind::FnMut => {
                            Some((ClosureKind::FnMut, params, result, CallableSource::RefMut))
                        }
                        ClosureKind::FnOnce => None,
                    }
                }
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => None,
        }
    }

    /// Coerces an argument at a call site. An exclusive address held in a
    /// place is reborrowed (`&mut *p`) instead of moved, and an exclusive
    /// address converts to a shared one (`&*p`); both are new loans the
    /// kernel checks like any other.
    fn coerce_arg(&mut self, value: Expr, expected: Ty, span: Span) -> Expr {
        self.coerce_value_with(value, expected, span, ExpectedOrigin::Unknown)
    }

    fn coerce_arg_with(
        &mut self,
        value: Expr,
        expected: Ty,
        span: Span,
        origin: ExpectedOrigin,
    ) -> Expr {
        self.coerce_value_with(value, expected, span, origin)
    }

    #[cold]
    #[inline(never)]
    fn report_opaque_fn_mismatch(&mut self, span: Span) {
        let mut d = diag::error(
            diag::TYPE_MISMATCH,
            span,
            "closure does not satisfy the declared `#Fn` callable return type",
        )
        .with_reason("opaque_fn_mismatch")
        .with_origin(zil_base::DiagnosticOrigin::RootCause)
        .with_note("callable hierarchy is `Fn^` (shared) <: `Fn~` (mut) <: `Fn` (once)");
        if let Some(ret_ast) = &self.decl.ast.return_type {
            d.relate(
                zil_base::DiagnosticRole::Expected,
                Some(ret_ast.span),
                None,
                "expected callable return contract declared here",
            );
        }
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_opaque_fn_multiple_closures(&mut self, span: Span) {
        let mut d = diag::error(
            diag::TYPE_MISMATCH,
            span,
            "opaque return type `#Fn` requires a single concrete closure across all return paths",
        )
        .with_reason("opaque_fn_multiple_closures")
        .with_origin(zil_base::DiagnosticOrigin::RootCause);
        if let Some(ret_ast) = &self.decl.ast.return_type {
            d.relate(
                zil_base::DiagnosticRole::Expected,
                Some(ret_ast.span),
                None,
                "opaque `#Fn` return type declared here",
            );
        }
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_opaque_return_simple_bound(&mut self, span: Span, bound_name: &'static str) {
        let mut d = diag::error(
            diag::GENERIC_BOUND,
            span,
            format!("returned value does not satisfy `{bound_name}` bound on `#Trait` return type"),
        )
        .with_reason("opaque_return_bound")
        .with_origin(zil_base::DiagnosticOrigin::RootCause);
        if let Some(ret_ast) = &self.decl.ast.return_type {
            d.relate(
                zil_base::DiagnosticRole::RequiredBy,
                Some(ret_ast.span),
                None,
                "bound required by `#Trait` return type here",
            );
        }
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_opaque_return_trait_bound(&mut self, span: Span, trait_ref: crate::ty::TraitRef) {
        let tr_decl = self.items.trait_decl(trait_ref);
        let tname = tr_decl.name.clone();
        let tr_span = tr_decl.span;
        let mut d = diag::error(
            diag::GENERIC_BOUND,
            span,
            format!("returned value does not satisfy `{tname}` bound on `#Trait` return type"),
        )
        .with_reason("opaque_return_trait_bound")
        .with_origin(zil_base::DiagnosticOrigin::RootCause);
        d.relate(
            zil_base::DiagnosticRole::DefinedHere,
            Some(tr_span),
            None,
            format!("trait `{tname}` declared here"),
        );
        if let Some(ret_ast) = &self.decl.ast.return_type {
            d.relate(
                zil_base::DiagnosticRole::RequiredBy,
                Some(ret_ast.span),
                None,
                "required by `#Trait` return type here",
            );
        }
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_fn_ptr_contract_error(&mut self, span: Span, msg: &'static str, note: &'static str) {
        self.diags.push(
            diag::error(diag::TYPE_MISMATCH, span, msg)
                .with_reason("fn_ptr_contract_mismatch")
                .with_origin(zil_base::DiagnosticOrigin::RootCause)
                .with_note(note),
        );
    }

    #[cold]
    #[inline(never)]
    fn report_sync_closure_suspend(&mut self, span: Span, body_span: Span) {
        let mut d = diag::error(
            diag::TYPE_MISMATCH,
            span,
            "closure that may suspend cannot coerce to `with sync` function pointer",
        )
        .with_reason("sync_closure_may_suspend")
        .with_origin(zil_base::DiagnosticOrigin::RootCause)
        .with_note("remove suspending calls inside the closure or drop `with sync` on the target function pointer");
        d.relate(
            zil_base::DiagnosticRole::SuspensionPoint,
            Some(body_span),
            None,
            "closure body contains a potential suspension point",
        );
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_dyn_object_safe_error(
        &mut self,
        err_span: Span,
        tr: crate::ty::TraitRef,
        msg: String,
    ) {
        let tr_span = self.items.trait_decl(tr).span;
        let mut d = diag::error(diag::GENERIC_BOUND, err_span, msg)
            .with_reason("dyn_not_object_safe")
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
        d.relate(
            zil_base::DiagnosticRole::DefinedHere,
            Some(tr_span),
            None,
            "trait declared here",
        );
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_dyn_trait_bound_error(
        &mut self,
        err_span: Span,
        concrete: Ty,
        tr: crate::ty::TraitRef,
    ) {
        let tr_decl = self.items.trait_decl(tr);
        let trait_name = tr_decl.name.clone();
        let tr_span = tr_decl.span;
        let concrete_str =
            crate::ty_fmt::format_ty(self.items, self.types, concrete, &self.decl.generics);
        let mut d = diag::error(
            diag::GENERIC_BOUND,
            err_span,
            format!(
                "value of type `{concrete_str}` does not satisfy trait `{trait_name}` required by `dyn {trait_name}`"
            ),
        )
        .with_reason("dyn_trait_bound")
        .with_origin(zil_base::DiagnosticOrigin::RootCause);
        d.relate(
            zil_base::DiagnosticRole::DefinedHere,
            Some(tr_span),
            None,
            format!("trait `{trait_name}` declared here"),
        );
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    fn report_dyn_callable_error(&mut self, err_span: Span, want_k: ClosureKind) {
        let label = match want_k {
            ClosureKind::Fn => "Fn^",
            ClosureKind::FnMut => "Fn~",
            ClosureKind::FnOnce => "Fn",
        };
        self.diags.push(
            diag::error(
                diag::GENERIC_BOUND,
                err_span,
                format!("callable does not satisfy `dyn {label}` protocol"),
            )
            .with_reason("dyn_callable_bound")
            .with_origin(zil_base::DiagnosticOrigin::RootCause)
            .with_note("check closure capture mode (`Fn^` shared, `Fn~` mutable, `Fn` consuming) and parameter/return types"),
        );
    }

    /// Unified coercion site: handles reborrow (`&mut -> &mut/&`), auto-describe
    /// (`Managed<R>` or `&Managed<R>` -> `Desc<R>`), and implicit error-union
    /// injection (`T` or `E` -> `E!T`).
    fn coerce_value(&mut self, value: Expr, expected: Ty, span: Span) -> Expr {
        self.coerce_value_with(value, expected, span, ExpectedOrigin::Unknown)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn report_unknown_name(&mut self, n: &str, span: Span) {
        let msg = if self
            .break_targets
            .iter()
            .any(|t| t.label.as_deref() == Some(n))
        {
            format!(
                "unknown name `{n}`; label `{n}` is in scope — label references require a leading colon (e.g. `break :{n};`, or migrate ZIL 0.9 syntax with `zil fix --from-09`)"
            )
        } else {
            format!("unknown name `{n}`")
        };
        let mut d = diag::error(diag::NAME_UNRESOLVED, span, msg)
            .with_reason("unknown_name")
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
        let mut candidates: Vec<&str> = Vec::new();
        for scope in self.scopes.iter().rev() {
            for (name, _) in scope {
                if !name.starts_with("__") {
                    candidates.push(name.as_str());
                }
            }
        }
        for name in self.items.modules[self.current_module.0 as usize]
            .names
            .keys()
        {
            candidates.push(name.as_str());
        }
        if let Some(suggestion) = Self::best_did_you_mean(n, candidates) {
            d = d.with_note(format!("did you mean `{suggestion}`?"));
        }
        self.diags.push(d);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn report_missing_record_fields(
        &mut self,
        adt_name: &str,
        adt_span: Span,
        span: Span,
        missing_fields: Vec<String>,
        is_pattern: bool,
    ) {
        let msg = if missing_fields.len() == 1 {
            if is_pattern {
                format!(
                    "field `{}` is missing from the pattern for `{adt_name}`",
                    missing_fields[0]
                )
            } else {
                format!(
                    "missing field `{}` in initializer of `{adt_name}`",
                    missing_fields[0]
                )
            }
        } else {
            let list = missing_fields
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ");
            if is_pattern {
                format!("missing fields {list} in pattern for `{adt_name}`")
            } else {
                format!("missing fields {list} in initializer of `{adt_name}`")
            }
        };
        let mut d = diag::error(diag::RECORD_MISSING_FIELD, span, msg)
            .with_reason("missing_struct_fields")
            .with_origin(zil_base::DiagnosticOrigin::RootCause)
            .with_missing_items(missing_fields);
        if is_pattern {
            d = d.with_note("add the missing fields or `..` to ignore remaining fields");
        }
        if adt_span != Span::default() {
            d.relate(
                zil_base::DiagnosticRole::DefinedHere,
                Some(adt_span),
                None,
                format!("struct `{adt_name}` declared here"),
            );
        }
        self.diags.push(d);
    }

    fn coerce_value_with(
        &mut self,
        value: Expr,
        expected: Ty,
        span: Span,
        origin: ExpectedOrigin,
    ) -> Expr {
        if self.types.is_never(value.ty) {
            return value;
        }
        let et = self.normalize(expected);
        let vt = self.normalize(value.ty);
        if et == vt
            && matches!(
                self.types.data(et),
                TyData::Int(_) | TyData::Float(_) | TyData::Bool | TyData::Unit
            )
        {
            return value;
        }
        let ed = self.types.data(et).clone();
        let vd = self.types.data(vt).clone();

        // 0. Return-position `#Fn^/#Fn~/#Fn` coercion.
        if let (
            TyData::ImplCallable {
                owner,
                kind: want_k,
                params: wp,
                result: wr,
                ..
            },
            TyData::Closure {
                id,
                kind: got_k,
                params: gp,
                result: gr,
                ..
            },
        ) = (&ed, &vd)
            && *owner == self.fn_ref
        {
            let kind_ok = matches!(
                (got_k, want_k),
                (ClosureKind::Fn, _)
                    | (ClosureKind::FnMut, ClosureKind::FnMut | ClosureKind::FnOnce)
                    | (ClosureKind::FnOnce, ClosureKind::FnOnce)
            );
            if !kind_ok || gp.len() != wp.len() {
                self.report_opaque_fn_mismatch(span);
                return value;
            }
            for (g, w) in gp.iter().zip(wp) {
                self.unify(*g, *w, span);
            }
            self.unify(*gr, *wr, span);
            if let Some(prev) = self.opaque_return
                && prev != *id
            {
                self.report_opaque_fn_multiple_closures(span);
            } else {
                self.opaque_return = Some(*id);
            }
            return value;
        }

        // 0a. Return-position non-callable `#Trait` opaque return coercion.
        if let TyData::OpaqueReturn { owner, owner_args } = &ed
            && *owner == self.fn_ref
        {
            if let Some(bounds_info) = self
                .items
                .opaque_return_bounds(*owner, owner_args, self.types)
            {
                if bounds_info.copy
                    && !self
                        .items
                        .is_copy_in_env(vt, &self.decl.generics, self.types)
                {
                    self.report_opaque_return_simple_bound(span, "Copy");
                }
                if bounds_info.send && !self.items.is_send(vt, &self.decl.generics, self.types) {
                    self.report_opaque_return_simple_bound(span, "Send");
                }
                if bounds_info.share && !self.items.is_share(vt, &self.decl.generics, self.types) {
                    self.report_opaque_return_simple_bound(span, "Share");
                }
                for b in &bounds_info.traits {
                    if !self
                        .items
                        .satisfies_trait_bound(vt, b, &self.decl.generics, self.types)
                    {
                        self.report_opaque_return_trait_bound(span, b.trait_ref);
                    }
                }
            }
            if vt != et {
                if matches!(vd, TyData::OpaqueReturn { owner: o, .. } if o == self.fn_ref) {
                    self.error(
                        diag::TYPE_INFERENCE,
                        span,
                        "polymorphic self-recursive `#Trait` return type cannot determine a concrete type",
                    );
                } else if let Some(prev) = self.opaque_return_ty {
                    if self.types.unify(prev, vt).is_err() {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            "opaque return type `#Trait` requires a single concrete type across all return paths",
                        );
                    }
                } else {
                    self.opaque_return_ty = Some(vt);
                }
            }
            return value;
        }

        // 0b. Function pointer contract subtyping:
        // - `with trust` is a caller obligation and may NEVER be erased (`true -> false` rejected).
        // - `with sync` is a callee guarantee and may NEVER be fabricated (`false -> true` rejected).
        // - Widening a safe fn ptr to `with trust` or dropping `with sync` is sound.
        if let (
            TyData::FnPtr {
                params: wp,
                result: wr,
                requires_trust: w_trust,
                sync_only: w_sync,
            },
            TyData::FnPtr {
                params: gp,
                result: gr,
                requires_trust: g_trust,
                sync_only: g_sync,
            },
        ) = (&ed, &vd)
            && (*w_trust != *g_trust || *w_sync != *g_sync)
        {
            if *g_trust && !*w_trust {
                self.report_fn_ptr_contract_error(
                    span,
                    "cannot erase `with trust` contract from function pointer",
                    "a `with trust` function pointer can only coerce to another `with trust` function pointer",
                );
                return value;
            }
            if !*g_sync && *w_sync {
                self.report_fn_ptr_contract_error(
                    span,
                    "cannot pass non-`with sync` function where `with sync` function pointer is required",
                    "mark the target function `with sync` or relax the expected function pointer contract",
                );
                return value;
            }
            if gp.len() == wp.len() {
                for (g, w) in gp.iter().zip(wp) {
                    self.unify(*g, *w, span);
                }
                self.unify(*gr, *wr, span);
                let mut coerced = value;
                coerced.ty = expected;
                return coerced;
            }
        }

        // 0b'. Non-capturing closure -> function pointer coercion.
        if let (
            TyData::FnPtr {
                params: wp,
                result: wr,
                sync_only: w_sync,
                ..
            },
            TyData::Closure {
                id,
                params: gp,
                result: gr,
                ..
            },
        ) = (&ed, &vd)
            && matches!(&value.kind, ExprKind::Closure { captures, .. } if captures.is_empty())
            && gp.len() == wp.len()
        {
            if *w_sync
                && let Some(cdef) = self.closures.get(id.0 as usize)
                && finalize::expr_contains_suspend(&cdef.body)
            {
                let body_span = cdef.body.span;
                self.report_sync_closure_suspend(span, body_span);
                return value;
            }
            for (g, w) in gp.iter().zip(wp) {
                self.unify(*g, *w, span);
            }
            self.unify(*gr, *wr, span);
            let vspan = value.span;
            return Expr {
                kind: ExprKind::ClosureFnRef(*id),
                ty: expected,
                span: vspan,
            };
        }

        // 0c. First-class `dyn Trait@p` / `dyn Trait^`/`~` and `(dyn Fn^/Fn~)@p` unsizing coercion
        //     (`spec/traits.md §5–§6`): infallible, zero-allocation fat-pointer construction.
        let check_dyn_satisfaction =
            |this: &mut Self, concrete: Ty, target_dyn: &TyData, err_span: Span| -> bool {
                let concrete = this.normalize(concrete);
                if this.types.is_error(concrete)
                    || matches!(
                        this.types.data(concrete),
                        TyData::Dyn { .. } | TyData::DynCallable { .. } | TyData::Slice(_)
                    )
                {
                    return false;
                }
                if let TyData::Dyn {
                    trait_ref: tr,
                    trait_args,
                    assoc_bindings,
                    ..
                } = target_dyn
                {
                    if let Err(msg) = this.items.check_dyn_object_safe(
                        *tr,
                        trait_args,
                        assoc_bindings,
                        this.types,
                    ) {
                        this.report_dyn_object_safe_error(err_span, *tr, msg);
                        return false;
                    }
                    let bound = crate::items::TraitBound {
                        trait_ref: *tr,
                        trait_args: trait_args.clone(),
                        assoc_bindings: assoc_bindings.clone(),
                    };
                    if !this.items.satisfies_trait_bound(
                        concrete,
                        &bound,
                        &this.decl.generics,
                        this.types,
                    ) {
                        this.report_dyn_trait_bound_error(err_span, concrete, *tr);
                        return false;
                    }
                    true
                } else if let TyData::DynCallable {
                    kind: want_k,
                    params: wp,
                    result: wr,
                } = target_dyn
                {
                    if !this.items.satisfies_callable_bound(
                        concrete,
                        *want_k,
                        wp,
                        *wr,
                        &[],
                        &this.decl.generics,
                        this.types,
                    ) {
                        this.report_dyn_callable_error(err_span, *want_k);
                        return false;
                    }
                    true
                } else {
                    false
                }
            };
        if let (
            TyData::ScopePtr {
                scope: want_scope,
                addr: want_addr,
                pointee: want_pt,
            },
            TyData::ScopePtr {
                scope: got_scope,
                addr: got_addr,
                pointee: got_pt,
            },
        ) = (&ed, &vd)
        {
            let want_pt_norm = self.normalize(*want_pt);
            let want_pt_data = self.types.data(want_pt_norm).clone();
            let got_pt_norm = self.normalize(*got_pt);
            if matches!(
                want_pt_data,
                TyData::Dyn { .. } | TyData::DynCallable { .. }
            ) && !matches!(
                self.types.data(got_pt_norm),
                TyData::Dyn { .. } | TyData::DynCallable { .. } | TyData::Var(_)
            ) {
                if let (Some(a), Some(b)) = (*got_scope, *want_scope)
                    && a != b
                {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "cannot coerce scope pointer across distinct scope parameters",
                    );
                    return value;
                }
                if self.types.unify_scope_addr(*got_addr, *want_addr).is_err() {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "cannot coerce `dyn Trait@p` across incompatible scope addressing modes",
                    );
                    return value;
                }
                if check_dyn_satisfaction(self, got_pt_norm, &want_pt_data, span) {
                    let vspan = value.span;
                    return Expr {
                        kind: ExprKind::UnsizeDyn {
                            expr: Box::new(value),
                            concrete_ty: got_pt_norm,
                        },
                        ty: expected,
                        span: vspan,
                    };
                }
                return value;
            }
        }
        if let (
            TyData::Ref {
                mutable: want_mut,
                pointee: want_pt,
                ..
            },
            TyData::Ref {
                mutable: got_mut,
                pointee: got_pt,
                ..
            },
        ) = (&ed, &vd)
        {
            let want_pt_norm = self.normalize(*want_pt);
            let want_pt_data = self.types.data(want_pt_norm).clone();
            let got_pt_norm = self.normalize(*got_pt);
            if matches!(
                want_pt_data,
                TyData::Dyn { .. } | TyData::DynCallable { .. }
            ) && !matches!(
                self.types.data(got_pt_norm),
                TyData::Dyn { .. } | TyData::DynCallable { .. } | TyData::Var(_)
            ) {
                if *want_mut && !*got_mut {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "cannot coerce shared reference `^` into exclusive `dyn Trait~`",
                    );
                    return value;
                }
                if check_dyn_satisfaction(self, got_pt_norm, &want_pt_data, span) {
                    let vspan = value.span;
                    let base = if *got_mut && (!*want_mut || is_place(&value.kind)) {
                        let target = Expr {
                            kind: ExprKind::Deref(Box::new(value)),
                            ty: got_pt_norm,
                            span: vspan,
                        };
                        let reborrow_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable: *want_mut,
                            pointee: got_pt_norm,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable: *want_mut,
                                place: Box::new(target),
                                two_phase: false,
                            },
                            ty: reborrow_ty,
                            span: vspan,
                        }
                    } else {
                        value
                    };
                    return Expr {
                        kind: ExprKind::UnsizeDyn {
                            expr: Box::new(base),
                            concrete_ty: got_pt_norm,
                        },
                        ty: expected,
                        span: vspan,
                    };
                }
                return value;
            }
        }

        // 1. Reborrow `&mut T` -> `&mut T` / `&T`.
        if let (
            TyData::Ref { mutable: want, .. },
            TyData::Ref {
                mutable: true,
                pointee,
                ..
            },
        ) = (&ed, &vd)
            && (!want || is_place(&value.kind))
        {
            let vspan = value.span;
            let target = Expr {
                kind: ExprKind::Deref(Box::new(value)),
                ty: *pointee,
                span: vspan,
            };
            let ty = self.types.intern(TyData::Ref {
                region: None,
                mutable: *want,
                pointee: *pointee,
            });
            let out = Expr {
                kind: ExprKind::Borrow {
                    mutable: *want,
                    place: Box::new(target),
                    two_phase: false,
                },
                ty,
                span: vspan,
            };
            self.coerce_with(&out, expected, span, origin);
            return out;
        }

        // 1b. Safe raw pointer coercions (§4.4):
        //     `T~& -> T^&`, `T^ -> T^&`, `T~ -> T~&`/`T^&`, and `-> c_void^&`/`c_void~&`.
        if let TyData::RawPtr {
            write: want_write,
            pointee: want_pt,
        } = ed
        {
            let want_void = matches!(
                self.types.data(self.types.shallow(want_pt)),
                TyData::Opaque(OpaqueKind::CVoid)
            );
            if let TyData::RawPtr {
                write: got_write,
                pointee: got_pt,
            } = vd
                && (got_write || !want_write)
                && (want_void || self.types.can_unify(got_pt, want_pt))
            {
                if !want_void {
                    let _ = self.types.unify(got_pt, want_pt);
                }
                if got_write != want_write || want_void {
                    let vspan = value.span;
                    return Expr {
                        kind: ExprKind::PtrCast {
                            operand: Box::new(value),
                        },
                        ty: expected,
                        span: vspan,
                    };
                }
                return value;
            } else if let TyData::Ref {
                mutable: got_mut,
                pointee: got_pt,
                ..
            } = vd
                && (got_mut || !want_write)
                && (want_void || self.types.can_unify(got_pt, want_pt))
            {
                if !want_void {
                    let _ = self.types.unify(got_pt, want_pt);
                }
                let vspan = value.span;
                let operand = if got_mut && is_place(&value.kind) {
                    let reborrow_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable: want_write,
                        pointee: got_pt,
                    });
                    Expr {
                        kind: ExprKind::Borrow {
                            mutable: want_write,
                            place: Box::new(Expr {
                                kind: ExprKind::Deref(Box::new(value)),
                                ty: got_pt,
                                span: vspan,
                            }),
                            two_phase: false,
                        },
                        ty: reborrow_ty,
                        span: vspan,
                    }
                } else {
                    value
                };
                return Expr {
                    kind: ExprKind::PtrCast {
                        operand: Box::new(operand),
                    },
                    ty: expected,
                    span: vspan,
                };
            }
        }

        // 3. Implicit success injection into `T!E`:
        //    Bare success values `v: T` (including `()` fallthrough in `()!E`) implicitly wrap
        //    in `.ok(v)`. Error values always require explicit `.err(e)`.
        if let TyData::ErrorUnion { ok, err } = ed
            && !matches!(
                vd,
                TyData::ErrorUnion { .. } | TyData::Error | TyData::Never
            )
        {
            if self.types.can_unify(value.ty, ok) {
                let _ = self.types.unify(value.ty, ok);
                let vspan = value.span;
                return Expr {
                    kind: ExprKind::ErrorInject {
                        ok: true,
                        value: Box::new(value),
                    },
                    ty: expected,
                    span: vspan,
                };
            }
            let err_norm = self.items.normalize_ty(err, self.types);
            let matches_err = self.types.can_unify(value.ty, err)
                || matches!(
                    self.types.data(err_norm).clone(),
                    TyData::Union { members, .. }
                        if members.iter().any(|&m| self.types.can_unify(value.ty, m))
                );
            if matches_err {
                self.error(
                    diag::ERROR_INJECTION,
                    span,
                    "error values require explicit `.err(...)`; bare values only inject into the success arm of `T!E`",
                );
            } else {
                self.error(
                    diag::ERROR_INJECTION,
                    span,
                    "value does not match the success type of `T!E` (wrap error values explicitly with `.err(...)`)",
                );
            }
            return self.err_expr(span);
        }

        // 4. Implicit anonymous-union injection: `A | B`.
        if let TyData::Union { members, .. } = ed
            && !matches!(vd, TyData::Union { .. } | TyData::Error | TyData::Never)
        {
            let mut matched = Vec::new();
            for &m in &members {
                if self.types.can_unify(value.ty, m) {
                    matched.push(m);
                }
            }
            match matched.as_slice() {
                [target] => {
                    let _ = self.types.unify(value.ty, *target);
                    let vspan = value.span;
                    return Expr {
                        kind: ExprKind::UnionInject {
                            value: Box::new(value),
                        },
                        ty: expected,
                        span: vspan,
                    };
                }
                [] => {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "value does not match any member of anonymous union",
                    );
                    return self.err_expr(span);
                }
                _ => {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "value matches multiple members of anonymous union",
                    );
                    return self.err_expr(span);
                }
            }
        }

        self.coerce_with(&value, expected, span, origin);
        value
    }

    #[cold]
    #[inline(never)]
    pub(super) fn best_did_you_mean<'s, I>(needle: &str, candidates: I) -> Option<String>
    where
        I: IntoIterator<Item = &'s str>,
    {
        if needle.is_empty() || needle.len() > 64 {
            return None;
        }
        let max_dist = match needle.chars().count() {
            0..=2 => return None,
            3..=5 => 1,
            _ => 2,
        };
        let mut best: Option<(usize, &str)> = None;
        let mut tied = false;
        let mut seen = HashSet::new();
        for cand in candidates {
            if cand == needle || cand.is_empty() || !seen.insert(cand) {
                continue;
            }
            let d = levenshtein_bounded(needle, cand, max_dist);
            if d <= max_dist {
                match best {
                    None => {
                        best = Some((d, cand));
                        tied = false;
                    }
                    Some((bd, _)) if d < bd => {
                        best = Some((d, cand));
                        tied = false;
                    }
                    Some((bd, _)) if d == bd => {
                        tied = true;
                    }
                    _ => {}
                }
            }
        }
        if tied {
            None
        } else {
            best.map(|(_, s)| s.to_string())
        }
    }

    #[cold]
    #[inline(never)]
    fn report_unify_error(&mut self, a: Ty, b: Ty, span: Span) {
        let ta_plain = crate::ty_fmt::format_ty(self.items, self.types, a, &self.decl.generics);
        let tb_plain = crate::ty_fmt::format_ty(self.items, self.types, b, &self.decl.generics);
        let region_info = region_diag::analyze_region_mismatch(self, a, b, &ta_plain, &tb_plain);
        let (ta, tb) = match &region_info {
            Some(info) => (info.got_str.clone(), info.exp_str.clone()),
            None => (ta_plain, tb_plain),
        };
        let is_placeholder = |s: &str| s.len() == 1 && s.starts_with('?');
        let msg = if ta != tb && !is_placeholder(&ta) && !is_placeholder(&tb) {
            format!("mismatched types: found `{ta}`, expected `{tb}`")
        } else {
            "mismatched types".to_string()
        };
        let mut d = diag::error(diag::TYPE_MISMATCH, span, msg)
            .with_reason("type_mismatch")
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
        if !is_placeholder(&tb) || !is_placeholder(&ta) {
            d = d.with_expected_found(
                (!is_placeholder(&tb)).then_some(tb),
                (!is_placeholder(&ta)).then_some(ta),
            );
        }
        if let Some(info) = &region_info {
            region_diag::attach_region_mismatch_details(self, &mut d, info, span, None);
        }
        self.diags.push(d);
    }

    fn unify(&mut self, a: Ty, b: Ty, span: Span) {
        let a = self.normalize(a);
        let b = self.normalize(b);
        let a_err = self.types.is_error(a);
        let b_err = self.types.is_error(b);
        if a_err && !b_err {
            self.poison_vars_in(b, span, 0);
        } else if b_err && !a_err {
            self.poison_vars_in(a, span, 0);
        }
        if self.types.unify(a, b).is_err() {
            self.report_unify_error(a, b, span);
        }
    }

    /// Least type of two branches: `Never` yields to the other side.
    fn join(&mut self, a: Ty, b: Ty, span: Span) -> Ty {
        if self.types.is_never(a) {
            return b;
        }
        if self.types.is_never(b) {
            return a;
        }
        self.unify(a, b, span);
        a
    }

    fn resolve_written(&mut self, t: &ast::TypeRef) -> Ty {
        if let ast::TypeKind::MetaEval(inner_ast) = &t.kind {
            let meta_ty = self.types.meta_type();
            let expr = self.infer_expected(inner_ast, meta_ty);
            let expr = self.coerce_value(expr, meta_ty, inner_ast.span);
            let Some(ct) = self.ct.as_deref_mut() else {
                self.unsupported("compile-time types", t.span);
                return self.types.error();
            };
            let mut expr = expr;
            expr.ty = self.types.zonk(expr.ty).unwrap_or(meta_ty);
            return crate::build::eval_ct_type_expr(
                self.items,
                self.types,
                self.completed_thir,
                self.fn_ref,
                &self.locals,
                &expr,
                self.diags,
                self.limits,
                ct,
                t.span,
            )
            .unwrap_or_else(|| self.types.error());
        }
        let bare_scope = self.current_bare_scope();
        let local_scopes = self.local_scope_bindings();
        if let Some(iso_params) = &self.isolated_type_params {
            let iso_names: Vec<String> = iso_params.iter().map(|(n, _)| n.clone()).collect();
            let iso_args: Vec<Ty> = iso_params.iter().map(|(_, t)| *t).collect();
            let self_placeholder = self
                .current_self_ty
                .map(|_| self.types.intern(TyData::SelfParam));
            return match resolve_type_in_body(
                t,
                self.current_module,
                &iso_names,
                &[],
                self_placeholder,
                bare_scope,
                &local_scopes,
                self.items,
                self.types,
            ) {
                Ok(ty) => match self.current_self_ty {
                    Some(st) => self.types.subst_with_self(ty, &iso_args, st),
                    None => self.types.subst(ty, &iso_args),
                },
                Err(d) => {
                    self.diags.push(d);
                    self.types.error()
                }
            };
        }
        match resolve_type_in_body(
            t,
            self.current_module,
            &self.generic_names,
            &self.decl.region_params,
            self.current_self_ty,
            bare_scope,
            &local_scopes,
            self.items,
            self.types,
        ) {
            Ok(ty) => ty,
            Err(d) => {
                self.diags.push(d);
                self.types.error()
            }
        }
    }

    fn resolve_const_generic_arg(&mut self, expr: &ast::Expr) -> Ty {
        if let Some(n) = self.items.eval_const_u32(expr, self.current_module) {
            return self.types.intern(TyData::ConstU32(n));
        }
        if let ast::ExprKind::Name(cname) = &expr.kind {
            if let Some(iso_params) = &self.isolated_type_params {
                if let Some((_, ty)) = iso_params.iter().rev().find(|(g, _)| g == cname) {
                    return *ty;
                }
            } else if let Some(idx) = self.generic_names.iter().rposition(|g| g == cname) {
                return self.types.intern(TyData::ConstParam(idx as u32));
            }
        }
        self.error(
            diag::ARRAY_LENGTH,
            expr.span,
            "const generic argument must be a compile-time usize constant",
        );
        self.types.error()
    }

    fn fresh_args(&mut self, adt: AdtRef) -> Vec<Ty> {
        let n = self.items.adt(adt).generics.len();
        (0..n).map(|_| self.types.fresh(VarKind::General)).collect()
    }

    pub(super) fn expected_adt_args_for(
        &mut self,
        adt: AdtRef,
        expected_ty: Ty,
    ) -> Option<Vec<Ty>> {
        let expected_n = self.items.adt(adt).generics.len();
        if expected_n == 0 {
            return None;
        }
        let exp_norm = self.normalize(expected_ty);
        let exp_data = self.types.data(exp_norm).clone();
        if let TyData::Adt {
            adt: exp_adt,
            args: exp_args,
            ..
        } = exp_data
        {
            return (exp_adt == adt && exp_args.len() == expected_n).then_some(exp_args);
        }
        if let TyData::ErrorUnion { ok, .. } = exp_data {
            let ok_norm = self.normalize(ok);
            if let TyData::Adt {
                adt: exp_adt,
                args: exp_args,
                ..
            } = self.types.data(ok_norm).clone()
                && exp_adt == adt
                && exp_args.len() == expected_n
            {
                return Some(exp_args);
            }
            return None;
        }
        if let TyData::Union { members, .. } = exp_data {
            let mut found: Option<Vec<Ty>> = None;
            for m in members {
                let m_norm = self.normalize(m);
                if let TyData::Adt {
                    adt: exp_adt,
                    args: exp_args,
                    ..
                } = self.types.data(m_norm).clone()
                    && exp_adt == adt
                    && exp_args.len() == expected_n
                {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(exp_args);
                }
            }
            return found;
        }
        None
    }

    pub(super) fn push_callable_var_hints(
        &mut self,
        generics: &[crate::items::GenericInfo],
        type_args: &[Ty],
        scope_addrs: &[ScopeAddrSpec],
    ) -> usize {
        self.push_callable_var_hints_with_regions(generics, type_args, scope_addrs, None, None)
    }

    pub(super) fn push_callable_var_hints_with_self(
        &mut self,
        generics: &[crate::items::GenericInfo],
        type_args: &[Ty],
        scope_addrs: &[ScopeAddrSpec],
        self_ty: Option<Ty>,
    ) -> usize {
        self.push_callable_var_hints_with_regions(generics, type_args, scope_addrs, self_ty, None)
    }

    fn push_callable_var_hints_with_regions(
        &mut self,
        generics: &[crate::items::GenericInfo],
        type_args: &[Ty],
        scope_addrs: &[ScopeAddrSpec],
        self_ty: Option<Ty>,
        region_context: Option<CallableRegionContext<'_>>,
    ) -> usize {
        let saved = self.callable_var_hints.len();
        let active_regions = region_context.filter(|ctx| !ctx.region_map.is_empty());
        for (g_idx, (g, &arg_ty)) in generics.iter().zip(type_args.iter()).enumerate() {
            let Some((_, wp, wr)) = &g.callable else {
                continue;
            };
            let target = self.types.shallow(arg_ty);
            if !matches!(self.types.data(target), TyData::Var(_)) {
                continue;
            }
            let subst_base = |this: &mut Self, ty: Ty| -> Ty {
                let s = match self_ty {
                    Some(st) => this.types.subst_with_self(ty, type_args, st),
                    None => this.types.subst(ty, type_args),
                };
                if scope_addrs.is_empty() {
                    s
                } else {
                    this.types.subst_scope_addrs(s, scope_addrs)
                }
            };
            let params: Vec<Ty> = wp
                .iter()
                .map(|wt| {
                    let s = subst_base(self, *wt);
                    match active_regions {
                        Some(ctx) => self.types.subst_regions(s, ctx.region_map),
                        None => self.types.erase_regions(s),
                    }
                })
                .collect();
            let is_wildcard_output = matches!(
                self.types.data(self.types.shallow(*wr)),
                TyData::Assoc {
                    base,
                    trait_ref: None,
                    name,
                } if name == "Output"
                    && matches!(
                        *self.types.data(self.types.shallow(*base)),
                        TyData::Param(i) if i as usize == g_idx
                    )
            );
            let result = if is_wildcard_output {
                None
            } else {
                let s = subst_base(self, *wr);
                let r = match active_regions {
                    Some(ctx) => {
                        self.subst_callable_hint_ret(s, ctx.region_map, ctx.resolved_scopes)
                    }
                    None => self.types.erase_regions(s),
                };
                Some(r)
            };
            self.callable_var_hints.push(CallableVarHint {
                target,
                params,
                result,
            });
        }
        saved
    }

    fn subst_callable_hint_ret(
        &mut self,
        ty: Ty,
        region_map: &[Option<u32>],
        resolved_scopes: &[Option<ResolvedScope>],
    ) -> Ty {
        let is_unresolved = |r: Option<u32>| -> bool {
            let Some(i) = r else { return false };
            region_map.get(i as usize).copied().flatten().is_none()
                && resolved_scopes.get(i as usize).copied().flatten().is_none()
        };
        let ty = self.types.shallow(ty);
        match self.types.data(ty).clone() {
            TyData::ScopePtr { scope, .. } if is_unresolved(scope) => {
                self.types.fresh(VarKind::General)
            }
            TyData::Ref { region, .. } if is_unresolved(region) => {
                self.types.fresh(VarKind::General)
            }
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                if regions.iter().any(|&r| is_unresolved(r)) {
                    return self.types.fresh(VarKind::General);
                }
                let args = args
                    .into_iter()
                    .map(|a| self.subst_callable_hint_ret(a, region_map, resolved_scopes))
                    .collect();
                let regions = regions
                    .into_iter()
                    .map(|r| r.and_then(|i| region_map.get(i as usize).copied().flatten()))
                    .collect();
                self.types.intern(TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(items) => {
                let items = items
                    .into_iter()
                    .map(|it| self.subst_callable_hint_ret(it, region_map, resolved_scopes))
                    .collect();
                self.types.intern(TyData::Tuple(items))
            }
            TyData::ErrorUnion { ok, err } => {
                let ok = self.subst_callable_hint_ret(ok, region_map, resolved_scopes);
                let err = self.subst_callable_hint_ret(err, region_map, resolved_scopes);
                self.types.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => self.types.subst_regions(ty, region_map),
        }
    }

    fn merge_callable_hint_ty(&mut self, a: Ty, b: Ty) -> Option<Ty> {
        if a == b {
            return Some(a);
        }
        let ea = self.types.erase_regions(a);
        let eb = self.types.erase_regions(b);
        if ea == eb {
            if a != ea && b == eb {
                return Some(a);
            }
            if b != eb && a == ea {
                return Some(b);
            }
        }
        None
    }

    /// Resolves a unique expected callable signature `(params, result)` for a closure
    /// whose expected type is an unbound generic inference variable (or reference to one)
    /// carrying a `where F: Fn*(...) -> ...` bound. Returns `None` if no matching bound
    /// exists, arity mismatches, or multiple conflicting bounds apply to the same variable.
    pub(super) fn lookup_callable_var_hint(
        &mut self,
        expected: Ty,
        param_count: usize,
    ) -> Option<(Vec<Ty>, Ty)> {
        if self.callable_var_hints.is_empty() {
            return None;
        }
        let et = self.normalize(expected);
        let target_var = match *self.types.data(et) {
            TyData::Var(_) => et,
            TyData::Ref { pointee, .. } => {
                let pt = self.normalize(pointee);
                if matches!(self.types.data(pt), TyData::Var(_)) {
                    pt
                } else {
                    return None;
                }
            }
            TyData::ErrorUnion { ok, .. } => {
                let ok_t = self.normalize(ok);
                if matches!(self.types.data(ok_t), TyData::Var(_)) {
                    ok_t
                } else {
                    return None;
                }
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::ArrayConst { .. }
            | TyData::Slice(_)
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Error => return None,
        };
        let mut merged_params: Option<Vec<Ty>> = None;
        let mut merged_result: Option<Option<Ty>> = None;
        let hint_count = self.callable_var_hints.len();
        for i in 0..hint_count {
            let hint_target = self.types.shallow(self.callable_var_hints[i].target);
            if hint_target != target_var {
                continue;
            }
            let raw_params = self.callable_var_hints[i].params.clone();
            let raw_result = self.callable_var_hints[i].result;
            let norm_params: Vec<Ty> = raw_params.into_iter().map(|t| self.normalize(t)).collect();
            let norm_result = raw_result.map(|r| self.normalize(r));
            match (&mut merged_params, &mut merged_result) {
                (None, None) => {
                    merged_params = Some(norm_params);
                    merged_result = Some(norm_result);
                }
                (Some(prev_params), Some(prev_result)) => {
                    if prev_params.len() != norm_params.len() {
                        return None;
                    }
                    let mut combined_params = Vec::with_capacity(prev_params.len());
                    for (&a, &b) in prev_params.iter().zip(norm_params.iter()) {
                        combined_params.push(self.merge_callable_hint_ty(a, b)?);
                    }
                    *prev_params = combined_params;
                    match (*prev_result, norm_result) {
                        (Some(a), Some(b)) => {
                            *prev_result = Some(self.merge_callable_hint_ty(a, b)?);
                        }
                        (None, Some(b)) => *prev_result = Some(b),
                        (Some(_), None) | (None, None) => {}
                    }
                }
                (Some(_), None) | (None, Some(_)) => unreachable!(),
            }
        }
        let params = merged_params?;
        if params.len() != param_count {
            return None;
        }
        let result = merged_result
            .flatten()
            .unwrap_or_else(|| self.types.fresh(VarKind::General));
        Some((params, result))
    }

    fn adt_ty(&mut self, adt: AdtRef, args: &[Ty]) -> Ty {
        let decl = self.items.adt(adt);
        let region_params = decl.region_params as usize;
        let implicit_scope = decl.implicit_scope_param;
        let n_scope_addrs = region_params.max(usize::from(implicit_scope));
        let scope_addrs: Vec<ScopeAddrSpec> = (0..n_scope_addrs)
            .map(|_| self.types.fresh_scope_addr())
            .collect();
        self.types
            .intern_adt_scoped(adt, args.to_vec(), vec![None; region_params], scope_addrs)
    }

    fn field_ty(&mut self, adt: AdtRef, variant: u32, field: u32, args: &[Ty]) -> Ty {
        self.field_ty_scoped(adt, variant, field, args, &[])
    }

    fn field_ty_scoped(
        &mut self,
        adt: AdtRef,
        variant: u32,
        field: u32,
        args: &[Ty],
        scope_addrs: &[ScopeAddrSpec],
    ) -> Ty {
        self.field_ty_full(adt, variant, field, args, &[], scope_addrs)
    }

    fn field_ty_full(
        &mut self,
        adt: AdtRef,
        variant: u32,
        field: u32,
        args: &[Ty],
        regions: &[Option<u32>],
        scope_addrs: &[ScopeAddrSpec],
    ) -> Ty {
        let declared = self.items.adt(adt).variants[variant as usize].fields[field as usize].ty;
        let with_regions = self.types.subst_regions(declared, regions);
        let sub = self.types.subst(with_regions, args);
        if scope_addrs.is_empty() {
            sub
        } else {
            self.types.subst_scope_addrs(sub, scope_addrs)
        }
    }

    /// Unify any implicit-scope `Adt` (e.g. `struct Node { next: Node@? }`)
    /// scope address parameter inside `ty` with the target placement `addr`.
    fn bind_implicit_scope_addr(&mut self, ty: Ty, target_addr: ScopeAddrSpec, span: Span) {
        let t = self.types.shallow(ty);
        if let TyData::Adt {
            adt,
            scope_addrs,
            args,
            ..
        } = self.types.data(t).clone()
        {
            if self.items.adt(adt).implicit_scope_param {
                let first = scope_addrs
                    .first()
                    .copied()
                    .unwrap_or(ScopeAddrSpec::NATIVE);
                if self.types.unify_scope_addr(first, target_addr).is_err() {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "incompatible scope pointer width for placement target",
                    );
                }
            }
            for a in args {
                self.bind_implicit_scope_addr(a, target_addr, span);
            }
        }
    }

    /// `Enum.Variant`, `Record`, `mod.Record`, or `mod.Enum.Variant`.
    fn resolve_variant_path(&mut self, path: &[String], span: Span) -> Option<(AdtRef, u32)> {
        if path.len() == 1 {
            if path[0] == "Some" {
                return Some((AdtRef(0), 1));
            }
            if path[0] == "None" {
                return Some((AdtRef(0), 0));
            }
        }
        if path.len() == 1
            && path[0] == "Self"
            && let Some(self_ty) = self.current_self_ty
            && let TyData::Adt { adt, .. } = *self.types.data(self.types.shallow(self_ty))
            && self.items.adt(adt).kind != AdtKind::Enum
        {
            return Some((adt, 0));
        }
        if let Some(adt) = self
            .items
            .resolve_adt_of(self.current_module, path, self.types)
        {
            if self.items.adt(adt).kind != AdtKind::Enum {
                return Some((adt, 0));
            }
            self.error(diag::ENUM_VARIANT, span, "an enum needs a variant name");
            return None;
        }
        if path.len() >= 2 {
            let (enum_path, variant) = (&path[..path.len() - 1], &path[path.len() - 1]);
            let resolved_enum = if enum_path == ["Self"]
                && let Some(self_ty) = self.current_self_ty
                && let TyData::Adt { adt, .. } = *self.types.data(self.types.shallow(self_ty))
                && self.items.adt(adt).kind == AdtKind::Enum
            {
                Some(adt)
            } else {
                self.items
                    .resolve_adt_of(self.current_module, enum_path, self.types)
                    .filter(|&adt| self.items.adt(adt).kind == AdtKind::Enum)
            };
            if let Some(adt) = resolved_enum {
                return match self.items.adt(adt).variant_named(variant) {
                    Some(v) => Some((adt, v)),
                    None => {
                        let decl = self.items.adt(adt);
                        let adt_span = decl.span;
                        let suggestion = Self::best_did_you_mean(
                            variant,
                            decl.variants.iter().map(|v| v.name.as_str()),
                        );
                        let mut d = diag::error(
                            diag::ENUM_VARIANT,
                            span,
                            format!("`{}` has no variant `{variant}`", enum_path.join(".")),
                        )
                        .with_reason("unknown_variant")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause);
                        if adt_span != Span::default() {
                            d.relate(
                                zil_base::DiagnosticRole::DefinedHere,
                                Some(adt_span),
                                None,
                                format!("enum `{}` declared here", decl.name),
                            );
                        }
                        if let Some(s) = suggestion {
                            d = d.with_note(format!("did you mean variant `{s}`?"));
                        }
                        self.diags.push(d);
                        None
                    }
                };
            }
            if let Some(private_item) = self
                .items
                .lookup_private_item(self.current_module, enum_path)
            {
                self.report_private_item_error(enum_path, private_item, span);
                return None;
            }
        }
        if let Some(private_item) = self.items.lookup_private_item(self.current_module, path) {
            self.report_private_item_error(path, private_item, span);
            return None;
        }
        self.error(
            diag::NAME_UNRESOLVED,
            span,
            format!("unknown type or variant `{}`", path.join(".")),
        );
        None
    }

    fn fn_value(&mut self, f: FnRef, span: Span) -> Expr {
        let decl = self.items.func(f);
        let requires_trust = decl.requires_trust;
        let sync_only = decl.sync_only;
        let type_args: Vec<Ty> = (0..decl.generics.len())
            .map(|_| self.types.fresh(VarKind::General))
            .collect();
        let params: Vec<Ty> = decl
            .params
            .iter()
            .map(|p| self.types.subst(p.ty, &type_args))
            .collect();
        let result = self.types.subst(decl.result, &type_args);
        let ty = self.types.intern(TyData::FnPtr {
            params,
            result,
            requires_trust,
            sync_only,
        });
        Expr {
            kind: ExprKind::FnRef { func: f, type_args },
            ty,
            span,
        }
    }

    /// The written path of an expression made only of names and members.
    fn expr_path(e: &ast::Expr) -> Option<Vec<String>> {
        if let ast::ExprKind::Name(n) = &e.kind {
            return Some(vec![n.clone()]);
        }
        if let ast::ExprKind::Group(inner) = &e.kind {
            return Self::expr_path(inner);
        }
        let ast::ExprKind::Member {
            object,
            member: ast::MemberName::Name(m),
        } = &e.kind
        else {
            return None;
        };
        let mut p = Self::expr_path(object)?;
        p.push(m.clone());
        Some(p)
    }

    /// Whether `path` starts with a local binding (and so is a value).
    fn path_is_value(&self, path: &[String]) -> bool {
        path.first().is_some_and(|n| {
            self.hidden_pipe_locals.contains_key(n.as_str())
                || self.lookup_local(n).is_some()
                || self
                    .capture_stack
                    .iter()
                    .rev()
                    .any(|env| env.outer.iter().any(|(name, ..)| name == n))
                || self
                    .go_parent_frames
                    .last()
                    .and_then(|f| f.parent_state.as_ref())
                    .is_some_and(|ps| ps.has_value_name(n))
        })
    }

    // ---- blocks and statements ---------------------------------------------

    fn push_iter_scope(&mut self) {
        self.scope_frames.push(ScopeFrame {
            label: None,
            target: None,
            lazy_arena_local: None,
            region: None,
            addr: ScopeAddrSpec::NATIVE,
            is_loop_iter: true,
            is_closure_scope: false,
        });
    }

    fn finish_iter_body(&mut self, mut body: Expr) -> (Expr, Option<(LocalId, ScopeAddrSpec)>) {
        let frame = self.scope_frames.pop();
        let Some(aid) = frame.as_ref().and_then(|f| f.lazy_arena_local) else {
            return (body, None);
        };
        let addr = frame.map(|f| f.addr).unwrap_or(ScopeAddrSpec::NATIVE);
        let unit = self.types.unit();
        rewrite_loop_continues_with_reset(&mut body, aid, unit);
        let span = body.span;
        let reset_stmt = Stmt::Expr(Expr {
            kind: ExprKind::ScopeArenaReset {
                target: ScopeTarget::LocalArena(aid),
            },
            ty: unit,
            span,
        });
        let body_ty = body.ty;
        let stmts = if let ExprKind::Block(mut existing) = body.kind {
            existing.push(reset_stmt);
            existing
        } else {
            vec![Stmt::Expr(body), reset_stmt]
        };
        let wrapped = Expr {
            kind: ExprKind::Block(stmts),
            ty: body_ty,
            span,
        };
        (wrapped, Some((aid, addr)))
    }

    fn record_pat_scope(&mut self, pat: &Pat, rs: ResolvedScope) {
        match &pat.kind {
            PatKind::Binding(lid) => {
                self.local_ptr_scopes
                    .insert(*lid, LocalScopeProv::Known(rs));
            }
            PatKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } => {
                if let Some(f) = fields.first() {
                    self.record_pat_scope(f, rs);
                }
            }
            PatKind::Adt { fields, .. } | PatKind::Tuple(fields) => {
                for f in fields {
                    let ft = self.types.shallow(f.ty);
                    if matches!(self.types.data(ft), TyData::ScopePtr { .. }) {
                        self.record_pat_scope(f, rs);
                    }
                }
            }
            PatKind::ErrorArm { ok: true, inner } => {
                self.record_pat_scope(inner, rs);
            }
            PatKind::Wild
            | PatKind::Lit(_)
            | PatKind::RefBinding { .. }
            | PatKind::Deref(_)
            | PatKind::ErrorArm { ok: false, .. }
            | PatKind::UnionArm { .. } => {}
        }
    }

    fn record_pat_scope_override(&mut self, pat: &Pat, rs: ResolvedScope) {
        if let PatKind::Binding(lid) = &pat.kind {
            self.explicit_scope_overrides.insert(*lid, rs);
        }
    }

    fn record_pat_scope_unknown(&mut self, pat: &Pat) {
        if let PatKind::Binding(lid) = &pat.kind
            && !self.local_has_fixed_scope(*lid)
        {
            self.local_ptr_scopes.insert(*lid, LocalScopeProv::Unknown);
        }
    }
}

/// Detects cycles among non-callable `#Trait` opaque return types (for example,
/// mutually recursive `fn f() -> #Score { return g() }` and `fn g() -> #Score { return f() }`
/// or indirect wrapper cycles) before monomorphization, rejecting them cleanly with
/// `E-TYPE-INFERENCE` rather than hitting a lowering recursion cap.
pub(crate) fn check_opaque_return_cycles(
    items: &Items<'_>,
    types: &Types,
    thir: &[Option<Rc<ThirFn>>],
    diags: &mut Vec<Diagnostic>,
) {
    fn collect_opaque_deps(
        ty: Ty,
        types: &Types,
        visited: &mut std::collections::HashSet<Ty>,
        out: &mut Vec<FnRef>,
    ) {
        let ty = types.shallow(ty);
        if !visited.insert(ty) {
            return;
        }
        match types.data(ty) {
            TyData::OpaqueReturn { owner, owner_args } => {
                if !out.contains(owner) {
                    out.push(*owner);
                }
                for &a in owner_args {
                    collect_opaque_deps(a, types, visited, out);
                }
            }
            TyData::Ref { pointee, .. }
            | TyData::ScopePtr { pointee, .. }
            | TyData::RawPtr { pointee, .. }
            | TyData::Slice(pointee)
            | TyData::Array {
                element: pointee, ..
            }
            | TyData::ArrayConst {
                element: pointee, ..
            } => collect_opaque_deps(*pointee, types, visited, out),
            TyData::Tuple(ts) | TyData::Union { members: ts, .. } => {
                for &t in ts {
                    collect_opaque_deps(t, types, visited, out);
                }
            }
            TyData::ErrorUnion { ok, err } => {
                collect_opaque_deps(*ok, types, visited, out);
                collect_opaque_deps(*err, types, visited, out);
            }
            TyData::Adt { args, .. } => {
                for &a in args {
                    collect_opaque_deps(a, types, visited, out);
                }
            }
            TyData::FnPtr { params, result, .. } => {
                for &p in params {
                    collect_opaque_deps(p, types, visited, out);
                }
                collect_opaque_deps(*result, types, visited, out);
            }
            TyData::Closure {
                owner_args,
                params,
                result,
                ..
            }
            | TyData::ImplCallable {
                owner_args,
                params,
                result,
                ..
            } => {
                for &a in owner_args {
                    collect_opaque_deps(a, types, visited, out);
                }
                for &p in params {
                    collect_opaque_deps(p, types, visited, out);
                }
                collect_opaque_deps(*result, types, visited, out);
            }
            TyData::Opaque(
                OpaqueKind::Pool(inner)
                | OpaqueKind::Vec(inner)
                | OpaqueKind::VecIntoIter(inner)
                | OpaqueKind::Cell(inner)
                | OpaqueKind::Mutex(inner)
                | OpaqueKind::MutexGuard(inner)
                | OpaqueKind::AsyncTask { result: inner, .. },
            ) => collect_opaque_deps(*inner, types, visited, out),
            TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                type_args,
                params,
                result,
                ..
            }) => {
                for &a in type_args {
                    collect_opaque_deps(a, types, visited, out);
                }
                for &p in params {
                    collect_opaque_deps(p, types, visited, out);
                }
                collect_opaque_deps(*result, types, visited, out);
            }
            TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) => {
                for &p in params {
                    collect_opaque_deps(p, types, visited, out);
                }
                collect_opaque_deps(*result, types, visited, out);
            }
            TyData::DynCallable { params, result, .. } => {
                for &p in params {
                    collect_opaque_deps(p, types, visited, out);
                }
                collect_opaque_deps(*result, types, visited, out);
            }
            TyData::Dyn {
                trait_args,
                assoc_bindings,
                ..
            }
            | TyData::BoxDyn {
                trait_args,
                assoc_bindings,
                ..
            } => {
                for &a in trait_args {
                    collect_opaque_deps(a, types, visited, out);
                }
                for (_, v) in assoc_bindings {
                    collect_opaque_deps(*v, types, visited, out);
                }
            }
            TyData::Assoc { base, .. } => collect_opaque_deps(*base, types, visited, out),
            TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup,
            )
            | TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => {}
        }
    }

    let n = thir.len();
    // 0 = unvisited, 1 = visiting (on active DFS stack), 2 = done
    let mut state = vec![0u8; n];
    let mut reported = vec![false; n];

    fn dfs(
        u: usize,
        items: &Items<'_>,
        types: &Types,
        thir: &[Option<Rc<ThirFn>>],
        state: &mut [u8],
        reported: &mut [bool],
        diags: &mut Vec<Diagnostic>,
    ) {
        state[u] = 1;
        if let Some(ot) = thir
            .get(u)
            .and_then(Option::as_ref)
            .and_then(|t| t.opaque_return_ty)
        {
            let mut deps = Vec::new();
            let mut seen_tys = std::collections::HashSet::new();
            collect_opaque_deps(ot, types, &mut seen_tys, &mut deps);
            for dep in deps {
                let v = dep.0 as usize;
                if v >= thir.len() {
                    continue;
                }
                if state[v] == 1 {
                    if !reported[u] {
                        reported[u] = true;
                        let decl = items.func(FnRef(u as u32));
                        let target_name = &items.func(dep).name;
                        diags.push(
                            diag::error(
                                diag::TYPE_INFERENCE,
                                decl.ast.span,
                                format!(
                                    "cyclic opaque return type `#Trait` between `{}` and `{}` cannot determine a concrete type",
                                    decl.name, target_name
                                ),
                            )
                            .with_reason("cyclic_opaque_return")
                            .with_origin(zil_base::DiagnosticOrigin::RootCause),
                        );
                    }
                } else if state[v] == 0 {
                    dfs(v, items, types, thir, state, reported, diags);
                }
            }
        }
        state[u] = 2;
    }

    for i in 0..n {
        if state[i] == 0
            && thir[i]
                .as_ref()
                .is_some_and(|t| t.opaque_return_ty.is_some())
        {
            dfs(i, items, types, thir, &mut state, &mut reported, diags);
        }
    }
}

#[cold]
#[inline(never)]
fn levenshtein_bounded(a: &str, b: &str, max_dist: usize) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let (m, n) = (a_chars.len(), b_chars.len());
    if m.abs_diff(n) > max_dist {
        return max_dist + 1;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for (i, &ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            let del = prev[j + 1] + 1;
            let ins = curr[j] + 1;
            let sub = prev[j] + cost;
            let val = del.min(ins).min(sub);
            curr[j + 1] = val;
            if val < row_min {
                row_min = val;
            }
        }
        if row_min > max_dist {
            return max_dist + 1;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}
