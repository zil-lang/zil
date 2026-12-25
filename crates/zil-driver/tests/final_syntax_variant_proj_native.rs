//! Dual-backend native tests for ZIL-0.10 Section 5.6:
//! postfix variant projection (`command.Open`, `command^.Open`, `command~.Open`),
//! payload shapes (`()?`, `T?`, `(T1, T2)?`, nested `U??`), disjoint exclusive borrows,
//! variant-switch rejection while borrowed, Drop/Linear enforcement, and ambiguity rejection.

use std::path::{Path, PathBuf};
use std::process::Command;
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-final-vproj-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, name: &str, src: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, src).expect("write source");
    p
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

fn build_and_run(dir: &Path, tag: &str, src: &str) -> i32 {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut exit_code = None;
    for (label, backend, opt) in dual_configs() {
        let out = dir.join(format!("{tag}_{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                output: Some(out.clone()),
                backend,
                optimization: opt,
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "[{tag}/{label}] expected compile success, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);
        let output = Command::new(&out).output().expect("run binary");
        let code = output.status.code().unwrap_or(-1);
        if let Some(prev) = exit_code {
            assert_eq!(prev, code, "[{tag}/{label}] exit code mismatch");
        } else {
            exit_code = Some(code);
        }
    }
    exit_code.unwrap()
}

fn check_rejected(dir: &Path, tag: &str, src: &str) -> Vec<zil_base::Diagnostic> {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert!(
        matches!(
            report.status,
            ResultCategory::SafeReject | ResultCategory::Unsupported
        ),
        "[{tag}] expected rejection, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    report.diagnostics
}

#[test]
fn postfix_variant_projection_value_shared_exclusive_and_nested_option_native() {
    let dir = temp_dir("pos");
    let src = r#"
enum Error {
    Unexpected,
}

enum Command {
    Close,
    Ping(i32),
    Open(i32, i32),
    Maybe(i32?),
}

fn open_pair(command: Command) -> i32!Error {
    // Target syntax from Section 5.6:
    let (path, mode) = command.Open ?? return .err(Error.Unexpected);
    path + mode
}

fn main() -> i32 {
    // 1. Target syntax: by-value multi-payload hit & miss
    let hit = open_pair(Command.Open(10, 20)) ?? 0; // 30
    let miss = open_pair(Command.Close) match {
        .ok(_) => 99,
        .err(Error.Unexpected) => 5,
    }; // 5

    // 2. Unit variant -> `()?`, single payload -> `T?`
    let u_hit = Command.Close.Close match {
        Some(()) => 1,
        None => 0,
    }; // 1
    let u_miss = Command.Ping(7).Close match {
        Some(()) => 99,
        None => 2,
    }; // 2
    let p_val = Command.Ping(7).Ping ?? 0; // 7

    // 3. Preserves payload's own Option layer (`Maybe(None).Maybe` == `Some(None)`, NOT `None`!)
    let inner_none = Command.Maybe(None).Maybe match {
        Some(None) => 11,
        Some(Some(_)) => 1,
        None => 2,
    }; // 11
    let outer_none = Command.Close.Maybe match {
        None => 13,
        _ => 0,
    }; // 13

    // 4. Shared & exclusive borrow projection (`command^.Open`, `command~.Open`),
    //    disjoint exclusive borrows on both fields in place!
    var cmd = Command.Open(3, 4);
    if let Some((a, b)) = cmd~.Open {
        a += 10;
        b += 20;
    }
    let borrowed_sum = cmd^.Open match {
        Some((a, b)) => a.* + b.*,
        None => 0,
    }; // 13 + 24 = 37

    // Total: 30 + 5 + 1 + 2 + 7 + 11 + 13 + 37 = 106
    hit + miss + u_hit + u_miss + p_val + inner_none + outer_none + borrowed_sum
}
"#;
    assert_eq!(build_and_run(&dir, "pos_vproj", src), 106);
}

#[test]
fn postfix_variant_projection_safety_and_ambiguity_rejections() {
    let dir = temp_dir("neg");

    // 1. Switching variant while exclusive borrowed projection is live MUST be rejected!
    let diags = check_rejected(
        &dir,
        "neg_vproj_switch_while_borrowed",
        r#"
enum Cmd {
    Close,
    Open(i32, i32),
}
fn main() -> i32 {
    var cmd = Cmd.Open(1, 2);
    let pair = cmd~.Open;
    cmd = Cmd.Close;
    pair match {
        Some((a, _)) => a.*,
        None => 0,
    }
}
"#,
    );
    assert!(diags.iter().any(|d| d.code.starts_with("E-")), "{diags:?}");

    // 2. Linear enum cannot silently discard non-matching Linear variant via by-value `.Ping`!
    let diags = check_rejected(
        &dir,
        "neg_vproj_linear_discard",
        r#"
struct Tok { id: i32, }
impl Linear for Tok { fn abandon(self) {} }
enum Action {
    Hold(Tok),
    Ping(i32),
}
fn main() -> i32 {
    let a = Action.Hold(Tok { id: 1 });
    let _ = a.Ping;
    0
}
"#,
    );
    assert!(
        diags.iter().any(|d| d.code == "E-SAFETY-SOLVE"),
        "expected E-SAFETY-SOLVE for Linear miss discard, got: {diags:?}"
    );

    // 3. Record variant cannot use postfix variant projection (must use `match`).
    let diags = check_rejected(
        &dir,
        "neg_vproj_record_variant",
        r#"
enum Cmd {
    Open { path: i32, mode: i32 },
    Close,
}
fn main() -> i32 {
    let c = Cmd.Open { path: 1, mode: 2 };
    let _ = c.Open;
    0
}
"#,
    );
    assert!(
        diags.iter().any(|d| d.code == "E-UNKNOWN-FIELD"),
        "{diags:?}"
    );

    // 4. Ambiguity between variant name and method name MUST be rejected (no silent rebinding).
    let diags = check_rejected(
        &dir,
        "neg_vproj_method_ambiguity",
        r#"
enum Cmd {
    Open(i32),
    Close,
}
impl Cmd {
    fn Open(self^) -> i32 => 1;
}
fn main() -> i32 {
    let c = Cmd.Open(5);
    let _ = c.Open;
    0
}
"#,
    );
    assert!(
        diags.iter().any(|d| d.code == "E-UNKNOWN-FIELD"),
        "{diags:?}"
    );
}

#[test]
fn postfix_variant_projection_drop_payload_hit_and_miss_exact_count_native() {
    let dir = temp_dir("vproj_drop_counts");

    let src = r#"
struct Guard {
    id: i32,
    counter: i32~&,
}

impl Drop for Guard {
    fn drop(self: Self~) {
        trust {
            self.counter.* += self.id;
        }
    }
}

enum Msg {
    A(Guard),
    B(Guard),
}

fn main() -> i32 {
    var drops = 0;
    let ptr = drops.~&;

    // 1. Statically-known miss: `E.A(Guard)` projected as `.B` MUST drop the A payload immediately.
    let m1 = Msg.A(Guard { id: 10, counter: ptr });
    _ = m1.B;
    let after_miss = drops; // must be 10 (dropped before next statement!)

    // 2. Statically-known hit: `E.B(Guard)` projected as `.B` extracts payload, drops once on discard.
    let m2 = Msg.B(Guard { id: 20, counter: ptr });
    let hit_val = m2.B match {
        Some(g) => g.id,
        None => 0,
    }; // g drops at arm exit -> drops becomes 30
    let after_hit = drops; // must be 30

    // 3. Dynamic miss & hit (branch not known at compile time).
    var flag = true;
    let m3 = if flag {
        Msg.A(Guard { id: 5, counter: ptr })
    } else {
        Msg.B(Guard { id: 99, counter: ptr })
    };
    _ = m3.B;
    let after_dyn_miss = drops; // must be 35

    flag = false;
    let m4 = if flag {
        Msg.A(Guard { id: 99, counter: ptr })
    } else {
        Msg.B(Guard { id: 7, counter: ptr })
    };
    let dyn_hit_val = m4.B match {
        Some(g) => g.id,
        None => 0,
    }; // drops becomes 42
    let after_dyn_hit = drops; // must be 42

    if after_miss == 10
        && hit_val == 20
        && after_hit == 30
        && after_dyn_miss == 35
        && dyn_hit_val == 7
        && after_dyn_hit == 42
    {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_vproj_drop_counts", src), 42);
}
