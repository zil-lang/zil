use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zil-cli-single-pipeline-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_check_admits_valid_and_rejects_safety_and_unused_ct_errors() {
    let dir = Scratch::new();
    let ok_src = dir.0.join("ok.zil");
    fs::write(&ok_src, "fn main() -> i32 { return 7; }\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", ok_src.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"status\":\"Success\""), "{text}");
    assert!(text.contains("\"verification_runs\":1"), "{text}");

    let bad_borrow = dir.0.join("bad_borrow.zil");
    fs::write(
        &bad_borrow,
        "fn leak() -> i32^ { let x = 1; return x^; }\nfn main() -> i32 { return 0; }\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", bad_borrow.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"status\":\"SafeReject\""), "{text}");
    assert!(text.contains("\"verification_runs\":0"), "{text}");

    let bad_ct = dir.0.join("bad_ct.zil");
    fs::write(
        &bad_ct,
        "fn unused(t: Type) -> i32 { return missing_sym; }\nfn main() -> i32 { return 0; }\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", bad_ct.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"phase\":\"ct\""), "{text}");
    assert!(text.contains("\"status\":\"SafeReject\""), "{text}");
}

#[test]
fn cli_build_and_run_execute_store_and_bytes_at_o0_and_o2() {
    let dir = Scratch::new();
    let src = dir.0.join("app.zil");
    fs::write(
        &src,
        r#"
fn main() -> i32 {
    var b: Vec<u8> = Vec.new();
    b.push(u8(12));
    b.push(u8(30));
    let v = b.as_slice();
    return i32(v[0]) + i32(v[1]);
}
"#,
    )
    .unwrap();
    for opt in ["O0", "O2"] {
        let exe = dir
            .0
            .join(format!("app_{opt}{}", std::env::consts::EXE_SUFFIX));
        let build = Command::new(env!("CARGO_BIN_EXE_zil"))
            .args([
                "build",
                src.to_str().unwrap(),
                "-o",
                exe.to_str().unwrap(),
                "--opt",
                opt,
                "--json",
            ])
            .output()
            .unwrap();
        assert!(build.status.success(), "build failed at {opt}: {build:?}");
        let run = Command::new(&exe).status().unwrap();
        assert_eq!(run.code(), Some(42), "expected 42 at {opt}");
    }
}

#[test]
fn cli_resident_reuses_parse_and_always_runs_fresh_verify() {
    let dir = Scratch::new();
    let src = dir.0.join("res.zil");
    fs::write(&src, "fn main() -> i32 { return 0; }\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", src.to_str().unwrap(), "--resident", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let req = "compile\ncompile\nquit\n";
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("\"disposition\":\"reused\""), "{text}");
    assert!(text.contains("\"verification_runs\":1"), "{text}");
}

#[test]
fn cli_async_deployment_flags_and_capacity_report() {
    let dir = Scratch::new();
    let src = dir.0.join("bm.zil");
    fs::write(
        &src,
        "fn work(x: i32) -> i32 {\n    yield_now();\n    return x + 1;\n}\nfn main() -> i32 {\n    let t = go { work(41) };\n    return t.wait();\n}\n",
    )
    .unwrap();
    let ok = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            src.to_str().unwrap(),
            "--bare-metal",
            "--no-heap",
            "--fallible-capacity",
            "--default-task-capacity",
            "1",
            "--ram-budget",
            "65536",
            "--async-capacity-report",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    let out = String::from_utf8(ok.stdout).unwrap();
    assert!(
        out.contains("\"async_capacity_report\":{\"entries\":["),
        "{out}"
    );
    assert!(out.contains("\"total_ram_upper_bound\":"), "{out}");

    // Bare-metal without --with-blocking-pool rejects blocking(...), while --with-blocking-pool accepts.
    let blk = dir.0.join("bm_block.zil");
    fs::write(
        &blk,
        "fn main() -> i32 {\n    return blocking(() -> i32 => 7);\n}\n",
    )
    .unwrap();
    let rej = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args(["check", blk.to_str().unwrap(), "--bare-metal", "--json"])
        .output()
        .unwrap();
    assert!(!rej.status.success(), "expected SafeReject: {rej:?}");
    let rej_out = String::from_utf8(rej.stdout).unwrap();
    assert!(rej_out.contains("E-ASYNC-BARE-METAL-BLOCKING"), "{rej_out}");

    let acc = Command::new(env!("CARGO_BIN_EXE_zil"))
        .args([
            "check",
            blk.to_str().unwrap(),
            "--with-blocking-pool",
            "--bare-metal",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(acc.status.success(), "{acc:?}");
}

#[test]
fn cli_separate_process_cross_package_semantic_cache_hit_edit_and_restore() {
    let dir = Scratch::new();
    let dep_dir = dir.0.join("dep");
    let app_dir = dir.0.join("app");
    let sem_cache = dir.0.join("sem-cache");
    fs::create_dir_all(&dep_dir).unwrap();
    fs::create_dir_all(&app_dir).unwrap();

    fs::write(dep_dir.join("Zil.toml"), "[package]\nroot = \"lib.zil\"\n").unwrap();
    fs::write(
        app_dir.join("Zil.toml"),
        "[package]\nroot = \"main.zil\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n",
    )
    .unwrap();

    let dep_v1 = r#"
fn priv_run<F: Fn~(i64) -> i64>(_cb: F~, x: i64) -> i64 {
    return x + 1;
}

pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_run(cb, x);
}
"#;
    let dep_v1_arith = r#"
fn priv_run<F: Fn~(i64) -> i64>(_cb: F~, x: i64) -> i64 {
    return x + 2;
}

pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_run(cb, x);
}
"#;
    let dep_v2_susp = r#"
fn priv_run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return cb(x);
}

pub fn run<F: Fn~(i64) -> i64>(cb: F~, x: i64) -> i64 {
    return priv_run(cb, x);
}
"#;
    fs::write(dep_dir.join("lib.zil"), dep_v1).unwrap();
    fs::write(
        app_dir.join("peer.zil"),
        "pub fn helper_a(x: i64) -> i64 { return x * 3; }\npub fn helper_b(x: i64) -> i64 { return helper_a(x) + 7; }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("main.zil"),
        r#"
import dep;
import peer;

fn main() -> i32 {
    var cb = (x: i64) -> i64 => {
        yield_now();
        return x + 10;
    };
    let a = sync {
        dep.run(cb~, 5)
    };
    return i32(a + peer.helper_b(2));
}
"#,
    )
    .unwrap();

    let run_lock = || {
        let out = Command::new(env!("CARGO_BIN_EXE_zil"))
            .args(["lock", app_dir.to_str().unwrap()])
            .output()
            .expect("spawn zil lock process");
        assert!(
            out.status.success(),
            "zil lock failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_lock();

    let run_zil = |with_cache: bool| -> (bool, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zil"));
        cmd.args(["check", app_dir.to_str().unwrap(), "--json"]);
        if with_cache {
            cmd.args(["--semantic-cache", sem_cache.to_str().unwrap()]);
        }
        let out = cmd.output().expect("spawn separate zil process");
        let text = String::from_utf8(out.stdout).expect("utf8 json output");
        (out.status.success(), text)
    };

    // 1. Cold separate process populates on-disk `.zsem` / `.zbase`.
    let (ok1, j1) = run_zil(true);
    assert!(ok1, "cold process v1 failed: {j1}");
    assert!(j1.contains("\"status\":\"Success\""), "{j1}");
    assert!(j1.contains("\"cache_hit\":false"), "{j1}");
    assert!(j1.contains("\"verification_runs\":1"), "{j1}");

    // 2. Warm separate OS process hits on-disk `.zsem` and still runs fresh verification.
    let (ok2, j2) = run_zil(true);
    assert!(ok2, "warm process v1 failed: {j2}");
    assert!(j2.contains("\"status\":\"Success\""), "{j2}");
    assert!(j2.contains("\"cache_hit\":true"), "{j2}");
    assert!(j2.contains("\"verification_runs\":1"), "{j2}");

    // 3. Non-breaking private arithmetic edit in `dep`: cached process matches cold process
    //    and reuses unchanged `app`/`peer` functions from `.zbase`.
    fs::write(dep_dir.join("lib.zil"), dep_v1_arith).unwrap();
    run_lock();
    let (ok3_c, j3_c) = run_zil(true);
    let (ok3_f, j3_f) = run_zil(false);
    assert!(ok3_c && ok3_f, "non-breaking edit failed: {j3_c}\n{j3_f}");
    assert!(
        !j3_c.contains("\"reused_typeck_fns\":0,"),
        "separate process must reuse unchanged peer fns via .zbase: {j3_c}"
    );

    // 4. Breaking private-helper edit in `dep` (adds generic `CallableParam` suspend condition):
    //    cached separate process MUST reject identically to cold separate process.
    fs::write(dep_dir.join("lib.zil"), dep_v2_susp).unwrap();
    run_lock();
    let (ok4_c, j4_c) = run_zil(true);
    let (ok4_f, j4_f) = run_zil(false);
    assert!(
        !ok4_c && !ok4_f,
        "breaking dep edit must reject: {j4_c}\n{j4_f}"
    );
    assert!(j4_c.contains("\"status\":\"SafeReject\""), "{j4_c}");
    assert!(j4_f.contains("\"status\":\"SafeReject\""), "{j4_f}");
    assert!(
        j4_c.to_lowercase().contains("sync") && j4_f.to_lowercase().contains("sync"),
        "breaking dep edit must specifically trigger sync suspension rejection:\ncached: {j4_c}\ncold: {j4_f}"
    );

    // 5. Restore `dep` to v1: cached separate process succeeds (and hits `.zsem`) identically to cold.
    fs::write(dep_dir.join("lib.zil"), dep_v1).unwrap();
    run_lock();
    let (ok5_c, j5_c) = run_zil(true);
    let (ok5_f, j5_f) = run_zil(false);
    assert!(ok5_c && ok5_f, "restore v1 failed: {j5_c}\n{j5_f}");
    assert!(j5_c.contains("\"cache_hit\":true"), "{j5_c}");
    assert!(j5_c.contains("\"verification_runs\":1"), "{j5_c}");
}
