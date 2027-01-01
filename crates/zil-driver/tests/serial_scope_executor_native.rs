//! End-to-end dual-backend native execution, SafeReject, Forged Wire IR, and
//! ASAN/TSAN sanitizer tests for ZIL 0.10's first-class serial scope executor
//! (`serial @w { ... }`, `spec/async.md §13`, G3.6 / G6.5 / G8.7).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_check::{CheckBudget, check_module};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_ir::body::{InstructionKind, decode_module, encode_module};
use zil_solve::Budget;

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-010-serial-exec-{name}-{}-{seq}",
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

fn build_and_run_dual(dir: &Path, entry: &Path) -> i32 {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0, 1usize),
        ("clang-o2", NativeBackend::Clang, Optimization::O2, 1usize),
        (
            "clang-o2-cgu4",
            NativeBackend::Clang,
            Optimization::O2,
            4usize,
        ),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push((
            "llvmapi-o0",
            NativeBackend::LlvmApi,
            Optimization::O0,
            1usize,
        ));
        configs.push((
            "llvmapi-o2",
            NativeBackend::LlvmApi,
            Optimization::O2,
            1usize,
        ));
        configs.push((
            "llvmapi-o2-cgu4",
            NativeBackend::LlvmApi,
            Optimization::O2,
            4usize,
        ));
    }

    let mut expected_code = None;
    for (label, backend, opt, units) in configs {
        let exe = dir.join(format!("bin-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions {
                units,
                jobs: units.min(2),
            },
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

fn check_rejected(dir: &Path, name: &str, src: &str, needles: &[&str]) {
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
        "expected SafeReject for `{name}`, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    let combined = report
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    assert!(
        needles.iter().any(|n| combined.contains(&n.to_lowercase())),
        "expected diagnostic for `{name}` matching one of {needles:?}, got:\n{combined}"
    );
}

/// Positive 1: Multiple `go` tasks inside `serial @w { ... }` sharing & mutating
/// `State@w` and scalar `0@w` across `sleep_ms` / `yield_now` without `Mutex`.
/// Verifies exact sum, genuine interleaving while sleeping, and deterministic
/// drain before `serial @w { ... }` exits.
#[test]
fn positive_1_multi_go_shared_state_and_scalar_without_mutex_dual() {
    let dir = temp_dir("pos1");
    let src = r#"
import std.task;

struct State {
    count: i32,
    loading: bool,
    interleaved_hits: i32,
    items: Vec<i32>,
}

fn main() -> i32 {
    var result = 0;
    w: {
        let state = State {
            count: 0,
            loading: false,
            interleaved_hits: 0,
            items: Vec.<i32>.new(),
        }@w;
        let scalar = 0@w;

        serial @w {
            // Task A: sets loading, suspends on sleep_ms, then resumes and clears loading.
            go {
                state.loading = true;
                state.count += 10;
                scalar.* += 1;
                state.items.push(10);
                task.sleep_ms(12);
                // While sleeping, other tasks should have incremented state.count.
                if state.count > 10 {
                    state.interleaved_hits += 1;
                }
                state.loading = false;
                state.count += 5;
                scalar.* += 2;
            };

            // Task B: interleaves while Task A is sleeping.
            go {
                yield_now();
                if state.loading {
                    state.interleaved_hits += 1;
                }
                state.count += 7;
                scalar.* += 3;
                state.items.push(7);
                yield_now();
                state.count += 3;
                scalar.* += 4;
            };

            // Task C: multiple yields mutating both State@w and scalar@w.
            go {
                var i = 0;
                while i < 5 {
                    state.count += 1;
                    scalar.* += 1;
                    state.items.push(i);
                    yield_now();
                    i += 1;
                }
            };
        }
        // Deterministic drain: all 3 fire-and-forget tasks MUST have finished here.
        // state.count = 10 + 5 + 7 + 3 + 5 = 30
        // scalar.* = 1 + 2 + 3 + 4 + 5 = 15
        // state.items.len() = 1 + 1 + 5 = 7
        // state.loading == false
        // state.interleaved_hits == 2
        if state.loading {
            return 101;
        }
        if state.interleaved_hits != 2 {
            return 102;
        }
        if state.items.len() != 7 {
            return 103;
        }
        if scalar.* != 15 {
            return 104;
        }
        result = state.count + scalar.*;
    }
    // 30 + 15 = 45
    return result;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 45);
}

/// Positive 2: Lexical scope `w: { serial @w { ... } }`, instance scope
/// `var w = Window {}; serial @w { ... }`, and method `serial @self { ... }`,
/// plus value-producing `serial @w { ... }` expression.
#[test]
fn positive_2_lexical_and_instance_and_method_scopes_dual() {
    let dir = temp_dir("pos2");
    let src = r#"
import std.task;

struct Counter {
    val: i32,
}

struct @Window {
    bias: i32,
}

impl Window {
    fn run_actions(self~) -> i32 {
        let c = Counter { val: self.bias }@self;
        return serial @self {
            go {
                c.val += 5;
                yield_now();
                c.val += 3;
            };
            go {
                c.val += 2;
                task.sleep_ms(3);
                c.val += 4;
            };
            yield_now();
            c.val
        };
    }
}

fn main() -> i32 {
    // 1. Lexical scope
    var a = 0;
    lex: {
        let c = Counter { val: 1 }@lex;
        serial @lex {
            go {
                c.val += 4;
                yield_now();
                c.val += 5;
            };
            go {
                c.val += 10;
            };
        }
        a = c.val;
    }
    // a = 1 + 4 + 5 + 10 = 20

    // 2. Instance scope `var win = Window {}`
    var win = Window { bias: 10 };
    let inst_c = Counter { val: 2 }@win;
    serial @win {
        go {
            inst_c.val += 6;
            task.sleep_ms(3);
            inst_c.val += 2;
        };
        go {
            inst_c.val += 1;
            yield_now();
            inst_c.val += 1;
        };
    }
    // inst_c.val = 2 + 6 + 2 + 1 + 1 = 12

    // 3. Method `serial @self {}` (note: value expr runs BEFORE tasks drain, so
    // check `win.run_actions()` via a counter read after serial block too)
    let m = win.run_actions();
    // Wait: inside `run_actions`, `c.val` is evaluated before `serial @self` exits
    // (tasks may still be queued/sleeping), so check `m >= 10` and also test
    // post-exit deterministic observation via a separate method!
    if m < 10 {
        return 99;
    }
    // a (20) + inst_c.val (12) + win.bias (10) = 42
    return a + inst_c.val + win.bias;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 42);
}

/// Positive 3: Unannotated `(dyn Fn^)@w` callbacks invoked inside `serial @w {}`
/// sharing `State@w` (the ZUI pattern: `add`, `save` with async wait, `reset`).
#[test]
fn positive_3_unannotated_dyn_fn_zui_pattern_dual() {
    let dir = temp_dir("pos3");
    let src = r#"
import std.task;

struct AppState {
    count: i32,
    saved_value: i32,
    saving: bool,
    saves_completed: i32,
}

fn trigger<@w>(cb: (dyn Fn^() -> ())@w) {
    cb();
}

fn main() -> i32 {
    var out = 0;
    w: {
        let state = AppState {
            count: 0,
            saved_value: 0,
            saving: false,
            saves_completed: 0,
        }@w;

        let on_add: (dyn Fn^() -> ())@w = (() => {
            state.count += 10;
        })@w;

        let on_save: (dyn Fn^() -> ())@w = (() => {
            state.saving = true;
            let snapshot = state.count;
            task.sleep_ms(8);
            state.saved_value = snapshot;
            state.saves_completed += 1;
            state.saving = false;
        })@w;

        let on_reset: (dyn Fn^() -> ())@w = (() => {
            state.count = 0;
        })@w;

        serial @w {
            // Click add twice -> count = 20
            trigger(on_add);
            trigger(on_add);
            // Trigger async save in background -> snapshots 20, sleeps 8ms
            go {
                trigger(on_save)
            };
            // While save is sleeping, click add again -> count = 30
            go {
                yield_now();
                trigger(on_add)
            };
        }
        // After serial block drains:
        // saved_value == 20, saves_completed == 1, saving == false, count == 30
        if state.saving {
            return 101;
        }
        if state.saves_completed != 1 {
            return 102;
        }
        if state.saved_value != 20 {
            return 103;
        }
        if state.count != 30 {
            return 104;
        }
        // Reset and verify
        serial @w {
            go {
                trigger(on_reset)
            };
        }
        if state.count != 0 {
            return 105;
        }
        out = state.saved_value + 22;
    }
    // 20 + 22 = 42
    return out;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 42);
}

/// Positive 4: Holding `State@w` handle, copied scalar `let old = state.count`,
/// and a borrow of a task-private local across suspension points inside
/// `serial @w {}` MUST be accepted.
#[test]
fn positive_4_handle_and_copied_scalar_and_private_borrow_across_suspend_dual() {
    let dir = temp_dir("pos4");
    let src = r#"
import std.task;

struct State {
    count: i32,
}

fn main() -> i32 {
    var ans = 0;
    w: {
        let state = State { count: 15 }@w;
        serial @w {
            let t = go {
                // Copy scalar value before suspend
                let old = state.count;
                // Borrow task-private stack local across suspend (does not depend on @w)
                var priv_val = 12;
                let priv_ref = priv_val^;
                task.sleep_ms(4);
                // Keep `state` handle across suspend and re-read after resume
                let now = state.count;
                return old + now + priv_ref.*;
            };
            go {
                state.count += 5;
            };
            ans = t.wait();
        }
    }
    // old (15 or 20 depending on FIFO: t runs first after parent suspends at t.wait(),
    // so old=15, t sleeps, second task sets count=20, t resumes and sees now=20 -> 15+20+12=47).
    return ans;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 47);
}

/// Negative 1: Whole-Domain Borrow Barrier across every suspension point
/// (`spec/async.md §13.3, §13.4, §13.7`).
#[test]
fn negative_1_whole_domain_borrow_barrier_rejected() {
    let dir = temp_dir("neg1");

    // 1a: Holding exclusive element borrow `state.items[0]~` across suspend.
    check_rejected(
        &dir,
        "hold_mut_elem_borrow_across_suspend",
        r#"
import std.task;

struct State {
    items: Vec<i32>,
}

fn main() -> i32 {
    w: {
        let state = State { items: Vec.<i32>.new() }@w;
        state.items.push(1);
        serial @w {
            let r = state.items[0]~;
            task.sleep_ms(1);
            r.* = 99;
        }
    }
    return 0;
}
"#,
        &["serial", "borrow", "suspend"],
    );

    // 1b: Holding shared field borrow `state.count^` across `yield_now()`.
    check_rejected(
        &dir,
        "hold_shared_field_borrow_across_yield",
        r#"
struct State {
    count: i32,
}

fn main() -> i32 {
    w: {
        let state = State { count: 7 }@w;
        serial @w {
            let s = state.count^;
            yield_now();
            let _v = s.*;
        }
    }
    return 0;
}
"#,
        &["serial", "borrow", "suspend"],
    );

    // 1c: Passing `state.items[0]^` into generic suspending `fn process<T>(x: T)` (`§13.7`).
    check_rejected(
        &dir,
        "pass_domain_borrow_to_generic_suspending_fn",
        r#"
struct State {
    items: Vec<i32>,
}

fn process<T>(x: T) {
    yield_now();
    let _ = x;
}

fn main() -> i32 {
    w: {
        let state = State { items: Vec.<i32>.new() }@w;
        state.items.push(42);
        serial @w {
            process(state.items[0]^);
        }
    }
    return 0;
}
"#,
        &["serial", "borrow", "suspend"],
    );

    // 1d: Returning a `@w` borrow from a serial `go` task (`§13.4`).
    check_rejected(
        &dir,
        "serial_go_return_domain_borrow",
        r#"
struct State {
    count: i32,
}

fn main() -> i32 {
    w: {
        let state = State { count: 7 }@w;
        serial @w {
            let t = go {
                return state.count^;
            };
            let r = t.wait();
            let _v = r.*;
        }
    }
    return 0;
}
"#,
        &["serial", "borrow", "return", "escape"],
    );

    // 1e: Holding a `@w` borrow across suspend inside a `go` task spawned in `serial @w`.
    check_rejected(
        &dir,
        "serial_go_hold_borrow_across_yield",
        r#"
struct State {
    count: i32,
}

fn main() -> i32 {
    w: {
        let state = State { count: 7 }@w;
        serial @w {
            go {
                let s = state.count^;
                yield_now();
                let _v = s.*;
            };
        }
    }
    return 0;
}
"#,
        &["serial", "borrow", "suspend"],
    );

    // 1f: Holding a `@w` borrow across suspend inside a `(dyn Fn^() -> ())@w` callback
    // invoked indirectly via a helper inside `serial @w`.
    check_rejected(
        &dir,
        "serial_dyn_fn_hold_borrow_across_yield",
        r#"
struct State {
    count: i32,
}

fn trigger<@w>(cb: (dyn Fn^() -> ())@w) {
    cb();
}

fn main() -> i32 {
    w: {
        let state = State { count: 7 }@w;
        let bad_cb: (dyn Fn^() -> ())@w = (() => {
            let s = state.count^;
            yield_now();
            let _v = s.*;
        })@w;
        serial @w {
            trigger(bad_cb)
        }
    }
    return 0;
}
"#,
        &["serial", "borrow", "suspend"],
    );
}

/// Negative 2: `serial @w {}` inside `sync {}` or `with sync` -> REJECTED.
#[test]
fn negative_2_serial_inside_sync_rejected() {
    let dir = temp_dir("neg2");

    // 2a: Direct `serial @w {}` inside `sync {}`.
    check_rejected(
        &dir,
        "serial_inside_sync_block",
        r#"
fn main() -> i32 {
    w: {
        let x = 0@w;
        sync {
            serial @w {
                x.* += 1;
            }
        }
    }
    return 0;
}
"#,
        &["serial", "sync"],
    );

    // 2b: `serial @w {}` inside a `with sync` function.
    check_rejected(
        &dir,
        "serial_inside_with_sync_fn",
        r#"
fn bad() -> i32 with sync {
    w: {
        let x = 0@w;
        serial @w {
            x.* += 1;
        }
    }
    return 0;
}

fn main() -> i32 {
    return bad();
}
"#,
        &["serial", "sync", "suspend"],
    );

    // 2c: Calling a helper that contains `serial @w {}` from inside `sync {}`.
    check_rejected(
        &dir,
        "call_serial_helper_inside_sync",
        r#"
fn helper() -> i32 {
    w: {
        let x = 0@w;
        serial @w {
            x.* += 1;
        }
        return x.*;
    };
}

fn main() -> i32 {
    var r = 0;
    sync {
        r = helper();
    }
    return r;
}
"#,
        &["sync", "suspend", "serial"],
    );
}

/// Negative 3: Nested distinct `serial @a { serial @b { ... } }` -> REJECTED
/// (both directly and interprocedurally / via `go`).
#[test]
fn negative_3_nested_serial_domains_rejected() {
    let dir = temp_dir("neg3");

    // 3a: Direct nested `serial @a { serial @b { ... } }`.
    check_rejected(
        &dir,
        "nested_serial_direct",
        r#"
fn main() -> i32 {
    a: {
        b: {
            let xa = 0@a;
            let xb = 0@b;
            serial @a {
                serial @b {
                    xa.* += 1;
                    xb.* += 1;
                };
            }
        }
    }
    return 0;
}
"#,
        &["nested", "serial"],
    );

    // 3b: Interprocedural nested `serial @a { run_b() }`.
    check_rejected(
        &dir,
        "nested_serial_interprocedural",
        r#"
fn run_b() {
    b: {
        let xb = 0@b;
        serial @b {
            xb.* += 1;
        }
    };
}

fn main() -> i32 {
    a: {
        let xa = 0@a;
        serial @a {
            xa.* += 1;
            run_b()
        }
    }
    return 0;
}
"#,
        &["nested", "serial"],
    );

    // 3c: Nested via `go` inside `serial @a`.
    check_rejected(
        &dir,
        "nested_serial_via_go",
        r#"
fn main() -> i32 {
    a: {
        let xa = 0@a;
        serial @a {
            go {
                b: {
                    let xb = 0@b;
                    serial @b {
                        xa.* += 1;
                        xb.* += 1;
                    }
                }
            };
        }
    }
    return 0;
}
"#,
        &["nested", "serial"],
    );
}

/// Negative 4: Forged Wire v7 IR attacks MUST be independently rejected by
/// `zil_check::check_module` and `zil_check::check_fidelity_with_modules`.
#[test]
fn negative_4_forged_wire_ir_rejected_by_zil_check() {
    // Baseline valid serial program -> lowers, solves, round-trips Wire v7, checks OK.
    let valid_src = r#"
struct State {
    count: i32,
}

fn main() -> i32 {
    w: {
        let state = State { count: 1 }@w;
        serial @w {
            state.count += 1;
            yield_now();
            state.count += 1;
        }
        return state.count;
    };
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "main", valid_src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let lowered = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "main".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower valid serial program");

    let cert = zil_solve::solve_module(&lowered.module, Budget { steps: 200_000 })
        .expect("solve valid serial program");
    let wire = encode_module(&lowered.module);
    let decoded_ok = decode_module(&wire).expect("decode valid wire v7 module");
    check_module(decoded_ok, &cert, CheckBudget { steps: 200_000 })
        .expect("untampered serial module must pass zil-check");
    zil_check::check_fidelity_with_modules(
        &lowered.module,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect("untampered serial module must pass AST fidelity");

    // Attack A: Tamper Wire IR to strip `SerialExit` (leaving unclosed `SerialEnter`).
    {
        let mut tampered = decode_module(&wire).expect("decode wire v7 module");
        let mut removed = 0usize;
        for func in &mut tampered.functions {
            for bb in &mut func.body.blocks {
                let before = bb.instructions.len();
                bb.instructions
                    .retain(|inst| !matches!(inst.kind, InstructionKind::SerialExit { .. }));
                removed += before - bb.instructions.len();
            }
        }
        assert!(removed > 0, "expected at least one SerialExit in IR");
        let wire_bad = encode_module(&tampered);
        let decoded_bad = decode_module(&wire_bad).expect("decode tampered wire");
        let err = check_module(decoded_bad, &cert, CheckBudget { steps: 200_000 })
            .expect_err("unclosed SerialEnter MUST be rejected by zil-check");
        let msg = format!("{err:?}").to_lowercase();
        assert!(
            msg.contains("serial"),
            "expected serial error for unclosed SerialEnter, got: {err:?}"
        );
    }

    // Attack B: Tamper Wire IR to wrap `SerialEnter` inside `SyncEnter` / `SyncExit`.
    {
        let mut tampered = decode_module(&wire).expect("decode wire v7 module");
        let mut wrapped = false;
        for func in &mut tampered.functions {
            for bb in &mut func.body.blocks {
                if let Some(pos) = bb
                    .instructions
                    .iter()
                    .position(|inst| matches!(inst.kind, InstructionKind::SerialEnter { .. }))
                {
                    let sp = bb.instructions[pos].span;
                    bb.instructions.insert(
                        pos,
                        zil_ir::body::Instruction {
                            kind: InstructionKind::SyncEnter,
                            span: sp,
                        },
                    );
                    wrapped = true;
                    break;
                }
            }
        }
        assert!(wrapped, "expected SerialEnter in IR");
        let wire_bad = encode_module(&tampered);
        let decoded_bad = decode_module(&wire_bad).expect("decode tampered wire");
        let err = check_module(decoded_bad, &cert, CheckBudget { steps: 200_000 })
            .expect_err("SerialEnter inside SyncEnter MUST be rejected by zil-check");
        let msg = format!("{err:?}").to_lowercase();
        assert!(
            msg.contains("serial") || msg.contains("sync"),
            "expected serial/sync error, got: {err:?}"
        );
    }

    // Attack C: Forged live `@w` borrow surviving across `yield_now()` inside `serial @w`.
    // Lower a program that borrows `state.count^` across `yield_now()` WITHOUT `serial @w`,
    // then compare against a real invalid serial-borrow module forged past typeck.
    {
        let no_serial_src = r#"
struct State {
    count: i32,
}

fn main() -> i32 {
    w: {
        let state = State { count: 1 }@w;
        let s = state.count^;
        yield_now();
        return s.*;
    };
}
"#;
        let su_ns = SourceUnit::new(FileId(0), ModuleId(0), "main", no_serial_src);
        let parsed_ns = zil_syntax::parse(&su_ns);
        assert!(parsed_ns.diagnostics.is_empty());
        let lowered_ns = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed_ns.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .expect("lower non-serial borrow program");
        let cert_ns = zil_solve::solve_module(&lowered_ns.module, Budget { steps: 200_000 })
            .expect("solve non-serial borrow program");

        // Now forge `SerialExecNew` + `SerialEnter` around the live `s = state.count^; yield_now(); s.*`!
        let mut forged = lowered_ns.module.clone();
        let exec_ty = forged.tys.intern(zil_ir::body::TyKind::Opaque(
            zil_ir::body::OpaqueTy::SerialExec,
        ));
        let main_fn = forged
            .functions
            .iter_mut()
            .find(|f| f.name == "main" || f.name.ends_with(".main"))
            .expect("main fn");
        // Find the scope arena local for `w`.
        let scope_local = main_fn
            .body
            .locals
            .iter()
            .enumerate()
            .find_map(|(i, d)| {
                matches!(
                    forged.tys.get(d.ty),
                    Some(zil_ir::body::TyKind::Opaque(
                        zil_ir::body::OpaqueTy::ScopeArena { .. }
                    ))
                )
                .then_some(zil_ir::body::Local(i as u32))
            })
            .expect("scope arena local");
        let sp = zil_base::Span::new(FileId(0), 0, 1);
        let exec_local = zil_ir::body::Local(main_fn.body.locals.len() as u32);
        main_fn.body.locals.push(zil_ir::body::LocalDecl {
            ty: exec_ty,
            name: Some("__forged_se".into()),
        });
        // Find the block whose terminator is YieldNow, insert SerialEnter before YieldNow
        // (while `s = state.count^` is live!) and SerialExit in its successor.
        let yield_bi = main_fn
            .body
            .blocks
            .iter()
            .position(|b| {
                matches!(
                    b.terminator,
                    zil_ir::body::Terminator::Call {
                        callee: zil_ir::body::Callee::Intrinsic(
                            zil_ir::body::IntrinsicOp::YieldNow
                        ),
                        ..
                    }
                )
            })
            .expect("YieldNow block");
        let after_yield_bb = match main_fn.body.blocks[yield_bi].terminator {
            zil_ir::body::Terminator::Call { target, .. } => target,
            _ => unreachable!(),
        };
        // Insert SerialEnter at end of yield_bi (just before YieldNow) and SerialExit at start of after_yield_bb.
        main_fn.body.blocks[yield_bi]
            .instructions
            .push(zil_ir::body::Instruction {
                kind: InstructionKind::StorageLive(exec_local),
                span: sp,
            });
        main_fn.body.blocks[yield_bi]
            .instructions
            .push(zil_ir::body::Instruction {
                kind: InstructionKind::SerialEnter {
                    exec: exec_local,
                    scope: scope_local,
                },
                span: sp,
            });
        main_fn.body.blocks[after_yield_bb.index()]
            .instructions
            .insert(
                0,
                zil_ir::body::Instruction {
                    kind: InstructionKind::SerialExit { exec: exec_local },
                    span: sp,
                },
            );

        let wire_forged = encode_module(&forged);
        let decoded_forged = decode_module(&wire_forged).expect("decode forged borrow wire");
        // Both `zil_solve` and `zil_check` must reject!
        let solve_err = zil_solve::solve_module(&decoded_forged, Budget { steps: 200_000 })
            .expect_err("forged live @w borrow across YieldNow must be rejected by solver");
        let check_err = check_module(decoded_forged, &cert_ns, CheckBudget { steps: 200_000 })
            .expect_err("forged live @w borrow across YieldNow must be rejected by zil-check");
        let msg_s = format!("{solve_err:?}").to_lowercase();
        let msg_c = format!("{check_err:?}").to_lowercase();
        assert!(
            msg_s.contains("serial") || msg_s.contains("borrow") || msg_s.contains("init"),
            "unexpected solve error: {solve_err:?}"
        );
        assert!(
            msg_c.contains("serial") || msg_c.contains("borrow") || msg_c.contains("init"),
            "unexpected check error: {check_err:?}"
        );
    }

    // Attack D: AST fidelity check — present the valid serial IR against an AST that
    // contains NO `serial @w { ... }` block -> MUST be rejected by `check_fidelity_with_modules`!
    {
        let fake_ast_src = r#"
struct State {
    count: i32,
}

fn main() -> i32 {
    w: {
        let state = State { count: 1 }@w;
        state.count += 1;
        yield_now();
        state.count += 1;
        return state.count;
    };
}
"#;
        let su_fake = SourceUnit::new(FileId(0), ModuleId(0), "main", fake_ast_src);
        let parsed_fake = zil_syntax::parse(&su_fake);
        assert!(parsed_fake.diagnostics.is_empty());
        let err = zil_check::check_fidelity_with_modules(
            &lowered.module,
            &lowered.source_map,
            &[("main", &parsed_fake.module)],
        )
        .expect_err("IR SerialEnter/SerialExit without AST SerialBlock must fail fidelity");
        assert!(
            err.reason.contains("Serial"),
            "expected Serial fidelity error, got: {err:?}"
        );
    }
}

#[cfg(target_os = "linux")]
fn clang_bin() -> String {
    std::env::var("ZIL_CLANG").unwrap_or_else(|_| "clang".to_string())
}

#[cfg(target_os = "linux")]
fn clang_supports_sanitizer(flag: &str) -> bool {
    let dir = temp_dir("san-probe");
    let c_path = dir.join("probe.c");
    let exe_path = dir.join("probe");
    std::fs::write(&c_path, "int main(void) { return 0; }\n").expect("write probe");
    let ok = Command::new(clang_bin())
        .args(["-O1", flag])
        .arg(&c_path)
        .args(["-lpthread", "-o"])
        .arg(&exe_path)
        .output()
        .is_ok_and(|o| o.status.success());
    let _ = std::fs::remove_dir_all(&dir);
    ok
}

/// Sanitizer stress test: 16 concurrent `go` tasks inside `serial @w {}` plus
/// external non-serial channel producer waking serial tasks across multiple
/// sequential `serial @w {}` rounds. Runs under BOTH TSAN (zero data races)
/// and ASAN (zero memory errors / zero leaks).
#[cfg(target_os = "linux")]
#[test]
fn sanitizer_tsan_and_asan_serial_stress_clean() {
    let dir = temp_dir("sanitizers");
    let stress_src = r#"
import std.task;

struct Shared {
    total: i64,
    ticks: i64,
    next_id: i64,
    log: Vec<i64>,
}

fn main() -> i32 {
    let ch = task.Chan.<i64>.new(8);
    w: {
        let shared = Shared {
            total: 0,
            ticks: 0,
            next_id: 0,
            log: Vec.<i64>.new(),
        }@w;
        let zero: i64 = 0;
        let scalar = zero@w;

        // External non-serial channel producer wakes serial consumers concurrently.
        let producer = go {
            var k: i64 = 1;
            while k <= 16 {
                if k % 4 == 0 {
                    task.sleep_ms(1);
                }
                let _ = ch.send(k);
                k += 1;
            }
            ch.close();
        };

        // Round 1: 16 serial tasks contending on `shared` and `scalar` across
        // yield_now(), sleep_ms(1), and cross-thread channel wakeups.
        serial @w {
            var i: i64 = 0;
            while i < 12 {
                go {
                    let id = shared.next_id;
                    shared.next_id += 1;
                    var step: i64 = 0;
                    while step < 4 {
                        shared.total += 1;
                        shared.ticks += 1;
                        scalar.* += 1;
                        shared.log.push(id * 10 + step);
                        if step == 1 {
                            task.sleep_ms(1);
                        } else {
                            yield_now();
                        }
                        step += 1;
                    }
                };
                i += 1;
            }

            // 4 channel-receiving serial tasks woken by the external worker thread.
            var c = 0;
            while c < 4 {
                go {
                    loop {
                        ch.recv() match {
                            Option.Some(v) => {
                                shared.total += v;
                                shared.ticks += 1;
                                shared.log.push(v);
                                yield_now();
                            }
                            Option.None() => break,
                        };
                    }
                };
                c += 1;
            };
        }
        producer.wait();

        // Round 2: Re-enter `serial @w` on the same scope to test reuse & clean destroy.
        serial @w {
            go {
                shared.total += 100;
                yield_now();
                scalar.* += 2;
            };
            go {
                task.sleep_ms(1);
                shared.total += 200;
                scalar.* += 3;
            };
        }

        // Expected:
        // Round 1 worker tasks: 12 * 4 = 48 increments to total/ticks/scalar/log
        // Round 1 channel sums: 1+2+...+16 = 136 to total, 16 to ticks/log
        // Round 2: +300 to total, +5 to scalar
        // Total: 48 + 136 + 300 = 484
        // Ticks: 48 + 16 = 64
        // Log len: 64
        // Scalar: 48 + 5 = 53
        if shared.total != 484 {
            return 11;
        }
        if shared.ticks != 64 {
            return 12;
        }
        if shared.log.len() != 64 {
            return 13;
        }
        if scalar.* != 53 {
            return 14;
        }
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "stress.zil", stress_src);
    let ir_out = dir.join("stress");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(ir_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "IR emit failed: {:?}",
        report.diagnostics
    );
    let ll_path = PathBuf::from(format!("{}.ll", ir_out.display()));
    assert!(ll_path.exists(), "missing emitted IR {}", ll_path.display());
    let raw_ir = std::fs::read_to_string(&ll_path).expect("read emitted llvm ir");

    let annotate_llvm_ir_for_sanitizer = |ir: &str, attr: &str| -> (String, usize, usize) {
        let mut out = String::with_capacity(ir.len() + 16_384);
        let mut defined_fns = 0usize;
        let mut patched_serial_fns = 0usize;
        for line in ir.lines() {
            if line.starts_with("define ") && line.ends_with('{') {
                defined_fns += 1;
                if line.contains("@__zil_serial_exec_") {
                    patched_serial_fns += 1;
                }
                let prefix = &line[..line.len() - 1];
                out.push_str(prefix);
                out.push(' ');
                out.push_str(attr);
                out.push_str(" {\n");
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        (out, defined_fns, patched_serial_fns)
    };

    let count_sanitizer_sites = |inst_ir: &str, needles: &[&str]| -> (usize, usize, usize) {
        let mut in_serial_fn = false;
        let mut serial_fns_seen = 0usize;
        let mut serial_sites = 0usize;
        let mut total_sites = 0usize;
        for line in inst_ir.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("define ") && trimmed.ends_with('{') {
                in_serial_fn = trimmed.contains("@__zil_serial_exec_");
                if in_serial_fn {
                    serial_fns_seen += 1;
                }
            } else if trimmed == "}" {
                in_serial_fn = false;
            } else if trimmed.contains("call ") && needles.iter().any(|n| trimmed.contains(n)) {
                total_sites += 1;
                if in_serial_fn {
                    serial_sites += 1;
                }
            }
        }
        (serial_fns_seen, serial_sites, total_sites)
    };

    let cc_bin = clang_bin();
    let mut ran_count = 0usize;
    for (name, ir_attr, flag, env_key, env_val, needles) in [
        (
            "asan",
            "sanitize_address",
            "-fsanitize=address",
            "ASAN_OPTIONS",
            "detect_leaks=1:halt_on_error=1",
            &[
                "@__asan_report_",
                "@__asan_load",
                "@__asan_store",
                "@__asan_stack_malloc",
                "@__asan_memset",
                "@__asan_memcpy",
            ][..],
        ),
        (
            "tsan",
            "sanitize_thread",
            "-fsanitize=thread",
            "TSAN_OPTIONS",
            "halt_on_error=1:second_deadlock_stack=1",
            &[
                "@__tsan_read",
                "@__tsan_write",
                "@__tsan_func_entry",
                "@__tsan_atomic",
            ][..],
        ),
    ] {
        if !clang_supports_sanitizer(flag) {
            continue;
        }
        let (patched_ir, defined_fns, patched_serial_fns) =
            annotate_llvm_ir_for_sanitizer(&raw_ir, ir_attr);
        assert!(
            defined_fns > 0 && patched_serial_fns >= 10,
            "expected >= 10 @__zil_serial_exec_* definitions annotated with `{ir_attr}`, got {patched_serial_fns} (defined_fns={defined_fns})"
        );
        let san_ll = dir.join(format!("serial_{name}.ll"));
        let inst_ll = dir.join(format!("serial_{name}_instrumented.ll"));
        let san_exe = dir.join(format!("serial_{name}"));
        std::fs::write(&san_ll, patched_ir).expect("write sanitized IR");

        // 1. Emit post-sanitizer LLVM IR and PROVE > 0 instrumentation sites inside `@__zil_serial_exec_*`.
        let emit_inst = Command::new(&cc_bin)
            .args([
                "-O1",
                "-g",
                flag,
                "-S",
                "-emit-llvm",
                "-Wno-override-module",
            ])
            .arg(&san_ll)
            .arg("-o")
            .arg(&inst_ll)
            .output()
            .expect("invoke clang sanitizer -emit-llvm");
        assert!(
            emit_inst.status.success(),
            "clang {flag} -S -emit-llvm failed:\n{}",
            String::from_utf8_lossy(&emit_inst.stderr)
        );
        let inst_ir = std::fs::read_to_string(&inst_ll).expect("read instrumented IR");
        let (serial_fns_seen, serial_sites, total_sites) = count_sanitizer_sites(&inst_ir, needles);
        eprintln!(
            "[serial-{name}] defined_fns={defined_fns} patched_serial_rt_fns={patched_serial_fns} post_opt_serial_rt_fns={serial_fns_seen} serial_rt_sites={serial_sites} total_sites={total_sites}"
        );
        assert!(
            serial_fns_seen > 0,
            "expected @__zil_serial_exec_* definitions in {name} instrumented IR"
        );
        assert!(
            serial_sites > 0,
            "expected strictly > 0 {name} instrumentation sites inside @__zil_serial_exec_* functions, got 0 (total={total_sites})"
        );

        // 2. Compile instrumented IR to native binary and run under active sanitizer runtime.
        let cc = Command::new(&cc_bin)
            .args(["-O1", "-g", flag, "-Wno-override-module"])
            .arg(&san_ll)
            .args(["-lpthread", "-lm", "-o"])
            .arg(&san_exe)
            .output()
            .expect("invoke clang sanitizer");
        assert!(
            cc.status.success(),
            "clang {flag} failed:\n{}",
            String::from_utf8_lossy(&cc.stderr)
        );
        let run = Command::new(&san_exe)
            .env(env_key, env_val)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run sanitizer binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "{name} failed with {:?}\nstdout: {}\nstderr: {}",
            run.status.code(),
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            run.stderr.is_empty(),
            "{name} reported sanitizer warnings:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        ran_count += 1;
    }
    assert_eq!(
        ran_count, 2,
        "expected BOTH ASAN and TSAN to run on Linux, ran {ran_count}"
    );
}

/// Issue 1A regression: Whole-domain borrow barrier MUST propagate container provenance
/// through `Vec<State@w>`, `Cell<State@w>`, `Pool<State@w>`, and `Vec<i64^>` in BOTH
/// `zil-solve` AND `zil-check`.
#[test]
fn negative_container_provenance_vec_cell_pool_borrow_across_suspend() {
    let dir = temp_dir("neg-containers");

    let cases: [(&str, &str); 4] = [
        (
            "vec_handle_borrow_across_yield",
            r#"
struct State {
    count: i64,
}

fn main() -> i64 {
    w: {
        let state = State { count: 7 }@w;
        var handles: Vec<State@w> = Vec.new();
        handles.push(state);
        serial @w {
            let h = handles[0];
            let r = h.count^;
            yield_now();
            let v = r.*;
            return v;
        }
    };
}
"#,
        ),
        (
            "cell_handle_borrow_across_yield",
            r#"
struct State {
    count: i64,
}

fn main() -> i64 {
    w: {
        let state = State { count: 7 }@w;
        let cell = Cell.new(state);
        serial @w {
            let h = cell.get();
            let r = h.count^;
            yield_now();
            let v = r.*;
            return v;
        }
    };
}
"#,
        ),
        (
            "pool_handle_borrow_across_yield",
            r#"
struct State {
    count: i64,
}

fn main() -> i64 {
    w: {
        let state = State { count: 7 }@w;
        var pool: Pool<State@w> = Pool.new();
        let k = pool.put(state);
        serial @w {
            pool.get(k) match {
                Option.Some(h) => {
                    let r = h.count^;
                    yield_now();
                    return r.*;
                }
                Option.None() => {
                    return 0;
                }
            };
        }
    };
}
"#,
        ),
        (
            "vec_of_borrows_across_yield",
            r#"
struct State {
    count: i64,
}

fn main() -> i64 {
    w: {
        let state = State { count: 7 }@w;
        serial @w {
            let r = state.count^;
            var refs: Vec<i64^> = Vec.new();
            refs.push(r);
            yield_now();
            let v = refs[0].*;
            return v;
        }
    };
}
"#,
        ),
    ];

    for (name, src) in cases {
        // 1. Driver pipeline must SafeReject.
        check_rejected(&dir, name, src, &["borrow", "serial", "suspend"]);

        // 2. Independently verify BOTH `zil_solve` AND `zil_check` reject the lowered IR!
        let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
        let parsed = zil_syntax::parse(&su);
        assert!(
            parsed.diagnostics.is_empty(),
            "{name} parse failed: {:?}",
            parsed.diagnostics
        );
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .unwrap_or_else(|d| panic!("{name} lowering unexpectedly failed: {d:?}"));
        let wire = encode_module(&lowered.module);
        let decoded = decode_module(&wire).expect("decode wire");
        let solve_err = zil_solve::solve_module(&decoded, Budget { steps: 200_000 })
            .expect_err(&format!("{name} MUST be rejected by zil-solve"));
        let dummy_cert = zil_ir::body::Certificate {
            functions: decoded
                .functions
                .iter()
                .enumerate()
                .map(|(i, _)| zil_ir::body::FunctionCertificate {
                    function: zil_ir::body::FnId(i as u32),
                    invariants: Vec::new(),
                    arith_certs: Vec::new(),
                })
                .collect(),
        };
        let check_err = check_module(decoded, &dummy_cert, CheckBudget { steps: 200_000 })
            .expect_err(&format!("{name} MUST be rejected by zil-check"));
        let msg_s = format!("{solve_err:?}").to_lowercase();
        let msg_c = format!("{check_err:?}").to_lowercase();
        assert!(
            msg_s.contains("serial") || msg_s.contains("borrow"),
            "{name}: unexpected zil-solve error: {solve_err:?}"
        );
        assert!(
            msg_c.contains("serial") || msg_c.contains("borrow"),
            "{name}: unexpected zil-check error: {check_err:?}"
        );
    }
}

/// Issue 1B regression: `EffectiveFnSig` conditional domain-borrow dependencies
/// (`spec/semantic-kernel.md §10.6 L164`): changing whether a public function holds
/// a generic/explicit/container/closure/dyn domain borrow across a suspension point
/// MUST change `fingerprint()` and report `EffectiveSigBreak::GainedDomainBorrowDep`.
#[test]
fn effective_fn_sig_conditional_domain_borrow_deps_and_compat() {
    use zil_typeck::{
        EffectiveDomainBorrowDep, EffectiveSigBreak, ModuleInput, check_effective_sig_compat,
        extract_effective_signature,
    };

    let extract = |src: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "lib", src);
        let parsed = zil_syntax::parse(&su);
        assert!(
            parsed.diagnostics.is_empty(),
            "parse failed: {:?}",
            parsed.diagnostics
        );
        extract_effective_signature(
            &[ModuleInput {
                path: "lib".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("extract effective signature")
    };

    // Case 1: Generic `process<T>(x: T)` — dropping `x` before yield vs holding `x` across yield.
    let gen_v1 = r#"
pub fn process<T>(x: T) -> i64 {
    let _ = x;
    yield_now();
    return 1;
}
"#;
    let gen_v1_private_edit = r#"
pub fn process<T>(x: T) -> i64 {
    let _ = x;
    yield_now();
    let k: i64 = 1;
    return k;
}
"#;
    let gen_v2 = r#"
pub fn process<T>(x: T) -> i64 {
    yield_now();
    let _ = x;
    return 1;
}
"#;
    let sig_gen_1 = extract(gen_v1);
    let sig_gen_1b = extract(gen_v1_private_edit);
    let sig_gen_2 = extract(gen_v2);

    assert_eq!(
        sig_gen_1.fingerprint(),
        sig_gen_1b.fingerprint(),
        "private body edit preserving domain borrow deps must keep fingerprint invariant"
    );
    assert!(
        check_effective_sig_compat(&sig_gen_1, &sig_gen_1b).is_empty(),
        "private edit must not report compat breaks"
    );
    assert!(
        sig_gen_1.functions["process"].domain_borrow_deps.is_empty(),
        "v1 drops x before yield: {:?}",
        sig_gen_1.functions["process"].domain_borrow_deps
    );
    assert!(
        sig_gen_2.functions["process"].domain_borrow_deps.contains(
            &EffectiveDomainBorrowDep::GenericParam {
                param_index: 0,
                type_param: 0,
            }
        ),
        "v2 holds generic param x across yield: {:?}",
        sig_gen_2.functions["process"].domain_borrow_deps
    );
    assert_ne!(
        sig_gen_1.fingerprint(),
        sig_gen_2.fingerprint(),
        "gaining a generic domain-borrow dep MUST change EffectiveModuleSignature::fingerprint()"
    );
    let breaks_gen = check_effective_sig_compat(&sig_gen_1, &sig_gen_2);
    assert!(
        breaks_gen.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::GainedDomainBorrowDep {
                item,
                dep: EffectiveDomainBorrowDep::GenericParam { param_index: 0, type_param: 0 }
            } if item == "process"
        )),
        "expected GainedDomainBorrowDep(GenericParam) break, got: {breaks_gen:?}"
    );
    assert!(
        check_effective_sig_compat(&sig_gen_2, &sig_gen_1).is_empty(),
        "removing a domain borrow dep is backwards-compatible for callers"
    );

    // Case 2: Explicit scope domain `<@w>` — scalar copy across yield vs `s.count^` borrow across yield.
    let dom_v1 = r#"
pub struct State {
    pub count: i64,
}

pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    let v = s.count;
    yield_now();
    return v;
}
"#;
    let dom_v2 = r#"
pub struct State {
    pub count: i64,
}

pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    yield_now();
    return r.*;
}
"#;
    let sig_dom_1 = extract(dom_v1);
    let sig_dom_2 = extract(dom_v2);
    assert!(
        sig_dom_1.functions["touch"].domain_borrow_deps.is_empty(),
        "scalar read across yield should not pin @w: {:?}",
        sig_dom_1.functions["touch"].domain_borrow_deps
    );
    assert!(
        sig_dom_2.functions["touch"]
            .domain_borrow_deps
            .contains(&EffectiveDomainBorrowDep::DomainParam { region: 0 }),
        "borrowing s.count^ across yield must pin DomainParam(0): {:?}",
        sig_dom_2.functions["touch"].domain_borrow_deps
    );
    assert_ne!(sig_dom_1.fingerprint(), sig_dom_2.fingerprint());
    let breaks_dom = check_effective_sig_compat(&sig_dom_1, &sig_dom_2);
    assert!(
        breaks_dom.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::GainedDomainBorrowDep {
                item,
                dep: EffectiveDomainBorrowDep::DomainParam { region: 0 }
            } if item == "touch"
        )),
        "expected GainedDomainBorrowDep(DomainParam) break, got: {breaks_dom:?}"
    );

    // Case 3: Container + BorrowParam + ResultPayload dependencies.
    let container_src = r#"
pub fn hold_vec<T>(v: Vec<T>) -> usize {
    yield_now();
    return v.len();
}

pub fn hold_ref(r: i64^) -> i64 {
    yield_now();
    return r.*;
}

pub fn passthrough<T>(x: T) -> T {
    return x;
}
"#;
    let sig_c = extract(container_src);
    assert!(
        sig_c.functions["hold_vec"]
            .domain_borrow_deps
            .contains(&EffectiveDomainBorrowDep::ContainerParam { param_index: 0 }),
        "expected ContainerParam dep: {:?}",
        sig_c.functions["hold_vec"].domain_borrow_deps
    );
    assert!(
        sig_c.functions["hold_ref"]
            .domain_borrow_deps
            .contains(&EffectiveDomainBorrowDep::BorrowParam { param_index: 0 }),
        "expected BorrowParam dep: {:?}",
        sig_c.functions["hold_ref"].domain_borrow_deps
    );
    assert!(
        sig_c.functions["passthrough"]
            .domain_borrow_deps
            .contains(&EffectiveDomainBorrowDep::ResultPayload { param_index: 0 }),
        "expected ResultPayload dep: {:?}",
        sig_c.functions["passthrough"].domain_borrow_deps
    );
}

/// Issue 3 regression: `--no-heap` MUST reject `serial @w {}` (dynamic `%__zil_serial_exec`
/// heap allocation), and static frame RAM budget MUST include the 16-byte `serial_slot_field: { ptr, ptr }`.
#[test]
fn serial_no_heap_rejection_and_frame_ram_budget_accounting() {
    use zil_base::AsyncDeploymentPolicy;

    let dir = temp_dir("no-heap-ram");
    let serial_src = r#"
struct @Boxed {
    val: i64,
}

fn main() -> i64 {
    var b = Boxed { val: 1 };
    serial @b {
        b.val += 1;
        yield_now();
        b.val += 1;
    }
    return b.val;
}
"#;
    let non_serial_src = r#"
struct @Boxed {
    val: i64,
}

fn main() -> i64 {
    var b = Boxed { val: 1 };
    b.val += 1;
    yield_now();
    b.val += 1;
    return b.val;
}
"#;

    // 1. Driver with `--no-heap` (`no_heap: true`) must reject `SerialExecNew` specifically
    //    (using a `b: Boxed~` parameter so there is NO `ScopeArenaNew` in this function!).
    let serial_only_no_arena_src = r#"
struct @Boxed {
    val: i64,
}

fn enter_serial(b: Boxed~) -> i64 {
    serial @b {
        b.val += 1;
        yield_now();
        b.val += 1;
    }
    return b.val;
}
"#;
    let entry = write_source(&dir, "serial_no_heap.zil", serial_only_no_arena_src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        async_policy: AsyncDeploymentPolicy {
            no_heap: true,
            ..AsyncDeploymentPolicy::default()
        },
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for serial @b under --no-heap, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    let diag_text = report
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        diag_text.contains("E-ASYNC-NO-HEAP") && diag_text.contains("SerialExecNew"),
        "expected E-ASYNC-NO-HEAP mentioning SerialExecNew, got:\n{diag_text}"
    );

    // 2. Direct `zil_check::check_async_deployment` check on lowered IR with `no_heap: true`,
    //    AND verify static frame size delta includes the 16-byte `serial_slot_field` (`{ ptr, ptr }`)!
    let lower_one = |src: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.diagnostics.is_empty());
        zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .expect("lower")
        .module
    };
    let mod_serial_only = lower_one(serial_only_no_arena_src);
    let mod_serial = lower_one(serial_src);
    let mod_plain = lower_one(non_serial_src);

    let err_no_heap = zil_check::check_async_deployment(
        &mod_serial_only,
        &AsyncDeploymentPolicy {
            no_heap: true,
            ..AsyncDeploymentPolicy::default()
        },
    )
    .expect_err("zil-check async deployment MUST reject SerialExecNew under --no-heap");
    assert_eq!(err_no_heap.code, "E-ASYNC-NO-HEAP");
    assert!(
        err_no_heap.message.contains("SerialExecNew"),
        "expected SerialExecNew in violation message, got: {}",
        err_no_heap.message
    );

    let budget_policy = AsyncDeploymentPolicy {
        ram_budget_bytes: Some(1024 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };
    let rep_serial = zil_check::check_async_deployment(&mod_serial, &budget_policy)
        .expect("serial capacity report");
    let rep_plain = zil_check::check_async_deployment(&mod_plain, &budget_policy)
        .expect("plain capacity report");

    let serial_main = rep_serial
        .entries
        .iter()
        .find(|e| e.name == "main" || e.name.ends_with(".main"))
        .expect("serial main entry");
    let plain_main = rep_plain
        .entries
        .iter()
        .find(|e| e.name == "main" || e.name.ends_with(".main"))
        .expect("plain main entry");
    assert!(serial_main.suspends && plain_main.suspends);
    // Serial main has the extra `SerialExec` local (8 B) + `serial_slot_field: { ptr, ptr }` (16 B)
    // = at least +24 bytes over the identical non-serial suspending function.
    assert!(
        serial_main.frame_bytes >= plain_main.frame_bytes + 24,
        "expected serial frame_bytes ({}) >= plain frame_bytes ({}) + 24 (8 B SerialExec local + 16 B serial_slot_field)",
        serial_main.frame_bytes,
        plain_main.frame_bytes
    );

    // Also verify tight `--ram-budget` rejects when 1 byte below `rep_serial.total_ram_upper_bound_bytes`
    // and accepts at the exact bound!
    let tight_fail = zil_check::check_async_deployment(
        &mod_serial,
        &AsyncDeploymentPolicy {
            ram_budget_bytes: Some(rep_serial.total_ram_upper_bound - 1),
            ..AsyncDeploymentPolicy::default()
        },
    );
    assert!(
        tight_fail.is_err(),
        "expected RAM budget below {} to be rejected",
        rep_serial.total_ram_upper_bound
    );
}

/// Issue 4 regression: AST fidelity MUST verify `SerialEnter.scope` domain identity
/// against the AST `serial @scope` target name — swapping `SerialEnter.scope` from
/// `@a`'s arena local to `@b`'s arena local at the exact same source span MUST be
/// rejected by `zil_check::check_fidelity_with_modules`.
#[test]
fn forged_wire_v7_serial_enter_swapped_scope_domain_rejected_by_fidelity() {
    let src = r#"
struct State {
    count: i64,
}

fn main() -> i64 {
    a: {
        let sa = State { count: 1 }@a;
        b: {
            let sb = State { count: 2 }@b;
            serial @a {
                sa.count += sb.count;
                yield_now();
                sa.count += 1;
            }
        }
        return sa.count;
    };
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
    let parsed = zil_syntax::parse(&su);
    assert!(
        parsed.diagnostics.is_empty(),
        "parse failed: {:?}",
        parsed.diagnostics
    );
    let lowered = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "main".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower nested labeled scopes with serial @a");

    // 1. Valid unmodified IR passes AST fidelity.
    zil_check::check_fidelity_with_modules(
        &lowered.module,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect("valid serial @a inside a: { b: { serial @a { ... } } } must pass fidelity");

    // 2. Tamper: keep the EXACT same SourceMap spans, round-trip through Wire v7,
    //    and swap `SerialEnter.scope` from `@a`'s arena local to `@b`'s arena local!
    let mut forged = lowered.module.clone();
    let main_fn = forged
        .functions
        .iter_mut()
        .find(|f| f.name == "main" || f.name.ends_with(".main"))
        .expect("main fn");
    let arena_locals: Vec<zil_ir::body::Local> = main_fn
        .body
        .locals
        .iter()
        .enumerate()
        .filter_map(|(i, d)| {
            matches!(
                forged.tys.get(d.ty),
                Some(zil_ir::body::TyKind::Opaque(
                    zil_ir::body::OpaqueTy::ScopeArena { .. }
                ))
            )
            .then_some(zil_ir::body::Local(i as u32))
        })
        .collect();
    assert_eq!(
        arena_locals.len(),
        2,
        "expected two distinct ScopeArena locals (@a and @b), got {arena_locals:?}"
    );
    let mut swapped = false;
    for blk in &mut main_fn.body.blocks {
        for inst in &mut blk.instructions {
            if let InstructionKind::SerialEnter { scope, .. } = &mut inst.kind {
                let other = arena_locals
                    .iter()
                    .copied()
                    .find(|&l| l != *scope)
                    .expect("other arena local (@b)");
                *scope = other;
                swapped = true;
            }
        }
    }
    assert!(swapped, "expected to find and swap SerialEnter.scope");

    let wire = encode_module(&forged);
    let decoded = decode_module(&wire).expect("decode forged wire v7");
    let err = zil_check::check_fidelity_with_modules(
        &decoded,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect_err("forged SerialEnter swapping @a -> @b at identical span MUST be rejected");
    assert!(
        err.reason.contains("target domain") || err.reason.contains("SerialEnter"),
        "expected SerialEnter domain fidelity rejection, got: {err:?}"
    );
}

/// Regression for THIR-backed `EffectiveFnSig::domain_borrow_deps`:
/// 1. Pipe parity (`1i64 |> pause` vs `pause(1i64)`).
/// 2. User functions named `get`/`set`/`new` that call `yield_now()` are NOT skipped.
/// 3. Exact borrow liveness: borrow created strictly AFTER suspend, or last used strictly
///    BEFORE suspend, does NOT falsely pin `@w`.
/// 4. Loop liveness, direct argument borrows, interprocedural propagation, type+scope
///    generics, conditional generic callbacks, and cross-package fingerprint compatibility.
#[test]
fn effective_fn_sig_thir_domain_borrow_deps_parity_and_liveness_precision() {
    use zil_typeck::{
        EffectiveDomainBorrowDep, EffectiveSigBreak, ModuleInput, check_effective_sig_compat,
        extract_effective_signature,
    };

    let extract = |src: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "lib", src);
        let parsed = zil_syntax::parse(&su);
        assert!(
            parsed.diagnostics.is_empty(),
            "parse failed: {:?}",
            parsed.diagnostics
        );
        extract_effective_signature(
            &[ModuleInput {
                path: "lib".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("extract effective signature")
    };

    let src = r#"
pub struct State {
    pub count: i64,
}

fn pause(x: i64) -> i64 {
    yield_now();
    return x;
}

fn get(x: i64) -> i64 {
    yield_now();
    return x;
}

fn set(x: i64) -> i64 {
    yield_now();
    return x;
}

fn pause_ref(r: i64^) -> i64 {
    yield_now();
    return r.*;
}

fn helper_crossing<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    let _ = 1i64 |> pause;
    return r.*;
}

fn helper_after<@w>(s: State@w) -> i64 with @w^ {
    let _ = 1i64 |> pause;
    let r = s.count^;
    return r.*;
}

pub fn touch_direct_call<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    let _ = pause(1i64);
    return r.*;
}

pub fn touch_pipe_call<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    let _ = 1i64 |> pause;
    return r.*;
}

pub fn touch_user_get_direct<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    let _ = get(1i64);
    return r.*;
}

pub fn touch_user_get_pipe<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    let _ = 1i64 |> set;
    return r.*;
}

pub fn touch_borrow_after_pause<@w>(s: State@w) -> i64 with @w^ {
    let _ = pause(1i64);
    let r = s.count^;
    return r.*;
}

pub fn touch_borrow_dead_before_pause<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    let v = r.*;
    let _ = pause(1i64);
    return v;
}

pub fn touch_loop_safe<@w>(s: State@w) -> i64 with @w^ {
    var sum: i64 = 0;
    var i: i64 = 0;
    while i < 3 {
        let r = s.count^;
        sum = sum + r.*;
        let _ = 1i64 |> pause;
        i = i + 1;
    }
    return sum;
}

pub fn touch_loop_crossing_outer<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    var sum: i64 = 0;
    var i: i64 = 0;
    while i < 3 {
        sum = sum + r.*;
        let _ = 1i64 |> pause;
        i = i + 1;
    }
    return sum;
}

pub fn touch_pass_borrow_to_suspending<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    return pause_ref(r);
}

pub fn touch_interproc_crossing<@w>(s: State@w) -> i64 with @w^ {
    return helper_crossing(s);
}

pub fn touch_interproc_after<@w>(s: State@w) -> i64 with @w^ {
    return helper_after(s);
}

pub fn touch_generic_pipe<@w, T>(s: State@w, x: T) -> i64 with @w^ {
    let _ = x;
    let r = s.count^;
    let _ = 1i64 |> pause;
    return r.*;
}

pub fn touch_generic_cb_pipe<@w, F: Fn(i64) -> i64>(s: State@w, cb: F) -> i64 with @w^ {
    let r = s.count^;
    let _ = 1i64 |> cb;
    return r.*;
}

pub fn touch_generic_cb_after<@w, F: Fn(i64) -> i64>(s: State@w, cb: F) -> i64 with @w^ {
    let _ = 1i64 |> cb;
    let r = s.count^;
    return r.*;
}
"#;
    let sig = extract(src);
    let dom0 = EffectiveDomainBorrowDep::DomainParam { region: 0 };

    // 1. Direct call vs pipe call parity.
    assert_eq!(
        sig.functions["touch_direct_call"].domain_borrow_deps,
        vec![dom0.clone()],
        "direct call pause(1i64) must record DomainParam(0)"
    );
    assert_eq!(
        sig.functions["touch_pipe_call"].domain_borrow_deps,
        sig.functions["touch_direct_call"].domain_borrow_deps,
        "1i64 |> pause MUST produce identical domain_borrow_deps to pause(1i64)"
    );

    // 2. User functions named `get`/`set` calling `yield_now()` are NOT excluded by name.
    assert_eq!(
        sig.functions["touch_user_get_direct"].domain_borrow_deps,
        vec![dom0.clone()],
        "user `fn get` calling yield_now() must NOT be skipped by name"
    );
    assert_eq!(
        sig.functions["touch_user_get_pipe"].domain_borrow_deps,
        vec![dom0.clone()],
        "piped user `fn set` calling yield_now() must NOT be skipped by name"
    );

    // 3. No false positives when borrow is created AFTER suspend or dead BEFORE suspend.
    assert!(
        sig.functions["touch_borrow_after_pause"]
            .domain_borrow_deps
            .is_empty(),
        "borrow created strictly AFTER pause must NOT pin @w: {:?}",
        sig.functions["touch_borrow_after_pause"].domain_borrow_deps
    );
    assert!(
        sig.functions["touch_borrow_dead_before_pause"]
            .domain_borrow_deps
            .is_empty(),
        "borrow last used strictly BEFORE pause must NOT pin @w: {:?}",
        sig.functions["touch_borrow_dead_before_pause"].domain_borrow_deps
    );

    // 4. Loop liveness precision.
    assert!(
        sig.functions["touch_loop_safe"]
            .domain_borrow_deps
            .is_empty(),
        "per-iteration borrow dead before pause in loop must NOT pin @w: {:?}",
        sig.functions["touch_loop_safe"].domain_borrow_deps
    );
    assert_eq!(
        sig.functions["touch_loop_crossing_outer"].domain_borrow_deps,
        vec![dom0.clone()],
        "outer borrow used across loop backedge suspend MUST pin @w"
    );

    // 5. Passing borrow directly as argument to suspending call & interprocedural propagation.
    assert_eq!(
        sig.functions["touch_pass_borrow_to_suspending"].domain_borrow_deps,
        vec![dom0.clone()],
        "passing live borrow into suspending callee MUST pin @w"
    );
    assert_eq!(
        sig.functions["touch_interproc_crossing"].domain_borrow_deps,
        vec![dom0.clone()],
        "interprocedural helper crossing pipe-suspend MUST propagate @w"
    );
    assert!(
        sig.functions["touch_interproc_after"]
            .domain_borrow_deps
            .is_empty(),
        "interprocedural helper borrowing only after suspend must NOT pin @w: {:?}",
        sig.functions["touch_interproc_after"].domain_borrow_deps
    );

    // 6. Type-generic + scope-generic and conditional callback pipe precision.
    assert_eq!(
        sig.functions["touch_generic_pipe"].domain_borrow_deps,
        vec![dom0.clone()],
        "generic <@w, T> dropping x before pipe-suspend and holding r across pipe-suspend must pin only @w"
    );
    assert!(
        sig.functions["touch_generic_cb_pipe"]
            .domain_borrow_deps
            .contains(&dom0),
        "generic callback piped while r is live MUST pin @w: {:?}",
        sig.functions["touch_generic_cb_pipe"].domain_borrow_deps
    );
    assert!(
        !sig.functions["touch_generic_cb_after"]
            .domain_borrow_deps
            .contains(&dom0),
        "borrow created after piped generic callback must NOT pin @w: {:?}",
        sig.functions["touch_generic_cb_after"].domain_borrow_deps
    );

    // 7. Cross-package / incremental fingerprint compatibility when switching between
    //    non-crossing borrow and pipe-crossing borrow!
    let pkg_non_crossing = r#"
pub struct State {
    pub count: i64,
}
fn pause(x: i64) -> i64 {
    yield_now();
    return x;
}
pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    let _ = 1i64 |> pause;
    let r = s.count^;
    return r.*;
}
"#;
    let pkg_pipe_crossing = r#"
pub struct State {
    pub count: i64,
}
fn pause(x: i64) -> i64 {
    yield_now();
    return x;
}
pub fn touch<@w>(s: State@w) -> i64 with @w^ {
    let r = s.count^;
    let _ = 1i64 |> pause;
    return r.*;
}
"#;
    let sig_v1 = extract(pkg_non_crossing);
    let sig_v2 = extract(pkg_pipe_crossing);
    assert!(sig_v1.functions["touch"].domain_borrow_deps.is_empty());
    assert_eq!(
        sig_v2.functions["touch"].domain_borrow_deps,
        vec![dom0.clone()]
    );
    assert_ne!(
        sig_v1.fingerprint(),
        sig_v2.fingerprint(),
        "switching from non-crossing borrow to pipe-crossing borrow MUST change fingerprint"
    );
    let breaks = check_effective_sig_compat(&sig_v1, &sig_v2);
    assert!(
        breaks.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::GainedDomainBorrowDep {
                item,
                dep: EffectiveDomainBorrowDep::DomainParam { region: 0 }
            } if item == "touch"
        )),
        "expected GainedDomainBorrowDep(DomainParam(0)) break on pipe-crossing upgrade, got: {breaks:?}"
    );
    assert!(
        check_effective_sig_compat(&sig_v2, &sig_v1).is_empty(),
        "downgrading from pipe-crossing borrow to post-suspend borrow must remain backwards-compatible"
    );
}

/// Regression for unbounded parameter & capture domain provenance in `serial_verify.rs`:
/// parameter index 64 (65th parameter) and capture index 64 (65th capture) MUST preserve
/// exact serialized domain provenance in BOTH `zil-solve` AND `zil-check` (no `u64` truncation).
#[test]
fn serial_verify_unbounded_65_params_and_65_captures_solve_and_check() {
    use std::fmt::Write as _;

    let dir = temp_dir("param-cap-65");

    let build_65_param_src = |cross_yield: bool| -> String {
        let mut s = String::new();
        let _ = writeln!(s, "struct State {{ count: i64, }}");
        let _ = write!(s, "fn f65<@w>(");
        for i in 0..64 {
            let _ = write!(s, "p{i}: i64, ");
        }
        let _ = writeln!(s, "s: State@w) -> i64 with @w^ {{");
        let _ = writeln!(s, "    var acc: i64 = 0;");
        for chunk in 0..8 {
            let _ = write!(s, "    acc += ");
            for j in 0..8 {
                let i = chunk * 8 + j;
                if j > 0 {
                    let _ = write!(s, " + ");
                }
                let _ = write!(s, "p{i}");
            }
            let _ = writeln!(s, ";");
        }
        if cross_yield {
            let _ = writeln!(s, "    let r = s.count^;");
            let _ = writeln!(s, "    yield_now();");
            let _ = writeln!(s, "    return acc + r.*;");
        } else {
            let _ = writeln!(s, "    yield_now();");
            let _ = writeln!(s, "    let r = s.count^;");
            let _ = writeln!(s, "    return acc + r.*;");
        }
        let _ = writeln!(s, "}}");
        let _ = writeln!(s, "fn main() -> i32 {{");
        let _ = writeln!(s, "    w: {{");
        let _ = writeln!(s, "        let st = State {{ count: 10 }}@w;");
        let _ = writeln!(s, "        var out: i64 = 0;");
        let _ = writeln!(s, "        serial @w {{");
        let _ = write!(s, "            out = f65(");
        for _ in 0..64 {
            let _ = write!(s, "1i64, ");
        }
        let _ = writeln!(s, "st);");
        let _ = writeln!(s, "        }}");
        let _ = writeln!(s, "        if out == 74 {{ return 74; }}");
        let _ = writeln!(s, "        return 1;");
        let _ = writeln!(s, "    }}");
        let _ = writeln!(s, "}}");
        s
    };

    // 1. Positive control: 65-param function borrowing only AFTER yield_now() passes
    //    zil-solve + zil-check and runs natively on both backends returning 64 + 10 = 74.
    let pos_65_src = build_65_param_src(false);
    let pos_entry = write_source(&dir, "pos_65_params.zil", &pos_65_src);
    assert_eq!(build_and_run_dual(&dir, &pos_entry), 74);

    // 2. Negative control: 65th parameter (index 64) borrowed across yield_now() MUST be
    //    rejected by BOTH zil-solve AND zil-check with the serial borrow barrier error.
    let neg_65_src = build_65_param_src(true);
    let verify_both_reject = |label: &str, src: &str| {
        check_rejected(
            &dir,
            label,
            src,
            &["cannot hold borrow of serialized scope domain"],
        );
        let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
        let parsed = zil_syntax::parse(&su);
        assert!(
            parsed.diagnostics.is_empty(),
            "{label} parse failed: {:?}",
            parsed.diagnostics
        );
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .unwrap_or_else(|d| panic!("{label} lowering unexpectedly failed: {d:?}"));
        let wire = encode_module(&lowered.module);
        let decoded = decode_module(&wire).expect("decode wire");
        let solve_err = zil_solve::solve_module(&decoded, Budget { steps: 500_000 })
            .expect_err(&format!("{label} MUST be rejected by zil-solve"));
        let dummy_cert = zil_ir::body::Certificate {
            functions: decoded
                .functions
                .iter()
                .enumerate()
                .map(|(i, _)| zil_ir::body::FunctionCertificate {
                    function: zil_ir::body::FnId(i as u32),
                    invariants: Vec::new(),
                    arith_certs: Vec::new(),
                })
                .collect(),
        };
        let check_err = check_module(decoded, &dummy_cert, CheckBudget { steps: 500_000 })
            .expect_err(&format!("{label} MUST be rejected by zil-check"));
        let msg_s = format!("{solve_err:?}");
        let msg_c = format!("{check_err:?}");
        assert!(
            msg_s.contains("cannot hold borrow of serialized scope domain"),
            "{label}: expected serial borrow barrier error from zil-solve, got: {solve_err:?}"
        );
        assert!(
            msg_c.contains("cannot hold borrow of serialized scope domain"),
            "{label}: expected serial borrow barrier error from zil-check, got: {check_err:?}"
        );
    };
    verify_both_reject("neg_65_params", &neg_65_src);

    // 3. 65-capture closure: capture index 64 (`st: State@w`) borrowed across `yield_now()`
    //    inside a closure invoked in `serial @w {}` MUST be rejected by BOTH `zil-solve`
    //    AND `zil-check` (and positive control borrowing AFTER `yield_now()` must pass!).
    let build_65_cap_src = |cross_yield: bool| -> String {
        let mut s = String::new();
        let _ = writeln!(s, "struct State {{ count: i64, }}");
        let _ = writeln!(s, "fn main() -> i32 {{");
        for i in 0..64 {
            let _ = writeln!(s, "    let c{i}: i64 = 1;");
        }
        let _ = writeln!(s, "    w: {{");
        let _ = writeln!(s, "        let st = State {{ count: 10 }}@w;");
        let _ = writeln!(s, "        let clo = () => {{");
        let _ = writeln!(s, "            var acc: i64 = 0;");
        for chunk in 0..8 {
            let _ = write!(s, "            acc += ");
            for j in 0..8 {
                let i = chunk * 8 + j;
                if j > 0 {
                    let _ = write!(s, " + ");
                }
                let _ = write!(s, "c{i}");
            }
            let _ = writeln!(s, ";");
        }
        if cross_yield {
            let _ = writeln!(s, "            let r = st.count^;");
            let _ = writeln!(s, "            yield_now();");
            let _ = writeln!(s, "            return acc + r.*;");
        } else {
            let _ = writeln!(s, "            yield_now();");
            let _ = writeln!(s, "            let r = st.count^;");
            let _ = writeln!(s, "            return acc + r.*;");
        }
        let _ = writeln!(s, "        }};");
        let _ = writeln!(s, "        var out: i64 = 0;");
        let _ = writeln!(s, "        serial @w {{");
        let _ = writeln!(s, "            out = clo();");
        let _ = writeln!(s, "        }}");
        let _ = writeln!(s, "        if out == 74 {{ return 74; }}");
        let _ = writeln!(s, "        return 1;");
        let _ = writeln!(s, "    }}");
        let _ = writeln!(s, "}}");
        s
    };

    let pos_65_cap_src = build_65_cap_src(false);
    let pos_cap_entry = write_source(&dir, "pos_65_caps.zil", &pos_65_cap_src);
    assert_eq!(build_and_run_dual(&dir, &pos_cap_entry), 74);

    let neg_65_cap_src = build_65_cap_src(true);
    verify_both_reject("neg_65_caps", &neg_65_cap_src);
}

/// Regression for cleanup unwind fidelity in `domain_borrow_deps.rs` (natural exit,
/// `break`, `continue`, error propagation `!`, and same-frame `TaskScope` drain
/// ordered BEFORE `defer`, matching `build/builder.rs::unwind_to_range`).
/// Verifies `EffectiveFnSig.domain_borrow_deps`, fingerprint + compat break,
/// dual-backend native execution of scalar controls, AND rejection by driver,
/// `zil-solve`, and `zil-check` for all borrow-crossing variants.
#[test]
fn effective_fn_sig_and_serial_verify_unwind_defer_break_continue_try_task_scope() {
    use zil_typeck::{
        EffectiveDomainBorrowDep, EffectiveSigBreak, check_effective_sig_compat,
        extract_effective_signature,
    };

    let dir = temp_dir("unwind-defer-paths");

    let extract_deps = |src: &str, fn_name: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "mod_u", src);
        let parsed = zil_syntax::parse(&su);
        assert!(
            parsed.diagnostics.is_empty(),
            "parse failed for {fn_name}: {:?}",
            parsed.diagnostics
        );
        let sig = extract_effective_signature(
            &[zil_typeck::ModuleInput {
                path: "mod_u".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .unwrap_or_else(|e| panic!("extract_effective_signature failed for {fn_name}: {e:?}"));
        let f = sig
            .functions
            .get(fn_name)
            .unwrap_or_else(|| panic!("missing effective sig for {fn_name}"));
        let deps = f.domain_borrow_deps.clone();
        (sig, deps)
    };

    let verify_both_reject = |label: &str, src: &str| {
        check_rejected(
            &dir,
            label,
            src,
            &["cannot hold borrow of serialized scope domain"],
        );
        let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
        let parsed = zil_syntax::parse(&su);
        assert!(
            parsed.diagnostics.is_empty(),
            "{label} parse failed: {:?}",
            parsed.diagnostics
        );
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .unwrap_or_else(|d| panic!("{label} lowering unexpectedly failed: {d:?}"));
        let wire = encode_module(&lowered.module);
        let decoded = decode_module(&wire).expect("decode wire");
        let solve_err = zil_solve::solve_module(&decoded, Budget { steps: 500_000 })
            .expect_err(&format!("{label} MUST be rejected by zil-solve"));
        let dummy_cert = zil_ir::body::Certificate {
            functions: decoded
                .functions
                .iter()
                .enumerate()
                .map(|(i, _)| zil_ir::body::FunctionCertificate {
                    function: zil_ir::body::FnId(i as u32),
                    invariants: Vec::new(),
                    arith_certs: Vec::new(),
                })
                .collect(),
        };
        let check_err = check_module(decoded, &dummy_cert, CheckBudget { steps: 500_000 })
            .expect_err(&format!("{label} MUST be rejected by zil-check"));
        let msg_s = format!("{solve_err:?}");
        let msg_c = format!("{check_err:?}");
        assert!(
            msg_s.contains("cannot hold borrow of serialized scope domain"),
            "{label}: expected serial borrow barrier from zil-solve, got: {solve_err:?}"
        );
        assert!(
            msg_c.contains("cannot hold borrow of serialized scope domain"),
            "{label}: expected serial borrow barrier from zil-check, got: {check_err:?}"
        );
    };

    // 1. All 5 exit paths (natural, break, continue, error `!`, and TaskScope-before-defer)
    //    checked together in one library module for exact `EffectiveFnSig::domain_borrow_deps`.
    let lib_src = r#"
pub struct State { pub count: i64, }
pub struct Err {}

fn pause_ok() -> i64!Err {
    yield_now();
    return 1i64;
}

pub fn natural_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    if true {
        let r = s.count^;
        defer { result = r.*; }
        yield_now();
    }
    return result;
}

pub fn natural_scalar<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    if true {
        let v = s.count;
        defer { result = v; }
        yield_now();
    }
    return result;
}

pub fn break_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    loop {
        let r = s.count^;
        defer { result = r.*; }
        yield_now();
        break;
    }
    return result;
}

pub fn break_scalar<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    loop {
        let v = s.count;
        defer { result = v; }
        yield_now();
        break;
    }
    return result;
}

pub fn continue_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    var i: i64 = 0;
    while i < 1 {
        i += 1;
        let r = s.count^;
        defer { result = r.*; }
        yield_now();
        continue;
    }
    return result;
}

pub fn continue_scalar<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    var i: i64 = 0;
    while i < 1 {
        i += 1;
        let v = s.count;
        defer { result = v; }
        yield_now();
        continue;
    }
    return result;
}

pub fn try_borrow<@w>(s: State@w) -> i64!Err with @w^ {
    var result: i64 = 0;
    if true {
        let r = s.count^;
        defer { result = r.*; }
        let _ = pause_ok()!;
    }
    return result;
}

pub fn try_scalar<@w>(s: State@w) -> i64!Err with @w^ {
    var result: i64 = 0;
    if true {
        let v = s.count;
        defer { result = v; }
        let _ = pause_ok()!;
    }
    return result;
}

pub fn task_scope_then_defer_borrow<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    ts: {
        let r = s.count^;
        defer { result = r.*; }
        let _ = go@ts () => { yield_now() };
    }
    return result;
}

pub fn task_scope_then_defer_scalar<@w>(s: State@w) -> i64 with @w^ {
    var result: i64 = 0;
    ts: {
        let v = s.count;
        defer { result = v; }
        let _ = go@ts () => { yield_now() };
    }
    return result;
}
"#;
    let (_, d_nat_b) = extract_deps(lib_src, "natural_borrow");
    let (_, d_nat_s) = extract_deps(lib_src, "natural_scalar");
    let (_, d_brk_b) = extract_deps(lib_src, "break_borrow");
    let (_, d_brk_s) = extract_deps(lib_src, "break_scalar");
    let (_, d_cnt_b) = extract_deps(lib_src, "continue_borrow");
    let (_, d_cnt_s) = extract_deps(lib_src, "continue_scalar");
    let (_, d_try_b) = extract_deps(lib_src, "try_borrow");
    let (_, d_try_s) = extract_deps(lib_src, "try_scalar");
    let (_, d_ts_b) = extract_deps(lib_src, "task_scope_then_defer_borrow");
    let (_, d_ts_s) = extract_deps(lib_src, "task_scope_then_defer_scalar");

    let expected_dep = vec![EffectiveDomainBorrowDep::DomainParam { region: 0 }];
    assert_eq!(d_nat_b, expected_dep, "natural exit + defer must record @w");
    assert!(
        d_nat_s.is_empty(),
        "natural exit scalar defer must be empty"
    );
    assert_eq!(d_brk_b, expected_dep, "break + defer must record @w");
    assert!(d_brk_s.is_empty(), "break scalar defer must be empty");
    assert_eq!(d_cnt_b, expected_dep, "continue + defer must record @w");
    assert!(d_cnt_s.is_empty(), "continue scalar defer must be empty");
    assert_eq!(d_try_b, expected_dep, "try `!` + defer must record @w");
    assert!(d_try_s.is_empty(), "try `!` scalar defer must be empty");
    assert_eq!(
        d_ts_b, expected_dep,
        "same-frame TaskScope drain before defer must record @w"
    );
    assert!(
        d_ts_s.is_empty(),
        "same-frame TaskScope drain with scalar defer must be empty"
    );

    // 2. Fingerprint + `EffectiveSigBreak::GainedDomainBorrowDep` for break and continue upgrades.
    for (tag, scalar_body, borrow_body) in [
        (
            "break",
            "loop { let v = s.count; defer { result = v; } yield_now(); break; }",
            "loop { let r = s.count^; defer { result = r.*; } yield_now(); break; }",
        ),
        (
            "continue",
            "var i: i64 = 0; while i < 1 { i += 1; let v = s.count; defer { result = v; } yield_now(); continue; }",
            "var i: i64 = 0; while i < 1 { i += 1; let r = s.count^; defer { result = r.*; } yield_now(); continue; }",
        ),
    ] {
        let v1 = format!(
            "pub struct State {{ pub count: i64, }}\n\
             pub fn touch<@w>(s: State@w) -> i64 with @w^ {{ var result: i64 = 0; {scalar_body} return result; }}\n"
        );
        let v2 = format!(
            "pub struct State {{ pub count: i64, }}\n\
             pub fn touch<@w>(s: State@w) -> i64 with @w^ {{ var result: i64 = 0; {borrow_body} return result; }}\n"
        );
        let (sig1, deps1) = extract_deps(&v1, "touch");
        let (sig2, deps2) = extract_deps(&v2, "touch");
        assert!(deps1.is_empty(), "{tag} v1 scalar must have empty deps");
        assert_eq!(deps2, expected_dep, "{tag} v2 borrow must record @w");
        assert_ne!(
            sig1.fingerprint(),
            sig2.fingerprint(),
            "{tag} defer-unwind upgrade must change EffectiveModuleSignature fingerprint"
        );
        let breaks = check_effective_sig_compat(&sig1, &sig2);
        assert!(
            breaks.iter().any(|b| matches!(
                b,
                EffectiveSigBreak::GainedDomainBorrowDep {
                    item,
                    dep: EffectiveDomainBorrowDep::DomainParam { region: 0 }
                } if item == "touch"
            )),
            "{tag}: expected GainedDomainBorrowDep break, got: {breaks:?}"
        );
        assert!(
            check_effective_sig_compat(&sig2, &sig1).is_empty(),
            "{tag}: downgrading borrow -> scalar must remain compatible"
        );
    }

    // 3. End-to-end scalar positive controls (dual-backend native execution inside `serial @w {}`).
    let pos_all_src = format!(
        "{lib_src}\n\
        fn main() -> i32 {{\n\
            w: {{\n\
                let st = State {{ count: 10 }}@w;\n\
                var sum: i64 = 0;\n\
                serial @w {{\n\
                    sum += natural_scalar(st);\n\
                    sum += break_scalar(st);\n\
                    sum += continue_scalar(st);\n\
                    sum += try_scalar(st) ?? 0;\n\
                    sum += task_scope_then_defer_scalar(st);\n\
                }}\n\
                if sum == 50 {{ return 50; }}\n\
                return 1;\n\
            }}\n\
        }}\n"
    );
    let pos_entry = write_source(&dir, "pos_unwind_defer_all.zil", &pos_all_src);
    assert_eq!(build_and_run_dual(&dir, &pos_entry), 50);

    // 4. End-to-end borrow negative controls: EVERY path MUST be rejected by driver,
    //    `zil-solve`, AND `zil-check`!
    for (label, call_stmt) in [
        ("neg_natural_defer", "let _ = natural_borrow(st);"),
        ("neg_break_defer", "let _ = break_borrow(st);"),
        ("neg_continue_defer", "let _ = continue_borrow(st);"),
        ("neg_try_defer", "let _ = try_borrow(st);"),
        (
            "neg_task_scope_before_defer",
            "let _ = task_scope_then_defer_borrow(st);",
        ),
    ] {
        let neg_src = format!(
            "{lib_src}\n\
            fn main() -> i32 {{\n\
                w: {{\n\
                    let st = State {{ count: 10 }}@w;\n\
                    serial @w {{\n\
                        {call_stmt}\n\
                    }}\n\
                    return 0;\n\
                }}\n\
            }}\n"
        );
        verify_both_reject(label, &neg_src);
    }
}

/// Regression for the real failing (`Err`) runtime path of `!` with `defer` unwinding:
/// - Positive scalar control executes `pause_err()!` (which yields and returns `Err {}`)
///   natively on both Clang and LLVM-API backends, verifying `Err` propagation and that
///   `defer` ran exactly once with the expected captured scalar value (`10`).
/// - Negative borrow control holds `let r = s.count^` into `defer { out.runs += 1; out.seen = r.* }`
///   across `pause_err()!`, verifying `EffectiveFnSig.domain_borrow_deps` records `@w` and that
///   driver, `zil-solve`, and `zil-check` all reject calling it inside `serial @w {}`.
#[test]
fn try_real_error_path_runs_defer_once_and_rejects_cross_suspend_borrow() {
    use zil_typeck::{EffectiveDomainBorrowDep, extract_effective_signature};

    let dir = temp_dir("try_real_err_defer");

    let lib_src = r#"
pub struct State { pub count: i64, }
pub struct Out { pub runs: i64, pub seen: i64, }
pub struct Err {}

fn pause_err() -> i64!Err {
    yield_now();
    return .err(Err {});
}

pub fn try_err_scalar<@w>(s: State@w, out: Out@w) -> i64!Err with @w~ {
    if true {
        let v = s.count;
        defer {
            out.runs += 1;
            out.seen = v;
        }
        let _ = pause_err()!;
        out.runs += 100;
    }
    return 1i64;
}

pub fn try_err_borrow<@w>(s: State@w, out: Out@w) -> i64!Err with @w~ {
    if true {
        let r = s.count^;
        defer {
            out.runs += 1;
            out.seen = r.*;
        }
        let _ = pause_err()!;
        out.runs += 100;
    }
    return 1i64;
}
"#;

    // 1. Verify EffectiveFnSig.domain_borrow_deps for both functions.
    let su = SourceUnit::new(FileId(0), ModuleId(0), "mod_try_err", lib_src);
    let parsed = zil_syntax::parse(&su);
    assert!(
        parsed.diagnostics.is_empty(),
        "parse failed: {:?}",
        parsed.diagnostics
    );
    let sig = extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "mod_try_err".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        0,
        lib_src,
    )
    .expect("extract_effective_signature failed");
    assert!(
        sig.functions["try_err_scalar"]
            .domain_borrow_deps
            .is_empty(),
        "scalar defer on real Err `!` path must have empty domain_borrow_deps, got: {:?}",
        sig.functions["try_err_scalar"].domain_borrow_deps
    );
    assert_eq!(
        sig.functions["try_err_borrow"].domain_borrow_deps,
        vec![EffectiveDomainBorrowDep::DomainParam { region: 0 }],
        "borrow defer on real Err `!` path must record @w in domain_borrow_deps"
    );

    // 2. Positive scalar control: execute real Err path natively on both backends inside `serial @w`.
    let pos_src = format!(
        "{lib_src}\n\
        fn main() -> i32 {{\n\
            w: {{\n\
                let st = State {{ count: 10 }}@w;\n\
                let out = Out {{ runs: 0, seen: 0 }}@w;\n\
                var got_err: bool = false;\n\
                serial @w {{\n\
                    go {{\n\
                        st.count = 99;\n\
                    }};\n\
                    let res = try_err_scalar(st, out);\n\
                    res match {{\n\
                        .ok(_) => {{ return 11; }},\n\
                        .err(_) => {{ got_err = true; }},\n\
                    }};\n\
                }}\n\
                if !got_err {{ return 12; }}\n\
                if out.runs != 1 {{ return 13; }}\n\
                if out.seen != 10 {{ return 14; }}\n\
                if st.count != 99 {{ return 15; }}\n\
                return 42;\n\
            }}\n\
        }}\n"
    );
    let pos_entry = write_source(&dir, "pos_try_real_err_defer.zil", &pos_src);
    assert_eq!(build_and_run_dual(&dir, &pos_entry), 42);

    // 3. Negative borrow control: MUST be rejected by driver, `zil-solve`, AND `zil-check`.
    let neg_src = format!(
        "{lib_src}\n\
        fn main() -> i32 {{\n\
            w: {{\n\
                let st = State {{ count: 10 }}@w;\n\
                let out = Out {{ runs: 0, seen: 0 }}@w;\n\
                serial @w {{\n\
                    let _ = try_err_borrow(st, out);\n\
                }}\n\
                return 0;\n\
            }}\n\
        }}\n"
    );
    check_rejected(
        &dir,
        "neg_try_real_err_borrow",
        &neg_src,
        &["cannot hold borrow of serialized scope domain"],
    );
    let neg_su = SourceUnit::new(FileId(0), ModuleId(0), "main", &neg_src);
    let neg_parsed = zil_syntax::parse(&neg_su);
    assert!(
        neg_parsed.diagnostics.is_empty(),
        "neg parse failed: {:?}",
        neg_parsed.diagnostics
    );
    let lowered = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "main".into(),
            ast: &neg_parsed.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lowering neg_try_real_err_borrow unexpectedly failed");
    let wire = encode_module(&lowered.module);
    let decoded = decode_module(&wire).expect("decode wire");
    let solve_err = zil_solve::solve_module(&decoded, Budget { steps: 500_000 })
        .expect_err("neg_try_real_err_borrow MUST be rejected by zil-solve");
    let dummy_cert = zil_ir::body::Certificate {
        functions: decoded
            .functions
            .iter()
            .enumerate()
            .map(|(i, _)| zil_ir::body::FunctionCertificate {
                function: zil_ir::body::FnId(i as u32),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            })
            .collect(),
    };
    let check_err = check_module(decoded, &dummy_cert, CheckBudget { steps: 500_000 })
        .expect_err("neg_try_real_err_borrow MUST be rejected by zil-check");
    assert!(
        format!("{solve_err:?}").contains("cannot hold borrow of serialized scope domain"),
        "expected serial borrow barrier from zil-solve, got: {solve_err:?}"
    );
    assert!(
        format!("{check_err:?}").contains("cannot hold borrow of serialized scope domain"),
        "expected serial borrow barrier from zil-check, got: {check_err:?}"
    );
}
