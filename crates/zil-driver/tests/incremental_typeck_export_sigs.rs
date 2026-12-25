//! End-to-end integration tests for P8 export-signature incremental `typeck`
//! and cross-edit disk/RAM baseline reuse.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{Phase, ResultCategory};
use zil_driver::{CompilationSession, CompileOptions, Stage};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zil-p8-inc-{label}-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_dag_fixture(dir: &Path) -> PathBuf {
    fs::write(
        dir.join("core.zil"),
        r#"
pub struct CoreData { pub a: i64, pub b: i64, }
pub fn make_core(x: i64) -> CoreData {
    return CoreData { a: x + 1, b: x * 2 };
}
pub fn score_core(d: CoreData) -> i64 {
    return d.a + d.b;
}
"#,
    )
    .expect("write core.zil");

    fs::write(
        dir.join("svc_a.zil"),
        r#"
import core;
fn priv_a(x: i64) -> i64 {
    return x + 3;
}
pub fn run_a(x: i64) -> i64 {
    let d = core.make_core(priv_a(x));
    return core.score_core(d);
}
"#,
    )
    .expect("write svc_a.zil");

    fs::write(
        dir.join("svc_b.zil"),
        r#"
import core;
fn priv_b(x: i64) -> i64 {
    return x + 5;
}
pub fn run_b(x: i64) -> i64 {
    let d = core.make_core(priv_b(x));
    return core.score_core(d);
}
"#,
    )
    .expect("write svc_b.zil");

    fs::write(
        dir.join("feat_a.zil"),
        r#"
import svc_a;
pub fn eval_a(x: i64) -> i64 {
    return svc_a.run_a(x);
}
"#,
    )
    .expect("write feat_a.zil");

    fs::write(
        dir.join("feat_b.zil"),
        r#"
import svc_b;
fn helper_b(x: i64) -> i64 {
    return x + 1;
}
pub fn eval_b(x: i64) -> i64 {
    return svc_b.run_b(helper_b(x));
}
"#,
    )
    .expect("write feat_b.zil");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import feat_a;
import feat_b;
fn main() -> i32 {
    return i32(feat_a.eval_a(2) + feat_b.eval_b(2));
}
"#,
    )
    .expect("write main.zil");
    main_path
}

#[test]
fn private_edit_and_new_helper_reuse_untouched_modules_across_cli_sessions() {
    let dir = temp_dir("priv-edit");
    let main_path = write_dag_fixture(&dir);
    let sem_cache = dir.join("sem-cache");
    let exe_path = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    let opts = CompileOptions {
        stop_after: Stage::Build,
        output: Some(exe_path.clone()),
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    // 1. Cold CLI session (ephemeral): builds baseline on disk.
    let rep1 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rep1.status,
        ResultCategory::Success,
        "cold build: {:?}",
        rep1.diagnostics
    );
    assert_eq!(rep1.verification_runs, 1);
    assert_eq!(rep1.reused_typeck_fns, 0);
    // eval_a(2): priv_a(2)=5 -> make_core(5)=(6,10) -> 16
    // eval_b(2): helper_b(2)=3 -> priv_b(3)=8 -> make_core(8)=(9,16) -> 25
    // total = 41
    let code1 = Command::new(&exe_path).status().expect("run 1").code();
    assert_eq!(code1, Some(41));

    // 2. Edit private body + add brand-new private helper in feat_b (shifts pub fn line & FnIds!).
    fs::write(
        dir.join("feat_b.zil"),
        r#"
import svc_b;
fn brand_new_helper(z: i64) -> i64 {
    return z + 2;
}
fn helper_b(x: i64) -> i64 {
    // extra comment lines shifting pub fn span
    return brand_new_helper(x);
}
pub fn eval_b(x: i64) -> i64 {
    return svc_b.run_b(helper_b(x));
}
"#,
    )
    .expect("edit feat_b.zil");

    // Fresh ephemeral CLI process loads disk baseline, reuses untouched modules' typeck & certs!
    let rep2 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rep2.status,
        ResultCategory::Success,
        "priv edit: {:?}",
        rep2.diagnostics
    );
    assert_eq!(rep2.verification_runs, 1);
    assert!(
        rep2.reused_typeck_fns >= 7,
        "expected >=7 untouched root fns reused (core+svc_a+svc_b+feat_a+main), got {}/{}",
        rep2.reused_typeck_fns,
        rep2.total_typeck_fns
    );
    assert!(
        rep2.reused_cert_fns >= 7,
        "expected >=7 function certificates reused across CLI process, got {}",
        rep2.reused_cert_fns
    );
    // eval_b(2): helper_b(2)=4 -> priv_b(4)=9 -> make_core(9)=(10,18) -> 28; 16 + 28 = 44
    let code2 = Command::new(&exe_path).status().expect("run 2").code();
    assert_eq!(code2, Some(44));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn public_signature_change_invalidates_only_dependents_and_catches_errors() {
    let dir = temp_dir("pub-sig");
    let main_path = write_dag_fixture(&dir);
    let sem_cache = dir.join("sem-cache");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    let mut session = CompilationSession::with_capacity(64);
    let rep1 = session.compile_path(&main_path, &opts);
    assert_eq!(rep1.status, ResultCategory::Success);
    assert_eq!(rep1.verification_runs, 1);

    // Change public signature of svc_a.run_a WITHOUT updating caller feat_a -> MUST fail typeck!
    fs::write(
        dir.join("svc_a.zil"),
        r#"
import core;
fn priv_a(x: i64) -> i64 {
    return x + 3;
}
pub fn run_a(x: i64, bonus: i64) -> i64 {
    let d = core.make_core(priv_a(x) + bonus);
    return core.score_core(d);
}
"#,
    )
    .expect("edit svc_a sig");

    let rep_err = session.compile_path(&main_path, &opts);
    assert_eq!(
        rep_err.status,
        ResultCategory::SafeReject,
        "stale caller feat_a must be rejected when svc_a signature changes"
    );
    assert_eq!(rep_err.phase, Phase::Types);

    // Now update feat_a to match the new 2-arg signature of svc_a.run_a.
    fs::write(
        dir.join("feat_a.zil"),
        r#"
import svc_a;
pub fn eval_a(x: i64) -> i64 {
    return svc_a.run_a(x, 1);
}
"#,
    )
    .expect("update feat_a");

    // Re-seed baseline then edit svc_a's signature + feat_a together in one step to verify
    // unrelated branches (core, svc_b, feat_b) are STILL reused!
    let rep_ok = session.compile_path(&main_path, &opts);
    assert_eq!(rep_ok.status, ResultCategory::Success);
    assert_eq!(rep_ok.verification_runs, 1);

    fs::write(
        dir.join("svc_a.zil"),
        r#"
import core;
fn priv_a(x: i64) -> i64 {
    return x + 3;
}
pub fn run_a(x: i64, bonus: i64, extra: i64) -> i64 {
    let d = core.make_core(priv_a(x) + bonus + extra);
    return core.score_core(d);
}
"#,
    )
    .expect("edit svc_a 3-arg");
    fs::write(
        dir.join("feat_a.zil"),
        r#"
import svc_a;
pub fn eval_a(x: i64) -> i64 {
    return svc_a.run_a(x, 1, 2);
}
"#,
    )
    .expect("update feat_a 3-arg");

    let rep_partial = session.compile_path(&main_path, &opts);
    assert_eq!(rep_partial.status, ResultCategory::Success);
    assert_eq!(rep_partial.verification_runs, 1);
    // core (2 fns) + svc_b (2 fns) + feat_b (2 fns) + main (1 fn, imports feat_a whose export sig is unchanged!) = 7 reused!
    assert!(
        rep_partial.reused_typeck_fns >= 6,
        "unrelated modules (core, svc_b, feat_b) must stay reused when svc_a pub sig changes, got {}/{}",
        rep_partial.reused_typeck_fns,
        rep_partial.total_typeck_fns
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupted_disk_baseline_auto_heals_cleanly() {
    let dir = temp_dir("tamper");
    let main_path = write_dag_fixture(&dir);
    let sem_cache = dir.join("sem-cache");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    let rep1 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(rep1.status, ResultCategory::Success);

    // Corrupt every .zbase file on disk.
    let mut corrupted = 0usize;
    for entry in fs::read_dir(&sem_cache).expect("read sem_cache").flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("zbase") {
            let mut data = fs::read(&p).expect("read zbase");
            if let Some(last) = data.last_mut() {
                *last ^= 0xAA;
            }
            fs::write(&p, &data).expect("write tampered zbase");
            corrupted += 1;
        }
    }
    assert!(corrupted >= 1, "expected at least one .zbase file");

    // Edit feat_b slightly so exact .zsem misses and forces .zbase read.
    fs::write(
        dir.join("feat_b.zil"),
        r#"
import svc_b;
fn helper_b(x: i64) -> i64 {
    return x + 2;
}
pub fn eval_b(x: i64) -> i64 {
    return svc_b.run_b(helper_b(x));
}
"#,
    )
    .expect("edit feat_b");

    let rep2 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(rep2.status, ResultCategory::Success);
    assert_eq!(rep2.verification_runs, 1);
    assert_eq!(
        rep2.reused_typeck_fns, 0,
        "tampered baseline must be rejected"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn struct_field_change_invalidates_transitive_dependents() {
    let dir = temp_dir("struct-field");
    let main_path = write_dag_fixture(&dir);
    let sem_cache = dir.join("sem-cache");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    let rep1 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(rep1.status, ResultCategory::Success);
    assert_eq!(rep1.verification_runs, 1);

    // Change CoreData field layout in `core.zil` (add field `c: i64` and update make_core/score_core)
    // while keeping function signatures identical -> every module transitively importing `core`
    // must re-lower against the new ADT layout without reusing stale Body IR!
    fs::write(
        dir.join("core.zil"),
        r#"
pub struct CoreData { pub a: i64, pub b: i64, pub c: i64, }
pub fn make_core(x: i64) -> CoreData {
    return CoreData { a: x + 1, b: x * 2, c: 10 };
}
pub fn score_core(d: CoreData) -> i64 {
    return d.a + d.b + d.c;
}
"#,
    )
    .expect("edit core.zil struct layout");

    let rep2 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rep2.status,
        ResultCategory::Success,
        "struct layout change must cleanly re-lower dependents: {:?}",
        rep2.diagnostics
    );
    assert_eq!(rep2.verification_runs, 1);
    assert_eq!(
        rep2.reused_typeck_fns, 0,
        "all modules transitively depend on core.CoreData and must invalidate"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resident_session_multi_edit_sequence_reuses_typeck_and_certs() {
    let dir = temp_dir("resident-seq");
    let main_path = write_dag_fixture(&dir);

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..Default::default()
    };

    let mut session = CompilationSession::with_capacity(64);
    // 1. Cold build in resident session.
    let r1 = session.compile_path(&main_path, &opts);
    assert_eq!(r1.status, ResultCategory::Success);
    assert_eq!(r1.verification_runs, 1);
    assert!(!r1.cache_hit);

    // 2. Warm no-edit build -> exact whole-program cache hit (100% reused).
    let r2 = session.compile_path(&main_path, &opts);
    assert_eq!(r2.status, ResultCategory::Success);
    assert_eq!(r2.verification_runs, 1);
    assert!(r2.cache_hit);
    assert!(r2.total_typeck_fns > 0 && r2.reused_typeck_fns == r2.total_typeck_fns);

    // 3. Private edit in svc_b -> reuses core, svc_a, feat_a, feat_b, main (both typeck & certs!)
    // while freshly re-lowering svc_b's 2 functions.
    let orig_svc_b = fs::read_to_string(dir.join("svc_b.zil")).expect("read svc_b");
    fs::write(
        dir.join("svc_b.zil"),
        r#"
import core;
fn priv_b(x: i64) -> i64 {
    return x + 11;
}
pub fn run_b(x: i64) -> i64 {
    let d = core.make_core(priv_b(x));
    return core.score_core(d);
}
"#,
    )
    .expect("edit svc_b");
    let r3 = session.compile_path(&main_path, &opts);
    assert_eq!(r3.status, ResultCategory::Success);
    assert_eq!(r3.verification_runs, 1);
    assert!(
        r3.reused_typeck_fns >= 7
            && r3.reused_typeck_fns < r3.total_typeck_fns
            && r3.reused_cert_fns >= 7,
        "expected partial >=7/<total reused typeck & cert fns in resident session, got typeck={}/{} cert={}",
        r3.reused_typeck_fns,
        r3.total_typeck_fns,
        r3.reused_cert_fns
    );

    // 4. Revert svc_b -> hits original snapshot in resident LRU (100% reused)!
    fs::write(dir.join("svc_b.zil"), orig_svc_b).expect("revert svc_b");
    let r4 = session.compile_path(&main_path, &opts);
    assert_eq!(r4.status, ResultCategory::Success);
    assert_eq!(r4.verification_runs, 1);
    assert!(r4.cache_hit);
    assert_eq!(r4.reused_typeck_fns, r4.total_typeck_fns);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn private_const_change_invalidates_public_type_and_const_dependents() {
    let dir = temp_dir("priv-const");
    let sem_cache = dir.join("sem-cache");
    let exe_path = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    fs::write(
        dir.join("cfg.zil"),
        r#"
const BASE: usize = 3;
pub const DOUBLE: usize = BASE * 2;
pub struct FixedBuf { pub slots: [i64; BASE], }
pub fn make_buf(v: i64) -> FixedBuf {
    return FixedBuf { slots: [v, v + 1, v + 2] };
}
"#,
    )
    .expect("write cfg.zil");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import cfg;
fn main() -> i32 {
    let b = cfg.make_buf(10);
    return i32(b.slots[0] + i64(cfg.DOUBLE));
}
"#,
    )
    .expect("write main.zil");

    let opts = CompileOptions {
        stop_after: Stage::Build,
        output: Some(exe_path.clone()),
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    let rep1 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rep1.status,
        ResultCategory::Success,
        "cold build: {:?}",
        rep1.diagnostics
    );
    assert_eq!(rep1.verification_runs, 1);
    assert_eq!(
        Command::new(&exe_path).status().expect("run 1").code(),
        Some(16)
    );

    // Change private `const BASE: usize = 3` -> `4` (keeping `pub const DOUBLE` expression text identical!).
    // `main.zil` MUST invalidate and rebuild with the new array layout & `DOUBLE = 8` (10 + 8 = 18)!
    fs::write(
        dir.join("cfg.zil"),
        r#"
const BASE: usize = 4;
pub const DOUBLE: usize = BASE * 2;
pub struct FixedBuf { pub slots: [i64; BASE], }
pub fn make_buf(v: i64) -> FixedBuf {
    return FixedBuf { slots: [v, v + 1, v + 2, v + 3] };
}
"#,
    )
    .expect("edit cfg.zil private const");

    let rep2 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rep2.status,
        ResultCategory::Success,
        "rebuild after private const change: {:?}",
        rep2.diagnostics
    );
    assert_eq!(rep2.verification_runs, 1);
    assert_eq!(
        rep2.reused_typeck_fns, 0,
        "dependent main.zil must NOT reuse stale typeck/IR when private const changes"
    );
    assert_eq!(
        Command::new(&exe_path).status().expect("run 2").code(),
        Some(18)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn private_helper_adding_yield_now_invalidates_transitive_defer_caller() {
    let dir = temp_dir("priv-suspend");
    let sem_cache = dir.join("sem-cache");

    // 3-module chain: main (defer { mid.call_api() }) -> mid -> leaf (pub api -> priv helper).
    fs::write(
        dir.join("leaf.zil"),
        r#"
fn priv_helper(x: i64) -> i64 {
    return x + 1;
}
pub fn api(x: i64) -> i64 {
    return priv_helper(x);
}
"#,
    )
    .expect("write leaf.zil");

    fs::write(
        dir.join("mid.zil"),
        r#"
import leaf;
pub fn call_api(x: i64) -> i64 {
    return leaf.api(x);
}
"#,
    )
    .expect("write mid.zil");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import mid;
fn main() -> i32 {
    defer {
        let _ = mid.call_api(5);
    }
    return 0;
}
"#,
    )
    .expect("write main.zil");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };

    let mut session = CompilationSession::with_capacity(64);
    let rep1 = session.compile_path(&main_path, &opts);
    assert_eq!(
        rep1.status,
        ResultCategory::Success,
        "initial non-suspending build must succeed: {:?}",
        rep1.diagnostics
    );
    assert_eq!(rep1.verification_runs, 1);

    // Add `yield_now()` inside leaf's PRIVATE helper WITHOUT touching leaf.pub api's signature or body!
    // Both `mid` and `main` MUST invalidate and `main`'s `defer { mid.call_api(5) }` MUST be rejected!
    fs::write(
        dir.join("leaf.zil"),
        r#"
fn priv_helper(x: i64) -> i64 {
    yield_now();
    return x + 1;
}
pub fn api(x: i64) -> i64 {
    return priv_helper(x);
}
"#,
    )
    .expect("edit leaf.zil private helper with yield_now");

    // Test both resident session AND fresh CLI session reading disk baseline!
    let rep_res = session.compile_path(&main_path, &opts);
    assert_eq!(
        rep_res.status,
        ResultCategory::SafeReject,
        "resident session must reject defer calling transitively suspending private helper"
    );
    assert_eq!(rep_res.phase, Phase::Types);

    let rep_cli = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rep_cli.status,
        ResultCategory::SafeReject,
        "fresh CLI session with disk baseline must reject defer calling transitively suspending private helper"
    );
    assert_eq!(rep_cli.phase, Phase::Types);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn incremental_edit_binary_matches_fresh_build_across_edits() {
    let dir = temp_dir("inc-vs-fresh");
    let main_path = write_dag_fixture(&dir);
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let inc_exe = dir.join(format!("app_inc{}", std::env::consts::EXE_SUFFIX));
    let fresh_exe = dir.join(format!("app_fresh{}", std::env::consts::EXE_SUFFIX));

    let inc_opts = CompileOptions {
        stop_after: Stage::Build,
        output: Some(inc_exe.clone()),
        semantic_cache: Some(sem_cache.clone()),
        object_cache: Some(obj_cache.clone()),
        ..Default::default()
    };
    let fresh_opts = CompileOptions {
        stop_after: Stage::Build,
        output: Some(fresh_exe.clone()),
        ..Default::default()
    };

    // Edit sequence: cold -> private leaf edit -> private mid edit -> public signature edit.
    let edits: Vec<(&str, &str)> = vec![
        ("", ""),
        (
            "feat_b.zil",
            r#"
import svc_b;
fn helper_b(x: i64) -> i64 {
    return x + 7;
}
pub fn eval_b(x: i64) -> i64 {
    return svc_b.run_b(helper_b(x));
}
"#,
        ),
        (
            "svc_a.zil",
            r#"
import core;
fn priv_a(x: i64) -> i64 {
    return x + 9;
}
pub fn run_a(x: i64) -> i64 {
    let d = core.make_core(priv_a(x));
    return core.score_core(d);
}
"#,
        ),
    ];

    for (idx, (file, content)) in edits.iter().enumerate() {
        if !file.is_empty() {
            fs::write(dir.join(file), content).expect("apply edit");
        }
        let r_inc = zil_driver::compile_path(&main_path, &inc_opts);
        assert_eq!(
            r_inc.status,
            ResultCategory::Success,
            "inc edit {idx}: {:?}",
            r_inc.diagnostics
        );
        assert_eq!(r_inc.verification_runs, 1);

        let r_fresh = zil_driver::compile_path(&main_path, &fresh_opts);
        assert_eq!(
            r_fresh.status,
            ResultCategory::Success,
            "fresh edit {idx}: {:?}",
            r_fresh.diagnostics
        );

        let out_inc = Command::new(&inc_exe).output().expect("run inc");
        let out_fresh = Command::new(&fresh_exe).output().expect("run fresh");
        assert_eq!(
            out_inc.status.code(),
            out_fresh.status.code(),
            "edit {idx}: incremental exit code diverged from fresh build"
        );
        assert_eq!(
            out_inc.stdout, out_fresh.stdout,
            "edit {idx}: incremental stdout diverged from fresh build"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn private_helper_generic_suspend_conditions_invalidate_sync_caller() {
    // 1. Generic CallableParam forwarding (`main -> mid -> lib`):
    //    Editing ONLY `lib`'s private helper so it starts calling `cb(x)` (leaving `pub fn run`
    //    and `may_suspend` untouched!) MUST invalidate `mid` and `main` in both resident sessions
    //    and fresh `--semantic-cache` CLI builds, rejecting `sync { mid.wrap(susp_cb~, 1) }`.
    let dir = temp_dir("priv-generic-callable-susp");
    let sem_cache = dir.join("sem-cache");

    fs::write(
        dir.join("lib.zil"),
        r#"
fn priv_helper<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return x;
}
pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_helper(cb, x);
}
pub fn keep_pure(x: i64) -> i64 {
    return x + 10;
}
"#,
    )
    .expect("write lib.zil v1");
    fs::write(
        dir.join("mid.zil"),
        r#"
import lib;
pub fn wrap<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return lib.run(cb, x);
}
pub fn peer_pure(x: i64) -> i64 {
    return lib.keep_pure(x);
}
"#,
    )
    .expect("write mid.zil");
    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import mid;
fn main() -> i32 {
    var cb = (v: i64) => {
        yield_now();
        return v + 1;
    };
    let out = sync {
        mid.wrap(cb~, 5)
    };
    return i32(out + mid.peer_pure(1));
}
"#,
    )
    .expect("write main.zil");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };
    let mut session = CompilationSession::with_capacity(64);
    let rep_v1 = session.compile_path(&main_path, &opts);
    assert_eq!(
        rep_v1.status,
        ResultCategory::Success,
        "v1 where priv_helper does not call cb must pass inside sync: {:?}",
        rep_v1.diagnostics
    );
    assert_eq!(rep_v1.verification_runs, 1);

    // Pure control edit in priv_helper (`return x` -> `return x + 2`): preserves export_sig_fp
    // and keeps `mid.peer_pure` reusable while still compiling cleanly.
    fs::write(
        dir.join("lib.zil"),
        r#"
fn priv_helper<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return x + 2;
}
pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_helper(cb, x);
}
pub fn keep_pure(x: i64) -> i64 {
    return x + 10;
}
"#,
    )
    .expect("write lib.zil v1b");
    let rep_v1b = session.compile_path(&main_path, &opts);
    assert_eq!(
        rep_v1b.status,
        ResultCategory::Success,
        "pure private edit must still pass: {:?}",
        rep_v1b.diagnostics
    );
    assert!(
        rep_v1b.reused_typeck_fns >= 1,
        "pure private edit must keep unchanged non-generic peer functions reusable, got {}",
        rep_v1b.reused_typeck_fns
    );

    // v2: edit ONLY `priv_helper` to invoke `cb(x)` (`pub fn run` untouched, `may_suspend` still false!).
    fs::write(
        dir.join("lib.zil"),
        r#"
fn priv_helper<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return cb(x);
}
pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_helper(cb, x);
}
pub fn keep_pure(x: i64) -> i64 {
    return x + 10;
}
"#,
    )
    .expect("write lib.zil v2");

    let rep_res = session.compile_path(&main_path, &opts);
    assert_eq!(
        rep_res.status,
        ResultCategory::SafeReject,
        "resident session must reject sync calling generic wrapper after private helper invokes cb"
    );
    let rep_cli = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rep_cli.status,
        ResultCategory::SafeReject,
        "fresh CLI with --semantic-cache must reject sync calling generic wrapper after private helper invokes cb"
    );
    let _ = fs::remove_dir_all(&dir);

    // 2. Generic TraitMethod forwarding (`main -> mid -> lib`):
    //    Editing ONLY `lib.priv_drive` from `s.peek()` (`with sync`) to `s.pull()` (may suspend)
    //    MUST invalidate `mid` and `main` and reject `sync { mid.forward_drive(src~) }`.
    let dir2 = temp_dir("priv-generic-trait-susp");
    let sem_cache2 = dir2.join("sem-cache");

    fs::write(
        dir2.join("lib.zil"),
        r#"
pub trait Puller {
    fn pull(self~) -> i64;
    fn peek(self~) -> i64 with sync;
}
fn priv_drive<S: Puller>(s: S~) -> i64 {
    return s.peek();
}
pub fn drive<S: Puller>(s: S~) -> i64 {
    return priv_drive(s);
}
"#,
    )
    .expect("write trait lib.zil v1");
    fs::write(
        dir2.join("mid.zil"),
        r#"
import lib;
pub fn forward_drive<S: lib.Puller>(s: S~) -> i64 {
    return lib.drive(s);
}
"#,
    )
    .expect("write trait mid.zil");
    let main2_path = dir2.join("main.zil");
    fs::write(
        &main2_path,
        r#"
import lib;
import mid;

struct AsyncSrc {
    val: i64,
}

impl lib.Puller for AsyncSrc {
    fn pull(self~) -> i64 {
        yield_now();
        return self.val + 1;
    }
    fn peek(self~) -> i64 with sync {
        return self.val;
    }
}

fn main() -> i32 {
    var src = AsyncSrc { val: 7 };
    let r = sync {
        mid.forward_drive(src~)
    };
    return i32(r);
}
"#,
    )
    .expect("write trait main.zil");

    let opts2 = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache2.clone()),
        ..Default::default()
    };
    let mut session2 = CompilationSession::with_capacity(64);
    let tr_v1 = session2.compile_path(&main2_path, &opts2);
    assert_eq!(
        tr_v1.status,
        ResultCategory::Success,
        "trait v1 using sync peek() must pass inside sync: {:?}",
        tr_v1.diagnostics
    );

    // v2: edit ONLY `priv_drive` to call `s.pull()` instead of `s.peek()`.
    fs::write(
        dir2.join("lib.zil"),
        r#"
pub trait Puller {
    fn pull(self~) -> i64;
    fn peek(self~) -> i64 with sync;
}
fn priv_drive<S: Puller>(s: S~) -> i64 {
    return s.pull();
}
pub fn drive<S: Puller>(s: S~) -> i64 {
    return priv_drive(s);
}
"#,
    )
    .expect("write trait lib.zil v2");

    let tr_res = session2.compile_path(&main2_path, &opts2);
    assert_eq!(
        tr_res.status,
        ResultCategory::SafeReject,
        "resident session must reject sync calling generic trait wrapper after private helper switches to pull()"
    );
    let tr_cli = zil_driver::compile_path(&main2_path, &opts2);
    assert_eq!(
        tr_cli.status,
        ResultCategory::SafeReject,
        "fresh CLI with --semantic-cache must reject sync calling generic trait wrapper after private helper switches to pull()"
    );

    let _ = fs::remove_dir_all(&dir2);
}

/// Real two-package (`Zil.toml` `[dependencies]`) on-disk `--semantic-cache` test:
/// verifies cold populate -> warm `.zsem` disk hit -> non-breaking private edit
/// reusing unchanged peer via `.zbase` -> breaking private-helper generic suspend
/// edit rejecting `app` identically to cold build -> restore back to green.
#[test]
fn cross_package_on_disk_semantic_cache_hit_edit_and_restore() {
    use std::sync::Arc;
    use zil_driver::ProjectManifest;

    let dir = temp_dir("xpkg-disk-cache");
    let dep_dir = dir.join("dep");
    let app_dir = dir.join("app");
    let sem_cache = dir.join("sem-cache");
    fs::create_dir_all(&dep_dir).expect("create dep_dir");
    fs::create_dir_all(&app_dir).expect("create app_dir");

    fs::write(dep_dir.join("Zil.toml"), "[package]\nroot = \"lib.zil\"\n").expect("write dep toml");
    fs::write(
        app_dir.join("Zil.toml"),
        "[package]\nroot = \"main.zil\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n",
    )
    .expect("write app toml");

    let dep_v1 = r#"
fn priv_run<F: Fn~(i64) -> i64>(_cb: F~, x: i64) -> i64 {
    return x + 1;
}

pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_run(cb, x);
}
"#;
    let dep_v1_arith = r#"
fn priv_run<F: Fn~(i64) -> i64>(_cb: F~, x: i64) -> i64 {
    return x + 2;
}

pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_run(cb, x);
}
"#;
    let dep_v2_susp = r#"
fn priv_run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return cb(x);
}

pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_run(cb, x);
}
"#;

    fs::write(dep_dir.join("lib.zil"), dep_v1).expect("write dep v1");
    fs::write(
        app_dir.join("peer.zil"),
        r#"
pub fn helper_a(x: i64) -> i64 { return x * 3; }
pub fn helper_b(x: i64) -> i64 { return helper_a(x) + 7; }
"#,
    )
    .expect("write peer.zil");
    let main_path = app_dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import dep;
import peer;

fn main() -> i32 {
    var cb = (x: i64) -> i64 => {
        yield_now();
        return x + 10;
    };
    let a = sync {
        dep.run(cb~, 5)
    };
    return i32(a + peer.helper_b(2));
}
"#,
    )
    .expect("write app main.zil");

    let open_manifest = || {
        Arc::new(
            ProjectManifest::open(&app_dir.join("Zil.toml"), &Default::default())
                .expect("open app manifest"),
        )
    };
    let make_opts = |with_cache: bool| CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: with_cache.then(|| sem_cache.clone()),
        project: Some(open_manifest()),
        ..Default::default()
    };

    // 1. Cold build populates on-disk `.zsem` / `.zbase`.
    let cold_v1 = zil_driver::compile_path(&main_path, &make_opts(true));
    assert_eq!(
        cold_v1.status,
        ResultCategory::Success,
        "cross-package v1 cold build must succeed: {:?}",
        cold_v1.diagnostics
    );
    assert_eq!(cold_v1.verification_runs, 1);
    assert!(!cold_v1.cache_hit, "cold v1 must not report cache hit");
    let has_zsem = fs::read_dir(&sem_cache)
        .expect("read sem_cache")
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("zsem"));
    assert!(has_zsem, "cold v1 must populate on-disk .zsem cache file");

    // 2. Warm fresh-process build MUST hit on-disk semantic cache cleanly.
    let warm_v1 = zil_driver::compile_path(&main_path, &make_opts(true));
    assert_eq!(warm_v1.status, ResultCategory::Success);
    assert!(
        warm_v1.cache_hit
            && warm_v1.reused_typeck_fns == warm_v1.total_typeck_fns
            && warm_v1.reused_typeck_fns > 0,
        "warm cross-package rebuild must hit on-disk semantic cache (cache_hit={}, reused={}/{})",
        warm_v1.cache_hit,
        warm_v1.reused_typeck_fns,
        warm_v1.total_typeck_fns
    );
    assert_eq!(warm_v1.verification_runs, 1);

    // 3. Non-breaking private arithmetic edit in `dep`: export sig unchanged,
    //    unchanged `peer` functions reused via `.zbase`, matches fresh cold build.
    fs::write(dep_dir.join("lib.zil"), dep_v1_arith).expect("write dep v1_arith");
    let arith_cached = zil_driver::compile_path(&main_path, &make_opts(true));
    let arith_fresh = zil_driver::compile_path(&main_path, &make_opts(false));
    assert_eq!(
        arith_cached.status,
        ResultCategory::Success,
        "non-breaking dep edit must succeed: {:?}",
        arith_cached.diagnostics
    );
    assert_eq!(arith_cached.status, arith_fresh.status);
    assert!(
        arith_cached.reused_typeck_fns >= 2,
        "unchanged app/peer fns must be reused via on-disk baseline after non-breaking dep edit, got {}/{}",
        arith_cached.reused_typeck_fns,
        arith_cached.total_typeck_fns
    );

    // 4. Breaking private helper edit in `dep` (now invokes `cb`, adding generic
    //    `CallableParam` suspend condition): cached rebuild MUST reject `app`
    //    identically to a fresh cold build without cache.
    fs::write(dep_dir.join("lib.zil"), dep_v2_susp).expect("write dep v2_susp");
    let v2_cached = zil_driver::compile_path(&main_path, &make_opts(true));
    let v2_fresh = zil_driver::compile_path(&main_path, &make_opts(false));
    assert_eq!(
        v2_cached.status,
        ResultCategory::SafeReject,
        "cached cross-package rebuild MUST reject after dep private helper starts invoking cb"
    );
    assert_eq!(v2_cached.status, v2_fresh.status);

    // 5. Restore `dep` to v1: cached rebuild MUST succeed again (and hit `.zsem`)
    //    identically to a fresh cold build.
    fs::write(dep_dir.join("lib.zil"), dep_v1).expect("restore dep v1");
    let restore_cached = zil_driver::compile_path(&main_path, &make_opts(true));
    let restore_fresh = zil_driver::compile_path(&main_path, &make_opts(false));
    assert_eq!(
        restore_cached.status,
        ResultCategory::Success,
        "restored dep v1 must succeed with on-disk semantic cache: {:?}",
        restore_cached.diagnostics
    );
    assert_eq!(restore_cached.status, restore_fresh.status);
    assert!(
        restore_cached.cache_hit && restore_cached.reused_typeck_fns > 0,
        "restoring dep v1 should hit the previously populated on-disk `.zsem` entry (cache_hit={}, reused={}/{})",
        restore_cached.cache_hit,
        restore_cached.reused_typeck_fns,
        restore_cached.total_typeck_fns
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Editing a concrete non-generic `impl` method to call a different pure-sync
/// method on `self` (or a concrete parameter) must NOT perturb `export_sig_fp`
/// or `global_coherence_fp`: both downstream callers and unrelated sibling
/// modules must be reused via incremental typeck, whereas switching that target
/// method to suspend (`yield_now()`) must still invalidate and reject `sync`.
#[test]
fn concrete_sync_impl_method_edit_reuses_downstream_and_unrelated_modules() {
    let dir = temp_dir("concrete-sync-method-reuse");
    let sem_cache = dir.join("sem-cache");

    let lib_v1 = r#"
pub struct Counter {
    pub n: i64,
}
impl Counter {
    fn step_a(self~) -> i64 {
        self.n += 1;
        return self.n;
    }
    fn step_b(self~) -> i64 {
        self.n += 2;
        return self.n;
    }
    pub fn tick(self~) -> i64 {
        return self.step_a();
    }
}
"#;
    let lib_v1_other_sync = r#"
pub struct Counter {
    pub n: i64,
}
impl Counter {
    fn step_a(self~) -> i64 {
        self.n += 1;
        return self.n;
    }
    fn step_b(self~) -> i64 {
        self.n += 2;
        return self.n;
    }
    pub fn tick(self~) -> i64 {
        return self.step_b();
    }
}
"#;
    let lib_v2_susp = r#"
pub struct Counter {
    pub n: i64,
}
impl Counter {
    fn step_a(self~) -> i64 {
        self.n += 1;
        return self.n;
    }
    fn step_b(self~) -> i64 {
        yield_now();
        self.n += 2;
        return self.n;
    }
    pub fn tick(self~) -> i64 {
        return self.step_b();
    }
}
"#;
    fs::write(dir.join("lib.zil"), lib_v1).expect("write lib v1");
    fs::write(
        dir.join("peer.zil"),
        "pub fn p1(x: i64) -> i64 { return x + 1; }\npub fn p2(x: i64) -> i64 { return p1(x) * 2; }\n",
    )
    .expect("write peer");
    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import lib;
import peer;

fn run_sync(c: lib.Counter~) -> i64 {
    return sync { c.tick() };
}

fn main() -> i32 {
    var c = lib.Counter { n: 10 };
    return i32(run_sync(c~) + peer.p2(3));
}
"#,
    )
    .expect("write main");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache),
        ..Default::default()
    };
    let mut session = CompilationSession::with_capacity(64);
    let r1 = session.compile_path(&main_path, &opts);
    assert_eq!(r1.status, ResultCategory::Success, "{:?}", r1.diagnostics);

    // Edit `Counter.tick` to call `self.step_b()` (still pure sync).
    // Both `peer` (2 fns) and `main` (2 fns) MUST be reused (4 reused fns)!
    fs::write(dir.join("lib.zil"), lib_v1_other_sync).expect("write lib sync edit");
    let r1_edit = session.compile_path(&main_path, &opts);
    assert_eq!(
        r1_edit.status,
        ResultCategory::Success,
        "{:?}",
        r1_edit.diagnostics
    );
    assert!(
        r1_edit.reused_typeck_fns >= 4,
        "concrete sync impl method edit must reuse unchanged main + peer fns (got {}/{})",
        r1_edit.reused_typeck_fns,
        r1_edit.total_typeck_fns
    );
    assert_eq!(r1_edit.verification_runs, 1);

    // Edit `Counter.step_b` to call `yield_now()` -> `Counter.tick` now suspends,
    // so `sync { c.tick() }` in `main` MUST be invalidated and rejected.
    fs::write(dir.join("lib.zil"), lib_v2_susp).expect("write lib susp edit");
    let r2_susp = session.compile_path(&main_path, &opts);
    assert_eq!(
        r2_susp.status,
        ResultCategory::SafeReject,
        "sync-to-suspend concrete impl method edit must invalidate and reject sync caller"
    );

    let _ = fs::remove_dir_all(&dir);
}
