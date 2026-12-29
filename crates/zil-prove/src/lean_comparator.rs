//! Level-4 Lean 4 Exporter, Real `lean` Executor, and 5-Check External Proof Comparator.
//!
//! Guarantees that external proofs (Lean 4 / future AnTT) NEVER become an unchecked
//! blind spot by enforcing five independent checks before admitting a theorem into
//! `TrustLedger::lean_checked_theorems`:
//! 0. **Theorem Name & On-Disk File Integrity**: verifies `receipt.theorem_name == exported.name`,
//!    the exported `.lean` file actually exists on disk, and its live SHA-256 matches both
//!    `exported.lean_source_sha256` and `receipt.checked_file_sha256`.
//! 1. **Structural Statement AST Equality**: exact match between ZIL `SpecIR` theorem
//!    statement and exported Lean 4 theorem statement (rejects weakened statements).
//! 2. **Transitive Definition Fingerprint Lock**: SHA-256 fingerprint over every
//!    referenced `#model` / helper definition (rejects tampered definitions).
//! 3. **Axiom Whitelist Audit**: rejects `sorryAx`, `Lean.ofReduceBool`, `Lean.trustCompiler`,
//!    or any non-whitelisted axiom (only standard Lean core axioms `propext`,
//!    `Classical.choice`, `Quot.sound` are permitted).
//! 4. **Real Execution & Exit Status**: `run_lean_verifier` invokes the real `lean` binary on
//!    `exported.file_path` (returning `ComparatorError::LeanBinaryNotFound` if `lean` is absent —
//!    NEVER faking `proof_object_checked = true` without executing Lean!).

use crate::expr::IntWidth;
use crate::ledger::ProofRecord;
use crate::numeric_ops::{BinOpNormalGuard, UnOpNormalGuard};
use crate::reuse::{
    PROOF_CACHE_ABI_VERSION, PROOF_ENCODER_VERSION, PROOF_KERNEL_VERSION, ProofOrigin,
    ProofReuseCache, ProofReuseStats, normalize_pointer_width,
};
use crate::spec_ir::{SpecModule, spec_clause_key};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use zil_base::{CancellationToken, Fingerprint, FingerprintBuilder};
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp as IrBinOp, ConstValue, Function as IrFunction, InstructionKind, IntTy, Local,
    Module as IrModule, Operand, Rvalue, Terminator, TyKind, UnOp as IrUnOp,
};
use zil_syntax::formal::{
    FormalBinOp, FormalClause, FormalExpr, FormalInt, FormalQuant, FormalUnOp, ModelFnDecl,
};

/// Standard Lean 4 foundational axioms permitted by the Comparator whitelist.
const ALLOWED_LEAN_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedLeanTheorem {
    pub name: String,
    /// Canonical ledger obligation name (e.g. `lemma::foo`, `lemma::law::assoc`, `spec_clause_key`).
    pub root_obligation: String,
    /// Exact Lean 4 proposition type verified via `#check (@<lean_name> : <expected_lean_type>)`.
    pub expected_lean_type: String,
    pub file_path: PathBuf,
    pub canonical_statement: String,
    pub statement_fp: String,
    pub transitive_defs_fp: String,
    pub lean_source_sha256: String,
    pub lean_source: String,
    /// Canonical `model::*` obligation IDs faithfully emitted into this Lean file's definitions.
    pub exported_model_obligations: Vec<String>,
}

/// Result of strict per-root Lean 4 export (`#lemma`, `#law`, and supported `#spec` clauses).
#[derive(Clone, Debug, Default)]
pub struct LeanStrictExport {
    pub exported: Vec<ExportedLeanTheorem>,
    /// Root obligations that could not be exported to Lean 4 (`(root_obligation, reason)`).
    pub skipped_unsupported: Vec<(String, String)>,
    /// Spec/typing/domain/unsupported-`ghost var` errors detected during Lean export
    /// (`(obligation_name, reason)` -> recorded as `FailureKind::SpecOrInputError`).
    pub spec_errors: Vec<(String, String)>,
}

/// Receipt produced by executing the external Lean 4 verifier (`run_lean_verifier`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeanProofReceipt {
    pub theorem_name: String,
    pub checked_statement: String,
    pub checked_defs_fp: String,
    pub checked_file_sha256: String,
    pub used_axioms: Vec<String>,
    pub exit_code: i32,
    /// Must be `true` (set exclusively by genuine `lean` process execution).
    pub executed_lean_binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComparatorError {
    TheoremNameMismatch { expected: String, actual: String },
    ExportedFileMissing { path: PathBuf },
    ExportedFileTampered { expected: String, actual: String },
    StatementMismatch { expected: String, actual: String },
    DefinitionFingerprintMismatch { expected: String, actual: String },
    ForbiddenAxiom { axiom: String },
    NonZeroExit { exit_code: i32 },
    Timeout { timeout_ms: u64, detail: String },
    Cancelled,
    UnverifiedExecution,
    LeanBinaryNotFound { detail: String },
}

impl std::fmt::Display for ComparatorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ComparatorError::TheoremNameMismatch { expected, actual } => write!(
                f,
                "[Lean Comparator Check 0] theorem name mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::ExportedFileMissing { path } => write!(
                f,
                "[Lean Comparator Check 0] exported Lean file missing on disk: {}",
                path.display()
            ),
            ComparatorError::ExportedFileTampered { expected, actual } => write!(
                f,
                "[Lean Comparator Check 0] exported Lean file SHA-256 mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::StatementMismatch { expected, actual } => write!(
                f,
                "[Lean Comparator Check 1] statement AST mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::DefinitionFingerprintMismatch { expected, actual } => write!(
                f,
                "[Lean Comparator Check 2] transitive definition SHA-256 mismatch: expected `{expected}`, got `{actual}`"
            ),
            ComparatorError::ForbiddenAxiom { axiom } => write!(
                f,
                "[Lean Comparator Check 3] forbidden Lean axiom `{axiom}` (e.g. sorryAx / trustCompiler)"
            ),
            ComparatorError::NonZeroExit { exit_code } => write!(
                f,
                "[Lean Comparator Check 4] external Lean checker exited with status {exit_code}"
            ),
            ComparatorError::Timeout { timeout_ms, detail } => write!(
                f,
                "[Lean Comparator Check 4] external Lean checker timed out after {timeout_ms}ms: {detail}"
            ),
            ComparatorError::Cancelled => {
                write!(f, "[Lean Comparator] external Lean verification cancelled")
            }
            ComparatorError::UnverifiedExecution => write!(
                f,
                "[Lean Comparator Check 4] receipt was not produced by executing the external `lean` binary"
            ),
            ComparatorError::LeanBinaryNotFound { detail } => write!(
                f,
                "[Lean Comparator] external `lean` binary unavailable: {detail}"
            ),
        }
    }
}

const LEAN_RESERVED_KEYWORDS: &[&str] = &[
    "sorry",
    "axiom",
    "theorem",
    "def",
    "structure",
    "inductive",
    "import",
    "namespace",
    "end",
    "by",
    "open",
    "set_option",
    "variable",
    "universe",
    "example",
    "opaque",
    "private",
    "protected",
    "noncomputable",
    "unsafe",
    "partial",
    "macro",
    "syntax",
    "elab",
    "infix",
    "prefix",
    "postfix",
    "where",
    "let",
    "in",
    "if",
    "then",
    "else",
    "match",
    "with",
    "fun",
    "forall",
];

fn is_valid_lean_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !LEAN_RESERVED_KEYWORDS.contains(&s)
}

/// Injectively maps a ZIL declaration name (possibly module-qualified like `mod_a.split`)
/// into a single valid Lean 4 identifier.
///
/// Simple single-segment names without `.`, `::`, or `__q_` remain unchanged; qualified or
/// separator-bearing names receive a deterministic hash disambiguator so distinct ZIL names
/// (`a.b` vs `a_b`) never collide or overwrite one another's `.lean` files.
fn lean_decl_name(name: &str) -> String {
    if !name.contains('.') && !name.contains("::") && !name.contains("__q_") {
        return name.to_owned();
    }
    let sanitized: String = name
        .replace("::", "_")
        .replace('.', "_")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fp = Fingerprint::of(name.as_bytes()).to_hex();
    format!("{sanitized}__q_{}", &fp[..12])
}

fn escape_lean_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_prop_expr(e: &FormalExpr) -> bool {
    matches!(
        e,
        FormalExpr::Binary {
            op: FormalBinOp::Eq
                | FormalBinOp::Ne
                | FormalBinOp::Lt
                | FormalBinOp::Le
                | FormalBinOp::Gt
                | FormalBinOp::Ge
                | FormalBinOp::And
                | FormalBinOp::Or
                | FormalBinOp::Implies
                | FormalBinOp::Iff,
            ..
        } | FormalExpr::Quant { .. }
    )
}

fn render_lean_bool_expr_with_width(e: &FormalExpr, pw: u32) -> String {
    if is_prop_expr(e) {
        format!("(decide {})", render_lean_expr_with_width(e, pw))
    } else if let FormalExpr::Unary {
        op: FormalUnOp::Not,
        expr,
    } = e
        && is_prop_expr(expr)
    {
        format!("(!({}))", render_lean_bool_expr_with_width(expr, pw))
    } else {
        render_lean_expr_with_width(e, pw)
    }
}

/// Renders a ZIL type string to Lean 4 type + optional exact machine integer inclusive range.
/// Rejects unsupported floating-point types (`f32`/`f64`) cleanly instead of erasing them to `Int`.
fn try_render_lean_type(
    ty: &str,
    pw: u32,
    allow_custom_ident: bool,
) -> Result<(String, Option<(FormalInt, FormalInt)>), String> {
    let t = ty.trim();
    if let Some(inner) = t
        .strip_prefix("Seq<")
        .and_then(|s| s.strip_suffix('>'))
        .or_else(|| t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')))
        .or_else(|| {
            t.strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .filter(|inner| !inner.contains(';'))
        })
    {
        let (inner_lean, _) = try_render_lean_type(inner, pw, allow_custom_ident)?;
        let wrapped = if inner_lean.contains(' ') {
            format!("List ({inner_lean})")
        } else {
            format!("List {inner_lean}")
        };
        return Ok((wrapped, None));
    }
    let width = match t {
        "u8" => Some(IntWidth::U8),
        "i8" => Some(IntWidth::I8),
        "u16" => Some(IntWidth::U16),
        "i16" => Some(IntWidth::I16),
        "u32" => Some(IntWidth::U32),
        "i32" => Some(IntWidth::I32),
        "u64" => Some(IntWidth::U64),
        "i64" => Some(IntWidth::I64),
        "usize" => Some(IntWidth::Usize),
        "isize" => Some(IntWidth::Isize),
        "Int" | "" => Some(IntWidth::MathInt),
        _ => None,
    };
    if let Some(w) = width {
        return Ok(("Int".to_owned(), w.bounds(pw)));
    }
    match t {
        "bool" => Ok(("Bool".to_owned(), None)),
        "String" | "str" => Ok(("String".to_owned(), None)),
        "f32" | "f64" => Err(format!(
            "floating-point type `{t}` is not supported in Lean 4 export (refusing unsound Int erasure)"
        )),
        other => {
            if allow_custom_ident && is_valid_lean_ident(other) {
                Ok((other.to_owned(), None))
            } else {
                Err(format!(
                    "type `{other}` is not supported in strict Lean 4 export"
                ))
            }
        }
    }
}

fn render_lean_range_hyp(var: &str, lo: &FormalInt, hi: &FormalInt) -> String {
    format!(
        "(({} ≤ {var}) ∧ ({var} ≤ {}))",
        lo.to_lean_str(),
        hi.to_lean_str()
    )
}

fn render_lean_type_for_width(ty: &str, pw: u32) -> String {
    try_render_lean_type(ty, pw, true)
        .map(|(s, _)| s)
        .unwrap_or_else(|_| ty.trim().to_owned())
}

/// Renders a named `FormalExpr` into clean, idiomatic Lean 4 syntax preserving ZIL semantics
/// (including truncating-toward-zero `Int.tdiv` / `Int.tmod`, exact `FormalInt` literals,
/// machine integer quantifier bounds, and escaped string literals).
pub fn render_lean_expr(e: &FormalExpr) -> String {
    render_lean_expr_with_width(e, 64)
}

fn render_lean_expr_with_width(e: &FormalExpr, pw: u32) -> String {
    match e {
        FormalExpr::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        FormalExpr::Int(v) => v.to_lean_str(),
        FormalExpr::Str(s) => escape_lean_string(s),
        FormalExpr::Ident(id) => id.clone(),
        FormalExpr::EmptySeq => "[]".to_owned(),
        FormalExpr::ListLit(xs) => {
            let parts: Vec<String> = xs
                .iter()
                .map(|x| render_lean_expr_with_width(x, pw))
                .collect();
            format!("[{}]", parts.join(", "))
        }
        FormalExpr::Unary { op, expr } => {
            let inner = render_lean_expr_with_width(expr, pw);
            match op {
                FormalUnOp::Not => {
                    if is_prop_expr(expr) {
                        format!("(¬ {inner})")
                    } else {
                        format!("(!({inner}))")
                    }
                }
                FormalUnOp::Neg | FormalUnOp::WrappingNeg => format!("(-({inner}))"),
                FormalUnOp::BitNot => format!("(~~~({inner}))"),
            }
        }
        FormalExpr::Cast { expr, ty } => {
            format!(
                "(({}) : {})",
                render_lean_expr_with_width(expr, pw),
                render_lean_type_for_width(ty, pw)
            )
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = render_lean_expr_with_width(lhs, pw);
            let r = render_lean_expr_with_width(rhs, pw);
            match op {
                // ZIL `/` and `%` truncate toward zero (`Int.tdiv` / `Int.tmod`),
                // whereas Lean 4 core `/` and `%` on `Int` are Euclidean (`ediv`/`emod`).
                FormalBinOp::Div => format!("(Int.tdiv {l} {r})"),
                FormalBinOp::Mod => format!("(Int.tmod {l} {r})"),
                _ => {
                    let sym = match op {
                        FormalBinOp::Add | FormalBinOp::WrappingAdd => "+",
                        FormalBinOp::Sub | FormalBinOp::WrappingSub => "-",
                        FormalBinOp::Mul | FormalBinOp::WrappingMul => "*",
                        FormalBinOp::BitAnd => "&&&",
                        FormalBinOp::BitOr => "|||",
                        FormalBinOp::BitXor => "^^^",
                        FormalBinOp::Shl => "<<<",
                        FormalBinOp::Shr => ">>>",
                        FormalBinOp::Concat => "++",
                        FormalBinOp::Eq => "=",
                        FormalBinOp::Ne => "≠",
                        FormalBinOp::Lt => "<",
                        FormalBinOp::Le => "≤",
                        FormalBinOp::Gt => ">",
                        FormalBinOp::Ge => "≥",
                        FormalBinOp::And => "∧",
                        FormalBinOp::Or => "∨",
                        FormalBinOp::Implies => "→",
                        FormalBinOp::Iff => "↔",
                        FormalBinOp::Div | FormalBinOp::Mod => unreachable!(),
                    };
                    format!("({l} {sym} {r})")
                }
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => format!(
            "(if {} then {} else {})",
            render_lean_expr_with_width(cond, pw),
            render_lean_expr_with_width(then_br, pw),
            render_lean_expr_with_width(else_br, pw)
        ),
        FormalExpr::Field { base, name } => {
            format!("{}.{name}", render_lean_expr_with_width(base, pw))
        }
        FormalExpr::Deref(base) => render_lean_expr_with_width(base, pw),
        FormalExpr::Index { base, index } => {
            format!(
                "{}[{}]!",
                render_lean_expr_with_width(base, pw),
                render_lean_expr_with_width(index, pw)
            )
        }
        FormalExpr::Slice { base, start, end } => {
            let b = render_lean_expr_with_width(base, pw);
            let s = start
                .as_ref()
                .map(|x| render_lean_expr_with_width(x, pw))
                .unwrap_or_else(|| "0".to_owned());
            let e_str = end
                .as_ref()
                .map(|x| render_lean_expr_with_width(x, pw))
                .unwrap_or_else(|| format!("{b}.length"));
            format!("({b}.drop {s}).take ({e_str} - {s})")
        }
        FormalExpr::Call { callee, args } => {
            let fn_name = lean_decl_name(callee);
            if args.is_empty() {
                fn_name
            } else {
                let parts: Vec<String> = args
                    .iter()
                    .map(|a| render_lean_expr_with_width(a, pw))
                    .collect();
                format!("({fn_name} {})", parts.join(" "))
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let r = render_lean_expr_with_width(receiver, pw);
            match method.as_str() {
                "filter" if args.len() == 1 => {
                    let pred = match &args[0] {
                        FormalExpr::Lambda { params, body } => {
                            format!(
                                "(fun {} => {})",
                                params.join(" "),
                                render_lean_bool_expr_with_width(body, pw)
                            )
                        }
                        other => render_lean_expr_with_width(other, pw),
                    };
                    format!("(List.filter ({pred}) {r})")
                }
                "map" if args.len() == 1 => {
                    format!(
                        "(List.map ({}) {r})",
                        render_lean_expr_with_width(&args[0], pw)
                    )
                }
                "len" => format!("{r}.length"),
                _ => {
                    let parts: Vec<String> = args
                        .iter()
                        .map(|a| render_lean_expr_with_width(a, pw))
                        .collect();
                    if parts.is_empty() {
                        format!("{r}.{method}")
                    } else {
                        format!("({r}.{method} {})", parts.join(" "))
                    }
                }
            }
        }
        FormalExpr::Lambda { params, body } => {
            format!(
                "(fun {} => {})",
                params.join(" "),
                render_lean_expr_with_width(body, pw)
            )
        }
        FormalExpr::Old(inner) => format!("old_{}", render_lean_expr_with_width(inner, pw)),
        FormalExpr::Final(inner) => format!("final_{}", render_lean_expr_with_width(inner, pw)),
        FormalExpr::Contribution(inner) => {
            format!("contrib_{}", render_lean_expr_with_width(inner, pw))
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let (lean_ty, bounds) = try_render_lean_type(ty, pw, true)
                .unwrap_or_else(|_| (render_lean_type_for_width(ty, pw), None));
            let body_s = render_lean_expr_with_width(body, pw);
            match (kind, bounds) {
                (FormalQuant::Forall, Some((lo, hi))) => {
                    let guard = render_lean_range_hyp(var, &lo, &hi);
                    format!("(∀ ({var} : {lean_ty}), ({guard} → {body_s}))")
                }
                (FormalQuant::Exists, Some((lo, hi))) => {
                    let guard = render_lean_range_hyp(var, &lo, &hi);
                    format!("(∃ ({var} : {lean_ty}), ({guard} ∧ {body_s}))")
                }
                (FormalQuant::Forall, None) => format!("(∀ ({var} : {lean_ty}), {body_s})"),
                (FormalQuant::Exists, None) => format!("(∃ ({var} : {lean_ty}), {body_s})"),
            }
        }
    }
}

/// Checks if a `FormalExpr` contains constructs unsupported for sound Lean 4 export
/// (e.g., floats in quantifiers/casts, `Final`, `Contribution`, `Index`, `Slice`, calls to
/// unavailable/illegal models, or division by non-constant/unguarded zero).
fn validate_expr_for_strict_lean(
    e: &FormalExpr,
    pw: u32,
    allowed_models: &BTreeSet<String>,
) -> Result<(), String> {
    match e {
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => Ok(()),
        FormalExpr::ListLit(xs) => {
            for x in xs {
                validate_expr_for_strict_lean(x, pw, allowed_models)?;
            }
            Ok(())
        }
        FormalExpr::Unary { op, expr } => {
            if matches!(op, FormalUnOp::WrappingNeg | FormalUnOp::BitNot) {
                return Err(
                    "wrapping/bitwise unary op unsupported in strict Lean 4 export".to_owned(),
                );
            }
            validate_expr_for_strict_lean(expr, pw, allowed_models)
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            if matches!(
                op,
                FormalBinOp::WrappingAdd
                    | FormalBinOp::WrappingSub
                    | FormalBinOp::WrappingMul
                    | FormalBinOp::BitAnd
                    | FormalBinOp::BitOr
                    | FormalBinOp::BitXor
                    | FormalBinOp::Shl
                    | FormalBinOp::Shr
            ) {
                return Err(
                    "wrapping/bitwise binary op unsupported in strict Lean 4 export".to_owned(),
                );
            }
            validate_expr_for_strict_lean(lhs, pw, allowed_models)?;
            validate_expr_for_strict_lean(rhs, pw, allowed_models)
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            validate_expr_for_strict_lean(cond, pw, allowed_models)?;
            validate_expr_for_strict_lean(then_br, pw, allowed_models)?;
            validate_expr_for_strict_lean(else_br, pw, allowed_models)
        }
        FormalExpr::Call { callee, args } => {
            if !allowed_models.contains(callee) {
                return Err(format!(
                    "call to `{callee}` has no verified total Lean `#model` definition"
                ));
            }
            for a in args {
                validate_expr_for_strict_lean(a, pw, allowed_models)?;
            }
            Ok(())
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            if !matches!(method.as_str(), "filter" | "map" | "len") {
                return Err(format!(
                    "method `{method}` is unsupported in strict Lean 4 export"
                ));
            }
            validate_expr_for_strict_lean(receiver, pw, allowed_models)?;
            for a in args {
                validate_expr_for_strict_lean(a, pw, allowed_models)?;
            }
            Ok(())
        }
        FormalExpr::Lambda { body, .. } => validate_expr_for_strict_lean(body, pw, allowed_models),
        FormalExpr::Quant { ty, body, .. } => {
            try_render_lean_type(ty, pw, false)?;
            validate_expr_for_strict_lean(body, pw, allowed_models)
        }
        FormalExpr::Cast { .. }
        | FormalExpr::Field { .. }
        | FormalExpr::Deref(_)
        | FormalExpr::Index { .. }
        | FormalExpr::Slice { .. }
        | FormalExpr::Old(_)
        | FormalExpr::Final(_)
        | FormalExpr::Contribution(_) => Err(format!(
            "expression `{e:?}` is unsupported in strict Lean 4 export"
        )),
    }
}

/// Renders a Lean `#model` definition. Returns `Err` if the model has no body (refuses to emit
/// bogus `:= []`!) or uses unsupported types.
fn try_render_lean_model(
    m: &ModelFnDecl,
    pw: u32,
    allow_custom_types: bool,
) -> Result<String, String> {
    let Some(body_expr) = &m.body else {
        return Err(format!(
            "bodyless `#model {}` cannot be exported to Lean 4 (refusing bogus empty body)",
            m.name
        ));
    };
    let mut params = Vec::with_capacity(m.params.len());
    for (n, ty) in &m.params {
        let (lean_ty, _) = try_render_lean_type(ty, pw, allow_custom_types)?;
        params.push(format!("({n} : {lean_ty})"));
    }
    let ret = match m.return_ty.as_deref() {
        Some(rt) => try_render_lean_type(rt, pw, allow_custom_types)?.0,
        None => "List Int".to_owned(),
    };
    let body = if ret == "Bool" {
        render_lean_bool_expr_with_width(body_expr, pw)
    } else {
        render_lean_expr_with_width(body_expr, pw)
    };
    Ok(format!(
        "def {} {} : {ret} :=\n  {body}",
        lean_decl_name(&m.name),
        params.join(" ")
    ))
}

fn is_unsigned_lean_param_ty(ty: &str) -> bool {
    matches!(ty.trim(), "u8" | "u16" | "u32" | "u64" | "usize")
}

fn is_int_lean_param_ty(ty: &str) -> bool {
    matches!(
        ty.trim(),
        "u8" | "i8"
            | "u16"
            | "i16"
            | "u32"
            | "i32"
            | "u64"
            | "i64"
            | "usize"
            | "isize"
            | "Int"
            | ""
    )
}

fn lean_default_val_for_ret(lean_ret: &str) -> Option<&'static str> {
    match lean_ret {
        "Int" => Some("0"),
        "Bool" => Some("false"),
        "String" => Some("\"\""),
        t if t.starts_with("List ") => Some("[]"),
        _ => None,
    }
}

fn expr_is_var_minus_pos_const(e: &FormalExpr, var: &str) -> bool {
    match e {
        FormalExpr::Binary {
            op: FormalBinOp::Sub,
            lhs,
            rhs,
        } => {
            matches!(lhs.as_ref(), FormalExpr::Ident(id) if id == var)
                && formal_extract_const_int(rhs)
                    .and_then(|v| v.to_signed_wide())
                    .is_some_and(|k| k >= 1)
        }
        FormalExpr::Binary {
            op: FormalBinOp::Add,
            lhs,
            rhs,
        } => {
            (matches!(lhs.as_ref(), FormalExpr::Ident(id) if id == var)
                && formal_extract_const_int(rhs)
                    .and_then(|v| v.to_signed_wide())
                    .is_some_and(|k| k <= -1))
                || (matches!(rhs.as_ref(), FormalExpr::Ident(id) if id == var)
                    && formal_extract_const_int(lhs)
                        .and_then(|v| v.to_signed_wide())
                        .is_some_and(|k| k <= -1))
        }
        _ => false,
    }
}

fn cond_implies_var_positive(
    cond: &FormalExpr,
    var: &str,
    is_unsigned: bool,
    branch_is_then: bool,
) -> bool {
    match cond {
        FormalExpr::Unary {
            op: FormalUnOp::Not,
            expr,
        } => cond_implies_var_positive(expr, var, is_unsigned, !branch_is_then),
        FormalExpr::Binary {
            op: FormalBinOp::And,
            lhs,
            rhs,
        } if branch_is_then => {
            cond_implies_var_positive(lhs, var, is_unsigned, true)
                || cond_implies_var_positive(rhs, var, is_unsigned, true)
        }
        FormalExpr::Binary {
            op: FormalBinOp::Or,
            lhs,
            rhs,
        } if !branch_is_then => {
            cond_implies_var_positive(lhs, var, is_unsigned, false)
                || cond_implies_var_positive(rhs, var, is_unsigned, false)
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let norm = if matches!(lhs.as_ref(), FormalExpr::Ident(id) if id == var) {
                formal_extract_const_int(rhs)
                    .and_then(|v| v.to_signed_wide())
                    .map(|k| (*op, k))
            } else if matches!(rhs.as_ref(), FormalExpr::Ident(id) if id == var) {
                let flipped = match op {
                    FormalBinOp::Eq => FormalBinOp::Eq,
                    FormalBinOp::Ne => FormalBinOp::Ne,
                    FormalBinOp::Lt => FormalBinOp::Gt,
                    FormalBinOp::Le => FormalBinOp::Ge,
                    FormalBinOp::Gt => FormalBinOp::Lt,
                    FormalBinOp::Ge => FormalBinOp::Le,
                    _ => return false,
                };
                formal_extract_const_int(lhs)
                    .and_then(|v| v.to_signed_wide())
                    .map(|k| (flipped, k))
            } else {
                None
            };
            let Some((nop, k)) = norm else {
                return false;
            };
            match nop {
                FormalBinOp::Eq => !branch_is_then && is_unsigned && k == 0,
                FormalBinOp::Ne => branch_is_then && is_unsigned && k == 0,
                FormalBinOp::Le => !branch_is_then && k >= 0,
                FormalBinOp::Lt => !branch_is_then && k >= 1,
                FormalBinOp::Gt => branch_is_then && k >= 0,
                FormalBinOp::Ge => branch_is_then && k >= 1,
                _ => false,
            }
        }
        _ => false,
    }
}

fn verify_lean_rec_calls_guarded(
    e: &FormalExpr,
    caller_dec_var: &str,
    caller_is_unsigned: bool,
    scc_dec_idx: &BTreeMap<String, usize>,
    var_is_positive: bool,
) -> bool {
    match e {
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => true,
        FormalExpr::ListLit(xs) => xs.iter().all(|x| {
            verify_lean_rec_calls_guarded(
                x,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            )
        }),
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr) => verify_lean_rec_calls_guarded(
            expr,
            caller_dec_var,
            caller_is_unsigned,
            scc_dec_idx,
            var_is_positive,
        ),
        FormalExpr::Binary { lhs, rhs, .. } => {
            verify_lean_rec_calls_guarded(
                lhs,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            ) && verify_lean_rec_calls_guarded(
                rhs,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            )
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let cond_ok = verify_lean_rec_calls_guarded(
                cond,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            );
            let then_pos = var_is_positive
                || cond_implies_var_positive(cond, caller_dec_var, caller_is_unsigned, true);
            let else_pos = var_is_positive
                || cond_implies_var_positive(cond, caller_dec_var, caller_is_unsigned, false);
            cond_ok
                && verify_lean_rec_calls_guarded(
                    then_br,
                    caller_dec_var,
                    caller_is_unsigned,
                    scc_dec_idx,
                    then_pos,
                )
                && verify_lean_rec_calls_guarded(
                    else_br,
                    caller_dec_var,
                    caller_is_unsigned,
                    scc_dec_idx,
                    else_pos,
                )
        }
        FormalExpr::Call { callee, args } => {
            if let Some(&target_idx) = scc_dec_idx.get(callee) {
                if !var_is_positive {
                    return false;
                }
                let Some(arg) = args.get(target_idx) else {
                    return false;
                };
                if !expr_is_var_minus_pos_const(arg, caller_dec_var) {
                    return false;
                }
            }
            args.iter().all(|a| {
                verify_lean_rec_calls_guarded(
                    a,
                    caller_dec_var,
                    caller_is_unsigned,
                    scc_dec_idx,
                    var_is_positive,
                )
            })
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            verify_lean_rec_calls_guarded(
                receiver,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            ) && args.iter().all(|a| {
                verify_lean_rec_calls_guarded(
                    a,
                    caller_dec_var,
                    caller_is_unsigned,
                    scc_dec_idx,
                    var_is_positive,
                )
            })
        }
        // Disallow recursive SCC calls inside lambdas/quantifiers/indexing for Lean termination export.
        FormalExpr::Lambda { body, .. } | FormalExpr::Quant { body, .. } => {
            let scc_names: BTreeSet<String> = scc_dec_idx.keys().cloned().collect();
            let mut nested = BTreeSet::new();
            crate::kernel::collect_expr_call_deps(body, &scc_names, &mut nested);
            nested.is_empty()
        }
        FormalExpr::Index { base, index } => {
            verify_lean_rec_calls_guarded(
                base,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            ) && verify_lean_rec_calls_guarded(
                index,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            )
        }
        FormalExpr::Slice { base, start, end } => {
            verify_lean_rec_calls_guarded(
                base,
                caller_dec_var,
                caller_is_unsigned,
                scc_dec_idx,
                var_is_positive,
            ) && start.as_ref().is_none_or(|s| {
                verify_lean_rec_calls_guarded(
                    s,
                    caller_dec_var,
                    caller_is_unsigned,
                    scc_dec_idx,
                    var_is_positive,
                )
            }) && end.as_ref().is_none_or(|en| {
                verify_lean_rec_calls_guarded(
                    en,
                    caller_dec_var,
                    caller_is_unsigned,
                    scc_dec_idx,
                    var_is_positive,
                )
            })
        }
    }
}

/// Attempts to faithfully render a self-recursive or mutually-recursive `#model` SCC in Lean 4
/// with `termination_by <p>.toNat` and `decreasing_by omega` (wrapping unsigned parameters with
/// `if (<p> < 0) then <default> else <body>` so out-of-domain negative `Int`s terminate without
/// altering semantics on any valid unsigned ZIL input).
///
/// Fails closed early (`Err`) if termination cannot be cleanly discharged by Lean 4 `omega`.
fn try_render_lean_recursive_scc(
    scc: &[String],
    model_map: &BTreeMap<String, &ModelFnDecl>,
    pw: u32,
    allow_custom_types: bool,
) -> Result<String, String> {
    type DecParamCand = (usize, String, bool);
    // Pick a candidate integer decreasing parameter per SCC member.
    let mut member_cands: Vec<(&ModelFnDecl, Vec<DecParamCand>)> = Vec::with_capacity(scc.len());
    for name in scc {
        let Some(&md) = model_map.get(name) else {
            return Err(format!("missing `#model {name}` in SCC"));
        };
        if md.body.is_none() {
            return Err(format!("bodyless `#model {name}` in recursive SCC"));
        }
        let cands: Vec<DecParamCand> = md
            .params
            .iter()
            .enumerate()
            .filter(|(_, (_, ty))| is_int_lean_param_ty(ty))
            .map(|(i, (pname, ty))| (i, pname.clone(), is_unsigned_lean_param_ty(ty)))
            .collect();
        if cands.is_empty() {
            return Err(format!(
                "recursive `#model {name}` has no integer decreasing parameter for Lean 4 termination proof"
            ));
        }
        member_cands.push((md, cands));
    }

    // Try matching decreasing parameter indices (preferring first valid combination; bounded).
    let mut chosen: Option<Vec<DecParamCand>> = None;
    let first_choices: Vec<DecParamCand> =
        member_cands.iter().map(|(_, cs)| cs[0].clone()).collect();
    let check_choice = |choice: &[DecParamCand]| -> bool {
        let mut scc_dec_idx: BTreeMap<String, usize> = BTreeMap::new();
        for ((md, _), (idx, _, _)) in member_cands.iter().zip(choice.iter()) {
            scc_dec_idx.insert(md.name.clone(), *idx);
        }
        member_cands
            .iter()
            .zip(choice.iter())
            .all(|((md, _), (_, dec_var, is_unsigned))| {
                let Some(body) = &md.body else {
                    return false;
                };
                verify_lean_rec_calls_guarded(body, dec_var, *is_unsigned, &scc_dec_idx, false)
            })
    };
    if check_choice(&first_choices) {
        chosen = Some(first_choices);
    } else if member_cands.len() == 1 {
        for cand in member_cands[0].1.iter().skip(1) {
            let trial = vec![cand.clone()];
            if check_choice(&trial) {
                chosen = Some(trial);
                break;
            }
        }
    }

    let Some(dec_params) = chosen else {
        return Err(format!(
            "recursive `#model` SCC [{}] lacks a Lean-exportable `termination_by <p>.toNat` measure",
            scc.join(", ")
        ));
    };

    let mut rendered_defs: Vec<String> = Vec::with_capacity(scc.len());
    for ((md, _), (_, dec_var, is_unsigned)) in member_cands.iter().zip(dec_params.iter()) {
        let body_expr = md.body.as_ref().expect("checked is_some");
        let mut params = Vec::with_capacity(md.params.len());
        for (n, ty) in &md.params {
            let (lean_ty, _) = try_render_lean_type(ty, pw, allow_custom_types)?;
            params.push(format!("({n} : {lean_ty})"));
        }
        let ret = match md.return_ty.as_deref() {
            Some(rt) => try_render_lean_type(rt, pw, allow_custom_types)?.0,
            None => "List Int".to_owned(),
        };
        let raw_body = if ret == "Bool" {
            render_lean_bool_expr_with_width(body_expr, pw)
        } else {
            render_lean_expr_with_width(body_expr, pw)
        };
        let final_body = if *is_unsigned {
            let Some(default_val) = lean_default_val_for_ret(&ret) else {
                return Err(format!(
                    "recursive `#model {}` return type `{ret}` lacks Lean default guard value",
                    md.name
                ));
            };
            format!("(if ({dec_var} < 0) then {default_val} else {raw_body})")
        } else {
            raw_body
        };
        rendered_defs.push(format!(
            "def {} {} : {ret} :=\n  {final_body}\ntermination_by {dec_var}.toNat\ndecreasing_by omega",
            lean_decl_name(&md.name),
            params.join(" ")
        ));
    }

    if rendered_defs.len() == 1 {
        Ok(rendered_defs.into_iter().next().expect("len == 1"))
    } else {
        Ok(format!("mutual\n{}\nend", rendered_defs.join("\n\n")))
    }
}

struct EmittedLeanModels {
    defs_block: String,
    simp_lemmas: Vec<String>,
    allowed_models: BTreeSet<String>,
    exported_model_obligations: Vec<String>,
    used_decl_names: BTreeMap<String, String>,
}

/// Emits `#model` definitions in deterministic Tarjan SCC topological order (callees BEFORE
/// callers), using Lean 4 `mutual ... end` + `termination_by`/`decreasing_by omega` for
/// supported recursive/mutually-recursive SCCs and failing closed on unsupported cycles.
fn emit_lean_models_in_scc_order(
    models: &[ModelFnDecl],
    illegal_models: &BTreeSet<String>,
    pw: u32,
    allow_custom_types: bool,
    fail_on_unsupported: bool,
) -> Result<EmittedLeanModels, String> {
    let mut candidate_order: Vec<String> = Vec::new();
    let mut candidate_map: BTreeMap<String, &ModelFnDecl> = BTreeMap::new();
    let mut used_decl_names: BTreeMap<String, String> = BTreeMap::new();
    let mut pending_decl_names: BTreeMap<String, String> = BTreeMap::new();

    for m in models {
        if illegal_models.contains(&m.name) || m.body.is_none() {
            continue;
        }
        let lean_name = lean_decl_name(&m.name);
        if !is_valid_lean_ident(&lean_name) {
            if fail_on_unsupported {
                return Err(format!(
                    "invalid Lean identifier `{lean_name}` derived from `#model {}`",
                    m.name
                ));
            }
            continue;
        }
        if let Some((bad_p, _)) = m.params.iter().find(|(p, _)| !is_valid_lean_ident(p)) {
            if fail_on_unsupported {
                return Err(format!(
                    "invalid Lean parameter identifier `{bad_p}` in `#model {}`",
                    m.name
                ));
            }
            continue;
        }
        if let Some(prev) = pending_decl_names.insert(lean_name.clone(), m.name.clone()) {
            if fail_on_unsupported {
                return Err(format!(
                    "Lean declaration name collision `{lean_name}` between `{prev}` and `{}`",
                    m.name
                ));
            }
            continue;
        }
        if candidate_map.insert(m.name.clone(), m).is_none() {
            candidate_order.push(m.name.clone());
        }
    }

    let candidate_names: BTreeSet<String> = candidate_map.keys().cloned().collect();
    let mut call_graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, md) in &candidate_map {
        let mut deps = BTreeSet::new();
        if let Some(body) = &md.body {
            crate::kernel::collect_expr_call_deps(body, &candidate_names, &mut deps);
        }
        call_graph.insert(name.clone(), deps);
    }

    // Tarjan's SCC returns components in reverse topological order: callees BEFORE callers!
    let sccs = crate::kernel::tarjan_sccs(&candidate_order, &call_graph);

    let mut defs_block = String::new();
    let mut simp_lemmas: Vec<String> = Vec::new();
    let mut allowed_models: BTreeSet<String> = BTreeSet::new();
    let mut exported_model_obligations: Vec<String> = Vec::new();

    for scc in sccs {
        let scc_set: BTreeSet<&str> = scc.iter().map(String::as_str).collect();
        // Verify every external `#model` callee referenced by this SCC was already emitted!
        let missing_dep = scc.iter().any(|name| {
            call_graph.get(name).is_some_and(|deps| {
                deps.iter()
                    .any(|d| !scc_set.contains(d.as_str()) && !allowed_models.contains(d))
            })
        });
        if missing_dep {
            if fail_on_unsupported {
                return Err(format!(
                    "`#model` SCC [{}] depends on an unexported `#model`",
                    scc.join(", ")
                ));
            }
            continue;
        }

        // In strict mode, validate every member body against allowed_models ∪ scc_set.
        if !allow_custom_types {
            let mut scc_allowed = allowed_models.clone();
            for n in &scc {
                scc_allowed.insert(n.clone());
            }
            let body_ok = scc.iter().all(|name| {
                candidate_map
                    .get(name)
                    .and_then(|md| md.body.as_ref())
                    .is_some_and(|b| validate_expr_for_strict_lean(b, pw, &scc_allowed).is_ok())
            });
            if !body_ok {
                continue;
            }
        }

        let cyclic = crate::kernel::is_cyclic_scc(&scc, &call_graph);
        let rendered_res = if cyclic {
            try_render_lean_recursive_scc(&scc, &candidate_map, pw, allow_custom_types)
        } else {
            let md = candidate_map[&scc[0]];
            try_render_lean_model(md, pw, allow_custom_types)
        };

        match rendered_res {
            Ok(rendered) => {
                defs_block.push_str(&rendered);
                defs_block.push_str("\n\n");
                for name in scc {
                    let lean_name = lean_decl_name(&name);
                    used_decl_names.insert(lean_name.clone(), name.clone());
                    allowed_models.insert(name.clone());
                    exported_model_obligations.push(format!("model::{name}"));
                    simp_lemmas.push(lean_name);
                }
            }
            Err(reason) => {
                if fail_on_unsupported {
                    return Err(reason);
                }
            }
        }
    }

    Ok(EmittedLeanModels {
        defs_block,
        simp_lemmas,
        allowed_models,
        exported_model_obligations,
        used_decl_names,
    })
}

fn formal_extract_const_int(e: &FormalExpr) -> Option<FormalInt> {
    match e {
        FormalExpr::Int(v) => Some(v.clone()),
        FormalExpr::Unary {
            op: FormalUnOp::Neg,
            expr,
        } => formal_extract_const_int(expr).map(|v| v.negate()),
        _ => None,
    }
}

fn formal_mk_and(a: FormalExpr, b: FormalExpr) -> FormalExpr {
    if a == FormalExpr::Bool(true) {
        return b;
    }
    if b == FormalExpr::Bool(true) {
        return a;
    }
    FormalExpr::Binary {
        op: FormalBinOp::And,
        lhs: Box::new(a),
        rhs: Box::new(b),
    }
}

fn formal_mk_implies(a: FormalExpr, b: FormalExpr) -> FormalExpr {
    if b == FormalExpr::Bool(true) {
        return FormalExpr::Bool(true);
    }
    if a == FormalExpr::Bool(true) {
        return b;
    }
    FormalExpr::Binary {
        op: FormalBinOp::Implies,
        lhs: Box::new(a),
        rhs: Box::new(b),
    }
}

type ModelParamRanges = BTreeMap<String, Vec<Option<(FormalInt, FormalInt)>>>;

fn lean_callee_short_name(name: &str) -> &str {
    let after_dot = name.rsplit('.').next().unwrap_or(name);
    after_dot.rsplit("::").next().unwrap_or(after_dot)
}

fn build_model_param_ranges(models: &[ModelFnDecl], pw: u32) -> ModelParamRanges {
    let pw = normalize_pointer_width(pw);
    let mut out = BTreeMap::new();
    for m in models {
        let ranges: Vec<Option<(FormalInt, FormalInt)>> = m
            .params
            .iter()
            .map(|(_, pty)| crate::domain::int_width_from_type_name(pty).and_then(|w| w.bounds(pw)))
            .collect();
        if ranges.iter().any(Option::is_some) {
            out.insert(m.name.clone(), ranges);
        }
    }
    out
}

fn lookup_model_param_ranges<'a>(
    ranges: &'a ModelParamRanges,
    callee: &str,
) -> Option<&'a [Option<(FormalInt, FormalInt)>]> {
    if let Some(exact) = ranges.get(callee) {
        return Some(exact.as_slice());
    }
    let short = lean_callee_short_name(callee);
    let mut found: Option<&'a [Option<(FormalInt, FormalInt)>]> = None;
    for (k, v) in ranges {
        if lean_callee_short_name(k) == short {
            if found.is_some() {
                return None;
            }
            found = Some(v.as_slice());
        }
    }
    found
}

/// Computes pre-simplification Domain of Definition `D(e)` in `FormalExpr` for Lean 4 export
/// so Lean's total `Int.tdiv`/`Int.tmod` (where `tdiv x 0 = 0`) and `Int`-typed `#model`
/// definitions can NEVER prove undefined goals like `x / 0 == x / 0`,
/// `exists i: u8, i == 1 || (8 / i == 1)`, or `foo(256) == 256` where `foo(x: u8)`!
fn formal_domain_guard(e: &FormalExpr, model_param_ranges: &ModelParamRanges) -> FormalExpr {
    match e {
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => FormalExpr::Bool(true),
        FormalExpr::ListLit(xs) => xs.iter().fold(FormalExpr::Bool(true), |acc, x| {
            formal_mk_and(acc, formal_domain_guard(x, model_param_ranges))
        }),
        FormalExpr::Call { callee, args } => {
            let mut acc = args.iter().fold(FormalExpr::Bool(true), |a, x| {
                formal_mk_and(a, formal_domain_guard(x, model_param_ranges))
            });
            if let Some(param_bounds) = lookup_model_param_ranges(model_param_ranges, callee) {
                if param_bounds.len() != args.len() {
                    return FormalExpr::Bool(false);
                }
                for (bounds, arg) in param_bounds.iter().zip(args.iter()) {
                    if let Some((lo, hi)) = bounds {
                        let ge_lo = FormalExpr::Binary {
                            op: FormalBinOp::Le,
                            lhs: Box::new(FormalExpr::Int(lo.clone())),
                            rhs: Box::new(arg.clone()),
                        };
                        let le_hi = FormalExpr::Binary {
                            op: FormalBinOp::Le,
                            lhs: Box::new(arg.clone()),
                            rhs: Box::new(FormalExpr::Int(hi.clone())),
                        };
                        acc = formal_mk_and(acc, formal_mk_and(ge_lo, le_hi));
                    }
                }
            }
            acc
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Lambda { body: expr, .. } => formal_domain_guard(expr, model_param_ranges),
        FormalExpr::Binary { op, lhs, rhs } => match op {
            FormalBinOp::And | FormalBinOp::Implies => {
                let da = formal_domain_guard(lhs, model_param_ranges);
                let db = formal_domain_guard(rhs, model_param_ranges);
                formal_mk_and(da, formal_mk_implies((**lhs).clone(), db))
            }
            FormalBinOp::Or => {
                let da = formal_domain_guard(lhs, model_param_ranges);
                let db = formal_domain_guard(rhs, model_param_ranges);
                let not_a = FormalExpr::Unary {
                    op: FormalUnOp::Not,
                    expr: lhs.clone(),
                };
                formal_mk_and(da, formal_mk_implies(not_a, db))
            }
            FormalBinOp::Div | FormalBinOp::Mod => {
                let da = formal_domain_guard(lhs, model_param_ranges);
                let db = formal_domain_guard(rhs, model_param_ranges);
                let mut acc = formal_mk_and(da, db);
                let is_const_nonzero = formal_extract_const_int(rhs).is_some_and(|v| !v.is_zero());
                if !is_const_nonzero {
                    let nz = FormalExpr::Binary {
                        op: FormalBinOp::Ne,
                        lhs: rhs.clone(),
                        rhs: Box::new(FormalExpr::Int(FormalInt::zero())),
                    };
                    acc = formal_mk_and(acc, nz);
                }
                acc
            }
            _ => formal_mk_and(
                formal_domain_guard(lhs, model_param_ranges),
                formal_domain_guard(rhs, model_param_ranges),
            ),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let dc = formal_domain_guard(cond, model_param_ranges);
            let dt = formal_domain_guard(then_br, model_param_ranges);
            let df = formal_domain_guard(else_br, model_param_ranges);
            let not_c = FormalExpr::Unary {
                op: FormalUnOp::Not,
                expr: cond.clone(),
            };
            formal_mk_and(
                dc,
                formal_mk_and(
                    formal_mk_implies((**cond).clone(), dt),
                    formal_mk_implies(not_c, df),
                ),
            )
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            let mut acc = formal_domain_guard(receiver, model_param_ranges);
            for a in args {
                acc = formal_mk_and(acc, formal_domain_guard(a, model_param_ranges));
            }
            acc
        }
        FormalExpr::Index { base, index } => formal_mk_and(
            formal_domain_guard(base, model_param_ranges),
            formal_domain_guard(index, model_param_ranges),
        ),
        FormalExpr::Slice { base, start, end } => {
            let mut acc = formal_domain_guard(base, model_param_ranges);
            if let Some(s) = start {
                acc = formal_mk_and(acc, formal_domain_guard(s, model_param_ranges));
            }
            if let Some(en) = end {
                acc = formal_mk_and(acc, formal_domain_guard(en, model_param_ranges));
            }
            acc
        }
        FormalExpr::Quant { var, ty, body, .. } => {
            let db = formal_domain_guard(body, model_param_ranges);
            if db == FormalExpr::Bool(true) {
                FormalExpr::Bool(true)
            } else {
                FormalExpr::Quant {
                    kind: FormalQuant::Forall,
                    var: var.clone(),
                    ty: ty.clone(),
                    body: Box::new(db),
                }
            }
        }
    }
}

fn attach_domain_guards_for_lean(
    ensures: &[FormalExpr],
    model_param_ranges: &ModelParamRanges,
) -> Vec<FormalExpr> {
    ensures
        .iter()
        .map(|e| {
            let dom = formal_domain_guard(e, model_param_ranges);
            if dom == FormalExpr::Bool(true) {
                e.clone()
            } else {
                formal_mk_and(dom, e.clone())
            }
        })
        .collect()
}

fn collect_lean_exists_int_cands(var: &str, e: &FormalExpr, out: &mut Vec<FormalInt>) {
    match e {
        FormalExpr::Binary {
            op: FormalBinOp::Eq,
            lhs,
            rhs,
        } => {
            if matches!(lhs.as_ref(), FormalExpr::Ident(id) if id == var)
                && let Some(v) = formal_extract_const_int(rhs)
                && !out.contains(&v)
            {
                out.push(v);
            } else if matches!(rhs.as_ref(), FormalExpr::Ident(id) if id == var)
                && let Some(v) = formal_extract_const_int(lhs)
                && !out.contains(&v)
            {
                out.push(v);
            }
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_lean_exists_int_cands(var, lhs, out);
            collect_lean_exists_int_cands(var, rhs, out);
        }
        FormalExpr::Unary { expr, .. } => collect_lean_exists_int_cands(var, expr, out),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_lean_exists_int_cands(var, cond, out);
            collect_lean_exists_int_cands(var, then_br, out);
            collect_lean_exists_int_cands(var, else_br, out);
        }
        _ => {}
    }
}

fn unwrap_leading_implies(mut e: &FormalExpr) -> &FormalExpr {
    while let FormalExpr::Binary {
        op: FormalBinOp::Implies,
        rhs,
        ..
    } = e
    {
        e = rhs.as_ref();
    }
    e
}

/// Synthesizes sound Lean 4 existential witness tactics (`exact ⟨w, by omega⟩` / `decide`)
/// for theorems proving `∃ x: T, P(x)` (or `D ∧ ∃ x: T, P(x)`, including under implications).
fn collect_lean_exists_witness_tactics(ensures: &[FormalExpr]) -> Vec<String> {
    let mut tactics = Vec::new();
    let Some(first) = ensures.first() else {
        return tactics;
    };
    let unwrapped = unwrap_leading_implies(first);
    let (has_dom_conj, exists_expr) = match unwrapped {
        FormalExpr::Quant {
            kind: FormalQuant::Exists,
            ..
        } => (false, unwrapped),
        FormalExpr::Binary {
            op: FormalBinOp::And,
            rhs,
            ..
        } => {
            let rhs_unwrapped = unwrap_leading_implies(rhs.as_ref());
            if matches!(
                rhs_unwrapped,
                FormalExpr::Quant {
                    kind: FormalQuant::Exists,
                    ..
                }
            ) {
                (true, rhs_unwrapped)
            } else {
                return tactics;
            }
        }
        _ => return tactics,
    };
    let FormalExpr::Quant {
        kind: FormalQuant::Exists,
        var,
        ty,
        body,
    } = exists_expr
    else {
        return tactics;
    };
    let mut witnesses: Vec<String> = Vec::new();
    if ty.trim() == "bool" {
        witnesses.push("true".to_owned());
        witnesses.push("false".to_owned());
    } else {
        let mut int_cands = Vec::new();
        collect_lean_exists_int_cands(var, body, &mut int_cands);
        for small in [0i64, 1, -1] {
            let v = FormalInt::from_i64(small);
            if !int_cands.contains(&v) {
                int_cands.push(v);
            }
        }
        for v in int_cands.into_iter().take(6) {
            witnesses.push(v.to_lean_str());
        }
    }
    for w in witnesses {
        if has_dom_conj {
            tactics.push(format!(
                "(intros; apply And.intro; · ((repeat (first | intro _ | apply And.intro | apply Iff.intro)); all_goals omega); · (intros; exact ⟨{w}, by decide⟩))"
            ));
            tactics.push(format!(
                "(intros; apply And.intro; · ((repeat (first | intro _ | apply And.intro | apply Iff.intro)); all_goals omega); · (intros; exact ⟨{w}, by omega⟩))"
            ));
        } else {
            tactics.push(format!("(intros; exact ⟨{w}, by decide⟩)"));
            tactics.push(format!("(intros; exact ⟨{w}, by omega⟩)"));
        }
    }
    tactics
}

/// Renders both the `theorem <name> <params> : <prop>` header AND the exact closed
/// `expected_lean_type` (`∀ <params>, <prop>` or `<prop>`) for `#check (@<name> : <type>)`,
/// prepending exact machine integer range hypotheses for every machine-typed parameter.
fn build_lean_theorem_sig(
    lean_name: &str,
    params: &[(String, String)],
    requires: &[FormalExpr],
    ensures: &[FormalExpr],
    pw: u32,
    allow_custom_types: bool,
) -> Result<(String, String), String> {
    let mut rendered_params: Vec<String> = Vec::with_capacity(params.len());
    let mut range_hyps: Vec<String> = Vec::new();
    for (n, ty) in params {
        let (lean_ty, bounds) = try_render_lean_type(ty, pw, allow_custom_types)?;
        rendered_params.push(format!("({n} : {lean_ty})"));
        if let Some((lo, hi)) = bounds {
            range_hyps.push(render_lean_range_hyp(n, &lo, &hi));
        }
    }

    // Conjoin EVERY `ensures` clause (NEVER drop ensures[1..]!).
    let goal = if ensures.is_empty() {
        "True".to_owned()
    } else if ensures.len() == 1 {
        render_lean_expr_with_width(&ensures[0], pw)
    } else {
        let parts: Vec<String> = ensures
            .iter()
            .map(|e| render_lean_expr_with_width(e, pw))
            .collect();
        format!("({})", parts.join(" ∧ "))
    };

    let mut full_prop = goal;
    for req in requires.iter().rev() {
        full_prop = format!("({} → {full_prop})", render_lean_expr_with_width(req, pw));
    }
    for rh in range_hyps.iter().rev() {
        full_prop = format!("({rh} → {full_prop})");
    }

    let params_str = rendered_params.join(" ");
    let canonical_statement = if params_str.is_empty() {
        format!("theorem {lean_name} : {full_prop}")
    } else {
        format!("theorem {lean_name} {params_str} : {full_prop}")
    };
    let expected_lean_type = if params_str.is_empty() {
        full_prop
    } else {
        format!("∀ {params_str}, {full_prop}")
    };
    Ok((canonical_statement, expected_lean_type))
}

#[allow(clippy::too_many_arguments)]
fn write_exported_lean_file(
    out_dir: &Path,
    display_name: &str,
    root_obligation: String,
    lean_name: &str,
    canonical_statement: String,
    expected_lean_type: String,
    defs_block: &str,
    transitive_defs_fp: &str,
    simp_list: &str,
    extra_tactics: &[String],
    exported_model_obligations: Vec<String>,
    used_paths: &mut BTreeSet<PathBuf>,
) -> Result<ExportedLeanTheorem, String> {
    let file_path = out_dir.join(format!("{lean_name}.lean"));
    if !used_paths.insert(file_path.clone()) {
        return Err(format!(
            "Lean export path collision for `{display_name}` at {}",
            file_path.display()
        ));
    }
    let statement_fp = Fingerprint::of(canonical_statement.as_bytes()).to_hex();
    let bounded_simp = format!("simp (config := {{ maxSteps := 2000 }}) [{simp_list}]");
    let mut tactic_branches: Vec<String> = vec![
        "rfl".to_owned(),
        "trivial".to_owned(),
        "decide".to_owned(),
        "(intros; decide)".to_owned(),
        "(intros; omega)".to_owned(),
    ];
    tactic_branches.extend(extra_tactics.iter().cloned());
    tactic_branches.push(
        "((repeat (first | intro _ | apply And.intro | apply Iff.intro)); all_goals omega)"
            .to_owned(),
    );
    tactic_branches.push(format!(
        "((repeat (first | intro _ | apply And.intro | apply Iff.intro)); all_goals (first | assumption | rfl | trivial | decide | omega | {bounded_simp} | ({bounded_simp}; omega) | ({bounded_simp}; decide)))"
    ));
    tactic_branches.push(format!("(intros; {bounded_simp})"));
    tactic_branches.push(bounded_simp);
    tactic_branches.push("omega".to_owned());
    let tactic_line = format!("first | {}", tactic_branches.join(" | "));
    let lean_source = format!(
        concat!(
            "-- Auto-exported by `zil prove --export-lean`\n",
            "-- Root-Obligation: {root_ob}\n",
            "-- Statement-FP: {stmt_fp}\n",
            "-- Transitive-Defs-FP: {defs_fp}\n\n",
            "set_option linter.unusedSimpArgs false\n\n",
            "{defs}",
            "{stmt} := by\n",
            "  {tactic_line}\n\n",
            "#check (@{lean_name} : {expected_ty})\n",
            "#print axioms {lean_name}\n"
        ),
        root_ob = root_obligation,
        stmt_fp = statement_fp,
        defs_fp = transitive_defs_fp,
        defs = defs_block,
        stmt = canonical_statement,
        tactic_line = tactic_line,
        lean_name = lean_name,
        expected_ty = expected_lean_type,
    );
    let lean_source_sha256 = Fingerprint::of(lean_source.as_bytes()).to_hex();
    fs::write(&file_path, &lean_source)
        .map_err(|e| format!("failed writing {}: {e}", file_path.display()))?;
    Ok(ExportedLeanTheorem {
        name: display_name.to_owned(),
        root_obligation,
        expected_lean_type,
        file_path,
        canonical_statement,
        statement_fp,
        transitive_defs_fp: transitive_defs_fp.to_owned(),
        lean_source_sha256,
        lean_source,
        exported_model_obligations,
    })
}

/// Exports `#model` definitions (with bodies) and `#lemma` theorems of `spec` into standalone
/// `.lean` files under `out_dir`, locking statement, definition, and file SHA-256 hashes.
pub fn export_lean_module(
    spec: &SpecModule,
    out_dir: &Path,
) -> Result<Vec<ExportedLeanTheorem>, String> {
    export_lean_module_with_width(spec, out_dir, 64)
}

pub fn export_lean_module_with_width(
    spec: &SpecModule,
    out_dir: &Path,
    pointer_width: u32,
) -> Result<Vec<ExportedLeanTheorem>, String> {
    let pw = normalize_pointer_width(pointer_width);
    if !spec.models.is_empty() {
        let (illegal_models, violations) =
            crate::kernel::validate_standalone_models_for_lean(spec, pw);
        if !illegal_models.is_empty() {
            let reason = violations
                .first()
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "refusing to export invalid/undefined `#model`(s): {}",
                        illegal_models.into_iter().collect::<Vec<_>>().join(", ")
                    )
                });
            return Err(reason);
        }
    }
    fs::create_dir_all(out_dir).map_err(|e| {
        format!(
            "failed to create Lean export directory {}: {e}",
            out_dir.display()
        )
    })?;

    let model_param_ranges = build_model_param_ranges(&spec.models, pw);
    let empty_illegal = BTreeSet::new();
    let emitted = emit_lean_models_in_scc_order(&spec.models, &empty_illegal, pw, true, true)?;
    let mut used_decl_names = emitted.used_decl_names;
    let defs_block = emitted.defs_block;
    let mut simp_lemmas = emitted.simp_lemmas;
    let exported_model_obligations = emitted.exported_model_obligations;
    for std_rule in [
        "List.filter_append",
        "List.map_append",
        "List.append_assoc",
        "List.nil_append",
        "List.append_nil",
    ] {
        simp_lemmas.push(std_rule.to_owned());
    }
    let simp_list = simp_lemmas.join(", ");
    let transitive_defs_fp = Fingerprint::of(defs_block.as_bytes()).to_hex();

    let mut used_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut exported = Vec::new();
    for lemma in &spec.lemmas {
        let lean_name = lean_decl_name(&lemma.name);
        if !is_valid_lean_ident(&lean_name) {
            return Err(format!(
                "invalid Lean identifier `{lean_name}` derived from `#lemma {}`",
                lemma.name
            ));
        }
        for (p, _) in &lemma.params {
            if !is_valid_lean_ident(p) {
                return Err(format!(
                    "invalid Lean parameter identifier `{p}` in `#lemma {}`",
                    lemma.name
                ));
            }
        }
        if let Some(prev) = used_decl_names.insert(lean_name.clone(), lemma.name.clone()) {
            return Err(format!(
                "Lean declaration name collision `{lean_name}` between `{prev}` and `{}`",
                lemma.name
            ));
        }
        crate::kernel::check_formal_statement_domain_for_lean(
            &lemma.name,
            &lemma.params,
            &lemma.requires,
            &lemma.ensures,
            &spec.models,
            None,
            pw,
        )?;
        let guarded_ensures = attach_domain_guards_for_lean(&lemma.ensures, &model_param_ranges);
        let extra_tactics = collect_lean_exists_witness_tactics(&guarded_ensures);
        let (canonical_statement, expected_lean_type) = build_lean_theorem_sig(
            &lean_name,
            &lemma.params,
            &lemma.requires,
            &guarded_ensures,
            pw,
            true,
        )?;
        let thm = write_exported_lean_file(
            out_dir,
            &lemma.name,
            format!("lemma::{}", lemma.name),
            &lean_name,
            canonical_statement,
            expected_lean_type,
            &defs_block,
            &transitive_defs_fp,
            &simp_list,
            &extra_tactics,
            exported_model_obligations.clone(),
            &mut used_paths,
        )?;
        exported.push(thm);
    }
    Ok(exported)
}

fn ir_int_ty_name(it: IntTy) -> &'static str {
    match it {
        IntTy::U8 => "u8",
        IntTy::I8 => "i8",
        IntTy::U16 => "u16",
        IntTy::I16 => "i16",
        IntTy::U32 => "u32",
        IntTy::I32 => "i32",
        IntTy::U64 => "u64",
        IntTy::I64 => "i64",
        IntTy::Usize => "usize",
        IntTy::Isize => "isize",
    }
}

fn const_int_to_formal(it: IntTy, bits: u128, pw: u32) -> FormalInt {
    match it {
        IntTy::U8 => FormalInt::from_u64((bits & 0xFF) as u64),
        IntTy::U16 => FormalInt::from_u64((bits & 0xFFFF) as u64),
        IntTy::U32 => FormalInt::from_u64((bits & 0xFFFF_FFFF) as u64),
        IntTy::U64 => FormalInt::from_u64(bits as u64),
        IntTy::Usize => {
            if pw == 32 {
                FormalInt::from_u64((bits & 0xFFFF_FFFF) as u64)
            } else {
                FormalInt::from_u64(bits as u64)
            }
        }
        IntTy::I8 => FormalInt::from_i64((bits as u8 as i8) as i64),
        IntTy::I16 => FormalInt::from_i64((bits as u16 as i16) as i64),
        IntTy::I32 => FormalInt::from_i64((bits as u32 as i32) as i64),
        IntTy::I64 => FormalInt::from_i64(bits as i64),
        IntTy::Isize => {
            if pw == 32 {
                FormalInt::from_i64((bits as u32 as i32) as i64)
            } else {
                FormalInt::from_i64(bits as i64)
            }
        }
    }
}

#[derive(Clone, Debug)]
struct LeanSpecPath {
    path_conds: Vec<FormalExpr>,
    no_trap_conds: Vec<FormalExpr>,
    ret_expr: Option<FormalExpr>,
}

fn eval_operand_for_lean(
    op: &Operand,
    locals: &BTreeMap<Local, FormalExpr>,
    pw: u32,
) -> Result<FormalExpr, String> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => {
            let loc = p
                .as_local()
                .ok_or_else(|| "projected place unsupported in Lean `#spec` export".to_owned())?;
            locals
                .get(&loc)
                .cloned()
                .ok_or_else(|| format!("uninitialized local `{loc:?}` in Lean `#spec` export"))
        }
        Operand::Const(ConstValue::Bool(b)) => Ok(FormalExpr::Bool(*b)),
        Operand::Const(ConstValue::Int { ty, bits }) => {
            Ok(FormalExpr::Int(const_int_to_formal(*ty, *bits, pw)))
        }
        Operand::Const(_) | Operand::Pooled(_) => {
            Err("non-scalar constant unsupported in Lean `#spec` export".to_owned())
        }
    }
}

fn operand_int_ty(op: &Operand, func: &IrFunction, ir: &IrModule) -> Option<IntTy> {
    match op {
        Operand::Const(ConstValue::Int { ty, .. }) => Some(*ty),
        Operand::Copy(p) | Operand::Move(p) => {
            let loc = p.as_local()?;
            let ld = func.body.locals.get(loc.index())?;
            match ir.tys.get(ld.ty)? {
                TyKind::Int(it) => Some(*it),
                _ => None,
            }
        }
        _ => None,
    }
}

fn operand_is_bool(op: &Operand, func: &IrFunction, ir: &IrModule) -> bool {
    match op {
        Operand::Const(ConstValue::Bool(_)) => true,
        Operand::Copy(p) | Operand::Move(p) => p
            .as_local()
            .and_then(|loc| func.body.locals.get(loc.index()))
            .and_then(|ld| ir.tys.get(ld.ty))
            .is_some_and(|tk| matches!(tk, TyKind::Bool)),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_pure_ir_paths_for_lean(
    func: &IrFunction,
    ir: &IrModule,
    bi: usize,
    mut locals: BTreeMap<Local, FormalExpr>,
    path_conds: Vec<FormalExpr>,
    mut no_trap_conds: Vec<FormalExpr>,
    visiting: &mut BTreeSet<usize>,
    depth: usize,
    pw: u32,
    out: &mut Vec<LeanSpecPath>,
) -> Result<(), String> {
    if out.len() > 32 || depth > 24 {
        return Err("control-flow path budget exceeded for Lean `#spec` export".to_owned());
    }
    if !visiting.insert(bi) {
        return Err("loops/cycles are unsupported in Lean `#spec` export".to_owned());
    }
    let blk = func
        .body
        .blocks
        .get(bi)
        .ok_or_else(|| format!("missing IR block {bi}"))?;

    for inst in &blk.instructions {
        match &inst.kind {
            InstructionKind::StorageLive(_)
            | InstructionKind::StorageDead(_)
            | InstructionKind::ScopeEnter(_)
            | InstructionKind::ScopeExit { .. } => {}
            InstructionKind::Drop { place } => {
                // Only scalar Copy locals can be dropped trivially without destructor effects.
                let Some(loc) = place.as_local() else {
                    visiting.remove(&bi);
                    return Err("non-local drop unsupported in Lean `#spec` export".to_owned());
                };
                let is_scalar = func
                    .body
                    .locals
                    .get(loc.index())
                    .and_then(|ld| ir.tys.get(ld.ty))
                    .is_some_and(|tk| matches!(tk, TyKind::Int(_) | TyKind::Bool));
                if !is_scalar {
                    visiting.remove(&bi);
                    return Err("non-scalar drop unsupported in Lean `#spec` export".to_owned());
                }
            }
            InstructionKind::Assign { dest, value } => {
                let Some(loc) = dest.as_local() else {
                    visiting.remove(&bi);
                    return Err(
                        "projected assignment unsupported in Lean `#spec` export".to_owned()
                    );
                };
                let expr = match value {
                    Rvalue::Use(op) => eval_operand_for_lean(op, &locals, pw)?,
                    Rvalue::Unary { op, operand } => {
                        let inner = eval_operand_for_lean(operand, &locals, pw)?;
                        match op {
                            IrUnOp::Not => FormalExpr::Unary {
                                op: FormalUnOp::Not,
                                expr: Box::new(inner),
                            },
                            IrUnOp::Neg => {
                                if let Some(it) = operand_int_ty(operand, func, ir) {
                                    let neg = FormalExpr::Unary {
                                        op: FormalUnOp::Neg,
                                        expr: Box::new(inner.clone()),
                                    };
                                    if let Some(guard) = UnOpNormalGuard::for_int_unop(*op, it, pw)
                                    {
                                        no_trap_conds.extend(guard.encode_formal_expr(&inner));
                                    }
                                    neg
                                } else {
                                    visiting.remove(&bi);
                                    return Err(
                                        "non-integer unary neg unsupported in Lean `#spec` export"
                                            .to_owned(),
                                    );
                                }
                            }
                            IrUnOp::WrappingNeg => {
                                visiting.remove(&bi);
                                return Err(
                                    "wrapping neg unsupported in Lean `#spec` export".to_owned()
                                );
                            }
                        }
                    }
                    Rvalue::Binary { op, lhs, rhs } => {
                        let l = eval_operand_for_lean(lhs, &locals, pw)?;
                        let r = eval_operand_for_lean(rhs, &locals, pw)?;
                        let int_ty =
                            operand_int_ty(lhs, func, ir).or_else(|| operand_int_ty(rhs, func, ir));
                        let fop = match op {
                            IrBinOp::Add => FormalBinOp::Add,
                            IrBinOp::Sub => FormalBinOp::Sub,
                            IrBinOp::Mul => FormalBinOp::Mul,
                            IrBinOp::Div => FormalBinOp::Div,
                            IrBinOp::Rem => FormalBinOp::Mod,
                            IrBinOp::Eq => FormalBinOp::Eq,
                            IrBinOp::Ne => FormalBinOp::Ne,
                            IrBinOp::Lt => FormalBinOp::Lt,
                            IrBinOp::Le => FormalBinOp::Le,
                            IrBinOp::Gt => FormalBinOp::Gt,
                            IrBinOp::Ge => FormalBinOp::Ge,
                            _ => {
                                visiting.remove(&bi);
                                return Err(format!(
                                    "binary op `{op:?}` unsupported in Lean `#spec` export"
                                ));
                            }
                        };
                        let res_expr = FormalExpr::Binary {
                            op: fop,
                            lhs: Box::new(l.clone()),
                            rhs: Box::new(r.clone()),
                        };
                        if matches!(
                            op,
                            IrBinOp::Add
                                | IrBinOp::Sub
                                | IrBinOp::Mul
                                | IrBinOp::Div
                                | IrBinOp::Rem
                        ) {
                            let Some(it) = int_ty else {
                                visiting.remove(&bi);
                                return Err(format!(
                                    "non-integer `{op:?}` unsupported in Lean `#spec` export"
                                ));
                            };
                            if let Some(guard) = BinOpNormalGuard::for_int_binop(*op, it, pw) {
                                no_trap_conds.extend(guard.encode_formal_expr(&l, &r, &res_expr));
                            }
                        }
                        res_expr
                    }
                    Rvalue::Convert { to, .. } => {
                        visiting.remove(&bi);
                        if matches!(ir.tys.get(*to), Some(TyKind::Float(_))) {
                            return Err(
                                "float conversion unsupported in Lean `#spec` export".to_owned()
                            );
                        }
                        return Err(format!(
                            "IR conversion `{value:?}` unsupported in Lean `#spec` export"
                        ));
                    }
                    _ => {
                        visiting.remove(&bi);
                        return Err(format!(
                            "IR rvalue `{value:?}` unsupported in Lean `#spec` export"
                        ));
                    }
                };
                locals.insert(loc, expr);
            }
            other => {
                visiting.remove(&bi);
                return Err(format!(
                    "IR instruction `{other:?}` unsupported in Lean `#spec` export"
                ));
            }
        }
    }

    let term_res = match &blk.terminator {
        Terminator::Return { value } => {
            let ret_expr = eval_operand_for_lean(value, &locals, pw)?;
            out.push(LeanSpecPath {
                path_conds,
                no_trap_conds,
                ret_expr: Some(ret_expr),
            });
            Ok(())
        }
        Terminator::Goto { target } => eval_pure_ir_paths_for_lean(
            func,
            ir,
            target.index(),
            locals,
            path_conds,
            no_trap_conds,
            visiting,
            depth + 1,
            pw,
            out,
        ),
        Terminator::Assert {
            cond,
            expected,
            target,
            ..
        } => {
            let c = eval_operand_for_lean(cond, &locals, pw)?;
            let guard = if *expected {
                c
            } else {
                FormalExpr::Unary {
                    op: FormalUnOp::Not,
                    expr: Box::new(c),
                }
            };
            no_trap_conds.push(guard);
            eval_pure_ir_paths_for_lean(
                func,
                ir,
                target.index(),
                locals,
                path_conds,
                no_trap_conds,
                visiting,
                depth + 1,
                pw,
                out,
            )
        }
        Terminator::Switch {
            discr,
            arms,
            otherwise,
        } => {
            let d = eval_operand_for_lean(discr, &locals, pw)?;
            let is_bool = operand_is_bool(discr, func, ir);
            let mut else_conds = path_conds.clone();
            for (val, tgt) in arms {
                let arm_cond = if is_bool {
                    if *val != 0 {
                        d.clone()
                    } else {
                        FormalExpr::Unary {
                            op: FormalUnOp::Not,
                            expr: Box::new(d.clone()),
                        }
                    }
                } else {
                    FormalExpr::Binary {
                        op: FormalBinOp::Eq,
                        lhs: Box::new(d.clone()),
                        rhs: Box::new(FormalExpr::Int(FormalInt::from_unsigned_wide(*val))),
                    }
                };
                let mut arm_path = path_conds.clone();
                arm_path.push(arm_cond.clone());
                eval_pure_ir_paths_for_lean(
                    func,
                    ir,
                    tgt.index(),
                    locals.clone(),
                    arm_path,
                    no_trap_conds.clone(),
                    visiting,
                    depth + 1,
                    pw,
                    out,
                )?;
                else_conds.push(FormalExpr::Unary {
                    op: FormalUnOp::Not,
                    expr: Box::new(arm_cond),
                });
            }
            eval_pure_ir_paths_for_lean(
                func,
                ir,
                otherwise.index(),
                locals,
                else_conds,
                no_trap_conds,
                visiting,
                depth + 1,
                pw,
                out,
            )
        }
        Terminator::Trap(_) => {
            no_trap_conds.push(FormalExpr::Bool(false));
            out.push(LeanSpecPath {
                path_conds,
                no_trap_conds,
                ret_expr: None,
            });
            Ok(())
        }
        Terminator::Call { .. } | Terminator::Unreachable => {
            Err("calls/unreachable unsupported in Lean `#spec` export".to_owned())
        }
    };

    visiting.remove(&bi);
    term_res
}

fn subst_formal_ident(
    e: &FormalExpr,
    target: &str,
    replacement: &FormalExpr,
    param_names: &BTreeSet<String>,
) -> FormalExpr {
    match e {
        FormalExpr::Ident(id) if id == target => replacement.clone(),
        FormalExpr::Old(inner) => {
            if let FormalExpr::Ident(id) = inner.as_ref()
                && param_names.contains(id)
            {
                FormalExpr::Ident(id.clone())
            } else {
                FormalExpr::Old(Box::new(subst_formal_ident(
                    inner,
                    target,
                    replacement,
                    param_names,
                )))
            }
        }
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_formal_ident(expr, target, replacement, param_names)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_formal_ident(lhs, target, replacement, param_names)),
            rhs: Box::new(subst_formal_ident(rhs, target, replacement, param_names)),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(subst_formal_ident(cond, target, replacement, param_names)),
            then_br: Box::new(subst_formal_ident(
                then_br,
                target,
                replacement,
                param_names,
            )),
            else_br: Box::new(subst_formal_ident(
                else_br,
                target,
                replacement,
                param_names,
            )),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| subst_formal_ident(a, target, replacement, param_names))
                .collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(subst_formal_ident(
                receiver,
                target,
                replacement,
                param_names,
            )),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| subst_formal_ident(a, target, replacement, param_names))
                .collect(),
        },
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| subst_formal_ident(x, target, replacement, param_names))
                .collect(),
        ),
        FormalExpr::Lambda { params, body } => {
            if params.iter().any(|p| p == target) {
                e.clone()
            } else {
                FormalExpr::Lambda {
                    params: params.clone(),
                    body: Box::new(subst_formal_ident(body, target, replacement, param_names)),
                }
            }
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            if var == target {
                e.clone()
            } else {
                FormalExpr::Quant {
                    kind: *kind,
                    var: var.clone(),
                    ty: ty.clone(),
                    body: Box::new(subst_formal_ident(body, target, replacement, param_names)),
                }
            }
        }
        other => other.clone(),
    }
}

fn conjoin_formal(exprs: &[FormalExpr]) -> FormalExpr {
    let mut iter = exprs.iter().cloned();
    let Some(first) = iter.next() else {
        return FormalExpr::Bool(true);
    };
    iter.fold(first, |acc, next| FormalExpr::Binary {
        op: FormalBinOp::And,
        lhs: Box::new(acc),
        rhs: Box::new(next),
    })
}

fn imply_formal(hyps: &[FormalExpr], concl: FormalExpr) -> FormalExpr {
    let mut acc = concl;
    for h in hyps.iter().rev() {
        acc = FormalExpr::Binary {
            op: FormalBinOp::Implies,
            lhs: Box::new(h.clone()),
            rhs: Box::new(acc),
        };
    }
    acc
}

fn subst_formal_let_map(
    e: &FormalExpr,
    bindings: &BTreeMap<String, FormalExpr>,
    param_names: &BTreeSet<String>,
) -> FormalExpr {
    if bindings.is_empty() {
        return e.clone();
    }
    match e {
        FormalExpr::Ident(id) => bindings.get(id).cloned().unwrap_or_else(|| e.clone()),
        FormalExpr::Old(inner) => {
            if let FormalExpr::Ident(id) = inner.as_ref()
                && !bindings.contains_key(id)
                && param_names.contains(id)
            {
                FormalExpr::Ident(id.clone())
            } else {
                FormalExpr::Old(Box::new(subst_formal_let_map(inner, bindings, param_names)))
            }
        }
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_formal_let_map(expr, bindings, param_names)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_formal_let_map(lhs, bindings, param_names)),
            rhs: Box::new(subst_formal_let_map(rhs, bindings, param_names)),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(subst_formal_let_map(cond, bindings, param_names)),
            then_br: Box::new(subst_formal_let_map(then_br, bindings, param_names)),
            else_br: Box::new(subst_formal_let_map(else_br, bindings, param_names)),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| subst_formal_let_map(a, bindings, param_names))
                .collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(subst_formal_let_map(receiver, bindings, param_names)),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| subst_formal_let_map(a, bindings, param_names))
                .collect(),
        },
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| subst_formal_let_map(x, bindings, param_names))
                .collect(),
        ),
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(subst_formal_let_map(base, bindings, param_names)),
            name: name.clone(),
        },
        FormalExpr::Deref(inner) => {
            FormalExpr::Deref(Box::new(subst_formal_let_map(inner, bindings, param_names)))
        }
        FormalExpr::Cast { expr, ty } => FormalExpr::Cast {
            expr: Box::new(subst_formal_let_map(expr, bindings, param_names)),
            ty: ty.clone(),
        },
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(subst_formal_let_map(base, bindings, param_names)),
            index: Box::new(subst_formal_let_map(index, bindings, param_names)),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(subst_formal_let_map(base, bindings, param_names)),
            start: start
                .as_ref()
                .map(|s| Box::new(subst_formal_let_map(s, bindings, param_names))),
            end: end
                .as_ref()
                .map(|en| Box::new(subst_formal_let_map(en, bindings, param_names))),
        },
        FormalExpr::Lambda { params, body } => {
            let mut inner_bindings = bindings.clone();
            for p in params {
                inner_bindings.remove(p);
            }
            FormalExpr::Lambda {
                params: params.clone(),
                body: Box::new(subst_formal_let_map(body, &inner_bindings, param_names)),
            }
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let mut inner_bindings = bindings.clone();
            inner_bindings.remove(var);
            FormalExpr::Quant {
                kind: *kind,
                var: var.clone(),
                ty: ty.clone(),
                body: Box::new(subst_formal_let_map(body, &inner_bindings, param_names)),
            }
        }
        other => other.clone(),
    }
}

/// Strict per-root Lean 4 exporter (`ProofPolicy::StrictLean` / `ProofPolicy::Lean`):
/// exports EVERY supported `#lemma`, `#law`, AND pure loop-free Body-IR `#spec` (`ensures` &
/// `no_trap`) with exact `root_obligation` mapping, excluding illegal/bodyless `#model`s and
/// recording every unsupported root cleanly in `skipped_unsupported`.
pub fn export_lean_module_for_strict(
    spec: &SpecModule,
    verified: Option<&VerifiedModule>,
    out_dir: &Path,
    pointer_width: u32,
    illegal_models: &BTreeSet<String>,
) -> Result<LeanStrictExport, String> {
    let pw = normalize_pointer_width(pointer_width);
    fs::create_dir_all(out_dir).map_err(|e| {
        format!(
            "failed to create Lean export directory {}: {e}",
            out_dir.display()
        )
    })?;

    let mut result = LeanStrictExport::default();

    // Emit valid `#model` definitions in Tarjan SCC topological order (callees BEFORE callers),
    // using Lean 4 `mutual ... end` + `termination_by`/`decreasing_by omega` for supported cycles
    // and failing closed early on unsupported recursive cycles.
    let emitted_models =
        emit_lean_models_in_scc_order(&spec.models, illegal_models, pw, false, false)?;
    let mut used_decl_names = emitted_models.used_decl_names;
    let allowed_models = emitted_models.allowed_models;
    let defs_block = emitted_models.defs_block;
    let mut simp_lemmas = emitted_models.simp_lemmas;
    let exported_model_obligations = emitted_models.exported_model_obligations;
    for std_rule in [
        "List.filter_append",
        "List.map_append",
        "List.append_assoc",
        "List.nil_append",
        "List.append_nil",
    ] {
        simp_lemmas.push(std_rule.to_owned());
    }
    let simp_list = simp_lemmas.join(", ");
    let transitive_defs_fp = Fingerprint::of(defs_block.as_bytes()).to_hex();
    let valid_models: Vec<ModelFnDecl> = spec
        .models
        .iter()
        .filter(|m| allowed_models.contains(&m.name))
        .cloned()
        .collect();
    let model_param_ranges = build_model_param_ranges(&valid_models, pw);
    let mut used_paths: BTreeSet<PathBuf> = BTreeSet::new();

    let ir_mod = verified.map(VerifiedModule::module);

    // 1. Export `#lemma`s
    for lemma in &spec.lemmas {
        let root_ob = format!("lemma::{}", lemma.name);
        let lean_name = lean_decl_name(&lemma.name);
        if !is_valid_lean_ident(&lean_name)
            || !lemma.params.iter().all(|(p, _)| is_valid_lean_ident(p))
        {
            result.skipped_unsupported.push((
                root_ob,
                format!("invalid Lean identifier in `#lemma {}`", lemma.name),
            ));
            continue;
        }
        if let Some(prev) = used_decl_names.get(&lean_name) {
            result.skipped_unsupported.push((
                root_ob,
                format!("Lean name collision `{lean_name}` with `{prev}`"),
            ));
            continue;
        }
        let expr_check = lemma
            .requires
            .iter()
            .chain(lemma.ensures.iter())
            .try_for_each(|e| validate_expr_for_strict_lean(e, pw, &allowed_models));
        if let Err(reason) = expr_check {
            result.skipped_unsupported.push((root_ob, reason));
            continue;
        }
        if let Err(reason) = crate::kernel::check_formal_statement_domain_for_lean(
            &lemma.name,
            &lemma.params,
            &lemma.requires,
            &lemma.ensures,
            &valid_models,
            ir_mod,
            pw,
        ) {
            result.skipped_unsupported.push((root_ob, reason));
            continue;
        }
        let guarded_ensures = attach_domain_guards_for_lean(&lemma.ensures, &model_param_ranges);
        let extra_tactics = collect_lean_exists_witness_tactics(&guarded_ensures);
        match build_lean_theorem_sig(
            &lean_name,
            &lemma.params,
            &lemma.requires,
            &guarded_ensures,
            pw,
            false,
        ) {
            Ok((canonical_statement, expected_lean_type)) => {
                used_decl_names.insert(lean_name.clone(), lemma.name.clone());
                let thm = write_exported_lean_file(
                    out_dir,
                    &lemma.name,
                    root_ob,
                    &lean_name,
                    canonical_statement,
                    expected_lean_type,
                    &defs_block,
                    &transitive_defs_fp,
                    &simp_list,
                    &extra_tactics,
                    exported_model_obligations.clone(),
                    &mut used_paths,
                )?;
                result.exported.push(thm);
            }
            Err(reason) => result.skipped_unsupported.push((root_ob, reason)),
        }
    }

    // 2. Export `#law`s
    for law in &spec.laws {
        let law_display = format!("law::{}", law.name);
        let root_ob = format!("lemma::{law_display}");
        let lean_name = lean_decl_name(&law_display);
        if !is_valid_lean_ident(&lean_name)
            || !law.params.iter().all(|(p, _)| is_valid_lean_ident(p))
        {
            result.skipped_unsupported.push((
                root_ob,
                format!("invalid Lean identifier in `#law {}`", law.name),
            ));
            continue;
        }
        if let Err(reason) = validate_expr_for_strict_lean(&law.prop, pw, &allowed_models) {
            result.skipped_unsupported.push((root_ob, reason));
            continue;
        }
        if let Err(reason) = crate::kernel::check_formal_statement_domain_for_lean(
            &law_display,
            &law.params,
            &[],
            std::slice::from_ref(&law.prop),
            &valid_models,
            ir_mod,
            pw,
        ) {
            result.skipped_unsupported.push((root_ob, reason));
            continue;
        }
        let guarded_law =
            attach_domain_guards_for_lean(std::slice::from_ref(&law.prop), &model_param_ranges);
        let extra_tactics = collect_lean_exists_witness_tactics(&guarded_law);
        match build_lean_theorem_sig(&lean_name, &law.params, &[], &guarded_law, pw, false) {
            Ok((canonical_statement, expected_lean_type)) => {
                used_decl_names.insert(lean_name.clone(), law_display.clone());
                let thm = write_exported_lean_file(
                    out_dir,
                    &law_display,
                    root_ob,
                    &lean_name,
                    canonical_statement,
                    expected_lean_type,
                    &defs_block,
                    &transitive_defs_fp,
                    &simp_list,
                    &extra_tactics,
                    exported_model_obligations.clone(),
                    &mut used_paths,
                )?;
                result.exported.push(thm);
            }
            Err(reason) => result.skipped_unsupported.push((root_ob, reason)),
        }
    }

    // 3. Export supported pure loop-free Body-IR `#spec` clauses (`ensures` & `no_trap`)
    //    AND strictly validate spec-local `GhostLet` / reject unsupported `GhostVar` (P0-3)!
    for sp in &spec.specs {
        let target_display = sp.target.join(".");
        let func_opt = ir_mod.and_then(|ir| {
            ir.functions.iter().find(|f| {
                f.name == target_display || sp.target.last().is_some_and(|l| f.name == *l)
            })
        });

        // Build full IR parameter typing environment (for validating `let`/`ghost let` even on
        // non-scalar/looping functions before deciding Lean export eligibility).
        let mut ir_var_tys: BTreeMap<String, crate::expr::LogicTy> = BTreeMap::new();
        let mut ir_param_names: BTreeSet<String> = BTreeSet::new();
        if let (Some(ir), Some(func)) = (ir_mod, func_opt) {
            for pi in 0..(func.body.param_count as usize) {
                if let Some(ld) = func.body.locals.get(pi) {
                    let pname = ld
                        .name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| format!("_p{pi}"));
                    ir_param_names.insert(pname.clone());
                    ir_var_tys.insert(pname, crate::expr::logic_ty_from_ir(ir, ld.ty));
                }
            }
        }

        let mut requires: Vec<FormalExpr> = Vec::new();
        let mut ensures_list: Vec<(usize, FormalExpr)> = Vec::new();
        let mut has_no_trap = false;
        let mut ens_idx = 0usize;
        let mut let_bindings: BTreeMap<String, FormalExpr> = BTreeMap::new();
        let mut spec_has_fatal_err = false;
        for c in &sp.clauses {
            match c {
                FormalClause::GhostVar { name, .. } => {
                    spec_has_fatal_err = true;
                    result.spec_errors.push((
                        spec_clause_key(spec, sp, &format!("ghost_var_{name}")),
                        format!(
                            "spec-local `ghost var {name}` in `#spec {target_display}` is unsupported (refusing to silently ignore mutable ghost variable)"
                        ),
                    ));
                }
                FormalClause::GhostLet { name, value } => {
                    let subst_val = subst_formal_let_map(value, &let_bindings, &ir_param_names);
                    let let_tag = format!("spec::{target_display}::let::{name}");
                    match crate::kernel::check_formal_expr_for_lean(
                        &let_tag,
                        &ir_var_tys,
                        &requires,
                        &subst_val,
                        &valid_models,
                        ir_mod,
                        pw,
                    ) {
                        Ok(()) => {
                            let_bindings.insert(name.clone(), subst_val);
                        }
                        Err(reason) => {
                            spec_has_fatal_err = true;
                            result.spec_errors.push((
                                spec_clause_key(spec, sp, &format!("ghost_let_{name}")),
                                format!(
                                    "invalid spec-local `let {name}` in `#spec {target_display}`: {reason}"
                                ),
                            ));
                        }
                    }
                }
                FormalClause::Requires(r) => {
                    requires.push(subst_formal_let_map(r, &let_bindings, &ir_param_names));
                }
                FormalClause::Ensures(e) => {
                    ensures_list.push((
                        ens_idx,
                        subst_formal_let_map(e, &let_bindings, &ir_param_names),
                    ));
                    ens_idx += 1;
                }
                FormalClause::NoTrap => has_no_trap = true,
                _ => {}
            }
        }
        if spec_has_fatal_err {
            continue;
        }
        if ensures_list.is_empty() && !has_no_trap {
            continue;
        }

        let Some(ir) = ir_mod else {
            for (ei, _) in &ensures_list {
                result.skipped_unsupported.push((
                    spec_clause_key(spec, sp, &format!("ensures_{ei}")),
                    "no lowered IR module available for `#spec` Lean export".to_owned(),
                ));
            }
            if has_no_trap {
                result.skipped_unsupported.push((
                    spec_clause_key(spec, sp, "no_trap"),
                    "no lowered IR module available for `#spec` Lean export".to_owned(),
                ));
            }
            continue;
        };

        let Some(func) = func_opt else {
            for (ei, _) in &ensures_list {
                result.skipped_unsupported.push((
                    spec_clause_key(spec, sp, &format!("ensures_{ei}")),
                    format!("target function `{target_display}` not found in IR"),
                ));
            }
            if has_no_trap {
                result.skipped_unsupported.push((
                    spec_clause_key(spec, sp, "no_trap"),
                    format!("target function `{target_display}` not found in IR"),
                ));
            }
            continue;
        };

        // Check return & parameter types (must be machine Int or Bool).
        let mut fn_params: Vec<(String, String)> = Vec::new();
        let mut param_names: BTreeSet<String> = BTreeSet::new();
        let mut init_locals: BTreeMap<Local, FormalExpr> = BTreeMap::new();
        let mut sig_err: Option<String> = None;

        for pi in 0..(func.body.param_count as usize) {
            let Some(ld) = func.body.locals.get(pi) else {
                sig_err = Some("missing parameter local in IR".to_owned());
                break;
            };
            let pname = ld
                .name
                .clone()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("_p{pi}"));
            if !is_valid_lean_ident(&pname) {
                sig_err = Some(format!(
                    "parameter `{pname}` of `{target_display}` is not a valid Lean identifier"
                ));
                break;
            }
            let pty_str = match ir.tys.get(ld.ty) {
                Some(TyKind::Int(it)) => ir_int_ty_name(*it).to_owned(),
                Some(TyKind::Bool) => "bool".to_owned(),
                other => {
                    sig_err = Some(format!(
                        "parameter `{pname}` of `{target_display}` has unsupported IR type `{other:?}` for Lean 4 export"
                    ));
                    break;
                }
            };
            fn_params.push((pname.clone(), pty_str));
            param_names.insert(pname.clone());
            init_locals.insert(Local::from_index(pi), FormalExpr::Ident(pname));
        }

        if sig_err.is_none()
            && !matches!(
                ir.tys.get(func.body.result),
                Some(TyKind::Int(_) | TyKind::Bool)
            )
        {
            sig_err = Some(format!(
                "return type of `{target_display}` is unsupported for Lean 4 `#spec` export"
            ));
        }

        let mut paths = Vec::new();
        if sig_err.is_none() {
            let mut visiting = BTreeSet::new();
            if let Err(e) = eval_pure_ir_paths_for_lean(
                func,
                ir,
                0,
                init_locals,
                Vec::new(),
                Vec::new(),
                &mut visiting,
                0,
                pw,
                &mut paths,
            ) {
                sig_err = Some(e);
            }
        }
        if sig_err.is_none() && paths.is_empty() {
            sig_err = Some(format!(
                "function `{target_display}` produced 0 symbolic paths"
            ));
        }
        if sig_err.is_none() {
            for r in &requires {
                if let Err(e) = validate_expr_for_strict_lean(r, pw, &allowed_models) {
                    sig_err = Some(e);
                    break;
                }
            }
        }

        if let Some(reason) = sig_err {
            for (ei, _) in &ensures_list {
                result.skipped_unsupported.push((
                    spec_clause_key(spec, sp, &format!("ensures_{ei}")),
                    reason.clone(),
                ));
            }
            if has_no_trap {
                result
                    .skipped_unsupported
                    .push((spec_clause_key(spec, sp, "no_trap"), reason));
            }
            continue;
        }

        // Export `no_trap` theorem if present.
        if has_no_trap {
            let root_ob = spec_clause_key(spec, sp, "no_trap");
            let thm_display = format!("spec::{root_ob}");
            let lean_name = lean_decl_name(&thm_display);
            let path_goals: Vec<FormalExpr> = paths
                .iter()
                .map(|p| imply_formal(&p.path_conds, conjoin_formal(&p.no_trap_conds)))
                .collect();
            let combined_goal = conjoin_formal(&path_goals);
            match build_lean_theorem_sig(
                &lean_name,
                &fn_params,
                &requires,
                std::slice::from_ref(&combined_goal),
                pw,
                false,
            ) {
                Ok((canonical_statement, expected_lean_type)) => {
                    used_decl_names.insert(lean_name.clone(), thm_display.clone());
                    let thm = write_exported_lean_file(
                        out_dir,
                        &thm_display,
                        root_ob,
                        &lean_name,
                        canonical_statement,
                        expected_lean_type,
                        &defs_block,
                        &transitive_defs_fp,
                        &simp_list,
                        &[],
                        exported_model_obligations.clone(),
                        &mut used_paths,
                    )?;
                    result.exported.push(thm);
                }
                Err(reason) => result.skipped_unsupported.push((root_ob, reason)),
            }
        }

        // Export each `ensures_i` theorem.
        for (ei, ens_expr) in &ensures_list {
            let root_ob = spec_clause_key(spec, sp, &format!("ensures_{ei}"));
            let mut path_goals: Vec<FormalExpr> = Vec::new();
            let mut expr_err: Option<String> = None;
            for p in &paths {
                let Some(ret_expr) = &p.ret_expr else {
                    // Trapping path: does not return normally.
                    continue;
                };
                let subst_ens = subst_formal_ident(ens_expr, "result", ret_expr, &param_names);
                if let Err(e) = validate_expr_for_strict_lean(&subst_ens, pw, &allowed_models) {
                    expr_err = Some(e);
                    break;
                }
                let mut hyps = p.path_conds.clone();
                hyps.extend(p.no_trap_conds.iter().cloned());
                path_goals.push(imply_formal(&hyps, subst_ens));
            }
            if let Some(reason) = expr_err {
                result.skipped_unsupported.push((root_ob, reason));
                continue;
            }
            let combined_goal = conjoin_formal(&path_goals);
            let thm_display = format!("spec::{root_ob}");
            if let Err(reason) = crate::kernel::check_formal_statement_domain_for_lean(
                &thm_display,
                &fn_params,
                &requires,
                std::slice::from_ref(&combined_goal),
                &valid_models,
                Some(ir),
                pw,
            ) {
                result.skipped_unsupported.push((root_ob, reason));
                continue;
            }
            let guarded_ensures = attach_domain_guards_for_lean(
                std::slice::from_ref(&combined_goal),
                &model_param_ranges,
            );
            let extra_tactics = collect_lean_exists_witness_tactics(&guarded_ensures);
            let lean_name = lean_decl_name(&thm_display);
            match build_lean_theorem_sig(
                &lean_name,
                &fn_params,
                &requires,
                &guarded_ensures,
                pw,
                false,
            ) {
                Ok((canonical_statement, expected_lean_type)) => {
                    used_decl_names.insert(lean_name.clone(), thm_display.clone());
                    let thm = write_exported_lean_file(
                        out_dir,
                        &thm_display,
                        root_ob,
                        &lean_name,
                        canonical_statement,
                        expected_lean_type,
                        &defs_block,
                        &transitive_defs_fp,
                        &simp_list,
                        &extra_tactics,
                        exported_model_obligations.clone(),
                        &mut used_paths,
                    )?;
                    result.exported.push(thm);
                }
                Err(reason) => result.skipped_unsupported.push((root_ob, reason)),
            }
        }
    }

    // 4. Standalone `#model`-only module support (P0-4 + StrictLean):
    //    When a module has valid exported `#model` definitions and NO `#lemma`/`#law`/`#spec`,
    //    emit a lightweight Lean well-formedness file so real `lean` typechecks & proves
    //    termination of all exported `#model` definitions and promotes `model::*` obligations!
    if result.exported.is_empty()
        && result.skipped_unsupported.is_empty()
        && result.spec_errors.is_empty()
        && spec.lemmas.is_empty()
        && spec.laws.is_empty()
        && spec.specs.is_empty()
        && !exported_model_obligations.is_empty()
    {
        let display_name = format!("model_wf::{}", spec.module_name);
        let lean_name = lean_decl_name(&display_name);
        let root_ob = exported_model_obligations[0].clone();
        let canonical_statement = format!("theorem {lean_name} : True");
        let expected_lean_type = "True".to_owned();
        let thm = write_exported_lean_file(
            out_dir,
            &display_name,
            root_ob,
            &lean_name,
            canonical_statement,
            expected_lean_type,
            &defs_block,
            &transitive_defs_fp,
            &simp_list,
            &[],
            exported_model_obligations,
            &mut used_paths,
        )?;
        result.exported.push(thm);
    }

    Ok(result)
}

/// Resolves the external `lean` 4 binary path without mutating environment state.
///
/// Lookup order:
/// 1. `ZIL_LEAN_BIN` environment variable (if set and non-empty).
/// 2. `lean` (or `lean.exe` on Windows) on `PATH`.
/// 3. `$HOME/.elan/bin/lean` and `$HOME/.local/bin/lean` if present as files.
pub fn resolve_lean_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("ZIL_LEAN_BIN")
        && !explicit.is_empty()
    {
        return Some(PathBuf::from(explicit));
    }
    let exe_name = if cfg!(windows) { "lean.exe" } else { "lean" };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home_dir = PathBuf::from(home);
        for rel in [".elan/bin", ".local/bin"] {
            let cand = home_dir.join(rel).join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Queries the version line of a specific `lean` executable (or `"lean-unavailable"`).
pub fn live_lean_version_for_bin(bin_override: Option<&Path>) -> String {
    let bin = match bin_override {
        Some(p) => p.to_path_buf(),
        None => match resolve_lean_binary() {
            Some(p) => p,
            None => return "lean-unavailable".to_owned(),
        },
    };
    zil_base::telemetry::record_external_solver_invocation();
    let Ok(out) = Command::new(&bin).arg("--version").output() else {
        return "lean-unavailable".to_owned();
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if let Some(line) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) {
        return line.to_owned();
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if let Some(line) = stderr.lines().map(str::trim).find(|l| !l.is_empty()) {
        return line.to_owned();
    }
    "lean-unavailable".to_owned()
}

/// Lazily queries and caches the live `lean --version` string once per process so
/// upgrading Lean invalidates cached L4 proof receipts.
pub fn live_lean_version() -> &'static str {
    static LEAN_VERSION: OnceLock<String> = OnceLock::new();
    LEAN_VERSION
        .get_or_init(|| live_lean_version_for_bin(None))
        .as_str()
}

/// Domain-separated cache key for an exported Lean 4 theorem bound to theorem identity,
/// canonical statement, transitive definitions, exact `.lean` source SHA-256, live Lean version,
/// `PROOF_KERNEL_VERSION`, and `PROOF_ENCODER_VERSION`.
pub fn lean_cache_key(exported: &ExportedLeanTheorem, lean_version: &str) -> Fingerprint {
    let mut b = FingerprintBuilder::new();
    let write_str = |b: &mut FingerprintBuilder, s: &str| {
        b.update(&(s.len() as u64).to_le_bytes());
        b.update(s.as_bytes());
    };
    write_str(&mut b, "zil.prove.lean_receipt.v2");
    b.update(&PROOF_CACHE_ABI_VERSION.to_le_bytes());
    b.update(&PROOF_KERNEL_VERSION.to_le_bytes());
    b.update(&PROOF_ENCODER_VERSION.to_le_bytes());
    write_str(&mut b, &exported.name);
    write_str(&mut b, &exported.root_obligation);
    write_str(&mut b, &exported.canonical_statement);
    write_str(&mut b, &exported.expected_lean_type);
    write_str(&mut b, &exported.statement_fp);
    write_str(&mut b, &exported.transitive_defs_fp);
    write_str(&mut b, &exported.lean_source_sha256);
    write_str(&mut b, lean_version);
    b.digest()
}

/// Confirms Lean 4 actually elaborated `#check (@<theorem_name> : <expected_type>)` and printed
/// `<theorem_name> : ...` on stdout (fixing the tautological self-check bug).
fn verify_lean_check_output(stdout: &str, lean_name: &str) -> Result<(), ComparatorError> {
    let prefix_plain = format!("{lean_name} : ");
    let prefix_at = format!("@{lean_name} : ");
    let confirmed = stdout.lines().any(|line| {
        let t = line.trim();
        t.starts_with(&prefix_plain) || t.starts_with(&prefix_at)
    });
    if confirmed {
        Ok(())
    } else {
        Err(ComparatorError::StatementMismatch {
            expected: format!("Lean `#check (@{lean_name} : ...)` confirmation on stdout"),
            actual: stdout.trim().to_owned(),
        })
    }
}

/// Strictly parses `#print axioms <name>` output emitted by real Lean 4 execution.
///
/// Enforces exact line-start formatting (`'<name>' does not depend on any axioms` or
/// `'<name>' depends on axioms: [...]`), balanced `[...]` brackets (supporting multi-line
/// wrapped lists), and **exactly one** `#print axioms` record across the entire stdout
/// (rejecting missing, spoofed, malformed, or duplicate/contradictory lines).
fn parse_lean_printed_axioms(
    stdout: &str,
    theorem_name: &str,
) -> Result<Vec<String>, ComparatorError> {
    let exact_none = format!("'{theorem_name}' does not depend on any axioms");
    let prefix_dep = format!("'{theorem_name}' depends on axioms:");
    let lines: Vec<&str> = stdout.lines().collect();
    let mut found: Option<Vec<String>> = None;
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == exact_none {
            if found.is_some() {
                return Err(ComparatorError::ForbiddenAxiom {
                    axiom: format!("duplicate `#print axioms` output for `{theorem_name}`"),
                });
            }
            found = Some(Vec::new());
            i += 1;
            continue;
        }
        if let Some(rest_first) = trimmed.strip_prefix(&prefix_dep) {
            if found.is_some() {
                return Err(ComparatorError::ForbiddenAxiom {
                    axiom: format!("duplicate `#print axioms` output for `{theorem_name}`"),
                });
            }
            let mut acc = rest_first.trim().to_owned();
            let mut j = i + 1;
            while !acc.contains(']') && j < lines.len() {
                acc.push(' ');
                acc.push_str(lines[j].trim());
                j += 1;
            }
            let Some(inner) = acc
                .trim()
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
            else {
                return Err(ComparatorError::ForbiddenAxiom {
                    axiom: format!(
                        "malformed `#print axioms {theorem_name}` bracketed list: `{acc}`"
                    ),
                });
            };
            let mut axioms = Vec::new();
            for part in inner.split(',') {
                let ax = part.trim();
                if ax.is_empty() {
                    return Err(ComparatorError::ForbiddenAxiom {
                        axiom: format!(
                            "empty entry in `#print axioms {theorem_name}` list: `{acc}`"
                        ),
                    });
                }
                axioms.push(ax.to_owned());
            }
            found = Some(axioms);
            i = j;
            continue;
        }
        // Reject stray `#print axioms` output for any other theorem so output cannot be spoofed.
        if trimmed.starts_with('\'')
            && (trimmed.contains("' depends on axioms:")
                || trimmed.contains("' does not depend on any axioms"))
        {
            return Err(ComparatorError::ForbiddenAxiom {
                axiom: format!("unexpected `#print axioms` line in Lean output: `{trimmed}`"),
            });
        }
        i += 1;
    }

    found.ok_or_else(|| ComparatorError::ForbiddenAxiom {
        axiom: format!("missing `#print axioms {theorem_name}` confirmation from Lean output"),
    })
}

/// Actually executes the external `lean` 4 binary on `exported.file_path`, parses its
/// `#check` and `#print axioms` output, builds a verified [`LeanProofReceipt`], and runs
/// all Comparator checks.
///
/// If `lean` is NOT installed, returns `Err(ComparatorError::LeanBinaryNotFound)`
/// (NEVER faking `proof_object_checked = true` without executing Lean!).
pub fn run_lean_verifier(
    exported: &ExportedLeanTheorem,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    run_lean_verifier_with_bin(exported, None)
}

/// Executes or safely replays an external Lean 4 verification receipt using `cache`.
pub fn run_lean_verifier_with_cache(
    exported: &ExportedLeanTheorem,
    cache: Option<&dyn ProofReuseCache>,
    stats: Option<&mut ProofReuseStats>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    run_lean_verifier_with_policy_and_cache(exported, None, cache, stats, false)
}

/// Executes or safely replays an external Lean 4 receipt with an explicit binary override.
pub fn run_lean_verifier_with_bin_and_cache(
    exported: &ExportedLeanTheorem,
    bin_override: Option<&Path>,
    cache: Option<&dyn ProofReuseCache>,
    stats: Option<&mut ProofReuseStats>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    run_lean_verifier_with_policy_and_cache(exported, bin_override, cache, stats, false)
}

/// Resolves the per-invocation Lean 4 wall-clock timeout in milliseconds from
/// `ZIL_LEAN_TIMEOUT_MS` (default `15_000` ms, clamped to `50..=300_000` ms).
pub fn resolve_lean_timeout_ms() -> u64 {
    const DEFAULT_MS: u64 = 15_000;
    const MIN_MS: u64 = 50;
    const MAX_MS: u64 = 300_000;
    std::env::var("ZIL_LEAN_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|v| v.clamp(MIN_MS, MAX_MS))
        .unwrap_or(DEFAULT_MS)
}

/// Executes or replays an external Lean 4 verifier with explicit live-recheck enforcement.
/// When `require_live_recheck == true` (e.g. `ProofPolicy::StrictLean`), disk/cached JSON
/// receipts are NEVER trusted blindly: `lean` is always re-invoked live on the self-contained
/// `.lean` file on disk!
pub fn run_lean_verifier_with_policy_and_cache(
    exported: &ExportedLeanTheorem,
    bin_override: Option<&Path>,
    cache: Option<&dyn ProofReuseCache>,
    stats: Option<&mut ProofReuseStats>,
    require_live_recheck: bool,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    run_lean_verifier_with_policy_cache_and_cancel(
        exported,
        bin_override,
        cache,
        stats,
        require_live_recheck,
        None,
    )
}

/// Executes or replays an external Lean 4 verifier with live-recheck enforcement and
/// cooperative [`CancellationToken`] support.
pub fn run_lean_verifier_with_policy_cache_and_cancel(
    exported: &ExportedLeanTheorem,
    bin_override: Option<&Path>,
    cache: Option<&dyn ProofReuseCache>,
    mut stats: Option<&mut ProofReuseStats>,
    require_live_recheck: bool,
    cancellation: Option<&CancellationToken>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(ComparatorError::Cancelled);
    }
    let lean_ver = match bin_override {
        Some(p) => live_lean_version_for_bin(Some(p)),
        None => live_lean_version().to_owned(),
    };
    let key = lean_cache_key(exported, &lean_ver);

    // Fail-closed: if the live Lean binary is unavailable OR `require_live_recheck` is active,
    // NEVER bypass live `lean` execution using a cached JSON receipt!
    if !require_live_recheck
        && lean_ver != "lean-unavailable"
        && let Some(c) = cache
    {
        let cached = c.get_lean_for_version(key, &lean_ver);
        let corrupt = c.take_corrupt_lean_rejections();
        if corrupt > 0
            && let Some(st) = stats.as_deref_mut()
        {
            st.lean_replay_rejections += corrupt;
        }
        if let Some(receipt) = cached {
            match verify_lean_receipt(exported, &receipt) {
                Ok(mut rec) => {
                    rec.origin = ProofOrigin::Replayed;
                    if let Some(st) = stats.as_deref_mut() {
                        st.lean_replayed_receipts += 1;
                    }
                    return Ok((receipt, rec));
                }
                Err(_) => {
                    if let Some(st) = stats.as_deref_mut() {
                        st.lean_replay_rejections += 1;
                    }
                    c.evict_lean(key);
                }
            }
        }
    }

    if let Some(st) = stats {
        st.lean_fresh_runs += 1;
    }
    let (receipt, mut rec) =
        run_lean_verifier_with_bin_timeout_and_cancel(exported, bin_override, None, cancellation)?;
    rec.origin = ProofOrigin::Fresh;
    if lean_ver != "lean-unavailable"
        && let Some(c) = cache
    {
        c.put_lean_for_version(key, receipt.clone(), &lean_ver);
    }
    Ok((receipt, rec))
}

/// Verifies a disk-loaded [`LeanProofReceipt`] by FIRST running all static Comparator checks
/// AND THEN unconditionally re-invoking live `lean` on the actual `.lean` file on disk.
/// Prevents forged JSON receipts (`exit_code: 0`) from ever passing cross-process replay!
pub fn verify_lean_disk_receipt_live(
    exported: &ExportedLeanTheorem,
    receipt: &LeanProofReceipt,
    bin_override: Option<&Path>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    let _ = verify_lean_receipt(exported, receipt)?;
    run_lean_verifier_with_bin(exported, bin_override)
}

/// Executes the external Lean 4 verifier using `bin_override` if provided, or [`resolve_lean_binary`].
pub fn run_lean_verifier_with_bin(
    exported: &ExportedLeanTheorem,
    bin_override: Option<&Path>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    run_lean_verifier_with_bin_timeout_and_cancel(exported, bin_override, None, None)
}

/// Executes the external Lean 4 verifier with explicit hard wall-clock timeout (defaulting to
/// [`resolve_lean_timeout_ms`]), cooperative [`CancellationToken`] polling, concurrent pipe
/// draining (preventing stdout/stderr buffer deadlocks), and guaranteed `kill()` + `wait()`
/// child-process reaping on timeout or cancellation.
pub fn run_lean_verifier_with_bin_timeout_and_cancel(
    exported: &ExportedLeanTheorem,
    bin_override: Option<&Path>,
    timeout_ms_override: Option<u64>,
    cancellation: Option<&CancellationToken>,
) -> Result<(LeanProofReceipt, ProofRecord), ComparatorError> {
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(ComparatorError::Cancelled);
    }
    if !exported.file_path.is_file() {
        return Err(ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        });
    }
    let disk_bytes =
        fs::read(&exported.file_path).map_err(|_| ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        })?;
    let disk_sha = Fingerprint::of(&disk_bytes).to_hex();
    if disk_sha != exported.lean_source_sha256 {
        return Err(ComparatorError::ExportedFileTampered {
            expected: exported.lean_source_sha256.clone(),
            actual: disk_sha,
        });
    }

    let lean_bin = match bin_override {
        Some(p) => p.to_path_buf(),
        None => resolve_lean_binary().ok_or_else(|| ComparatorError::LeanBinaryNotFound {
            detail: "`lean` executable not found on PATH, ~/.elan/bin, or ~/.local/bin".to_owned(),
        })?,
    };

    let effective_timeout_ms = timeout_ms_override.unwrap_or_else(resolve_lean_timeout_ms);
    let timeout_dur = Duration::from_millis(effective_timeout_ms);

    zil_base::telemetry::record_external_solver_invocation();
    let mut child = Command::new(&lean_bin)
        .arg(&exported.file_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                ComparatorError::LeanBinaryNotFound {
                    detail: format!("`{}` executable not found", lean_bin.display()),
                }
            } else {
                ComparatorError::LeanBinaryNotFound {
                    detail: format!("failed executing `{}`: {e}", lean_bin.display()),
                }
            }
        })?;

    // Drain stdout and stderr concurrently on reader threads so pipe buffers can never deadlock.
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if cancellation.is_some_and(CancellationToken::is_cancelled) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ComparatorError::Cancelled);
                }
                if start.elapsed() >= timeout_dur {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ComparatorError::Timeout {
                        timeout_ms: effective_timeout_ms,
                        detail: format!(
                            "killed `{}` on {}",
                            lean_bin.display(),
                            exported.file_path.display()
                        ),
                    });
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ComparatorError::LeanBinaryNotFound {
                    detail: format!("failed waiting on `{}`: {e}", lean_bin.display()),
                });
            }
        }
    };

    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();

    let exit_code = status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    if stdout.contains("uses 'sorry'")
        || stderr.contains("uses 'sorry'")
        || stdout.contains("uses `sorry`")
        || stderr.contains("uses `sorry`")
    {
        return Err(ComparatorError::ForbiddenAxiom {
            axiom: "sorryAx".to_owned(),
        });
    }
    let lean_name = lean_decl_name(&exported.name);
    let used_axioms = if exit_code == 0 {
        let axioms = parse_lean_printed_axioms(&stdout, &lean_name)?;
        let allowed: BTreeSet<&str> = ALLOWED_LEAN_AXIOMS.iter().copied().collect();
        for ax in &axioms {
            if !allowed.contains(ax.as_str()) {
                return Err(ComparatorError::ForbiddenAxiom { axiom: ax.clone() });
            }
        }
        verify_lean_check_output(&stdout, &lean_name)?;
        axioms
    } else {
        Vec::new()
    };

    let receipt = LeanProofReceipt {
        theorem_name: exported.name.clone(),
        checked_statement: exported.canonical_statement.clone(),
        checked_defs_fp: exported.transitive_defs_fp.clone(),
        checked_file_sha256: disk_sha,
        used_axioms,
        exit_code,
        executed_lean_binary: true,
    };
    let rec = verify_lean_receipt(exported, &receipt)?;
    Ok((receipt, rec))
}

/// Checks that the on-disk `.lean` file contains the required `#check` and `#print axioms`
/// lines for `exported` and contains no forbidden `sorry` or top-level `axiom ` declarations.
fn audit_lean_source_integrity(
    exported: &ExportedLeanTheorem,
    disk_source: &str,
) -> Result<(), ComparatorError> {
    let lean_name = lean_decl_name(&exported.name);
    for line in disk_source.lines() {
        let t = line.trim();
        if t.starts_with("--") {
            continue;
        }
        if t.starts_with("axiom ") || t.starts_with("unsafe ") {
            return Err(ComparatorError::ForbiddenAxiom {
                axiom: format!("forbidden declaration in exported Lean file: `{t}`"),
            });
        }
        if t.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|tok| tok == "sorry")
        {
            return Err(ComparatorError::ForbiddenAxiom {
                axiom: "sorryAx".to_owned(),
            });
        }
    }
    let expected_print = format!("#print axioms {lean_name}");
    if !disk_source.lines().any(|l| l.trim() == expected_print) {
        return Err(ComparatorError::ForbiddenAxiom {
            axiom: format!("missing `{expected_print}` in exported Lean file"),
        });
    }
    if !exported.expected_lean_type.is_empty() {
        let expected_check = format!("#check (@{lean_name} : {})", exported.expected_lean_type);
        if !disk_source.lines().any(|l| l.trim() == expected_check) {
            return Err(ComparatorError::StatementMismatch {
                expected: expected_check,
                actual: "missing exact `#check (@thm : <expected_type>)` directive in `.lean` file"
                    .to_owned(),
            });
        }
    }
    Ok(())
}

/// Executes all 5 independent checks of the Lean Comparator on an external receipt.
/// Rejects: mismatched theorem names, missing/tampered `.lean` disk files, missing `#check`/
/// `#print axioms` directives, `sorry`/`axiom` declarations, weakened statements,
/// tampered definition fingerprints, `sorryAx`/forbidden axioms, non-zero exit codes, and
/// hand-fabricated receipts where `executed_lean_binary == false`.
pub fn verify_lean_receipt(
    exported: &ExportedLeanTheorem,
    receipt: &LeanProofReceipt,
) -> Result<ProofRecord, ComparatorError> {
    // Check 0a: Theorem name binding!
    if receipt.theorem_name.trim() != exported.name.trim() {
        return Err(ComparatorError::TheoremNameMismatch {
            expected: exported.name.clone(),
            actual: receipt.theorem_name.clone(),
        });
    }
    // Check 0b: Exported `.lean` file MUST exist on disk and match locked SHA-256!
    if !exported.file_path.is_file() {
        return Err(ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        });
    }
    let disk_bytes =
        fs::read(&exported.file_path).map_err(|_| ComparatorError::ExportedFileMissing {
            path: exported.file_path.clone(),
        })?;
    let disk_sha = Fingerprint::of(&disk_bytes).to_hex();
    if disk_sha != exported.lean_source_sha256 {
        return Err(ComparatorError::ExportedFileTampered {
            expected: exported.lean_source_sha256.clone(),
            actual: disk_sha,
        });
    }
    if receipt.checked_file_sha256 != exported.lean_source_sha256 {
        return Err(ComparatorError::ExportedFileTampered {
            expected: exported.lean_source_sha256.clone(),
            actual: receipt.checked_file_sha256.clone(),
        });
    }
    let disk_source = String::from_utf8_lossy(&disk_bytes);
    audit_lean_source_integrity(exported, &disk_source)?;

    // Check 1: Structural statement AST equality (exact canonical theorem match).
    if receipt.checked_statement.trim() != exported.canonical_statement.trim() {
        return Err(ComparatorError::StatementMismatch {
            expected: exported.canonical_statement.clone(),
            actual: receipt.checked_statement.clone(),
        });
    }
    // Check 2: Transitive definition SHA-256 fingerprint lock.
    if receipt.checked_defs_fp != exported.transitive_defs_fp {
        return Err(ComparatorError::DefinitionFingerprintMismatch {
            expected: exported.transitive_defs_fp.clone(),
            actual: receipt.checked_defs_fp.clone(),
        });
    }
    // Check 3: Axiom whitelist audit (unconditionally rejects `sorryAx`, `Lean.ofReduceBool`, etc.).
    let allowed: BTreeSet<&str> = ALLOWED_LEAN_AXIOMS.iter().copied().collect();
    for ax in &receipt.used_axioms {
        if !allowed.contains(ax.as_str()) {
            return Err(ComparatorError::ForbiddenAxiom { axiom: ax.clone() });
        }
    }
    // Check 4: Independent checker execution & exit status.
    if !receipt.executed_lean_binary {
        return Err(ComparatorError::UnverifiedExecution);
    }
    if receipt.exit_code != 0 {
        return Err(ComparatorError::NonZeroExit {
            exit_code: receipt.exit_code,
        });
    }
    Ok(ProofRecord {
        obligation: format!("lean::{}", exported.name),
        engine: "lean4-comparator".to_owned(),
        steps: 5,
        vacuity_checked: true,
        proof_object_checked: true,
        origin: ProofOrigin::Fresh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zil_base::{FileId, ModuleId, SourceUnit};

    fn test_temp_dir(tag: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("zil_lean_{tag}_{}_{id}", std::process::id()))
    }

    #[test]
    fn lean_comparator_checks_name_file_hash_execution_axioms_and_statement() {
        let src = r#"
#model fn matches(it: i64, q: i64) -> bool {
    it >= q
}
#model fn wanted(xs: Seq<i64>, q: i64) -> Seq<i64> {
    xs.filter(it => matches(it, q)).map(it => it)
}
#lemma split(a: Seq<i64>, b: Seq<i64>, q: i64) {
    ensures wanted(a ++ b, q) == wanted(a, q) ++ wanted(b, q)
    #proof { smt }
}
"#;
        let su = SourceUnit::new(FileId(1), ModuleId(1), "lean_test.zil", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok());
        let spec = crate::spec_ir::lower_spec_module("lean_test", &parsed.module, &[])
            .expect("spec lowers");
        let tmp = test_temp_dir("comp_checks");
        let exported = export_lean_module(&spec, &tmp).expect("export works");
        assert_eq!(exported.len(), 1);
        let thm = &exported[0];

        // Invalid `#model` bodies (`x / 0`, undeclared calls, return type mismatch, return-range overflow)
        // and out-of-range model call arguments (`foo(256)` for `u8`) MUST be rejected by Lean export!
        for bad_src in [
            "#model fn bad_div0(x: i64) -> i64 { x / 0 }\n#lemma eq(x: i64) { ensures bad_div0(x) == bad_div0(x) #proof { refl } }\n",
            "#model fn bad_call(x: i64) -> i64 { not_declared(x) }\n#lemma eq(x: i64) { ensures bad_call(x) == bad_call(x) #proof { refl } }\n",
            "#model fn bad_ret(x: i64) -> i64 { true }\n#lemma eq(x: i64) { ensures bad_ret(x) == bad_ret(x) #proof { refl } }\n",
            "#model fn bad_u8_const(x: u8) -> u8 { 256 }\n#lemma eq() { ensures bad_u8_const(1) == 256 #proof { smt } }\n",
            "#model fn bad_u8_inc(x: u8) -> u8 { x + 1 }\n#lemma eq() { ensures bad_u8_inc(1) == 2 #proof { smt } }\n",
            "#model fn ok_u8(x: u8) -> u8 { x }\n#lemma bad_call_arg() { ensures ok_u8(256) == 256 #proof { smt } }\n",
        ] {
            let bsu = SourceUnit::new(FileId(99), ModuleId(99), "bad_model.zil", bad_src);
            let bparsed = zil_syntax::parse(&bsu);
            assert!(bparsed.is_ok());
            let bspec = crate::spec_ir::lower_spec_module("bad_model", &bparsed.module, &[])
                .expect("bad spec lowers");
            let btmp = test_temp_dir("bad_model_export");
            assert!(
                export_lean_module(&bspec, &btmp).is_err(),
                "export_lean_module MUST reject invalid model or out-of-range arg: {bad_src}"
            );
            let _ = fs::remove_dir_all(&btmp);
        }

        // Genuine-shape receipt passes all 5 checks when `.lean` file exists on disk with matching SHA-256.
        let good = LeanProofReceipt {
            theorem_name: thm.name.clone(),
            checked_statement: thm.canonical_statement.clone(),
            checked_defs_fp: thm.transitive_defs_fp.clone(),
            checked_file_sha256: thm.lean_source_sha256.clone(),
            used_axioms: vec!["propext".to_owned()],
            exit_code: 0,
            executed_lean_binary: true,
        };
        assert!(verify_lean_receipt(thm, &good).is_ok());

        // Missing Lean binary fails closed cleanly via `run_lean_verifier_with_bin`.
        assert!(matches!(
            run_lean_verifier_with_bin(thm, Some(Path::new("/nonexistent/zil-lean-bin"))),
            Err(ComparatorError::LeanBinaryNotFound { .. })
        ));

        // Attack 0a: Mismatched theorem name MUST be rejected!
        let wrong_name = LeanProofReceipt {
            theorem_name: "some_other_theorem".to_owned(),
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &wrong_name),
            Err(ComparatorError::TheoremNameMismatch { .. })
        ));

        // Attack 0b: Unexecuted hand-built receipt (`executed_lean_binary: false`) MUST be rejected!
        let unexecuted = LeanProofReceipt {
            executed_lean_binary: false,
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &unexecuted),
            Err(ComparatorError::UnverifiedExecution)
        ));

        // Attack 1: `sorryAx` MUST be rejected!
        let sorry = LeanProofReceipt {
            used_axioms: vec!["propext".to_owned(), "sorryAx".to_owned()],
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &sorry),
            Err(ComparatorError::ForbiddenAxiom { .. })
        ));

        // Attack 2: Weakened statement MUST be rejected!
        let weak = LeanProofReceipt {
            checked_statement: "theorem split : True".to_owned(),
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &weak),
            Err(ComparatorError::StatementMismatch { .. })
        ));

        // Attack 3: Tampered definition fingerprint MUST be rejected!
        let tampered_def = LeanProofReceipt {
            checked_defs_fp: "0000deadbeef".to_owned(),
            ..good.clone()
        };
        assert!(matches!(
            verify_lean_receipt(thm, &tampered_def),
            Err(ComparatorError::DefinitionFingerprintMismatch { .. })
        ));

        // Attack 4: Tampered `.lean` file on disk MUST be rejected!
        fs::write(&thm.file_path, "-- tampered!\n").expect("tamper disk file");
        assert!(matches!(
            verify_lean_receipt(thm, &good),
            Err(ComparatorError::ExportedFileTampered { .. })
        ));

        // Attack 5: Missing `.lean` file on disk MUST be rejected!
        let _ = fs::remove_file(&thm.file_path);
        assert!(matches!(
            verify_lean_receipt(thm, &good),
            Err(ComparatorError::ExportedFileMissing { .. })
        ));

        // String escaping must neutralize trailing backslashes & newlines (no Lean syntax injection).
        let rendered_str = render_lean_expr(&FormalExpr::Str("abc\\\n\"axiom".to_owned()));
        assert_eq!(rendered_str, "\"abc\\\\\\n\\\"axiom\"");

        // Qualified names `a.b` vs `a_b` must map injectively to distinct Lean identifiers & files!
        assert_ne!(lean_decl_name("a.b"), lean_decl_name("a_b"));
        assert_ne!(lean_decl_name("a.b_c"), lean_decl_name("a_b.c"));

        // Strict `#print axioms` parser rejects substring spoofing, unclosed lists, and duplicates.
        assert!(parse_lean_printed_axioms("'foo' does not depend on any axioms", "foo").is_ok());
        assert!(
            parse_lean_printed_axioms("info: 'foo' does not depend on any axioms", "foo").is_err()
        );
        assert!(
            parse_lean_printed_axioms(
                "'foo' does not depend on any axioms\n'foo' depends on axioms: [sorryAx]",
                "foo"
            )
            .is_err()
        );
        assert!(parse_lean_printed_axioms("'foo' depends on axioms: [propext", "foo").is_err());
        assert_eq!(
            parse_lean_printed_axioms("'foo' depends on axioms: [propext,\n  Quot.sound]", "foo")
                .expect("multi-line wrapped axiom list"),
            vec!["propext".to_owned(), "Quot.sound".to_owned()]
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn real_lean_verifier_proves_valid_and_rejects_false_or_sorry() {
        if resolve_lean_binary().is_none() {
            return;
        }
        let valid_src = r#"
#model fn positives(xs: Seq<i64>) -> Seq<i64> {
    xs.filter(x => x > 0)
}
#lemma positives_split(a: Seq<i64>, b: Seq<i64>) {
    ensures positives(a ++ b) == positives(a) ++ positives(b)
    #proof { smt }
}
#lemma add_comm_int(a: i64, b: i64) {
    ensures a + b == b + a
    #proof { smt }
}
#lemma trunc_div_neg() {
    ensures (-1) / 2 == 0 && (-1) % 2 == -1
    #proof { smt }
}
"#;
        let su = SourceUnit::new(FileId(2), ModuleId(2), "lean_real.zil", valid_src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "parse: {:?}", parsed.diagnostics);
        let spec = crate::spec_ir::lower_spec_module("lean_real", &parsed.module, &[])
            .expect("spec lowers");
        let tmp = test_temp_dir("real_lean");
        let exported = export_lean_module(&spec, &tmp).expect("export works");
        assert_eq!(exported.len(), 3);

        for thm in &exported {
            let (receipt, rec) = run_lean_verifier(thm).unwrap_or_else(|e| {
                panic!(
                    "real lean failed on `{}`: {e}\n{}",
                    thm.name, thm.lean_source
                )
            });
            assert!(receipt.executed_lean_binary);
            assert_eq!(receipt.exit_code, 0);
            assert!(rec.proof_object_checked);
        }

        // Euclidean division claim `(-1) / 2 == -1` MUST FAIL under ZIL's truncating `Int.tdiv`!
        let euclid_src = r#"
#lemma false_euclid_div() {
    ensures (-1) / 2 == -1
    #proof { smt }
}
"#;
        let esu = SourceUnit::new(FileId(4), ModuleId(4), "lean_euclid.zil", euclid_src);
        let eparsed = zil_syntax::parse(&esu);
        assert!(eparsed.is_ok());
        let espec = crate::spec_ir::lower_spec_module("lean_euclid", &eparsed.module, &[])
            .expect("spec lowers");
        let etmp = test_temp_dir("real_lean_euclid");
        let eexported = export_lean_module(&espec, &etmp).expect("export works");
        assert!(matches!(
            run_lean_verifier(&eexported[0]),
            Err(ComparatorError::NonZeroExit { .. })
        ));

        // False theorem MUST fail real Lean checking with NonZeroExit.
        let false_src = r#"
#lemma false_arith(a: i64, b: i64) {
    ensures a + b == a - b
    #proof { smt }
}
"#;
        let fsu = SourceUnit::new(FileId(3), ModuleId(3), "lean_false.zil", false_src);
        let fparsed = zil_syntax::parse(&fsu);
        assert!(fparsed.is_ok());
        let fspec = crate::spec_ir::lower_spec_module("lean_false", &fparsed.module, &[])
            .expect("spec lowers");
        let ftmp = test_temp_dir("real_lean_false");
        let fexported = export_lean_module(&fspec, &ftmp).expect("export works");
        assert!(matches!(
            run_lean_verifier(&fexported[0]),
            Err(ComparatorError::NonZeroExit { .. })
        ));

        // Direct `sorry` proof MUST be rejected as ForbiddenAxiom (`sorryAx`).
        let mut sorry_thm = fexported[0].clone();
        sorry_thm.lean_source = "theorem false_arith (a : Int) (b : Int) : ((a + b) = (a - b)) := by\n  sorry\n\n#print axioms false_arith\n".to_owned();
        sorry_thm.lean_source_sha256 = Fingerprint::of(sorry_thm.lean_source.as_bytes()).to_hex();
        fs::write(&sorry_thm.file_path, &sorry_thm.lean_source).expect("write sorry file");
        assert!(matches!(
            run_lean_verifier(&sorry_thm),
            Err(ComparatorError::ForbiddenAxiom { .. })
        ));

        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_dir_all(&etmp);
        let _ = fs::remove_dir_all(&ftmp);
    }

    #[test]
    fn lean_scc_topological_and_mutual_recursion_export() {
        // 1. Out-of-order non-recursive models (`caller` declared BEFORE `callee`) must emit `callee` first!
        let ooo_src = r#"
#model fn caller(x: i32) -> i32 { callee(x) }
#model fn callee(x: i32) -> i32 { if x < 1000 { x + 1 } else { 1000 } }
#lemma eq() {
    ensures caller(4) == 5
    #proof { refl }
}
"#;
        let su = SourceUnit::new(FileId(10), ModuleId(10), "ooo.zil", ooo_src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok());
        let spec = crate::spec_ir::lower_spec_module("ooo", &parsed.module, &[]).expect("lower");
        let tmp_ooo = test_temp_dir("scc_ooo");
        let exp_ooo = export_lean_module(&spec, &tmp_ooo).expect("export ooo");
        assert_eq!(exp_ooo.len(), 1);
        let src_ooo = &exp_ooo[0].lean_source;
        let pos_callee = src_ooo.find("def callee").expect("def callee emitted");
        let pos_caller = src_ooo.find("def caller").expect("def caller emitted");
        assert!(
            pos_callee < pos_caller,
            "callee MUST be emitted before caller in Lean output:\n{src_ooo}"
        );
        assert!(
            exp_ooo[0]
                .exported_model_obligations
                .contains(&"model::callee".to_owned())
                && exp_ooo[0]
                    .exported_model_obligations
                    .contains(&"model::caller".to_owned()),
            "expected model obligations tracked: {:?}",
            exp_ooo[0].exported_model_obligations
        );
        if resolve_lean_binary().is_some() {
            run_lean_verifier(&exp_ooo[0]).unwrap_or_else(|e| {
                panic!("real lean failed on out-of-order models: {e}\n{src_ooo}")
            });
        }

        // 2. Mutually recursive `even`/`odd` must emit a `mutual ... end` block with `termination_by n.toNat`!
        let mut_src = r#"
#model fn even(n: u64) -> bool { if n == 0 { true } else { odd(n - 1) } }
#model fn odd(n: u64) -> bool { if n == 0 { false } else { even(n - 1) } }
#lemma eq() {
    ensures even(4) == true
    #proof { refl }
}
"#;
        let msu = SourceUnit::new(FileId(11), ModuleId(11), "mutual.zil", mut_src);
        let mparsed = zil_syntax::parse(&msu);
        assert!(mparsed.is_ok());
        let mspec =
            crate::spec_ir::lower_spec_module("mutual", &mparsed.module, &[]).expect("lower");
        let tmp_mut = test_temp_dir("scc_mutual");
        let exp_mut = export_lean_module(&mspec, &tmp_mut).expect("export mutual");
        assert_eq!(exp_mut.len(), 1);
        let src_mut = &exp_mut[0].lean_source;
        assert!(
            src_mut.contains("mutual\n")
                && src_mut.contains("\nend\n")
                && src_mut.contains("termination_by n.toNat"),
            "expected Lean `mutual ... end` block with `termination_by n.toNat`:\n{src_mut}"
        );
        if resolve_lean_binary().is_some() {
            let t0 = Instant::now();
            run_lean_verifier(&exp_mut[0])
                .unwrap_or_else(|e| panic!("real lean failed on mutual even/odd: {e}\n{src_mut}"));
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "mutual even(4) == true took too long: {:?}",
                t0.elapsed()
            );
        }

        let _ = fs::remove_dir_all(&tmp_ooo);
        let _ = fs::remove_dir_all(&tmp_mut);
    }

    #[cfg(unix)]
    #[test]
    fn lean_verifier_timeout_and_cancellation_reap_child() {
        use std::os::unix::fs::PermissionsExt;

        let src = "#lemma triv() { ensures 1 + 1 == 2 #proof { refl } }\n";
        let su = SourceUnit::new(FileId(12), ModuleId(12), "timeout_test.zil", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok());
        let spec =
            crate::spec_ir::lower_spec_module("timeout_test", &parsed.module, &[]).expect("lower");
        let tmp = test_temp_dir("timeout_reap");
        let exported = export_lean_module(&spec, &tmp).expect("export");
        let thm = &exported[0];

        // Create a mock slow "lean" script (`exec sleep 30`) so killing the child reaps immediately.
        let slow_bin = tmp.join("slow_lean.sh");
        fs::write(&slow_bin, "#!/bin/sh\nexec sleep 30\n").expect("write slow script");
        let mut perms = fs::metadata(&slow_bin).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&slow_bin, perms).expect("chmod +x");

        // 1. Hard timeout must trigger promptly (~150ms, well under 2s) and reap the child.
        let t0 = Instant::now();
        let res =
            run_lean_verifier_with_bin_timeout_and_cancel(thm, Some(&slow_bin), Some(150), None);
        let elapsed = t0.elapsed();
        assert!(
            matches!(
                res,
                Err(ComparatorError::Timeout {
                    timeout_ms: 150,
                    ..
                })
            ),
            "expected ComparatorError::Timeout, got {res:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "timeout must kill & reap promptly, took {elapsed:?}"
        );

        // 2. Cooperative cancellation mid-flight must kill & return Cancelled promptly!
        let token = CancellationToken::new();
        let cancel_handle = token.clone();
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_handle.cancel();
        });
        let t1 = Instant::now();
        let cres = run_lean_verifier_with_bin_timeout_and_cancel(
            thm,
            Some(&slow_bin),
            Some(10_000),
            Some(&token),
        );
        let celapsed = t1.elapsed();
        let _ = trigger.join();
        assert!(
            matches!(cres, Err(ComparatorError::Cancelled)),
            "expected ComparatorError::Cancelled, got {cres:?}"
        );
        assert!(
            celapsed < Duration::from_secs(2),
            "cancellation must kill & reap promptly, took {celapsed:?}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
