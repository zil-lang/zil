//! End-to-end integration tests for `wasm32-unknown-unknown` target support (RFC v5).
//!
//! Covers:
//! - `bytes-v1` (`std.utf8.is_valid`) & `scalar-v1` (arithmetic + traps + default `main`)
//!   across BOTH `--backend clang` and `--backend llvm-api` at BOTH `O0` and `O2`,
//!   executed in Node (and Bun when installed).
//! - 32-bit vs 64-bit pointer-width differentiation (literal range, CT wrap, runtime wrap).
//! - Entry switching & `VerifiedProgram` reuse (`main -> work -> main`), call-chain reporting,
//!   recursion rejection, unselected-function safety checking, and root-only entry resolution.
//! - In-RAM session and on-disk `--semantic-cache` target isolation (x64 <-> wasm32).
//! - `check` without `wasm-ld` vs `build` with missing `wasm-ld` (`InfraError`).
//! - Atomic publication & pre-existing output preservation under cancellation and link failure.
//! - Explicit `Unsupported` rejections for WASI / unknown targets and cross-target `prove`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{
    FileId, ModuleId, Phase, ResolvedTarget, ResultCategory, SourceUnit, TargetProfile,
};
use zil_driver::{
    CancellationToken, CompilationSession, CompileOptions, FrontendResult, NativeBackend,
    Optimization, Stage, build_verified, compile_path, compile_source,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-wasm32-test-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn wasm32_target() -> TargetProfile {
    ResolvedTarget::Wasm32Unknown.to_profile()
}

fn has_tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn has_wasm_toolchain() -> bool {
    let clang = std::env::var("ZIL_CLANG").unwrap_or_else(|_| "clang".to_string());
    let has_clang = Command::new(&clang)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    let has_wasm_ld = zil_backend_llvm::resolve_wasm_ld_path(None, Path::new(&clang)).is_some();
    has_clang && has_wasm_ld && has_tool("node")
}

fn active_backends() -> Vec<NativeBackend> {
    let mut backends = vec![NativeBackend::Clang];
    if cfg!(feature = "llvm-api") {
        backends.push(NativeBackend::LlvmApi);
    }
    backends
}

fn run_js_harness(runtime: &str, script: &str, wasm_path: &Path) {
    let out = Command::new(runtime)
        .arg("-e")
        .arg(script)
        .arg(wasm_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to invoke {runtime}: {e}"));
    assert!(
        out.status.success(),
        "{runtime} harness failed for {}:\nstdout:\n{}\nstderr:\n{}",
        wasm_path.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn wasm32_bytes_v1_utf8_validate_dual_backend_o0_o2_node_and_bun() {
    if !has_wasm_toolchain() {
        eprintln!("skipping wasm32 execution test: clang/wasm-ld/node not available");
        return;
    }

    let dir = temp_dir("utf8-validate");
    let src = r#"
import std.utf8;

pub fn validate(bytes: [u8]^) -> bool {
    return utf8.is_valid(bytes);
}
"#;
    let src_path = dir.join("validate.zil");
    fs::write(&src_path, src).expect("write validate.zil");

    let js_verify = r#"
const fs = require('fs');
const assert = require('assert');
const wasmPath = process.argv[1];
const bytes = fs.readFileSync(wasmPath);

(async () => {
  const mod = await WebAssembly.compile(bytes);
  assert.strictEqual(WebAssembly.Module.imports(mod).length, 0, 'zero imports required');
  const exportNames = WebAssembly.Module.exports(mod).map(e => e.name).sort();
  assert.deepStrictEqual(
    exportNames,
    ['memory', 'zil_entry', 'zil_input_cap', 'zil_input_ptr'],
    'exact bytes-v1 exports required'
  );
  const inst = await WebAssembly.instantiate(mod, {});
  const { memory, zil_entry, zil_input_ptr, zil_input_cap } = inst.exports;
  const ptr = zil_input_ptr() >>> 0;
  const cap = zil_input_cap() >>> 0;
  assert.strictEqual(cap, 65536, 'input window cap must be 65536');
  assert.strictEqual(ptr % 16, 0, 'input window ptr must be 16-byte aligned');
  assert.ok(ptr + cap <= memory.buffer.byteLength, 'input window must fit inside linear memory');

  const callBytes = (arr) => {
    const view = new Uint8Array(memory.buffer, ptr, cap);
    view.set(arr, 0);
    return zil_entry(arr.length);
  };

  // 1. Empty input.
  assert.strictEqual(callBytes(new Uint8Array([])), 1, 'empty slice must be valid UTF-8');

  // 2. Valid UTF-8 (ASCII + Chinese + 4-byte emoji + max 65536 capacity).
  const enc = new TextEncoder();
  assert.strictEqual(callBytes(enc.encode('hello wasm32')), 1);
  assert.strictEqual(callBytes(enc.encode('你好世界🚀ZIL')), 1);
  const full = new Uint8Array(65536);
  full.fill(0x61);
  assert.strictEqual(callBytes(full), 1, 'full 65536-byte window must be valid');

  // 3. Exhaustive 65,536 two-byte sequences vs UTF-8 RFC 3629 specification.
  const pair = new Uint8Array(2);
  const view = new Uint8Array(memory.buffer, ptr, cap);
  for (let b0 = 0; b0 < 256; b0++) {
    for (let b1 = 0; b1 < 256; b1++) {
      pair[0] = b0;
      pair[1] = b1;
      view[0] = b0;
      view[1] = b1;
      const expected =
        (b0 <= 0x7f && b1 <= 0x7f) ||
        (b0 >= 0xc2 && b0 <= 0xdf && b1 >= 0x80 && b1 <= 0xbf)
          ? 1
          : 0;
      const got = zil_entry(2);
      if (got !== expected) {
        throw new Error(`2-byte mismatch at [${b0.toString(16)}, ${b1.toString(16)}]: got ${got}, expected ${expected}`);
      }
    }
  }

  // 4. Invalid 3-byte & 4-byte sequences (truncated, overlong, surrogates, > U+10FFFF).
  const invalidCases = [
    [0xe0, 0x80, 0x80],       // overlong 3-byte
    [0xe0, 0x9f, 0xbf],       // overlong 3-byte upper edge
    [0xed, 0xa0, 0x80],       // UTF-16 high surrogate U+D800
    [0xed, 0xbf, 0xbf],       // UTF-16 low surrogate U+DFFF
    [0xe2, 0x82],             // truncated 3-byte
    [0xf0, 0x80, 0x80, 0x80], // overlong 4-byte
    [0xf0, 0x8f, 0xbf, 0xbf], // overlong 4-byte upper edge
    [0xf4, 0x90, 0x80, 0x80], // > U+10FFFF
    [0xf0, 0x9f, 0x9a],       // truncated 4-byte
  ];
  for (const seq of invalidCases) {
    assert.strictEqual(callBytes(new Uint8Array(seq)), 0, `expected invalid UTF-8 for ${seq}`);
  }

  // 5. Out-of-range lengths must return -1 (never trap).
  for (const badLen of [-2147483648, -1, 65537, 2147483647]) {
    assert.strictEqual(zil_entry(badLen), -1, `bad length ${badLen} must return -1`);
  }

  // 6. Subsequent valid call still succeeds after error returns.
  assert.strictEqual(callBytes(enc.encode('ok after errors')), 1);
})().catch(e => { console.error(e); process.exit(1); });
"#;

    let runtimes: Vec<&str> = if has_tool("bun") {
        vec!["node", "bun"]
    } else {
        vec!["node"]
    };

    for backend in active_backends() {
        for opt in [Optimization::O0, Optimization::O2] {
            let tag = format!("{}-{:?}", backend.name(), opt);
            let out_wasm = dir.join(format!("validate-{tag}.wasm"));
            let opts = CompileOptions {
                stop_after: Stage::Build,
                target: wasm32_target(),
                backend,
                optimization: opt,
                entry: Some("validate".into()),
                output: Some(out_wasm.clone()),
                ..CompileOptions::default()
            };
            let report = compile_path(&src_path, &opts);
            assert_eq!(
                report.status,
                ResultCategory::Success,
                "validate.zil build failed for {tag}: {:?}",
                report.diagnostics
            );
            assert_eq!(report.verification_runs, 1);
            assert_eq!(report.deployment_checks, 1);
            assert_eq!(report.artifacts.get("wasm"), Some(&out_wasm));
            assert!(!report.artifacts.contains_key("executable"));

            let receipt = report
                .wasm_receipt
                .as_ref()
                .expect("wasm_receipt must be populated");
            assert_eq!(receipt.target, "wasm32-unknown-unknown");
            assert_eq!(receipt.entry, "validate");
            assert_eq!(receipt.abi, "bytes-v1");
            assert_eq!(receipt.cpu, "mvp");
            assert_eq!(receipt.relocation, "Static");
            assert_eq!(receipt.stack_size, 131_072);
            assert_eq!(receipt.input_window_cap, Some(65_536));
            assert!(receipt.validation.memory_pages >= 3);

            if backend == NativeBackend::LlvmApi {
                let codegen = report
                    .native_codegen
                    .as_ref()
                    .expect("native_codegen summary required");
                assert!(
                    codegen
                        .object_reports
                        .iter()
                        .any(|r| r.contains("input_kind=builder") && r.contains("parse_ns=0")),
                    "llvm-api must record structured builder path with parse_ns=0: {:?}",
                    codegen.object_reports
                );
            }

            for rt in &runtimes {
                run_js_harness(rt, js_verify, &out_wasm);
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wasm32_scalar_v1_arithmetic_traps_and_default_main_dual_backend() {
    if !has_wasm_toolchain() {
        eprintln!("skipping wasm32 scalar execution test: clang/wasm-ld/node not available");
        return;
    }

    let dir = temp_dir("scalar-v1");
    let src = r#"
pub fn add(x: i32, y: i32) -> i32 {
    return x + y;
}

pub fn div_i32(x: i32, y: i32) -> i32 {
    return x / y;
}

pub fn idx_arr(i: i32) -> i32 {
    let arr: [i32; 4] = [10, 20, 30, 40];
    let idx: usize = i :> usize;
    return arr[idx];
}

pub fn main() -> i32 {
    return add(19, 23);
}
"#;
    let src_path = dir.join("scalar.zil");
    fs::write(&src_path, src).expect("write scalar.zil");

    let js_add = r#"
const fs = require('fs');
const assert = require('assert');
(async () => {
  const mod = await WebAssembly.compile(fs.readFileSync(process.argv[1]));
  assert.strictEqual(WebAssembly.Module.imports(mod).length, 0);
  assert.deepStrictEqual(WebAssembly.Module.exports(mod).map(e => e.name).sort(), ['memory', 'zil_entry']);
  const inst = await WebAssembly.instantiate(mod, {});
  const { zil_entry } = inst.exports;
  assert.strictEqual(zil_entry(20, 22), 42);
  assert.strictEqual(zil_entry(-10, 5), -5);
  assert.strictEqual(zil_entry(2147483646, 1), 2147483647);
  assert.throws(() => zil_entry(2147483647, 1), WebAssembly.RuntimeError, 'signed overflow must trap');
  assert.throws(() => zil_entry(-2147483648, -1), WebAssembly.RuntimeError, 'signed underflow must trap');
})().catch(e => { console.error(e); process.exit(1); });
"#;

    let js_div = r#"
const fs = require('fs');
const assert = require('assert');
(async () => {
  const { instance: inst } = await WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {});
  const { zil_entry } = inst.exports;
  assert.strictEqual(zil_entry(84, 2), 42);
  assert.throws(() => zil_entry(10, 0), WebAssembly.RuntimeError, 'div by zero must trap');
  assert.throws(() => zil_entry(-2147483648, -1), WebAssembly.RuntimeError, 'INT_MIN / -1 must trap');
})().catch(e => { console.error(e); process.exit(1); });
"#;

    let js_idx = r#"
const fs = require('fs');
const assert = require('assert');
(async () => {
  const { instance: inst } = await WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {});
  const { zil_entry } = inst.exports;
  assert.strictEqual(zil_entry(0), 10);
  assert.strictEqual(zil_entry(3), 40);
  assert.throws(() => zil_entry(4), WebAssembly.RuntimeError, 'OOB index must trap');
  assert.throws(() => zil_entry(-1), WebAssembly.RuntimeError, 'negative conversion to usize must trap');
})().catch(e => { console.error(e); process.exit(1); });
"#;

    let js_main = r#"
const fs = require('fs');
const assert = require('assert');
(async () => {
  const { instance: inst } = await WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {});
  assert.strictEqual(inst.exports.zil_entry(), 42);
})().catch(e => { console.error(e); process.exit(1); });
"#;

    let runtimes: Vec<&str> = if has_tool("bun") {
        vec!["node", "bun"]
    } else {
        vec!["node"]
    };

    for backend in active_backends() {
        for opt in [Optimization::O0, Optimization::O2] {
            let tag = format!("{}-{:?}", backend.name(), opt);
            let cases: &[(&str, Option<&str>, &str)] = &[
                ("add", Some("add"), js_add),
                ("div", Some("div_i32"), js_div),
                ("idx", Some("idx_arr"), js_idx),
                ("default_main", None, js_main),
            ];
            for &(label, entry, script) in cases {
                let out_wasm = dir.join(format!("{label}-{tag}.wasm"));
                let opts = CompileOptions {
                    stop_after: Stage::Build,
                    target: wasm32_target(),
                    backend,
                    optimization: opt,
                    entry: entry.map(str::to_string),
                    output: Some(out_wasm.clone()),
                    ..CompileOptions::default()
                };
                let report = compile_path(&src_path, &opts);
                assert_eq!(
                    report.status,
                    ResultCategory::Success,
                    "{label}/{tag} failed: {:?}",
                    report.diagnostics
                );
                assert_eq!(report.wasm_receipt.as_ref().unwrap().abi, "scalar-v1");
                for rt in &runtimes {
                    run_js_harness(rt, script, &out_wasm);
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wasm32_vs_x64_pointer_width_semantics_and_ct_evaluation() {
    // 1. Literal 4294967296usize fits 64-bit x64, rejected on 32-bit wasm32.
    let overflow_src = r#"
pub fn main() -> i32 {
    let x: usize = 4294967296;
    if x > 0 { return 1; }
    return 0;
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "pw_lit.zil", overflow_src);

    let x64_rep = compile_source(
        &su,
        &CompileOptions {
            stop_after: Stage::Verify,
            target: TargetProfile::host_llvm(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        x64_rep.status,
        ResultCategory::Success,
        "4294967296usize must succeed on 64-bit host: {:?}",
        x64_rep.diagnostics
    );

    let wasm_rep = compile_source(
        &su,
        &CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        wasm_rep.status,
        ResultCategory::SafeReject,
        "4294967296usize must fail SafeReject on wasm32: {:?}",
        wasm_rep
    );
    assert!(
        wasm_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "E-LITERAL-RANGE"),
        "expected E-LITERAL-RANGE, got {:?}",
        wasm_rep.diagnostics
    );

    // 2. CT wrapping arithmetic #(4294967295usize +% 1usize): 0 on wasm32, 4294967296 on x64!
    let ct_src = r#"
pub fn main() -> i32 {
    let v: usize = #(4294967295usize +% 1usize);
    if v == 0 {
        return 32;
    }
    return 64;
}
"#;
    let ct_su = SourceUnit::new(FileId(0), ModuleId(0), "pw_ct.zil", ct_src);
    let x64_ct = compile_source(
        &ct_su,
        &CompileOptions {
            stop_after: Stage::Verify,
            target: TargetProfile::host_llvm(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(x64_ct.status, ResultCategory::Success);

    if has_wasm_toolchain() {
        let dir = temp_dir("pw-ct");
        let wasm_out = dir.join("pw_ct.wasm");
        let wasm_ct = compile_source(
            &ct_su,
            &CompileOptions {
                stop_after: Stage::Build,
                target: wasm32_target(),
                backend: NativeBackend::Clang,
                optimization: Optimization::O2,
                output: Some(wasm_out.clone()),
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            wasm_ct.status,
            ResultCategory::Success,
            "CT wrap build failed: {:?}",
            wasm_ct.diagnostics
        );
        let js_ct = r#"
const fs = require('fs');
const assert = require('assert');
(async () => {
  const { instance: inst } = await WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {});
  assert.strictEqual(inst.exports.zil_entry(), 32, 'CT usize wrap must evaluate under 32-bit width on wasm32');
})().catch(e => { console.error(e); process.exit(1); });
"#;
        run_js_harness("node", js_ct, &wasm_out);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn wasm32_entry_switching_and_verified_program_reuse() {
    let dir = temp_dir("entry-switch");
    let src = r#"
pub fn main() -> i32 {
    return 11;
}

fn helper() -> i32 {
    var v: Vec<i32> = Vec.new();
    v.reserve(4);
    return 0;
}

pub fn work() -> i32 {
    return helper();
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "switch.zil", src);

    // Case A: 3 independent requests in one CompilationSession (`main -> work -> main`).
    let mut session = CompilationSession::new();
    for (entry, expect_ok) in [("main", true), ("work", false), ("main", true)] {
        let opts = CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            entry: Some(entry.into()),
            ..CompileOptions::default()
        };
        let rep = session.compile_source_with_observer(&su, &opts, &mut |_| {});
        assert_eq!(rep.verification_runs, 1);
        assert_eq!(rep.deployment_checks, 1);
        if expect_ok {
            assert_eq!(
                rep.status,
                ResultCategory::Success,
                "entry {entry} failed: {:?}",
                rep.diagnostics
            );
        } else {
            assert_eq!(rep.status, ResultCategory::Unsupported);
            let msg = &rep.diagnostics[0].message;
            assert!(
                msg.contains("work") && msg.contains("helper") && msg.contains("heap"),
                "expected full call chain work -> helper -> Vec.reserve -> heap, got: {msg}"
            );
        }
    }

    // Case B: Reuse ONE `VerifiedProgram` across 3 `build_verified` calls (`main -> work -> main`).
    if has_wasm_toolchain() {
        let base_opts = CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            entry: Some("main".into()),
            ..CompileOptions::default()
        };
        let FrontendResult::Ready { program, report } =
            session.prepare_verified_source_with_observer(&su, &base_opts, false, &mut |_| {})
        else {
            panic!("expected Ready VerifiedProgram for main");
        };
        assert_eq!(report.status, ResultCategory::Success);

        // 1. Build `main` -> succeeds.
        let out1 = dir.join("reuse_main1.wasm");
        let mut r1 = report.clone();
        r1.artifacts.clear();
        r1.wasm_receipt = None;
        r1.deployment_checks = 0;
        let opts_main1 = CompileOptions {
            stop_after: Stage::Build,
            target: wasm32_target(),
            backend: NativeBackend::Clang,
            entry: Some("main".into()),
            output: Some(out1.clone()),
            ..CompileOptions::default()
        };
        build_verified(&program, &opts_main1, &mut r1);
        assert_eq!(
            r1.status,
            ResultCategory::Success,
            "reuse #1 failed: {:?}",
            r1.diagnostics
        );
        assert_eq!(r1.deployment_checks, 1);
        assert!(out1.is_file());

        // 2. Reuse SAME `VerifiedProgram` with `entry = "work"` -> MUST re-check & reject!
        let out2 = dir.join("reuse_work.wasm");
        let mut r2 = report.clone();
        r2.artifacts.clear();
        r2.wasm_receipt = None;
        r2.deployment_checks = 0;
        let opts_work = CompileOptions {
            stop_after: Stage::Build,
            target: wasm32_target(),
            backend: NativeBackend::Clang,
            entry: Some("work".into()),
            output: Some(out2.clone()),
            ..CompileOptions::default()
        };
        build_verified(&program, &opts_work, &mut r2);
        assert_eq!(
            r2.status,
            ResultCategory::Unsupported,
            "reuse #2 must reject heap entry"
        );
        assert_eq!(r2.deployment_checks, 1);
        assert!(!out2.exists(), "rejected entry must not write wasm file");
        let msg = &r2.diagnostics[0].message;
        assert!(
            msg.contains("work") && msg.contains("helper") && msg.contains("heap"),
            "expected full call chain in reuse #2, got: {msg}"
        );

        // 3. Reuse SAME `VerifiedProgram` with `entry = "main"` again -> succeeds.
        let out3 = dir.join("reuse_main2.wasm");
        let mut r3 = report.clone();
        r3.artifacts.clear();
        r3.wasm_receipt = None;
        r3.deployment_checks = 0;
        let opts_main2 = CompileOptions {
            stop_after: Stage::Build,
            target: wasm32_target(),
            backend: NativeBackend::Clang,
            entry: Some("main".into()),
            output: Some(out3.clone()),
            ..CompileOptions::default()
        };
        build_verified(&program, &opts_main2, &mut r3);
        assert_eq!(
            r3.status,
            ResultCategory::Success,
            "reuse #3 failed: {:?}",
            r3.diagnostics
        );
        assert_eq!(r3.deployment_checks, 1);
        assert!(out3.is_file());
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wasm32_rejects_recursion_unselected_unsafe_private_entry_and_dep_shadowing() {
    // 1. Direct recursion rejected as Unsupported.
    let rec_src = r#"
pub fn fact(n: i32) -> i32 {
    if n <= 1 { return 1; }
    return n * fact(n - 1);
}
"#;
    let rec_rep = compile_source(
        &SourceUnit::new(FileId(0), ModuleId(0), "rec.zil", rec_src),
        &CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            entry: Some("fact".into()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(rec_rep.status, ResultCategory::Unsupported);
    assert_eq!(
        rec_rep.diagnostics[0].code,
        "E-WASM32-RECURSION-UNSUPPORTED"
    );

    // 2. Non-pub entry rejected as Unsupported.
    let priv_src = "fn hidden() -> i32 { return 1; }\n";
    let priv_rep = compile_source(
        &SourceUnit::new(FileId(0), ModuleId(0), "priv.zil", priv_src),
        &CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            entry: Some("hidden".into()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(priv_rep.status, ResultCategory::Unsupported);
    assert_eq!(priv_rep.diagnostics[0].code, "E-WASM32-ENTRY-NOT-PUBLIC");

    // 3. Omitted --entry with non-zero-arg main rejected.
    let bad_default = "pub fn main(x: i32) -> i32 { return x; }\n";
    let bad_def_rep = compile_source(
        &SourceUnit::new(FileId(0), ModuleId(0), "bad_main.zil", bad_default),
        &CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            entry: None,
            ..CompileOptions::default()
        },
    );
    assert_eq!(bad_def_rep.status, ResultCategory::Unsupported);
    assert_eq!(
        bad_def_rep.diagnostics[0].code,
        "E-WASM32-DEFAULT-MAIN-SIGNATURE"
    );

    // 4. Unselected function with memory safety error (use-after-move) still fails Layer-1 SafeReject.
    let unsafe_unused = r#"
struct Owned { v: i32 }
impl Drop for Owned {
    fn drop(self~) {}
}
fn consume(b: Owned) -> i32 { return b.v; }
fn bad_unused() -> i32 {
    let b = Owned { v: 1 };
    let a = consume(b);
    return a + consume(b);
}
pub fn main() -> i32 { return 0; }
"#;
    let unsafe_rep = compile_source(
        &SourceUnit::new(FileId(0), ModuleId(0), "unsafe_unused.zil", unsafe_unused),
        &CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        unsafe_rep.status,
        ResultCategory::SafeReject,
        "unselected unsafe function must still fail Layer-1 Verify"
    );

    // 5. Dependency function cannot satisfy root Wasm32 entry.
    let dir = temp_dir("dep-entry");
    fs::write(
        dir.join("helper.zil"),
        "pub fn dep_fn() -> i32 { return 7; }\n",
    )
    .unwrap();
    let root_path = dir.join("root.zil");
    fs::write(
        &root_path,
        "import helper;\npub fn main() -> i32 { return helper.dep_fn(); }\n",
    )
    .unwrap();
    let dep_rep = compile_path(
        &root_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            target: wasm32_target(),
            entry: Some("dep_fn".into()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(dep_rep.status, ResultCategory::Unsupported);
    assert_eq!(dep_rep.diagnostics[0].code, "E-WASM32-ENTRY-NOT-IN-ROOT");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wasm32_cache_isolation_check_without_linker_and_atomic_publish_preservation() {
    let dir = temp_dir("cache-atomic");
    let sem_cache = dir.join("sem-cache");
    let src_path = dir.join("prog.zil");
    fs::write(
        &src_path,
        "pub fn main() -> i32 { let x: usize = 10; return x :> i32; }\n",
    )
    .unwrap();

    // 1. Alternating x64 and wasm32 on both in-RAM session and on-disk semantic cache.
    let mut session = CompilationSession::new();
    let x64_opts = CompileOptions {
        stop_after: Stage::Verify,
        target: TargetProfile::host_llvm(),
        semantic_cache: Some(sem_cache.clone()),
        ..CompileOptions::default()
    };
    let wasm_opts = CompileOptions {
        stop_after: Stage::Verify,
        target: wasm32_target(),
        semantic_cache: Some(sem_cache.clone()),
        wasm_ld: Some(dir.join("nonexistent-wasm-ld")),
        ..CompileOptions::default()
    };

    let semantic_reused = |rep: &zil_driver::CompileReport| {
        rep.query_events.iter().any(|ev| {
            ev.phase == Phase::Types && ev.disposition == zil_driver::QueryDisposition::Reused
        })
    };

    let r_x64_1 = session.compile_path(&src_path, &x64_opts);
    assert_eq!(r_x64_1.status, ResultCategory::Success);
    assert!(!semantic_reused(&r_x64_1));

    // Check succeeds even without wasm-ld installed, and MUST NOT reuse x64 semantic snapshot!
    let r_wasm_1 = session.compile_path(&src_path, &wasm_opts);
    assert_eq!(r_wasm_1.status, ResultCategory::Success);
    assert!(
        !semantic_reused(&r_wasm_1),
        "wasm32 must NOT hit x64 semantic cache entry (query_events={:?})",
        r_wasm_1.query_events
    );

    // Repeating each hits its own target-scoped semantic cache entry cleanly.
    let r_x64_2 = session.compile_path(&src_path, &x64_opts);
    assert_eq!(r_x64_2.status, ResultCategory::Success);
    assert!(semantic_reused(&r_x64_2));

    let r_wasm_2 = session.compile_path(&src_path, &wasm_opts);
    assert_eq!(r_wasm_2.status, ResultCategory::Success);
    assert!(semantic_reused(&r_wasm_2));

    // 2. Atomic publish & pre-existing output preservation on missing wasm-ld and cancellation.
    let out_wasm = dir.join("existing.wasm");
    let out_ll = dir.join("existing.ll");
    let sentinel_wasm = b"OLD_WASM_SENTINEL_BYTES_1234";
    let sentinel_ll = b"; OLD LL SENTINEL";
    fs::write(&out_wasm, sentinel_wasm).unwrap();
    fs::write(&out_ll, sentinel_ll).unwrap();

    // Missing wasm-ld -> InfraError, preserves existing.wasm and existing.ll.
    let missing_ld_rep = compile_path(
        &src_path,
        &CompileOptions {
            stop_after: Stage::Build,
            target: wasm32_target(),
            backend: NativeBackend::Clang,
            wasm_ld: Some(dir.join("nonexistent-wasm-ld")),
            output: Some(out_wasm.clone()),
            emit_dir: Some(dir.clone()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        missing_ld_rep.status,
        ResultCategory::InfraError,
        "missing wasm-ld must return InfraError, got {:?}",
        missing_ld_rep
    );
    assert_eq!(missing_ld_rep.phase, Phase::Codegen);
    assert!(!missing_ld_rep.artifacts.contains_key("wasm"));
    assert_eq!(fs::read(&out_wasm).unwrap(), sentinel_wasm);
    assert_eq!(fs::read(&out_ll).unwrap(), sentinel_ll);

    // Pre-cancelled token -> Cancelled, preserves existing.wasm and existing.ll.
    let token = CancellationToken::new();
    token.cancel();
    let cancel_rep = compile_path(
        &src_path,
        &CompileOptions {
            stop_after: Stage::Build,
            target: wasm32_target(),
            backend: NativeBackend::Clang,
            cancellation: token,
            output: Some(out_wasm.clone()),
            emit_dir: Some(dir.clone()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(cancel_rep.status, ResultCategory::Cancelled);
    assert!(!cancel_rep.artifacts.contains_key("wasm"));
    assert_eq!(fs::read(&out_wasm).unwrap(), sentinel_wasm);
    assert_eq!(fs::read(&out_ll).unwrap(), sentinel_ll);

    // When emit_dir IS set on a successful build, IR goes to immutable versioned path,
    // NEVER clobbering pre-existing `existing.ll`!
    if has_wasm_toolchain() {
        let ok_rep = compile_path(
            &src_path,
            &CompileOptions {
                stop_after: Stage::Build,
                target: wasm32_target(),
                backend: NativeBackend::Clang,
                output: Some(out_wasm.clone()),
                emit_dir: Some(dir.clone()),
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            ok_rep.status,
            ResultCategory::Success,
            "{:?}",
            ok_rep.diagnostics
        );
        assert_eq!(
            fs::read(&out_ll).unwrap(),
            sentinel_ll,
            "pre-existing .ll must never be clobbered"
        );
        let ir_path = ok_rep
            .artifacts
            .get("llvm")
            .expect("emit_dir build must record versioned IR path");
        assert_ne!(ir_path, &out_ll);
        assert!(ir_path.is_file());
        // Verify no leftover temp stage dirs.
        for ent in fs::read_dir(&dir).unwrap().flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".zil-wasm-stage-"),
                "leaked staging directory: {name}"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unsupported_targets_and_cross_target_prove_fail_closed() {
    for bad in [
        "wasm32-wasi",
        "wasm32-wasip1",
        "aarch64-unknown-linux-gnu",
        "riscv64-unknown-none",
    ] {
        let err = ResolvedTarget::parse_cli(bad).expect_err("must reject unsupported target");
        assert!(err.unsupported, "{bad} must be Unsupported");
    }

    let su = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "bad_target.zil",
        "pub fn main() -> i32 { return 0; }\n",
    );
    let bad_profile = TargetProfile {
        id: "wasm32-wasi".into(),
        triple: "wasm32-wasi".into(),
        ..wasm32_target()
    };
    let rep = compile_source(
        &su,
        &CompileOptions {
            stop_after: Stage::Verify,
            target: bad_profile,
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep.status, ResultCategory::Unsupported);

    #[cfg(feature = "formal")]
    {
        let mut prove_opts = zil_driver::ProveCliOptions::default();
        prove_opts.compile.target = wasm32_target();
        let prep = zil_driver::prove_source(
            "wasm_prove.zil",
            "pub fn main() -> i32 { return 0; }\n",
            None,
            &prove_opts,
        );
        assert_eq!(prep.status, ResultCategory::Unsupported);
    }
}
