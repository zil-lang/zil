//! Closed, valid-by-construction compilation targets, layout descriptors, and
//! Wasm32 ABI / feature contracts.
//!
//! `TargetProfile` remains the untrusted/compatible external request shape;
//! compiler stages resolve it once into [`ResolvedTarget`] and consume the
//! derived [`TargetLayout`] and capability flags rather than matching triple
//! strings on hot paths.

use crate::{Endian, Fingerprint, RULE_VERSION, TargetProfile};
use std::fmt;

/// Version of ZIL's target-parameterized type layout rules recorded in Wire v9.
pub const LAYOUT_RULE_VERSION: u32 = 1;

/// Restricted pointer width supported by ZIL targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
pub enum PointerWidth {
    Bits32 = 32,
    Bits64 = 64,
}

impl PointerWidth {
    pub const fn from_u16(bits: u16) -> Option<Self> {
        match bits {
            32 => Some(Self::Bits32),
            64 => Some(Self::Bits64),
            _ => None,
        }
    }

    pub const fn from_u32(bits: u32) -> Option<Self> {
        match bits {
            32 => Some(Self::Bits32),
            64 => Some(Self::Bits64),
            _ => None,
        }
    }

    pub const fn bits(self) -> u32 {
        match self {
            Self::Bits32 => 32,
            Self::Bits64 => 64,
        }
    }

    pub const fn bits_u16(self) -> u16 {
        match self {
            Self::Bits32 => 32,
            Self::Bits64 => 64,
        }
    }

    pub const fn bytes(self) -> u32 {
        match self {
            Self::Bits32 => 4,
            Self::Bits64 => 8,
        }
    }

    pub const fn bytes_u64(self) -> u64 {
        self.bytes() as u64
    }

    pub const fn llvm_int_ty(self) -> &'static str {
        match self {
            Self::Bits32 => "i32",
            Self::Bits64 => "i64",
        }
    }
}

/// Compact `Copy` layout descriptor derived from a [`ResolvedTarget`].
///
/// Explicitly separates pointer bit-width, pointer ABI alignment, address-index
/// width, and `i64` alignment (following Rust's `PointerSpec` / `TargetDataLayout`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetLayout {
    pub pointer_width: PointerWidth,
    pub pointer_abi_align: u32,
    pub index_bits: u32,
    pub i64_align: u32,
    pub endian: Endian,
    pub layout_rule_version: u32,
}

impl TargetLayout {
    pub const X64_LITTLE: Self = Self {
        pointer_width: PointerWidth::Bits64,
        pointer_abi_align: 8,
        index_bits: 64,
        i64_align: 8,
        endian: Endian::Little,
        layout_rule_version: LAYOUT_RULE_VERSION,
    };

    pub const WASM32_LITTLE: Self = Self {
        pointer_width: PointerWidth::Bits32,
        pointer_abi_align: 4,
        index_bits: 32,
        i64_align: 8,
        endian: Endian::Little,
        layout_rule_version: LAYOUT_RULE_VERSION,
    };

    pub const fn pointer_bits(self) -> u32 {
        self.pointer_width.bits()
    }

    pub const fn pointer_bytes(self) -> u32 {
        self.pointer_width.bytes()
    }

    pub const fn pointer_bytes_u64(self) -> u64 {
        self.pointer_width.bytes_u64()
    }

    pub const fn pointer_abi_align_u64(self) -> u64 {
        self.pointer_abi_align as u64
    }

    pub const fn ptr_int_llvm_ty(self) -> &'static str {
        self.pointer_width.llvm_int_ty()
    }

    /// ZIL `[T]^`/`[T]~` layout is `{ ptr, i64 }` on all targets (`_zil_design.md §4.3`).
    pub const fn slice_size_align(self) -> (u64, u64) {
        let ptr_sz = self.pointer_bytes_u64();
        let align = if self.pointer_abi_align_u64() > self.i64_align as u64 {
            self.pointer_abi_align_u64()
        } else {
            self.i64_align as u64
        };
        let len_off = (ptr_sz + (self.i64_align as u64 - 1)) & !(self.i64_align as u64 - 1);
        let raw_end = len_off + 8;
        let size = (raw_end + (align - 1)) & !(align - 1);
        (size, align)
    }

    /// ZIL `Vec<T>` layout is `{ ptr, i64, i64 }` on all targets (`_zil_design.md §4.4`).
    pub const fn vec_size_align(self) -> (u64, u64) {
        let (slice_sz, align) = self.slice_size_align();
        let raw_end = slice_sz + 8;
        let size = (raw_end + (align - 1)) & !(align - 1);
        (size, align)
    }

    /// Byte offset of the `len: i64` field in `{ ptr, i64 }` / `{ ptr, i64, i64 }`.
    pub const fn slice_len_offset(self) -> u64 {
        let ptr_sz = self.pointer_bytes_u64();
        (ptr_sz + (self.i64_align as u64 - 1)) & !(self.i64_align as u64 - 1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TargetArch {
    X86_64,
    Wasm32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TargetOs {
    Linux,
    Windows,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectFormat {
    Elf64X86_64,
    CoffX86_64,
    Wasm32,
}

impl ObjectFormat {
    pub const fn obj_ext(self) -> &'static str {
        match self {
            Self::CoffX86_64 => "obj",
            Self::Elf64X86_64 | Self::Wasm32 => "o",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrapStrategy {
    AbortCall,
    LlvmTrap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuntimeProfile {
    Hosted,
    Freestanding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelocModel {
    Pic,
    Static,
}

impl RelocModel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pic => "PIC",
            Self::Static => "Static",
        }
    }
}

/// Single authoritative feature profile for `wasm32-unknown-unknown`.
///
/// Shared by Clang flag generation, LLVM API `TargetMachine` creation,
/// `wasmparser::WasmFeatures`, and JSON build receipts.
pub struct WasmFeatureProfile;

impl WasmFeatureProfile {
    pub const CPU: &'static str = "mvp";
    pub const LLVM_FEATURES: &'static str =
        "+mutable-globals,+sign-ext,+nontrapping-fptoint,+bulk-memory";
    pub const CLANG_FLAGS: &'static [&'static str] = &[
        "-mcpu=mvp",
        "-mmutable-globals",
        "-msign-ext",
        "-mnontrapping-fptoint",
        "-mbulk-memory",
    ];
    pub const FEATURE_NAMES: &'static [&'static str] = &[
        "mutable-globals",
        "sign-ext",
        "nontrapping-fptoint",
        "bulk-memory",
    ];
}

/// Frozen ABI contracts for Wasm32 entry wrappers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WasmAbiKind {
    /// 0..=4 `i32` parameters -> `i32`. Exports `zil_entry`, `memory`.
    ScalarV1 { param_count: u8 },
    /// Single `[u8]^` parameter -> `bool`. Exports `zil_entry`, `zil_input_ptr`,
    /// `zil_input_cap`, `memory`.
    BytesV1,
}

impl WasmAbiKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::ScalarV1 { .. } => "scalar-v1",
            Self::BytesV1 => "bytes-v1",
        }
    }

    pub const fn expected_exports(self) -> &'static [&'static str] {
        match self {
            Self::ScalarV1 { .. } => &["memory", "zil_entry"],
            Self::BytesV1 => &["memory", "zil_entry", "zil_input_cap", "zil_input_ptr"],
        }
    }

    pub const fn exported_functions(self) -> &'static [&'static str] {
        match self {
            Self::ScalarV1 { .. } => &["zil_entry"],
            Self::BytesV1 => &["zil_entry", "zil_input_cap", "zil_input_ptr"],
        }
    }

    pub const fn has_input_window(self) -> bool {
        matches!(self, Self::BytesV1)
    }
}

/// Link-time linear memory configuration for `wasm32-unknown-unknown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WasmLinkConfig {
    pub stack_size: u32,
    pub input_window_cap: u32,
    pub input_window_align: u32,
}

impl WasmLinkConfig {
    pub const DEFAULT_STACK_SIZE: u32 = 131_072; // 128 KiB
    pub const DEFAULT_INPUT_WINDOW_CAP: u32 = 65_536; // 64 KiB
    pub const INPUT_WINDOW_ALIGN: u32 = 16;
    pub const PAGE_BYTES: u32 = 65_536;
}

impl Default for WasmLinkConfig {
    fn default() -> Self {
        Self {
            stack_size: Self::DEFAULT_STACK_SIZE,
            input_window_cap: Self::DEFAULT_INPUT_WINDOW_CAP,
            input_window_align: Self::INPUT_WINDOW_ALIGN,
        }
    }
}

/// Validation failure when resolving an external [`TargetProfile`] or CLI target string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetError {
    pub message: String,
    pub unsupported: bool,
}

impl TargetError {
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            unsupported: true,
        }
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            unsupported: false,
        }
    }
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Closed, valid-by-construction compilation target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
pub enum ResolvedTarget {
    LinuxX64 = 1,
    WindowsX64 = 2,
    Wasm32Unknown = 3,
}

impl ResolvedTarget {
    pub const fn wire_id(self) -> u16 {
        self as u16
    }

    pub const fn from_wire_id(id: u16) -> Option<Self> {
        match id {
            1 => Some(Self::LinuxX64),
            2 => Some(Self::WindowsX64),
            3 => Some(Self::Wasm32Unknown),
            _ => None,
        }
    }

    pub const fn canonical_id(self) -> &'static str {
        match self {
            Self::LinuxX64 => "linux-x86_64",
            Self::WindowsX64 => "win64",
            Self::Wasm32Unknown => "wasm32-unknown-unknown",
        }
    }

    pub const fn triple(self) -> &'static str {
        match self {
            Self::LinuxX64 => "x86_64-unknown-linux-gnu",
            Self::WindowsX64 => "x86_64-pc-windows-msvc",
            Self::Wasm32Unknown => "wasm32-unknown-unknown",
        }
    }

    pub const fn arch(self) -> TargetArch {
        match self {
            Self::LinuxX64 | Self::WindowsX64 => TargetArch::X86_64,
            Self::Wasm32Unknown => TargetArch::Wasm32,
        }
    }

    pub const fn os(self) -> TargetOs {
        match self {
            Self::LinuxX64 => TargetOs::Linux,
            Self::WindowsX64 => TargetOs::Windows,
            Self::Wasm32Unknown => TargetOs::Unknown,
        }
    }

    pub const fn layout(self) -> TargetLayout {
        match self {
            Self::LinuxX64 | Self::WindowsX64 => TargetLayout::X64_LITTLE,
            Self::Wasm32Unknown => TargetLayout::WASM32_LITTLE,
        }
    }

    pub const fn pointer_width(self) -> PointerWidth {
        self.layout().pointer_width
    }

    pub const fn object_format(self) -> ObjectFormat {
        match self {
            Self::LinuxX64 => ObjectFormat::Elf64X86_64,
            Self::WindowsX64 => ObjectFormat::CoffX86_64,
            Self::Wasm32Unknown => ObjectFormat::Wasm32,
        }
    }

    pub const fn trap_strategy(self) -> TrapStrategy {
        match self {
            Self::LinuxX64 | Self::WindowsX64 => TrapStrategy::AbortCall,
            Self::Wasm32Unknown => TrapStrategy::LlvmTrap,
        }
    }

    pub const fn runtime_profile(self) -> RuntimeProfile {
        match self {
            Self::LinuxX64 | Self::WindowsX64 => RuntimeProfile::Hosted,
            Self::Wasm32Unknown => RuntimeProfile::Freestanding,
        }
    }

    pub const fn is_windows(self) -> bool {
        matches!(self, Self::WindowsX64)
    }

    pub const fn is_wasm32(self) -> bool {
        matches!(self, Self::Wasm32Unknown)
    }

    pub const fn llvm_cpu(self) -> &'static str {
        match self {
            Self::LinuxX64 | Self::WindowsX64 => "x86-64",
            Self::Wasm32Unknown => WasmFeatureProfile::CPU,
        }
    }

    pub const fn llvm_features(self) -> &'static str {
        match self {
            Self::LinuxX64 | Self::WindowsX64 => "",
            Self::Wasm32Unknown => WasmFeatureProfile::LLVM_FEATURES,
        }
    }

    pub const fn reloc_model(self) -> RelocModel {
        match self {
            Self::LinuxX64 | Self::WindowsX64 => RelocModel::Pic,
            Self::Wasm32Unknown => RelocModel::Static,
        }
    }

    pub const fn default_output_name(self) -> &'static str {
        match self {
            Self::LinuxX64 => "a.out",
            Self::WindowsX64 => "a.exe",
            Self::Wasm32Unknown => "a.wasm",
        }
    }

    pub fn host() -> Result<Self, TargetError> {
        TargetProfile::host_llvm().resolve()
    }

    pub fn parse_cli(arg: &str) -> Result<Self, TargetError> {
        match arg {
            "native" => Self::host(),
            "linux-x86_64" | "x86_64-unknown-linux-gnu" => Ok(Self::LinuxX64),
            "win64" | "x86_64-pc-windows-msvc" => Ok(Self::WindowsX64),
            "wasm32" | "wasm32-unknown-unknown" => Ok(Self::Wasm32Unknown),
            other => Err(TargetError::unsupported(format!(
                "unsupported target profile '{other}'"
            ))),
        }
    }

    pub fn to_profile(self) -> TargetProfile {
        match self {
            Self::LinuxX64 => TargetProfile::linux_x64_llvm(),
            Self::WindowsX64 => TargetProfile::windows_x64_llvm(),
            Self::Wasm32Unknown => TargetProfile::wasm32_unknown_llvm(),
        }
    }

    /// Resolves and strictly validates an untrusted [`TargetProfile`].
    pub fn from_profile(profile: &TargetProfile) -> Result<Self, TargetError> {
        if profile.backend != "llvm" {
            return Err(TargetError::unsupported(format!(
                "unsupported target backend '{}'",
                profile.backend
            )));
        }
        if profile.rule_version != RULE_VERSION {
            return Err(TargetError::invalid(format!(
                "target rule_version '{}' does not match compiler rule version '{}'",
                profile.rule_version, RULE_VERSION
            )));
        }
        if !profile.checked_arithmetic {
            return Err(TargetError::invalid(
                "target profile must enable checked_arithmetic",
            ));
        }
        if profile.endian != Endian::Little {
            return Err(TargetError::unsupported(
                "big-endian targets are unsupported",
            ));
        }
        let resolved = match profile.triple.as_str() {
            "x86_64-unknown-linux-gnu" => Self::LinuxX64,
            "x86_64-pc-windows-msvc" => Self::WindowsX64,
            "wasm32-unknown-unknown" => Self::Wasm32Unknown,
            other => {
                return Err(TargetError::unsupported(format!(
                    "unsupported target triple '{other}'"
                )));
            }
        };
        let expected_pw = resolved.layout().pointer_width.bits_u16();
        if profile.pointer_width != expected_pw {
            return Err(TargetError::invalid(format!(
                "target triple '{}' requires pointer_width={expected_pw}, got {}",
                profile.triple, profile.pointer_width
            )));
        }
        Ok(resolved)
    }

    /// Stable semantic fingerprint binding target identity and layout contract.
    pub fn semantic_fingerprint(self) -> Fingerprint {
        let layout = self.layout();
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"ZILTGT1\0");
        buf.extend_from_slice(&self.wire_id().to_le_bytes());
        buf.extend_from_slice(self.triple().as_bytes());
        buf.push(0);
        buf.extend_from_slice(&layout.pointer_width.bits_u16().to_le_bytes());
        buf.extend_from_slice(&layout.pointer_abi_align.to_le_bytes());
        buf.extend_from_slice(&layout.index_bits.to_le_bytes());
        buf.extend_from_slice(&layout.i64_align.to_le_bytes());
        buf.extend_from_slice(&layout.layout_rule_version.to_le_bytes());
        buf.push(match layout.endian {
            Endian::Little => 0,
            Endian::Big => 1,
        });
        buf.extend_from_slice(RULE_VERSION.as_bytes());
        Fingerprint::of(&buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_supported_profiles_and_rejects_contradictions() {
        assert_eq!(
            TargetProfile::linux_x64_llvm().resolve(),
            Ok(ResolvedTarget::LinuxX64)
        );
        assert_eq!(
            TargetProfile::windows_x64_llvm().resolve(),
            Ok(ResolvedTarget::WindowsX64)
        );
        assert_eq!(
            TargetProfile::wasm32_unknown_llvm().resolve(),
            Ok(ResolvedTarget::Wasm32Unknown)
        );
        assert_eq!(
            ResolvedTarget::parse_cli("wasm32"),
            Ok(ResolvedTarget::Wasm32Unknown)
        );
        assert_eq!(
            ResolvedTarget::parse_cli("wasm32-unknown-unknown"),
            Ok(ResolvedTarget::Wasm32Unknown)
        );
        assert!(ResolvedTarget::parse_cli("wasm32-wasip1").is_err());

        // Contradictory pointer width for wasm32 must fail.
        let mut bad = TargetProfile::wasm32_unknown_llvm();
        bad.pointer_width = 64;
        assert!(bad.resolve().is_err());

        // Contradictory endianness must fail.
        let mut bad_endian = TargetProfile::linux_x64_llvm();
        bad_endian.endian = Endian::Big;
        assert!(bad_endian.resolve().is_err());

        // Contradictory rule version must fail.
        let mut bad_rule = TargetProfile::wasm32_unknown_llvm();
        bad_rule.rule_version = "ZIL-0.9".into();
        assert!(bad_rule.resolve().is_err());
    }

    #[test]
    fn layout_invariants_match_zil_design() {
        let w = ResolvedTarget::Wasm32Unknown.layout();
        assert_eq!(w.pointer_bits(), 32);
        assert_eq!(w.pointer_abi_align, 4);
        assert_eq!(w.index_bits, 32);
        assert_eq!(w.i64_align, 8);
        assert_eq!(w.slice_len_offset(), 8);
        assert_eq!(w.slice_size_align(), (16, 8));
        assert_eq!(w.vec_size_align(), (24, 8));

        let x = ResolvedTarget::LinuxX64.layout();
        assert_eq!(x.pointer_bits(), 64);
        assert_eq!(x.pointer_abi_align, 8);
        assert_eq!(x.index_bits, 64);
        assert_eq!(x.i64_align, 8);
        assert_eq!(x.slice_len_offset(), 8);
        assert_eq!(x.slice_size_align(), (16, 8));
        assert_eq!(x.vec_size_align(), (24, 8));
    }

    #[test]
    fn semantic_fingerprints_are_distinct() {
        let l = ResolvedTarget::LinuxX64.semantic_fingerprint();
        let w = ResolvedTarget::WindowsX64.semantic_fingerprint();
        let m = ResolvedTarget::Wasm32Unknown.semantic_fingerprint();
        assert_ne!(l, w);
        assert_ne!(l, m);
        assert_ne!(w, m);
    }
}
