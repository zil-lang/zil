//! Trusted-local semantic candidate, export-signature incremental baseline,
//! and per-function certificate cache helpers.
//!
//! ## Trust Boundary
//! `--semantic-cache DIR` is an explicit **trusted-local build cache** (same
//! trust boundary as `--object-cache DIR` and `rustc -C incremental=DIR`).
//!
//! - **What is always enforced fresh**: Every build still runs fresh
//!   `zil_check::ct_original::verify_ct_original_definitions`,
//!   `zil_check::check_fidelity`, and `zil_check::check_module`
//!   (`verification_runs == 1`). Memory safety, borrow/protocol invariants,
//!   structural AST-to-IR fidelity, and SHA-256 integrity envelopes are NEVER
//!   bypassed; any corrupted or safety-invalid snapshot is purged and rebuilt.
//! - **What is NOT claimed**: Because `check_fidelity` verifies structural and
//!   resource/field/trait-impl fidelity rather than re-running full typeck and
//!   lowering on every pure literal/expression, `--semantic-cache DIR` does NOT
//!   defend against a local attacker with write access to the cache directory
//!   who deliberately rewrites a pure constant (e.g., `return 1` -> `return 2`),
//!   re-solves a valid safety certificate, and recomputes SHA-256. Keep cache
//!   directories in trusted local storage.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;
use zil_base::{Fingerprint, FingerprintBuilder, Limits, TargetProfile};
use zil_ir::body::{
    Certificate, FunctionCertificate, Module, SourceMap, WIRE_VERSION, decode_semantic_candidate,
    encode_semantic_candidate,
};
use zil_solve::{CertCacheKey, CertificateCache};
use zil_typeck::ModuleDepRecord;

static SEM_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_DISK_SEM_SNAPSHOTS: usize = 8;
const MAX_DISK_BASELINES: usize = 4;
const MAX_MEM_FN_CERTS: usize = 4096;
const BASELINE_MAGIC: &[u8; 4] = b"ZBAS";
const BASELINE_MAX_BYTES: usize = 40 * 1024 * 1024;
const BASELINE_MAX_RECORDS: usize = 16_384;

/// Explicit typeck/lowering semantic cache ABI version. Bump whenever typeck,
/// lowering, or semantic-candidate representation changes even if `WIRE_VERSION`
/// stays unchanged.
pub const SEMANTIC_CACHE_ABI_VERSION: u32 = 27;

/// Canonical fingerprint of the complete source module graph, compiler/ABI
/// identity, target, and limits.
pub(crate) fn program_semantic_key(
    modules: &[(&str, Fingerprint)],
    target: &TargetProfile,
    limits: &Limits,
) -> Fingerprint {
    program_semantic_key_with_abi(
        modules,
        target,
        limits,
        SEMANTIC_CACHE_ABI_VERSION,
        env!("CARGO_PKG_VERSION"),
        WIRE_VERSION,
    )
}

/// Parameterized key constructor used by cross-version invalidation tests.
pub(crate) fn program_semantic_key_with_abi(
    modules: &[(&str, Fingerprint)],
    target: &TargetProfile,
    limits: &Limits,
    abi_version: u32,
    compiler_version: &str,
    wire_version: u32,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-sem-cache-v3\0");
    h.update(&abi_version.to_le_bytes());
    h.update(&wire_version.to_le_bytes());
    h.update(compiler_version.as_bytes());
    h.update(b"\0");
    h.update(target.triple.as_bytes());
    h.update(b"\0");
    h.update(&target.pointer_width.to_le_bytes());
    h.update(&[match target.endian {
        zil_base::Endian::Little => 1,
        zil_base::Endian::Big => 2,
    }]);
    if let Ok(resolved) = target.resolve() {
        h.update(&resolved.wire_id().to_le_bytes());
    }
    hash_limits(&mut h, limits);
    h.update(&(modules.len() as u64).to_le_bytes());
    for (path, fp) in modules {
        h.update(path.as_bytes());
        h.update(b"\0");
        h.update(&fp.0);
    }
    h.digest()
}

/// Scope key for the per-entry incremental baseline (`baseline-<key>.zbase`).
/// Binds entry path, ABI/compiler/wire versions, target, and limits so partial
/// edits across consecutive CLI invocations find their latest baseline cleanly.
pub(crate) fn baseline_scope_key(
    entry_path: &str,
    target: &TargetProfile,
    limits: &Limits,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-inc-base-v2\0");
    h.update(&SEMANTIC_CACHE_ABI_VERSION.to_le_bytes());
    h.update(&WIRE_VERSION.to_le_bytes());
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(b"\0");
    h.update(target.triple.as_bytes());
    h.update(b"\0");
    h.update(&target.pointer_width.to_le_bytes());
    h.update(&[match target.endian {
        zil_base::Endian::Little => 1,
        zil_base::Endian::Big => 2,
    }]);
    hash_limits(&mut h, limits);
    h.update(entry_path.as_bytes());
    h.update(b"\0");
    h.digest()
}

fn hash_limits(h: &mut FingerprintBuilder, limits: &Limits) {
    h.update(&(limits.max_source_bytes as u64).to_le_bytes());
    h.update(&(limits.max_tokens as u64).to_le_bytes());
    h.update(&(limits.max_nodes as u64).to_le_bytes());
    h.update(&(limits.max_functions as u64).to_le_bytes());
    h.update(&(limits.max_blocks as u64).to_le_bytes());
    h.update(&(limits.max_instructions as u64).to_le_bytes());
    h.update(&(limits.max_locals as u64).to_le_bytes());
    h.update(&(limits.max_values as u64).to_le_bytes());
    h.update(&(limits.max_analysis_steps as u64).to_le_bytes());
    h.update(&limits.max_ct_steps.to_le_bytes());
    h.update(&(limits.max_call_depth as u64).to_le_bytes());
}

/// Complete semantic/verification configuration identity for in-session semantic
/// caches (E7.1). Binds ABI/wire/compiler versions, execution profile, target,
/// ALL budget limits via [`hash_limits`], expansion budget, test harness, entry,
/// project manifest, scoped imports, build inputs, syntax lock, async deployment
/// policy, and whether Layer-1 verification is requested.
#[cfg(feature = "ide")]
pub(crate) fn semantic_config_fingerprint(
    options: &crate::CompileOptions,
    verify: bool,
) -> Fingerprint {
    let mut h = FingerprintBuilder::new();
    h.update(b"zil-sem-config-v1\0");
    h.update(&SEMANTIC_CACHE_ABI_VERSION.to_le_bytes());
    h.update(&WIRE_VERSION.to_le_bytes());
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update(b"\0");
    h.update(&[u8::from(verify)]);
    let profile_tag: u8 = match options.profile {
        crate::ExecutionProfile::Native => 0,
        crate::ExecutionProfile::Managed => 1,
    };
    h.update(&[profile_tag]);
    h.update(options.target.triple.as_bytes());
    h.update(b"\0");
    h.update(&options.target.pointer_width.to_le_bytes());
    hash_limits(&mut h, &options.limits);
    h.update(&(options.max_expansion_bytes as u64).to_le_bytes());
    h.update(&[u8::from(options.test_harness)]);
    match options.entry.as_deref() {
        Some(e) => {
            h.update(&[1]);
            h.update(e.as_bytes());
            h.update(b"\0");
        }
        None => h.update(&[0]),
    }
    match options.project.as_deref() {
        Some(proj) => {
            h.update(&[1]);
            h.update(&proj.fingerprint.0);
        }
        None => h.update(&[0]),
    }
    match options.scoped_imports.as_deref() {
        Some(si) => {
            h.update(&[1]);
            h.update(&(si.len() as u64).to_le_bytes());
            for ((from_mod, path), to_mod) in si {
                h.update(&from_mod.0.to_le_bytes());
                h.update(&(path.len() as u64).to_le_bytes());
                for seg in path {
                    h.update(seg.as_bytes());
                    h.update(b"\0");
                }
                h.update(&to_mod.0.to_le_bytes());
            }
        }
        None => h.update(&[0]),
    }
    h.update(&options.build_inputs.0);
    match options.syntax_lock.as_ref() {
        Some(lock) => {
            h.update(&[1]);
            h.update(lock.raw.as_bytes());
            h.update(b"\0");
        }
        None => h.update(&[0]),
    }
    let ap = &options.async_policy;
    h.update(&[
        u8::from(ap.bare_metal),
        u8::from(ap.has_blocking_pool),
        u8::from(ap.no_heap),
        u8::from(ap.fallible_capacity),
        u8::from(ap.emit_capacity_report),
    ]);
    match ap.default_group_capacity {
        Some(c) => {
            h.update(&[1]);
            h.update(&c.to_le_bytes());
        }
        None => h.update(&[0]),
    }
    match ap.ram_budget_bytes {
        Some(b) => {
            h.update(&[1]);
            h.update(&b.to_le_bytes());
        }
        None => h.update(&[0]),
    }
    h.digest()
}

pub(crate) fn sem_snapshot_path(dir: &Path, key: Fingerprint) -> PathBuf {
    dir.join(format!("sem-{}.zsem", key.to_hex()))
}

pub(crate) fn baseline_path(dir: &Path, scope_key: Fingerprint) -> PathBuf {
    dir.join(format!("base-{}.zbase", scope_key.to_hex()))
}

pub(crate) fn read_disk_semantic_candidate(
    dir: &Path,
    key: Fingerprint,
) -> Option<(Module, SourceMap, Certificate)> {
    let path = sem_snapshot_path(dir, key);
    let bytes = fs::read(&path).ok()?;
    match decode_semantic_candidate(&bytes) {
        Ok(decoded) => Some(decoded),
        Err(_) => {
            let _ = fs::remove_file(&path);
            None
        }
    }
}

pub(crate) fn remove_disk_semantic_candidate(dir: &Path, key: Fingerprint) {
    let _ = fs::remove_file(sem_snapshot_path(dir, key));
}

/// Writes `bytes` to a unique temp file in `dir` (same filesystem) and replaces
/// `target` atomically, cleaning up the temp file on any error.
fn atomic_write_file(dir: &Path, tmp_prefix: &str, target: &Path, bytes: &[u8]) -> bool {
    let seq = SEM_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{tmp_prefix}.{}.{seq}", std::process::id()));
    if fs::write(&tmp, bytes).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, target).is_ok() {
        return true;
    }
    #[cfg(windows)]
    {
        // Windows replacement can fail if the existing cache file blocks rename;
        // remove the stale cache entry and retry once before giving up cleanly.
        let _ = fs::remove_file(target);
        if fs::rename(&tmp, target).is_ok() {
            return true;
        }
    }
    let _ = fs::remove_file(&tmp);
    false
}

/// Encodes a SHA-256-protected incremental baseline bundle (`ZBAS`) reusing an
/// already-encoded `.zsem` byte slice so `(Module, SourceMap, Certificate)` is
/// serialized at most once.
pub(crate) fn encode_incremental_baseline_with_zsem(
    dep_records: &[ModuleDepRecord],
    zsem: &[u8],
) -> Option<Vec<u8>> {
    if dep_records.len() > BASELINE_MAX_RECORDS {
        return None;
    }
    let dep_count = u32::try_from(dep_records.len()).ok()?;
    let zsem_len = u32::try_from(zsem.len()).ok()?;
    let mut total_len = 44usize
        .checked_add(4)?
        .checked_add(4)?
        .checked_add(zsem.len())?;
    for r in dep_records {
        let pb_len = r.logical_path.len();
        let _ = u32::try_from(pb_len).ok()?;
        total_len = total_len.checked_add(105)?.checked_add(pb_len)?;
    }
    if total_len > BASELINE_MAX_BYTES {
        return None;
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(BASELINE_MAGIC);
    out.extend_from_slice(&SEMANTIC_CACHE_ABI_VERSION.to_le_bytes());
    out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
    let hash_pos = out.len();
    out.extend_from_slice(&[0u8; 32]);
    let payload_start = out.len();

    out.extend_from_slice(&dep_count.to_le_bytes());
    for r in dep_records {
        let pb = r.logical_path.as_bytes();
        out.extend_from_slice(&(pb.len() as u32).to_le_bytes());
        out.extend_from_slice(pb);
        out.extend_from_slice(&r.file_id.to_le_bytes());
        out.extend_from_slice(&r.text_fp.0);
        out.extend_from_slice(&r.export_sig_fp.0);
        out.extend_from_slice(&r.dep_iface_fp.0);
        out.push(u8::from(r.has_comptime));
    }
    out.extend_from_slice(&zsem_len.to_le_bytes());
    out.extend_from_slice(zsem);

    let fp = Fingerprint::of(&out[payload_start..]);
    out[hash_pos..hash_pos + 32].copy_from_slice(&fp.0);
    Some(out)
}

/// Encodes a SHA-256-protected incremental baseline bundle (`ZBAS`).
#[cfg(test)]
pub(crate) fn encode_incremental_baseline(
    dep_records: &[ModuleDepRecord],
    module: &Module,
    source_map: &SourceMap,
    cert: &Certificate,
) -> Vec<u8> {
    let zsem = encode_semantic_candidate(module, source_map, cert);
    encode_incremental_baseline_with_zsem(dep_records, &zsem)
        .expect("test baseline fits within wire limits")
}

/// Decodes and SHA-256-verifies an incremental baseline bundle (`ZBAS`).
pub(crate) fn decode_incremental_baseline(
    bytes: &[u8],
) -> Option<(Vec<ModuleDepRecord>, Module, SourceMap, Certificate)> {
    if bytes.len() < 44 || bytes.len() > BASELINE_MAX_BYTES {
        return None;
    }
    if &bytes[0..4] != BASELINE_MAGIC {
        return None;
    }
    let abi = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let wire = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    if abi != SEMANTIC_CACHE_ABI_VERSION || wire != WIRE_VERSION {
        return None;
    }
    let expected_fp = &bytes[12..44];
    let payload = &bytes[44..];
    if Fingerprint::of(payload).0.as_slice() != expected_fp {
        return None;
    }

    let mut pos = 0usize;
    let take = |pos: &mut usize, n: usize| -> Option<&[u8]> {
        let end = pos.checked_add(n)?;
        let slice = payload.get(*pos..end)?;
        *pos = end;
        Some(slice)
    };
    let count = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?) as usize;
    if count > BASELINE_MAX_RECORDS {
        return None;
    }
    let mut dep_records = Vec::with_capacity(count);
    for _ in 0..count {
        let plen = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?) as usize;
        let path_bytes = take(&mut pos, plen)?;
        let logical_path = std::str::from_utf8(path_bytes).ok()?.to_owned();
        let file_id = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?);
        let text_fp = Fingerprint(take(&mut pos, 32)?.try_into().ok()?);
        let export_sig_fp = Fingerprint(take(&mut pos, 32)?.try_into().ok()?);
        let dep_iface_fp = Fingerprint(take(&mut pos, 32)?.try_into().ok()?);
        let has_comptime = match take(&mut pos, 1)?[0] {
            0 => false,
            1 => true,
            _ => return None,
        };
        dep_records.push(ModuleDepRecord {
            logical_path,
            file_id,
            text_fp,
            export_sig_fp,
            dep_iface_fp,
            has_comptime,
        });
    }
    let zsem_len = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?) as usize;
    let zsem_bytes = take(&mut pos, zsem_len)?;
    if pos != payload.len() {
        return None;
    }
    let (module, source_map, cert) = decode_semantic_candidate(zsem_bytes).ok()?;
    Some((dep_records, module, source_map, cert))
}

pub(crate) fn read_disk_incremental_baseline(
    dir: &Path,
    scope_key: Fingerprint,
) -> Option<(Vec<ModuleDepRecord>, Module, SourceMap, Certificate)> {
    let path = baseline_path(dir, scope_key);
    let bytes = fs::read(&path).ok()?;
    match decode_incremental_baseline(&bytes) {
        Some(decoded) => Some(decoded),
        None => {
            let _ = fs::remove_file(&path);
            None
        }
    }
}

pub(crate) fn remove_disk_incremental_baseline(dir: &Path, scope_key: Fingerprint) {
    let _ = fs::remove_file(baseline_path(dir, scope_key));
}

/// Encodes `(module, source_map, cert)` once and persists both the whole-program
/// semantic candidate (`.zsem`) and incremental baseline bundle (`.zbase`)
/// borrowing the same encoded candidate bytes.
pub(crate) fn write_disk_semantic_and_baseline(
    dir: &Path,
    sem_key: Fingerprint,
    scope_key: Fingerprint,
    dep_records: &[ModuleDepRecord],
    module: &Module,
    source_map: &SourceMap,
    cert: &Certificate,
) {
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let zsem_bytes = encode_semantic_candidate(module, source_map, cert);

    let sem_target = sem_snapshot_path(dir, sem_key);
    if atomic_write_file(dir, ".sem.tmp", &sem_target, &zsem_bytes) {
        prune_old_files(dir, &sem_target, "sem-", ".zsem", MAX_DISK_SEM_SNAPSHOTS);
    }

    if let Some(base_bytes) = encode_incremental_baseline_with_zsem(dep_records, &zsem_bytes) {
        let base_target = baseline_path(dir, scope_key);
        if atomic_write_file(dir, ".base.tmp", &base_target, &base_bytes) {
            prune_old_files(dir, &base_target, "base-", ".zbase", MAX_DISK_BASELINES);
        }
    }
}

fn prune_old_files(dir: &Path, keep: &Path, prefix: &str, suffix: &str, max_keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p == keep {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with(prefix) || !name.ends_with(suffix) {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((mtime, p));
    }
    if files.len() < max_keep {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let to_remove = files.len().saturating_sub(max_keep - 1);
    for (_, p) in files.into_iter().take(to_remove) {
        let _ = fs::remove_file(p);
    }
}

/// Thread-safe in-memory per-function candidate certificate cache seeded from
/// either an in-RAM resident snapshot or the latest disk `.zbase` baseline.
pub(crate) struct SessionCertCache<'a> {
    mem: &'a RwLock<HashMap<CertCacheKey, FunctionCertificate>>,
}

impl<'a> SessionCertCache<'a> {
    pub(crate) fn new(mem: &'a RwLock<HashMap<CertCacheKey, FunctionCertificate>>) -> Self {
        Self { mem }
    }
}

impl CertificateCache for SessionCertCache<'_> {
    fn get(&self, key: CertCacheKey) -> Option<FunctionCertificate> {
        self.mem.read().ok()?.get(&key).cloned()
    }

    fn put(&self, key: CertCacheKey, cert: &FunctionCertificate) {
        if let Ok(mut guard) = self.mem.write() {
            if guard.len() >= MAX_MEM_FN_CERTS {
                guard.clear();
            }
            guard.insert(key, cert.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_key_invalidates_across_abi_compiler_and_wire_versions() {
        let fp = Fingerprint::of(b"fn main() -> i32 { return 1; }\n");
        let mods = [("main", fp)];
        let target = TargetProfile::host_llvm();
        let limits = Limits::default();

        let base = program_semantic_key_with_abi(
            &mods,
            &target,
            &limits,
            SEMANTIC_CACHE_ABI_VERSION,
            "0.9.0",
            WIRE_VERSION,
        );
        let bumped_abi = program_semantic_key_with_abi(
            &mods,
            &target,
            &limits,
            SEMANTIC_CACHE_ABI_VERSION + 1,
            "0.9.0",
            WIRE_VERSION,
        );
        let bumped_compiler = program_semantic_key_with_abi(
            &mods,
            &target,
            &limits,
            SEMANTIC_CACHE_ABI_VERSION,
            "0.9.1",
            WIRE_VERSION,
        );
        let bumped_wire = program_semantic_key_with_abi(
            &mods,
            &target,
            &limits,
            SEMANTIC_CACHE_ABI_VERSION,
            "0.9.0",
            WIRE_VERSION + 1,
        );

        assert_ne!(base, bumped_abi, "ABI bump must invalidate semantic key");
        assert_ne!(
            base, bumped_compiler,
            "compiler version bump must invalidate semantic key"
        );
        assert_ne!(
            base, bumped_wire,
            "wire version bump must invalidate semantic key"
        );
        assert_ne!(bumped_abi, bumped_compiler);
        assert_ne!(bumped_abi, bumped_wire);
        assert_ne!(bumped_compiler, bumped_wire);
    }

    #[test]
    fn incremental_baseline_roundtrip_and_tamper_rejection() {
        let records = vec![ModuleDepRecord {
            logical_path: "mod_a".into(),
            file_id: 1,
            text_fp: Fingerprint::of(b"src_a"),
            export_sig_fp: Fingerprint::of(b"exp_a"),
            dep_iface_fp: Fingerprint::of(b"dep_a"),
            has_comptime: false,
        }];
        let module = Module::default();
        let smap = SourceMap::default();
        let cert = Certificate {
            functions: Vec::new(),
        };
        let encoded = encode_incremental_baseline(&records, &module, &smap, &cert);
        let (dec_rec, _, _, _) =
            decode_incremental_baseline(&encoded).expect("valid baseline decodes");
        assert_eq!(dec_rec, records);

        let mut tampered = encoded.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(
            decode_incremental_baseline(&tampered).is_none(),
            "tampered baseline must fail SHA-256 verification"
        );
    }

    #[test]
    fn on_disk_cross_abi_semantic_cache_and_baseline_invalidate_and_rebuild() {
        use crate::{CompilationSession, CompileOptions, QueryDisposition, Stage};
        use zil_base::{Phase, ResultCategory};

        let dir = std::env::temp_dir().join(format!(
            "zil-sem-cross-abi-{}-{}",
            std::process::id(),
            SEM_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let cache_dir = dir.join("sem-cache");
        fs::create_dir_all(&cache_dir).expect("create cache dir");
        let src_path = dir.join("main.zil");
        let src = "fn main() -> i32 {\n    return 7;\n}\n";
        fs::write(&src_path, src).expect("write main.zil");

        let opts = CompileOptions {
            stop_after: Stage::Verify,
            semantic_cache: Some(cache_dir.clone()),
            ..CompileOptions::default()
        };

        // 1. Cold build under current ABI populates `.zsem` and `.zbase` on disk.
        let mut s1 = CompilationSession::new();
        let r1 = s1.compile_path(&src_path, &opts);
        assert_eq!(r1.status, ResultCategory::Success);
        assert!(
            !r1.query_events
                .iter()
                .any(|e| e.phase == Phase::Types && e.disposition == QueryDisposition::Reused),
            "cold build must execute Typeck"
        );

        let zsem_files: Vec<PathBuf> = fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("zsem"))
            .collect();
        let zbase_files: Vec<PathBuf> = fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("zbase"))
            .collect();
        assert_eq!(zsem_files.len(), 1, "expected 1 .zsem file on disk");
        assert_eq!(zbase_files.len(), 1, "expected 1 .zbase file on disk");

        // 2. Warm build from a fresh session hits current-ABI `.zsem` on disk.
        let mut s2 = CompilationSession::new();
        let r2 = s2.compile_path(&src_path, &opts);
        assert_eq!(r2.status, ResultCategory::Success);
        assert!(
            r2.query_events
                .iter()
                .any(|e| e.phase == Phase::Types && e.disposition == QueryDisposition::Reused),
            "fresh session with matching ABI must reuse on-disk .zsem"
        );

        // 3. Simulate an old-ABI cache directory on disk:
        //    - Move the valid `.zsem` payload under the `SEMANTIC_CACHE_ABI_VERSION - 1` key.
        //    - Rewrite the `.zbase` header ABI field (bytes 4..8) to `SEMANTIC_CACHE_ABI_VERSION - 1`.
        let old_abi = SEMANTIC_CACHE_ABI_VERSION - 1;
        let zsem_bytes = fs::read(&zsem_files[0]).expect("read current .zsem");
        let mut zbase_bytes = fs::read(&zbase_files[0]).expect("read current .zbase");
        assert_eq!(&zbase_bytes[0..4], BASELINE_MAGIC);
        zbase_bytes[4..8].copy_from_slice(&old_abi.to_le_bytes());
        assert!(
            decode_incremental_baseline(&zbase_bytes).is_none(),
            "old-ABI .zbase header must be rejected by decoder"
        );

        // Replace on-disk files with old-ABI `.zsem` (keyed by old ABI) and old-ABI `.zbase`.
        fs::remove_file(&zsem_files[0]).expect("remove current .zsem");
        let old_zsem_key = program_semantic_key_with_abi(
            &[("main", Fingerprint::of(src.as_bytes()))],
            &opts.target,
            &opts.limits,
            old_abi,
            env!("CARGO_PKG_VERSION"),
            WIRE_VERSION,
        );
        fs::write(sem_snapshot_path(&cache_dir, old_zsem_key), &zsem_bytes)
            .expect("write old-ABI .zsem");
        fs::write(&zbase_files[0], &zbase_bytes).expect("write old-ABI .zbase");

        // 4. Fresh session MUST ignore both old-ABI `.zsem` and old-ABI `.zbase`, execute
        //    Typeck freshly (no `Types::Reused` event), and rebuild valid current-ABI cache entries.
        let mut s3 = CompilationSession::new();
        let r3 = s3.compile_path(&src_path, &opts);
        assert_eq!(r3.status, ResultCategory::Success);
        assert!(
            !r3.query_events
                .iter()
                .any(|e| e.phase == Phase::Types && e.disposition == QueryDisposition::Reused),
            "old-ABI on-disk cache must NOT be reused: {:?}",
            r3.query_events
        );
        assert!(
            zsem_files[0].exists(),
            "fresh build must recreate current-ABI .zsem on disk"
        );
        let rebuilt_zbase = fs::read(&zbase_files[0]).expect("read rebuilt .zbase");
        assert!(
            decode_incremental_baseline(&rebuilt_zbase).is_some(),
            "fresh build must overwrite stale old-ABI .zbase with valid current-ABI baseline"
        );

        // 5. Subsequent fresh session hits the freshly rebuilt current-ABI `.zsem`.
        let mut s4 = CompilationSession::new();
        let r4 = s4.compile_path(&src_path, &opts);
        assert_eq!(r4.status, ResultCategory::Success);
        assert!(
            r4.query_events
                .iter()
                .any(|e| e.phase == Phase::Types && e.disposition == QueryDisposition::Reused),
            "rebuilt current-ABI cache must be reused by subsequent session"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_encoded_write_matches_embedded_zsem_and_overwrites_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "zil-sem-single-enc-{}-{}",
            std::process::id(),
            SEM_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp cache dir");

        let sem_key = Fingerprint::of(b"sem-key-v1");
        let scope_key = Fingerprint::of(b"scope-key-v1");
        let recs1 = vec![ModuleDepRecord {
            logical_path: "alpha".into(),
            file_id: 0,
            text_fp: Fingerprint::of(b"alpha-v1"),
            export_sig_fp: Fingerprint::of(b"exp-alpha-v1"),
            dep_iface_fp: Fingerprint::of(b"dep-alpha-v1"),
            has_comptime: false,
        }];
        let module = Module::default();
        let smap = SourceMap::default();
        let cert = Certificate {
            functions: Vec::new(),
        };

        write_disk_semantic_and_baseline(&dir, sem_key, scope_key, &recs1, &module, &smap, &cert);

        let zsem_disk = fs::read(sem_snapshot_path(&dir, sem_key)).expect("read .zsem");
        let zbase_disk = fs::read(baseline_path(&dir, scope_key)).expect("read .zbase");
        let expected_zsem = encode_semantic_candidate(&module, &smap, &cert);
        assert_eq!(zsem_disk, expected_zsem);
        assert!(
            zbase_disk.ends_with(&zsem_disk),
            ".zbase must embed the exact single-encoded .zsem byte slice"
        );
        let zsem_len_offset = zbase_disk.len() - zsem_disk.len() - 4;
        let embedded_len = u32::from_le_bytes(
            zbase_disk[zsem_len_offset..zsem_len_offset + 4]
                .try_into()
                .unwrap(),
        ) as usize;
        assert_eq!(embedded_len, zsem_disk.len());

        let (dec_recs1, _, _, _) =
            read_disk_incremental_baseline(&dir, scope_key).expect("decode initial baseline");
        assert_eq!(dec_recs1, recs1);

        // Overwrite existing files atomically with updated dep_records (critical on Windows too).
        let recs2 = vec![
            ModuleDepRecord {
                logical_path: "alpha".into(),
                file_id: 0,
                text_fp: Fingerprint::of(b"alpha-v2"),
                export_sig_fp: Fingerprint::of(b"exp-alpha-v2"),
                dep_iface_fp: Fingerprint::of(b"dep-alpha-v2"),
                has_comptime: true,
            },
            ModuleDepRecord {
                logical_path: "beta".into(),
                file_id: 1,
                text_fp: Fingerprint::of(b"beta-v2"),
                export_sig_fp: Fingerprint::of(b"exp-beta-v2"),
                dep_iface_fp: Fingerprint::of(b"dep-beta-v2"),
                has_comptime: false,
            },
        ];
        write_disk_semantic_and_baseline(&dir, sem_key, scope_key, &recs2, &module, &smap, &cert);
        let (dec_recs2, _, _, _) =
            read_disk_incremental_baseline(&dir, scope_key).expect("decode overwritten baseline");
        assert_eq!(dec_recs2, recs2);
        assert!(read_disk_semantic_candidate(&dir, sem_key).is_some());

        // Verify atomic_write_file cleans up its temp file when rename fails (e.g. target is a directory).
        let dir_target = dir.join("blocked-dir");
        fs::create_dir(&dir_target).expect("create blocking directory target");
        assert!(
            !atomic_write_file(&dir, ".fail.tmp", &dir_target, b"payload"),
            "renaming a file onto a directory must fail cleanly"
        );
        assert!(dir_target.is_dir(), "blocking target must remain intact");

        let missing_dir = dir.join("missing-subdir");
        assert!(
            !atomic_write_file(
                &missing_dir,
                ".fail.tmp",
                &missing_dir.join("out"),
                b"payload"
            ),
            "writing into a missing directory must fail cleanly"
        );

        // Verify no leftover temp files remain in cache directory after both success and failure.
        let tmp_leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            tmp_leftovers.is_empty(),
            "atomic write must not leave stray temp files on success or failure: {tmp_leftovers:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn baseline_decoder_rejects_bad_magic_wire_truncated_trailing_and_corrupt_inner_zsem() {
        let records = vec![ModuleDepRecord {
            logical_path: "mod_x".into(),
            file_id: 2,
            text_fp: Fingerprint::of(b"tx"),
            export_sig_fp: Fingerprint::of(b"ex"),
            dep_iface_fp: Fingerprint::of(b"dx"),
            has_comptime: false,
        }];
        let module = Module::default();
        let smap = SourceMap::default();
        let cert = Certificate {
            functions: Vec::new(),
        };
        let valid = encode_incremental_baseline(&records, &module, &smap, &cert);
        assert!(decode_incremental_baseline(&valid).is_some());

        // Bad magic
        let mut bad_magic = valid.clone();
        bad_magic[0] ^= 0x01;
        assert!(decode_incremental_baseline(&bad_magic).is_none());

        // Wrong ABI version
        let mut bad_abi = valid.clone();
        bad_abi[4..8].copy_from_slice(&(SEMANTIC_CACHE_ABI_VERSION + 1).to_le_bytes());
        assert!(decode_incremental_baseline(&bad_abi).is_none());

        // Wrong WIRE_VERSION
        let mut bad_wire = valid.clone();
        bad_wire[8..12].copy_from_slice(&(WIRE_VERSION + 1).to_le_bytes());
        assert!(decode_incremental_baseline(&bad_wire).is_none());

        // Truncated header & truncated payload (both raw and with recomputed valid outer SHA-256)
        assert!(decode_incremental_baseline(&valid[..10]).is_none());
        assert!(decode_incremental_baseline(&valid[..valid.len() - 5]).is_none());
        let mut trunc_rehashed = valid[..valid.len() - 5].to_vec();
        let fp_trunc = Fingerprint::of(&trunc_rehashed[44..]);
        trunc_rehashed[12..44].copy_from_slice(&fp_trunc.0);
        assert!(
            decode_incremental_baseline(&trunc_rehashed).is_none(),
            "truncated payload must fail inner EOF checks even with valid outer SHA-256"
        );

        // Trailing garbage with recomputed valid outer SHA-256
        let mut with_trailing = valid.clone();
        with_trailing.push(0xAA);
        let fp_trailing = Fingerprint::of(&with_trailing[44..]);
        with_trailing[12..44].copy_from_slice(&fp_trailing.0);
        assert!(decode_incremental_baseline(&with_trailing).is_none());

        // Corrupt embedded .zsem payload even with a freshly recomputed outer ZBAS SHA-256
        let bad_inner = encode_incremental_baseline_with_zsem(&records, b"not-a-valid-zsem")
            .expect("outer envelope encodes");
        assert!(
            decode_incremental_baseline(&bad_inner).is_none(),
            "corrupt inner .zsem must be rejected even with valid outer ZBAS hash"
        );

        // Encoder rejects record counts exceeding BASELINE_MAX_RECORDS
        let too_many = vec![records[0].clone(); BASELINE_MAX_RECORDS + 1];
        assert!(
            encode_incremental_baseline_with_zsem(&too_many, b"").is_none(),
            "encoder must reject dep_records exceeding BASELINE_MAX_RECORDS"
        );

        // On-disk corrupt baseline is purged on read and returns None
        let dir = std::env::temp_dir().join(format!(
            "zil-sem-purge-corrupt-{}-{}",
            std::process::id(),
            SEM_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        let scope_key = Fingerprint::of(b"corrupt-scope");
        let path = baseline_path(&dir, scope_key);
        fs::write(&path, &bad_inner).expect("write corrupt baseline");
        assert!(read_disk_incremental_baseline(&dir, scope_key).is_none());
        assert!(
            !path.exists(),
            "corrupt baseline must be purged from disk on failed decode"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
