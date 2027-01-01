//! End-to-end CLI tests for `zil test` discovery, exit-code semantics,
//! failure reporting, and preservation of ordinary `--entry` behavior (Issue #333).

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "zil-test-cmd-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn zil_bin() -> &'static str {
    env!("CARGO_BIN_EXE_zil")
}

fn lock_project(dir: &Path) {
    let out = Command::new(zil_bin())
        .args(["lock"])
        .arg(dir)
        .output()
        .expect("run zil lock");
    assert!(
        out.status.success(),
        "zil lock failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_zil_test(dir: &Path, extra_args: &[&str]) -> std::process::Output {
    Command::new(zil_bin())
        .arg("test")
        .arg(dir)
        .args(extra_args)
        .output()
        .expect("run zil test")
}

fn extract_json_outcomes(json: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = json;
    while let Some(name_pos) = rest.find("\"name\":\"") {
        rest = &rest[name_pos + "\"name\":\"".len()..];
        let Some(name_end) = rest.find('"') else {
            break;
        };
        let name = rest[..name_end].to_owned();
        rest = &rest[name_end + 1..];
        let Some(out_pos) = rest.find("\"outcome\":\"") else {
            break;
        };
        rest = &rest[out_pos + "\"outcome\":\"".len()..];
        let Some(out_end) = rest.find('"') else {
            break;
        };
        let outcome = rest[..out_end].to_owned();
        rest = &rest[out_end + 1..];
        out.push((name, outcome));
    }
    out
}

#[test]
fn test_discovery_and_exit_code_semantics_matrix() {
    let dir = Scratch::new("repro-333");
    dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
    dir.write(
        "main.zil",
        "\
fn test_zero() -> i32 { return 0; }
fn test_seven() -> i32 { return 7; }
fn test_wide() -> i32 { return 256; }
#[test]
fn test_no() -> bool { return false; }
#[test]
fn test_yes() -> bool { return true; }
#[test]
fn by_attribute() -> bool { return true; }
",
    );
    lock_project(&dir.0);

    let expected = vec![
        ("test_zero".to_owned(), "pass".to_owned()),
        ("test_seven".to_owned(), "exit:7".to_owned()),
        ("test_wide".to_owned(), "exit:1".to_owned()),
        ("test_no".to_owned(), "exit:1".to_owned()),
        ("test_yes".to_owned(), "pass".to_owned()),
        ("by_attribute".to_owned(), "pass".to_owned()),
    ];

    for backend in [None, Some("clang")] {
        let mut json_args = vec!["--json"];
        let mut human_args = vec!["--color", "never"];
        if let Some(b) = backend {
            json_args.extend(["--backend", b]);
            human_args.extend(["--backend", b]);
        }

        let json_res = run_zil_test(&dir.0, &json_args);
        assert_eq!(
            json_res.status.code(),
            Some(1),
            "backend={backend:?} json must exit 1: {json_res:?}"
        );
        let json_out = String::from_utf8(json_res.stdout).unwrap();
        assert!(json_out.contains("\"status\":\"Fail\""), "{json_out}");
        assert!(json_out.contains("\"passed\":3,\"total\":6"), "{json_out}");
        assert_eq!(
            extract_json_outcomes(&json_out),
            expected,
            "backend={backend:?} json={json_out}"
        );

        let human_res = run_zil_test(&dir.0, &human_args);
        assert_eq!(
            human_res.status.code(),
            Some(1),
            "backend={backend:?} human must exit 1: {human_res:?}"
        );
        let human_err = String::from_utf8(human_res.stderr).unwrap();
        assert!(
            human_err.contains("PASS ") && human_err.contains("::test_zero\n"),
            "{human_err}"
        );
        assert!(human_err.contains("::test_seven (exit:7)\n"), "{human_err}");
        assert!(human_err.contains("::test_wide (exit:1)\n"), "{human_err}");
        assert!(human_err.contains("::test_no (exit:1)\n"), "{human_err}");
        assert!(human_err.contains("::test_yes\n"), "{human_err}");
        assert!(human_err.contains("::by_attribute\n"), "{human_err}");
        assert!(human_err.contains("3/6 tests passed"), "{human_err}");
    }
}

#[test]
fn zil_test_unit_pass_and_trap_failure() {
    let dir = Scratch::new("unit-trap");
    dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
    dir.write(
        "main.zil",
        "\
fn zero() -> i32 { return 0; }

#[test]
fn unit_implicit() {
    let x = 2 + 2;
    let _ = x;
}

#[test]
fn unit_explicit() -> () {
    return ();
}

#[test]
fn unit_trap() {
    let _ = 1 / zero();
}
",
    );
    lock_project(&dir.0);

    let res = run_zil_test(&dir.0, &["--json"]);
    assert_eq!(res.status.code(), Some(1), "{res:?}");
    let out = String::from_utf8(res.stdout).unwrap();
    assert!(out.contains("\"status\":\"Fail\""), "{out}");
    assert!(out.contains("\"passed\":2,\"total\":3"), "{out}");
    let outcomes = extract_json_outcomes(&out);
    assert_eq!(outcomes.len(), 3, "{out}");
    assert_eq!(outcomes[0], ("unit_implicit".into(), "pass".into()));
    assert_eq!(outcomes[1], ("unit_explicit".into(), "pass".into()));
    assert_eq!(outcomes[2].0, "unit_trap");
    assert_ne!(outcomes[2].1, "pass", "trapping unit test must fail: {out}");
    assert!(
        outcomes[2].1.starts_with("exit:"),
        "trapping unit test must report exit/signal failure: {out}"
    );
}

#[test]
fn zil_test_integer_widths_and_wide_nonzero_never_wrap_to_zero() {
    let dir = Scratch::new("int-widths");
    dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
    dir.write(
        "main.zil",
        "\
#[test] fn i8_zero() -> i8 { return 0i8; }
#[test] fn i8_small() -> i8 { return 5i8; }
#[test] fn i8_neg() -> i8 { return -1i8; }
#[test] fn i8_min() -> i8 { return -128i8; }
#[test] fn u8_zero() -> u8 { return 0u8; }
#[test] fn u8_max_small() -> u8 { return 125u8; }
#[test] fn u8_clamp_126() -> u8 { return 126u8; }
#[test] fn u8_255() -> u8 { return 255u8; }
#[test] fn i16_256() -> i16 { return 256i16; }
#[test] fn i32_small() -> i32 { return 4; }
#[test] fn i32_neg() -> i32 { return -1; }
#[test] fn u32_256() -> u32 { return 256u32; }
#[test] fn i64_zero() -> i64 { return 0i64; }
#[test] fn i64_small() -> i64 { return 9i64; }
#[test] fn i64_256() -> i64 { return 256i64; }
#[test] fn i64_neg() -> i64 { return -1i64; }
#[test] fn i64_hi32() -> i64 { return 4294967296i64; }
#[test] fn i64_hi32_plus_7() -> i64 { return 4294967303i64; }
#[test] fn u64_zero() -> u64 { return 0u64; }
#[test] fn u64_hi32() -> u64 { return 4294967296u64; }
#[test] fn isize_neg() -> isize { return -1isize; }
#[test] fn usize_256() -> usize { return 256usize; }
",
    );
    lock_project(&dir.0);

    let res = run_zil_test(&dir.0, &["--json"]);
    assert_eq!(res.status.code(), Some(1), "{res:?}");
    let out = String::from_utf8(res.stdout).unwrap();
    let expected = vec![
        ("i8_zero".into(), "pass".into()),
        ("i8_small".into(), "exit:5".into()),
        ("i8_neg".into(), "exit:1".into()),
        ("i8_min".into(), "exit:1".into()),
        ("u8_zero".into(), "pass".into()),
        ("u8_max_small".into(), "exit:125".into()),
        ("u8_clamp_126".into(), "exit:1".into()),
        ("u8_255".into(), "exit:1".into()),
        ("i16_256".into(), "exit:1".into()),
        ("i32_small".into(), "exit:4".into()),
        ("i32_neg".into(), "exit:1".into()),
        ("u32_256".into(), "exit:1".into()),
        ("i64_zero".into(), "pass".into()),
        ("i64_small".into(), "exit:9".into()),
        ("i64_256".into(), "exit:1".into()),
        ("i64_neg".into(), "exit:1".into()),
        ("i64_hi32".into(), "exit:1".into()),
        ("i64_hi32_plus_7".into(), "exit:1".into()),
        ("u64_zero".into(), "pass".into()),
        ("u64_hi32".into(), "exit:1".into()),
        ("isize_neg".into(), "exit:1".into()),
        ("usize_256".into(), "exit:1".into()),
    ];
    assert_eq!(extract_json_outcomes(&out), expected, "{out}");
    assert!(out.contains("\"passed\":4,\"total\":22"), "{out}");
}

#[test]
fn zil_test_error_union_return_semantics() {
    let dir = Scratch::new("error-union");
    dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
    dir.write(
        "main.zil",
        "\
#[test] fn res_unit_ok() -> ()!i32 { return .ok(()); }
#[test] fn res_unit_err() -> ()!i32 { return .err(42); }
#[test] fn res_bool_ok_true() -> bool!i32 { return .ok(true); }
#[test] fn res_bool_ok_false() -> bool!i32 { return .ok(false); }
#[test] fn res_bool_err() -> bool!i32 { return .err(0); }
#[test] fn res_i32_ok_zero() -> i32!i32 { return .ok(0); }
#[test] fn res_i32_ok_seven() -> i32!i32 { return .ok(7); }
#[test] fn res_i32_ok_wide() -> i32!i32 { return .ok(256); }
#[test] fn res_i32_err() -> i32!i32 { return .err(0); }
#[test] fn res_i64_ok_hi32() -> i64!i32 { return .ok(4294967296i64); }
",
    );
    lock_project(&dir.0);

    let res = run_zil_test(&dir.0, &["--json"]);
    assert_eq!(res.status.code(), Some(1), "{res:?}");
    let out = String::from_utf8(res.stdout).unwrap();
    let expected = vec![
        ("res_unit_ok".into(), "pass".into()),
        ("res_unit_err".into(), "exit:1".into()),
        ("res_bool_ok_true".into(), "pass".into()),
        ("res_bool_ok_false".into(), "exit:1".into()),
        ("res_bool_err".into(), "exit:1".into()),
        ("res_i32_ok_zero".into(), "pass".into()),
        ("res_i32_ok_seven".into(), "exit:7".into()),
        ("res_i32_ok_wide".into(), "exit:1".into()),
        ("res_i32_err".into(), "exit:1".into()),
        ("res_i64_ok_hi32".into(), "exit:1".into()),
    ];
    assert_eq!(extract_json_outcomes(&out), expected, "{out}");
    assert!(out.contains("\"passed\":3,\"total\":10"), "{out}");
}

#[test]
fn zil_test_sole_attribute_dedup_and_manifest_tests_file() {
    let dir = Scratch::new("attr-dedup");
    dir.write(
        "Zil.toml",
        "[package]\nroot = \"main.zil\"\ntests = [\"suite.zil\"]\n",
    );
    dir.write("main.zil", "pub fn answer() -> i32 { return 42; }\n");
    dir.write(
        "suite.zil",
        "\
import main;

fn test_helper(x: i32) -> i32 { return x + 1; }
fn test_generic<T>(v: T) -> T { return v; }

#[test]
fn sole_attribute_check() -> bool {
    return main.answer() == 42;
}

#[test]
fn test_both_attr_and_prefix() -> bool {
    return test_helper(41) == 42 && test_generic(7) == 7;
}
",
    );
    lock_project(&dir.0);

    let res = run_zil_test(&dir.0, &["--json"]);
    assert_eq!(res.status.code(), Some(0), "{res:?}");
    let out = String::from_utf8(res.stdout).unwrap();
    assert!(out.contains("\"status\":\"Pass\""), "{out}");
    assert!(out.contains("\"passed\":2,\"total\":2"), "{out}");
    assert_eq!(
        extract_json_outcomes(&out),
        vec![
            ("sole_attribute_check".into(), "pass".into()),
            ("test_both_attr_and_prefix".into(), "pass".into()),
        ],
        "{out}"
    );
}

#[test]
fn zil_test_rejects_invalid_signatures_and_unsupported_return_types() {
    // 1. #[test] with parameters -> E-TEST-SIGNATURE at discovery.
    {
        let dir = Scratch::new("bad-param");
        dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
        dir.write(
            "main.zil",
            "#[test]\nfn takes_arg(x: i32) -> bool { return x == 0; }\n",
        );
        lock_project(&dir.0);
        let res = run_zil_test(&dir.0, &["--json"]);
        assert_eq!(res.status.code(), Some(1), "{res:?}");
        let out = String::from_utf8(res.stdout).unwrap();
        assert!(out.contains("E-TEST-SIGNATURE"), "{out}");
    }

    // 2. #[test] with generic parameters -> E-TEST-SIGNATURE at discovery.
    {
        let dir = Scratch::new("bad-generic");
        dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
        dir.write(
            "main.zil",
            "#[test]\nfn generic_test<T>() -> bool { return true; }\n",
        );
        lock_project(&dir.0);
        let res = run_zil_test(&dir.0, &["--json"]);
        assert_eq!(res.status.code(), Some(1), "{res:?}");
        let out = String::from_utf8(res.stdout).unwrap();
        assert!(out.contains("E-TEST-SIGNATURE"), "{out}");
    }

    // 3. #[test] with unsupported direct and ErrorUnion return types -> compile-failed + E-TEST-SIGNATURE.
    {
        let dir = Scratch::new("bad-ret");
        dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
        dir.write(
            "main.zil",
            "\
struct Boxed { v: i32 }
#[test] fn ret_float() -> f64 { return 1.5; }
#[test] fn ret_struct() -> Boxed { return Boxed { v: 1 }; }
#[test] fn ret_err_float() -> f64!i32 { return .ok(1.5); }
",
        );
        lock_project(&dir.0);
        let res = run_zil_test(&dir.0, &["--json"]);
        assert_eq!(res.status.code(), Some(1), "{res:?}");
        let out = String::from_utf8(res.stdout).unwrap();
        assert!(out.contains("\"status\":\"Fail\""), "{out}");
        assert!(out.contains("\"passed\":0,\"total\":3"), "{out}");
        assert!(out.contains("E-TEST-SIGNATURE"), "{out}");
        assert_eq!(
            extract_json_outcomes(&out),
            vec![
                ("ret_float".into(), "compile-failed".into()),
                ("ret_struct".into(), "compile-failed".into()),
                ("ret_err_float".into(), "compile-failed".into()),
            ],
            "{out}"
        );
    }
}

#[test]
fn zil_test_empty_selection_timeout_and_compile_failure() {
    // 1. Zero tests -> E-TEST-EMPTY.
    {
        let dir = Scratch::new("empty");
        dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
        dir.write("main.zil", "fn main() -> i32 { return 0; }\n");
        lock_project(&dir.0);
        let res = run_zil_test(&dir.0, &["--json"]);
        assert_eq!(res.status.code(), Some(1), "{res:?}");
        let out = String::from_utf8(res.stdout).unwrap();
        assert!(out.contains("E-TEST-EMPTY"), "{out}");
    }

    // 2. Timeout -> non-zero exit, timeout outcome in both JSON and human output.
    {
        let dir = Scratch::new("timeout");
        dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
        dir.write(
            "main.zil",
            "#[test]\nfn hangs() -> i32 { while true {} return 0; }\n",
        );
        lock_project(&dir.0);

        let json_res = run_zil_test(&dir.0, &["--test-timeout-ms", "150", "--json"]);
        assert_eq!(json_res.status.code(), Some(1), "{json_res:?}");
        let json_out = String::from_utf8(json_res.stdout).unwrap();
        assert_eq!(
            extract_json_outcomes(&json_out),
            vec![("hangs".into(), "timeout".into())],
            "{json_out}"
        );

        let human_res = run_zil_test(&dir.0, &["--test-timeout-ms", "150", "--color", "never"]);
        assert_eq!(human_res.status.code(), Some(1), "{human_res:?}");
        let human_err = String::from_utf8(human_res.stderr).unwrap();
        assert!(human_err.contains("::hangs (timeout)\n"), "{human_err}");
    }

    // 3. Compile failure (type error) -> compile-failed and non-zero exit.
    {
        let dir = Scratch::new("compile-fail");
        dir.write("Zil.toml", "[package]\nroot = \"main.zil\"\n");
        dir.write(
            "main.zil",
            "#[test]\nfn type_err() -> i32 { return true; }\n",
        );
        lock_project(&dir.0);

        let res = run_zil_test(&dir.0, &["--json"]);
        assert_eq!(res.status.code(), Some(1), "{res:?}");
        let out = String::from_utf8(res.stdout).unwrap();
        assert_eq!(
            extract_json_outcomes(&out),
            vec![("type_err".into(), "compile-failed".into())],
            "{out}"
        );
    }
}

#[test]
fn ordinary_entry_behavior_is_unchanged() {
    let dir = Scratch::new("entry-unchanged");
    let src = dir.write(
        "main.zil",
        "\
fn compute() -> i32 { return 7; }
fn flag_true() -> bool { return true; }
fn main() -> i32 { return 7; }
",
    );

    // Ordinary --entry compute prints 7 and exits 0.
    let custom = Command::new(zil_bin())
        .arg("run")
        .arg(&src)
        .args(["--entry", "compute"])
        .output()
        .expect("run custom entry");
    assert_eq!(custom.status.code(), Some(0), "{custom:?}");
    assert_eq!(String::from_utf8(custom.stdout).unwrap().trim(), "7");

    // Ordinary --entry flag_true preserves existing zext(bool) exit status (1).
    let flag = Command::new(zil_bin())
        .arg("run")
        .arg(&src)
        .args(["--entry", "flag_true"])
        .output()
        .expect("run bool custom entry");
    assert_eq!(flag.status.code(), Some(1), "{flag:?}");

    // Ordinary main returns exit status 7 without printing.
    let main_run = Command::new(zil_bin())
        .arg("run")
        .arg(&src)
        .output()
        .expect("run main");
    assert_eq!(main_run.status.code(), Some(7), "{main_run:?}");
    assert!(main_run.stdout.is_empty());
}

#[test]
fn ordinary_application_fixture_passes_zil_test() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let fixture = repo_root.join("tests/language-readiness/ordinary-application");
    let scratch = Scratch::new("ordinary-app");
    for rel in [
        "app/Zil.toml",
        "app/main.zil",
        "app/checks.zil",
        "model/Zil.toml",
        "model/records.zil",
    ] {
        let content =
            fs::read_to_string(fixture.join(rel)).expect("read ordinary-application file");
        scratch.write(rel, &content);
    }
    let app_dir = scratch.0.join("app");
    lock_project(&app_dir);

    let res = run_zil_test(&app_dir, &["--json"]);
    assert_eq!(res.status.code(), Some(0), "{res:?}");
    let out = String::from_utf8(res.stdout).unwrap();
    assert_eq!(
        extract_json_outcomes(&out),
        vec![
            ("inventory_pipeline".into(), "pass".into()),
            ("complete_integer_identity".into(), "pass".into()),
        ],
        "{out}"
    );
}
