//! End-to-end dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2`
//! when enabled) native execution + independent `zil-check` verification +
//! negative rejection tests for read-only static UTF-8 byte slices `[u8]^` in
//! `#(...)` / `#{ ... }` CT evaluation.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Limits, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zil-comptime-static-utf8-{name}-{}",
        std::process::id()
    ));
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

fn dual_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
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

fn build_and_run_dual(dir: &Path, tag: &str, src: &str) -> i32 {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut expected_code: Option<i32> = None;
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("bin-{tag}-{label}{}", std::env::consts::EXE_SUFFIX));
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
            "{tag} ({label}) failed to build: {:?}",
            report.diagnostics
        );
        assert_eq!(
            report.verification_runs, 1,
            "{tag} ({label}) must run independent zil-check"
        );
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        let code = out.status.code().unwrap_or(-1);
        if let Some(prev) = expected_code {
            assert_eq!(
                code, prev,
                "{tag} ({label}) exit code diverged from previous backend"
            );
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend")
}

fn verify_with_limits(
    dir: &Path,
    tag: &str,
    src: &str,
    limits: Limits,
) -> zil_driver::CompileReport {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        limits,
        ..CompileOptions::default()
    };
    session.compile_path(&entry, &opts)
}

#[test]
fn comptime_static_utf8_tag_check_dual_backend() {
    let dir = temp_dir("tag-check");
    let src = r#"
fn check_tag(s: [u8]^) -> i64 {
    if s.len() == 3 && s[0] == 228u8 { 1 } else { 0 }
}

fn main() -> i32 {
    let v = #(check_tag("中"));
    let rt = check_tag("中");
    if v == 1 && v == rt { 0 } else { 1 }
}
"#;
    assert_eq!(build_and_run_dual(&dir, "repro", src), 0);
}

#[test]
fn comptime_static_utf8_parity_empty_ascii_multibyte_subslice_loops_and_hash() {
    let dir = temp_dir("ct-utf8-parity");
    let src = r#"
const TAG: [u8]^ = "中";

fn get_emoji() -> [u8]^ {
    "🚀"
}

fn sum_while(s: [u8]^) -> i64 {
    var i: i64 = 0;
    var acc: i64 = 0;
    while i < s.len() {
        acc += i64(s[i]);
        i += 1;
    }
    acc
}

fn sum_for(s: [u8]^) -> i64 {
    var acc: i64 = 0;
    for b in s {
        acc += i64(b);
    }
    acc
}

fn fnv1a_32(s: [u8]^) -> u32 {
    var h: u32 = 2166136261u32;
    for b in s {
        h = (h |^ u32(b)) *% 16777619u32;
    }
    h
}

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() {
        return false;
    }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

fn test_all() -> i64 {
    // 1. Empty string
    let empty = "";
    if empty.len() != 0 { return 1; }
    if sum_while(empty) != 0 { return 2; }
    if sum_for(empty) != 0 { return 3; }
    if empty[0..0]^.len() != 0 { return 4; }
    empty.get(0usize) match {
        Option.Some(_) => { return 5; },
        Option.None() => {},
    };

    // 2. ASCII
    let ascii = "abc";
    if ascii.len() != 3 { return 6; }
    if ascii[0] != 97u8 || ascii[1] != 98u8 || ascii[2] != 99u8 { return 7; }

    // 3. 3-byte UTF-8 ("中" = [228, 184, 173]) + const ref
    let zh = "中";
    if zh.len() != 3 { return 8; }
    if zh[0] != 228u8 || zh[1] != 184u8 || zh[2] != 173u8 { return 9; }
    if !bytes_eq(zh, TAG) { return 10; }

    // 4. 4-byte emoji ("🚀" = [240, 159, 154, 128]) + helper returning [u8]^
    let emoji = get_emoji();
    if emoji.len() != 4 { return 11; }
    if emoji[0] != 240u8 || emoji[1] != 159u8 || emoji[2] != 154u8 || emoji[3] != 128u8 {
        return 12;
    }

    // 5. Mixed UTF-8 + subslices + nested subslices + inclusive subslice + .get()
    let mixed = "a中🚀";
    if mixed.len() != 8 { return 13; }
    if !bytes_eq(mixed[1..4]^, "中") { return 14; }
    if !bytes_eq(mixed[4..8]^, "🚀") { return 15; }
    if !bytes_eq(mixed[1..]^, "中🚀") { return 16; }
    if !bytes_eq(mixed[..4]^, "a中") { return 17; }
    if !bytes_eq(mixed[..]^, mixed) { return 18; }
    if !bytes_eq(mixed[0..=3]^, "a中") { return 19; }
    if !bytes_eq(mixed[1..8]^[3..7]^, "🚀") { return 20; }
    if mixed[8..8]^.len() != 0 { return 21; }

    mixed.get(1usize) match {
        Option.Some(b) => { if b.* != 228u8 { return 22; } },
        Option.None() => { return 23; },
    };
    mixed.get(8usize) match {
        Option.Some(_) => { return 24; },
        Option.None() => {},
    };

    // 6. Local array slice passed to the same [u8]^ function + mutable array slice
    var arr: [u8; 3] = [228u8, 184u8, 0u8];
    let m: [u8]~ = arr[2..3]~;
    m[0] = 173u8;
    if !bytes_eq(arr[..]^, "中") { return 25; }

    // 7. While/for parity and deterministic hash
    let s1 = sum_while(mixed);
    let s2 = sum_for(mixed);
    if s1 != s2 { return 26; }
    if s1 != 97 + 228 + 184 + 173 + 240 + 159 + 154 + 128 { return 27; }

    0
}

fn main() -> i32 {
    let ct_res = #(test_all());
    let rt_res = test_all();
    let ct_hash = #(fnv1a_32("a中🚀"));
    let rt_hash = fnv1a_32("a中🚀");
    let block_ct = #{
        let s = "中";
        s.len() * 1000 + i64(s[2])
    };
    if ct_res == 0 && rt_res == 0 && ct_hash == rt_hash && block_ct == 3173 {
        0
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run_dual(&dir, "parity", src), 0);
}

#[test]
fn comptime_static_utf8_bounds_and_negative_index_rejected() {
    let dir = temp_dir("ct-utf8-oob");

    // Empty string index [0]
    let r_empty = verify_with_limits(
        &dir,
        "oob_empty",
        r#"
fn idx(s: [u8]^, i: i64) -> u8 { s[i] }
fn main() -> i32 {
    let _ = #(idx("", 0));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_empty.status, ResultCategory::SafeReject);
    assert!(
        r_empty.diagnostics.iter().any(|d| d.code == "E-CT-EVAL"),
        "expected E-CT-EVAL for empty string [0], got {:?}",
        r_empty.diagnostics
    );

    // Multi-byte UTF-8 index == len (3 on "中")
    let r_len = verify_with_limits(
        &dir,
        "oob_len",
        r#"
fn idx(s: [u8]^, i: i64) -> u8 { s[i] }
fn main() -> i32 {
    let _ = #(idx("中", 3));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_len.status, ResultCategory::SafeReject);
    assert!(
        r_len.diagnostics.iter().any(|d| d.code == "E-CT-EVAL"),
        "expected E-CT-EVAL for OOB index 3 on \"中\", got {:?}",
        r_len.diagnostics
    );

    // Negative index (-1)
    let r_neg = verify_with_limits(
        &dir,
        "oob_neg",
        r#"
fn idx(s: [u8]^, i: i64) -> u8 { s[i] }
fn main() -> i32 {
    let _ = #(idx("中", -1));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_neg.status, ResultCategory::SafeReject);
    assert!(
        r_neg.diagnostics.iter().any(|d| d.code == "E-CT-EVAL"),
        "expected E-CT-EVAL for negative index, got {:?}",
        r_neg.diagnostics
    );

    // Reversed subslice [2..1]
    let r_rev = verify_with_limits(
        &dir,
        "oob_sub_rev",
        r#"
fn sub(s: [u8]^, lo: i64, hi: i64) -> i64 { s[lo..hi]^.len() }
fn main() -> i32 {
    let _ = #(sub("中", 2, 1));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_rev.status, ResultCategory::SafeReject);
    assert!(
        r_rev.diagnostics.iter().any(|d| d.code == "E-CT-EVAL"),
        "expected E-CT-EVAL for reversed subslice, got {:?}",
        r_rev.diagnostics
    );

    // Out-of-bounds subslice [0..4]
    let r_sub_hi = verify_with_limits(
        &dir,
        "oob_sub_hi",
        r#"
fn sub(s: [u8]^, lo: i64, hi: i64) -> i64 { s[lo..hi]^.len() }
fn main() -> i32 {
    let _ = #(sub("中", 0, 4));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_sub_hi.status, ResultCategory::SafeReject);
    assert!(
        r_sub_hi.diagnostics.iter().any(|d| d.code == "E-CT-EVAL"),
        "expected E-CT-EVAL for OOB subslice end, got {:?}",
        r_sub_hi.diagnostics
    );

    // Inclusive subslice [0..=0] on empty string
    let r_incl_empty = verify_with_limits(
        &dir,
        "oob_sub_incl_empty",
        r#"
fn sub_incl(s: [u8]^, lo: i64, hi: i64) -> i64 { s[lo..=hi]^.len() }
fn main() -> i32 {
    let _ = #(sub_incl("", 0, 0));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_incl_empty.status, ResultCategory::SafeReject);
    assert!(
        r_incl_empty
            .diagnostics
            .iter()
            .any(|d| d.code == "E-CT-EVAL"),
        "expected E-CT-EVAL for inclusive empty subslice, got {:?}",
        r_incl_empty.diagnostics
    );
}

#[test]
fn comptime_static_utf8_readonly_and_escape_rejected() {
    let dir = temp_dir("ct-utf8-readonly");

    // 1. Mutable slice binding `[u8]~ = "中"` rejected
    let r_mut_ty = verify_with_limits(
        &dir,
        "mut_binding",
        r#"
fn bad() -> i64 {
    let s: [u8]~ = "中";
    s.len()
}
fn main() -> i32 {
    let _ = #(bad());
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_mut_ty.status, ResultCategory::SafeReject);

    // 2. Direct write to `[u8]^` rejected
    let r_write = verify_with_limits(
        &dir,
        "write_shared",
        r#"
fn bad(s: [u8]^) -> i64 {
    s[0] = 0u8;
    0
}
fn main() -> i32 {
    let _ = #(bad("中"));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_write.status, ResultCategory::SafeReject);

    // 3. Exclusive sub-slice of `[u8]^` rejected
    let r_mut_sub = verify_with_limits(
        &dir,
        "mut_subslice",
        r#"
fn bad(s: [u8]^) -> i64 {
    let m = s[0..1]~;
    m.len()
}
fn main() -> i32 {
    let _ = #(bad("中"));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_mut_sub.status, ResultCategory::SafeReject);

    // 4. `trust` raw pointer cast write into static UTF-8 inside `#(...)` rejected by interpreter
    let r_unsafe_write = verify_with_limits(
        &dir,
        "unsafe_write_static",
        r#"
fn bad(s: [u8]^) -> i64 {
    trust {
        let rp: u8^& = s[0].^&;
        let wp: u8~& = rp.cast_mut();
        wp.* = 0u8;
    }
    0
}
fn main() -> i32 {
    let _ = #(bad("中"));
    0
}
"#,
        Limits::default(),
    );
    assert!(
        matches!(
            r_unsafe_write.status,
            ResultCategory::Unsupported | ResultCategory::SafeReject
        ),
        "expected rejection for unsafe write to static UTF-8, got {:?}: {:?}",
        r_unsafe_write.status,
        r_unsafe_write.diagnostics
    );
    assert!(
        r_unsafe_write
            .diagnostics
            .iter()
            .any(|d| d.code == "E-CT-UNSUPPORTED" && d.message.contains("read-only static UTF-8")),
        "expected E-CT-UNSUPPORTED for unsafe write to static UTF-8, got {:?}",
        r_unsafe_write.diagnostics
    );

    // 5. Escaping `[u8]^` across `#(...)` to runtime rejected
    let r_escape = verify_with_limits(
        &dir,
        "escape_slice",
        r#"
fn id(s: [u8]^) -> [u8]^ { s }
fn main() -> i32 {
    let _s: [u8]^ = #(id("中"));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_escape.status, ResultCategory::SafeReject);

    // 6. Escaping tuple containing `[u8]^` across `#(...)` rejected
    let r_escape_tup = verify_with_limits(
        &dir,
        "escape_tuple_slice",
        r#"
fn pair(s: [u8]^) -> (i64, [u8]^) { (1, s) }
fn main() -> i32 {
    let _p = #(pair("中"));
    0
}
"#,
        Limits::default(),
    );
    assert_eq!(r_escape_tup.status, ResultCategory::SafeReject);
}

#[test]
fn comptime_static_utf8_step_budget_limit() {
    let dir = temp_dir("ct-utf8-budget");
    let loop_src = r#"
fn scan(s: [u8]^) -> i64 {
    var acc: i64 = 0;
    var r: i64 = 0;
    while r < 200 {
        for b in s {
            acc += i64(b);
        }
        r += 1;
    }
    acc
}

fn main() -> i32 {
    let v = #(scan("a中🚀"));
    if v > 0 { 0 } else { 1 }
}
"#;
    // Tight max_ct_steps must fail with ResourceLimit (never silently succeed or defer to runtime).
    let tight = Limits {
        max_ct_steps: 200,
        ..Limits::default()
    };
    let r_tight = verify_with_limits(&dir, "tight_budget", loop_src, tight);
    assert_eq!(
        r_tight.status,
        ResultCategory::ResourceLimit,
        "expected ResourceLimit with max_ct_steps=200, got {:?}: {:?}",
        r_tight.status,
        r_tight.diagnostics
    );

    // Sufficient default budget succeeds and runs cleanly on both Clang O0 and O2.
    assert_eq!(build_and_run_dual(&dir, "default_budget", loop_src), 0);

    // Infinite loop reading static UTF-8 hits ResourceLimit even under default budget.
    let inf_src = r#"
fn spin(s: [u8]^) -> i64 {
    var acc: i64 = 0;
    loop {
        acc = (acc +% i64(s[0]));
    }
    acc
}

fn main() -> i32 {
    let _ = #(spin("中"));
    0
}
"#;
    let r_inf = verify_with_limits(
        &dir,
        "infinite_loop",
        inf_src,
        Limits {
            max_ct_steps: 5_000,
            ..Limits::default()
        },
    );
    assert_eq!(
        r_inf.status,
        ResultCategory::ResourceLimit,
        "expected ResourceLimit on infinite CT loop over static UTF-8, got {:?}: {:?}",
        r_inf.status,
        r_inf.diagnostics
    );
}

#[test]
fn comptime_static_utf8_warm_session_determinism() {
    let dir = temp_dir("ct-utf8-session");
    let entry = write_source(
        &dir,
        "det.zil",
        r#"
fn check_tag(s: [u8]^) -> i64 {
    if s.len() == 3 && s[0] == 228u8 && s[1] == 184u8 && s[2] == 173u8 { 1 } else { 0 }
}

fn main() -> i32 {
    let v = #(check_tag("中"));
    if v == 1 { 0 } else { 1 }
}
"#,
    );
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let r1 = session.compile_path(&entry, &opts);
    assert_eq!(r1.status, ResultCategory::Success, "{:?}", r1.diagnostics);
    let r2 = session.compile_path(&entry, &opts);
    assert_eq!(r2.status, ResultCategory::Success, "{:?}", r2.diagnostics);
}
