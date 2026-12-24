//! Dual-backend native + interpreter acceptance tests for ZIL 2.0 surface syntax,
//! error/option chaining (`!`, `?.`, `?[`, `??`, `??=`, `a?.f = rhs`),
//! explicit `.ok`/`.err`, `t?`/`t^?`/`t~?` patterns, raw pointers (`T^&`, `T~&`,
//! `c_void`, `x.^&`, `x.~&`, `Option<RawPtr>` null niche, C FFI), reserved
//! capability traits (`Send`/`Share`/`Linear`/`StableAddr`/`SyncOnly`), and
//! `#name { ... }` syntax extensions.
//!
//! Covers all 9 chaining & raw-pointer cases from `zil_scope.md` §12 plus
//! nearest negative cases.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zil-surface-chaining-raw-{name}-{}",
        std::process::id()
    ));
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

fn run_dual_native(dir: &Path, label: &str, src: &str, extra_c: &[PathBuf], expected_exit: i32) {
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
            extra_c_sources: extra_c.to_vec(),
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

fn run_interp_and_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    // 1. Interpreter path (Source -> Typeck -> Solve -> Check -> Interp)
    let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
        .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 200_000 })
        .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 200_000 },
    )
    .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
    let main_id = verified
        .module()
        .functions
        .iter()
        .position(|f| f.name == "main")
        .map(zil_ir::body::FnId::from_index)
        .expect("main fn");
    let val = zil_interp::evaluate(
        &verified,
        main_id,
        Vec::new(),
        zil_interp::EvalBudget {
            steps: 200_000,
            call_depth: 64,
        },
    )
    .unwrap_or_else(|e| panic!("interp failed for {label}: {e:?}"));
    assert_eq!(
        val,
        zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: u128::from(expected_exit as u32),
        },
        "interp result mismatch for {label}"
    );

    // 2. Dual native backends (Clang + LLVM-API x O0/O2)
    run_dual_native(dir, label, src, &[], expected_exit);
}

fn assert_rejected(dir: &Path, label: &str, src: &str, expected_substr: &str) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_ne!(
        report.status,
        ResultCategory::Success,
        "expected rejection for {label}, but compilation succeeded"
    );
    let rendered = format!("{:?}", report.diagnostics);
    assert!(
        rendered.contains(expected_substr),
        "expected diagnostic containing `{expected_substr}` for {label}, got: {rendered}"
    );
}

#[test]
fn chaining_propagate_coalesce_assign_and_patterns_dual_backend() {
    let dir = temp_dir("chaining-positive");
    let src = r#"
enum ErrA { FailA(i32), }
enum ErrB { FailB(i32), }

struct Leaf {
    val: i32,
}

struct Node {
    leaf: Leaf?,
    items: [i32; 3],
}

impl Node {
    fn get_leaf(self: Self^) -> Leaf? {
        return self.leaf;
    }

    fn fallible_val(self: Self^, should_fail: bool) -> Leaf!ErrA {
        if should_fail {
            return .err(ErrA.FailA(7));
        }
        return Leaf { val: 19 };
    }
}

struct Wrapper<T> {
    inner: T,
}

// Generic parametricity: must NOT peel T even when instantiated with T = i32?
fn unwrap_wrapper_opt<T: Copy>(w: Wrapper<T>?) -> T? {
    return w?.inner;
}

// §12 case 6: x! on T!A inside fn returning U!(A | B) auto-injects ErrA
fn propagate_sub_error(fail_a: bool, fail_b: bool) -> i32!(ErrA | ErrB) {
    let n = Node { leaf: Option::<Leaf>.None(), items: [10, 20, 30] };
    let leaf = n.fallible_val(fail_a)!;
    if fail_b {
        return .err(ErrB.FailB(9));
    }
    return leaf.val;
}

// §12 case 7: a?.b()!.c with a == None skips calling b() and returns None
fn chain_skip_call_when_none(opt: Node?, fail: bool) -> i32?!ErrA {
    return opt?.fallible_val(fail)!.val;
}

// §12 case 8: load ?? default on T!E discards error lazily
fn load_num(ok: bool) -> i32!ErrA {
    if ok {
        return 42;
    }
    return .err(ErrA.FailA(5));
}

// Helper to observe lazy RHS evaluation in `??=` and `a?.f = rhs`
fn bump_val(counter: i32~, val: i32) -> i32 {
    counter.* += 1;
    return val;
}

// Explicit .ok / .err when ok and err payload types are identical (i32!i32)
fn make_same_type_union(want_ok: bool) -> i32!i32 {
    if want_ok {
        return .ok(11);
    }
    return .err(22);
}

fn main() -> i32 {
    // 1. Auto-inject propagation (§12 case 6)
    var r1: i32 = 0;
    propagate_sub_error(false, false) match {
        .ok(v) => { r1 = v; },
        .err(_) => { return 1; },
    };
    if r1 != 19 { return 2; }

    var r1_err: i32 = 0;
    propagate_sub_error(true, false) match {
        .ok(_) => { return 3; },
        .err(e) => {
            e match {
                ErrA(a) => {
                    a match {
                        ErrA.FailA(code) => { r1_err = code; }
                    }
                },
                ErrB(_) => { return 4; },
            }
        }
    };
    if r1_err != 7 { return 5; }

    // 2. a?.b()!.c short-circuits when a == None without invoking b() (§12 case 7)
    let none_node: Node? = Option::<Node>.None();
    chain_skip_call_when_none(none_node, true) match {
        .ok(opt_v) => {
            if opt_v.is_some() { return 6; }
        },
        .err(_) => { return 7; },
    };
    let some_node: Node? = Option::<Node>.Some(Node {
        leaf: Option::<Leaf>.Some(Leaf { val: 33 }),
        items: [4, 5, 6],
    });
    chain_skip_call_when_none(some_node, false) match {
        .ok(opt_v) => {
            if opt_v.expect("expected leaf val") != 19 { return 8; }
        },
        .err(_) => { return 9; },
    };

    // 3. Optional chaining member + method + index flattening (R?) and optional-array `?[i]`
    let leaf_v = some_node?.get_leaf()?.val ?? 0;
    if leaf_v != 33 { return 10; }
    let idx_v = some_node?.items[1] ?? 0;
    if idx_v != 5 { return 11; }
    let none_idx = none_node?.items[1] ?? 99;
    if none_idx != 99 { return 12; }
    let some_arr: [i32; 3]? = Option::<[i32; 3]>.Some([7, 8, 9]);
    let none_arr: [i32; 3]? = Option::<[i32; 3]>.None();
    if (some_arr?[2] ?? 0) != 9 || (none_arr?[2] ?? 44) != 44 { return 27; }

    // 4. Coalesce on T!E discarding error (§12 case 8) + right-associativity
    let c1 = load_num(true) ?? 100;
    let c2 = load_num(false) ?? 100;
    let c3 = load_num(false) ?? load_num(true) ?? 0;
    if c1 != 42 || c2 != 100 || c3 != 42 { return 13; }

    // 5. Coalesce with diverging RHS `continue` (§12 case 9)
    let table: [i32?; 4] = [
        Option::<i32>.Some(3),
        Option::<i32>.None(),
        Option::<i32>.Some(7),
        Option::<i32>.None(),
    ];
    var sum: i32 = 0;
    for i in 0..4 {
        let v = table[i] ?? continue;
        sum += v;
    }
    if sum != 10 { return 14; }

    // 6. Coalesce assign `??=` (single eval, lazy RHS)
    var slot: i32? = Option::<i32>.None();
    var evals: i32 = 0;
    slot ??= bump_val(evals~, 55);
    slot ??= bump_val(evals~, 99);
    if evals != 1 || slot.unwrap() != 55 { return 15; }

    // 7. Optional-chain assignment `a?.f = rhs` (lazy RHS skipped when None)
    var maybe_leaf: Leaf? = Option::<Leaf>.None();
    var side_eff: i32 = 0;
    maybe_leaf?.val = bump_val(side_eff~, 77);
    if side_eff != 0 { return 16; }
    maybe_leaf = Option::<Leaf>.Some(Leaf { val: 1 });
    maybe_leaf?.val = bump_val(side_eff~, 77);
    if side_eff != 1 || maybe_leaf.unwrap().val != 77 { return 17; }

    // 8. Generic parametricity: Wrapper<i32?>? -> (i32?)? (NOT flattened to i32?)
    let wrapped_none: Wrapper<i32?>? = Option::<Wrapper<i32?>>.Some(Wrapper::<i32?> {
        inner: Option::<i32>.None(),
    });
    let res_nested: i32?? = unwrap_wrapper_opt::<i32?>(wrapped_none);
    if !res_nested.is_some() { return 18; }
    if res_nested.unwrap().is_some() { return 19; }

    // 9. Patterns `t?`, `t^?`, `t~?`
    var num_opt: i32? = Option::<i32>.Some(10);
    num_opt match {
        v~? => { v.* += 5; },
        _ => { return 20; },
    };
    var seen: i32 = 0;
    num_opt match {
        v^? => { seen = v.*; },
        _ => { return 21; },
    };
    if seen != 15 { return 22; }

    // 10. Explicit .ok / .err on identical payload types (i32!i32)
    var ok_v: i32 = 0;
    var err_v: i32 = 0;
    make_same_type_union(true) match {
        .ok(v) => { ok_v = v; },
        .err(_) => { return 23; },
    };
    make_same_type_union(false) match {
        .ok(_) => { return 24; },
        .err(e) => { err_v = e; },
    };
    if ok_v != 11 || err_v != 22 { return 25; }

    // 11. Bitwise XOR `|^` / `|^=` and unified `!` (bool + integer bitwise NOT)
    var bits: u8 = 0x0Fu8;
    bits |^= 0x33u8;
    let inv: u8 = !0u8;
    if bits != 0x3Cu8 || inv != 0xFFu8 || !false != true { return 26; }

    return 0;
}
"#;
    run_interp_and_dual_native(&dir, "chaining_all", src, 0);
}

#[test]
fn raw_pointers_unsafe_and_c_ffi_dual_backend() {
    let dir = temp_dir("raw-ptr-positive");

    // 1. Pure ZIL raw pointer operations (interp + dual native):
    // §12 case 4: let p = x.^&; x = 2; (taking raw addr creates NO borrow loan)
    // plus .addr(), .add(n), .cast::<U>(), .cast_const(), .cast_mut(), Option<RawPtr> null niche
    let pure_src = r#"
fn main() -> i32 {
    // §12 case 4: taking raw addr does not lock `x`
    var x: i32 = 1;
    let p_ro: i32^& = x.^&;
    x = 2;
    let mut_p: i32~& = x.~&;
    var read_back: i32 = 0;
    unsafe {
        read_back = p_ro.*;
        mut_p.* = 42;
    }
    if read_back != 2 || x != 42 { return 1; }

    // Safe coercions: T~ -> T~&, T~ -> T^&, T^ -> T^&, T~& -> T^&, -> c_void^&/c_void~&
    let r_mut: i32~ = x~;
    let from_ref_mut: i32~& = r_mut;
    let from_ref_ro: i32^& = from_ref_mut;
    let opaque_ro: c_void^& = from_ref_ro;
    let opaque_rw: c_void~& = from_ref_mut;
    if from_ref_ro.addr() == 0usize || opaque_ro.addr() != opaque_rw.addr() { return 2; }
    if from_ref_ro != p_ro { return 3; }

    // Array element pointer arithmetic via unsafe .add(n) + cast_const/cast_mut
    var arr: [i32; 4] = [10, 20, 30, 40];
    let base: i32~& = arr[0].~&;
    var sum: i32 = 0;
    unsafe {
        let p2: i32~& = base.add(2);
        p2.* = 35;
        let p3_ro: i32^& = base.cast_const().add(3);
        let p1_rw: i32~& = base.cast_const().cast_mut().add(1);
        p1_rw.* = 25;
        sum = arr[0] + arr[1] + arr[2] + p3_ro.*;
    }
    if sum != 110 { return 4; }

    // Option<RawPtr> null-niche representation
    let none_ptr: i32^&? = Option::<i32^&>.None();
    let some_ptr: i32^&? = Option::<i32^&>.Some(x.^&);
    if none_ptr.is_some() || !some_ptr.is_some() { return 5; }
    var niche_val: i32 = 0;
    unsafe {
        niche_val = some_ptr.unwrap().*;
    }
    if niche_val != 42 { return 6; }

    return 0;
}
"#;
    run_dual_native(&dir, "raw_ptr_pure", pure_src, &[], 0);

    // 2. C FFI with `T^&`, `T~&`, `c_void~&`, `Option<i32^&>` (null pointer)
    let c_path = dir.join("raw_ffi.c");
    std::fs::write(
        &c_path,
        r#"
#include <stdint.h>
#include <stddef.h>

int32_t c_read_and_bump(const int32_t *src, int32_t *dst) {
    if (!src || !dst) return -1;
    int32_t old = *dst;
    *dst = *src + old;
    return *dst;
}

int32_t c_is_null_ptr(const int32_t *p) {
    return p == NULL ? 1 : 0;
}

void *c_echo_opaque(void *p) {
    return p;
}
"#,
    )
    .expect("write C helper");

    let ffi_src = r#"
extern "C" fn c_read_and_bump(src: i32^&, dst: i32~&) -> i32;
extern "C" fn c_is_null_ptr(p: i32^&?) -> i32;
extern "C" fn c_echo_opaque(p: c_void~&) -> c_void~&;

fn main() -> i32 {
    let a: i32 = 17;
    var b: i32 = 25;
    var res: i32 = 0;
    var null_flag: i32 = 0;
    var nonnull_flag: i32 = 0;
    var roundtrip_ok: bool = false;
    unsafe {
        res = c_read_and_bump(a.^&, b.~&);
        null_flag = c_is_null_ptr(Option::<i32^&>.None());
        nonnull_flag = c_is_null_ptr(Option::<i32^&>.Some(a.^&));
        let op: c_void~& = b.~&;
        let echoed: c_void~& = c_echo_opaque(op);
        let back: i32~& = echoed.cast::<i32>();
        roundtrip_ok = (back.* == 42);
    }
    if res != 42 || b != 42 { return 1; }
    if null_flag != 1 || nonnull_flag != 0 { return 2; }
    if !roundtrip_ok { return 3; }
    return 0;
}
"#;
    run_dual_native(&dir, "raw_ptr_ffi", ffi_src, &[c_path], 0);
}

#[test]
fn chaining_raw_ptr_and_reserved_trait_negatives_rejected() {
    let dir = temp_dir("negatives");

    // §12 case 1: write through read-only raw pointer T^& -> REJECT
    assert_rejected(
        &dir,
        "neg_write_through_readonly_raw_ptr",
        r#"
fn main() -> i32 {
    var x: i32 = 1;
    let p: i32^& = x.^&;
    unsafe { p.* = 2; }
    return x;
}
"#,
        "E-ASSIGN-IMMUTABLE",
    );

    // §12 case 2: deref raw pointer outside `unsafe` -> REJECT
    assert_rejected(
        &dir,
        "neg_deref_raw_ptr_outside_unsafe",
        r#"
fn main() -> i32 {
    let x: i32 = 1;
    let p: i32^& = x.^&;
    return p.*;
}
"#,
        "E-UNSAFE-REQUIRED",
    );

    // §12 case 3: taking writable raw address `.~&` of immutable `let` -> REJECT
    assert_rejected(
        &dir,
        "neg_mut_addr_of_immutable",
        r#"
fn main() -> i32 {
    let x: i32 = 1;
    let p: i32~& = x.~&;
    return i32(p.addr());
}
"#,
        "E-ASSIGN-IMMUTABLE",
    );

    // Raw pointer .add(n) outside unsafe -> REJECT
    assert_rejected(
        &dir,
        "neg_ptr_add_outside_unsafe",
        r#"
fn main() -> i32 {
    let arr: [i32; 2] = [1, 2];
    let p: i32^& = arr[0].^&;
    let q = p.add(1);
    return i32(q.addr());
}
"#,
        "E-UNSAFE-REQUIRED",
    );

    // Raw pointer .cast_mut() outside unsafe -> REJECT
    assert_rejected(
        &dir,
        "neg_ptr_cast_mut_outside_unsafe",
        r#"
fn main() -> i32 {
    let x: i32 = 1;
    let p: i32^& = x.^&;
    let q: i32~& = p.cast_mut();
    return i32(q.addr());
}
"#,
        "E-UNSAFE-REQUIRED",
    );

    // Bare c_void by value -> REJECT
    assert_rejected(
        &dir,
        "neg_bare_c_void_value",
        r#"
fn bad(v: c_void) -> i32 {
    return 0;
}
fn main() -> i32 { return 0; }
"#,
        "c_void",
    );

    // §12 case 5: x! on T? inside fn returning U!E -> REJECT with `ok_or` hint
    assert_rejected(
        &dir,
        "neg_propagate_option_in_error_union_fn",
        r#"
enum E { Missing, }
fn bad(opt: i32?) -> i32!E {
    let v = opt!;
    return v;
}
fn main() -> i32 { return 0; }
"#,
        "ok_or",
    );

    // Legacy error_ok / error_err rejected
    assert_rejected(
        &dir,
        "neg_legacy_error_ok",
        r#"
enum E { Fail, }
fn bad() -> i32!E {
    return error_ok::<E, i32>(1);
}
fn main() -> i32 { return 0; }
"#,
        "E-LEGACY-SYNTAX",
    );

    // Legacy Transfer / Sync reserved traits rejected with migration message
    assert_rejected(
        &dir,
        "neg_legacy_transfer_bound",
        r#"
fn bad<T: Transfer>(x: T) -> T { return x; }
fn main() -> i32 { return 0; }
"#,
        "Send",
    );
    assert_rejected(
        &dir,
        "neg_legacy_sync_bound",
        r#"
fn bad<T: Sync>(x: T) -> T { return x; }
fn main() -> i32 { return 0; }
"#,
        "Share",
    );

    // User declaration cannot impersonate built-in Send / Share / Linear / StableAddr / SyncOnly
    assert_rejected(
        &dir,
        "neg_redeclare_builtin_linear",
        r#"
trait Linear { fn done(self: Self); }
fn main() -> i32 { return 0; }
"#,
        "compiler-derived capability trait",
    );

    // Optional chain assignment on immutable `let` binding -> REJECT
    assert_rejected(
        &dir,
        "neg_opt_chain_assign_immutable",
        r#"
struct S { x: i32, }
fn main() -> i32 {
    let opt: S? = Option::<S>.Some(S { x: 1 });
    opt?.x = 2;
    return 0;
}
"#,
        "E-ASSIGN-IMMUTABLE",
    );
}
