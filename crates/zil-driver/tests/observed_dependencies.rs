//! End-to-end function-level observed-dependency query gate and adversarial
//! invalidation tests.
//!
//! Covers:
//! - 32-root domain module graph (`1 leaf + 30 callers + 1 main`, zero inline,
//!   zero compile-time body reads) with shadow equivalence against clean builds
//!   and real native execution exit codes:
//!   - Domain body constant edit: >= 31/32 root functions reused
//!   - Erased comment + `#spec`/`#proof` edit shifting byte offsets: 32/32 reused
//!   - Adding and renaming an unused `pub fn`: 32/33 reused + tombstone tracking
//! - All four mandatory adversarial invalidation cases:
//!   1. Reversing return borrow provenance (`return a` -> `return b`) with
//!      identical surface signature
//!   2. Adding a cross-suspend borrow inside a domain function
//!   3. Mutating a private helper called by a domain function (both benign
//!      early-cutoff edit and suspending effect-breaking edit)
//!   4. Previously unmatched `impl` becoming a positive hit (and removal re-rejecting)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use zil_base::ResultCategory;
use zil_db::{DefKey, Dimension, QueryKind};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-observed-deps-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn check_opts() -> CompileOptions {
    CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    }
}

fn build_opts(exe: PathBuf) -> CompileOptions {
    CompileOptions {
        stop_after: Stage::Build,
        optimization: Optimization::O0,
        backend: NativeBackend::Clang,
        output: Some(exe),
        codegen: CodegenOptions { units: 1, jobs: 1 },
        ..CompileOptions::default()
    }
}

fn run_exe_exit_code(exe: &Path) -> i32 {
    let status = Command::new(exe)
        .status()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
    status
        .code()
        .unwrap_or_else(|| panic!("{} terminated by signal", exe.display()))
}

fn write_file(path: &Path, text: &str) {
    fs::write(path, text).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

#[test]
fn function_level_query_gate_domain_32_roots_and_shadow_equivalence() {
    let dir = temp_dir("gate-32");
    let leaf_path = dir.join("leaf.zil");
    let main_path = dir.join("main.zil");

    let leaf_v1 = r#"pub struct @Box {
    pub val: i64,
}

pub fn compute<@r>(b: Box@r) -> i64 with @r^ {
    return b.*.val + 1;
}
"#;
    write_file(&leaf_path, leaf_v1);

    let mut main_imports = String::from("import leaf;\n");
    let mut main_calls = String::new();
    for i in 0..30 {
        let caller_path = dir.join(format!("c{i}.zil"));
        let caller_src = "import leaf;\n\npub fn call<@r>(b: leaf.Box@r) -> i64 with @r^ {\n    return leaf.compute(b);\n}\n";
        write_file(&caller_path, caller_src);
        main_imports.push_str(&format!("import c{i};\n"));
        main_calls.push_str(&format!("    total = total + c{i}.call(b);\n"));
    }
    let main_src = format!(
        "{main_imports}\npub fn main() -> i32 {{\n    var total: i64 = 0;\n    let b: leaf.Box@ = leaf.Box {{ val: 0 }}@;\n{main_calls}    return i32(total % 100);\n}}\n"
    );
    write_file(&main_path, &main_src);

    let mut session = CompilationSession::with_capacity(64);

    // Step 0: Warm baseline (32 exact root functions: leaf.compute + 30 callers + main).
    let r0 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "v1 diags: {:?}",
        r0.diagnostics
    );
    assert_eq!(r0.verification_runs, 1);
    assert_eq!(r0.total_typeck_fns, 32);
    assert_eq!(r0.reused_typeck_fns, 0);
    assert_eq!(r0.full_fallback_rebuilds, 0);

    // Shadow check native exit code for v1 (30 * 1 = 30).
    let exe_v1_clean = dir.join(format!("v1_clean{}", std::env::consts::EXE_SUFFIX));
    let b0_clean =
        CompilationSession::new().compile_path(&main_path, &build_opts(exe_v1_clean.clone()));
    assert_eq!(b0_clean.status, ResultCategory::Success);
    assert_eq!(run_exe_exit_code(&exe_v1_clean), 30);

    // Step 1: Domain function constant edit (+ 1 -> + 2) with unchanged signature & effects.
    let leaf_v2 = r#"pub struct @Box {
    pub val: i64,
}

pub fn compute<@r>(b: Box@r) -> i64 with @r^ {
    return b.*.val + 2;
}
"#;
    write_file(&leaf_path, leaf_v2);
    let r1 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r1.status,
        ResultCategory::Success,
        "v2 diags: {:?}",
        r1.diagnostics
    );
    assert_eq!(r1.verification_runs, 1);
    assert_eq!(r1.total_typeck_fns, 32);
    assert!(
        r1.reused_typeck_fns >= 31,
        "expected >= 31/32 reused roots on domain body constant edit, got {}/{} (stats={:?})",
        r1.reused_typeck_fns,
        r1.total_typeck_fns,
        r1.incremental_reuse
    );
    assert_eq!(r1.full_fallback_rebuilds, 0);

    // Verify ObservedGraph tracked Implementation change without changing Signature/Effects.
    {
        let graph = session.observed_graph();
        let rev = graph.current_revision();
        assert!(rev >= 2);
        let compute_entry = graph
            .entries()
            .find(|(k, _)| {
                k.kind == QueryKind::FnBody
                    && k.def == DefKey::symbol("leaf", "val", "fn", "leaf.compute")
            })
            .map(|(_, e)| e)
            .expect("leaf.compute node in observed graph");
        assert_eq!(compute_entry.changed_at(Dimension::Implementation), rev);
        assert!(
            compute_entry.changed_at(Dimension::Signature) < rev,
            "Signature changed_at must stay earlier on body-only constant edit"
        );
        assert!(
            compute_entry.changed_at(Dimension::Effects) < rev,
            "Effects changed_at must stay earlier on body-only constant edit"
        );
    }

    // Shadow check: incremental native build vs clean native build must BOTH exit with 60!
    let exe_v2_inc = dir.join(format!("v2_inc{}", std::env::consts::EXE_SUFFIX));
    let exe_v2_clean = dir.join(format!("v2_clean{}", std::env::consts::EXE_SUFFIX));
    let b1_inc = session.compile_path(&main_path, &build_opts(exe_v2_inc.clone()));
    assert_eq!(b1_inc.status, ResultCategory::Success);
    assert_eq!(b1_inc.verification_runs, 1);
    let b1_clean =
        CompilationSession::new().compile_path(&main_path, &build_opts(exe_v2_clean.clone()));
    assert_eq!(b1_clean.status, ResultCategory::Success);
    assert_eq!(run_exe_exit_code(&exe_v2_inc), 60);
    assert_eq!(run_exe_exit_code(&exe_v2_clean), 60);

    // Step 2: Erased comment + `#spec` / `#proof` edit inside `leaf.zil` (shifts byte spans).
    let leaf_v3 = r#"// Extra multi-line documentation comment that shifts every byte span below.
// Still 100% erased before runtime lowering.
pub struct @Box {
    pub val: i64,
}

#spec {
    requires true;
    ensures true;
}

#proof {
    trivial;
}

pub fn compute<@r>(b: Box@r) -> i64 with @r^ {
    return b.*.val + 2;
}
"#;
    write_file(&leaf_path, leaf_v3);
    let r2 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r2.status,
        ResultCategory::Success,
        "v3 diags: {:?}",
        r2.diagnostics
    );
    assert_eq!(r2.verification_runs, 1);
    assert_eq!(r2.total_typeck_fns, 32);
    assert_eq!(
        r2.reused_typeck_fns, 32,
        "expected exact 32/32 reused roots on erased comment/spec/proof edit, got {}/{} (stats={:?})",
        r2.reused_typeck_fns, r2.total_typeck_fns, r2.incremental_reuse
    );
    assert_eq!(r2.full_fallback_rebuilds, 0);

    let r2_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_eq!(r2_clean.status, ResultCategory::Success);

    // Step 3a: Add an unused `pub fn unused_extra` inside `leaf.zil` -> 32/33 reused.
    let leaf_v4 =
        format!("{leaf_v3}\npub fn unused_extra(x: i64) -> i64 {{\n    return x * 3;\n}}\n");
    write_file(&leaf_path, &leaf_v4);
    let r3a = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r3a.status,
        ResultCategory::Success,
        "v4 diags: {:?}",
        r3a.diagnostics
    );
    assert_eq!(r3a.verification_runs, 1);
    assert_eq!(r3a.total_typeck_fns, 33);
    assert_eq!(
        r3a.reused_typeck_fns, 32,
        "expected 32/33 reused roots when adding unused pub fn, got {}/{} (stats={:?})",
        r3a.reused_typeck_fns, r3a.total_typeck_fns, r3a.incremental_reuse
    );
    assert_eq!(r3a.full_fallback_rebuilds, 0);

    // Step 3b: Rename `unused_extra` -> `unused_extra_v2` (no candidate conflict) -> 32/33 reused.
    let leaf_v5 = leaf_v4.replace("unused_extra", "unused_extra_v2");
    write_file(&leaf_path, &leaf_v5);
    let r3b = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r3b.status,
        ResultCategory::Success,
        "v5 diags: {:?}",
        r3b.diagnostics
    );
    assert_eq!(r3b.verification_runs, 1);
    assert_eq!(r3b.total_typeck_fns, 33);
    assert_eq!(
        r3b.reused_typeck_fns, 32,
        "expected 32/33 reused roots when renaming unused pub fn, got {}/{} (stats={:?})",
        r3b.reused_typeck_fns, r3b.total_typeck_fns, r3b.incremental_reuse
    );
    assert_eq!(r3b.full_fallback_rebuilds, 0);

    // Verify deleted `leaf.unused_extra` was tombstoned in ObservedGraph!
    {
        let graph = session.observed_graph();
        let old_key = graph
            .entries()
            .find(|(k, _)| {
                k.kind == QueryKind::FnBody
                    && k.def == DefKey::symbol("leaf", "val", "fn", "leaf.unused_extra")
            })
            .map(|(k, e)| (k.clone(), e));
        let Some((_k, entry)) = old_key else {
            panic!("expected tombstone entry for deleted leaf.unused_extra");
        };
        assert!(
            entry.value.is_none(),
            "deleted leaf.unused_extra must be recorded as a tombstone (value == None)"
        );
    }

    let exe_v5_inc = dir.join(format!("v5_inc{}", std::env::consts::EXE_SUFFIX));
    let exe_v5_clean = dir.join(format!("v5_clean{}", std::env::consts::EXE_SUFFIX));
    let b5_inc = session.compile_path(&main_path, &build_opts(exe_v5_inc.clone()));
    let b5_clean =
        CompilationSession::new().compile_path(&main_path, &build_opts(exe_v5_clean.clone()));
    assert_eq!(b5_inc.status, ResultCategory::Success);
    assert_eq!(b5_clean.status, ResultCategory::Success);
    assert_eq!(run_exe_exit_code(&exe_v5_inc), 60);
    assert_eq!(run_exe_exit_code(&exe_v5_clean), 60);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_reverse_return_borrow_provenance_invalidates_consumer() {
    let dir = temp_dir("adv-borrow-prov");
    let leaf_path = dir.join("leaf.zil");
    let caller_path = dir.join("caller.zil");
    let main_path = dir.join("main.zil");

    let leaf_good = r#"pub fn pick<@r>(a: i32^r, b: i32^r) -> i32^r {
    return a;
}
"#;
    let leaf_bad = r#"pub fn pick<@r>(a: i32^r, b: i32^r) -> i32^r {
    return b;
}
"#;
    let caller_src = r#"import leaf;

pub fn use_pick() -> i32 {
    var a: i32 = 42;
    var b: i32 = 99;
    let r: i32^ = leaf.pick(a^, b^);
    b = 100;
    return r.*;
}
"#;
    let main_src = r#"import caller;

pub fn main() -> i32 {
    return caller.use_pick();
}
"#;

    write_file(&leaf_path, leaf_good);
    write_file(&caller_path, caller_src);
    write_file(&main_path, main_src);

    let mut session = CompilationSession::with_capacity(32);
    let r0 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "good baseline failed: {:?}",
        r0.diagnostics
    );
    assert_eq!(r0.verification_runs, 1);

    // Flip return provenance `return a` -> `return b` with identical surface signature!
    write_file(&leaf_path, leaf_bad);
    let r_bad_inc = session.compile_path(&main_path, &check_opts());
    let r_bad_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_eq!(
        r_bad_clean.status,
        ResultCategory::SafeReject,
        "clean build must reject mutating `b` while borrow returned from `leaf.pick` points to `b`"
    );
    assert_eq!(
        r_bad_inc.status,
        ResultCategory::SafeReject,
        "incremental build MUST invalidate caller when leaf.pick reverses return borrow provenance!"
    );
    assert_eq!(
        r_bad_inc.full_fallback_rebuilds, 0,
        "observed dependencies itself must invalidate caller without relying on fallback"
    );
    assert_eq!(r_bad_inc.candidate_rejections, 0);

    // Restore `return a` -> must cleanly recover to Success with matching native exit code 42.
    write_file(&leaf_path, leaf_good);
    let exe_rec = dir.join(format!("rec{}", std::env::consts::EXE_SUFFIX));
    let r_rec = session.compile_path(&main_path, &build_opts(exe_rec.clone()));
    assert_eq!(
        r_rec.status,
        ResultCategory::Success,
        "recovery failed: {:?}",
        r_rec.diagnostics
    );
    assert_eq!(run_exe_exit_code(&exe_rec), 42);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_cross_suspend_borrow_in_domain_fn_invalidates_consumers() {
    let dir = temp_dir("adv-cross-susp");
    let leaf_path = dir.join("leaf.zil");
    let caller_path = dir.join("caller.zil");
    let main_path = dir.join("main.zil");

    let leaf_sync = r#"pub struct @Box {
    pub val: i64,
}

pub fn work<@r>(b: Box@r) -> i64 with @r^ {
    return b.*.val + 7;
}
"#;
    let leaf_susp = r#"pub struct @Box {
    pub val: i64,
}

pub fn work<@r>(b: Box@r) -> i64 with @r^ {
    let r: i64^ = b.*.val^;
    yield_now();
    return r.* + 7;
}
"#;
    let caller_src = r#"import leaf;

pub fn run_sync<@r>(b: leaf.Box@r) -> i64 with sync, @r^ {
    return leaf.work(b);
}
"#;
    let main_src = r#"import leaf;
import caller;

pub fn main() -> i32 {
    let b: leaf.Box@ = leaf.Box { val: 5 }@;
    let out: i64 = caller.run_sync(b);
    return i32(out);
}
"#;

    write_file(&leaf_path, leaf_sync);
    write_file(&caller_path, caller_src);
    write_file(&main_path, main_src);

    let mut session = CompilationSession::with_capacity(32);
    let r0 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "sync baseline failed: {:?}",
        r0.diagnostics
    );

    // Introduce a cross-suspend borrow + suspension inside `leaf.work` with identical signature.
    write_file(&leaf_path, leaf_susp);
    let r_bad_inc = session.compile_path(&main_path, &check_opts());
    let r_bad_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_eq!(
        r_bad_clean.status,
        ResultCategory::SafeReject,
        "clean build must reject cross-suspend borrow / sync caller invoking suspending domain fn"
    );
    assert_eq!(
        r_bad_inc.status,
        ResultCategory::SafeReject,
        "incremental build MUST invalidate caller when domain fn adds cross-suspend borrow!"
    );
    assert_eq!(r_bad_inc.full_fallback_rebuilds, 0);
    assert_eq!(r_bad_inc.candidate_rejections, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_private_helper_change_propagates_through_domain_fn_to_callers() {
    let dir = temp_dir("adv-priv-helper");
    let leaf_path = dir.join("leaf.zil");
    let caller_path = dir.join("caller.zil");
    let main_path = dir.join("main.zil");

    let leaf_v1 = r#"pub struct @Box {
    pub val: i64,
}

fn helper<@r>(b: Box@r) -> i64 with @r^ {
    return b.*.val + 1;
}

pub fn compute<@r>(b: Box@r) -> i64 with @r^ {
    return helper(b);
}
"#;
    let leaf_v2_benign = r#"pub struct @Box {
    pub val: i64,
}

fn helper<@r>(b: Box@r) -> i64 with @r^ {
    return b.*.val + 5;
}

pub fn compute<@r>(b: Box@r) -> i64 with @r^ {
    return helper(b);
}
"#;
    let leaf_v3_susp = r#"pub struct @Box {
    pub val: i64,
}

fn helper<@r>(b: Box@r) -> i64 with @r^ {
    yield_now();
    return b.*.val + 5;
}

pub fn compute<@r>(b: Box@r) -> i64 with @r^ {
    return helper(b);
}
"#;
    let caller_src = r#"import leaf;

pub fn run_sync<@r>(b: leaf.Box@r) -> i64 with sync, @r^ {
    return leaf.compute(b);
}
"#;
    let main_src = r#"import leaf;
import caller;

pub fn main() -> i32 {
    let b: leaf.Box@ = leaf.Box { val: 10 }@;
    let out: i64 = caller.run_sync(b);
    return i32(out);
}
"#;

    write_file(&leaf_path, leaf_v1);
    write_file(&caller_path, caller_src);
    write_file(&main_path, main_src);

    let mut session = CompilationSession::with_capacity(32);
    let r0 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "v1 failed: {:?}",
        r0.diagnostics
    );
    assert_eq!(r0.total_typeck_fns, 4);

    // Edit 1: Benign constant change inside private `helper` -> `compute`, `caller`, `main` cut off!
    write_file(&leaf_path, leaf_v2_benign);
    let r1 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r1.status,
        ResultCategory::Success,
        "v2 failed: {:?}",
        r1.diagnostics
    );
    assert_eq!(r1.total_typeck_fns, 4);
    assert_eq!(
        r1.reused_typeck_fns, 3,
        "benign private helper constant edit should cut off compute + caller + main (3/4 reused), got {}/{}",
        r1.reused_typeck_fns, r1.total_typeck_fns
    );
    assert_eq!(r1.full_fallback_rebuilds, 0);

    let exe_v2 = dir.join(format!("v2{}", std::env::consts::EXE_SUFFIX));
    let b2 = session.compile_path(&main_path, &build_opts(exe_v2.clone()));
    assert_eq!(b2.status, ResultCategory::Success);
    assert_eq!(run_exe_exit_code(&exe_v2), 15);

    // Edit 2: Private `helper` now suspends -> MUST propagate through `leaf.compute` and reject `caller.run_sync`!
    write_file(&leaf_path, leaf_v3_susp);
    let r_bad_inc = session.compile_path(&main_path, &check_opts());
    let r_bad_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_eq!(r_bad_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r_bad_inc.status,
        ResultCategory::SafeReject,
        "incremental build MUST propagate private helper suspension through domain fn to sync callers!"
    );
    assert_eq!(r_bad_inc.full_fallback_rebuilds, 0);
    assert_eq!(r_bad_inc.candidate_rejections, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_negative_lookup_impl_and_symbol_becoming_positive_invalidate_consumer() {
    let dir = temp_dir("adv-neg-impl");
    let iface_path = dir.join("iface.zil");
    let ext_path = dir.join("ext.zil");
    let consumer_path = dir.join("consumer.zil");
    let main_path = dir.join("main.zil");

    let iface_src = r#"pub trait Tag {
    fn tag(self^) -> i64;
}

pub struct Item {
    pub v: i64,
}
"#;
    let ext_empty = r#"import iface;

pub fn keep_imported() -> i64 {
    return 0;
}
"#;
    let ext_with_impl = r#"import iface;

pub fn keep_imported() -> i64 {
    return 0;
}

impl iface.Tag for iface.Item {
    fn tag(self^) -> i64 {
        return self.v + 70;
    }
}
"#;
    let consumer_valid_first = r#"import iface;
import ext;

pub fn read_tag(it: iface.Item) -> i64 {
    return it.v + ext.keep_imported();
}
"#;
    let consumer_src = r#"import iface;
import ext;

pub fn read_tag(it: iface.Item) -> i64 {
    return it.tag() + ext.keep_imported();
}
"#;
    let main_src = r#"import iface;
import consumer;

pub fn main() -> i32 {
    let it = iface.Item { v: 7 };
    return i32(consumer.read_tag(it));
}
"#;

    write_file(&iface_path, iface_src);
    write_file(&ext_path, ext_empty);
    write_file(&consumer_path, consumer_valid_first);
    write_file(&main_path, main_src);

    let mut session = CompilationSession::with_capacity(32);
    let r_warm = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r_warm.status,
        ResultCategory::Success,
        "warm failed: {:?}",
        r_warm.diagnostics
    );

    // Switch consumer to require `iface.Tag` impl (negative lookup -> must reject).
    write_file(&consumer_path, consumer_src);
    let r_missing_inc = session.compile_path(&main_path, &check_opts());
    let r_missing_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_ne!(r_missing_clean.status, ResultCategory::Success);
    assert_ne!(r_missing_inc.status, ResultCategory::Success);

    // Add the previously missing `impl iface.Tag for iface.Item` in `ext.zil` ONLY!
    write_file(&ext_path, ext_with_impl);
    let exe_hit = dir.join(format!("impl_hit{}", std::env::consts::EXE_SUFFIX));
    let r_hit_inc = session.compile_path(&main_path, &build_opts(exe_hit.clone()));
    let r_hit_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_eq!(
        r_hit_clean.status,
        ResultCategory::Success,
        "clean hit failed: {:?}",
        r_hit_clean.diagnostics
    );
    assert_eq!(
        r_hit_inc.status,
        ResultCategory::Success,
        "adding previously unmatched impl must invalidate consumer and succeed: {:?}",
        r_hit_inc.diagnostics
    );
    assert_eq!(r_hit_inc.full_fallback_rebuilds, 0);
    assert_eq!(r_hit_inc.candidate_rejections, 0);
    assert_eq!(run_exe_exit_code(&exe_hit), 77);

    // Remove the impl in `ext.zil` -> consumer MUST immediately re-reject!
    write_file(&ext_path, ext_empty);
    let r_removed_inc = session.compile_path(&main_path, &check_opts());
    let r_removed_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_ne!(r_removed_clean.status, ResultCategory::Success);
    assert_ne!(
        r_removed_inc.status,
        ResultCategory::Success,
        "removing matched impl MUST immediately invalidate consumer!"
    );
    assert_eq!(r_removed_inc.full_fallback_rebuilds, 0);
    assert_eq!(r_removed_inc.candidate_rejections, 0);

    let _ = fs::remove_dir_all(&dir);
}
