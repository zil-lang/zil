//! Comprehensive end-to-end dual-backend (`clang-o0`, `clang-o2`, and
//! `llvmapi-o0`/`llvmapi-o2` when enabled) native execution + independent
//! `zil-check` verification + nearest negative rejection test suite for:
//! - Strict semicolons, whitespace-insensitive multi-line postfix chains,
//!   adjacent postfix sigils, and `W-PARSE-REDUNDANT-SEMICOLON` for `;;`
//! - Single unified `BlockExpr`, contextual `.{ ... }` records, `fn => expr;`
//!   shorthand, and retirement of bare `{ f: v }`, `fn => { ... }`, `yield`
//! - Canonical `_ = expr;` & `let _ = expr;` immediate Drop order,
//!   `E-UNUSED-ERROR-UNION`, and `Linear` discard prohibitions
//! - Unified `()` unit type, retired `void` (`E-PARSE-RETIRED-VOID`),
//!   implicit `.ok(())` fallthrough, explicit `.err(e)` (`E-ERROR-INJECTION`),
//!   and unambiguous same-type `i32!i32` bare `.ok` injection
//! - `outer:` / `:outer` labels, value-bearing `break val;` & `break :outer val;`
//!   across `loop`, labeled blocks, and `#{}` CT blocks with `Drop`/`defer`/`@scope`
//!   cleanup and escape-safety enforcement

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zil-unified-block-expr-{name}-{}",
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

fn build_and_run_dual(dir: &Path, tag: &str, src: &str) -> (i32, Vec<zil_base::Diagnostic>) {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut expected_code: Option<i32> = None;
    let mut first_warnings = Vec::new();
    for (idx, (label, backend, opt)) in dual_configs().into_iter().enumerate() {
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
        if idx == 0 {
            first_warnings = report.warnings;
        }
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
    (expected_code.expect("at least one backend"), first_warnings)
}

fn assert_rejected(
    dir: &Path,
    tag: &str,
    src: &str,
    expected_phase: Option<Phase>,
    expected_code_substr: &str,
) {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "{tag}: expected SafeReject, got {:?} ({:?})",
        report.status,
        report.diagnostics
    );
    if let Some(phase) = expected_phase {
        assert_eq!(
            report.phase, phase,
            "{tag}: expected phase {phase:?}, got {:?} ({:?})",
            report.phase, report.diagnostics
        );
    }
    let summary = report
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("; ");
    assert!(
        summary.contains(expected_code_substr),
        "{tag}: expected diagnostic containing `{expected_code_substr}`, got: {summary}"
    );
}

#[test]
fn strict_semicolons_multiline_postfix_and_redundant_semicolon_warning() {
    let dir = temp_dir("semicolons-postfix");

    let pos_src = r#"
struct Counter {
    val: i32,
}

impl Counter {
    fn bump(self: Self~, d: i32) -> i32 {
        self.val += d;
        self.val
    }
}

struct Err {}

fn add_ten(x: i32) -> i32 => x + 10;
fn mul_two(x: i32) -> i32 => x * 2;
fn ok_val(x: i32) -> i32!Err => x;

fn run_chain() -> i32!Err {
    // Standalone empty semicolon at block start emits W-PARSE-REDUNDANT-SEMICOLON.
    ;
    var c = Counter { val: 5 };
    // Multi-line whitespace-insensitive postfix chain (`|>` and `.method` and `!`).
    let piped = ok_val(c.bump(3))!
        |> add_ten
        |> mul_two;

    // Adjacent postfix sigils vs spaced prefix `!flag` and `@g` scope.
    let flag = false;
    let negated = !flag;
    if !negated {
        return .err(Err {});
    }

    // Consecutive redundant semicolon after statement also emits W-PARSE-REDUNDANT-SEMICOLON.
    let bonus = 6;;
    // Block-headed statements do not require trailing `;`.
    var acc = 0;
    if piped == 36 {
        acc = piped + bonus;
    }
    acc
}

fn main() -> i32 {
    run_chain() match {
        .ok(v) => v,
        .err(_) => 99,
    }
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_semicolons_postfix", pos_src);
    assert_eq!(code, 42);
    let redundant_count = warnings
        .iter()
        .filter(|w| w.code == "W-PARSE-REDUNDANT-SEMICOLON" && w.is_warning())
        .count();
    assert!(
        redundant_count >= 2,
        "expected >= 2 W-PARSE-REDUNDANT-SEMICOLON warnings, got: {warnings:?}"
    );

    // Negative 1: missing semicolon between statements is rejected at parse.
    assert_rejected(
        &dir,
        "neg_missing_semi",
        r#"
fn main() -> i32 {
    let a = 1
    let b = 2;
    a + b
}
"#,
        Some(Phase::Parse),
        "E-PARSE-",
    );

    // Negative 2: whitespace before postfix `!` is rejected (no longer postfix try).
    assert_rejected(
        &dir,
        "neg_spaced_try",
        r#"
struct Err {}
fn f() -> i32!Err => 1;
fn main() -> i32!Err {
    let x = f() !;
    x
}
"#,
        Some(Phase::Parse),
        "E-PARSE-",
    );

    // Negative 3: whitespace before postfix `^` is rejected.
    assert_rejected(
        &dir,
        "neg_spaced_borrow",
        r#"
fn read_ref(p: i32^) -> i32 => p.*;
fn main() -> i32 {
    let x = 7;
    read_ref(x ^)
}
"#,
        Some(Phase::Parse),
        "E-PARSE-",
    );
}

#[test]
fn unified_block_expr_contextual_records_and_fn_shorthand() {
    let dir = temp_dir("block-expr-records");

    let pos_src = r#"
struct Pair {
    a: i32,
    b: i32,
}

struct Empty {}
struct Err {}

fn make_pair(flag: bool) -> Pair {
    if flag {
        .{ a: 12, b: 30 }
    } else {
        .{ a: 1, b: 2 }
    }
}

fn make_empty() -> Empty => .{};

fn make_pair_ok() -> Pair!Err {
    .{ a: 20, b: 22 }
}

fn sum_pair(p: Pair) -> i32 => p.a + p.b;

fn main() -> i32 {
    let _e: Empty = make_empty();
    let unit_val: () = {};
    let _u = unit_val;

    // Bare block expression returning a value
    let x = {
        let p = make_pair(true);
        sum_pair(p)
    };

    // Unified `unsafe {}` as a value-producing expression
    let y = unsafe {
        let base = 10;
        base + 5
    };

    // Unified `if` / `else if` / `if let` expressions + match arm block followed by next arm
    let opt = Option.Some(7);
    let z = if let Option.Some(v) = opt {
        v + 3
    } else {
        0
    };

    let m = make_pair_ok() match {
        .ok(p) => {
            p.a + p.b
        }
        .err(_) => {
            0
        }
    };

    // x = 42, y = 15, z = 10, m = 42 -> (42 + 42) - 15 - 10 - 17 = 42
    x + m - y - z - 17
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_unified_blocks", pos_src);
    assert_eq!(code, 42);
    assert!(
        warnings.is_empty(),
        "clean unified block source must emit 0 warnings, got: {warnings:?}"
    );

    // Negative 1: bare `{ a: 1, b: 2 }` contextual record syntax is retired.
    assert_rejected(
        &dir,
        "neg_bare_record",
        r#"
struct Pair { a: i32, b: i32, }
fn main() -> i32 {
    let p: Pair = { a: 1, b: 2 };
    p.a + p.b
}
"#,
        Some(Phase::Parse),
        "E-PARSE-",
    );

    // Negative 2: `fn f() -> i32 => { 1 }` is rejected with E-PARSE-FN-ARROW-BLOCK.
    assert_rejected(
        &dir,
        "neg_fn_arrow_block",
        r#"
fn f() -> i32 => { 1 };
fn main() -> i32 => f();
"#,
        Some(Phase::Parse),
        "E-PARSE-FN-ARROW-BLOCK",
    );

    // Negative 3: `yield` inside `#{}` is retired with E-PARSE-RETIRED-YIELD.
    assert_rejected(
        &dir,
        "neg_retired_yield",
        r#"
fn main() -> i32 {
    let v = #{ yield 42; };
    v
}
"#,
        Some(Phase::Parse),
        "E-PARSE-RETIRED-YIELD",
    );
}

#[test]
fn discard_drop_order_error_union_and_linear_guardrails() {
    let dir = temp_dir("discard-guardrails");

    // Positive: verify immediate Drop order for `expr;`, `_ = expr;`, and `let _ = expr;`
    // strictly BEFORE `defer` and strictly BEFORE named locals!
    let pos_src = r#"
struct Log {
    code: i64,
}

struct Trace<@s> {
    log: Log@s,
    digit: i64,
}

impl<@s> Drop for Trace<@s> {
    fn drop(self: Self~) {
        self.log.code = self.log.code * 10 + self.digit;
    }
}

struct Err {}

fn make_trace<@s>(log: Log@s, digit: i64) -> Trace<@s> {
    Trace { log: log, digit: digit }
}

fn fallible_val(ok: bool) -> i32!Err {
    if ok { 7 } else { .err(Err {}) }
}

fn ordinary_val() -> i32 => 99;

fn main() -> i32 {
    s: {
        let log = Log { code: 0 }@s;
        {
            // Named local drops LAST (5), after defer (4).
            let keep = make_trace(log, 5);
            defer {
                log.code = log.code * 10 + 4;
            }
            // 1. Bare statement call drops immediately (digit 1).
            make_trace(log, 1);
            // 2. Canonical explicit discard `_ = expr;` drops immediately (digit 2).
            _ = make_trace(log, 2);
            // 3. `let _ = expr;` shares immediate discard cleanup (digit 3).
            let _ = make_trace(log, 3);

            // Ordinary value call statement allowed directly.
            ordinary_val();
            // Both `_ =` and `let _ =` explicitly discard `T!E`.
            _ = fallible_val(true);
            let _ = fallible_val(false);

            let _k = keep.digit;
        }
        // Exact order must be: 1 (bare stmt) -> 2 (`_ =`) -> 3 (`let _ =`) -> 4 (`defer`) -> 5 (`keep` local)
        if log.code == 12345 {
            42
        } else {
            1
        }
    }
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_discard_order", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

    // Negative 1: bare `expr;` discarding `T!E` is rejected with E-UNUSED-ERROR-UNION.
    assert_rejected(
        &dir,
        "neg_unused_error_union_val",
        r#"
struct Err {}
fn might_fail() -> i32!Err => 1;
fn main() -> i32 {
    might_fail();
    0
}
"#,
        Some(Phase::Types),
        "E-UNUSED-ERROR-UNION",
    );

    // Negative 2: bare `expr;` discarding `()!E` is also rejected with E-UNUSED-ERROR-UNION.
    assert_rejected(
        &dir,
        "neg_unused_error_union_unit",
        r#"
struct Err {}
fn might_fail_unit() -> ()!Err {}
fn main() -> i32 {
    might_fail_unit();
    0
}
"#,
        Some(Phase::Types),
        "E-UNUSED-ERROR-UNION",
    );

    // Negative 3/4/5: Linear values CANNOT be discarded by `;`, `_ =`, or `let _ =`.
    for (tag, stmt) in [
        ("neg_linear_bare_semi", "make_lin();"),
        ("neg_linear_canonical_discard", "_ = make_lin();"),
        ("neg_linear_let_wild", "let _ = make_lin();"),
    ] {
        let src = format!(
            r#"
linear struct Ticket {{ id: i32, }}
fn make_lin() -> Ticket => Ticket {{ id: 1 }};
fn main() -> i32 {{
    {stmt}
    0
}}
"#
        );
        assert_rejected(&dir, tag, &src, None, "E-");
    }
}

#[test]
fn unit_type_explicit_err_and_implicit_ok_fallthrough() {
    let dir = temp_dir("unit-explicit-err");

    let pos_src = r#"
struct ErrA { code: i32, }
struct ErrB { code: i32, }

// Implicit fallthrough success in `()!ErrA` (empty body and semicolon-terminated body).
fn ok_empty() -> ()!ErrA {}

fn ok_fallthrough(flag: bool) -> ()!ErrA {
    if !flag {
        return .err(ErrA { code: 11 });
    }
    let _x = 1;
}

// Explicit `.err(e)` into multi-error union `i32!(ErrA | ErrB)`.
fn multi_err(kind: i32) -> i32!(ErrA | ErrB) {
    if kind == 0 {
        10
    } else if kind == 1 {
        .err(ErrA { code: 12 })
    } else {
        .err(ErrB { code: 20 })
    }
}

// Same-type `i32!i32`: bare value unambiguously injects `.ok`, `.err(...)` injects error.
fn same_type(ok: bool) -> i32!i32 {
    if ok {
        25
    } else {
        .err(17)
    }
}

fn main() -> i32 {
    let r0: () = ok_empty() match {
        .ok(u) => u,
        .err(_) => { return 1; }
    };
    _ = r0;
    ok_fallthrough(true) match {
        .ok(_) => {}
        .err(_) => { return 2; }
    };
    let e_a = ok_fallthrough(false) match {
        .ok(_) => 0,
        .err(e) => e.code,
    };
    let m0 = multi_err(0) match { .ok(v) => v, .err(_) => 0 };
    let m1 = multi_err(1) match {
        .ok(_) => 0,
        .err(e) => e match {
            ErrA(ea) => ea.code,
            ErrB(eb) => eb.code,
        },
    };
    let m2 = multi_err(2) match {
        .ok(_) => 0,
        .err(e) => e match {
            ErrA(ea) => ea.code,
            ErrB(eb) => eb.code,
        },
    };
    let s_ok = same_type(true) match { .ok(v) => v, .err(_) => 0 };
    let s_err = same_type(false) match { .ok(_) => 0, .err(e) => e };

    // e_a(11) + m0(10) + m1(12) + m2(20) + s_ok(25) + s_err(17) = 95 -> 95 - 53 = 42
    e_a + m0 + m1 + m2 + s_ok + s_err - 53
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_unit_explicit_err", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

    // Negative 1: `void` is retired as a type name (E-PARSE-RETIRED-VOID).
    assert_rejected(
        &dir,
        "neg_retired_void",
        r#"
fn f() -> void {}
fn main() -> i32 { f(); 0 }
"#,
        Some(Phase::Parse),
        "E-PARSE-RETIRED-VOID",
    );

    // Negative 2: bare error value in `i32!ErrA` is rejected with E-ERROR-INJECTION.
    assert_rejected(
        &dir,
        "neg_bare_err_single",
        r#"
struct ErrA {}
fn f() -> i32!ErrA {
    return ErrA {};
}
fn main() -> i32 { _ = f(); 0 }
"#,
        Some(Phase::Types),
        "E-ERROR-INJECTION",
    );

    // Negative 3: bare error tail in `()!(ErrA | ErrB)` is rejected with E-ERROR-INJECTION.
    assert_rejected(
        &dir,
        "neg_bare_err_multi_tail",
        r#"
struct ErrA {}
struct ErrB {}
fn f() -> ()!(ErrA | ErrB) {
    ErrB {}
}
fn main() -> i32 { _ = f(); 0 }
"#,
        Some(Phase::Types),
        "E-ERROR-INJECTION",
    );
}

#[test]
fn labels_and_value_bearing_break_cleanup_and_ct() {
    let dir = temp_dir("labels-value-break");

    let pos_src = r#"
struct Log {
    code: i64,
}

struct Guard<@s> {
    log: Log@s,
    digit: i64,
}

impl<@s> Drop for Guard<@s> {
    fn drop(self: Self~) {
        self.log.code = self.log.code * 10 + self.digit;
    }
}

struct Node {
    v: i32,
}

fn main() -> i32 {
    // 1. Value-bearing `break val;` from innermost `loop`.
    var i = 0;
    let a = loop {
        i += 1;
        if i == 5 {
            break i * 2;
        }
    };

    // 2. Labeled `outer: loop` with `continue :outer;` and `break :outer val;`.
    var row = 0;
    let b = outer: loop {
        row += 1;
        var col = 0;
        loop {
            col += 1;
            if row == 1 {
                continue :outer;
            }
            if row == 2 && col == 3 {
                break :outer row * 10 + col;
            }
        }
    };

    // 3. Labeled ordinary block expression with `break :blk val;`, verifying
    //    `val` evaluates BEFORE inner `defer` & `Drop` run in exact LIFO order,
    //    AND `@blk` scope allocations roll back cleanly.
    var log_code: i64 = 0;
    let c = s: {
        let log = Log { code: 0 }@s;
        let out = blk: {
            let n = Node { v: 7 }@blk;
            let _g1 = Guard { log: log, digit: 2 };
            defer {
                log.code = log.code * 10 + 1;
            }
            let snapshot = n.v;
            if snapshot == 7 {
                break :blk snapshot;
            }
            0
        };
        log_code = log.code;
        out
    };

    // 4. Labeled comptime block expression with `break :ct val;` and plain tail `#{ 2 }`.
    let d: i32 = ct: #{
        if true {
            break :ct 2;
        }
        99
    };
    let e: i32 = #{ 0 };

    // Verify cleanup order: defer(1) ran before local Guard drop(2) -> log_code == 12
    if log_code != 12 {
        return 90;
    }
    // a(10) + b(23) + c(7) + d(2) + e(0) = 42
    a + b + c + d + e
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_labels_value_break", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

    // Negative 1a: legacy `continue outer;` (without `:`) is rejected at parse with E-PARSE-LEGACY-LABEL-REF.
    assert_rejected(
        &dir,
        "neg_legacy_continue_label_ref",
        r#"
fn main() -> i32 {
    outer: loop {
        continue outer;
    }
    0
}
"#,
        Some(Phase::Parse),
        "E-PARSE-LEGACY-LABEL-REF",
    );

    // Negative 1b: bare `break outer;` parses as value-bearing `break <expr>;` (never a label),
    // so an undeclared `outer` is rejected as an unresolved identifier.
    assert_rejected(
        &dir,
        "neg_break_ident_not_label",
        r#"
fn main() -> i32 {
    outer: loop {
        break outer;
    }
    0
}
"#,
        Some(Phase::Types),
        "E-NAME-UNRESOLVED",
    );

    // Negative 2: value-bearing `break 42;` targeting `while` is rejected.
    assert_rejected(
        &dir,
        "neg_while_value_break",
        r#"
fn main() -> i32 {
    while true {
        break 42;
    }
    0
}
"#,
        Some(Phase::Types),
        "E-",
    );

    // Negative 3: type mismatch between `break :blk val;` and block tail is rejected.
    assert_rejected(
        &dir,
        "neg_labeled_block_type_mismatch",
        r#"
fn main() -> i32 {
    let x = blk: {
        if true {
            break :blk true;
        }
        42
    };
    x
}
"#,
        Some(Phase::Types),
        "E-TYPE-MISMATCH",
    );

    // Negative 4: escaping `@blk` pointer via `break :blk p;` must be rejected by scope safety!
    assert_rejected(
        &dir,
        "neg_labeled_block_scope_escape",
        r#"
struct Node { v: i32, }
fn main() -> i32 {
    let escaped = blk: {
        let p = Node { v: 1 }@blk;
        break :blk p;
    };
    escaped.v
}
"#,
        None,
        "E-",
    );
}
