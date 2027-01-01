//! Unified Typed Logic IR, Name/Type Checker, & Pure Body-IR Inliner.
//!
//! Single source of truth for lowering `FormalExpr` into a name-resolved, type-checked
//! [`LogicExpr`] IR and then emitting SMT-LIB across:
//! - ordinary `#spec` contracts (`requires`, `ensures`),
//! - inline Body-IR program-point directives (`#assert`, `#invariant`, `#proof`, `#ghost`),
//! - `#protocol` state machines (`after`, `ensures`, `ensures_cancel`), and
//! - standalone lemma/audit/FFI checks.
//!
//! Design invariants:
//! 1. **Fail-closed & Typed**: performs name resolution and type checking into [`LogicExpr`]
//!    BEFORE emitting SMT-LIB — NEVER silently degrades unsupported expressions to `"true"`,
//!    NEVER silently fabricates unresolved identifiers when a function context is present, and
//!    NEVER accepts unknown/unlisted types (e.g. `forall x: UnlistedType, ...`).
//! 2. **Capture-avoiding unique quantifier variable identity**: every bound variable receives a
//!    fresh collision-free SMT symbol `__qvar_<id>_<name>`, making capture of program parameters
//!    (`x`), internal field symbols (`cell_value`), or outer quantifiers impossible.
//! 3. **Exact machine integer quantifier bounds**:
//!    - `forall x: u8, P(x)` -> `(forall ((__qvar_0_x Int)) (=> (and (<= 0 __qvar_0_x) (<= __qvar_0_x 255)) P(__qvar_0_x)))`
//!    - `exists x: u8, P(x)` -> `(exists ((__qvar_0_x Int)) (and (and (<= 0 __qvar_0_x) (<= __qvar_0_x 255)) P(__qvar_0_x)))`
//!      covering `u8`/`i8`/`u16`/`i16`/`u32`/`i32`/`u64`/`i64`/`usize`/`isize` uniformly.
//! 4. **Exact per-place `contribution(obj.field)` lookup**: resolves each `Contribution(...)`
//!    subexpression to its own `(Local, FieldIdx)` delta independently (never aliases multiple fields).
//! 5. **Exact truncating division/remainder**: delegates to `smt_trunc_div`/`smt_trunc_rem`
//!    matching `zil-interp/src/arith.rs`.

use crate::smt::{smt_trunc_div, smt_trunc_rem, smt_wrap_int_for_width};
use crate::verify::{RvalueTrapCheck, SymEnv, peel_adt_id};
use std::collections::{BTreeMap, BTreeSet};
use zil_ir::body::{
    Callee, Effect, FieldIdx, FloatTy, Function, InstructionKind, IntTy, Local, Module as IrModule,
    OpaqueTy, Rvalue, Terminator, TyId, TyKind,
};
use zil_syntax::formal::{
    FormalBinOp, FormalExpr, FormalInt, FormalQuant, FormalUnOp, ModelFnDecl,
};

/// Exact IEEE-754 floating-point width carried by [`LogicTy::Float`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatWidth {
    F32,
    F64,
}

impl FloatWidth {
    pub const fn smt_sort(self) -> &'static str {
        match self {
            FloatWidth::F32 => "(_ FloatingPoint 8 24)",
            FloatWidth::F64 => "(_ FloatingPoint 11 53)",
        }
    }
}

/// Exact integer width carried by [`LogicTy::Int`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntWidth {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    Usize,
    Isize,
    MathInt,
}

impl IntWidth {
    pub const fn is_machine(self) -> bool {
        !matches!(self, IntWidth::MathInt)
    }

    pub const fn is_signed(self) -> bool {
        matches!(
            self,
            IntWidth::I8
                | IntWidth::I16
                | IntWidth::I32
                | IntWidth::I64
                | IntWidth::Isize
                | IntWidth::MathInt
        )
    }

    pub fn bit_width(self, pointer_width: u32) -> Option<u32> {
        let pw = crate::reuse::normalize_pointer_width(pointer_width);
        match self {
            IntWidth::U8 | IntWidth::I8 => Some(8),
            IntWidth::U16 | IntWidth::I16 => Some(16),
            IntWidth::U32 | IntWidth::I32 => Some(32),
            IntWidth::U64 | IntWidth::I64 => Some(64),
            IntWidth::Usize | IntWidth::Isize => Some(pw),
            IntWidth::MathInt => None,
        }
    }

    pub const fn to_ir_int_ty(self) -> Option<IntTy> {
        match self {
            IntWidth::U8 => Some(IntTy::U8),
            IntWidth::I8 => Some(IntTy::I8),
            IntWidth::U16 => Some(IntTy::U16),
            IntWidth::I16 => Some(IntTy::I16),
            IntWidth::U32 => Some(IntTy::U32),
            IntWidth::I32 => Some(IntTy::I32),
            IntWidth::U64 => Some(IntTy::U64),
            IntWidth::I64 => Some(IntTy::I64),
            IntWidth::Usize => Some(IntTy::Usize),
            IntWidth::Isize => Some(IntTy::Isize),
            IntWidth::MathInt => None,
        }
    }

    /// Exact inclusive `[min, max]` bounds for machine integer widths as [`FormalInt`].
    pub fn bounds(self, pointer_width: u32) -> Option<(FormalInt, FormalInt)> {
        let bits = self.bit_width(pointer_width)?;
        if self.is_signed() {
            let half = FormalInt::pow2(bits - 1);
            Some((half.negate(), half.sub(&FormalInt::one())))
        } else {
            Some((
                FormalInt::zero(),
                FormalInt::pow2(bits).sub(&FormalInt::one()),
            ))
        }
    }

    pub fn range_guard_for_width(self, smt_var: &str, pointer_width: u32) -> Option<String> {
        let (lo, hi) = self.bounds(pointer_width)?;
        Some(format!(
            "(and (<= {} {smt_var}) (<= {smt_var} {}))",
            lo.to_smt_str(),
            hi.to_smt_str()
        ))
    }

    pub fn range_guard(self, smt_var: &str) -> Option<String> {
        self.range_guard_for_width(smt_var, 64)
    }
}

/// Resolved logical type inside the Typed Logic IR ([`LogicExpr`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogicTy {
    Bool,
    Int(IntWidth),
    Float(FloatWidth),
    Seq(Box<LogicTy>),
    Array {
        elem: Box<LogicTy>,
        len: u64,
    },
    Str,
    Adt {
        name: String,
        type_args: Vec<LogicTy>,
    },
    Tuple(Vec<LogicTy>),
    ErrorUnion {
        ok: Box<LogicTy>,
        err: Box<LogicTy>,
    },
    FnPtr {
        params: Vec<LogicTy>,
        result: Box<LogicTy>,
    },
    Opaque(String),
    Unit,
    /// Only produced for genuinely untyped standalone free variables or unsupported IR types;
    /// NEVER silently accepted as compatible with `Bool`/`Int`/`Seq`/`Eq` in typed contexts!
    Unknown,
}

pub(crate) fn is_string_adt_name(name: &str) -> bool {
    name == "String" || name.ends_with(".String") || name.ends_with("::String")
}

impl LogicTy {
    pub fn smt_sort(&self) -> &'static str {
        match self {
            LogicTy::Bool => "Bool",
            LogicTy::Float(fw) => fw.smt_sort(),
            LogicTy::Seq(_) | LogicTy::Array { .. } => "(Seq Int)",
            LogicTy::Str => "String",
            LogicTy::Int(_)
            | LogicTy::Adt { .. }
            | LogicTy::Tuple(_)
            | LogicTy::ErrorUnion { .. }
            | LogicTy::FnPtr { .. }
            | LogicTy::Opaque(_)
            | LogicTy::Unit
            | LogicTy::Unknown => "Int",
        }
    }

    pub fn range_guard_for_width(&self, smt_var: &str, pointer_width: u32) -> Option<String> {
        match self {
            LogicTy::Int(w) => w.range_guard_for_width(smt_var, pointer_width),
            _ => None,
        }
    }

    pub fn range_guard(&self, smt_var: &str) -> Option<String> {
        self.range_guard_for_width(smt_var, 64)
    }

    fn is_bool_compat(&self, allow_unknown: bool) -> bool {
        matches!(self, LogicTy::Bool) || (allow_unknown && matches!(self, LogicTy::Unknown))
    }

    fn is_int_compat(&self, allow_unknown: bool) -> bool {
        matches!(self, LogicTy::Int(_)) || (allow_unknown && matches!(self, LogicTy::Unknown))
    }

    fn is_numeric_compat(&self, allow_unknown: bool) -> bool {
        matches!(self, LogicTy::Int(_) | LogicTy::Float(_))
            || (allow_unknown && matches!(self, LogicTy::Unknown))
    }

    fn is_seq_compat(&self, allow_unknown: bool) -> bool {
        matches!(self, LogicTy::Seq(_) | LogicTy::Array { .. })
            || (allow_unknown && matches!(self, LogicTy::Unknown))
    }

    /// Strict recursive equality compatibility for composite elements, fields, and generic type args.
    /// Rejects fixed-array length mismatches (`[i32; 2]` vs `[i32; 3]`), element width/type mismatches
    /// (`[i32; 2]` vs `[bool; 2]`, `[i32; 2]` vs `[u8; 2]`), tuple mismatches, and distinct ADTs.
    pub(crate) fn is_eq_compat_composite(&self, other: &LogicTy, allow_unknown: bool) -> bool {
        if allow_unknown && (matches!(self, LogicTy::Unknown) || matches!(other, LogicTy::Unknown))
        {
            return true;
        }
        match (self, other) {
            (LogicTy::Bool, LogicTy::Bool) => true,
            (LogicTy::Int(a), LogicTy::Int(b)) => {
                a == b || *a == IntWidth::MathInt || *b == IntWidth::MathInt
            }
            (LogicTy::Float(a), LogicTy::Float(b)) => a == b,
            (LogicTy::Array { elem: a, len: la }, LogicTy::Array { elem: b, len: lb }) => {
                la == lb
                    && a.is_eq_compat_composite(
                        b,
                        allow_unknown
                            || (*la == 0 && matches!(a.as_ref(), LogicTy::Unknown))
                            || (*lb == 0 && matches!(b.as_ref(), LogicTy::Unknown)),
                    )
            }
            (LogicTy::Array { elem: a, len: la }, LogicTy::Seq(b))
            | (LogicTy::Seq(b), LogicTy::Array { elem: a, len: la }) => {
                matches!(b.as_ref(), LogicTy::Unknown)
                    || (*la == 0 && matches!(a.as_ref(), LogicTy::Unknown))
                    || a.is_eq_compat_composite(b, allow_unknown)
            }
            (LogicTy::Seq(a), LogicTy::Seq(b)) => {
                matches!(a.as_ref(), LogicTy::Unknown)
                    || matches!(b.as_ref(), LogicTy::Unknown)
                    || a.is_eq_compat_composite(b, allow_unknown)
            }
            (LogicTy::Tuple(as_), LogicTy::Tuple(bs)) => {
                as_.len() == bs.len()
                    && as_
                        .iter()
                        .zip(bs)
                        .all(|(a, b)| a.is_eq_compat_composite(b, allow_unknown))
            }
            (LogicTy::Str, LogicTy::Str) => true,
            (LogicTy::Str, LogicTy::Adt { name, type_args })
            | (LogicTy::Adt { name, type_args }, LogicTy::Str) => {
                type_args.is_empty() && is_string_adt_name(name)
            }
            (LogicTy::Unit, LogicTy::Unit) => true,
            (
                LogicTy::Adt {
                    name: na,
                    type_args: aa,
                },
                LogicTy::Adt {
                    name: nb,
                    type_args: ab,
                },
            ) => {
                na == nb
                    && aa.len() == ab.len()
                    && aa
                        .iter()
                        .zip(ab)
                        .all(|(a, b)| a.is_eq_compat_composite(b, allow_unknown))
            }
            (LogicTy::ErrorUnion { ok: oa, err: ea }, LogicTy::ErrorUnion { ok: ob, err: eb }) => {
                oa.is_eq_compat_composite(ob, allow_unknown)
                    && ea.is_eq_compat_composite(eb, allow_unknown)
            }
            (
                LogicTy::FnPtr {
                    params: pa,
                    result: ra,
                },
                LogicTy::FnPtr {
                    params: pb,
                    result: rb,
                },
            ) => {
                pa.len() == pb.len()
                    && pa
                        .iter()
                        .zip(pb)
                        .all(|(a, b)| a.is_eq_compat_composite(b, allow_unknown))
                    && ra.is_eq_compat_composite(rb, allow_unknown)
            }
            (LogicTy::Opaque(a), LogicTy::Opaque(b)) => a == b,
            _ => false,
        }
    }

    pub(crate) fn is_eq_compat(&self, other: &LogicTy, allow_unknown: bool) -> bool {
        if allow_unknown && (matches!(self, LogicTy::Unknown) || matches!(other, LogicTy::Unknown))
        {
            return true;
        }
        match (self, other) {
            (LogicTy::Int(_), LogicTy::Int(_)) => true,
            // Opaque ADT values (e.g. unit enums / protocol states) may be compared to Int terms
            // at top-level equality, but NEVER inside composites or typed call arguments.
            (LogicTy::Adt { .. }, LogicTy::Int(_)) | (LogicTy::Int(_), LogicTy::Adt { .. }) => true,
            _ => self.is_eq_compat_composite(other, allow_unknown),
        }
    }
}

/// Unifies two element types inside an array/list literal (`[e0, e1, ...]`).
/// Rejects heterogeneous elements (e.g. `[1, true]`, `[a_i32, b_u8]`, `[[1, 2], [3, 4, 5]]`).
pub(crate) fn unify_list_elem_tys(
    a: &LogicTy,
    b: &LogicTy,
    allow_unknown: bool,
) -> Result<LogicTy, String> {
    if a == b {
        return Ok(a.clone());
    }
    if matches!(a, LogicTy::Unknown) {
        return if allow_unknown {
            Ok(b.clone())
        } else {
            Err(format!(
                "cannot unify unknown type with concrete element type `{b:?}`"
            ))
        };
    }
    if matches!(b, LogicTy::Unknown) {
        return if allow_unknown {
            Ok(a.clone())
        } else {
            Err(format!(
                "cannot unify concrete element type `{a:?}` with unknown type"
            ))
        };
    }
    match (a, b) {
        (LogicTy::Int(IntWidth::MathInt), LogicTy::Int(w))
        | (LogicTy::Int(w), LogicTy::Int(IntWidth::MathInt)) => Ok(LogicTy::Int(*w)),
        (LogicTy::Array { elem: ea, len: la }, LogicTy::Array { elem: eb, len: lb }) => {
            if la != lb {
                return Err(format!(
                    "heterogeneous nested array literal lengths: {la} vs {lb}"
                ));
            }
            let elem = unify_list_elem_tys(
                ea,
                eb,
                allow_unknown
                    || (*la == 0 && matches!(ea.as_ref(), LogicTy::Unknown))
                    || (*lb == 0 && matches!(eb.as_ref(), LogicTy::Unknown)),
            )?;
            Ok(LogicTy::Array {
                elem: Box::new(elem),
                len: *la,
            })
        }
        (LogicTy::Seq(ea), LogicTy::Seq(eb)) => {
            let elem = unify_list_elem_tys(ea, eb, allow_unknown)?;
            Ok(LogicTy::Seq(Box::new(elem)))
        }
        (LogicTy::Tuple(as_), LogicTy::Tuple(bs)) if as_.len() == bs.len() => {
            let mut out = Vec::with_capacity(as_.len());
            for (x, y) in as_.iter().zip(bs) {
                out.push(unify_list_elem_tys(x, y, allow_unknown)?);
            }
            Ok(LogicTy::Tuple(out))
        }
        (LogicTy::Str, LogicTy::Adt { name, type_args })
        | (LogicTy::Adt { name, type_args }, LogicTy::Str)
            if type_args.is_empty() && is_string_adt_name(name) =>
        {
            Ok(LogicTy::Str)
        }
        _ => Err(format!(
            "heterogeneous array/list literal element types: `{a:?}` vs `{b:?}`"
        )),
    }
}

fn infer_list_lit_elem_ty(xs: &[LogicExpr]) -> LogicTy {
    let mut acc: Option<LogicTy> = None;
    for x in xs {
        let t = x.ty();
        acc = Some(match acc {
            None => t,
            Some(prev) => unify_list_elem_tys(&prev, &t, true).unwrap_or(prev),
        });
    }
    acc.unwrap_or(LogicTy::Unknown)
}

/// Unifies the types of `then` and `else` branches of an `if` expression across `expr.rs` and `kernel.rs`.
pub(crate) fn unify_if_branch_tys(
    tt: &LogicTy,
    et: &LogicTy,
    allow_unknown: bool,
) -> Result<LogicTy, String> {
    if allow_unknown && matches!(tt, LogicTy::Unknown) {
        return Ok(et.clone());
    }
    if allow_unknown && matches!(et, LogicTy::Unknown) {
        return Ok(tt.clone());
    }
    match (tt, et) {
        (LogicTy::Array { elem: ea, len: la }, LogicTy::Array { elem: eb, len: lb }) => {
            if la == lb {
                let elem = if matches!(ea.as_ref(), LogicTy::Unknown) {
                    (**eb).clone()
                } else if matches!(eb.as_ref(), LogicTy::Unknown) {
                    (**ea).clone()
                } else {
                    unify_list_elem_tys(ea, eb, allow_unknown)?
                };
                return Ok(LogicTy::Array {
                    elem: Box::new(elem),
                    len: *la,
                });
            }
            // Empty list literal `[]` paired with a non-empty array literal `[x]` produces a `Seq`.
            if *la == 0 && matches!(ea.as_ref(), LogicTy::Unknown) {
                return Ok(LogicTy::Seq(eb.clone()));
            }
            if *lb == 0 && matches!(eb.as_ref(), LogicTy::Unknown) {
                return Ok(LogicTy::Seq(ea.clone()));
            }
            Err(format!("`if` branch type mismatch: `{tt:?}` vs `{et:?}`"))
        }
        (LogicTy::Seq(ea), LogicTy::Array { elem: eb, len: lb })
        | (LogicTy::Array { elem: eb, len: lb }, LogicTy::Seq(ea)) => {
            let elem = if matches!(ea.as_ref(), LogicTy::Unknown) {
                (**eb).clone()
            } else if *lb == 0 && matches!(eb.as_ref(), LogicTy::Unknown) {
                (**ea).clone()
            } else {
                unify_list_elem_tys(ea, eb, allow_unknown)?
            };
            Ok(LogicTy::Seq(Box::new(elem)))
        }
        (LogicTy::Seq(ea), LogicTy::Seq(eb)) => {
            let elem = if matches!(ea.as_ref(), LogicTy::Unknown) {
                (**eb).clone()
            } else if matches!(eb.as_ref(), LogicTy::Unknown) {
                (**ea).clone()
            } else {
                unify_list_elem_tys(ea, eb, allow_unknown)?
            };
            Ok(LogicTy::Seq(Box::new(elem)))
        }
        _ => {
            if !tt.is_eq_compat(et, allow_unknown) {
                return Err(format!("`if` branch type mismatch: `{tt:?}` vs `{et:?}`"));
            }
            if matches!(tt, LogicTy::Unknown) {
                Ok(et.clone())
            } else {
                Ok(tt.clone())
            }
        }
    }
}

/// Distinguishes user name/type errors (which MUST fail verification as `Failed`/`SpecError`)
/// from genuinely unsupported surface constructs (which report `Unsupported`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExprError {
    NameOrType(String),
    Unsupported(String),
}

impl ExprError {
    pub fn message(&self) -> &str {
        match self {
            ExprError::NameOrType(m) | ExprError::Unsupported(m) => m,
        }
    }

    pub fn into_string(self) -> String {
        match self {
            ExprError::NameOrType(m) | ExprError::Unsupported(m) => m,
        }
    }
}

/// Name-resolved, type-checked, capture-free Typed Logic IR lowered from `FormalExpr`
/// before SMT-LIB emission and pre-simplification `D(e)` computation.
#[derive(Clone, Debug)]
pub enum LogicExpr {
    Bool(bool),
    Int(FormalInt),
    Str(String),
    EmptySeq,
    ListLit(Vec<LogicExpr>),
    /// Bound quantifier variable with a globally unique, collision-free SMT symbol.
    BoundVar {
        sym: String,
        ty: LogicTy,
    },
    /// Resolved program/ghost/model SMT term with its resolved logical type.
    Term {
        smt: String,
        ty: LogicTy,
    },
    /// Preserves explicit entry-state boundary for `D(old(e))` computation.
    Old(Box<LogicExpr>),
    /// Checked numeric cast (`e:>T`) whose domain obligation `D(e)` enforces range/finiteness.
    Cast {
        expr: Box<LogicExpr>,
        target_ty: LogicTy,
    },
    /// IEEE float finiteness predicate (`fp.isNormal ∨ fp.isSubnormal ∨ fp.isZero`, i.e. `¬isNaN ∧ ¬isInfinite`).
    FloatIsFinite(Box<LogicExpr>),
    /// IEEE float integrality predicate (`x == roundToIntegral(RTZ, x)`).
    FloatIsIntegral(Box<LogicExpr>),
    Unary {
        op: FormalUnOp,
        expr: Box<LogicExpr>,
        ty: LogicTy,
    },
    Binary {
        op: FormalBinOp,
        lhs: Box<LogicExpr>,
        rhs: Box<LogicExpr>,
        ty: LogicTy,
    },
    If {
        cond: Box<LogicExpr>,
        then_br: Box<LogicExpr>,
        else_br: Box<LogicExpr>,
        ty: LogicTy,
    },
    Quant {
        kind: FormalQuant,
        var_sym: String,
        var_ty: LogicTy,
        body: Box<LogicExpr>,
    },
    SeqLen(Box<LogicExpr>),
    SeqPrefixOf(Box<LogicExpr>, Box<LogicExpr>),
    SeqIndex(Box<LogicExpr>, Box<LogicExpr>),
    SeqSlice {
        base: Box<LogicExpr>,
        start: Box<LogicExpr>,
        end: Option<Box<LogicExpr>>,
    },
    Call {
        callee: String,
        args: Vec<LogicExpr>,
        ty: LogicTy,
    },
    /// Result of inlining a pure program function/method or `#model` call, carrying
    /// its lowered argument expressions AND its path/parameter normal-execution guard
    /// so `domain_of_definition` NEVER treats an inlined call as unconditionally defined!
    InlinedCall {
        args: Vec<LogicExpr>,
        guard: Box<LogicExpr>,
        value: Box<LogicExpr>,
    },
}

fn emit_smt_bitwise_binop(
    op: FormalBinOp,
    l: &str,
    r: &str,
    width: IntWidth,
    pointer_width: u32,
) -> String {
    let bits = width.bit_width(pointer_width).unwrap_or(64);
    let bv_l = format!("((_ int2bv {bits}) {l})");
    let bv_r = format!("((_ int2bv {bits}) {r})");
    let bv_op = match op {
        FormalBinOp::BitAnd => "bvand",
        FormalBinOp::BitOr => "bvor",
        FormalBinOp::BitXor => "bvxor",
        FormalBinOp::Shl => "bvshl",
        FormalBinOp::Shr => {
            if width.is_signed() {
                "bvashr"
            } else {
                "bvlshr"
            }
        }
        _ => unreachable!(),
    };
    let raw_nat = format!("(bv2nat ({bv_op} {bv_l} {bv_r}))");
    if width.is_signed()
        && let Some(ity) = width.to_ir_int_ty()
    {
        smt_wrap_int_for_width(&raw_nat, ity, pointer_width)
    } else {
        raw_nat
    }
}

impl LogicExpr {
    pub fn ty(&self) -> LogicTy {
        match self {
            LogicExpr::Bool(_)
            | LogicExpr::Quant { .. }
            | LogicExpr::SeqPrefixOf(_, _)
            | LogicExpr::FloatIsFinite(_)
            | LogicExpr::FloatIsIntegral(_) => LogicTy::Bool,
            LogicExpr::Int(_) | LogicExpr::SeqLen(_) => LogicTy::Int(IntWidth::MathInt),
            LogicExpr::Str(_) => LogicTy::Str,
            LogicExpr::Old(inner) => inner.ty(),
            LogicExpr::Cast { target_ty, .. } => target_ty.clone(),
            LogicExpr::EmptySeq => LogicTy::Seq(Box::new(LogicTy::Unknown)),
            LogicExpr::ListLit(xs) => LogicTy::Array {
                elem: Box::new(infer_list_lit_elem_ty(xs)),
                len: xs.len() as u64,
            },
            LogicExpr::SeqSlice { base, .. } => match base.ty() {
                LogicTy::Seq(elem) | LogicTy::Array { elem, .. } => LogicTy::Seq(elem),
                _ => LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt))),
            },
            LogicExpr::SeqIndex(base, _) => match base.ty() {
                LogicTy::Seq(elem) | LogicTy::Array { elem, .. } => *elem,
                _ => LogicTy::Int(IntWidth::MathInt),
            },
            LogicExpr::BoundVar { ty, .. }
            | LogicExpr::Term { ty, .. }
            | LogicExpr::Unary { ty, .. }
            | LogicExpr::Binary { ty, .. }
            | LogicExpr::If { ty, .. }
            | LogicExpr::Call { ty, .. } => ty.clone(),
            LogicExpr::InlinedCall { value, .. } => value.ty(),
        }
    }

    /// Emits a sound, capture-free SMT-LIB2 string from a fully resolved & type-checked `LogicExpr`.
    pub fn emit_smt(&self) -> String {
        self.emit_smt_for_width(64)
    }

    /// Emits a sound, capture-free SMT-LIB2 string parameterized by target `pointer_width`.
    pub fn emit_smt_for_width(&self, pointer_width: u32) -> String {
        match self {
            LogicExpr::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            LogicExpr::Int(v) => v.to_smt_str(),
            LogicExpr::Str(s) => format!("\"{}\"", s.replace('"', "\"\"")),
            LogicExpr::EmptySeq => "(as seq.empty (Seq Int))".to_owned(),
            LogicExpr::ListLit(xs) => {
                if xs.is_empty() {
                    "(as seq.empty (Seq Int))".to_owned()
                } else if xs.len() == 1 {
                    format!("(seq.unit {})", xs[0].emit_smt_for_width(pointer_width))
                } else {
                    let parts: Vec<String> = xs
                        .iter()
                        .map(|x| format!("(seq.unit {})", x.emit_smt_for_width(pointer_width)))
                        .collect();
                    format!("(seq.++ {})", parts.join(" "))
                }
            }
            LogicExpr::BoundVar { sym, .. } | LogicExpr::Term { smt: sym, .. } => sym.clone(),
            LogicExpr::Old(inner) => inner.emit_smt_for_width(pointer_width),
            LogicExpr::Cast { expr, target_ty } => {
                let inner = expr.emit_smt_for_width(pointer_width);
                match (expr.ty(), target_ty) {
                    (LogicTy::Float(_), LogicTy::Int(_)) => {
                        format!("(to_int (fp.to_real {inner}))")
                    }
                    (LogicTy::Int(_), LogicTy::Float(FloatWidth::F32)) => {
                        format!("((_ to_fp 8 24) RNE (to_real {inner}))")
                    }
                    (LogicTy::Int(_), LogicTy::Float(FloatWidth::F64)) => {
                        format!("((_ to_fp 11 53) RNE (to_real {inner}))")
                    }
                    (LogicTy::Float(_), LogicTy::Float(FloatWidth::F32)) => {
                        format!("((_ to_fp 8 24) RNE {inner})")
                    }
                    (LogicTy::Float(_), LogicTy::Float(FloatWidth::F64)) => {
                        format!("((_ to_fp 11 53) RNE {inner})")
                    }
                    _ => inner,
                }
            }
            LogicExpr::FloatIsFinite(e) => {
                let inner = e.emit_smt_for_width(pointer_width);
                format!("(and (not (fp.isNaN {inner})) (not (fp.isInfinite {inner})))")
            }
            LogicExpr::FloatIsIntegral(e) => {
                let inner = e.emit_smt_for_width(pointer_width);
                format!("(fp.eq {inner} (fp.roundToIntegral RTZ {inner}))")
            }
            LogicExpr::Unary { op, expr, ty } => {
                let inner = expr.emit_smt_for_width(pointer_width);
                match op {
                    FormalUnOp::Not => format!("(not {inner})"),
                    FormalUnOp::Neg => {
                        if matches!(ty, LogicTy::Float(_)) {
                            format!("(fp.neg {inner})")
                        } else {
                            format!("(- {inner})")
                        }
                    }
                    FormalUnOp::WrappingNeg => {
                        let neg = format!("(- {inner})");
                        if let LogicTy::Int(w) = ty
                            && let Some(ity) = w.to_ir_int_ty()
                        {
                            smt_wrap_int_for_width(&neg, ity, pointer_width)
                        } else {
                            neg
                        }
                    }
                    FormalUnOp::BitNot => {
                        if let LogicTy::Int(w) = ty {
                            let bits = w.bit_width(pointer_width).unwrap_or(64);
                            let raw_nat = format!("(bv2nat (bvnot ((_ int2bv {bits}) {inner})))");
                            if w.is_signed()
                                && let Some(ity) = w.to_ir_int_ty()
                            {
                                smt_wrap_int_for_width(&raw_nat, ity, pointer_width)
                            } else {
                                raw_nat
                            }
                        } else {
                            format!("(- (- {inner}) 1)")
                        }
                    }
                }
            }
            LogicExpr::Binary { op, lhs, rhs, ty } => {
                let l = lhs.emit_smt_for_width(pointer_width);
                let r = rhs.emit_smt_for_width(pointer_width);
                if matches!(lhs.ty(), LogicTy::Float(_)) || matches!(rhs.ty(), LogicTy::Float(_)) {
                    return match op {
                        FormalBinOp::Add => format!("(fp.add RNE {l} {r})"),
                        FormalBinOp::Sub => format!("(fp.sub RNE {l} {r})"),
                        FormalBinOp::Mul => format!("(fp.mul RNE {l} {r})"),
                        FormalBinOp::Div => format!("(fp.div RNE {l} {r})"),
                        FormalBinOp::Mod => crate::numeric_ops::eval_smt_float_fmod_const(&l, &r)
                            .unwrap_or_else(|| "__unsupported_float_fmod".to_owned()),
                        FormalBinOp::Eq => format!("(fp.eq {l} {r})"),
                        FormalBinOp::Ne => format!("(not (fp.eq {l} {r}))"),
                        FormalBinOp::Lt => format!("(fp.lt {l} {r})"),
                        FormalBinOp::Le => format!("(fp.leq {l} {r})"),
                        FormalBinOp::Gt => format!("(fp.gt {l} {r})"),
                        FormalBinOp::Ge => format!("(fp.geq {l} {r})"),
                        _ => format!("(= {l} {r})"),
                    };
                }
                match op {
                    FormalBinOp::Add => format!("(+ {l} {r})"),
                    FormalBinOp::Sub => format!("(- {l} {r})"),
                    FormalBinOp::Mul => format!("(* {l} {r})"),
                    FormalBinOp::Div => smt_trunc_div(&l, &r),
                    FormalBinOp::Mod => smt_trunc_rem(&l, &r),
                    FormalBinOp::WrappingAdd => {
                        let raw = format!("(+ {l} {r})");
                        if let LogicTy::Int(w) = ty
                            && let Some(ity) = w.to_ir_int_ty()
                        {
                            smt_wrap_int_for_width(&raw, ity, pointer_width)
                        } else {
                            raw
                        }
                    }
                    FormalBinOp::WrappingSub => {
                        let raw = format!("(- {l} {r})");
                        if let LogicTy::Int(w) = ty
                            && let Some(ity) = w.to_ir_int_ty()
                        {
                            smt_wrap_int_for_width(&raw, ity, pointer_width)
                        } else {
                            raw
                        }
                    }
                    FormalBinOp::WrappingMul => {
                        let raw = format!("(* {l} {r})");
                        if let LogicTy::Int(w) = ty
                            && let Some(ity) = w.to_ir_int_ty()
                        {
                            smt_wrap_int_for_width(&raw, ity, pointer_width)
                        } else {
                            raw
                        }
                    }
                    FormalBinOp::BitAnd
                    | FormalBinOp::BitOr
                    | FormalBinOp::BitXor
                    | FormalBinOp::Shl
                    | FormalBinOp::Shr => {
                        let width = match ty {
                            LogicTy::Int(w) if w.is_machine() => *w,
                            _ => IntWidth::U64,
                        };
                        emit_smt_bitwise_binop(*op, &l, &r, width, pointer_width)
                    }
                    FormalBinOp::Concat => format!("(seq.++ {l} {r})"),
                    FormalBinOp::Eq | FormalBinOp::Iff => format!("(= {l} {r})"),
                    FormalBinOp::Ne => format!("(not (= {l} {r}))"),
                    FormalBinOp::Lt => format!("(< {l} {r})"),
                    FormalBinOp::Le => format!("(<= {l} {r})"),
                    FormalBinOp::Gt => format!("(> {l} {r})"),
                    FormalBinOp::Ge => format!("(>= {l} {r})"),
                    FormalBinOp::And => format!("(and {l} {r})"),
                    FormalBinOp::Or => format!("(or {l} {r})"),
                    FormalBinOp::Implies => format!("(=> {l} {r})"),
                }
            }
            LogicExpr::If {
                cond,
                then_br,
                else_br,
                ..
            } => format!(
                "(ite {} {} {})",
                cond.emit_smt_for_width(pointer_width),
                then_br.emit_smt_for_width(pointer_width),
                else_br.emit_smt_for_width(pointer_width)
            ),
            LogicExpr::Quant {
                kind,
                var_sym,
                var_ty,
                body,
            } => {
                let q = match kind {
                    FormalQuant::Forall => "forall",
                    FormalQuant::Exists => "exists",
                };
                let sort = var_ty.smt_sort();
                let b = body.emit_smt_for_width(pointer_width);
                if let Some(guard) = var_ty.range_guard_for_width(var_sym, pointer_width) {
                    let guarded = match kind {
                        FormalQuant::Forall => format!("(=> {guard} {b})"),
                        FormalQuant::Exists => format!("(and {guard} {b})"),
                    };
                    format!("({q} (({var_sym} Int)) {guarded})")
                } else {
                    format!("({q} (({var_sym} {sort})) {b})")
                }
            }
            LogicExpr::SeqLen(e) => match e.ty() {
                LogicTy::Array { len, .. } => len.to_string(),
                _ => format!("(seq.len {})", e.emit_smt_for_width(pointer_width)),
            },
            LogicExpr::SeqPrefixOf(a, b) => {
                format!(
                    "(seq.prefixof {} {})",
                    a.emit_smt_for_width(pointer_width),
                    b.emit_smt_for_width(pointer_width)
                )
            }
            LogicExpr::SeqIndex(base, idx) => {
                format!(
                    "(seq.nth {} {})",
                    base.emit_smt_for_width(pointer_width),
                    idx.emit_smt_for_width(pointer_width)
                )
            }
            LogicExpr::SeqSlice { base, start, end } => {
                let b = base.emit_smt_for_width(pointer_width);
                let s = start.emit_smt_for_width(pointer_width);
                let len = match end {
                    Some(e) => format!("(- {} {s})", e.emit_smt_for_width(pointer_width)),
                    None => match base.ty() {
                        LogicTy::Array { len, .. } => format!("(- {len} {s})"),
                        _ => format!("(- (seq.len {b}) {s})"),
                    },
                };
                format!("(seq.extract {b} {s} {len})")
            }
            LogicExpr::Call { callee, args, .. } => {
                let uf = isolated_uf_sym(callee, args.len());
                if args.is_empty() {
                    uf
                } else {
                    let rendered: Vec<String> = args
                        .iter()
                        .map(|a| a.emit_smt_for_width(pointer_width))
                        .collect();
                    format!("({uf} {})", rendered.join(" "))
                }
            }
            LogicExpr::InlinedCall { value, .. } => value.emit_smt_for_width(pointer_width),
        }
    }
}

fn strip_outer_delim(s: &str, open: u8, close: u8) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != open || bytes[bytes.len() - 1] != close {
        return None;
    }
    let mut paren = 0usize;
    let mut brack = 0usize;
    let mut angle = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => brack += 1,
            b']' => brack = brack.saturating_sub(1),
            b'<' => angle += 1,
            b'>' => angle = angle.saturating_sub(1),
            _ => {}
        }
        if idx + 1 < bytes.len() && paren == 0 && brack == 0 && angle == 0 {
            return None;
        }
    }
    if paren == 0 && brack == 0 && angle == 0 {
        Some(&s[1..s.len() - 1])
    } else {
        None
    }
}

fn find_top_level_char(s: &str, target: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut brack = 0usize;
    let mut angle = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if paren == 0 && brack == 0 && angle == 0 && b == target {
            return Some(idx);
        }
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => brack += 1,
            b']' => brack = brack.saturating_sub(1),
            b'<' => angle += 1,
            b'>' => angle = angle.saturating_sub(1),
            _ => {}
        }
    }
    None
}

fn split_top_level(s: &str, sep: u8) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut brack = 0usize;
    let mut angle = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if paren == 0 && brack == 0 && angle == 0 && b == sep {
            parts.push(s[start..idx].trim());
            start = idx + 1;
            continue;
        }
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => brack += 1,
            b']' => brack = brack.saturating_sub(1),
            b'<' => angle += 1,
            b'>' => angle = angle.saturating_sub(1),
            _ => {}
        }
    }
    parts.push(s[start..].trim());
    parts
}

fn strip_top_level_borrow_suffix(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut brack = 0usize;
    let mut angle = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if paren == 0 && brack == 0 && angle == 0 && (b == b'^' || b == b'~' || b == b'@') {
            return s[..idx].trim();
        }
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => brack += 1,
            b']' => brack = brack.saturating_sub(1),
            b'<' => angle += 1,
            b'>' => angle = angle.saturating_sub(1),
            _ => {}
        }
    }
    s.trim()
}

/// Strictly resolves a surface formal type string against built-in types, optional generic
/// parameters / `Self`, and module ADTs. Rejects unknown/unlisted or ambiguous types — NEVER
/// silently degrades to `Int`.
pub(crate) fn resolve_formal_ty_with_generics(
    ty: &str,
    generics: &[String],
    self_ty: Option<&str>,
    ir: Option<&IrModule>,
) -> Result<LogicTy, String> {
    let raw = ty.trim();
    if raw.is_empty() {
        return Err("missing type annotation".to_owned());
    }
    // Error union `OkTy!ErrTy` at top level.
    if let Some(bang_idx) = find_top_level_char(raw, b'!') {
        let ok_s = raw[..bang_idx].trim();
        let err_s = raw[bang_idx + 1..].trim();
        if !ok_s.is_empty() && !err_s.is_empty() {
            let ok = resolve_formal_ty_with_generics(ok_s, generics, self_ty, ir)?;
            let err = resolve_formal_ty_with_generics(err_s, generics, self_ty, ir)?;
            return Ok(LogicTy::ErrorUnion {
                ok: Box::new(ok),
                err: Box::new(err),
            });
        }
    }
    // Strip top-level trailing borrow/scope annotations (`T^`, `T~`, `T^a`, `T@s`).
    let t = strip_top_level_borrow_suffix(raw);
    if t.is_empty() {
        return Err(format!("unknown formal type `{ty}`"));
    }
    // Option shorthand `T?` when `Option` ADT exists in IR (or canonical `Option<T>`).
    if let Some(inner_opt) = t.strip_suffix('?') {
        let inner_ty = resolve_formal_ty_with_generics(inner_opt, generics, self_ty, ir)?;
        let opt_name = ir
            .and_then(|ir_mod| {
                (0..ir_mod.tys.adt_count())
                    .map(|idx| ir_mod.tys.adt(zil_ir::body::AdtId(idx as u32)))
                    .find(|a| a.name == "Option" || callee_short_name(&a.name) == "Option")
                    .map(|a| a.name.clone())
            })
            .unwrap_or_else(|| "Option".to_owned());
        return Ok(LogicTy::Adt {
            name: opt_name,
            type_args: vec![inner_ty],
        });
    }
    if t == "Self" {
        if let Some(target) = self_ty {
            if target == "Self" {
                return Ok(LogicTy::Adt {
                    name: "Self".to_owned(),
                    type_args: Vec::new(),
                });
            }
            return resolve_formal_ty_with_generics(target, generics, None, ir).or_else(|_| {
                Ok(LogicTy::Adt {
                    name: target.to_owned(),
                    type_args: Vec::new(),
                })
            });
        }
        return Ok(LogicTy::Adt {
            name: "Self".to_owned(),
            type_args: Vec::new(),
        });
    }
    if generics.iter().any(|g| g == t) {
        return Ok(LogicTy::Adt {
            name: t.to_owned(),
            type_args: Vec::new(),
        });
    }
    match t {
        "bool" | "Bool" => return Ok(LogicTy::Bool),
        "u8" => return Ok(LogicTy::Int(IntWidth::U8)),
        "i8" => return Ok(LogicTy::Int(IntWidth::I8)),
        "u16" => return Ok(LogicTy::Int(IntWidth::U16)),
        "i16" => return Ok(LogicTy::Int(IntWidth::I16)),
        "u32" => return Ok(LogicTy::Int(IntWidth::U32)),
        "i32" => return Ok(LogicTy::Int(IntWidth::I32)),
        "u64" => return Ok(LogicTy::Int(IntWidth::U64)),
        "i64" => return Ok(LogicTy::Int(IntWidth::I64)),
        "usize" => return Ok(LogicTy::Int(IntWidth::Usize)),
        "isize" => return Ok(LogicTy::Int(IntWidth::Isize)),
        "int" | "Int" => return Ok(LogicTy::Int(IntWidth::MathInt)),
        "f32" => return Ok(LogicTy::Float(FloatWidth::F32)),
        "f64" => return Ok(LogicTy::Float(FloatWidth::F64)),
        "String" | "str" => return Ok(LogicTy::Str),
        "()" | "unit" => return Ok(LogicTy::Unit),
        _ => {}
    }
    // Tuple `(T1, T2, ...)` or parenthesized `(T)`.
    if let Some(inner) = strip_outer_delim(t, b'(', b')') {
        let trimmed_inner = inner.trim();
        if trimmed_inner.is_empty() {
            return Ok(LogicTy::Unit);
        }
        let parts = split_top_level(trimmed_inner, b',');
        if parts.len() == 1 && !trimmed_inner.ends_with(',') {
            return resolve_formal_ty_with_generics(parts[0], generics, self_ty, ir);
        }
        let mut elems = Vec::with_capacity(parts.len());
        for p in parts {
            if p.is_empty() {
                continue;
            }
            elems.push(resolve_formal_ty_with_generics(p, generics, self_ty, ir)?);
        }
        return Ok(LogicTy::Tuple(elems));
    }
    // Array `[T; N]` or slice `[T]`.
    if let Some(inner) = strip_outer_delim(t, b'[', b']') {
        if let Some(semi_idx) = find_top_level_char(inner, b';') {
            let elem_s = inner[..semi_idx].trim();
            let len_s = inner[semi_idx + 1..].trim();
            let elem_ty = resolve_formal_ty_with_generics(elem_s, generics, self_ty, ir)?;
            let len = len_s
                .parse::<u64>()
                .map_err(|_| format!("invalid array length `{len_s}` in formal type `{ty}`"))?;
            return Ok(LogicTy::Array {
                elem: Box::new(elem_ty),
                len,
            });
        }
        let inner_ty = resolve_formal_ty_with_generics(inner, generics, self_ty, ir)?;
        return Ok(LogicTy::Seq(Box::new(inner_ty)));
    }
    // Generic application `Base<A, B, ...>` (including `Seq<T>`, `Vec<T>`, and generic ADTs).
    if let Some(lt_idx) = find_top_level_char(t, b'<')
        && t.ends_with('>')
        && strip_outer_delim(&t[lt_idx..], b'<', b'>').is_some()
    {
        let base_name = t[..lt_idx].trim();
        let arg_inner = &t[lt_idx + 1..t.len() - 1];
        let raw_args = split_top_level(arg_inner, b',');
        let mut type_args = Vec::new();
        for a in raw_args {
            let trimmed_a = a.trim();
            if trimmed_a.is_empty() || trimmed_a.starts_with('@') {
                // Skip region arguments (`@s`, `@a`).
                continue;
            }
            type_args.push(resolve_formal_ty_with_generics(
                trimmed_a, generics, self_ty, ir,
            )?);
        }
        if matches!(base_name, "Seq" | "Vec") {
            if type_args.len() != 1 {
                return Err(format!(
                    "`{base_name}` expects 1 type argument, got {} in `{ty}`",
                    type_args.len()
                ));
            }
            return Ok(LogicTy::Seq(Box::new(type_args.remove(0))));
        }
        if let Some(ir_mod) = ir {
            let adt_def = resolve_ir_adt_name(ir_mod, base_name, ty)?;
            if adt_def.type_params as usize != type_args.len() {
                return Err(format!(
                    "type `{}` expects {} type argument(s), got {} in `{ty}`",
                    adt_def.name,
                    adt_def.type_params,
                    type_args.len()
                ));
            }
            return Ok(LogicTy::Adt {
                name: adt_def.name.clone(),
                type_args,
            });
        }
        return Err(format!("unknown formal type `{ty}`"));
    }
    if let Some(ir_mod) = ir {
        let adt_def = resolve_ir_adt_name(ir_mod, t, ty)?;
        if adt_def.type_params > 0 {
            return Err(format!(
                "generic type `{}` requires {} type argument(s) in `{ty}`",
                adt_def.name, adt_def.type_params
            ));
        }
        return Ok(LogicTy::Adt {
            name: adt_def.name.clone(),
            type_args: Vec::new(),
        });
    }
    Err(format!("unknown formal type `{ty}`"))
}

fn resolve_ir_adt_name<'a>(
    ir_mod: &'a IrModule,
    name: &str,
    full_ty: &str,
) -> Result<&'a zil_ir::body::AdtDef, String> {
    let exact: Vec<&zil_ir::body::AdtDef> = (0..ir_mod.tys.adt_count())
        .map(|idx| ir_mod.tys.adt(zil_ir::body::AdtId(idx as u32)))
        .filter(|a| a.name == name)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    if exact.len() > 1 {
        return Err(format!("ambiguous formal type `{full_ty}`"));
    }
    // If `name` is module-qualified (contains `.` or `::`), ONLY allow an exact suffix match
    // on the full qualified path — NEVER fall back to stripping the module qualifier!
    let is_qualified = name.contains('.') || name.contains("::");
    let matches: Vec<&zil_ir::body::AdtDef> = if is_qualified {
        let dot_suffix = format!(".{name}");
        let colon_suffix = format!("::{name}");
        (0..ir_mod.tys.adt_count())
            .map(|idx| ir_mod.tys.adt(zil_ir::body::AdtId(idx as u32)))
            .filter(|a| a.name.ends_with(&dot_suffix) || a.name.ends_with(&colon_suffix))
            .collect()
    } else {
        (0..ir_mod.tys.adt_count())
            .map(|idx| ir_mod.tys.adt(zil_ir::body::AdtId(idx as u32)))
            .filter(|a| callee_short_name(&a.name) == name)
            .collect()
    };
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(format!("unknown formal type `{full_ty}`")),
        _ => {
            let names: Vec<&str> = matches.iter().map(|a| a.name.as_str()).collect();
            Err(format!(
                "ambiguous formal type `{full_ty}` matches multiple ADTs: {}",
                names.join(", ")
            ))
        }
    }
}

/// Strictly resolves a surface formal type string against built-in types and module ADTs.
/// Rejects any unknown/unlisted type (e.g., `UnlistedType`) — NEVER silently degrades to `Int`.
pub fn resolve_formal_ty(ty: &str, ir: Option<&IrModule>) -> Result<LogicTy, String> {
    resolve_formal_ty_with_generics(ty, &[], None, ir)
}

/// Converts a Body-IR `TyId` to its exact `LogicTy`, preserving arrays, slices/Vec, tuples,
/// nominal ADTs with concrete generic type arguments, error unions, function pointers, and
/// distinct opaque types.
pub(crate) fn logic_ty_from_ir(ir: &IrModule, ty: TyId) -> LogicTy {
    logic_ty_from_ir_with_subst(ir, ty, &[])
}

pub(crate) fn logic_ty_from_ir_with_subst(
    ir: &IrModule,
    mut ty: TyId,
    subst: &[LogicTy],
) -> LogicTy {
    for _ in 0..8 {
        match ir.tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Bool) => return LogicTy::Bool,
            Some(TyKind::Never) => return LogicTy::Opaque("never".to_owned()),
            Some(TyKind::Int(ity)) => {
                let w = match ity {
                    IntTy::U8 => IntWidth::U8,
                    IntTy::I8 => IntWidth::I8,
                    IntTy::U16 => IntWidth::U16,
                    IntTy::I16 => IntWidth::I16,
                    IntTy::U32 => IntWidth::U32,
                    IntTy::I32 => IntWidth::I32,
                    IntTy::U64 => IntWidth::U64,
                    IntTy::I64 => IntWidth::I64,
                    IntTy::Usize => IntWidth::Usize,
                    IntTy::Isize => IntWidth::Isize,
                };
                return LogicTy::Int(w);
            }
            Some(TyKind::Float(fty)) => {
                let fw = match fty {
                    FloatTy::F32 => FloatWidth::F32,
                    FloatTy::F64 => FloatWidth::F64,
                };
                return LogicTy::Float(fw);
            }
            Some(TyKind::Array { element, length }) => {
                return LogicTy::Array {
                    elem: Box::new(logic_ty_from_ir_with_subst(ir, *element, subst)),
                    len: u64::from(*length),
                };
            }
            Some(TyKind::Opaque(OpaqueTy::Vec { element }) | TyKind::Slice(element)) => {
                return LogicTy::Seq(Box::new(logic_ty_from_ir_with_subst(ir, *element, subst)));
            }
            Some(TyKind::Adt { adt, args }) => {
                let name = ir.tys.adt(*adt).name.clone();
                let type_args = ir
                    .tys
                    .get_args(*args)
                    .map(|ga| {
                        ga.tys
                            .iter()
                            .map(|t| logic_ty_from_ir_with_subst(ir, *t, subst))
                            .collect()
                    })
                    .unwrap_or_default();
                return LogicTy::Adt { name, type_args };
            }
            Some(TyKind::Tuple(elems)) => {
                return LogicTy::Tuple(
                    elems
                        .iter()
                        .map(|t| logic_ty_from_ir_with_subst(ir, *t, subst))
                        .collect(),
                );
            }
            Some(TyKind::ErrorUnion { ok, err }) => {
                return LogicTy::ErrorUnion {
                    ok: Box::new(logic_ty_from_ir_with_subst(ir, *ok, subst)),
                    err: Box::new(logic_ty_from_ir_with_subst(ir, *err, subst)),
                };
            }
            Some(TyKind::FnPtr { params, result }) => {
                return LogicTy::FnPtr {
                    params: params
                        .iter()
                        .map(|t| logic_ty_from_ir_with_subst(ir, *t, subst))
                        .collect(),
                    result: Box::new(logic_ty_from_ir_with_subst(ir, *result, subst)),
                };
            }
            Some(TyKind::Closure { def, args }) => {
                let arg_str: Vec<String> = ir
                    .tys
                    .get_args(*args)
                    .map(|ga| {
                        ga.tys
                            .iter()
                            .map(|t| format!("{:?}", logic_ty_from_ir_with_subst(ir, *t, subst)))
                            .collect()
                    })
                    .unwrap_or_default();
                return LogicTy::Opaque(format!("closure:{}:[{}]", def.0, arg_str.join(",")));
            }
            Some(TyKind::Dyn { def, .. }) => {
                return LogicTy::Opaque(format!("dyn:{}", def.0));
            }
            Some(TyKind::BoxDyn { def, context, .. }) => {
                let ctx_s = context
                    .map(|c| format!("{:?}", logic_ty_from_ir_with_subst(ir, c, subst)))
                    .unwrap_or_default();
                return LogicTy::Opaque(format!("box_dyn:{}:{ctx_s}", def.0));
            }
            Some(TyKind::Param(idx)) => {
                if let Some(sub) = subst.get(*idx as usize) {
                    return sub.clone();
                }
                return LogicTy::Opaque(format!("param:{idx}"));
            }
            Some(TyKind::Opaque(op)) => {
                let desc = match op {
                    OpaqueTy::Mutex { payload } => format!(
                        "Mutex<{:?}>",
                        logic_ty_from_ir_with_subst(ir, *payload, subst)
                    ),
                    OpaqueTy::MutexGuard { payload, .. } => format!(
                        "MutexGuard<{:?}>",
                        logic_ty_from_ir_with_subst(ir, *payload, subst)
                    ),
                    OpaqueTy::ForeignHandle => "ForeignHandle".to_owned(),
                    OpaqueTy::CWideString => "CWideString".to_owned(),
                    OpaqueTy::CVoid => "CVoid".to_owned(),
                    OpaqueTy::ForeignCallback { params, result } => {
                        let ps: Vec<String> = params
                            .iter()
                            .map(|t| format!("{:?}", logic_ty_from_ir_with_subst(ir, *t, subst)))
                            .collect();
                        let r = logic_ty_from_ir_with_subst(ir, *result, subst);
                        format!("ForeignCallback({})->{:?}", ps.join(","), r)
                    }
                    OpaqueTy::SyncCell(k) => format!("SyncCell<{k:?}>"),
                    OpaqueTy::ScopeArena { addr } => format!("ScopeArena<{addr:?}>"),
                    OpaqueTy::Pool { element } => format!(
                        "Pool<{:?}>",
                        logic_ty_from_ir_with_subst(ir, *element, subst)
                    ),
                    OpaqueTy::PoolKey { .. } => "PoolKey".to_owned(),
                    OpaqueTy::Cell { inner } => {
                        format!("Cell<{:?}>", logic_ty_from_ir_with_subst(ir, *inner, subst))
                    }
                    OpaqueTy::Vec { element } => {
                        return LogicTy::Seq(Box::new(logic_ty_from_ir_with_subst(
                            ir, *element, subst,
                        )));
                    }
                    OpaqueTy::VecIntoIter { element } => format!(
                        "VecIntoIter<{:?}>",
                        logic_ty_from_ir_with_subst(ir, *element, subst)
                    ),
                    OpaqueTy::AsyncTaskScope { .. } => "AsyncTaskScope".to_owned(),
                    OpaqueTy::AsyncTask { result, .. } => format!(
                        "AsyncTask<{:?}>",
                        logic_ty_from_ir_with_subst(ir, *result, subst)
                    ),
                    OpaqueTy::AsyncTaskGroup => "AsyncTaskGroup".to_owned(),
                    OpaqueTy::AsyncTaskReservation { result, .. } => format!(
                        "AsyncTaskReservation<{:?}>",
                        logic_ty_from_ir_with_subst(ir, *result, subst)
                    ),
                    OpaqueTy::SerialExec => "SerialExec".to_owned(),
                };
                return LogicTy::Opaque(desc);
            }
            Some(TyKind::Unit) => return LogicTy::Unit,
            None => return LogicTy::Unknown,
        }
    }
    LogicTy::Unknown
}

fn split_smt_top_args(inner: &str) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let mut args = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        if bytes[i] == b'(' {
            let mut depth = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'(' {
                    depth += 1;
                } else if bytes[i] == b')' {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
        } else {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b')' {
                i += 1;
            }
        }
        args.push(&inner[start..i]);
    }
    args
}

fn infer_smt_term_ty(smt: &str, declared: &BTreeMap<String, String>, env: &SymEnv) -> LogicTy {
    let s = smt.trim();
    if let Some(rest) = s.strip_prefix("(ite ").and_then(|r| r.strip_suffix(')')) {
        let args = split_smt_top_args(rest);
        if args.len() == 3 {
            let t_ty = infer_smt_term_ty(args[1], declared, env);
            if !matches!(t_ty, LogicTy::Unknown) {
                return t_ty;
            }
            return infer_smt_term_ty(args[2], declared, env);
        }
    }
    if s == "true"
        || s == "false"
        || s.starts_with("(not ")
        || s.starts_with("(and ")
        || s.starts_with("(or ")
        || s.starts_with("(=> ")
        || s.starts_with("(= ")
        || s.starts_with("(< ")
        || s.starts_with("(<= ")
        || s.starts_with("(> ")
        || s.starts_with("(>= ")
        || s.starts_with("(seq.prefixof ")
        || s.starts_with("(forall ")
        || s.starts_with("(exists ")
        || s.starts_with("(fp.eq ")
        || s.starts_with("(fp.lt ")
        || s.starts_with("(fp.leq ")
        || s.starts_with("(fp.gt ")
        || s.starts_with("(fp.geq ")
        || s.starts_with("(fp.isNaN ")
        || s.starts_with("(fp.isInfinite ")
    {
        return LogicTy::Bool;
    }
    if s.starts_with("(as seq.empty")
        || s.starts_with("(seq.++ ")
        || s.starts_with("(seq.unit ")
        || s.starts_with("(seq.extract ")
        || s.starts_with("mseq_")
    {
        return LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt)));
    }
    if s.starts_with("(+ ")
        || s.starts_with("(- ")
        || s.starts_with("(* ")
        || s.starts_with("(div ")
        || s.starts_with("(mod ")
        || s.starts_with("(seq.len ")
        || s.starts_with("(seq.nth ")
        || s.chars().all(|c| c.is_ascii_digit())
    {
        return LogicTy::Int(IntWidth::MathInt);
    }
    if let Some(sort) = declared.get(s).or_else(|| env.declared.get(s)) {
        return match sort.as_str() {
            "Bool" => LogicTy::Bool,
            "(Seq Int)" => LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt))),
            "String" => LogicTy::Str,
            "Float32" | "(_ FloatingPoint 8 24)" => LogicTy::Float(FloatWidth::F32),
            "Float64" | "(_ FloatingPoint 11 53)" => LogicTy::Float(FloatWidth::F64),
            _ => LogicTy::Int(IntWidth::MathInt),
        };
    }
    LogicTy::Unknown
}

/// Maps a ZIL surface formal type name to its SMT-LIB sort (compat helper for standalone tools).
pub fn smt_sort_for_formal_ty(ty: &str) -> &'static str {
    resolve_formal_ty(ty, None)
        .map(|lt| lt.smt_sort())
        .unwrap_or("Int")
}

/// Returns the exact SMT-LIB range predicate for a machine integer type name (`u8`..`isize`)
/// at the requested `pointer_width` (32 or 64).
pub fn int_type_range_guard_for_width(ty: &str, var: &str, pointer_width: u32) -> Option<String> {
    resolve_formal_ty(ty, None)
        .ok()
        .and_then(|lt| lt.range_guard_for_width(var, pointer_width))
}

/// Returns the exact SMT-LIB range predicate for a machine integer type name (`u8`..`isize`).
/// Unbounded mathematical `int`/`Int`, `bool`, and `Seq<...>` return `None`.
pub fn int_type_range_guard(ty: &str, var: &str) -> Option<String> {
    int_type_range_guard_for_width(ty, var, 64)
}

pub fn sanitize_smt_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() { "_".to_owned() } else { out }
}

pub(crate) fn find_adt_field_idx(ir: &IrModule, ty: TyId, field_name: &str) -> Option<FieldIdx> {
    let adt_id = peel_adt_id(&ir.tys, ty)?;
    let adt = ir.tys.adt(adt_id);
    for v in &adt.variants {
        for (fi, f) in v.fields.iter().enumerate() {
            if f.name == field_name {
                return Some(FieldIdx(fi as u32));
            }
        }
    }
    None
}

pub(crate) fn field_name_for_adt_idx(ir: &IrModule, ty: TyId, fi: FieldIdx) -> Option<String> {
    let adt_id = peel_adt_id(&ir.tys, ty)?;
    let adt = ir.tys.adt(adt_id);
    adt.variants
        .first()
        .and_then(|v| v.fields.get(fi.0 as usize))
        .map(|f| f.name.clone())
}

pub(crate) fn field_ty_for_adt_idx(ir: &IrModule, mut ty: TyId, fi: FieldIdx) -> Option<TyId> {
    for _ in 0..8 {
        match ir.tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Adt { adt, args }) => {
                let f_ty = ir
                    .tys
                    .adt(*adt)
                    .variants
                    .first()
                    .and_then(|v| v.fields.get(fi.0 as usize))
                    .map(|f| f.ty)?;
                return Some(ir.tys.subst_lookup(f_ty, *args).unwrap_or(f_ty));
            }
            _ => return None,
        }
    }
    None
}

pub(crate) fn param_local_by_name(func: &Function, name: &str) -> Option<Local> {
    for (i, l) in func
        .body
        .locals
        .iter()
        .take(func.body.param_count as usize)
        .enumerate()
    {
        if l.name.as_deref() == Some(name) {
            return Some(Local::from_index(i));
        }
    }
    None
}

/// Resolves a `#spec` path expression (`catalog.items.seq()`, `stats.stops`, `records.seq()`)
/// into its exact Body-IR slot `(param_local, optional_field_idx)`.
pub(crate) fn resolve_vec_source_slot(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
) -> Option<(Local, Option<FieldIdx>)> {
    match expr {
        FormalExpr::Old(inner) | FormalExpr::Deref(inner) => {
            resolve_vec_source_slot(inner, func, ir)
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } if args.is_empty() && (method == "seq" || method == "view") => {
            resolve_vec_source_slot(receiver, func, ir)
        }
        FormalExpr::Ident(name) => param_local_by_name(func, name).map(|l| (l, None)),
        FormalExpr::Field { base, name } => {
            if let Some((ploc, None)) = resolve_vec_source_slot(base, func, ir) {
                let pty = func.body.locals[ploc.index()].ty;
                if let Some(fi) = find_adt_field_idx(ir, pty, name) {
                    return Some((ploc, Some(fi)));
                }
            }
            None
        }
        _ => None,
    }
}

/// Collects EVERY distinct `contribution(obj.field)` target inside `expr` (R7: never collapses
/// multiple fields onto a single delta!).
pub(crate) fn collect_all_contribution_targets(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
    out: &mut BTreeSet<(Local, FieldIdx)>,
) {
    match expr {
        FormalExpr::Contribution(inner) => {
            if let Some((loc, Some(fi))) = resolve_vec_source_slot(inner, func, ir) {
                out.insert((loc, fi));
            }
        }
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => {
            collect_all_contribution_targets(lhs, func, ir, out);
            collect_all_contribution_targets(rhs, func, ir, out);
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Quant { body: expr, .. }
        | FormalExpr::Lambda { body: expr, .. } => {
            collect_all_contribution_targets(expr, func, ir, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_all_contribution_targets(cond, func, ir, out);
            collect_all_contribution_targets(then_br, func, ir, out);
            collect_all_contribution_targets(else_br, func, ir, out);
        }
        FormalExpr::ListLit(xs) | FormalExpr::Call { args: xs, .. } => {
            for x in xs {
                collect_all_contribution_targets(x, func, ir, out);
            }
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_all_contribution_targets(receiver, func, ir, out);
            for a in args {
                collect_all_contribution_targets(a, func, ir, out);
            }
        }
        FormalExpr::Slice { base, start, end } => {
            collect_all_contribution_targets(base, func, ir, out);
            if let Some(s) = start {
                collect_all_contribution_targets(s, func, ir, out);
            }
            if let Some(e) = end {
                collect_all_contribution_targets(e, func, ir, out);
            }
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => {}
    }
}

pub(crate) fn expr_has_contribution(expr: &FormalExpr) -> bool {
    match expr {
        FormalExpr::Contribution(_) => true,
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => expr_has_contribution(lhs) || expr_has_contribution(rhs),
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Quant { body: expr, .. }
        | FormalExpr::Lambda { body: expr, .. } => expr_has_contribution(expr),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            expr_has_contribution(cond)
                || expr_has_contribution(then_br)
                || expr_has_contribution(else_br)
        }
        FormalExpr::ListLit(xs) | FormalExpr::Call { args: xs, .. } => {
            xs.iter().any(expr_has_contribution)
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            expr_has_contribution(receiver) || args.iter().any(expr_has_contribution)
        }
        FormalExpr::Slice { base, start, end } => {
            expr_has_contribution(base)
                || start.as_deref().is_some_and(expr_has_contribution)
                || end.as_deref().is_some_and(expr_has_contribution)
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => false,
    }
}

/// Extracts an exact compile-time integer constant from a literal or negated literal.
fn extract_const_int(expr: &LogicExpr) -> Option<FormalInt> {
    match expr {
        LogicExpr::Int(v) => Some(v.clone()),
        LogicExpr::Unary {
            op: FormalUnOp::Neg,
            expr: inner,
            ..
        } => extract_const_int(inner).map(|v| v.negate()),
        _ => None,
    }
}

/// Strictly resolves the concrete machine integer width for wrapping/bitwise binary
/// operators per Appendix §3.2:
/// - Both operands concrete machine int -> widths must match.
/// - One concrete machine int + one integer literal -> literal must fit in target width.
/// - Pure mathematical `ℤ` (`MathInt`) -> NEVER guesses width (fail-closed `NameOrType`).
fn resolve_machine_binop_width(
    op: FormalBinOp,
    lhs: &LogicExpr,
    rhs: &LogicExpr,
    pointer_width: u32,
) -> Result<IntWidth, ExprError> {
    let lt = lhs.ty();
    let rt = rhs.ty();
    match (&lt, &rt) {
        (LogicTy::Int(lw), LogicTy::Int(rw)) if lw.is_machine() && rw.is_machine() => {
            if lw == rw {
                Ok(*lw)
            } else {
                Err(ExprError::NameOrType(format!(
                    "type mismatch in machine operator `{op:?}`: `{lw:?}` vs `{rw:?}`"
                )))
            }
        }
        (LogicTy::Int(lw), LogicTy::Int(IntWidth::MathInt)) if lw.is_machine() => {
            if let Some(lit) = extract_const_int(rhs)
                && let Some((lo, hi)) = lw.bounds(pointer_width)
            {
                if lit.in_range(&lo, &hi) {
                    Ok(*lw)
                } else {
                    Err(ExprError::NameOrType(format!(
                        "integer literal `{lit}` is out of range for `{lw:?}` in `{op:?}`"
                    )))
                }
            } else {
                Err(ExprError::NameOrType(format!(
                    "operator `{op:?}` requires a concrete machine integer operand (cast pure `int` explicitly)"
                )))
            }
        }
        (LogicTy::Int(IntWidth::MathInt), LogicTy::Int(rw)) if rw.is_machine() => {
            if let Some(lit) = extract_const_int(lhs)
                && let Some((lo, hi)) = rw.bounds(pointer_width)
            {
                if lit.in_range(&lo, &hi) {
                    Ok(*rw)
                } else {
                    Err(ExprError::NameOrType(format!(
                        "integer literal `{lit}` is out of range for `{rw:?}` in `{op:?}`"
                    )))
                }
            } else {
                Err(ExprError::NameOrType(format!(
                    "operator `{op:?}` requires a concrete machine integer operand (cast pure `int` explicitly)"
                )))
            }
        }
        (LogicTy::Int(IntWidth::MathInt), LogicTy::Int(IntWidth::MathInt)) => {
            Err(ExprError::NameOrType(format!(
                "machine operator `{op:?}` cannot infer bit-width from pure mathematical `int`; use a concrete machine integer or explicit cast"
            )))
        }
        _ => Err(ExprError::NameOrType(format!(
            "type mismatch in machine operator `{op:?}`: `{lt:?}` vs `{rt:?}`"
        ))),
    }
}

/// Computes a bijective, collision-free SMT symbol for an uninterpreted function call
/// `(callee, arity)` using hex encoding (`uf_<hex>_<arity>`). Guaranteed disjoint from
/// `SymEnv` (`v<N>`), quantifier binders (`qv<N>`), field projections (`fp_*`), and every
/// SMT-LIB built-in operator (`not`, `and`, `distinct`, `true`, `false`).
pub(crate) fn isolated_uf_sym(callee: &str, arity: usize) -> String {
    let mut out = String::with_capacity(callee.len() * 2 + 12);
    out.push_str("uf_");
    for b in callee.as_bytes() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    use std::fmt::Write;
    let _ = write!(&mut out, "_{arity}");
    out
}

/// Typed `#spec`-local `let` / `ghost let` binding resolved in declaration order.
#[derive(Clone, Debug)]
pub(crate) struct SpecLetBinding {
    pub smt: String,
    pub ty: LogicTy,
    /// Original RHS expression when it denotes a live place/struct alias (`let t = a;` or `let t = o.inner;`).
    pub origin_expr: Option<FormalExpr>,
}

/// Unified typed formal expression resolver & emitter bound to a live program-point `SymEnv`,
/// entry snapshot `entry`, optional `IrModule` / `Function` for exact type checking, pure
/// helper inlining, and per-place `contribution(...)` deltas, plus optional extra bindings
/// (protocol params, ghost variables, `after` callback args/ret, `#spec` `let` bindings, `result`).
pub(crate) struct FormalEvalCtx<'a> {
    pub cur: &'a SymEnv,
    pub entry: &'a SymEnv,
    pub func: Option<&'a Function>,
    pub ir: Option<&'a IrModule>,
    pub extra: &'a BTreeMap<String, String>,
    pub contrib_deltas: Option<&'a BTreeMap<(Local, FieldIdx), String>>,
    pub declared: &'a mut BTreeMap<String, String>,
    /// Lexical map `surface_var_name -> (unique_capture_free_smt_sym, resolved_logic_ty)`.
    pub bound_vars: BTreeMap<String, (String, LogicTy)>,
    pub qvar_counter: usize,
    pub allow_standalone_idents: bool,
    pub allow_uninterpreted_calls: bool,
}

impl<'a> FormalEvalCtx<'a> {
    fn allow_unknown_ty(&self) -> bool {
        self.allow_standalone_idents || self.allow_uninterpreted_calls
    }

    /// Allocates a globally collision-free quantifier binder symbol (`qv0`, `qv1`, ...)
    /// guaranteed disjoint from every declared constant, `cur`/`entry` environment symbol,
    /// and `extra` binding value.
    fn alloc_qvar_sym(&mut self) -> String {
        loop {
            let qid = self.qvar_counter;
            self.qvar_counter += 1;
            let cand = format!("qv{qid}");
            if !self.declared.contains_key(&cand)
                && !self.cur.declared.contains_key(&cand)
                && !self.entry.declared.contains_key(&cand)
                && !self.bound_vars.values().any(|(s, _)| s == &cand)
                && !self.extra.values().any(|v| v == &cand)
            {
                return cand;
            }
        }
    }

    /// Computes a deterministic, strictly injective SMT symbol for projecting
    /// `field_name` off a non-local expression `base_smt`. Hex-encoding both strings
    /// guarantees injectivity across arbitrary S-expressions (`(+ v0 1)` vs `(- v0 1)`),
    /// and because program locals/fields live in `v0, v1, ...`, `fp_*` never collides
    /// with any user parameter or local regardless of identifier spelling.
    fn injective_field_proj_sym(base_smt: &str, field_name: &str) -> String {
        fn hex_encode(s: &str) -> String {
            let mut out = String::with_capacity(s.len() * 2);
            for b in s.as_bytes() {
                use std::fmt::Write;
                let _ = write!(&mut out, "{b:02x}");
            }
            out
        }
        format!("fp_{}__{}", hex_encode(base_smt), hex_encode(field_name))
    }

    fn smt_mentions_bound_qvar(&self, smt: &str) -> bool {
        self.bound_vars.values().any(|(qsym, _)| {
            smt == qsym
                || smt
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .any(|tok| tok == qsym)
        })
    }

    /// Lowers `expr` into the unsimplified Typed Logic IR ([`LogicExpr`]) so callers can
    /// compute pre-simplification `domain_of_definition` before emitting SMT-LIB.
    pub fn lower_to_logic(&mut self, expr: &FormalExpr) -> Result<LogicExpr, ExprError> {
        self.lower_to_logic_with_models(expr, &[])
    }

    /// Lowers `expr` into the unsimplified Typed Logic IR ([`LogicExpr`]) with module `#model fn`
    /// definitions in scope so `#spec` clauses can call valid `#model fn`s cleanly.
    pub fn lower_to_logic_with_models(
        &mut self,
        expr: &FormalExpr,
        models: &[ModelFnDecl],
    ) -> Result<LogicExpr, ExprError> {
        let empty_lets = BTreeMap::new();
        self.lower_to_logic_with_models_and_lets(expr, models, &empty_lets)
    }

    /// Lowers `expr` into the unsimplified Typed Logic IR ([`LogicExpr`]) with both `#model fn`
    /// definitions and typed `#spec`-local `let` bindings in scope.
    pub fn lower_to_logic_with_models_and_lets(
        &mut self,
        expr: &FormalExpr,
        models: &[ModelFnDecl],
        spec_lets: &BTreeMap<String, SpecLetBinding>,
    ) -> Result<LogicExpr, ExprError> {
        let mut visiting_models = BTreeSet::new();
        self.lower_inner_with_models(expr, false, models, spec_lets, &mut visiting_models)
    }

    /// Lowers `expr` into the Typed Logic IR ([`LogicExpr`]) and emits capture-free SMT-LIB.
    pub fn lower_and_emit(&mut self, expr: &FormalExpr) -> Result<String, ExprError> {
        self.lower_and_emit_with_models(expr, &[])
    }

    /// Lowers `expr` with `#model fn` definitions in scope and emits capture-free SMT-LIB.
    pub fn lower_and_emit_with_models(
        &mut self,
        expr: &FormalExpr,
        models: &[ModelFnDecl],
    ) -> Result<String, ExprError> {
        let empty_lets = BTreeMap::new();
        self.lower_and_emit_with_models_and_lets(expr, models, &empty_lets)
    }

    /// Lowers `expr` with `#model fn` definitions and `#spec`-local `let` bindings and emits SMT-LIB.
    pub fn lower_and_emit_with_models_and_lets(
        &mut self,
        expr: &FormalExpr,
        models: &[ModelFnDecl],
        spec_lets: &BTreeMap<String, SpecLetBinding>,
    ) -> Result<String, ExprError> {
        let logic = self.lower_to_logic_with_models_and_lets(expr, models, spec_lets)?;
        Ok(logic.emit_smt_for_width(self.cur.pointer_width))
    }

    pub fn eval(&mut self, expr: &FormalExpr) -> Result<String, String> {
        self.lower_and_emit(expr).map_err(ExprError::into_string)
    }

    fn lower_inner_with_models(
        &mut self,
        expr: &FormalExpr,
        use_entry: bool,
        models: &[ModelFnDecl],
        spec_lets: &BTreeMap<String, SpecLetBinding>,
        visiting_models: &mut BTreeSet<String>,
    ) -> Result<LogicExpr, ExprError> {
        let env = if use_entry { self.entry } else { self.cur };
        let allow_unk = self.allow_unknown_ty();
        match expr {
            FormalExpr::Bool(b) => Ok(LogicExpr::Bool(*b)),
            FormalExpr::Int(v) => Ok(LogicExpr::Int(v.clone())),
            FormalExpr::Str(s) => Ok(LogicExpr::Str(s.clone())),
            FormalExpr::EmptySeq => Ok(LogicExpr::EmptySeq),
            FormalExpr::ListLit(xs) => {
                let mut items = Vec::with_capacity(xs.len());
                let mut elem_ty: Option<LogicTy> = None;
                for (i, x) in xs.iter().enumerate() {
                    let lowered = self.lower_inner_with_models(
                        x,
                        use_entry,
                        models,
                        spec_lets,
                        visiting_models,
                    )?;
                    let t = lowered.ty();
                    elem_ty = Some(match elem_ty {
                        None => t,
                        Some(prev) => unify_list_elem_tys(&prev, &t, allow_unk).map_err(|msg| {
                            ExprError::NameOrType(format!(
                                "type mismatch in array/list literal at element #{i}: {msg}"
                            ))
                        })?,
                    });
                    items.push(lowered);
                }
                Ok(LogicExpr::ListLit(items))
            }
            FormalExpr::Ident(name) => {
                // 1. Lexically bound quantifier variables ALWAYS shadow locals/fields/ghosts,
                //    using their globally unique capture-free SMT symbol (`qv<id>`).
                if let Some((sym, ty)) = self.bound_vars.get(name) {
                    return Ok(LogicExpr::BoundVar {
                        sym: sym.clone(),
                        ty: ty.clone(),
                    });
                }
                // 2. Typed `#spec`-local `let` / `ghost let` bindings outside `old(...)` shadow
                //    function parameters/locals of the same name while preserving exact `LogicTy`.
                if !use_entry && let Some(lb) = spec_lets.get(name) {
                    return Ok(LogicExpr::Term {
                        smt: lb.smt.clone(),
                        ty: lb.ty.clone(),
                    });
                }
                // 2b. Explicit extra bindings outside `old(...)` (protocol params, ghost vars,
                //     `after` args/ret, postcondition `result`, `cancelled`/`inactive`/`rejected`).
                if !use_entry && let Some(v) = self.extra.get(name) {
                    let ty = self.infer_extra_ty(name, v, env);
                    return Ok(LogicExpr::Term { smt: v.clone(), ty });
                }
                // 3. Real Body-IR local / parameter of `func`!
                //    Inside `old(...)`, ONLY entry parameters (`loc.index() < param_count`)
                //    are in scope — never body locals and never implicit return `result`!
                if let Some(&loc) = env.name_to_local.get(name) {
                    let is_entry_param = self
                        .func
                        .is_none_or(|f| loc.index() < f.body.param_count as usize);
                    if !use_entry || is_entry_param {
                        let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                        let ty = self.local_logic_ty(root);
                        if let Some(v) = env.local_expr.get(&loc) {
                            return Ok(LogicExpr::Term { smt: v.clone(), ty });
                        }
                        if let Some(v) = env.local_expr.get(&root) {
                            return Ok(LogicExpr::Term { smt: v.clone(), ty });
                        }
                    }
                }
                // 4. Inside `old(...)`: `result` MUST NEVER fall back to postcondition return value
                //    `self.extra["result"]` (Appendix §3.3).
                if use_entry && name == "result" {
                    let scope = self.func.map(|f| f.name.as_str()).unwrap_or("spec");
                    return Err(ExprError::NameOrType(format!(
                        "`old(result)` is invalid in `{scope}`: implicit return value `result` does not exist at function entry (and no entry parameter is named `result`)"
                    )));
                }
                // 4b. Non-return `#spec`-local `let` and `extra` bindings inside `old(...)`.
                if let Some(lb) = spec_lets.get(name) {
                    return Ok(LogicExpr::Term {
                        smt: lb.smt.clone(),
                        ty: lb.ty.clone(),
                    });
                }
                if let Some(v) = self.extra.get(name) {
                    let ty = self.infer_extra_ty(name, v, env);
                    return Ok(LogicExpr::Term { smt: v.clone(), ty });
                }
                // 5. Truly standalone mode ONLY (`eval_standalone_formal_expr`, no function scope).
                //    Never emit a symbol colliding with an active quantifier binder (`qv<N>`).
                if self.allow_standalone_idents {
                    if name == "result" {
                        self.declared
                            .entry("result".to_owned())
                            .or_insert_with(|| "Int".to_owned());
                        return Ok(LogicExpr::Term {
                            smt: "result".to_owned(),
                            ty: LogicTy::Unknown,
                        });
                    }
                    let collides_qvar = self.bound_vars.values().any(|(s, _)| s == name)
                        || (name.starts_with("qv")
                            && name.len() > 2
                            && name[2..].bytes().all(|b| b.is_ascii_digit()));
                    let smt = if collides_qvar {
                        Self::injective_field_proj_sym("standalone", name)
                    } else {
                        name.clone()
                    };
                    self.declared
                        .entry(smt.clone())
                        .or_insert_with(|| "Int".to_owned());
                    return Ok(LogicExpr::Term {
                        smt,
                        ty: LogicTy::Unknown,
                    });
                }
                // 6. FAIL-CLOSED: Reject unresolved identifiers (fixes `#assert missing == missing`)!
                let scope = self.func.map(|f| f.name.as_str()).unwrap_or("protocol");
                Err(ExprError::NameOrType(format!(
                    "unresolved identifier `{name}` in formal expression for `{scope}`"
                )))
            }
            FormalExpr::Deref(inner) => {
                self.lower_inner_with_models(inner, use_entry, models, spec_lets, visiting_models)
            }
            FormalExpr::Old(inner) => {
                let lowered =
                    self.lower_inner_with_models(inner, true, models, spec_lets, visiting_models)?;
                Ok(LogicExpr::Old(Box::new(lowered)))
            }
            FormalExpr::Final(inner) => {
                let lowered = self.lower_inner_with_models(
                    inner,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let ty = lowered.ty();
                let s = lowered.emit_smt_for_width(self.cur.pointer_width);
                Ok(LogicExpr::Term {
                    smt: format!("final_{}", sanitize_smt_ident(&s)),
                    ty,
                })
            }
            FormalExpr::Contribution(inner) => {
                // R7: Resolve EACH `contribution(obj.field)` to its OWN `(Local, FieldIdx)` delta!
                if let (Some(deltas), Some(func), Some(ir)) =
                    (self.contrib_deltas, self.func, self.ir)
                {
                    let Some((cloc, Some(cfi))) = resolve_vec_source_slot(inner, func, ir) else {
                        return Err(ExprError::NameOrType(format!(
                            "cannot resolve `contribution(...)` target `{inner:?}` to a struct field in `{}`",
                            func.name
                        )));
                    };
                    let Some(delta_smt) = deltas.get(&(cloc, cfi)) else {
                        return Err(ExprError::NameOrType(format!(
                            "missing arithmetic delta for `contribution(...)` target ({cloc:?}, {cfi:?}) in `{}`",
                            func.name
                        )));
                    };
                    return Ok(LogicExpr::Term {
                        smt: delta_smt.clone(),
                        ty: LogicTy::Int(IntWidth::I64),
                    });
                }
                let inner_s = self
                    .lower_inner_with_models(inner, use_entry, models, spec_lets, visiting_models)?
                    .emit_smt_for_width(self.cur.pointer_width);
                let sym = format!("contrib_{}", sanitize_smt_ident(&inner_s));
                self.declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(LogicExpr::Term {
                    smt: sym,
                    ty: LogicTy::Int(IntWidth::MathInt),
                })
            }
            FormalExpr::Field { base, name } => {
                if let Some((field_val, field_ty)) =
                    self.resolve_field_smt_and_ty(base, name, use_entry, spec_lets, 0)
                {
                    return Ok(LogicExpr::Term {
                        smt: field_val,
                        ty: field_ty,
                    });
                }
                // Check `extra` for dotted key (e.g. `req.gen` or `catalog.items`).
                if let Some(path) = formal_field_path(expr)
                    && let Some(v) = self.extra.get(&path)
                {
                    let ty = self.infer_extra_ty(&path, v, env);
                    return Ok(LogicExpr::Term { smt: v.clone(), ty });
                }
                // If `base` resolves to a known Body-IR local with a known ADT, a missing field
                // is a definite name/type error (NEVER fabricate `obj_bogus : Int`!).
                if let Some(base_ident) = root_ident_of(base)
                    && !self.bound_vars.contains_key(base_ident)
                    && (use_entry || !spec_lets.contains_key(base_ident))
                    && let Some(&loc) = env.name_to_local.get(base_ident)
                {
                    let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                    if env.local_adt.contains_key(&root) {
                        return Err(ExprError::NameOrType(format!(
                            "unknown field `{name}` on `{base_ident}` in formal expression"
                        )));
                    }
                }
                // Allow protocol/model param field projection (`req.gen`) ONLY if `base` itself resolves!
                let base_logic = self.lower_inner_with_models(
                    base,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let b = base_logic.emit_smt_for_width(self.cur.pointer_width);
                if matches!(base_logic, LogicExpr::BoundVar { .. })
                    || self.smt_mentions_bound_qvar(&b)
                {
                    // Validate unknown fields on quantified ADT first for clear diagnostics.
                    if let LogicTy::Adt { name: adt_name, .. } = base_logic.ty()
                        && let Some(ir) = self.ir
                    {
                        let exists = (0..ir.tys.adt_count())
                            .map(|idx| ir.tys.adt(zil_ir::body::AdtId(idx as u32)))
                            .find(|a| a.name == adt_name)
                            .and_then(|a| a.variants.first())
                            .is_some_and(|v| v.fields.iter().any(|f| f.name == *name));
                        if !exists {
                            return Err(ExprError::NameOrType(format!(
                                "unknown field `{name}` on quantified `{adt_name}`"
                            )));
                        }
                    }
                    // Fail closed instead of emitting an unsound top-level free constant for a
                    // field projection depending on a quantifier-bound variable.
                    return Err(ExprError::Unsupported(format!(
                        "field projection `.{name}` on quantifier-bound expression `{b}` is not yet supported"
                    )));
                }
                let field_ty = if let LogicTy::Adt {
                    name: adt_name,
                    type_args,
                } = base_logic.ty()
                    && let Some(ir) = self.ir
                {
                    if let Some(f) = (0..ir.tys.adt_count())
                        .map(|idx| ir.tys.adt(zil_ir::body::AdtId(idx as u32)))
                        .find(|a| a.name == adt_name)
                        .and_then(|a| a.variants.first())
                        .and_then(|v| v.fields.iter().find(|f| f.name == *name))
                    {
                        logic_ty_from_ir_with_subst(ir, f.ty, &type_args)
                    } else {
                        return Err(ExprError::NameOrType(format!(
                            "unknown field `{name}` on `{adt_name}` in formal expression"
                        )));
                    }
                } else if self.allow_standalone_idents {
                    LogicTy::Unknown
                } else {
                    LogicTy::Int(IntWidth::MathInt)
                };
                let sym = Self::injective_field_proj_sym(&b, name);
                self.declared
                    .entry(sym.clone())
                    .or_insert_with(|| field_ty.smt_sort().to_owned());
                Ok(LogicExpr::Term {
                    smt: sym,
                    ty: field_ty,
                })
            }
            FormalExpr::Cast { expr, ty } => {
                let inner = self.lower_inner_with_models(
                    expr,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let target_ty = resolve_formal_ty(ty, self.ir).map_err(ExprError::NameOrType)?;
                let src_ty = inner.ty();
                let valid = matches!(
                    (&src_ty, &target_ty),
                    (LogicTy::Int(_), LogicTy::Int(_))
                        | (LogicTy::Float(_), LogicTy::Int(_))
                        | (LogicTy::Int(_), LogicTy::Float(_))
                        | (LogicTy::Float(_), LogicTy::Float(_))
                ) || (allow_unk && matches!(src_ty, LogicTy::Unknown));
                if !valid {
                    return Err(ExprError::NameOrType(format!(
                        "invalid numeric cast from `{src_ty:?}` to `{target_ty:?}`"
                    )));
                }
                Ok(LogicExpr::Cast {
                    expr: Box::new(inner),
                    target_ty,
                })
            }
            FormalExpr::Unary { op, expr } => {
                let inner = self.lower_inner_with_models(
                    expr,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let ty = match op {
                    FormalUnOp::Not => {
                        if !inner.ty().is_bool_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch: logical `!` requires `bool`, got `{:?}`",
                                inner.ty()
                            )));
                        }
                        LogicTy::Bool
                    }
                    FormalUnOp::Neg => {
                        if !inner.ty().is_numeric_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch: unary `-` requires numeric type, got `{:?}`",
                                inner.ty()
                            )));
                        }
                        match inner.ty() {
                            LogicTy::Float(fw) => LogicTy::Float(fw),
                            _ => LogicTy::Int(IntWidth::MathInt),
                        }
                    }
                    FormalUnOp::WrappingNeg | FormalUnOp::BitNot => match inner.ty() {
                        LogicTy::Int(w) if w.is_machine() => LogicTy::Int(w),
                        other => {
                            return Err(ExprError::NameOrType(format!(
                                "unary machine operator `{op:?}` requires a concrete machine integer type, got `{other:?}`"
                            )));
                        }
                    },
                };
                Ok(LogicExpr::Unary {
                    op: *op,
                    expr: Box::new(inner),
                    ty,
                })
            }
            FormalExpr::Binary { op, lhs, rhs } => {
                let l = self.lower_inner_with_models(
                    lhs,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let r = self.lower_inner_with_models(
                    rhs,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let lt = l.ty();
                let rt = r.ty();
                let res_ty = match op {
                    FormalBinOp::Add
                    | FormalBinOp::Sub
                    | FormalBinOp::Mul
                    | FormalBinOp::Div
                    | FormalBinOp::Mod => {
                        if let (LogicTy::Float(fa), LogicTy::Float(fb)) = (&lt, &rt) {
                            if fa != fb {
                                return Err(ExprError::NameOrType(format!(
                                    "type mismatch in float arithmetic `{op:?}`: `{fa:?}` vs `{fb:?}`"
                                )));
                            }
                            if *op == FormalBinOp::Mod {
                                let l_smt = l.emit_smt_for_width(self.cur.pointer_width);
                                let r_smt = r.emit_smt_for_width(self.cur.pointer_width);
                                if let Some(fmod_smt) =
                                    crate::numeric_ops::eval_smt_float_fmod_const(&l_smt, &r_smt)
                                {
                                    return Ok(LogicExpr::Term {
                                        smt: fmod_smt,
                                        ty: LogicTy::Float(*fa),
                                    });
                                }
                                return Err(ExprError::Unsupported(
                                    "symbolic floating-point remainder `%` (`fmod`) is not supported in SMT encoding"
                                        .to_owned(),
                                ));
                            }
                            LogicTy::Float(*fa)
                        } else if lt.is_int_compat(allow_unk) && rt.is_int_compat(allow_unk) {
                            LogicTy::Int(IntWidth::MathInt)
                        } else {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in arithmetic `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                    }
                    FormalBinOp::WrappingAdd
                    | FormalBinOp::WrappingSub
                    | FormalBinOp::WrappingMul
                    | FormalBinOp::BitAnd
                    | FormalBinOp::BitOr
                    | FormalBinOp::BitXor => {
                        let w = resolve_machine_binop_width(*op, &l, &r, self.cur.pointer_width)?;
                        LogicTy::Int(w)
                    }
                    FormalBinOp::Shl | FormalBinOp::Shr => {
                        let w = match &lt {
                            LogicTy::Int(w) if w.is_machine() => *w,
                            other => {
                                return Err(ExprError::NameOrType(format!(
                                    "shift `{op:?}` LHS requires a concrete machine integer type, got `{other:?}`"
                                )));
                            }
                        };
                        if !rt.is_int_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "shift `{op:?}` RHS requires an integer, got `{rt:?}`"
                            )));
                        }
                        LogicTy::Int(w)
                    }
                    FormalBinOp::Lt | FormalBinOp::Le | FormalBinOp::Gt | FormalBinOp::Ge => {
                        if let (LogicTy::Float(fa), LogicTy::Float(fb)) = (&lt, &rt) {
                            if fa != fb {
                                return Err(ExprError::NameOrType(format!(
                                    "type mismatch in float comparison `{op:?}`: `{fa:?}` vs `{fb:?}`"
                                )));
                            }
                        } else if !lt.is_int_compat(allow_unk) || !rt.is_int_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in comparison `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Bool
                    }
                    FormalBinOp::And
                    | FormalBinOp::Or
                    | FormalBinOp::Implies
                    | FormalBinOp::Iff => {
                        if !lt.is_bool_compat(allow_unk) || !rt.is_bool_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in boolean `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Bool
                    }
                    FormalBinOp::Concat => {
                        if !lt.is_seq_compat(allow_unk) || !rt.is_seq_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in `++`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        let l_elem = match &lt {
                            LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => (**e).clone(),
                            _ => LogicTy::Unknown,
                        };
                        let r_elem = match &rt {
                            LogicTy::Seq(e) | LogicTy::Array { elem: e, .. } => (**e).clone(),
                            _ => LogicTy::Unknown,
                        };
                        let elem = if matches!(l_elem, LogicTy::Unknown) {
                            r_elem
                        } else if matches!(r_elem, LogicTy::Unknown) {
                            l_elem
                        } else {
                            unify_list_elem_tys(&l_elem, &r_elem, allow_unk).map_err(|msg| {
                                ExprError::NameOrType(format!(
                                    "type mismatch in `++` elements: {msg}"
                                ))
                            })?
                        };
                        LogicTy::Seq(Box::new(elem))
                    }
                    FormalBinOp::Eq | FormalBinOp::Ne => {
                        if !lt.is_eq_compat(&rt, allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch in equality `{op:?}`: `{lt:?}` vs `{rt:?}`"
                            )));
                        }
                        LogicTy::Bool
                    }
                };
                Ok(LogicExpr::Binary {
                    op: *op,
                    lhs: Box::new(l),
                    rhs: Box::new(r),
                    ty: res_ty,
                })
            }
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                let c = self.lower_inner_with_models(
                    cond,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                if !c.ty().is_bool_compat(allow_unk) {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: `if` condition must be `bool`, got `{:?}`",
                        c.ty()
                    )));
                }
                let t = self.lower_inner_with_models(
                    then_br,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let e = self.lower_inner_with_models(
                    else_br,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let ty = unify_if_branch_tys(&t.ty(), &e.ty(), allow_unk)
                    .map_err(ExprError::NameOrType)?;
                Ok(LogicExpr::If {
                    cond: Box::new(c),
                    then_br: Box::new(t),
                    else_br: Box::new(e),
                    ty,
                })
            }
            FormalExpr::Index { base, index } => {
                let b = self.lower_inner_with_models(
                    base,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                let i = self.lower_inner_with_models(
                    index,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                if !b.ty().is_seq_compat(allow_unk) {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: index base must be `Seq`/`Array`, got `{:?}`",
                        b.ty()
                    )));
                }
                if !i.ty().is_int_compat(allow_unk) {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: index must be integer, got `{:?}`",
                        i.ty()
                    )));
                }
                Ok(LogicExpr::SeqIndex(Box::new(b), Box::new(i)))
            }
            FormalExpr::Slice { base, start, end } => {
                let b = self.lower_inner_with_models(
                    base,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                )?;
                if !b.ty().is_seq_compat(allow_unk) {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: slice base must be `Seq`/`Array`, got `{:?}`",
                        b.ty()
                    )));
                }
                let s = match start {
                    Some(x) => {
                        let lowered = self.lower_inner_with_models(
                            x,
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )?;
                        if !lowered.ty().is_int_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch: slice start must be integer, got `{:?}`",
                                lowered.ty()
                            )));
                        }
                        lowered
                    }
                    None => LogicExpr::Int(FormalInt::zero()),
                };
                let e = match end {
                    Some(x) => {
                        let lowered = self.lower_inner_with_models(
                            x,
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )?;
                        if !lowered.ty().is_int_compat(allow_unk) {
                            return Err(ExprError::NameOrType(format!(
                                "type mismatch: slice end must be integer, got `{:?}`",
                                lowered.ty()
                            )));
                        }
                        Some(Box::new(lowered))
                    }
                    None => None,
                };
                Ok(LogicExpr::SeqSlice {
                    base: Box::new(b),
                    start: Box::new(s),
                    end: e,
                })
            }
            FormalExpr::MethodCall {
                receiver,
                method,
                args,
            } => {
                if method == "empty"
                    && args.is_empty()
                    && matches!(receiver.as_ref(), FormalExpr::Ident(id) if id == "Seq")
                {
                    return Ok(LogicExpr::EmptySeq);
                }
                match method.as_str() {
                    "seq" | "view" if args.is_empty() => {
                        let r = self.lower_inner_with_models(
                            receiver,
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )?;
                        let elem_ty = match r.ty() {
                            LogicTy::Seq(el) | LogicTy::Array { elem: el, .. } => *el,
                            _ => LogicTy::Int(IntWidth::MathInt),
                        };
                        let smt = r.emit_smt_for_width(self.cur.pointer_width);
                        Ok(LogicExpr::Term {
                            smt,
                            ty: LogicTy::Seq(Box::new(elem_ty)),
                        })
                    }
                    "len" if args.is_empty() => {
                        let r = self.lower_inner_with_models(
                            receiver,
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )?;
                        Ok(LogicExpr::SeqLen(Box::new(r)))
                    }
                    "is_prefix_of" if args.len() == 1 => {
                        let r = self.lower_inner_with_models(
                            receiver,
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )?;
                        let a = self.lower_inner_with_models(
                            &args[0],
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )?;
                        Ok(LogicExpr::SeqPrefixOf(Box::new(r), Box::new(a)))
                    }
                    _ => {
                        if let Some(inlined) = self.try_inline_pure_method(
                            receiver,
                            method,
                            args,
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )? {
                            return Ok(inlined);
                        }
                        Err(ExprError::Unsupported(format!(
                            "unsupported method call `.{method}(...)` in typed formal expression lowering"
                        )))
                    }
                }
            }
            FormalExpr::Call { callee, args } => {
                if callee == "empty" && args.is_empty() {
                    return Ok(LogicExpr::EmptySeq);
                }
                if !models.is_empty()
                    && let Some(inlined_model) = self.try_inline_model_call(
                        models,
                        callee,
                        args,
                        use_entry,
                        spec_lets,
                        visiting_models,
                    )?
                {
                    return Ok(inlined_model);
                }
                if let Some(ir) = self.ir
                    && let Some(inlined) = self.try_inline_pure_free_fn(
                        ir,
                        callee,
                        args,
                        use_entry,
                        models,
                        spec_lets,
                        visiting_models,
                    )?
                {
                    return Ok(inlined);
                }
                if args.is_empty() {
                    if let Some(v) = self.extra.get(callee) {
                        let ty = self.infer_extra_ty(callee, v, env);
                        return Ok(LogicExpr::Term { smt: v.clone(), ty });
                    }
                    if self.allow_standalone_idents || self.allow_uninterpreted_calls {
                        let uf = isolated_uf_sym(callee, 0);
                        self.declared
                            .entry(uf.clone())
                            .or_insert_with(|| "Int".to_owned());
                        return Ok(LogicExpr::Call {
                            callee: callee.clone(),
                            args: Vec::new(),
                            ty: LogicTy::Unknown,
                        });
                    }
                    return Err(ExprError::NameOrType(format!(
                        "unresolved zero-arg call `{callee}()` in formal expression"
                    )));
                }
                if self.allow_standalone_idents || self.allow_uninterpreted_calls {
                    let mut lowered_args = Vec::with_capacity(args.len());
                    for a in args {
                        lowered_args.push(self.lower_inner_with_models(
                            a,
                            use_entry,
                            models,
                            spec_lets,
                            visiting_models,
                        )?);
                    }
                    return Ok(LogicExpr::Call {
                        callee: callee.clone(),
                        args: lowered_args,
                        ty: LogicTy::Unknown,
                    });
                }
                Err(ExprError::Unsupported(format!(
                    "unresolved or non-pure function call `{callee}(...)` in typed formal expression lowering"
                )))
            }
            FormalExpr::Quant {
                kind,
                var,
                ty,
                body,
            } => {
                // Strict type resolution (REJECTS `UnlistedType`!)
                let var_ty = resolve_formal_ty(ty, self.ir).map_err(ExprError::NameOrType)?;
                // Capture-avoiding globally fresh SMT binder (`qv<id>`) guaranteed disjoint
                // from every program symbol (`v0, v1, ...`) and declared constant!
                let var_sym = self.alloc_qvar_sym();
                let prev = self
                    .bound_vars
                    .insert(var.clone(), (var_sym.clone(), var_ty.clone()));
                let body_res = self.lower_inner_with_models(
                    body,
                    use_entry,
                    models,
                    spec_lets,
                    visiting_models,
                );
                match prev {
                    Some(old_b) => {
                        self.bound_vars.insert(var.clone(), old_b);
                    }
                    None => {
                        self.bound_vars.remove(var);
                    }
                }
                let body_logic = body_res?;
                if !body_logic.ty().is_bool_compat(allow_unk) {
                    return Err(ExprError::NameOrType(format!(
                        "type mismatch: quantifier body must be `bool`, got `{:?}`",
                        body_logic.ty()
                    )));
                }
                Ok(LogicExpr::Quant {
                    kind: *kind,
                    var_sym,
                    var_ty,
                    body: Box::new(body_logic),
                })
            }
            FormalExpr::Lambda { .. } => Err(ExprError::Unsupported(
                "lambda expression cannot be directly lowered to an SMT term".to_owned(),
            )),
        }
    }

    fn local_logic_ty(&self, loc: Local) -> LogicTy {
        if let (Some(func), Some(ir)) = (self.func, self.ir)
            && let Some(ld) = func.body.locals.get(loc.index())
        {
            return logic_ty_from_ir(ir, ld.ty);
        }
        if self.cur.local_is_bool.contains(&loc) {
            return LogicTy::Bool;
        }
        if self.cur.local_is_seq.contains(&loc) {
            return LogicTy::Seq(Box::new(LogicTy::Int(IntWidth::MathInt)));
        }
        LogicTy::Int(IntWidth::MathInt)
    }

    fn infer_extra_ty(&self, name: &str, smt: &str, env: &SymEnv) -> LogicTy {
        if name == "result"
            && let (Some(func), Some(ir)) = (self.func, self.ir)
        {
            return logic_ty_from_ir(ir, func.sig.result);
        }
        infer_smt_term_ty(smt, self.declared, env)
    }

    fn resolve_field_smt_and_ty(
        &self,
        base: &FormalExpr,
        field: &str,
        use_entry: bool,
        spec_lets: &BTreeMap<String, SpecLetBinding>,
        depth: usize,
    ) -> Option<(String, LogicTy)> {
        if depth > 8 {
            return None;
        }
        let env = if use_entry { self.entry } else { self.cur };
        match base {
            FormalExpr::Ident(base_name) => {
                // Bound quantifier variables shadow outer program locals with the same name!
                if self.bound_vars.contains_key(base_name) {
                    return None;
                }
                if !use_entry && let Some(lb) = spec_lets.get(base_name) {
                    if let Some(orig) = &lb.origin_expr {
                        return self.resolve_field_smt_and_ty(
                            orig,
                            field,
                            use_entry,
                            spec_lets,
                            depth + 1,
                        );
                    }
                    return None;
                }
                let &loc = env.name_to_local.get(base_name)?;
                let root = env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                let &fi = env.adt_field_names.get(&(root, field.to_owned()))?;
                let smt = env.field_expr.get(&(root, fi))?.clone();
                let ty = if let (Some(func), Some(ir)) = (self.func, self.ir)
                    && let Some(ld) = func.body.locals.get(root.index())
                    && let Some(fty) = field_ty_for_adt_idx(ir, ld.ty, fi)
                {
                    logic_ty_from_ir(ir, fty)
                } else {
                    infer_smt_term_ty(&smt, self.declared, env)
                };
                Some((smt, ty))
            }
            FormalExpr::Deref(inner) => {
                self.resolve_field_smt_and_ty(inner, field, use_entry, spec_lets, depth + 1)
            }
            FormalExpr::Old(inner) => {
                self.resolve_field_smt_and_ty(inner, field, true, spec_lets, depth + 1)
            }
            _ => None,
        }
    }

    fn try_inline_model_call(
        &mut self,
        models: &[ModelFnDecl],
        callee: &str,
        args: &[FormalExpr],
        use_entry: bool,
        spec_lets: &BTreeMap<String, SpecLetBinding>,
        visiting_models: &mut BTreeSet<String>,
    ) -> Result<Option<LogicExpr>, ExprError> {
        let exact: Vec<&ModelFnDecl> = models.iter().filter(|m| m.name == callee).collect();
        let candidates: Vec<&ModelFnDecl> = if !exact.is_empty() {
            exact
        } else if !callee.contains('.') && !callee.contains("::") {
            models
                .iter()
                .filter(|m| callee_short_name(&m.name) == callee)
                .collect()
        } else {
            let dot_suffix = format!(".{callee}");
            let colon_suffix = format!("::{callee}");
            models
                .iter()
                .filter(|m| m.name.ends_with(&dot_suffix) || m.name.ends_with(&colon_suffix))
                .collect()
        };
        if candidates.len() != 1 {
            return Ok(None);
        }
        let model = candidates[0];
        if !model.generics.is_empty() {
            if self.allow_uninterpreted_calls {
                return Ok(None);
            }
            return Err(ExprError::Unsupported(format!(
                "generic `#model fn {}` call is not supported in `#spec` unfolding",
                model.name
            )));
        }
        if model.params.len() != args.len() {
            return Err(ExprError::NameOrType(format!(
                "arity mismatch in call to `#model fn {}`: expected {} argument(s), got {}",
                model.name,
                model.params.len(),
                args.len()
            )));
        }
        let allow_unk = self.allow_standalone_idents;
        let pw = self.cur.pointer_width;
        let mut lowered_args = Vec::with_capacity(args.len());
        let mut param_tys = Vec::with_capacity(args.len());
        let mut guard_parts: Vec<LogicExpr> = Vec::new();
        for (i, (a, (_, pty_str))) in args.iter().zip(model.params.iter()).enumerate() {
            let arg_logic =
                self.lower_inner_with_models(a, use_entry, models, spec_lets, visiting_models)?;
            let param_ty = resolve_formal_ty(pty_str, self.ir).map_err(ExprError::NameOrType)?;
            check_logic_call_arg_and_guards(
                &arg_logic,
                &param_ty,
                allow_unk,
                true,
                pw,
                &mut guard_parts,
            )
            .map_err(|detail| {
                ExprError::NameOrType(format!(
                    "type mismatch in call to `#model fn {}` argument #{i}: {detail}",
                    model.name
                ))
            })?;
            lowered_args.push(arg_logic);
            param_tys.push(param_ty);
        }
        let Some(body_expr) = &model.body else {
            if self.allow_uninterpreted_calls {
                return Ok(None);
            }
            return Err(ExprError::Unsupported(format!(
                "bodyless `#model fn {}` cannot be unfolded in `#spec`",
                model.name
            )));
        };
        if !visiting_models.insert(model.name.clone()) {
            if self.allow_uninterpreted_calls {
                return Ok(None);
            }
            return Err(ExprError::Unsupported(format!(
                "recursive `#model fn {}` call cannot be finitely unfolded in `#spec`",
                model.name
            )));
        }
        // Evaluate model body in an isolated lexical scope containing ONLY the model's
        // formal parameters (never accidentally capturing caller locals or `result`).
        let mut model_bound_vars: BTreeMap<String, (String, LogicTy)> = BTreeMap::new();
        for ((pname, _), (arg_logic, param_ty)) in
            model.params.iter().zip(lowered_args.iter().zip(param_tys))
        {
            let arg_smt = arg_logic.emit_smt_for_width(pw);
            model_bound_vars.insert(pname.clone(), (arg_smt, param_ty));
        }
        let empty_env = SymEnv {
            pointer_width: crate::reuse::normalize_pointer_width(pw),
            ..SymEnv::default()
        };
        let empty_extra = BTreeMap::new();
        let empty_lets = BTreeMap::new();
        let body_res = {
            let mut model_ctx = FormalEvalCtx {
                cur: &empty_env,
                entry: &empty_env,
                func: None,
                ir: self.ir,
                extra: &empty_extra,
                contrib_deltas: None,
                declared: self.declared,
                bound_vars: model_bound_vars,
                qvar_counter: self.qvar_counter,
                allow_standalone_idents: false,
                allow_uninterpreted_calls: false,
            };
            let res = model_ctx.lower_inner_with_models(
                body_expr,
                false,
                models,
                &empty_lets,
                visiting_models,
            );
            self.qvar_counter = model_ctx.qvar_counter;
            res
        };
        visiting_models.remove(&model.name);
        let body_logic = body_res?;
        if let Some(rt) = &model.return_ty {
            let ret_ty = resolve_formal_ty(rt, self.ir).map_err(ExprError::NameOrType)?;
            check_logic_call_arg_and_guards(
                &body_logic,
                &ret_ty,
                false,
                true,
                pw,
                &mut guard_parts,
            )
            .map_err(|detail| {
                ExprError::NameOrType(format!(
                    "type mismatch in `#model fn {}` return value: {detail}",
                    model.name
                ))
            })?;
        }
        let guard = conjoin_logic_exprs(guard_parts);
        Ok(Some(LogicExpr::InlinedCall {
            args: lowered_args,
            guard: Box::new(guard),
            value: Box::new(body_logic),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn try_inline_pure_method(
        &mut self,
        receiver: &FormalExpr,
        method: &str,
        args: &[FormalExpr],
        use_entry: bool,
        models: &[ModelFnDecl],
        spec_lets: &BTreeMap<String, SpecLetBinding>,
        visiting_models: &mut BTreeSet<String>,
    ) -> Result<Option<LogicExpr>, ExprError> {
        let Some(ir) = self.ir else {
            return Ok(None);
        };
        let recv_logic =
            self.lower_inner_with_models(receiver, use_entry, models, spec_lets, visiting_models)?;
        let recv_ty = recv_logic.ty();
        let LogicTy::Adt { name: adt_name, .. } = &recv_ty else {
            return Ok(None);
        };
        let exact_dot = format!("{adt_name}.{method}");
        let exact_colon = format!("{adt_name}::{method}");
        let exact: Vec<&Function> = ir
            .functions
            .iter()
            .filter(|f| f.name == exact_dot || f.name == exact_colon)
            .collect();
        let candidates: Vec<&Function> = if !exact.is_empty() {
            exact
        } else {
            let dot_suffix = format!(".{adt_name}.{method}");
            let colon_suffix = format!(".{adt_name}::{method}");
            let suffixed: Vec<&Function> = ir
                .functions
                .iter()
                .filter(|f| f.name.ends_with(&dot_suffix) || f.name.ends_with(&colon_suffix))
                .collect();
            if !suffixed.is_empty() {
                suffixed
            } else {
                // Fallback to short ADT name ONLY when the method's `self` parameter actually
                // has the exact same qualified ADT name (`adt_name`)!
                let adt_short = callee_short_name(adt_name);
                ir.functions
                    .iter()
                    .filter(|f| {
                        let segs: Vec<&str> =
                            f.name.split(['.', ':']).filter(|s| !s.is_empty()).collect();
                        let name_matches = segs.len() >= 2
                            && segs[segs.len() - 1] == method
                            && (segs[segs.len() - 2] == adt_short
                                || segs[segs.len() - 2] == adt_name);
                        if !name_matches {
                            return false;
                        }
                        let self_ty_id = f
                            .sig
                            .params
                            .first()
                            .copied()
                            .or_else(|| f.body.locals.first().map(|l| l.ty));
                        match self_ty_id.map(|tid| logic_ty_from_ir(ir, tid)) {
                            Some(LogicTy::Adt { name: self_adt, .. }) => self_adt == *adt_name,
                            _ => false,
                        }
                    })
                    .collect()
            }
        };
        if candidates.len() != 1 {
            return Ok(None);
        }
        let callee_fn = candidates[0];
        let expected_non_self = (callee_fn.body.param_count as usize).saturating_sub(1);
        if callee_fn.body.param_count as usize != args.len() + 1 {
            return Err(ExprError::NameOrType(format!(
                "arity mismatch in method call `.{method}(...)` on `{adt_name}`: expected {expected_non_self} argument(s), got {}",
                args.len()
            )));
        }
        let allow_unk = self.allow_standalone_idents;
        if let Some(self_ty_id) = callee_fn
            .sig
            .params
            .first()
            .copied()
            .or_else(|| callee_fn.body.locals.first().map(|l| l.ty))
        {
            let self_param_ty = logic_ty_from_ir(ir, self_ty_id);
            if !is_call_arg_ty_compat(&recv_ty, &self_param_ty, allow_unk, false) {
                return Err(ExprError::NameOrType(format!(
                    "type mismatch in method call `.{method}(...)` receiver: expected `{self_param_ty:?}`, got `{recv_ty:?}`"
                )));
            }
        }
        let pw = self.cur.pointer_width;
        let mut lowered_args = Vec::with_capacity(args.len());
        let mut guard_parts: Vec<LogicExpr> = Vec::new();
        for (idx, a) in args.iter().enumerate() {
            let arg_logic =
                self.lower_inner_with_models(a, use_entry, models, spec_lets, visiting_models)?;
            let param_idx = idx + 1;
            if let Some(param_ty_id) = callee_fn
                .sig
                .params
                .get(param_idx)
                .copied()
                .or_else(|| callee_fn.body.locals.get(param_idx).map(|l| l.ty))
            {
                let param_ty = logic_ty_from_ir(ir, param_ty_id);
                check_logic_call_arg_and_guards(
                    &arg_logic,
                    &param_ty,
                    allow_unk,
                    false,
                    pw,
                    &mut guard_parts,
                )
                .map_err(|detail| {
                    ExprError::NameOrType(format!(
                        "type mismatch in method call `.{method}(...)` argument #{idx}: {detail}"
                    ))
                })?;
            }
            lowered_args.push(arg_logic);
        }
        let mut inline_args = Vec::with_capacity(args.len() + 1);
        inline_args.push(resolve_formal_inline_arg(
            self.cur,
            self.entry,
            self.func,
            &self.bound_vars,
            receiver,
            &recv_logic,
            use_entry,
            spec_lets,
            0,
        ));
        for (a, arg_logic) in args.iter().zip(lowered_args.iter()) {
            inline_args.push(resolve_formal_inline_arg(
                self.cur,
                self.entry,
                self.func,
                &self.bound_vars,
                a,
                arg_logic,
                use_entry,
                spec_lets,
                0,
            ));
        }
        let ret_ty = logic_ty_from_ir(ir, callee_fn.sig.result);
        match inline_pure_call_guarded(ir, callee_fn, &inline_args, pw, self.declared) {
            Ok(inlined) => {
                if inlined.normal_guard_smt == "false" {
                    guard_parts.push(LogicExpr::Bool(false));
                } else if inlined.normal_guard_smt != "true" {
                    guard_parts.push(LogicExpr::Term {
                        smt: inlined.normal_guard_smt,
                        ty: LogicTy::Bool,
                    });
                }
                let guard = conjoin_logic_exprs(guard_parts);
                Ok(Some(LogicExpr::InlinedCall {
                    args: lowered_args,
                    guard: Box::new(guard),
                    value: Box::new(LogicExpr::Term {
                        smt: inlined.value_smt,
                        ty: ret_ty,
                    }),
                }))
            }
            Err(err) => {
                if self.allow_uninterpreted_calls {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_inline_pure_free_fn(
        &mut self,
        ir: &IrModule,
        callee: &str,
        args: &[FormalExpr],
        use_entry: bool,
        models: &[ModelFnDecl],
        spec_lets: &BTreeMap<String, SpecLetBinding>,
        visiting_models: &mut BTreeSet<String>,
    ) -> Result<Option<LogicExpr>, ExprError> {
        let exact: Vec<&Function> = ir.functions.iter().filter(|f| f.name == callee).collect();
        let candidates: Vec<&Function> = if !exact.is_empty() {
            exact
        } else if !callee.contains('.') && !callee.contains("::") {
            ir.functions
                .iter()
                .filter(|f| callee_short_name(&f.name) == callee)
                .collect()
        } else {
            let dot_suffix = format!(".{callee}");
            let colon_suffix = format!("::{callee}");
            ir.functions
                .iter()
                .filter(|f| f.name.ends_with(&dot_suffix) || f.name.ends_with(&colon_suffix))
                .collect()
        };
        if candidates.len() != 1 {
            return Ok(None);
        }
        let callee_fn = candidates[0];
        if callee_fn.body.param_count as usize != args.len() {
            return Err(ExprError::NameOrType(format!(
                "arity mismatch in call to `{callee}`: expected {} argument(s), got {}",
                callee_fn.body.param_count,
                args.len()
            )));
        }
        let allow_unk = self.allow_standalone_idents;
        let pw = self.cur.pointer_width;
        let mut lowered_args = Vec::with_capacity(args.len());
        let mut guard_parts: Vec<LogicExpr> = Vec::new();
        for (idx, a) in args.iter().enumerate() {
            let arg_logic =
                self.lower_inner_with_models(a, use_entry, models, spec_lets, visiting_models)?;
            if let Some(param_ty_id) = callee_fn
                .sig
                .params
                .get(idx)
                .copied()
                .or_else(|| callee_fn.body.locals.get(idx).map(|l| l.ty))
            {
                let param_ty = logic_ty_from_ir(ir, param_ty_id);
                check_logic_call_arg_and_guards(
                    &arg_logic,
                    &param_ty,
                    allow_unk,
                    false,
                    pw,
                    &mut guard_parts,
                )
                .map_err(|detail| {
                    ExprError::NameOrType(format!(
                        "type mismatch in call to `{callee}` argument #{idx}: {detail}"
                    ))
                })?;
            }
            lowered_args.push(arg_logic);
        }
        let inline_args: Vec<InlineArg<'_>> = args
            .iter()
            .zip(lowered_args.iter())
            .map(|(a, arg_logic)| {
                resolve_formal_inline_arg(
                    self.cur,
                    self.entry,
                    self.func,
                    &self.bound_vars,
                    a,
                    arg_logic,
                    use_entry,
                    spec_lets,
                    0,
                )
            })
            .collect();
        let ret_ty = logic_ty_from_ir(ir, callee_fn.sig.result);
        match inline_pure_call_guarded(ir, callee_fn, &inline_args, pw, self.declared) {
            Ok(inlined) => {
                if inlined.normal_guard_smt == "false" {
                    guard_parts.push(LogicExpr::Bool(false));
                } else if inlined.normal_guard_smt != "true" {
                    guard_parts.push(LogicExpr::Term {
                        smt: inlined.normal_guard_smt,
                        ty: LogicTy::Bool,
                    });
                }
                let guard = conjoin_logic_exprs(guard_parts);
                Ok(Some(LogicExpr::InlinedCall {
                    args: lowered_args,
                    guard: Box::new(guard),
                    value: Box::new(LogicExpr::Term {
                        smt: inlined.value_smt,
                        ty: ret_ty,
                    }),
                }))
            }
            Err(err) => {
                if self.allow_uninterpreted_calls {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        }
    }
}

pub(crate) fn callee_short_name(name: &str) -> &str {
    let after_dot = name.rsplit('.').next().unwrap_or(name);
    after_dot.rsplit("::").next().unwrap_or(after_dot)
}

/// Strict recursive compatibility for composite elements, tuple slots, generic type arguments,
/// error union payloads, and function pointer signatures:
/// - Fixed-size arrays `[T; N]` require EXACT length equality (`la == lb`) AND recursive element match.
/// - Dynamic slices/Seq `[T]` / `Vec<T>` / `Seq<T>` NEVER coerce to fixed-size arrays `[T; N]`.
/// - Fixed-size arrays `[T; N]` coerce to `[T]` / `Seq<T>` ONLY IF element types match recursively.
/// - Machine integer widths inside composites MUST match EXACTLY (`[i32; 2]` != `[u8; 2]` != `[i64; 2]`),
///   except untyped mathematical integer literals (`MathInt`, guarded elementwise) or embedding into
///   mathematical `Int` on `#model` parameters.
/// - Nominal ADTs compare FULL qualified identity (`na == nb`, NEVER short name!) AND recursive `type_args`.
pub(crate) fn is_exact_composite_ty_compat(
    arg_ty: &LogicTy,
    param_ty: &LogicTy,
    allow_unknown: bool,
    allow_math_int_lit_to_machine: bool,
    is_model_call: bool,
) -> bool {
    if allow_unknown && (matches!(arg_ty, LogicTy::Unknown) || matches!(param_ty, LogicTy::Unknown))
    {
        return true;
    }
    match (arg_ty, param_ty) {
        (LogicTy::Bool, LogicTy::Bool) => true,
        (LogicTy::Int(a), LogicTy::Int(b)) => {
            a == b
                || (is_model_call && *b == IntWidth::MathInt)
                || (allow_math_int_lit_to_machine && *a == IntWidth::MathInt && b.is_machine())
        }
        (LogicTy::Float(a), LogicTy::Float(b)) => a == b,
        (LogicTy::Array { elem: a, len: la }, LogicTy::Array { elem: b, len: lb }) => {
            la == lb
                && is_exact_composite_ty_compat(
                    a,
                    b,
                    allow_unknown || (*la == 0 && matches!(a.as_ref(), LogicTy::Unknown)),
                    allow_math_int_lit_to_machine,
                    is_model_call,
                )
        }
        (LogicTy::Array { elem: a, len: la }, LogicTy::Seq(b)) => is_exact_composite_ty_compat(
            a,
            b,
            allow_unknown || (*la == 0 && matches!(a.as_ref(), LogicTy::Unknown)),
            allow_math_int_lit_to_machine,
            is_model_call,
        ),
        // Dynamic slice/Seq/Vec MUST NEVER coerce to a fixed-size array `[T; N]`.
        (LogicTy::Seq(_), LogicTy::Array { .. }) => false,
        (LogicTy::Seq(a), LogicTy::Seq(b)) => {
            matches!(a.as_ref(), LogicTy::Unknown)
                || (allow_unknown && matches!(b.as_ref(), LogicTy::Unknown))
                || is_exact_composite_ty_compat(
                    a,
                    b,
                    allow_unknown,
                    allow_math_int_lit_to_machine,
                    is_model_call,
                )
        }
        (LogicTy::Tuple(as_), LogicTy::Tuple(bs)) => {
            as_.len() == bs.len()
                && as_.iter().zip(bs).all(|(a, b)| {
                    is_exact_composite_ty_compat(
                        a,
                        b,
                        allow_unknown,
                        allow_math_int_lit_to_machine,
                        is_model_call,
                    )
                })
        }
        (LogicTy::Str, LogicTy::Str) => true,
        (LogicTy::Str, LogicTy::Adt { name, type_args })
        | (LogicTy::Adt { name, type_args }, LogicTy::Str) => {
            type_args.is_empty() && is_string_adt_name(name)
        }
        (LogicTy::Unit, LogicTy::Unit) => true,
        (
            LogicTy::Adt {
                name: na,
                type_args: aa,
            },
            LogicTy::Adt {
                name: nb,
                type_args: ab,
            },
        ) => {
            na == nb
                && aa.len() == ab.len()
                && aa.iter().zip(ab).all(|(a, b)| {
                    is_exact_composite_ty_compat(a, b, allow_unknown, false, is_model_call)
                })
        }
        (LogicTy::ErrorUnion { ok: oa, err: ea }, LogicTy::ErrorUnion { ok: ob, err: eb }) => {
            is_exact_composite_ty_compat(
                oa,
                ob,
                allow_unknown,
                allow_math_int_lit_to_machine,
                is_model_call,
            ) && is_exact_composite_ty_compat(
                ea,
                eb,
                allow_unknown,
                allow_math_int_lit_to_machine,
                is_model_call,
            )
        }
        (
            LogicTy::FnPtr {
                params: pa,
                result: ra,
            },
            LogicTy::FnPtr {
                params: pb,
                result: rb,
            },
        ) => {
            pa.len() == pb.len()
                && pa.iter().zip(pb).all(|(a, b)| {
                    is_exact_composite_ty_compat(a, b, allow_unknown, false, is_model_call)
                })
                && is_exact_composite_ty_compat(ra, rb, allow_unknown, false, is_model_call)
        }
        (LogicTy::Opaque(a), LogicTy::Opaque(b)) => a == b,
        _ => false,
    }
}

/// Unified, strict, recursive, fail-closed call argument type compatibility checker used across
/// `#spec` free-function calls, method calls, `#model` calls, `#lemma` kernel checks, and Lean export.
pub(crate) fn is_call_arg_ty_compat(
    arg_ty: &LogicTy,
    param_ty: &LogicTy,
    allow_unknown: bool,
    is_model_call: bool,
) -> bool {
    if allow_unknown && (matches!(arg_ty, LogicTy::Unknown) || matches!(param_ty, LogicTy::Unknown))
    {
        return true;
    }
    match (arg_ty, param_ty) {
        // Scalar integers:
        // - Exact machine-width match (`i32 -> i32`, `u8 -> u8`)
        // - Any machine integer embeds into mathematical `Int` (`param == MathInt`)
        // - Mathematical integer literal/expression (`arg == MathInt`) coerces to machine int `w`
        //   (guarded by `lo(w) <= val <= hi(w)` at the call site).
        // - Mismatched concrete machine integer variables (`i32 -> u8`, `i32 -> i64`) are REJECTED!
        (LogicTy::Int(a), LogicTy::Int(b)) => {
            a == b || *b == IntWidth::MathInt || (*a == IntWidth::MathInt && b.is_machine())
        }
        _ => is_exact_composite_ty_compat(arg_ty, param_ty, allow_unknown, false, is_model_call),
    }
}

/// Checks a lowered call argument `LogicExpr` against `param_ty`, recursively handling `ListLit`
/// length/element checks AND emitting exact machine-integer range guards (both scalar and per-element
/// inside array/list literals).
fn check_logic_call_arg_and_guards(
    arg: &LogicExpr,
    param_ty: &LogicTy,
    allow_unknown: bool,
    is_model_call: bool,
    pointer_width: u32,
    guard_parts: &mut Vec<LogicExpr>,
) -> Result<(), String> {
    if let LogicExpr::ListLit(elems) = arg {
        match param_ty {
            LogicTy::Array { elem, len } => {
                if elems.len() as u64 != *len {
                    return Err(format!(
                        "expected `{param_ty:?}` (length {len}), got array literal of length {}",
                        elems.len()
                    ));
                }
                for (ei, e) in elems.iter().enumerate() {
                    check_logic_call_arg_and_guards(
                        e,
                        elem,
                        allow_unknown,
                        is_model_call,
                        pointer_width,
                        guard_parts,
                    )
                    .map_err(|msg| format!("array literal element #{ei}: {msg}"))?;
                }
                return Ok(());
            }
            LogicTy::Seq(elem) => {
                for (ei, e) in elems.iter().enumerate() {
                    check_logic_call_arg_and_guards(
                        e,
                        elem,
                        allow_unknown,
                        is_model_call,
                        pointer_width,
                        guard_parts,
                    )
                    .map_err(|msg| format!("list literal element #{ei}: {msg}"))?;
                }
                return Ok(());
            }
            _ => {
                return Err(format!("expected `{param_ty:?}`, got `{:?}`", arg.ty()));
            }
        }
    }
    let arg_ty = arg.ty();
    if !is_call_arg_ty_compat(&arg_ty, param_ty, allow_unknown, is_model_call) {
        return Err(format!("expected `{param_ty:?}`, got `{arg_ty:?}`"));
    }
    if let LogicTy::Int(w) = param_ty
        && w.is_machine()
    {
        let arg_smt = arg.emit_smt_for_width(pointer_width);
        if let Some(rg) = mk_range_guard_for_int_width(&arg_smt, arg_ty, *w, pointer_width) {
            guard_parts.push(rg);
        }
    }
    Ok(())
}

fn mk_range_guard_for_int_width(
    arg_smt: &str,
    arg_ty: LogicTy,
    width: IntWidth,
    pointer_width: u32,
) -> Option<LogicExpr> {
    let (lo, hi) = width.bounds(pointer_width)?;
    let arg_term = LogicExpr::Term {
        smt: arg_smt.to_owned(),
        ty: arg_ty,
    };
    let ge_lo = LogicExpr::Binary {
        op: FormalBinOp::Le,
        lhs: Box::new(LogicExpr::Int(lo)),
        rhs: Box::new(arg_term.clone()),
        ty: LogicTy::Bool,
    };
    let le_hi = LogicExpr::Binary {
        op: FormalBinOp::Le,
        lhs: Box::new(arg_term),
        rhs: Box::new(LogicExpr::Int(hi)),
        ty: LogicTy::Bool,
    };
    Some(LogicExpr::Binary {
        op: FormalBinOp::And,
        lhs: Box::new(ge_lo),
        rhs: Box::new(le_hi),
        ty: LogicTy::Bool,
    })
}

fn conjoin_logic_exprs(items: impl IntoIterator<Item = LogicExpr>) -> LogicExpr {
    let mut acc = LogicExpr::Bool(true);
    for item in items {
        if matches!(item, LogicExpr::Bool(true)) {
            continue;
        }
        if matches!(item, LogicExpr::Bool(false)) {
            return LogicExpr::Bool(false);
        }
        if matches!(acc, LogicExpr::Bool(true)) {
            acc = item;
        } else {
            acc = LogicExpr::Binary {
                op: FormalBinOp::And,
                lhs: Box::new(acc),
                rhs: Box::new(item),
                ty: LogicTy::Bool,
            };
        }
    }
    acc
}

fn conjoin_smt_guards(guards: &[String]) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(guards.len());
    for g in guards {
        let trimmed = g.trim();
        if trimmed == "false" {
            return "false".to_owned();
        }
        if trimmed != "true" && !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    match parts.len() {
        0 => "true".to_owned(),
        1 => parts[0].to_owned(),
        _ => format!("(and {})", parts.join(" ")),
    }
}

fn default_smt_val_for_ir_ty(ir: &IrModule, ty: TyId) -> Option<String> {
    match ir.tys.get(ty) {
        Some(TyKind::Bool) => Some("false".to_owned()),
        Some(TyKind::Int(_) | TyKind::Unit | TyKind::Adt { .. }) => Some("0".to_owned()),
        Some(TyKind::Float(FloatTy::F32)) => Some("((_ to_fp 8 24) RNE 0.0)".to_owned()),
        Some(TyKind::Float(FloatTy::F64)) => Some("((_ to_fp 11 53) RNE 0.0)".to_owned()),
        Some(TyKind::Opaque(OpaqueTy::Vec { .. }) | TyKind::Slice(_) | TyKind::Array { .. }) => {
            Some("(as seq.empty (Seq Int))".to_owned())
        }
        _ => None,
    }
}

fn root_ident_of(e: &FormalExpr) -> Option<&str> {
    match e {
        FormalExpr::Ident(s) => Some(s.as_str()),
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) => root_ident_of(inner),
        _ => None,
    }
}

fn formal_field_path(e: &FormalExpr) -> Option<String> {
    match e {
        FormalExpr::Ident(s) => Some(s.clone()),
        FormalExpr::Field { base, name } => Some(format!("{}.{name}", formal_field_path(base)?)),
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) => formal_field_path(inner),
        _ => None,
    }
}

/// Standalone fail-closed SMT expression encoder (used by `smt.rs`, `kernel.rs`, and
/// `unsafe_drop.rs`). Enforces strict type resolution (`resolve_formal_ty`), capture-avoiding
/// quantifier binders (`__qvar_N_x`), and machine integer range guards.
pub fn eval_standalone_formal_expr(expr: &FormalExpr) -> Result<String, String> {
    eval_standalone_formal_expr_for_width(expr, 64)
}

/// Standalone fail-closed SMT expression encoder parameterized by target `pointer_width`.
pub fn eval_standalone_formal_expr_for_width(
    expr: &FormalExpr,
    pointer_width: u32,
) -> Result<String, String> {
    let empty_env = SymEnv {
        pointer_width: crate::reuse::normalize_pointer_width(pointer_width),
        ..SymEnv::default()
    };
    let empty_extra = BTreeMap::new();
    let mut declared = BTreeMap::new();
    let mut ctx = FormalEvalCtx {
        cur: &empty_env,
        entry: &empty_env,
        func: None,
        ir: None,
        extra: &empty_extra,
        contrib_deltas: None,
        declared: &mut declared,
        bound_vars: BTreeMap::new(),
        qvar_counter: 0,
        allow_standalone_idents: true,
        allow_uninterpreted_calls: true,
    };
    ctx.eval(expr)
}

/// Result of inlining a pure, loop-free Body-IR function or method: BOTH its symbolic return
/// SMT term AND its exact path-conditioned normal-execution guard (overflow, div/rem 0, shift,
/// checked `Convert` including `f64 -> f32`, `SliceRef`/index bounds, `Assert`, `Trap`).
#[derive(Clone, Debug)]
pub(crate) struct GuardedInlineVal {
    pub value_smt: String,
    pub normal_guard_smt: String,
}

/// Caller-side argument binding passed into pure Body-IR inlining.
/// Preserves exact caller place/field/cell/length identity so struct and reference parameters
/// map to the caller's exact object instead of unmapped callee-local `v0`/`v1` symbols.
#[derive(Clone, Debug)]
pub(crate) enum InlineArg<'a> {
    Scalar(String),
    Place {
        env: &'a SymEnv,
        base_smt: String,
        root_local: Option<Local>,
        field_chain_base_smt: Option<String>,
    },
    SyntheticAdtPrefix(String),
}

#[allow(clippy::too_many_arguments)]
fn resolve_formal_inline_arg<'a>(
    cur: &'a SymEnv,
    entry: &'a SymEnv,
    func: Option<&Function>,
    bound_vars: &BTreeMap<String, (String, LogicTy)>,
    expr: &FormalExpr,
    arg_logic: &LogicExpr,
    use_entry: bool,
    spec_lets: &BTreeMap<String, SpecLetBinding>,
    depth: usize,
) -> InlineArg<'a> {
    let pw = cur.pointer_width;
    let arg_smt = arg_logic.emit_smt_for_width(pw);
    if depth > 8 {
        return InlineArg::Scalar(arg_smt);
    }
    let mut cur_e = expr;
    let mut eff_use_entry = use_entry;
    loop {
        match cur_e {
            FormalExpr::Deref(inner) => cur_e = inner,
            FormalExpr::Old(inner) => {
                eff_use_entry = true;
                cur_e = inner;
            }
            _ => break,
        }
    }
    let arg_env = if eff_use_entry { entry } else { cur };
    let mentions_qvar = matches!(arg_logic, LogicExpr::BoundVar { .. })
        || bound_vars.values().any(|(qsym, _)| {
            arg_smt == *qsym
                || arg_smt
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .any(|tok| tok == qsym)
        });
    if mentions_qvar {
        return InlineArg::Scalar(arg_smt);
    }
    match cur_e {
        FormalExpr::Ident(name) => {
            if bound_vars.contains_key(name) {
                return InlineArg::Scalar(arg_smt);
            }
            if !eff_use_entry && let Some(lb) = spec_lets.get(name) {
                if let Some(orig) = &lb.origin_expr {
                    return resolve_formal_inline_arg(
                        cur,
                        entry,
                        func,
                        bound_vars,
                        orig,
                        arg_logic,
                        eff_use_entry,
                        spec_lets,
                        depth + 1,
                    );
                }
                return InlineArg::Scalar(arg_smt);
            }
            if let Some(&loc) = arg_env.name_to_local.get(name) {
                let is_entry_param = func.is_none_or(|f| loc.index() < f.body.param_count as usize);
                if !eff_use_entry || is_entry_param {
                    if let Some(&(root, Some(fi))) = arg_env.ref_alias.get(&loc)
                        && let Some(fsmt) = arg_env.field_expr.get(&(root, fi))
                    {
                        return InlineArg::Place {
                            env: arg_env,
                            base_smt: fsmt.clone(),
                            root_local: None,
                            field_chain_base_smt: Some(fsmt.clone()),
                        };
                    }
                    let root = arg_env.ref_alias.get(&loc).map(|(r, _)| *r).unwrap_or(loc);
                    return InlineArg::Place {
                        env: arg_env,
                        base_smt: arg_smt,
                        root_local: Some(root),
                        field_chain_base_smt: None,
                    };
                }
            }
            InlineArg::Scalar(arg_smt)
        }
        FormalExpr::Field { .. } => {
            if matches!(arg_logic.ty(), LogicTy::Adt { .. }) {
                InlineArg::Place {
                    env: arg_env,
                    base_smt: arg_smt.clone(),
                    root_local: None,
                    field_chain_base_smt: Some(arg_smt),
                }
            } else {
                InlineArg::Scalar(arg_smt)
            }
        }
        _ => InlineArg::Scalar(arg_smt),
    }
}

/// Resolves a Body-IR call [`Operand`] into an exact [`InlineArg`] against `env`.
pub(crate) fn resolve_operand_inline_arg<'a>(
    env: &'a SymEnv,
    op: &zil_ir::body::Operand,
) -> InlineArg<'a> {
    let base_smt = env.operand_smt(op);
    if let zil_ir::body::Operand::Copy(p) | zil_ir::body::Operand::Move(p) = op
        && let zil_ir::body::PlaceRoot::Local(base) = p.root
        && !crate::verify::place_has_index(p)
    {
        let field_chain = crate::verify::field_projs_before_index(p);
        if !field_chain.is_empty() {
            return InlineArg::Place {
                env,
                base_smt: base_smt.clone(),
                root_local: None,
                field_chain_base_smt: Some(base_smt),
            };
        }
        if let Some(&(root, Some(fi))) = env.ref_alias.get(&base) {
            let fsmt = env.field_expr.get(&(root, fi)).cloned().unwrap_or(base_smt);
            return InlineArg::Place {
                env,
                base_smt: fsmt.clone(),
                root_local: None,
                field_chain_base_smt: Some(fsmt),
            };
        }
        let root = env.ref_alias.get(&base).map(|(r, _)| *r).unwrap_or(base);
        return InlineArg::Place {
            env,
            base_smt,
            root_local: Some(root),
            field_chain_base_smt: None,
        };
    }
    InlineArg::Scalar(base_smt)
}

fn export_referenced_declarations(
    smt_a: &str,
    smt_b: &str,
    source_decls: &BTreeMap<String, String>,
    out_declared: &mut BTreeMap<String, String>,
) {
    for smt in [smt_a, smt_b] {
        for tok in smt.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if !tok.is_empty()
                && let Some(sort) = source_decls.get(tok)
            {
                out_declared
                    .entry(tok.to_owned())
                    .or_insert_with(|| sort.clone());
            }
        }
    }
}

/// Unified pure, loop-free Body-IR function/method evaluator with exact struct/reference/nested-field
/// parameter mapping and collision-free callee symbol allocation.
/// Fails closed (`Err(ExprError::Unsupported)`) whenever any struct/reference/cell parameter cannot
/// be resolved to an exact caller object with complete field mapping.
pub(crate) fn inline_pure_call_guarded(
    ir: &IrModule,
    callee_fn: &Function,
    args: &[InlineArg<'_>],
    pointer_width: u32,
    out_declared: &mut BTreeMap<String, String>,
) -> Result<GuardedInlineVal, ExprError> {
    if args.len() != callee_fn.body.param_count as usize {
        return Err(ExprError::Unsupported(format!(
            "pure inlining of `{}` argument count mismatch: expected {}, got {}",
            callee_fn.name,
            callee_fn.body.param_count,
            args.len()
        )));
    }
    let mut start_counter = crate::verify::next_free_v_counter(out_declared);
    for arg in args {
        if let InlineArg::Place { env, .. } = arg {
            start_counter = start_counter
                .max(env.counter)
                .max(crate::verify::next_free_v_counter(&env.declared));
        }
    }
    let mut cenv =
        SymEnv::from_function_with_start_counter(callee_fn, ir, pointer_width, start_counter);
    let mut caller_decls: BTreeMap<String, String> = BTreeMap::new();

    for (param_idx, arg) in args.iter().enumerate() {
        let param_loc = Local::from_index(param_idx);
        let Some(param_decl) = callee_fn.body.locals.get(param_idx) else {
            return Err(ExprError::Unsupported(format!(
                "pure inlining of `{}` missing local declaration for parameter #{param_idx}",
                callee_fn.name
            )));
        };
        let param_ty = param_decl.ty;
        let param_adt_fields = cenv.local_adt.get(&param_loc).copied().map(|adt_id| {
            let fields = ir
                .tys
                .adt(adt_id)
                .variants
                .first()
                .map(|v| v.fields.as_slice())
                .unwrap_or(&[]);
            (adt_id, fields)
        });
        let param_is_cell = crate::verify::cell_inner_ty_info(&ir.tys, param_ty).is_some();

        if let Some((_callee_adt, fields)) = param_adt_fields {
            match arg {
                InlineArg::Place {
                    env: caller_env,
                    base_smt,
                    root_local: Some(root),
                    ..
                } if caller_env.local_adt.contains_key(root) => {
                    cenv.local_expr.insert(param_loc, base_smt.clone());
                    if let Some(b) = caller_env.sym_bounds.get(base_smt) {
                        cenv.sym_bounds.insert(base_smt.clone(), b.clone());
                    }
                    if let Some(len) = caller_env.len_cache.get(root) {
                        cenv.len_cache.insert(param_loc, len.clone());
                    }
                    if let Some(&alen) = caller_env.local_array_len.get(root) {
                        cenv.local_array_len.insert(param_loc, alen);
                    }
                    if let Some(cv) = caller_env.cell_val.get(&(*root, None)) {
                        cenv.cell_val.insert((param_loc, None), cv.clone());
                    }
                    for (k, v) in &caller_env.declared {
                        caller_decls.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                    for (fi, f) in fields.iter().enumerate() {
                        let callee_fi = FieldIdx(fi as u32);
                        let Some(&caller_fi) =
                            caller_env.adt_field_names.get(&(*root, f.name.clone()))
                        else {
                            return Err(ExprError::Unsupported(format!(
                                "cannot inline `{}`: missing caller field `{}` for struct/ref argument #{param_idx}",
                                callee_fn.name, f.name
                            )));
                        };
                        let Some(val) = caller_env.field_expr.get(&(*root, caller_fi)) else {
                            return Err(ExprError::Unsupported(format!(
                                "cannot inline `{}`: untracked caller field `{}` for struct/ref argument #{param_idx}",
                                callee_fn.name, f.name
                            )));
                        };
                        cenv.field_expr.insert((param_loc, callee_fi), val.clone());
                        if let Some(b) = caller_env.sym_bounds.get(val) {
                            cenv.sym_bounds.insert(val.clone(), b.clone());
                        }
                        if let Some(&alen) = caller_env.field_array_len.get(&(*root, caller_fi)) {
                            cenv.field_array_len.insert((param_loc, callee_fi), alen);
                        }
                        if let Some(cv) = caller_env.cell_val.get(&(*root, Some(caller_fi))) {
                            cenv.cell_val
                                .insert((param_loc, Some(callee_fi)), cv.clone());
                        }
                    }
                }
                InlineArg::Place {
                    env: caller_env,
                    base_smt,
                    root_local: None,
                    field_chain_base_smt: Some(parent_smt),
                } => {
                    cenv.local_expr.insert(param_loc, base_smt.clone());
                    for (k, v) in &caller_env.declared {
                        caller_decls.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                    for (fi, f) in fields.iter().enumerate() {
                        if crate::verify::cell_inner_ty_info(&ir.tys, f.ty).is_some() {
                            return Err(ExprError::Unsupported(format!(
                                "cannot inline `{}`: nested interior-mutable field `{}` on projected argument #{param_idx}",
                                callee_fn.name, f.name
                            )));
                        }
                        let callee_fi = FieldIdx(fi as u32);
                        let proj_sym = crate::verify::injective_field_proj_sym(parent_smt, &f.name);
                        let sort = crate::verify::smt_sort_for_ir_ty(&ir.tys, f.ty).to_owned();
                        cenv.field_expr
                            .insert((param_loc, callee_fi), proj_sym.clone());
                        cenv.declared
                            .entry(proj_sym.clone())
                            .or_insert(sort.clone());
                        caller_decls.entry(proj_sym.clone()).or_insert(sort);
                        if let Some(TyKind::Int(ity)) = ir.tys.get(f.ty) {
                            let b = crate::verify::int_ty_bounds(*ity, pointer_width);
                            cenv.sym_bounds.insert(proj_sym, b);
                        }
                    }
                }
                InlineArg::SyntheticAdtPrefix(prefix) => {
                    for (fi, f) in fields.iter().enumerate() {
                        let callee_fi = FieldIdx(fi as u32);
                        let sym = format!("{prefix}_{}", sanitize_smt_ident(&f.name));
                        let sort = crate::verify::smt_sort_for_ir_ty(&ir.tys, f.ty).to_owned();
                        cenv.field_expr.insert((param_loc, callee_fi), sym.clone());
                        cenv.declared.entry(sym.clone()).or_insert(sort.clone());
                        out_declared.entry(sym).or_insert(sort);
                    }
                }
                InlineArg::Scalar(s) if fields.is_empty() => {
                    cenv.local_expr.insert(param_loc, s.clone());
                }
                _ => {
                    return Err(ExprError::Unsupported(format!(
                        "cannot inline `{}`: struct/reference argument #{param_idx} cannot be resolved to an exact caller object with tracked fields",
                        callee_fn.name
                    )));
                }
            }
        } else if param_is_cell {
            match arg {
                InlineArg::Place {
                    env: caller_env,
                    base_smt,
                    root_local: Some(root),
                    ..
                } if caller_env.cell_val.contains_key(&(*root, None)) => {
                    cenv.local_expr.insert(param_loc, base_smt.clone());
                    let cv = caller_env.cell_val[&(*root, None)].clone();
                    cenv.cell_val.insert((param_loc, None), cv);
                    for (k, v) in &caller_env.declared {
                        caller_decls.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                _ => {
                    return Err(ExprError::Unsupported(format!(
                        "cannot inline `{}`: Cell/SyncCell argument #{param_idx} cannot be resolved to a tracked caller cell",
                        callee_fn.name
                    )));
                }
            }
        } else {
            match arg {
                InlineArg::Scalar(s) => {
                    cenv.local_expr.insert(param_loc, s.clone());
                }
                InlineArg::Place {
                    env: caller_env,
                    base_smt,
                    root_local,
                    ..
                } => {
                    cenv.local_expr.insert(param_loc, base_smt.clone());
                    if let Some(b) = caller_env.sym_bounds.get(base_smt) {
                        cenv.sym_bounds.insert(base_smt.clone(), b.clone());
                    }
                    if let Some(root) = root_local {
                        if let Some(len) = caller_env.len_cache.get(root) {
                            cenv.len_cache.insert(param_loc, len.clone());
                        }
                        if let Some(&alen) = caller_env.local_array_len.get(root) {
                            cenv.local_array_len.insert(param_loc, alen);
                        }
                    }
                    for (k, v) in &caller_env.declared {
                        caller_decls.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                InlineArg::SyntheticAdtPrefix(prefix) => {
                    cenv.local_expr.insert(param_loc, prefix.clone());
                }
            }
        }
    }

    let mut collected_decls = caller_decls;
    let res = eval_pure_ir_block(
        ir,
        callee_fn,
        0,
        cenv,
        0,
        &mut BTreeSet::new(),
        &mut collected_decls,
    )?;
    export_referenced_declarations(
        &res.value_smt,
        &res.normal_guard_smt,
        &collected_decls,
        out_declared,
    );
    Ok(res)
}

/// Pure, loop-free Body-IR free-function evaluator producing BOTH its symbolic return SMT
/// expression AND its exact normal-execution guard (`GuardedInlineVal`).
pub(crate) fn inline_pure_fn_guarded_for_width(
    ir: &IrModule,
    callee_fn: &Function,
    arg_smts: &[String],
    elem_param_prefix: Option<&str>,
    pointer_width: u32,
    out_declared: &mut BTreeMap<String, String>,
) -> Result<GuardedInlineVal, ExprError> {
    let mut all_args =
        Vec::with_capacity(arg_smts.len() + usize::from(elem_param_prefix.is_some()));
    if let Some(prefix) = elem_param_prefix {
        all_args.push(InlineArg::SyntheticAdtPrefix(prefix.to_owned()));
    }
    for a in arg_smts {
        all_args.push(InlineArg::Scalar(a.clone()));
    }
    inline_pure_call_guarded(ir, callee_fn, &all_args, pointer_width, out_declared)
}

/// Total, loop-free Body-IR function evaluator for callers (`loops.rs`, `model_equiv.rs`) that
/// expect a single unconditional SMT predicate (such as `pick_row(r, tag)`).
/// Refuses to inline any function with a non-trivial trap/failure guard (`normal_guard_smt != "true"`).
pub(crate) fn inline_pure_fn_with_args_for_width(
    ir: &IrModule,
    callee_fn: &Function,
    arg_smts: &[String],
    elem_param_prefix: Option<&str>,
    pointer_width: u32,
    out_declared: &mut BTreeMap<String, String>,
) -> Option<String> {
    let guarded = inline_pure_fn_guarded_for_width(
        ir,
        callee_fn,
        arg_smts,
        elem_param_prefix,
        pointer_width,
        out_declared,
    )
    .ok()?;
    if guarded.normal_guard_smt != "true" {
        return None;
    }
    Some(guarded.value_smt)
}

fn is_trivially_droppable_ir_ty(ir: &IrModule, ty: TyId, depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    match ir.tys.get(ty) {
        Some(
            TyKind::Int(_)
            | TyKind::Bool
            | TyKind::Float(_)
            | TyKind::Unit
            | TyKind::Ref { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. },
        ) => true,
        Some(TyKind::Array { element, .. }) => {
            is_trivially_droppable_ir_ty(ir, *element, depth + 1)
        }
        Some(TyKind::Tuple(elems)) => elems
            .iter()
            .all(|t| is_trivially_droppable_ir_ty(ir, *t, depth + 1)),
        Some(TyKind::ErrorUnion { ok, err }) => {
            is_trivially_droppable_ir_ty(ir, *ok, depth + 1)
                && is_trivially_droppable_ir_ty(ir, *err, depth + 1)
        }
        Some(TyKind::Adt { adt, .. }) => {
            let def = ir.tys.adt(*adt);
            !def.user_drop && !def.is_linear
        }
        _ => false,
    }
}

fn eval_pure_ir_block(
    ir: &IrModule,
    func: &Function,
    bi: usize,
    mut env: SymEnv,
    depth: usize,
    visiting: &mut BTreeSet<usize>,
    collected_decls: &mut BTreeMap<String, String>,
) -> Result<GuardedInlineVal, ExprError> {
    if depth > 16 || !visiting.insert(bi) {
        return Err(ExprError::Unsupported(format!(
            "pure inlining of `{}` exceeded block depth or encountered a loop at bb{bi}",
            func.name
        )));
    }
    let Some(blk) = func.body.blocks.get(bi) else {
        visiting.remove(&bi);
        return Err(ExprError::Unsupported(format!(
            "pure inlining of `{}` referenced missing block bb{bi}",
            func.name
        )));
    };
    let mut block_guards: Vec<String> = Vec::new();
    for inst in &blk.instructions {
        if inst.kind.effects().contains(Effect::Suspend) {
            visiting.remove(&bi);
            return Err(ExprError::Unsupported(format!(
                "pure inlining of `{}` cannot handle suspending instruction",
                func.name
            )));
        }
        match &inst.kind {
            InstructionKind::Assign { dest, value } => {
                // Pure helpers must not mutate fields, projections, or closure captures.
                if dest.as_local().is_none() {
                    visiting.remove(&bi);
                    return Err(ExprError::Unsupported(format!(
                        "pure inlining of `{}` cannot mutate projected place `{dest:?}`",
                        func.name
                    )));
                }
                if matches!(
                    value,
                    Rvalue::PtrAdd { .. } | Rvalue::PtrCast { .. } | Rvalue::AddrOf { .. }
                ) {
                    visiting.remove(&bi);
                    return Err(ExprError::Unsupported(format!(
                        "pure inlining of `{}` cannot evaluate raw pointer rvalue `{value:?}`",
                        func.name
                    )));
                }
                match env.rvalue_trap_check(dest, value, func, ir) {
                    RvalueTrapCheck::NoTrap => {}
                    RvalueTrapCheck::Checked(_tag, guard_smt) => {
                        block_guards.push(guard_smt);
                    }
                    RvalueTrapCheck::Unsupported(_tag, reason) => {
                        visiting.remove(&bi);
                        return Err(ExprError::Unsupported(reason));
                    }
                }
                env.step_assign_with_ir(dest, value, Some(ir));
                if env.over_approximated || !env.pending_facts.is_empty() {
                    visiting.remove(&bi);
                    return Err(ExprError::Unsupported(format!(
                        "pure inlining of `{}` encountered over-approximated or symbolic-axiom rvalue",
                        func.name
                    )));
                }
            }
            InstructionKind::StorageLive(_)
            | InstructionKind::StorageDead(_)
            | InstructionKind::ScopeEnter(_)
            | InstructionKind::ScopeExit { .. }
            | InstructionKind::SyncEnter
            | InstructionKind::SyncExit => {}
            InstructionKind::Drop { place } => {
                let Some(loc) = place.as_local() else {
                    visiting.remove(&bi);
                    return Err(ExprError::Unsupported(format!(
                        "pure inlining of `{}` cannot drop non-local place",
                        func.name
                    )));
                };
                let trivially_droppable = func
                    .body
                    .locals
                    .get(loc.index())
                    .is_some_and(|ld| is_trivially_droppable_ir_ty(ir, ld.ty, 0));
                if !trivially_droppable {
                    visiting.remove(&bi);
                    return Err(ExprError::Unsupported(format!(
                        "pure inlining of `{}` cannot drop local `{loc:?}` with potential destructor effects",
                        func.name
                    )));
                }
            }
            InstructionKind::Replace { .. }
            | InstructionKind::Swap { .. }
            | InstructionKind::Abandon { .. }
            | InstructionKind::UnsafeEnter
            | InstructionKind::UnsafeExit
            | InstructionKind::SerialEnter { .. }
            | InstructionKind::SerialExit { .. }
            | InstructionKind::RegisterDefer { .. } => {
                visiting.remove(&bi);
                return Err(ExprError::Unsupported(format!(
                    "pure inlining of `{}` cannot handle effectful instruction `{:?}`",
                    func.name, inst.kind
                )));
            }
        }
    }
    if blk.terminator.effects().contains(Effect::Suspend) {
        visiting.remove(&bi);
        return Err(ExprError::Unsupported(format!(
            "pure inlining of `{}` cannot handle suspending terminator",
            func.name
        )));
    }
    for (k, v) in &env.declared {
        collected_decls
            .entry(k.clone())
            .or_insert_with(|| v.clone());
    }
    let pre_guard = conjoin_smt_guards(&block_guards);
    let res = match &blk.terminator {
        Terminator::Return { value } => {
            let value_smt = env.operand_smt(value);
            if value_smt.starts_with("fp_") {
                let ret_sort = crate::verify::smt_sort_for_ir_ty(&ir.tys, func.sig.result);
                collected_decls
                    .entry(value_smt.clone())
                    .or_insert_with(|| ret_sort.to_owned());
            }
            Ok(GuardedInlineVal {
                value_smt,
                normal_guard_smt: pre_guard,
            })
        }
        Terminator::Goto { target } => eval_pure_ir_block(
            ir,
            func,
            target.index(),
            env,
            depth + 1,
            visiting,
            collected_decls,
        )
        .map(|sub| GuardedInlineVal {
            value_smt: sub.value_smt,
            normal_guard_smt: conjoin_smt_guards(&[pre_guard, sub.normal_guard_smt]),
        }),
        Terminator::Assert {
            cond,
            expected,
            target,
            ..
        } => {
            let c = env.operand_smt(cond);
            let pass_guard = if *expected { c } else { format!("(not {c})") };
            let combined_pre = conjoin_smt_guards(&[pre_guard, pass_guard]);
            eval_pure_ir_block(
                ir,
                func,
                target.index(),
                env,
                depth + 1,
                visiting,
                collected_decls,
            )
            .map(|sub| GuardedInlineVal {
                value_smt: sub.value_smt,
                normal_guard_smt: conjoin_smt_guards(&[combined_pre, sub.normal_guard_smt]),
            })
        }
        Terminator::Switch {
            discr,
            arms,
            otherwise,
        } => {
            let d = env.operand_smt(discr);
            let is_bool = env.is_bool_operand(discr);
            let mut acc = eval_pure_ir_block(
                ir,
                func,
                otherwise.index(),
                env.clone(),
                depth + 1,
                visiting,
                collected_decls,
            )?;
            for (val, tgt) in arms.iter().rev() {
                let br = eval_pure_ir_block(
                    ir,
                    func,
                    tgt.index(),
                    env.clone(),
                    depth + 1,
                    visiting,
                    collected_decls,
                )?;
                let cond = if is_bool {
                    if *val != 0 {
                        d.clone()
                    } else {
                        format!("(not {d})")
                    }
                } else {
                    format!("(= {d} {val})")
                };
                acc.value_smt = format!("(ite {cond} {} {})", br.value_smt, acc.value_smt);
                if br.normal_guard_smt != acc.normal_guard_smt {
                    acc.normal_guard_smt = format!(
                        "(ite {cond} {} {})",
                        br.normal_guard_smt, acc.normal_guard_smt
                    );
                }
            }
            acc.normal_guard_smt = conjoin_smt_guards(&[pre_guard, acc.normal_guard_smt]);
            Ok(acc)
        }
        Terminator::Unreachable | Terminator::Trap(_) => {
            if let Some(dummy) = default_smt_val_for_ir_ty(ir, func.sig.result) {
                Ok(GuardedInlineVal {
                    value_smt: dummy,
                    normal_guard_smt: "false".to_owned(),
                })
            } else {
                Err(ExprError::Unsupported(format!(
                    "pure inlining of `{}` reached `Trap`/`Unreachable` on unsupported return type",
                    func.name
                )))
            }
        }
        Terminator::Call {
            callee: Callee::Intrinsic(_),
            ..
        }
        | Terminator::Call { .. } => Err(ExprError::Unsupported(format!(
            "pure inlining of `{}` does not support nested calls",
            func.name
        ))),
    };
    visiting.remove(&bi);
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smt::{SmtSolver, SmtVc, check_vc};

    #[test]
    fn r6_typed_quantifiers_enforce_machine_integer_bounds() {
        let mk_quant = |kind: FormalQuant, ty: &str, op: FormalBinOp, rhs: i64| FormalExpr::Quant {
            kind,
            var: "x".to_owned(),
            ty: ty.to_owned(),
            body: Box::new(FormalExpr::Binary {
                op,
                lhs: Box::new(FormalExpr::Ident("x".to_owned())),
                rhs: Box::new(FormalExpr::Int(FormalInt::from_i64(rhs))),
            }),
        };

        let cases = [
            (
                "exists_u8_eq_7",
                mk_quant(FormalQuant::Exists, "u8", FormalBinOp::Eq, 7),
                true,
            ),
            (
                "exists_u8_lt_0",
                mk_quant(FormalQuant::Exists, "u8", FormalBinOp::Lt, 0),
                false,
            ),
            (
                "exists_u8_eq_256",
                mk_quant(FormalQuant::Exists, "u8", FormalBinOp::Eq, 256),
                false,
            ),
            (
                "forall_u8_ge_0",
                mk_quant(FormalQuant::Forall, "u8", FormalBinOp::Ge, 0),
                true,
            ),
            (
                "forall_u8_le_255",
                mk_quant(FormalQuant::Forall, "u8", FormalBinOp::Le, 255),
                true,
            ),
            (
                "forall_i8_ge_neg128",
                mk_quant(FormalQuant::Forall, "i8", FormalBinOp::Ge, -128),
                true,
            ),
            (
                "exists_i8_eq_128",
                mk_quant(FormalQuant::Exists, "i8", FormalBinOp::Eq, 128),
                false,
            ),
        ];

        for (label, expr, expect_proved) in cases {
            let smt = eval_standalone_formal_expr(&expr).expect("encode typed quantifier");
            let vc = SmtVc {
                name: label.to_owned(),
                logic: "ALL".to_owned(),
                declarations: Vec::new(),
                hypotheses: vec!["true".to_owned()],
                conclusion: smt.clone(),
                allow_vacuous: false,
            };
            let res = check_vc(&vc, SmtSolver::Z3, false);
            assert_eq!(
                res.is_proved(false),
                expect_proved,
                "R6 `{label}` expected proved={expect_proved}, smt={smt}, res={res:?}"
            );
        }
    }

    #[test]
    fn r6_p0_2_typed_logic_ir_isolates_quantifier_capture_and_rejects_unresolved() {
        // 1. Unknown type `UnlistedType` MUST be rejected!
        let bad_ty = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "x".to_owned(),
            ty: "UnlistedType".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("x".to_owned())),
                rhs: Box::new(FormalExpr::Ident("x".to_owned())),
            }),
        };
        assert!(
            eval_standalone_formal_expr(&bad_ty).is_err(),
            "UnlistedType MUST be rejected by resolve_formal_ty!"
        );

        // 2. Capture avoidance: `result == x` inside `forall x: i64` when outer `result` is `x`
        //    MUST bind quantifier `x` to `__qvar_0_x` (distinct from program param `x`)!
        let env = SymEnv::default();
        let mut extra = BTreeMap::new();
        extra.insert("result".to_owned(), "x".to_owned());
        let mut decls = BTreeMap::new();
        decls.insert("x".to_owned(), "Int".to_owned());
        let mut ctx = FormalEvalCtx {
            cur: &env,
            entry: &env,
            func: None,
            ir: None,
            extra: &extra,
            contrib_deltas: None,
            declared: &mut decls,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let capture_expr = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "x".to_owned(),
            ty: "i64".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                rhs: Box::new(FormalExpr::Ident("x".to_owned())),
            }),
        };
        let smt = ctx.eval(&capture_expr).expect("encode capture test");
        assert!(
            smt.contains("qv0") && smt.contains("(= x qv0)"),
            "quantifier binder MUST NOT capture outer `x`, got: {smt}"
        );
        let vc = SmtVc {
            name: "p0_2_no_capture".to_owned(),
            logic: "ALL".to_owned(),
            declarations: vec!["(declare-const x Int)".to_owned()],
            hypotheses: vec!["true".to_owned()],
            conclusion: smt,
            allow_vacuous: false,
        };
        assert!(
            !check_vc(&vc, SmtSolver::Z3, false).is_proved(false),
            "`forall x: i64, result == x` with `result == x` MUST be refuted!"
        );

        // 2b. Quantifier collision resistance when outer param is literally named `__qvar_0_k` or `qv0`.
        let mut extra_q = BTreeMap::new();
        extra_q.insert("result".to_owned(), "qv0".to_owned());
        let mut decls_q = BTreeMap::new();
        decls_q.insert("qv0".to_owned(), "Int".to_owned());
        let mut ctx_q = FormalEvalCtx {
            cur: &env,
            entry: &env,
            func: None,
            ir: None,
            extra: &extra_q,
            contrib_deltas: None,
            declared: &mut decls_q,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let collide_expr = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "k".to_owned(),
            ty: "i64".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident("result".to_owned())),
                rhs: Box::new(FormalExpr::Ident("k".to_owned())),
            }),
        };
        let smt_q = ctx_q.eval(&collide_expr).expect("encode collide test");
        assert!(
            smt_q.contains("qv1") && smt_q.contains("(= qv0 qv1)"),
            "quantifier binder MUST skip colliding `qv0` and bind `qv1`, got: {smt_q}"
        );

        // 3. Unresolved identifier `missing == missing` MUST be rejected when `allow_standalone_idents == false`!
        let missing_expr = FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs: Box::new(FormalExpr::Ident("missing".to_owned())),
            rhs: Box::new(FormalExpr::Ident("missing".to_owned())),
        };
        assert!(
            matches!(
                ctx.lower_and_emit(&missing_expr),
                Err(ExprError::NameOrType(_))
            ),
            "unresolved `missing == missing` MUST be rejected with NameOrType!"
        );
    }

    #[test]
    fn v3_old_result_binding_requires_entry_parameter() {
        use zil_base::{FileId, Span};
        use zil_ir::body::{
            Block, Body, FnRole, FnSig, LocalDecl, Operand, ParamEnv, Place, ResumeMode, TyTable,
        };

        let sp = Span::new(FileId(0), 0, 0);
        let mut tys = TyTable::new();
        let ty_i32 = tys.intern(TyKind::Int(IntTy::I32));
        let ir = IrModule {
            target: Default::default(),
            tys,
            functions: Vec::new(),
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };

        let mk_fn = |param_name: &str| Function {
            name: "f".to_owned(),
            sig: FnSig {
                params: vec![ty_i32],
                result: ty_i32,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body: Body {
                param_count: 1,
                locals: vec![LocalDecl {
                    ty: ty_i32,
                    name: Some(param_name.to_owned()),
                }],
                captures: Vec::new(),
                closure: None,
                result: ty_i32,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![Block {
                    instructions: Vec::new(),
                    terminator: Terminator::Return {
                        value: Operand::Copy(Place::local(Local(0))),
                    },
                    terminator_span: sp,
                }],
            },
        };

        let old_res = FormalExpr::Old(Box::new(FormalExpr::Ident("result".to_owned())));

        // Case 1: Function param is `x` (NO entry param named `result`): `old(result)` MUST fail!
        let f_no_res = mk_fn("x");
        let env_no_res = SymEnv::from_function_with_width(&f_no_res, &ir, 64);
        let mut extra = BTreeMap::new();
        extra.insert("result".to_owned(), "ret_sym".to_owned());
        let mut decls = env_no_res.declared.clone();
        decls.insert("ret_sym".to_owned(), "Int".to_owned());
        let mut ctx = FormalEvalCtx {
            cur: &env_no_res,
            entry: &env_no_res,
            func: Some(&f_no_res),
            ir: Some(&ir),
            extra: &extra,
            contrib_deltas: None,
            declared: &mut decls,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let err = ctx
            .lower_to_logic(&old_res)
            .expect_err("old(result) MUST fail when no entry parameter is named `result`");
        assert!(
            matches!(err, ExprError::NameOrType(ref m) if m.contains("old(result)")),
            "expected old(result) NameOrType error, got: {err:?}"
        );

        // Case 2: Function HAS an entry param named `result`: `old(result)` resolves to entry param!
        let f_with_res = mk_fn("result");
        let env_with_res = SymEnv::from_function_with_width(&f_with_res, &ir, 64);
        let mut decls2 = env_with_res.declared.clone();
        decls2.insert("ret_sym".to_owned(), "Int".to_owned());
        let mut ctx2 = FormalEvalCtx {
            cur: &env_with_res,
            entry: &env_with_res,
            func: Some(&f_with_res),
            ir: Some(&ir),
            extra: &extra,
            contrib_deltas: None,
            declared: &mut decls2,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let lowered = ctx2
            .lower_to_logic(&old_res)
            .expect("old(result) MUST bind to entry param named `result`");
        let smt = lowered.emit_smt();
        assert_ne!(
            smt, "ret_sym",
            "old(result) must resolve to entry param, not return value!"
        );
    }

    #[test]
    fn v3_wrapping_and_bitwise_require_concrete_machine_type() {
        // Pure MathInt `1 +% 2` MUST be rejected (cannot guess machine width).
        let math_wrap = FormalExpr::Binary {
            op: FormalBinOp::WrappingAdd,
            lhs: Box::new(FormalExpr::Int(FormalInt::from_i64(1))),
            rhs: Box::new(FormalExpr::Int(FormalInt::from_i64(2))),
        };
        assert!(
            eval_standalone_formal_expr(&math_wrap).is_err(),
            "wrapping add on pure MathInt literals MUST fail!"
        );

        // Concrete machine var `forall x: u8, (x +% 1) >= 0` MUST succeed!
        let typed_wrap = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "x".to_owned(),
            ty: "u8".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Ge,
                lhs: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::WrappingAdd,
                    lhs: Box::new(FormalExpr::Ident("x".to_owned())),
                    rhs: Box::new(FormalExpr::Int(FormalInt::from_i64(1))),
                }),
                rhs: Box::new(FormalExpr::Int(FormalInt::from_i64(0))),
            }),
        };
        assert!(
            eval_standalone_formal_expr(&typed_wrap).is_ok(),
            "wrapping add on concrete u8 + representable literal MUST succeed"
        );

        // Out-of-range literal `forall x: u8, (x +% 256) >= 0` MUST fail!
        let oob_wrap = FormalExpr::Quant {
            kind: FormalQuant::Forall,
            var: "x".to_owned(),
            ty: "u8".to_owned(),
            body: Box::new(FormalExpr::Binary {
                op: FormalBinOp::Ge,
                lhs: Box::new(FormalExpr::Binary {
                    op: FormalBinOp::WrappingAdd,
                    lhs: Box::new(FormalExpr::Ident("x".to_owned())),
                    rhs: Box::new(FormalExpr::Int(FormalInt::from_i64(256))),
                }),
                rhs: Box::new(FormalExpr::Int(FormalInt::from_i64(0))),
            }),
        };
        assert!(
            eval_standalone_formal_expr(&oob_wrap).is_err(),
            "wrapping add with out-of-range literal 256 for u8 MUST fail!"
        );
    }

    #[test]
    fn v3_float_and_array_logic_ty_never_map_to_unknown() {
        use zil_ir::body::{FloatTy, TyTable};

        let mut tys = TyTable::new();
        let f32_id = tys.intern(TyKind::Float(FloatTy::F32));
        let f64_id = tys.intern(TyKind::Float(FloatTy::F64));
        let u8_id = tys.intern(TyKind::Int(IntTy::U8));
        let arr_id = tys.intern(TyKind::Array {
            element: u8_id,
            length: 16,
        });
        let ir = IrModule {
            target: Default::default(),
            tys,
            functions: Vec::new(),
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };
        assert_eq!(
            logic_ty_from_ir(&ir, f32_id),
            LogicTy::Float(FloatWidth::F32)
        );
        assert_eq!(
            logic_ty_from_ir(&ir, f64_id),
            LogicTy::Float(FloatWidth::F64)
        );
        assert_eq!(
            logic_ty_from_ir(&ir, arr_id),
            LogicTy::Array {
                elem: Box::new(LogicTy::Int(IntWidth::U8)),
                len: 16,
            }
        );
        assert_eq!(
            resolve_formal_ty("f64", None),
            Ok(LogicTy::Float(FloatWidth::F64))
        );
        assert_eq!(
            resolve_formal_ty("[u8; 4]", None),
            Ok(LogicTy::Array {
                elem: Box::new(LogicTy::Int(IntWidth::U8)),
                len: 4,
            })
        );
    }

    #[test]
    fn pure_inliner_rejects_replace_swap_and_capture_matching_slice() {
        use zil_base::{FileId, Span};
        use zil_ir::body::{
            Block, Body, ConstValue, FnRole, FnSig, Instruction, LocalDecl, Operand, ParamEnv,
            Place, PlaceRoot, ResumeMode, Rvalue, TyTable,
        };

        let sp = Span::new(FileId(0), 0, 0);
        let mut tys = TyTable::new();
        let ty_i64 = tys.intern(TyKind::Int(IntTy::I64));

        let make_fn = |inst: InstructionKind| Function {
            name: "mut_helper".to_owned(),
            sig: FnSig {
                params: vec![ty_i64],
                result: ty_i64,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body: Body {
                param_count: 1,
                locals: vec![
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("x".to_owned()),
                    },
                    LocalDecl {
                        ty: ty_i64,
                        name: Some("old".to_owned()),
                    },
                ],
                captures: Vec::new(),
                closure: None,
                result: ty_i64,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![Block {
                    instructions: vec![Instruction {
                        kind: inst,
                        span: sp,
                    }],
                    terminator: Terminator::Return {
                        value: Operand::Copy(Place::local(Local(0))),
                    },
                    terminator_span: sp,
                }],
            },
        };

        let ir = IrModule {
            target: Default::default(),
            tys,
            functions: Vec::new(),
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };

        let fn_replace = make_fn(InstructionKind::Replace {
            place: Place::local(Local(0)),
            value: Operand::Const(ConstValue::Int {
                ty: IntTy::I64,
                bits: 99,
            }),
            old: Local(1),
        });
        let fn_swap = make_fn(InstructionKind::Swap {
            left: Place::local(Local(0)),
            right: Place::local(Local(1)),
        });
        let fn_capture = make_fn(InstructionKind::Assign {
            dest: Place {
                root: PlaceRoot::Capture(0),
                projections: Vec::new(),
            },
            value: Rvalue::Use(Operand::Const(ConstValue::Int {
                ty: IntTy::I64,
                bits: 1,
            })),
        });

        let args = vec!["arg0".to_owned()];
        for (label, f) in [
            ("Replace", &fn_replace),
            ("Swap", &fn_swap),
            ("Capture", &fn_capture),
        ] {
            assert!(
                !crate::reuse::is_pure_inlinable_ir_fn(f),
                "{label} must disqualify is_pure_inlinable_ir_fn"
            );
            let mut decls = BTreeMap::new();
            assert!(
                inline_pure_fn_with_args_for_width(&ir, f, &args, None, 64, &mut decls).is_none(),
                "{label} must be rejected by eval_pure_ir_block"
            );
        }
    }

    #[test]
    fn r4_p0_2_recursive_type_resolution_and_compat_matrix() {
        use zil_ir::body::{AdtDef, AdtKind, TyTable};

        // 1. Nested arrays, slices of arrays `[[i32; 2]]`, tuples, and error unions parse cleanly.
        let nested_arr = resolve_formal_ty("[[i32; 2]; 3]", None).expect("nested array");
        assert_eq!(
            nested_arr,
            LogicTy::Array {
                elem: Box::new(LogicTy::Array {
                    elem: Box::new(LogicTy::Int(IntWidth::I32)),
                    len: 2,
                }),
                len: 3,
            }
        );
        let slice_of_arr = resolve_formal_ty("[[i32; 2]]", None).expect("slice of fixed array");
        assert_eq!(
            slice_of_arr,
            LogicTy::Seq(Box::new(LogicTy::Array {
                elem: Box::new(LogicTy::Int(IntWidth::I32)),
                len: 2,
            }))
        );
        let tup = resolve_formal_ty("(i32, bool)", None).expect("tuple");
        assert_eq!(
            tup,
            LogicTy::Tuple(vec![LogicTy::Int(IntWidth::I32), LogicTy::Bool])
        );

        // 2. Multi-module same-short-name ADTs (`m1.Item` vs `m2.Item`) reject unqualified ambiguity
        //    and NEVER compare equal via short name!
        let mut tys = TyTable::default();
        tys.add_adt(AdtDef {
            name: "m1.Item".to_owned(),
            kind: AdtKind::Record,
            type_params: 0,
            region_params: 0,
            variants: Vec::new(),
            user_drop: false,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            min_align: None,
        });
        tys.add_adt(AdtDef {
            name: "m2.Item".to_owned(),
            kind: AdtKind::Record,
            type_params: 0,
            region_params: 0,
            variants: Vec::new(),
            user_drop: false,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            min_align: None,
        });
        tys.add_adt(AdtDef {
            name: "Pair".to_owned(),
            kind: AdtKind::Record,
            type_params: 2,
            region_params: 0,
            variants: Vec::new(),
            user_drop: false,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            min_align: None,
        });
        let ir = IrModule {
            target: Default::default(),
            tys,
            functions: Vec::new(),
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };
        assert!(
            resolve_formal_ty("Item", Some(&ir)).is_err(),
            "ambiguous unqualified `Item` MUST be rejected"
        );
        let m1_item = resolve_formal_ty("m1.Item", Some(&ir)).expect("m1.Item");
        let m2_item = resolve_formal_ty("m2.Item", Some(&ir)).expect("m2.Item");
        assert!(!is_call_arg_ty_compat(&m1_item, &m2_item, false, false));
        assert!(is_call_arg_ty_compat(&m1_item, &m1_item, false, false));

        // 3. Generic instantiations preserve concrete type args and reject mismatches.
        let pair_ib = resolve_formal_ty("Pair<i32, bool>", Some(&ir)).expect("Pair<i32, bool>");
        let pair_ii = resolve_formal_ty("Pair<i32, i32>", Some(&ir)).expect("Pair<i32, i32>");
        assert!(!is_call_arg_ty_compat(&pair_ib, &pair_ii, false, false));
        assert!(is_call_arg_ty_compat(&pair_ii, &pair_ii, false, false));

        // 4. Fixed-size array / slice / equality compatibility matrix.
        let arr_i32_2 = resolve_formal_ty("[i32; 2]", None).unwrap();
        let arr_i32_3 = resolve_formal_ty("[i32; 3]", None).unwrap();
        let arr_bool_2 = resolve_formal_ty("[bool; 2]", None).unwrap();
        let arr_u8_2 = resolve_formal_ty("[u8; 2]", None).unwrap();
        let seq_i32 = resolve_formal_ty("[i32]", None).unwrap();

        assert!(!is_call_arg_ty_compat(&arr_i32_2, &arr_i32_3, false, false));
        assert!(!is_call_arg_ty_compat(
            &arr_i32_2,
            &arr_bool_2,
            false,
            false
        ));
        assert!(!is_call_arg_ty_compat(&arr_i32_2, &arr_u8_2, false, false));
        assert!(!is_call_arg_ty_compat(&seq_i32, &arr_i32_2, false, false));
        assert!(!is_call_arg_ty_compat(&arr_bool_2, &seq_i32, false, false));
        assert!(is_call_arg_ty_compat(&arr_i32_2, &seq_i32, false, false));
        assert!(!arr_i32_2.is_eq_compat(&arr_i32_3, false));
        assert!(!arr_i32_2.is_eq_compat(&arr_bool_2, false));
        assert!(!arr_i32_2.is_eq_compat(&arr_u8_2, false));
    }
}
