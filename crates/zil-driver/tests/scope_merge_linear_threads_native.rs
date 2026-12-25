//! Dual-backend native acceptance tests for merge blocks (`@g { ... }`),
//! linear types (`impl Linear`, `fn abandon(self)`, `?Linear`, `for`-`close`),
//! `Cell<T>` interior mutability, and cross-thread `Send`/`Share` enforcement
//! (`zil_scope.md §5.1, §8.2, §9, §12`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-scope-mlt-{name}-{}", std::process::id()));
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

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    // Verify `body_structured::build_structured_module` parses emitted LLVM IR cleanly
    // for standalone single-file programs that do not import stdlib modules.
    if !src.contains("import std.") {
        let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
            .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
        let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
            .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
        let verified = zil_check::check_module(
            lowered.module,
            &cert,
            zil_check::CheckBudget { steps: 300_000 },
        )
        .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
        let ir = zil_backend_llvm::emit_verified_body(&verified, true)
            .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
        zil_backend_llvm::build_structured_module(
            &ir,
            &zil_base::TargetProfile::host_llvm().triple,
            "test-fp",
        )
        .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));
    }

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, expected_needle: Option<&str>) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for {label}, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().all(|d| d.phase != Phase::Parse),
        "negative test {label} failed at Parse instead of semantic/verify phase: {:?}",
        report.diagnostics
    );
    if let Some(needle) = expected_needle {
        let joined = report
            .diagnostics
            .iter()
            .map(|d| format!("{}: {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.to_lowercase().contains(&needle.to_lowercase()),
            "expected diagnostic containing `{needle}` for {label}, got:\n{joined}"
        );
    }
}

// =========================================================================
// Positive dual-backend native tests
// =========================================================================

#[test]
fn native_merge_block_commit_and_nested_merge() {
    let dir = temp_dir("native-merge-commit");
    let src = r#"
struct Node {
    val: i32,
    next: Node@?,
}

struct @Graph {
    root: Node@?,
}

fn main() -> i32 {
    var g = Graph { root: Option.None };
    let pair = all: @g {
        let left = @all {
            let n1 = (Node { val: 10, next: Option.None })@;
            n1
        };
        let right = @all {
            let n2 = (Node { val: 32, next: Option.None })@;
            n2
        };
        (left, right)
    };
    let a = pair.0;
    let b = pair.1;
    a.next = Option.Some(b);
    g.root = Option.Some(a);
    g.root match {
        Option.Some(r) => {
            r.next match {
                Option.Some(n) => { return r.val + n.val; }
                Option.None() => { return 1; }
            }
        }
        Option.None() => { return 2; }
    };
}
"#;
    run_dual_native(&dir, "native_merge_commit", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compact_merge_block_u32_commit_and_rollback() {
    let dir = temp_dir("compact-merge");
    let src = r#"
struct Item {
    id: i32,
    log: i32~&,
}

impl Drop for Item {
    fn drop(self: Self~) {
        unsafe {
            let prev = self.log.*;
            self.log.* = prev * 10 + self.id;
        }
    }
}

struct @CompactPool: u32 {
    head: Item@?,
}

impl !Send for CompactPool {}
impl !Share for CompactPool {}

fn fail_step() -> i32!i32 {
    return .err(9);
}

fn try_stage(p: CompactPool~, log: i32~&) -> i32!i32 {
    let h = @p {
        let a = (Item { id: 1, log: log })@;
        let b = (Item { id: 2, log: log })@;
        let _ = fail_step()!;
        a
    };
    return .ok(h.id);
}

fn main() -> i32 {
    var log: i32 = 0;
    let log_ptr: i32~& = log.~&;
    var p = CompactPool { head: Option.None };
    let committed = @p {
        let c = (Item { id: 3, log: log_ptr })@;
        c
    };
    p.head = Option.Some(committed);
    let r = try_stage(p~, log_ptr);
    var err_ok: i32 = 0;
    r match {
        .ok(_) => { err_ok = 0; }
        .err(e) => { err_ok = e; }
    };
    // Rollback must have run LIFO dtors for b(2) then a(1) => log == 21, while c(3) stays alive!
    let after_rb = log;
    var cid: i32 = 0;
    p.head match {
        Option.Some(h) => { cid = h.id; }
        Option.None() => { cid = 0; }
    };
    if err_ok == 9 && after_rb == 21 && cid == 3 {
        return 42;
    }
    return 1;
}
"#;
    run_dual_native(&dir, "compact_merge", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn native_merge_block_nested_rollback_runs_inner_committed_dtors_lifo() {
    let dir = temp_dir("nested-rollback");
    let src = r#"
struct Tracked {
    tag: i32,
    log: i32~&,
}

impl Drop for Tracked {
    fn drop(self: Self~) {
        unsafe {
            let prev = self.log.*;
            self.log.* = prev * 10 + self.tag;
        }
    }
}

struct @Arena {
    dummy: i32,
}

impl !Send for Arena {}
impl !Share for Arena {}

fn fail_now() -> i32!i32 {
    return .err(7);
}

fn run_nested(a: Arena~, log: i32~&) -> i32!i32 {
    let _ = all: @a {
        let _left = @all {
            let x = (Tracked { tag: 1, log: log })@;
            let y = (Tracked { tag: 2, log: log })@;
            (x, y)
        };
        let _mid = (Tracked { tag: 3, log: log })@;
        let _ = fail_now()!;
        0
    };
    return .ok(1);
}

fn main() -> i32 {
    var log: i32 = 0;
    let log_ptr: i32~& = log.~&;
    var a = Arena { dummy: 0 };
    let res = run_nested(a~, log_ptr);
    var ok_err: i32 = 0;
    res match {
        .ok(_) => { ok_err = 0; }
        .err(e) => { ok_err = e; }
    };
    // Inner @all committed (1, 2) into `all`, then `all` placed 3, then rolled back:
    // LIFO order across `all` is 3 -> 2 -> 1 => log == 321.
    if ok_err == 7 && log == 321 {
        return 42;
    }
    return 1;
}
"#;
    run_dual_native(&dir, "nested_rollback", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lexical_merge_block_captures_covering_borrow() {
    let dir = temp_dir("lexical-merge-ok");
    let src = r#"
fn main() -> i32 {
    let x: i32 = 42;
    var out: i32 = 0;
    blk: {
        let h = @blk {
            let p = (x^)@;
            p
        };
        out = h.*.*;
    }
    return out;
}
"#;
    run_dual_native(&dir, "lexical_merge_ok", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn linear_type_consume_abandon_forwarding_and_merge_return() {
    let dir = temp_dir("linear-full");
    let src = r#"
struct Txn {
    id: i32,
    abandoned: Cell<i32>^,
}

impl Txn {
    fn commit(self) -> i32 {
        return self.id;
    }
}

impl Linear for Txn {
    fn abandon(self) {
        let prev = self.abandoned.get();
        self.abandoned.set(prev + self.id);
    }
}

struct Wrap<T: ?Linear> {
    inner: T,
}

struct @Scratch {
    n: i32,
}

fn fail_err() -> i32!i32 {
    return .err(1);
}

fn linear_propagate(log: Cell<i32>^) -> i32!i32 {
    let tx = Txn { id: 10, abandoned: log };
    let _ = fail_err()!;
    return .ok(tx.commit());
}

fn linear_none_return(log: Cell<i32>^) -> i32? {
    let w = Wrap { inner: Txn { id: 20, abandoned: log } };
    let _opt = Option.Some(Txn { id: 5, abandoned: log });
    return Option.None;
}

fn linear_merge_transfer(log: Cell<i32>^) -> Txn {
    var s = Scratch { n: 0 };
    @s {
        let _tmp = (123)@;
        let tx = Txn { id: 7, abandoned: log };
        return tx;
    }
    return Txn { id: 99, abandoned: log };
}

fn main() -> i32 {
    let log = Cell.new(0);
    let r1 = linear_propagate(log^);
    var r1_err: i32 = 0;
    r1 match {
        .ok(_) => { r1_err = 0; }
        .err(e) => { r1_err = e; }
    };
    let r2 = linear_none_return(log^);
    var r2_none: i32 = 0;
    r2 match {
        Option.Some(_) => { r2_none = 0; }
        Option.None() => { r2_none = 1; }
    };
    let tx3 = linear_merge_transfer(log^);
    let c3 = tx3.commit();
    // abandoned == 10 + 20 + 5 == 35, c3 == 7 => 35 + 7 == 42
    if r1_err == 1 && r2_none == 1 && log.get() == 35 && c3 == 7 {
        return 42;
    }
    return 1;
}
"#;
    run_dual_native(&dir, "linear_full", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn for_loop_close_runs_on_natural_break_and_propagate() {
    let dir = temp_dir("for-close");
    let src = r#"
import std.iter;

struct CounterIter {
    cur: i32,
    max: i32,
    closed: Cell<i32>^,
}

impl CounterIter {
    fn next(self: Self~) -> i32? {
        if self.cur < self.max {
            let v = self.cur;
            self.cur = self.cur + 1;
            return Option.Some(v);
        }
        return Option.None;
    }
}

impl iter.Close for CounterIter {
    fn close(self: Self) {
        self.closed.set(self.closed.get() + 10);
    }
}

impl Linear for CounterIter {
    fn abandon(self) {
        self.closed.set(self.closed.get() + 1000);
    }
}

fn fail_now() -> i32!i32 {
    return .err(1);
}

fn test_propagate(closed: Cell<i32>^) -> i32!i32 {
    let it = CounterIter { cur: 0, max: 5, closed: closed };
    for x in it {
        if x == 1 {
            let _ = fail_now()!;
        }
    }
    return .ok(0);
}

fn main() -> i32 {
    let closed = Cell.new(0);
    var sum: i32 = 0;
    // 1. Natural exhaustion -> +10
    let it1 = CounterIter { cur: 1, max: 4, closed: closed^ };
    for x in it1 {
        sum = sum + x;
    }
    // 2. Early break -> +10
    let it2 = CounterIter { cur: 0, max: 10, closed: closed^ };
    for x in it2 {
        if x == 2 {
            break;
        }
        sum = sum + x;
    }
    // 3. `!` propagation -> close runs (+10), NOT abandon (+1000)!
    let r = test_propagate(closed^);
    var err_ok: i32 = 0;
    r match {
        .ok(_) => { err_ok = 0; }
        .err(e) => { err_ok = e; }
    };
    // sum == (1+2+3) + (0+1) == 7; closed == 30; err_ok == 1
    if sum == 7 && closed.get() == 30 && err_ok == 1 {
        return 42;
    }
    return 1;
}
"#;
    run_dual_native(&dir, "for_close", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cell_interior_mutability_and_send_thread_scope() {
    let dir = temp_dir("cell-and-threads");
    let src = r#"
struct Counter {
    val: Cell<i32>,
}

struct @LocalBag {
    head: Counter@?,
}

impl !Share for LocalBag {}

fn worker(x: i32) -> i32 {
    return x + 12;
}

fn main() -> i32 {
    var bag = LocalBag { head: Option.None };
    let c = (Counter { val: Cell.new(10) })@bag;
    bag.head = Option.Some(c);
    let old = c.val.replace(20);
    c.val.set(old + c.val.get());
    let local_sum = c.val.get();
    let w_res = blocking(() => worker(local_sum));
    if w_res == 42 {
        return 42;
    }
    return 1;
}
"#;
    run_dual_native(&dir, "cell_and_threads", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

// =========================================================================
// Negative SafeReject tests (§12 & §5.1, §8.2, §9)
// =========================================================================

#[test]
fn reject_merge_block_on_shared_scope_ref() {
    // §12 L512: 只持有 g^ 时进入 @g { ... } -> 拒绝
    let dir = temp_dir("reject-merge-shared");
    let src = r#"
struct @Graph {
    n: i32,
}

fn bad(g: Graph^) -> i32 {
    let h = @g {
        let p = (7)@;
        p
    };
    return h.*;
}
"#;
    expect_safe_reject(&dir, "reject_merge_shared", src, Some("shared"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_merge_block_storing_lane_ptr_into_parent_slot() {
    // §12 L513: 并入块内把 T@lane 存入 g 的槽 -> 拒绝
    let dir = temp_dir("reject-merge-store-parent");
    let src = r#"
struct Node {
    val: i32,
    next: Node@?,
}

struct @Graph {
    root: Node@?,
}

fn main() -> i32 {
    var g = Graph { root: Option.None };
    let old = (Node { val: 1, next: Option.None })@g;
    g.root = Option.Some(old);
    @g {
        let fresh = (Node { val: 2, next: Option.None })@;
        old.next = Option.Some(fresh);
        ()
    }
    return 0;
}
"#;
    expect_safe_reject(&dir, "reject_merge_store_parent", src, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_merge_block_returning_local_borrow() {
    // §12 L514: 并入块交出借自块内局部值的引用 -> 拒绝
    let dir = temp_dir("reject-merge-local-borrow");
    let src = r#"
struct @Graph {
    n: i32,
}

fn main() -> i32 {
    var g = Graph { n: 0 };
    let r = @g {
        let local_val: i32 = 9;
        local_val^
    };
    return r.*;
}
"#;
    expect_safe_reject(&dir, "reject_merge_local_borrow", src, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_lexical_merge_capturing_shorter_local_borrow() {
    // §12 L535: g: { blk: { let x = 1; @g { let h = (x^)@; () } } } -> 拒绝
    let dir = temp_dir("reject-lexical-merge-borrow");
    let src = r#"
fn main() -> i32 {
    g: {
        blk: {
            let x: i32 = 1;
            @g {
                let _h = (x^)@;
                ()
            }
        }
    }
    return 0;
}
"#;
    expect_safe_reject(&dir, "reject_lexical_merge_borrow", src, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_unconsumed_linear_on_normal_exit() {
    // §12 L541: 线性值在正常路径上未消费就离域 -> 拒绝
    let dir = temp_dir("reject-linear-normal");
    let src = r#"
struct Txn {
    id: i32,
}

impl Linear for Txn {
    fn abandon(self) {}
}

fn main() -> i32 {
    let _t = Txn { id: 1 };
    return 0;
}
"#;
    expect_safe_reject(&dir, "reject_linear_normal", src, Some("linear"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_unconsumed_linear_on_merge_normal_return() {
    // §12 L543: 并入块内 let t = begin() 后成功 return ()，t 未消费 -> 拒绝
    let dir = temp_dir("reject-linear-merge-return");
    let src = r#"
struct Txn {
    id: i32,
}

impl Linear for Txn {
    fn abandon(self) {}
}

struct @Graph {
    n: i32,
}

fn bad() {
    var g = Graph { n: 0 };
    @g {
        let _t = Txn { id: 1 };
        return;
    };
}
"#;
    expect_safe_reject(&dir, "reject_linear_merge_return", src, Some("linear"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_for_break_on_linear_iter_without_close() {
    // §12 L546: 线性迭代器未定义 close 时 break -> 拒绝
    let dir = temp_dir("reject-linear-for-break");
    let src = r#"
struct LinIter {
    cur: i32,
}

impl LinIter {
    fn next(self: Self~) -> i32? {
        if self.cur < 3 {
            let v = self.cur;
            self.cur = self.cur + 1;
            return Option.Some(v);
        }
        return Option.None;
    }
}

impl Linear for LinIter {
    fn abandon(self) {}
}

fn main() -> i32 {
    let it = LinIter { cur: 0 };
    for x in it {
        if x == 1 {
            break;
        }
    }
    return 0;
}
"#;
    expect_safe_reject(&dir, "reject_linear_for_break", src, Some("linear"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_unconsumed_linear_wrapper_on_normal_exit() {
    // §12 L547: 以线性类型实例化的包装类型在正常路径未消费 -> 拒绝
    let dir = temp_dir("reject-linear-wrapper");
    let src = r#"
struct Txn {
    id: i32,
}

impl Linear for Txn {
    fn abandon(self) {}
}

struct Wrap<T: ?Linear> {
    val: T,
}

fn main() -> i32 {
    let _w = Wrap { val: Txn { id: 1 } };
    return 0;
}
"#;
    expect_safe_reject(&dir, "reject_linear_wrapper", src, Some("linear"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_placing_linear_value_in_scope() {
    // §5.1: 线性值不能用 @ 安置 -> 拒绝
    let dir = temp_dir("reject-linear-place");
    let src = r#"
struct Txn {
    id: i32,
}

impl Linear for Txn {
    fn abandon(self) {}
}

struct @Graph {
    n: i32,
}

fn main() -> i32 {
    var g = Graph { n: 0 };
    let _h = (Txn { id: 1 })@g;
    return 0;
}
"#;
    expect_safe_reject(&dir, "reject_linear_place", src, Some("linear"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_linear_type_in_unbounded_generic() {
    // §5.1: 泛型参数默认排除线性类型，写 T: ?Linear 才接受 -> 拒绝
    let dir = temp_dir("reject-linear-generic");
    let src = r#"
struct Txn {
    id: i32,
}

impl Txn {
    fn commit(self) -> i32 { return self.id; }
}

impl Linear for Txn {
    fn abandon(self) {}
}

fn id<T>(x: T) -> T {
    return x;
}

fn main() -> i32 {
    let t = id(Txn { id: 1 });
    return t.commit();
}
"#;
    expect_safe_reject(&dir, "reject_linear_generic", src, Some("?Linear"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_placing_cell_into_share_scope() {
    // §12 L532: 把 Cell<i32> 安置进满足 Share 的 struct @S -> 拒绝
    let dir = temp_dir("reject-cell-in-share-scope");
    let src = r#"
struct @ShareGraph {
    n: i32,
}

fn main() -> i32 {
    var g = ShareGraph { n: 0 };
    let _h = (Cell.new(1))@g;
    return 0;
}
"#;
    expect_safe_reject(&dir, "reject_cell_in_share_scope", src, Some("Share"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_sharing_cell_ref_across_blocking_thread() {
    // §12 L533: 共享借用 Cell 字段后跨线程传递 -> 拒绝
    let dir = temp_dir("reject-cell-ref-thread");
    let src = r#"
fn worker(c: Cell<i32>^) -> i32 {
    return c.get();
}

fn main() -> i32 {
    let cell = Cell.new(5);
    let r1 = blocking(() => worker(cell^));
    return r1;
}
"#;
    expect_safe_reject(&dir, "reject_cell_ref_thread", src, Some("Send"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_sending_not_send_struct_across_blocking_thread() {
    // §9: impl !Send for LocalOnly {} 不可跨线程发送 -> 拒绝
    let dir = temp_dir("reject-not-send-thread");
    let src = r#"
struct LocalOnly {
    v: i32,
}

impl !Send for LocalOnly {}

fn worker(x: LocalOnly) -> i32 {
    return x.v;
}

fn main() -> i32 {
    let lo = LocalOnly { v: 7 };
    let r1 = blocking(() => worker(lo));
    return r1;
}
"#;
    expect_safe_reject(&dir, "reject_not_send_thread", src, Some("Send"));
    let _ = std::fs::remove_dir_all(&dir);
}
