//! Dual-backend native acceptance, ABI verification, safety-negative, and
//! Raw/Wire tamper tests for colorless suspending dynamic `dyn Trait` dispatch
//! (`spec/async.md §3.2, §10.1–§10.4`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_check::{CheckBudget, check_fidelity, check_module};
use zil_driver::{
    AsyncDeploymentPolicy, CodegenOptions, CompilationSession, CompileOptions, NativeBackend,
    Optimization, Stage,
};
use zil_ir::body::{
    Callee, FnId, Instruction, InstructionKind, Local, Place, Rvalue, StateContractClause,
    Terminator, TyKind, decode_module, encode_module,
};
use zil_solve::{Budget, solve_module};
use zil_typeck::{
    EffectiveModuleSignature, EffectiveSigBreak, ModuleInput, check_effective_sig_compat,
    extract_effective_signature, module_export_signature_fp,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-dyn-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

fn run_dual_native_and_ir(dir: &Path, label: &str, src: &str, expected_exit: i32) -> String {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    // Verify LLVM-API structured IR builder on single-unit LLVM IR.
    let mut ir_session = CompilationSession::new();
    let ir_report = ir_session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(dir.join(format!("{label}_ir{}", std::env::consts::EXE_SUFFIX))),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        ir_report.status,
        ResultCategory::Success,
        "{label} Build/IR failed: {:?}",
        ir_report.diagnostics
    );
    let ll_path = ir_report.artifacts.get("llvm").expect("llvm artifact path");
    let ir = std::fs::read_to_string(ll_path).expect("read llvm ir");
    let triple = zil_base::TargetProfile::host_llvm().triple;
    zil_backend_llvm::build_structured_module(&ir, &triple, "test-fp-0")
        .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 2, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "{label} ({cfg_label}) failed to build: {:?}",
            report.diagnostics
        );
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("execute binary");
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "{label} ({cfg_label}) unexpected exit code {:?}\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    ir
}

fn assert_compile_rejected(dir: &Path, label: &str, src: &str, opts: CompileOptions) -> String {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write negative source");
    let mut session = CompilationSession::new();
    let report = session.compile_path(&entry, &opts);
    assert_ne!(
        report.status,
        ResultCategory::Success,
        "{label} unexpectedly succeeded"
    );
    format!("{:?}", report.diagnostics)
}

const RUNTIME_SWITCH_AND_OWNED_DYN_SRC: &str = r#"
import std.task;
import std.collections;

enum CalcErr {
    Negative,
}

trait Compute {
    fn compute(self: Self^, x: i64) -> i64;
    fn accumulate(self: Self~, delta: i64) -> i64!CalcErr;
    fn tag(self: Self^) -> i64 with sync;
}

struct SyncCalc {
    total: i64,
}

impl Compute for SyncCalc {
    fn compute(self: Self^, x: i64) -> i64 {
        return self.total + x;
    }
    fn accumulate(self: Self~, delta: i64) -> i64!CalcErr {
        if delta < 0i64 {
            return .err(CalcErr.Negative());
        }
        self.total = self.total + delta;
        return .ok(self.total);
    }
    fn tag(self: Self^) -> i64 with sync {
        return 1i64;
    }
}

struct AsyncCalc {
    total: i64,
    wait_ms: u64,
}

impl Compute for AsyncCalc {
    fn compute(self: Self^, x: i64) -> i64 {
        yield_now();
        return self.total + x * 2i64;
    }
    fn accumulate(self: Self~, delta: i64) -> i64!CalcErr {
        let sig = task.Signal.new();
        let w = go {
            task.sleep_ms(self.wait_ms);
            sig.fire();
        };
        sig.wait();
        w.wait();
        if delta < 0i64 {
            return .err(CalcErr.Negative());
        }
        self.total = self.total + delta * 10i64;
        return .ok(self.total);
    }
    fn tag(self: Self^) -> i64 with sync {
        return 2i64;
    }
}

fn make_compute(kind: i64, init: i64) -> Box<dyn Compute>!DynCreateError {
    if kind == 0i64 {
        return box_new.<dyn Compute>(SyncCalc { total: init });
    }
    return box_new.<dyn Compute>(AsyncCalc { total: init, wait_ms: 1u64 });
}

fn dispatch_shared(w: Box<dyn Compute>^, x: i64) -> i64 {
    return w.compute(x);
}

fn dispatch_mut(w: Box<dyn Compute>~, d: i64) -> i64!CalcErr {
    return w.accumulate(d);
}

fn dispatch_sync_tag(w: Box<dyn Compute>^) -> i64 with sync {
    return sync { w.tag() };
}

struct CounterCtx<@c> {
    drops: AtomicI64^c,
}

trait Consumer {
    fn finish(self) -> i64;
}

struct SyncCons<@c> {
    drops: AtomicI64^c,
    val: i64,
}

impl<@c> Drop for SyncCons<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1i64, MemoryOrder.AcqRel);
    }
}

impl<@c> Consumer for SyncCons<@c> {
    fn finish(self) -> i64 {
        return self.val;
    }
}

struct AsyncCons<@c> {
    drops: AtomicI64^c,
    val: i64,
}

impl<@c> Drop for AsyncCons<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1i64, MemoryOrder.AcqRel);
    }
}

impl<@c> Consumer for AsyncCons<@c> {
    fn finish(self) -> i64 {
        yield_now();
        task.sleep_ms(1u64);
        return self.val + 100i64;
    }
}

fn run_consumer<@c>(c: Box<dyn Consumer, CounterCtx<@c>>) -> i64 {
    return c.finish();
}

fn run() -> i64!DynCreateError {
    // 1. Runtime switching over heterogeneous Vec<Box<dyn Compute>> (borrowed shared + sync_only).
    var items: Vec<Box<dyn Compute>> = Vec.new();
    let _ = items.reserve(4i64);
    let _ = items.try_push(make_compute(0i64, 10i64)!);
    let _ = items.try_push(make_compute(1i64, 10i64)!);

    var sum = 0i64;
    var i: i64 = 0i64;
    while i < items.len() {
        let b = items[i]^;
        sum = sum + dispatch_shared(b, 3i64) + dispatch_sync_tag(b);
        i = i + 1i64;
    }
    // SyncCalc: (10 + 3) + 1 = 14; AsyncCalc: (10 + 6) + 2 = 18 => sum = 32
    if sum != 32i64 {
        return .ok(10i64);
    }

    // 2. Mutable receiver across real suspension + error return.
    var sc = make_compute(0i64, 5i64)!;
    var ac = make_compute(1i64, 5i64)!;
    let r1 = dispatch_mut(sc~, 4i64);
    let r2 = dispatch_mut(ac~, 4i64);
    let r3 = dispatch_mut(ac~, -1i64);
    var mut_ok = -1i64;
    r1 match {
        .ok(v) => { mut_ok = v; }
        .err(_) => {}
    };
    var mut_async_ok = -1i64;
    r2 match {
        .ok(v) => { mut_async_ok = v; }
        .err(_) => {}
    };
    var mut_async_err = 0i64;
    r3 match {
        .ok(_) => {}
        .err(_) => { mut_async_err = 1i64; }
    };
    if mut_ok != 9i64 || mut_async_ok != 45i64 || mut_async_err != 1i64 {
        return .ok(11i64);
    }

    // 3. Owned by-value `self` consuming `Box<dyn Consumer, CounterCtx<@c>>`
    // (both sync & suspending), verifying concrete payload is dropped EXACTLY ONCE each.
    let drops = AtomicI64.new(0i64);
    let c1 = box_new.<dyn Consumer, CounterCtx<@_>>(SyncCons { drops: drops^, val: 7i64 })!;
    let c2 = box_new.<dyn Consumer, CounterCtx<@_>>(AsyncCons { drops: drops^, val: 8i64 })!;
    let v1 = run_consumer(c1);
    let v2 = run_consumer(c2);
    let d_cnt = atomic_load_ordered(drops^, MemoryOrder.Acquire);
    if v1 != 7i64 || v2 != 108i64 || d_cnt != 2i64 {
        return .ok(13i64);
    }

    // 4. Repeated 200-call loop proving per-call child frames are freed immediately
    // (no unbounded accumulation in object scope).
    var k: i64 = 0i64;
    var acc: i64 = 0i64;
    while k < 200i64 {
        if (k & 1i64) == 0i64 {
            acc = acc + dispatch_shared(sc^, 1i64);
        } else {
            acc = acc + dispatch_shared(ac^, 1i64);
        }
        k = k + 1i64;
    }
    // 100 * (9 + 1) + 100 * (45 + 2) = 1000 + 4700 = 5700
    if acc != 5700i64 {
        return .ok(14i64);
    }
    return .ok(0i64);
}

fn main() -> i32 {
    run() match {
        .ok(code) => { return i32(code); }
        .err(_) => { return 99; }
    };
}
"#;

#[test]
fn runtime_switch_sync_and_suspending_borrowed_mut_owned_and_error_native() {
    let dir = temp_dir("runtime-switch");
    let ir = run_dual_native_and_ir(&dir, "runtime_switch", RUNTIME_SWITCH_AND_OWNED_DYN_SRC, 0);

    // Anti-devirtualization proof: `dispatch_shared` must emit indirect vtable calls
    // (`load ptr, ptr` + `call i32 %`), never direct calls to SyncCalc or AsyncCalc!
    let fn_start = ir
        .find("@__zil_frame_poll___zil_fn_dispatch_shared(")
        .expect("dispatch_shared must use stackless resumable poll ABI");
    let fn_body = &ir[fn_start..];
    let fn_end = fn_body.find("\n}\n").expect("end of dispatch_shared");
    let dispatch_ir = &fn_body[..fn_end];
    assert!(
        dispatch_ir.contains("call i32 %"),
        "dispatch_shared must perform indirect vtable start/poll call, got:\n{dispatch_ir}"
    );
    assert!(
        !dispatch_ir.contains("SyncCalc") && !dispatch_ir.contains("AsyncCalc"),
        "dispatch_shared must NOT devirtualize to concrete SyncCalc/AsyncCalc:\n{dispatch_ir}"
    );

    // Mixed `with sync` slot `dispatch_sync_tag` must remain a direct zero-frame function!
    assert!(
        ir.contains("define i64 @__zil_fn_dispatch_sync_tag(")
            || ir.contains("define internal i64 @__zil_fn_dispatch_sync_tag("),
        "dispatch_sync_tag calling `with sync` dyn slot must keep direct ABI"
    );
    assert!(
        !ir.contains("@__zil_frame_poll___zil_fn_dispatch_sync_tag"),
        "dispatch_sync_tag must NOT generate a stackless frame"
    );
}

const NESTED_AND_CANCEL_QUIESCENCE_SRC: &str = r#"
import std.task;

struct Guard<@c> {
    drops: AtomicI64^c,
}

impl<@c> Drop for Guard<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1i64, MemoryOrder.AcqRel);
    }
}

struct BorrowCtx<@c> {
    sig: task.Signal^c,
    drops: AtomicI64^c,
    touched: AtomicI64^c,
}

trait Inner {
    fn wait_and_add(self: Self~, x: i64) -> i64;
}

struct BlockingInner<@c> {
    sig: task.Signal^c,
    guard_drops: AtomicI64^c,
    touched: AtomicI64^c,
}

impl<@c> Inner for BlockingInner<@c> {
    fn wait_and_add(self: Self~, x: i64) -> i64 {
        let _g = Guard { drops: self.guard_drops };
        let _ = atomic_fetch_add_ordered(self.touched, 1i64, MemoryOrder.AcqRel);
        self.sig.wait();
        return x + 10i64;
    }
}

struct FastInner {
    bias: i64,
}

impl Inner for FastInner {
    fn wait_and_add(self: Self~, x: i64) -> i64 {
        yield_now();
        return x + self.bias;
    }
}

trait Outer {
    fn run_step(self: Self~, x: i64) -> i64;
}

struct NestOuter {
    inner: Box<dyn Inner>,
}

impl Outer for NestOuter {
    fn run_step(self: Self~, x: i64) -> i64 {
        // Nested dyn call inside another dyn impl + suspending callback chain.
        return self.inner.wait_and_add(x);
    }
}

fn invoke_with_cb<F: Fn~(i64) -> i64>(o: Box<dyn Outer>~, x: i64, cb: F~) -> i64 {
    let a = o.run_step(x);
    return cb(a);
}

fn call_borrowed_inner<@c>(inner: Box<dyn Inner, BorrowCtx<@c>>~, x: i64) -> i64 {
    return inner.wait_and_add(x);
}

trait CancelConsumer {
    fn consume_wait(self) -> i64;
}

struct OwnedWaiter<@c> {
    sig: task.Signal^c,
    drops: AtomicI64^c,
}

impl<@c> Drop for OwnedWaiter<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1i64, MemoryOrder.AcqRel);
    }
}

impl<@c> CancelConsumer for OwnedWaiter<@c> {
    fn consume_wait(self) -> i64 {
        self.sig.wait();
        return 77i64;
    }
}

fn run_owned_cancel<@c>(c: Box<dyn CancelConsumer, BorrowCtx<@c>>) -> i64 {
    return c.consume_wait();
}

fn run() -> i64!DynCreateError {
    // 1. Nested dyn -> dyn -> suspending FnMut callback.
    let inner_box = box_new.<dyn Inner>(FastInner { bias: 3i64 })!;
    var outer_box = box_new.<dyn Outer>(NestOuter { inner: inner_box })!;
    var cb_calls = 0i64;
    var cb = (v: i64) => {
        yield_now();
        cb_calls = cb_calls + 1i64;
        return v * 4i64;
    };
    let res = invoke_with_cb(outer_box~, 5i64, cb~);
    if res != 32i64 || cb_calls != 1i64 {
        return .ok(20i64);
    }

    // 2. Select cancellation of a suspended borrowed-context dyn call:
    // loser dyn child frame must cancel to quiescence, run local Drop EXACTLY ONCE,
    // and release exclusive borrow on `bi` before `select` exits.
    let never_sig = task.Signal.new();
    let guard_drops = AtomicI64.new(0i64);
    let touched = AtomicI64.new(0i64);
    var bi = box_new.<dyn Inner, BorrowCtx<@_>>(BlockingInner {
        sig: never_sig^,
        guard_drops: guard_drops^,
        touched: touched^,
    })!;
    let winner = select {
        v = call_borrowed_inner(bi~, 5i64) => v,
        _ = task.sleep_ms(8u64) => -1i64,
    };
    // After select quiescence, `bi` is safely accessible and Drop ran exactly once.
    if winner != -1i64 || atomic_load_ordered(touched^, MemoryOrder.Acquire) != 1i64 {
        return .ok(21i64);
    }
    if atomic_load_ordered(guard_drops^, MemoryOrder.Acquire) != 1i64 {
        return .ok(22i64);
    }

    // 3. Task.cancel() on a spawned task blocked inside a by-value `Box<dyn CancelConsumer>`:
    // concrete payload must be dropped EXACTLY ONCE on cancel quiescence.
    let owned_drops = AtomicI64.new(0i64);
    let waiter = box_new.<dyn CancelConsumer, BorrowCtx<@_>>(OwnedWaiter {
        sig: never_sig^,
        drops: owned_drops^,
    })!;
    let t = go run_owned_cancel(waiter);
    task.sleep_ms(6u64);
    let cancelled = t.cancel();
    var is_none = false;
    cancelled match {
        Option.Some(_) => { is_none = false; }
        Option.None() => { is_none = true; }
    };
    let od = atomic_load_ordered(owned_drops^, MemoryOrder.Acquire);
    if !is_none || od != 1i64 {
        return .ok(23i64);
    }
    return .ok(0i64);
}

fn main() -> i32 {
    run() match {
        .ok(code) => { return i32(code); }
        .err(_) => { return 99; }
    };
}
"#;

#[test]
fn nested_dyn_callbacks_cancel_quiescence_and_single_cleanup_native() {
    let dir = temp_dir("nested-cancel");
    let _ir = run_dual_native_and_ir(&dir, "nested_cancel", NESTED_AND_CANCEL_QUIESCENCE_SRC, 0);
}

#[test]
fn cross_package_dyn_trait_dispatch_and_effective_sig_native() {
    let dir = temp_dir("cross-pkg");
    let iface_src = r#"
pub trait Job {
    fn run(self: Self~) -> i64;
    fn id(self: Self^) -> i64 with sync;
}

pub fn execute_job(j: Box<dyn Job>~) -> i64 {
    return j.run();
}

pub fn job_id(j: Box<dyn Job>^) -> i64 with sync {
    return sync { j.id() };
}
"#;
    let main_src = r#"
import iface;
import std.task;

struct LocalSync { n: i64, }
impl iface.Job for LocalSync {
    fn run(self: Self~) -> i64 {
        self.n = self.n + 1i64;
        return self.n;
    }
    fn id(self: Self^) -> i64 with sync {
        return 10i64;
    }
}

struct LocalAsync { n: i64, }
impl iface.Job for LocalAsync {
    fn run(self: Self~) -> i64 {
        task.sleep_ms(1u64);
        self.n = self.n + 2i64;
        return self.n;
    }
    fn id(self: Self^) -> i64 with sync {
        return 20i64;
    }
}

fn run_all() -> i64!DynCreateError {
    var a = box_new.<dyn iface.Job>(LocalSync { n: 5i64 })!;
    var b = box_new.<dyn iface.Job>(LocalAsync { n: 5i64 })!;
    let r1 = iface.execute_job(a~);
    let r2 = iface.execute_job(b~);
    let ids = iface.job_id(a^) + iface.job_id(b^);
    if r1 == 6i64 && r2 == 7i64 && ids == 30i64 {
        return .ok(0i64);
    }
    return .ok(1i64);
}

fn main() -> i32 {
    run_all() match {
        .ok(code) => { return i32(code); }
        .err(_) => { return 99; }
    };
}
"#;
    std::fs::write(dir.join("iface.zil"), iface_src).expect("write iface.zil");
    let main_path = dir.join("main.zil");
    std::fs::write(&main_path, main_src).expect("write main.zil");

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "cross_pkg_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &main_path,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 2, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "cross_pkg ({cfg_label}) failed: {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe).status().expect("run cross_pkg");
        assert_eq!(status.code(), Some(0), "cross_pkg ({cfg_label}) failed");
    }

    // Effective signature compatibility + incremental export fingerprint check:
    // toggling `with sync` on a trait method must break compatibility AND change fingerprint.
    let extract = |src: &str| -> EffectiveModuleSignature {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), "iface", src);
        let parsed = zil_syntax::parse(&unit);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let mods = [ModuleInput {
            path: "iface".to_string(),
            ast: &parsed.module,
            resolved_imports: None,
        }];
        extract_effective_signature(&mods, 0, src).expect("extract_effective_signature")
    };
    let v_sync = r#"
pub trait Worker {
    fn step(self: Self^) -> i64 with sync;
}
pub fn run_w(w: Box<dyn Worker>^) -> i64 { return w.step(); }
"#;
    let v_async = r#"
pub trait Worker {
    fn step(self: Self^) -> i64;
}
pub fn run_w(w: Box<dyn Worker>^) -> i64 { return w.step(); }
"#;
    let sig_sync = extract(v_sync);
    let sig_async = extract(v_async);
    assert_ne!(
        sig_sync.fingerprint(),
        sig_async.fingerprint(),
        "effective signature fingerprint must change when trait `with sync` changes"
    );
    assert!(
        !sig_sync.functions["run_w"].may_suspend,
        "run_w calling `with sync` dyn slot should not be marked may_suspend"
    );
    assert!(
        sig_async.functions["run_w"].may_suspend,
        "run_w calling default dyn slot must be marked may_suspend"
    );
    let breaks_removed = check_effective_sig_compat(&sig_sync, &sig_async);
    assert!(
        breaks_removed.iter().any(
            |b| matches!(b, EffectiveSigBreak::GainedMaySuspend { item } if item == "Worker.step")
        ),
        "removing `with sync` on trait method must report GainedMaySuspend: {breaks_removed:?}"
    );
    let breaks_added = check_effective_sig_compat(&sig_async, &sig_sync);
    assert!(
        breaks_added
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::ExpandedContract { item, .. } if item == "Worker.step")),
        "adding `with sync` on trait method must report ExpandedContract: {breaks_added:?}"
    );

    // Incremental module export fingerprint must also change when `with sync` is toggled.
    let u_sync = SourceUnit::new(FileId(0), ModuleId(0), "iface", v_sync);
    let u_async = SourceUnit::new(FileId(0), ModuleId(0), "iface", v_async);
    let ast_sync = zil_syntax::parse(&u_sync).module;
    let ast_async = zil_syntax::parse(&u_async).module;
    assert_ne!(
        module_export_signature_fp("iface", &ast_sync, v_sync),
        module_export_signature_fp("iface", &ast_async, v_async),
        "incremental export signature fingerprint must change when trait `with sync` is toggled"
    );
}

#[test]
fn with_sync_dyn_trait_zero_overhead_and_win64_ir_preflight() {
    let dir = temp_dir("sync-zero-cost-win64");
    let sync_only_src = r#"
trait FastOp {
    fn apply(self: Self^, x: i64) -> i64 with sync;
}

struct Add { k: i64, }
impl FastOp for Add {
    fn apply(self: Self^, x: i64) -> i64 with sync { return x + self.k; }
}

struct Mul { k: i64, }
impl FastOp for Mul {
    fn apply(self: Self^, x: i64) -> i64 with sync { return x * self.k; }
}

fn call_fast(op: Box<dyn FastOp>^, x: i64) -> i64 with sync {
    return sync { op.apply(x) };
}

fn run() -> i64!DynCreateError {
    let a = box_new.<dyn FastOp>(Add { k: 5i64 })!;
    let m = box_new.<dyn FastOp>(Mul { k: 3i64 })!;
    let r = call_fast(a^, 4i64) + call_fast(m^, 4i64);
    if r == 21i64 { return .ok(0i64); }
    return .ok(1i64);
}

fn main() -> i32 {
    run() match {
        .ok(c) => { return i32(c); }
        .err(_) => { return 99; }
    };
}
"#;
    let ir = run_dual_native_and_ir(&dir, "sync_fast_op", sync_only_src, 0);
    assert!(
        ir.contains("__zil_dyn_slot_"),
        "with sync dyn trait must emit 1-entry direct vtable thunk"
    );
    assert!(
        !ir.contains("@__zil_frame_")
            && !ir.contains("@__zil_async_block_on")
            && !ir.contains("__zil_dyn_start_"),
        "pure `with sync` dyn trait program must have ZERO frame/executor/resumable-thunk overhead"
    );

    // Win64 IR preflight for mixed sync + resumable dyn trait (via emit_verified_body_for_target + structured builder).
    let win_src = r#"
trait MixedOp {
    fn work(self: Self~, x: i64) -> i64;
    fn tag(self: Self^) -> i64 with sync;
}
struct SyncW { n: i64, }
impl MixedOp for SyncW {
    fn work(self: Self~, x: i64) -> i64 { self.n = self.n + x; return self.n; }
    fn tag(self: Self^) -> i64 with sync { return 1i64; }
}
struct AsyncW { n: i64, }
impl MixedOp for AsyncW {
    fn work(self: Self~, x: i64) -> i64 { yield_now(); self.n = self.n + x; return self.n; }
    fn tag(self: Self^) -> i64 with sync { return 2i64; }
}
fn run_w(w: Box<dyn MixedOp>~, x: i64) -> i64 { return w.work(x); }
fn run_t(w: Box<dyn MixedOp>^) -> i64 with sync { return sync { w.tag() }; }
fn run() -> i64!DynCreateError {
    var a = box_new.<dyn MixedOp>(SyncW { n: 1i64 })!;
    var b = box_new.<dyn MixedOp>(AsyncW { n: 2i64 })!;
    return .ok(run_w(a~, 3i64) + run_w(b~, 4i64) + run_t(a^) + run_t(b^));
}
fn main() -> i32 {
    run() match {
        .ok(v) => { return i32(v); }
        .err(_) => { return 99; }
    };
}
"#;
    let lowered = zil_typeck::lower_source("win64_dyn_async.zil", win_src).expect("win64 lowers");
    let cert = solve_module(&lowered.module, Budget { steps: 300_000 }).expect("win64 solves");
    let verified =
        check_module(lowered.module, &cert, CheckBudget { steps: 300_000 }).expect("win64 checks");
    let win_triple = zil_base::TargetProfile::windows_x64_llvm().triple;
    let win_ir = zil_backend_llvm::emit_verified_body_for_target(&verified, true, &win_triple)
        .expect("emit win64 IR");
    zil_backend_llvm::build_structured_module(&win_ir, &win_triple, "win64-dyn-async-fp")
        .unwrap_or_else(|e| panic!("win64 build_structured_module failed: {e:?}"));
    assert!(
        win_ir.contains("__zil_dyn_start_") && win_ir.contains("__zil_dyn_slot_"),
        "Win64 IR must contain both resumable and direct dyn vtable thunks"
    );
}

#[test]
fn negative_async_dyn_safety_rejections() {
    let dir = temp_dir("negatives");

    // 1. Calling non-`with sync` dyn slot inside `sync { ... }` must be rejected.
    let err = assert_compile_rejected(
        &dir,
        "neg_dyn_in_sync_block",
        r#"
trait Op { fn run(self: Self^) -> i64; }
struct S {}
impl Op for S { fn run(self: Self^) -> i64 { return 1i64; } }
fn f(o: Box<dyn Op>^) -> i64 { return sync { o.run() }; }
fn main() -> i32 {
    box_new.<dyn Op>(S {}) match {
        .ok(b) => { return i32(f(b^)); }
        .err(_) => { return 1; }
    };
}
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("sync") || err.contains("suspend"),
        "expected sync/suspend rejection, got: {err}"
    );

    // 2. Calling non-`with sync` dyn slot inside `with sync` function must be rejected.
    let err = assert_compile_rejected(
        &dir,
        "neg_dyn_in_with_sync_fn",
        r#"
trait Op { fn run(self: Self^) -> i64; }
struct S {}
impl Op for S { fn run(self: Self^) -> i64 { return 1i64; } }
fn f(o: Box<dyn Op>^) -> i64 with sync { return o.run(); }
fn main() -> i32 {
    box_new.<dyn Op>(S {}) match {
        .ok(b) => { return i32(f(b^)); }
        .err(_) => { return 1; }
    };
}
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("sync") || err.contains("suspend"),
        "expected with sync rejection, got: {err}"
    );

    // 3. Calling non-`with sync` dyn slot inside `defer` must be rejected.
    let err = assert_compile_rejected(
        &dir,
        "neg_dyn_in_defer",
        r#"
trait Op { fn run(self: Self^) -> i64; }
struct S {}
impl Op for S { fn run(self: Self^) -> i64 { return 1i64; } }
fn f(o: Box<dyn Op>^) -> i64 {
    defer { let _ = o.run(); }
    return 0i64;
}
fn main() -> i32 {
    box_new.<dyn Op>(S {}) match {
        .ok(b) => { return i32(f(b^)); }
        .err(_) => { return 1; }
    };
}
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("defer") || err.contains("suspend"),
        "expected defer rejection, got: {err}"
    );

    // 4. Calling non-`with sync` dyn slot inside `Drop` must be rejected.
    let err = assert_compile_rejected(
        &dir,
        "neg_dyn_in_drop",
        r#"
trait Op { fn run(self: Self^) -> i64; }
struct S {}
impl Op for S { fn run(self: Self^) -> i64 { return 1i64; } }
struct Holder { op: Box<dyn Op>, }
impl Drop for Holder {
    fn drop(self~) { let _ = self.op.run(); }
}
fn main() -> i32 {
    box_new.<dyn Op>(S {}) match {
        .ok(b) => { let _h = Holder { op: b }; return 0; }
        .err(_) => { return 1; }
    };
}
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("Drop") || err.contains("suspend") || err.contains("sync"),
        "expected Drop rejection, got: {err}"
    );

    // 5. Suspending concrete impl for a `with sync` trait slot must be rejected.
    let err = assert_compile_rejected(
        &dir,
        "neg_susp_impl_for_sync_slot",
        r#"
trait Op { fn run(self: Self^) -> i64 with sync; }
struct S {}
impl Op for S {
    fn run(self: Self^) -> i64 {
        yield_now();
        return 1i64;
    }
}
fn main() -> i32 { let s = S {}; return i32(s.run()); }
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("sync") || err.contains("suspend"),
        "expected sync trait impl rejection, got: {err}"
    );

    // 6. Converting a suspending function to a direct `fn(...) -> R` pointer must be rejected.
    let err = assert_compile_rejected(
        &dir,
        "neg_susp_fn_to_fn_ptr",
        r#"
fn susp(x: i64) -> i64 {
    yield_now();
    return x + 1i64;
}
fn call_fp(f: fn(i64) -> i64, x: i64) -> i64 { return f(x); }
fn main() -> i32 { return i32(call_fp(susp, 1i64)); }
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("function pointer") || err.contains("suspend") || err.contains("FnPtr"),
        "expected suspending FnPtr conversion rejection, got: {err}"
    );

    // 7. Holding SyncOnly guard (mutex_lock) across non-`with sync` dyn call must be rejected.
    let err = assert_compile_rejected(
        &dir,
        "neg_sync_only_across_dyn_call",
        r#"
trait Op { fn run(self: Self^) -> i64; }
struct S {}
impl Op for S { fn run(self: Self^) -> i64 { return 1i64; } }
fn f(o: Box<dyn Op>^) -> i64 {
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            let v = o.run();
            let cur = mutex_value(g~).*;
            mutex_unlock(g);
            return cur + v;
        }
        .err(_) => { return 0i64; }
    };
}
fn main() -> i32 {
    box_new.<dyn Op>(S {}) match {
        .ok(b) => { return i32(f(b^)); }
        .err(_) => { return 1; }
    };
}
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("SyncOnly") || err.contains("suspend"),
        "expected SyncOnly-across-dyn rejection, got: {err}"
    );

    // 7b. Positive control: holding SyncOnly guard across a `with sync` dyn call IS accepted!
    let _ = run_dual_native_and_ir(
        &dir,
        "pos_sync_only_across_with_sync_dyn",
        r#"
trait SyncOp { fn run(self: Self^) -> i64 with sync; }
struct S {}
impl SyncOp for S { fn run(self: Self^) -> i64 with sync { return 41i64; } }
fn f(o: Box<dyn SyncOp>^) -> i64 {
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            let v = o.run();
            let cur = mutex_value(g~).*;
            mutex_unlock(g);
            return cur + v;
        }
        .err(_) => { return 0i64; }
    };
}
fn main() -> i32 {
    box_new.<dyn SyncOp>(S {}) match {
        .ok(b) => {
            if f(b^) == 42i64 { return 0; }
            return 1;
        }
        .err(_) => { return 2; }
    };
}
"#,
        0,
    );

    // 8. Replacing/mutating receiver while dyn call is suspended (select overlapping `&mut` receiver).
    let err = assert_compile_rejected(
        &dir,
        "neg_replace_receiver_while_suspended",
        r#"
trait Op { fn step(self: Self~) -> i64; }
struct S { v: i64 }
impl Op for S {
    fn step(self: Self~) -> i64 {
        yield_now()
        self.v = self.v + 1i64
        return self.v
    }
}
fn call_op(o: Box<dyn Op>~) -> i64 { return o.step(); }
fn run() -> i64!DynCreateError {
    var b = box_new.<dyn Op>(S { v: 0i64 })!;
    let r = select {
        a = call_op(b~) => a,
        c = {
            let nb = box_new.<dyn Op>(S { v: 99i64 })!;
            b = nb;
            yield_now();
            1i64
        } => c,
    };
    return .ok(r);
}
fn main() -> i32 {
    match run() {
        .ok(v) => { return i32(v) }
        .err(_) => { return 1 }
    }
}
"#,
        CompileOptions::default(),
    );
    assert!(
        err.contains("borrow")
            || err.contains("alias")
            || err.contains("exclusive")
            || err.contains("conflict")
            || err.contains("Live")
            || err.contains("E-"),
        "expected receiver mutation conflict rejection, got: {err}"
    );

    // 9. `--no-heap` and `--fallible-capacity` must reject resumable dyn dispatch (no silent heap fallback).
    let dyn_no_heap_src = r#"
trait Op { fn run(self: Self^) -> i64; }
struct S {}
impl Op for S { fn run(self: Self^) -> i64 { return 1i64; } }
fn call_op(o: Box<dyn Op>^) -> i64 { return o.run(); }
fn main() -> i32 {
    box_new.<dyn Op>(S {}) match {
        .ok(b) => { return i32(call_op(b^)); }
        .err(_) => { return 1; }
    };
}
"#;
    let err_no_heap = assert_compile_rejected(
        &dir,
        "neg_dyn_no_heap",
        dyn_no_heap_src,
        CompileOptions {
            async_policy: AsyncDeploymentPolicy {
                no_heap: true,
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert!(
        err_no_heap.contains("E-ASYNC-NO-HEAP")
            || err_no_heap.contains("no-heap")
            || err_no_heap.contains("dyn"),
        "expected E-ASYNC-NO-HEAP for resumable dyn under --no-heap, got: {err_no_heap}"
    );

    let err_cap = assert_compile_rejected(
        &dir,
        "neg_dyn_fallible_capacity",
        dyn_no_heap_src,
        CompileOptions {
            async_policy: AsyncDeploymentPolicy {
                fallible_capacity: true,
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert!(
        err_cap.contains("capacity") || err_cap.contains("unverified") || err_cap.contains("dyn"),
        "expected capacity/unverified rejection for resumable dyn under --fallible-capacity, got: {err_cap}"
    );
}

#[test]
fn raw_wire_tamper_dyn_sync_abi_and_fnref_rejected_by_zil_check() {
    // Honest source with a default (resumable) trait slot, a suspending impl, and a sync impl.
    let src = r#"
trait Op {
    fn run(self: Self^) -> i64;
}

struct SyncS { v: i64, }
impl Op for SyncS {
    fn run(self: Self^) -> i64 { return self.v; }
}

struct SuspS { v: i64, }
impl Op for SuspS {
    fn run(self: Self^) -> i64 {
        yield_now();
        return self.v + 1i64;
    }
}

fn plain_sync(x: i64) -> i64 { return x; }

fn call_op(o: Box<dyn Op>^) -> i64 { return o.run(); }

fn run() -> i64!DynCreateError {
    let a = box_new.<dyn Op>(SyncS { v: 1i64 })!;
    let b = box_new.<dyn Op>(SuspS { v: 2i64 })!;
    let fp: fn(i64) -> i64 = plain_sync;
    let _ = fp(1i64);
    return .ok(call_op(a^) + call_op(b^));
}

fn main() -> i32 {
    run() match {
        .ok(v) => { return i32(v); }
        .err(_) => { return 99; }
    };
}
"#;
    let unit_a = SourceUnit::new(FileId(0), ModuleId(0), "tamper_dyn.zil", src);
    let ast = zil_syntax::parse(&unit_a).module;
    let lowered = zil_typeck::lower_source("tamper_dyn.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, Budget { steps: 1_000_000 }).expect("solves");
    let honest = decode_module(&encode_module(&lowered.module)).expect("decode honest");
    check_module(honest.clone(), &cert, CheckBudget { steps: 1_000_000 })
        .expect("honest module passes check_module");
    check_fidelity(&honest, &lowered.source_map, &[&ast]).expect("honest module passes fidelity");

    let op_dyn_id = honest.dyn_impls[0].dyn_id;

    // Attack A: Forge `DynSlotSig.sync_only = true` while SuspS::run suspends.
    // Independent `zil-check` must reject even without fidelity!
    let mut attack_a = honest.clone();
    attack_a.tys.get_dyn_mut(op_dyn_id).unwrap().slots[0].sync_only = true;
    let wire_a = decode_module(&encode_module(&attack_a)).expect("decode attack A");
    assert!(
        check_module(wire_a, &cert, CheckBudget { steps: 1_000_000 }).is_err(),
        "Attack A: forged sync_only=true on suspending DynSlotImpl must be rejected"
    );

    // Attack B: Even if ONLY sync impls existed, forging `sync_only=true` without
    // `StateContractClause::SyncOnly` on DynSlotImpl must be rejected by structural check.
    let sync_only_src = r#"
trait Op {
    fn run(self: Self^) -> i64;
}
struct SyncS { v: i64, }
impl Op for SyncS {
    fn run(self: Self^) -> i64 { return self.v; }
}
fn call_op(o: Box<dyn Op>^) -> i64 { return o.run(); }
fn main() -> i32 {
    box_new.<dyn Op>(SyncS { v: 1i64 }) match {
        .ok(b) => { return i32(call_op(b^)); }
        .err(_) => { return 99; }
    };
}
"#;
    let unit_b = SourceUnit::new(FileId(0), ModuleId(0), "tamper_sync_b.zil", sync_only_src);
    let ast_b = zil_syntax::parse(&unit_b).module;
    let low_b = zil_typeck::lower_source("tamper_sync_b.zil", sync_only_src).expect("lowers b");
    let cert_b = solve_module(&low_b.module, Budget { steps: 1_000_000 }).expect("solves b");
    let honest_b = decode_module(&encode_module(&low_b.module)).expect("decode honest b");
    let dyn_b = honest_b.dyn_impls[0].dyn_id;

    let mut attack_b = honest_b.clone();
    attack_b.tys.get_dyn_mut(dyn_b).unwrap().slots[0].sync_only = true;
    let wire_b = decode_module(&encode_module(&attack_b)).expect("decode attack B");
    assert!(
        check_module(wire_b, &cert_b, CheckBudget { steps: 1_000_000 }).is_err(),
        "Attack B: forged sync_only=true without SyncOnly contract on DynSlotImpl must be rejected"
    );

    // Attack C: Forge BOTH `sync_only = true` AND `StateContractClause::SyncOnly` on the sync impl,
    // mismatching the AST trait declaration (which omits `with sync`).
    // Independent `check_fidelity` after Wire roundtrip MUST reject!
    let mut attack_c = attack_b;
    let impl_fn_id = attack_c.dyn_impls[0].methods[0];
    attack_c.functions[impl_fn_id.index()]
        .sig
        .state_contracts
        .push(StateContractClause::SyncOnly);
    let wire_c = decode_module(&encode_module(&attack_c)).expect("decode attack C");
    assert!(
        check_fidelity(&wire_c, &low_b.source_map, &[&ast_b]).is_err(),
        "Attack C: forged sync_only=true diverging from AST trait must be rejected by fidelity"
    );

    // Attack D: Forge `Rvalue::FnRef` targeting a suspending function (incompatible direct FnPtr ABI).
    let mut attack_d = honest.clone();
    let susp_fn_id = attack_d
        .functions
        .iter()
        .enumerate()
        .find_map(|(i, f)| {
            f.body
                .blocks
                .iter()
                .any(|b| {
                    matches!(
                        b.terminator,
                        Terminator::Call {
                            callee: Callee::Intrinsic(zil_ir::body::IntrinsicOp::YieldNow),
                            ..
                        }
                    )
                })
                .then_some(FnId::from_index(i))
        })
        .expect("find suspending fn");
    let mut patched_fnref = false;
    for f in &mut attack_d.functions {
        for b in &mut f.body.blocks {
            for inst in &mut b.instructions {
                if let InstructionKind::Assign {
                    value: Rvalue::FnRef(target),
                    ..
                } = &mut inst.kind
                {
                    *target = susp_fn_id;
                    patched_fnref = true;
                }
            }
        }
    }
    assert!(patched_fnref, "expected Rvalue::FnRef in honest IR");
    let wire_d = decode_module(&encode_module(&attack_d)).expect("decode attack D");
    assert!(
        check_module(wire_d, &cert, CheckBudget { steps: 1_000_000 }).is_err(),
        "Attack D: forged Rvalue::FnRef pointing to suspending fn must be rejected by zil-check"
    );

    // Attack E: Forge premature drop of a Box<dyn Op> local BEFORE call_op(b^) completes.
    let mut attack_e = honest_b;
    let main_id = attack_e
        .functions
        .iter()
        .position(|f| f.name == "main")
        .expect("find main");
    let box_local = attack_e.functions[main_id]
        .body
        .locals
        .iter()
        .enumerate()
        .find_map(|(i, l)| {
            matches!(attack_e.tys.get(l.ty), Some(TyKind::BoxDyn { .. }))
                .then_some(Local::from_index(i))
        })
        .expect("find BoxDyn local");
    let first_span = attack_e.functions[main_id].body.blocks[0].terminator_span;
    attack_e.functions[main_id].body.blocks[0]
        .instructions
        .insert(
            0,
            Instruction {
                kind: InstructionKind::Drop {
                    place: Place::local(box_local),
                },
                span: first_span,
            },
        );
    let wire_e = decode_module(&encode_module(&attack_e)).expect("decode attack E");
    assert!(
        check_module(wire_e, &cert_b, CheckBudget { steps: 1_000_000 }).is_err(),
        "Attack E: premature Drop of Box<dyn> before dyn call must be rejected by zil-check"
    );
}

#[cfg(target_os = "linux")]
fn annotate_llvm_ir_for_sanitizer(ir: &str, attr: &str) -> String {
    let mut out = String::with_capacity(ir.len() + 8192);
    for line in ir.lines() {
        if line.starts_with("define ") && line.ends_with('{') {
            let prefix = &line[..line.len() - 1];
            out.push_str(prefix);
            out.push(' ');
            out.push_str(attr);
            out.push_str(" {\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn clang_supports_sanitizer(dir: &Path, flag: &str) -> bool {
    let probe_c = dir.join(format!(
        "san_probe_{}.c",
        flag.trim_start_matches('-').replace('=', "_")
    ));
    let probe_bin = dir.join(format!(
        "san_probe_{}",
        flag.trim_start_matches('-').replace('=', "_")
    ));
    std::fs::write(&probe_c, "int main(void) { return 0; }\n").expect("write probe c");
    let Ok(out) = Command::new("clang")
        .args([
            flag,
            probe_c.to_str().unwrap(),
            "-o",
            probe_bin.to_str().unwrap(),
        ])
        .output()
    else {
        return false;
    };
    out.status.success()
}

#[cfg(target_os = "linux")]
#[test]
fn linux_asan_lsan_and_tsan_resumable_dyn_dispatch() {
    let dir = temp_dir("sanitizers");
    let available: Vec<(&str, &str, &str, &str, &str)> = [
        (
            "sanitize_address",
            "-fsanitize=address",
            "asan",
            "ASAN_OPTIONS",
            "detect_leaks=1:halt_on_error=1",
        ),
        (
            "sanitize_thread",
            "-fsanitize=thread",
            "tsan",
            "TSAN_OPTIONS",
            "halt_on_error=1:second_deadlock_stack=1",
        ),
    ]
    .into_iter()
    .filter(|(_, flag, _, _, _)| clang_supports_sanitizer(&dir, flag))
    .collect();
    assert!(
        !available.is_empty(),
        "expected clang with ASAN or TSAN runtime on Linux test host"
    );

    let mut ran_count = 0usize;
    for (workload_name, src) in [
        ("runtime_switch", RUNTIME_SWITCH_AND_OWNED_DYN_SRC),
        ("nested_cancel", NESTED_AND_CANCEL_QUIESCENCE_SRC),
    ] {
        let entry = dir.join(format!("dyn_san_{workload_name}.zil"));
        std::fs::write(&entry, src).expect("write san src");
        let mut session = CompilationSession::new();
        let ir_rep = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: Optimization::O2,
                backend: NativeBackend::Clang,
                output: Some(dir.join(format!("dyn_san_{workload_name}"))),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            ir_rep.status,
            ResultCategory::Success,
            "sanitizer build failed for {workload_name}: {:?}",
            ir_rep.diagnostics
        );
        let ll_path = ir_rep.artifacts.get("llvm").expect("llvm artifact path");
        let ir = std::fs::read_to_string(ll_path).expect("read llvm ir");

        for &(ir_attr, flag, name, env_key, env_val) in &available {
            let patched = annotate_llvm_ir_for_sanitizer(&ir, ir_attr);
            let san_ll = dir.join(format!("dyn_san_{workload_name}_{name}.ll"));
            std::fs::write(&san_ll, patched).expect("write sanitized ll");
            let exe = dir.join(format!("dyn_san_{workload_name}_{name}"));
            let c_out = Command::new("clang")
                .args([
                    "-O1",
                    "-g",
                    flag,
                    "-Wno-override-module",
                    san_ll.to_str().unwrap(),
                    "-lpthread",
                    "-lm",
                    "-o",
                    exe.to_str().unwrap(),
                ])
                .output()
                .expect("invoke clang for sanitizer build");
            assert!(
                c_out.status.success(),
                "{workload_name}/{name} emitted IR failed to compile under {flag}:\n{}",
                String::from_utf8_lossy(&c_out.stderr),
            );
            let run = Command::new(&exe)
                .env(env_key, env_val)
                .output()
                .expect("run sanitizer binary");
            assert_eq!(
                run.status.code(),
                Some(0),
                "{workload_name}/{name} failed (code {:?})\nstdout: {}\nstderr: {}",
                run.status.code(),
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr),
            );
            ran_count += 1;
        }
    }
    assert!(
        ran_count > 0 && ran_count == available.len() * 2,
        "expected at least one sanitizer workload to compile and execute, ran {ran_count}"
    );
}
