//! Dual-backend native and soundness regression tests for `Pool<T>` / `Key<@p>`
//! across composite values (structs, tuples, `Option`, `T!E`), helper functions,
//! branch merges, `Vec<Key<@p>>`, async `go`/`wait` composites, pool replacement
//! through `&mut Pool` / helper reset / `swap`, and cross-pool counterexamples.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-pool-key-{name}-{}", std::process::id()));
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

fn expect_safe_reject(
    dir: &Path,
    label: &str,
    src: &str,
    expected_code: &str,
    expected_substr: &str,
) {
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
        report
            .diagnostics
            .iter()
            .any(|d| d.code == expected_code && d.message.contains(expected_substr)),
        "expected diagnostic ({expected_code:?}, containing {expected_substr:?}) for {label}, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn pool_key_composite_struct_tuple_option_error_union_helpers_dual_native() {
    let dir = temp_dir("composite_helpers");
    let src = r#"
enum Err {
    Empty,
}

struct TwoKeys<@a, @b> {
    ka: Key<@a>,
    kb: Key<@b>,
}

fn make_pair<@a, @b>(pa: Pool<i64>~a, pb: Pool<i64>~b, x: i64, y: i64) -> TwoKeys<@a, @b> {
    return TwoKeys { ka: pa.put(x), kb: pb.put(y) };
}

fn make_tuple<@a, @b>(pa: Pool<i64>~a, pb: Pool<i64>~b, x: i64, y: i64) -> (Key<@a>, Key<@b>) {
    return (pa.put(x), pb.put(y));
}

fn maybe_put<@p>(pool: Pool<i64>~p, cond: bool, v: i64) -> Key<@p>? {
    if cond {
        return Option.Some(pool.put(v));
    }
    return Option.None;
}

fn try_put<@p>(pool: Pool<i64>~p, ok: bool, v: i64) -> Key<@p>!Err {
    if !ok {
        return .err(Err.Empty);
    }
    return pool.put(v);
}

pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();

    // 1. Struct carrying keys from two distinct pools.
    let pair = make_pair(pa~, pb~, 11, 22);
    let va = pa.get(pair.ka) match {
        Option.Some(r) => r.*,
        Option.None() => -1,
    };
    let vb = pb.get(pair.kb) match {
        Option.Some(r) => r.*,
        Option.None() => -1,
    };
    if va != 11 || vb != 22 {
        return 1;
    }

    // 2. Tuple carrying keys from two distinct pools.
    let tup = make_tuple(pa~, pb~, 33, 44);
    let (ta, tb) = tup;
    let ra = pa.remove(ta) match {
        Option.Some(v) => v,
        Option.None() => -1,
    };
    let rb = pb.remove(tb) match {
        Option.Some(v) => v,
        Option.None() => -1,
    };
    if ra != 33 || rb != 44 {
        return 2;
    }
    // Double remove must return Option.None, and reusing the slot must keep old key stale.
    pa.remove(ta) match {
        Option.Some(_) => { return 3; }
        Option.None() => {}
    };
    let fresh = pa.put(99);
    pa.get(ta) match {
        Option.Some(_) => { return 4; }
        Option.None() => {}
    };
    pa.get(fresh) match {
        Option.Some(r) => {
            if r.* != 99 {
                return 5;
            }
        }
        Option.None() => { return 6; }
    };

    // 3. Option<Key<@p>> branch merge (Some vs None) preserves provenance.
    let opt = maybe_put(pa~, true, 77);
    opt match {
        Option.Some(k) => {
            pa.get(k) match {
                Option.Some(r) => {
                    if r.* != 77 {
                        return 7;
                    }
                }
                Option.None() => { return 8; }
            };
        }
        Option.None() => { return 9; }
    };

    // 4. ErrorUnion (Key<@p>!Err) branch merge (Ok vs Err) preserves provenance.
    let res = try_put(pb~, true, 88);
    res match {
        .ok(k) => {
            pb.get(k) match {
                Option.Some(r) => {
                    if r.* != 88 {
                        return 10;
                    }
                }
                Option.None() => { return 11; }
            };
        }
        .err(_) => { return 12; }
    };

    return 0;
}
"#;
    run_dual_native(&dir, "composite_helpers", src, 0);
}

#[test]
fn pool_key_struct_owned_pool_vec_slots_dual_native() {
    // Minimal ZUI virtual-list pattern: struct owns a unique `Pool<T>` field and a
    // sibling `Vec<Slot<@self.pool>>` storing keys from that pool.
    let dir = temp_dir("struct_owned_pool_vec");
    let src = r#"
struct Slot<@p> {
    id: i64,
    key: Key<@p>,
}

struct Holder {
    pool: Pool<i64>,
    slots: Vec<Slot<@self.pool>>,
}

impl Holder {
    fn push_item(self~, id: i64, value: i64) {
        let k = .pool.put(value);
        .slots.push(Slot { id: id, key: k });
    }

    fn read_slot(self^, idx: i64) -> i64 {
        let s = .slots.at(idx).*;
        return .pool.get(s.key) match {
            Option.Some(r) => r.*,
            Option.None() => -1,
        };
    }

    fn remove_last(self~) -> i64 {
        return .slots.pop() match {
            Option.Some(s) => .pool.remove(s.key) match {
                Option.Some(v) => v,
                Option.None() => -2,
            },
            Option.None() => -3,
        };
    }

    fn clear_and_reset(self~) {
        .slots = Vec.new();
        .pool = Pool.<i64>.new();
    }
}

struct TwoPools {
    p1: Pool<i64>,
    p2: Pool<i64>,
    slots: Vec<Slot<@self.p1>>,
}

impl TwoPools {
    fn push_p1(self~, id: i64, value: i64) {
        let k = .p1.put(value);
        .slots.push(Slot { id: id, key: k });
    }

    fn read_from_p1(self^, idx: i64) -> i64 {
        let s = .slots.at(idx).*;
        return .p1.get(s.key) match {
            Option.Some(r) => r.*,
            Option.None() => -1,
        };
    }
}

pub fn main() -> i32 {
    var h = Holder { pool: Pool.<i64>.new(), slots: Vec.new() };
    h.push_item(1, 42);
    h.push_item(2, 99);
    let first = h.read_slot(0);
    let popped = h.remove_last();
    if popped != 99 {
        return 1;
    }
    // Safe reset clearing sibling `@self.pool` slots before replacing `.pool`.
    h.clear_and_reset();
    h.push_item(3, 17);
    if h.read_slot(0) != 17 {
        return 2;
    }

    // Struct owning TWO pools accessing the declared `@self.p1` pool succeeds cleanly.
    var tp = TwoPools { p1: Pool.<i64>.new(), p2: Pool.<i64>.new(), slots: Vec.new() };
    let _other = tp.p2.put(777);
    tp.push_p1(10, 42);
    if tp.read_from_p1(0) != 42 {
        return 3;
    }
    return i32(first);
}
"#;
    run_dual_native(&dir, "struct_owned_pool_vec", src, 42);
}

#[test]
fn pool_key_async_go_wait_composite_and_vec_loop_dual_native() {
    let dir = temp_dir("async_and_vec");
    let src = r#"
struct KeyBox<@p> {
    k: Key<@p>,
    tag: i64,
}

pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();

    // Async task returning a struct carrying Key<@pa>.
    let t1 = go {
        let k = pa.put(100);
        KeyBox { k: k, tag: 1 }
    };
    let b1 = t1.wait();
    pa.get(b1.k) match {
        Option.Some(r) => {
            if r.* != 100 || b1.tag != 1 {
                return 1;
            }
        }
        Option.None() => { return 2; }
    };

    // Async task returning a tuple carrying keys from two distinct pools.
    let t2 = go {
        let ka = pa.put(200);
        let kb = pb.put(300);
        (ka, kb)
    };
    let (ka2, kb2) = t2.wait();
    let v2a = pa.get(ka2) match {
        Option.Some(r) => r.*,
        Option.None() => 0,
    };
    let v2b = pb.get(kb2) match {
        Option.Some(r) => r.*,
        Option.None() => 0,
    };
    if v2a != 200 || v2b != 300 {
        return 3;
    }

    // Vec<Key<@pa>> filled inside a loop and read via at/pop.
    var keys = Vec.<Key<@pa>>.new();
    var i: i64 = 0;
    while i < 8 {
        keys.push(pa.put(i * 10));
        i = i + 1;
    }
    var sum: i64 = 0;
    var j: i64 = 0;
    while j < keys.len() {
        pa.get(keys.at(j).*) match {
            Option.Some(r) => { sum = sum + r.*; }
            Option.None() => { return 4; }
        };
        j = j + 1;
    }
    if sum != 280 {
        return 5;
    }
    keys.pop() match {
        Option.Some(last_k) => {
            pa.remove(last_k) match {
                Option.Some(v) => {
                    if v != 70 {
                        return 6;
                    }
                }
                Option.None() => { return 7; }
            };
        }
        Option.None() => { return 8; }
    };
    return 0;
}
"#;
    run_dual_native(&dir, "async_and_vec", src, 0);
}

#[test]
fn pool_key_composite_and_origin_counterexamples_rejected() {
    let dir = temp_dir("negatives");
    const WRONG_POOL: &str = "Pool key does not belong to this Pool instance";
    const ESCAPING_BORROW: &str = "EscapingLocalBorrow";

    // 1. Struct fields swapped across two same-type pools.
    expect_safe_reject(
        &dir,
        "swapped_struct_fields",
        r#"
struct Pair<@a, @b> {
    ka: Key<@a>,
    kb: Key<@b>,
}
pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    let p = Pair { ka: pa.put(1), kb: pb.put(2) };
    pa.get(p.kb) match {
        Option.Some(r) => { return i32(r.*); }
        Option.None() => { return 0; }
    };
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 2. Tuple fields swapped across two same-type pools.
    expect_safe_reject(
        &dir,
        "swapped_tuple_fields",
        r#"
pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    let t = (pa.put(1), pb.put(2));
    pb.get(t.0) match {
        Option.Some(r) => { return i32(r.*); }
        Option.None() => { return 0; }
    };
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 3. Ambiguous branch join between two distinct pools (plain key).
    expect_safe_reject(
        &dir,
        "ambiguous_branch_key",
        r#"
fn pick(cond: bool) -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    let k = if cond { pa.put(1) } else { pb.put(2) };
    pa.get(k) match {
        Option.Some(r) => { return i32(r.*); }
        Option.None() => { return 0; }
    };
}
pub fn main() -> i32 { return pick(true); }
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 4. Ambiguous Option.Some(ka) vs Option.Some(kb) join.
    expect_safe_reject(
        &dir,
        "ambiguous_option_key",
        r#"
fn pick_opt(cond: bool) -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    let opt = if cond { Option.Some(pa.put(1)) } else { Option.Some(pb.put(2)) };
    opt match {
        Option.Some(k) => {
            pa.get(k) match {
                Option.Some(r) => { return i32(r.*); }
                Option.None() => { return 0; }
            };
        }
        Option.None() => { return 0; }
    };
}
pub fn main() -> i32 { return pick_opt(true); }
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 5. Pool replaced via `&mut Pool` closes `pa`'s prior scope while `k` is live.
    expect_safe_reject(
        &dir,
        "replace_via_mut_ref",
        r#"
pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    let k = pa.put(42);
    let r = pa~;
    r.* = Pool.<i64>.new();
    pa.remove(k) match {
        Option.Some(v) => { return i32(v); }
        Option.None() => { return 0; }
    };
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );

    // 6. Pool replaced via helper `reset(pa~)` closes `pa`'s prior scope while `k` is live.
    expect_safe_reject(
        &dir,
        "replace_via_helper",
        r#"
fn reset(p: Pool<i64>~) {
    p.* = Pool.<i64>.new();
}
pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    let k = pa.put(42);
    reset(pa~);
    pa.remove(k) match {
        Option.Some(v) => { return i32(v); }
        Option.None() => { return 0; }
    };
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );

    // 7. `swap(pa, pb)` invalidates pre-existing keys against original variable names.
    expect_safe_reject(
        &dir,
        "swap_pools",
        r#"
pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    let ka = pa.put(1);
    let _kb = pb.put(2);
    swap(pa, pb);
    pa.remove(ka) match {
        Option.Some(v) => { return i32(v); }
        Option.None() => { return 0; }
    };
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 8. Async task returning composite key used on wrong pool.
    expect_safe_reject(
        &dir,
        "async_composite_wrong_pool",
        r#"
struct KeyBox<@p> {
    k: Key<@p>,
}
pub fn main() -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    let t = go { KeyBox { k: pa.put(7) } };
    let box_k = t.wait();
    pb.get(box_k.k) match {
        Option.Some(r) => { return i32(r.*); }
        Option.None() => { return 0; }
    };
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 9. Vec<Key<@p>> mixing keys from two pools across branches.
    expect_safe_reject(
        &dir,
        "vec_mixed_pools",
        r#"
fn mix(cond: bool) -> i32 {
    var pa = Pool.<i64>.new();
    var pb = Pool.<i64>.new();
    var keys = Vec.<Key<@pa>>.new();
    if cond {
        keys.push(pa.put(1));
    } else {
        keys.push(pb.put(2));
    }
    pa.get(keys.at(0).*) match {
        Option.Some(r) => { return i32(r.*); }
        Option.None() => { return 0; }
    };
}
pub fn main() -> i32 { return mix(true); }
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 10. Struct owning TWO pools reading `@self.p1` slots against `.p2` must reject.
    expect_safe_reject(
        &dir,
        "two_pools_struct_wrong_pool",
        r#"
struct Slot<@p> {
    key: Key<@p>,
}
struct TwoPools {
    p1: Pool<i64>,
    p2: Pool<i64>,
    slots: Vec<Slot<@self.p1>>,
}
impl TwoPools {
    fn read_from_p2(self^) -> i32 {
        let s = .slots.at(0).*;
        return .p2.get(s.key) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
pub fn main() -> i32 {
    var t = TwoPools { p1: Pool.<i64>.new(), p2: Pool.<i64>.new(), slots: Vec.new() };
    let k = t.p1.put(1);
    t.slots.push(Slot { key: k });
    return t.read_from_p2();
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 11. Replacing struct-owned Pool after populating sibling slots via method,
    // then reading old key via method MUST be rejected.
    expect_safe_reject(
        &dir,
        "replace_struct_pool_then_method_read",
        r#"
struct Slot<@p> {
    key: Key<@p>,
}
struct Holder {
    pool: Pool<i64>,
    slots: Vec<Slot<@self.pool>>,
}
impl Holder {
    fn push_item(self~, v: i64) {
        let k = .pool.put(v);
        .slots.push(Slot { key: k });
    }
    fn read_first(self^) -> i32 {
        let s = .slots.at(0).*;
        return .pool.get(s.key) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
pub fn main() -> i32 {
    var h = Holder { pool: Pool.<i64>.new(), slots: Vec.new() };
    h.push_item(42);
    h.pool = Pool.<i64>.new();
    let _ = h.pool.put(99);
    return h.read_first();
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );

    // 12. Swapping struct-owned Pool with another Pool, then reading old key via method
    // MUST be rejected at call boundary (even without dropping old pool).
    expect_safe_reject(
        &dir,
        "swap_struct_pool_then_method_read",
        r#"
struct Slot<@p> {
    key: Key<@p>,
}
struct Holder {
    pool: Pool<i64>,
    slots: Vec<Slot<@self.pool>>,
}
impl Holder {
    fn push_item(self~, v: i64) {
        let k = .pool.put(v);
        .slots.push(Slot { key: k });
    }
    fn read_first(self^) -> i32 {
        let s = .slots.at(0).*;
        return .pool.get(s.key) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
pub fn main() -> i32 {
    var h = Holder { pool: Pool.<i64>.new(), slots: Vec.new() };
    var other = Pool.<i64>.new();
    h.push_item(42);
    let _ = other.put(99);
    swap(h.pool, other);
    return h.read_first();
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 13. Method replacing `.pool` without clearing sibling `@self.pool` slots MUST be rejected.
    expect_safe_reject(
        &dir,
        "method_bad_reset_pool_without_clearing_slots",
        r#"
struct Slot<@p> {
    key: Key<@p>,
}
struct Holder {
    pool: Pool<i64>,
    slots: Vec<Slot<@self.pool>>,
}
impl Holder {
    fn bad_reset(self~) {
        .pool = Pool.<i64>.new();
    }
}
pub fn main() -> i32 {
    var h = Holder { pool: Pool.<i64>.new(), slots: Vec.new() };
    h.bad_reset();
    return 0;
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 14. Caller holding external key into `h.pool` while calling `h.clear_and_reset()` MUST be rejected.
    expect_safe_reject(
        &dir,
        "external_key_invalidated_by_struct_reset_method",
        r#"
struct Slot<@p> {
    key: Key<@p>,
}
struct Holder {
    pool: Pool<i64>,
    slots: Vec<Slot<@self.pool>>,
}
impl Holder {
    fn clear_and_reset(self~) {
        .slots = Vec.new();
        .pool = Pool.<i64>.new();
    }
}
pub fn main() -> i32 {
    var h = Holder { pool: Pool.<i64>.new(), slots: Vec.new() };
    let k = h.pool.put(42);
    h.clear_and_reset();
    return h.pool.get(k) match {
        Option.Some(r) => i32(r.*),
        Option.None() => 0,
    };
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );

    // 15. Pushing a foreign-pool key into a struct's `@self.pool` Vec field (even inside a branch)
    // MUST be rejected immediately.
    expect_safe_reject(
        &dir,
        "foreign_pool_push_into_struct_self_pool_vec",
        r#"
struct Slot<@p> {
    key: Key<@p>,
}
struct Holder {
    pool: Pool<i64>,
    slots: Vec<Slot<@self.pool>>,
}
impl Holder {
    fn read_first(self^) -> i32 {
        let s = .slots.at(0).*;
        return .pool.get(s.key) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
fn run(cond: bool) -> i32 {
    var h = Holder { pool: Pool.<i64>.new(), slots: Vec.new() };
    var other = Pool.<i64>.new();
    if cond {
        h.slots.push(Slot { key: h.pool.put(1) });
    } else {
        h.slots.push(Slot { key: other.put(2) });
    }
    return h.read_first();
}
pub fn main() -> i32 { return run(false); }
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );
}

#[test]
fn pool_key_scope_placed_struct_sibling_vec_dual_native() {
    let dir = temp_dir("scope_placed_sibling_vec");
    // 1. Exact Issue #311 minimal reproduction: scope-placed Holder with Vec<Key<@self.pool>>.
    run_dual_native(
        &dir,
        "scope_placed_holder_vec_key_minimal",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}

pub fn main() -> i32 {
    s: {
        let h = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        let k = h.pool.put(42);
        h.keys.push(k);
        let got = h.pool.get(h.keys.at(0).*) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
        if got == 42 { return 0; }
        return 1;
    }
}
"#,
        0,
    );

    // 2. Scope-placed Holder with Vec<Slot<@self.pool>>, pop(), ScopePtr copy,
    //    method calls, helper taking `Holder@s`, vec clear+repopulate, and pre-populated move into `@s`.
    run_dual_native(
        &dir,
        "scope_placed_holder_vec_slot_full_matrix",
        r#"
struct Slot<@p> {
    key: Key<@p>,
}

struct Holder {
    pool: Pool<i64>,
    slots: Vec<Slot<@self.pool>>,
}

impl Holder {
    fn push_val(self~, v: i64) {
        let k = .pool.put(v);
        .slots.push(Slot { key: k });
    }

    fn read_at(self^, idx: i64) -> i64 {
        let s = .slots.at(idx).*;
        return .pool.get(s.key) match {
            Option.Some(r) => r.*,
            Option.None() => 0,
        };
    }
}

fn read_via_scope_ptr<@r>(h: Holder@r) -> i64 {
    let s = h.slots.at(0).*;
    return h.pool.get(s.key) match {
        Option.Some(r) => r.*,
        Option.None() => 0,
    };
}

pub fn main() -> i32 {
    s: {
        let h = Holder { pool: Pool.<i64>.new(), slots: Vec.new() }@s;
        h.push_val(10);
        let k2 = h.pool.put(20);
        h.slots.push(Slot { key: k2 });
        let h2 = h;
        let a = read_via_scope_ptr(h2);
        let b = h2.read_at(1);
        let popped = h.slots.pop() match {
            Option.Some(sl) => h.pool.get(sl.key) match {
                Option.Some(r) => r.*,
                Option.None() => 0,
            },
            Option.None() => 0,
        };
        h.slots = Vec.new();
        let k3 = h.pool.put(12);
        h.slots.push(Slot { key: k3 });
        let c = h.pool.get(h.slots.at(0).*.key) match {
            Option.Some(r) => r.*,
            Option.None() => 0,
        };

        var pre = Holder { pool: Pool.<i64>.new(), slots: Vec.new() };
        let kp = pre.pool.put(7);
        pre.slots.push(Slot { key: kp });
        let hp = pre@s;
        let d = hp.pool.get(hp.slots.at(0).*.key) match {
            Option.Some(r) => r.*,
            Option.None() => 0,
        };

        // 10 + 20 + 20 + 12 + 7 = 69
        if a + b + popped + c + d == 69 { return 0; }
        return 1;
    }
}
"#,
        0,
    );
}

#[test]
fn pool_key_scope_placed_struct_counterexamples_rejected() {
    let dir = temp_dir("scope_placed_counterexamples");
    const WRONG_POOL: &str = "Pool key does not belong to this Pool instance";
    const ESCAPING_BORROW: &str = "EscapingLocalBorrow";

    // 1. Cross-pool push into scope-placed struct's sibling Vec<Key<@self.pool>> MUST be rejected.
    expect_safe_reject(
        &dir,
        "scope_placed_cross_pool_push",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
pub fn main() -> i32 {
    var other = Pool.<i64>.new();
    let ok = other.put(9);
    s: {
        let h = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        h.keys.push(ok);
        return 0;
    }
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 2. Two distinct Holders placed in the SAME scope `@s`: reading h1's key from h2's pool
    //    MUST be rejected (their sibling pools have distinct identities, not shared `@s`).
    expect_safe_reject(
        &dir,
        "scope_placed_same_scope_two_holders_cross_read",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
pub fn main() -> i32 {
    s: {
        let h1 = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        let h2 = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        let k1 = h1.pool.put(42);
        h1.keys.push(k1);
        let _ = h2.pool.put(99);
        return h2.pool.get(h1.keys.at(0).*) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 3. Replacing pool on scope-placed Holder without clearing sibling keys MUST be rejected.
    expect_safe_reject(
        &dir,
        "scope_placed_replace_pool_stale_keys",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
pub fn main() -> i32 {
    s: {
        let h = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        let k = h.pool.put(42);
        h.keys.push(k);
        h.pool = Pool.<i64>.new();
        let _ = h.pool.put(99);
        return h.pool.get(h.keys.at(0).*) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );

    // 4a. Swapping pool directly on scope-placed Holder MUST be rejected (borrow/safety violation).
    expect_safe_reject(
        &dir,
        "scope_placed_swap_pool_stale_keys",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
impl Holder {
    fn push_val(self~, v: i64) {
        let k = .pool.put(v);
        .keys.push(k);
    }
}
pub fn main() -> i32 {
    var other = Pool.<i64>.new();
    let _ = other.put(99);
    s: {
        let h = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        h.push_val(42);
        swap(h.pool, other);
        return h.pool.get(h.keys.at(0).*) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
"#,
        "E-SAFETY-SOLVE",
        "LoanConflict",
    );

    // 4b. Method replacing `.pool` without clearing sibling keys on scope-placed Holder MUST be rejected.
    expect_safe_reject(
        &dir,
        "scope_placed_method_reset_pool_stale_keys",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
impl Holder {
    fn push_val(self~, v: i64) {
        let k = .pool.put(v);
        .keys.push(k);
    }
    fn bad_reset(self~) {
        .pool = Pool.<i64>.new();
    }
}
pub fn main() -> i32 {
    s: {
        let h = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        h.push_val(42);
        h.bad_reset();
        return h.pool.get(h.keys.at(0).*) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 5. Placing an inconsistent Holder (after swap) into `@s` MUST be rejected.
    expect_safe_reject(
        &dir,
        "scope_place_inconsistent_swapped_holder",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
impl Holder {
    fn push_val(self~, v: i64) {
        let k = .pool.put(v);
        .keys.push(k);
    }
}
pub fn main() -> i32 {
    var other = Pool.<i64>.new();
    let _ = other.put(99);
    var tmp = Holder { pool: Pool.<i64>.new(), keys: Vec.new() };
    tmp.push_val(42);
    swap(tmp.pool, other);
    s: {
        let h = tmp@s;
        return h.pool.get(h.keys.at(0).*) match {
            Option.Some(r) => i32(r.*),
            Option.None() => 0,
        };
    }
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 6. Escaping a borrow from scope-placed Holder's pool out of `@s` MUST be rejected.
    expect_safe_reject(
        &dir,
        "scope_placed_pool_ref_escape_scope",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
pub fn main() -> i32 {
    var leaked: Option<i64^> = Option.None();
    s: {
        let h = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        let k = h.pool.put(42);
        h.keys.push(k);
        leaked = h.pool.get(h.keys.at(0).*);
    }
    return leaked match {
        Option.Some(r) => i32(r.*),
        Option.None() => 0,
    };
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );

    // 7. Escaping a borrowed element reference from scope-placed Holder's sibling Vec out of `@s` MUST be rejected.
    expect_safe_reject(
        &dir,
        "scope_placed_vec_elem_ref_escape_scope",
        r#"
struct Holder {
    pool: Pool<i64>,
    keys: Vec<Key<@self.pool>>,
}
pub fn main() -> i32 {
    var leaked: Option<Key<@s>^> = Option.None();
    s: {
        let h = Holder { pool: Pool.<i64>.new(), keys: Vec.new() }@s;
        let k = h.pool.put(42);
        h.keys.push(k);
        leaked = Option.Some(h.keys.at(0));
    }
    return leaked match {
        Option.Some(_) => 1,
        Option.None() => 0,
    };
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );
}

#[test]
fn self_pool_option_key_none_some_branch_method_and_scope_placement_dual_backend() {
    let dir = temp_dir("self_pool_opt_pos");
    run_dual_native(
        &dir,
        "self_pool_opt_pos",
        r#"
struct Host {
    entries: Pool<i32>,
    saved: Option<Key<@self.entries>>,
}

impl Host {
    fn save_val(self~, v: i32) {
        let k = .entries.put(v);
        .saved = Option.Some(k);
    }

    fn read_saved(self^) -> i32 {
        return .saved match {
            Option.Some(k) => .entries.get(k) match {
                Option.Some(r) => r.*,
                Option.None() => -1,
            },
            Option.None() => 0,
        };
    }

    fn reset(self~) {
        .saved = Option.None();
        .entries = Pool.<i32>.new();
    }

    fn reset_if_none(self~) {
        .saved match {
            Option.None() => {
                .entries = Pool.<i32>.new();
                return;
            },
            Option.Some(_) => {},
        };
    }
}

fn touch(h: Host^) -> i32 {
    return h.read_saved();
}

fn make_branched(cond: bool) -> Host {
    var p = Pool.<i32>.new();
    let opt = if cond {
        let k = p.put(31);
        Option.Some(k)
    } else {
        Option.None()
    };
    return Host { entries: p, saved: opt };
}

pub fn main() -> i32 {
    // 1. Construct with Option.None() and borrow
    var h = Host { entries: Pool.<i32>.new(), saved: Option.None() };
    if h.entries.len() != 0 || touch(h^) != 0 { return 1; }

    // 2. Assign Some(k), read, clear back to None, touch, then replace pool directly
    let k1 = h.entries.put(17);
    h.saved = Option.Some(k1);
    if touch(h^) != 17 { return 2; }
    h.saved = Option.None();
    if touch(h^) != 0 { return 3; }
    h.entries = Pool.<i32>.new();
    if h.entries.len() != 0 { return 4; }

    // 3. Method-internal save -> read -> clear + pool replace -> reset_if_none
    h.save_val(29);
    if h.read_saved() != 29 { return 5; }
    h.reset();
    if h.read_saved() != 0 || h.entries.len() != 0 { return 6; }
    h.reset_if_none();
    if h.entries.len() != 0 { return 7; }

    // 4. Branch join Some(k) / None into Host constructor
    let b_some = make_branched(true);
    let b_none = make_branched(false);
    if b_some.read_saved() != 31 || b_none.read_saved() != 0 { return 8; }

    // 5. Scope-placed Host with Option<Key<@self.entries>>
    s: {
        let sh = Host { entries: Pool.<i32>.new(), saved: Option.None() }@s;
        if sh.read_saved() != 0 { return 9; }
        let sk = sh.entries.put(42);
        sh.saved = Option.Some(sk);
        if sh.read_saved() != 42 { return 10; }
        sh.saved = Option.None();
        if sh.read_saved() != 0 { return 11; }
    }
    return 0;
}
"#,
        0,
    );
}

#[test]
fn self_pool_option_key_negatives_strictly_rejected() {
    let dir = temp_dir("self_pool_opt_neg");
    const WRONG_POOL: &str = "Pool key does not belong to this Pool instance";
    const ESCAPING_BORROW: &str = "EscapingLocalBorrow";

    // 1. Construct Host with Option.Some(foreign_key) MUST be rejected.
    expect_safe_reject(
        &dir,
        "opt_ctor_foreign_key",
        r#"
struct Host {
    entries: Pool<i32>,
    saved: Option<Key<@self.entries>>,
}
pub fn main() -> i32 {
    var other = Pool.<i32>.new();
    let fk = other.put(1);
    let h = Host { entries: Pool.<i32>.new(), saved: Option.Some(fk) };
    if h.entries.len() == 0 { return 0; }
    return 1;
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 2. Assign h.saved = Option.Some(foreign_key) MUST be rejected.
    expect_safe_reject(
        &dir,
        "opt_assign_foreign_key",
        r#"
struct Host {
    entries: Pool<i32>,
    saved: Option<Key<@self.entries>>,
}
pub fn main() -> i32 {
    var other = Pool.<i32>.new();
    let fk = other.put(1);
    var h = Host { entries: Pool.<i32>.new(), saved: Option.None() };
    h.saved = Option.Some(fk);
    if h.entries.len() == 0 { return 0; }
    return 1;
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 3. Branch join Option.Some(foreign_key) / Option.None() into Host constructor MUST be rejected.
    expect_safe_reject(
        &dir,
        "opt_branch_foreign_key",
        r#"
struct Host {
    entries: Pool<i32>,
    saved: Option<Key<@self.entries>>,
}
fn bad(cond: bool) -> i32 {
    var p = Pool.<i32>.new();
    var other = Pool.<i32>.new();
    let opt = if cond {
        Option.Some(other.put(7))
    } else {
        Option.None()
    };
    let h = Host { entries: p, saved: opt };
    return i32(h.entries.len());
}
pub fn main() -> i32 {
    return bad(true);
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 4. Replacing h.entries while h.saved = Option.Some(k) is still active MUST be rejected.
    expect_safe_reject(
        &dir,
        "opt_replace_pool_with_live_some",
        r#"
struct Host {
    entries: Pool<i32>,
    saved: Option<Key<@self.entries>>,
}
fn touch(h: Host^) -> i32 {
    return h.saved match {
        Option.Some(k) => h.entries.get(k) match {
            Option.Some(r) => r.*,
            Option.None() => 0,
        },
        Option.None() => 0,
    };
}
pub fn main() -> i32 {
    var h = Host { entries: Pool.<i32>.new(), saved: Option.None() };
    let k = h.entries.put(42);
    h.saved = Option.Some(k);
    h.entries = Pool.<i32>.new();
    return touch(h^);
}
"#,
        "E-SAFETY-SOLVE",
        ESCAPING_BORROW,
    );

    // 5. Method replacing .entries without clearing .saved MUST be rejected.
    expect_safe_reject(
        &dir,
        "opt_method_replace_pool_without_clearing_saved",
        r#"
struct Host {
    entries: Pool<i32>,
    saved: Option<Key<@self.entries>>,
}
impl Host {
    fn bad_reset(self~) {
        .entries = Pool.<i32>.new();
    }
}
pub fn main() -> i32 {
    var h = Host { entries: Pool.<i32>.new(), saved: Option.None() };
    h.bad_reset();
    return 0;
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );

    // 6. Scope-placed Host assigning Option.Some(foreign_key) MUST be rejected.
    expect_safe_reject(
        &dir,
        "opt_scope_placed_foreign_key",
        r#"
struct Host {
    entries: Pool<i32>,
    saved: Option<Key<@self.entries>>,
}
pub fn main() -> i32 {
    var other = Pool.<i32>.new();
    let fk = other.put(5);
    s: {
        let sh = Host { entries: Pool.<i32>.new(), saved: Option.None() }@s;
        sh.saved = Option.Some(fk);
    }
    return 0;
}
"#,
        "E-SAFETY-SOLVE",
        WRONG_POOL,
    );
}
