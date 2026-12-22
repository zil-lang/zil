//! Dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2` when
//! `llvm-api` is enabled) end-to-end native integration tests for the ZIL 0.10
//! ZUI Virtual List with Async Search application (`examples/mainline/zui-vlist/`).
//!
//! Exercises:
//! - 10,000-item deterministic catalog virtualized through `Pool<RowWidget<@c>>`
//!   and `Vec<VisibleSlot<@pool>>` (only ~16-20 visible rows materialized at once)
//! - Scope-allocated chrome widgets (`Vec<dyn Widget@w>`) and `(dyn Fn~)@w` / `(dyn Fn^)@w`
//!   callbacks (zero heap per widget/callback)
//! - `std.ui_layout` deterministic frame & scrollbar geometry
//! - `std.task` chunked async search with monotonic `query_gen` superseding and `select`
//! - Mid-search `CloseWindow` cancellation, quiescence, and exact `rows_created == rows_destroyed`
//! - Win32 GDI interactive host (`win32_host.zil`) full semantic + independent `zil-check` verification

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
    let dir = std::env::temp_dir().join(format!("zil-zui-vlist-{name}-{}", std::process::id()));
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

#[test]
fn zui_vlist_headless_virtualization_async_search_and_mid_flight_close_dual_backend() {
    let dir = temp_dir("headless");
    let entry = repo_root().join("examples/mainline/zui-vlist/main.zil");

    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("zui-vlist-{label}{}", std::env::consts::EXE_SUFFIX));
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
        assert_eq!(
            out.status.code(),
            Some(0),
            "zui-vlist headless scenario failed ({label}): exit={:?} stdout={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_vlist_win32_host_verifies_cleanly() {
    let entry = repo_root().join("examples/mainline/zui-vlist/win32_host.zil");

    // Verify on host target profile as well as explicit Windows x64 target profile.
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
