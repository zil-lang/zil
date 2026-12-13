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
