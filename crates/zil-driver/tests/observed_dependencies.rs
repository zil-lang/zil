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

#[test]
fn adversarial_private_impl_method_and_fn_ptr_trust_invalidate_callers() {
    // Part A: Private inherent `impl` method adding `with trust` must invalidate
    // same-module caller (cannot cut off by skipping private `impl` items).
    let dir = temp_dir("adv-priv-impl-fnptr");
    let main_path = dir.join("main.zil");

    let impl_v1 = r#"struct S {
    x: i32,
}

impl S {
    fn read_it(self^) -> i32 {
        return self.x;
    }
}

fn caller() -> i32 {
    let s = S { x: 11 };
    return s.read_it();
}

pub fn main() -> i32 {
    return caller();
}
"#;
    let impl_v2_trust = r#"struct S {
    x: i32,
}

impl S {
    fn read_it(self^) -> i32 with trust {
        return self.x;
    }
}

fn caller() -> i32 {
    let s = S { x: 11 };
    return s.read_it();
}

pub fn main() -> i32 {
    return caller();
}
"#;
    write_file(&main_path, impl_v1);
    let mut session = CompilationSession::with_capacity(32);
    let r0 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "impl v1 failed: {:?}",
        r0.diagnostics
    );

    write_file(&main_path, impl_v2_trust);
    let r1_inc = session.compile_path(&main_path, &check_opts());
    let r1_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_ne!(r1_clean.status, ResultCategory::Success);
    assert_ne!(
        r1_inc.status,
        ResultCategory::Success,
        "adding `with trust` to private inherent impl method MUST invalidate caller!"
    );
    assert_eq!(r1_inc.full_fallback_rebuilds, 0);
    assert_eq!(r1_inc.candidate_rejections, 0);

    // Part B: Function-pointer return type adding `with trust` (erased in IR FnSig,
    // enforced in typeck) MUST change `sig_fp` and invalidate cross-module caller.
    let prov_path = dir.join("prov.zil");
    let use_path = dir.join("use_cb.zil");
    let main2_path = dir.join("main2.zil");

    let prov_v1 = r#"fn ok_fn() -> i32 {
    return 7;
}

pub fn get_cb() -> fn() -> i32 {
    return ok_fn;
}
"#;
    let prov_v2_trust = r#"fn trust_fn() -> i32 with trust {
    return 7;
}

pub fn get_cb() -> fn() -> i32 with trust {
    return trust_fn;
}
"#;
    let use_src = r#"import prov;

pub fn invoke() -> i32 {
    let cb = prov.get_cb();
    return cb();
}
"#;
    let main2_src = r#"import use_cb;

pub fn main() -> i32 {
    return use_cb.invoke();
}
"#;
    write_file(&prov_path, prov_v1);
    write_file(&use_path, use_src);
    write_file(&main2_path, main2_src);

    let mut session2 = CompilationSession::with_capacity(32);
    let p0 = session2.compile_path(&main2_path, &check_opts());
    assert_eq!(
        p0.status,
        ResultCategory::Success,
        "fnptr v1 failed: {:?}",
        p0.diagnostics
    );

    write_file(&prov_path, prov_v2_trust);
    let p1_inc = session2.compile_path(&main2_path, &check_opts());
    let p1_clean = CompilationSession::new().compile_path(&main2_path, &check_opts());
    assert_ne!(p1_clean.status, ResultCategory::Success);
    assert_ne!(
        p1_inc.status,
        ResultCategory::Success,
        "changing returned FnPtr to `with trust` MUST invalidate consumer!"
    );
    assert_eq!(p1_inc.full_fallback_rebuilds, 0);
    assert_eq!(p1_inc.candidate_rejections, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_shorthand_record_must_use_reason_and_inline_transitive_edit() {
    // Part A: Shorthand record field `H { cb }` referencing a local fn adding `with trust`.
    let dir = temp_dir("adv-shorthand-inline");
    let sh_path = dir.join("shorthand.zil");
    let sh_v1 = r#"struct H {
    cb: fn() -> i32,
}

fn cb() -> i32 {
    return 5;
}

fn make_holder() -> H {
    return H { cb };
}

pub fn main() -> i32 {
    let h = make_holder();
    return (h.cb)();
}
"#;
    let sh_v2 = r#"struct H {
    cb: fn() -> i32,
}

fn cb() -> i32 with trust {
    return 5;
}

fn make_holder() -> H {
    return H { cb };
}

pub fn main() -> i32 {
    let h = make_holder();
    return (h.cb)();
}
"#;
    write_file(&sh_path, sh_v1);
    let mut s_sh = CompilationSession::with_capacity(32);
    let r0 = s_sh.compile_path(&sh_path, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "shorthand v1 failed: {:?}",
        r0.diagnostics
    );
    write_file(&sh_path, sh_v2);
    let r1_inc = s_sh.compile_path(&sh_path, &check_opts());
    let r1_clean = CompilationSession::new().compile_path(&sh_path, &check_opts());
    assert_ne!(r1_clean.status, ResultCategory::Success);
    assert_ne!(
        r1_inc.status,
        ResultCategory::Success,
        "shorthand record literal `H {{ cb }}` MUST track dependency on `cb`!"
    );
    assert_eq!(r1_inc.full_fallback_rebuilds, 0);

    // Part B: `#[must_use = "old"]` -> `#[must_use = "new"]` changes signature & diagnostics.
    let mu_leaf = dir.join("mu_leaf.zil");
    let mu_main = dir.join("mu_main.zil");
    let mu_leaf_v1 = r#"#[must_use = "old_reason"]
pub fn produce() -> i32 {
    return 1;
}
"#;
    let mu_leaf_v2 = r#"#[must_use = "new_reason"]
pub fn produce() -> i32 {
    return 1;
}
"#;
    let mu_main_ok = r#"import mu_leaf;

pub fn main() -> i32 {
    let x = mu_leaf.produce();
    return x;
}
"#;
    let mu_main_discard = r#"import mu_leaf;

pub fn main() -> i32 {
    mu_leaf.produce();
    return 0;
}
"#;
    write_file(&mu_leaf, mu_leaf_v1);
    write_file(&mu_main, mu_main_ok);
    let mut s_mu = CompilationSession::with_capacity(32);
    assert_eq!(
        s_mu.compile_path(&mu_main, &check_opts()).status,
        ResultCategory::Success
    );
    write_file(&mu_leaf, mu_leaf_v2);
    let mu_ok_r = s_mu.compile_path(&mu_main, &check_opts());
    assert_eq!(mu_ok_r.status, ResultCategory::Success);
    assert_eq!(
        mu_ok_r.reused_typeck_fns, 0,
        "editing `#[must_use = \"...\"]` string MUST invalidate producer and consumer"
    );
    write_file(&mu_main, mu_main_discard);
    let mu_err = s_mu.compile_path(&mu_main, &check_opts());
    assert_ne!(mu_err.status, ResultCategory::Success);
    assert!(
        mu_err
            .diagnostics
            .iter()
            .any(|d| d.message.contains("new_reason")),
        "diagnostic must reflect updated must_use reason string: {:?}",
        mu_err.diagnostics
    );

    // Part C: `#[inline]` wrapper calling a transitive `leaf` function whose body edits.
    let inl_leaf = dir.join("inl_leaf.zil");
    let inl_wrap = dir.join("inl_wrap.zil");
    let inl_main = dir.join("inl_main.zil");
    write_file(&inl_leaf, "pub fn val() -> i32 {\n    return 10;\n}\n");
    write_file(
        &inl_wrap,
        "import inl_leaf;\n\n#[inline]\npub fn wrap() -> i32 {\n    return inl_leaf.val() + 1;\n}\n",
    );
    write_file(
        &inl_main,
        "import inl_wrap;\n\npub fn main() -> i32 {\n    return inl_wrap.wrap();\n}\n",
    );
    let mut s_inl = CompilationSession::with_capacity(32);
    let exe_inl1 = dir.join(format!("inl1{}", std::env::consts::EXE_SUFFIX));
    let b1 = s_inl.compile_path(&inl_main, &build_opts(exe_inl1.clone()));
    assert_eq!(
        b1.status,
        ResultCategory::Success,
        "inline v1 failed: {:?}",
        b1.diagnostics
    );
    assert_eq!(run_exe_exit_code(&exe_inl1), 11);

    // Edit ONLY `inl_leaf.val()` (10 -> 25) while `inl_wrap.wrap()` text is unchanged!
    write_file(&inl_leaf, "pub fn val() -> i32 {\n    return 25;\n}\n");
    let exe_inl2 = dir.join(format!("inl2{}", std::env::consts::EXE_SUFFIX));
    let b2 = s_inl.compile_path(&inl_main, &build_opts(exe_inl2.clone()));
    assert_eq!(
        b2.status,
        ResultCategory::Success,
        "inline v2 failed: {:?}",
        b2.diagnostics
    );
    assert_eq!(b2.full_fallback_rebuilds, 0);
    assert_eq!(
        run_exe_exit_code(&exe_inl2),
        26,
        "editing transitive callee of #[inline] fn MUST invalidate caller and produce updated code"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_mutual_recursion_scc_and_body_effect_precision() {
    let dir = temp_dir("adv-scc-effects");

    // Part A: Mutual recursion `D -> A <-> B` where `D` starts suspending -> both A and B
    // must be invalidated together and `run_sync` calling `B` must immediately reject.
    let scc_leaf = dir.join("scc_leaf.zil");
    let scc_mid = dir.join("scc_mid.zil");
    let scc_main = dir.join("scc_main.zil");
    write_file(
        &scc_leaf,
        "pub fn leaf_op(x: i32) -> i32 {\n    return x + 1;\n}\n",
    );
    write_file(
        &scc_mid,
        r#"import scc_leaf;

pub fn alpha(n: i32) -> i32 {
    if n <= 0 {
        return scc_leaf.leaf_op(n);
    }
    return beta(n - 1);
}

pub fn beta(n: i32) -> i32 {
    if n <= 0 {
        return 0;
    }
    return alpha(n - 1);
}
"#,
    );
    write_file(
        &scc_main,
        r#"import scc_mid;

fn run_sync(n: i32) -> i32 with sync {
    return scc_mid.beta(n);
}

pub fn main() -> i32 {
    return run_sync(4);
}
"#,
    );
    let mut s_scc = CompilationSession::with_capacity(32);
    let r0 = s_scc.compile_path(&scc_main, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "scc v1 failed: {:?}",
        r0.diagnostics
    );

    write_file(
        &scc_leaf,
        "pub fn leaf_op(x: i32) -> i32 {\n    yield_now();\n    return x + 1;\n}\n",
    );
    let r1_inc = s_scc.compile_path(&scc_main, &check_opts());
    let r1_clean = CompilationSession::new().compile_path(&scc_main, &check_opts());
    assert_eq!(r1_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r1_inc.status,
        ResultCategory::SafeReject,
        "mutual recursion SCC (alpha <-> beta) MUST propagate suspension from leaf_op to sync caller!"
    );
    assert_eq!(r1_inc.full_fallback_rebuilds, 0);
    assert_eq!(r1_inc.candidate_rejections, 0);

    // Part B: Tuple return provenance swap `(a, b) -> (b, a)` must change per-field
    // `ret_field_param_masks` and invalidate caller mutating `b` while holding `p.0`.
    let tup_leaf = dir.join("tup_leaf.zil");
    let tup_main = dir.join("tup_main.zil");
    write_file(
        &tup_leaf,
        "pub fn pair<@r>(a: i32^r, b: i32^r) -> (i32^r, i32^r) {\n    return (a, b);\n}\n",
    );
    write_file(
        &tup_main,
        r#"import tup_leaf;

pub fn main() -> i32 {
    var a: i32 = 10;
    var b: i32 = 20;
    let p = tup_leaf.pair(a^, b^);
    let first: i32^ = p.0;
    b = 30;
    return first.*;
}
"#,
    );
    let mut s_tup = CompilationSession::with_capacity(32);
    let t0 = s_tup.compile_path(&tup_main, &check_opts());
    assert_eq!(
        t0.status,
        ResultCategory::Success,
        "tuple v1 failed: {:?}",
        t0.diagnostics
    );
    write_file(
        &tup_leaf,
        "pub fn pair<@r>(a: i32^r, b: i32^r) -> (i32^r, i32^r) {\n    return (b, a);\n}\n",
    );
    let t1_inc = s_tup.compile_path(&tup_main, &check_opts());
    let t1_clean = CompilationSession::new().compile_path(&tup_main, &check_opts());
    assert_eq!(t1_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        t1_inc.status,
        ResultCategory::SafeReject,
        "swapping tuple return elements `(a, b) -> (b, a)` MUST invalidate caller!"
    );
    assert_eq!(t1_inc.full_fallback_rebuilds, 0);
    assert_eq!(t1_inc.candidate_rejections, 0);

    // Part C: Receiver field read `self.a -> self.b` must update `receiver_fields` and
    // invalidate caller holding exclusive borrow on `p.b` across `read_field(p^)`.
    let rf_leaf = dir.join("rf_leaf.zil");
    let rf_main = dir.join("rf_main.zil");
    write_file(
        &rf_leaf,
        "pub struct Pair {\n    pub a: i32,\n    pub b: i32,\n}\n\npub fn read_field(p: Pair^) -> i32 {\n    return p.a;\n}\n",
    );
    write_file(
        &rf_main,
        r#"import rf_leaf;

pub fn main() -> i32 {
    var p = rf_leaf.Pair { a: 3, b: 4 };
    let bm: i32~ = p.b~;
    let x = rf_leaf.read_field(p^);
    bm.* = 9;
    return x + p.b;
}
"#,
    );
    let mut s_rf = CompilationSession::with_capacity(32);
    let rf0 = s_rf.compile_path(&rf_main, &check_opts());
    assert_eq!(
        rf0.status,
        ResultCategory::Success,
        "recv field v1 failed: {:?}",
        rf0.diagnostics
    );
    write_file(
        &rf_leaf,
        "pub struct Pair {\n    pub a: i32,\n    pub b: i32,\n}\n\npub fn read_field(p: Pair^) -> i32 {\n    return p.b;\n}\n",
    );
    let rf1_inc = s_rf.compile_path(&rf_main, &check_opts());
    let rf1_clean = CompilationSession::new().compile_path(&rf_main, &check_opts());
    assert_eq!(rf1_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        rf1_inc.status,
        ResultCategory::SafeReject,
        "changing receiver field read `p.a -> p.b` MUST invalidate caller holding `p.b~`!"
    );
    assert_eq!(
        rf1_inc.full_fallback_rebuilds,
        0,
        "unexpected fallback: reason={:?}, reused={}/{}, cert_hits={}",
        rf1_inc.fallback_reason,
        rf1_inc.reused_typeck_fns,
        rf1_inc.total_typeck_fns,
        rf1_inc.reused_cert_fns
    );
    assert_eq!(rf1_inc.candidate_rejections, 0);

    // Part D: `Vec.push` address-storing + mutating effect (`addr_store_params`,
    // `mutating_params`) added to helper must change `effect_fp`, advance
    // `Dimension::Effects` in `ObservedGraph`, invalidate caller (`reused == 0`),
    // and produce updated native exit code.
    let vp_leaf = dir.join("vp_leaf.zil");
    let vp_main = dir.join("vp_main.zil");
    write_file(
        &vp_leaf,
        "pub fn maybe_store<@r>(v: Vec<i32^r>~, x: i32^r) -> i32 {\n    _ = v;\n    return x.*;\n}\n",
    );
    write_file(
        &vp_main,
        r#"import vp_leaf;

pub fn main() -> i32 {
    let x: i32 = 5;
    var v: Vec<i32^> = Vec.new();
    let _ = vp_leaf.maybe_store(v~, x^);
    return i32(v.len());
}
"#,
    );
    let mut s_vp = CompilationSession::with_capacity(32);
    let exe_vp1 = dir.join(format!("vp1{}", std::env::consts::EXE_SUFFIX));
    let vp0 = s_vp.compile_path(&vp_main, &build_opts(exe_vp1.clone()));
    assert_eq!(
        vp0.status,
        ResultCategory::Success,
        "vec push v1 failed: {:?}",
        vp0.diagnostics
    );
    assert_eq!(run_exe_exit_code(&exe_vp1), 0);

    write_file(
        &vp_leaf,
        "pub fn maybe_store<@r>(v: Vec<i32^r>~, x: i32^r) -> i32 {\n    v.push(x);\n    return x.*;\n}\n",
    );
    let exe_vp2 = dir.join(format!("vp2{}", std::env::consts::EXE_SUFFIX));
    let vp1_inc = s_vp.compile_path(&vp_main, &build_opts(exe_vp2.clone()));
    assert_eq!(
        vp1_inc.status,
        ResultCategory::Success,
        "vec push v2 failed: {:?}",
        vp1_inc.diagnostics
    );
    assert_eq!(
        vp1_inc.reused_typeck_fns, 0,
        "adding `v.push(x)` MUST change effect_fp and invalidate caller (reused={}/{})",
        vp1_inc.reused_typeck_fns, vp1_inc.total_typeck_fns
    );
    assert_eq!(vp1_inc.full_fallback_rebuilds, 0);
    assert_eq!(vp1_inc.candidate_rejections, 0);
    assert_eq!(run_exe_exit_code(&exe_vp2), 1);
    {
        let graph = s_vp.observed_graph();
        let rev = graph.current_revision();
        let entry = graph
            .entries()
            .find(|(k, _)| {
                k.kind == QueryKind::FnBody
                    && k.def == DefKey::symbol("vp_leaf", "val", "fn", "vp_leaf.maybe_store")
            })
            .map(|(_, e)| e)
            .expect("vp_leaf.maybe_store in observed graph");
        assert_eq!(
            entry.changed_at(Dimension::Effects),
            rev,
            "adding `v.push(x)` must advance Dimension::Effects"
        );
        assert!(
            entry.changed_at(Dimension::Signature) < rev,
            "surface signature did not change"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_uninstantiated_generics_same_file_and_cross_module_rejected() {
    let dir = temp_dir("adv-uninstantiated-generics");

    // Part A: Same-file edit introduces a type error inside an uninstantiated generic fn.
    let same_main = dir.join("same_main.zil");
    write_file(
        &same_main,
        r#"pub fn unused_gen<T>(x: T) -> i32 {
    _ = x;
    return 1;
}

pub fn main() -> i32 {
    return 0;
}
"#,
    );
    let mut s_same = CompilationSession::with_capacity(32);
    let r0 = s_same.compile_path(&same_main, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "same v1 failed: {:?}",
        r0.diagnostics
    );

    write_file(
        &same_main,
        r#"pub fn unused_gen<T>(x: T) -> i32 {
    _ = x;
    let bad: i32 = true;
    return bad;
}

pub fn main() -> i32 {
    return 0;
}
"#,
    );
    let r1_inc = s_same.compile_path(&same_main, &check_opts());
    let r1_clean = CompilationSession::new().compile_path(&same_main, &check_opts());
    assert_eq!(r1_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r1_inc.status,
        ResultCategory::SafeReject,
        "type error in edited uninstantiated generic MUST NOT be silently skipped"
    );

    // Part B: Cross-module edit flips `leaf.f()` return type `i32 -> bool`, breaking
    // uninstantiated generic `mid.gen_use<T>` in an untouched importing module.
    let leaf = dir.join("gen_leaf.zil");
    let mid = dir.join("gen_mid.zil");
    let main = dir.join("gen_main.zil");
    write_file(&leaf, "pub fn f() -> i32 {\n    return 7;\n}\n");
    write_file(
        &mid,
        r#"import gen_leaf;

pub fn gen_use<T>(x: T) -> i32 {
    _ = x;
    return gen_leaf.f();
}

pub fn live() -> i32 {
    return 1;
}
"#,
    );
    write_file(
        &main,
        r#"import gen_mid;

pub fn main() -> i32 {
    return gen_mid.live();
}
"#,
    );
    let mut s_cross = CompilationSession::with_capacity(32);
    let c0 = s_cross.compile_path(&main, &check_opts());
    assert_eq!(
        c0.status,
        ResultCategory::Success,
        "cross v1 failed: {:?}",
        c0.diagnostics
    );

    write_file(&leaf, "pub fn f() -> bool {\n    return true;\n}\n");
    let c1_inc = s_cross.compile_path(&main, &check_opts());
    let c1_clean = CompilationSession::new().compile_path(&main, &check_opts());
    assert_eq!(c1_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        c1_inc.status,
        ResultCategory::SafeReject,
        "cross-module signature flip breaking uninstantiated generic MUST be rejected"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_unequal_depth_diamond_no_stale_seed_or_baseline_poisoning() {
    let dir = temp_dir("adv-unequal-diamond");
    let leaf = dir.join("dia_leaf.zil");
    let m1 = dir.join("dia_m1.zil");
    let m2 = dir.join("dia_m2.zil");
    let agg = dir.join("dia_agg.zil");
    let main = dir.join("dia_main.zil");

    // Unequal-depth diamond:
    //   d (level 0)
    //   m1 -> d (level 1)
    //   m2 -> m1 (level 2)
    //   a -> {d(dummy^), m2(p)} (level 3; receiver_fields on `p` comes strictly from `m2`)
    //   main -> a (level 4)
    write_file(
        &leaf,
        r#"pub struct Pair {
    pub a: i32,
    pub b: i32,
}

pub fn d(p: Pair^) -> i32 {
    return p.a;
}
"#,
    );
    write_file(
        &m1,
        r#"import dia_leaf;

pub fn m1(p: dia_leaf.Pair^) -> i32 {
    return dia_leaf.d(p);
}
"#,
    );
    write_file(
        &m2,
        r#"import dia_leaf;
import dia_m1;

pub fn m2(p: dia_leaf.Pair^) -> i32 {
    return dia_m1.m1(p);
}
"#,
    );
    write_file(
        &agg,
        r#"import dia_leaf;
import dia_m2;

pub fn a(p: dia_leaf.Pair^) -> i32 {
    let dummy = dia_leaf.Pair { a: 1, b: 2 };
    let _ = dia_leaf.d(dummy^);
    return dia_m2.m2(p);
}
"#,
    );
    write_file(
        &main,
        r#"import dia_leaf;
import dia_agg;

pub fn main() -> i32 {
    var p = dia_leaf.Pair { a: 3, b: 4 };
    let bm: i32~ = p.b~;
    let x = dia_agg.a(p^);
    bm.* = 9;
    return x + p.b;
}
"#,
    );

    // Part A: Immediate rejection when `d` flips `p.a -> p.b` across unequal-depth diamond.
    let mut sess = CompilationSession::with_capacity(32);
    let r0 = sess.compile_path(&main, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "diamond v1 failed: {:?}",
        r0.diagnostics
    );

    write_file(
        &leaf,
        r#"pub struct Pair {
    pub a: i32,
    pub b: i32,
}

pub fn d(p: Pair^) -> i32 {
    return p.b;
}
"#,
    );
    let r1_inc = sess.compile_path(&main, &check_opts());
    let r1_clean = CompilationSession::new().compile_path(&main, &check_opts());
    assert_eq!(r1_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r1_inc.status,
        ResultCategory::SafeReject,
        "unequal-depth diamond MUST finalize m2 before evaluating a and invalidate main"
    );
    assert_eq!(r1_inc.full_fallback_rebuilds, 0);
    assert_eq!(r1_inc.candidate_rejections, 0);

    // Part B: Verify persisted baseline for `a` is NOT poisoned on a succeeding Rev 2,
    // so a subsequent Rev 3 adding a conflicting borrow on `p.b~` is rejected without fallback.
    let main_ok = dir.join("dia_main_ok.zil");
    write_file(
        &leaf,
        r#"pub struct Pair {
    pub a: i32,
    pub b: i32,
}

pub fn d(p: Pair^) -> i32 {
    return p.a;
}
"#,
    );
    write_file(
        &main_ok,
        r#"import dia_leaf;
import dia_agg;

pub fn main() -> i32 {
    var p = dia_leaf.Pair { a: 3, b: 4 };
    return dia_agg.a(p^);
}
"#,
    );
    let mut sess_b = CompilationSession::with_capacity(32);
    let b0 = sess_b.compile_path(&main_ok, &check_opts());
    assert_eq!(
        b0.status,
        ResultCategory::Success,
        "diamond part B v1 failed: {:?}",
        b0.diagnostics
    );

    // Rev 2: flip `d` from `p.a` to `p.b` while `main_ok` succeeds (commits next_observed).
    write_file(
        &leaf,
        r#"pub struct Pair {
    pub a: i32,
    pub b: i32,
}

pub fn d(p: Pair^) -> i32 {
    return p.b;
}
"#,
    );
    let b1 = sess_b.compile_path(&main_ok, &check_opts());
    assert_eq!(
        b1.status,
        ResultCategory::Success,
        "diamond part B v2 failed: {:?}",
        b1.diagnostics
    );
    assert_eq!(b1.full_fallback_rebuilds, 0);

    // Rev 3: introduce `p.b~` conflict in `main_ok`; `dia_agg.a` stays reused with its
    // freshly computed Rev-2 summary `{b}`, so solver MUST reject cleanly without fallback.
    write_file(
        &main_ok,
        r#"import dia_leaf;
import dia_agg;

pub fn main() -> i32 {
    var p = dia_leaf.Pair { a: 3, b: 4 };
    let bm: i32~ = p.b~;
    let x = dia_agg.a(p^);
    bm.* = 9;
    return x + p.b;
}
"#,
    );
    let b2_inc = sess_b.compile_path(&main_ok, &check_opts());
    let b2_clean = CompilationSession::new().compile_path(&main_ok, &check_opts());
    assert_eq!(b2_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        b2_inc.status,
        ResultCategory::SafeReject,
        "Rev-2 persisted baseline for `dia_agg.a` must reflect updated `{{b}}` receiver footprint"
    );
    assert_eq!(b2_inc.full_fallback_rebuilds, 0);
    assert_eq!(b2_inc.candidate_rejections, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_non_imported_cross_module_trait_impl_body_effect_invalidates() {
    let dir = temp_dir("adv-non-imported-impl");
    let iface = dir.join("ni_iface.zil");
    let ext = dir.join("ni_ext.zil");
    let consumer = dir.join("ni_consumer.zil");
    let main = dir.join("ni_main.zil");

    write_file(
        &iface,
        r#"pub struct Pair {
    pub a: i32,
    pub b: i32,
}

pub trait Ops {
    fn read_ops(self^) -> i32;
}
"#,
    );
    write_file(
        &ext,
        r#"import ni_iface;

impl ni_iface.Ops for ni_iface.Pair {
    fn read_ops(self^) -> i32 {
        return self.a;
    }
}
"#,
    );
    // `consumer` imports ONLY `ni_iface` (NOT `ni_ext`)!
    write_file(
        &consumer,
        r#"import ni_iface;

pub fn use_ops(p: ni_iface.Pair^) -> i32 {
    return p.read_ops();
}
"#,
    );
    write_file(
        &main,
        r#"import ni_iface;
import ni_ext;
import ni_consumer;

pub fn main() -> i32 {
    var p = ni_iface.Pair { a: 3, b: 4 };
    let bm: i32~ = p.b~;
    let x = ni_consumer.use_ops(p^);
    bm.* = 9;
    return x + p.b;
}
"#,
    );

    let mut sess = CompilationSession::with_capacity(32);
    let r0 = sess.compile_path(&main, &check_opts());
    assert_eq!(
        r0.status,
        ResultCategory::Success,
        "ni_impl v1 failed: {:?}",
        r0.diagnostics
    );

    // Rev 2a: Effect-preserving edit in `ni_ext` (`self.a -> self.a + 1`) still hits early cutoff!
    write_file(
        &ext,
        r#"import ni_iface;

impl ni_iface.Ops for ni_iface.Pair {
    fn read_ops(self^) -> i32 {
        return self.a + 1;
    }
}
"#,
    );
    let r1 = sess.compile_path(&main, &check_opts());
    assert_eq!(
        r1.status,
        ResultCategory::Success,
        "ni_impl v2a failed: {:?}",
        r1.diagnostics
    );
    assert_eq!(
        r1.reused_typeck_fns, 1,
        "effect-preserving trait impl body edit should reuse non-importing consumer via early cutoff, got {}/{}",
        r1.reused_typeck_fns, r1.total_typeck_fns
    );
    assert_eq!(r1.full_fallback_rebuilds, 0);

    // Rev 2b: Effect-changing edit in `ni_ext` (`self.a + 1 -> self.b`) MUST bypass
    // untouched-closure `ReuseImmediate` on `ni_consumer`, invalidate `ni_consumer.use_ops`
    // and `main`, and reject cleanly without fallback.
    write_file(
        &ext,
        r#"import ni_iface;

impl ni_iface.Ops for ni_iface.Pair {
    fn read_ops(self^) -> i32 {
        return self.b;
    }
}
"#,
    );
    let r2_inc = sess.compile_path(&main, &check_opts());
    let r2_clean = CompilationSession::new().compile_path(&main, &check_opts());
    assert_eq!(r2_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r2_inc.status,
        ResultCategory::SafeReject,
        "non-imported trait impl body edit `self.a -> self.b` MUST invalidate consumer & main"
    );
    assert_eq!(
        r2_inc.reused_typeck_fns, 0,
        "effect-changing trait impl body edit MUST invalidate non-importing consumer too"
    );
    assert_eq!(r2_inc.full_fallback_rebuilds, 0);
    assert_eq!(r2_inc.candidate_rejections, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn graph_handoff_snapshot_binding_inline_refresh_and_method_effects() {
    let dir = temp_dir("graph-handoff");

    // Part A: A -> B -> A exact restore + A -> B -> A -> C diffing against A (not B!)
    // + VerifiedProgram::snapshot_key binding + disk cache hit marking graph unavailable.
    let restore_main = dir.join("restore_main.zil");
    let sem_cache = dir.join("sem-cache");
    let src_a = r#"fn only_in_a() -> i32 {
    return 10;
}

fn stable_fn() -> i32 {
    return 1;
}

pub fn main() -> i32 {
    return only_in_a() + stable_fn();
}
"#;
    let src_b = r#"fn only_in_b() -> i32 {
    return 20;
}

fn stable_fn() -> i32 {
    return 2;
}

pub fn main() -> i32 {
    return only_in_b() + stable_fn();
}
"#;
    let src_c = r#"fn only_in_a() -> i32 {
    return 11;
}

fn stable_fn() -> i32 {
    return 1;
}

pub fn main() -> i32 {
    return only_in_a() + stable_fn();
}
"#;

    let mut sess = CompilationSession::with_capacity(32);
    let mut disk_opts = check_opts();
    disk_opts.semantic_cache = Some(sem_cache.clone());

    write_file(&restore_main, src_a);
    let prog_a = match sess.prepare_verified_path(&restore_main, &disk_opts, false) {
        zil_driver::FrontendResult::Ready { program, report } => {
            assert_eq!(report.status, ResultCategory::Success);
            assert_eq!(report.verification_runs, 1);
            program
        }
        zil_driver::FrontendResult::Stopped(r) => panic!("A failed: {:?}", r.diagnostics),
    };
    assert!(sess.observed_graph().is_valid_for(prog_a.snapshot_key()));
    let fp_a_main = sess
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "main")
        .unwrap()
        .1
        .dimension_fp(Dimension::Implementation);

    // Move to B.
    write_file(&restore_main, src_b);
    let prog_b = match sess.prepare_verified_path(&restore_main, &disk_opts, false) {
        zil_driver::FrontendResult::Ready { program, report } => {
            assert_eq!(report.status, ResultCategory::Success);
            program
        }
        zil_driver::FrontendResult::Stopped(r) => panic!("B failed: {:?}", r.diagnostics),
    };
    assert!(sess.observed_graph().is_valid_for(prog_b.snapshot_key()));
    assert!(!sess.observed_graph().is_valid_for(prog_a.snapshot_key()));
    let fp_b_main = sess
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "main")
        .unwrap()
        .1
        .dimension_fp(Dimension::Implementation);
    assert_ne!(fp_a_main, fp_b_main);

    // Return to A (exact memory cache hit!): graph MUST restore A's facts and tombstone `only_in_b`.
    write_file(&restore_main, src_a);
    let prog_a2 = match sess.prepare_verified_path(&restore_main, &disk_opts, false) {
        zil_driver::FrontendResult::Ready { program, report } => {
            assert_eq!(report.status, ResultCategory::Success);
            assert_eq!(report.verification_runs, 1);
            assert!(report.cache_hit);
            program
        }
        zil_driver::FrontendResult::Stopped(r) => panic!("A2 failed: {:?}", r.diagnostics),
    };
    assert_eq!(prog_a2.snapshot_key(), prog_a.snapshot_key());
    assert!(sess.observed_graph().is_valid_for(prog_a2.snapshot_key()));
    let fp_a2_main = sess
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "main")
        .unwrap()
        .1
        .dimension_fp(Dimension::Implementation);
    assert_eq!(
        fp_a2_main, fp_a_main,
        "A -> B -> A must restore A's graph facts"
    );
    let only_b_entry = sess
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "only_in_b")
        .map(|(_, e)| e)
        .expect("only_in_b tombstoned after returning to A");
    assert!(only_b_entry.value.is_none());

    // Edit A -> C: MUST diff against restored A (NOT B!), so `stable_fn` keeps unchanged `changed_at`.
    let rev_a2 = sess.observed_graph().current_revision();
    write_file(&restore_main, src_c);
    let prog_c = match sess.prepare_verified_path(&restore_main, &disk_opts, false) {
        zil_driver::FrontendResult::Ready { program, report } => {
            assert_eq!(report.status, ResultCategory::Success);
            assert_eq!(report.full_fallback_rebuilds, 0);
            program
        }
        zil_driver::FrontendResult::Stopped(r) => panic!("C failed: {:?}", r.diagnostics),
    };
    assert!(sess.observed_graph().is_valid_for(prog_c.snapshot_key()));
    let rev_c = sess.observed_graph().current_revision();
    assert!(rev_c > rev_a2);
    let stable_c = sess
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "stable_fn")
        .unwrap()
        .1;
    assert!(
        stable_c.changed_at(Dimension::Implementation) < rev_c,
        "A -> B -> A -> C must diff against A so unchanged `stable_fn` does not change at rev_c"
    );
    assert_eq!(stable_c.revision.verified_at, rev_c);
    let only_a_c = sess
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "only_in_a")
        .unwrap()
        .1;
    assert_eq!(only_a_c.changed_at(Dimension::Implementation), rev_c);

    // Fresh session hitting disk semantic cache for A lacks observed dependency facts ->
    // MUST explicitly report graph unavailable so downstream consumers recompute conservatively.
    write_file(&restore_main, src_a);
    let mut disk_sess = CompilationSession::with_capacity(32);
    let prog_disk = match disk_sess.prepare_verified_path(&restore_main, &disk_opts, false) {
        zil_driver::FrontendResult::Ready { program, report } => {
            assert_eq!(report.status, ResultCategory::Success);
            assert_eq!(report.verification_runs, 1);
            assert!(report.cache_hit, "expected disk semantic cache hit");
            program
        }
        zil_driver::FrontendResult::Stopped(r) => panic!("disk hit failed: {:?}", r.diagnostics),
    };
    assert!(
        !disk_sess.observed_graph().is_available(),
        "disk-only cache hit without observed facts must mark graph unavailable"
    );
    assert!(
        !disk_sess
            .observed_graph()
            .is_valid_for(prog_disk.snapshot_key()),
        "consumer must reject unavailable graph for disk-hit VerifiedProgram"
    );

    // Part B: `#[inline]` callee body change refreshes caller's read edge & `verified_at`
    // while preserving caller's unchanged `changed_at`.
    let inline_main = dir.join("inline_main.zil");
    let inline_v1 =
        "#[inline]\nfn helper() -> i32 { return 1; }\npub fn main() -> i32 { return helper(); }\n";
    let inline_v2 =
        "#[inline]\nfn helper() -> i32 { return 2; }\npub fn main() -> i32 { return helper(); }\n";
    let mut inline_sess = CompilationSession::with_capacity(32);
    write_file(&inline_main, inline_v1);
    assert_eq!(
        inline_sess.compile_path(&inline_main, &check_opts()).status,
        ResultCategory::Success
    );
    let main_rev1_impl_changed = inline_sess
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "main")
        .unwrap()
        .1
        .changed_at(Dimension::Implementation);
    write_file(&inline_main, inline_v2);
    assert_eq!(
        inline_sess.compile_path(&inline_main, &check_opts()).status,
        ResultCategory::Success
    );
    let g_inline = inline_sess.observed_graph();
    let rev2 = g_inline.current_revision();
    let (_, caller) = g_inline
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "main")
        .unwrap();
    assert_eq!(caller.revision.verified_at, rev2);
    assert_eq!(
        caller.changed_at(Dimension::Implementation),
        main_rev1_impl_changed,
        "recomputed caller with unchanged outputs must preserve changed_at"
    );
    let inline_edge = caller
        .edges
        .iter()
        .find(|e| e.producer.def.name == "helper" && e.dimension == Dimension::Implementation)
        .expect("inline implementation edge");
    assert_eq!(
        inline_edge.observed,
        g_inline
            .get(&inline_edge.producer)
            .unwrap()
            .dimension_fp(Dimension::Implementation),
        "inline read edge must carry helper's updated implementation fingerprint"
    );

    // Part C: Receiver method call publishes Signature + Effects edges from typeck facts,
    // reverse lookup finds untouched call site when method body & effects change,
    // and direct resolved calls report `edges_complete == true` while `dyn` calls report `false`.
    let method_main = dir.join("method_main.zil");
    let method_v1 = r#"struct Pair {
    a: i32,
    b: i32,
}

trait Reader {
    fn get(self^) -> i32;
}

impl Pair {
    fn take_field(self^) -> i32 {
        return self.a;
    }
}

impl Reader for Pair {
    fn get(self^) -> i32 {
        return self.a;
    }
}

fn use_direct(p: Pair^) -> i32 {
    return p.take_field();
}

fn use_dyn(r: (dyn Reader)^) -> i32 {
    return r.get();
}

pub fn main() -> i32 {
    let p = Pair { a: 8, b: 9 };
    return use_direct(p^) + use_dyn(p^);
}
"#;
    let method_v2 = method_v1.replace(
        "return self.a;\n    }\n}\n\nimpl Reader",
        "return self.b;\n    }\n}\n\nimpl Reader",
    );
    let mut method_sess = CompilationSession::with_capacity(32);
    write_file(&method_main, method_v1);
    assert_eq!(
        method_sess.compile_path(&method_main, &check_opts()).status,
        ResultCategory::Success
    );
    {
        let gm = method_sess.observed_graph();
        let (method_key, _) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Pair::take_field")
            .expect("Pair::take_field node");
        let (use_direct_key, use_direct_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "use_direct")
            .expect("use_direct node");
        assert!(
            use_direct_entry.edges_complete,
            "direct method call must be edges_complete"
        );
        assert!(
            use_direct_entry
                .edges
                .iter()
                .any(|e| &e.producer == method_key && e.dimension == Dimension::Signature),
            "missing method Signature edge"
        );
        assert!(
            use_direct_entry
                .edges
                .iter()
                .any(|e| &e.producer == method_key && e.dimension == Dimension::Effects),
            "missing method Effects edge"
        );
        assert!(
            gm.consumers_of(method_key, Dimension::Effects)
                .contains(use_direct_key),
            "reverse index must find use_direct from Pair::take_field Effects"
        );
        let (_, use_dyn_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "use_dyn")
            .expect("use_dyn node");
        assert!(
            !use_dyn_entry.edges_complete,
            "dyn dispatch call must report conservative edges_complete == false"
        );
    }

    // Mutate `Pair::take_field` body & effect (`self.a -> self.b`) while `use_direct` is untouched.
    write_file(&method_main, &method_v2);
    assert_eq!(
        method_sess.compile_path(&method_main, &check_opts()).status,
        ResultCategory::Success
    );
    {
        let gm = method_sess.observed_graph();
        let rev = gm.current_revision();
        let (method_key, method_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Pair::take_field")
            .expect("Pair::take_field node v2");
        let (use_direct_key, use_direct_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "use_direct")
            .expect("use_direct node v2");
        assert_eq!(method_entry.changed_at(Dimension::Effects), rev);
        assert!(
            gm.consumers_of(method_key, Dimension::Effects)
                .contains(use_direct_key),
            "reverse index must still locate untouched call site consumer after method effect edit"
        );
        let eff_edge = use_direct_entry
            .edges
            .iter()
            .find(|e| &e.producer == method_key && e.dimension == Dimension::Effects)
            .expect("updated method Effects edge");
        assert_eq!(
            eff_edge.observed,
            method_entry.dimension_fp(Dimension::Effects),
            "caller method Effects edge must refresh to updated producer Effects fp"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn round3_soundness_and_graph_edge_regressions() {
    let dir = temp_dir("round3-soundness");

    // R3-1: Generic-mediated active chain `d -> g<X> -> t -> d2` where Rev 2 edits
    // BOTH `d2` (adding `yield_now()`) and `d` while leaving `t` untouched (`TentativeReuse`).
    // `d` MUST NOT lower before `t` settles or trust unsettled `t.may_suspend == false`,
    // so Rev 3 adding `defer { _ = d(); }` in `main` (with `d` reused) MUST SafeReject!
    let r31_path = dir.join("r31_gen_scc.zil");
    let r31_v1 = r#"fn d2(x: i32) -> i32 {
    return x + 1;
}

fn t(x: i32) -> i32 {
    return d2(x);
}

fn g<T>(x: T) -> i32 {
    _ = x;
    return t(1);
}

fn d() -> i32 {
    return g(1);
}

pub fn main() -> i32 {
    return d();
}
"#;
    let r31_v2 = r#"fn d2(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn t(x: i32) -> i32 {
    return d2(x);
}

fn g<T>(x: T) -> i32 {
    _ = x;
    return t(1);
}

fn d() -> i32 {
    return g(2);
}

pub fn main() -> i32 {
    return d();
}
"#;
    let r31_v3 = r#"fn d2(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn t(x: i32) -> i32 {
    return d2(x);
}

fn g<T>(x: T) -> i32 {
    _ = x;
    return t(1);
}

fn d() -> i32 {
    return g(2);
}

pub fn main() -> i32 {
    defer {
        _ = d();
    }
    return 0;
}
"#;
    let mut s_r31 = CompilationSession::with_capacity(32);
    write_file(&r31_path, r31_v1);
    let r31_r1 = s_r31.compile_path(&r31_path, &check_opts());
    assert_eq!(
        r31_r1.status,
        ResultCategory::Success,
        "R3-1 v1 failed: {:?}",
        r31_r1.diagnostics
    );
    write_file(&r31_path, r31_v2);
    let r31_r2 = s_r31.compile_path(&r31_path, &check_opts());
    assert_eq!(
        r31_r2.status,
        ResultCategory::Success,
        "R3-1 v2 failed: {:?}",
        r31_r2.diagnostics
    );
    write_file(&r31_path, r31_v3);
    let r31_inc = s_r31.compile_path(&r31_path, &check_opts());
    let r31_clean = CompilationSession::new().compile_path(&r31_path, &check_opts());
    assert_eq!(r31_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r31_inc.status,
        ResultCategory::SafeReject,
        "R3-1: generic-mediated chain d -> g<i32> -> t -> d2 MUST propagate suspension into reused d for Rev 3 defer check!"
    );

    // R3-2: Single-file `for x in c` implicitly invokes `Counter::next`. Editing `next`
    // to suspend while `drain` and `main` are untouched MUST invalidate `drain` and reject `defer`.
    let r32_path = dir.join("r32_for_next.zil");
    let r32_v1 = r#"struct Counter {
    n: i32,
}

impl Counter {
    fn next(self~) -> Option<i32> {
        if self.n <= 0 {
            return Option.None;
        }
        let v = self.n;
        self.n = self.n - 1;
        return Option.Some(v);
    }
}

fn drain() -> i32 {
    var c = Counter { n: 2 };
    var sum: i32 = 0;
    for x in c {
        sum = sum + x;
    }
    return sum;
}

pub fn main() -> i32 {
    defer {
        _ = drain();
    }
    return 0;
}
"#;
    let r32_v2 = r32_v1.replace("if self.n <= 0 {", "yield_now();\n        if self.n <= 0 {");
    let mut s_r32 = CompilationSession::with_capacity(32);
    write_file(&r32_path, r32_v1);
    let r32_r1 = s_r32.compile_path(&r32_path, &check_opts());
    assert_eq!(
        r32_r1.status,
        ResultCategory::Success,
        "R3-2 v1 failed: {:?}",
        r32_r1.diagnostics
    );
    write_file(&r32_path, &r32_v2);
    let r32_inc = s_r32.compile_path(&r32_path, &check_opts());
    let r32_clean = CompilationSession::new().compile_path(&r32_path, &check_opts());
    assert_eq!(r32_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r32_inc.status,
        ResultCategory::SafeReject,
        "R3-2: implicit `for`-loop `next` suspension MUST invalidate `drain` and reject `defer`!"
    );

    // R3-3: Implicit `Drop` calls MUST appear in `ObservedGraph` while keeping `edges_complete == true`.
    let r33_path = dir.join("r33_drop_edge.zil");
    let r33_src = r#"struct Guard {
    x: i32,
}

impl Drop for Guard {
    fn drop(self~) {
    }
}

fn use_guard() -> i32 {
    let g = Guard { x: 7 };
    return g.x;
}

pub fn main() -> i32 {
    return use_guard();
}
"#;
    let mut s_r33 = CompilationSession::with_capacity(32);
    write_file(&r33_path, r33_src);
    let r33_res = s_r33.compile_path(&r33_path, &check_opts());
    assert_eq!(
        r33_res.status,
        ResultCategory::Success,
        "R3-3 failed: {:?}",
        r33_res.diagnostics
    );
    {
        let gm = s_r33.observed_graph();
        let (drop_key, _) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Guard.$drop")
            .expect("Guard.$drop node in ObservedGraph");
        let (use_key, use_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "use_guard")
            .expect("use_guard node in ObservedGraph");
        assert!(
            use_entry.edges_complete,
            "direct concrete Drop must keep edges_complete == true"
        );
        assert!(
            use_entry
                .edges
                .iter()
                .any(|e| &e.producer == drop_key && e.dimension == Dimension::Effects),
            "R3-3: use_guard must publish implicit Guard.$drop edge: {:?}",
            use_entry.edges
        );
        assert!(
            gm.consumers_of(drop_key, Dimension::Effects)
                .contains(use_key),
            "R3-3: reverse index must locate use_guard from Guard.$drop"
        );
    }

    // R3-4: `#[inline]` `impl` methods MUST preserve attributes so callers publish
    // `Dimension::Implementation` edges and refresh on body edits.
    let r34_path = dir.join("r34_inline_method.zil");
    let r34_v1 = r#"struct Pair {
    a: i32,
    b: i32,
}

impl Pair {
    #[inline]
    fn take_field(self^) -> i32 {
        return self.a;
    }
}

fn use_direct(p: Pair^) -> i32 {
    return p.take_field();
}

pub fn main() -> i32 {
    let p = Pair { a: 4, b: 9 };
    return use_direct(p^);
}
"#;
    let r34_v2 = r34_v1.replace("return self.a;", "return self.b;");
    let mut s_r34 = CompilationSession::with_capacity(32);
    write_file(&r34_path, r34_v1);
    let r34_r1 = s_r34.compile_path(&r34_path, &check_opts());
    assert_eq!(
        r34_r1.status,
        ResultCategory::Success,
        "R3-4 v1 failed: {:?}",
        r34_r1.diagnostics
    );
    {
        let gm = s_r34.observed_graph();
        let (m_key, m_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Pair::take_field")
            .expect("Pair::take_field node");
        let (u_key, u_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "use_direct")
            .expect("use_direct node");
        let imp_edge = u_entry
            .edges
            .iter()
            .find(|e| &e.producer == m_key && e.dimension == Dimension::Implementation)
            .expect("R3-4: #[inline] impl method call MUST publish Dimension::Implementation edge");
        assert_eq!(
            imp_edge.observed,
            m_entry.dimension_fp(Dimension::Implementation)
        );
        assert!(
            gm.consumers_of(m_key, Dimension::Implementation)
                .contains(u_key),
            "R3-4: reverse index must locate use_direct from Pair::take_field Implementation"
        );
    }
    write_file(&r34_path, &r34_v2);
    let r34_r2 = s_r34.compile_path(&r34_path, &check_opts());
    assert_eq!(r34_r2.status, ResultCategory::Success);
    {
        let gm = s_r34.observed_graph();
        let rev = gm.current_revision();
        let (m_key, m_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Pair::take_field")
            .expect("Pair::take_field node v2");
        let (_, u_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "use_direct")
            .expect("use_direct node v2");
        assert_eq!(m_entry.changed_at(Dimension::Implementation), rev);
        let imp_edge = u_entry
            .edges
            .iter()
            .find(|e| &e.producer == m_key && e.dimension == Dimension::Implementation)
            .expect("R3-4: updated Implementation edge");
        assert_eq!(
            imp_edge.observed,
            m_entry.dimension_fp(Dimension::Implementation)
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn round4_soundness_and_graph_edge_regressions() {
    let dir = temp_dir("round4-soundness");

    // R4-1: 2-hop concrete caller (`wrap -> h -> p.read_ops()`) in untouched module
    // `consumer` that does NOT import `ext` (where `impl Ops for Pair` lives).
    // Editing `ext`'s `read_ops` to suspend MUST NOT leave `wrap` or `main` in
    // `ReuseImmediate(None)` — `defer { _ = consumer.wrap(p^); }` MUST SafeReject!
    let r41_dir = dir.join("r41");
    fs::create_dir_all(&r41_dir).expect("create r41 dir");
    let iface_path = r41_dir.join("iface.zil");
    let ext_path = r41_dir.join("ext.zil");
    let consumer_path = r41_dir.join("consumer.zil");
    let main_path = r41_dir.join("main.zil");
    write_file(
        &iface_path,
        r#"pub struct Pair {
    pub a: i32,
    pub b: i32,
}

pub trait Ops {
    fn read_ops(self^) -> i32;
}
"#,
    );
    write_file(
        &ext_path,
        r#"import iface;

impl iface.Ops for iface.Pair {
    fn read_ops(self^) -> i32 {
        return self.a + 1;
    }
}
"#,
    );
    write_file(
        &consumer_path,
        r#"import iface;

fn h(p: iface.Pair^) -> i32 {
    return p.read_ops();
}

pub fn wrap(p: iface.Pair^) -> i32 {
    return h(p);
}
"#,
    );
    write_file(
        &main_path,
        r#"import iface;
import ext;
import consumer;

pub fn main() -> i32 {
    let p = iface.Pair { a: 1, b: 2 };
    defer {
        _ = consumer.wrap(p^);
    }
    return 0;
}
"#,
    );
    let mut s_r41 = CompilationSession::with_capacity(32);
    let r41_r1 = s_r41.compile_path(&main_path, &check_opts());
    assert_eq!(
        r41_r1.status,
        ResultCategory::Success,
        "R4-1 v1 failed: {:?}",
        r41_r1.diagnostics
    );

    // First verify effect-preserving edit in `ext.zil` still reuses `h` / `wrap` via early cutoff!
    write_file(
        &ext_path,
        r#"import iface;

impl iface.Ops for iface.Pair {
    fn read_ops(self^) -> i32 {
        return self.a + 2;
    }
}
"#,
    );
    let r41_r2 = s_r41.compile_path(&main_path, &check_opts());
    assert_eq!(
        r41_r2.status,
        ResultCategory::Success,
        "R4-1 effect-preserving edit failed: {:?}",
        r41_r2.diagnostics
    );
    assert!(
        r41_r2.reused_typeck_fns >= 2,
        "R4-1: effect-preserving edit should still cut off and reuse untouched h/wrap (reused={}/{}, fallbacks={}, reason={:?})",
        r41_r2.reused_typeck_fns,
        r41_r2.total_typeck_fns,
        r41_r2.full_fallback_rebuilds,
        r41_r2.fallback_reason,
    );

    // Now add `yield_now()` in `ext.zil`: must propagate 2 hops through `h -> wrap -> main`!
    write_file(
        &ext_path,
        r#"import iface;

impl iface.Ops for iface.Pair {
    fn read_ops(self^) -> i32 {
        yield_now();
        return self.a;
    }
}
"#,
    );
    let r41_inc = s_r41.compile_path(&main_path, &check_opts());
    let r41_clean = CompilationSession::new().compile_path(&main_path, &check_opts());
    assert_eq!(r41_clean.status, ResultCategory::SafeReject);
    assert_eq!(
        r41_inc.status,
        ResultCategory::SafeReject,
        "R4-1: 2-hop concrete caller in non-importing module MUST invalidate when sibling impl starts suspending!"
    );

    // R4-2: Composite `Outer { h: Handle, g: Guard }` abandoned on error-propagation path
    // MUST publish BOTH nested `Handle.$abandon` AND `Guard.$drop` edges in `ObservedGraph`
    // while preserving `edges_complete == true`.
    let r42_path = dir.join("r42_composite_abandon.zil");
    let r42_src = r#"struct Handle {
    x: i32,
}

impl Handle {
    fn commit(self) -> i32 {
        return self.x;
    }
}

impl Linear for Handle {
    fn abandon(self) {}
}

struct Guard {
    y: i32,
}

impl Drop for Guard {
    fn drop(self~) {}
}

struct Outer {
    h: Handle,
    g: Guard,
}

fn fail_err() -> i32!i32 {
    return .err(1);
}

fn abandon_outer() -> i32!i32 {
    let o = Outer { h: Handle { x: 1 }, g: Guard { y: 2 } };
    _ = fail_err()!;
    let v = o.h.commit();
    return .ok(v);
}

pub fn main() -> i32 {
    let r = abandon_outer();
    r match {
        .ok(v) => return v,
        .err(e) => return e,
    }
}
"#;
    let mut s_r42 = CompilationSession::with_capacity(32);
    write_file(&r42_path, r42_src);
    let r42_res = s_r42.compile_path(&r42_path, &check_opts());
    assert_eq!(
        r42_res.status,
        ResultCategory::Success,
        "R4-2 failed: {:?}",
        r42_res.diagnostics
    );
    {
        let gm = s_r42.observed_graph();
        let (abandon_key, _) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Handle.$abandon")
            .expect("Handle.$abandon node in ObservedGraph");
        let (drop_key, _) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Guard.$drop")
            .expect("Guard.$drop node in ObservedGraph");
        let (fn_key, fn_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "abandon_outer")
            .expect("abandon_outer node in ObservedGraph");
        assert!(
            fn_entry.edges_complete,
            "R4-2: concrete composite Abandon must keep edges_complete == true"
        );
        assert!(
            fn_entry
                .edges
                .iter()
                .any(|e| &e.producer == abandon_key && e.dimension == Dimension::Effects),
            "R4-2: abandon_outer must publish nested Handle.$abandon edge: {:?}",
            fn_entry.edges
        );
        assert!(
            fn_entry
                .edges
                .iter()
                .any(|e| &e.producer == drop_key && e.dimension == Dimension::Effects),
            "R4-2: abandon_outer must publish nested Guard.$drop edge: {:?}",
            fn_entry.edges
        );
        assert!(
            gm.consumers_of(abandon_key, Dimension::Effects)
                .contains(fn_key),
            "R4-2: reverse index must locate abandon_outer from Handle.$abandon"
        );
    }

    // R4-3: `#[inline]` methods declared directly inside a `struct` (`Aggregate.methods`)
    // MUST preserve visibility/attributes and publish `Dimension::Implementation` edges.
    let r43_path = dir.join("r43_struct_inline_method.zil");
    let r43_src = r#"struct Pair {
    a: i32,
    b: i32,

    #[inline]
    pub fn take_field(self^) -> i32 {
        return self.a;
    }
}

fn use_direct(p: Pair^) -> i32 {
    return p.take_field();
}

pub fn main() -> i32 {
    let p = Pair { a: 4, b: 9 };
    return use_direct(p^);
}
"#;
    let mut s_r43 = CompilationSession::with_capacity(32);
    write_file(&r43_path, r43_src);
    let r43_res = s_r43.compile_path(&r43_path, &check_opts());
    assert_eq!(
        r43_res.status,
        ResultCategory::Success,
        "R4-3 failed: {:?}",
        r43_res.diagnostics
    );
    {
        let gm = s_r43.observed_graph();
        let (m_key, m_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "Pair::take_field")
            .expect("Pair::take_field node");
        let (u_key, u_entry) = gm
            .entries()
            .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "use_direct")
            .expect("use_direct node");
        let imp_edge = u_entry
            .edges
            .iter()
            .find(|e| &e.producer == m_key && e.dimension == Dimension::Implementation)
            .expect(
                "R4-3: struct-body #[inline] method MUST publish Dimension::Implementation edge",
            );
        assert_eq!(
            imp_edge.observed,
            m_entry.dimension_fp(Dimension::Implementation)
        );
        assert!(
            gm.consumers_of(m_key, Dimension::Implementation)
                .contains(u_key),
            "R4-3: reverse index must locate use_direct from Pair::take_field Implementation"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn formal_module_suspend_summary_tracks_callable_param_effects_across_edits() {
    let dir = temp_dir("formal-susp-summary");
    let lib_path = dir.join("lib.zil");
    let main_path = dir.join("main.zil");

    let lib_v1 = r#"#spec {
    requires true;
    ensures true;
}

pub fn apply(cb: fn() -> i32) -> i32 {
    return 1;
}
"#;
    let lib_v2 = r#"#spec {
    requires true;
    ensures true;
}

pub fn apply(cb: fn() -> i32) -> i32 {
    return cb();
}
"#;
    let main_src = r#"import lib;

fn zero() -> i32 {
    return 0;
}

pub fn main() -> i32 {
    return lib.apply(zero);
}
"#;

    write_file(&lib_path, lib_v1);
    write_file(&main_path, main_src);

    let mut session = CompilationSession::with_capacity(32);
    let r1 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r1.status,
        ResultCategory::Success,
        "rev1 failed: {:?}",
        r1.diagnostics
    );
    let eff_v1 = session
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "lib.apply")
        .map(|(_, e)| e.dimension_fp(Dimension::Effects))
        .expect("lib.apply Effects fp in rev1");

    write_file(&lib_path, lib_v2);
    let r2 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r2.status,
        ResultCategory::Success,
        "rev2 failed: {:?}",
        r2.diagnostics
    );
    let eff_v2 = session
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "lib.apply")
        .map(|(_, e)| e.dimension_fp(Dimension::Effects))
        .expect("lib.apply Effects fp in rev2");

    assert_ne!(
        eff_v1, eff_v2,
        "formal-annotated module must recompute suspend_summaries on stripped AST so invoking `cb()` updates Dimension::Effects"
    );

    // Shadow-check against a non-formal copy of lib_v2 to ensure identical Effects fingerprint.
    let lib_v2_plain = r#"pub fn apply(cb: fn() -> i32) -> i32 {
    return cb();
}
"#;
    let dir_plain = temp_dir("formal-susp-plain");
    let lib_plain_path = dir_plain.join("lib.zil");
    let main_plain_path = dir_plain.join("main.zil");
    write_file(&lib_plain_path, lib_v2_plain);
    write_file(&main_plain_path, main_src);
    let mut plain_session = CompilationSession::with_capacity(32);
    let rp = plain_session.compile_path(&main_plain_path, &check_opts());
    assert_eq!(rp.status, ResultCategory::Success);
    let eff_plain = plain_session
        .observed_graph()
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "lib.apply")
        .map(|(_, e)| e.dimension_fp(Dimension::Effects))
        .expect("plain lib.apply Effects fp");
    assert_eq!(
        eff_v2, eff_plain,
        "formal-annotated module must produce the exact same Dimension::Effects fingerprint as its unannotated counterpart"
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir_plain);
}

#[test]
fn unmodified_trait_default_inline_method_publishes_implementation_edge() {
    let dir = temp_dir("unmodified-trait-default-inline");
    let lib_path = dir.join("lib.zil");
    let main_path = dir.join("main.zil");

    let lib_src = r#"pub trait Foo {
    #[inline]
    fn def_m(self^) -> i32 {
        return 1;
    }
}
"#;
    let main_v1 = r#"import lib;

pub fn main() -> i32 {
    return 0;
}
"#;
    let main_v2 = r#"import lib;

struct NewTy {}

impl lib.Foo for NewTy {}

pub fn main() -> i32 {
    let n = NewTy {};
    return n.def_m();
}
"#;

    write_file(&lib_path, lib_src);
    write_file(&main_path, main_v1);

    let mut session = CompilationSession::with_capacity(32);
    let r1 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r1.status,
        ResultCategory::Success,
        "rev1 failed: {:?}",
        r1.diagnostics
    );

    // Edit ONLY `main.zil`; `lib.zil` remains unmodified (`mod_same_file == true`).
    write_file(&main_path, main_v2);
    let r2 = session.compile_path(&main_path, &check_opts());
    assert_eq!(
        r2.status,
        ResultCategory::Success,
        "rev2 failed: {:?}",
        r2.diagnostics
    );

    let gm = session.observed_graph();
    let (m_key, m_entry) = gm
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name.ends_with("::def_m"))
        .expect("synthesized trait default method node");
    let (main_key, main_entry) = gm
        .entries()
        .find(|(k, _)| k.kind == QueryKind::FnBody && k.def.name == "main")
        .expect("main node");
    let imp_edge = main_entry
        .edges
        .iter()
        .find(|e| &e.producer == m_key && e.dimension == Dimension::Implementation)
        .expect(
            "newly implemented #[inline] trait default method in unmodified module must publish Dimension::Implementation edge",
        );
    assert_eq!(
        imp_edge.observed,
        m_entry.dimension_fp(Dimension::Implementation)
    );
    assert!(
        gm.consumers_of(m_key, Dimension::Implementation)
            .contains(main_key),
        "reverse index must locate main from trait default #[inline] Implementation edge"
    );

    let _ = fs::remove_dir_all(&dir);
}
