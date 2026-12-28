//! Deterministic IEEE arithmetic for literal conversion and CT execution.
//! These routines compute values; they establish no source/type/loan authority.
use rustc_apfloat::{
    Float, FloatConvert, Round, Status,
    ieee::{Double, Single},
};
use std::cmp::Ordering;

/// Default target pointer width for ZIL's currently supported 64-bit native targets.
pub const DEFAULT_TARGET_POINTER_BITS: u32 = 64;

/// Fixed and pointer-sized integer formats of the ZIL program language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntFormat {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntFormat {
    pub const ALL: [Self; 10] = [
        Self::I8,
        Self::I16,
        Self::I32,
        Self::I64,
        Self::Isize,
        Self::U8,
        Self::U16,
        Self::U32,
        Self::U64,
        Self::Usize,
    ];

    pub const fn signed(self) -> bool {
        match self {
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::Isize => true,
            Self::U8 | Self::U16 | Self::U32 | Self::U64 | Self::Usize => false,
        }
    }

    pub const fn bits(self, pointer_bits: u32) -> u32 {
        match self {
            Self::I8 | Self::U8 => 8,
            Self::I16 | Self::U16 => 16,
            Self::I32 | Self::U32 => 32,
            Self::I64 | Self::U64 => 64,
            Self::Isize | Self::Usize => pointer_bits,
        }
    }

    pub const fn spec(self, pointer_bits: u32) -> IntSpec {
        IntSpec {
            signed: self.signed(),
            bits: self.bits(pointer_bits),
        }
    }
}

/// Resolved integer type specification (`signed`, bit-width `1..=64`).
///
/// Single authoritative source for integer ranges, two's-complement bit coding,
/// checked/wrapping arithmetic, shift bounds `0 <= k < N`, and float-to-int
/// half-open range endpoints (`[float_lower_inclusive, float_upper_exclusive)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IntSpec {
    pub signed: bool,
    pub bits: u32,
}

impl IntSpec {
    pub const fn new(signed: bool, bits: u32) -> Option<Self> {
        if bits >= 1 && bits <= 64 {
            Some(Self { signed, bits })
        } else {
            None
        }
    }

    pub const fn mask(self) -> u128 {
        (1u128 << self.bits) - 1
    }

    pub const fn min(self) -> i128 {
        if self.signed {
            -(1i128 << (self.bits - 1))
        } else {
            0
        }
    }

    pub const fn max(self) -> i128 {
        if self.signed {
            (1i128 << (self.bits - 1)) - 1
        } else {
            (1i128 << self.bits) - 1
        }
    }

    pub const fn contains(self, value: i128) -> bool {
        value >= self.min() && value <= self.max()
    }

    /// Mathematical value of a two's-complement bit pattern of width `self.bits`.
    pub const fn decode_twos_complement(self, bits: u128) -> i128 {
        let b = bits & self.mask();
        if self.signed && ((b >> (self.bits - 1)) & 1) == 1 {
            b as i128 - (1i128 << self.bits)
        } else {
            b as i128
        }
    }

    /// Encodes `value` into low `self.bits` two's-complement bits if in range.
    pub const fn encode_checked(self, value: i128) -> Option<u128> {
        if self.contains(value) {
            Some((value as u128) & self.mask())
        } else {
            None
        }
    }

    /// Encodes `value` modulo `2^self.bits`.
    pub const fn encode_wrapping(self, value: i128) -> u128 {
        (value as u128) & self.mask()
    }

    /// Wraps `value` modulo `2^self.bits` back into `[self.min(), self.max()]`.
    pub const fn wrap_math(self, value: i128) -> i128 {
        self.decode_twos_complement(self.encode_wrapping(value))
    }

    /// Whether every value of `self` is mathematically representable in `target`.
    pub const fn can_widen_infallibly_to(self, target: Self) -> bool {
        (self.signed == target.signed && self.bits <= target.bits)
            || (!self.signed && target.signed && self.bits < target.bits)
    }

    /// Exact IEEE binary64 inclusive lower bound for float-to-integer conversion.
    pub fn float_lower_inclusive(self) -> f64 {
        if self.signed {
            -(2.0_f64.powi((self.bits - 1) as i32))
        } else {
            0.0
        }
    }

    /// Exact IEEE binary64 exclusive upper bound for float-to-integer conversion.
    ///
    /// Every representable float `v` with exact integer value satisfies
    /// `self.min() <= v <= self.max()` iff
    /// `self.float_lower_inclusive() <= v < self.float_upper_exclusive()`.
    pub fn float_upper_exclusive(self) -> f64 {
        if self.signed {
            2.0_f64.powi((self.bits - 1) as i32)
        } else {
            2.0_f64.powi(self.bits as i32)
        }
    }
}

/// Trap category for integer operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntTrap {
    Overflow,
    DivideByZero,
}

/// Integer unary operators in the ZIL program language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntUnOp {
    Not,
    Neg,
    WrappingNeg,
}

impl IntUnOp {
    pub const fn may_trap(self) -> bool {
        matches!(self, Self::Neg)
    }
}

/// Integer binary arithmetic, wrapping, bitwise, and shift operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    WrappingAdd,
    WrappingSub,
    WrappingMul,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl IntBinOp {
    pub const fn may_trap(self) -> bool {
        matches!(
            self,
            Self::Add | Self::Sub | Self::Mul | Self::Div | Self::Rem | Self::Shl | Self::Shr
        )
    }

    pub const fn is_wrapping(self) -> bool {
        matches!(
            self,
            Self::WrappingAdd | Self::WrappingSub | Self::WrappingMul
        )
    }
}

/// Scalar comparison operators (integers, floats, bools).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Evaluates a scalar comparison from an optional IEEE/total ordering.
///
/// For `None` (IEEE unordered / NaN): `!=` is `true`, and `==`, `<`, `<=`, `>`, `>=` are `false`.
pub const fn eval_compare(op: CmpOp, ordering: Option<Ordering>) -> bool {
    match op {
        CmpOp::Eq => matches!(ordering, Some(Ordering::Equal)),
        CmpOp::Ne => !matches!(ordering, Some(Ordering::Equal)),
        CmpOp::Lt => matches!(ordering, Some(Ordering::Less)),
        CmpOp::Le => matches!(ordering, Some(Ordering::Less | Ordering::Equal)),
        CmpOp::Gt => matches!(ordering, Some(Ordering::Greater)),
        CmpOp::Ge => matches!(ordering, Some(Ordering::Greater | Ordering::Equal)),
    }
}

/// Evaluates an integer unary operation on two's-complement bit patterns of `spec`.
pub fn eval_int_unary(spec: IntSpec, op: IntUnOp, bits: u128) -> Result<u128, IntTrap> {
    let mask = spec.mask();
    match op {
        IntUnOp::Not => Ok(!bits & mask),
        IntUnOp::Neg => {
            let v = spec.decode_twos_complement(bits);
            v.checked_neg()
                .and_then(|neg| spec.encode_checked(neg))
                .ok_or(IntTrap::Overflow)
        }
        IntUnOp::WrappingNeg => {
            let v = spec.decode_twos_complement(bits);
            Ok(spec.encode_wrapping(v.wrapping_neg()))
        }
    }
}

/// Evaluates an integer binary operation on two's-complement bit patterns of `spec`.
///
/// Rules (`_zil_design.md` §2.4):
/// - `Add`, `Sub`, `Mul`: checked against `[spec.min(), spec.max()]`;
/// - `Div`: divisor `0` -> `DivideByZero`, signed `MIN / -1` -> `Overflow`, truncating toward zero;
/// - `Rem`: divisor `0` -> `DivideByZero`, signed `MIN % -1 == 0`, remainder has dividend's sign;
/// - `WrappingAdd`, `WrappingSub`, `WrappingMul`: modulo `2^N`;
/// - `Shl`, `Shr`: requires `0 <= rhs < N` (else `Overflow`); `Shl` keeps low `N` bits;
///   `Shr` is arithmetic for signed types and logical for unsigned types.
pub fn eval_int_binary(
    spec: IntSpec,
    op: IntBinOp,
    lhs_bits: u128,
    rhs_bits: u128,
) -> Result<u128, IntTrap> {
    let mask = spec.mask();
    let x = lhs_bits & mask;
    let y = rhs_bits & mask;
    let a = spec.decode_twos_complement(x);
    let b = spec.decode_twos_complement(y);
    let checked = |val: Option<i128>| {
        val.and_then(|v| spec.encode_checked(v))
            .ok_or(IntTrap::Overflow)
    };
    let shift_amount = || -> Result<u32, IntTrap> {
        if b >= 0 && b < i128::from(spec.bits) {
            Ok(b as u32)
        } else {
            Err(IntTrap::Overflow)
        }
    };
    match op {
        IntBinOp::Add => checked(a.checked_add(b)),
        IntBinOp::Sub => checked(a.checked_sub(b)),
        IntBinOp::Mul => checked(a.checked_mul(b)),
        IntBinOp::Div => {
            if b == 0 {
                return Err(IntTrap::DivideByZero);
            }
            checked(a.checked_div(b))
        }
        IntBinOp::Rem => {
            if b == 0 {
                return Err(IntTrap::DivideByZero);
            }
            checked(a.checked_rem(b))
        }
        IntBinOp::WrappingAdd => Ok(spec.encode_wrapping(a.wrapping_add(b))),
        IntBinOp::WrappingSub => Ok(spec.encode_wrapping(a.wrapping_sub(b))),
        IntBinOp::WrappingMul => Ok(spec.encode_wrapping(a.wrapping_mul(b))),
        IntBinOp::BitAnd => Ok((x & y) & mask),
        IntBinOp::BitOr => Ok((x | y) & mask),
        IntBinOp::BitXor => Ok((x ^ y) & mask),
        IntBinOp::Shl => Ok((x << shift_amount()?) & mask),
        IntBinOp::Shr => {
            let n = shift_amount()?;
            if spec.signed {
                Ok(spec.encode_wrapping(a >> n))
            } else {
                Ok((x >> n) & mask)
            }
        }
    }
}

/// Checked integer-to-integer conversion preserving mathematical value.
pub const fn eval_int_convert(from: IntSpec, bits: u128, to: IntSpec) -> Option<u128> {
    to.encode_checked(from.decode_twos_complement(bits))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatFormat {
    F32,
    F64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatValue {
    F32(u32),
    F64(u64),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegerValue {
    Signed(i128),
    Unsigned(u128),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatOp {
    Add,
    Subtract,
    Multiply,
    Divide,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericError {
    Spelling,
    Range,
    Type,
}
const ROUND: Round = Round::NearestTiesToEven;

/// Decimal conversion can allocate temporary multiprecision digits. Callers
/// debit this conservative quadratic work charge before normalizing/allocating
/// the spelling or entering APFloat. Saturation fails an ordinary finite budget.
pub fn decimal_work(bytes: usize) -> usize {
    bytes.saturating_mul(bytes).saturating_add(64)
}

fn canonical<F: Float>(value: F) -> F {
    if value.is_nan() { F::NAN } else { value }
}
fn binary<F: Float>(left: F, right: F, op: FloatOp) -> F {
    canonical(match op {
        FloatOp::Add => left.add_r(right, ROUND).value,
        FloatOp::Subtract => left.sub_r(right, ROUND).value,
        FloatOp::Multiply => left.mul_r(right, ROUND).value,
        FloatOp::Divide => left.div_r(right, ROUND).value,
    })
}
fn integer<F: Float>(value: F, signed: bool, width: usize) -> Result<IntegerValue, NumericError> {
    if !value.is_finite() || !(1..=64).contains(&width) {
        return Err(NumericError::Range);
    }
    // IEEE -0 has mathematical integer value zero.
    if value.is_zero() {
        return Ok(if signed {
            IntegerValue::Signed(0)
        } else {
            IntegerValue::Unsigned(0)
        });
    }
    let mut exact = false;
    let (status, result) = if signed {
        let result = value.to_i128_r(width, Round::TowardZero, &mut exact);
        (result.status, IntegerValue::Signed(result.value))
    } else {
        let result = value.to_u128_r(width, Round::TowardZero, &mut exact);
        (result.status, IntegerValue::Unsigned(result.value))
    };
    if !exact || status.intersects(Status::INVALID_OP | Status::INEXACT) {
        Err(NumericError::Range)
    } else {
        Ok(result)
    }
}
impl FloatValue {
    /// `text` is a validated source spelling without a suffix. Work must be
    /// reserved using decimal_work before this method, including underscores.
    pub fn from_decimal(text: &str, format: FloatFormat) -> Result<Self, NumericError> {
        let text = text.replace('_', "");
        match format {
            FloatFormat::F32 => {
                let result =
                    Single::from_str_r(&text, ROUND).map_err(|_| NumericError::Spelling)?;
                if !result.value.is_finite() {
                    return Err(NumericError::Range);
                }
                Ok(Self::F32(result.value.to_bits() as u32))
            }
            FloatFormat::F64 => {
                let result =
                    Double::from_str_r(&text, ROUND).map_err(|_| NumericError::Spelling)?;
                if !result.value.is_finite() {
                    return Err(NumericError::Range);
                }
                Ok(Self::F64(result.value.to_bits() as u64))
            }
        }
    }
    /// Generated AST only; callers prepay 26 bytes/work and one node before
    /// allocating the spelling. Source lexing cannot produce the `@` prefix.
    pub fn generated_spelling(self) -> String {
        match self {
            Self::F32(bits) => format!("@bits:f32:{bits:08x}"),
            Self::F64(bits) => format!("@bits:f64:{bits:016x}"),
        }
    }
    /// Decode only fixed-width canonical lower-case hex. Callers debit the
    /// entire spelling byte length before this method; no APFloat parse occurs.
    pub fn from_generated_spelling(text: &str) -> Result<Self, NumericError> {
        let (digits, format) = if let Some(digits) = text.strip_prefix("@bits:f32:") {
            (digits, FloatFormat::F32)
        } else if let Some(digits) = text.strip_prefix("@bits:f64:") {
            (digits, FloatFormat::F64)
        } else {
            return Err(NumericError::Spelling);
        };
        let length = if format == FloatFormat::F32 { 8 } else { 16 };
        if digits.len() != length
            || !digits
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(NumericError::Spelling);
        }
        match format {
            FloatFormat::F32 => u32::from_str_radix(digits, 16)
                .map(Self::F32)
                .map_err(|_| NumericError::Spelling),
            FloatFormat::F64 => u64::from_str_radix(digits, 16)
                .map(Self::F64)
                .map_err(|_| NumericError::Spelling),
        }
    }
    pub fn format(self) -> FloatFormat {
        match self {
            Self::F32(_) => FloatFormat::F32,
            Self::F64(_) => FloatFormat::F64,
        }
    }
    pub const fn is_infinite(self) -> bool {
        match self {
            Self::F32(bits) => bits & 0x7fff_ffff == 0x7f80_0000,
            Self::F64(bits) => bits & 0x7fff_ffff_ffff_ffff == 0x7ff0_0000_0000_0000,
        }
    }
    pub fn negate(self) -> Self {
        match self {
            Self::F32(bits) => {
                Self::F32(canonical(-Single::from_bits(bits.into())).to_bits() as u32)
            }
            Self::F64(bits) => {
                Self::F64(canonical(-Double::from_bits(bits.into())).to_bits() as u64)
            }
        }
    }
    pub fn binary(self, right: Self, op: FloatOp) -> Result<Self, NumericError> {
        match (self, right) {
            (Self::F32(a), Self::F32(b)) => Ok(Self::F32(
                binary(Single::from_bits(a.into()), Single::from_bits(b.into()), op).to_bits()
                    as u32,
            )),
            (Self::F64(a), Self::F64(b)) => Ok(Self::F64(
                binary(Double::from_bits(a.into()), Double::from_bits(b.into()), op).to_bits()
                    as u64,
            )),
            _ => Err(NumericError::Type),
        }
    }
    /// None means IEEE unordered (NaN); mismatched widths are an error.
    pub fn partial_compare(self, right: Self) -> Result<Option<Ordering>, NumericError> {
        match (self, right) {
            (Self::F32(a), Self::F32(b)) => {
                Ok(Single::from_bits(a.into()).partial_cmp(&Single::from_bits(b.into())))
            }
            (Self::F64(a), Self::F64(b)) => {
                Ok(Double::from_bits(a.into()).partial_cmp(&Double::from_bits(b.into())))
            }
            _ => Err(NumericError::Type),
        }
    }
    /// IEEE comparison (`!=` returns `true` for unordered/NaN; others return `false`).
    pub fn compare(self, right: Self, op: CmpOp) -> Result<bool, NumericError> {
        Ok(eval_compare(op, self.partial_compare(right)?))
    }
    pub fn convert(self, format: FloatFormat) -> Result<Self, NumericError> {
        match (self, format) {
            (Self::F32(bits), FloatFormat::F64) => {
                let input = Single::from_bits(bits.into());
                let output: Double = input.convert_r(ROUND, &mut false).value;
                Ok(Self::F64(canonical(output).to_bits() as u64))
            }
            (Self::F64(bits), FloatFormat::F32) => {
                let input = Double::from_bits(bits.into());
                let output: Single = input.convert_r(ROUND, &mut false).value;
                if input.is_finite() && output.is_infinite() {
                    return Err(NumericError::Range);
                }
                Ok(Self::F32(canonical(output).to_bits() as u32))
            }
            (Self::F32(bits), FloatFormat::F32) => Ok(Self::F32(bits)),
            (Self::F64(bits), FloatFormat::F64) => Ok(Self::F64(bits)),
        }
    }
    pub fn to_integer(self, signed: bool, width: usize) -> Result<IntegerValue, NumericError> {
        match self {
            Self::F32(bits) => integer(Single::from_bits(bits.into()), signed, width),
            Self::F64(bits) => integer(Double::from_bits(bits.into()), signed, width),
        }
    }
}
impl IntegerValue {
    pub fn to_float(self, format: FloatFormat) -> FloatValue {
        match format {
            FloatFormat::F32 => FloatValue::F32(match self {
                Self::Signed(value) => Single::from_i128_r(value, ROUND).value.to_bits() as u32,
                Self::Unsigned(value) => Single::from_u128_r(value, ROUND).value.to_bits() as u32,
            }),
            FloatFormat::F64 => FloatValue::F64(match self {
                Self::Signed(value) => Double::from_i128_r(value, ROUND).value.to_bits() as u64,
                Self::Unsigned(value) => Double::from_u128_r(value, ROUND).value.to_bits() as u64,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decimal_ties_subnormals_and_checked_overflow_are_software_ieee() {
        assert_eq!(
            FloatValue::from_decimal("16777217.0", FloatFormat::F32),
            Ok(FloatValue::F32(0x4b800000))
        );
        assert_eq!(
            FloatValue::from_decimal("-0.0", FloatFormat::F32),
            Ok(FloatValue::F32(0x80000000))
        );
        assert_eq!(
            FloatValue::from_decimal(
                "1.401298464324817070923729583289916131280e-45",
                FloatFormat::F32
            ),
            Ok(FloatValue::F32(1))
        );
        assert_eq!(
            FloatValue::from_decimal("1e-60", FloatFormat::F32),
            Ok(FloatValue::F32(0))
        );
        assert_eq!(
            FloatValue::from_decimal("1e40", FloatFormat::F32),
            Err(NumericError::Range)
        );
        assert_eq!(
            FloatValue::from_decimal("1e400", FloatFormat::F64),
            Err(NumericError::Range)
        );
        for value in [
            FloatValue::F32(1),
            FloatValue::F32(0x7f7fffff),
            FloatValue::F32(0x80000000),
            FloatValue::F32(0x7fc00001),
            FloatValue::F32(0x7f800001),
            FloatValue::F64(1),
            FloatValue::F64(0x7fefffffffffffff),
            FloatValue::F64(0x8000000000000000),
            FloatValue::F64(0x7ff8000000000001),
            FloatValue::F64(0xfff0000000000001),
        ] {
            assert_eq!(
                FloatValue::from_generated_spelling(&value.generated_spelling()),
                Ok(value)
            );
            assert_eq!(value.convert(value.format()), Ok(value));
        }
        for invalid in [
            "@bits:f32:0",
            "@bits:f32:000000000",
            "@bits:f32:7FC00001",
            "@bits:f64:7ff800000000000g",
            "@bits:f16:00000000",
            "@bits:f64:0000000000000000f64",
        ] {
            assert_eq!(
                FloatValue::from_generated_spelling(invalid),
                Err(NumericError::Spelling)
            );
        }

        assert_eq!(
            FloatValue::F64(0x7fefffffffffffff).convert(FloatFormat::F32),
            Err(NumericError::Range)
        );
    }
    #[test]
    fn arithmetic_nan_zero_and_integer_boundary_are_exact() {
        let zero = FloatValue::F32(0);
        assert_eq!(
            zero.binary(zero, FloatOp::Divide),
            Ok(FloatValue::F32(0x7fc00000))
        );
        assert_eq!(
            FloatValue::F32(0x3f800000).binary(zero, FloatOp::Divide),
            Ok(FloatValue::F32(0x7f800000))
        );
        assert_eq!(
            FloatValue::F64(0x8000000000000000).to_integer(true, 64),
            Ok(IntegerValue::Signed(0))
        );
        assert_eq!(
            FloatValue::F64(0x43e0000000000000).to_integer(true, 64),
            Err(NumericError::Range)
        );
        assert_eq!(
            FloatValue::F64(0x43f0000000000000).to_integer(false, 64),
            Err(NumericError::Range)
        );
        assert_eq!(
            FloatValue::F64(0xbff8000000000000).to_integer(true, 32),
            Err(NumericError::Range)
        );
        assert_eq!(
            FloatValue::F64(0x7ff8000000000000).to_integer(false, 64),
            Err(NumericError::Range)
        );
        assert_eq!(FloatValue::F32(0x7fc00000).partial_compare(zero), Ok(None));
        assert_eq!(
            FloatValue::F32(0x7fc00000).compare(FloatValue::F32(0x7fc00000), CmpOp::Ne),
            Ok(true)
        );
        assert_eq!(
            FloatValue::F32(0x7fc00000).compare(zero, CmpOp::Ne),
            Ok(true)
        );
        assert_eq!(
            FloatValue::F32(0x7fc00000).compare(zero, CmpOp::Eq),
            Ok(false)
        );
        assert_eq!(
            FloatValue::F64(0x8000000000000000).compare(FloatValue::F64(0), CmpOp::Eq),
            Ok(true)
        );
        assert_eq!(
            FloatValue::F64(0x8000000000000000).compare(FloatValue::F64(0), CmpOp::Ne),
            Ok(false)
        );
    }

    #[test]
    fn shared_int_spec_all_ten_widths_and_full_i8_div_rem_oracle() {
        for fmt in IntFormat::ALL {
            let spec = fmt.spec(DEFAULT_TARGET_POINTER_BITS);
            let min = spec.min();
            let max = spec.max();
            let min_bits = spec.encode_checked(min).unwrap();
            let max_bits = spec.encode_checked(max).unwrap();
            let one_bits = spec.encode_checked(1).unwrap();
            let zero_bits = spec.encode_checked(0).unwrap();

            assert_eq!(spec.decode_twos_complement(min_bits), min);
            assert_eq!(spec.decode_twos_complement(max_bits), max);
            assert_eq!(spec.encode_checked(max + 1), None);
            assert_eq!(spec.encode_checked(min - 1), None);

            // Checked overflow / underflow vs wrapping.
            assert_eq!(
                eval_int_binary(spec, IntBinOp::Add, max_bits, one_bits),
                Err(IntTrap::Overflow)
            );
            assert_eq!(
                eval_int_binary(spec, IntBinOp::WrappingAdd, max_bits, one_bits),
                Ok(min_bits)
            );
            assert_eq!(
                eval_int_binary(spec, IntBinOp::Sub, min_bits, one_bits),
                Err(IntTrap::Overflow)
            );
            assert_eq!(
                eval_int_binary(spec, IntBinOp::WrappingSub, min_bits, one_bits),
                Ok(max_bits)
            );

            // Shifts: 0..N succeed, N and -1 fail.
            let n_minus_1 = spec.encode_checked(i128::from(spec.bits - 1)).unwrap();
            assert!(eval_int_binary(spec, IntBinOp::Shl, one_bits, n_minus_1).is_ok());
            assert!(eval_int_binary(spec, IntBinOp::Shr, max_bits, n_minus_1).is_ok());
            if let Some(n_bits) = spec.encode_checked(i128::from(spec.bits)) {
                assert_eq!(
                    eval_int_binary(spec, IntBinOp::Shl, one_bits, n_bits),
                    Err(IntTrap::Overflow)
                );
                assert_eq!(
                    eval_int_binary(spec, IntBinOp::Shr, one_bits, n_bits),
                    Err(IntTrap::Overflow)
                );
            }
            if spec.signed {
                let neg1_bits = spec.encode_checked(-1).unwrap();
                assert_eq!(
                    eval_int_unary(spec, IntUnOp::Neg, min_bits),
                    Err(IntTrap::Overflow)
                );
                assert_eq!(
                    eval_int_unary(spec, IntUnOp::WrappingNeg, min_bits),
                    Ok(min_bits)
                );
                assert_eq!(
                    eval_int_binary(spec, IntBinOp::Div, min_bits, neg1_bits),
                    Err(IntTrap::Overflow)
                );
                assert_eq!(
                    eval_int_binary(spec, IntBinOp::Rem, min_bits, neg1_bits),
                    Ok(zero_bits)
                );
                assert_eq!(
                    eval_int_binary(spec, IntBinOp::Shl, one_bits, neg1_bits),
                    Err(IntTrap::Overflow)
                );
                assert_eq!(
                    eval_int_binary(spec, IntBinOp::Shr, one_bits, neg1_bits),
                    Err(IntTrap::Overflow)
                );
            }
            assert_eq!(
                eval_int_binary(spec, IntBinOp::Div, one_bits, zero_bits),
                Err(IntTrap::DivideByZero)
            );
            assert_eq!(
                eval_int_binary(spec, IntBinOp::Rem, one_bits, zero_bits),
                Err(IntTrap::DivideByZero)
            );
        }

        // Full i8 signed div/rem domain (-128..=127 x -128..=127) vs independent math oracle.
        let i8_spec = IntFormat::I8.spec(DEFAULT_TARGET_POINTER_BITS);
        for a in -128_i128..=127 {
            for b in -128_i128..=127 {
                let ab = (a as u8) as u128;
                let bb = (b as u8) as u128;
                let got_div = eval_int_binary(i8_spec, IntBinOp::Div, ab, bb);
                let got_rem = eval_int_binary(i8_spec, IntBinOp::Rem, ab, bb);
                if b == 0 {
                    assert_eq!(got_div, Err(IntTrap::DivideByZero));
                    assert_eq!(got_rem, Err(IntTrap::DivideByZero));
                } else {
                    // Independent truncating-toward-zero mathematical oracle.
                    let q_mag = a.unsigned_abs() / b.unsigned_abs();
                    let r_mag = a.unsigned_abs() % b.unsigned_abs();
                    let q_math = if (a < 0) ^ (b < 0) {
                        -(q_mag as i128)
                    } else {
                        q_mag as i128
                    };
                    let r_math = if a < 0 {
                        -(r_mag as i128)
                    } else {
                        r_mag as i128
                    };
                    assert_eq!(q_math * b + r_math, a);
                    if !(-128..=127).contains(&q_math) {
                        assert_eq!(got_div, Err(IntTrap::Overflow));
                    } else {
                        let bits = got_div.expect("in-range quotient");
                        assert_eq!(i8_spec.decode_twos_complement(bits), q_math);
                    }
                    let rem_bits = got_rem.expect("remainder never overflows for b != 0");
                    assert_eq!(i8_spec.decode_twos_complement(rem_bits), r_math);
                }
            }
        }
    }
}
