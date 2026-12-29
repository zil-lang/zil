//! Pre-publish Wasm32 core-module validation using locked `wasmparser = "=0.240.0"`.
//!
//! Enforces the ZIL Wasm32 freestanding contract before any `.wasm` artifact is
//! atomically published:
//! - Bounded module size, section/function/operator resource budgets
//! - Core module only (rejects components)
//! - Exact feature profile (`WASM1 | SIGN_EXTENSION | SATURATING_FLOAT_TO_INT | BULK_MEMORY`)
//! - Zero imports and no `start` section
//! - Single non-shared 32-bit linear memory with fixed bounds (`min == max`)
//! - Exact export set and exact function signatures for `scalar-v1` or `bytes-v1`
//! - Full function-body operator decoding rejecting `Operator::MemoryGrow` even in
//!   unreachable functions (no raw byte scanning)

use std::collections::BTreeMap;
use wasmparser::{
    CompositeInnerType, Encoding, ExternalKind, Operator, Parser, Payload, ValType, Validator,
    WasmFeatures,
};
use zil_base::{WasmAbiKind, WasmFeatureProfile};

/// Version of the pre-publish Wasm32 validation contract (recorded in receipts & keys).
pub const WASM_VALIDATION_POLICY_VERSION: u32 = 1;

/// Resource bounds protecting pre-publish validation against pathological outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmValidationBudget {
    pub max_module_bytes: usize,
    pub max_functions: usize,
    pub max_total_operators: usize,
}

impl Default for WasmValidationBudget {
    fn default() -> Self {
        Self {
            max_module_bytes: 32 * 1024 * 1024, // 32 MiB
            max_functions: 16_384,
            max_total_operators: 2_000_000,
        }
    }
}

/// Structured validation failure distinguishing resource limits from contract violations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WasmValidationError {
    ResourceLimit(String),
    InvalidModule(String),
}

impl std::fmt::Display for WasmValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ResourceLimit(msg) => write!(f, "wasm validation resource limit: {msg}"),
            Self::InvalidModule(msg) => write!(f, "wasm module validation failed: {msg}"),
        }
    }
}

impl std::error::Error for WasmValidationError {}

/// Single validated export entry recorded in the build receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmExportSummary {
    pub name: String,
    pub kind: String,
    pub signature: String,
}

/// Validated summary of a pre-publish Wasm32 binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmValidationReport {
    pub policy_version: u32,
    pub memory_pages: u32,
    pub memory_bytes: u64,
    pub function_count: usize,
    pub operator_count: usize,
    pub exports: Vec<WasmExportSummary>,
    pub target_features_section: Vec<String>,
}

/// Derives the exact `wasmparser::WasmFeatures` bitset from `WasmFeatureProfile`.
///
/// Explicitly starts from `WASM1` and adds ONLY `SIGN_EXTENSION`,
/// `SATURATING_FLOAT_TO_INT`, and `BULK_MEMORY` — keeping multi-value,
/// reference-types, threads, simd, tail-call, exceptions, memory64, multi-memory,
/// component-model, and GC disabled.
pub fn wasmparser_features() -> WasmFeatures {
    // Keep tied to the single-source-of-truth profile in `zil-base`.
    debug_assert_eq!(WasmFeatureProfile::CPU, "mvp");
    debug_assert_eq!(
        WasmFeatureProfile::LLVM_FEATURES,
        "+mutable-globals,+sign-ext,+nontrapping-fptoint,+bulk-memory"
    );
    WasmFeatures::WASM1
        | WasmFeatures::SIGN_EXTENSION
        | WasmFeatures::SATURATING_FLOAT_TO_INT
        | WasmFeatures::BULK_MEMORY
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedFuncSig {
    params: Vec<ValType>,
    results: Vec<ValType>,
}

impl ParsedFuncSig {
    fn format_sig(&self) -> String {
        let fmt_ty = |t: &ValType| match t {
            ValType::I32 => "i32",
            ValType::I64 => "i64",
            ValType::F32 => "f32",
            ValType::F64 => "f64",
            ValType::V128 => "v128",
            ValType::Ref(_) => "ref",
        };
        let ps: Vec<&str> = self.params.iter().map(fmt_ty).collect();
        let rs: Vec<&str> = self.results.iter().map(fmt_ty).collect();
        format!("({}) -> ({})", ps.join(", "), rs.join(", "))
    }
}

/// Validates a linked Wasm32 binary against the ZIL freestanding contract and `abi`.
pub fn validate_wasm32_module(
    bytes: &[u8],
    abi: WasmAbiKind,
    budget: WasmValidationBudget,
) -> Result<WasmValidationReport, WasmValidationError> {
    if bytes.len() > budget.max_module_bytes {
        return Err(WasmValidationError::ResourceLimit(format!(
            "wasm module size {} bytes exceeds limit {} bytes",
            bytes.len(),
            budget.max_module_bytes
        )));
    }
    if !bytes.starts_with(b"\0asm") {
        return Err(WasmValidationError::InvalidModule(
            "binary does not start with \\0asm WebAssembly magic".into(),
        ));
    }

    let features = wasmparser_features();
    let mut validator = Validator::new_with_features(features);
    let parser = Parser::new(0);

    let mut types: Vec<Option<ParsedFuncSig>> = Vec::new();
    let mut func_type_indices: Vec<u32> = Vec::new();
    let mut memory_pages: Option<u32> = None;
    let mut memory_count = 0usize;
    let mut raw_exports: BTreeMap<String, (ExternalKind, u32)> = BTreeMap::new();
    let mut total_operators = 0usize;
    let mut code_bodies_seen = 0usize;
    let mut target_features_section = Vec::new();

    for payload in parser.parse_all(bytes) {
        let payload =
            payload.map_err(|e| WasmValidationError::InvalidModule(format!("parse error: {e}")))?;

        // Drive full wasmparser structural + type + feature validation on every payload.
        let valid_payload = validator
            .payload(&payload)
            .map_err(|e| WasmValidationError::InvalidModule(format!("validation error: {e}")))?;

        match payload {
            Payload::Version { encoding, .. } => {
                if encoding != Encoding::Module {
                    return Err(WasmValidationError::InvalidModule(
                        "expected core WebAssembly module, got component".into(),
                    ));
                }
            }
            Payload::TypeSection(reader) => {
                for rec_group in reader {
                    let rec_group = rec_group.map_err(|e| {
                        WasmValidationError::InvalidModule(format!("type section error: {e}"))
                    })?;
                    for sub_ty in rec_group.into_types() {
                        match sub_ty.composite_type.inner {
                            CompositeInnerType::Func(ft) => {
                                types.push(Some(ParsedFuncSig {
                                    params: ft.params().to_vec(),
                                    results: ft.results().to_vec(),
                                }));
                            }
                            _ => types.push(None),
                        }
                    }
                }
            }
            Payload::ImportSection(reader) => {
                if reader.count() > 0 {
                    let mut names = Vec::new();
                    for imp in reader {
                        let imp = imp.map_err(|e| {
                            WasmValidationError::InvalidModule(format!("import section error: {e}"))
                        })?;
                        names.push(format!("{}.{}", imp.module, imp.name));
                    }
                    return Err(WasmValidationError::InvalidModule(format!(
                        "wasm32 freestanding module must have zero imports, found: {}",
                        names.join(", ")
                    )));
                }
            }
            Payload::FunctionSection(reader) => {
                for ty_idx in reader {
                    let ty_idx = ty_idx.map_err(|e| {
                        WasmValidationError::InvalidModule(format!("function section error: {e}"))
                    })?;
                    func_type_indices.push(ty_idx);
                    if func_type_indices.len() > budget.max_functions {
                        return Err(WasmValidationError::ResourceLimit(format!(
                            "function count exceeds limit {}",
                            budget.max_functions
                        )));
                    }
                }
            }
            Payload::MemorySection(reader) => {
                for mem in reader {
                    let mem = mem.map_err(|e| {
                        WasmValidationError::InvalidModule(format!("memory section error: {e}"))
                    })?;
                    memory_count += 1;
                    if memory_count > 1 {
                        return Err(WasmValidationError::InvalidModule(
                            "wasm32 freestanding module must define exactly one memory".into(),
                        ));
                    }
                    if mem.memory64 {
                        return Err(WasmValidationError::InvalidModule(
                            "memory64 is forbidden on wasm32-unknown-unknown".into(),
                        ));
                    }
                    if mem.shared {
                        return Err(WasmValidationError::InvalidModule(
                            "shared memory is forbidden on wasm32-unknown-unknown".into(),
                        ));
                    }
                    let Some(max_pages) = mem.maximum else {
                        return Err(WasmValidationError::InvalidModule(
                            "wasm32 linear memory must be fixed-size (maximum missing)".into(),
                        ));
                    };
                    if mem.initial != max_pages {
                        return Err(WasmValidationError::InvalidModule(format!(
                            "wasm32 linear memory must be non-growable (min={} != max={})",
                            mem.initial, max_pages
                        )));
                    }
                    let pages_u32 = u32::try_from(mem.initial).map_err(|_| {
                        WasmValidationError::InvalidModule("memory page count exceeds u32".into())
                    })?;
                    memory_pages = Some(pages_u32);
                }
            }
            Payload::StartSection { func, .. } => {
                return Err(WasmValidationError::InvalidModule(format!(
                    "start section (func {func}) is forbidden on wasm32-unknown-unknown"
                )));
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp = exp.map_err(|e| {
                        WasmValidationError::InvalidModule(format!("export section error: {e}"))
                    })?;
                    if raw_exports
                        .insert(exp.name.to_owned(), (exp.kind, exp.index))
                        .is_some()
                    {
                        return Err(WasmValidationError::InvalidModule(format!(
                            "duplicate export '{}'",
                            exp.name
                        )));
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                code_bodies_seen += 1;
                if code_bodies_seen > budget.max_functions {
                    return Err(WasmValidationError::ResourceLimit(format!(
                        "code body count exceeds limit {}",
                        budget.max_functions
                    )));
                }
                // Validate function body using the validator returned by `validator.payload`.
                if let wasmparser::ValidPayload::Func(func_to_validate, body_clone) = valid_payload
                {
                    let mut func_validator = func_to_validate.into_validator(Default::default());
                    func_validator.validate(&body_clone).map_err(|e| {
                        WasmValidationError::InvalidModule(format!(
                            "function body {code_bodies_seen} validation failed: {e}"
                        ))
                    })?;
                }
                // Decode EVERY operator in EVERY function (including unreachable functions)
                // and reject any `memory.grow` instruction.
                let mut ops = body.get_operators_reader().map_err(|e| {
                    WasmValidationError::InvalidModule(format!(
                        "failed to open operators reader for function {}: {e}",
                        code_bodies_seen - 1
                    ))
                })?;
                while !ops.eof() {
                    total_operators += 1;
                    if total_operators > budget.max_total_operators {
                        return Err(WasmValidationError::ResourceLimit(format!(
                            "total operator count exceeds limit {}",
                            budget.max_total_operators
                        )));
                    }
                    let op = ops.read().map_err(|e| {
                        WasmValidationError::InvalidModule(format!(
                            "operator decode error in function {}: {e}",
                            code_bodies_seen - 1
                        ))
                    })?;
                    if matches!(op, Operator::MemoryGrow { .. }) {
                        return Err(WasmValidationError::InvalidModule(format!(
                            "forbidden `memory.grow` instruction found in function index {}",
                            code_bodies_seen - 1
                        )));
                    }
                }
            }
            Payload::CustomSection(sec) if sec.name() == "target_features" => {
                target_features_section = parse_target_features_section(sec.data());
            }
            _ => {}
        }
    }

    let Some(pages) = memory_pages else {
        return Err(WasmValidationError::InvalidModule(
            "wasm32 freestanding module must define exactly one linear memory".into(),
        ));
    };

    // Verify exact export table and exact function signatures against ABI.
    let expected_exports: BTreeMap<&'static str, ExpectedExport> = match abi {
        WasmAbiKind::ScalarV1 { param_count } => {
            let mut m = BTreeMap::new();
            m.insert("memory", ExpectedExport::Memory);
            m.insert(
                "zil_entry",
                ExpectedExport::Func {
                    params: vec![ValType::I32; param_count as usize],
                    results: vec![ValType::I32],
                },
            );
            m
        }
        WasmAbiKind::BytesV1 => {
            let mut m = BTreeMap::new();
            m.insert("memory", ExpectedExport::Memory);
            m.insert(
                "zil_input_ptr",
                ExpectedExport::Func {
                    params: Vec::new(),
                    results: vec![ValType::I32],
                },
            );
            m.insert(
                "zil_input_cap",
                ExpectedExport::Func {
                    params: Vec::new(),
                    results: vec![ValType::I32],
                },
            );
            m.insert(
                "zil_entry",
                ExpectedExport::Func {
                    params: vec![ValType::I32],
                    results: vec![ValType::I32],
                },
            );
            m
        }
    };

    if raw_exports.len() != expected_exports.len() {
        let actual: Vec<&str> = raw_exports.keys().map(String::as_str).collect();
        let expected: Vec<&str> = expected_exports.keys().copied().collect();
        return Err(WasmValidationError::InvalidModule(format!(
            "export set mismatch: expected {:?}, got {:?}",
            expected, actual
        )));
    }

    let mut export_summaries = Vec::with_capacity(expected_exports.len());
    for (name, expected_kind) in expected_exports {
        let Some(&(actual_kind, idx)) = raw_exports.get(name) else {
            return Err(WasmValidationError::InvalidModule(format!(
                "missing required export '{name}'"
            )));
        };
        match expected_kind {
            ExpectedExport::Memory => {
                if actual_kind != ExternalKind::Memory || idx != 0 {
                    return Err(WasmValidationError::InvalidModule(format!(
                        "export '{name}' must reference memory 0, got {actual_kind:?}({idx})"
                    )));
                }
                export_summaries.push(WasmExportSummary {
                    name: name.to_owned(),
                    kind: "memory".to_owned(),
                    signature: format!("pages={pages}..={pages}"),
                });
            }
            ExpectedExport::Func { params, results } => {
                if actual_kind != ExternalKind::Func {
                    return Err(WasmValidationError::InvalidModule(format!(
                        "export '{name}' must be a function, got {actual_kind:?}"
                    )));
                }
                // Zero imports guaranteed above, so function index indexes `func_type_indices` directly.
                let Some(&ty_idx) = func_type_indices.get(idx as usize) else {
                    return Err(WasmValidationError::InvalidModule(format!(
                        "exported function '{name}' index {idx} out of bounds"
                    )));
                };
                let Some(Some(sig)) = types.get(ty_idx as usize) else {
                    return Err(WasmValidationError::InvalidModule(format!(
                        "exported function '{name}' type index {ty_idx} is not a function type"
                    )));
                };
                let expected_sig = ParsedFuncSig { params, results };
                if *sig != expected_sig {
                    return Err(WasmValidationError::InvalidModule(format!(
                        "exported function '{name}' signature mismatch: expected {}, got {}",
                        expected_sig.format_sig(),
                        sig.format_sig()
                    )));
                }
                export_summaries.push(WasmExportSummary {
                    name: name.to_owned(),
                    kind: "func".to_owned(),
                    signature: sig.format_sig(),
                });
            }
        }
    }

    Ok(WasmValidationReport {
        policy_version: WASM_VALIDATION_POLICY_VERSION,
        memory_pages: pages,
        memory_bytes: u64::from(pages) * 65_536,
        function_count: func_type_indices.len(),
        operator_count: total_operators,
        exports: export_summaries,
        target_features_section,
    })
}

enum ExpectedExport {
    Memory,
    Func {
        params: Vec<ValType>,
        results: Vec<ValType>,
    },
}

/// Best-effort diagnostic parser for LLVM/lld's `target_features` custom section
/// (used only as a receipt cross-check, never as a substitute for full validation).
fn parse_target_features_section(data: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let Some((count, next)) = decode_varuint(data, pos) else {
        return out;
    };
    pos = next;
    for _ in 0..count.min(64) {
        if pos >= data.len() {
            break;
        }
        let prefix = data[pos] as char;
        pos += 1;
        let Some((len, next)) = decode_varuint(data, pos) else {
            break;
        };
        pos = next;
        let len = len as usize;
        if pos + len > data.len() {
            break;
        }
        if let Ok(name) = std::str::from_utf8(&data[pos..pos + len]) {
            out.push(format!("{prefix}{name}"));
        }
        pos += len;
    }
    out
}

fn decode_varuint(data: &[u8], mut pos: usize) -> Option<(u64, usize)> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *data.get(pos)?;
        pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Some((val, pos));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes a minimal core Wasm module with custom sections/body for unit testing.
    fn encode_section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![id];
        encode_uleb(payload.len() as u64, &mut out);
        out.extend_from_slice(payload);
        out
    }

    fn encode_uleb(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn build_scalar0_module(
        body_ops: &[u8],
        extra_unreachable_body: Option<&[u8]>,
        mem_max: Option<u8>,
        with_start: bool,
    ) -> Vec<u8> {
        let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
        // Type 0: () -> i32; Type 1: () -> ()
        let type_sec = if with_start {
            vec![2, 0x60, 0, 1, 0x7f, 0x60, 0, 0]
        } else {
            vec![1, 0x60, 0, 1, 0x7f]
        };
        wasm.extend(encode_section(1, &type_sec));
        // Function section
        let mut fn_sec = Vec::new();
        let mut fn_types = vec![0u8];
        if extra_unreachable_body.is_some() {
            fn_types.push(0);
        }
        if with_start {
            fn_types.push(1);
        }
        fn_sec.push(fn_types.len() as u8);
        fn_sec.extend(fn_types);
        wasm.extend(encode_section(3, &fn_sec));
        // Memory section: 1 memory, min=1, optional max
        let mem_sec = match mem_max {
            Some(max) => vec![1, 0x01, 1, max],
            None => vec![1, 0x00, 1],
        };
        wasm.extend(encode_section(5, &mem_sec));
        // Export section: memory (0), zil_entry (func 0)
        let mut exp = vec![2];
        exp.push(6);
        exp.extend_from_slice(b"memory");
        exp.push(0x02);
        exp.push(0);
        exp.push(9);
        exp.extend_from_slice(b"zil_entry");
        exp.push(0x00);
        exp.push(0);
        wasm.extend(encode_section(7, &exp));
        if with_start {
            let start_idx = if extra_unreachable_body.is_some() {
                2
            } else {
                1
            };
            wasm.extend(encode_section(8, &[start_idx]));
        }
        // Code section
        let mut bodies: Vec<&[u8]> = vec![body_ops];
        if let Some(extra) = extra_unreachable_body {
            bodies.push(extra);
        }
        if with_start {
            bodies.push(&[0x0b]); // end
        }
        let mut code_sec = vec![bodies.len() as u8];
        for b in bodies {
            // 0 locals + body ops
            let mut fn_body = vec![0u8];
            fn_body.extend_from_slice(b);
            encode_uleb(fn_body.len() as u64, &mut code_sec);
            code_sec.extend(fn_body);
        }
        wasm.extend(encode_section(10, &code_sec));
        wasm
    }

    #[test]
    fn valid_scalar_module_and_float_bytes_40_00_pass() {
        // Contains literal bytes `0x40 0x00` inside an f32.const immediate (NOT memory.grow!).
        // f32.const (0x43) followed by 0x40 0x00 0x00 0x00, drop (0x1a), i32.const 1 (0x41 0x01), end (0x0b)
        let body = [0x43, 0x40, 0x00, 0x00, 0x00, 0x1a, 0x41, 0x01, 0x0b];
        let wasm = build_scalar0_module(&body, None, Some(1), false);
        let report = validate_wasm32_module(
            &wasm,
            WasmAbiKind::ScalarV1 { param_count: 0 },
            WasmValidationBudget::default(),
        )
        .expect("f32.const containing 0x40 0x00 bytes must pass");
        assert_eq!(report.memory_pages, 1);
        assert_eq!(report.exports.len(), 2);
    }

    #[test]
    fn unreachable_memory_grow_instruction_is_rejected() {
        // Main returns 1; unreachable second function executes `i32.const 0; memory.grow 0; end`.
        let main_body = [0x41, 0x01, 0x0b];
        let grow_body = [0x41, 0x00, 0x40, 0x00, 0x0b];
        let wasm = build_scalar0_module(&main_body, Some(&grow_body), Some(1), false);
        let err = validate_wasm32_module(
            &wasm,
            WasmAbiKind::ScalarV1 { param_count: 0 },
            WasmValidationBudget::default(),
        )
        .expect_err("unreachable memory.grow must be rejected");
        assert!(
            matches!(err, WasmValidationError::InvalidModule(ref m) if m.contains("memory.grow")),
            "expected memory.grow rejection, got {err:?}"
        );
    }

    #[test]
    fn growable_memory_and_start_section_are_rejected() {
        let body = [0x41, 0x01, 0x0b];
        let growable = build_scalar0_module(&body, None, Some(2), false);
        assert!(
            validate_wasm32_module(
                &growable,
                WasmAbiKind::ScalarV1 { param_count: 0 },
                WasmValidationBudget::default(),
            )
            .is_err()
        );

        let with_start = build_scalar0_module(&body, None, Some(1), true);
        assert!(
            validate_wasm32_module(
                &with_start,
                WasmAbiKind::ScalarV1 { param_count: 0 },
                WasmValidationBudget::default(),
            )
            .is_err()
        );
    }

    #[test]
    fn disallowed_superset_feature_multivalue_is_rejected() {
        // Multi-value return () -> (i32, i32) must be rejected by WASM1 + 3 explicit features.
        let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
        wasm.extend(encode_section(1, &[1, 0x60, 0, 2, 0x7f, 0x7f]));
        wasm.extend(encode_section(3, &[1, 0]));
        wasm.extend(encode_section(5, &[1, 0x01, 1, 1]));
        let mut exp = vec![2, 6];
        exp.extend_from_slice(b"memory");
        exp.extend_from_slice(&[0x02, 0, 9]);
        exp.extend_from_slice(b"zil_entry");
        exp.extend_from_slice(&[0x00, 0]);
        wasm.extend(encode_section(7, &exp));
        wasm.extend(encode_section(10, &[1, 6, 0, 0x41, 1, 0x41, 2, 0x0b]));
        let err = validate_wasm32_module(
            &wasm,
            WasmAbiKind::ScalarV1 { param_count: 0 },
            WasmValidationBudget::default(),
        )
        .expect_err("multivalue feature must be rejected");
        assert!(matches!(err, WasmValidationError::InvalidModule(_)));
    }
}
