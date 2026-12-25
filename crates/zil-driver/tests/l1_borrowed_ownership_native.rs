//! End-to-end native execution and safety rejection tests for L1 Batch 4:
//! 1. Affine `&mut`-view `struct`s (`ValueClass::Affine` without cleanup debt).
//! 2. Exclusive reborrow of `&mut T` fields behind `&mut S` (avoiding `MoveFromBorrowed`).
//! 3. Non-`move` closure reborrow of `let target: &mut T` (avoiding `WriteThroughShared`).
//! 4. Soundness gate: `FnMut` exclusive capture reborrow cannot escape into outliving storage.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-l1-b4-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    std::fs::write(&path, src).expect("write source");
    path
}

fn build_and_run_dual(dir: &Path, entry: &Path) -> i32 {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }

    let mut expected_code = None;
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
        if let Some(prev) = expected_code {
            assert_eq!(code, prev, "exit code mismatch on {label}");
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend ran")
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
fn affine_mut_view_struct_native_and_safety() {
    let dir = temp_dir("affine-mut-view");
    let pos_src = r#"
struct View<@a> {
    value: i32~a,
}

fn identity<T>(value: T) -> T {
    return value;
}

fn update<@a, @b>(first: i32~a, second: i32~b) {
    let pair = identity::<(View<@a>, View<@b>)>((
        View::<@a> { value: first },
        View::<@b> { value: second },
    ));
    var (left, right) = pair;
    left.value.* += 3;
    right.value.* += 5;
}

fn main() -> i32 {
    var a: i32 = 20;
    var b: i32 = 14;
    update(a~, b~);
    return a + b;
}
"#;
    let entry = write_source(&dir, "pos.zil", pos_src);
    let code = build_and_run_dual(&dir, &entry);
    // 23 + 19 = 42
    assert_eq!(code, 42);

    // Negative 1: using an affine `&mut`-view struct twice must be rejected (use-after-move)
    check_rejected(
        &dir,
        "neg_view_use_twice",
        r#"
struct View<@a> {
    value: i32~a,
}

fn take<@a>(v: View<@a>) -> i32 {
    return v.value.*;
}

fn main() -> i32 {
    var x: i32 = 10;
    let v = View::<@_> { value: x~ };
    let a = take(v);
    let b = take(v);
    return a + b;
}
"#,
        "E-SAFETY",
    );

    // Negative 2: retired `manages` keyword is rejected at parse time
    check_rejected(
        &dir,
        "neg_struct_manages",
        r#"
struct Bad {
    manages buf: Vec<u8>
}

fn main() -> i32 {
    return 0
}
"#,
        "E-PARSE-RETIRED-MANAGES",
    );
}

#[test]
fn reborrow_mut_field_behind_mut_ref_native_and_safety() {
    let dir = temp_dir("reborrow-mut-field");
    let pos_src = r#"
struct Session<@a> {
    bytes: Vec<u8>,
    pointer: i32~a,
}

fn make_session<@a>(pointer: i32~a) -> Session<@a> {
    var bytes: Vec<u8> = Vec.new();
    let _ = bytes.reserve(2);
    bytes.push(65u8);
    return Session::<@a> { bytes: bytes, pointer: pointer };
}

fn main() -> i32 {
    var n: i32 = 32;
    var extra: i32 = 0;
    if true {
        var s = make_session(n~);
        let sref = s~;
        let p = sref.pointer;
        p.* += 10;
        if s.bytes.len() == 1 {
            extra = 1;
        }
    }
    return n + extra;
}
"#;
    let entry = write_source(&dir, "pos.zil", pos_src);
    let code = build_and_run_dual(&dir, &entry);
    // 42 + 1 = 43
    assert_eq!(code, 43);

    // Negative 1: moving an OWNED `Vec<u8>` out of `Session~` must STILL be rejected
    check_rejected(
        &dir,
        "neg_move_owned_from_borrowed",
        r#"
struct Session<@a> {
    bytes: Vec<u8>,
    pointer: i32~a,
}

fn steal<@a>(session: Session<@a>~) -> Vec<u8> {
    return session.bytes;
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-SAFETY",
    );

    // Negative 2: exclusively reborrowing `i32~` field through SHARED `Session^` must be rejected
    check_rejected(
        &dir,
        "neg_mut_reborrow_through_shared",
        r#"
struct Session<@a> {
    bytes: Vec<u8>,
    pointer: i32~a,
}

fn bad<@a>(session: Session<@a>^) {
    let p = session.pointer;
    p.* += 1;
}

fn main() -> i32 {
    return 0;
}
"#,
        "E-SAFETY",
    );
}

#[test]
fn closure_reborrow_mut_capture_native_and_fnmut_escape_rejection() {
    let dir = temp_dir("closure-reborrow-mut");
    let pos_src = r#"
struct Packet {
    data: Vec<u8>,
    n: i32,
}

fn main() -> i32 {
    var packet = Packet { data: Vec.new(), n: 10 };
    packet.data.push(1u8);
    let target = packet~;
    var reset = () -> () => {
        var fresh: Vec<u8> = Vec.new();
        fresh.push(2u8);
        fresh.push(3u8);
        target.* = Packet { data: fresh, n: 40 };
    };
    reset();
    let extra: i32 = if packet.data.len() == 2 { 2 } else { 0 };
    return packet.n + extra;
}
"#;
    let entry = write_source(&dir, "pos.zil", pos_src);
    let code = build_and_run_dual(&dir, &entry);
    // 40 + 2 = 42
    assert_eq!(code, 42);

    // Negative 1 (P0 soundness): `FnMut` capturing `i32~a` by move cannot escape it into outliving `Holder<@a>~`
    check_rejected(
        &dir,
        "neg_fnmut_exclusive_capture_escape",
        r#"
struct Holder<@a> {
    pointer: i32~a,
}

fn hold<@a>(pointer: i32~a) -> Holder<@a> {
    return Holder::<@a> { pointer: pointer };
}

fn make<@a>(holder: Holder<@a>~, other: i32~a) -> #Fn~() -> i32 {
    return move () => {
        holder.pointer = other;
        return 0;
    };
}

fn main() -> i32 {
    var a: i32 = 20;
    var b: i32 = 22;
    var holder = hold(a~);
    var f = make(holder~, b~);
    f();
    return f();
}
"#,
        "E-SAFETY",
    );

    // Negative 2: reading `packet.n` while `reset` (holding `target.*~`) is still live and called later
    check_rejected(
        &dir,
        "neg_closure_reborrow_conflict",
        r#"
struct Packet {
    data: Vec<u8>,
    n: i32,
}

fn main() -> i32 {
    var packet = Packet { data: Vec.new(), n: 10 };
    let target = packet~;
    var reset = () -> () => {
        target.* = Packet { data: Vec.new(), n: 40 };
    };
    let conflict = packet.n;
    reset();
    return conflict;
}
"#,
        "E-SAFETY",
    );
}
