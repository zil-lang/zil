//! Regression tests for P0 audit soundness fixes and `std.iter` unification:
//! 1. `ScopePtr` (`T@p`) region invariance (rejects covariant shortening, vs covariant `T^p`).
//! 2. Generic `for` consumers (`collect`, `fold_owned`, custom generics) and lazy adapter chains
//!    (`iter.map`, `iter.filter`, nested `Map<Filter<...>>`) auto-invoking upstream `close(self)`
//!    (both sync and suspending, plus single `Drop` on captured closure state).
//! 3. Module-qualified `dyn Trait` fidelity verification across same-named traits in distinct modules.
//! 4. AST-aware module suspend summary & transitive generic/callable forwarding in effective sigs.
//! 5. `--ram-budget` alone rejecting unverified resumable `dyn Trait` dispatch (`E-ASYNC-RAM-BUDGET`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    AsyncDeploymentPolicy, CodegenOptions, CompilationSession, CompileOptions, NativeBackend,
    Optimization, Stage,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zil_p0_audit_{tag}_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn compile_source(
    dir: &Path,
    name: &str,
    src: &str,
    opts: &CompileOptions,
) -> zil_driver::CompileReport {
    let entry = dir.join(format!("{name}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    session.compile_path(&entry, opts)
}

fn run_dual_native(dir: &Path, name: &str, src: &str, expected_exit: i32) {
    #[allow(unused_mut)]
    let mut backends = vec![("clang", NativeBackend::Clang)];
    #[cfg(feature = "llvm-api")]
    backends.push(("llvm_api", NativeBackend::LlvmApi));
    let opts = [("o0", Optimization::O0), ("o2", Optimization::O2)];
    for (bname, backend) in backends {
        for (oname, opt) in opts {
            let label = format!("{name}_{bname}_{oname}");
            let out_bin = dir.join(&label);
            let report = compile_source(
                dir,
                &label,
                src,
                &CompileOptions {
                    stop_after: Stage::Build,
                    optimization: opt,
                    backend,
                    output: Some(out_bin.clone()),
                    codegen: CodegenOptions { units: 1, jobs: 1 },
                    ..CompileOptions::default()
                },
            );
            assert_eq!(
                report.status,
                ResultCategory::Success,
                "{label} build failed: {:?}",
                report.diagnostics
            );
            let run = Command::new(&out_bin).output().expect("execute binary");
            assert_eq!(
                run.status.code(),
                Some(expected_exit),
                "{label} exited with {:?} (expected {expected_exit})\nstdout: {}\nstderr: {}",
                run.status.code(),
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr),
            );
        }
    }
}

fn expect_safe_reject(dir: &Path, name: &str, src: &str, expected_tokens: &[&str]) {
    let report = compile_source(
        dir,
        name,
        src,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "{name} expected SafeReject, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    let combined = report
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    assert!(
        expected_tokens
            .iter()
            .any(|tok| combined.contains(&tok.to_ascii_lowercase())),
        "{name} diagnostics did not match any of {expected_tokens:?}:\n{combined}"
    );
}

/// `ScopePtr` (`T@p`) region is strictly invariant and must never shorten covariantly
/// via implied borrow outlives `(T@a)^b`, whereas shared borrows `T^a` remain covariant.
#[test]
fn scope_ptr_invariance_rejects_covariant_shortening_source_and_raw_wire() {
    let dir = temp_dir("scope_invariance");

    // Positive control: shared reference `i64^a` CAN shorten to `i64^b` when `(i64^a)^b` is in scope.
    let pos_src = r#"
fn shorten_ref<@a, @b>(w: (i64^a)^b) -> i64^b {
    let inner = w.*;
    return inner.*^;
}

fn main() -> i32 {
    let v: i64 = 42;
    let r = v^;
    let w = r^;
    let out = shorten_ref(w);
    if out.* == 42 { return 0; }
    return 1;
}
"#;
    run_dual_native(&dir, "covariant_ref_control", pos_src, 0);

    // Negative: `Node@a` MUST NOT shorten to `Node@b` even when `(Node@a)^b` is in scope,
    // because scope identity (`T@p`) is invariant (`spec/scope.md §4.1`).
    let neg_src = r#"
struct Node {
    v: i64,
}

fn bad_scope_ptr<@a, @b>(x: Node@a, _witness: (Node@a)^b) -> Node@b {
    return x;
}

fn main() -> i32 {
    s: {
        let p = Node { v: 7 }@s;
        let r = p^;
        let _ = bad_scope_ptr(p, r);
    }
    return 0;
}
"#;
    expect_safe_reject(
        &dir,
        "scope_ptr_covariant_shortening_rejected",
        neg_src,
        &["region", "scope", "outlive", "mismatch", "e-"],
    );

    // Independent IR/Wire check: lower valid `id_scope_ptr<@a, @b>(x: Node@a, _w: (Node@a)^b) -> Node@a`,
    // then tamper the return type region to `Region(1)` (`@b`) and confirm `zil_check` rejects it.
    let valid_for_tamper = r#"
struct Node {
    v: i64,
}

fn id_scope_ptr<@a, @b>(x: Node@a, _witness: (Node@a)^b) -> Node@a {
    return x;
}

fn main() -> i32 {
    s: {
        let p = Node { v: 7 }@s;
        let r = p^;
        let q = id_scope_ptr(p, r);
        if q.v == 7 { return 0; }
    }
    return 1;
}
"#;
    let su = SourceUnit {
        file_id: FileId(0),
        module_id: ModuleId(0),
        path: "main".to_string(),
        text: valid_for_tamper.to_string(),
    };
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let lowered = zil_typeck::lower_module(&parsed.module, zil_typeck::Limits::default())
        .expect("lower valid module");
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 1_000_000 })
        .expect("solve valid module");
    zil_check::check_module(
        lowered.module.clone(),
        &cert,
        zil_check::CheckBudget { steps: 1_000_000 },
    )
    .expect("honest check passes");

    let mut tampered = lowered.module.clone();
    let mut patched = false;
    for f in &mut tampered.functions {
        if f.name.contains("id_scope_ptr") {
            let ret_kind = tampered.tys.kind(f.sig.result).clone();
            if let zil_ir::body::TyKind::ScopePtr { pointee, addr, .. } = ret_kind {
                let forged_ret = tampered.tys.intern(zil_ir::body::TyKind::ScopePtr {
                    pointee,
                    region: zil_ir::body::Region::Param(1),
                    addr,
                });
                // Mutate ONLY the return type (keeping param `x: Node@a` intact) so the
                // function body returns `Node@a` as `Node@b` — testing ScopePtr invariance,
                // NOT a parameter-signature mismatch!
                f.sig.result = forged_ret;
                f.body.result = forged_ret;
                patched = true;
            }
        }
    }
    assert!(patched, "expected to find id_scope_ptr returning ScopePtr");
    let wire_bytes = zil_ir::body::encode_module(&tampered);
    let wire_tampered =
        zil_ir::body::decode_module(&wire_bytes).expect("decode tampered wire module");
    let solve_err = zil_solve::solve_module(&wire_tampered, zil_solve::Budget { steps: 1_000_000 })
        .expect_err("solver must reject tampered ScopePtr region shortening");
    assert!(
        format!("{solve_err:?}").contains("RegionEscape"),
        "expected RegionEscape from solver on ScopePtr region shortening, got: {solve_err:?}"
    );
    let check_err = zil_check::check_module(
        wire_tampered,
        &cert,
        zil_check::CheckBudget { steps: 1_000_000 },
    )
    .expect_err("independent zil-check must reject tampered ScopePtr region shortening");
    assert!(
        format!("{check_err:?}").contains("RegionEscape"),
        "expected RegionEscape from independent zil-check on ScopePtr region shortening, got: {check_err:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Generic `for` consumers (`collect`, `fold_owned`, custom generics with `break`/`return`)
/// and lazy adapter chains (`iter.map`, `iter.filter`, nested `Map<Filter<...>>`, and >16-deep
/// chains) auto-invoke explicit `std.iter.Close::close(self)` exactly once (including suspending
/// `close`), drop captured closure state exactly once, NEVER guess/close unrelated struct fields
/// (such as a logger or `input` field on an iterator that did not declare `close`/`Close`), and
/// reject suspending wrapped `close` inside `sync { ... }`.
#[test]
fn generic_iter_and_adapter_chains_auto_close_sync_and_suspending_native() {
    let dir = temp_dir("generic_for_close");
    let src = r#"
import std.iter;
import std.task;

struct ClosableRange<@a> {
    cur: i64,
    end: i64,
    closes: AtomicI32^a,
}

impl<@a> iter.Iterator for ClosableRange<@a> {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        if self.cur >= self.end {
            return Option.None();
        }
        let v = self.cur;
        self.cur += 1;
        return Option.Some(v);
    }
}

impl<@a> iter.Close for ClosableRange<@a> {
    fn close(self: Self) {
        let _ = atomic_fetch_add_ordered(self.closes, 1, MemoryOrder.SeqCst);
    }
}

struct SuspClosable<@a> {
    cur: i64,
    end: i64,
    sig: task.Signal^a,
    closes: AtomicI32^a,
}

impl<@a> iter.Iterator for SuspClosable<@a> {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        if self.cur >= self.end {
            return Option.None();
        }
        let v = self.cur;
        self.cur += 1;
        return Option.Some(v);
    }
}

impl<@a> iter.Close for SuspClosable<@a> {
    fn close(self: Self) {
        self.sig.wait();
        let _ = atomic_fetch_add_ordered(self.closes, 1, MemoryOrder.SeqCst);
    }
}

// Unrelated closeable helper stored inside an iterator that does NOT declare `close(self)` or
// `impl iter.Close`. Even if the field is named `input` or `logger`, `for` MUST NOT guess and
// invoke `close()` on it!
struct CloseableLogger<@a> {
    closes: AtomicI32^a,
}

impl<@a> CloseableLogger<@a> {
    fn close(self) {
        let _ = atomic_fetch_add_ordered(self.closes, 1, MemoryOrder.SeqCst);
    }
}

struct IterWithLogger<@a> {
    input: CloseableLogger<@a>,
    logger: CloseableLogger<@a>,
    cur: i64,
    end: i64,
}

impl<@a> iter.Iterator for IterWithLogger<@a> {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        if self.cur >= self.end {
            return Option.None();
        }
        let v = self.cur;
        self.cur += 1;
        return Option.Some(v);
    }
}

struct InherentOnlyClose<@a> {
    cur: i64,
    end: i64,
    closes: AtomicI32^a,
}

impl<@a> iter.Iterator for InherentOnlyClose<@a> {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        if self.cur >= self.end {
            return Option.None();
        }
        let v = self.cur;
        self.cur += 1;
        return Option.Some(v);
    }
}

impl<@a> InherentOnlyClose<@a> {
    fn close(self) {
        let _ = atomic_fetch_add_ordered(self.closes, 1, MemoryOrder.SeqCst);
    }
}

struct DropMark<@a> {
    drops: AtomicI32^a,
    bias: i64,
}

impl<@a> Drop for DropMark<@a> {
    fn drop(self: Self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1, MemoryOrder.SeqCst);
    }
}

fn take_first<I: iter.Iterator>(it: I) -> Option<I.Item> {
    for x in it {
        return Option.Some(x);
    }
    return Option.None();
}

fn break_after_two<I: iter.Iterator>(it: I) -> i64 {
    var count: i64 = 0;
    for _ in it {
        count += 1;
        if count == 2 {
            break;
        }
    }
    return count;
}

fn main() -> i32 {
    let closes = AtomicI32.new(0);
    let logger_closes = AtomicI32.new(0);
    let drops = AtomicI32.new(0);

    // 1. Generic `iter.collect` on closable iterator.
    iter.collect(ClosableRange { cur: 1, end: 5, closes: closes^ }) match {
        .ok(c1) => {
            let v1 = iter.into_vec(c1);
            if v1.len() != 4 || atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 1 { return 1; }
        },
        .err(_) => { return 11; },
    };

    // 2. Generic `iter.fold_owned` on closable iterator.
    var add = (a: i64, b: i64) => a + b;
    let s2 = iter.fold_owned(ClosableRange { cur: 1, end: 5, closes: closes^ }, 0, add~);
    if s2 != 10 || atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 2 { return 2; }

    // 3. Custom generic early `return` inside `for`.
    take_first(ClosableRange { cur: 10, end: 20, closes: closes^ }) match {
        Option.Some(v) => {
            if v != 10 { return 3; }
        },
        Option.None() => { return 3; },
    };
    if atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 3 { return 4; }

    // 4. Custom generic early `break` inside `for`.
    let c4 = break_after_two(ClosableRange { cur: 0, end: 10, closes: closes^ });
    if c4 != 2 || atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 4 { return 5; }

    // 5. Direct `for` with `break` over `iter.map(ClosableRange, move-closure owning DropMark)`.
    var sum5: i64 = 0;
    let m5 = DropMark { drops: drops^, bias: 100 };
    for x in iter.map(ClosableRange { cur: 1, end: 6, closes: closes^ }, move(v: i64) => v + m5.bias) {
        sum5 += x;
        if x == 102 {
            break;
        }
    }
    if sum5 != 203 || atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 5 || atomic_load_ordered(drops^, MemoryOrder.SeqCst) != 1 {
        return 6;
    }

    // 6. Nested `iter.map(iter.filter(ClosableRange, pred_with_DropMark), cb_with_DropMark)`
    // passed into generic `iter.collect`!
    let mf = DropMark { drops: drops^, bias: 2 };
    let mm = DropMark { drops: drops^, bias: 10 };
    let nested = iter.map(
        iter.filter(
            ClosableRange { cur: 1, end: 7, closes: closes^ },
            move(v: i64^) => v.* % mf.bias == 0,
        ),
        move(v: i64) => v * mm.bias,
    );
    iter.collect(nested) match {
        .ok(c6) => {
            let v6 = iter.into_vec(c6);
            // Evens in 1..7 are [2, 4, 6] -> [20, 40, 60]
            if v6.len() != 3 || v6.at(0).* != 20 || v6.at(2).* != 60 { return 7; }
        },
        .err(_) => { return 12; },
    };
    if atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 6 { return 8; }
    if atomic_load_ordered(drops^, MemoryOrder.SeqCst) != 3 { return 9; }

    // 7. Suspending `close(self)` wrapped inside `iter.map` and consumed by generic `iter.fold_owned`.
    let sig = task.Signal.new();
    let waker = go {
        task.sleep_ms(5);
        sig.fire()
    };
    let susp_pipe = iter.map(
        SuspClosable { cur: 1, end: 4, sig: sig^, closes: closes^ },
        (v: i64) => v * 3,
    );
    var add2 = (a: i64, b: i64) => a + b;
    let s7 = iter.fold_owned(susp_pipe, 0, add2~);
    waker.wait();
    // [1, 2, 3] * 3 = [3, 6, 9] -> 18; suspending close ran once -> closes == 7
    if s7 != 18 || atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 7 { return 10; }

    // 8. Iterator with closeable `input`/`logger` fields that does NOT implement `close`/`Close`:
    //    `for` MUST NOT guess and close those unrelated fields!
    var sum8: i64 = 0;
    let logger_it = IterWithLogger {
        input: CloseableLogger { closes: logger_closes^ },
        logger: CloseableLogger { closes: logger_closes^ },
        cur: 1,
        end: 4,
    };
    for x in logger_it {
        sum8 += x;
    }
    if sum8 != 6 || atomic_load_ordered(logger_closes^, MemoryOrder.SeqCst) != 0 { return 13; }

    // 9. Deeply nested adapter chain (18 layers > old 16-depth heuristic): explicit `Close`
    //    forwarding still closes the upstream `ClosableRange` exactly once!
    let d0 = ClosableRange { cur: 1, end: 3, closes: closes^ };
    let d1 = iter.map(d0, (v: i64) => v + 1);
    let d2 = iter.map(d1, (v: i64) => v + 1);
    let d3 = iter.map(d2, (v: i64) => v + 1);
    let d4 = iter.map(d3, (v: i64) => v + 1);
    let d5 = iter.map(d4, (v: i64) => v + 1);
    let d6 = iter.map(d5, (v: i64) => v + 1);
    let d7 = iter.map(d6, (v: i64) => v + 1);
    let d8 = iter.map(d7, (v: i64) => v + 1);
    let d9 = iter.map(d8, (v: i64) => v + 1);
    let d10 = iter.map(d9, (v: i64) => v + 1);
    let d11 = iter.map(d10, (v: i64) => v + 1);
    let d12 = iter.map(d11, (v: i64) => v + 1);
    let d13 = iter.map(d12, (v: i64) => v + 1);
    let d14 = iter.map(d13, (v: i64) => v + 1);
    let d15 = iter.map(d14, (v: i64) => v + 1);
    let d16 = iter.map(d15, (v: i64) => v + 1);
    let d17 = iter.map(d16, (v: i64) => v + 1);
    let d18 = iter.map(d17, (v: i64) => v + 1);
    var sum9: i64 = 0;
    for x in d18 {
        sum9 += x;
    }
    // (1 + 18) + (2 + 18) = 19 + 20 = 39; closes == 8
    if sum9 != 39 || atomic_load_ordered(closes^, MemoryOrder.SeqCst) != 8 { return 14; }

    // 10. Uniform contract: an iterator with ONLY an inherent `fn close(self)` (without
    //     `impl iter.Close`) is NOT auto-closed in EITHER direct `for` OR wrapped `iter.map`.
    let inh_closes = AtomicI32.new(0);
    var sum10: i64 = 0;
    let inh_it = InherentOnlyClose { cur: 1, end: 4, closes: inh_closes^ };
    for x in inh_it {
        sum10 += x;
    }
    for x in iter.map(InherentOnlyClose { cur: 1, end: 4, closes: inh_closes^ }, (v: i64) => v * 2) {
        sum10 += x;
    }
    if sum10 != 18 || atomic_load_ordered(inh_closes^, MemoryOrder.SeqCst) != 0 { return 15; }

    return 0;
}
"#;
    run_dual_native(&dir, "generic_for_close", src, 0);

    // Negative: suspending upstream `close(self)` wrapped inside `iter.map` MUST be rejected
    // inside `sync { ... }` (proving explicit `Close` forwarding + `async_verify` close the loop).
    let neg_sync_src = r#"
import std.iter;
import std.task;

struct SuspClosable<@a> {
    cur: i64,
    sig: task.Signal^a,
}

impl<@a> iter.Iterator for SuspClosable<@a> {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        if self.cur >= 1 { return Option.None(); }
        self.cur += 1;
        return Option.Some(1);
    }
}

impl<@a> iter.Close for SuspClosable<@a> {
    fn close(self: Self) {
        self.sig.wait();
    }
}

fn main() -> i32 {
    let sig = task.Signal.new();
    sync {
        let p = iter.map(SuspClosable { cur: 0, sig: sig^ }, (x: i64) => x + 1);
        let _ = iter.collect(p);
    }
    return 0;
}
"#;
    expect_safe_reject(
        &dir,
        "suspending_wrapped_close_in_sync_rejected",
        neg_sync_src,
        &["sync", "suspend"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Multi-module same-named `dyn Trait` (`mod_a.Op` with `with sync` vs `mod_b.Op` resumable):
/// honest build + native execution succeeds, module-qualified fidelity rejects tampering
/// `mod_b.Op`'s `sync_only = true` even though `mod_a.Op` IS `with sync`, and bare
/// `check_fidelity` without module paths fails closed on ambiguous short name `Op`.
#[test]
fn multi_module_same_named_dyn_trait_fidelity_accepts_honest_and_rejects_tamper() {
    let dir = temp_dir("multi_mod_dyn");

    let mod_a_src = r#"
pub trait Op {
    fn run(self: Self^) -> i64 with sync;
}

pub struct SyncA {
    pub v: i64,
}

impl Op for SyncA {
    fn run(self: Self^) -> i64 with sync {
        return self.v;
    }
}
"#;
    let mod_b_src = r#"
pub trait Op {
    fn run(self: Self^) -> i64;
}

pub struct AsyncB {
    pub v: i64,
}

impl Op for AsyncB {
    fn run(self: Self^) -> i64 {
        yield_now();
        return self.v;
    }
}
"#;
    let main_src = r#"
import mod_a;
import mod_b;

fn call_a(o: Box<dyn mod_a.Op>^) -> i64 with sync {
    return o.run();
}

fn call_b(o: Box<dyn mod_b.Op>^) -> i64 {
    return o.run();
}

fn main() -> i32 {
    let a = box_new.<dyn mod_a.Op>(mod_a.SyncA { v: 19 });
    let b = box_new.<dyn mod_b.Op>(mod_b.AsyncB { v: 23 });
    var ra: i64 = 0;
    var rb: i64 = 0;
    a match {
        .ok(ba) => {
            sync {
                ra = call_a(ba^);
            }
        },
        .err(_) => { return 2; },
    };
    b match {
        .ok(bb) => {
            rb = call_b(bb^);
        },
        .err(_) => { return 3; },
    };
    if ra + rb == 42 { return 0; }
    return 1;
}
"#;

    let mod_a_path = dir.join("mod_a.zil");
    let mod_b_path = dir.join("mod_b.zil");
    let main_path = dir.join("main.zil");
    std::fs::write(&mod_a_path, mod_a_src).expect("write mod_a");
    std::fs::write(&mod_b_path, mod_b_src).expect("write mod_b");
    std::fs::write(&main_path, main_src).expect("write main");

    // 1. Honest dual-backend native build + run succeeds!
    #[allow(unused_mut)]
    let mut backends = vec![("clang", NativeBackend::Clang)];
    #[cfg(feature = "llvm-api")]
    backends.push(("llvm_api", NativeBackend::LlvmApi));
    for (bname, backend) in backends {
        let out_bin = dir.join(format!("multi_mod_{bname}"));
        let mut session = CompilationSession::new();
        let rep = session.compile_path(
            &main_path,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: Optimization::O2,
                backend,
                output: Some(out_bin.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "honest multi-module build failed ({bname}): {:?}",
            rep.diagnostics
        );
        let run = Command::new(&out_bin).output().expect("run binary");
        assert_eq!(run.status.code(), Some(0));
    }

    // 2. Direct `check_fidelity_with_modules` tamper test.
    let su_a = SourceUnit {
        file_id: FileId(0),
        module_id: ModuleId(0),
        path: "mod_a".to_string(),
        text: mod_a_src.to_string(),
    };
    let su_b = SourceUnit {
        file_id: FileId(1),
        module_id: ModuleId(1),
        path: "mod_b".to_string(),
        text: mod_b_src.to_string(),
    };
    let su_main = SourceUnit {
        file_id: FileId(2),
        module_id: ModuleId(2),
        path: "main".to_string(),
        text: main_src.to_string(),
    };
    let pa = zil_syntax::parse(&su_a);
    let pb = zil_syntax::parse(&su_b);
    let pm = zil_syntax::parse(&su_main);
    assert!(pa.diagnostics.is_empty() && pb.diagnostics.is_empty() && pm.diagnostics.is_empty());

    let inputs = [
        zil_typeck::ModuleInput {
            path: "mod_a".to_string(),
            ast: &pa.module,
            resolved_imports: None,
        },
        zil_typeck::ModuleInput {
            path: "mod_b".to_string(),
            ast: &pb.module,
            resolved_imports: None,
        },
        zil_typeck::ModuleInput {
            path: "main".to_string(),
            ast: &pm.module,
            resolved_imports: None,
        },
    ];
    let lowered = zil_typeck::lower_program(&inputs, zil_typeck::Limits::default(), None)
        .expect("lower multi-module program");

    let named_asts = [
        ("mod_a", &pa.module),
        ("mod_b", &pb.module),
        ("main", &pm.module),
    ];
    zil_check::check_fidelity_with_modules(&lowered.module, &lowered.source_map, &named_asts)
        .expect("honest module-qualified fidelity must pass");

    // Tamper `mod_b.Op`'s slot to forge `sync_only = true`: MUST be rejected even though
    // `mod_a.Op` has `with sync`!
    let mut tampered = lowered.module.clone();
    let mod_b_dyn_id = tampered
        .dyn_impls
        .iter()
        .find_map(|di| {
            let def = tampered.tys.get_dyn(di.dyn_id)?;
            (def.name == "mod_b.Op").then_some(di.dyn_id)
        })
        .expect("expected mod_b.Op in dyn_impls");
    {
        let def = tampered.tys.get_dyn_mut(mod_b_dyn_id).expect("dyn def");
        for s in &mut def.slots {
            assert!(!s.sync_only, "mod_b.Op.run must start resumable");
            s.sync_only = true;
        }
    }
    let err = zil_check::check_fidelity_with_modules(&tampered, &lowered.source_map, &named_asts)
        .expect_err("forging sync_only=true on mod_b.Op must fail fidelity check");
    assert!(
        format!("{err:?}").to_ascii_lowercase().contains("sync"),
        "expected sync mismatch diagnostic, got: {err:?}"
    );

    // Calling legacy bare `check_fidelity` without module paths must fail closed on ambiguity.
    let bare_asts = [&pa.module, &pb.module, &pm.module];
    assert!(
        zil_check::check_fidelity(&lowered.module, &lowered.source_map, &bare_asts).is_err(),
        "bare check_fidelity without module paths must fail closed on ambiguous trait name `Op`"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// AST-aware suspend summary avoids same-named method false positives (`SyncS.run` vs `AsyncS.run`)
/// and propagates transitive generic trait/callable forwarding and invoked suspending closures.
#[test]
fn ast_suspend_summary_disambiguates_methods_and_tracks_generic_forwarding() {
    use zil_typeck::{EffectiveSuspendCondition, ModuleInput, extract_effective_signature};

    let src = r#"
pub struct SyncS {
    v: i64,
}

impl SyncS {
    pub fn run(self: Self^) -> i64 {
        return self.v;
    }
}

pub struct AsyncS {
    v: i64,
}

impl AsyncS {
    pub fn run(self: Self^) -> i64 {
        yield_now();
        return self.v;
    }
}

pub fn call_sync(s: SyncS^) -> i64 {
    return s.run();
}

pub fn call_async(a: AsyncS^) -> i64 {
    return a.run();
}

pub trait Work {
    fn step(self: Self^) -> i64;
    fn peek(self: Self^) -> i64 with sync;
}

fn helper_trait<T: Work>(x: T^) -> i64 {
    return x.step();
}

pub fn fwd_trait<T: Work>(x: T^) -> i64 {
    return helper_trait(x);
}

fn helper_peek<T: Work>(x: T^) -> i64 {
    return x.peek();
}

pub fn fwd_peek<T: Work>(x: T^) -> i64 {
    return helper_peek(x);
}

fn helper_cb<F: Fn^() -> i64>(f: F) -> i64 {
    return f();
}

pub fn fwd_cb<F: Fn^() -> i64>(f: F) -> i64 {
    return helper_cb(f);
}

pub fn call_cb_with_susp_closure() -> i64 {
    return helper_cb(() => {
        yield_now();
        return 3;
    });
}

pub fn call_cb_with_sync_closure() -> i64 {
    return helper_cb(() => 4);
}

// User-defined synchronous methods named `wait`, `cancel`, `sleep`, `sleep_ms`, `suspend`
// MUST NEVER be misclassified as suspending by name heuristics!
pub struct Counter {
    n: i64,
}

impl Counter {
    pub fn wait(self: Self~) -> i64 {
        self.n += 1;
        return self.n;
    }

    pub fn cancel(self: Self~) -> i64 {
        self.n = 0;
        return self.n;
    }

    pub fn sleep(self: Self~) -> i64 {
        return self.n;
    }

    pub fn sleep_ms(self: Self~, ms: i64) -> i64 {
        return self.n + ms;
    }

    pub fn suspend(self: Self~) -> i64 {
        return self.n;
    }
}

pub struct CounterHolder {
    counter: Counter,
}

impl CounterHolder {
    pub fn tick(self: Self~) -> i64 {
        return self.counter.wait() + self.counter.sleep();
    }
}

fn make_counter() -> Counter {
    return Counter { n: 1 };
}

pub fn call_counter_methods(c: Counter~) -> i64 {
    var local = make_counter();
    return c.wait() + c.cancel() + c.sleep() + c.sleep_ms(5) + c.suspend() + local.wait();
}

pub fn call_holder_tick(h: CounterHolder~) -> i64 {
    return h.tick();
}

pub fn call_task_wait<@s>(t: Task<@s, i64>) -> i64 {
    return t.wait();
}

pub fn call_task_cancel<@s>(t: Task<@s, i64>) {
    t.cancel();
}

pub fn call_task_is_ready<@s>(t: Task<@s, i64>^) -> bool {
    return t.is_ready();
}
"#;

    let helper_src = r#"
pub fn sync_wait(x: i64) -> i64 {
    return x + 1;
}

pub fn async_wait(x: i64) -> i64 {
    yield_now();
    return x + 1;
}
"#;
    let cross_src = r#"
import helper;

pub fn via_sync_helper(x: i64) -> i64 {
    return helper.sync_wait(x);
}

pub fn via_async_helper(x: i64) -> i64 {
    return helper.async_wait(x);
}
"#;

    let su = SourceUnit {
        file_id: FileId(0),
        module_id: ModuleId(0),
        path: "pkg".to_string(),
        text: src.to_string(),
    };
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let inputs = [ModuleInput {
        path: "pkg".to_string(),
        ast: &parsed.module,
        resolved_imports: None,
    }];
    let sig = extract_effective_signature(&inputs, 0, src).expect("extract effective sig");

    assert!(
        !sig.functions["call_sync"].may_suspend,
        "call_sync calling SyncS.run must NOT false-positive from unrelated AsyncS.run"
    );
    assert!(
        sig.functions["call_async"].may_suspend,
        "call_async calling AsyncS.run must be marked may_suspend"
    );
    assert!(
        sig.functions["fwd_trait"]
            .suspend_conditions
            .iter()
            .any(|c| matches!(
                c,
                EffectiveSuspendCondition::TraitMethod {
                    type_param: 0,
                    method,
                    ..
                } if method == "step"
            )),
        "fwd_trait must propagate TraitMethod(step) through helper_trait: {:?}",
        sig.functions["fwd_trait"].suspend_conditions
    );
    assert!(
        sig.functions["fwd_peek"].suspend_conditions.is_empty(),
        "fwd_peek calling only `with sync` method must have empty suspend_conditions: {:?}",
        sig.functions["fwd_peek"].suspend_conditions
    );
    assert!(
        sig.functions["fwd_cb"]
            .suspend_conditions
            .contains(&EffectiveSuspendCondition::CallableParam { param_index: 0 }),
        "fwd_cb must propagate CallableParam(0) through helper_cb: {:?}",
        sig.functions["fwd_cb"].suspend_conditions
    );
    assert!(
        sig.functions["call_cb_with_susp_closure"].may_suspend,
        "passing suspending closure to invoked callback helper must mark caller may_suspend"
    );
    assert!(
        !sig.functions["call_cb_with_sync_closure"].may_suspend,
        "passing pure sync closure to invoked callback helper must remain sync"
    );
    assert!(
        !sig.functions["call_counter_methods"].may_suspend,
        "synchronous Counter wait/cancel/sleep/sleep_ms/suspend must NOT be misclassified as suspending"
    );
    assert!(
        !sig.functions["call_holder_tick"].may_suspend,
        "field-projected self.counter.wait()/sleep() on synchronous Counter must remain sync"
    );
    assert!(
        sig.functions["call_task_wait"].may_suspend,
        "built-in Task<i64>.wait() must be marked may_suspend"
    );
    assert!(
        sig.functions["call_task_cancel"].may_suspend,
        "built-in Task<i64>.cancel() must be marked may_suspend"
    );
    assert!(
        !sig.functions["call_task_is_ready"].may_suspend,
        "built-in Task<i64>.is_ready() must remain sync"
    );

    // Cross-module resolved callee suspend propagation (`helper.sync_wait` vs `helper.async_wait`).
    let su_h = SourceUnit {
        file_id: FileId(1),
        module_id: ModuleId(1),
        path: "helper".to_string(),
        text: helper_src.to_string(),
    };
    let su_c = SourceUnit {
        file_id: FileId(2),
        module_id: ModuleId(2),
        path: "cross".to_string(),
        text: cross_src.to_string(),
    };
    let ph = zil_syntax::parse(&su_h);
    let pc = zil_syntax::parse(&su_c);
    assert!(ph.diagnostics.is_empty() && pc.diagnostics.is_empty());
    let cross_inputs = [
        ModuleInput {
            path: "helper".to_string(),
            ast: &ph.module,
            resolved_imports: None,
        },
        ModuleInput {
            path: "cross".to_string(),
            ast: &pc.module,
            resolved_imports: None,
        },
    ];
    let cross_sig =
        extract_effective_signature(&cross_inputs, 1, cross_src).expect("extract cross sig");
    assert!(
        !cross_sig.functions["via_sync_helper"].may_suspend,
        "calling cross-module synchronous helper.sync_wait must remain sync"
    );
    assert!(
        cross_sig.functions["via_async_helper"].may_suspend,
        "calling cross-module suspending helper.async_wait must propagate may_suspend"
    );
}

/// Enabling `--ram-budget` alone (without `--no-heap` or `--fallible-capacity`) must
/// reject unverified resumable `dyn Trait` dispatch with `E-ASYNC-RAM-BUDGET`, while
/// accepting `with sync` `dyn Trait` dispatch.
#[test]
fn ram_budget_alone_rejects_resumable_dyn_and_accepts_with_sync_dyn() {
    let dir = temp_dir("ram_budget_dyn");
    let budget_only = AsyncDeploymentPolicy {
        ram_budget_bytes: Some(1_000_000),
        ..AsyncDeploymentPolicy::default()
    };

    let resumable_dyn_src = r#"
trait Worker {
    fn work(self: Self^) -> i64;
}

struct W {
    v: i64,
}

impl Worker for W {
    fn work(self: Self^) -> i64 {
        yield_now();
        return self.v;
    }
}

fn dispatch(w: Box<dyn Worker>^) -> i64 {
    return w.work();
}

fn main() -> i32 {
    box_new.<dyn Worker>(W { v: 1 }) match {
        .ok(bw) => {
            if dispatch(bw^) == 1 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#;
    let rep_reject = compile_source(
        &dir,
        "ram_budget_resumable_dyn",
        resumable_dyn_src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: budget_only.clone(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_reject.status,
        ResultCategory::SafeReject,
        "ram_budget alone must reject resumable dyn dispatch: {:?}",
        rep_reject.diagnostics
    );
    assert!(
        rep_reject
            .diagnostics
            .iter()
            .any(|d| d.code == "E-ASYNC-RAM-BUDGET"),
        "expected E-ASYNC-RAM-BUDGET diagnostic, got: {:?}",
        rep_reject.diagnostics
    );

    let sync_dyn_src = r#"
trait SyncWorker {
    fn work(self: Self^) -> i64 with sync;
}

struct SW {
    v: i64,
}

impl SyncWorker for SW {
    fn work(self: Self^) -> i64 with sync {
        return self.v;
    }
}

fn dispatch(w: Box<dyn SyncWorker>^) -> i64 with sync {
    return w.work();
}

fn main() -> i32 {
    box_new.<dyn SyncWorker>(SW { v: 1 }) match {
        .ok(bw) => {
            if dispatch(bw^) == 1 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#;
    let rep_ok = compile_source(
        &dir,
        "ram_budget_sync_dyn",
        sync_dyn_src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: budget_only,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_ok.status,
        ResultCategory::Success,
        "ram_budget alone must accept with-sync dyn dispatch: {:?}",
        rep_ok.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Trait-solver recursion depth overflow (`depth > 64`) during `std.iter.Close`
/// resolution in `for`-loop lowering MUST fail closed (`ResultCategory::ResourceLimit`)
/// instead of silently returning `NoMatch` and dropping `close(self)`.
#[test]
fn close_trait_solver_depth_overflow_fails_closed_with_resource_limit() {
    use std::fmt::Write as _;
    let dir = temp_dir("close_depth_limit");

    let build_nested_src = |depth: usize| -> String {
        let mut s = String::new();
        s.push_str(
            r#"
import std.iter;

struct BaseIter {
    done: bool,
}

impl iter.Iterator for BaseIter {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> {
        if self.done { return Option.None(); }
        self.done = true;
        return Option.Some(1);
    }
}

impl iter.Close for BaseIter {
    fn close(self: Self) {}
}

struct Wrap<I> {
    inner: I,
}

impl<I> Wrap<I> {
    fn next(self: Self~) -> Option<i64> {
        return Option.None();
    }
}

impl<I: iter.Close> iter.Close for Wrap<I> {
    fn close(self: Self) {
        self.inner.close();
    }
}

fn main() -> i32 {
    let w0 = BaseIter { done: false };
"#,
        );
        for i in 1..=depth {
            let prev = i - 1;
            let _ = writeln!(s, "    let w{i} = Wrap {{ inner: w{prev} }};");
        }
        let _ = writeln!(s, "    var total: i64 = 0;");
        let _ = writeln!(s, "    for x in w{depth} {{ total += x; }}");
        let _ = writeln!(s, "    return i32(total);");
        let _ = writeln!(s, "}}");
        s
    };

    // Control: depth 6 (< 64) succeeds cleanly and compiles/verifies.
    let shallow = build_nested_src(6);
    let rep_ok = compile_source(
        &dir,
        "close_depth_ok",
        &shallow,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_ok.status,
        ResultCategory::Success,
        "shallow 6-layer Close wrapper must succeed: {:?}",
        rep_ok.diagnostics
    );

    // Overflow: depth 70 (> 64) must fail closed with ResourceLimit (never silently skip close).
    let deep = build_nested_src(70);
    let rep_limit = compile_source(
        &dir,
        "close_depth_overflow",
        &deep,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_limit.status,
        ResultCategory::ResourceLimit,
        "70-layer Close wrapper exceeding trait-solver depth must fail closed with ResourceLimit, got {:?}: {:?}",
        rep_limit.status,
        rep_limit.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Exported effective signatures (`extract_effective_signature`) must agree with
/// execution semantics: inherent-only `fn close(self)` is NOT auto-called by `for`
/// (stays sync), `impl iter.Close` IS auto-called by owned `for` (suspends) and
/// skipped by borrowed `for x in it~` (stays sync), and nested closures / nested
/// generic callback forwarding propagate suspension accurately.
#[test]
fn effective_sig_for_close_and_nested_closures_match_execution_semantics() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{ModuleInput, extract_effective_signature};

    let std_iter_src = "pub trait Close {\n    fn close(self: Self);\n}\n";
    let src = r#"
import std.iter;

fn helper<F: Fn^() -> i64>(f: F) -> i64 {
    return f();
}

fn wrap_nested<F: Fn^() -> i64>(cb: F) -> i64 {
    let g = () => {
        return cb();
    };
    return helper(g);
}

pub struct InherentCloseOnly {
    cur: i64,
}

impl InherentCloseOnly {
    pub fn next(self: Self~) -> Option<i64> {
        return Option.None();
    }
    pub fn close(self: Self) {
        yield_now();
    }
}

pub struct TraitCloseImpl {
    cur: i64,
}

impl TraitCloseImpl {
    pub fn next(self: Self~) -> Option<i64> {
        return Option.None();
    }
}

impl iter.Close for TraitCloseImpl {
    pub fn close(self: Self) {
        yield_now();
    }
}

pub fn owned_inherent_only_for() -> i64 {
    let it = InherentCloseOnly { cur: 0 };
    for x in it {
        return x;
    }
    return 0;
}

pub fn owned_trait_close_for() -> i64 {
    let it = TraitCloseImpl { cur: 0 };
    for x in it {
        return x;
    }
    return 0;
}

pub fn borrowed_trait_close_for() -> i64 {
    var it = TraitCloseImpl { cur: 0 };
    for x in it~ {
        return x;
    }
    return 0;
}

pub fn nested_closure_susp() -> i64 {
    let inner = () => {
        yield_now();
        return 1;
    };
    let outer = () => {
        return inner();
    };
    return helper(outer);
}

pub fn nested_generic_cb_susp() -> i64 {
    return wrap_nested(() => {
        yield_now();
        return 1;
    });
}

pub fn nested_generic_cb_sync() -> i64 {
    return wrap_nested(() => 1);
}
"#;
    let iter_unit = SourceUnit::new(FileId(0), ModuleId(0), "std/iter.zil", std_iter_src);
    let parsed_iter = zil_syntax::parse(&iter_unit)
        .into_result()
        .expect("parse std.iter");
    let unit = SourceUnit::new(FileId(1), ModuleId(1), "pkg.zil", src);
    let parsed = zil_syntax::parse(&unit)
        .into_result()
        .expect("parse test module");
    let inputs = [
        ModuleInput {
            path: "std.iter".to_string(),
            ast: &parsed_iter,
            resolved_imports: None,
        },
        ModuleInput {
            path: "pkg".to_string(),
            ast: &parsed,
            resolved_imports: None,
        },
    ];
    let sig = extract_effective_signature(&inputs, 1, src).expect("extract effective sig");

    assert!(
        !sig.functions["owned_inherent_only_for"].may_suspend,
        "owned `for` on inherent-only close must NOT claim may_suspend"
    );
    assert!(
        sig.functions["owned_trait_close_for"].may_suspend,
        "owned `for` on `impl iter.Close` with suspending close MUST claim may_suspend"
    );
    assert!(
        !sig.functions["borrowed_trait_close_for"].may_suspend,
        "borrowed `for x in it~` skips close and must NOT claim may_suspend"
    );
    assert!(
        sig.functions["nested_closure_susp"].may_suspend,
        "nested suspending closure invoked via helper must propagate may_suspend"
    );
    assert!(
        sig.functions["nested_generic_cb_susp"].may_suspend,
        "generic callback wrapped in nested closure with suspending arg must propagate may_suspend"
    );
    assert!(
        !sig.functions["nested_generic_cb_sync"].may_suspend,
        "generic callback wrapped in nested closure with sync arg must stay sync"
    );
}

/// Borrow safety for `Cell<T^>` must depend strictly on actual address storage
/// and propagation, never changing verdict when an unrelated closure argument is added.
#[test]
fn cell_borrow_safety_decoupled_from_unrelated_closures() {
    let dir = temp_dir("cell_closure_decoupled");

    // 1a. External `Cell<i32^>^` + local `x^` without closure -> rejected.
    expect_safe_reject(
        &dir,
        "cell_ext_no_closure",
        r#"
fn helper(c: Cell<i32^>^, x: i32^) -> i32 {
    return c.get().* + x.*;
}

fn bad(c: Cell<i32^>^) -> i32 {
    let local_x: i32 = 42;
    return helper(c, local_x^);
}

fn main() -> i32 {
    let z: i32 = 1;
    let c = Cell.new(z^);
    return bad(c^);
}
"#,
        &["escape", "borrow", "loan"],
    );

    // 1b. Exact same call WITH an unrelated closure argument `() => 0` -> MUST ALSO be rejected!
    expect_safe_reject(
        &dir,
        "cell_ext_with_unrelated_closure",
        r#"
fn helper_cb<F: Fn^() -> i32>(c: Cell<i32^>^, x: i32^, cb: F) -> i32 {
    return c.get().* + x.* + cb();
}

fn bad(c: Cell<i32^>^) -> i32 {
    let local_x: i32 = 42;
    return helper_cb(c, local_x^, () => 0);
}

fn main() -> i32 {
    let z: i32 = 1;
    let c = Cell.new(z^);
    return bad(c^);
}
"#,
        &["escape", "borrow", "loan"],
    );

    // 2a. Local `Cell<i32^>` + local `x` mutated before `c.get().*` (no closure) -> rejected.
    expect_safe_reject(
        &dir,
        "cell_local_no_closure",
        r#"
fn touch(c: Cell<i32^>^, x: i32^) -> i32 {
    return c.get().* + x.*;
}

fn main() -> i32 {
    let z: i32 = 1;
    let c = Cell.new(z^);
    var x: i32 = 10;
    let _ = touch(c^, x^);
    x = 20;
    return c.get().*;
}
"#,
        &["loan", "conflict", "borrow"],
    );

    // 2b. Exact same local `Cell` call WITH unrelated closure -> MUST ALSO be rejected!
    expect_safe_reject(
        &dir,
        "cell_local_with_unrelated_closure",
        r#"
fn touch_cb<F: Fn^() -> i32>(c: Cell<i32^>^, x: i32^, cb: F) -> i32 {
    return c.get().* + x.* + cb();
}

fn main() -> i32 {
    let z: i32 = 1;
    let c = Cell.new(z^);
    var x: i32 = 10;
    let _ = touch_cb(c^, x^, () => 0);
    x = 20;
    return c.get().*;
}
"#,
        &["loan", "conflict", "borrow"],
    );

    // 3. Closure that actually stores a local reference into `Cell` -> rejected.
    expect_safe_reject(
        &dir,
        "cell_storing_closure_rejected",
        r#"
fn pass_cell<F: Fn^(Cell<i32^>^) -> ()>(c: Cell<i32^>^, cb: F) {
    cb(c);
}

fn bad(c: Cell<i32^>^) {
    let local_x: i32 = 7;
    let r = local_x^;
    pass_cell(c, (cell: Cell<i32^>^) => {
        cell.set(r)
    });
}

fn main() -> i32 {
    let z: i32 = 1;
    let c = Cell.new(z^);
    bad(c^);
    return c.get().*;
}
"#,
        &["escape", "borrow", "loan"],
    );

    // 4. Positive control: non-storing helper passing `Cell<i32^>^` alongside a closure
    //    capturing only a local counter (`i64~`) passes and runs natively.
    let pos_src = r#"
fn read_and_count<F: Fn~() -> ()>(c: Cell<i32^>^, cb: F~) -> i32 {
    cb();
    return c.get().*;
}

fn run_ok(c: Cell<i32^>^) -> i32 {
    var hits: i32 = 0;
    var cb = () => {
        hits += 5;
    };
    let v = read_and_count(c, cb~);
    return v + hits;
}

fn main() -> i32 {
    let z: i32 = 37;
    let c = Cell.new(z^);
    if run_ok(c^) != 42 { return 1; }
    return 0;
}
"#;
    run_dual_native(&dir, "cell_non_storing_cb_ok", pos_src, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

/// `SyncOnly` guards (`MutexGuard`) hidden inside containers (`Vec`, `Option`, `Cell`,
/// user structs), captured by closures across suspend points, or captured into
/// `try_join` / `select` / `go` must ALL be rejected cleanly.
#[test]
fn sync_only_guard_container_closure_and_combinator_completeness() {
    let dir = temp_dir("synconly_complete");

    // 1. `Vec<MutexGuard>` held across `yield_now()`
    expect_safe_reject(
        &dir,
        "synconly_in_vec",
        r#"
fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            var guards = Vec.new();
            guards.push(mutex_lock(m^));
            yield_now();
            guards.pop() match {
                Option.Some(g) => { mutex_unlock(g) },
                Option.None() => {},
            };
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "suspend"],
    );

    // 2. `Option<MutexGuard>` held across `yield_now()`
    expect_safe_reject(
        &dir,
        "synconly_in_option",
        r#"
fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            let opt = Option.Some(mutex_lock(m^));
            yield_now();
            opt match {
                Option.Some(g) => { mutex_unlock(g) },
                Option.None() => {},
            };
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "suspend"],
    );

    // 3. `Cell<Option<MutexGuard>>` held across `yield_now()`
    expect_safe_reject(
        &dir,
        "synconly_in_cell",
        r#"
fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            let cell = Cell.new(Option.Some(mutex_lock(m^)));
            yield_now();
            cell.replace(Option.None()) match {
                Option.Some(g) => { mutex_unlock(g) },
                Option.None() => {},
            };
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "suspend"],
    );

    // 4. User struct wrapping `MutexGuard` held across `yield_now()`
    expect_safe_reject(
        &dir,
        "synconly_in_struct",
        r#"
struct WrapGuard<T> {
    inner: T,
}

fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            let w = WrapGuard { inner: mutex_lock(m^) };
            yield_now();
            mutex_unlock(w.inner);
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "suspend"],
    );

    // 5. Closure capturing `MutexGuard` and suspending inside its own body
    expect_safe_reject(
        &dir,
        "synconly_in_closure_capture_susp",
        r#"
fn call_once<F: Fn() -> ()>(f: F) {
    f();
}

fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            let g = mutex_lock(m^);
            call_once(() => {
                yield_now();
                mutex_unlock(g)
            });
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "suspend"],
    );

    // 6. `MutexGuard` captured into `task.try_join` arm
    expect_safe_reject(
        &dir,
        "synconly_in_try_join_arm",
        r#"
import std.task;

fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            let g = mutex_lock(m^);
            let _ = task.try_join(
                () -> i64!i64 => {
                    yield_now();
                    mutex_unlock(g);
                    return .ok(1);
                },
                () -> i64!i64 => {
                    yield_now();
                    return .ok(2);
                },
            );
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "suspend", "try_join", "send"],
    );

    // 7. `MutexGuard` captured into `select` arm
    expect_safe_reject(
        &dir,
        "synconly_in_select_arm",
        r#"
import std.task;

fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            let g = mutex_lock(m^);
            select {
                _ = task.sleep_ms(1) => {
                    mutex_unlock(g)
                },
                _ = task.sleep_ms(2) => {
                    mutex_unlock(g)
                },
            }
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "suspend", "select", "send"],
    );

    // 8. `MutexGuard` captured into `go`
    expect_safe_reject(
        &dir,
        "synconly_in_go",
        r#"
fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            let g = mutex_lock(m^);
            let t = go {
                mutex_unlock(g);
                return 0;
            };
            return t.wait();
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly", "send", "suspend"],
    );

    // 9. Positive control: `Vec<MutexGuard>` and `Option<MutexGuard>` with NO suspend pass cleanly.
    let pos_rep = compile_source(
        &dir,
        "synconly_containers_sync_ok",
        r#"
fn main() -> i32 {
    mutex_create(7i64) match {
        .ok(m) => {
            var guards = Vec.new();
            guards.push(mutex_lock(m^));
            guards.pop() match {
                Option.Some(g) => {
                    var opt = Option.Some(g);
                    opt match {
                        Option.Some(g2) => { mutex_unlock(g2) },
                        Option.None() => {},
                    }
                },
                Option.None() => {},
            };
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        pos_rep.status,
        ResultCategory::Success,
        "sync Vec/Option of MutexGuard without suspension must pass Verify: {:?}",
        pos_rep.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Generic `for x in it` over `I: iter.Iterator` (without an explicit `I: Close` bound)
/// must export conditional `TraitMethod { trait_name: "std.iter.Close", method: "close" }` in its
/// effective signature, and parameter alias reassignment (`var f = a; if flag { f = b }; f()`)
/// must export `CallableParam` for BOTH `a` and `b`, matching actual `sync` checking.
#[test]
fn generic_conditional_close_and_param_alias_reassignment_effects() {
    use zil_typeck::{EffectiveSuspendCondition, ModuleInput, extract_effective_signature};

    let dir = temp_dir("generic_cond_close_alias");

    // 1. Check `EffectiveModuleSignature` directly.
    let std_iter_src = r#"
pub trait Iterator {
    type Item;
    fn next(self: Self~) -> Option<Self.Item>;
}
pub trait Close {
    fn close(self: Self);
}
"#;
    let mod_src = r#"
import std.iter;

pub fn sum_all<I: iter.Iterator>(it: I) -> i64 {
    var n: i64 = 0;
    for _ in it {
        n += 1;
    }
    return n;
}

pub fn pick<F: Fn^() -> i64>(flag: bool, a: F, b: F) -> i64 {
    var f = a;
    if flag {
        f = b;
    }
    return f();
}
"#;
    let iter_unit = SourceUnit::new(FileId(0), ModuleId(0), "std/iter.zil", std_iter_src);
    let parsed_iter = zil_syntax::parse(&iter_unit)
        .into_result()
        .expect("parse std.iter");
    let unit = SourceUnit::new(FileId(1), ModuleId(1), "lib.zil", mod_src);
    let parsed = zil_syntax::parse(&unit)
        .into_result()
        .expect("parse lib.zil");
    let inputs = [
        ModuleInput {
            path: "std.iter".to_string(),
            ast: &parsed_iter,
            resolved_imports: None,
        },
        ModuleInput {
            path: "lib".to_string(),
            ast: &parsed,
            resolved_imports: None,
        },
    ];
    let sig = extract_effective_signature(&inputs, 1, mod_src).expect("extract effective sig");

    let sum_conds = &sig.functions["sum_all"].suspend_conditions;
    assert!(
        sum_conds.contains(&EffectiveSuspendCondition::TraitMethod {
            type_param: 0,
            trait_name: "std.iter.Iterator".to_string(),
            method: "next".to_string(),
        }),
        "sum_all must export Iterator::next condition: {sum_conds:?}"
    );
    assert!(
        sum_conds.contains(&EffectiveSuspendCondition::TraitMethod {
            type_param: 0,
            trait_name: "std.iter.Close".to_string(),
            method: "close".to_string(),
        }),
        "sum_all must export conditional Close::close condition for owned for-loop on I: Iterator: {sum_conds:?}"
    );

    let pick_conds = &sig.functions["pick"].suspend_conditions;
    assert!(
        pick_conds.contains(&EffectiveSuspendCondition::CallableParam { param_index: 1 })
            && pick_conds.contains(&EffectiveSuspendCondition::CallableParam { param_index: 2 }),
        "pick must export CallableParam for BOTH params 1 and 2 after alias reassignment: {pick_conds:?}"
    );

    // 2. End-to-end compile/verify agreement:
    //    2a. `sync { sum_all(SyncNoCloseIter) }` succeeds and runs natively.
    let sync_ok_src = r#"
import std.iter;

struct SyncIter { cur: i64, limit: i64, }
impl iter.Iterator for SyncIter {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> with sync {
        if self.cur >= self.limit { return Option.None(); }
        let v = self.cur;
        self.cur += 1;
        return Option.Some(v);
    }
}

fn sum_all<I: iter.Iterator>(it: I) -> i64 {
    var s: i64 = 0;
    for _ in it {
        s += 1;
    }
    return s;
}

fn pick<F: Fn^() -> i64>(flag: bool, a: F, b: F) -> i64 {
    var f = a;
    if flag {
        f = b;
    }
    return f();
}

fn main() -> i32 {
    let n = sync {
        let a = sum_all(SyncIter { cur: 0, limit: 4 });
        let c = () => 38;
        let b = pick(true, c, c);
        a + b
    };
    if n != 42 { return 1; }
    return 0;
}
"#;
    run_dual_native(&dir, "cond_close_and_alias_sync_ok", sync_ok_src, 0);

    //    2b. `sync { sum_all(SuspendingCloseIter) }` MUST be rejected because conditional `Close::close` suspends!
    expect_safe_reject(
        &dir,
        "cond_close_suspending_in_sync_rejected",
        r#"
import std.iter;

struct SuspCloseIter { cur: i64, }
impl iter.Iterator for SuspCloseIter {
    type Item = i64;
    fn next(self: Self~) -> Option<i64> with sync {
        if self.cur > 0 { return Option.None(); }
        self.cur = 1;
        return Option.Some(1);
    }
}
impl iter.Close for SuspCloseIter {
    fn close(self: Self) {
        yield_now();
    }
}

fn sum_all<I: iter.Iterator>(it: I) -> i64 {
    var s: i64 = 0;
    for _ in it {
        s += 1;
    }
    return s;
}

fn main() -> i32 {
    let n = sync {
        sum_all(SuspCloseIter { cur: 0 })
    };
    return i32(n);
}
"#,
        &["sync", "suspend"],
    );

    //    2c. `sync { pick(true, c, c) }` with suspending closure MUST be rejected after alias reassignment!
    expect_safe_reject(
        &dir,
        "alias_reassigned_suspending_in_sync_rejected",
        r#"
fn pick<F: Fn^() -> i64>(flag: bool, a: F, b: F) -> i64 {
    var f = a;
    if flag {
        f = b;
    }
    return f();
}

fn main() -> i32 {
    let c = () => {
        yield_now();
        return 2;
    };
    let n = sync {
        pick(true, c, c)
    };
    return i32(n);
}
"#,
        &["sync", "suspend"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `spec/async.md §3.3`: `SyncOnly` values (such as `MutexGuard`) must NOT be buffered
/// as pending-delivery results in `try_join` (`.ok` or `.err` payloads), `select` winning
/// candidate payloads (held while losing candidates drain to quiescence), or spawned
/// `Task<T>` results (including auto-pinned `!Send` tasks). Acquiring AND releasing a
/// `MutexGuard` wholly inside a branch and returning a plain value remains valid.
#[test]
fn sync_only_pending_delivery_results_in_combinators_and_tasks() {
    let dir = temp_dir("synconly_pending_results");

    // 1. `try_join` arm A acquires `MutexGuard` internally and returns `.ok(g)` while arm B yields.
    expect_safe_reject(
        &dir,
        "try_join_ok_synconly_payload",
        r#"
import std.task;

fn main() -> i32 {
    mutex_create(10i64) match {
        .ok(m) => {
            task.try_join(
                () -> MutexGuard<i64>!i64 => {
                    let g = mutex_lock(m^);
                    return .ok(g);
                },
                () -> i64!i64 => {
                    yield_now();
                    return .ok(2);
                },
            ) match {
                .ok(pair) => {
                    mutex_unlock(pair.0);
                    return i32(pair.1);
                },
                .err(_) => { return 1; },
            }
        },
        .err(_) => { return 2; },
    };
}
"#,
        &["synconly"],
    );

    // 2. `try_join` arm A acquires `MutexGuard` internally and returns `.err(g)` while arm B yields/drains.
    expect_safe_reject(
        &dir,
        "try_join_err_synconly_payload",
        r#"
import std.task;

fn main() -> i32 {
    mutex_create(10i64) match {
        .ok(m) => {
            task.try_join(
                () -> i64!MutexGuard<i64> => {
                    let g = mutex_lock(m^);
                    return .err(g);
                },
                () -> i64!MutexGuard<i64> => {
                    yield_now();
                    return .ok(2);
                },
            ) match {
                .ok(_) => { return 0; },
                .err(g) => {
                    mutex_unlock(g);
                    return 1;
                },
            }
        },
        .err(_) => { return 2; },
    };
}
"#,
        &["synconly"],
    );

    // 3. `select` winning candidate returns `MutexGuard` while loser candidate drains to quiescence.
    expect_safe_reject(
        &dir,
        "select_winner_synconly_payload",
        r#"
import std.task;

fn take_lock<@a>(m: Mutex<i64>^a) -> MutexGuard<i64> {
    return mutex_lock(m);
}

fn main() -> i32 {
    mutex_create(10i64) match {
        .ok(m) => {
            select {
                g = take_lock(m^) => {
                    mutex_unlock(g)
                },
                _ = task.sleep_ms(5) => {},
            }
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly"],
    );

    // 4a. Pinned `!Send` `go` task (capturing `Cell<i64>^`, bypassing `Send`) returning `MutexGuard`
    //     as a pending `Task<MutexGuard>` result.
    expect_safe_reject(
        &dir,
        "pinned_go_task_pending_synconly_result",
        r#"
fn main() -> i32 {
    let c = Cell.new(1i64);
    mutex_create(10i64) match {
        .ok(m) => {
            let t = go {
                let _ = c.get();
                return mutex_lock(m^);
            };
            let g = t.wait();
            mutex_unlock(g);
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly"],
    );

    // 4b. Movable `go` returning `Option<MutexGuard>` pending result.
    expect_safe_reject(
        &dir,
        "movable_go_task_pending_opt_synconly_result",
        r#"
fn main() -> i32 {
    mutex_create(10i64) match {
        .ok(m) => {
            let t = go {
                return Option.Some(mutex_lock(m^));
            };
            t.wait() match {
                Option.Some(g) => { mutex_unlock(g) },
                Option.None() => {},
            };
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly"],
    );

    // 4c. `TaskGroup.try_reserve` + `start` (`TaskReserveStart`) returning `MutexGuard`.
    expect_safe_reject(
        &dir,
        "group_reserve_start_pending_synconly_result",
        r#"
import std.task;

fn lock_fn(m: Mutex<i64>^) -> MutexGuard<i64> {
    return mutex_lock(m);
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    mutex_create(10i64) match {
        .ok(m) => {
            if let Option.Some(s) = grp.try_reserve(lock_fn) {
                let t = s(m^);
                let g = t.wait();
                mutex_unlock(g);
            }
            return 0;
        },
        .err(_) => { return 1; },
    };
}
"#,
        &["synconly"],
    );

    // 5. Positive control: acquiring AND releasing `MutexGuard` inside `try_join` arm,
    //    `select` candidate, and pinned `go` task (returning plain `i64`) MUST pass and execute.
    let pos_src = r#"
import std.task;

fn lock_read_unlock(m: Mutex<i64>^) -> i64 {
    var g = mutex_lock(m);
    let v = mutex_value(g~).*;
    mutex_unlock(g);
    return v;
}

fn main() -> i32 {
    let cell = Cell.new(5i64);
    mutex_create(10i64) match {
        .ok(m) => {
            // a) try_join: arm A locks+unlocks returning .ok(10), arm B yields returning .ok(12)
            var tj_sum: i64 = 0;
            task.try_join(
                () -> i64!i64 => {
                    let v = lock_read_unlock(m^);
                    return .ok(v);
                },
                () -> i64!i64 => {
                    yield_now();
                    return .ok(12);
                },
            ) match {
                .ok(pair) => { tj_sum = pair.0 + pair.1; },
                .err(_) => { tj_sum = 0; },
            };
            if tj_sum != 22 { return 1; }

            // b) select: candidate A locks+unlocks returning i64, candidate B sleeps
            var sel_val: i64 = 0;
            select {
                v = lock_read_unlock(m^) => {
                    sel_val = v;
                },
                _ = task.sleep_ms(20) => {
                    sel_val = -1;
                },
            }
            if sel_val != 10 { return 2; }

            // c) pinned `!Send` go task locks+unlocks returning i64
            let t = go {
                let c = cell.get();
                return c + lock_read_unlock(m^);
            };
            if t.wait() != 15 { return 3; }

            return 0;
        },
        .err(_) => { return 9; },
    };
}
"#;
    run_dual_native(
        &dir,
        "synconly_acquire_and_release_in_branch_ok",
        pos_src,
        0,
    );

    let _ = std::fs::remove_dir_all(&dir);
}
