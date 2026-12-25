//! Dual-backend (`clang-o0`, `clang-o2`, `llvmapi-o0`, `llvmapi-o2`) native
//! execution tests for `std.net` POSIX TCP sockets (`Ipv4Addr`, `TcpListener`, `TcpStream`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-stdlib-net-tcp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&path, src).expect("write source");
    path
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

fn build_and_run_dual_units(
    dir: &Path,
    tag: &str,
    entry: &Path,
    units: usize,
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut expected: Option<(i32, Vec<u8>, Vec<u8>)> = None;
    let jobs = if units > 1 { 2 } else { 1 };
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!(
            "bin-{tag}-u{units}-{label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units, jobs },
            ..CompileOptions::default()
        };
        let report = session.compile_path(entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {} ({label}, units={units}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));

        let code = out.status.code().unwrap_or(-1);
        if let Some((prev_code, ref prev_stdout, ref prev_stderr)) = expected {
            assert_eq!(
                code,
                prev_code,
                "exit code mismatch for {} on {label} (units={units})",
                entry.display()
            );
            assert_eq!(
                out.stdout,
                *prev_stdout,
                "stdout mismatch for {} on {label} (units={units})",
                entry.display()
            );
            assert_eq!(
                out.stderr,
                *prev_stderr,
                "stderr mismatch for {} on {label} (units={units})",
                entry.display()
            );
        } else {
            expected = Some((code, out.stdout, out.stderr));
        }
    }
    expected.expect("at least one backend ran")
}

#[test]
fn std_net_loopback_echo_and_http_roundtrip_dual_backend_and_multi_cu() {
    let dir = temp_dir("echo-http");
    let entry = write_source(
        &dir,
        "main.zil",
        r#"
import std.io;
import std.net;
import std.string;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() { return false; }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    return true;
}

fn test_http_conn(listener: net.TcpListener^, addr: net.Ipv4Addr, port: i32) -> i32!io.Error {
    var client = net.TcpStream.connect(addr, port)!;
    var server = listener.accept()!;

    let req_bytes = "GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n";
    client.write_all(req_bytes)!;
    client.shutdown_write()!;

    let req_buf = server.read_to_end(4096)!;
    if !bytes_eq(req_buf.as_slice(), req_bytes) {
        return 3;
    }
    string.from_utf8(req_buf.as_slice(), 4096) match {
        .err(_) => { return 4; },
        .ok(req_str) => {
            string.starts_with(req_str^, "GET /health HTTP/1.0") match {
                .ok(ok) => { if !ok { return 5; } },
                .err(_) => { return 5; }
            };
            string.contains(req_str^, "Host: localhost") match {
                .ok(ok) => { if !ok { return 6; } },
                .err(_) => { return 6; }
            }
        }
    };

    let resp_bytes = "HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok";
    server.write_all(resp_bytes)!;
    server.shutdown_write()!;

    let resp_buf = client.read_to_end(4096)!;
    if !bytes_eq(resp_buf.as_slice(), resp_bytes) {
        return 7;
    }
    client.close()!;
    server.close()!;
    return 0;
}

fn test_echo_conn(listener: net.TcpListener^, port: i32) -> i32!io.Error {
    var client = net.TcpStream.connect(net.localhost(), port)!;
    var server = listener.accept()!;

    var empty_buf = [0u8];
    let zero_w = client.write(empty_buf[0..0]^)!;
    if zero_w != 0 { return 8; }
    let zero_r = server.read(empty_buf[0..0]~)!;
    if zero_r != 0 { return 9; }

    let msg = "echo-payload-0123456789";
    let first_written = client.write(msg)!;
    if first_written <= 0 || first_written > msg.len() { return 10; }
    if first_written < msg.len() {
        client.write_all(msg[first_written..msg.len()]^)!;
    }
    client.shutdown_write()!;

    var scratch = io.empty_buffer();
    var total: i64 = 0;
    loop {
        let n = server.read(scratch[0..8]~)!;
        if n == 0 { break; }
        server.write_all(scratch[0..n]^)!;
        total += n;
    }
    if total != msg.len() { return 11; }
    server.shutdown_write()!;

    let echoed = client.read_to_end(1024)!;
    if !bytes_eq(echoed.as_slice(), msg) { return 12; }
    return 0;
}

fn main() -> i32!io.Error {
    let lo = net.localhost();
    let explicit_lo = net.ipv4(127u8, 0u8, 0u8, 1u8);
    if lo.a != explicit_lo.a || lo.b != explicit_lo.b || lo.c != explicit_lo.c || lo.d != explicit_lo.d {
        return 1;
    }

    var listener = net.TcpListener.bind(lo, 0)!;
    let port = listener.local_port()!;
    if port <= 0 || port > 65535 {
        return 2;
    }

    let r1 = test_http_conn(listener^, explicit_lo, port)!;
    if r1 != 0 { return r1; }

    let r2 = test_echo_conn(listener^, port)!;
    if r2 != 0 { return r2; }

    listener.close()!;
    io.println("net-ok")!;
    return 0;
}
"#,
    );

    let (code1, stdout1, stderr1) = build_and_run_dual_units(&dir, "echo-http", &entry, 1);
    assert_eq!(code1, 0);
    assert_eq!(stdout1, b"net-ok\n");
    assert!(stderr1.is_empty());

    let (code2, stdout2, stderr2) = build_and_run_dual_units(&dir, "echo-http", &entry, 2);
    assert_eq!(code2, 0);
    assert_eq!(stdout2, b"net-ok\n");
    assert!(stderr2.is_empty());
}

#[test]
fn std_net_multithreaded_client_server_with_go_dual_backend() {
    let dir = temp_dir("threaded-tcp");
    let entry = write_source(
        &dir,
        "main.zil",
        r#"
import std.io;
import std.net;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() { return false; }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    return true;
}

fn send_via_mut_ref(stream: net.TcpStream~, payload: [u8]^) -> ()!io.Error {
    stream.write_all(payload)!;
    return stream.shutdown_write();
}

fn client_worker(port: i32) -> i32 {
    net.TcpStream.connect(net.localhost(), port) match {
        .err(_) => { return 10; },
        .ok(s) => {
            var stream = s;
            // Build a 4096-byte payload (> 256-byte read chunk) to exercise
            // multi-chunk streaming and Vec<u8> geometric growth.
            var payload: Vec<u8> = Vec.new();
            var i: i64 = 0;
            while i < 4096 {
                payload.push(u8(65 + (i % 26)));
                i += 1;
            }
            send_via_mut_ref(stream~, payload.as_slice()) match {
                .err(_) => { return 11; },
                .ok(_) => {}
            };
            stream.read_to_end(8192) match {
                .err(_) => { return 13; },
                .ok(reply) => {
                    if !bytes_eq(reply.as_slice(), payload.as_slice()) {
                        return 14;
                    }
                }
            };
            return 0;
        }
    };
}

fn main() -> i32!io.Error {
    let listener = net.TcpListener.bind(net.localhost(), 0)!;
    let port = listener.local_port()!;

    let client_task = go client_worker(port);
    var parent_rc: i32 = 0;
    listener.accept() match {
        .err(_) => { parent_rc = 20; },
        .ok(s) => {
            var srv = s;
            srv.read_to_end(8192) match {
                .err(_) => { parent_rc = 21; },
                .ok(req) => {
                    if req.len() != 4096 {
                        parent_rc = 22;
                    } else {
                        srv.write_all(req.as_slice()) match {
                            .err(_) => { parent_rc = 23; },
                            .ok(_) => {
                                srv.shutdown_write() match {
                                    .err(_) => { parent_rc = 24; },
                                    .ok(_) => {}
                                }
                            }
                        };
                    }
                }
            }
        }
    };
    let child_rc = client_task.wait();
    if child_rc != 0 { return child_rc; }
    if parent_rc != 0 { return parent_rc; }
    return 0;
}
"#,
    );

    let (code, stdout, stderr) = build_and_run_dual_units(&dir, "threaded-tcp", &entry, 1);
    assert_eq!(code, 0);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn std_net_errors_drop_cleanup_limits_and_sigpipe_safety_dual_backend() {
    let dir = temp_dir("errors-cleanup");
    let entry = write_source(
        &dir,
        "main.zil",
        r#"
import std.io;
import std.net;

fn check_read_limit(listener: net.TcpListener^, lo: net.Ipv4Addr, port: i32) -> i32!io.Error {
    var c = net.TcpStream.connect(lo, port)!;
    var s = listener.accept()!;
    c.write_all("0123456789")!;
    c.shutdown_write()!;
    s.read_to_end(-1) match {
        .ok(_) => { return 8; },
        .err(e) => {
            e match {
                io.Error.Capacity() => {},
                _ => { return 9; }
            }
        }
    };
    s.read_to_end(5) match {
        .ok(_) => { return 10; },
        .err(e) => {
            e match {
                io.Error.Capacity() => {},
                _ => { return 11; }
            }
        }
    };
    return 0;
}

fn check_exact_limit_and_post_close(listener: net.TcpListener^, lo: net.Ipv4Addr, port: i32) -> i32!io.Error {
    var c = net.TcpStream.connect(lo, port)!;
    var s = listener.accept()!;
    c.write_all("exact")!;
    c.shutdown_write()!;
    let exact_buf = s.read_to_end(5)!;
    if exact_buf.len() != 5 { return 12; }
    // Post-close operations on TcpStream must return .err, and second close is idempotent.
    c.close()!;
    c.close()!;
    var tmp = [0u8, 0u8];
    c.read(tmp[0..2]~) match {
        .ok(_) => { return 13; },
        .err(_) => {}
    };
    c.write("x") match {
        .ok(_) => { return 14; },
        .err(_) => {}
    };
    c.shutdown_write() match {
        .ok(_) => { return 15; },
        .err(_) => {}
    };
    return 0;
}

fn check_sigpipe_safety(listener: net.TcpListener^, lo: net.Ipv4Addr, port: i32) -> i32!io.Error {
    var c = net.TcpStream.connect(lo, port)!;
    var s = listener.accept()!;
    // Send data into s's receive buffer, then close s without reading so Linux
    // immediately sends TCP RST to c.
    c.write_all("trigger-rst")!;
    s.close()!;
    var saw_err = false;
    var attempts: i32 = 0;
    while attempts < 64 {
        c.write_all("after-peer-close-payload-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx") match {
            .ok(_) => { attempts += 1; },
            .err(_) => { saw_err = true; break; }
        };
    }
    if !saw_err { return 16; }
    return 0;
}

fn main() -> i32!io.Error {
    let lo = net.localhost();

    // 1. Invalid port validation on bind and connect.
    net.TcpListener.bind(lo, -1) match {
        .ok(_) => { return 1; },
        .err(_) => {}
    };
    net.TcpListener.bind(lo, 65536) match {
        .ok(_) => { return 2; },
        .err(_) => {}
    };
    net.TcpStream.connect(lo, -5) match {
        .ok(_) => { return 3; },
        .err(_) => {}
    };
    net.TcpStream.connect(lo, 70000) match {
        .ok(_) => { return 4; },
        .err(_) => {}
    };

    // 2. Explicit close (including idempotent second close), post-close error,
    //    and connect to closed/unused port returns .err.
    var temp_listener = net.TcpListener.bind(lo, 0)!;
    let closed_port = temp_listener.local_port()!;
    temp_listener.close()!;
    temp_listener.close()!;
    temp_listener.local_port() match {
        .ok(_) => { return 5; },
        .err(_) => {}
    };
    temp_listener.accept() match {
        .ok(_) => { return 6; },
        .err(_) => {}
    };
    net.TcpStream.connect(lo, closed_port) match {
        .ok(_) => { return 7; },
        .err(_) => {}
    };

    // 3. read_to_end byte limit enforcement and post-close stream checks.
    let listener = net.TcpListener.bind(lo, 0)!;
    let port = listener.local_port()!;
    let r1 = check_read_limit(listener^, lo, port)!;
    if r1 != 0 { return r1; }
    let r2 = check_exact_limit_and_post_close(listener^, lo, port)!;
    if r2 != 0 { return r2; }

    // 4. MSG_NOSIGNAL broken-peer write must return .err (EPIPE/ECONNRESET), not SIGPIPE.
    let r3 = check_sigpipe_safety(listener^, lo, port)!;
    if r3 != 0 { return r3; }

    // 5. Automatic Drop cleanup loop (> 1024 default ulimit -n, proves zero fd leaks).
    var round: i32 = 0;
    while round < 1100 {
        let ephemeral = net.TcpListener.bind(lo, 0)!;
        let ep_port = ephemeral.local_port()!;
        if ep_port <= 0 { return 17; }
        round += 1;
    }

    return 0;
}
"#,
    );

    let (code, stdout, stderr) = build_and_run_dual_units(&dir, "errors-cleanup", &entry, 1);
    assert_eq!(code, 0);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn std_net_rejects_mutable_methods_on_immutable_resource_bindings() {
    let dir = temp_dir("mutability-reject");

    let immutable_close = write_source(
        &dir,
        "immutable_close.zil",
        r#"
import std.io;
import std.net;

fn main() -> i32!io.Error {
    let listener = net.TcpListener.bind(net.localhost(), 0)!;
    listener.close()!;
    return 0;
}
"#,
    );
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&immutable_close, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "calling close() on immutable `let listener` must be rejected: {:?}",
        report.diagnostics
    );

    let shared_to_mut = write_source(
        &dir,
        "shared_to_mut.zil",
        r#"
import std.io;
import std.net;

fn touch(s: net.TcpStream~) -> ()!io.Error {
    return s.shutdown_write();
}

fn main() -> i32!io.Error {
    let listener = net.TcpListener.bind(net.localhost(), 0)!;
    let port = listener.local_port()!;
    let stream = net.TcpStream.connect(net.localhost(), port)!;
    touch(stream^)!;
    return 0;
}
"#,
    );
    let mut session2 = CompilationSession::new();
    let report2 = session2.compile_path(&shared_to_mut, &opts);
    assert_eq!(
        report2.status,
        ResultCategory::SafeReject,
        "passing shared `&stream` to `&mut net.TcpStream` must be rejected: {:?}",
        report2.diagnostics
    );
}

const WIN64_WINSOCK_LIFECYCLE_PROGRAM: &str = r#"
import std.io;
import std.net;

extern "C" fn probe_wsa_is_uninitialized() -> i32;
extern "C" fn probe_wsa_drain_refcount() -> i32;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() { return false; }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    return true;
}

fn run_loopback_round(round: i32) -> i32!io.Error {
    var listener = net.TcpListener.bind(net.localhost(), 0)!;
    let port = listener.local_port()!;
    var client = net.TcpStream.connect(net.localhost(), port)!;
    var server = listener.accept()!;

    // On odd rounds, close the listener BEFORE using the accepted stream to prove
    // accepted TcpStream holds its own independent WSAStartup reference.
    if round % 2 == 1 {
        listener.close()!;
        listener.close()!;
    }

    client.write_all("wsa-ping")!;
    client.shutdown_write()!;
    let req = server.read_to_end(64)!;
    if !bytes_eq(req.as_slice(), "wsa-ping") { return 21; }

    server.write_all("wsa-pong")!;
    server.shutdown_write()!;
    let resp = client.read_to_end(64)!;
    if !bytes_eq(resp.as_slice(), "wsa-pong") { return 22; }

    if round % 3 == 0 {
        client.close()!;
        client.close()!;
        server.close()!;
    }
    return 0;
}

fn run_failure_paths() -> i32!io.Error {
    let lo = net.localhost();
    // Capture an unused port, then close listener so connect() hits connection refused
    // after WSAStartup + socket() succeeded.
    var temp_listener = net.TcpListener.bind(lo, 0)!;
    let closed_port = temp_listener.local_port()!;
    temp_listener.close()!;

    var i: i32 = 0;
    while i < 5 {
        net.TcpStream.connect(lo, closed_port) match {
            .ok(_) => { return 31; },
            .err(_) => {}
        };
        i += 1;
    }

    net.TcpListener.bind(lo, -1) match {
        .ok(_) => { return 32; },
        .err(_) => {}
    };
    net.TcpStream.connect(lo, 70000) match {
        .ok(_) => { return 33; },
        .err(_) => {}
    };
    return 0;
}

fn main() -> i32!io.Error {
    var uninit: i32 = 0;
    unsafe { uninit = probe_wsa_is_uninitialized(); }
    if uninit != 1 { return 1; }

    // 20 rounds of connect/accept/read/write/close/Drop (including listener-first close).
    var round: i32 = 0;
    while round < 20 {
        let rc = run_loopback_round(round)!;
        if rc != 0 { return rc; }
        round += 1;
    }

    // Repeated connect-refused and invalid-port error paths must also balance WSAStartup/WSACleanup.
    let frc = run_failure_paths()!;
    if frc != 0 { return frc; }

    // Re-run another loopback round while the singleton reactor is active.
    let rc2 = run_loopback_round(1)!;
    if rc2 != 0 { return rc2; }

    // Every TcpListener and TcpStream across 21 rounds + failure paths (66+ handles)
    // has been closed/dropped: at most 1 Winsock reference may remain (the singleton
    // process-lifetime WSAPoll I/O reactor wake socket); 0 per-handle leaks allowed.
    var remaining: i32 = -1;
    unsafe { remaining = probe_wsa_drain_refcount(); }
    if remaining < 0 || remaining > 1 { return 40 + remaining; }

    return 0;
}
"#;

#[test]
fn win64_winsock_paired_lifecycle_verifies_and_emits_wsacleanup_for_windows_target() {
    use zil_base::{FileId, ModuleId, SourceUnit, TargetProfile};
    use zil_driver::compile_source;

    let report = compile_source(
        &SourceUnit::new(
            FileId(0),
            ModuleId(0),
            "win64_winsock_lifecycle.zil",
            WIN64_WINSOCK_LIFECYCLE_PROGRAM,
        ),
        &CompileOptions {
            stop_after: Stage::Verify,
            backend: NativeBackend::Clang,
            target: TargetProfile::windows_x64_llvm(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "Win64 Winsock lifecycle program must verify for Windows target: {:?}",
        report.diagnostics
    );
    assert_eq!(report.verification_runs, 1);

    #[cfg(unix)]
    {
        let dir = temp_dir("winsock-ir");
        let out_exe = dir.join("winsock_probe.exe");
        let ir_report = compile_source(
            &SourceUnit::new(
                FileId(0),
                ModuleId(0),
                "win64_winsock_lifecycle.zil",
                WIN64_WINSOCK_LIFECYCLE_PROGRAM,
            ),
            &CompileOptions {
                stop_after: Stage::Build,
                backend: NativeBackend::Clang,
                target: TargetProfile::windows_x64_llvm(),
                clang: Some(PathBuf::from("/bin/true")),
                output: Some(out_exe.clone()),
                ..CompileOptions::default()
            },
        );
        assert_eq!(ir_report.status, ResultCategory::Success);
        let ir = std::fs::read_to_string(format!("{}.ll", out_exe.display()))
            .expect("read emitted winsock IR");
        assert!(ir.contains("@WSAStartup"), "missing @WSAStartup");
        assert!(ir.contains("@WSACleanup"), "missing @WSACleanup");
        assert!(ir.contains("@closesocket"), "missing @closesocket");
    }
}

#[cfg(target_os = "windows")]
#[test]
fn win64_native_winsock_paired_lifecycle_and_refcount_zero() {
    let dir = temp_dir("win64-winsock-refcount");
    let entry = write_source(&dir, "main.zil", WIN64_WINSOCK_LIFECYCLE_PROGRAM);
    let probe_c = dir.join("winsock_probe.c");
    std::fs::write(
        &probe_c,
        r#"
#include <stdint.h>
#include <winsock2.h>

int32_t probe_wsa_is_uninitialized(void) {
    int rc = WSACleanup();
    if (rc == SOCKET_ERROR && WSAGetLastError() == WSANOTINITIALISED) {
        return 1;
    }
    return 0;
}

int32_t probe_wsa_drain_refcount(void) {
    int32_t count = 0;
    while (count < 100) {
        int rc = WSACleanup();
        if (rc == SOCKET_ERROR && WSAGetLastError() == WSANOTINITIALISED) {
            return count;
        }
        if (rc != 0) {
            return -1;
        }
        count += 1;
    }
    return count;
}
"#,
    )
    .expect("write winsock_probe.c");

    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("winsock_refcount_{label}.exe"));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                extra_c_sources: vec![probe_c.clone()],
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "Win64 Winsock lifecycle build failed ({label}): {:?}",
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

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
            "Win64 Winsock refcount==0 check failed with exit code {:?} ({label})",
            out.status.code()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
