//! Numeric literal spelling. The parser keeps the original text; the value
//! and the suffix type are decided here, once.

use crate::thir::FloatLit;
use zil_base::numeric::{FloatFormat, FloatValue, NumericError};
use zil_ir::body::{FloatTy, IntTy};

const INT_SUFFIXES: [(&str, IntTy); 10] = [
    ("isize", IntTy::Isize),
    ("usize", IntTy::Usize),
    ("i8", IntTy::I8),
    ("i16", IntTy::I16),
    ("i32", IntTy::I32),
    ("i64", IntTy::I64),
    ("u8", IntTy::U8),
    ("u16", IntTy::U16),
    ("u32", IntTy::U32),
    ("u64", IntTy::U64),
];

/// Magnitude and optional suffix of an integer literal.
pub fn parse_int(text: &str) -> Option<(u128, Option<IntTy>)> {
    let (digits, suffix) = INT_SUFFIXES
        .iter()
        .find_map(|(s, t)| text.strip_suffix(s).map(|d| (d, Some(*t))))
        .unwrap_or((text, None));
    let (radix, body) = if let Some(rest) = digits.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = digits.strip_prefix("0b") {
        (2, rest)
    } else if let Some(rest) = digits.strip_prefix("0o") {
        (8, rest)
    } else {
        (10, digits)
    };
    let cleaned: String = body.chars().filter(|c| *c != '_').collect();
    if cleaned.is_empty() {
        return None;
    }
    u128::from_str_radix(&cleaned, radix)
        .ok()
        .map(|v| (v, suffix))
}

/// Directly single-rounded `f32`/`f64` values and optional suffix of a float literal.
///
/// Uses `zil_base::numeric::FloatValue::from_decimal` for each target format so
/// `f32` literals never suffer decimal -> `f64` -> `f32` double-rounding.
pub fn parse_float(text: &str) -> Option<(FloatLit, Option<FloatTy>)> {
    if text.starts_with("@bits:") {
        return match FloatValue::from_generated_spelling(text).ok()? {
            FloatValue::F32(bits) => Some((
                FloatLit {
                    f64_bits: None,
                    f32_bits: Some(bits),
                },
                Some(FloatTy::F32),
            )),
            FloatValue::F64(bits) => Some((
                FloatLit {
                    f64_bits: Some(bits),
                    f32_bits: None,
                },
                Some(FloatTy::F64),
            )),
        };
    }
    let (digits, suffix) = if let Some(d) = text.strip_suffix("f32") {
        (d, Some(FloatTy::F32))
    } else if let Some(d) = text.strip_suffix("f64") {
        (d, Some(FloatTy::F64))
    } else {
        (text, None)
    };
    let f64_bits = match FloatValue::from_decimal(digits, FloatFormat::F64) {
        Ok(FloatValue::F64(bits)) => Some(bits),
        Ok(FloatValue::F32(_)) => unreachable!(),
        Err(NumericError::Range) => None,
        Err(NumericError::Spelling | NumericError::Type) => return None,
    };
    let f32_bits = match FloatValue::from_decimal(digits, FloatFormat::F32) {
        Ok(FloatValue::F32(bits)) => Some(bits),
        Ok(FloatValue::F64(_)) => unreachable!(),
        Err(NumericError::Range) => None,
        Err(NumericError::Spelling | NumericError::Type) => return None,
    };
    if f64_bits.is_none() && f32_bits.is_none() {
        return None;
    }
    Some((FloatLit { f64_bits, f32_bits }, suffix))
}

/// Whether the mathematical value `v` is representable in `ty`.
pub fn int_fits(v: i128, ty: IntTy, pointer_bits: u32) -> bool {
    ty.spec(pointer_bits).contains(v)
}

/// Two's complement bits of `v` truncated to the width of `ty`.
pub fn int_bits(v: i128, ty: IntTy, pointer_bits: u32) -> u128 {
    ty.spec(pointer_bits).encode_wrapping(v)
}

/// Unicode scalar value of a character literal (`'a'`, `'\n'`, `'\u{1F600}'`).
pub fn parse_char(text: &str) -> Option<u32> {
    let inner = text.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut chars = inner.chars();
    let ch = match chars.next()? {
        '\\' => match chars.next()? {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            '\\' => '\\',
            '\'' => '\'',
            '"' => '"',
            'u' => {
                if chars.next() != Some('{') {
                    return None;
                }
                let rest: String = chars.collect();
                let hex = rest.strip_suffix('}')?;
                if hex.is_empty() || hex.len() > 6 {
                    return None;
                }
                let scalar = u32::from_str_radix(hex, 16).ok()?;
                return char::from_u32(scalar).map(|c| c as u32);
            }
            _ => return None,
        },
        c => c,
    };
    if chars.next().is_some() {
        return None;
    }
    Some(ch as u32)
}

pub fn parse_byte_char(text: &str) -> Option<u8> {
    let inner = text.strip_prefix("b'")?.strip_suffix('\'')?;
    let mut chars = inner.chars();
    let byte = match chars.next()? {
        '\\' => match chars.next()? {
            'n' => b'\n',
            'r' => b'\r',
            't' => b'\t',
            '0' => 0,
            '\\' => b'\\',
            '\'' => b'\'',
            '"' => b'"',
            'x' => {
                let d1 = chars.next()?;
                let d2 = chars.next()?;
                if !d1.is_ascii_hexdigit() || !d2.is_ascii_hexdigit() {
                    return None;
                }
                let mut hex = [0u8; 2];
                hex[0] = d1 as u8;
                hex[1] = d2 as u8;
                let s = std::str::from_utf8(&hex).ok()?;
                u8::from_str_radix(s, 16).ok()?
            }
            _ => return None,
        },
        c if c.is_ascii() => c as u8,
        _ => return None,
    };
    if chars.next().is_some() {
        return None;
    }
    Some(byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_spellings() {
        assert_eq!(parse_int("42"), Some((42, None)));
        assert_eq!(parse_int("127i8"), Some((127, Some(IntTy::I8))));
        assert_eq!(
            parse_int("0xaaaaaaaau32"),
            Some((0xaaaa_aaaa, Some(IntTy::U32)))
        );
        assert_eq!(parse_int("1_000usize"), Some((1000, Some(IntTy::Usize))));
        assert_eq!(parse_int("0x"), None);
    }

    #[test]
    fn ranges() {
        assert!(int_fits(-128, IntTy::I8, 64));
        assert!(!int_fits(128, IntTy::I8, 64));
        assert!(int_fits(4_294_967_295, IntTy::U32, 64));
        assert!(!int_fits(-1, IntTy::U32, 64));
        assert!(int_fits(-9_223_372_036_854_775_808, IntTy::Isize, 64));
        assert_eq!(int_bits(-1, IntTy::I8, 64), 0xff);
    }

    #[test]
    fn floats() {
        let (fl, suf) = parse_float("4294967295.0").expect("valid f64/f32");
        assert_eq!(suf, None);
        assert_eq!(fl.f64_bits, Some(4_294_967_295.0_f64.to_bits()));
        assert_eq!(fl.f32_bits, Some(0x4f80_0000));

        let (fl, suf) = parse_float("1.5f32").expect("valid f32");
        assert_eq!(suf, Some(FloatTy::F32));
        assert_eq!(fl.f32_bits, Some(1.5_f32.to_bits()));

        // Double-rounding witness:
        // Exact midpoint between 0x3f800001 (1 + 2^-23) and 0x3f800002 (1 + 2^-22) is
        // 1.000000178813934326171875. The decimal below is strictly less than that
        // midpoint, so single-rounded f32 MUST be 0x3f800001, whereas parsing to f64
        // first rounds up to the exact midpoint and ties-to-even double-rounds to 0x3f800002.
        let text = "1.000000178813934326f32";
        let (fl, suf) = parse_float(text).expect("valid f32 midpoint neighbor");
        assert_eq!(suf, Some(FloatTy::F32));
        assert_eq!(fl.f32_bits, Some(0x3f80_0001));
        assert_eq!(
            (f64::from_bits(fl.f64_bits.unwrap()) as f32).to_bits(),
            0x3f80_0002,
            "confirm witness actually triggers f64->f32 double-rounding"
        );
        // Negation flips only the sign bit (symmetric rounding).
        assert_eq!(fl.negate().f32_bits, Some(0xbf80_0001));

        // Fits f64, overflows f32.
        let (big, suf) = parse_float("1e40").expect("fits f64");
        assert_eq!(suf, None);
        assert!(big.f64_bits.is_some());
        assert_eq!(big.f32_bits, None);

        // Overflows f64 as well.
        assert_eq!(parse_float("1e400"), None);
    }

    #[test]
    fn chars() {
        assert_eq!(parse_char("'a'"), Some(b'a' as u32));
        assert_eq!(parse_char("'\\n'"), Some(b'\n' as u32));
        assert_eq!(parse_char("'\\t'"), Some(b'\t' as u32));
        assert_eq!(parse_char("'\\0'"), Some(0));
        assert_eq!(parse_char("'\\\\'"), Some(b'\\' as u32));
        assert_eq!(parse_char("'\\''"), Some(b'\'' as u32));
        assert_eq!(parse_char("'\\u{1F600}'"), Some(0x1F600));
        assert_eq!(parse_char("''"), None);
        assert_eq!(parse_char("'ab'"), None);
    }
}
