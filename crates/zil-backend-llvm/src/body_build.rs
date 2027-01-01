//! Native & Wasm32 build driver for `zil_check::VerifiedModule` using LLVM 23.

#[cfg(feature = "llvm-api")]
use crate::body_emit::prepare_verified_body_units_with_options;
use crate::body_emit::{
    BodyEmitError, emit_verified_body_units_with_options_for_target,
    prepare_verified_body_units_for_wasm32,
};
use crate::wasm_validate::{
    WASM_VALIDATION_POLICY_VERSION, WasmValidationBudget, WasmValidationError,
    WasmValidationReport, validate_wasm32_module,
};
use crate::{NativeBackend, Optimization, WindowsLinkOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use zil_base::{
    CancellationToken, ResolvedTarget, TargetProfile, WasmAbiKind, WasmFeatureProfile,
    WasmLinkConfig,
};
use zil_check::{VerifiedModule, VerifiedWasmDeployment};

/// Sealed Wasm32 build entry specification bound to one [`VerifiedModule`] snapshot.
///
/// Can only be constructed from a [`VerifiedWasmDeployment`] produced by
/// [`zil_check::check_wasm32_deployment`]; external callers cannot forge raw
/// entry IDs or swap specifications across modules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmEntryBuildSpec {
    deployment: VerifiedWasmDeployment,
}

impl WasmEntryBuildSpec {
    pub fn from_deployment(deployment: VerifiedWasmDeployment) -> Self {
        Self { deployment }
    }

    pub fn deployment(&self) -> &VerifiedWasmDeployment {
        &self.deployment
    }

    pub fn belongs_to(&self, verified: &VerifiedModule) -> bool {
        self.deployment.belongs_to(verified)
    }

    pub fn fn_id(&self) -> zil_ir::body::FnId {
        self.deployment.fn_id()
    }

    pub fn entry_name(&self) -> &str {
        self.deployment.entry_name()
    }

    pub fn abi(&self) -> WasmAbiKind {
        self.deployment.abi()
    }

    pub fn link_config(&self) -> WasmLinkConfig {
        self.deployment.link_config()
    }
}

/// Structured build receipt recorded for every published Wasm32 artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmBuildReceipt {
    pub target: String,
    pub entry: String,
    pub abi: String,
    pub backend: String,
    pub cpu: String,
    pub features: String,
    pub relocation: String,
    pub optimization: String,
    pub tool_version: String,
    pub stack_size: u32,
    pub input_window_cap: Option<u32>,
    pub wasm_sha256: String,
    pub ir_path: Option<PathBuf>,
    pub ir_sha256: Option<String>,
    pub codegen_link_key: String,
    pub validation: WasmValidationReport,
}

impl WasmBuildReceipt {
    pub fn to_json(&self) -> String {
        let exports_json: Vec<String> = self
            .validation
            .exports
            .iter()
            .map(|e| {
                format!(
                    "{{\"name\":{},\"kind\":{},\"signature\":{}}}",
                    zil_base::json_string(&e.name),
                    zil_base::json_string(&e.kind),
                    zil_base::json_string(&e.signature),
                )
            })
            .collect();
        let tf_json: Vec<String> = self
            .validation
            .target_features_section
            .iter()
            .map(|f| zil_base::json_string(f))
            .collect();
        let cap_json = self
            .input_window_cap
            .map_or_else(|| "null".to_owned(), |c| c.to_string());
        let ir_path_json = self.ir_path.as_ref().map_or_else(
            || "null".to_owned(),
            |p| zil_base::json_string(&p.display().to_string()),
        );
        let ir_sha_json = self
            .ir_sha256
            .as_deref()
            .map_or_else(|| "null".to_owned(), zil_base::json_string);
        format!(
            "{{\"target\":{},\"entry\":{},\"abi\":{},\"backend\":{},\"cpu\":{},\"features\":{},\"relocation\":{},\"optimization\":{},\"tool_version\":{},\"stack_size\":{},\"input_window_cap\":{},\"wasm_sha256\":{},\"ir_path\":{},\"ir_sha256\":{},\"codegen_link_key\":{},\"validation\":{{\"passed\":true,\"policy_version\":{},\"memory_pages\":{},\"memory_bytes\":{},\"function_count\":{},\"operator_count\":{},\"exports\":[{}],\"target_features_section\":[{}]}}}}",
            zil_base::json_string(&self.target),
            zil_base::json_string(&self.entry),
            zil_base::json_string(&self.abi),
            zil_base::json_string(&self.backend),
            zil_base::json_string(&self.cpu),
            zil_base::json_string(&self.features),
            zil_base::json_string(&self.relocation),
            zil_base::json_string(&self.optimization),
            zil_base::json_string(&self.tool_version),
            self.stack_size,
            cap_json,
            zil_base::json_string(&self.wasm_sha256),
            ir_path_json,
            ir_sha_json,
            zil_base::json_string(&self.codegen_link_key),
            self.validation.policy_version,
            self.validation.memory_pages,
            self.validation.memory_bytes,
            self.validation.function_count,
            self.validation.operator_count,
            exports_json.join(","),
            tf_json.join(","),
        )
    }
}

#[derive(Clone, Debug)]
pub struct BodyBuildOptions {
    pub output: PathBuf,
    pub optimization: Optimization,
    pub backend: NativeBackend,
    pub target: TargetProfile,
    pub windows: Option<WindowsLinkOptions>,
    pub clang: Option<PathBuf>,
    pub wasm_ld: Option<PathBuf>,
    pub wasm_entry: Option<WasmEntryBuildSpec>,
    pub cancel: Option<CancellationToken>,
    pub extra_c_sources: Vec<PathBuf>,
    pub emit_c_main: bool,
    pub entry: Option<String>,
    /// When `true`, the generated C `main()` wrapper converts the entry return value
    /// using `zil test` pass/fail exit-code semantics instead of ordinary `--entry` printing.
    pub test_harness: bool,
    pub codegen_units: usize,
    pub codegen_jobs: usize,
    pub object_cache: Option<PathBuf>,
    /// Best-effort soft on-disk byte budget for `object_cache` (`None` = unlimited).
    /// When exceeded, oldest inactive cached entries (and paired `.meta` sidecars)
    /// by mtime are evicted down to an 80% watermark. Active objects needed by the
    /// current build are never evicted, so cache size may temporarily exceed the
    /// budget when the active working set itself is larger than the budget.
    pub object_cache_max_bytes: Option<u64>,
    /// Whether to write the diagnostic `<output>.ll` text dump to disk.
    /// On Wasm32, writes IR to an immutable versioned path before atomic `.wasm` publish.
    pub emit_ir_file: bool,
    /// When `Some`, emits static BSS pools for the stackless async runtime so
    /// `--no-heap` binaries perform zero runtime `calloc`/`realloc`/`free` calls.
    pub no_heap_async_storage: Option<zil_base::NoHeapAsyncStoragePlan>,
}

#[derive(Clone, Debug)]
pub struct BodyBuildOutput {
    pub ir: String,
    pub ir_path: PathBuf,
    pub commands: Vec<Vec<String>>,
    pub object_reports: Vec<String>,
    pub wasm_receipt: Option<WasmBuildReceipt>,
    pub actual_units: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub cache_evicted_entries: usize,
    pub cache_evicted_bytes: u64,
    pub cache_evict_ns: u64,
    pub emit_ns: u64,
    pub link_ns: u64,
    pub link_skipped: bool,
}

/// Locates a sibling LLVM tool (such as `ld.lld` or `wasm-ld`) sitting next to
/// `clang` without canonicalizing the symlink so multicall `lld` preserves `argv[0]`.
fn resolve_sibling_tool(clang: &Path, tool_name: &str) -> Option<PathBuf> {
    if let Some(parent) = clang.parent()
        && !parent.as_os_str().is_empty()
    {
        let candidate = parent.join(tool_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        return None;
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        if dir.join(clang).is_file() {
            let candidate = dir.join(tool_name);
            if candidate.is_file() {
                return Some(candidate);
            }
            return None;
        }
    }
    None
}

fn resolve_sibling_lld(clang: &Path) -> Option<PathBuf> {
    resolve_sibling_tool(clang, "ld.lld")
}

/// Resolves `wasm-ld` fresh per request (explicit option -> `ZIL_WASM_LD` -> sibling of `clang` -> `PATH`).
pub fn resolve_wasm_ld_path(explicit: Option<&Path>, clang: &Path) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return resolve_tool_path_any(p);
    }
    if let Some(env_p) = std::env::var_os("ZIL_WASM_LD").filter(|v| !v.is_empty()) {
        return resolve_tool_path_any(Path::new(&env_p));
    }
    if let Some(sib) = resolve_sibling_tool(clang, "wasm-ld") {
        return Some(sib);
    }
    resolve_tool_path_any(Path::new("wasm-ld"))
}

fn resolve_tool_path_any(tool: &Path) -> Option<PathBuf> {
    if tool.components().count() > 1 || tool.is_absolute() {
        return tool.is_file().then(|| tool.to_path_buf());
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join(tool);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            if candidate.extension().is_none() {
                let with_exe = candidate.with_extension("exe");
                if with_exe.is_file() {
                    return Some(with_exe);
                }
            }
        }
    }
    None
}

#[cfg(feature = "llvm-api")]
fn link_meta_path(cache_dir: &Path, output: &Path) -> PathBuf {
    let out_hash = sha256_hex(output.to_string_lossy().as_bytes());
    cache_dir.join(format!(".link.{}.meta", &out_hash[..24]))
}

#[cfg(feature = "llvm-api")]
fn resolve_tool_path(tool: &Path) -> Option<PathBuf> {
    if tool.components().count() > 1 || tool.is_absolute() {
        return tool.exists().then(|| tool.to_path_buf());
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join(tool);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            if candidate.extension().is_none() {
                let with_exe = candidate.with_extension("exe");
                if with_exe.is_file() {
                    return Some(with_exe);
                }
            }
        }
    }
    None
}

#[cfg(feature = "llvm-api")]
fn update_tool_binary_identity(h: &mut zil_base::FingerprintBuilder, tool: &Path) {
    h.update(tool.to_string_lossy().as_bytes());
    h.update(b"\0");
    let resolved = resolve_tool_path(tool);
    let Some(path) = resolved else {
        h.update(b"missing\0");
        return;
    };
    let canonical = fs::canonicalize(&path).unwrap_or(path);
    h.update(canonical.to_string_lossy().as_bytes());
    h.update(b"\0");
    let Ok(meta) = fs::metadata(&canonical) else {
        h.update(b"nometa\0");
        return;
    };
    h.update(&meta.len().to_le_bytes());
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0u128, |d| d.as_nanos());
    h.update(&mtime_nanos.to_le_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        h.update(&meta.dev().to_le_bytes());
        h.update(&meta.ino().to_le_bytes());
    }
}

#[cfg(feature = "llvm-api")]
fn compute_link_key(
    triple: &str,
    opt_flag: &str,
    clang: &Path,
    lld_path: Option<&Path>,
    windows: Option<&WindowsLinkOptions>,
    unit_keys: &[String],
) -> String {
    let mut h = zil_base::FingerprintBuilder::new();
    h.update(b"zil-link-v2\0");
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(b"\0");
    h.update(&OBJECT_CACHE_CODEGEN_ABI.to_le_bytes());
    h.update(zil_llvm_api::LLVM_VERSION.as_bytes());
    h.update(b"\0");
    h.update(triple.as_bytes());
    h.update(b"\0");
    h.update(opt_flag.as_bytes());
    h.update(b"\0");
    update_tool_binary_identity(&mut h, clang);
    if let Some(lld) = lld_path {
        h.update(b"lld\0");
        update_tool_binary_identity(&mut h, lld);
    } else {
        h.update(b"nolld\0");
    }
    if let Some(w) = windows {
        h.update(b"win\0");
        update_tool_binary_identity(&mut h, &w.linker);
        h.update(&(w.import_libraries.len() as u64).to_le_bytes());
        for lib in &w.import_libraries {
            update_tool_binary_identity(&mut h, lib);
        }
    }
    h.update((unit_keys.len() as u64).to_le_bytes().as_slice());
    for k in unit_keys {
        h.update(k.as_bytes());
        h.update(b"\0");
    }
    h.digest().to_hex()
}

#[cfg(feature = "llvm-api")]
fn try_reuse_linked_output(cache_dir: &Path, output: &Path, expected_link_key: &str) -> bool {
    let meta_path = link_meta_path(cache_dir, output);
    let Ok(meta_txt) = fs::read_to_string(&meta_path) else {
        return false;
    };
    let mut recorded_key = None;
    let mut recorded_sha = None;
    for line in meta_txt.lines() {
        if let Some(v) = line.strip_prefix("link_key=") {
            recorded_key = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("output_sha256=") {
            recorded_sha = Some(v.trim());
        }
    }
    if recorded_key != Some(expected_link_key) {
        return false;
    }
    let Some(expected_sha) = recorded_sha else {
        return false;
    };
    let Ok(bytes) = fs::read(output) else {
        return false;
    };
    !bytes.is_empty() && sha256_hex(&bytes) == expected_sha
}

#[cfg(feature = "llvm-api")]
fn record_linked_output(cache_dir: &Path, output: &Path, link_key: &str, pid: u32, stage_seq: u64) {
    let Ok(bytes) = fs::read(output) else {
        return;
    };
    if bytes.is_empty() {
        return;
    }
    let out_sha = sha256_hex(&bytes);
    let meta_path = link_meta_path(cache_dir, output);
    let tmp_path = cache_dir.join(format!(".link.tmp.{pid}.{stage_seq}"));
    let content = format!("link_key={link_key}\noutput_sha256={out_sha}\n");
    if fs::write(&tmp_path, content).is_ok() && fs::rename(&tmp_path, &meta_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyBuildErrorKind {
    InfraError,
    Unsupported,
    Cancelled,
    ResourceLimit,
    SafeReject,
}

#[derive(Clone, Debug)]
pub struct BodyBuildError {
    pub message: String,
    pub unsupported: bool,
    pub kind: BodyBuildErrorKind,
}

impl BodyBuildError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unsupported: false,
            kind: BodyBuildErrorKind::SafeReject,
        }
    }

    pub(crate) fn infra(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unsupported: false,
            kind: BodyBuildErrorKind::InfraError,
        }
    }

    pub(crate) fn unsupported(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unsupported: true,
            kind: BodyBuildErrorKind::Unsupported,
        }
    }

    pub(crate) fn cancelled(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unsupported: false,
            kind: BodyBuildErrorKind::Cancelled,
        }
    }

    pub(crate) fn resource_limit(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unsupported: false,
            kind: BodyBuildErrorKind::ResourceLimit,
        }
    }
}

impl From<BodyEmitError> for BodyBuildError {
    fn from(e: BodyEmitError) -> Self {
        Self {
            message: e.message,
            unsupported: e.unsupported,
            kind: if e.unsupported {
                BodyBuildErrorKind::Unsupported
            } else {
                BodyBuildErrorKind::SafeReject
            },
        }
    }
}

static CACHE_STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct StageDirGuard {
    path: PathBuf,
}

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(feature = "llvm-api")]
fn receipt_to_json(receipt: &zil_llvm_api::Receipt) -> String {
    format!(
        "{{\"backend\":\"llvm-api\",\"llvm_version\":{},\"triple\":{},\"cpu\":{},\"features\":{},\"data_layout\":{},\"pipeline\":{},\"relocation\":{},\"code_model\":{},\"verify_before_after\":{},\"input_kind\":{},\"preflight_ns\":{},\"builder_ns\":{},\"parse_ns\":{},\"optimize_ns\":{},\"emit_ns\":{},\"total_ns\":{}}}",
        zil_base::json_string(&receipt.llvm_version),
        zil_base::json_string(&receipt.triple),
        zil_base::json_string(&receipt.cpu),
        zil_base::json_string(&receipt.features),
        zil_base::json_string(&receipt.data_layout),
        zil_base::json_string(&receipt.pipeline),
        zil_base::json_string(&receipt.relocation),
        zil_base::json_string(&receipt.code_model),
        receipt.verify_before_after,
        zil_base::json_string(&receipt.input_kind),
        receipt.preflight_ns,
        receipt.builder_ns,
        receipt.parse_ns,
        receipt.optimize_ns,
        receipt.emit_ns,
        receipt.total_ns,
    )
}

#[cfg(feature = "llvm-api")]
fn cache_hit_receipt_json(triple: &str, pipeline: &str) -> String {
    format!(
        "{{\"backend\":\"llvm-api\",\"llvm_version\":{},\"triple\":{},\"cpu\":\"x86-64\",\"features\":\"\",\"data_layout\":\"\",\"pipeline\":{},\"relocation\":\"PIC\",\"code_model\":\"default\",\"verify_before_after\":true,\"input_kind\":\"object-cache-hit\",\"preflight_ns\":0,\"builder_ns\":0,\"parse_ns\":0,\"optimize_ns\":0,\"emit_ns\":0,\"total_ns\":0}}",
        zil_base::json_string(zil_llvm_api::LLVM_VERSION),
        zil_base::json_string(triple),
        zil_base::json_string(pipeline),
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = zil_base::FingerprintBuilder::new();
    h.update(bytes);
    h.digest().to_hex()
}

/// Explicit backend codegen ABI version bound into object-cache keys and `.meta`
/// sidecars. Bump whenever `body_emit`, `body_structured`, `zil-llvm-api` builder
/// lowering, or machine object emission changes in a way that can alter output bytes.
#[cfg_attr(not(feature = "llvm-api"), allow(dead_code))]
pub const OBJECT_CACHE_CODEGEN_ABI: u32 = 33;

#[cfg(feature = "llvm-api")]
fn body_unit_cache_key(
    triple: &str,
    obj_ext: &str,
    pipeline: &str,
    body_fp: zil_base::Fingerprint,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
) -> String {
    let mut h = zil_base::FingerprintBuilder::new();
    h.update(b"zil-obj-cache-v5-body\0");
    h.update(OBJECT_CACHE_CODEGEN_ABI.to_le_bytes().as_slice());
    h.update(b"\0");
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(b"\0");
    h.update(zil_llvm_api::LLVM_VERSION.as_bytes());
    h.update(b"\0");
    h.update(triple.as_bytes());
    h.update(b"\0");
    h.update(obj_ext.as_bytes());
    h.update(b"\0");
    h.update(pipeline.as_bytes());
    h.update(b"\0cpu=x86-64|features=|reloc=PIC|cm=default|verify=true\0");
    if let Some(plan) = no_heap {
        h.update(b"no_heap=1\0");
        h.update(&plan.scope_slots.to_le_bytes());
        h.update(&plan.default_task_slots.to_le_bytes());
        h.update(&plan.task_slots.to_le_bytes());
        h.update(&plan.task_slot_bytes.to_le_bytes());
        h.update(&plan.group_slots.to_le_bytes());
    } else {
        h.update(b"no_heap=0\0");
    }
    h.update(&body_fp.0);
    h.digest().to_hex()
}

#[cfg(feature = "llvm-api")]
fn cache_meta_path(obj_cache_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.meta", obj_cache_path.display()))
}

#[cfg(feature = "llvm-api")]
fn format_cache_meta(
    key: &str,
    len: usize,
    obj_sha256: &str,
    llvm_version: &str,
    triple: &str,
    pipeline: &str,
) -> String {
    format!(
        "v4\nabi={OBJECT_CACHE_CODEGEN_ABI}\nkey={key}\nlen={len}\nsha256={obj_sha256}\nllvm={llvm_version}\ntriple={triple}\npipeline={pipeline}\n"
    )
}

fn has_valid_object_magic(bytes: &[u8], expected_triple: &str) -> bool {
    if expected_triple == ResolvedTarget::Wasm32Unknown.triple() {
        // WebAssembly relocatable object magic: \0asm + version 1
        bytes.len() >= 8 && &bytes[..4] == b"\0asm"
    } else if expected_triple.contains("windows") {
        // x86_64 Windows COFF header: IMAGE_FILE_MACHINE_AMD64 (0x8664 little-endian)
        bytes.len() >= 20 && bytes[0] == 0x64 && bytes[1] == 0x86
    } else {
        // ELF64 little-endian x86_64 (e_ident[4]=2, e_ident[5]=1, e_machine=62)
        bytes.len() >= 20
            && &bytes[..4] == b"\x7fELF"
            && bytes[4] == 2
            && bytes[5] == 1
            && bytes[18] == 62
            && bytes[19] == 0
    }
}

#[cfg(feature = "llvm-api")]
fn verify_cache_integrity(
    meta_text: &str,
    staged_bytes: &[u8],
    expected_key: &str,
    expected_llvm: &str,
    expected_triple: &str,
    expected_pipeline: &str,
) -> bool {
    let mut lines = meta_text.lines();
    if lines.next() != Some("v4") {
        return false;
    }
    let mut abi = None;
    let mut key = None;
    let mut len = None;
    let mut digest = None;
    let mut llvm = None;
    let mut triple = None;
    let mut pipeline = None;
    for line in lines {
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "abi" => abi = v.parse::<u32>().ok(),
                "key" => key = Some(v),
                "len" => len = v.parse::<usize>().ok(),
                "sha256" => digest = Some(v),
                "llvm" => llvm = Some(v),
                "triple" => triple = Some(v),
                "pipeline" => pipeline = Some(v),
                _ => {}
            }
        }
    }
    if abi != Some(OBJECT_CACHE_CODEGEN_ABI)
        || key != Some(expected_key)
        || llvm != Some(expected_llvm)
        || triple != Some(expected_triple)
        || pipeline != Some(expected_pipeline)
    {
        return false;
    }
    let Some(expected_len) = len else {
        return false;
    };
    if expected_len == 0 || staged_bytes.len() != expected_len {
        return false;
    }
    if !has_valid_object_magic(staged_bytes, expected_triple) {
        return false;
    }
    digest == Some(sha256_hex(staged_bytes).as_str())
}

#[cfg(feature = "llvm-api")]
fn stage_object_snapshot(src: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(err),
        Err(_) => fs::copy(src, dst).map(|_| ()),
    }
}

#[cfg(feature = "llvm-api")]
fn touch_cache_mtime(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().append(true).open(path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
}

#[cfg(feature = "llvm-api")]
fn should_scan_cache_budget(cache_dir: &Path, max_bytes: u64, cache_misses: usize) -> bool {
    let budget_file = cache_dir.join(".budget");
    let prev = fs::read_to_string(&budget_file)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok());
    let lowered = prev.is_none_or(|p| max_bytes < p);
    if lowered || prev != Some(max_bytes) {
        let _ = fs::write(&budget_file, max_bytes.to_string());
    }
    cache_misses > 0 || lowered
}

#[cfg(feature = "llvm-api")]
fn enforce_object_cache_budget(
    cache_dir: &Path,
    max_bytes: u64,
    obj_ext: &str,
    active_paths: &std::collections::HashSet<PathBuf>,
) -> (usize, u64, u64) {
    let start = std::time::Instant::now();
    let obj_suffix = format!(".{obj_ext}");
    let meta_suffix = format!(".{obj_ext}.meta");
    let Ok(read_dir) = fs::read_dir(cache_dir) else {
        return (0, 0, start.elapsed().as_nanos() as u64);
    };
    let now = std::time::SystemTime::now();
    let mut obj_entries: Vec<(String, std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let mut meta_map: std::collections::HashMap<String, (u64, std::time::SystemTime, PathBuf)> =
        std::collections::HashMap::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Never disturb per-build staging directories (`.stage-*`) or `.budget`.
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        // Opportunistically sweep stale abandoned temp files (> 120s old).
        if name.contains(".tmp.") {
            if now.duration_since(mtime).is_ok_and(|d| d.as_secs() > 120) {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if let Some(stem) = name.strip_suffix(&meta_suffix) {
            meta_map.insert(stem.to_owned(), (meta.len(), mtime, path));
        } else if let Some(stem) = name.strip_suffix(&obj_suffix) {
            obj_entries.push((stem.to_owned(), mtime, meta.len(), path));
        }
    }

    let mut total_bytes = 0u64;
    let mut candidates: Vec<(std::time::SystemTime, u64, PathBuf, Option<PathBuf>)> =
        Vec::with_capacity(obj_entries.len());
    for (stem, mtime, obj_sz, obj_path) in obj_entries {
        let (meta_sz, meta_path) = match meta_map.remove(&stem) {
            Some((sz, _, mp)) => (sz, Some(mp)),
            None => (0, None),
        };
        let entry_sz = obj_sz.saturating_add(meta_sz);
        total_bytes = total_bytes.saturating_add(entry_sz);
        if !active_paths.contains(&obj_path) {
            candidates.push((mtime, entry_sz, obj_path, meta_path));
        }
    }
    // Sweep orphan `.meta` files left in `meta_map` only when older than 120s.
    for (_, (_, mtime, mp)) in meta_map {
        if now.duration_since(mtime).is_ok_and(|d| d.as_secs() > 120) {
            let _ = fs::remove_file(mp);
        }
    }
    if total_bytes <= max_bytes {
        return (0, 0, start.elapsed().as_nanos() as u64);
    }
    let watermark = (max_bytes.saturating_mul(4)) / 5;
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    let mut evicted_entries = 0usize;
    let mut evicted_bytes = 0u64;
    for (_, entry_sz, obj_path, meta_path) in candidates {
        if total_bytes <= watermark {
            break;
        }
        if let Some(mp) = meta_path {
            let _ = fs::remove_file(mp);
        }
        if fs::remove_file(&obj_path).is_ok() {
            total_bytes = total_bytes.saturating_sub(entry_sz);
            evicted_entries += 1;
            evicted_bytes = evicted_bytes.saturating_add(entry_sz);
        }
    }
    (
        evicted_entries,
        evicted_bytes,
        start.elapsed().as_nanos() as u64,
    )
}

fn run_checked_command(mut cmd: Command, label: &str, tool: &Path) -> Result<(), BodyBuildError> {
    let out = cmd.output().map_err(|e| {
        BodyBuildError::new(format!(
            "failed to invoke {label} ({}): {e}",
            tool.display()
        ))
    })?;
    if !out.status.success() {
        return Err(BodyBuildError::new(format!(
            "{label} failed ({}):\nstdout: {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

/// Runs an external toolchain executable (`clang`, `wasm-ld`) and classifies both
/// spawn errors and non-zero exit statuses as `InfraError` (`E-CODEGEN-INFRA`),
/// distinguishing toolchain/environment failures from user source rejections.
fn run_checked_infra_command(
    mut cmd: Command,
    label: &str,
    tool: &Path,
) -> Result<(), BodyBuildError> {
    let out = cmd.output().map_err(|e| {
        BodyBuildError::infra(format!(
            "failed to invoke {label} ({}): {e}",
            tool.display()
        ))
    })?;
    if !out.status.success() {
        return Err(BodyBuildError::infra(format!(
            "{label} failed ({}):\nstdout: {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

fn link_windows_lld(
    clang: &Path,
    target_flag: &str,
    opt_flag: &str,
    mut obj_paths: Vec<PathBuf>,
    options: &BodyBuildOptions,
    windows: &WindowsLinkOptions,
    commands: &mut Vec<Vec<String>>,
) -> Result<(), BodyBuildError> {
    for (idx, c_src) in options.extra_c_sources.iter().enumerate() {
        let c_obj = PathBuf::from(format!("{}.c{idx}.obj", options.output.display()));
        let mut c_cmd = Command::new(clang);
        let c_argv = vec![
            clang.display().to_string(),
            target_flag.to_owned(),
            "-x".into(),
            "c".into(),
            opt_flag.into(),
            "-c".into(),
            c_src.display().to_string(),
            "-o".into(),
            c_obj.display().to_string(),
        ];
        c_cmd
            .arg(target_flag)
            .arg("-x")
            .arg("c")
            .arg(opt_flag)
            .arg("-c")
            .arg(c_src)
            .arg("-o")
            .arg(&c_obj);
        run_checked_command(c_cmd, "clang", clang)?;
        commands.push(c_argv);
        obj_paths.push(c_obj);
    }

    let out_arg = format!("/out:{}", options.output.display());
    let mut link_cmd = Command::new(&windows.linker);
    let mut link_argv = vec![
        windows.linker.display().to_string(),
        "/nologo".into(),
        "/subsystem:console".into(),
        out_arg.clone(),
    ];
    link_cmd
        .arg("/nologo")
        .arg("/subsystem:console")
        .arg(&out_arg);
    for obj in &obj_paths {
        link_cmd.arg(obj);
        link_argv.push(obj.display().to_string());
    }
    for lib in &windows.import_libraries {
        link_cmd.arg(lib);
        link_argv.push(lib.display().to_string());
    }
    run_checked_command(link_cmd, "linker", &windows.linker)?;
    commands.push(link_argv);
    Ok(())
}

fn query_tool_version(tool: &Path) -> String {
    Command::new(tool)
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .next()
                    .map(|l| l.trim().to_owned())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

fn check_cancelled(cancel: Option<&CancellationToken>, phase: &str) -> Result<(), BodyBuildError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        Err(BodyBuildError::cancelled(format!(
            "build cancelled ({phase})"
        )))
    } else {
        Ok(())
    }
}

fn compute_wasm_codegen_link_key(
    options: &BodyBuildOptions,
    spec: &WasmEntryBuildSpec,
    ir_sha256: &str,
    tool_version: &str,
) -> String {
    let mut h = zil_base::FingerprintBuilder::new();
    h.update(b"zil-wasm32-codegen-link-v1\0");
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(b"\0");
    h.update(ResolvedTarget::Wasm32Unknown.canonical_id().as_bytes());
    h.update(b"\0");
    h.update(spec.entry_name().as_bytes());
    h.update(b"\0");
    h.update(spec.abi().name().as_bytes());
    h.update(b"\0");
    h.update(options.backend.name().as_bytes());
    h.update(b"\0");
    h.update(WasmFeatureProfile::CPU.as_bytes());
    h.update(b"\0");
    h.update(WasmFeatureProfile::LLVM_FEATURES.as_bytes());
    h.update(b"\0Static\0");
    h.update(match options.optimization {
        Optimization::O0 => b"O0\0",
        Optimization::O2 => b"O2\0",
    });
    h.update(tool_version.as_bytes());
    h.update(b"\0");
    h.update(&spec.link_config().stack_size.to_le_bytes());
    h.update(&spec.link_config().input_window_cap.to_le_bytes());
    h.update(&WASM_VALIDATION_POLICY_VERSION.to_le_bytes());
    h.update(ir_sha256.as_bytes());
    h.digest().to_hex()
}

/// Exclusively creates a fresh `.zil-wasm-tmp-{pid}-{seq}` directory inside `out_parent`
/// using `fs::create_dir`, retrying with incremented sequence numbers on `AlreadyExists`.
/// Because the caller exclusively owns the created directory, the returned [`StageDirGuard`]
/// can never delete any pre-existing directory or files belonging to another build.
fn create_exclusive_wasm_temp_dir(
    out_parent: &Path,
    pid: u32,
) -> Result<(PathBuf, u64, StageDirGuard), BodyBuildError> {
    loop {
        let seq = CACHE_STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = out_parent.join(format!(".zil-wasm-tmp-{pid}-{seq}"));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                let guard = StageDirGuard {
                    path: candidate.clone(),
                };
                return Ok((candidate, seq, guard));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(BodyBuildError::infra(format!(
                    "failed to create exclusive private temp dir: {e}"
                )));
            }
        }
    }
}

/// Dedicated freestanding Wasm32 codegen, link, `wasmparser` pre-publish validation,
/// and single-commit-point atomic publication pipeline covering both `clang` and `llvm-api`.
fn build_verified_body_wasm32(
    verified: &VerifiedModule,
    options: &BodyBuildOptions,
) -> Result<BodyBuildOutput, BodyBuildError> {
    if !options.extra_c_sources.is_empty() {
        return Err(BodyBuildError::unsupported(
            "extra C sources are unsupported for wasm32-unknown-unknown",
        ));
    }
    if options.windows.is_some() {
        return Err(BodyBuildError::unsupported(
            "Windows link options are unsupported for wasm32-unknown-unknown",
        ));
    }
    let spec = options
        .wasm_entry
        .as_ref()
        .ok_or_else(|| BodyBuildError::new("wasm32 build missing verified entry specification"))?;
    if !spec.belongs_to(verified) {
        return Err(BodyBuildError::new(
            "wasm32 deployment specification does not belong to the supplied VerifiedModule",
        ));
    }

    let cancel = options.cancel.as_ref();
    check_cancelled(cancel, "before wasm32 codegen")?;

    let clang = options
        .clang
        .clone()
        .or_else(|| {
            std::env::var_os("ZIL_CLANG")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("clang"));

    // Resolve wasm-ld fresh per build request (never cached across requests).
    let wasm_ld = resolve_wasm_ld_path(options.wasm_ld.as_deref(), &clang).ok_or_else(|| {
        BodyBuildError::infra(
            "wasm-ld linker not found (checked ZIL_WASM_LD, clang sibling dir, and PATH)",
        )
    })?;
    let wasm_ld_version = query_tool_version(&wasm_ld);

    let out_parent = options
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(out_parent)
        .map_err(|e| BodyBuildError::infra(format!("failed to create output directory: {e}")))?;

    // Exclusive private temporary directory on the SAME filesystem as `options.output`
    // for atomic rename. Created strictly with `fs::create_dir` so pre-existing
    // directories (e.g., after PID reuse or shared output dirs) are never adopted
    // or deleted by `StageDirGuard`.
    let pid = std::process::id();
    let (temp_dir, seq, _temp_guard) = create_exclusive_wasm_temp_dir(out_parent, pid)?;

    let emit_started = std::time::Instant::now();
    let plan = prepare_verified_body_units_for_wasm32(verified, spec.deployment())?;
    let ir = plan.emit_unit_ir(0)?;
    let emit_ns = emit_started.elapsed().as_nanos() as u64;
    let ir_sha256 = sha256_hex(ir.as_bytes());
    check_cancelled(cancel, "after wasm32 IR emit")?;

    let temp_ll = temp_dir.join("unit.ll");
    let temp_obj = temp_dir.join("unit.o");
    let temp_wasm = temp_dir.join("module.wasm");

    let opt_flag = match options.optimization {
        Optimization::O0 => "-O0",
        Optimization::O2 => "-O2",
    };
    let opt_name = match options.optimization {
        Optimization::O0 => "O0",
        Optimization::O2 => "O2",
    };
    let triple = ResolvedTarget::Wasm32Unknown.triple();

    let mut commands = Vec::new();
    #[cfg_attr(not(feature = "llvm-api"), allow(unused_mut))]
    let mut object_reports = Vec::new();
    let tool_version: String;

    match options.backend {
        NativeBackend::Clang => {
            fs::write(&temp_ll, &ir)
                .map_err(|e| BodyBuildError::infra(format!("failed to write temp IR: {e}")))?;
            let clang_version = query_tool_version(&clang);
            tool_version = format!("{clang_version}; {wasm_ld_version}");
            let target_flag = format!("--target={triple}");
            let mut cmd = Command::new(&clang);
            let mut argv = vec![
                clang.display().to_string(),
                target_flag.clone(),
                "-ffreestanding".into(),
                "-fno-builtin".into(),
                "-fno-pic".into(),
            ];
            cmd.arg(&target_flag)
                .arg("-ffreestanding")
                .arg("-fno-builtin")
                .arg("-fno-pic");
            for flag in WasmFeatureProfile::CLANG_FLAGS {
                cmd.arg(flag);
                argv.push((*flag).to_owned());
            }
            cmd.arg("-x")
                .arg("ir")
                .arg(opt_flag)
                .arg("-c")
                .arg(&temp_ll)
                .arg("-o")
                .arg(&temp_obj);
            argv.extend([
                "-x".into(),
                "ir".into(),
                opt_flag.into(),
                "-c".into(),
                temp_ll.display().to_string(),
                "-o".into(),
                temp_obj.display().to_string(),
            ]);
            run_checked_infra_command(cmd, "clang", &clang)?;
            commands.push(argv);
            let obj_bytes = fs::read(&temp_obj).map_err(|e| {
                BodyBuildError::infra(format!("failed to read temp wasm object: {e}"))
            })?;
            if !has_valid_object_magic(&obj_bytes, triple) {
                return Err(BodyBuildError::infra(
                    "clang produced an invalid wasm32 relocatable object (missing \\0asm magic)",
                ));
            }
        }
        NativeBackend::LlvmApi => {
            #[cfg(feature = "llvm-api")]
            {
                let api_opt = match options.optimization {
                    Optimization::O0 => zil_llvm_api::Optimization::O0,
                    Optimization::O2 => zil_llvm_api::Optimization::O2,
                };
                let structured =
                    crate::body_structured::build_structured_module(&ir, triple, "wasm32-unit-0")
                        .map_err(|e| {
                        BodyBuildError::infra(format!(
                            "zil-llvm-api wasm32 structured build failed: {}",
                            e.message
                        ))
                    })?;
                let api_config = zil_llvm_api::Config::wasm32_mvp(api_opt);
                let is_cancelled = || cancel.is_some_and(CancellationToken::is_cancelled);
                let object = zil_llvm_api::compile_module(&structured, &api_config, &is_cancelled)
                    .map_err(|e| match e.kind {
                        zil_llvm_api::ErrorKind::Unsupported => BodyBuildError::unsupported(
                            format!("zil-llvm-api wasm32 unsupported: {e}"),
                        ),
                        zil_llvm_api::ErrorKind::Cancelled => {
                            BodyBuildError::cancelled(format!("zil-llvm-api wasm32 cancelled: {e}"))
                        }
                        _ => BodyBuildError::infra(format!("zil-llvm-api wasm32 failed: {e}")),
                    })?;
                if !has_valid_object_magic(&object.bytes, triple) {
                    return Err(BodyBuildError::infra(
                        "zil-llvm-api produced an invalid wasm32 relocatable object (missing \\0asm magic)",
                    ));
                }
                fs::write(&temp_obj, &object.bytes).map_err(|e| {
                    BodyBuildError::infra(format!("failed to write temp wasm object: {e}"))
                })?;
                tool_version = format!("LLVM {}; {wasm_ld_version}", object.receipt.llvm_version);
                object_reports.push(receipt_to_json(&object.receipt));
            }
            #[cfg(not(feature = "llvm-api"))]
            {
                let _ = (&wasm_ld_version, &temp_ll, &temp_obj, &temp_wasm, opt_flag);
                return Err(BodyBuildError::unsupported(
                    "llvm-api backend is not enabled in this build",
                ));
            }
        }
    }

    check_cancelled(cancel, "after wasm32 object compile")?;

    let link_started = std::time::Instant::now();
    let stack_arg = format!("stack-size={}", spec.link_config().stack_size);
    let mut link_cmd = Command::new(&wasm_ld);
    let mut link_argv = vec![
        wasm_ld.display().to_string(),
        "--no-entry".into(),
        "--stack-first".into(),
        "-z".into(),
        stack_arg.clone(),
        "--no-growable-memory".into(),
        "--gc-sections".into(),
        "--error-unresolved-symbols".into(),
        "--export-memory".into(),
        opt_flag.into(),
    ];
    link_cmd
        .arg("--no-entry")
        .arg("--stack-first")
        .arg("-z")
        .arg(&stack_arg)
        .arg("--no-growable-memory")
        .arg("--gc-sections")
        .arg("--error-unresolved-symbols")
        .arg("--export-memory")
        .arg(opt_flag);
    for export_name in spec.abi().exported_functions() {
        let flag = format!("--export={export_name}");
        link_cmd.arg(&flag);
        link_argv.push(flag);
    }
    link_cmd.arg(&temp_obj).arg("-o").arg(&temp_wasm);
    link_argv.push(temp_obj.display().to_string());
    link_argv.push("-o".into());
    link_argv.push(temp_wasm.display().to_string());
    run_checked_infra_command(link_cmd, "wasm-ld", &wasm_ld)?;
    commands.push(link_argv);
    let link_ns = link_started.elapsed().as_nanos() as u64;

    check_cancelled(cancel, "after wasm-ld link")?;

    // Pre-publish validation of the temporary `.wasm` using locked `wasmparser 0.240.0`.
    let wasm_bytes = fs::read(&temp_wasm)
        .map_err(|e| BodyBuildError::infra(format!("failed to read temp wasm output: {e}")))?;
    let validation =
        validate_wasm32_module(&wasm_bytes, spec.abi(), WasmValidationBudget::default()).map_err(
            |e| match e {
                WasmValidationError::ResourceLimit(msg) => BodyBuildError::resource_limit(msg),
                WasmValidationError::InvalidModule(msg) => BodyBuildError::infra(msg),
            },
        )?;
    let wasm_sha256 = sha256_hex(&wasm_bytes);
    let codegen_link_key = compute_wasm_codegen_link_key(options, spec, &ir_sha256, &tool_version);

    // If IR output was explicitly requested, write to an exclusive per-build immutable
    // version directory BEFORE the single atomic `.wasm` commit rename so:
    // 1. Distinct IRs that optimize to identical `.wasm` bytes never collide or mismatch
    //    their receipt `(ir_path, ir_sha256)`.
    // 2. Failure/cancellation cleanup can ONLY remove the directory exclusively created
    //    by this build attempt, never deleting any previously published `.ll` artifact.
    let mut published_ir_path: Option<PathBuf> = None;
    let mut owned_ir_dir: Option<PathBuf> = None;
    if options.emit_ir_file {
        let stem = options
            .output
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("module");
        let ver_dir = loop {
            let ir_seq = CACHE_STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate = out_parent.join(format!(
                ".zil-ir-{}-{}-{pid}-{ir_seq}",
                &wasm_sha256[..16],
                &ir_sha256[..16]
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(BodyBuildError::infra(format!(
                        "failed to create exclusive immutable IR directory: {e}"
                    )));
                }
            }
        };
        owned_ir_dir = Some(ver_dir.clone());
        let ver_ir = ver_dir.join(format!("{stem}.ll"));
        let tmp_ver_ir = ver_dir.join(format!(".{stem}.ll.tmp.{pid}.{seq}"));
        if let Err(e) = fs::write(&tmp_ver_ir, &ir) {
            let _ = fs::remove_dir_all(&ver_dir);
            return Err(BodyBuildError::infra(format!(
                "failed to stage versioned LLVM IR: {e}"
            )));
        }
        if let Err(e) = fs::rename(&tmp_ver_ir, &ver_ir) {
            let _ = fs::remove_dir_all(&ver_dir);
            return Err(BodyBuildError::infra(format!(
                "failed to finalize versioned LLVM IR: {e}"
            )));
        }
        published_ir_path = Some(ver_ir);
    }

    // FINAL cancellation check strictly BEFORE the single atomic commit point.
    if let Err(err) = check_cancelled(cancel, "before atomic wasm publish") {
        if let Some(dir) = owned_ir_dir {
            let _ = fs::remove_dir_all(dir);
        }
        return Err(err);
    }

    // SINGLE ATOMIC COMMIT POINT: replace final `.wasm` on the same filesystem.
    // Once this rename succeeds, the build is committed and cancellation is no longer reported.
    if let Err(e) = fs::rename(&temp_wasm, &options.output) {
        if let Some(dir) = owned_ir_dir {
            let _ = fs::remove_dir_all(dir);
        }
        return Err(BodyBuildError::infra(format!(
            "failed to atomically publish wasm output {}: {e}",
            options.output.display()
        )));
    }

    let receipt = WasmBuildReceipt {
        target: ResolvedTarget::Wasm32Unknown.canonical_id().to_owned(),
        entry: spec.entry_name().to_owned(),
        abi: spec.abi().name().to_owned(),
        backend: options.backend.name().to_owned(),
        cpu: WasmFeatureProfile::CPU.to_owned(),
        features: WasmFeatureProfile::LLVM_FEATURES.to_owned(),
        relocation: ResolvedTarget::Wasm32Unknown
            .reloc_model()
            .as_str()
            .to_owned(),
        optimization: opt_name.to_owned(),
        tool_version,
        stack_size: spec.link_config().stack_size,
        input_window_cap: matches!(spec.abi(), WasmAbiKind::BytesV1)
            .then_some(spec.link_config().input_window_cap),
        wasm_sha256,
        ir_path: published_ir_path.clone(),
        ir_sha256: published_ir_path.as_ref().map(|_| ir_sha256),
        codegen_link_key,
        validation,
    };

    Ok(BodyBuildOutput {
        ir: if options.emit_ir_file {
            ir
        } else {
            String::new()
        },
        ir_path: published_ir_path.unwrap_or_default(),
        commands,
        object_reports,
        wasm_receipt: Some(receipt),
        actual_units: 1,
        cache_hits: 0,
        cache_misses: 0,
        cache_evicted_entries: 0,
        cache_evicted_bytes: 0,
        cache_evict_ns: 0,
        emit_ns,
        link_ns,
        link_skipped: false,
    })
}

/// Emits LLVM 23 IR from `verified` and compiles/links a native executable or Wasm32 module.
///
/// For `wasm32-unknown-unknown`, executes the dedicated freestanding single-CGU
/// build/link/`wasmparser`-validation/single-commit-point pipeline.
/// For native x86_64 targets with `NativeBackend::LlvmApi`, partitions into CGUs,
/// compiles through `zil-llvm-api`, and links with `clang` / `lld-link`.
pub fn build_verified_body(
    verified: &VerifiedModule,
    options: &BodyBuildOptions,
) -> Result<BodyBuildOutput, BodyBuildError> {
    if options.target.triple == ResolvedTarget::Wasm32Unknown.triple() {
        return build_verified_body_wasm32(verified, options);
    }
    let triple = options.target.triple.as_str();
    let is_windows = triple.contains("windows");
    let obj_ext = if is_windows { "obj" } else { "o" };
    let entry = options.entry.as_deref();
    let ir_path = PathBuf::from(format!("{}.ll", options.output.display()));
    if let Some(parent) = ir_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| BodyBuildError::new(format!("failed to create output directory: {e}")))?;
    }

    let clang = options
        .clang
        .clone()
        .or_else(|| {
            std::env::var_os("ZIL_CLANG")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("clang"));
    let target_flag = format!("--target={triple}");
    let opt_flag = match options.optimization {
        Optimization::O0 => "-O0",
        Optimization::O2 => "-O2",
    };

    match options.backend {
        NativeBackend::LlvmApi => {
            #[cfg(feature = "llvm-api")]
            {
                let requested = options.codegen_units.max(1);
                let emit_started = std::time::Instant::now();
                let plan = prepare_verified_body_units_with_options(
                    verified,
                    options.emit_c_main,
                    requested,
                    entry,
                    triple,
                    options.no_heap_async_storage,
                    options.test_harness,
                )?;
                let actual_units = plan.actual_units();
                let pre_emitted_irs: Option<Vec<String>> = if options.emit_ir_file {
                    Some(plan.emit_all_units_ir()?)
                } else {
                    None
                };
                let ir = if let Some(ref unit_irs) = pre_emitted_irs {
                    let text = if actual_units == 1 {
                        unit_irs[0].clone()
                    } else {
                        unit_irs.join("\n; --- unit boundary ---\n")
                    };
                    fs::write(&ir_path, &text).map_err(|e| {
                        BodyBuildError::new(format!("failed to write LLVM IR: {e}"))
                    })?;
                    text
                } else {
                    String::new()
                };
                let prepare_ns = emit_started.elapsed().as_nanos() as u64;

                let cache_dir = options.object_cache.as_deref();
                let pid = std::process::id();
                let stage_seq = CACHE_STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let stage_guard = if let Some(dir) = cache_dir {
                    fs::create_dir_all(dir).map_err(|e| {
                        BodyBuildError::new(format!(
                            "failed to create object cache directory {}: {e}",
                            dir.display()
                        ))
                    })?;
                    let stage_dir = dir.join(format!(".stage-{pid}-{stage_seq}"));
                    fs::create_dir_all(&stage_dir).map_err(|e| {
                        BodyBuildError::new(format!(
                            "failed to create object cache staging directory {}: {e}",
                            stage_dir.display()
                        ))
                    })?;
                    Some(StageDirGuard { path: stage_dir })
                } else {
                    None
                };
                let stage_dir_ref = stage_guard.as_ref().map(|g| g.path.as_path());

                let api_opt = match options.optimization {
                    Optimization::O0 => zil_llvm_api::Optimization::O0,
                    Optimization::O2 => zil_llvm_api::Optimization::O2,
                };
                let pipeline_id = zil_llvm_api::pipeline_identity(
                    api_opt,
                    zil_llvm_api::FunctionMerging::Disabled,
                );
                let jobs = options.codegen_jobs.clamp(1, actual_units);

                struct UnitCompiled {
                    /// Canonical cache key when `cache_dir` is enabled.
                    cache_key: Option<String>,
                    /// Canonical cache entry path in `cache_dir` (for active-set protection during LRU).
                    cache_entry_path: Option<PathBuf>,
                    /// Private hard-linked/staged object path safe from concurrent cross-process eviction.
                    staged_path: Option<PathBuf>,
                    /// In-memory bytes when `cache_dir` is disabled (or staging fallback).
                    bytes: Vec<u8>,
                    report: String,
                    cache_hit: bool,
                }
                struct DirtyUnit {
                    idx: usize,
                    cache_info: Option<(String, PathBuf, PathBuf)>,
                    staged_target: Option<PathBuf>,
                }

                // Phase 1: Check object cache directly from Body-IR CGU fingerprints BEFORE
                // emitting any LLVM IR. Cache-hit CGUs pay zero IR formatting or LLVM cost!
                enum ProbeResult {
                    Hit(UnitCompiled),
                    Miss(DirtyUnit),
                }
                let probe_unit = |idx: usize| -> ProbeResult {
                    let cache_info = cache_dir.map(|dir| {
                        let body_fp = plan.unit_body_fingerprint(idx);
                        let key = body_unit_cache_key(
                            triple,
                            obj_ext,
                            pipeline_id,
                            body_fp,
                            options.no_heap_async_storage,
                        );
                        let cp = dir.join(format!("{key}.{obj_ext}"));
                        let mp = cache_meta_path(&cp);
                        (key, cp, mp)
                    });
                    let staged_target =
                        stage_dir_ref.map(|sd| sd.join(format!("u{idx}.{obj_ext}")));

                    // Pin a private hard-link snapshot BEFORE verifying integrity so a
                    // concurrent process running LRU eviction cannot unlink our link input.
                    if let (Some((key, cp, mp)), Some(staged)) =
                        (cache_info.as_ref(), staged_target.as_ref())
                        && stage_object_snapshot(cp, staged).is_ok()
                    {
                        let verified_ok = fs::read_to_string(mp)
                            .ok()
                            .zip(fs::read(staged).ok())
                            .is_some_and(|(meta_txt, bytes)| {
                                verify_cache_integrity(
                                    &meta_txt,
                                    &bytes,
                                    key,
                                    zil_llvm_api::LLVM_VERSION,
                                    triple,
                                    pipeline_id,
                                )
                            });
                        if verified_ok {
                            touch_cache_mtime(cp);
                            return ProbeResult::Hit(UnitCompiled {
                                cache_key: Some(key.clone()),
                                cache_entry_path: Some(cp.clone()),
                                staged_path: Some(staged.clone()),
                                bytes: Vec::new(),
                                report: cache_hit_receipt_json(triple, pipeline_id),
                                cache_hit: true,
                            });
                        } else {
                            // Corrupt or mismatched cache entry: drop staged copy and
                            // best-effort purge corrupt entry, then recompile cleanly.
                            let _ = fs::remove_file(staged);
                            let _ = fs::remove_file(mp);
                            let _ = fs::remove_file(cp);
                        }
                    }

                    ProbeResult::Miss(DirtyUnit {
                        idx,
                        cache_info,
                        staged_target,
                    })
                };

                let mut hit_slots: Vec<Option<Result<UnitCompiled, String>>> =
                    (0..actual_units).map(|_| None).collect();
                let mut dirty_units: Vec<DirtyUnit> = Vec::new();
                if cache_dir.is_some() && jobs > 1 && actual_units > 2 {
                    let probe_slots: Vec<std::sync::Mutex<Option<ProbeResult>>> = (0..actual_units)
                        .map(|_| std::sync::Mutex::new(None))
                        .collect();
                    let next_probe = std::sync::atomic::AtomicUsize::new(0);
                    std::thread::scope(|s| {
                        for _ in 0..jobs {
                            s.spawn(|| {
                                loop {
                                    let idx = next_probe
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    if idx >= actual_units {
                                        break;
                                    }
                                    let res = probe_unit(idx);
                                    if let Ok(mut guard) = probe_slots[idx].lock() {
                                        *guard = Some(res);
                                    }
                                }
                            });
                        }
                    });
                    for (idx, slot) in probe_slots.into_iter().enumerate() {
                        match slot
                            .into_inner()
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| probe_unit(idx))
                        {
                            ProbeResult::Hit(hit) => hit_slots[idx] = Some(Ok(hit)),
                            ProbeResult::Miss(dirty) => dirty_units.push(dirty),
                        }
                    }
                } else {
                    for (idx, hit_slot) in hit_slots.iter_mut().enumerate() {
                        match probe_unit(idx) {
                            ProbeResult::Hit(hit) => *hit_slot = Some(Ok(hit)),
                            ProbeResult::Miss(dirty) => dirty_units.push(dirty),
                        }
                    }
                }

                // Phase 2: Lazily emit LLVM IR and compile ONLY dirty (cache-miss) CGUs,
                // reusing one LLVMTargetMachine (`WorkerSession`) per worker thread!
                let lazy_emit_ns = std::sync::atomic::AtomicU64::new(0);
                let compile_dirty_unit = |worker: &zil_llvm_api::WorkerSession,
                                          dirty: &DirtyUnit|
                 -> Result<UnitCompiled, String> {
                    let idx = dirty.idx;
                    let owned_ir: String;
                    let unit_ir: &str = if let Some(ref irs) = pre_emitted_irs {
                        &irs[idx]
                    } else {
                        let t_emit = std::time::Instant::now();
                        owned_ir = plan
                            .emit_unit_ir(idx)
                            .map_err(|e| format!("unit {idx} IR emit failed: {}", e.message))?;
                        lazy_emit_ns.fetch_add(
                            t_emit.elapsed().as_nanos() as u64,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        &owned_ir
                    };
                    let structured = crate::body_structured::build_structured_module(
                        unit_ir,
                        triple,
                        &format!("unit-{idx}"),
                    )
                    .map_err(|e| {
                        format!(
                            "zil-llvm-api unit {idx} structured build failed: {}",
                            e.message
                        )
                    })?;
                    let is_cancelled = || {
                        options
                            .cancel
                            .as_ref()
                            .is_some_and(CancellationToken::is_cancelled)
                    };
                    let object = worker
                        .compile_module(&structured, &is_cancelled)
                        .map_err(|e| format!("zil-llvm-api unit {idx} failed: {e}"))?;
                    let mut cache_entry_path = None;
                    let mut staged_path = None;
                    let mut unit_key_owned = None;
                    if let (Some((key, cp, mp)), Some(staged)) =
                        (dirty.cache_info.as_ref(), dirty.staged_target.as_ref())
                    {
                        unit_key_owned = Some(key.clone());
                        let obj_sha = sha256_hex(&object.bytes);
                        let meta_text = format_cache_meta(
                            key,
                            object.bytes.len(),
                            &obj_sha,
                            &object.receipt.llvm_version,
                            &object.receipt.triple,
                            &object.receipt.pipeline,
                        );
                        let tmp_obj =
                            cp.with_extension(format!("{obj_ext}.tmp.{pid}.{stage_seq}.{idx}"));
                        let tmp_meta =
                            PathBuf::from(format!("{}.tmp.{pid}.{stage_seq}.{idx}", mp.display()));
                        if fs::write(&tmp_obj, &object.bytes).is_ok() {
                            // Pin our private staged hard-link BEFORE publishing into
                            // cache_dir so neither concurrent eviction nor Windows rename
                            // contention can ever disrupt this build's link input.
                            if stage_object_snapshot(&tmp_obj, staged).is_ok() {
                                staged_path = Some(staged.clone());
                            }
                            // Publish `.meta` BEFORE `.o` so concurrent readers never
                            // observe an object file whose paired `.meta` is missing.
                            let meta_published = fs::write(&tmp_meta, &meta_text).is_ok()
                                && fs::rename(&tmp_meta, mp).is_ok();
                            if !meta_published {
                                let _ = fs::remove_file(&tmp_meta);
                            }
                            if meta_published && fs::rename(&tmp_obj, cp).is_ok() {
                                cache_entry_path = Some(cp.clone());
                            } else {
                                let _ = fs::remove_file(&tmp_obj);
                            }
                        }
                        if staged_path.is_none() && fs::write(staged, &object.bytes).is_ok() {
                            staged_path = Some(staged.clone());
                        }
                    }
                    let bytes = if staged_path.is_some() {
                        Vec::new()
                    } else {
                        object.bytes
                    };
                    Ok(UnitCompiled {
                        cache_key: unit_key_owned,
                        cache_entry_path,
                        staged_path,
                        bytes,
                        report: receipt_to_json(&object.receipt),
                        cache_hit: false,
                    })
                };

                let results: Vec<std::sync::Mutex<Option<Result<UnitCompiled, String>>>> =
                    hit_slots.into_iter().map(std::sync::Mutex::new).collect();
                let dirty_count = dirty_units.len();
                let api_config = zil_llvm_api::Config::x86_64(triple, api_opt);
                if dirty_count == 1 || (dirty_count > 1 && jobs <= 1) {
                    let worker = zil_llvm_api::WorkerSession::new(
                        &api_config,
                        zil_llvm_api::FunctionMerging::Disabled,
                    )
                    .map_err(|e| BodyBuildError::new(format!("zil-llvm-api init failed: {e}")))?;
                    for dirty in &dirty_units {
                        let compiled = compile_dirty_unit(&worker, dirty);
                        if let Ok(mut slot) = results[dirty.idx].lock() {
                            *slot = Some(compiled);
                        }
                    }
                } else if dirty_count > 1 {
                    let worker_count = jobs.min(dirty_count);
                    let next_dirty = std::sync::atomic::AtomicUsize::new(0);
                    std::thread::scope(|s| {
                        for _ in 0..worker_count {
                            s.spawn(|| {
                                let worker = match zil_llvm_api::WorkerSession::new(
                                    &api_config,
                                    zil_llvm_api::FunctionMerging::Disabled,
                                ) {
                                    Ok(w) => w,
                                    Err(e) => {
                                        let msg = format!("zil-llvm-api init failed: {e}");
                                        loop {
                                            let di = next_dirty
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            if di >= dirty_count {
                                                break;
                                            }
                                            if let Ok(mut slot) =
                                                results[dirty_units[di].idx].lock()
                                            {
                                                *slot = Some(Err(msg.clone()));
                                            }
                                        }
                                        return;
                                    }
                                };
                                loop {
                                    let di = next_dirty
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    if di >= dirty_count {
                                        break;
                                    }
                                    let dirty = &dirty_units[di];
                                    let compiled = compile_dirty_unit(&worker, dirty);
                                    if let Ok(mut slot) = results[dirty.idx].lock() {
                                        *slot = Some(compiled);
                                    }
                                }
                            });
                        }
                    });
                }
                let emit_ns = prepare_ns
                    + lazy_emit_ns.load(std::sync::atomic::Ordering::Relaxed)
                        / (jobs.min(dirty_count.max(1)) as u64);

                let mut obj_paths = Vec::with_capacity(actual_units);
                let mut temp_obj_paths = Vec::new();
                let mut active_cache_paths = std::collections::HashSet::new();
                let mut unit_cache_keys = Vec::with_capacity(actual_units);
                let mut object_reports = Vec::with_capacity(actual_units);
                let mut cache_hits = 0usize;
                let mut cache_misses = 0usize;
                for (idx, slot) in results.into_iter().enumerate() {
                    let unit = slot
                        .into_inner()
                        .ok()
                        .flatten()
                        .ok_or_else(|| {
                            BodyBuildError::new(format!(
                                "missing compilation result for unit {idx}"
                            ))
                        })?
                        .map_err(BodyBuildError::new)?;
                    if unit.cache_hit {
                        cache_hits += 1;
                    } else if cache_dir.is_some() {
                        cache_misses += 1;
                    }
                    if let Some(k) = unit.cache_key {
                        unit_cache_keys.push(k);
                    }
                    if let Some(cp) = unit.cache_entry_path {
                        active_cache_paths.insert(cp);
                    }
                    if let Some(sp) = unit.staged_path {
                        obj_paths.push(sp);
                    } else {
                        let obj_path = if actual_units == 1 {
                            PathBuf::from(format!("{}.{obj_ext}", options.output.display()))
                        } else {
                            PathBuf::from(format!("{}.u{idx}.{obj_ext}", options.output.display()))
                        };
                        fs::write(&obj_path, &unit.bytes).map_err(|e| {
                            BodyBuildError::new(format!(
                                "failed to write object file {}: {e}",
                                obj_path.display()
                            ))
                        })?;
                        temp_obj_paths.push(obj_path.clone());
                        obj_paths.push(obj_path);
                    }
                    object_reports.push(unit.report);
                }

                let resolved_lld = if !is_windows && !triple.contains("apple") {
                    resolve_sibling_lld(&clang)
                } else {
                    None
                };
                let link_key = if cache_dir.is_some()
                    && options.extra_c_sources.is_empty()
                    && unit_cache_keys.len() == actual_units
                {
                    Some(compute_link_key(
                        triple,
                        opt_flag,
                        &clang,
                        resolved_lld.as_deref(),
                        if is_windows {
                            options.windows.as_ref()
                        } else {
                            None
                        },
                        &unit_cache_keys,
                    ))
                } else {
                    None
                };

                let mut commands = Vec::new();
                let link_started = std::time::Instant::now();
                let mut link_skipped = false;
                if let (Some(dir), Some(lk)) = (cache_dir, link_key.as_deref())
                    && cache_misses == 0
                    && cache_hits == actual_units
                    && try_reuse_linked_output(dir, &options.output, lk)
                {
                    link_skipped = true;
                } else {
                    if is_windows && let Some(windows) = &options.windows {
                        link_windows_lld(
                            &clang,
                            &target_flag,
                            opt_flag,
                            obj_paths,
                            options,
                            windows,
                            &mut commands,
                        )?;
                    } else {
                        let mut cmd = Command::new(&clang);
                        let mut argv = vec![
                            clang.display().to_string(),
                            target_flag.clone(),
                            opt_flag.into(),
                        ];
                        cmd.arg(&target_flag).arg(opt_flag);
                        if let Some(lld_path) = &resolved_lld {
                            let ld_flag = format!("--ld-path={}", lld_path.display());
                            cmd.arg(&ld_flag);
                            argv.push(ld_flag);
                        }
                        for obj_path in &obj_paths {
                            cmd.arg(obj_path);
                            argv.push(obj_path.display().to_string());
                        }
                        for c_src in &options.extra_c_sources {
                            cmd.arg(c_src);
                            argv.push(c_src.display().to_string());
                        }
                        cmd.arg("-o").arg(&options.output);
                        argv.push("-o".into());
                        argv.push(options.output.display().to_string());
                        if is_windows {
                            cmd.arg("-llegacy_stdio_definitions")
                                .arg("-lws2_32")
                                .arg("-luser32")
                                .arg("-lgdi32");
                            argv.push("-llegacy_stdio_definitions".into());
                            argv.push("-lws2_32".into());
                            argv.push("-luser32".into());
                            argv.push("-lgdi32".into());
                        } else if !triple.contains("apple") {
                            cmd.arg("-lm");
                            argv.push("-lm".into());
                        }
                        run_checked_command(cmd, "linker", &clang)?;
                        commands.push(argv);
                    }
                    if let (Some(dir), Some(lk)) = (cache_dir, link_key.as_deref()) {
                        record_linked_output(dir, &options.output, lk, pid, stage_seq);
                    }
                }
                let link_ns = link_started.elapsed().as_nanos() as u64;
                // Release our private hard-link staging directory immediately after linking.
                drop(stage_guard);
                for tmp_obj in temp_obj_paths {
                    let _ = fs::remove_file(tmp_obj);
                }
                let (cache_evicted_entries, cache_evicted_bytes, cache_evict_ns) = if let Some(dir) =
                    cache_dir
                    && let Some(max_bytes) = options.object_cache_max_bytes
                    && max_bytes > 0
                    && should_scan_cache_budget(dir, max_bytes, cache_misses)
                {
                    enforce_object_cache_budget(dir, max_bytes, obj_ext, &active_cache_paths)
                } else {
                    (0, 0, 0)
                };
                Ok(BodyBuildOutput {
                    ir,
                    ir_path,
                    commands,
                    object_reports,
                    wasm_receipt: None,
                    actual_units,
                    cache_hits,
                    cache_misses,
                    cache_evicted_entries,
                    cache_evicted_bytes,
                    cache_evict_ns,
                    emit_ns,
                    link_ns,
                    link_skipped,
                })
            }
            #[cfg(not(feature = "llvm-api"))]
            {
                let _ = (obj_ext, target_flag, opt_flag, clang, is_windows);
                Err(BodyBuildError::new(
                    "llvm-api backend is not enabled in this build",
                ))
            }
        }
        NativeBackend::Clang => {
            let emit_started = std::time::Instant::now();
            let ir = emit_verified_body_units_with_options_for_target(
                verified,
                options.emit_c_main,
                1,
                entry,
                triple,
                options.no_heap_async_storage,
                options.test_harness,
            )?
            .pop()
            .unwrap_or_default();
            let emit_ns = emit_started.elapsed().as_nanos() as u64;
            fs::write(&ir_path, &ir)
                .map_err(|e| BodyBuildError::new(format!("failed to write LLVM IR: {e}")))?;
            let mut commands = Vec::new();
            let link_started = std::time::Instant::now();
            if is_windows && let Some(windows) = &options.windows {
                let obj_path = PathBuf::from(format!("{}.{obj_ext}", options.output.display()));
                let mut compile_cmd = Command::new(&clang);
                let compile_argv = vec![
                    clang.display().to_string(),
                    target_flag.clone(),
                    "-x".into(),
                    "ir".into(),
                    opt_flag.into(),
                    "-c".into(),
                    ir_path.display().to_string(),
                    "-o".into(),
                    obj_path.display().to_string(),
                ];
                compile_cmd
                    .arg(&target_flag)
                    .arg("-x")
                    .arg("ir")
                    .arg(opt_flag)
                    .arg("-c")
                    .arg(&ir_path)
                    .arg("-o")
                    .arg(&obj_path);
                run_checked_command(compile_cmd, "clang", &clang)?;
                commands.push(compile_argv);
                link_windows_lld(
                    &clang,
                    &target_flag,
                    opt_flag,
                    vec![obj_path],
                    options,
                    windows,
                    &mut commands,
                )?;
            } else {
                let mut cmd = Command::new(&clang);
                let mut argv = vec![
                    clang.display().to_string(),
                    target_flag.clone(),
                    "-x".into(),
                    "ir".into(),
                    opt_flag.into(),
                    ir_path.display().to_string(),
                ];
                cmd.arg(&target_flag)
                    .arg("-x")
                    .arg("ir")
                    .arg(opt_flag)
                    .arg(&ir_path);
                if !is_windows
                    && !triple.contains("apple")
                    && let Some(lld_path) = resolve_sibling_lld(&clang)
                {
                    let ld_flag = format!("--ld-path={}", lld_path.display());
                    cmd.arg(&ld_flag);
                    argv.push(ld_flag);
                }
                for c_src in &options.extra_c_sources {
                    cmd.arg("-x").arg("c").arg(c_src);
                    argv.push("-x".into());
                    argv.push("c".into());
                    argv.push(c_src.display().to_string());
                }
                cmd.arg("-o").arg(&options.output);
                argv.push("-o".into());
                argv.push(options.output.display().to_string());
                if is_windows {
                    cmd.arg("-x")
                        .arg("none")
                        .arg("-llegacy_stdio_definitions")
                        .arg("-lws2_32")
                        .arg("-luser32")
                        .arg("-lgdi32");
                    argv.push("-x".into());
                    argv.push("none".into());
                    argv.push("-llegacy_stdio_definitions".into());
                    argv.push("-lws2_32".into());
                    argv.push("-luser32".into());
                    argv.push("-lgdi32".into());
                } else if !triple.contains("apple") {
                    cmd.arg("-x").arg("none").arg("-lm");
                    argv.push("-x".into());
                    argv.push("none".into());
                    argv.push("-lm".into());
                }
                run_checked_command(cmd, "clang", &clang)?;
                commands.push(argv);
            }
            let link_ns = link_started.elapsed().as_nanos() as u64;
            Ok(BodyBuildOutput {
                ir,
                ir_path,
                commands,
                object_reports: Vec::new(),
                wasm_receipt: None,
                actual_units: 1,
                cache_hits: 0,
                cache_misses: 0,
                cache_evicted_entries: 0,
                cache_evicted_bytes: 0,
                cache_evict_ns: 0,
                emit_ns,
                link_ns,
                link_skipped: false,
            })
        }
    }
}

/// Convenience helper for checking that `clang` is reachable.
pub fn default_clang_path() -> &'static Path {
    Path::new("clang")
}

#[cfg(all(test, feature = "llvm-api"))]
mod tests {
    use super::*;

    #[test]
    fn link_key_invalidates_when_tool_binary_at_same_path_changes() {
        let dir = std::env::temp_dir().join(format!("zil_link_key_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let fake_clang = dir.join("clang");
        let fake_lld = dir.join("ld.lld");
        fs::write(&fake_clang, b"clang-v1").expect("write clang v1");
        fs::write(&fake_lld, b"lld-v1").expect("write lld v1");

        let unit_keys = vec!["u0".to_string()];
        let k1 = compute_link_key(
            "x86_64-unknown-linux-gnu",
            "-O0",
            &fake_clang,
            Some(&fake_lld),
            None,
            &unit_keys,
        );
        // Same binary on disk -> identical link key.
        let k1_again = compute_link_key(
            "x86_64-unknown-linux-gnu",
            "-O0",
            &fake_clang,
            Some(&fake_lld),
            None,
            &unit_keys,
        );
        assert_eq!(k1, k1_again);

        // Upgrade clang in place at the exact same path -> link key MUST change.
        fs::write(&fake_clang, b"clang-v2-upgraded-binary").expect("write clang v2");
        let k2 = compute_link_key(
            "x86_64-unknown-linux-gnu",
            "-O0",
            &fake_clang,
            Some(&fake_lld),
            None,
            &unit_keys,
        );
        assert_ne!(k1, k2, "in-place clang upgrade must invalidate link key");

        // Upgrade ld.lld in place at the exact same path -> link key MUST change.
        fs::write(&fake_lld, b"lld-v2-upgraded-binary").expect("write lld v2");
        let k3 = compute_link_key(
            "x86_64-unknown-linux-gnu",
            "-O0",
            &fake_clang,
            Some(&fake_lld),
            None,
            &unit_keys,
        );
        assert_ne!(k2, k3, "in-place ld.lld upgrade must invalidate link key");

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod wasm_temp_dir_tests {
    use super::*;

    #[test]
    fn create_exclusive_wasm_temp_dir_skips_preexisting_and_preserves_files() {
        let root = std::env::temp_dir().join(format!(
            "zil_wasm_exclusive_tmp_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("mkdir root");

        let pid = std::process::id();
        let start = CACHE_STAGE_SEQ.load(std::sync::atomic::Ordering::Relaxed);
        let occupied_0 = root.join(format!(".zil-wasm-tmp-{pid}-{start}"));
        let occupied_1 = root.join(format!(".zil-wasm-tmp-{pid}-{}", start + 1));
        fs::create_dir_all(&occupied_0).expect("mkdir occupied 0");
        fs::create_dir_all(&occupied_1).expect("mkdir occupied 1");
        let sentinel_0 = occupied_0.join("foreign-artifact.txt");
        let sentinel_1 = occupied_1.join("foreign-artifact.txt");
        fs::write(&sentinel_0, b"keep-0").expect("write sentinel 0");
        fs::write(&sentinel_1, b"keep-1").expect("write sentinel 1");

        let allocated_path = {
            let (tmp_dir, seq, guard) =
                create_exclusive_wasm_temp_dir(&root, pid).expect("allocate exclusive temp dir");
            assert!(
                seq >= start + 2,
                "exclusive allocator must skip occupied sequence numbers ({start}, {})",
                start + 1
            );
            assert_ne!(tmp_dir, occupied_0);
            assert_ne!(tmp_dir, occupied_1);
            assert!(tmp_dir.is_dir());
            fs::write(tmp_dir.join("owned.tmp"), b"temp").expect("write owned temp file");
            drop(guard);
            tmp_dir
        };

        assert!(
            !allocated_path.exists(),
            "StageDirGuard must clean up the exclusively created temp dir"
        );
        assert_eq!(
            fs::read(&sentinel_0).expect("occupied_0 sentinel must survive"),
            b"keep-0"
        );
        assert_eq!(
            fs::read(&sentinel_1).expect("occupied_1 sentinel must survive"),
            b"keep-1"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
