//! Backend, cache-hash, structured-LLVM-API preflight, and driver discovery tests
//! for `zil test` harness semantics (Issue #333).

use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
use zil_backend_llvm::{preflight_structured_ir, prepare_verified_body_units_with_options};
use zil_driver::{CompileOptions, discover_tests_report, verify_body_program};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "zil-test-harness-drv-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn discover_tests_preserves_order_deduplicates_and_rejects_bad_test_attrs() {
    let dir = Scratch::new("discover");
    let valid = dir.write(
        "valid.zil",
        "\
extern \"C\" fn test_extern() -> i32;
fn test_helper(x: i32) -> i32 { return x; }
fn test_generic_helper<T>(x: T) -> T { return x; }
fn test_legacy() -> i32 { return 0; }
#[test]
fn test_both() -> bool { return true; }
#[test]
fn by_attr() -> bool { return true; }
",
    );
    let names = discover_tests_report(&valid, &CompileOptions::default())
        .expect("valid discovery must succeed");
    assert_eq!(names, vec!["test_legacy", "test_both", "by_attr"]);

    let bad_extern = dir.write("bad_extern.zil", "#[test]\nextern \"C\" fn ext() -> i32;\n");
    let err = discover_tests_report(&bad_extern, &CompileOptions::default())
        .expect_err("extern #[test] must fail");
    assert!(
        err.diagnostics.iter().any(|d| d.code == "E-TEST-SIGNATURE"),
        "{:?}",
        err.diagnostics
    );

    let bad_method = dir.write(
        "bad_method.zil",
        "struct S { x: i32 }\nimpl S { #[test] fn m() -> bool { return true; } }\n",
    );
    let err = discover_tests_report(&bad_method, &CompileOptions::default())
        .expect_err("impl method #[test] must fail");
    assert!(
        err.diagnostics.iter().any(|d| d.code == "E-TEST-SIGNATURE"),
        "{:?}",
        err.diagnostics
    );
}

#[test]
fn test_harness_distinguishes_unit_body_fingerprint_and_passes_llvm_api_preflight() {
    let src = "\
fn test_unit() { let _ = 1; }
fn test_bool() -> bool { return true; }
fn test_i8() -> i8 { return 5i8; }
fn test_u8() -> u8 { return 255u8; }
fn test_i16() -> i16 { return 256i16; }
fn test_i32() -> i32 { return 7; }
fn test_i64() -> i64 { return 4294967296i64; }
fn test_u64() -> u64 { return 4294967296u64; }
fn test_res_unit() -> ()!i32 { return .ok(()); }
fn test_res_bool() -> bool!i32 { return .ok(false); }
fn test_res_i32() -> i32!i32 { return .ok(256); }
fn test_res_i64() -> i64!i32 { return .ok(4294967296i64); }
";
    let verified = verify_body_program(&[("suite.zil", src)]).expect("verify suite");
    let triple = "x86_64-unknown-linux-gnu";

    // Object-cache unit fingerprint must distinguish test_harness=true from test_harness=false
    // even for the exact same module and entry function.
    let normal_plan = prepare_verified_body_units_with_options(
        &verified,
        true,
        1,
        Some("test_i32"),
        triple,
        None,
        false,
    )
    .expect("prepare normal custom entry");
    let test_plan = prepare_verified_body_units_with_options(
        &verified,
        true,
        1,
        Some("test_i32"),
        triple,
        None,
        true,
    )
    .expect("prepare test harness entry");
    assert_ne!(
        normal_plan.unit_body_fingerprint(0),
        test_plan.unit_body_fingerprint(0),
        "test_harness must partition unit 0 object-cache keys from ordinary custom --entry"
    );

    // Every supported test return type must emit valid IR accepted by the llvm-api structured preflight.
    for entry in [
        "test_unit",
        "test_bool",
        "test_i8",
        "test_u8",
        "test_i16",
        "test_i32",
        "test_i64",
        "test_u64",
        "test_res_unit",
        "test_res_bool",
        "test_res_i32",
        "test_res_i64",
    ] {
        let plan = prepare_verified_body_units_with_options(
            &verified,
            true,
            1,
            Some(entry),
            triple,
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("prepare {entry} failed: {e:?}"));
        let ir = plan
            .emit_unit_ir(0)
            .unwrap_or_else(|e| panic!("emit_unit_ir {entry} failed: {e:?}"));
        assert!(
            !ir.contains("@printf(ptr @__zil_fmt_i64"),
            "test_harness IR for {entry} must not use custom-entry printf:\n{ir}"
        );
        preflight_structured_ir(&ir, triple, entry).unwrap_or_else(|e| {
            panic!("llvm-api structured preflight failed for {entry}: {e:?}\n{ir}")
        });
    }
}

#[test]
fn backend_rejects_unsupported_test_return_types_in_test_harness_mode() {
    let src = "\
struct Pair { a: i32, b: i32 }
fn bad_float() -> f64 { return 1.5; }
fn bad_struct() -> Pair { return Pair { a: 1, b: 2 }; }
fn bad_res_float() -> f64!i32 { return .ok(1.5); }
";
    let verified = verify_body_program(&[("bad.zil", src)]).expect("verify bad.zil");
    let triple = "x86_64-unknown-linux-gnu";

    for entry in ["bad_float", "bad_struct", "bad_res_float"] {
        let err = prepare_verified_body_units_with_options(
            &verified,
            true,
            1,
            Some(entry),
            triple,
            None,
            true,
        )
        .err()
        .unwrap_or_else(|| panic!("expected test_harness rejection for {entry}"));
        assert!(
            err.message.contains("unsupported test return type"),
            "unexpected error for {entry}: {}",
            err.message
        );
    }
}
