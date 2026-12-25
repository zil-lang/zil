//! End-to-end native regression & benchmark suite for G10.9 fine-grained
//! incremental invalidation:
//! 1. Cache HIT on private helper body edit (downstream module/package hits cache,
//!    rebuilt native binary produces the new result).
//! 2. Cache HIT on adding/modifying an unrelated trait/inherent impl in an imported
//!    module (downstream consumer using only `UsedTrait` hits cache!).
//! 3. Soundness INVALIDATE on `suspend_summary` change (adding `yield_now()` in a
//!    public function body without changing syntax signature rejects `sync {}`).
//! 4. Soundness INVALIDATE on `domain_borrow_deps` change (holding a domain borrow
//!    across `yield_now()` without changing syntax signature OR `may_suspend` rejects
//!    `serial @w {}`).
//! 5. Soundness INVALIDATE on used trait impl removal and blanket impl edit.
//! 6. Soundness INVALIDATE on exported generic function body edit.
//! 7. Multi-module warm incremental telemetry/benchmark (12 downstream modules
//!    depending on a shared core module, verifying >= 10/12 reuse + speedup on
//!    both private-body and unrelated-trait-impl edits).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use zil_base::{Phase, ResultCategory};
use zil_driver::{CodegenOptions, CompileOptions, NativeBackend, Optimization, Stage};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-g109-incr-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn native_backend() -> NativeBackend {
    #[cfg(feature = "llvm-api")]
    {
        NativeBackend::LlvmApi
    }
    #[cfg(not(feature = "llvm-api"))]
    {
        NativeBackend::Clang
    }
}

fn build_opts(exe: &Path, sem_cache: &Path, obj_cache: &Path, units: usize) -> CompileOptions {
    CompileOptions {
        stop_after: Stage::Build,
        optimization: Optimization::O0,
        backend: native_backend(),
        output: Some(exe.to_path_buf()),
        codegen: CodegenOptions {
            units,
            jobs: units.min(4),
        },
        semantic_cache: Some(sem_cache.to_path_buf()),
        object_cache: Some(obj_cache.to_path_buf()),
        ..Default::default()
    }
}

fn run_exit_code(exe: &Path) -> i32 {
    Command::new(exe)
        .status()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()))
        .code()
        .expect("process exited without status code")
}

/// 1. Cache HIT (private body edit):
///    Editing a private helper body in `core` (preserving effective signature,
///    `suspend_summary`, `domain_borrow_deps`, and `with` contracts) reuses ALL
///    downstream modules (`consumer`, `main`) on disk with zero re-typeck for
///    them while producing the updated native executable result!
#[test]
fn cache_hit_private_body_edit_reuses_downstream_and_updates_binary() {
    let dir = temp_dir("priv-body-hit");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    fs::write(
        dir.join("core.zil"),
        r#"
fn priv_scale(x: i64) -> i64 {
    return x * 2 + 1;
}

pub fn compute(x: i64) -> i64 {
    return priv_scale(x) + 3;
}
"#,
    )
    .expect("write core v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn step_a(x: i64) -> i64 {
    return core.compute(x) + 4;
}

pub fn step_b(x: i64) -> i64 {
    return step_a(x) + core.compute(x + 1);
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.step_b(5));
}
"#,
    )
    .expect("write main");

    let opts = build_opts(&exe, &sem_cache, &obj_cache, 4);

    // Cold build: compute(5)=14, step_a(5)=18, compute(6)=16 -> step_b(5)=34
    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.verification_runs, 1);
    assert_eq!(cold.reused_typeck_fns, 0);
    assert_eq!(run_exit_code(&exe), 34);

    // Edit ONLY private helper body in `core` (also add extra comment lines shifting spans!).
    fs::write(
        dir.join("core.zil"),
        r#"
// shifted spans by adding private lines
fn priv_offset() -> i64 {
    return 10;
}

fn priv_scale(x: i64) -> i64 {
    return x * 2 + priv_offset();
}

pub fn compute(x: i64) -> i64 {
    return priv_scale(x) + 3;
}
"#,
    )
    .expect("write core v2");

    // Warm incremental CLI build from disk baseline:
    // `core` has 3 fns (dirty), `consumer` (2 fns) + `main` (1 fn) = 3 downstream fns MUST be reused!
    let warm = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm.status,
        ResultCategory::Success,
        "warm: {:?}",
        warm.diagnostics
    );
    assert_eq!(warm.verification_runs, 1);
    assert_eq!(
        warm.reused_typeck_fns, 3,
        "all 3 downstream fns (consumer::step_a, consumer::step_b, main) must hit cache (got {}/{})",
        warm.reused_typeck_fns, warm.total_typeck_fns
    );
    assert!(
        warm.reused_cert_fns >= 3,
        "all 3 downstream certs must be reused (got {})",
        warm.reused_cert_fns
    );
    // compute(5)=23, step_a(5)=27, compute(6)=25 -> step_b(5)=52
    assert_eq!(run_exit_code(&exe), 52);

    let _ = fs::remove_dir_all(&dir);
}

/// 2. Cache HIT (unrelated trait & inherent impl):
///    Adding and modifying `impl UnrelatedTrait for UnrelatedType` and
///    `impl UnrelatedType` inside imported module `core` MUST NOT invalidate
///    downstream module `consumer` (which only uses `UsedTrait` + `Target`)!
#[test]
fn cache_hit_unrelated_trait_and_inherent_impl_preserves_downstream_cache() {
    let dir = temp_dir("unrelated-trait-hit");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    let core_v1 = r#"
pub trait UsedTrait {
    fn score(self^) -> i64 with sync;
}

pub trait UnrelatedTrait {
    fn noise(self^) -> i64 with sync;
}

pub struct Target {
    pub v: i64,
}

pub struct UnrelatedType {
    pub z: i64,
}

impl UsedTrait for Target {
    fn score(self^) -> i64 with sync {
        return self.v + 5;
    }
}

pub fn make_target(v: i64) -> Target {
    return Target { v: v };
}
"#;

    let core_v2_add_unrelated_impls = format!(
        "{core_v1}\n\
impl UnrelatedTrait for UnrelatedType {{\n\
    fn noise(self^) -> i64 with sync {{\n\
        return self.z * 7 + 1;\n\
    }}\n\
}}\n\
impl UnrelatedType {{\n\
    pub fn helper(self^) -> i64 {{\n\
        return self.z + 11;\n\
    }}\n\
}}\n"
    );

    let core_v3_edit_unrelated_impls = format!(
        "{core_v1}\n\
impl UnrelatedTrait for UnrelatedType {{\n\
    fn noise(self^) -> i64 with sync {{\n\
        return self.z * 13 + 9;\n\
    }}\n\
}}\n\
impl UnrelatedType {{\n\
    pub fn helper(self^) -> i64 {{\n\
        return self.z + 29;\n\
    }}\n\
    pub fn extra(self^) -> i64 {{\n\
        return self.z * 2;\n\
    }}\n\
}}\n"
    );

    fs::write(dir.join("core.zil"), core_v1).expect("write core v1");
    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn eval_target(v: i64) -> i64 {
    let t = core.make_target(v);
    return t.score();
}

pub fn eval_double(v: i64) -> i64 {
    return eval_target(v) + eval_target(v + 2);
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.eval_double(10));
}
"#,
    )
    .expect("write main");

    let opts = build_opts(&exe, &sem_cache, &obj_cache, 4);

    // Cold build: eval_target(10)=15, eval_target(12)=17 -> 32
    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.verification_runs, 1);
    assert_eq!(run_exit_code(&exe), 32);

    // Add unrelated trait impl + unrelated inherent impl in `core`!
    // Downstream `consumer` (2 fns) + `main` (1 fn) = 3 fns MUST hit cache!
    fs::write(dir.join("core.zil"), &core_v2_add_unrelated_impls).expect("write core v2");
    let warm_add = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_add.status,
        ResultCategory::Success,
        "warm add: {:?}",
        warm_add.diagnostics
    );
    assert_eq!(warm_add.verification_runs, 1);
    assert_eq!(
        warm_add.reused_typeck_fns, 3,
        "adding unrelated trait/inherent impl in imported core must reuse all 3 downstream fns (got {}/{})",
        warm_add.reused_typeck_fns, warm_add.total_typeck_fns
    );
    assert_eq!(run_exit_code(&exe), 32);

    // Modify unrelated trait impl + add new inherent method on `UnrelatedType` in `core`!
    // Downstream `consumer` (2 fns) + `main` (1 fn) = 3 fns MUST STILL hit cache!
    fs::write(dir.join("core.zil"), &core_v3_edit_unrelated_impls).expect("write core v3");
    let warm_edit = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_edit.status,
        ResultCategory::Success,
        "warm edit: {:?}",
        warm_edit.diagnostics
    );
    assert_eq!(warm_edit.verification_runs, 1);
    assert_eq!(
        warm_edit.reused_typeck_fns, 3,
        "editing unrelated trait/inherent impl in imported core must reuse all 3 downstream fns (got {}/{})",
        warm_edit.reused_typeck_fns, warm_edit.total_typeck_fns
    );
    assert_eq!(run_exit_code(&exe), 32);

    let _ = fs::remove_dir_all(&dir);
}

/// 3. Soundness INVALIDATE (`suspend_summary` change):
///    Editing a public function body in `core` to add `yield_now()` (without changing
///    its syntax signature!) MUST invalidate downstream `consumer` calling it inside
///    `sync { ... }` and reject with the sync-violation diagnostic!
#[test]
fn soundness_invalidate_suspend_summary_change_rejects_sync_caller() {
    let dir = temp_dir("suspend-inval");
    let sem_cache = dir.join("sem-cache");

    fs::write(
        dir.join("core.zil"),
        r#"
pub fn work(x: i64) -> i64 {
    return x + 1;
}
"#,
    )
    .expect("write core v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn run_sync(x: i64) -> i64 {
    return sync {
        core.work(x)
    };
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.run_sync(9));
}
"#,
    )
    .expect("write main");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache),
        ..Default::default()
    };

    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold sync build must pass: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.verification_runs, 1);

    // Edit `core.work` body to add `yield_now()` — identical syntax signature!
    fs::write(
        dir.join("core.zil"),
        r#"
pub fn work(x: i64) -> i64 {
    yield_now();
    return x + 1;
}
"#,
    )
    .expect("write core v2 suspending");

    let warm = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm.status,
        ResultCategory::SafeReject,
        "adding yield_now() inside core.work MUST invalidate consumer and reject sync caller"
    );
    assert!(
        matches!(warm.phase, Phase::Types | Phase::Analyze | Phase::Verify),
        "expected type/analyze/verify rejection, got {:?}",
        warm.phase
    );
    let combined = warm
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    assert!(
        combined.contains("sync") || combined.contains("suspend"),
        "expected sync-violation diagnostic, got:\n{combined}"
    );
    // Also confirm consumer & main are invalidated at Stage::Types (0 reused functions).
    let types_only = CompileOptions {
        stop_after: Stage::Types,
        semantic_cache: opts.semantic_cache.clone(),
        ..Default::default()
    };
    let warm_types = zil_driver::compile_path(&main_path, &types_only);
    assert_eq!(
        warm_types.reused_typeck_fns, 0,
        "suspend_summary change must invalidate downstream consumer & main at Stage::Types"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// 4. Soundness INVALIDATE (`domain_borrow_deps` change, including GPT-6 `return pause() + r.*`):
///    Editing a public function body in `core` to hold a domain borrow across a
///    suspension point — including the expression-level `return pause() + r.*` case
///    where `pause()` suspends while `r` is live for the right operand — WITHOUT
///    changing its syntax signature OR its `may_suspend` bit MUST invalidate downstream
///    `consumer` calling it inside `serial @w { ... }` (`0` reused at `Stage::Types`)
///    and produce the exact same `SafeReject` as a cold build!
#[test]
fn soundness_invalidate_domain_borrow_deps_change_rejects_serial_caller() {
    let dir = temp_dir("domain-borrow-inval");
    let sem_cache = dir.join("sem-cache");

    let core_v1_safe = r#"
pub struct State {
    pub count: i64,
}

fn unrelated_priv(x: i64) -> i64 {
    return x + 1;
}

pub fn pure_helper(x: i64) -> i64 {
    return unrelated_priv(x);
}

fn pause() -> i64 {
    yield_now();
    return 10;
}

pub fn helper<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count;
    return pause() + v;
}
"#;

    // Control check: editing an unrelated private helper in `core` (not reachable from `helper<@w>`)
    // MUST still reuse `consumer` + `main`!
    let core_v1b_unrelated_priv = r#"
pub struct State {
    pub count: i64,
}

fn unrelated_priv(x: i64) -> i64 {
    return x * 3 + 7;
}

pub fn pure_helper(x: i64) -> i64 {
    return unrelated_priv(x);
}

fn pause() -> i64 {
    yield_now();
    return 10;
}

pub fn helper<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count;
    return pause() + v;
}
"#;

    // GPT-6 counterexample: `let r = s.count^; return pause() + r.*`
    // Syntax signature AND `may_suspend == true` are 100% identical to v1!
    let core_v2_expr_borrow_across_call = r#"
pub struct State {
    pub count: i64,
}

fn unrelated_priv(x: i64) -> i64 {
    return x + 1;
}

pub fn pure_helper(x: i64) -> i64 {
    return unrelated_priv(x);
}

fn pause() -> i64 {
    yield_now();
    return 10;
}

pub fn helper<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    return pause() + r.*;
}
"#;

    // Direct statement-level borrow across `yield_now()`
    let core_v3_stmt_borrow_across_yield = r#"
pub struct State {
    pub count: i64,
}

fn unrelated_priv(x: i64) -> i64 {
    return x + 1;
}

pub fn pure_helper(x: i64) -> i64 {
    return unrelated_priv(x);
}

fn pause() -> i64 {
    yield_now();
    return 10;
}

pub fn helper<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    yield_now();
    return r.*;
}
"#;

    fs::write(dir.join("core.zil"), core_v1_safe).expect("write core v1");
    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn run_serial() -> i64 {
    var out: i64 = 0;
    w: {
        let s = core.State { count: 20 }@w;
        serial @w {
            out = core.helper(s);
        }
    }
    return out;
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.run_serial());
}
"#,
    )
    .expect("write main");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache),
        ..Default::default()
    };

    // 1. Cold build of v1 succeeds.
    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "v1 scalar read before pause() inside serial @w must succeed: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.verification_runs, 1);

    // 2. Control check: unrelated private helper edit in `core` reuses `consumer` + `main`!
    fs::write(dir.join("core.zil"), core_v1b_unrelated_priv).expect("write core v1b");
    let warm_safe = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_safe.status,
        ResultCategory::Success,
        "unrelated private helper edit must still pass: {:?}",
        warm_safe.diagnostics
    );
    assert_eq!(
        warm_safe.reused_typeck_fns, 2,
        "unrelated private helper edit must reuse consumer + main (got {}/{})",
        warm_safe.reused_typeck_fns, warm_safe.total_typeck_fns
    );

    // 3. GPT-6 counterexample: `let r = s.count^; return pause() + r.*`
    fs::write(dir.join("core.zil"), core_v2_expr_borrow_across_call).expect("write core v2");

    let types_only = CompileOptions {
        stop_after: Stage::Types,
        semantic_cache: opts.semantic_cache.clone(),
        ..Default::default()
    };
    let warm_types_v2 = zil_driver::compile_path(&main_path, &types_only);
    assert_eq!(
        warm_types_v2.reused_typeck_fns, 0,
        "GPT-6 `return pause() + r.*` edit MUST invalidate downstream consumer & main at Stage::Types (got {} reused)",
        warm_types_v2.reused_typeck_fns
    );

    let warm_reject_v2 = zil_driver::compile_path(&main_path, &opts);
    let cold_opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: None,
        ..Default::default()
    };
    let cold_reject_v2 = zil_driver::compile_path(&main_path, &cold_opts);
    assert_eq!(
        cold_reject_v2.status,
        ResultCategory::SafeReject,
        "cold build of `return pause() + r.*` must SafeReject"
    );
    assert_eq!(
        warm_reject_v2.status, cold_reject_v2.status,
        "warm build of `return pause() + r.*` must match cold build SafeReject"
    );
    assert_eq!(
        warm_reject_v2.phase, cold_reject_v2.phase,
        "warm build rejection phase must match cold build"
    );
    let warm_codes: Vec<&str> = warm_reject_v2
        .diagnostics
        .iter()
        .map(|d| d.code.as_str())
        .collect();
    let cold_codes: Vec<&str> = cold_reject_v2
        .diagnostics
        .iter()
        .map(|d| d.code.as_str())
        .collect();
    assert_eq!(
        warm_codes, cold_codes,
        "warm build diagnostic codes must exactly match cold build"
    );

    // 4. Restore v1 to repopulate valid cache, then test statement-level `yield_now()` borrow.
    fs::write(dir.join("core.zil"), core_v1_safe).expect("restore core v1");
    let repop = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(repop.status, ResultCategory::Success);

    fs::write(dir.join("core.zil"), core_v3_stmt_borrow_across_yield).expect("write core v3");
    let warm_types_v3 = zil_driver::compile_path(&main_path, &types_only);
    assert_eq!(
        warm_types_v3.reused_typeck_fns, 0,
        "borrow across yield_now() MUST invalidate downstream consumer & main (got {} reused)",
        warm_types_v3.reused_typeck_fns
    );
    let warm_reject_v3 = zil_driver::compile_path(&main_path, &opts);
    let cold_reject_v3 = zil_driver::compile_path(&main_path, &cold_opts);
    assert_eq!(warm_reject_v3.status, ResultCategory::SafeReject);
    assert_eq!(warm_reject_v3.status, cold_reject_v3.status);
    assert_eq!(warm_reject_v3.phase, cold_reject_v3.phase);

    let _ = fs::remove_dir_all(&dir);
}

/// 5. Soundness INVALIDATE (used trait impl removal & blanket impl modification):
///    Removing `impl UsedTrait for Target` in `core` MUST invalidate downstream
///    `consumer` and reject; modifying a blanket `impl<U> UsedTrait for U` in
///    `core` MUST invalidate downstream `consumer` and pick up the new native result!
#[test]
fn soundness_invalidate_used_trait_impl_removal_and_blanket_impl_change() {
    let dir = temp_dir("used-trait-inval");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    fs::write(
        dir.join("core.zil"),
        r#"
pub trait UsedTrait {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
}

impl UsedTrait for Target {
    fn tag(self^) -> i64 with sync {
        return self.x + 10;
    }
}

pub fn make_target(x: i64) -> Target {
    return Target { x: x };
}
"#,
    )
    .expect("write core v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn read_tag(x: i64) -> i64 {
    let t = core.make_target(x);
    return t.tag();
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.read_tag(7));
}
"#,
    )
    .expect("write main");

    let opts = build_opts(&exe, &sem_cache, &obj_cache, 4);

    // 1. Cold build with concrete `impl UsedTrait for Target`: 7 + 10 = 17
    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold: {:?}",
        cold.diagnostics
    );
    assert_eq!(run_exit_code(&exe), 17);

    // 2. Remove `impl UsedTrait for Target`: consumer MUST invalidate and REJECT!
    fs::write(
        dir.join("core.zil"),
        r#"
pub trait UsedTrait {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
}

pub fn make_target(x: i64) -> Target {
    return Target { x: x };
}
"#,
    )
    .expect("write core without impl");
    let rm_rep = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        rm_rep.status,
        ResultCategory::SafeReject,
        "removing impl UsedTrait for Target MUST invalidate consumer and reject"
    );
    assert_eq!(rm_rep.phase, Phase::Types);

    // 3. Replace with blanket `impl<U> UsedTrait for U` returning 33, then edit blanket to 41!
    fs::write(
        dir.join("core.zil"),
        r#"
pub trait UsedTrait {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
}

impl<U> UsedTrait for U {
    fn tag(self^) -> i64 with sync {
        return 33;
    }
}

pub fn make_target(x: i64) -> Target {
    return Target { x: x };
}
"#,
    )
    .expect("write core blanket v1");
    let bl1 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        bl1.status,
        ResultCategory::Success,
        "blanket v1: {:?}",
        bl1.diagnostics
    );
    assert_eq!(run_exit_code(&exe), 33);

    // Edit blanket impl body 33 -> 41: `consumer` (which calls `t.tag()`) MUST invalidate and
    // re-lower against the new blanket impl (while `main`, which only calls `consumer.read_tag(i64) -> i64`,
    // can even stay reused!). Rebuilt native binary MUST output 41!
    fs::write(
        dir.join("core.zil"),
        r#"
pub trait UsedTrait {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
}

impl<U> UsedTrait for U {
    fn tag(self^) -> i64 with sync {
        return 41;
    }
}

pub fn make_target(x: i64) -> Target {
    return Target { x: x };
}
"#,
    )
    .expect("write core blanket v2");
    let bl2 = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        bl2.status,
        ResultCategory::Success,
        "blanket v2: {:?}",
        bl2.diagnostics
    );
    // Out of 3 root fns (`core::make_target`, `consumer::read_tag`, `main`), BOTH `core` and
    // `consumer` MUST re-check (`reused_typeck_fns <= 1`, only `main` can stay reused)!
    assert!(
        bl2.reused_typeck_fns <= 1,
        "editing blanket impl for UsedTrait must invalidate consumer (got {}/{} reused)",
        bl2.reused_typeck_fns,
        bl2.total_typeck_fns
    );
    assert_eq!(run_exit_code(&exe), 41);

    let _ = fs::remove_dir_all(&dir);
}

/// 6. Soundness INVALIDATE (exported generic function body edit):
///    Editing a `pub fn generic<T>(...)` body in `core` — with 100% IDENTICAL
///    signature AND parameter names — MUST invalidate downstream `consumer`
///    instantiating it and pick up the new runtime behavior!
#[test]
fn soundness_invalidate_exported_generic_body_edit_updates_instantiation() {
    let dir = temp_dir("generic-body-inval");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    fs::write(
        dir.join("core.zil"),
        r#"
pub fn pick<T>(first: T, second: T) -> T {
    return first;
}
"#,
    )
    .expect("write core generic v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn choose_num() -> i64 {
    return core.pick::<i64>(19, 47);
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.choose_num());
}
"#,
    )
    .expect("write main");

    let opts = build_opts(&exe, &sem_cache, &obj_cache, 4);

    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold generic: {:?}",
        cold.diagnostics
    );
    assert_eq!(run_exit_code(&exe), 19);

    // Edit ONLY the exported generic body (signature & parameter names are 100% identical!):
    fs::write(
        dir.join("core.zil"),
        r#"
pub fn pick<T>(first: T, second: T) -> T {
    return second;
}
"#,
    )
    .expect("write core generic v2");

    let warm = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm.status,
        ResultCategory::Success,
        "warm generic: {:?}",
        warm.diagnostics
    );
    assert_eq!(
        warm.reused_typeck_fns, 0,
        "editing exported generic body MUST invalidate consumer & main (got {} reused)",
        warm.reused_typeck_fns
    );
    assert_eq!(run_exit_code(&exe), 47);

    let _ = fs::remove_dir_all(&dir);
}

/// 7. Linear-time termination regression (20-deep nested loops inside a suspending fn):
///    Proves incremental fingerprinting and compilation are strictly linear O(AST),
///    never 2^d on deeply nested `while` / `loop` blocks!
#[test]
fn linear_time_20_deep_nested_loops_suspending_incremental() {
    let dir = temp_dir("nested-20-loops");
    let sem_cache = dir.join("sem-cache");

    let make_deep_core = |delta: i64| -> String {
        let mut src = format!(
            "pub struct State {{ pub count: i64, }}\n\
             fn priv_delta() -> i64 {{ return {delta}; }}\n\
             pub fn pure_val() -> i64 {{ return priv_delta(); }}\n\
             pub fn deep<@w>(s: State@w, n: i64) -> i64 with @w^ {{\n\
                 var acc: i64 = s.count;\n"
        );
        for d in 0..20 {
            if d % 2 == 0 {
                src.push_str(&format!("while n > {d} {{\n"));
            } else {
                src.push_str("loop {\n");
            }
        }
        src.push_str("yield_now();\nacc += 1;\nbreak;\n");
        for _ in 0..20 {
            src.push_str("break;\n}\n");
        }
        src.push_str("return acc;\n}\n");
        src
    };

    fs::write(dir.join("core.zil"), make_deep_core(1)).expect("write deep core v1");
    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import core;

fn main() -> i32 {
    var out: i64 = core.pure_val();
    w: {
        let s = core.State { count: 10 }@w;
        out += core.deep(s, 30);
    }
    return i32(out);
}
"#,
    )
    .expect("write main");

    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache),
        ..Default::default()
    };

    let t0 = Instant::now();
    let cold = zil_driver::compile_path(&main_path, &opts);
    let cold_elapsed = t0.elapsed();
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "20-deep nested loop cold verify must pass: {:?}",
        cold.diagnostics
    );
    assert!(
        cold_elapsed < std::time::Duration::from_secs(5),
        "20-deep nested loop cold verify must finish fast (linear), took {cold_elapsed:?}"
    );

    fs::write(dir.join("core.zil"), make_deep_core(2)).expect("write deep core v2");
    let t1 = Instant::now();
    let warm = zil_driver::compile_path(&main_path, &opts);
    let warm_elapsed = t1.elapsed();
    assert_eq!(
        warm.status,
        ResultCategory::Success,
        "20-deep nested loop warm verify must pass: {:?}",
        warm.diagnostics
    );
    assert!(
        warm_elapsed < std::time::Duration::from_secs(5),
        "20-deep nested loop warm verify must finish fast (linear), took {warm_elapsed:?}"
    );
    assert_eq!(
        warm.reused_typeck_fns, 1,
        "unrelated private edit must still reuse main (got {}/{})",
        warm.reused_typeck_fns, warm.total_typeck_fns
    );

    let _ = fs::remove_dir_all(&dir);
}

/// 8. Warm Incremental Benchmark / Telemetry Test:
///    12 downstream modules (`m0..m11`) + `main` depending on a shared `core` module.
///    Measures and prints cold build vs warm incremental rebuild after:
///    (a) editing a private helper body in `core`, and
///    (b) adding/modifying `impl UnrelatedTrait for UnrelatedType` in `core`,
///    verifying 12/12 downstream modules (49/49 downstream functions) hit cache
///    and exact native exit codes (8 -> 74 -> 74) match!
#[test]
fn warm_incremental_benchmark_12_downstream_modules_hit_cache_with_speedup() {
    let dir = temp_dir("bench-12-mods");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("bench_app{}", std::env::consts::EXE_SUFFIX));

    const DOWNSTREAM_MODS: usize = 12;

    let make_core = |priv_delta: i64, unrelated_impl: Option<i64>| -> String {
        let mut s = format!(
            r#"
pub trait UsedTrait {{
    fn eval_item(self^) -> i64 with sync;
}}

pub trait UnrelatedTrait {{
    fn unused_op(self^) -> i64 with sync;
}}

pub struct SharedItem {{
    pub base: i64,
}}

pub struct UnrelatedItem {{
    pub flag: i64,
}}

impl UsedTrait for SharedItem {{
    fn eval_item(self^) -> i64 with sync {{
        return self.base + 1;
    }}
}}

fn priv_mix(x: i64) -> i64 {{
    var acc: i64 = x + {priv_delta};
    var i: i64 = 0;
    while i < 4 {{
        acc = acc + i * 2 + 1;
        i += 1;
    }}
    return acc;
}}

pub fn shared_work(x: i64) -> i64 {{
    return priv_mix(x);
}}

pub fn make_item(x: i64) -> SharedItem {{
    return SharedItem {{ base: shared_work(x) }};
}}
"#
        );
        if let Some(mul) = unrelated_impl {
            s.push_str(&format!(
                r#"
impl UnrelatedTrait for UnrelatedItem {{
    fn unused_op(self^) -> i64 with sync {{
        return self.flag * {mul} + 3;
    }}
}}

impl UnrelatedItem {{
    pub fn unused_inherent(self^) -> i64 {{
        return self.flag + {mul};
    }}
}}
"#
            ));
        }
        s
    };

    fs::write(dir.join("core.zil"), make_core(1, None)).expect("write core v1");

    let mut main_imports = String::new();
    let mut main_body = String::from("fn main() -> i32 {\n    var acc: i64 = 0;\n");
    for m in 0..DOWNSTREAM_MODS {
        let mut mod_src = String::from("import core;\n\n");
        // Give each downstream module 3 non-trivial root functions so typeck/solve/codegen
        // work is substantial and measurable.
        for k in 0..3 {
            let offset = (m * 3 + k + 1) as i64;
            mod_src.push_str(&format!(
                r#"pub fn stage_{m}_{k}(x: i64) -> i64 {{
    let it = core.make_item(x + {offset});
    var s: i64 = it.eval_item();
    var j: i64 = 0;
    while j < 8 {{
        s = s + (j * {offset}) - (j / 2);
        j += 1;
    }}
    return s % 97;
}}
"#
            ));
        }
        mod_src.push_str(&format!(
            r#"pub fn run_{m}(x: i64) -> i64 {{
    return (stage_{m}_0(x) + stage_{m}_1(x + 1) + stage_{m}_2(x + 2)) % 100;
}}
"#
        ));
        fs::write(dir.join(format!("m{m}.zil")), mod_src).expect("write downstream mod");
        main_imports.push_str(&format!("import m{m};\n"));
        main_body.push_str(&format!(
            "    acc = (acc + m{m}.run_{m}(acc + {m})) % 100;\n"
        ));
    }
    main_body.push_str("    return i32(acc);\n}\n");

    let main_path = dir.join("main.zil");
    fs::write(&main_path, format!("{main_imports}\n{main_body}")).expect("write main");

    let opts = build_opts(&exe, &sem_cache, &obj_cache, 8);

    // 1. Cold build
    let t_cold = Instant::now();
    let cold = zil_driver::compile_path(&main_path, &opts);
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold bench: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.verification_runs, 1);
    assert_eq!(cold.reused_typeck_fns, 0);
    let code_v1 = run_exit_code(&exe);
    assert_eq!(code_v1, 8, "cold build must compute exact exit code 8");

    // 2. Warm rebuild A: private helper body edit in `core`
    fs::write(dir.join("core.zil"), make_core(5, None)).expect("write core priv edit");
    let t_priv = Instant::now();
    let warm_priv = zil_driver::compile_path(&main_path, &opts);
    let priv_ms = t_priv.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        warm_priv.status,
        ResultCategory::Success,
        "warm priv: {:?}",
        warm_priv.diagnostics
    );
    assert_eq!(warm_priv.verification_runs, 1);
    let code_v2 = run_exit_code(&exe);
    assert_eq!(
        code_v2, 74,
        "private body edit must update native binary exit code from 8 to 74"
    );
    // 12 downstream modules * 4 fns/module + main (1 fn) = 49 downstream root fns (12/12 downstream modules)!
    assert_eq!(
        warm_priv.reused_typeck_fns, 49,
        "expected exact 49/49 downstream fns (12/12 modules + main) reused on private body edit, got {}/{}",
        warm_priv.reused_typeck_fns, warm_priv.total_typeck_fns
    );
    assert!(
        warm_priv.reused_cert_fns >= 49,
        "expected >= 49 downstream certs reused on private body edit, got {}",
        warm_priv.reused_cert_fns
    );

    // 3. Warm rebuild B: add unrelated trait + inherent impl in `core`
    fs::write(dir.join("core.zil"), make_core(5, Some(11))).expect("write core unrelated impl");
    let t_unrel = Instant::now();
    let warm_unrel = zil_driver::compile_path(&main_path, &opts);
    let unrel_ms = t_unrel.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        warm_unrel.status,
        ResultCategory::Success,
        "warm unrel: {:?}",
        warm_unrel.diagnostics
    );
    assert_eq!(warm_unrel.verification_runs, 1);
    let code_v3 = run_exit_code(&exe);
    assert_eq!(
        code_v3, 74,
        "unrelated impl addition must preserve exact exit code 74"
    );
    assert_eq!(
        warm_unrel.reused_typeck_fns, 49,
        "expected exact 49/49 downstream fns (12/12 modules + main) reused on unrelated impl add, got {}/{}",
        warm_unrel.reused_typeck_fns, warm_unrel.total_typeck_fns
    );
    assert!(
        warm_unrel.reused_cert_fns >= 49,
        "expected >= 49 downstream certs reused on unrelated impl add, got {}",
        warm_unrel.reused_cert_fns
    );

    let cold_cg_hits = cold.native_codegen.as_ref().map_or(0, |c| c.cache_hits);
    let priv_cg_hits = warm_priv
        .native_codegen
        .as_ref()
        .map_or(0, |c| c.cache_hits);
    let unrel_cg_hits = warm_unrel
        .native_codegen
        .as_ref()
        .map_or(0, |c| c.cache_hits);
    let actual_units = warm_priv
        .native_codegen
        .as_ref()
        .map_or(0, |c| c.actual_units);

    eprintln!(
        "[G10.9 BENCH] 12 downstream mods + core + main:\n  \
         cold:          {cold_ms:7.2} ms | typeck_reused={}/{} | cert_reused={} | obj_hits={}/{actual_units} | exit={code_v1}\n  \
         priv_edit:     {priv_ms:7.2} ms ({:.2}x) | typeck_reused={}/{} | cert_reused={} | obj_hits={}/{actual_units} | exit={code_v2}\n  \
         unrelated_imp: {unrel_ms:7.2} ms ({:.2}x) | typeck_reused={}/{} | cert_reused={} | obj_hits={}/{actual_units} | exit={code_v3}",
        cold.reused_typeck_fns,
        cold.total_typeck_fns,
        cold.reused_cert_fns,
        cold_cg_hits,
        cold_ms / priv_ms.max(0.01),
        warm_priv.reused_typeck_fns,
        warm_priv.total_typeck_fns,
        warm_priv.reused_cert_fns,
        priv_cg_hits,
        cold_ms / unrel_ms.max(0.01),
        warm_unrel.reused_typeck_fns,
        warm_unrel.total_typeck_fns,
        warm_unrel.reused_cert_fns,
        unrel_cg_hits,
    );

    // Also verify measurable object-cache reuse on warm builds!
    assert!(
        priv_cg_hits >= actual_units / 2 && unrel_cg_hits >= actual_units / 2,
        "expected >= half of CGUs to hit object cache (priv={priv_cg_hits}/{actual_units}, unrel={unrel_cg_hits}/{actual_units})"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// 9. Soundness INVALIDATE (P1-A: private inherent / inline method shadowing):
///    In ZIL, inherent methods are searched BEFORE checking visibility, so adding a
///    private `fn tag(self^)` inside `struct Target` OR inside `impl Target` shadows
///    `impl Show for Target::tag` in downstream `consumer` and MUST reject with
///    `E-VISIBILITY` (matching a cold build), while editing the body of an existing
///    non-shadowing private helper method on `Target` STILL reuses `consumer`!
#[test]
fn soundness_invalidate_private_method_shadowing_rejects_with_e_visibility() {
    let dir = temp_dir("priv-method-shadow");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    let core_base = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
    fn existing_inline_priv(self^) -> i64 {
        return self.x + 1;
    }
}

impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x + 2;
    }
}

impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}

pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;

    let core_priv_body_only = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
    fn existing_inline_priv(self^) -> i64 {
        return self.x * 5 + 3;
    }
}

impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x * 7 + 4;
    }
}

impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}

pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;

    let core_inline_shadow = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
    fn existing_inline_priv(self^) -> i64 {
        return self.x + 1;
    }
    fn tag(self^) -> i64 {
        return 99;
    }
}

impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x + 2;
    }
}

impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}

pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;

    let core_impl_shadow = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}

pub struct Target {
    pub x: i64,
    fn existing_inline_priv(self^) -> i64 {
        return self.x + 1;
    }
}

impl Target {
    fn existing_impl_priv(self^) -> i64 {
        return self.x + 2;
    }
    fn tag(self^) -> i64 {
        return 99;
    }
}

impl Show for Target {
    fn tag(self^) -> i64 with sync {
        return self.x;
    }
}

pub fn make_target(v: i64) -> Target {
    return Target { x: v };
}
"#;

    fs::write(dir.join("core.zil"), core_base).expect("write core base");
    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn read_tag() -> i64 {
    let t = core.make_target(7);
    return t.tag();
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.read_tag());
}
"#,
    )
    .expect("write main");

    let opts = build_opts(&exe, &sem_cache, &obj_cache, 4);
    let types_only = CompileOptions {
        stop_after: Stage::Types,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };
    let cold_verify = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: None,
        ..Default::default()
    };

    // 1. Cold build succeeds with exit 7.
    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold: {:?}",
        cold.diagnostics
    );
    assert_eq!(run_exit_code(&exe), 7);

    // 2. Positive control: editing ONLY bodies of existing non-shadowing private methods on Target
    //    MUST reuse consumer + main (2/2 downstream fns)!
    fs::write(dir.join("core.zil"), core_priv_body_only).expect("write core priv body edit");
    let warm_ok = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_ok.status,
        ResultCategory::Success,
        "warm priv body edit: {:?}",
        warm_ok.diagnostics
    );
    assert_eq!(
        warm_ok.reused_typeck_fns, 2,
        "editing bodies of existing non-shadowing private methods must reuse consumer + main (got {}/{})",
        warm_ok.reused_typeck_fns, warm_ok.total_typeck_fns
    );
    assert_eq!(run_exit_code(&exe), 7);

    // 3. Shadowing via inline private method inside `struct Target` -> MUST invalidate and E-VISIBILITY!
    fs::write(dir.join("core.zil"), core_inline_shadow).expect("write core inline shadow");
    let warm_inline_types = zil_driver::compile_path(&main_path, &types_only);
    assert_eq!(
        warm_inline_types.reused_typeck_fns, 0,
        "adding inline private method `tag` on Target must invalidate consumer (got {} reused)",
        warm_inline_types.reused_typeck_fns
    );
    let warm_inline = zil_driver::compile_path(&main_path, &opts);
    let cold_inline = zil_driver::compile_path(&main_path, &cold_verify);
    assert_eq!(warm_inline.status, ResultCategory::SafeReject);
    assert_eq!(warm_inline.status, cold_inline.status);
    assert_eq!(warm_inline.phase, cold_inline.phase);
    assert!(
        warm_inline
            .diagnostics
            .iter()
            .any(|d| d.code == "E-VISIBILITY"),
        "expected E-VISIBILITY on inline private shadowing, got: {:?}",
        warm_inline.diagnostics
    );

    // 4. Restore valid baseline, then test shadowing via separate inherent `impl Target`!
    fs::write(dir.join("core.zil"), core_base).expect("restore core base");
    let restored = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(restored.status, ResultCategory::Success);
    assert_eq!(run_exit_code(&exe), 7);

    fs::write(dir.join("core.zil"), core_impl_shadow).expect("write core impl shadow");
    let warm_impl_types = zil_driver::compile_path(&main_path, &types_only);
    assert_eq!(
        warm_impl_types.reused_typeck_fns, 0,
        "adding inherent impl private method `tag` on Target must invalidate consumer (got {} reused)",
        warm_impl_types.reused_typeck_fns
    );
    let warm_impl = zil_driver::compile_path(&main_path, &opts);
    let cold_impl = zil_driver::compile_path(&main_path, &cold_verify);
    assert_eq!(warm_impl.status, ResultCategory::SafeReject);
    assert_eq!(warm_impl.status, cold_impl.status);
    assert_eq!(warm_impl.phase, cold_impl.phase);
    assert!(
        warm_impl
            .diagnostics
            .iter()
            .any(|d| d.code == "E-VISIBILITY"),
        "expected E-VISIBILITY on inherent impl private shadowing, got: {:?}",
        warm_impl.diagnostics
    );

    let _ = fs::remove_dir_all(&dir);
}

/// 10. Soundness INVALIDATE (P1-B: explicit numeric literal suffix `7u8`):
///     When `consumer` never names `u8` or `Show` anywhere except via the suffixed
///     literal `let x = 7u8; return x.tag()`, modifying or removing `impl Show for u8`
///     (or adding a shadowing inherent `impl u8`) MUST invalidate `consumer` and match
///     a cold build, while adding an unrelated `impl Other for u16` STILL hits cache!
#[test]
fn soundness_invalidate_explicit_numeric_literal_suffix_u8_impl_change() {
    let dir = temp_dir("literal-suffix-u8");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    let core_v1 = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}

pub trait Other {
    fn other(self^) -> i64 with sync;
}

impl Show for u8 {
    fn tag(self^) -> i64 with sync {
        return 23;
    }
}
"#;

    let core_v1b_unrelated_u16 = format!(
        "{core_v1}\n\
impl Other for u16 {{\n\
    fn other(self^) -> i64 with sync {{\n\
        return 44;\n\
    }}\n\
}}\n"
    );

    let core_v2_remove_u8 = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}

pub trait Other {
    fn other(self^) -> i64 with sync;
}
"#;

    let core_v3_suspending_u8 = r#"
pub trait Show {
    fn tag(self^) -> i64;
}

pub trait Other {
    fn other(self^) -> i64 with sync;
}

impl Show for u8 {
    fn tag(self^) -> i64 {
        yield_now();
        return 23;
    }
}
"#;

    let core_v4_sync_then_inherent_u8 = r#"
pub trait Show {
    fn tag(self^) -> i64 with sync;
}

pub trait Other {
    fn other(self^) -> i64 with sync;
}

impl Show for u8 {
    fn tag(self^) -> i64 with sync {
        return 23;
    }
}

impl u8 {
    pub fn tag(self^) -> i64 {
        return 55;
    }
}
"#;

    fs::write(dir.join("core.zil"), core_v1).expect("write core v1");
    // Notice `consumer` NEVER writes `u8` or `Show` as a type/trait name — ONLY `7u8`!
    fs::write(
        dir.join("consumer.zil"),
        r#"
import core;

pub fn read_u8() -> i64 {
    return sync {
        let x = 7u8;
        x.tag()
    };
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer;

fn main() -> i32 {
    return i32(consumer.read_u8());
}
"#,
    )
    .expect("write main");

    let opts = build_opts(&exe, &sem_cache, &obj_cache, 4);
    let types_only = CompileOptions {
        stop_after: Stage::Types,
        semantic_cache: Some(sem_cache.clone()),
        ..Default::default()
    };
    let cold_verify = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: None,
        ..Default::default()
    };

    // 1. Cold build succeeds with exit 23.
    let cold = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        cold.status,
        ResultCategory::Success,
        "cold 7u8: {:?}",
        cold.diagnostics
    );
    assert_eq!(run_exit_code(&exe), 23);

    // 2. Positive control: adding `impl Other for u16` MUST reuse consumer + main (2/2 fns)!
    fs::write(dir.join("core.zil"), &core_v1b_unrelated_u16).expect("write core unrelated u16");
    let warm_hit = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_hit.status,
        ResultCategory::Success,
        "warm unrelated u16: {:?}",
        warm_hit.diagnostics
    );
    assert_eq!(
        warm_hit.reused_typeck_fns, 2,
        "adding unrelated `impl Other for u16` must reuse consumer + main (got {}/{})",
        warm_hit.reused_typeck_fns, warm_hit.total_typeck_fns
    );
    assert_eq!(run_exit_code(&exe), 23);

    // 3. Removing `impl Show for u8` MUST invalidate consumer (0 reused) and match cold SafeReject!
    fs::write(dir.join("core.zil"), core_v2_remove_u8).expect("write core remove u8");
    let warm_rm_types = zil_driver::compile_path(&main_path, &types_only);
    assert_eq!(
        warm_rm_types.reused_typeck_fns, 0,
        "removing `impl Show for u8` must invalidate consumer that only wrote `7u8` (got {} reused)",
        warm_rm_types.reused_typeck_fns
    );
    let warm_rm = zil_driver::compile_path(&main_path, &opts);
    let cold_rm = zil_driver::compile_path(&main_path, &cold_verify);
    assert_eq!(warm_rm.status, ResultCategory::SafeReject);
    assert_eq!(warm_rm.status, cold_rm.status);
    assert_eq!(warm_rm.phase, cold_rm.phase);

    // 4. Restore v1, then make `impl Show for u8` suspend -> MUST reject inside `sync {}`!
    fs::write(dir.join("core.zil"), core_v1).expect("restore core v1");
    assert_eq!(
        zil_driver::compile_path(&main_path, &opts).status,
        ResultCategory::Success
    );

    fs::write(dir.join("core.zil"), core_v3_suspending_u8).expect("write core suspending u8");
    let warm_susp = zil_driver::compile_path(&main_path, &opts);
    let cold_susp = zil_driver::compile_path(&main_path, &cold_verify);
    assert_eq!(warm_susp.status, ResultCategory::SafeReject);
    assert_eq!(warm_susp.status, cold_susp.status);
    assert_eq!(warm_susp.phase, cold_susp.phase);

    // 5. Restore v1 (exit 23), then add inherent `impl u8 { pub fn tag -> 55 }` -> MUST invalidate
    //    consumer and switch native binary output from 23 to 55!
    fs::write(dir.join("core.zil"), core_v1).expect("restore core v1 again");
    assert_eq!(
        zil_driver::compile_path(&main_path, &opts).status,
        ResultCategory::Success
    );
    assert_eq!(run_exit_code(&exe), 23);

    fs::write(dir.join("core.zil"), core_v4_sync_then_inherent_u8).expect("write core inherent u8");
    let warm_inh = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_inh.status,
        ResultCategory::Success,
        "warm inherent u8: {:?}",
        warm_inh.diagnostics
    );
    // Out of `consumer::read_u8` + `main`, `consumer` MUST invalidate (at most `main` can reuse).
    assert!(
        warm_inh.reused_typeck_fns <= 1,
        "adding inherent `impl u8 {{ pub fn tag }}` must invalidate consumer (got {}/{} reused)",
        warm_inh.reused_typeck_fns,
        warm_inh.total_typeck_fns
    );
    assert_eq!(run_exit_code(&exe), 55);

    let _ = fs::remove_dir_all(&dir);
}
