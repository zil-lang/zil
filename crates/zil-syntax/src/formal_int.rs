//! Exact arbitrary-precision signed integer (`FormalInt`) for ZIL formal
//! specifications, Typed Logic IR, SMT-LIB emission, and Lean 4 export.
//!
//! Pure Rust implementation (zero external crates) with canonical little-endian
//! base-2^32 limbs so `PartialEq`, `Eq`, `Hash`, `PartialOrd`, and `Ord` are
//! exact across arbitrary widths (`u64::MAX`, `i64::MIN`, `i128`, `u128`, and
//! arbitrarily large mathematical integers).

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fmt;

/// Exact arbitrary-precision signed integer.
///
/// Representation invariant:
/// - `limbs` are stored in little-endian base-`2^32` order with no trailing zero limbs.
/// - Zero is canonically represented as `negative = false`, `limbs = []`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FormalInt {
    negative: bool,
    limbs: Vec<u32>,
}

impl FormalInt {
    /// Returns exact `0`.
    pub const fn zero() -> Self {
        Self {
            negative: false,
            limbs: Vec::new(),
        }
    }

    /// Returns exact `1`.
    pub fn one() -> Self {
        Self {
            negative: false,
            limbs: vec![1],
        }
    }

    fn normalize(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        if self.limbs.is_empty() {
            self.negative = false;
        }
    }

    fn from_unsigned_mag(negative: bool, mut v: u128) -> Self {
        let mut limbs = Vec::new();
        while v != 0 {
            limbs.push((v & 0xFFFF_FFFF) as u32);
            v >>= 32;
        }
        let mut out = Self { negative, limbs };
        out.normalize();
        out
    }

    pub fn from_i64(v: i64) -> Self {
        Self::from_unsigned_mag(v < 0, u128::from(v.unsigned_abs()))
    }

    pub fn from_u64(v: u64) -> Self {
        Self::from_unsigned_mag(false, u128::from(v))
    }

    pub fn from_signed_wide(v: i128) -> Self {
        Self::from_unsigned_mag(v < 0, v.unsigned_abs())
    }

    pub fn from_unsigned_wide(v: u128) -> Self {
        Self::from_unsigned_mag(false, v)
    }

    /// Returns exact `2^bits`.
    pub fn pow2(bits: u32) -> Self {
        let word = (bits / 32) as usize;
        let bit = bits % 32;
        let mut limbs = vec![0u32; word + 1];
        limbs[word] = 1u32 << bit;
        Self {
            negative: false,
            limbs,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    pub fn is_negative(&self) -> bool {
        self.negative && !self.limbs.is_empty()
    }

    pub fn is_positive(&self) -> bool {
        !self.negative && !self.limbs.is_empty()
    }

    pub fn negate(&self) -> Self {
        if self.is_zero() {
            Self::zero()
        } else {
            Self {
                negative: !self.negative,
                limbs: self.limbs.clone(),
            }
        }
    }

    pub fn abs(&self) -> Self {
        Self {
            negative: false,
            limbs: self.limbs.clone(),
        }
    }

    /// Returns the canonical little-endian base-`2^32` magnitude limbs.
    pub fn magnitude_limbs(&self) -> &[u32] {
        &self.limbs
    }

    /// Parses a signed decimal string with optional leading `+`/`-` and `_` separators.
    pub fn from_decimal_str(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("empty integer literal".to_owned());
        }
        let (negative, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };
        let mut out = Self::from_radix_str(rest, 10)?;
        if negative && !out.is_zero() {
            out.negative = true;
        }
        Ok(out)
    }

    /// Parses an unsigned integer in `radix` (2, 8, 10, or 16) with optional `_` separators.
    /// Rejects empty digit sequences or any invalid character.
    pub fn from_radix_str(raw: &str, radix: u32) -> Result<Self, String> {
        if !matches!(radix, 2 | 8 | 10 | 16) {
            return Err(format!("unsupported radix {radix}"));
        }
        let mut acc = Self::zero();
        let mut digit_count = 0usize;
        for ch in raw.chars() {
            if ch == '_' {
                continue;
            }
            let Some(d) = ch.to_digit(radix) else {
                return Err(format!(
                    "invalid base-{radix} digit `{ch}` in integer literal `{raw}`"
                ));
            };
            acc.mul_add_u32(radix, d);
            digit_count += 1;
        }
        if digit_count == 0 {
            return Err(format!(
                "expected at least one base-{radix} digit in integer literal `{raw}`"
            ));
        }
        acc.normalize();
        Ok(acc)
    }

    /// Parses a ZIL formal integer literal supporting optional leading `-`,
    /// `0x`/`0X`, `0b`/`0B`, `0o`/`0O`, and decimal digits with `_` separators.
    /// Rejects malformed literals and unknown suffixes (fail-closed).
    pub fn parse_literal(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("empty integer literal".to_owned());
        }
        let (negative, body) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else {
            (false, s)
        };
        if body.is_empty() {
            return Err(format!("malformed integer literal `{raw}`"));
        }
        let mut val = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
        {
            Self::from_radix_str(hex, 16)?
        } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
            Self::from_radix_str(bin, 2)?
        } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            Self::from_radix_str(oct, 8)?
        } else {
            Self::from_radix_str(body, 10)?
        };
        if negative && !val.is_zero() {
            val.negative = true;
        }
        Ok(val)
    }

    fn mul_add_u32(&mut self, mul: u32, add: u32) {
        let m = u64::from(mul);
        let mut carry = u64::from(add);
        for limb in &mut self.limbs {
            let prod = u64::from(*limb) * m + carry;
            *limb = (prod & 0xFFFF_FFFF) as u32;
            carry = prod >> 32;
        }
        while carry != 0 {
            self.limbs.push((carry & 0xFFFF_FFFF) as u32);
            carry >>= 32;
        }
    }

    fn div_rem_u32_mag(limbs: &[u32], divisor: u32) -> (Vec<u32>, u32) {
        debug_assert!(divisor > 0);
        let d = u64::from(divisor);
        let mut q = vec![0u32; limbs.len()];
        let mut rem = 0u64;
        for i in (0..limbs.len()).rev() {
            let cur = (rem << 32) | u64::from(limbs[i]);
            q[i] = (cur / d) as u32;
            rem = cur % d;
        }
        while q.last() == Some(&0) {
            q.pop();
        }
        (q, rem as u32)
    }

    fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
        match a.len().cmp(&b.len()) {
            Ordering::Equal => {
                for i in (0..a.len()).rev() {
                    match a[i].cmp(&b[i]) {
                        Ordering::Equal => continue,
                        ord => return ord,
                    }
                }
                Ordering::Equal
            }
            ord => ord,
        }
    }

    fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
        let len = a.len().max(b.len());
        let mut out = Vec::with_capacity(len + 1);
        let mut carry = 0u64;
        for i in 0..len {
            let av = u64::from(*a.get(i).unwrap_or(&0));
            let bv = u64::from(*b.get(i).unwrap_or(&0));
            let sum = av + bv + carry;
            out.push((sum & 0xFFFF_FFFF) as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        out
    }

    /// Computes `a - b` assuming `a >= b`.
    fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
        let mut out = Vec::with_capacity(a.len());
        let mut borrow = 0i64;
        for (i, &limb) in a.iter().enumerate() {
            let av = i64::from(limb);
            let bv = i64::from(*b.get(i).unwrap_or(&0));
            let mut diff = av - bv - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(diff as u32);
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        out
    }

    pub fn add(&self, rhs: &Self) -> Self {
        if self.negative == rhs.negative {
            let mut out = Self {
                negative: self.negative,
                limbs: Self::add_mag(&self.limbs, &rhs.limbs),
            };
            out.normalize();
            out
        } else {
            match Self::cmp_mag(&self.limbs, &rhs.limbs) {
                Ordering::Equal => Self::zero(),
                Ordering::Greater => {
                    let mut out = Self {
                        negative: self.negative,
                        limbs: Self::sub_mag(&self.limbs, &rhs.limbs),
                    };
                    out.normalize();
                    out
                }
                Ordering::Less => {
                    let mut out = Self {
                        negative: rhs.negative,
                        limbs: Self::sub_mag(&rhs.limbs, &self.limbs),
                    };
                    out.normalize();
                    out
                }
            }
        }
    }

    pub fn sub(&self, rhs: &Self) -> Self {
        self.add(&rhs.negate())
    }

    pub fn mul(&self, rhs: &Self) -> Self {
        if self.is_zero() || rhs.is_zero() {
            return Self::zero();
        }
        let mut out = vec![0u32; self.limbs.len() + rhs.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in rhs.limbs.iter().enumerate() {
                let prod = u64::from(a) * u64::from(b) + u64::from(out[i + j]) + carry;
                out[i + j] = (prod & 0xFFFF_FFFF) as u32;
                carry = prod >> 32;
            }
            if carry != 0 {
                out[i + rhs.limbs.len()] = (u64::from(out[i + rhs.limbs.len()]) + carry) as u32;
            }
        }
        let mut res = Self {
            negative: self.negative != rhs.negative,
            limbs: out,
        };
        res.normalize();
        res
    }

    pub fn in_range(&self, min: &Self, max: &Self) -> bool {
        self >= min && self <= max
    }

    pub fn to_unsigned_wide(&self) -> Option<u128> {
        if self.negative || self.limbs.len() > 4 {
            return None;
        }
        let mut acc = 0u128;
        for (i, &limb) in self.limbs.iter().enumerate() {
            acc |= u128::from(limb) << (32 * i);
        }
        Some(acc)
    }

    pub fn to_signed_wide(&self) -> Option<i128> {
        if self.limbs.len() > 4 {
            return None;
        }
        let mut mag = 0u128;
        for (i, &limb) in self.limbs.iter().enumerate() {
            mag |= u128::from(limb) << (32 * i);
        }
        if self.negative {
            if mag == (1u128 << 127) {
                Some(i128::MIN)
            } else if mag < (1u128 << 127) {
                Some(-(mag as i128))
            } else {
                None
            }
        } else if mag <= i128::MAX as u128 {
            Some(mag as i128)
        } else {
            None
        }
    }

    pub fn to_u64(&self) -> Option<u64> {
        self.to_unsigned_wide().and_then(|v| u64::try_from(v).ok())
    }

    pub fn to_i64(&self) -> Option<i64> {
        self.to_signed_wide().and_then(|v| i64::try_from(v).ok())
    }

    /// Formats the unsigned magnitude in canonical base 10.
    pub fn magnitude_decimal(&self) -> String {
        if self.limbs.is_empty() {
            return "0".to_owned();
        }
        let mut cur = self.limbs.clone();
        let mut chunks: Vec<u32> = Vec::new();
        while !cur.is_empty() {
            let (q, r) = Self::div_rem_u32_mag(&cur, 1_000_000_000);
            chunks.push(r);
            cur = q;
        }
        let mut out = String::new();
        if let Some(&top) = chunks.last() {
            use std::fmt::Write;
            let _ = write!(&mut out, "{top}");
            for &chunk in chunks[..chunks.len() - 1].iter().rev() {
                let _ = write!(&mut out, "{chunk:09}");
            }
        }
        out
    }

    /// Emits exact SMT-LIB2 integer syntax (`N` or `(- N)`).
    pub fn to_smt_str(&self) -> String {
        if self.is_negative() {
            format!("(- {})", self.magnitude_decimal())
        } else {
            self.magnitude_decimal()
        }
    }

    /// Emits exact Lean 4 `Int` syntax (`N` or `(-N : Int)`).
    pub fn to_lean_str(&self) -> String {
        if self.is_negative() {
            format!("(-{} : Int)", self.magnitude_decimal())
        } else {
            self.magnitude_decimal()
        }
    }
}

impl Ord for FormalInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_negative(), other.is_negative()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => Self::cmp_mag(&self.limbs, &other.limbs),
            (true, true) => Self::cmp_mag(&other.limbs, &self.limbs),
        }
    }
}

impl PartialOrd for FormalInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for FormalInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_negative() {
            write!(f, "-{}", self.magnitude_decimal())
        } else {
            f.write_str(&self.magnitude_decimal())
        }
    }
}

impl From<i32> for FormalInt {
    fn from(v: i32) -> Self {
        Self::from_i64(i64::from(v))
    }
}

impl From<u32> for FormalInt {
    fn from(v: u32) -> Self {
        Self::from_u64(u64::from(v))
    }
}

impl From<i64> for FormalInt {
    fn from(v: i64) -> Self {
        Self::from_i64(v)
    }
}

impl From<u64> for FormalInt {
    fn from(v: u64) -> Self {
        Self::from_u64(v)
    }
}

impl From<i128> for FormalInt {
    fn from(v: i128) -> Self {
        Self::from_signed_wide(v)
    }
}

impl From<u128> for FormalInt {
    fn from(v: u128) -> Self {
        Self::from_unsigned_wide(v)
    }
}

impl From<usize> for FormalInt {
    fn from(v: usize) -> Self {
        Self::from_unsigned_wide(v as u128)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_u64_max_i64_min_wide_and_bases() {
        let u64_max = FormalInt::parse_literal("18446744073709551615").unwrap();
        assert_eq!(u64_max.to_u64(), Some(u64::MAX));
        assert_eq!(u64_max.to_i64(), None);
        assert_eq!(u64_max.to_string(), "18446744073709551615");
        assert_eq!(u64_max.to_smt_str(), "18446744073709551615");

        let i64_min = FormalInt::parse_literal("-9223372036854775808").unwrap();
        assert_eq!(i64_min.to_i64(), Some(i64::MIN));
        assert_eq!(i64_min.to_string(), "-9223372036854775808");
        assert_eq!(i64_min.to_smt_str(), "(- 9223372036854775808)");
        assert_eq!(i64_min.to_lean_str(), "(-9223372036854775808 : Int)");

        let huge = FormalInt::parse_literal("340282366920938463463374607431768211455").unwrap();
        assert_eq!(huge.to_unsigned_wide(), Some(u128::MAX));
        let bigger = huge.add(&FormalInt::one());
        assert_eq!(bigger.to_unsigned_wide(), None);
        assert_eq!(
            bigger.to_string(),
            "340282366920938463463374607431768211456"
        );
        assert_eq!(bigger, FormalInt::pow2(128));

        let hex = FormalInt::parse_literal("0xFFFF_FFFF_FFFF_FFFF").unwrap();
        assert_eq!(hex, u64_max);
        let bin = FormalInt::parse_literal("0b1010_0101").unwrap();
        assert_eq!(bin, FormalInt::from_u64(0b1010_0101));
        let oct = FormalInt::parse_literal("0o777").unwrap();
        assert_eq!(oct, FormalInt::from_u64(0o777));

        assert!(FormalInt::parse_literal("0x").is_err());
        assert!(FormalInt::parse_literal("0x_").is_err());
        assert!(FormalInt::parse_literal("0b102").is_err());
        assert!(FormalInt::parse_literal("0o78").is_err());
        assert!(FormalInt::parse_literal("123u99").is_err());
        assert!(FormalInt::parse_literal("123abc").is_err());
    }

    #[test]
    fn exact_ordering_and_arithmetic() {
        let a = FormalInt::from_signed_wide(i128::MIN);
        let b = FormalInt::from_i64(-1);
        let z = FormalInt::zero();
        let c = FormalInt::from_u64(u64::MAX);
        assert!(a < b && b < z && z < c);
        assert_eq!(FormalInt::zero().negate(), FormalInt::zero());
        assert_eq!(
            FormalInt::from_u64(u64::MAX)
                .mul(&FormalInt::from_u64(2))
                .sub(&FormalInt::from_u64(u64::MAX)),
            FormalInt::from_u64(u64::MAX)
        );
    }
}
