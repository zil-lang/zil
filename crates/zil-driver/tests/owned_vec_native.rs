//! End-to-end dual-backend native & safety tests for first-class owned `Vec<T>`
//! (`push`/`try_push`/`pop`/`reserve`/`truncate`/`clear`/`at`/`at_mut`/
//! `as_slice`/`as_mut_slice`, direct `v[i]` indexing, element `Drop`, and borrow checking).

mod contract_semantics_support;

use contract_semantics_support::{
    build_and_run_dual_with_c, check_rejected, temp_dir, write_source,
};
use zil_base::ResultCategory;

#[test]
fn vec_basic_ops_growth_and_indexing_execute_natively() {
    let dir = temp_dir("owned-vec-basic-ops");
    let src = r#"
fn push_many(v: Vec<i64>~, count: i64) {
    var i: i64 = 0;
    while i < count {
        v.push(i * 3);
        i = i + 1;
    }
}

fn sum_slice(s: [i64]^) -> i64 {
    var total: i64 = 0;
    var i: usize = 0;
    while i < usize(s.len()) {
        total = total + s[i];
        i = i + 1;
    }
    return total;
}

pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    if !xs.is_empty() { return 1; }
    if xs.len() != 0 { return 2; }
    if xs.capacity() != 0 { return 3; }

    // Push past initial capacity (8 -> 16 -> 32) via `&mut Vec<i64>` helper.
    push_many(xs~, 20);
    if xs.is_empty() { return 4; }
    if xs.len() != 20 { return 5; }
    if xs.capacity() < 20 { return 6; }

    // Direct indexing read/write and `at`/`at_mut`.
    if xs[0] != 0 || xs[19] != 57 { return 7; }
    xs[1] = 100;
    let p: i64~ = xs.at_mut(2);
    p.* = 200;
    if xs.at(1).* != 100 || xs.at(2).* != 200 { return 8; }

    // Slice views (shared & exclusive).
    if true {
        let ms: [i64]~ = xs.as_mut_slice();
        ms[0] = 7;
    }
    let s: [i64]^ = xs.as_slice();
    if s.len() != 20 { return 9; }
    if s[0] != 7 || s[1] != 100 || s[2] != 200 { return 10; }
    let total_before = sum_slice(s);
    if total_before != 868 { return 11; }

    // `pop()` returns `Option<T>`.
    xs.pop() match {
        Option.Some(v) => {
            if v != 57 { return 12; }
        }
        Option.None() => { return 13; }
    };
    if xs.len() != 19 { return 14; }

    // `truncate()` and `try_push()` within reserved capacity.
    if !xs.truncate(3) { return 15; }
    if xs.len() != 3 { return 16; }
    if xs.truncate(99) { return 17; }
    if !xs.reserve(32) { return 18; }
    if xs.capacity() < 32 { return 19; }
    xs.try_push(500) match {
        .ok(_) => {}
        .err(_) => { return 20; }
    };
    if xs.len() != 4 || xs[3] != 500 { return 21; }

    // `clear()` resets len to 0 and subsequent `pop()` is `None`.
    xs.clear();
    if !xs.is_empty() { return 22; }
    xs.pop() match {
        Option.None() => {}
        Option.Some(_) => { return 23; }
    };

    // `try_push()` on zero-capacity Vec returns `.err(val)`.
    var empty: Vec<i64> = Vec.new();
    empty.try_push(42) match {
        .ok(_) => { return 24; }
        .err(returned) => {
            if returned != 42 { return 25; }
        }
    };
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_nested_and_element_drop_execute_natively() {
    let dir = temp_dir("owned-vec-drop");
    let src = r#"
pub struct Tracker {
    pub counter: i64~&,
    pub weight: i64,
}

impl Drop for Tracker {
    fn drop(self: Self~) {
        unsafe {
            self.counter.* = self.counter.* + self.weight;
        }
    }
}

pub fn main() -> i32 {
    var dropped: i64 = 0;
    let ptr: i64~& = dropped.~&;

    // 1. Scope exit, pop (no double drop), truncate (drops tail), clear (drops rest).
    if true {
        var v: Vec<Tracker> = Vec.new();
        v.push(Tracker { counter: ptr, weight: 1 });
        v.push(Tracker { counter: ptr, weight: 10 });
        v.push(Tracker { counter: ptr, weight: 100 });
        v.push(Tracker { counter: ptr, weight: 1000 });

        // Pop removes ownership without running Drop inside Vec; dropping `popped` runs Drop once.
        v.pop() match {
            Option.Some(popped) => {
                if dropped != 0 { return 1; }
                if popped.weight != 1000 { return 2; }
            }
            Option.None() => { return 3; }
        };
        if dropped != 1000 { return 4; }

        // Truncate from 3 -> 1 drops weights 10 and 100.
        if !v.truncate(1) { return 5; }
        if dropped != 1110 { return 6; }
    }
    // Scope exit drops remaining weight 1.
    if dropped != 1111 { return 7; }

    // 2. Nested `Vec<Vec<i64>>` and plain `struct` owning `Vec<u8>` (zero legacy keywords).
    var matrix: Vec<Vec<i64>> = Vec.new();
    var r0: Vec<i64> = Vec.new();
    r0.push(11);
    r0.push(22);
    var r1: Vec<i64> = Vec.new();
    r1.push(33);
    matrix.push(r0);
    matrix.push(r1);
    if matrix.len() != 2 { return 8; }
    if matrix[0].len() != 2 || matrix[0][1] != 22 { return 9; }
    if matrix[1][0] != 33 { return 10; }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_inside_plain_struct_and_generic_fn_execute_natively() {
    let dir = temp_dir("owned-vec-plain-struct");
    let src = r#"
pub struct ByteBuf {
    pub bytes: Vec<u8>,
}

fn push_ascii(b: ByteBuf~, ch: u8) {
    b.bytes.push(ch);
}

fn vec_len_generic<T>(v: Vec<T>^) -> i64 {
    return v.len();
}

fn make_buf() -> ByteBuf {
    var b = ByteBuf { bytes: Vec.new() };
    push_ascii(b~, 65);
    push_ascii(b~, 66);
    push_ascii(b~, 67);
    return b;
}

pub fn main() -> i32 {
    let b = make_buf();
    if vec_len_generic(b.bytes^) != 3 { return 1; }
    if b.bytes[0] != 65 || b.bytes[1] != 66 || b.bytes[2] != 67 { return 2; }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_rejects_mutation_while_borrowed() {
    let dir = temp_dir("owned-vec-borrow-conflict");
    let at_src = r#"
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    xs.push(10);
    let r: i64^ = xs.at(0);
    xs.push(20);
    return i32(r.*);
}
"#;
    check_rejected(
        &dir,
        "at_conflict.zil",
        at_src,
        ResultCategory::SafeReject,
        "",
    );

    let slice_src = r#"
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    xs.push(10);
    let s: [i64]^ = xs.as_slice();
    xs.push(20);
    return i32(s[0]);
}
"#;
    check_rejected(
        &dir,
        "slice_conflict.zil",
        slice_src,
        ResultCategory::SafeReject,
        "",
    );

    let index_src = r#"
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    xs.push(10);
    let r: i64^ = xs[0]^;
    xs.push(20);
    return i32(r.*);
}
"#;
    check_rejected(
        &dir,
        "index_conflict.zil",
        index_src,
        ResultCategory::SafeReject,
        "",
    );
}

#[test]
fn vec_rejects_mut_method_on_shared_ref_and_move_out_of_index() {
    let dir = temp_dir("owned-vec-negatives");
    let shared_mut = r#"
fn bad(v: Vec<i64>^) {
    v.push(1);
}
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    bad(xs^);
    return 0;
}
"#;
    check_rejected(
        &dir,
        "shared_mut.zil",
        shared_mut,
        ResultCategory::SafeReject,
        "",
    );

    let move_index = r#"
pub fn main() -> i32 {
    var m: Vec<Vec<i64>> = Vec.new();
    m.push(Vec.new());
    let stolen: Vec<i64> = m[0];
    return i32(stolen.len());
}
"#;
    check_rejected(
        &dir,
        "move_index.zil",
        move_index,
        ResultCategory::SafeReject,
        "",
    );
}

#[test]
fn vec_rejects_linear_element() {
    let dir = temp_dir("owned-vec-linear-reject");
    let src = r#"
pub struct Ticket {
    pub id: i64,
}

impl Linear for Ticket {
    fn abandon(self) {}
}

pub fn main() -> i32 {
    var v: Vec<Ticket> = Vec.new();
    v.push(Ticket { id: 1 });
    return 0;
}
"#;
    check_rejected(&dir, "linear_vec.zil", src, ResultCategory::SafeReject, "");
}

#[test]
fn vec_ir_emits_exact_nonneg_i64_range_and_checked_overflow_intrinsics() {
    let dir = temp_dir("owned-vec-range-ir");
    let src = r#"
fn sum_vec(v: Vec<i64>^) -> i64 {
    let s: [i64]^ = v.as_slice();
    var i: i64 = 0;
    var acc: i64 = 0;
    while i < s.len() {
        acc = acc + s[i];
        i = i + 1;
    }
    return acc;
}

pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new();
    if !xs.reserve(4) { return 1; }
    xs.push(10);
    xs.push(20);
    xs.push(12);
    if xs.len() != 3 || xs.capacity() < 4 { return 2; }
    if sum_vec(xs^) != 42 { return 3; }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);

    let lowered = zil_typeck::lower_source("vec_range_ir.zil", src)
        .unwrap_or_else(|d| panic!("lower_source failed: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .unwrap_or_else(|e| panic!("solve failed: {e:?}"));
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .unwrap_or_else(|e| panic!("check failed: {e:?}"));
    let ir = zil_backend_llvm::emit_verified_body(&verified, true)
        .unwrap_or_else(|e| panic!("emit_verified_body failed: {e:?}"));
    zil_backend_llvm::build_structured_module(
        &ir,
        &zil_base::TargetProfile::host_llvm().triple,
        "vec-range-ir-fp",
    )
    .unwrap_or_else(|e| panic!("build_structured_module failed: {e:?}"));

    assert!(
        ir.contains("!{i64 0, i64 -9223372036854775808}"),
        "expected proven non-negative i64 !range metadata [0, i64::MIN) in IR"
    );
    assert!(
        !ir.contains("4611686018427387904"),
        "unproven 2^62 !range upper bound must not appear in IR"
    );
    assert!(
        ir.contains("@llvm.smul.with.overflow.i64"),
        "expected checked multiplication intrinsic in Vec realloc helper"
    );
    assert!(
        ir.contains("@llvm.sadd.with.overflow.i64"),
        "expected checked addition intrinsic in VecPush capacity doubling"
    );

    // Verify both Clang and LLVM-C API backends accept, optimize, and execute cleanly.
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_reserve_rejects_negative_and_byte_overflow_and_handles_zst_natively() {
    let dir = temp_dir("owned-vec-overflow-and-zst");
    let src = r#"
pub fn main() -> i32 {
    // 1. Populated Vec<i64> (elem_sz = 8): negative & byte-size overflowing reserves
    // must fail cleanly (`false`) while preserving original header and elements.
    var xs: Vec<i64> = Vec.new();
    xs.push(11);
    xs.push(22);
    xs.push(33);
    let orig_cap = xs.capacity();
    if xs.reserve(-1) { return 1; }
    if xs.reserve(-9223372036854775807 - 1) { return 2; }
    // (1 << 61) + 1 = 2305843009213693953: `need * 8` wraps to 8 bytes mod 2^64!
    // Unchecked multiply would allocate 8 bytes and return `true` with fake cap.
    if xs.reserve(2305843009213693953) { return 3; }
    // i64::MAX also overflows `need * 8`.
    if xs.reserve(9223372036854775807) { return 4; }
    if xs.len() != 3 || xs.capacity() != orig_cap { return 5; }
    if xs[0] != 11 || xs[1] != 22 || xs[2] != 33 { return 6; }
    if !xs.reserve(0) { return 7; }
    if xs.capacity() != orig_cap { return 8; }

    // 2. Empty Vec<i64>: reserve(0) succeeds without alloc; negative & overflow fail.
    var empty: Vec<i64> = Vec.new();
    if !empty.reserve(0) { return 9; }
    if empty.capacity() != 0 { return 10; }
    if empty.reserve(-1) { return 11; }
    if empty.reserve(2305843009213693953) { return 12; }
    if empty.capacity() != 0 { return 13; }

    // 3. Zero-sized element type `[i64; 0]` (`elem_sz == 0`): no div-by-zero,
    // no `realloc(p, 0)` failure, clean growth & drop.
    var zs: Vec<[i64; 0]> = Vec.new();
    if zs.reserve(-1) { return 14; }
    if !zs.reserve(4) { return 15; }
    if zs.capacity() < 4 { return 16; }
    var i: i64 = 0;
    while i < 12 {
        zs.push([]);
        i = i + 1;
    }
    if zs.len() != 12 || zs.capacity() < 12 { return 17; }
    zs.pop() match {
        Option.Some(_) => {}
        Option.None() => { return 18; }
    };
    if zs.len() != 11 { return 19; }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_push_aborts_cleanly_on_capacity_doubling_and_byte_size_overflow() {
    use std::process::{Command, Stdio};
    use zil_driver::{
        CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
    };

    let dir = temp_dir("owned-vec-push-abort");
    // Three overflow cases for `Vec<i64>::push` when `len == cap`:
    //   case 1: cap = 2^61        -> doubled = 2^62, 2^62 * 8 overflows i64 -> abort
    //   case 2: cap = 2^62        -> old `shl cap, 1` wrapped to i64::MIN; checked sadd caps at i64::MAX -> smul overflows -> abort
    //   case 3: cap = i64::MAX    -> `at_max` guard aborts immediately before doubling
    let cases: [(&str, i64); 3] = [
        ("byte_mul_overflow", 2305843009213693952_i64),
        ("cap_double_overflow", 4611686018427387904_i64),
        ("cap_at_i64_max", 9223372036854775807_i64),
    ];

    let c_helper = write_source(
        &dir,
        "set_vec_hdr.c",
        r#"
#include <stdint.h>
void zil_test_set_vec_hdr(void *hdr, int64_t val) {
    int64_t *fields = (int64_t *)hdr;
    fields[1] = val;
    fields[2] = val;
}
"#,
    );

    #[allow(unused_mut)]
    let mut backends = vec![NativeBackend::Clang];
    #[cfg(feature = "llvm-api")]
    backends.push(NativeBackend::LlvmApi);

    for (name, cap_val) in cases {
        let src = format!(
            r#"
extern "C" fn zil_test_set_vec_hdr(hdr: c_void~&, val: i64);

pub fn main() -> i32 {{
    var v: Vec<i64> = Vec.new();
    unsafe {{
        // Set `len = cap = {cap_val}` on a null-data Vec header to test the
        // grow-path overflow guards without requiring exabytes of RAM.
        let hdr: c_void~& = v.~&;
        zil_test_set_vec_hdr(hdr, {cap_val});
    }}
    v.push(42);
    return 0;
}}
"#
        );
        let entry = write_source(&dir, &format!("{name}.zil"), &src);
        for &backend in &backends {
            let exe = dir.join(format!(
                "{name}_{backend:?}{}",
                std::env::consts::EXE_SUFFIX
            ));
            let mut session = CompilationSession::new();
            let opts = CompileOptions {
                stop_after: Stage::Build,
                optimization: Optimization::O2,
                backend,
                output: Some(exe.clone()),
                extra_c_sources: vec![c_helper.clone()],
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            };
            let report = session.compile_path(&entry, &opts);
            assert_eq!(
                report.status,
                ResultCategory::Success,
                "build failed for {name} ({backend:?}): {:?}",
                report.diagnostics
            );
            let out = Command::new(&exe)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
            assert!(
                !out.status.success(),
                "{name} ({backend:?}): expected SIGABRT on Vec.push overflow, but exited cleanly with {:?}",
                out.status
            );
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                assert_eq!(
                    out.status.signal(),
                    Some(6),
                    "{name} ({backend:?}): expected SIGABRT(6), got {:?}",
                    out.status
                );
            }
        }
    }
}
