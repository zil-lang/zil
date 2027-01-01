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

    // Unified `trust {}` as a value-producing expression
    let y = trust {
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
struct Ticket {{ id: i32, }}
impl Linear for Ticket {{
    fn abandon(self) {{}}
}}
fn make_lin() -> Ticket => Ticket {{ id: 1 }};
fn main() -> i32 {{
    {stmt}
    0
}}
"#
        );
        assert_rejected(&dir, tag, &src, Some(Phase::Analyze), "E-SAFETY-SOLVE");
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

#[test]
fn labeled_block_jump_depth_matrix_and_forged_wire_fidelity() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_ir::body::{Terminator, decode_module, encode_module};

    let dir = temp_dir("labeled-jump-depth");

    // 1. Cross-labeled-block `break` (exact GPT-6 P0 repro: must exit inner loop, NOT outer loop).
    let break_repro = r#"
fn main() -> i32 {
    var x = 0;
    loop {
        loop {
            mid: { break; }
        }
        x = 42;
        break;
    }
    return x;
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "cross_labeled_break", break_repro);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // 2. Cross-labeled-block `continue` (must continue inner loop, NOT outer loop).
    let continue_repro = r#"
fn main() -> i32 {
    var outer_n = 0;
    var inner_n = 0;
    loop {
        outer_n += 1;
        loop {
            inner_n += 1;
            if inner_n < 3 {
                mid: { continue; }
            }
            break;
        }
        if outer_n == 1 {
            break;
        }
    }
    if outer_n == 1 && inner_n == 3 {
        42
    } else {
        outer_n * 10 + inner_n
    }
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "cross_labeled_continue", continue_repro);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // 3. Cross-labeled-block jump + drop/defer order (`C` -> `B` -> post-inner -> `A`, never skipping `B`).
    let drop_order_repro = r#"
struct Log { code: i64, }
struct Mark<@s> { log: Log@s, digit: i64, }
impl<@s> Drop for Mark<@s> {
    fn drop(self: Self~) {
        self.log.code = self.log.code * 10 + self.digit;
    }
}
fn main() -> i32 {
    s: {
        let log = Log { code: 0 }@s;
        loop {
            let a = Mark { log: log, digit: 3 };
            loop {
                let b = Mark { log: log, digit: 2 };
                mid: {
                    let c = Mark { log: log, digit: 1 };
                    let _ = c.digit;
                    break;
                }
                let _ = b.digit;
            }
            // Must reach here after inner loop exits (before `a` drops!).
            log.code = log.code * 10 + 9;
            let _ = a.digit;
            break;
        }
        // Order: c(1) -> b(2) -> after_inner(9) -> a(3) == 1293
        if log.code == 1293 { 42 } else { 1 }
    }
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "cross_labeled_drop_order", drop_order_repro);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // 4. Nested labeled blocks mixing scope allocation and outer `break :outer value;`.
    let nested_scope_repro = r#"
struct Node { v: i32, }
fn main() -> i32 {
    outer: {
        mid: {
            loop {
                inner_lbl: {
                    let p = Node { v: 10 }@mid;
                    if p.v == 10 {
                        break;
                    }
                }
            }
            break :outer 42;
        }
        0
    }
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "nested_labeled_scope", nested_scope_repro);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // 5. Independent `zil-check` Wire v7 forged-LIR negative: tamper inner `break;` to jump directly
    //    to the outer loop's exit block (`return x;`), keeping identical SourceMap spans.
    let su = SourceUnit::new(FileId(0), ModuleId(0), "forged_break.zil", break_repro);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let lowered = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "main".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower break repro");
    zil_check::check_fidelity_with_modules(
        &lowered.module,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect("honest lowered IR must pass fidelity");

    let mut forged = lowered.module.clone();
    let main_fn = forged
        .functions
        .iter_mut()
        .find(|f| f.name == "main" || f.name.ends_with(".main"))
        .expect("main fn");
    let ret_bid = main_fn
        .body
        .blocks
        .iter()
        .enumerate()
        .find_map(|(i, b)| {
            matches!(b.terminator, Terminator::Return { .. })
                .then_some(zil_ir::body::BlockId::from_index(i))
        })
        .expect("return block");
    let first_break_pos = break_repro.find("break;").expect("inner break;");
    let mut tampered = false;
    for blk in &mut main_fn.body.blocks {
        if blk.terminator_span.start == first_break_pos
            && let Terminator::Goto { target } = &mut blk.terminator
        {
            *target = ret_bid;
            tampered = true;
        }
    }
    assert!(tampered, "expected to locate inner break Goto terminator");
    let wire = encode_module(&forged);
    let decoded = decode_module(&wire).expect("decode forged wire v7");
    let err = zil_check::check_fidelity_with_modules(
        &decoded,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect_err("forged over-jumping break in Wire v7 MUST be rejected by zil-check");
    assert!(
        err.reason.contains("break target escapes"),
        "expected break-escape fidelity error, got: {err:?}"
    );
}

#[test]
fn must_use_attribute_enforcement_and_cross_package_effective_sig() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{
        EffectiveSigBreak, ModuleInput, check_effective_sig_compat, extract_effective_signature,
    };

    let dir = temp_dir("must-use");

    // Positive: used return values and explicit `_ =` / `let _ =` discards all succeed natively.
    let pos_src = r#"
#[must_use]
fn compute_fn() -> i32 { 10 }

#[must_use("handle must be inspected")]
struct Handle { v: i32, }

#[must_use = "status must be checked"]
enum Status { Ok(i32), Err }

trait Scorer {
    #[must_use("score must be consumed")]
    fn score(self^) -> i32;
}

struct Item { n: i32, }

impl Item {
    #[must_use]
    fn doubled(self^) -> i32 => self.n * 2;
}

impl Scorer for Item {
    fn score(self^) -> i32 => self.n + 5;
}

fn make_handle(v: i32) -> Handle => Handle { v: v };
fn make_status(v: i32) -> Status => Status.Ok(v);

fn eval_dyn(s: dyn Scorer^) -> i32 {
    _ = s.score();
    let _ = s.score();
    s.score()
}

fn main() -> i32 {
    _ = compute_fn();
    let _ = compute_fn();
    _ = make_handle(1);
    let _ = make_status(2);

    let it = Item { n: 6 };
    _ = it.doubled();
    let _ = it.score();

    let a = compute_fn();
    let h = make_handle(9);
    let st = make_status(12) match {
        Status.Ok(v) => v,
        Status.Err() => 0,
    };
    let d: dyn Scorer^ = it^;
    // a(10) + h.v(9) + st(12) + eval_dyn(11) = 42
    a + h.v + st + eval_dyn(d)
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_must_use", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // Negatives: silent discard of `#[must_use]` fn, method, struct, enum, trait, dyn, extern.
    let neg_cases: &[(&str, &str, &str)] = &[
        (
            "neg_must_use_fn",
            "#[must_use]\nfn a() -> i32 { 42 }\nfn main() -> i32 { a(); 0 }\n",
            "E-MUST-USE",
        ),
        (
            "neg_must_use_method",
            "struct S { x: i32, }\nimpl S { #[must_use(\"use val\")] fn get(self^) -> i32 => self.x; }\nfn main() -> i32 { let s = S { x: 1 }; s.get(); 0 }\n",
            "use val",
        ),
        (
            "neg_must_use_struct",
            "#[must_use(\"keep handle\")]\nstruct Handle { v: i32, }\nfn make() -> Handle => Handle { v: 1 };\nfn main() -> i32 { make(); 0 }\n",
            "keep handle",
        ),
        (
            "neg_must_use_enum",
            "#[must_use = \"check status\"]\nenum Status { Ok, Err }\nfn make() -> Status => Status.Ok();\nfn main() -> i32 { make(); 0 }\n",
            "check status",
        ),
        (
            "neg_must_use_trait_generic",
            "trait T { #[must_use] fn f(self^) -> i32; }\nstruct S {}\nimpl T for S { fn f(self^) -> i32 => 1; }\nfn call<X: T>(x: X^) -> i32 { x.f(); 0 }\nfn main() -> i32 { let s = S {}; call(s^) }\n",
            "E-MUST-USE",
        ),
        (
            "neg_must_use_dyn_trait",
            "trait T { #[must_use] fn f(self^) -> i32; }\nstruct S {}\nimpl T for S { fn f(self^) -> i32 => 1; }\nfn call(d: dyn T^) -> i32 { d.f(); 0 }\nfn main() -> i32 { let s = S {}; call(s^) }\n",
            "E-MUST-USE",
        ),
        (
            "neg_must_use_extern",
            "#[must_use]\nextern \"C\" fn abs(x: i32) -> i32;\nfn main() -> i32 { trust { abs(-1); } 0 }\n",
            "E-MUST-USE",
        ),
    ];
    for &(tag, src, expected_substr) in neg_cases {
        assert_rejected(&dir, tag, src, Some(Phase::Types), "E-MUST-USE");
        assert_rejected(&dir, tag, src, Some(Phase::Types), expected_substr);
    }

    // Cross-module propagation: `main.zil` importing `lib.zil` enforces `lib`'s `#[must_use]`.
    let mod_dir = dir.join("cross_mod");
    write_source(
        &mod_dir,
        "lib.zil",
        "#[must_use(\"from lib\")]\npub fn make_num() -> i32 => 42;\n#[must_use]\npub struct Token { pub id: i32, }\npub fn make_tok() -> Token => Token { id: 1 };\n",
    );
    let main_bad_fn = write_source(
        &mod_dir,
        "main_fn.zil",
        "import lib;\nfn main() -> i32 { lib.make_num(); 0 }\n",
    );
    let mut session = CompilationSession::new();
    let rep = session.compile_path(
        &main_bad_fn,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep.status, ResultCategory::SafeReject);
    assert!(
        rep.diagnostics
            .iter()
            .any(|d| d.code == "E-MUST-USE" && d.message.contains("from lib")),
        "{:?}",
        rep.diagnostics
    );

    let main_bad_ty = write_source(
        &mod_dir,
        "main_ty.zil",
        "import lib;\nfn main() -> i32 { lib.make_tok(); 0 }\n",
    );
    let rep2 = session.compile_path(
        &main_bad_ty,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep2.status, ResultCategory::SafeReject);
    assert!(
        rep2.diagnostics.iter().any(|d| d.code == "E-MUST-USE"),
        "{:?}",
        rep2.diagnostics
    );

    // Cross-package EffectiveModuleSignature fingerprint & compat checks.
    let extract = |src: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "pkg.zil", src);
        let p = zil_syntax::parse(&su);
        assert!(p.is_ok(), "{:?}", p.diagnostics);
        extract_effective_signature(
            &[ModuleInput {
                path: "pkg".into(),
                ast: &p.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("extract sig")
    };
    let sig_plain = extract(
        "pub struct Handle { pub x: i32, }\npub fn make() -> i32 => 1;\npub trait Work { fn run(self^) -> i32; }\n",
    );
    let sig_must_use = extract(
        "#[must_use]\npub struct Handle { pub x: i32, }\n#[must_use]\npub fn make() -> i32 => 1;\npub trait Work { #[must_use] fn run(self^) -> i32; }\n",
    );
    assert_ne!(sig_plain.fingerprint(), sig_must_use.fingerprint());
    let breaks = check_effective_sig_compat(&sig_plain, &sig_must_use);
    assert!(
        breaks.contains(&EffectiveSigBreak::GainedObligation {
            item: "Handle".into(),
            obligation: "#[must_use]",
        }),
        "missing ADT #[must_use] break: {breaks:?}"
    );
    assert!(
        breaks.contains(&EffectiveSigBreak::GainedObligation {
            item: "make".into(),
            obligation: "#[must_use]",
        }),
        "missing fn #[must_use] break: {breaks:?}"
    );
    assert!(
        breaks.contains(&EffectiveSigBreak::GainedObligation {
            item: "Work.run".into(),
            obligation: "#[must_use]",
        }),
        "missing trait method #[must_use] break: {breaks:?}"
    );
    // Removing `#[must_use]` is non-breaking for callers.
    assert!(
        check_effective_sig_compat(&sig_must_use, &sig_plain).is_empty(),
        "removing #[must_use] must be compatible"
    );
}

#[test]
fn discard_preserves_existing_place_ownership_and_drops_temporaries() {
    let dir = temp_dir("discard-place-ownership");

    // Positive: `g;`, `_ = g;`, `let _ = g;`, `h.g;`, `_ = h.g;`, `let _ = h.g;` ALL keep
    // existing owned objects alive until scope exit, while temporaries drop immediately!
    let pos_src = r#"
struct Log { code: i64, }
struct Guard<@s> { log: Log@s, digit: i64, }
impl<@s> Drop for Guard<@s> {
    fn drop(self: Self~) {
        self.log.code = self.log.code * 10 + self.digit;
    }
}
struct Holder<@s> { g: Guard<@s>, }

fn make_guard<@s>(log: Log@s, digit: i64) -> Guard<@s> => Guard { log: log, digit: digit };
fn inspect<@s>(g: Guard<@s>^) -> i64 => g.digit;
fn bump_idx<@s>(log: Log@s) -> usize {
    log.code = log.code * 10 + 1;
    0usize
}

fn main() -> i32 {
    s: {
        let log = Log { code: 0 }@s;
        var sum: i64 = 0;
        {
            let g = make_guard(log, 9);
            let h = Holder { g: make_guard(log, 8) };
            let arr = [make_guard(log, 6)];
            defer {
                log.code = log.code * 10 + 5;
            }
            // Existing places must NOT move or drop early!
            g;
            _ = g;
            let _ = g;
            h.g;
            _ = h.g;
            let _ = h.g;
            // Index subexpression evaluates (logs 1), while element stays owned in `arr`.
            _ = arr[bump_idx(log)];

            // Temporaries drop immediately in order 2 -> 3 -> 4 (strictly before defer 5 & locals 6, 8, 9).
            make_guard(log, 2);
            _ = make_guard(log, 3);
            let _ = make_guard(log, 4);

            // Existing places are still alive and readable!
            sum = inspect(g^) + inspect(h.g^) + inspect(arr[0usize]^);
        }
        // Expected order: idx(1) -> temp(2) -> temp(3) -> temp(4) -> defer(5) -> arr(6) -> h(8) -> g(9)
        if sum == 23 && log.code == 12345689 {
            42
        } else {
            1
        }
    }
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_place_ownership", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // Positive Linear: `_ = t;` preserves existing `Linear` local `t`, which is then explicitly consumed.
    let pos_lin_src = r#"
struct Ticket { id: i32, }
impl Linear for Ticket {
    fn abandon(self: Self) {}
}
impl Ticket {
    fn close(self: Self) -> i32 {
        self.id
    }
}
fn main() -> i32 {
    let t = Ticket { id: 42 };
    _ = t;
    let _ = t;
    t.close()
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_linear_place_then_consume", pos_lin_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // Negative Linear: `_ = t;` / `let _ = t;` without later consuming `t` is rejected!
    for (tag, stmt) in [
        ("neg_linear_local_discard", "_ = t;"),
        ("neg_linear_local_let_wild", "let _ = t;"),
    ] {
        let src = format!(
            r#"
struct Ticket {{ id: i32, }}
impl Linear for Ticket {{
    fn abandon(self: Self) {{}}
}}
fn main() -> i32 {{
    let t = Ticket {{ id: 1 }};
    {stmt}
    0
}}
"#
        );
        assert_rejected(&dir, tag, &src, None, "E-");
    }
}

#[test]
fn control_transfer_semicolons_and_unified_block_continuations() {
    let dir = temp_dir("ctrl-semi-continuations");

    // Positive: unified block continuations (`.0`, adjacent `.field`, infix `+`, match arm `{ 1 } + 2`)
    // plus unambiguous separation before spaced `.err(...)` and `-1`.
    let pos_src = r#"
struct Pair { a: i32, b: i32, }
struct Err {}

fn tail_tuple() -> i32 {
    trust { (20, 0) }.0
}

fn tail_field() -> i32 {
    trust { Pair { a: 10, b: 1 } }.a
}

fn tail_infix() -> i32 {
    { 5 } + 3
}

fn match_arm_infix(x: i32) -> i32 {
    x match {
        0 => { 2 } + 2,
        _ => 0,
    }
}

fn match_arm_ctrl_and_coalesce(opt: Option<i32>) -> i32 {
    var acc = 0;
    loop {
        acc match {
            0 => break,
            _ => continue,
        }
    }
    let v = opt ?? return 0;
    v
}

fn separated_err(flag: bool) -> i32!Err {
    if flag {
        let _ = 1;
    }
    .err(Err {})
}

fn separated_neg(flag: bool) -> i32 {
    if flag {
        let _ = 1;
    }
    -1
}

fn main() -> i32 {
    let e_ok = separated_err(true) match {
        .ok(_) => { 99 }
        .err(_) => 0,
    };
    let n = separated_neg(true);
    let c = match_arm_ctrl_and_coalesce(Option.Some(1));
    // 20 + 10 + 8 + 4 + 0 + (-1) + 1 = 42
    tail_tuple() + tail_field() + tail_infix() + match_arm_infix(0) + e_ok + n + c
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_unified_continuations", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // Negatives: block-position `return`, `break`, `continue` without trailing `;` are rejected!
    for (tag, src) in [
        (
            "neg_return_no_semi",
            "fn f() -> i32 { return 42 }\nfn main() -> i32 => f();\n",
        ),
        (
            "neg_return_unit_no_semi",
            "fn f() { return }\nfn main() -> i32 { f(); 0 }\n",
        ),
        (
            "neg_break_val_no_semi",
            "fn main() -> i32 { loop { break 42 } }\n",
        ),
        (
            "neg_break_unit_no_semi",
            "fn main() -> i32 { loop { break } 0 }\n",
        ),
        (
            "neg_continue_no_semi",
            "fn main() -> i32 { loop { continue } 0 }\n",
        ),
    ] {
        assert_rejected(&dir, tag, src, Some(Phase::Parse), "E-PARSE-TERMINATOR");
    }
}

#[test]
fn jump_fidelity_tight_continue_loops_and_forged_cfg_controls() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_ir::body::{Terminator, decode_module, encode_module};

    let dir = temp_dir("jump-fidelity-cfg");

    // 1. All four valid tight-loop `continue` programs must pass full `Stage::Verify`
    //    (including independent `zil-check` dominator & header fidelity).
    let valid_verify_cases: &[(&str, &str)] = &[
        ("loop_continue", "fn main() -> i32 { loop { continue; } }\n"),
        (
            "outer_loop_continue",
            "fn main() -> i32 { outer: loop { continue :outer; } }\n",
        ),
        (
            "while_true_continue",
            "fn main() -> i32 { while true { continue; } }\n",
        ),
        (
            "loop_defer_continue",
            "fn main() -> i32 { loop { defer {} continue; } }\n",
        ),
    ];
    for &(tag, src) in valid_verify_cases {
        let entry = write_source(&dir, &format!("{tag}.zil"), src);
        let mut session = CompilationSession::new();
        let rep = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "{tag}: valid loop continue must verify cleanly, got: {:?}",
            rep.diagnostics
        );
        assert_eq!(rep.verification_runs, 1);
    }

    // 2. Forged Wire v7 #1: tamper `continue;` to jump forward to `break;` inside the SAME loop.
    {
        let src = r#"
fn main() -> i32 {
    var i = 0;
    loop {
        i += 1;
        if i < 3 {
            continue;
        }
        break;
    }
    i
}
"#;
        let su = SourceUnit::new(FileId(0), ModuleId(0), "forged_cont_to_break.zil", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .expect("lower continue-to-break");
        zil_check::check_fidelity_with_modules(
            &lowered.module,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect("honest IR must pass");

        let mut forged = lowered.module.clone();
        let main_fn = forged
            .functions
            .iter_mut()
            .find(|f| f.name == "main" || f.name.ends_with(".main"))
            .expect("main fn");
        let cont_pos = src.find("continue;").expect("continue;");
        let brk_pos = src.find("break;").expect("break;");
        let brk_bid = main_fn
            .body
            .blocks
            .iter()
            .enumerate()
            .find_map(|(i, b)| {
                (b.terminator_span.start == brk_pos).then_some(zil_ir::body::BlockId::from_index(i))
            })
            .expect("break block");
        let mut tampered = false;
        for blk in &mut main_fn.body.blocks {
            if blk.terminator_span.start == cont_pos
                && let Terminator::Goto { target } = &mut blk.terminator
            {
                *target = brk_bid;
                tampered = true;
            }
        }
        assert!(tampered, "expected to tamper continue Goto");
        let decoded = decode_module(&encode_module(&forged)).expect("decode forged");
        let err = zil_check::check_fidelity_with_modules(
            &decoded,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect_err("forged continue jumping to break in same loop MUST be rejected");
        assert!(
            err.reason.contains("dominating loop header"),
            "unexpected fidelity reason: {err:?}"
        );
    }

    // 3. Forged Wire v7 #2: tamper inner `break;` to skip `x = 42;` and jump straight to outer `break;`.
    {
        let src = r#"
fn main() -> i32 {
    var x = 0;
    loop {
        loop {
            break;
        }
        x = 42;
        break;
    }
    return x;
}
"#;
        let su = SourceUnit::new(FileId(0), ModuleId(0), "forged_skip_assign.zil", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .expect("lower skip-assign");
        zil_check::check_fidelity_with_modules(
            &lowered.module,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect("honest IR must pass");

        let mut forged = lowered.module.clone();
        let main_fn = forged
            .functions
            .iter_mut()
            .find(|f| f.name == "main" || f.name.ends_with(".main"))
            .expect("main fn");
        let first_brk = src.find("break;").expect("inner break;");
        let second_brk = src.rfind("break;").expect("outer break;");
        // Create an isolated block starting directly at the outer `break;` span and redirect inner `break;` to it.
        let outer_brk_span = zil_base::Span::new(FileId(0), second_brk, second_brk + 5);
        let outer_exit = main_fn
            .body
            .blocks
            .iter()
            .find_map(|b| {
                if b.terminator_span.start == second_brk
                    && let Terminator::Goto { target } = b.terminator
                {
                    Some(target)
                } else {
                    None
                }
            })
            .expect("outer break target");
        let fake_outer_brk_bid = zil_ir::body::BlockId::from_index(main_fn.body.blocks.len());
        main_fn.body.blocks.push(zil_ir::body::Block {
            instructions: Vec::new(),
            terminator: Terminator::Goto { target: outer_exit },
            terminator_span: outer_brk_span,
        });
        let mut tampered = false;
        for blk in &mut main_fn.body.blocks {
            if blk.terminator_span.start == first_brk
                && let Terminator::Goto { target } = &mut blk.terminator
            {
                *target = fake_outer_brk_bid;
                tampered = true;
            }
        }
        assert!(tampered, "expected to tamper inner break Goto");
        let decoded = decode_module(&encode_module(&forged)).expect("decode forged");
        let err = zil_check::check_fidelity_with_modules(
            &decoded,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect_err("forged inner break skipping x = 42; to outer break MUST be rejected");
        assert!(
            err.reason.contains("skips following statement"),
            "unexpected fidelity reason: {err:?}"
        );
    }

    // 4. Forged Wire v7 #3: tamper inner `continue;` to jump to OUTER loop header.
    {
        let src = r#"
fn main() -> i32 {
    var a = 0;
    loop {
        a += 1;
        var b = 0;
        loop {
            b += 1;
            if b < 2 {
                continue;
            }
            break;
        }
        if a >= 2 {
            break;
        }
    }
    a
}
"#;
        let su = SourceUnit::new(FileId(0), ModuleId(0), "forged_cont_outer.zil", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .expect("lower cont-outer");
        let mut forged = lowered.module.clone();
        let main_fn = forged
            .functions
            .iter_mut()
            .find(|f| f.name == "main" || f.name.ends_with(".main"))
            .expect("main fn");
        let outer_loop_pos = src.find("loop {").expect("outer loop");
        let cont_pos = src.find("continue;").expect("continue;");
        let outer_head = main_fn
            .body
            .blocks
            .iter()
            .find_map(|b| {
                if b.terminator_span.start == outer_loop_pos
                    && let Terminator::Goto { target } = b.terminator
                {
                    Some(target)
                } else {
                    None
                }
            })
            .expect("outer loop header");
        let mut tampered = false;
        for blk in &mut main_fn.body.blocks {
            if blk.terminator_span.start == cont_pos
                && let Terminator::Goto { target } = &mut blk.terminator
            {
                *target = outer_head;
                tampered = true;
            }
        }
        assert!(tampered, "expected to tamper inner continue");
        let decoded = decode_module(&encode_module(&forged)).expect("decode forged");
        let err = zil_check::check_fidelity_with_modules(
            &decoded,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect_err("forged inner continue targeting outer loop header MUST be rejected");
        assert!(
            err.reason.contains("entry header of AST target loop"),
            "unexpected fidelity reason: {err:?}"
        );
    }
    // 5. Valid `break` immediately followed by `defer { ... }` across `loop`, `while`, `for`,
    //    labeled blocks, and nested inner-`defer` + outer-`defer` MUST verify and run cleanly
    //    with exact cleanup order (`A` inner defer -> `B` following stmt -> `C` outer defer).
    let defer_after_break_src = r#"
struct Log { code: i64, }
fn mark<@s>(log: Log@s, d: i64) {
    log.code = log.code * 10 + d;
}

fn f_plain_loop() -> i32 {
    loop { break; }
    defer { let _ = 1; }
    42
}

fn f_loop_with_inner_and_outer_defer() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        {
            loop {
                defer { mark(log, 1); }
                break;
            }
            defer { mark(log, 3); }
            mark(log, 2);
        }
        log.code
    }
}

fn f_labeled_block_and_while_and_for_before_defer() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        {
            blk: {
                defer { mark(log, 1); }
                break :blk;
            }
            defer { mark(log, 5); }
            while true {
                defer { mark(log, 2); }
                break;
            }
            defer { mark(log, 4); }
            for _i in 0..3 {
                defer { mark(log, 3); }
                break;
            }
        }
        log.code
    }
}

fn main() -> i32 {
    if f_plain_loop() != 42 { return 1; }
    if f_loop_with_inner_and_outer_defer() != 123 { return 2; }
    if f_labeled_block_and_while_and_for_before_defer() != 12345 { return 3; }
    42
}
"#;
    let (code, warnings) =
        build_and_run_dual(&dir, "pos_break_followed_by_defer", defer_after_break_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn unified_discard_forms_cleanup_order_and_temp_field_boundary() {
    let dir = temp_dir("unified-discard-cab-and-temp-fields");

    // 1. All three discard forms on `{ defer { mark(C); } make() }` MUST produce exact `CAB`
    //    (digit 3=C, 1=A, 2=B -> 312), and all three discard forms on temporary struct field
    //    projection `make_pair().a` / `make_copy_pair().n` MUST drop ALL remaining fields
    //    BEFORE the next statement!
    let pos_src = r#"
struct Log { code: i64, }
struct Guard<@s> { log: Log@s, digit: i64, }
impl<@s> Drop for Guard<@s> {
    fn drop(self: Self~) {
        self.log.code = self.log.code * 10 + self.digit;
    }
}
struct Pair<@s> { a: Guard<@s>, b: Guard<@s>, }
struct Mixed<@s> { n: i32, g: Guard<@s>, }

fn mark<@s>(log: Log@s, d: i64) {
    log.code = log.code * 10 + d;
}
fn make<@s>(log: Log@s) -> Guard<@s> => Guard { log: log, digit: 1 };
fn make_pair<@s>(log: Log@s) -> Pair<@s> => Pair {
    a: Guard { log: log, digit: 4 },
    b: Guard { log: log, digit: 5 },
};
fn make_mixed<@s>(log: Log@s) -> Mixed<@s> => Mixed {
    n: 99,
    g: Guard { log: log, digit: 7 },
};

fn test_bare_block() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        { defer { mark(log, 3); } make(log) };
        mark(log, 2);
        log.code
    }
}

fn test_canonical_block() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        _ = { defer { mark(log, 3); } make(log) };
        mark(log, 2);
        log.code
    }
}

fn test_let_wild_block() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        let _ = { defer { mark(log, 3); } make(log) };
        mark(log, 2);
        log.code
    }
}

fn test_temp_field_bare() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        make_pair(log).a;
        mark(log, 6);
        make_mixed(log).n;
        mark(log, 8);
        log.code
    }
}

fn test_temp_field_canonical() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        _ = make_pair(log).a;
        mark(log, 6);
        _ = make_mixed(log).n;
        mark(log, 8);
        log.code
    }
}

fn test_temp_field_let_wild() -> i64 {
    s: {
        let log = Log { code: 0 }@s;
        let _ = make_pair(log).a;
        mark(log, 6);
        let _ = make_mixed(log).n;
        mark(log, 8);
        log.code
    }
}

fn main() -> i32 {
    if test_bare_block() != 312 { return 1; }
    if test_canonical_block() != 312 { return 2; }
    if test_let_wild_block() != 312 { return 3; }
    if test_temp_field_bare() != 45678 { return 4; }
    if test_temp_field_canonical() != 45678 { return 5; }
    if test_temp_field_let_wild() != 45678 { return 6; }
    42
}
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_unified_cab_and_fields", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // 2. All three discard forms on value block `{ g }` MUST consistently move non-Copy values
    //    (rejecting subsequent use of `g`), both for types with custom `Drop` and composite
    //    owned types (e.g. holding `Vec<i32>` without a custom `Drop` impl).
    for (kind_tag, type_decl, init_expr, use_expr) in [
        (
            "with_drop",
            "struct G { x: i32, }\nimpl Drop for G { fn drop(self: Self~) {} }\nfn inspect(g: G^) -> i32 => g.x;",
            "G { x: 1 }",
            "inspect(g^)",
        ),
        (
            "owned_composite",
            "struct G { xs: Vec<i32>, }\nfn inspect(g: G^) -> i32 => i32(g.xs.len());",
            "G { xs: Vec.new() }",
            "inspect(g^)",
        ),
    ] {
        for (form_tag, stmt) in [
            ("bare", "{ g };"),
            ("canonical", "_ = { g };"),
            ("let_wild", "let _ = { g };"),
        ] {
            let src = format!(
                r#"
{type_decl}
fn main() -> i32 {{
    let g = {init_expr};
    {stmt}
    {use_expr}
}}
"#
            );
            assert_rejected(
                &dir,
                &format!("neg_block_move_{kind_tag}_{form_tag}"),
                &src,
                None,
                "E-",
            );
        }
    }
}

#[test]
fn must_use_control_flow_propagation_and_fn_value_boundary() {
    let dir = temp_dir("must-use-cf");

    // Positive: explicit discard on control-flow expressions, consumed inner-loop results,
    // arithmetic consumption (`a() + 1`), and indirect fn-value call boundary.
    let pos_src = r#"
#[must_use]
fn a() -> i32 { 42 }

fn run(flag: bool) -> i32 {
    _ = if flag { a() } else { a() };
    let _ = flag match {
        true => a(),
        false => a(),
    };
    _ = loop { break a(); };
    _ = loop { break if flag { break a(); } else { 0 }; };
    loop { break if flag { break a() + 1; } else { 0 }; };
    loop { break { let x = loop { break a(); }; x + 1 }; };
    _ = blk: {
        if flag { break :blk a(); }
        0
    };
    // Function-level `#[must_use]` applies to direct/known call targets; indirect fn values
    // do not encode function-level `#[must_use]` in `fn() -> i32`.
    let f = a;
    f();
    if flag { a() } else { 0 }
}

fn main() -> i32 => run(true);
"#;
    let (code, warnings) = build_and_run_dual(&dir, "pos_must_use_cf", pos_src);
    assert_eq!(code, 42);
    assert!(warnings.is_empty(), "{warnings:?}");

    // Negatives: control-flow forwarding of `#[must_use]` fn (including nested value-bearing
    // `break` inside `break`'s value expression) & type-level `#[must_use]` via fn value.
    let neg_cases: &[(&str, &str)] = &[
        (
            "neg_must_use_block",
            "#[must_use] fn a() -> i32 { 42 }\nfn main() -> i32 { { a() }; 0 }\n",
        ),
        (
            "neg_must_use_if_both",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { if flag { a() } else { a() }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_if_else_only",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { if flag { 0 } else { a() }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_match",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { flag match { true => a(), false => 0, }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_loop_break",
            "#[must_use] fn a() -> i32 { 42 }\nfn main() -> i32 { loop { break a(); }; 0 }\n",
        ),
        (
            "neg_must_use_nested_break_in_if",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { loop { break if flag { break a(); } else { 0 }; }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_nested_break_in_labeled_block",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { out: { break :out if flag { break :out a(); } else { 0 }; }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_nested_break_in_block_stmt",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { loop { break { if flag { break a(); } 0 }; }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_nested_break_tail",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { loop { break { if flag { break 0; } a() }; }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_double_nested_break",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { loop { break if flag { break if flag { break a(); } else { 0 }; } else { 0 }; }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_labeled_block_break",
            "#[must_use] fn a() -> i32 { 42 }\nfn f(flag: bool) -> i32 { blk: { if flag { break :blk a(); } 0 }; 0 }\nfn main() -> i32 => f(true);\n",
        ),
        (
            "neg_must_use_type_through_fn_value",
            "#[must_use]\nstruct Handle { v: i32, }\nfn make() -> Handle => Handle { v: 1 };\nfn main() -> i32 { let f = make; f(); 0 }\n",
        ),
    ];
    for &(tag, src) in neg_cases {
        assert_rejected(&dir, tag, src, Some(Phase::Types), "E-MUST-USE");
    }
}

#[test]
fn generic_callable_forwarding_nominal_error_and_controls() {
    let dir = temp_dir("callable-nominal-error");

    let build_src = |shape: &str, err_ty: &str, exit_code: i32| -> String {
        let slot = if shape.contains('p') {
            "struct SlotTag { marker: i32, }\nstruct Slot<F> { marker: SlotTag, callback: F, }\nimpl Drop for SlotTag { fn drop(self: Self~) {} }\nfn hold<F>(callback: F) -> Slot<F> { return Slot.<F> { marker: SlotTag { marker: 0 }, callback: callback }; }\n"
        } else {
            ""
        };
        let mut helpers = Vec::new();
        fn inv(
            shape: &str,
            place: &str,
            receiver: &str,
            input: &str,
            helpers: &mut Vec<String>,
        ) -> String {
            match shape.as_bytes().split_first() {
                Some((b'p', rest)) => {
                    let rest = std::str::from_utf8(rest).unwrap();
                    let recv = if receiver.is_empty() && rest.starts_with('h') {
                        "~"
                    } else {
                        receiver
                    };
                    inv(rest, &format!("{place}.callback"), recv, input, helpers)
                }
                Some((b'h', rest)) => {
                    let rest = std::str::from_utf8(rest).unwrap();
                    let name = format!("relay{}", shape.len());
                    let projs = rest.bytes().filter(|&b| b == b'p').count();
                    let param = (0..projs).fold("F".to_owned(), |t, _| format!("Slot<{t}>"));
                    let nested = inv(rest, "root", "", "input", helpers);
                    helpers.push(format!(
                        "fn {name}<F: Fn~(i32) -> i32!Fault>(root: {param}~, input: i32) -> i32!Fault {{ return {nested}; }}"
                    ));
                    format!("{name}({place}{receiver}, {input})")
                }
                None => format!("({place}{receiver})({input})"),
                _ => unreachable!(),
            }
        }
        let call = inv(shape, "selected", "~", &exit_code.to_string(), &mut helpers);
        let mut factory = "make()".to_string();
        for _ in shape.bytes().filter(|&b| b == b'p') {
            factory = format!("hold({factory})");
        }
        let helpers_str = helpers.join("\n");
        format!(
            r#"
enum Fault {{ Decode, Prepare, }}
enum OtherFault {{ Decode, Prepare, }}
enum OtherResource {{ Decode, Prepare, }}
struct Token {{ code: i32, }}
struct State {{ token: Token, }}
impl Drop for Token {{ fn drop(self: Self~) {{}} }}
{slot}
fn decode(n: i32) -> i32!{err_ty} {{ if n == 2 {{ return .err({err_ty}.Decode); }} return n; }}
fn prepare(n: i32) -> i32!{err_ty} {{ if n == 3 {{ return .err({err_ty}.Prepare); }} return 66; }}
fn make() -> #Fn~(i32) -> i32!{err_ty} {{
    var state = State {{ token: Token {{ code: 65 }} }};
    return move (n) => {{
        if n == 0 {{ return state.token.code; }}
        let command = decode(n)!;
        state.token = Token {{ code: prepare(command)! }};
        return state.token.code;
    }};
}}
{helpers_str}
fn main() -> i32 {{
    var selected = {factory};
    let result: i32!Fault = {call};
    result match {{
        .ok(value) => value - 23,
        .err(error) => error match {{
            Fault.Decode() => 2,
            Fault.Prepare() => 3,
        }},
    }}
}}
"#
        )
    };

    for shape in ["h", "hh", "hp", "ph"] {
        // 1. Isomorphic valid control (`Fault` matches `Fault`): builds and returns 65 - 23 = 42.
        let valid_src = build_src(shape, "Fault", 0);
        let (code, warnings) = build_and_run_dual(&dir, &format!("pos_{shape}_fault"), &valid_src);
        assert_eq!(code, 42, "valid control failed for shape {shape}");
        assert!(warnings.is_empty(), "{warnings:?}");

        // 2. Nominal error mismatch negative (`OtherFault` vs `Fault`): primary diagnostic
        //    locates the failing call expression and names both nominal error declarations.
        let neg_src = build_src(shape, "OtherFault", 0);
        let neg_path = write_source(&dir, &format!("neg_{shape}_other_fault.zil"), &neg_src);
        let mut sess = CompilationSession::new();
        let verify_opts = CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        };
        let report = sess.compile_path(&neg_path, &verify_opts);
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "expected SafeReject for {shape}"
        );
        assert_eq!(report.phase, Phase::Types);
        let first = report.diagnostics.first().expect("primary diagnostic");
        assert_eq!(first.code, "E-TYPE-MISMATCH");
        assert_eq!(first.message, "different concrete aggregate types");
        let span = first.span.expect("call-site span");
        let snippet = &neg_src[span.start as usize..span.end as usize];
        assert!(
            snippet.starts_with("relay"),
            "primary diagnostic for {shape} must locate failing relay call, got `{snippet}`"
        );
        assert!(
            first.notes.iter().any(|n| n.ends_with("_Fault"))
                && first.notes.iter().any(|n| n.ends_with("_OtherFault")),
            "primary diagnostic for {shape} must report expected Fault and actual OtherFault: {:?}",
            first.notes
        );

        // 3. Unrelated error control (`OtherResource` vs `Fault`): primary diagnostic reports
        //    `OtherResource` (not `OtherFault`), confirming exact nominal error attribution.
        let unrel_src = build_src(shape, "OtherResource", 0);
        let unrel_path = write_source(&dir, &format!("neg_{shape}_other_resource.zil"), &unrel_src);
        let mut usess = CompilationSession::new();
        let urep = usess.compile_path(&unrel_path, &verify_opts);
        assert_eq!(urep.status, ResultCategory::SafeReject);
        assert_eq!(urep.phase, Phase::Types);
        let ufirst = urep.diagnostics.first().expect("primary diagnostic");
        assert_eq!(ufirst.code, "E-TYPE-MISMATCH");
        assert_eq!(ufirst.message, "different concrete aggregate types");
        assert!(
            ufirst.notes.iter().any(|n| n.ends_with("_Fault"))
                && ufirst.notes.iter().any(|n| n.ends_with("_OtherResource"))
                && !ufirst.notes.iter().any(|n| n.contains("OtherFault")),
            "unrelated error control for {shape} must name OtherResource, not OtherFault: {:?}",
            ufirst.notes
        );
    }
}
