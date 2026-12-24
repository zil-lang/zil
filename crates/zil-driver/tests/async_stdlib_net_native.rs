//! Dual-backend tests for colorless non-blocking async `std.net` (TCP & UDP):
//! - Concurrent multi-connection TCP server (`go@conns` + `select` stop signal),
//!   256 KiB write/read backpressure, half-close (`shutdown_write`), and zero-fd-leak
//!   verification across Clang O0/O2 & LLVM-API O0/O2.
//! - Native `select { c = listener.accept() => ..., _ = task.sleep_ms(t) => ... }`
//!   and `task.timeout_ms(...)` cooperative cancellation & quiescence.
//! - `UdpSocket` async datagram echo (`send_to` / `recv_from`) & `select` timeout.
//! - Colorless static rejection inside `with sync` and `sync { ... }`.
//! - Linux ASAN/LSAN & TSAN cleanliness and Win64 `WSAPoll` + `std.net` full
//!   `zil-llvm-api` & `clang` IR verification.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit, TargetProfile};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
    compile_source,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-net-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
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

const ASYNC_STD_NET_SUITE_SRC: &str = r#"
import std.io;
import std.net;
import std.task;

fn echo_conn_task(conn: net.TcpStream, served: AtomicI64^) -> i32 {
    var stream = conn;
    stream.read_to_end(524288i64) match {
        .err(_) => { return 11; },
        .ok(data) => {
            stream.write_all(data.as_slice()) match {
                .err(_) => { return 12; },
                .ok(_) => {}
            };
            stream.flush() match {
                .err(_) => { return 13; },
                .ok(_) => {}
            };
            stream.shutdown_write() match {
                .err(_) => { return 14; },
                .ok(_) => {}
            };
            stream.close() match {
                .err(_) => { return 15; },
                .ok(_) => {}
            };
            let _ = atomic_fetch_add_ordered(served, 1i64, MemoryOrder.AcqRel);
            return 0;
        }
    };
}

fn serve_echo_listener(
    listener: net.TcpListener^,
    stop_sig: task.Signal^,
    served: AtomicI64^
) -> i32 {
    var err_rc: i32 = 0;
    conns: {
        var tasks: Vec<Task<@conns, i32>> = Vec.new();
        var running = true;
        while running {
            select {
                res = listener.accept() => {
                    res match {
                        .err(_) => {
                            err_rc = 22;
                            running = false;
                        },
                        .ok(stream) => {
                            tasks.push(go@conns echo_conn_task(stream, served))
                        }
                    }
                }
                _ = stop_sig.wait() => {
                    running = false;
                }
            };
        }
        loop {
            tasks.pop() match {
                Option.Some(t) => {
                    let rc = t.wait();
                    if rc != 0 && err_rc == 0 { err_rc = rc; }
                },
                Option.None() => { break; }
            };
        }
    }
    return err_rc;
}

fn tcp_server_task(
    port_cell: AtomicI32^,
    ready_sig: task.Signal^,
    stop_sig: task.Signal^,
    served: AtomicI64^
) -> i32 {
    net.TcpListener.bind(net.localhost(), 0) match {
        .err(_) => {
            atomic_store_ordered(port_cell, -1, MemoryOrder.Release);
            ready_sig.fire();
            return 20;
        },
        .ok(bound) => {
            var listener = bound;
            var port: i32 = 0;
            listener.local_port() match {
                .err(_) => {
                    atomic_store_ordered(port_cell, -2, MemoryOrder.Release);
                    ready_sig.fire();
                    return 21;
                },
                .ok(p) => { port = p; }
            };
            atomic_store_ordered(port_cell, port, MemoryOrder.Release);
            ready_sig.fire();

            let err_rc = serve_echo_listener(listener^, stop_sig, served);
            listener.close() match {
                .err(_) => { return 23; },
                .ok(_) => {}
            };
            return err_rc;
        }
    };
}

fn small_client_task(port: i32, id: i32) -> i32 {
    var payload: Vec<u8> = Vec.new();
    var k: i32 = 0;
    while k < 32 {
        payload.push(u8((id + k) % 251));
        k += 1;
    }
    net.TcpStream.connect(net.localhost(), port) match {
        .err(_) => { return 30; },
        .ok(conn) => {
            var stream = conn;
            stream.write_all(payload.as_slice()) match {
                .err(_) => { return 31; },
                .ok(_) => {}
            };
            stream.shutdown_write() match {
                .err(_) => { return 32; },
                .ok(_) => {}
            };
            stream.read_to_end(65536i64) match {
                .err(_) => { return 33; },
                .ok(got) => {
                    stream.close() match {
                        .err(_) => { return 34; },
                        .ok(_) => {}
                    };
                    if got.len() != payload.len() { return 35; }
                    var i: i64 = 0i64;
                    while i < payload.len() {
                        if got[i] != payload[i] { return 36; }
                        i += 1i64;
                    }
                    return 0;
                }
            }
        }
    };
}

fn run_client_wave(port: i32) -> i32 {
    var cli_rc: i32 = 0;
    wave: {
        var clients: Vec<Task<@wave, i32>> = Vec.new();
        var i: i32 = 0;
        while i < 48 {
            clients.push(go@wave small_client_task(port, i));
            i += 1;
        }
        loop {
            clients.pop() match {
                Option.Some(t) => {
                    let rc = t.wait();
                    if rc != 0 && cli_rc == 0 { cli_rc = rc; }
                },
                Option.None() => { break; }
            };
        }
    }
    return cli_rc;
}

// 1. 48 concurrent TCP clients + 256 KiB backpressure stream + half-close.
fn test_tcp_concurrent_and_backpressure() -> i32 {
    let port_cell = AtomicI32.new(0);
    let ready_sig = task.Signal.new();
    let stop_sig = task.Signal.new();
    let served = AtomicI64.new(0i64);
    var srv_rc: i32 = 0;
    var cli_rc: i32 = 0;
    srv: {
        let st = go@srv tcp_server_task(port_cell^, ready_sig^, stop_sig^, served^);
        var port: i32 = 0;
        loop {
            port = atomic_load_ordered(port_cell^, MemoryOrder.Acquire);
            if port != 0 { break; }
            ready_sig.wait();
        }
        if port <= 0 {
            cli_rc = 40;
        } else {
            cli_rc = run_client_wave(port);
            // 256 KiB backpressure stream: send full payload while peer buffers & echoes.
            if cli_rc == 0 {
                var big: Vec<u8> = Vec.new();
                var k: i64 = 0i64;
                while k < 262144i64 {
                    big.push(u8(k % 251i64));
                    k += 1i64;
                }
                net.TcpStream.connect(net.localhost(), port) match {
                    .err(_) => { cli_rc = 41; },
                    .ok(conn) => {
                        var stream = conn;
                        stream.write_all(big.as_slice()) match {
                            .err(_) => { cli_rc = 42; },
                            .ok(_) => {}
                        };
                        if cli_rc == 0 {
                            stream.shutdown_write() match {
                                .err(_) => { cli_rc = 43; },
                                .ok(_) => {}
                            };
                        }
                        if cli_rc == 0 {
                            stream.read_to_end(524288i64) match {
                                .err(_) => { cli_rc = 44; },
                                .ok(got) => {
                                    if got.len() != big.len() {
                                        cli_rc = 45;
                                    } else {
                                        var idx: i64 = 0i64;
                                        while idx < big.len() {
                                            if got[idx] != big[idx] {
                                                cli_rc = 46;
                                                break;
                                            }
                                            idx += 1i64;
                                        }
                                    }
                                }
                            };
                        }
                        let _ = stream.close();
                    }
                };
            }
        }
        stop_sig.fire();
        srv_rc = st.wait();
    }
    if srv_rc != 0 { return srv_rc; }
    if cli_rc != 0 { return cli_rc; }
    if atomic_load_ordered(served^, MemoryOrder.Acquire) != 49i64 { return 47; }
    return 0;
}

// 2. Native select { c = listener.accept() => ..., _ = task.sleep_ms(15u64) => ... }
//    and task.timeout_ms cancellation on idle read.
fn idle_read_worker(conn: net.TcpStream) -> i32 {
    var stream = conn;
    var buf: [u8; 16] = [
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
    ];
    stream.read(buf[0..16]~) match {
        .ok(n) => { return i32(n); },
        .err(_) => { return -1; }
    };
}

fn accept_once_and_hold(listener: net.TcpListener^, done: task.Signal^) -> i32 {
    listener.accept() match {
        .err(_) => { return 51; },
        .ok(s) => {
            var stream = s;
            // Keep accepted socket open until client cancels its idle read, then close.
            done.wait();
            let _ = stream.close();
            return 0;
        }
    };
}

fn run_timeout_cancel_probe(listener: net.TcpListener^, port: i32) -> i32 {
    let done = task.Signal.new();
    var peer_rc: i32 = 0;
    var read_timed_out = false;
    tgrp: {
        let peer = go@tgrp accept_once_and_hold(listener, done^);
        net.TcpStream.connect(net.localhost(), port) match {
            .err(_) => { return 53; },
            .ok(conn) => {
                task.timeout_ms(15u64, () => idle_read_worker(conn)) match {
                    Option.None() => { read_timed_out = true; },
                    Option.Some(_) => { read_timed_out = false; }
                }
            }
        };
        done.fire();
        peer_rc = peer.wait();
    }
    if peer_rc != 0 { return peer_rc; }
    if !read_timed_out { return 54; }
    return 0;
}

fn test_select_accept_timeout_and_task_timeout() -> i32 {
    net.TcpListener.bind(net.localhost(), 0) match {
        .err(_) => { return 50; },
        .ok(bound) => {
            var listener = bound;
            var port: i32 = 0;
            listener.local_port() match {
                .err(_) => { return 51; },
                .ok(p) => { port = p; }
            };
            // No client connects: select must hit sleep_ms timeout cleanly.
            var timed_out = false;
            select {
                res = listener.accept() => {
                    res match {
                        .ok(s) => { var st = s; let _ = st.close(); },
                        .err(_) => {}
                    };
                    timed_out = false;
                }
                _ = task.sleep_ms(15u64) => { timed_out = true; }
            }
            if !timed_out { return 52; }
            let rc = run_timeout_cancel_probe(listener^, port);
            let _ = listener.close();
            return rc;
        }
    };
}

// 3. UdpSocket async datagram echo & select timeout.
fn udp_echo_server(sock: net.UdpSocket^, count: i32) -> i32 {
    var buf: [u8; 64] = [
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
    ];
    var i: i32 = 0;
    while i < count {
        sock.recv_from(buf[0..64]~) match {
            .err(_) => { return 61; },
            .ok(dg) => {
                sock.send_to(buf[0..dg.len]^, dg.ip, dg.port) match {
                    .err(_) => { return 62; },
                    .ok(sent) => {
                        if sent != dg.len { return 63; }
                    }
                }
            }
        };
        i += 1;
    }
    return 0;
}

fn run_udp_roundtrip(srv: net.UdpSocket^, cli: net.UdpSocket^, srv_port: i32) -> i32 {
    var srv_rc: i32 = 0;
    ugrp: {
        let st = go@ugrp udp_echo_server(srv, 16);
        var i: i32 = 0;
        var rbuf: [u8; 64] = [
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
            0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        ];
        while i < 16 {
            let msg: [u8; 4] = [u8(65 + i), 90u8, 73u8, 76u8];
            cli.send_to(msg[0..4]^, net.localhost(), srv_port) match {
                .err(_) => { return 64; },
                .ok(n) => { if n != 4i64 { return 65; } }
            };
            cli.recv_from(rbuf[0..64]~) match {
                .err(_) => { return 66; },
                .ok(dg) => {
                    if dg.len != 4i64 || dg.port != srv_port || rbuf[0] != u8(65 + i) {
                        return 67;
                    }
                }
            };
            i += 1;
        }
        srv_rc = st.wait();
    }
    return srv_rc;
}

fn test_udp_async_echo_and_timeout() -> i32 {
    net.UdpSocket.bind(net.localhost(), 0) match {
        .err(_) => { return 60; },
        .ok(srv_bound) => {
            var srv = srv_bound;
            var srv_port: i32 = 0;
            srv.local_port() match {
                .err(_) => { return 61; },
                .ok(p) => { srv_port = p; }
            };
            net.UdpSocket.bind(net.localhost(), 0) match {
                .err(_) => { return 62; },
                .ok(cli_bound) => {
                    var cli = cli_bound;
                    // First verify select timeout on idle UDP socket.
                    var idle_buf: [u8; 16] = [
                        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
                        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
                    ];
                    var udp_timed_out = false;
                    select {
                        _ = cli.recv_from(idle_buf[0..16]~) => { udp_timed_out = false; }
                        _ = task.sleep_ms(12u64) => { udp_timed_out = true; }
                    }
                    if !udp_timed_out { return 63; }
                    let srv_rc = run_udp_roundtrip(srv^, cli^, srv_port);
                    let _ = cli.close();
                    let _ = srv.close();
                    return srv_rc;
                }
            }
        }
    };
}

fn main() -> i32 {
    let r1 = test_tcp_concurrent_and_backpressure();
    if r1 != 0 { return r1; }
    let r2 = test_select_accept_timeout_and_task_timeout();
    if r2 != 0 { return r2; }
    let r3 = test_udp_async_echo_and_timeout();
    if r3 != 0 { return r3; }
    return 0;
}
"#;

#[test]
fn async_stdlib_net_tcp_udp_select_timeout_dual_backend() {
    let dir = temp_dir("suite");
    let entry = dir.join("async_net_suite.zil");
    std::fs::write(&entry, ASYNC_STD_NET_SUITE_SRC).expect("write suite");

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!("suite_{cfg_label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "async_net_suite ({cfg_label}) failed to build: {:?}",
            report.diagnostics
        );
        let output = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run async_net_suite");
        assert_eq!(
            output.status.code(),
            Some(0),
            "async_net_suite ({cfg_label}) exited with {:?}\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
const LINUX_ZERO_FD_LEAK_SRC: &str = r#"
import std.net;
import std.task;

extern "C" fn pipe(fds: i32~&) -> i32;
extern "C" fn close(fd: i32) -> i32;

fn probe_lowest_fd() -> i32 {
    var fds: [i32; 2] = [-1, -1];
    var rc: i32 = -1;
    unsafe { rc = pipe(fds[0].~&); }
    if rc != 0 { return -1; }
    let low = fds[0];
    unsafe {
        close(fds[0]);
        close(fds[1]);
    }
    return low;
}

fn run_one_roundtrip(l: net.TcpListener^, port: i32) -> bool {
    var ok = true;
    s: {
        let acc = go@s fn_accept(l);
        net.TcpStream.connect(net.localhost(), port) match {
            .err(_) => { ok = false; },
            .ok(c) => {
                var cs = c;
                let _ = cs.write_all("ok");
                let _ = cs.shutdown_write();
                let _ = cs.read_to_end(64i64);
                let _ = cs.close();
            }
        };
        if !acc.wait() { ok = false; }
    }
    return ok;
}

fn one_roundtrip() -> bool {
    net.TcpListener.bind(net.localhost(), 0) match {
        .err(_) => { return false; },
        .ok(b) => {
            var l = b;
            var port: i32 = 0;
            l.local_port() match { .ok(p) => { port = p; }, .err(_) => { return false; } };
            let ok = run_one_roundtrip(l^, port);
            let _ = l.close();
            return ok;
        }
    };
}

fn fn_accept(l: net.TcpListener^) -> bool {
    l.accept() match {
        .err(_) => { return false; },
        .ok(s) => {
            var st = s;
            let _ = st.read_to_end(64i64);
            let _ = st.write_all("ok");
            let _ = st.shutdown_write();
            let _ = st.close();
            return true;
        }
    };
}

fn main() -> i32 {
    // Warm up lazy epoll + eventfd singletons before capturing baseline fd.
    if !one_roundtrip() { return 1; }
    let before = probe_lowest_fd();
    if before < 0 { return 2; }

    var i: i32 = 0;
    while i < 32 {
        if !one_roundtrip() { return 3; }
        i += 1;
    }

    // Also run cancelled select accept + UDP roundtrip.
    net.TcpListener.bind(net.localhost(), 0) match {
        .err(_) => { return 4; },
        .ok(b) => {
            var l = b;
            select {
                res = l.accept() => {
                    res match {
                        .ok(s) => { var st = s; let _ = st.close(); },
                        .err(_) => {}
                    }
                }
                _ = task.sleep_ms(5u64) => {}
            }
            let _ = l.close();
        }
    };
    net.UdpSocket.bind(net.localhost(), 0) match {
        .err(_) => { return 5; },
        .ok(u) => {
            var uu = u;
            let _ = uu.close();
        }
    };

    let after = probe_lowest_fd();
    if after != before { return 6; }
    return 0;
}
"#;

#[cfg(target_os = "linux")]
#[test]
fn linux_async_stdlib_net_zero_fd_leak() {
    let dir = temp_dir("zero-fd-leak");
    let entry = dir.join("zero_fd_leak.zil");
    std::fs::write(&entry, LINUX_ZERO_FD_LEAK_SRC).expect("write source");
    let exe = dir.join("zero_fd_leak");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "zero_fd_leak build failed: {:?}",
        report.diagnostics
    );
    let out = Command::new(&exe)
        .stdin(Stdio::null())
        .output()
        .expect("run zero_fd_leak");
    assert_eq!(
        out.status.code(),
        Some(0),
        "zero_fd_leak failed with {:?}",
        out.status.code()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn clang_supports_sanitizer(flag: &str) -> bool {
    let dir = std::env::temp_dir().join(format!(
        "zil-net-san-probe-{}-{}",
        flag.replace('=', "_"),
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let c_path = dir.join("probe.c");
    let exe_path = dir.join("probe");
    let _ = std::fs::write(&c_path, "int main(void) { return 0; }\n");
    let ok = Command::new("clang")
        .arg(flag)
        .arg(&c_path)
        .arg("-o")
        .arg(&exe_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_dir_all(&dir);
    ok
}

#[cfg(target_os = "linux")]
#[test]
fn linux_async_stdlib_net_asan_and_tsan_clean() {
    let dir = temp_dir("linux-san");
    let entry = dir.join("net_san.zil");
    std::fs::write(&entry, ASYNC_STD_NET_SUITE_SRC).expect("write source");
    let ir_out = dir.join("net_san");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(ir_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "IR emit failed: {:?}",
        report.diagnostics
    );
    let ll_path = PathBuf::from(format!("{}.ll", ir_out.display()));

    let mut ran_count = 0usize;
    for (name, flag, extra_env) in [
        (
            "asan",
            "-fsanitize=address",
            Some(("ASAN_OPTIONS", "detect_leaks=1")),
        ),
        (
            "tsan",
            "-fsanitize=thread",
            Some(("TSAN_OPTIONS", "halt_on_error=1")),
        ),
    ] {
        if !clang_supports_sanitizer(flag) {
            continue;
        }
        let san_exe = dir.join(format!("net_{name}"));
        let cc = Command::new("clang")
            .args(["-O1", "-g", flag, "-Wno-override-module"])
            .arg(&ll_path)
            .args(["-lpthread", "-lm", "-o"])
            .arg(&san_exe)
            .output()
            .expect("invoke clang sanitizer");
        assert!(
            cc.status.success(),
            "clang {flag} failed:\n{}",
            String::from_utf8_lossy(&cc.stderr)
        );
        let mut cmd = Command::new(&san_exe);
        cmd.stdin(Stdio::null());
        if let Some((k, v)) = extra_env {
            cmd.env(k, v);
        }
        let run = cmd.output().expect("run sanitizer binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "{name} failed with {:?}\nstdout: {}\nstderr: {}",
            run.status.code(),
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        ran_count += 1;
    }
    assert!(
        ran_count > 0,
        "expected clang with ASAN or TSAN runtime on Linux test host"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stdlib_net_rejected_in_with_sync_and_sync_block() {
    let cases = [
        (
            "with_sync_rejects_tcp_accept",
            r#"
import std.net;
fn bad(l: net.TcpListener^) -> i32 with sync {
    l.accept() match { .ok(_) => { return 0; }, .err(_) => { return 1; } };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "sync_block_rejects_tcp_connect",
            r#"
import std.net;
fn main() -> i32 {
    return sync {
        net.TcpStream.connect(net.localhost(), 80) match {
            .ok(_) => { 0 },
            .err(_) => { 1 }
        }
    };
}
"#,
        ),
        (
            "with_sync_rejects_tcp_read",
            r#"
import std.net;
fn bad(s: net.TcpStream~) -> i32 with sync {
    var b: [u8; 4] = [0u8, 0u8, 0u8, 0u8];
    s.read(b[0..4]~) match { .ok(n) => { return i32(n); }, .err(_) => { return -1; } };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "sync_block_rejects_udp_recv",
            r#"
import std.net;
fn bad(u: net.UdpSocket^) -> i32 {
    var b: [u8; 4] = [0u8, 0u8, 0u8, 0u8];
    return sync {
        u.recv_from(b[0..4]~) match { .ok(r) => { i32(r.len) }, .err(_) => { -1 } }
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
    ];

    for (name, src) in cases {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), format!("{name}.zil"), src);
        let report = compile_source(
            &unit,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "{name} must be SafeReject, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
    }
}

#[cfg(unix)]
#[test]
fn win64_async_stdlib_net_ir_and_llvmapi_preflight() {
    let dir = temp_dir("win64-net-ir");
    let win_out = dir.join("win_net.exe");
    let unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "win_async_net.zil",
        ASYNC_STD_NET_SUITE_SRC,
    );
    let report = compile_source(
        &unit,
        &CompileOptions {
            stop_after: Stage::Build,
            target: TargetProfile::windows_x64_llvm(),
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(win_out.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "Win64 async std.net IR emit failed: {:?}",
        report.diagnostics
    );
    let win_ll = PathBuf::from(format!("{}.ll", win_out.display()));
    let win_ir = std::fs::read_to_string(&win_ll).expect("read win_net.exe.ll");
    assert!(win_ir.contains("target triple = \"x86_64-pc-windows-msvc\""));
    for required in [
        "@WSAPoll",
        "@WSAStartup",
        "@ioctlsocket",
        "@closesocket",
        "@__zil_async_io_arm",
        "@__zil_async_io_close",
    ] {
        assert!(
            win_ir.contains(required),
            "Win64 async std.net IR missing {required}"
        );
    }
    for forbidden in ["@epoll_create1", "@epoll_wait", "@accept4"] {
        assert!(
            !win_ir.contains(forbidden),
            "Win64 async std.net IR must not contain Linux symbol {forbidden}"
        );
    }

    // Full zil-llvm-api structured preflight (guarantees zero duplicate decls or unsupported ops).
    zil_backend_llvm::preflight_structured_ir(
        &win_ir,
        "x86_64-pc-windows-msvc",
        "win64-async-stdlib-net",
    )
    .expect("Win64 async std.net IR must pass full zil-llvm-api preflight");

    // Full clang LLVM IR verify & Win64 codegen.
    let obj = dir.join("win_net.obj");
    let check = Command::new("clang")
        .args([
            "-x",
            "ir",
            "--target=x86_64-pc-windows-msvc",
            "-O2",
            "-c",
            "-Wno-override-module",
        ])
        .arg(&win_ll)
        .args(["-o"])
        .arg(&obj)
        .output()
        .expect("clang verify win64 net IR");
    assert!(
        check.status.success(),
        "Win64 async std.net clang verify failed:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
