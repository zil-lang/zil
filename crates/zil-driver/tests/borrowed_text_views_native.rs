//! End-to-end verification for borrowed UTF-8 text views (`std.string.Str<@a>`),
//! zero-allocation lazy iterators (`Lines`, `Split`, `Scalars`), `std.string_map.{get_str, key_at}`,
//! and elimination of redundant UTF-8 scanning and O(N^2) `append`/`push_scalar`:
//! - Dual-backend (Clang + LLVM-API × O0/O2) native execution.
//! - O2 LLVM IR zero-allocation audit on pure borrowed-view parsing pipeline.
//! - 5 safety negatives (escaping `Str`/`Lines`, mutating `String`/`StringMap` while view live,
//!   private `Str.bytes` field access).
//! - Windows x64 IR preflight and Linux ASAN+LSAN (0 leaks, 0 OOB) verification.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{ResultCategory, TargetProfile};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("zil_text_views_{tag}_{}_{}", std::process::id(), n));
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

const COMPREHENSIVE_TEXT_VIEWS_SRC: &str = r#"
import std.string;
import std.string_map;
import std.iter;
import std.utf8;

fn case_str_views_and_slicing() -> i32!string.Error {
    let raw = "  hello, 世界🙂! \t\r\n";
    let v = string.str_from_utf8(raw)!;
    if string.str_is_empty(v) { return 1; }

    // Reject invalid UTF-8 in str_from_utf8.
    let bad = [255u8, 128u8];
    string.str_from_utf8(bad[..]^) match {
        .ok(_) => { return 2; },
        .err(e) => {
            e match {
                string.Error.InvalidUtf8() => {},
                _ => { return 3; },
            }
        },
    };

    let trimmed = string.str_trim(v);
    let expected = string.str_from_utf8("hello, 世界🙂!")!;
    if !string.str_eq(trimmed, expected) { return 4; }
    if string.str_compare(trimmed, expected) != 0 { return 5; }
    if string.str_scalar_len(trimmed) != 11 { return 6; }
    if string.str_byte_len(trimmed) != 7 + 6 + 4 + 1 { return 7; }

    let pfx = string.str_from_utf8("hello, ")!;
    let sfx = string.str_from_utf8("!")!;
    let world = string.str_from_utf8("世界")!;
    if !string.str_starts_with(trimmed, pfx) { return 8; }
    if !string.str_ends_with(trimmed, sfx) { return 9; }
    if !string.str_contains(trimmed, world) { return 10; }
    if string.str_find_byte(trimmed, world) != 7 { return 11; }
    if string.str_find(trimmed, world) != 7 { return 12; }

    let emoji = string.str_from_utf8("🙂")!;
    if string.str_find_byte(trimmed, emoji) != 13 { return 13; }
    if string.str_find(trimmed, emoji) != 9 { return 14; }

    string.str_strip_prefix(trimmed, pfx) match {
        Option.Some(rest) => {
            string.str_strip_suffix(rest, sfx) match {
                Option.Some(core) => {
                    let expect_core = string.str_from_utf8("世界🙂")!;
                    if !string.str_eq(core, expect_core) { return 15; }
                    // Valid UTF-8 char-boundary byte slice: bytes 0..6 == "世界"
                    let cjk = string.str_slice_bytes(core, 0, 6)!;
                    if !string.str_eq(cjk, world) { return 16; }
                    // Invalid mid-scalar byte slice (byte 1 inside 3-byte '世') MUST return Error.Range.
                    string.str_slice_bytes(core, 1, 6) match {
                        .ok(_) => { return 17; },
                        .err(e) => {
                            e match {
                                string.Error.Range() => {},
                                _ => { return 18; },
                            }
                        },
                    };
                    // Scalar substring [1..3] == "界🙂"
                    let sub = string.str_substring(core, 1, 3)!;
                    let expect_sub = string.str_from_utf8("界🙂")!;
                    if !string.str_eq(sub, expect_sub) { return 19; }
                    // Materialize back to owned String without re-validating.
                    let owned = string.str_to_string(sub, 64)!;
                    if !string.str_eq(string.as_str(owned^), expect_sub) { return 20; }
                },
                Option.None() => { return 21; },
            }
        },
        Option.None() => { return 22; },
    };

    // str_split_once
    let kv = string.str_from_utf8("host=example.org=extra")!;
    let eq = string.str_from_utf8("=")!;
    string.str_split_once(kv, eq) match {
        Option.Some((k, val)) => {
            if !string.str_eq(k, string.str_from_utf8("host")!) { return 23; }
            if !string.str_eq(val, string.str_from_utf8("example.org=extra")!) { return 24; }
        },
        Option.None() => { return 25; },
    };
    return 0;
}

fn case_lazy_lines_split_and_scalars() -> i32!string.Error {
    let doc = string.from_utf8("alpha=1\r\n  beta=2  \n\ngamma=3\n", 128)!;
    var non_empty_lines: i64 = 0;
    var total_key_bytes: i64 = 0;
    let eq = string.str_from_utf8("=")!;
    for line in string.lines_iter(doc^) {
        let t = string.str_trim(line);
        if !string.str_is_empty(t) {
            non_empty_lines += 1;
            string.str_split_once(t, eq) match {
                Option.Some((k, _)) => { total_key_bytes += string.str_byte_len(k); },
                Option.None() => { return 30; },
            };
        }
    }
    // "alpha" (5) + "beta" (4) + "gamma" (5) = 14
    if non_empty_lines != 3 || total_key_bytes != 14 { return 31; }

    // Split parity including leading/trailing separators and adapter composition.
    let csv = string.from_utf8(",a,bb,,ccc,", 64)!;
    let comma = string.str_from_utf8(",")!;
    var parts: i64 = 0;
    var non_empty_bytes: i64 = 0;
    for part in string.split_iter(csv^, comma) {
        parts += 1;
        non_empty_bytes += string.str_byte_len(part);
    }
    // ["", "a", "bb", "", "ccc", ""] -> 6 parts, 6 bytes
    if parts != 6 || non_empty_bytes != 6 { return 32; }

    // Empty separator splits around each Unicode scalar (["", "a", "é", ""]).
    let ae = string.str_from_utf8("aé")!;
    let empty_sep = string.str_from_utf8("")!;
    var emp_count: i64 = 0;
    var emp_bytes: i64 = 0;
    for p in string.str_split(ae, empty_sep) {
        emp_count += 1;
        emp_bytes += string.str_byte_len(p);
    }
    if emp_count != 4 || emp_bytes != 3 { return 33; }

    // Scalars iterator over multibyte UTF-8.
    let s = string.from_utf8("A中🙂", 32)!;
    var sc_count: i64 = 0;
    var sc_sum: i64 = 0;
    for cp in string.scalars(s^) {
        sc_count += 1;
        sc_sum += i64(cp);
    }
    if sc_count != 3 || sc_sum != 65 + 20013 + 128578 { return 34; }

    // Invalid separator rejected by str_split_bytes.
    let bad_sep = [128u8];
    string.str_split_bytes(ae, bad_sep[..]^) match {
        .ok(_) => { return 35; },
        .err(e) => {
            e match {
                string.Error.InvalidUtf8() => {},
                _ => { return 36; },
            }
        },
    };
    return 0;
}

fn case_string_map_borrowed_views() -> i32!string.Error {
    var map = string_map.new();
    let k1 = string.from_utf8("alpha", 32)!;
    let k2 = string.from_utf8("beta", 32)!;
    string_map.insert(map~, k1, 100i64) match { .ok(_) => {}, .err(_) => { return 40; } };
    string_map.insert(map~, k2, 200i64) match { .ok(_) => {}, .err(_) => { return 41; } };

    let q = string.str_from_utf8("  beta  ")!;
    let qt = string.str_trim(q);
    string_map.get_str(map^, qt) match {
        Option.Some(v) => { if v != 200 { return 42; } },
        Option.None() => { return 43; },
    };
    string_map.key_at(map^, 0) match {
        Option.Some(kv) => {
            if !string.str_eq(kv, string.str_from_utf8("alpha")!) { return 44; }
        },
        Option.None() => { return 45; },
    };
    string_map.key_at(map^, 9) match {
        Option.None() => {},
        Option.Some(_) => { return 46; },
    };
    return 0;
}

fn case_linear_append_push_scalar_and_large_scan() -> i32!string.Error {
    // 20,000 appends + push_scalar: linear O(N) instead of prior O(N^2)!
    var buf = string.empty();
    let limit: i64 = 500000;
    var i: i64 = 0;
    while i < 20000 {
        string.append(buf~, "k=", limit)!;
        string.push_scalar(buf~, 65 + i32(i % 26), limit)!;
        string.append(buf~, "\n", limit)!;
        i += 1;
    }
    if string.byte_len(buf^) != 80000 { return 50; }
    if string.scalar_len(buf^) != 80000 { return 51; }
    if !string.contains(buf^, "k=Z\n")! { return 52; }
    // First "k=Z\n" occurs at i=25 -> scalar index 25 * 4 = 100.
    if string.find(buf^, "k=Z\n")! != 100 { return 53; }
    if string.scalar_at_index(buf^, 102)! != 90 { return 54; }

    var line_count: i64 = 0;
    var z_hits: i64 = 0;
    let target = string.str_from_utf8("k=Z")!;
    for line in string.lines_iter(buf^) {
        line_count += 1;
        if string.str_eq(line, target) { z_hits += 1; }
    }
    // 20000 / 26 = 769 remainder 6 -> i = 25 + 26*k < 20000 => 769 hits
    if line_count != 20000 || z_hits != 769 { return 55; }

    // Verify prefix-bounded scalar substring lookup stops early and matches exact boundaries.
    let sub = string.substring(buf^, 100, 103, 64)!;
    if !string.str_eq(string.as_str(sub^), target) { return 56; }
    string.truncate(buf~, 4)!;
    if !string.str_eq(string.as_str(buf^), string.str_from_utf8("k=A\n")!) { return 57; }
    return 0;
}

fn run() -> i32!string.Error {
    let r1 = case_str_views_and_slicing()!;
    if r1 != 0 { return r1; }
    let r2 = case_lazy_lines_split_and_scalars()!;
    if r2 != 0 { return r2; }
    let r3 = case_string_map_borrowed_views()!;
    if r3 != 0 { return r3; }
    let r4 = case_linear_append_push_scalar_and_large_scan()!;
    if r4 != 0 { return r4; }
    return 0;
}

fn main() -> i32 {
    run() match {
        .ok(code) => { return code; },
        .err(_) => { return 99; },
    };
}
"#;

#[test]
fn borrowed_text_views_and_lazy_iterators_native() {
    let dir = temp_dir("comprehensive");
    run_dual_native(&dir, "text_views", COMPREHENSIVE_TEXT_VIEWS_SRC, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn borrowed_text_views_zero_alloc_o2_ir_audit() {
    let dir = temp_dir("zero_alloc_ir");
    let src = r##"
import std.string;

pub fn count_kv_payload_bytes(raw: [u8]^) -> i64!string.Error {
    let doc = string.str_from_utf8(raw)!;
    let eq = string.str_from_utf8("=")!;
    let hash = string.str_from_utf8("#")!;
    var total: i64 = 0;
    for line in string.str_lines(doc) {
        let t = string.str_trim(line);
        if string.str_is_empty(t) || string.str_starts_with(t, hash) { continue; }
        string.str_split_once(t, eq) match {
            Option.Some((k, v)) => {
                total += string.str_byte_len(string.str_trim(k));
                total += string.str_scalar_len(string.str_trim(v));
            },
            Option.None() => {},
        };
    }
    return total;
}

fn main() -> i32 {
    count_kv_payload_bytes("# comment\n  a = 12 \r\n b = 世 \n") match {
        .ok(n) => {
            // "a"(1) + "12"(2) + "b"(1) + "世"(1) = 5
            if n == 5 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"##;
    let out_bin = dir.join("zero_alloc_text");
    let report = compile_source(
        &dir,
        "zero_alloc_text",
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
        "zero_alloc_text build failed: {:?}",
        report.diagnostics
    );
    let ir = std::fs::read_to_string(out_bin.with_extension("ll")).expect("read IR");
    let mut found = false;
    for chunk in ir.split("\ndefine ") {
        let header = chunk.lines().next().unwrap_or("");
        if header.contains("count_kv_payload_bytes") {
            let body_end = chunk.find("\n}\n").unwrap_or(chunk.len());
            let body = &chunk[..body_end];
            for forbidden in [
                "@calloc(",
                "@malloc(",
                "@realloc(",
                "@free(",
                "@__zil_vec_realloc_or_abort(",
                "@__zil_vec_grow",
                "@__zil_vec_reserve",
            ] {
                assert!(
                    !body.contains(forbidden),
                    "pure borrowed-view function `{header}` must not allocate ({forbidden}):\n{body}"
                );
            }
            found = true;
            break;
        }
    }
    assert!(found, "expected count_kv_payload_bytes in emitted IR");

    let run = Command::new(&out_bin).output().expect("execute binary");
    assert_eq!(run.status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn borrowed_text_views_safety_negatives() {
    let dir = temp_dir("negatives");

    // 1. Returning `Str<@a>` borrowing a local `String` rejected.
    expect_safe_reject(
        &dir,
        "neg_escape_local_str_view",
        r#"
import std.string;

fn bad<@a>() -> string.Str<@a> {
    let s = string.empty();
    return string.as_str(s^);
}

fn main() -> i32 {
    let v = bad();
    let _ = string.str_byte_len(v);
    return 0;
}
"#,
        &["returnslocalborrow", "loan", "escape", "e-safety"],
    );

    // 2. Mutating `String` while a `Str<@a>` view is still live rejected.
    expect_safe_reject(
        &dir,
        "neg_mutate_string_while_str_view_live",
        r#"
import std.string;

fn main() -> i32 {
    var s = string.empty();
    let v = string.as_str(s^);
    let _ = string.append(s~, "abc", 64);
    if string.str_byte_len(v) == 0 { return 0; }
    return 1;
}
"#,
        &["loan", "conflict", "borrow", "e-safety"],
    );

    // 3. Mutating `String` while a `Lines<@a>` iterator is still live rejected.
    expect_safe_reject(
        &dir,
        "neg_mutate_string_while_lines_live",
        r#"
import std.string;

fn main() -> i32 {
    var s = string.empty();
    var lines = string.lines_iter(s^);
    let _ = string.append(s~, "x\n", 64);
    let _ = lines.next();
    return 0;
}
"#,
        &["loan", "conflict", "borrow", "e-safety"],
    );

    // 4. Direct access to private `Str.bytes` field rejected (preserves UTF-8 invariant).
    expect_safe_reject(
        &dir,
        "neg_private_str_bytes_field",
        r#"
import std.string;

fn main() -> i32 {
    let s = string.empty();
    let v = string.as_str(s^);
    let _ = v.bytes;
    return 0;
}
"#,
        &["private", "field", "visibility", "e-"],
    );

    // 5. Mutating `StringMap` while a `key_at` borrowed `Str<@a>` is live rejected.
    expect_safe_reject(
        &dir,
        "neg_mutate_string_map_while_key_at_live",
        r#"
import std.string;
import std.string_map;

fn main() -> i32 {
    var m = string_map.new();
    let k = string.empty();
    let _ = string_map.insert(m~, k, 1i64);
    let view = string_map.key_at(m^, 0);
    let k2 = string.empty();
    let _ = string_map.insert(m~, k2, 2i64);
    view match {
        Option.Some(v) => { if string.str_byte_len(v) == 0 { return 0; } },
        Option.None() => {},
    };
    return 1;
}
"#,
        &["loan", "conflict", "borrow", "e-safety"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn borrowed_text_views_win64_ir_preflight() {
    let dir = temp_dir("win64");
    let out = dir.join("win64_text_views");
    let report = compile_source(
        &dir,
        "win64_text_views",
        COMPREHENSIVE_TEXT_VIEWS_SRC,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            target: TargetProfile::windows_x64_llvm(),
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "Win64 preflight failed: {:?}",
        report.diagnostics
    );
    let ir = std::fs::read_to_string(out.with_extension("ll")).expect("read Win64 IR");
    let win_triple = TargetProfile::windows_x64_llvm().triple;
    zil_backend_llvm::build_structured_module(&ir, &win_triple, "win64-text-views-fp")
        .unwrap_or_else(|e| panic!("win64 build_structured_module failed: {e:?}"));
    assert!(
        ir.contains("target triple = \"x86_64-pc-windows-msvc\""),
        "expected Win64 target triple"
    );
    let _ = std::fs::remove_dir_all(&dir);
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
fn linux_asan_lsan_borrowed_text_views() {
    let clang = ["clang-23", "clang"]
        .into_iter()
        .find(|c| {
            Command::new(c)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
        .expect("clang must be available on Linux to run sanitizer verification");

    let dir = temp_dir("asan");
    let base_bin = dir.join("text_views_asan_base");
    let report = compile_source(
        &dir,
        "text_views_asan",
        COMPREHENSIVE_TEXT_VIEWS_SRC,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(base_bin.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "ASAN base build failed: {:?}",
        report.diagnostics
    );
    let raw_ir = std::fs::read_to_string(base_bin.with_extension("ll")).expect("read IR");
    let inst_ll = dir.join("text_views_asan_inst.ll");
    std::fs::write(
        &inst_ll,
        annotate_llvm_ir_for_sanitizer(&raw_ir, "sanitize_address"),
    )
    .expect("write instrumented IR");
    let run_bin = dir.join("text_views_asan_run");
    let cc = Command::new(clang)
        .args([
            "-O2",
            "-g",
            "-fsanitize=address",
            "-fno-omit-frame-pointer",
            "-x",
            "ir",
        ])
        .arg(&inst_ll)
        .args(["-o"])
        .arg(&run_bin)
        .args(["-lpthread", "-ldl", "-lm"])
        .output()
        .expect("invoke clang ASAN");
    assert!(
        cc.status.success(),
        "clang ASAN compile failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    let run = Command::new(&run_bin)
        .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
        .output()
        .expect("run ASAN binary");
    assert_eq!(
        run.status.code(),
        Some(0),
        "ASAN+LSAN failed (exit {:?}):\nstdout: {}\nstderr: {}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
