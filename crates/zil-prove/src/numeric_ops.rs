//! Single-source-of-truth typed numeric operation semantics for `zil-prove`.
//!
//! Aligns `verify.rs`, `passive_ssa.rs`, `sym_exec/*`, and downstream proof exporters
//! with `_zil_design.md` §2.4 and `zil-interp/src/arith.rs`:
//! - Signed & unsigned integer ranges follow `zil_ir::body::IntTy` + normalized `pointer_width`.
//! - Checked `Add` / `Sub` / `Mul`: result must lie in `[min, max]`.
//! - Checked `Div`: `rhs != 0` AND (when signed) `!(lhs == MIN && rhs == -1)`.
//! - Checked `Rem`: **ONLY `rhs != 0`**. Signed `MIN % -1` is **NORMAL** and produces `0`!
//! - Checked `Shl` / `Shr`: `0 <= rhs && rhs < width`.
//! - Checked signed `UnOp::Neg`: `operand != MIN`.
//! - Checked `Float -> Int` `Convert`: finite, exact mathematical integer (no fractional
//!   truncation, rejecting `±1.5`), and within the exact half-open IEEE range `[min_f, upper_excl_f)`.
//! - Checked `Int -> Int` `Convert`: mathematical value in `[min, max]`.
//! - Exact fixed-width bitwise & shift SMT-LIB2 `QF_LIA` value semantics.

use crate::reuse::normalize_pointer_width;
use crate::smt::smt_wrap_int_for_width;
use zil_base::numeric::{FloatFormat, FloatValue, IntegerValue};
use zil_ir::body::{BinOp, FloatTy, IntTy, TyKind, UnOp};
use zil_syntax::formal::{FormalBinOp, FormalExpr, FormalInt, FormalUnOp};

/// Exact mathematical range and width metadata for a ZIL machine integer type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntRange {
    pub ty: IntTy,
    pub signed: bool,
    pub width: u32,
    pub min: i128,
    pub max: i128,
}

impl IntRange {
    /// Returns the bitmask `(1 << width) - 1` for this integer width (`width <= 64`).
    #[inline]
    pub const fn mask(self) -> u128 {
        (1u128 << self.width) - 1
    }

    /// Interprets the low `width` bits of `bits` as a mathematical value of this integer type.
    #[inline]
    pub const fn from_bits(self, bits: u128) -> i128 {
        let masked = bits & self.mask();
        if self.signed && ((masked >> (self.width - 1)) & 1) == 1 {
            (masked as i128) - (1i128 << self.width)
        } else {
            masked as i128
        }
    }

    /// Returns the low `width` two's-complement bits of mathematical integer `value`.
    #[inline]
    pub const fn to_bits(self, value: i128) -> u128 {
        (value as u128) & self.mask()
    }

    /// Wraps an arbitrary mathematical integer modulo `2^width` into `[min, max]`.
    #[inline]
    pub const fn wrap(self, value: i128) -> i128 {
        self.from_bits(self.to_bits(value))
    }

    /// Returns the all-ones value (`-1` for signed, `2^width - 1` for unsigned).
    #[inline]
    pub const fn all_ones(self) -> i128 {
        if self.signed { -1 } else { self.max }
    }

    /// SMT-LIB2 `(min_smt, max_smt)` bounds strings.
    pub fn smt_bounds(self) -> (String, String) {
        (format_smt_signed(self.min), format_smt_signed(self.max))
    }
}

/// Computes the exact [`IntRange`] for `ty` at `pointer_width` (normalized to 32 or 64).
pub fn int_range(ty: IntTy, pointer_width: u32) -> IntRange {
    let pw = normalize_pointer_width(pointer_width);
    let width = ty.bits(pw);
    let signed = ty.signed();
    let (min, max) = if signed {
        (-(1i128 << (width - 1)), (1i128 << (width - 1)) - 1)
    } else {
        (0, (1i128 << width) - 1)
    };
    IntRange {
        ty,
        signed,
        width,
        min,
        max,
    }
}

/// Formats `v` as an SMT-LIB2 integer numeral (`(- abs)` for negative values).
pub fn format_smt_signed(v: i128) -> String {
    if v < 0 {
        format!("(- {})", v.unsigned_abs())
    } else {
        v.to_string()
    }
}

/// Formats `v` as an SMT-LIB2 non-negative integer numeral.
pub fn format_smt_unsigned(v: u128) -> String {
    v.to_string()
}

/// Returns SMT-LIB2 `(min, max)` bounds for `ty` at `pointer_width`.
pub fn int_bounds_smt(ty: IntTy, pointer_width: u32) -> (String, String) {
    int_range(ty, pointer_width).smt_bounds()
}

/// Parses a ground SMT-LIB2 integer literal (`"42"`, `"(- 7)"`, `"(- 2147483648)"`).
pub fn parse_smt_int_const(s: &str) -> Option<i128> {
    let t = s.trim();
    if let Ok(v) = t.parse::<i128>() {
        return Some(v);
    }
    let inner = t.strip_prefix("(- ")?.strip_suffix(')')?.trim();
    if inner.bytes().all(|b| b.is_ascii_digit()) && !inner.is_empty() {
        let mag = inner.parse::<u128>().ok()?;
        if mag == (i128::MIN).unsigned_abs() {
            return Some(i128::MIN);
        }
        let pos = i128::try_from(mag).ok()?;
        return pos.checked_neg();
    }
    None
}

/// Formats IEEE-754 bit patterns as SMT-LIB2 `(fp #bS #bE #bM)` literals.
pub fn format_ieee_float_bits(ty: FloatTy, bits: u128) -> String {
    match ty {
        FloatTy::F32 => {
            let b = bits as u32;
            let sign = (b >> 31) & 1;
            let exp = (b >> 23) & 0xff;
            let sig = b & 0x7f_ffff;
            format!("(fp #b{sign} #b{exp:08b} #b{sig:023b})")
        }
        FloatTy::F64 => {
            let b = bits as u64;
            let sign = (b >> 63) & 1;
            let exp = (b >> 52) & 0x7ff;
            let sig = b & 0xf_ffff_ffff_ffff;
            format!("(fp #b{sign} #b{exp:011b} #b{sig:052b})")
        }
    }
}

/// Parses an SMT-LIB2 `(fp #bS #bE #bM)` (or `(fp.neg ...)`) concrete literal back into a [`FloatValue`].
pub fn parse_smt_ieee_float_const(s: &str) -> Option<FloatValue> {
    let trimmed = s.trim();
    if let Some(neg_inner) = trimmed
        .strip_prefix("(fp.neg ")
        .and_then(|r| r.strip_suffix(')'))
    {
        return parse_smt_ieee_float_const(neg_inner).map(FloatValue::negate);
    }
    if let Some(rest) = trimmed
        .strip_prefix("((_ to_fp 8 24) RNE (to_real ")
        .and_then(|r| r.strip_suffix("))"))
        && let Some(iv) = parse_smt_int_const(rest)
    {
        return Some(FloatValue::F32((iv as f32).to_bits()));
    }
    if let Some(rest) = trimmed
        .strip_prefix("((_ to_fp 11 53) RNE (to_real ")
        .and_then(|r| r.strip_suffix("))"))
        && let Some(iv) = parse_smt_int_const(rest)
    {
        return Some(FloatValue::F64((iv as f64).to_bits()));
    }
    let inner = trimmed.strip_prefix("(fp ")?.strip_suffix(')')?.trim();
    let mut parts = inner.split_whitespace();
    let sign_s = parts.next()?.strip_prefix("#b")?;
    let exp_s = parts.next()?.strip_prefix("#b")?;
    let sig_s = parts.next()?.strip_prefix("#b")?;
    if parts.next().is_some() || sign_s.len() != 1 {
        return None;
    }
    let sign = u64::from_str_radix(sign_s, 2).ok()?;
    let exp = u64::from_str_radix(exp_s, 2).ok()?;
    let sig = u64::from_str_radix(sig_s, 2).ok()?;
    match (exp_s.len(), sig_s.len()) {
        (8, 23) => {
            let bits = ((sign as u32) << 31) | ((exp as u32) << 23) | (sig as u32);
            Some(FloatValue::F32(bits))
        }
        (11, 52) => {
            let bits = (sign << 63) | (exp << 52) | sig;
            Some(FloatValue::F64(bits))
        }
        _ => None,
    }
}

/// Exact C/LLVM `fmodf` semantics (truncating quotient toward zero, NOT IEEE-754 `remainder`!).
/// Examples: `7.0 % 4.0 = 3.0`, `-7.0 % 4.0 = -3.0`, `7.0 % -4.0 = 3.0`, `-7.0 % -4.0 = -3.0`,
/// `+0.0 % 1.0 = +0.0`, `-0.0 % 1.0 = -0.0`, `x % 0.0 = NaN`, `±inf % y = NaN`.
pub fn eval_float_fmod_f32(a: f32, b: f32) -> f32 {
    a % b
}

/// Exact C/LLVM `fmod` semantics (truncating quotient toward zero, NOT IEEE-754 `remainder`!).
pub fn eval_float_fmod_f64(a: f64, b: f64) -> f64 {
    a % b
}

/// Evaluates concrete IEEE-754 `fmod` (`%`) on two concrete SMT-LIB2 float literals of matching
/// width, returning the exact IEEE-754 `(fp #bS #bE #bM)` literal. Returns `None` if either
/// operand is symbolic or widths differ so callers fail closed rather than emitting `(fp.rem ...)`.
pub fn eval_smt_float_fmod_const(lhs_smt: &str, rhs_smt: &str) -> Option<String> {
    let lv = parse_smt_ieee_float_const(lhs_smt)?;
    let rv = parse_smt_ieee_float_const(rhs_smt)?;
    match (lv, rv) {
        (FloatValue::F32(lb), FloatValue::F32(rb)) => {
            let res = eval_float_fmod_f32(f32::from_bits(lb), f32::from_bits(rb));
            Some(format_ieee_float_bits(
                FloatTy::F32,
                u128::from(res.to_bits()),
            ))
        }
        (FloatValue::F64(lb), FloatValue::F64(rb)) => {
            let res = eval_float_fmod_f64(f64::from_bits(lb), f64::from_bits(rb));
            Some(format_ieee_float_bits(
                FloatTy::F64,
                u128::from(res.to_bits()),
            ))
        }
        _ => None,
    }
}

/// Exact IEEE-754 `f64` bit pattern (`3.4028235677973366e38`) at which round-to-nearest-even
/// narrowing `f64 -> f32` overflows to `+inf` (the exact midpoint between `f32::MAX` and `2^128`).
pub const F64_TO_F32_OVERFLOW_THRESHOLD_BITS: u64 = 0x47ef_ffff_f000_0000;

/// Evaluates a concrete `(fp ...)` `f64` SMT-LIB2 literal narrowed to `f32` via
/// `zil_base::numeric::FloatValue::convert` (returning `None` when finite input overflows to `±inf`).
pub fn eval_f64_to_f32_const(operand_smt: &str) -> Option<u32> {
    let fv = parse_smt_ieee_float_const(operand_smt)?;
    match fv {
        FloatValue::F64(_) => match fv.convert(FloatFormat::F32).ok()? {
            FloatValue::F32(bits) => Some(bits),
            FloatValue::F64(_) => None,
        },
        FloatValue::F32(_) => None,
    }
}

/// Evaluates a concrete `(fp ...)` `f32` SMT-LIB2 literal widened to `f64` via
/// `zil_base::numeric::FloatValue::convert`.
pub fn eval_f32_to_f64_const(operand_smt: &str) -> Option<u64> {
    let fv = parse_smt_ieee_float_const(operand_smt)?;
    match fv {
        FloatValue::F32(_) => match fv.convert(FloatFormat::F64).ok()? {
            FloatValue::F64(bits) => Some(bits),
            FloatValue::F32(_) => None,
        },
        FloatValue::F64(_) => None,
    }
}

/// Exact IEEE-754 representation of `±2^exp` (`0 <= exp <= 64`) or `+0.0`.
/// Every integer type's lower bound (`-2^(W-1)` or `0`) and exclusive upper bound
/// (`+2^(W-1)` or `+2^W`) is exact in both `f32` and `f64` with zero rounding error!
fn ieee_pow2_bits(ty: FloatTy, negative: bool, exp: u32) -> u128 {
    match ty {
        FloatTy::F32 => {
            let sign = if negative { 1u32 << 31 } else { 0 };
            let biased = (127u32 + exp) << 23;
            u128::from(sign | biased)
        }
        FloatTy::F64 => {
            let sign = if negative { 1u64 << 63 } else { 0 };
            let biased = u64::from(1023u32 + exp) << 52;
            u128::from(sign | biased)
        }
    }
}

/// Returns the exact IEEE-754 SMT-LIB2 literals `(min_f, upper_excl_f)` defining the
/// half-open mathematical range `[min_f, upper_excl_f)` for target integer range `dst`.
pub fn float_bounds_for_int_range(src_flt: FloatTy, dst: IntRange) -> (String, String) {
    if dst.signed {
        let exp = dst.width - 1;
        let min_bits = ieee_pow2_bits(src_flt, true, exp);
        let upper_bits = ieee_pow2_bits(src_flt, false, exp);
        (
            format_ieee_float_bits(src_flt, min_bits),
            format_ieee_float_bits(src_flt, upper_bits),
        )
    } else {
        let min_bits = 0u128; // +0.0 (IEEE fp.leq(+0.0, -0.0) == true, so -0.0 converts to 0)
        let upper_bits = ieee_pow2_bits(src_flt, false, dst.width);
        (
            format_ieee_float_bits(src_flt, min_bits),
            format_ieee_float_bits(src_flt, upper_bits),
        )
    }
}

/// Evaluates a concrete `(fp #bS #bE #bM)` SMT-LIB2 literal converted to integer type `dst`
/// via `zil_base::numeric::FloatValue::to_integer` (exact integrality + range check).
pub fn eval_float_to_int_const(operand_smt: &str, dst: IntTy, pointer_width: u32) -> Option<i128> {
    let fv = parse_smt_ieee_float_const(operand_smt)?;
    let r = int_range(dst, pointer_width);
    match fv.to_integer(r.signed, r.width as usize).ok()? {
        IntegerValue::Signed(v) if (r.min..=r.max).contains(&v) => Some(v),
        IntegerValue::Unsigned(v) => {
            let vi = i128::try_from(v).ok()?;
            (r.min..=r.max).contains(&vi).then_some(vi)
        }
        _ => None,
    }
}

/// Structured normal-execution guard for checked integer binary operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOpNormalGuard {
    /// Checked integer `Add`, `Sub`, or `Mul`: `min <= op(lhs, rhs) <= max`.
    CheckedRange { op: BinOp, range: IntRange },
    /// Checked integer `Div`: `rhs != 0` and (when signed) `!(lhs == MIN && rhs == -1)`.
    CheckedDiv { range: IntRange },
    /// Checked integer `Rem`: **ONLY `rhs != 0`**! Signed `MIN % -1` is normal and yields `0`.
    CheckedRem { range: IntRange },
    /// Checked integer `Shl` or `Shr`: `0 <= rhs && rhs < width`.
    ShiftAmount { op: BinOp, range: IntRange },
}

impl BinOpNormalGuard {
    /// Returns the normal-execution guard for integer binary op `op` at type `ty`, if checked.
    pub fn for_int_binop(op: BinOp, ty: IntTy, pointer_width: u32) -> Option<Self> {
        let range = int_range(ty, pointer_width);
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul => Some(Self::CheckedRange { op, range }),
            BinOp::Div => Some(Self::CheckedDiv { range }),
            BinOp::Rem => Some(Self::CheckedRem { range }),
            BinOp::Shl | BinOp::Shr => Some(Self::ShiftAmount { op, range }),
            _ => None,
        }
    }

    /// Canonical tag matching `no_trap::...::bb{bi}_i{ii}_{tag}` obligation naming.
    pub fn tag(self) -> &'static str {
        match self {
            Self::CheckedRange { op: BinOp::Add, .. } => "Add",
            Self::CheckedRange { op: BinOp::Sub, .. } => "Sub",
            Self::CheckedRange { op: BinOp::Mul, .. } => "Mul",
            Self::CheckedDiv { .. } => "Div",
            Self::CheckedRem { .. } => "Rem",
            Self::ShiftAmount { op: BinOp::Shl, .. } => "Shl",
            Self::ShiftAmount { op: BinOp::Shr, .. } => "Shr",
            Self::CheckedRange { .. } | Self::ShiftAmount { .. } => "Arith",
        }
    }

    /// Encodes the normal-execution guard as an SMT-LIB2 boolean formula.
    pub fn encode_smt(self, lhs: &str, rhs: &str) -> String {
        match self {
            Self::CheckedRange { op, range } => {
                let (min_b, max_b) = range.smt_bounds();
                let res = match op {
                    BinOp::Add => format!("(+ {lhs} {rhs})"),
                    BinOp::Sub => format!("(- {lhs} {rhs})"),
                    BinOp::Mul => format!("(* {lhs} {rhs})"),
                    _ => unreachable!(),
                };
                format!("(and (<= {min_b} {res}) (<= {res} {max_b}))")
            }
            Self::CheckedDiv { range } => {
                if range.signed {
                    let (min_b, _) = range.smt_bounds();
                    format!("(and (not (= {rhs} 0)) (not (and (= {lhs} {min_b}) (= {rhs} (- 1)))))")
                } else {
                    format!("(not (= {rhs} 0))")
                }
            }
            Self::CheckedRem { .. } => {
                // ZIL §2.4: `MIN % -1 == 0` is in range and NEVER traps; ONLY `rhs == 0` traps!
                format!("(not (= {rhs} 0))")
            }
            Self::ShiftAmount { range, .. } => {
                format!("(and (<= 0 {rhs}) (< {rhs} {}))", range.width)
            }
        }
    }

    /// Encodes the normal-execution guard as `FormalExpr` conjuncts for downstream proof
    /// exporters (e.g., Lean 4), sharing the exact same single source of truth as SMT.
    pub fn encode_formal_expr(
        self,
        lhs: &FormalExpr,
        rhs: &FormalExpr,
        res_expr: &FormalExpr,
    ) -> Vec<FormalExpr> {
        match self {
            Self::CheckedRange { range, .. } => {
                let lo = FormalInt::from_signed_wide(range.min);
                let hi = FormalInt::from_signed_wide(range.max);
                vec![FormalExpr::Binary {
                    op: FormalBinOp::And,
                    lhs: Box::new(FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(FormalExpr::Int(lo)),
                        rhs: Box::new(res_expr.clone()),
                    }),
                    rhs: Box::new(FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(res_expr.clone()),
                        rhs: Box::new(FormalExpr::Int(hi)),
                    }),
                }]
            }
            Self::CheckedDiv { range } => {
                let mut conds = vec![FormalExpr::Binary {
                    op: FormalBinOp::Ne,
                    lhs: Box::new(rhs.clone()),
                    rhs: Box::new(FormalExpr::Int(FormalInt::zero())),
                }];
                if range.signed {
                    let lo = FormalInt::from_signed_wide(range.min);
                    conds.push(FormalExpr::Unary {
                        op: FormalUnOp::Not,
                        expr: Box::new(FormalExpr::Binary {
                            op: FormalBinOp::And,
                            lhs: Box::new(FormalExpr::Binary {
                                op: FormalBinOp::Eq,
                                lhs: Box::new(lhs.clone()),
                                rhs: Box::new(FormalExpr::Int(lo)),
                            }),
                            rhs: Box::new(FormalExpr::Binary {
                                op: FormalBinOp::Eq,
                                lhs: Box::new(rhs.clone()),
                                rhs: Box::new(FormalExpr::Int(FormalInt::from_i64(-1))),
                            }),
                        }),
                    });
                }
                conds
            }
            Self::CheckedRem { .. } => {
                // ZIL §2.4: `MIN % -1 == 0` is NORMAL and NEVER traps; ONLY `rhs != 0` is required!
                vec![FormalExpr::Binary {
                    op: FormalBinOp::Ne,
                    lhs: Box::new(rhs.clone()),
                    rhs: Box::new(FormalExpr::Int(FormalInt::zero())),
                }]
            }
            Self::ShiftAmount { range, .. } => {
                vec![FormalExpr::Binary {
                    op: FormalBinOp::And,
                    lhs: Box::new(FormalExpr::Binary {
                        op: FormalBinOp::Le,
                        lhs: Box::new(FormalExpr::Int(FormalInt::zero())),
                        rhs: Box::new(rhs.clone()),
                    }),
                    rhs: Box::new(FormalExpr::Binary {
                        op: FormalBinOp::Lt,
                        lhs: Box::new(rhs.clone()),
                        rhs: Box::new(FormalExpr::Int(FormalInt::from_u64(u64::from(range.width)))),
                    }),
                }]
            }
        }
    }
}

/// Structured normal-execution guard for checked unary operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOpNormalGuard {
    /// Checked signed integer negation: `operand != MIN`.
    CheckedNeg { range: IntRange },
}

impl UnOpNormalGuard {
    pub fn for_int_unop(op: UnOp, ty: IntTy, pointer_width: u32) -> Option<Self> {
        let range = int_range(ty, pointer_width);
        match op {
            UnOp::Neg if range.signed => Some(Self::CheckedNeg { range }),
            _ => None,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::CheckedNeg { .. } => "Neg",
        }
    }

    pub fn encode_smt(self, operand: &str) -> String {
        match self {
            Self::CheckedNeg { range } => {
                let (min_b, _) = range.smt_bounds();
                format!("(not (= {operand} {min_b}))")
            }
        }
    }

    /// Encodes the unary normal-execution guard as `FormalExpr` conjuncts for Lean export.
    pub fn encode_formal_expr(self, operand: &FormalExpr) -> Vec<FormalExpr> {
        match self {
            Self::CheckedNeg { range } => {
                let lo = FormalInt::from_signed_wide(range.min);
                vec![FormalExpr::Binary {
                    op: FormalBinOp::Ne,
                    lhs: Box::new(operand.clone()),
                    rhs: Box::new(FormalExpr::Int(lo)),
                }]
            }
        }
    }
}

/// Tri-state trap classification for `Rvalue::Convert` (fail-closed on unmodeled conversions!).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertCheck {
    /// Provably total conversion that can NEVER trap (same type, `Int -> Float`, `F32 -> F64`,
    /// or widening `Int -> Int` where `src_range ⊆ dst_range`).
    NoTrap,
    /// Checked conversion with an explicit normal-execution guard.
    Checked(ConvertNormalGuard),
    /// Conversion source/target not modeled — MUST fail closed as trap risk (`Incomplete` /
    /// `Unsupported`, NEVER `NoTrap`!).
    Unsupported,
}

/// Structured normal-execution guard for checked `Rvalue::Convert`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertNormalGuard {
    /// Checked `Float -> Int`: finite, exact mathematical integer (no fractional part),
    /// and within `[min_f, upper_excl_f)`.
    FloatToInt { src: FloatTy, dst: IntRange },
    /// Checked `Int -> Int` (when source range is not contained in target range): `min <= x <= max`.
    IntToInt { dst: IntRange },
    /// Checked `F64 -> F32` narrowing: finite `f64` MUST NOT round to `±inf` in `f32`
    /// (`|x| < f64::from_bits(0x47efffff_f0000000)` when finite; NaN / ±inf preserve category).
    FloatToFloatNarrow,
}

impl ConvertNormalGuard {
    /// Classifies ANY `Rvalue::Convert` from `src_ty` to `dst_ty` at `pointer_width`,
    /// matching `_zil_design.md` §2.4, `zil-interp/src/arith.rs`, and LLVM codegen
    /// (`zil-backend-llvm/src/body_emit/place_assign.rs`).
    pub fn classify(
        src_ty: Option<&TyKind>,
        dst_ty: Option<&TyKind>,
        pointer_width: u32,
    ) -> ConvertCheck {
        match (src_ty, dst_ty) {
            (Some(TyKind::Int(a)), Some(TyKind::Int(b))) => {
                let ra = int_range(*a, pointer_width);
                let rb = int_range(*b, pointer_width);
                if a == b || (ra.min >= rb.min && ra.max <= rb.max) {
                    ConvertCheck::NoTrap
                } else {
                    ConvertCheck::Checked(Self::IntToInt { dst: rb })
                }
            }
            (Some(TyKind::Float(src)), Some(TyKind::Int(dst))) => {
                ConvertCheck::Checked(Self::FloatToInt {
                    src: *src,
                    dst: int_range(*dst, pointer_width),
                })
            }
            (Some(TyKind::Int(_)), Some(TyKind::Float(_))) => {
                // Every ZIL machine integer (up to 64-bit) converts to f32/f64 via `sitofp`/`uitofp`
                // without ever overflowing to infinity (`2^64 << f32::MAX`).
                ConvertCheck::NoTrap
            }
            (Some(TyKind::Float(a)), Some(TyKind::Float(b))) => match (a, b) {
                (FloatTy::F32, FloatTy::F32)
                | (FloatTy::F64, FloatTy::F64)
                | (FloatTy::F32, FloatTy::F64) => ConvertCheck::NoTrap,
                (FloatTy::F64, FloatTy::F32) => ConvertCheck::Checked(Self::FloatToFloatNarrow),
            },
            _ => ConvertCheck::Unsupported,
        }
    }

    pub fn tag(self) -> &'static str {
        "Convert"
    }

    /// Encodes the conversion normal-execution guard as an SMT-LIB2 boolean formula.
    ///
    /// For concrete IEEE float literals `(fp #bS #bE #bM)` (and `(fp.neg ...)`), evaluates exact
    /// conversion validity directly via `zil_base::numeric::FloatValue` so both `Z3` and
    /// `cvc5 --strict` + Alethe handle concrete casts (`1.0`, `1.5`, `-1.5`, `1.0e40f64 -> f32`)
    /// without FP proof-rule gaps. For symbolic floats, emits exact IEEE-754 `QF_FP` predicates.
    pub fn encode_smt(self, operand: &str) -> String {
        match self {
            Self::FloatToInt { src, dst } => {
                if let Some(fv) = parse_smt_ieee_float_const(operand) {
                    let valid = match fv.to_integer(dst.signed, dst.width as usize) {
                        Ok(IntegerValue::Signed(v)) => (dst.min..=dst.max).contains(&v),
                        Ok(IntegerValue::Unsigned(v)) => {
                            i128::try_from(v).is_ok_and(|vi| (dst.min..=dst.max).contains(&vi))
                        }
                        Err(_) => false,
                    };
                    return if valid { "true" } else { "false" }.to_owned();
                }
                let (min_f, upper_excl_f) = float_bounds_for_int_range(src, dst);
                format!(
                    "(and (not (fp.isNaN {operand})) (not (fp.isInfinite {operand})) (fp.eq {operand} (fp.roundToIntegral RTZ {operand})) (fp.leq {min_f} {operand}) (fp.lt {operand} {upper_excl_f}))"
                )
            }
            Self::IntToInt { dst } => {
                let (min_b, max_b) = dst.smt_bounds();
                format!("(and (<= {min_b} {operand}) (<= {operand} {max_b}))")
            }
            Self::FloatToFloatNarrow => {
                if let Some(FloatValue::F64(bits)) = parse_smt_ieee_float_const(operand) {
                    let valid = FloatValue::F64(bits).convert(FloatFormat::F32).is_ok();
                    return if valid { "true" } else { "false" }.to_owned();
                }
                let thresh = format_ieee_float_bits(
                    FloatTy::F64,
                    u128::from(F64_TO_F32_OVERFLOW_THRESHOLD_BITS),
                );
                format!(
                    "(or (fp.isNaN {operand}) (fp.isInfinite {operand}) (fp.lt (fp.abs {operand}) {thresh}))"
                )
            }
        }
    }
}

/// Evaluates a concrete fixed-width integer bitwise or shift binary operation.
pub fn eval_int_bitwise_or_shift_const(
    op: BinOp,
    ty: IntTy,
    pointer_width: u32,
    l: i128,
    r: i128,
) -> Option<i128> {
    let range = int_range(ty, pointer_width);
    let lb = range.to_bits(l);
    let rb = range.to_bits(r);
    match op {
        BinOp::BitAnd => Some(range.from_bits(lb & rb)),
        BinOp::BitOr => Some(range.from_bits(lb | rb)),
        BinOp::BitXor => Some(range.from_bits(lb ^ rb)),
        BinOp::Shl => {
            if !(0..i128::from(range.width)).contains(&r) {
                return None;
            }
            Some(range.from_bits(lb.wrapping_shl(r as u32)))
        }
        BinOp::Shr => {
            if !(0..i128::from(range.width)).contains(&r) {
                return None;
            }
            let shift = r as u32;
            if range.signed {
                Some(range.wrap(l >> shift))
            } else {
                Some(range.from_bits(lb >> shift))
            }
        }
        _ => None,
    }
}

/// Exact fixed-width bitwise NOT (`~x`) in `QF_LIA` for integer type `ty`.
pub fn encode_int_bitnot_smt(ty: IntTy, pointer_width: u32, operand: &str) -> String {
    let range = int_range(ty, pointer_width);
    if let Some(v) = parse_smt_int_const(operand) {
        return format_smt_signed(range.from_bits(!range.to_bits(v)));
    }
    if range.signed {
        // Two's complement identity: `~x == -1 - x`.
        format!("(- (- 1) {operand})")
    } else {
        // Unsigned width-N identity: `~x == (2^N - 1) - x`.
        format!("(- {} {operand})", format_smt_signed(range.max))
    }
}

/// If `val` is a positive power-of-2 bitmask `2^k - 1` with `1 <= k < width`, returns `Some(k)`.
fn power_of_two_mask_bits(val: i128, width: u32) -> Option<u32> {
    if val <= 0 {
        return None;
    }
    let u = val as u128;
    let next = u.checked_add(1)?;
    if !next.is_power_of_two() {
        return None;
    }
    let k = next.trailing_zeros();
    if k >= 1 && k < width { Some(k) } else { None }
}

/// Generates Skolem-free `QF_LIA` implication axioms `(=> (= rhs k) (= dest_sym val_k))`
/// for symbolic shift amounts `0 <= rhs < width`, avoiding term-level `(ite ...)` nodes that
/// trigger cvc5 1.1.2 Alethe `Fresh Skolems are not allowed` aborts under inequality preconditions.
pub fn encode_symbolic_shift_axioms(
    op: BinOp,
    ty: IntTy,
    pointer_width: u32,
    lhs: &str,
    rhs: &str,
    dest_sym: &str,
) -> Option<Vec<String>> {
    if !matches!(op, BinOp::Shl | BinOp::Shr) {
        return None;
    }
    let range = int_range(ty, pointer_width);
    let pw = normalize_pointer_width(pointer_width);
    let l_const = parse_smt_int_const(lhs);
    let mut axioms = Vec::with_capacity(range.width as usize);
    for k in 0..range.width {
        let arm = match op {
            BinOp::Shl => {
                if let Some(lv) = l_const {
                    let v = eval_int_bitwise_or_shift_const(BinOp::Shl, ty, pw, lv, i128::from(k))?;
                    format_smt_signed(v)
                } else if k == 0 {
                    lhs.to_owned()
                } else {
                    let factor = 1u128 << k;
                    smt_wrap_int_for_width(&format!("(* {lhs} {factor})"), ty, pw)
                }
            }
            BinOp::Shr => {
                if let Some(lv) = l_const {
                    let v = eval_int_bitwise_or_shift_const(BinOp::Shr, ty, pw, lv, i128::from(k))?;
                    format_smt_signed(v)
                } else if k == 0 {
                    lhs.to_owned()
                } else {
                    let divisor = 1u128 << k;
                    format!("(div {lhs} {divisor})")
                }
            }
            _ => unreachable!(),
        };
        axioms.push(format!("(=> (= {rhs} {k}) (= {dest_sym} {arm}))"));
    }
    Some(axioms)
}

/// Exact fixed-width `QF_LIA` SMT-LIB2 encoder for integer bitwise & shift operations.
///
/// Returns `Some(smt)` when an exact linear-arithmetic encoding exists:
/// - Any concrete operands for `BitAnd`, `BitOr`, `BitXor`, `Shl`, `Shr`.
/// - Any `Shl` / `Shr` (constant OR symbolic shift amount `0 <= rhs < width`) via exact
///   `QF_LIA` shift-power scaling / floor-division `ite` chain (matching `zil-interp`).
/// - `BitAnd` with `0`, all-ones, or any constant power-of-2 mask `2^k - 1` (`(mod x 2^k)`).
/// - `BitOr` with `0` or all-ones; `BitXor` with `0`, all-ones, or `lhs == rhs`.
///
/// Returns `None` ONLY for truly symbolic general `BitAnd` / `BitOr` / `BitXor`, signaling the
/// caller to havoc to a fresh bounded symbol AND mark `over_approximated = true` so SAT models
/// become `CandidateCounterexample` instead of false `Refuted`!
pub fn encode_int_bitwise_or_shift_smt(
    op: BinOp,
    ty: IntTy,
    pointer_width: u32,
    lhs: &str,
    rhs: &str,
) -> Option<String> {
    let range = int_range(ty, pointer_width);
    let pw = normalize_pointer_width(pointer_width);
    let l_const = parse_smt_int_const(lhs);
    let r_const = parse_smt_int_const(rhs);

    // 1. Concrete constant folding for all bitwise & shift ops.
    if let (Some(lv), Some(rv)) = (l_const, r_const)
        && let Some(folded) = eval_int_bitwise_or_shift_const(op, ty, pw, lv, rv)
    {
        return Some(format_smt_signed(folded));
    }

    match op {
        BinOp::Shl => {
            if let Some(rv) = r_const {
                if !(0..i128::from(range.width)).contains(&rv) {
                    return None;
                }
                let k = rv as u32;
                if k == 0 {
                    return Some(lhs.to_owned());
                }
                let factor = 1u128 << k;
                return Some(smt_wrap_int_for_width(
                    &format!("(* {lhs} {factor})"),
                    ty,
                    pw,
                ));
            }
            // Symbolic shift amount `0 <= rhs < width`: exact linear-arithmetic `ite` chain!
            // When `lhs` is concrete (e.g. `1i32 << x`), every arm is a ground constant (zero `mod`!).
            let mut acc = "0".to_owned();
            for k in (0..range.width).rev() {
                let arm = if let Some(lv) = l_const {
                    let v = eval_int_bitwise_or_shift_const(BinOp::Shl, ty, pw, lv, i128::from(k))?;
                    format_smt_signed(v)
                } else if k == 0 {
                    lhs.to_owned()
                } else {
                    let factor = 1u128 << k;
                    smt_wrap_int_for_width(&format!("(* {lhs} {factor})"), ty, pw)
                };
                acc = format!("(ite (= {rhs} {k}) {arm} {acc})");
            }
            Some(acc)
        }
        BinOp::Shr => {
            // In SMT-LIB2, `(div a 2^k)` with `2^k > 0` IS exact floor division:
            // - For signed `a`: `floor(a / 2^k) == a >> k` (arithmetic right shift: `-7 >> 2 == -2`).
            // - For unsigned `a >= 0`: `floor(a / 2^k) == a >> k` (logical right shift).
            if let Some(rv) = r_const {
                if !(0..i128::from(range.width)).contains(&rv) {
                    return None;
                }
                let k = rv as u32;
                if k == 0 {
                    return Some(lhs.to_owned());
                }
                let divisor = 1u128 << k;
                return Some(format!("(div {lhs} {divisor})"));
            }
            let mut acc = "0".to_owned();
            for k in (0..range.width).rev() {
                let arm = if let Some(lv) = l_const {
                    let v = eval_int_bitwise_or_shift_const(BinOp::Shr, ty, pw, lv, i128::from(k))?;
                    format_smt_signed(v)
                } else if k == 0 {
                    lhs.to_owned()
                } else {
                    let divisor = 1u128 << k;
                    format!("(div {lhs} {divisor})")
                };
                acc = format!("(ite (= {rhs} {k}) {arm} {acc})");
            }
            Some(acc)
        }
        BinOp::BitAnd => {
            let all_ones = range.all_ones();
            if l_const == Some(0) || r_const == Some(0) {
                return Some("0".to_owned());
            }
            if l_const == Some(all_ones) {
                return Some(rhs.to_owned());
            }
            if r_const == Some(all_ones) {
                return Some(lhs.to_owned());
            }
            if lhs == rhs {
                return Some(lhs.to_owned());
            }
            if let Some(rv) = r_const
                && let Some(k) = power_of_two_mask_bits(rv, range.width)
            {
                return Some(format!("(mod {lhs} {})", 1u128 << k));
            }
            if let Some(lv) = l_const
                && let Some(k) = power_of_two_mask_bits(lv, range.width)
            {
                return Some(format!("(mod {rhs} {})", 1u128 << k));
            }
            None
        }
        BinOp::BitOr => {
            let all_ones = range.all_ones();
            if l_const == Some(0) {
                return Some(rhs.to_owned());
            }
            if r_const == Some(0) {
                return Some(lhs.to_owned());
            }
            if l_const == Some(all_ones) || r_const == Some(all_ones) {
                return Some(format_smt_signed(all_ones));
            }
            if lhs == rhs {
                return Some(lhs.to_owned());
            }
            None
        }
        BinOp::BitXor => {
            let all_ones = range.all_ones();
            if l_const == Some(0) {
                return Some(rhs.to_owned());
            }
            if r_const == Some(0) {
                return Some(lhs.to_owned());
            }
            if lhs == rhs {
                return Some("0".to_owned());
            }
            if l_const == Some(all_ones) {
                return Some(encode_int_bitnot_smt(ty, pw, rhs));
            }
            if r_const == Some(all_ones) {
                return Some(encode_int_bitnot_smt(ty, pw, lhs));
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_rem_normal_guard_allows_min_mod_neg_one() {
        let rem_guard = BinOpNormalGuard::for_int_binop(BinOp::Rem, IntTy::I32, 64)
            .expect("Rem has normal guard");
        assert_eq!(rem_guard.tag(), "Rem");
        assert_eq!(
            rem_guard.encode_smt("(- 2147483648)", "(- 1)"),
            "(not (= (- 1) 0))"
        );

        let div_guard = BinOpNormalGuard::for_int_binop(BinOp::Div, IntTy::I32, 64)
            .expect("Div has normal guard");
        assert_eq!(div_guard.tag(), "Div");
        assert!(
            div_guard
                .encode_smt("x", "y")
                .contains("(= x (- 2147483648))"),
            "signed Div MUST still guard MIN / -1"
        );
    }

    #[test]
    fn float_to_int_guard_rejects_fractions_and_out_of_range() {
        let ConvertCheck::Checked(g) = ConvertNormalGuard::classify(
            Some(&TyKind::Float(FloatTy::F64)),
            Some(&TyKind::Int(IntTy::I32)),
            64,
        ) else {
            panic!("f64 -> i32 must be Checked");
        };
        let lit_1_5 = format_ieee_float_bits(FloatTy::F64, u128::from(1.5f64.to_bits()));
        let lit_neg_1_5 = format_ieee_float_bits(FloatTy::F64, u128::from((-1.5f64).to_bits()));
        let lit_1_0 = format_ieee_float_bits(FloatTy::F64, u128::from(1.0f64.to_bits()));
        let lit_2p31 =
            format_ieee_float_bits(FloatTy::F64, u128::from(2_147_483_648.0f64.to_bits()));
        let lit_neg_2p31 =
            format_ieee_float_bits(FloatTy::F64, u128::from((-2_147_483_648.0f64).to_bits()));

        assert_eq!(g.encode_smt(&lit_1_5), "false");
        assert_eq!(g.encode_smt(&lit_neg_1_5), "false");
        assert_eq!(g.encode_smt(&lit_2p31), "false");
        assert_eq!(g.encode_smt(&lit_1_0), "true");
        assert_eq!(g.encode_smt(&lit_neg_2p31), "true");

        let sym = g.encode_smt("p_x");
        assert!(sym.contains("fp.roundToIntegral RTZ p_x"));
        assert!(sym.contains("fp.leq"));
        assert!(sym.contains("fp.lt"));
    }

    #[test]
    fn float_to_float_narrow_exact_boundaries_and_classify() {
        assert_eq!(
            ConvertNormalGuard::classify(
                Some(&TyKind::Float(FloatTy::F64)),
                Some(&TyKind::Float(FloatTy::F32)),
                64
            ),
            ConvertCheck::Checked(ConvertNormalGuard::FloatToFloatNarrow)
        );
        assert_eq!(
            ConvertNormalGuard::classify(
                Some(&TyKind::Float(FloatTy::F32)),
                Some(&TyKind::Float(FloatTy::F64)),
                64
            ),
            ConvertCheck::NoTrap
        );
        assert_eq!(
            ConvertNormalGuard::classify(
                Some(&TyKind::Int(IntTy::I32)),
                Some(&TyKind::Float(FloatTy::F32)),
                64
            ),
            ConvertCheck::NoTrap
        );
        assert_eq!(
            ConvertNormalGuard::classify(
                Some(&TyKind::Int(IntTy::I32)),
                Some(&TyKind::Int(IntTy::I64)),
                64
            ),
            ConvertCheck::NoTrap
        );
        assert_eq!(
            ConvertNormalGuard::classify(
                Some(&TyKind::Int(IntTy::I64)),
                Some(&TyKind::Int(IntTy::I32)),
                64
            ),
            ConvertCheck::Checked(ConvertNormalGuard::IntToInt {
                dst: int_range(IntTy::I32, 64)
            })
        );
        assert_eq!(
            ConvertNormalGuard::classify(None, Some(&TyKind::Float(FloatTy::F32)), 64),
            ConvertCheck::Unsupported
        );
        assert_eq!(
            ConvertNormalGuard::classify(Some(&TyKind::Bool), Some(&TyKind::Int(IntTy::I32)), 64),
            ConvertCheck::Unsupported
        );

        let g = ConvertNormalGuard::FloatToFloatNarrow;
        let lit_1e40 = format_ieee_float_bits(FloatTy::F64, u128::from(1.0e40f64.to_bits()));
        let lit_neg_1e40 = format!("(fp.neg {lit_1e40})");
        let lit_thresh =
            format_ieee_float_bits(FloatTy::F64, u128::from(F64_TO_F32_OVERFLOW_THRESHOLD_BITS));
        let lit_below_thresh = format_ieee_float_bits(
            FloatTy::F64,
            u128::from(F64_TO_F32_OVERFLOW_THRESHOLD_BITS - 1),
        );
        let lit_f32_max =
            format_ieee_float_bits(FloatTy::F64, u128::from(f64::from(f32::MAX).to_bits()));
        let lit_1_5 = format_ieee_float_bits(FloatTy::F64, u128::from(1.5f64.to_bits()));
        let lit_inf = format_ieee_float_bits(FloatTy::F64, u128::from(f64::INFINITY.to_bits()));
        let lit_nan = format_ieee_float_bits(FloatTy::F64, u128::from(f64::NAN.to_bits()));

        assert_eq!(g.encode_smt(&lit_1e40), "false");
        assert_eq!(g.encode_smt(&lit_neg_1e40), "false");
        assert_eq!(g.encode_smt(&lit_thresh), "false");
        assert_eq!(g.encode_smt(&lit_below_thresh), "true");
        assert_eq!(g.encode_smt(&lit_f32_max), "true");
        assert_eq!(g.encode_smt(&lit_1_5), "true");
        assert_eq!(g.encode_smt(&lit_inf), "true");
        assert_eq!(g.encode_smt(&lit_nan), "true");

        assert_eq!(eval_f64_to_f32_const(&lit_1e40), None);
        assert_eq!(eval_f64_to_f32_const(&lit_1_5), Some(1.5f32.to_bits()));

        let sym = g.encode_smt("p_x");
        assert!(sym.contains("(fp.isNaN p_x)"));
        assert!(sym.contains("(fp.isInfinite p_x)"));
        assert!(sym.contains("(fp.lt (fp.abs p_x)"));
    }

    #[test]
    fn exact_bitwise_and_shift_folding() {
        assert_eq!(
            encode_int_bitwise_or_shift_smt(BinOp::BitAnd, IntTy::I32, 64, "3", "1"),
            Some("1".to_owned())
        );
        assert_eq!(
            encode_int_bitwise_or_shift_smt(BinOp::Shr, IntTy::I32, 64, "(- 7)", "2"),
            Some("(- 2)".to_owned())
        );
        assert_eq!(
            encode_int_bitwise_or_shift_smt(BinOp::Shl, IntTy::I32, 64, "1", "1"),
            Some("2".to_owned())
        );
        assert_eq!(
            encode_int_bitwise_or_shift_smt(BinOp::Shl, IntTy::I32, 64, "1", "31"),
            Some("(- 2147483648)".to_owned())
        );
        let sym_shl = encode_int_bitwise_or_shift_smt(BinOp::Shl, IntTy::I32, 64, "1", "p_x")
            .expect("symbolic shift encoded");
        assert!(sym_shl.contains("(ite (= p_x 1) 2 "));
        assert_eq!(
            encode_int_bitwise_or_shift_smt(BinOp::BitAnd, IntTy::I32, 64, "p_a", "p_b"),
            None
        );
    }

    #[test]
    fn exact_float_fmod_semantics() {
        // C/LLVM fmod (truncating toward zero), NOT IEEE-754 remainder (round-to-nearest-even).
        assert_eq!(eval_float_fmod_f64(7.0, 4.0), 3.0);
        assert_eq!(eval_float_fmod_f64(-7.0, 4.0), -3.0);
        assert_eq!(eval_float_fmod_f64(7.0, -4.0), 3.0);
        assert_eq!(eval_float_fmod_f64(-7.0, -4.0), -3.0);
        assert_eq!(eval_float_fmod_f64(5.0, 4.0), 1.0);
        assert_eq!(eval_float_fmod_f32(7.0, 4.0), 3.0);
        assert_eq!(eval_float_fmod_f32(-7.0, 4.0), -3.0);

        // Signed zeros & NaN edge cases.
        let pos_zero = eval_float_fmod_f64(0.0, 1.0);
        assert!(pos_zero == 0.0 && pos_zero.is_sign_positive());
        let neg_zero = eval_float_fmod_f64(-0.0, 1.0);
        assert!(neg_zero == 0.0 && neg_zero.is_sign_negative());
        assert!(eval_float_fmod_f64(7.0, 0.0).is_nan());
        assert!(eval_float_fmod_f64(f64::INFINITY, 1.0).is_nan());
        assert!(eval_float_fmod_f64(f64::NAN, 1.0).is_nan());

        // SMT constant folding round-trip.
        let s7 = format_ieee_float_bits(FloatTy::F64, u128::from(7.0f64.to_bits()));
        let s4 = format_ieee_float_bits(FloatTy::F64, u128::from(4.0f64.to_bits()));
        let s3 = format_ieee_float_bits(FloatTy::F64, u128::from(3.0f64.to_bits()));
        let folded = eval_smt_float_fmod_const(&s7, &s4).expect("concrete f64 fmod");
        assert_eq!(folded, s3);
        assert_eq!(eval_float_to_int_const(&folded, IntTy::I32, 64), Some(3));

        // Negated literal & to_fp cast literal.
        let neg7 = format!("(fp.neg {s7})");
        let folded_neg = eval_smt_float_fmod_const(&neg7, &s4).expect("concrete -7 % 4");
        assert_eq!(
            eval_float_to_int_const(&folded_neg, IntTy::I32, 64),
            Some(-3)
        );
        let cast7 = "((_ to_fp 11 53) RNE (to_real 7))";
        let cast4 = "((_ to_fp 11 53) RNE (to_real 4))";
        assert_eq!(eval_smt_float_fmod_const(cast7, cast4), Some(s3));

        // Symbolic operand must return None (fail closed!).
        assert_eq!(eval_smt_float_fmod_const("v0", &s4), None);
        assert_eq!(eval_smt_float_fmod_const(&s7, "v1"), None);
    }
}
