//! End-to-end dual-backend native execution and safety rejection tests for
//! Batch U3 (L1 Core Usability — G1.4 Mixed Destructuring & Conditional
//! Partial Refill `drop_elab`):
//! 1. Nested reference patterns (`&Struct{..}`, `&mut Enum.Variant(ref mut x)`,
//!    `&(a, b)`, `&.ok(ref v)` / `&.err(ref e)`, `&&val`, nested `ref` patterns).
//! 2. Conditional partial move and conditional/unconditional partial refill
//!    drop elaboration for `Package`, `Record` (`struct`), `Tuple`, and nested
//!    products, verified with exact `Drop` stdout traces and `ByteBuffer`/`Store`.
//! 3. `ErrorUnion` conditional move and partial destructuring cleanup.
//! 4. `SafeReject` safety negatives for illegal moves/mut-borrows through
//!    nested reference patterns and unrefilled conditional partial moves.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-u3-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    std::fs::write(&path, src).expect("write source");
    path
}

fn build_and_run_dual(dir: &Path, entry: &Path) -> (i32, String) {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }

    let mut expected: Option<(i32, String)> = None;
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
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if let Some((prev_code, ref prev_stdout)) = expected {
            assert_eq!(code, prev_code, "exit code mismatch on {label}");
            assert_eq!(stdout, *prev_stdout, "stdout mismatch on {label}");
        } else {
            expected = Some((code, stdout));
        }
    }
    expected.expect("at least one backend ran")
}

fn check_rejected(dir: &Path, name: &str, src: &str, expected_code_prefix: &str) {
    let entry = write_source(dir, &format!("{name}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_ne!(
        report.status,
        ResultCategory::Success,
        "expected `{name}` to be rejected, but it succeeded"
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
fn u3_nested_reference_patterns_native() {
    let dir = temp_dir("nested-ref-patterns");
    let src = r#"
struct Point {
    x: i32,
    y: i32,
}

enum Entry {
    Val(i32),
    Pair(i32, i32),
    Empty,
}

enum Fault {
    Missing(i32),
}

struct BufWrap {
    buf: Vec<u8>,
    tag: i32,
}

fn sum_point_ref(r: Point^) -> i32 {
    let Point { x: a, y: b }^ = r;
    return a + b;
}

fn sum_tuple_ref(r: (i32, i32)^) -> i32 {
    let (a, b)^ = r;
    return a * 10 + b;
}

fn bump_entry_mut(r: Entry~) -> i32 {
    r match {
        Entry.Val(x~)~ => {
            x.* += 7;
            return x.*;
        },
        Entry.Pair(a~, b~)~ => {
            a.* += 1;
            b.* += 2;
            return a.* + b.*;
        },
        Entry.Empty()~ => {
            return 0;
        }
    };
}

fn inspect_error_union_ref(r: (BufWrap!Fault)^) -> i32 {
    r match {
        .ok(wrap^)^ => {
            return i32(wrap.buf.len()) + wrap.tag;
        },
        .err(e^)^ => {
            e match {
                Fault.Missing(code)^ => {
                    return code;
                }
            }
        }
    };
}

fn double_ref_read(r: (i32^)^) -> i32 {
    let ((v)^)^ = r;
    return v;
}

fn read_wrap_ref(r: BufWrap^) -> i32 {
    r match {
        BufWrap { buf: b^, tag: t }^ => {
            return i32(b.len()) + t;
        }
    };
}

fn main() -> i32 {
    // 1. `Struct{..}^` in `let` and `match` (including temporary `p^`)
    let p = Point { x: 4, y: 5 };
    let s1 = sum_point_ref(p^);
    var s2: i32 = 0;
    p^ match {
        Point { x: rx^, y: 5 }^ => { s2 = rx.*; },
        Point { x: _, y: _ }^ => { s2 = 0; }
    };

    // 2. `(a, b)^`
    let tup: (i32, i32) = (2, 3);
    let s3 = sum_tuple_ref(tup^);

    // 3. `Enum.Variant(x~)~`
    var e = Entry.Val(10);
    let s4 = bump_entry_mut(e~);

    // 4. `.ok(v^)^` and `.err(e^)^`
    var buf: Vec<u8> = Vec.new();
    buf.push(1);
    buf.push(2);
    buf.push(3);
    let ok_res: BufWrap!Fault = BufWrap { buf: buf, tag: 0 };
    let err_res: BufWrap!Fault = .err(Fault.Missing(6));
    let s5 = inspect_error_union_ref(ok_res^);
    let s6 = inspect_error_union_ref(err_res^);

    // 5. `((v)^)^` double deref pattern
    let n: i32 = 8;
    let rn: i32^ = n^;
    let s7 = double_ref_read(rn^);

    // 6. `BufWrap { buf: b^, tag: t }^` borrowing owned field without moving
    var buf2: Vec<u8> = Vec.new();
    buf2.push(9);
    let wrap = BufWrap { buf: buf2, tag: 2 };
    let s8 = read_wrap_ref(wrap^) + read_wrap_ref(wrap^);

    // 7. Nested `(pa, pb)^` binding mode
    let pair: (i32, i32) = (1, 4);
    let (pa, pb)^ = pair;
    let s9 = pa.* + pb.*;

    // Expected: s1=9, s2=4, s3=23, s4=17, s5=3, s6=6, s7=8, s8=6, s9=5 => 81
    return s1 + s2 + s3 + s4 + s5 + s6 + s7 + s8 + s9;
}
"#;
    let entry = write_source(&dir, "nested_ref.zil", src);
    let (code, stdout) = build_and_run_dual(&dir, &entry);
    assert_eq!(stdout, "");
    assert_eq!(code, 81);
}

#[test]
fn u3_conditional_partial_move_and_refill_drop_elab_native() {
    let dir = temp_dir("partial-move-refill");
    let src = r#"
extern "C" fn putchar(c: i32) -> i32;

struct Probe {
    code: i32,
}

impl Drop for Probe {
    fn drop(self~) {
        unsafe { putchar(self.code); }
    }
}

struct PairPkg {
    a: Probe,
    b: Probe,
}

struct Single {
    p: Probe,
}

struct PairRec {
    a: Single,
    b: Single,
}

struct OuterPkg {
    inner: PairPkg,
    c: Probe,
}

// 1. Struct conditional partial move WITHOUT refill.
fn pkg_cond_move(cond: bool) {
    let p = PairPkg {
        a: Probe { code: 65 },
        b: Probe { code: 66 }
    };
    if cond {
        let moved = p.a;
        // `moved` ('A') drops here; at function exit only `p.b` ('B') drops.
    }
    unsafe { putchar(124); }
}

// 2. Struct conditional partial move + conditional refill (all 4 combinations).
fn pkg_cond_move_cond_refill(do_move: bool, do_refill: bool) {
    var p = PairPkg {
        a: Probe { code: 65 },
        b: Probe { code: 66 }
    };
    if do_move {
        let moved = p.a;
    }
    if do_refill {
        p.a = Probe { code: 67 };
    }
    unsafe { putchar(124); }
}

// 3. Struct conditional partial move + UNCONDITIONAL refill.
fn pkg_cond_move_uncond_refill(do_move: bool) -> i32 {
    var p = PairPkg {
        a: Probe { code: 65 },
        b: Probe { code: 66 }
    };
    if do_move {
        let moved = p.a;
    }
    p.a = Probe { code: 67 };
    unsafe { putchar(124); }
    return p.a.code + p.b.code;
}

// 4. Record (`struct`) conditional partial move + refill.
fn rec_cond_move(do_move: bool, do_refill: bool) {
    var r = PairRec {
        a: Single { p: Probe { code: 88 } },
        b: Single { p: Probe { code: 89 } }
    };
    if do_move {
        let moved = r.a;
    }
    if do_refill {
        r.a = Single { p: Probe { code: 90 } };
    }
    unsafe { putchar(124); }
}

// 5. Tuple conditional partial move + refill.
fn tup_cond_move(do_move: bool, do_refill: bool) {
    var t: (Single, Single) = (
        Single { p: Probe { code: 49 } },
        Single { p: Probe { code: 50 } }
    );
    if do_move {
        let moved = t.0;
    }
    if do_refill {
        t.0 = Single { p: Probe { code: 51 } };
    }
    unsafe { putchar(124); }
}

// 6. Nested product conditional partial move (`o.inner.a`).
fn nested_cond_move(do_move: bool) {
    let o = OuterPkg {
        inner: PairPkg {
            a: Probe { code: 97 },
            b: Probe { code: 98 }
        },
        c: Probe { code: 99 }
    };
    if do_move {
        let moved = o.inner.a;
    }
    unsafe { putchar(124); }
}

// 7. Vec conditional partial move + refill (real heap owners).
struct StoreHolder {
    items: Vec<i64>,
    buf: Vec<u8>,
}

fn store_partial_refill(do_move: bool) -> i32 {
    var s1: Vec<i64> = Vec.new();
    if !s1.reserve(1) { return -1; }
    s1.push(10);
    var b1: Vec<u8> = Vec.new();
    b1.push(7);
    var h = StoreHolder { items: s1, buf: b1 };
    if do_move {
        let taken = h.items;
        if taken.len() != 1 { return -2; }
    }
    var s2: Vec<i64> = Vec.new();
    if !s2.reserve(1) { return -3; }
    s2.push(20);
    h.items = s2;
    return i32(h.items.at(0).*) + i32(h.buf.len());
}

fn main() -> i32 {
    // 1. pkg_cond_move:
    //    true  => A|B
    //    false => |AB
    pkg_cond_move(true);
    pkg_cond_move(false);
    unsafe { putchar(59); }

    // 2. pkg_cond_move_cond_refill:
    //    (true,  false) => A|B
    //    (false, false) => |AB
    //    (true,  true)  => A|CB
    //    (false, true)  => A|CB  (old A dropped on refill before '|', then C and B drop after '|')
    pkg_cond_move_cond_refill(true, false);
    pkg_cond_move_cond_refill(false, false);
    pkg_cond_move_cond_refill(true, true);
    pkg_cond_move_cond_refill(false, true);
    unsafe { putchar(59); }

    // 3. pkg_cond_move_uncond_refill:
    //    true  => A|CB
    //    false => A|CB
    let r1 = pkg_cond_move_uncond_refill(true);
    let r2 = pkg_cond_move_uncond_refill(false);
    unsafe { putchar(59); }

    // 4. rec_cond_move:
    //    (true,  false) => X|Y
    //    (false, true)  => X|ZY
    rec_cond_move(true, false);
    rec_cond_move(false, true);
    unsafe { putchar(59); }

    // 5. tup_cond_move:
    //    (true,  false) => 1|2
    //    (false, true)  => 1|32
    tup_cond_move(true, false);
    tup_cond_move(false, true);
    unsafe { putchar(59); }

    // 6. nested_cond_move:
    //    true  => a|bc
    //    false => |abc
    nested_cond_move(true);
    nested_cond_move(false);

    // 7. StoreHolder: both branches return 20 + 1 = 21
    let sh1 = store_partial_refill(true);
    let sh2 = store_partial_refill(false);
    if r1 != 133 { return 2; }
    if r2 != 133 { return 3; }
    if sh1 != 21 { return 4; }
    if sh2 != 21 { return 5; }
    return 0;
}
"#;
    let entry = write_source(&dir, "partial_move_refill.zil", src);
    let (code, stdout) = build_and_run_dual(&dir, &entry);
    assert_eq!(code, 0);
    assert_eq!(
        stdout,
        "A|B|AB;A|B|ABA|CBA|CB;A|CBA|CB;X|YX|ZY;1|21|32;a|bc|abc"
    );
}

#[test]
fn u3_error_union_partial_and_conditional_drop_native() {
    let dir = temp_dir("error-union-drop");
    let src = r#"
extern "C" fn putchar(c: i32) -> i32;

struct Probe {
    code: i32,
}

impl Drop for Probe {
    fn drop(self~) {
        unsafe { putchar(self.code); }
    }
}

struct Pair {
    a: Probe,
    b: Probe,
}

struct ErrOwner {
    e: Probe,
}

fn make_pair_res(is_ok: bool) -> Pair!ErrOwner {
    if is_ok {
        return Pair {
            a: Probe { code: 65 },
            b: Probe { code: 66 }
        };
    }
    return .err(ErrOwner { e: Probe { code: 69 } });
}

// 1. Partial destructuring of `.ok(Pair { a, b: _ })`, leaving `b` live on `.ok`
//    and `ErrOwner` live on `.err`.
fn partial_ok_destructure(is_ok: bool) {
    let r: Pair!ErrOwner = make_pair_res(is_ok);
    r match {
        .ok(Pair { a: taken_a, b: _ }) => {
            // `taken_a` ('A') drops at end of arm; `r.ok.b` ('B') drops at function exit.
        },
        .err(_) => {
            // `r.err` ('E') drops at function exit.
        }
    };
    unsafe { putchar(124); }
}

struct OkOwner {
    o: Probe,
}

fn make_probe_res(is_ok: bool) -> OkOwner!ErrOwner {
    if is_ok {
        return OkOwner { o: Probe { code: 79 } };
    }
    return .err(ErrOwner { e: Probe { code: 69 } });
}

// 2. Move `.ok(v)` only, leave `.err(_)` to be dropped by `ErrorUnionPartialDrop`.
fn move_ok_only(is_ok: bool) {
    let r: OkOwner!ErrOwner = make_probe_res(is_ok);
    r match {
        .ok(p) => {
            // `p` ('O') drops at end of arm.
        },
        .err(_) => {
            // `r.err` ('E') drops at function exit.
        }
    };
    unsafe { putchar(124); }
}

// 3. Move both `.ok(v)` and `.err(e)` owning payloads.
fn move_both_arms(is_ok: bool) {
    let r: OkOwner!ErrOwner = make_probe_res(is_ok);
    r match {
        .ok(p) => {
            // `p` ('O') drops at end of arm.
        },
        .err(e) => {
            // `e` ('E') drops at end of arm.
        }
    };
    unsafe { putchar(124); }
}

fn main() -> i32 {
    // 1. partial_ok_destructure:
    //    true  => A|B
    //    false => |E
    partial_ok_destructure(true);
    partial_ok_destructure(false);
    unsafe { putchar(59); }

    // 2. move_ok_only:
    //    true  => O|
    //    false => |E
    move_ok_only(true);
    move_ok_only(false);
    unsafe { putchar(59); }

    // 3. move_both_arms:
    //    true  => O|
    //    false => E|
    move_both_arms(true);
    move_both_arms(false);
    return 0;
}
"#;
    let entry = write_source(&dir, "error_union_drop.zil", src);
    let (code, stdout) = build_and_run_dual(&dir, &entry);
    assert_eq!(code, 0);
    assert_eq!(stdout, "A|B|E;O||E;O|E|");
}

#[test]
fn u3_safety_negatives_safe_reject() {
    let dir = temp_dir("safety-negatives");

    // Negative 1: Moving a non-Copy field out through a shared `^` nested pattern.
    check_rejected(
        &dir,
        "neg_move_through_shared_ref_pattern",
        r#"
struct Holder {
    buf: Vec<u8>,
}

fn bad(r: Holder^) -> i32 {
    let Holder { buf: b }^ = r;
    return i32(b.len());
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-SAFETY",
    );

    // Negative 2: Moving a non-Copy field out through a `~` nested pattern.
    check_rejected(
        &dir,
        "neg_move_through_mut_ref_pattern",
        r#"
struct Holder {
    buf: Vec<u8>,
}

fn bad(r: Holder~) -> i32 {
    let Holder { buf: b }~ = r;
    return i32(b.len());
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-SAFETY",
    );

    // Negative 3: Binding `x~` through a shared `^` nested pattern.
    check_rejected(
        &dir,
        "neg_ref_mut_through_shared_ref_pattern",
        r#"
enum Entry {
    Val(i32),
    Empty,
}

fn bad(r: Entry^) -> i32 {
    r match {
        Entry.Val(x~)^ => {
            x.* = 99;
            return x.*;
        },
        Entry.Empty()^ => {
            return 0;
        }
    };
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-SAFETY",
    );

    // Negative 4: Matching `~` pattern against a shared `^` reference.
    check_rejected(
        &dir,
        "neg_amp_mut_on_shared_ref",
        r#"
struct Point { x: i32, y: i32, }

fn bad(r: Point^) -> i32 {
    let Point { x: a, y: b }~ = r;
    return a + b;
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-TYPE",
    );

    // Negative 5: Using a conditionally moved-out field without refilling it (`UseOfMaybeUninit`).
    check_rejected(
        &dir,
        "neg_use_maybe_uninit_field",
        r#"
struct Pair {
    a: Vec<u8>,
    b: Vec<u8>,
}

fn bad(cond: bool) -> i32 {
    let p = Pair { a: Vec.new(), b: Vec.new() };
    if cond {
        let taken = p.a;
    }
    return i32(p.a.len());
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-SAFETY",
    );

    // Negative 6: Moving a field out of a `user_drop` type conditionally.
    check_rejected(
        &dir,
        "neg_partial_move_user_drop",
        r#"
struct Wrap {
    buf: Vec<u8>,
}

struct Guard {
    inner: Wrap,
}

impl Drop for Guard {
    fn drop(self~) {
        let _ = self.inner.buf.len();
    }
}

fn bad(cond: bool) -> i32 {
    let g = Guard { inner: Wrap { buf: Vec.new() } };
    if cond {
        let taken = g.inner;
    }
    return 0;
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-SAFETY",
    );
}
