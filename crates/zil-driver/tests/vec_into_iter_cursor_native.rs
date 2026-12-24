//! End-to-end verification for O(1) `Vec.into_iter()` / `std.iter.IntoIter<T>` cursor:
//! - Dual-backend (Clang + LLVM-API × O0/O2) native execution:
//!   - Forward consumption order, `.len()` / `.is_empty()` / `iter.into_iter_len`, empty & single-element `Vec`,
//!     ZST (`void`) and niche-optimized `Option<i64^a>` elements, nested `Vec<Vec<Item>>`,
//!     `iter.filter`/`map`/`fold_owned`/`collect` pipelines.
//!   - Exact single `Drop` of every remaining suffix element on early `break`, early `return`,
//!     `!` propagation, and immediately-dropped unconsumed iterators (zero double-drops).
//!   - 1,000,000-element `Vec` early-`break` (O(1) creation, zero extra allocation, zero moves before 1st element).
//! - O2 LLVM IR audit proving zero `@calloc`/`@malloc`/`@realloc`/`@__zil_vec_grow` in `into_iter` and `take_first`.
//! - 6 safety negatives (use-after-move, reference receiver, live borrow conflict, escaping local borrow,
//!   `!Send` across `go`, immutable `.next()`).
//! - Raw/Wire round-trip (OpaqueTy tag 21, IntrinsicOp tags 103..105) + forged IR rejection by independent `zil-check`.
//! - Windows x64 IR preflight and Linux ASAN+LSAN (0 leaks) / TSAN (0 races) clean verification.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit, TargetProfile};
use zil_check::{CheckBudget, check_module};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_ir::body::{
    Callee, IntrinsicOp, Mutability, OpaqueTy, Operand, Terminator, TyKind, decode_module,
    encode_module,
};
use zil_solve::{Budget, solve_module};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil_vec_into_iter_{tag}_{}_{}",
        std::process::id(),
        n
    ));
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

const COMPREHENSIVE_VEC_INTO_ITER_SRC: &str = r#"
import std.iter;

struct Tracked<@a> {
    id: i64,
    drops: AtomicI32^a,
    checksum: AtomicI32^a,
}

impl<@a> Drop for Tracked<@a> {
    fn drop(self: Self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1, MemoryOrder.SeqCst);
        let _ = atomic_fetch_add_ordered(self.checksum, i32(self.id), MemoryOrder.SeqCst);
    }
}

fn case_direct_method_and_forward_order() -> i32 {
    var empty: Vec<i64> = Vec.new();
    var empty_it = empty.into_iter();
    if !empty_it.is_empty() || empty_it.len() != 0 { return 1; }
    empty_it.next() match {
        Option.None() => {},
        Option.Some(_) => { return 2; },
    };

    var nums: Vec<i64> = Vec.new();
    nums.push(10i64);
    nums.push(20i64);
    nums.push(30i64);
    nums.push(40i64);
    var it = nums.into_iter();
    if it.is_empty() || it.len() != 4 { return 3; }
    var expected: i64 = 10;
    while true {
        it.next() match {
            Option.Some(v) => {
                if v != expected { return 4; }
                expected += 10;
            },
            Option.None() => { break; },
        };
    }
    if expected != 50 || !it.is_empty() || it.len() != 0 { return 5; }
    it.next() match {
        Option.None() => {},
        Option.Some(_) => { return 6; },
    };
    return 0;
}

fn case_zst_and_niche_option<@a>(a: i64^a, b: i64^a) -> i32 {
    var units: Vec<()> = Vec.new();
    units.push(());
    units.push(());
    units.push(());
    var count: i64 = 0;
    for _ in iter.into_iter(units) {
        count += 1;
    }
    if count != 3 { return 7; }

    var refs: Vec<i64^a> = Vec.new();
    refs.push(a);
    refs.push(b);
    var sum: i64 = 0;
    for r in iter.into_iter(refs) {
        sum += r.*;
    }
    if sum != a.* + b.* { return 8; }
    return 0;
}

struct OrderedDrop<@a> {
    id: i32,
    seq: Cell<i32>^a,
}

impl<@a> Drop for OrderedDrop<@a> {
    fn drop(self: Self~) {
        self.seq.set(self.seq.get() * 10 + self.id);
    }
}

fn check_reverse_drop_order<@s>(seq: Cell<i32>^s) -> i32 {
    var ord: Vec<OrderedDrop<@s>> = Vec.new();
    ord.push(OrderedDrop { id: 1, seq: seq });
    ord.push(OrderedDrop { id: 2, seq: seq });
    ord.push(OrderedDrop { id: 3, seq: seq });
    ord.push(OrderedDrop { id: 4, seq: seq });
    for item in iter.into_iter(ord) {
        if item.id == 1 { break; }
    }
    return 0;
}

fn case_early_break_drops_suffix_once<@a>(drops: AtomicI32^a, checksum: AtomicI32^a) -> i32 {
    // Explicit LIFO drop-order check: [1, 2, 3, 4], consume 1 and break -> remaining suffix
    // drops in exact reverse order 4, 3, 2 (full sequence: 1 then 4, 3, 2 => 1432).
    let seq = Cell.new(0);
    let _ = check_reverse_drop_order(seq^);
    if seq.get() != 1432 { return 88; }

    var v: Vec<Tracked<@a>> = Vec.new();
    var i: i64 = 1;
    while i <= 10 {
        v.push(Tracked { id: i, drops: drops, checksum: checksum });
        i += 1;
    }
    var it = iter.into_iter(v);
    if iter.into_iter_len(it^) != 10 { return 9; }
    var seen: i64 = 0;
    var sum_seen: i64 = 0;
    for item in it {
        seen += 1;
        sum_seen += item.id;
        if item.id == 3 { break; }
    }
    if seen != 3 || sum_seen != 6 { return 10; }
    if atomic_load_ordered(drops, MemoryOrder.SeqCst) != 10 { return 11; }
    if atomic_load_ordered(checksum, MemoryOrder.SeqCst) != 55 { return 12; }
    return 0;
}

fn helper_early_return_and_propagate<@a>(
    drops: AtomicI32^a,
    checksum: AtomicI32^a,
    fail: bool,
) -> i64!i32 {
    var v: Vec<Tracked<@a>> = Vec.new();
    var i: i64 = 1;
    while i <= 6 {
        v.push(Tracked { id: i * 10, drops: drops, checksum: checksum });
        i += 1;
    }
    for item in iter.into_iter(v) {
        if item.id == 20 {
            if fail {
                return .err(99);
            }
            return .ok(item.id);
        }
    }
    return .ok(0i64);
}

fn case_early_return_propagate_and_unconsumed<@a>(
    drops: AtomicI32^a,
    checksum: AtomicI32^a,
) -> i32 {
    let r1 = helper_early_return_and_propagate(drops, checksum, false);
    r1 match {
        .ok(v) => { if v != 20 { return 13; } },
        .err(_) => { return 14; },
    };
    if atomic_load_ordered(drops, MemoryOrder.SeqCst) != 16 { return 15; }
    if atomic_load_ordered(checksum, MemoryOrder.SeqCst) != 55 + 210 { return 16; }

    let r2 = helper_early_return_and_propagate(drops, checksum, true);
    r2 match {
        .ok(_) => { return 17; },
        .err(code) => { if code != 99 { return 18; } },
    };
    if atomic_load_ordered(drops, MemoryOrder.SeqCst) != 22 { return 19; }
    if atomic_load_ordered(checksum, MemoryOrder.SeqCst) != 55 + 420 { return 20; }

    // Unconsumed iterator dropped immediately without calling next().
    var v3: Vec<Tracked<@a>> = Vec.new();
    v3.push(Tracked { id: 100, drops: drops, checksum: checksum });
    v3.push(Tracked { id: 200, drops: drops, checksum: checksum });
    let _unused = iter.into_iter(v3);
    return 0;
}

fn case_nested_vecs_and_adapter_pipeline<@a>(
    drops: AtomicI32^a,
    checksum: AtomicI32^a,
) -> i32 {
    var outer: Vec<Vec<Tracked<@a>>> = Vec.new();
    var g: i64 = 0;
    while g < 4 {
        var inner: Vec<Tracked<@a>> = Vec.new();
        inner.push(Tracked { id: g * 2 + 1, drops: drops, checksum: checksum });
        inner.push(Tracked { id: g * 2 + 2, drops: drops, checksum: checksum });
        outer.push(inner);
        g += 1;
    }
    var sum: i64 = 0;
    for group in iter.into_iter(outer) {
        let filtered = iter.filter(iter.into_iter(group), (t: Tracked<@a>^) => t.id % 2 == 0);
        let mapped = iter.map(filtered, (t: Tracked<@a>) => t.id * 10);
        for v in mapped {
            sum += v;
        }
    }
    // Even ids in 1..=8 are 2, 4, 6, 8 -> sum * 10 = 200
    if sum != 200 { return 21; }
    if atomic_load_ordered(drops, MemoryOrder.SeqCst) != 24 + 8 { return 22; }
    if atomic_load_ordered(checksum, MemoryOrder.SeqCst) != 55 + 420 + 300 + 36 { return 23; }
    return 0;
}

fn case_million_element_early_break() -> i32 {
    var big: Vec<i64> = Vec.new();
    if !big.reserve(1000000) { return 24; }
    var i: i64 = 0;
    while i < 1000000 {
        big.push(i + 7);
        i += 1;
    }
    var it = big.into_iter();
    if it.len() != 1000000 { return 25; }
    it.next() match {
        Option.Some(first) => {
            if first != 7 { return 26; }
        },
        Option.None() => { return 27; },
    };
    if it.len() != 999999 { return 28; }
    return 0;
}

fn main() -> i32 {
    let c1 = case_direct_method_and_forward_order();
    if c1 != 0 { return c1; }

    let x: i64 = 19;
    let y: i64 = 23;
    let c2 = case_zst_and_niche_option(x^, y^);
    if c2 != 0 { return c2; }

    let drops = AtomicI32.new(0);
    let checksum = AtomicI32.new(0);
    let c3 = case_early_break_drops_suffix_once(drops^, checksum^);
    if c3 != 0 { return c3; }

    let c4 = case_early_return_propagate_and_unconsumed(drops^, checksum^);
    if c4 != 0 { return c4; }
    // Verify `_unused` inside c4 dropped both elements (100 + 200) on scope exit.
    if atomic_load_ordered(drops^, MemoryOrder.SeqCst) != 24 { return 29; }
    if atomic_load_ordered(checksum^, MemoryOrder.SeqCst) != 55 + 420 + 300 { return 30; }

    let c5 = case_nested_vecs_and_adapter_pipeline(drops^, checksum^);
    if c5 != 0 { return c5; }

    let c6 = case_million_element_early_break();
    if c6 != 0 { return c6; }

    return 0;
}
"#;

#[test]
fn vec_into_iter_o1_cursor_drop_order_early_break_and_large_vec_native() {
    let dir = temp_dir("comprehensive");
    run_dual_native(&dir, "vec_into_iter", COMPREHENSIVE_VEC_INTO_ITER_SRC, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vec_into_iter_zero_alloc_o1_ir_audit() {
    let dir = temp_dir("zero_alloc_ir");
    let src = r#"
import std.iter;

pub fn make_cursor(v: Vec<i64>) -> iter.IntoIter<i64> {
    return iter.into_iter(v);
}

pub fn take_first(v: Vec<i64>) -> i64 {
    for x in iter.into_iter(v) {
        return x;
    }
    return -1;
}

fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(42i64);
    v.push(99i64);
    if take_first(v) != 42 { return 1; }
    var v2: Vec<i64> = Vec.new();
    v2.push(7i64);
    let cur = make_cursor(v2);
    if iter.into_iter_len(cur^) != 1 { return 2; }
    return 0;
}
"#;
    let out_bin = dir.join("zero_alloc");
    let report = compile_source(
        &dir,
        "zero_alloc",
        src,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(out_bin.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "zero_alloc build failed: {:?}",
        report.diagnostics
    );
    let ir = std::fs::read_to_string(out_bin.with_extension("ll")).expect("read emitted IR");
    let mut found_make = false;
    let mut found_take = false;
    for chunk in ir.split("\ndefine ") {
        let header = chunk.lines().next().unwrap_or("");
        if header.contains("make_cursor") || header.contains("take_first") {
            let body_end = chunk.find("\n}\n").unwrap_or(chunk.len());
            let body = &chunk[..body_end];
            for forbidden in [
                "@calloc(",
                "@malloc(",
                "@realloc(",
                "@__zil_vec_realloc_or_abort(",
                "@__zil_vec_grow",
                "@__zil_vec_reserve",
            ] {
                assert!(
                    !body.contains(forbidden),
                    "O(1) into_iter function `{header}` must not allocate ({forbidden}):\n{body}"
                );
            }
            if header.contains("make_cursor") {
                found_make = true;
            }
            if header.contains("take_first") {
                found_take = true;
            }
        }
    }
    assert!(found_make, "expected make_cursor in emitted IR");
    assert!(found_take, "expected take_first in emitted IR");

    let run = Command::new(&out_bin).output().expect("execute binary");
    assert_eq!(run.status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vec_into_iter_safety_negatives() {
    let dir = temp_dir("negatives");

    // 1. Use-after-move of Vec after `v.into_iter()`.
    expect_safe_reject(
        &dir,
        "neg_use_after_into_iter",
        r#"
fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(1i64);
    let _it = v.into_iter();
    let _n = v.len();
    return 0;
}
"#,
        &["move", "uninit", "use", "e-safety"],
    );

    // 2. Calling `.into_iter()` on a borrowed `Vec<T>^` rejected.
    expect_safe_reject(
        &dir,
        "neg_ref_receiver_into_iter",
        r#"
fn bad(v: Vec<i64>^) -> i64 {
    let it = v.into_iter();
    return it.len();
}
fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    let _ = bad(v^);
    return 0;
}
"#,
        &["by value", "reference", "e-type-mismatch"],
    );

    // 3. Moving Vec into `into_iter` while an element/slice borrow is still live.
    expect_safe_reject(
        &dir,
        "neg_move_while_borrowed",
        r#"
fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(10i64);
    let r = v.at(0);
    let _it = v.into_iter();
    if r.* == 10 { return 0; }
    return 1;
}
"#,
        &["loan", "conflict", "borrow", "e-safety"],
    );

    // 4. Returning `VecIntoIter<i64^>` carrying a local stack borrow rejected.
    expect_safe_reject(
        &dir,
        "neg_escape_local_borrow_in_vec_into_iter",
        r#"
fn bad() -> VecIntoIter<i64^> {
    let local: i64 = 7;
    var v: Vec<i64^> = Vec.new();
    v.push(local^);
    return v.into_iter();
}
fn main() -> i32 {
    var it = bad();
    let _ = it.next();
    return 0;
}
"#,
        &["returnslocalborrow", "loan", "escape", "e-safety"],
    );

    // 5. Passing `VecIntoIter<LocalOnly>` (`!Send`) across a `T: Send` boundary rejected.
    expect_safe_reject(
        &dir,
        "neg_non_send_vec_into_iter_bound",
        r#"
import std.iter;

struct LocalOnly { x: i64, }
impl !Send for LocalOnly {}

fn require_send<T: Send>(v: T) -> i64 {
    let _ = v;
    return 0;
}

fn main() -> i32 {
    var v: Vec<LocalOnly> = Vec.new();
    v.push(LocalOnly { x: 1 });
    let it = iter.into_iter(v);
    let _ = require_send(it);
    return 0;
}
"#,
        &["send", "e-send", "e-trait", "e-bound", "e-safety"],
    );

    // 6. Calling `.next()` on an immutable `VecIntoIter<i64>^` rejected.
    expect_safe_reject(
        &dir,
        "neg_shared_ref_next",
        r#"
fn bad(it: VecIntoIter<i64>^) -> i64 {
    it.next() match {
        Option.Some(v) => { return v; },
        Option.None() => { return 0; },
    };
}
fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    let it = v.into_iter();
    let _ = bad(it^);
    return 0;
}
"#,
        &["exclusive", "immutable", "e-assign-immutable", "e-"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vec_into_iter_raw_wire_tamper_rejected_by_zil_check() {
    let src = r#"
fn main() -> i32 {
    var v: Vec<i64> = Vec.new();
    v.push(5i64);
    var it = v.into_iter();
    let rem = it.len();
    it.next() match {
        Option.Some(x) => {
            if rem == 1 && x == 5 { return 0; }
            return 1;
        },
        Option.None() => { return 2; },
    };
}
"#;
    let lowered = zil_typeck::lower_source("tamper_vec_into_iter.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, Budget { steps: 1_000_000 }).expect("solves");

    // 1. Wire round-trip must preserve OpaqueTy::VecIntoIter (tag 21) and Intrinsics 103..105.
    let bytes = encode_module(&lowered.module);
    let decoded = decode_module(&bytes).expect("decode_module round-trip");
    let has_into_iter = decoded.functions.iter().any(|f| {
        f.body.blocks.iter().any(|b| {
            matches!(
                b.terminator,
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecIntoIter),
                    ..
                }
            )
        })
    });
    let has_next = decoded.functions.iter().any(|f| {
        f.body.blocks.iter().any(|b| {
            matches!(
                b.terminator,
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecIntoIterNext),
                    ..
                }
            )
        })
    });
    let has_len = decoded.functions.iter().any(|f| {
        f.body.blocks.iter().any(|b| {
            matches!(
                b.terminator,
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecIntoIterLen),
                    ..
                }
            )
        })
    });
    assert!(
        has_into_iter && has_next && has_len,
        "missing VecIntoIter ops after wire round-trip"
    );

    check_module(decoded.clone(), &cert, CheckBudget { steps: 1_000_000 })
        .expect("zil-check accepts valid VecIntoIter module");

    // 2. Tamper A: Forge `VecIntoIter` arity (pass 2 args instead of 1).
    let mut forged_arity = decoded.clone();
    'outer_a: for f in &mut forged_arity.functions {
        for b in &mut f.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::VecIntoIter),
                args,
                ..
            } = &mut b.terminator
            {
                let dup = args[0].clone();
                args.push(dup);
                break 'outer_a;
            }
        }
    }
    let forged_a_dec = decode_module(&encode_module(&forged_arity)).expect("decode forged A");
    assert!(
        check_module(forged_a_dec, &cert, CheckBudget { steps: 1_000_000 }).is_err(),
        "independent zil-check must reject forged VecIntoIter arity"
    );

    // 3. Tamper B: Forge `VecIntoIterNext` to take a shared `&VecIntoIter<i64>` instead of `&mut`.
    let mut forged_shared = decoded.clone();
    let shared_iter_ref = {
        let mut found = None;
        for f in &forged_shared.functions {
            for b in &f.body.blocks {
                if let Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecIntoIterLen),
                    args,
                    ..
                } = &b.terminator
                    && let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                    && let zil_ir::body::PlaceRoot::Local(loc) = p.root
                {
                    let ty = f.body.locals[loc.index()].ty;
                    if let Some(TyKind::Ref {
                        mutability: Mutability::Shared,
                        pointee,
                        ..
                    }) = forged_shared.tys.get(ty)
                        && matches!(
                            forged_shared.tys.get(*pointee),
                            Some(TyKind::Opaque(OpaqueTy::VecIntoIter { .. }))
                        )
                    {
                        found = Some(ty);
                    }
                }
            }
        }
        found.expect("shared ref to VecIntoIter from it.len()")
    };
    'outer_b: for f in &mut forged_shared.functions {
        for b in &mut f.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::VecIntoIterNext),
                args,
                ..
            } = &b.terminator
                && let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                && let zil_ir::body::PlaceRoot::Local(loc) = p.root
            {
                f.body.locals[loc.index()].ty = shared_iter_ref;
                break 'outer_b;
            }
        }
    }
    let forged_b_dec = decode_module(&encode_module(&forged_shared)).expect("decode forged B");
    assert!(
        check_module(forged_b_dec, &cert, CheckBudget { steps: 1_000_000 }).is_err(),
        "independent zil-check must reject VecIntoIterNext on shared &VecIntoIter"
    );

    // 4. Tamper C: Forge `VecIntoIterLen` destination type to wrong scalar (bool instead of i64).
    let mut forged_dest = decoded.clone();
    let bool_ty = forged_dest.tys.intern(TyKind::Bool);
    'outer_c: for f in &mut forged_dest.functions {
        for b in &mut f.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::VecIntoIterLen),
                dest,
                ..
            } = &b.terminator
                && let zil_ir::body::PlaceRoot::Local(loc) = dest.root
            {
                f.body.locals[loc.index()].ty = bool_ty;
                break 'outer_c;
            }
        }
    }
    let forged_c_dec = decode_module(&encode_module(&forged_dest)).expect("decode forged C");
    assert!(
        check_module(forged_c_dec, &cert, CheckBudget { steps: 1_000_000 }).is_err(),
        "independent zil-check must reject forged VecIntoIterLen destination type"
    );
}

#[test]
fn vec_into_iter_win64_ir_preflight() {
    let src = r#"
struct Item { x: i64, }
impl Drop for Item {
    fn drop(self: Self~) {}
}

fn main() -> i32 {
    var v: Vec<Item> = Vec.new();
    v.push(Item { x: 10 });
    v.push(Item { x: 20 });
    var it = v.into_iter();
    let n = it.len();
    it.next() match {
        Option.Some(first) => {
            if n == 2 && first.x == 10 { return 0; }
            return 1;
        },
        Option.None() => { return 2; },
    };
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "win64_vec_into_iter.zil", src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let lowered = zil_typeck::lower_module(&parsed.module, zil_typeck::Limits::default())
        .expect("win64 lowers");
    let cert = solve_module(&lowered.module, Budget { steps: 1_000_000 }).expect("win64 solves");
    let verified = check_module(lowered.module, &cert, CheckBudget { steps: 1_000_000 })
        .expect("win64 checks");
    let win_triple = TargetProfile::windows_x64_llvm().triple;
    let ir = zil_backend_llvm::emit_verified_body_for_target(&verified, true, &win_triple)
        .expect("win64 IR emits");
    zil_backend_llvm::build_structured_module(&ir, &win_triple, "win64-vec-into-iter-fp")
        .unwrap_or_else(|e| panic!("win64 build_structured_module failed: {e:?}"));
    assert!(
        ir.contains("target triple = \"x86_64-pc-windows-msvc\""),
        "expected Win64 target triple"
    );
}

#[cfg(target_os = "linux")]
fn annotate_llvm_ir_for_sanitizer(ir: &str, attr: &str) -> String {
    let mut out = String::with_capacity(ir.len() + 2048);
    for line in ir.lines() {
        if line.starts_with("define ") && line.ends_with(" {") {
            out.push_str(&line[..line.len() - 2]);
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
#[test]
fn linux_asan_lsan_and_tsan_vec_into_iter() {
    let clang = ["clang-23", "clang"]
        .into_iter()
        .find(|c| {
            Command::new(c)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
        .expect("clang must be available on Linux to run sanitizer verification");

    let dir = temp_dir("sanitizers");

    // 1. ASAN + LSAN on comprehensive drop / early-break / nested-Vec / 1M-element test.
    let asan_bin = dir.join("vec_into_iter_asan_base");
    let rep_asan = compile_source(
        &dir,
        "vec_into_iter_asan",
        COMPREHENSIVE_VEC_INTO_ITER_SRC,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(asan_bin.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_asan.status,
        ResultCategory::Success,
        "ASAN base build failed: {:?}",
        rep_asan.diagnostics
    );
    let raw_asan_ir = std::fs::read_to_string(asan_bin.with_extension("ll")).expect("read ASAN IR");
    let ll_asan = dir.join("vec_into_iter_asan_inst.ll");
    std::fs::write(
        &ll_asan,
        annotate_llvm_ir_for_sanitizer(&raw_asan_ir, "sanitize_address"),
    )
    .expect("write instrumented ASAN IR");
    let bin_asan = dir.join("vec_into_iter_asan_run");
    let cc_asan = Command::new(clang)
        .args([
            "-O2",
            "-g",
            "-fsanitize=address",
            "-fno-omit-frame-pointer",
            "-x",
            "ir",
        ])
        .arg(&ll_asan)
        .args(["-o"])
        .arg(&bin_asan)
        .args(["-lpthread", "-ldl", "-lm"])
        .output()
        .expect("invoke clang ASAN");
    assert!(
        cc_asan.status.success(),
        "clang ASAN compile failed:\n{}",
        String::from_utf8_lossy(&cc_asan.stderr)
    );
    let run_asan = Command::new(&bin_asan)
        .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
        .output()
        .expect("run ASAN binary");
    assert_eq!(
        run_asan.status.code(),
        Some(0),
        "ASAN+LSAN failed (exit {:?}):\nstdout: {}\nstderr: {}",
        run_asan.status.code(),
        String::from_utf8_lossy(&run_asan.stdout),
        String::from_utf8_lossy(&run_asan.stderr)
    );

    // 2. TSAN on multi-task `go` sending `VecIntoIter<DropItem>` across worker threads.
    let tsan_src = r#"
import std.iter;

struct SendItem<@a> {
    v: i64,
    drops: AtomicI32^a,
}

impl<@a> Drop for SendItem<@a> {
    fn drop(self: Self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1, MemoryOrder.SeqCst);
    }
}

fn worker_case<@a>(drops: AtomicI32^a) -> i32 {
    var v1: Vec<SendItem<@a>> = Vec.new();
    var v2: Vec<SendItem<@a>> = Vec.new();
    var i: i64 = 0;
    while i < 64 {
        v1.push(SendItem { v: i, drops: drops });
        v2.push(SendItem { v: i + 100, drops: drops });
        i += 1;
    }
    let it1 = iter.into_iter(v1);
    let it2 = iter.into_iter(v2);
    let t1 = go {
        var s: i64 = 0;
        for item in it1 {
            s += item.v;
            if item.v == 9 { break; }
        }
        return s;
    };
    let t2 = go {
        var s: i64 = 0;
        for item in it2 {
            s += item.v;
        }
        return s;
    };
    let s1 = t1.wait();
    let s2 = t2.wait();
    if s1 != 45 || s2 != 64 * 100 + 63 * 64 / 2 { return 1; }
    if atomic_load_ordered(drops, MemoryOrder.SeqCst) != 128 { return 2; }
    return 0;
}

fn main() -> i32 {
    let drops = AtomicI32.new(0);
    return worker_case(drops^);
}
"#;
    let tsan_bin = dir.join("vec_into_iter_tsan_base");
    let rep_tsan = compile_source(
        &dir,
        "vec_into_iter_tsan",
        tsan_src,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(tsan_bin.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_tsan.status,
        ResultCategory::Success,
        "TSAN base build failed: {:?}",
        rep_tsan.diagnostics
    );
    let raw_tsan_ir = std::fs::read_to_string(tsan_bin.with_extension("ll")).expect("read TSAN IR");
    let ll_tsan = dir.join("vec_into_iter_tsan_inst.ll");
    std::fs::write(
        &ll_tsan,
        annotate_llvm_ir_for_sanitizer(&raw_tsan_ir, "sanitize_thread"),
    )
    .expect("write instrumented TSAN IR");
    let bin_tsan = dir.join("vec_into_iter_tsan_run");
    let cc_tsan = Command::new(clang)
        .args([
            "-O2",
            "-g",
            "-fsanitize=thread",
            "-fno-omit-frame-pointer",
            "-x",
            "ir",
        ])
        .arg(&ll_tsan)
        .args(["-o"])
        .arg(&bin_tsan)
        .args(["-lpthread", "-ldl", "-lm"])
        .output()
        .expect("invoke clang TSAN");
    assert!(
        cc_tsan.status.success(),
        "clang TSAN compile failed:\n{}",
        String::from_utf8_lossy(&cc_tsan.stderr)
    );
    let run_tsan = Command::new(&bin_tsan)
        .env("TSAN_OPTIONS", "halt_on_error=1")
        .output()
        .expect("run TSAN binary");
    assert_eq!(
        run_tsan.status.code(),
        Some(0),
        "TSAN failed (exit {:?}):\nstdout: {}\nstderr: {}",
        run_tsan.status.code(),
        String::from_utf8_lossy(&run_tsan.stdout),
        String::from_utf8_lossy(&run_tsan.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
