//! Dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2` when
//! `llvm-api` is enabled) end-to-end native integration tests for the ZUI
//! integrated application (`examples/mainline/zui-integrated/`).
//!
//! Exercises all ZIL 0.10 ZUI pillars together:
//! - Standard ZUI widgets (`TextInputWidget`, `CheckboxWidget`, `ButtonWidget`,
//!   `ListViewWidget`) + custom overlaid clipped `StatusBadgeWidget` inside `WidgetHost<@w>`
//! - `std.ui_layout.layout_flex` row/column composition + `ScrollViewport` virtualization
//! - `serial @w {}` shared UI/search state with zero `Atomic*`, zero `Cell`, zero `Mutex`,
//!   and zero `SearchUpdate` channels
//! - Concurrent 10,000-item chunked background search interleaving with live user inputs
//! - Full software RGBA rasterization (`std.ui_raster.rasterize_paint_list_into`) +
//!   Z-order/clip pixel & pointer `hit_test` consistency
//! - Real `std.time.monotonic_ns` input-to-paint P50/P95 latency measurement
//! - Real Win32 GDI `StretchDIBits` pixel blitting + `GetMessageW` strictly outside
//!   `serial @w {}` + automated `ZIL_ZUI_WIN32_SMOKE=1` end-to-end test on Windows

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-zui-integrated-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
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

fn parse_metric(stdout: &str, key: &str) -> i64 {
    let prefix = format!("{key}=");
    stdout
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("missing `{key}=` in stdout: {stdout:?}"))
        .parse::<i64>()
        .unwrap_or_else(|e| panic!("invalid integer for `{key}=` in {stdout:?}: {e}"))
}

#[test]
fn zui_integrated_headless_widgets_serial_search_raster_and_latency_dual_backend() {
    let dir = temp_dir("headless");
    let entry = repo_root().join("examples/mainline/zui-integrated/main.zil");

    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!(
            "zui-integrated-{label}{}",
            std::env::consts::EXE_SUFFIX
        ));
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
            "build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(
            report.verification_runs, 1,
            "expected independent verify run ({label})"
        );

        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr ({label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "zui-integrated headless failed ({label}): exit={:?} stdout={stdout}",
            out.status.code()
        );
        assert!(
            stdout.contains("ZUI_INTEGRATED_HEADLESS_OK "),
            "missing ZUI_INTEGRATED_HEADLESS_OK marker ({label}): {stdout:?}"
        );
        eprintln!("[{label}] {}", stdout.trim());
        assert_eq!(
            parse_metric(&stdout, "matches_unfiltered"),
            111,
            "unexpected unfiltered match count ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "matches_io"),
            28,
            "unexpected [io]-filtered match count ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "matches_reset"),
            10000,
            "unexpected reset match count ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "selected_item_id"),
            42,
            "clicking row 0 after searching \"42\" must select real item ID 42 ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "bound_rows_ok"),
            1,
            "expected bound_rows_ok=1 ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "shrunk_clear_ok"),
            1,
            "expected shrunk_clear_ok=1 ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "resize_race_ok"),
            1,
            "expected resize_race_ok=1 ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "non_600x360_samples"),
            0,
            "expected zero non-600x360 samples in headless 600x360 latency histogram ({label}): {stdout:?}"
        );
        assert!(
            parse_metric(&stdout, "interleaved") >= 3,
            "expected >= 3 interleaved inputs during active search ({label}): {stdout:?}"
        );
        assert!(
            parse_metric(&stdout, "frames") >= 10,
            "expected >= 10 rasterized frames ({label}): {stdout:?}"
        );
        let samples = parse_metric(&stdout, "headless_600x360_raster_samples");
        let p50 = parse_metric(&stdout, "headless_600x360_raster_p50_us");
        let p95 = parse_metric(&stdout, "headless_600x360_raster_p95_us");
        let full_p50 = parse_metric(&stdout, "full_600x360_raster_p50_us");
        let full_p95 = parse_metric(&stdout, "full_600x360_raster_p95_us");
        let dirty_p50 = parse_metric(&stdout, "dirty_600x360_raster_p50_us");
        let dirty_p95 = parse_metric(&stdout, "dirty_600x360_raster_p95_us");
        assert!(
            samples > 0 && p50 >= 0 && p95 >= p50,
            "invalid Tier-2 headless 600x360 raster latency percentiles ({label}): samples={samples} p50={p50} p95={p95} stdout={stdout:?}"
        );
        assert!(
            full_p50 >= 0 && full_p95 >= full_p50 && dirty_p50 >= 0 && dirty_p95 >= dirty_p50,
            "invalid full-vs-dirty 600x360 latency percentiles ({label}): stdout={stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "dirty_pixel_match_ok"),
            1,
            "expected retained dirty-rect surface to match full repaint pixel-for-pixel ({label}): {stdout:?}"
        );
        assert!(
            parse_metric(&stdout, "dirty_frames") >= 10,
            "expected >= 10 dirty-rect incremental frames ({label}): {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "paint_sort_runs"),
            1,
            "expected ZOrderCache to sort exactly once across all frames ({label}): {stdout:?}"
        );
        let mounted = parse_metric(&stdout, "mounted");
        let unmounted = parse_metric(&stdout, "unmounted");
        assert_eq!(
            mounted, 5,
            "expected 5 mounted widgets ({label}): {stdout:?}"
        );
        assert_eq!(
            mounted, unmounted,
            "expected balanced mount/unmount lifecycle ({label}): {stdout:?}"
        );
        let started = parse_metric(&stdout, "started");
        let finished = parse_metric(&stdout, "finished");
        let cancelled = parse_metric(&stdout, "cancelled");
        assert!(
            started >= 6 && started == finished && cancelled >= 2,
            "invalid search task lifecycle ({label}): {stdout:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_integrated_win32_host_verifies_cleanly() {
    let entry = repo_root().join("examples/mainline/zui-integrated/win32_host.zil");

    for (label, target) in [
        ("host", zil_base::TargetProfile::host_llvm()),
        ("win64", zil_base::TargetProfile::windows_x64_llvm()),
    ] {
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Verify,
            target,
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "Stage::Verify ({label}) failed for {}: {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(
            report.verification_runs, 1,
            "expected independent verify run ({label}) for win32_host.zil"
        );
    }
}

#[cfg(unix)]
#[test]
fn zui_integrated_win32_host_cross_compiles_win64_coff_obj() {
    let dir = temp_dir("win32-host-coff");
    let entry = repo_root().join("examples/mainline/zui-integrated/win32_host.zil");
    let out_exe = dir.join("zui-integrated-win32.exe");

    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            target: zil_base::TargetProfile::windows_x64_llvm(),
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(out_exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "Win64 IR emit failed for {}: {:?}",
        entry.display(),
        report.diagnostics
    );
    assert_eq!(
        report.verification_runs, 1,
        "expected independent verify run for Win64 win32_host.zil"
    );

    let win_ll = PathBuf::from(format!("{}.ll", out_exe.display()));
    let win_ir = std::fs::read_to_string(&win_ll)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", win_ll.display()));
    assert!(
        win_ir.contains("target triple = \"x86_64-pc-windows-msvc\""),
        "expected Win64 target triple in emitted IR"
    );
    for expected in [
        "@CreateWindowExW",
        "@PostMessageW",
        "@SetTimer",
        "@StretchDIBits",
        "@QueryPerformanceCounter",
        "@_write",
        "@GetEnvironmentVariableW",
    ] {
        assert!(
            win_ir.contains(expected),
            "Win64 win32_host IR missing expected symbol {expected}"
        );
    }

    zil_backend_llvm::preflight_structured_ir(
        &win_ir,
        "x86_64-pc-windows-msvc",
        "zui-integrated-win32-host",
    )
    .expect("Win64 win32_host IR must pass structured LLVM-API preflight");

    let clang = std::env::var("ZIL_CLANG").unwrap_or_else(|_| "clang".to_string());
    let obj = dir.join("zui-integrated-win32.obj");
    let check = Command::new(&clang)
        .args([
            "-x",
            "ir",
            "--target=x86_64-pc-windows-msvc",
            "-O2",
            "-c",
            "-Wno-override-module",
        ])
        .arg(&win_ll)
        .arg("-o")
        .arg(&obj)
        .output()
        .unwrap_or_else(|e| panic!("failed to run {clang} for Win64 COFF compile: {e}"));
    assert!(
        check.status.success(),
        "Win64 COFF compile of win32_host.zil failed:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let obj_bytes = std::fs::read(&obj)
        .unwrap_or_else(|e| panic!("failed to read emitted COFF {}: {e}", obj.display()));
    assert!(
        obj_bytes.len() >= 20 && obj_bytes[0] == 0x64 && obj_bytes[1] == 0x86,
        "expected valid x86_64 COFF header (0x8664) in {}",
        obj.display()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn zui_integrated_win32_host_builds_links_and_runs_smoke_dual_backend() {
    let dir = temp_dir("win32-host");
    let entry = repo_root().join("examples/mainline/zui-integrated/win32_host.zil");

    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("zui-integrated-win32-{label}.exe"));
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
            "Win32 Stage::Build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(
            report.verification_runs, 1,
            "expected independent verify run ({label}) for win32_host.zil"
        );
        assert!(
            exe.is_file(),
            "expected linked Windows executable at {} ({label})",
            exe.display()
        );

        let out = Command::new(&exe)
            .env("ZIL_ZUI_WIN32_SMOKE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr from win32_host smoke ({label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "win32_host automated smoke failed ({label}): exit={:?} stdout={stdout}",
            out.status.code()
        );
        assert!(
            stdout.contains("ZUI_INTEGRATED_WIN32_OK "),
            "expected ZUI_INTEGRATED_WIN32_OK summary marker ({label}), got: {stdout:?}"
        );
        assert!(
            stdout.contains("final_in_flight=1"),
            "expected final_in_flight=1 in win32 smoke output ({label}), got: {stdout:?}"
        );
        assert_eq!(
            parse_metric(&stdout, "resize_race_ok"),
            1,
            "expected resize_race_ok=1 in win32 smoke output ({label}), got: {stdout:?}"
        );
        let painted = parse_metric(&stdout, "painted");
        let cancelled = parse_metric(&stdout, "cancelled");
        let started = parse_metric(&stdout, "started");
        let finished = parse_metric(&stdout, "finished");
        let mounted = parse_metric(&stdout, "mounted");
        let unmounted = parse_metric(&stdout, "unmounted");
        let selected_item_id = parse_metric(&stdout, "selected_item_id");
        let sample_count = parse_metric(&stdout, "coalesced_input_to_endpaint_samples");
        let p50 = parse_metric(&stdout, "coalesced_input_to_endpaint_p50_us");
        let p95 = parse_metric(&stdout, "coalesced_input_to_endpaint_p95_us");
        eprintln!(
            "[{label}] Win32 coalesced_input_to_endpaint: samples={sample_count} p50_us={p50} p95_us={p95} selected_item_id={selected_item_id} raw={}",
            stdout.trim()
        );
        assert!(
            painted >= 5,
            "expected painted_frames >= 5 ({label}), got stdout={stdout:?}"
        );
        assert!(
            cancelled >= 1,
            "expected final in-flight search cancellation >= 1 ({label}), got stdout={stdout:?}"
        );
        assert!(
            started >= 5 && started == finished,
            "expected started >= 5 and quiescence started==finished ({label}), got stdout={stdout:?}"
        );
        assert_eq!(
            mounted, 5,
            "expected 5 mounted widgets ({label}), got stdout={stdout:?}"
        );
        assert_eq!(
            mounted, unmounted,
            "expected mounted==unmounted ({label}), got stdout={stdout:?}"
        );
        assert_eq!(
            selected_item_id, 42,
            "expected clicking row 0 after searching \"42\" to select real item ID 42 ({label}), got stdout={stdout:?}"
        );
        assert!(
            sample_count > 0 && p50 >= 0 && p95 >= p50,
            "expected valid win32 coalesced input-to-EndPaint latencies ({label}): samples={sample_count} p50={p50} p95={p95} stdout={stdout:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
