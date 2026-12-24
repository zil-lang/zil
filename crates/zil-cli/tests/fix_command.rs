use std::fs;
use std::process::Command;

#[test]
fn zil_fix_migrates_file_check_stdout_and_write() {
    let dir = std::env::temp_dir().join(format!("zil-fix-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let file = dir.join("sample.zil");
    let original = "fn add_ref<T: Transfer + Sync>(x: i32^, y: i32) -> i32!E {\n    if y > 0 {\n        return error_ok(x.* + y);\n    }\n    return error_err(E {});\n}\n";
    fs::write(&file, original).expect("write sample.zil");

    let bin = env!("CARGO_BIN_EXE_zil");

    // 1. --check reports NeedsFix (exit code 1) without mutating the file.
    let check_out = Command::new(bin)
        .args(["fix", "--check", "--json"])
        .arg(&file)
        .output()
        .expect("run zil fix --check");
    assert_eq!(check_out.status.code(), Some(1));
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_stdout.contains("\"status\":\"NeedsFix\""),
        "{check_stdout}"
    );
    assert_eq!(fs::read_to_string(&file).expect("read"), original);

    // 2. Default mode prints migrated source to stdout without mutating the file.
    let preview_out = Command::new(bin)
        .args(["fix"])
        .arg(&file)
        .output()
        .expect("run zil fix preview");
    assert!(preview_out.status.success(), "{preview_out:?}");
    let migrated = String::from_utf8_lossy(&preview_out.stdout);
    assert!(
        migrated.contains("fn add_ref<T: Send + Share>(x: i32^, y: i32) -> i32!E"),
        "{migrated}"
    );
    assert!(migrated.contains("return .ok(x.* + y);"), "{migrated}");
    assert!(migrated.contains("return .err(E {});"), "{migrated}");
    assert_eq!(fs::read_to_string(&file).expect("read"), original);

    // 3. --write updates the file in place.
    let write_out = Command::new(bin)
        .args(["fix", "--write"])
        .arg(&file)
        .output()
        .expect("run zil fix --write");
    assert!(write_out.status.success(), "{write_out:?}");
    assert_eq!(fs::read_to_string(&file).expect("read"), migrated.as_ref());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zil_fix_from_09_migrates_legacy_syntax_and_is_idempotent() {
    let dir = std::env::temp_dir().join(format!("zil-fix-09-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let file = dir.join("legacy09.zil");
    let original = concat!(
        "fn apply<F: Fn(i32) -> i32, G: FnMut(i32) -> i32, H: FnOnce(i32) -> i32>(f: F, var g: G, h: H) -> impl Fn(i32) -> i32 {\n",
        "    let x = f(1);\n",
        "    match x {\n",
        "        0 => { return (n: i32) => n; }\n",
        "        _ => { return (n: i32) => n + 1; }\n",
        "    }\n",
        "}\n",
    );
    fs::write(&file, original).expect("write legacy09.zil");

    let bin = env!("CARGO_BIN_EXE_zil");

    let check_out = Command::new(bin)
        .args(["fix", "--from-09", "--check", "--json"])
        .arg(&file)
        .output()
        .expect("run zil fix --from-09 --check");
    assert_eq!(check_out.status.code(), Some(1));
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_stdout.contains("\"status\":\"NeedsFix\""),
        "{check_stdout}"
    );

    let write_out = Command::new(bin)
        .args(["fix", "--from-09", "--write"])
        .arg(&file)
        .output()
        .expect("run zil fix --from-09 --write");
    assert!(write_out.status.success(), "{write_out:?}");

    let migrated = fs::read_to_string(&file).expect("read migrated");
    assert!(migrated.contains("F: Fn^(i32) -> i32"), "{migrated}");
    assert!(migrated.contains("G: Fn~(i32) -> i32"), "{migrated}");
    assert!(migrated.contains("H: Fn(i32) -> i32"), "{migrated}");
    assert!(migrated.contains("-> #Fn^(i32) -> i32"), "{migrated}");
    assert!(migrated.contains("x match {"), "{migrated}");
    assert!(!migrated.contains("FnMut"), "{migrated}");
    assert!(!migrated.contains("FnOnce"), "{migrated}");
    assert!(!migrated.contains("-> impl "), "{migrated}");

    // Second pass with default `zil fix --check` (0.10 mode) must be a no-op!
    let recheck = Command::new(bin)
        .args(["fix", "--check", "--json"])
        .arg(&file)
        .output()
        .expect("recheck migrated file");
    assert!(recheck.status.success(), "{recheck:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zil_fix_from_09_preserves_comments_and_spaced_fn() {
    let dir = std::env::temp_dir().join(format!("zil-fix-09-comments-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let file = dir.join("comments09.zil");
    let original = concat!(
        "fn run<F: Fn (i32) -> i32, G: Fn /* keep_fn_c */ (i32) -> i32>(f: F, g: G) -> impl /* keep_impl_c */ Fn (i32) -> i32 {\n",
        "    let x = f(g(1));\n",
        "    let y = match /* keep_before */ x /* keep_after */ {\n",
        "        0 => 1,\n",
        "        _ => 2,\n",
        "    };\n",
        "    match/* tight_c */y {\n",
        "        1 => { return (n: i32) => n; }\n",
        "        _ => { return (n: i32) => n + 1; }\n",
        "    }\n",
        "}\n",
    );
    fs::write(&file, original).expect("write comments09.zil");

    let bin = env!("CARGO_BIN_EXE_zil");
    let write_out = Command::new(bin)
        .args(["fix", "--from-09", "--write"])
        .arg(&file)
        .output()
        .expect("run zil fix --from-09 --write");
    assert!(write_out.status.success(), "{write_out:?}");

    let migrated = fs::read_to_string(&file).expect("read migrated");
    assert!(migrated.contains("F: Fn^ (i32) -> i32"), "{migrated}");
    assert!(
        migrated.contains("G: Fn^ /* keep_fn_c */ (i32) -> i32"),
        "{migrated}"
    );
    assert!(migrated.contains("/* keep_impl_c */"), "{migrated}");
    assert!(migrated.contains("#Fn^ (i32) -> i32"), "{migrated}");
    assert!(
        migrated.contains("/* keep_before */ x match /* keep_after */ {"),
        "{migrated}"
    );
    assert!(migrated.contains("/* tight_c */y match {"), "{migrated}");

    // Must parse cleanly as valid ZIL 0.10 and be idempotent on `zil fix --check`.
    let recheck = Command::new(bin)
        .args(["fix", "--check", "--json"])
        .arg(&file)
        .output()
        .expect("recheck migrated comments file");
    assert!(recheck.status.success(), "{recheck:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zil_fix_from_09_preserves_match_expression_precedence() {
    let dir = std::env::temp_dir().join(format!("zil-fix-09-prec-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let file = dir.join("prec09.zil");
    let original = concat!(
        "fn calc(x: i32, flag: bool) -> i32 {\n",
        "    let a = 10 + match x { 0 => 1, _ => 2 };\n",
        "    let b = match x { 0 => 3, _ => 4 } + 20;\n",
        "    let c = (match x { 0 => 5, _ => 6 }) + 30;\n",
        "    let d = !match flag { true => false, false => true };\n",
        "    let e = match x { 0 => 7, _ => 8 };\n",
        "    if d { return a + b + c + e; }\n",
        "    return 0;\n",
        "}\n",
        "fn main() -> i32 {\n",
        "    // a=11, b=23, c=35, d=true, e=7 => 76\n",
        "    if calc(0, true) != 76 { return 1; }\n",
        "    // a=12, b=24, c=36, d=false, e=8 => 0\n",
        "    if calc(1, false) != 0 { return 2; }\n",
        "    return 0;\n",
        "}\n",
    );
    fs::write(&file, original).expect("write prec09.zil");

    let bin = env!("CARGO_BIN_EXE_zil");
    let write_out = Command::new(bin)
        .args(["fix", "--from-09", "--write"])
        .arg(&file)
        .output()
        .expect("run zil fix --from-09 --write");
    assert!(write_out.status.success(), "{write_out:?}");

    let migrated = fs::read_to_string(&file).expect("read migrated");
    assert!(
        migrated.contains("let a = 10 + (x match { 0 => 1, _ => 2 });"),
        "{migrated}"
    );
    assert!(
        migrated.contains("let b = (x match { 0 => 3, _ => 4 }) + 20;"),
        "{migrated}"
    );
    assert!(
        migrated.contains("let c = (x match { 0 => 5, _ => 6 }) + 30;"),
        "{migrated}"
    );
    assert!(
        migrated.contains("let d = !(flag match { true => false, false => true });"),
        "{migrated}"
    );
    assert!(
        migrated.contains("let e = x match { 0 => 7, _ => 8 };"),
        "{migrated}"
    );

    // Must be idempotent and compile+check cleanly as ZIL 0.10.
    let recheck = Command::new(bin)
        .args(["fix", "--check", "--json"])
        .arg(&file)
        .output()
        .expect("recheck migrated precedence file");
    assert!(recheck.status.success(), "{recheck:?}");

    let check_zil = Command::new(bin)
        .args(["check"])
        .arg(&file)
        .output()
        .expect("zil check migrated precedence file");
    assert!(
        check_zil.status.success(),
        "zil check failed on migrated file:\n{}\nstdout: {}\nstderr: {}",
        migrated,
        String::from_utf8_lossy(&check_zil.stdout),
        String::from_utf8_lossy(&check_zil.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zil_fix_migrates_all_09_block_and_label_patterns_and_rejects_broken() {
    let dir = std::env::temp_dir().join(format!("zil-fix-09-full-matrix-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let bin = env!("CARGO_BIN_EXE_zil");

    let cases: &[(&str, &str, &str)] = &[
        (
            "void_type",
            "fn helper() -> void {\n    return ();\n}\nfn main() -> i32 {\n    helper();\n    return 0;\n}\n",
            "fn helper() -> ()",
        ),
        (
            "fn_arrow_block",
            "fn f() -> i32 => {\n    return 42;\n}\nfn main() -> i32 => {\n    return f();\n}\n",
            "fn f() -> i32 {",
        ),
        (
            "comptime_yield_single_and_multiline",
            "fn main() -> i32 {\n    let a = #{ yield 20; };\n    let b = #{\n        let k = 22;\n        yield k;\n    };\n    return a + b;\n}\n",
            "let a = #{ 20 };",
        ),
        (
            "continue_label",
            "fn main() -> i32 {\n    var i = 0;\n    outer: loop {\n        i += 1;\n        if i < 3 {\n            continue outer;\n        }\n        break;\n    }\n    return i;\n}\n",
            "continue :outer;",
        ),
        (
            "break_label",
            "fn main() -> i32 {\n    outer: loop {\n        loop {\n            break outer;\n        }\n    }\n    return 42;\n}\n",
            "break :outer;",
        ),
        (
            "newline_terminated_stmts_records_and_seps",
            concat!(
                "struct Pair {\n",
                "    a: i32;\n",
                "    b: i32\n",
                "}\n",
                "enum Kind {\n",
                "    One;\n",
                "    Two\n",
                "}\n",
                "const BASE: i32 = 10\n",
                "fn make_pair() -> Pair {\n",
                "    let p: Pair = { a: BASE, b: 32 }\n",
                "    return p\n",
                "}\n",
                "fn main() -> i32 {\n",
                "    let p = make_pair()\n",
                "    let k = Kind.One()\n",
                "    let extra = match k {\n",
                "        Kind.One() => 0;\n",
                "        Kind.Two() => 1\n",
                "    }\n",
                "    return p.a + p.b + extra\n",
                "}\n",
            ),
            "let p: Pair = .{ a: BASE, b: 32 };",
        ),
    ];

    for &(name, src, expected_substr) in cases {
        for &(mode_tag, use_from_09) in &[("default", false), ("from09", true)] {
            let file = dir.join(format!("{name}_{mode_tag}.zil"));
            fs::write(&file, src).expect("write legacy fixture");

            let mut fix_cmd = Command::new(bin);
            fix_cmd.arg("fix");
            if use_from_09 {
                fix_cmd.arg("--from-09");
            }
            let fix_out = fix_cmd
                .arg("--write")
                .arg(&file)
                .output()
                .expect("run zil fix --write");
            assert!(
                fix_out.status.success(),
                "{name} ({mode_tag}): zil fix --write failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&fix_out.stdout),
                String::from_utf8_lossy(&fix_out.stderr)
            );

            let migrated = fs::read_to_string(&file).expect("read migrated");
            assert_ne!(
                migrated, src,
                "{name} ({mode_tag}): zil fix --write returned success without changing legacy source"
            );
            assert!(
                migrated.contains(expected_substr),
                "{name} ({mode_tag}): expected `{expected_substr}` in migrated output:\n{migrated}"
            );

            // Idempotency check in strict 0.10 mode.
            let recheck = Command::new(bin)
                .args(["fix", "--check", "--json"])
                .arg(&file)
                .output()
                .expect("run zil fix --check");
            assert!(
                recheck.status.success(),
                "{name} ({mode_tag}): migrated file not idempotent:\n{migrated}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&recheck.stdout),
                String::from_utf8_lossy(&recheck.stderr)
            );

            // Real compiler check (`zil check` runs full parse + typeck + solve + zil-check!).
            let check_zil = Command::new(bin)
                .args(["check"])
                .arg(&file)
                .output()
                .expect("run zil check");
            assert!(
                check_zil.status.success(),
                "{name} ({mode_tag}): zil check failed on migrated source:\n{migrated}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&check_zil.stdout),
                String::from_utf8_lossy(&check_zil.stderr)
            );
        }
    }

    // Broken un-migratable input MUST fail with non-zero status (never silently succeed).
    let broken = dir.join("broken.zil");
    fs::write(&broken, "fn broken( {\n").expect("write broken");
    let bad_out = Command::new(bin)
        .args(["fix", "--write"])
        .arg(&broken)
        .output()
        .expect("run zil fix on broken file");
    assert!(
        !bad_out.status.success(),
        "zil fix --write MUST fail on broken syntax, got success: {:?}",
        bad_out
    );

    let _ = fs::remove_dir_all(&dir);
}
