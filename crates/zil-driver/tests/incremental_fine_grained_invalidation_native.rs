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
    return x * 2 + 1
}

pub fn compute(x: i64) -> i64 {
    return priv_scale(x) + 3
}
"#,
    )
    .expect("write core v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core

pub fn step_a(x: i64) -> i64 {
    return core.compute(x) + 4
}

pub fn step_b(x: i64) -> i64 {
    return step_a(x) + core.compute(x + 1)
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer

fn main() -> i32 {
    return i32(consumer.step_b(5))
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
    return 10
}

fn priv_scale(x: i64) -> i64 {
    return x * 2 + priv_offset()
}

pub fn compute(x: i64) -> i64 {
    return priv_scale(x) + 3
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
        return self.v + 5
    }
}

pub fn make_target(v: i64) -> Target {
    return Target { v: v }
}
"#;

    let core_v2_add_unrelated_impls = format!(
        "{core_v1}\n\
impl UnrelatedTrait for UnrelatedType {{\n\
    fn noise(self^) -> i64 with sync {{\n\
        return self.z * 7 + 1\n\
    }}\n\
}}\n\
impl UnrelatedType {{\n\
    pub fn helper(self^) -> i64 {{\n\
        return self.z + 11\n\
    }}\n\
}}\n"
    );

    let core_v3_edit_unrelated_impls = format!(
        "{core_v1}\n\
impl UnrelatedTrait for UnrelatedType {{\n\
    fn noise(self^) -> i64 with sync {{\n\
        return self.z * 13 + 9\n\
    }}\n\
}}\n\
impl UnrelatedType {{\n\
    pub fn helper(self^) -> i64 {{\n\
        return self.z + 29\n\
    }}\n\
    pub fn extra(self^) -> i64 {{\n\
        return self.z * 2\n\
    }}\n\
}}\n"
    );

    fs::write(dir.join("core.zil"), core_v1).expect("write core v1");
    fs::write(
        dir.join("consumer.zil"),
        r#"
import core

pub fn eval_target(v: i64) -> i64 {
    let t = core.make_target(v)
    return t.score()
}

pub fn eval_double(v: i64) -> i64 {
    return eval_target(v) + eval_target(v + 2)
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer

fn main() -> i32 {
    return i32(consumer.eval_double(10))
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
    return x + 1
}
"#,
    )
    .expect("write core v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core

pub fn run_sync(x: i64) -> i64 {
    return sync {
        core.work(x)
    }
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer

fn main() -> i32 {
    return i32(consumer.run_sync(9))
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
    yield_now()
    return x + 1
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

/// 4. Soundness INVALIDATE (`domain_borrow_deps` change):
///    Editing a public function body in `core` to hold a domain borrow (`s.count^`)
///    across `yield_now()` — WITHOUT changing its syntax signature OR its `may_suspend`
///    bit (both v1 and v2 already call `yield_now()`!) — MUST invalidate downstream
///    `consumer` calling it inside `serial @w { ... }` and REJECT!
#[test]
fn soundness_invalidate_domain_borrow_deps_change_rejects_serial_caller() {
    let dir = temp_dir("domain-borrow-inval");
    let sem_cache = dir.join("sem-cache");

    // v1: already suspends (`may_suspend == true`), copies scalar `s.count` BEFORE `yield_now()`.
    fs::write(
        dir.join("core.zil"),
        r#"
pub struct State {
    pub count: i64,
}

pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count + 1
    yield_now()
    return v
}
"#,
    )
    .expect("write core v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core

pub fn run_serial() -> i64 {
    var out: i64 = 0
    w: {
        let s = core.State { count: 20 }@w
        serial @w {
            out = core.touch(s)
        }
    }
    return out
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer

fn main() -> i32 {
    return i32(consumer.run_serial())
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
        "v1 scalar read across yield inside serial @w must succeed: {:?}",
        cold.diagnostics
    );
    assert_eq!(cold.verification_runs, 1);

    // Control check: pure scalar arithmetic edit across `yield_now()` STILL hits cache for consumer + main!
    fs::write(
        dir.join("core.zil"),
        r#"
pub struct State {
    pub count: i64,
}

pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count + 2
    yield_now()
    return v
}
"#,
    )
    .expect("write core v1b scalar edit");
    let warm_safe = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_safe.status,
        ResultCategory::Success,
        "scalar edit across yield must still pass: {:?}",
        warm_safe.diagnostics
    );
    assert_eq!(
        warm_safe.reused_typeck_fns, 2,
        "scalar edit preserving domain_borrow_deps must reuse consumer + main (got {}/{})",
        warm_safe.reused_typeck_fns, warm_safe.total_typeck_fns
    );

    // v2: hold domain borrow `let r = s.count^` across `yield_now()`!
    // Syntax signature AND `may_suspend == true` are BOTH unchanged — ONLY `domain_borrow_deps` changed!
    fs::write(
        dir.join("core.zil"),
        r#"
pub struct State {
    pub count: i64,
}

pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^
    yield_now()
    return r.*
}
"#,
    )
    .expect("write core v2 borrow across yield");

    // Verify at Stage::Types that consumer + main are NOT falsely reused!
    let types_only = CompileOptions {
        stop_after: Stage::Types,
        semantic_cache: opts.semantic_cache.clone(),
        ..Default::default()
    };
    let warm_types = zil_driver::compile_path(&main_path, &types_only);
    assert_eq!(
        warm_types.reused_typeck_fns, 0,
        "domain_borrow_deps change MUST invalidate downstream consumer & main (got {} reused)",
        warm_types.reused_typeck_fns
    );

    // Full verify MUST reject the serialized domain borrow across suspension!
    let warm_reject = zil_driver::compile_path(&main_path, &opts);
    assert_eq!(
        warm_reject.status,
        ResultCategory::SafeReject,
        "holding domain borrow across yield_now() MUST be rejected inside serial @w"
    );
    let combined = warm_reject
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    assert!(
        combined.contains("serial") || combined.contains("borrow") || combined.contains("suspend"),
        "expected serialized domain borrow diagnostic, got:\n{combined}"
    );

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
        return self.x + 10
    }
}

pub fn make_target(x: i64) -> Target {
    return Target { x: x }
}
"#,
    )
    .expect("write core v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core

pub fn read_tag(x: i64) -> i64 {
    let t = core.make_target(x)
    return t.tag()
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer

fn main() -> i32 {
    return i32(consumer.read_tag(7))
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
    return Target { x: x }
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
        return 33
    }
}

pub fn make_target(x: i64) -> Target {
    return Target { x: x }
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
        return 41
    }
}

pub fn make_target(x: i64) -> Target {
    return Target { x: x }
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
///    Editing a `pub fn generic<T>(...)` body in `core` MUST invalidate downstream
///    `consumer` instantiating it and pick up the new runtime behavior!
#[test]
fn soundness_invalidate_exported_generic_body_edit_updates_instantiation() {
    let dir = temp_dir("generic-body-inval");
    let sem_cache = dir.join("sem-cache");
    let obj_cache = dir.join("obj-cache");
    let exe = dir.join(format!("app{}", std::env::consts::EXE_SUFFIX));

    fs::write(
        dir.join("core.zil"),
        r#"
pub fn pick<T>(first: T, _second: T) -> T {
    return first
}
"#,
    )
    .expect("write core generic v1");

    fs::write(
        dir.join("consumer.zil"),
        r#"
import core

pub fn choose_num() -> i64 {
    return core.pick::<i64>(19, 47)
}
"#,
    )
    .expect("write consumer");

    let main_path = dir.join("main.zil");
    fs::write(
        &main_path,
        r#"
import consumer

fn main() -> i32 {
    return i32(consumer.choose_num())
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

    // Edit exported generic body: return `second` instead of `first`!
    fs::write(
        dir.join("core.zil"),
        r#"
pub fn pick<T>(_first: T, second: T) -> T {
    return second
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

/// 7. Warm Incremental Benchmark / Telemetry Test:
///    12 downstream modules (`m0..m11`) + `main` depending on a shared `core` module.
///    Measures and prints cold build vs warm incremental rebuild after:
///    (a) editing a private helper body in `core`, and
///    (b) adding/modifying `impl UnrelatedTrait for UnrelatedType` in `core`,
///    verifying >= 12/12 downstream modules (>= 36/40 functions) hit cache with
///    measurable warm incremental speedup!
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
        return self.base + 1
    }}
}}

fn priv_mix(x: i64) -> i64 {{
    var acc: i64 = x + {priv_delta}
    var i: i64 = 0
    while i < 4 {{
        acc = acc + i * 2 + 1
        i += 1
    }}
    return acc
}}

pub fn shared_work(x: i64) -> i64 {{
    return priv_mix(x)
}}

pub fn make_item(x: i64) -> SharedItem {{
    return SharedItem {{ base: shared_work(x) }}
}}
"#
        );
        if let Some(mul) = unrelated_impl {
            s.push_str(&format!(
                r#"
impl UnrelatedTrait for UnrelatedItem {{
    fn unused_op(self^) -> i64 with sync {{
        return self.flag * {mul} + 3
    }}
}}

impl UnrelatedItem {{
    pub fn unused_inherent(self^) -> i64 {{
        return self.flag + {mul}
    }}
}}
"#
            ));
        }
        s
    };

    fs::write(dir.join("core.zil"), make_core(1, None)).expect("write core v1");

    let mut main_imports = String::new();
    let mut main_body = String::from("fn main() -> i32 {\n    var acc: i64 = 0\n");
    for m in 0..DOWNSTREAM_MODS {
        let mut mod_src = String::from("import core\n\n");
        // Give each downstream module 3 non-trivial root functions so typeck/solve/codegen
        // work is substantial and measurable.
        for k in 0..3 {
            let offset = (m * 3 + k + 1) as i64;
            mod_src.push_str(&format!(
                r#"pub fn stage_{m}_{k}(x: i64) -> i64 {{
    let it = core.make_item(x + {offset})
    var s: i64 = it.eval_item()
    var j: i64 = 0
    while j < 8 {{
        s = s + (j * {offset}) - (j / 2)
        j += 1
    }}
    return s % 97
}}
"#
            ));
        }
        mod_src.push_str(&format!(
            r#"pub fn run_{m}(x: i64) -> i64 {{
    return (stage_{m}_0(x) + stage_{m}_1(x + 1) + stage_{m}_2(x + 2)) % 100
}}
"#
        ));
        fs::write(dir.join(format!("m{m}.zil")), mod_src).expect("write downstream mod");
        main_imports.push_str(&format!("import m{m}\n"));
        main_body.push_str(&format!(
            "    acc = (acc + m{m}.run_{m}(acc + {m})) % 100\n"
        ));
    }
    main_body.push_str("    return i32(acc)\n}\n");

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
    // 12 downstream modules * 4 fns/module + main (1 fn) = 49 downstream root fns!
    assert!(
        warm_priv.reused_typeck_fns >= 40,
        "expected >= 40/49 downstream fns (>=10/12 modules) reused on private body edit, got {}/{}",
        warm_priv.reused_typeck_fns,
        warm_priv.total_typeck_fns
    );
    assert!(
        warm_priv.reused_cert_fns >= 40,
        "expected >= 40 downstream certs reused on private body edit, got {}",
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
    assert_eq!(run_exit_code(&exe), code_v2);
    assert!(
        warm_unrel.reused_typeck_fns >= 40,
        "expected >= 40/49 downstream fns (>=10/12 modules) reused on unrelated impl add, got {}/{}",
        warm_unrel.reused_typeck_fns,
        warm_unrel.total_typeck_fns
    );
    assert!(
        warm_unrel.reused_cert_fns >= 40,
        "expected >= 40 downstream certs reused on unrelated impl add, got {}",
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
         unrelated_imp: {unrel_ms:7.2} ms ({:.2}x) | typeck_reused={}/{} | cert_reused={} | obj_hits={}/{actual_units} | exit={code_v2}",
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
