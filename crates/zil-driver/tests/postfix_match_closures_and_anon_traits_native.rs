//! End-to-end dual-backend native execution and SafeReject tests for ZIL 0.10:
//! - Pipeline RHS unary callable semantics (`PP03` / `PP04`) and chaining with postfix `match`
//! - Postfix `value match { ... }` expressions, arm `ValueBlock`s, drop order, and legacy rejections
//! - Unified closure protocol `Fn^` / `Fn~` / `Fn`, callee-local `var` parameters, borrow forwarding,
//!   and function pointers satisfying `Fn^`
//! - Prefix `#Trait` anonymous static generic parameters and general opaque static return types
//!   (including non-callable multi-bound traits and `for`-loop `std.iter.Close` preservation)

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zil-010-{name}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&path, src).expect("write source");
    path
}

fn build_and_run_dual(dir: &Path, entry: &Path) -> i32 {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }

    let mut expected_code = None;
    for (label, backend, opt) in configs {
        let exe = dir.join(format!("bin-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr ({label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let code = out.status.code().unwrap_or(-1);
        if let Some(prev) = expected_code {
            assert_eq!(code, prev, "exit code mismatch on {label}");
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend ran")
}

fn check_rejected(dir: &Path, name: &str, src: &str, expected_code_prefix: &str) {
    let entry = write_source(dir, &format!("{name}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected `{name}` to be SafeReject, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with(expected_code_prefix)),
        "expected diagnostic starting with `{expected_code_prefix}` for `{name}`, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn pipeline_rhs_unary_callable_and_chaining_native() {
    let dir = temp_dir("pipeline-rhs");
    let src = r#"
fn inc(x: i32) -> i32 => x + 1;
fn double(x: i32) -> i32 => x * 2;
fn make_adder(k: i32) -> #Fn^(i32) -> i32 {
    return move (x: i32) => x + k;
}

fn main() -> i32 {
    // PP04: RHS `make_adder(3)` evaluates to a unary callable and receives `1`.
    let a = 1 |> make_adder(3);
    if a != 4 {
        return 1;
    }

    // Left-associative chaining mixing `|>` and postfix `match` at equal precedence.
    let b = 1 |> inc match {
        2 => 10,
        _ => 0,
    } |> double;
    if b != 20 {
        return 2;
    }

    // Chaining a second postfix `match` after another pipe.
    let c = 3 |> make_adder(2) |> double match {
        10 => 42,
        _ => 99,
    };
    if c != 42 {
        return 3;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    // PP03: pipe does NOT auto-insert into a multi-arg call `add(2)`.
    check_rejected(
        &dir,
        "pipe_no_auto_insert",
        r#"
fn add(a: i32, b: i32) -> i32 => a + b;
fn main() -> i32 {
    return 1 |> add(2);
}
"#,
        "E-CALL-ARITY",
    );

    // PP05: pipe does NOT auto-spread tuple arguments.
    check_rejected(
        &dir,
        "pipe_no_tuple_spread",
        r#"
fn add(a: i32, b: i32) -> i32 => a + b;
fn main() -> i32 {
    return (1, 2) |> add;
}
"#,
        "E-PIPE-NOT-UNARY",
    );
}

#[test]
fn postfix_match_expressions_drop_order_and_rejections_native() {
    let dir = temp_dir("postfix-match");
    let src = r#"
enum Choice {
    Left(i32),
    Right(i32),
}

struct Num {
    v: i32,
}

impl Num {
    fn doubled(self^) -> i32 => self.v * 2;
}

struct Tracked<@c> {
    drops: AtomicI32^c,
    id: i32,
}

impl<@c> Drop for Tracked<@c> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.drops, self.id, MemoryOrder.SeqCst);
    }
}

fn eval_early_return(flag: bool) -> i32 {
    let v = flag match {
        true => {
            return 77;
        },
        false => {
            let base = 10;
            base + 5
        },
    };
    return v + 1;
}

fn main() -> i32 {
    let c1 = Choice.Left(4);
    let c2 = Choice.Right(7);

    // Expression position with arithmetic precedence and parenthesized method call.
    let n1 = 1 + (c1 match {
        Choice.Left(v) => v + 2,
        Choice.Right(v) => v * 3,
    }) * 2;
    if n1 != 13 {
        return 1;
    }

    let n2 = (c2 match {
        Choice.Left(v) => Num { v: v },
        Choice.Right(v) => Num { v: v + 3 },
    }).doubled();
    if n2 != 20 {
        return 2;
    }

    // Multiline postfix match + ValueBlock with local binding and defer.
    let drop_sum = AtomicI32.new(0);
    var defer_acc = 0;
    inner: {
        let chosen = true
            match {
                true => {
                    defer {
                        defer_acc += 5;
                    }
                    let temp = Tracked { drops: drop_sum^, id: 10 };
                    let res = Tracked { drops: drop_sum^, id: 3 };
                    // `temp` drops when arm ValueBlock exits (+10), `res` moves out.
                    res
                },
                false => Tracked { drops: drop_sum^, id: 100 },
            };
        // Only `temp` (10) has dropped so far; `defer` ran on ValueBlock exit (+5).
        if atomic_load_ordered(drop_sum^, MemoryOrder.SeqCst) != 10 {
            return 3;
        }
        if defer_acc != 5 {
            return 4;
        }
        if chosen.id != 3 {
            return 5;
        }
    }
    // `chosen` dropped when enclosing block exited (+3 => 13).
    if atomic_load_ordered(drop_sum^, MemoryOrder.SeqCst) != 13 {
        return 6;
    }

    if eval_early_return(true) != 77 || eval_early_return(false) != 16 {
        return 7;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    // Prefix `match` is retired in 0.10.
    check_rejected(
        &dir,
        "legacy_prefix_match",
        r#"
fn main() -> i32 {
    let x = 1;
    match x {
        1 => { return 0; }
        _ => { return 1; }
    }
}
"#,
        "E-PARSE-LEGACY-MATCH",
    );

    // Non-exhaustive postfix match expression is rejected.
    check_rejected(
        &dir,
        "non_exhaustive_postfix_match",
        r#"
fn main() -> i32 {
    let flag = true;
    return flag match {
        true => 0,
    };
}
"#,
        "E-MATCH-NONEXHAUSTIVE",
    );

    // Incompatible arm types are rejected.
    check_rejected(
        &dir,
        "arm_type_mismatch",
        r#"
fn main() -> i32 {
    let x = true match {
        true => 1,
        false => true,
    };
    return x;
}
"#,
        "E-TYPE-MISMATCH",
    );

    // Scrutinee moved by postfix match cannot be used afterwards.
    check_rejected(
        &dir,
        "use_after_move_scrutinee",
        r#"
struct Own { v: i32, }
impl Drop for Own {
    fn drop(self~) {}
}
enum Wrap { One(Own), }
fn main() -> i32 {
    let w = Wrap.One(Own { v: 1 });
    let a = w match {
        Wrap.One(o) => o.v,
    };
    let b = w match {
        Wrap.One(o) => o.v,
    };
    return a + b;
}
"#,
        "E-SAFETY-SOLVE",
    );
}

#[test]
fn unified_fn_protocol_var_params_borrow_forwarding_and_fnptr_native() {
    let dir = temp_dir("unified-fn-protocol");
    let src = r#"
struct Resource {
    val: i32,
}

impl Drop for Resource {
    fn drop(self~) {}
}

trait Applier {
    // Trait declaration does NOT mark `cb` as `var`; impl may bind locally with `var`.
    fn apply_twice(self^, cb: #Fn~(i32) -> i32) -> i32;
}

struct Runner {
    seed: i32,
}

impl Applier for Runner {
    fn apply_twice(self^, var cb: #Fn~(i32) -> i32) -> i32 {
        let a = cb(self.seed);
        let b = cb(self.seed + 1);
        return a + b;
    }
}

fn call_shared(cb: #Fn^(i32) -> i32, x: i32) -> i32 {
    return cb(x) + cb(x);
}

fn call_mut(var cb: #Fn~(i32) -> i32, x: i32) -> i32 {
    let a = cb(x);
    let b = cb(x + 1);
    return a + b;
}

fn forward_twice(var cb: #Fn~(i32) -> i32) -> i32 {
    let a = call_mut(cb~, 1);
    let b = call_mut(cb~, 2);
    return a + b;
}

fn call_once(cb: #Fn(i32) -> i32, x: i32) -> i32 {
    return cb(x);
}

fn bump_local(var x: i32) -> i32 {
    x += 5;
    return x;
}

fn plain_add_ten(x: i32) -> i32 => x + 10;

fn main() -> i32 {
    // 1. Subtyping Fn^ <: Fn~ <: Fn with read-only closure (shared ref, exclusive ref, by-value).
    let k = 3;
    var ro = (x: i32) => x + k;
    if call_shared(ro^, 2) != 10 {
        return 1;
    }
    if call_mut(ro^, 2) != 11 || call_mut(ro~, 2) != 11 {
        return 2;
    }
    if call_once(ro, 2) != 5 {
        return 3;
    }

    // 2. Borrow forwarding on Fn~ closure (scalar + Vec mutation across calls + two-level forwarding).
    var acc = 0;
    var items: Vec<i32> = Vec.new();
    var mut_cb = (x: i32) => {
        acc += x;
        items.push(x);
        return acc;
    };
    // Pass `mut_cb~` twice to `call_mut` and once to `call_once` (clamped, NOT moved!).
    let r1 = call_mut(mut_cb~, 2); // acc: 2, then 5 => 7
    let r2 = call_once(mut_cb~, 4); // acc: 9 => 9
    let runner = Runner { seed: 1 };
    let r3 = runner.apply_twice(mut_cb~); // acc: 10, then 12 => 22
    let r3b = forward_twice(mut_cb~); // acc: 13, 15, 17, 20 => (13+15)+(17+20) = 65
    // Caller still owns `mut_cb` and can invoke it directly!
    let r4 = mut_cb(8); // acc: 28
    if r1 != 7 || r2 != 9 || r3 != 22 || r3b != 65 || r4 != 28 {
        return 4;
    }
    if items.len() != 10 {
        return 5;
    }

    // 3. Consuming Fn closure (moves non-Copy Resource).
    let res = Resource { val: 40 };
    let consume = (x: i32) => {
        let taken = res;
        return taken.val + x;
    };
    if call_once(consume, 2) != 42 {
        return 6;
    }

    // 4. Plain `fn` item and `fn(i32) -> i32` function pointer satisfy Fn^ / Fn~ / Fn.
    if call_shared(plain_add_ten, 1) != 22 {
        return 7;
    }
    var fp: fn(i32) -> i32 = plain_add_ten;
    if call_shared(fp^, 2) != 24 || call_mut(fp~, 1) != 23 || call_once(fp, 5) != 15 {
        return 8;
    }

    // 5. Callee-local `var` on ordinary owned parameter.
    if bump_local(7) != 12 {
        return 9;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    // Calling `Fn~` on a non-`var` parameter is rejected.
    check_rejected(
        &dir,
        "non_var_fn_mut_param",
        r#"
fn bad(cb: #Fn~(i32) -> i32) -> i32 {
    return cb(1);
}
fn main() -> i32 => 0;
"#,
        "E-ASSIGN-IMMUTABLE",
    );

    // `var self` is rejected.
    check_rejected(
        &dir,
        "var_self_rejected",
        r#"
struct S { v: i32 }
impl S {
    fn bad(var self) -> i32 => self.v
}
fn main() -> i32 => 0
"#,
        "E-PARSE-VAR-SELF",
    );

    // Legacy `FnMut` and `FnOnce` are rejected.
    check_rejected(
        &dir,
        "legacy_fnmut_rejected",
        r#"
fn bad<F: FnMut(i32) -> i32>(var f: F) -> i32 => f(1)
fn main() -> i32 => 0
"#,
        "E-PARSE-LEGACY-CALLABLE",
    );
    check_rejected(
        &dir,
        "legacy_fnonce_rejected",
        r#"
fn bad<F: FnOnce(i32) -> i32>(f: F) -> i32 => f(1)
fn main() -> i32 => 0
"#,
        "E-PARSE-LEGACY-CALLABLE",
    );

    // `Fn~` closure cannot satisfy `#Fn^`.
    check_rejected(
        &dir,
        "fn_mut_cannot_satisfy_fn_shared",
        r#"
fn need_shared(cb: #Fn^(i32) -> i32) -> i32 => cb(1);
fn main() -> i32 {
    var x = 0;
    var cb = (n: i32) => {
        x += n;
        return x;
    };
    return need_shared(cb);
}
"#,
        "E-",
    );

    // Consuming `Fn` closure cannot satisfy `#Fn~` or be borrow-forwarded via `~` or `^`.
    check_rejected(
        &dir,
        "consuming_fn_not_fn_mut",
        r#"
struct Own { v: i32, }
impl Drop for Own { fn drop(self~) {} }
fn need_mut(var cb: #Fn~(i32) -> i32) -> i32 => cb(1);
fn main() -> i32 {
    let o = Own { v: 1 };
    let c = (x: i32) => {
        let taken = o;
        return taken.v + x;
    };
    return need_mut(c);
}
"#,
        "E-",
    );
    check_rejected(
        &dir,
        "consuming_fn_not_forwarded_by_mut_ref",
        r#"
struct Own { v: i32, }
impl Drop for Own { fn drop(self~) {} }
fn need_once(cb: #Fn(i32) -> i32) -> i32 => cb(1);
fn main() -> i32 {
    let o = Own { v: 1 };
    var c = (x: i32) => {
        let taken = o;
        return taken.v + x;
    };
    return need_once(c~);
}
"#,
        "E-",
    );

    // `Fn~` closure cannot be forwarded over shared `^`.
    check_rejected(
        &dir,
        "fn_mut_not_forwarded_by_shared_ref",
        r#"
fn need_mut(var cb: #Fn~(i32) -> i32) -> i32 => cb(1);
fn main() -> i32 {
    var x = 0;
    var c = (n: i32) => {
        x += n;
        return x;
    };
    return need_mut(c^);
}
"#,
        "E-",
    );

    // Aliasing conflict through borrow-forwarded closure is still caught by borrow checker.
    check_rejected(
        &dir,
        "borrow_forwarding_aliasing_conflict",
        r#"
fn run(var cb: #Fn~(i32) -> i32, r: i32^) -> i32 {
    return cb(r.*);
}
fn main() -> i32 {
    var acc = 1;
    var cb = (n: i32) => {
        acc += n;
        return acc;
    };
    return run(cb~, acc^);
}
"#,
        "E-",
    );

    // Cross-argument store mutation aliasing: `cb` holds a shared ref into `v2` alongside
    // mutating `v1`, and another argument mutates `v2` concurrently — must still be rejected!
    check_rejected(
        &dir,
        "borrow_forwarding_cross_arg_vec_aliasing",
        r#"
fn push_both(var cb: #Fn~(i32) -> i32, v2: Vec<i32>~) -> i32 {
    let a = cb(1);
    v2.push(2);
    return a;
}
fn main() -> i32 {
    var v1: Vec<i32> = Vec.new();
    var v2: Vec<i32> = Vec.new();
    v2.push(10);
    let elem = v2[0]^;
    var cb = (n: i32) => {
        v1.push(n);
        return elem.*;
    };
    let a = push_both(cb~, v2~);
    let b = cb(3);
    return a + b;
}
"#,
        "E-SAFETY-SOLVE",
    );
}

#[test]
fn anonymous_prefix_trait_inputs_and_opaque_returns_native() {
    let dir = temp_dir("anon-prefix-traits");
    let src = r#"
import std.iter;

trait Score {
    fn score(self^) -> i32;
}

trait Bonus {
    fn bonus(self^) -> i32;
}

struct Alpha {
    v: i32,
}

struct Beta {
    v: i32,
}

impl Score for Alpha {
    fn score(self^) -> i32 => self.v;
}

impl Bonus for Alpha {
    fn bonus(self^) -> i32 => self.v * 2;
}

impl Score for Beta {
    fn score(self^) -> i32 => self.v + 10;
}

// Two independent `#Score^` parameters may be instantiated with distinct concrete types.
fn pair_sum(a: #Score^, b: #Score^) -> i32 {
    return a.score() + b.score();
}

// Multi-bound parenthesized anonymous input.
fn total_score(x: (#Score + Bonus)^) -> i32 {
    return x.score() + x.bonus();
}

// Non-callable opaque return (single trait).
fn make_scorer(base: i32) -> #Score {
    return Beta { v: base };
}

// Non-callable opaque return (parenthesized multi-bound).
fn make_combo(base: i32) -> (#Score + Bonus) {
    return Alpha { v: base };
}

// Owning iterator implementing both `Iterator` and `Close`, returned as opaque `#Iterator<Item = i32>`.
struct TrackedRange<@c> {
    cur: i32,
    end: i32,
    closed: AtomicI32^c,
}

impl<@c> iter.Iterator for TrackedRange<@c> {
    type Item = i32;
    fn next(self~) -> Option<i32> {
        if self.cur >= self.end {
            return Option.None;
        }
        let v = self.cur;
        self.cur += 1;
        return Option.Some(v);
    }
}

impl<@c> iter.Close for TrackedRange<@c> {
    fn close(self) {
        let _ = atomic_fetch_add_ordered(self.closed, 1, MemoryOrder.SeqCst);
    }
}

fn make_tracked_iter<@c>(end: i32, closed: AtomicI32^c) -> #iter.Iterator<Item = i32> {
    return TrackedRange {
        cur: 0,
        end: end,
        closed: closed,
    };
}

fn main() -> i32 {
    let a = Alpha { v: 5 };
    let b = Beta { v: 7 };
    if pair_sum(a^, b^) != 22 {
        return 1;
    }
    if total_score(a^) != 15 {
        return 2;
    }

    // Non-callable opaque returns.
    let s = make_scorer(4);
    if s.score() != 14 {
        return 3;
    }
    let combo = make_combo(6);
    if combo.score() + combo.bonus() != 18 {
        return 4;
    }

    // Compile-time `#(...)` MetaEval remains unaffected.
    let ct = #(2 + 3 * 4);
    if ct != 14 {
        return 5;
    }

    // Opaque `#Iterator<Item = i32>` preserves `Close` on BOTH normal exit and early `break`.
    let closed_count = AtomicI32.new(0);
    var sum1 = 0;
    for x in make_tracked_iter(4, closed_count^) {
        sum1 += x;
    }
    if sum1 != 6 || atomic_load_ordered(closed_count^, MemoryOrder.SeqCst) != 1 {
        return 6;
    }

    var sum2 = 0;
    for x in make_tracked_iter(10, closed_count^) {
        sum2 += x;
        if x == 2 {
            break;
        }
    }
    if sum2 != 3 || atomic_load_ordered(closed_count^, MemoryOrder.SeqCst) != 2 {
        return 7;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    // Two distinct concrete return types for `-> #Score` are rejected.
    check_rejected(
        &dir,
        "opaque_return_mismatch",
        r#"
trait Score { fn score(self^) -> i32; }
struct A { v: i32, }
struct B { v: i32, }
impl Score for A { fn score(self^) -> i32 => self.v; }
impl Score for B { fn score(self^) -> i32 => self.v; }
fn bad(flag: bool) -> #Score {
    if flag {
        return A { v: 1 };
    }
    return B { v: 2 };
}
fn main() -> i32 => 0;
"#,
        "E-TYPE-MISMATCH",
    );

    // Concrete return type not implementing bound is rejected.
    check_rejected(
        &dir,
        "opaque_return_missing_bound",
        r#"
trait Score { fn score(self^) -> i32; }
struct Plain { v: i32, }
fn bad() -> #Score {
    return Plain { v: 1 };
}
fn main() -> i32 => 0;
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Diverging function with `-> #Score` has no concrete return type and is rejected.
    check_rejected(
        &dir,
        "opaque_return_no_concrete_path",
        r#"
trait Score { fn score(self^) -> i32; }
fn diverge() -> #Score {
    loop {}
}
fn main() -> i32 => 0;
"#,
        "E-TYPE-INFERENCE",
    );

    // Nested `#Trait` inside callable bound is rejected.
    check_rejected(
        &dir,
        "nested_anon_bound_in_callable",
        r#"
trait Score { fn score(self^) -> i32; }
fn bad(cb: #Fn^(#Score^) -> i32) -> i32 => 0;
fn main() -> i32 => 0;
"#,
        "E-ANON-BOUND-NESTED-FN",
    );

    // Unparenthesized multi-bound with postfix modifier `#A + B^` is rejected.
    check_rejected(
        &dir,
        "unparenthesized_multi_bound_ref",
        r#"
trait A { fn a(self^) -> i32; }
trait B { fn b(self^) -> i32; }
fn bad(x: #A + B^) -> i32 => x.a()
fn main() -> i32 => 0
"#,
        "E-PARSE-ANON-BOUND-PARENS",
    );

    // `#Trait` in struct field position is rejected.
    check_rejected(
        &dir,
        "anon_bound_in_struct_field",
        r#"
trait Score { fn score(self^) -> i32; }
struct Bad { item: #Score, }
fn main() -> i32 => 0;
"#,
        "E-ANON-BOUND-POS",
    );

    // Legacy `impl Trait` in type position is rejected.
    check_rejected(
        &dir,
        "legacy_impl_return_type",
        r#"
trait Score { fn score(self^) -> i32; }
struct A { v: i32 }
impl Score for A { fn score(self^) -> i32 => self.v }
fn bad() -> impl Score {
    return A { v: 1 }
}
fn main() -> i32 => 0
"#,
        "E-PARSE-LEGACY-IMPL-TYPE",
    );
}

#[test]
fn callee_local_var_param_keeps_incremental_export_signature_unchanged() {
    let dir = temp_dir("var-param-inc");
    let sem_cache = dir.join("sem-cache");

    let lib_v1 = r#"
pub fn compute(x: i32, cb: fn(i32) -> i32) -> i32 {
    return cb(x) + 1;
}
"#;
    let lib_v2 = r#"
pub fn compute(var x: i32, var cb: fn(i32) -> i32) -> i32 {
    x += 1;
    return cb(x);
}
"#;
    let main_src = r#"
import helper;
fn twice(v: i32) -> i32 => v * 2;
fn main() -> i32 {
    return helper.compute(20, twice);
}
"#;

    let helper_path = write_source(&dir, "helper.zil", lib_v1);
    let main_path = write_source(&dir, "main.zil", main_src);

    let mut session1 = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        semantic_cache: Some(sem_cache.clone()),
        ..CompileOptions::default()
    };
    let r1 = session1.compile_path(&main_path, &opts);
    assert_eq!(r1.status, ResultCategory::Success, "{:?}", r1.diagnostics);

    // Toggle `var` on both parameters of non-generic `helper.compute`: exported signature
    // fingerprint must remain identical, so `main` and `twice` are reused without re-typechecking.
    std::fs::write(&helper_path, lib_v2).expect("update helper.zil");
    let mut session2 = CompilationSession::new();
    let r2 = session2.compile_path(&main_path, &opts);
    assert_eq!(r2.status, ResultCategory::Success, "{:?}", r2.diagnostics);
    assert!(
        r2.reused_typeck_fns >= 2,
        "expected untouched dependent module functions (`twice`, `main`) to be reused when only callee-local `var` changed: reused_typeck_fns={}",
        r2.reused_typeck_fns
    );
}

#[test]
fn conformance_pipe_corpus_executes_and_rejects_per_spec() {
    let dir = temp_dir("conformance-pipe");
    let pipe_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/cases/pipe");

    // Executable `accept` cases in `conformance/pipe.json`:
    let run_cases = [
        ("PP01.zil", 4),
        ("PP02.zil", 12), // LHS `source(log~)` MUST execute strictly before RHS `target(log~)`.
        ("PP04.zil", 4),
        ("PP06.zil", 5),
        ("PP09.zil", 7),
        ("PP11.zil", 6),
    ];
    for (file, expected_exit) in run_cases {
        let src_path = pipe_dir.join(file);
        assert!(src_path.is_file(), "missing {}", src_path.display());
        let case_dir = dir.join(file.trim_end_matches(".zil"));
        std::fs::create_dir_all(&case_dir).expect("create case dir");
        let exit = build_and_run_dual(&case_dir, &src_path);
        assert_eq!(exit, expected_exit, "conformance pipe case {file}");
    }

    // Analyze-only `accept` case `PP13`:
    {
        let pp13 = pipe_dir.join("PP13.zil");
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &pp13,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "PP13 failed: {:?}",
            report.diagnostics
        );
    }

    // `reject` cases in `conformance/pipe.json` (exact diagnostic codes aligned with spec):
    let reject_cases = [
        ("PP03.zil", "E-CALL-ARITY"),
        ("PP05.zil", "E-PIPE-NOT-UNARY"),
        ("PP10.zil", "E-PARSE-PIPE-LAMBDA"),
        ("PP12.zil", "E-TYPE-MISMATCH"),
        ("PP14.zil", "E-TRY-NOT-ERROR"),
    ];
    for (file, expected_code) in reject_cases {
        let src_path = pipe_dir.join(file);
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &src_path,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "expected {file} to SafeReject, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        assert!(
            report.diagnostics.iter().any(|d| d.code == expected_code),
            "expected {file} exact diagnostic `{expected_code}`, got {:?}",
            report.diagnostics
        );
    }

    // Tuple spread (`PP07`) now executes end-to-end returning 5, while array spread (`PP08`)
    // safely rejects with `E-SPREAD-NOT-TUPLE` (`conformance/pipe.json`).
    {
        let pp07 = pipe_dir.join("PP07.zil");
        let case_dir = dir.join("PP07");
        std::fs::create_dir_all(&case_dir).expect("create PP07 dir");
        let exit = build_and_run_dual(&case_dir, &pp07);
        assert_eq!(exit, 5, "conformance pipe case PP07.zil");
    }
    {
        let pp08 = pipe_dir.join("PP08.zil");
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &pp08,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "expected PP08.zil to SafeReject (non-tuple spread), got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "E-SPREAD-NOT-TUPLE"),
            "expected PP08.zil diagnostic E-SPREAD-NOT-TUPLE, got {:?}",
            report.diagnostics
        );
    }

    // Closure-returning RHS must also preserve exact LHS-before-RHS evaluation order (12).
    let closure_order_src = r#"
fn source(log: i32~) -> i32 {
    log.* = log.* * 10 + 1;
    return 7;
}
fn target_closure(log: i32~) -> #Fn^(i32) -> i32 {
    log.* = log.* * 10 + 2;
    return (x: i32) => x;
}
fn main() -> i32 {
    var log = 0;
    let _ = source(log~) |> target_closure(log~);
    return log;
}
"#;
    let cl_entry = write_source(&dir, "pipe_closure_order.zil", closure_order_src);
    assert_eq!(build_and_run_dual(&dir, &cl_entry), 12);

    // P0-3 regression: synthetic pipe temporaries must NEVER shadow user locals named `__pipe_in_*`.
    let no_shadow_src = r#"
fn add_n(k: i32) -> #Fn^(i32) -> i32 {
    return move (x: i32) => x + k;
}
fn apply(__pipe_in_1: i32, __pipe_in_0: i32) -> i32 {
    let a = 2i32 |> add_n(__pipe_in_1);
    let b = (1i32 |> add_n(__pipe_in_0)) |> add_n(__pipe_in_1);
    return a + b;
}
fn main() -> i32 {
    // a = 2 + 40 = 42; b = (1 + 5) + 40 = 46; total = 88
    if apply(40, 5) != 88 {
        return 1;
    }
    return 0;
}
"#;
    let no_shadow_entry = write_source(&dir, "pipe_no_shadow.zil", no_shadow_src);
    assert_eq!(build_and_run_dual(&dir, &no_shadow_entry), 0);

    // Nested-closure and `go`-block pipeline temporary isolation regression:
    // inner closures restart `LocalId` numbering from 0/1 and MUST NOT clobber outer pipe temps.
    let nested_closure_pipe_src = r#"
fn inc(x: i32) -> i32 => x + 1;
fn apply_nested(x: i32) -> i32 {
    return x |> ((y: i32) => y |> inc);
}
fn apply_double_nested(x: i32) -> i32 {
    return x |> ((y: i32) => y |> ((z: i32) => z |> inc |> inc));
}
fn apply_go_nested(x: i32) -> i32 {
    return x |> ((y: i32) => {
        let t = go { return y |> inc; };
        return t.wait();
    });
}
fn main() -> i32 {
    if apply_nested(41) != 42 {
        return 1;
    }
    if apply_double_nested(40) != 42 {
        return 2;
    }
    if apply_go_nested(41) != 42 {
        return 3;
    }
    return 0;
}
"#;
    let nested_entry = write_source(&dir, "pipe_nested_closure.zil", nested_closure_pipe_src);
    assert_eq!(build_and_run_dual(&dir, &nested_entry), 0);
}

#[test]
fn pipe_preserves_suspend_summary_and_sync_enforcement() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{EffectiveSuspendCondition, ModuleInput, extract_effective_signature};

    let src = r#"
pub fn call_direct(cb: #Fn^(i32) -> i32, x: i32) -> i32 {
    return cb(x);
}

pub fn call_pipe(cb: #Fn^(i32) -> i32, x: i32) -> i32 {
    return x |> cb;
}

pub fn call_pipe_group(cb: #Fn^(i32) -> i32, x: i32) -> i32 {
    return x |> (cb);
}

pub fn choose_if<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    let f = if flag { a } else { b };
    return x |> f;
}

pub fn choose_match<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    let f = flag match {
        true => a,
        false => b,
    };
    return x |> f;
}

pub fn choose_match_pipe_direct<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return x |> (flag match {
        true => a,
        false => b,
    });
}

pub fn choose_match_call_direct<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return (flag match {
        true => a,
        false => b,
    })(x);
}

pub fn choose_if_pipe_direct<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return x |> (if flag { a } else { b });
}

pub fn choose_if_call_direct<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return (if flag { a } else { b })(x);
}

pub fn choose_match_block_same_name_ab_pipe<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return x |> (flag match {
        true => { let f = a; f },
        false => { let f = b; f },
    });
}

pub fn choose_match_block_same_name_ba_pipe<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return x |> (flag match {
        true => { let f = b; f },
        false => { let f = a; f },
    });
}

pub fn choose_match_block_same_name_ab_call<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return (flag match {
        true => { let f = a; f },
        false => { let f = b; f },
    })(x);
}

pub fn choose_match_block_same_name_ba_let<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    let cb = flag match {
        true => { let f = b; f },
        false => { let f = a; f },
    };
    return x |> cb;
}

pub fn choose_match_block_diff_name_ab_pipe<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, x: i32) -> i32 {
    return x |> (flag match {
        true => { let f = a; f },
        false => { let g = b; g },
    });
}

pub fn choose_if_block_same_name<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, c: F, x: i32) -> i32 {
    var cb = a;
    if flag {
        let f = b;
        cb = f;
    } else {
        let f = c;
        let _ = f;
    }
    return x |> cb;
}

pub fn choose_outer_assign_vs_shadow<F: Fn^(i32) -> i32>(flag: bool, a: F, b: F, c: F, x: i32) -> i32 {
    var cb = a;
    flag match {
        true => {
            let cb = c;
            let _ = cb;
        },
        false => {
            cb = b;
        },
    };
    return x |> cb;
}

fn async_inc(x: i32) -> i32 {
    let t = go { return x + 1; };
    return t.wait();
}

pub fn choose_local_closure_same_name_async_first(flag: bool, x: i32) -> i32 {
    return x |> (flag match {
        true => { let f = (n: i32) => async_inc(n); f },
        false => { let f = (n: i32) => n + 1; f },
    });
}

pub fn choose_local_closure_same_name_sync_first(flag: bool, x: i32) -> i32 {
    return x |> (flag match {
        true => { let f = (n: i32) => n + 1; f },
        false => { let f = (n: i32) => async_inc(n); f },
    });
}

pub fn call_async_via_pipe(x: i32) -> i32 {
    return x |> async_inc;
}
"#;
    let su = SourceUnit {
        file_id: FileId(0),
        module_id: ModuleId(0),
        path: "pipe_susp.zil".to_string(),
        text: src.to_string(),
    };
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let mods = vec![ModuleInput {
        path: "pipe_susp".to_string(),
        ast: &parsed.module,
        resolved_imports: None,
    }];
    let sig = extract_effective_signature(&mods, 0, src).expect("extract effective sig");

    let direct = sig.functions.get("call_direct").expect("call_direct");
    let pipe = sig.functions.get("call_pipe").expect("call_pipe");
    let pipe_grp = sig
        .functions
        .get("call_pipe_group")
        .expect("call_pipe_group");
    let expected_cond = vec![EffectiveSuspendCondition::CallableParam { param_index: 0 }];
    assert_eq!(direct.suspend_conditions, expected_cond);
    assert_eq!(
        pipe.suspend_conditions, direct.suspend_conditions,
        "x |> cb must produce the exact same suspend_conditions as cb(x)"
    );
    assert_eq!(
        pipe_grp.suspend_conditions, direct.suspend_conditions,
        "x |> (cb) must produce the exact same suspend_conditions as cb(x)"
    );

    // `match` / `if` selecting between callbacks — via local binding, direct invocation,
    // same-name branch locals in either arm order, or outer assignment vs local shadowing —
    // must preserve the exact invariant conditional suspend params.
    let expected_both = vec![
        EffectiveSuspendCondition::CallableParam { param_index: 1 },
        EffectiveSuspendCondition::CallableParam { param_index: 2 },
    ];
    for fn_name in [
        "choose_if",
        "choose_match",
        "choose_match_pipe_direct",
        "choose_match_call_direct",
        "choose_if_pipe_direct",
        "choose_if_call_direct",
        "choose_match_block_same_name_ab_pipe",
        "choose_match_block_same_name_ba_pipe",
        "choose_match_block_same_name_ab_call",
        "choose_match_block_same_name_ba_let",
        "choose_match_block_diff_name_ab_pipe",
        "choose_if_block_same_name",
        "choose_outer_assign_vs_shadow",
    ] {
        let f = sig.functions.get(fn_name).expect(fn_name);
        assert_eq!(
            f.suspend_conditions, expected_both,
            "`{fn_name}` must preserve both conditional suspend params"
        );
    }

    for fn_name in [
        "choose_local_closure_same_name_async_first",
        "choose_local_closure_same_name_sync_first",
    ] {
        let f = sig.functions.get(fn_name).expect(fn_name);
        assert!(
            f.may_suspend,
            "`{fn_name}` must propagate may_suspend regardless of arm order or same-name local `f`"
        );
    }

    let via_pipe = sig
        .functions
        .get("call_async_via_pipe")
        .expect("call_async_via_pipe");
    assert!(
        via_pipe.may_suspend,
        "x |> async_inc must propagate may_suspend"
    );

    // Runtime & sync-block enforcement for suspending pipe targets:
    let dir = temp_dir("pipe-async-sync");
    let ok_src = r#"
import std.task;
fn apply_pipe(cb: #Fn^(i32) -> i32, x: i32) -> i32 {
    return x |> cb;
}
fn main() -> i32 {
    let v = apply_pipe((n: i32) => {
        task.sleep_ms(1);
        return n + 5;
    }, 7);
    if v != 12 {
        return 1;
    }
    return 0;
}
"#;
    let ok_entry = write_source(&dir, "pipe_async_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_entry), 0);

    // Calling a suspending function through `|>` inside `sync { ... }` must be rejected.
    check_rejected(
        &dir,
        "pipe_async_in_sync_rejected",
        r#"
import std.task;
fn async_inc(x: i32) -> i32 {
    task.sleep_ms(1);
    return x + 1;
}
fn main() -> i32 {
    sync {
        let _ = 1 |> async_inc;
    }
    return 0;
}
"#,
        "E-",
    );

    // P1-2 regression: `(x: i32) => x |> cb` must derive identical capture modes (`Fn~`/`Fn`)
    // as `(x: i32) => cb(x)`.
    let pipe_capture_ok = r#"
struct Token { v: i32, }
impl Drop for Token { fn drop(self~) {} }
fn run_mut(var f: #Fn~(i32) -> i32) -> i32 => f(3) + f(4);
fn run_once(f: #Fn(i32) -> i32) -> i32 => f(5);
fn main() -> i32 {
    var acc = 10;
    var cb = (n: i32) => {
        acc += n;
        return acc;
    };
    var wrapped_mut = (x: i32) => x |> cb;
    let r1 = run_mut(wrapped_mut~); // 13 + 17 = 30
    let tok = Token { v: 7 };
    let once_cb = (n: i32) => {
        let t = tok;
        return t.v + n;
    };
    let wrapped_once = (x: i32) => x |> once_cb;
    let r2 = run_once(wrapped_once); // 7 + 5 = 12
    if r1 != 30 || r2 != 12 {
        return 1;
    }
    return 0;
}
"#;
    let cap_entry = write_source(&dir, "pipe_capture_ok.zil", pipe_capture_ok);
    assert_eq!(build_and_run_dual(&dir, &cap_entry), 0);

    // A closure invoking an `Fn~` capture through `|>` must NOT satisfy `#Fn^`.
    check_rejected(
        &dir,
        "pipe_capture_fn_mut_not_fn_shared",
        r#"
fn need_shared(cb: #Fn^(i32) -> i32) -> i32 => cb(1);
fn main() -> i32 {
    var acc = 0;
    var cb = (n: i32) => {
        acc += n;
        return acc;
    };
    let wrapped = (x: i32) => x |> cb;
    return need_shared(wrapped);
}
"#,
        "E-",
    );

    // A closure invoking a consuming `Fn` capture through `|>` must NOT satisfy `#Fn~`.
    check_rejected(
        &dir,
        "pipe_capture_fn_once_not_fn_mut",
        r#"
struct Token { v: i32, }
impl Drop for Token { fn drop(self~) {} }
fn need_mut(var cb: #Fn~(i32) -> i32) -> i32 => cb(1);
fn main() -> i32 {
    let tok = Token { v: 1 };
    let once_cb = (n: i32) => {
        let t = tok;
        return t.v + n;
    };
    var wrapped = (x: i32) => x |> once_cb;
    return need_mut(wrapped);
}
"#,
        "E-",
    );
}

#[test]
fn match_and_if_with_opaque_return_and_mutual_recursion_cycles() {
    let dir = temp_dir("match-opaque-return");
    let src = r#"
trait Score {
    fn score(self^) -> i32;
}

struct A {
    v: i32,
}

impl Score for A {
    fn score(self^) -> i32 => self.v;
}

fn make_match(flag: bool) -> #Score {
    return flag match {
        true => A { v: 1 },
        false => A { v: 2 },
    };
}

fn make_match_block(flag: bool) -> #Score {
    return flag match {
        true => {
            let t = A { v: 10 };
            t
        },
        false => A { v: 20 },
    };
}

fn make_match_early(flag: bool) -> #Score {
    return flag match {
        true => {
            return A { v: 3 };
        },
        false => A { v: 4 },
    };
}

fn make_if(flag: bool) -> #Score {
    return if flag { A { v: 5 } } else { A { v: 6 } };
}

fn main() -> i32 {
    if make_match(true).score() != 1 || make_match(false).score() != 2 {
        return 1;
    }
    if make_match_block(true).score() != 10 || make_match_block(false).score() != 20 {
        return 2;
    }
    if make_match_early(true).score() != 3 || make_match_early(false).score() != 4 {
        return 3;
    }
    if make_if(true).score() != 5 || make_if(false).score() != 6 {
        return 4;
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);

    // Mismatched concrete types across match arms in `-> #Score` must still be rejected.
    check_rejected(
        &dir,
        "match_opaque_return_mismatch",
        r#"
trait Score { fn score(self^) -> i32; }
struct A { v: i32, }
struct B { v: i32, }
impl Score for A { fn score(self^) -> i32 => self.v; }
impl Score for B { fn score(self^) -> i32 => self.v; }
fn bad(flag: bool) -> #Score {
    return flag match {
        true => A { v: 1 },
        false => B { v: 2 },
    };
}
fn main() -> i32 => 0;
"#,
        "E-TYPE-MISMATCH",
    );

    // Mutual recursion with no concrete base type must be deterministically rejected (`E-TYPE-INFERENCE`).
    check_rejected(
        &dir,
        "opaque_return_mutual_recursion_2",
        r#"
trait Score { fn score(self^) -> i32; }
fn f() -> #Score { return g(); }
fn g() -> #Score { return f(); }
fn main() -> i32 => 0;
"#,
        "E-TYPE-INFERENCE",
    );

    // 3-function indirect cycle must also be deterministically rejected.
    check_rejected(
        &dir,
        "opaque_return_mutual_recursion_3",
        r#"
trait Score { fn score(self^) -> i32; }
fn f() -> #Score { return g(); }
fn g() -> #Score { return h(); }
fn h() -> #Score { return f(); }
fn main() -> i32 => 0;
"#,
        "E-TYPE-INFERENCE",
    );
}

#[test]
fn effective_sig_tracks_anonymous_generic_and_opaque_return_bounds() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{
        EffectiveModuleSignature, EffectiveSigBreak, ModuleInput, check_effective_sig_compat,
        extract_effective_signature,
    };

    fn extract(src: &str) -> EffectiveModuleSignature {
        let su = SourceUnit {
            file_id: FileId(0),
            module_id: ModuleId(0),
            path: "pkg.zil".to_string(),
            text: src.to_string(),
        };
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
        let mods = vec![ModuleInput {
            path: "pkg".to_string(),
            ast: &parsed.module,
            resolved_imports: None,
        }];
        extract_effective_signature(&mods, 0, src).expect("extract effective sig")
    }

    let base = r#"
pub trait A { fn a(self^) -> i32; }
pub trait B { fn b(self^) -> i32; }
pub struct ImplAB { pub v: i32, }
impl A for ImplAB { fn a(self^) -> i32 => self.v; }
impl B for ImplAB { fn b(self^) -> i32 => self.v; }

pub fn process(x: #A^) -> i32 => x.a();
pub fn run_cb(var cb: #Fn~(i32) -> i32) -> i32 => cb(1);
pub fn make_ab() -> (#A + B) => ImplAB { v: 1 };
"#;

    // 1. Replacing `#A^` with `#B^` MUST break compatibility.
    let changed_trait = r#"
pub trait A { fn a(self^) -> i32; }
pub trait B { fn b(self^) -> i32; }
pub struct ImplAB { pub v: i32, }
impl A for ImplAB { fn a(self^) -> i32 => self.v; }
impl B for ImplAB { fn b(self^) -> i32 => self.v; }

pub fn process(x: #B^) -> i32 => x.b();
pub fn run_cb(var cb: #Fn~(i32) -> i32) -> i32 => cb(1);
pub fn make_ab() -> (#A + B) => ImplAB { v: 1 };
"#;
    let s_base = extract(base);
    let s_changed = extract(changed_trait);
    assert_ne!(
        s_base.fingerprint(),
        s_changed.fingerprint(),
        "changing `process(x: #A^)` to `process(x: #B^)` must change module effective signature fingerprint"
    );
    let b1 = check_effective_sig_compat(&s_base, &s_changed);
    assert!(
        b1.iter().any(
            |b| matches!(b, EffectiveSigBreak::SignatureMismatch { item, .. } if item == "process")
        ),
        "changing `process(x: #A^)` to `process(x: #B^)` must report SignatureMismatch, got: {b1:?}"
    );

    // 2. Tightening `#Fn~` -> `#Fn^` and dropping `B` from `-> (#A + B)` MUST both break compatibility
    //    and change the effective signature fingerprint.
    let tightened_and_dropped = r#"
pub trait A { fn a(self^) -> i32; }
pub trait B { fn b(self^) -> i32; }
pub struct ImplAB { pub v: i32, }
impl A for ImplAB { fn a(self^) -> i32 => self.v; }
impl B for ImplAB { fn b(self^) -> i32 => self.v; }

pub fn process(x: (#A + B)^) -> i32 => x.a();
pub fn run_cb(cb: #Fn^(i32) -> i32) -> i32 => cb(1);
pub fn make_ab() -> #A => ImplAB { v: 1 };
"#;
    let s_bad = extract(tightened_and_dropped);
    assert_ne!(
        s_base.fingerprint(),
        s_bad.fingerprint(),
        "changing generic/opaque bounds must change module effective signature fingerprint"
    );
    let opaque_only_changed = r#"
pub trait A { fn a(self^) -> i32; }
pub trait B { fn b(self^) -> i32; }
pub struct ImplAB { pub v: i32, }
impl A for ImplAB { fn a(self^) -> i32 => self.v; }
impl B for ImplAB { fn b(self^) -> i32 => self.v; }

pub fn process(x: #A^) -> i32 => x.a();
pub fn run_cb(var cb: #Fn~(i32) -> i32) -> i32 => cb(1);
pub fn make_ab() -> #B => ImplAB { v: 1 };
"#;
    let s_opaque_only = extract(opaque_only_changed);
    assert_ne!(
        s_base.fingerprint(),
        s_opaque_only.fingerprint(),
        "changing ONLY `-> (#A + B)` to `-> #B` must change module effective signature fingerprint"
    );
    let b2 = check_effective_sig_compat(&s_base, &s_bad);
    for fn_name in ["process", "run_cb", "make_ab"] {
        assert!(
            b2.iter()
                .any(|b| matches!(b, EffectiveSigBreak::SignatureMismatch { item, .. } if item == fn_name)),
            "expected SignatureMismatch for `{fn_name}`, got: {b2:?}"
        );
    }

    // 3. Equivalent named generic `<T: A>(x: T^)` + adding a private helper before `make_ab`
    //    (shifting FnRef indices) + relaxing `#Fn~` -> `#Fn` MUST stay compatible!
    let compat_refactor = r#"
pub trait A { fn a(self^) -> i32; }
pub trait B { fn b(self^) -> i32; }
pub struct ImplAB { pub v: i32, }
impl A for ImplAB { fn a(self^) -> i32 => self.v; }
impl B for ImplAB { fn b(self^) -> i32 => self.v; }

fn brand_new_private_helper() -> i32 => 99;
pub fn process<T: A>(x: T^) -> i32 => x.a();
pub fn run_cb(cb: #Fn(i32) -> i32) -> i32 => cb(1);
pub fn make_ab() -> (#A + B) => ImplAB { v: brand_new_private_helper() };
"#;
    let s_compat = extract(compat_refactor);
    let b3 = check_effective_sig_compat(&s_base, &s_compat);
    assert!(
        b3.is_empty(),
        "compatible signature refactor should report 0 breaks, got: {b3:?}"
    );
}
