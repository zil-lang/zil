// Everyday App: concurrent non-blocking HTTP/1.1 mini service and client over
// event-driven TCP (`std.net` + `std.task`).
// Spawns an async server worker that accepts connections via `select` against
// a cooperative shutdown `task.Signal`, dispatches each connection concurrently
// via structured `go@conns` tasks through `Box<dyn router.Handler>`, verifies
// HTTP/1.1 status/headers/body across both ordered protocol checks and a
// concurrent client burst, and enforces deterministic socket teardown.
import protocol;
import router;
import std.io;
import std.net;
import std.task;

fn handle_one_connection(conn: net.TcpStream, served: AtomicI32^, first_err: AtomicI32^) -> i32 {
    var stream = conn;
    stream.read_to_end(65536) match {
        .err(_) => {
            let _ = atomic_compare_exchange(first_err, 0, 31);
            return 31;
        },
        .ok(raw_req) => {
            var wire_resp: Vec<u8> = Vec.new();
            protocol.parse_request(raw_req.as_slice()) match {
                .err(_) => {
                    protocol.make_response(400, "Bad Request", "bad request") match {
                        .err(_) => {
                            let _ = atomic_compare_exchange(first_err, 0, 32);
                            return 32;
                        },
                        .ok(bad_resp) => {
                            protocol.format_response(bad_resp^) match {
                                .err(_) => {
                                    let _ = atomic_compare_exchange(first_err, 0, 33);
                                    return 33;
                                },
                                .ok(formatted) => { wire_resp = formatted; }
                            }
                        }
                    }
                },
                .ok(req) => {
                    router.dispatch(req^) match {
                        .err(_) => {
                            let _ = atomic_compare_exchange(first_err, 0, 34);
                            return 34;
                        },
                        .ok(resp) => {
                            protocol.format_response(resp^) match {
                                .err(_) => {
                                    let _ = atomic_compare_exchange(first_err, 0, 35);
                                    return 35;
                                },
                                .ok(formatted) => { wire_resp = formatted; }
                            }
                        }
                    }
                }
            };
            stream.write_all(wire_resp.as_slice()) match {
                .err(_) => {
                    let _ = atomic_compare_exchange(first_err, 0, 36);
                    return 36;
                },
                .ok(_) => {}
            };
            stream.flush() match {
                .err(_) => {
                    let _ = atomic_compare_exchange(first_err, 0, 36);
                    return 36;
                },
                .ok(_) => {}
            };
            stream.shutdown_write() match {
                .err(_) => {
                    let _ = atomic_compare_exchange(first_err, 0, 37);
                    return 37;
                },
                .ok(_) => {}
            };
            stream.close() match {
                .err(_) => {
                    let _ = atomic_compare_exchange(first_err, 0, 38);
                    return 38;
                },
                .ok(_) => {}
            };
            let _ = atomic_fetch_add_ordered(served, 1, MemoryOrder.AcqRel);
            return 0;
        }
    };
}

fn serve_listener(
    listener: net.TcpListener^,
    stop_sig: task.Signal^,
    served: AtomicI32^
) -> i32 {
    let first_err = AtomicI32.new(0);
    var accept_err: i32 = 0;
    conns: {
        var handlers: Vec<Task<@conns, i32>> = Vec.new();
        var running = true;
        while running {
            select {
                res = listener.accept() => {
                    res match {
                        .err(_) => {
                            accept_err = 30;
                            running = false;
                        },
                        .ok(accepted) => {
                            let h = go@conns handle_one_connection(accepted, served, first_err^);
                            handlers.push(h)
                        }
                    }
                }
                _ = stop_sig.wait() => {
                    running = false;
                }
            };
        }
        loop {
            handlers.pop() match {
                Option.Some(h) => {
                    let rc = h.wait();
                    if rc != 0 && accept_err == 0 {
                        accept_err = rc;
                    }
                }
                Option.None() => { break; }
            };
        }
    }
    if accept_err != 0 { return accept_err; }
    return atomic_load_ordered(first_err^, MemoryOrder.Acquire);
}

fn server_worker(
    port_cell: AtomicI32^,
    ready_sig: task.Signal^,
    stop_sig: task.Signal^,
    served: AtomicI32^
) -> i32 {
    net.TcpListener.bind(net.localhost(), 0) match {
        .err(_) => {
            atomic_store_ordered(port_cell, -1, MemoryOrder.Release);
            ready_sig.fire();
            return 28;
        },
        .ok(bound) => {
            var listener = bound;
            var port: i32 = 0;
            listener.local_port() match {
                .err(_) => {
                    atomic_store_ordered(port_cell, -2, MemoryOrder.Release);
                    ready_sig.fire();
                    return 29;
                },
                .ok(p) => { port = p; }
            };
            if port <= 0 || port > 65535 {
                atomic_store_ordered(port_cell, -3, MemoryOrder.Release);
                ready_sig.fire();
                return 29;
            }
            // Publish bound ephemeral port and wake client without busy-waiting.
            atomic_store_ordered(port_cell, port, MemoryOrder.Release);
            ready_sig.fire();

            let rc = serve_listener(listener^, stop_sig, served);
            listener.close() match {
                .err(_) => { return 39; },
                .ok(_) => {}
            };
            return rc;
        }
    };
}

fn send_raw_and_verify(
    port: i32,
    label: [u8]^,
    raw_request: [u8]^,
    want_status: i32,
    want_reason: [u8]^,
    want_body: [u8]^
) -> i32 {
    net.TcpStream.connect(net.localhost(), port) match {
        .err(_) => { return 40; },
        .ok(conn) => {
            var stream = conn;
            stream.write_all(raw_request) match {
                .err(_) => { return 41; },
                .ok(_) => {}
            };
            stream.shutdown_write() match {
                .err(_) => { return 42; },
                .ok(_) => {}
            };
            stream.read_to_end(65536) match {
                .err(_) => { return 43; },
                .ok(raw_resp) => {
                    stream.close() match {
                        .err(_) => { return 44; },
                        .ok(_) => {}
                    };
                    protocol.parse_response(raw_resp.as_slice()) match {
                        .err(_) => { return 45; },
                        .ok(resp) => {
                            if resp.status != want_status { return 46; }
                            if !protocol.bytes_eq(protocol.response_reason(resp^), want_reason) {
                                return 47;
                            }
                            if !protocol.bytes_eq(protocol.response_body(resp^), want_body) {
                                return 48;
                            }
                            io.print(label) match { .ok(_) => {}, .err(_) => { return 49; } };
                            io.print(" -> ") match { .ok(_) => {}, .err(_) => { return 49; } };
                            io.print_i64(i64(resp.status)) match { .ok(_) => {}, .err(_) => { return 49; } };
                            io.print(" ") match { .ok(_) => {}, .err(_) => { return 49; } };
                            io.println(protocol.response_body(resp^)) match { .ok(_) => {}, .err(_) => { return 49; } };
                            return 0;
                        }
                    }
                }
            }
        }
    };
}

fn send_http_and_verify(
    port: i32,
    label: [u8]^,
    method: [u8]^,
    target: [u8]^,
    body: [u8]^,
    want_status: i32,
    want_reason: [u8]^,
    want_body: [u8]^
) -> i32 {
    protocol.format_request(method, target, body) match {
        .err(_) => { return 39; },
        .ok(req_bytes) => {
            return send_raw_and_verify(
                port,
                label,
                req_bytes.as_slice(),
                want_status,
                want_reason,
                want_body
            );
        }
    };
}

fn wait_for_port(port_cell: AtomicI32^, ready_sig: task.Signal^) -> i32 {
    loop {
        let p = atomic_load_ordered(port_cell, MemoryOrder.Acquire);
        if p != 0 { return p; }
        ready_sig.wait();
    }
}

fn concurrent_health_client(port: i32, idx: i32) -> i32 {
    let want_body = if (idx % 2) == 0 { "ok:v1" } else { "ASYNC BURST" };
    let method = if (idx % 2) == 0 { "GET" } else { "POST" };
    let target = if (idx % 2) == 0 { "/health" } else { "/upper" };
    let body = if (idx % 2) == 0 { "" } else { "async burst" };
    protocol.format_request(method, target, body) match {
        .err(_) => { return 60; },
        .ok(req_bytes) => {
            net.TcpStream.connect(net.localhost(), port) match {
                .err(_) => { return 61; },
                .ok(conn) => {
                    var stream = conn;
                    stream.write_all(req_bytes.as_slice()) match {
                        .err(_) => { return 62; },
                        .ok(_) => {}
                    };
                    stream.shutdown_write() match {
                        .err(_) => { return 63; },
                        .ok(_) => {}
                    };
                    stream.read_to_end(65536) match {
                        .err(_) => { return 64; },
                        .ok(raw_resp) => {
                            stream.close() match {
                                .err(_) => { return 65; },
                                .ok(_) => {}
                            };
                            protocol.parse_response(raw_resp.as_slice()) match {
                                .err(_) => { return 66; },
                                .ok(resp) => {
                                    if resp.status != 200 { return 67; }
                                    if !protocol.bytes_eq(protocol.response_body(resp^), want_body) {
                                        return 68;
                                    }
                                    return 0;
                                }
                            }
                        }
                    }
                }
            }
        }
    };
}

fn run_concurrent_burst(port: i32, count: i32) -> i32 {
    var err_code: i32 = 0;
    burst: {
        var clients: Vec<Task<@burst, i32>> = Vec.new();
        var i: i32 = 0;
        while i < count {
            clients.push(go@burst concurrent_health_client(port, i));
            i += 1;
        }
        loop {
            clients.pop() match {
                Option.Some(t) => {
                    let rc = t.wait();
                    if rc != 0 && err_code == 0 {
                        err_code = rc;
                    }
                }
                Option.None() => { break; }
            };
        }
    }
    return err_code;
}

fn run_client_suite(port: i32) -> i32 {
    let r_health = send_http_and_verify(
        port,
        "GET /health",
        "GET",
        "/health",
        "",
        200,
        "OK",
        "ok:v1"
    );
    if r_health != 0 { return r_health; }

    let r_echo = send_http_and_verify(
        port,
        "GET /echo?msg=zil-alpha",
        "GET",
        "/echo?msg=zil-alpha",
        "",
        200,
        "OK",
        "echo:zil-alpha"
    );
    if r_echo != 0 { return r_echo; }

    let r_echo_empty = send_http_and_verify(
        port,
        "GET /echo?a=1&msg=&b=2",
        "GET",
        "/echo?a=1&msg=&b=2",
        "",
        200,
        "OK",
        "echo:"
    );
    if r_echo_empty != 0 { return r_echo_empty; }

    let r_echo_missing = send_http_and_verify(
        port,
        "GET /echo",
        "GET",
        "/echo",
        "",
        400,
        "Bad Request",
        "missing msg"
    );
    if r_echo_missing != 0 { return r_echo_missing; }

    let r_upper = send_http_and_verify(
        port,
        "POST /upper",
        "POST",
        "/upper",
        "hello zil 42",
        200,
        "OK",
        "HELLO ZIL 42"
    );
    if r_upper != 0 { return r_upper; }

    let r_missing = send_http_and_verify(
        port,
        "GET /missing",
        "GET",
        "/missing",
        "",
        404,
        "Not Found",
        "not found"
    );
    if r_missing != 0 { return r_missing; }

    let r_bad = send_raw_and_verify(
        port,
        "BAD",
        "GARBAGE\r\n\r\n",
        400,
        "Bad Request",
        "bad request"
    );
    if r_bad != 0 { return r_bad; }

    let r_bad_cl = send_raw_and_verify(
        port,
        "BAD_CL",
        "POST /upper HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\nshort",
        400,
        "Bad Request",
        "bad request"
    );
    if r_bad_cl != 0 { return r_bad_cl; }

    let r_bad_dup_cl = send_raw_and_verify(
        port,
        "BAD_DUP_CL",
        "POST /upper HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\nhi",
        400,
        "Bad Request",
        "bad request"
    );
    if r_bad_dup_cl != 0 { return r_bad_dup_cl; }

    let r_bad_ver = send_raw_and_verify(
        port,
        "BAD_VER",
        "GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n",
        400,
        "Bad Request",
        "bad request"
    );
    if r_bad_ver != 0 { return r_bad_ver; }

    let r_bad_hdr = send_raw_and_verify(
        port,
        "BAD_HDR",
        "GET /health HTTP/1.1\r\nBrokenHeaderWithoutColon\r\n\r\n",
        400,
        "Bad Request",
        "bad request"
    );
    if r_bad_hdr != 0 { return r_bad_hdr; }

    return 0;
}

fn main() -> i32 {
    let port_cell = AtomicI32.new(0);
    let ready_sig = task.Signal.new();
    let stop_sig = task.Signal.new();
    let served = AtomicI32.new(0);
    var client_rc: i32 = 0;
    var burst_rc: i32 = 0;
    var server_rc: i32 = 0;
    srv: {
        let server_task = go@srv server_worker(port_cell^, ready_sig^, stop_sig^, served^);
        let port = wait_for_port(port_cell^, ready_sig^);
        if port <= 0 {
            client_rc = 10;
        } else {
            client_rc = run_client_suite(port);
            if client_rc == 0 {
                burst_rc = run_concurrent_burst(port, 16);
            }
        }
        stop_sig.fire();
        server_rc = server_task.wait();
    }
    if server_rc != 0 { return server_rc; }
    if client_rc != 0 { return client_rc; }
    if burst_rc != 0 { return burst_rc; }
    if atomic_load_ordered(served^, MemoryOrder.Acquire) != 27 { return 9; }

    // Verify deterministic teardown: listener is already closed by server_worker.
    let closed_port = atomic_load_ordered(port_cell^, MemoryOrder.Acquire);
    if closed_port <= 0 { return 6; }
    net.TcpStream.connect(net.localhost(), closed_port) match {
        .ok(_) => { return 7; },
        .err(_) => {}
    };

    io.print("SERVED ") match { .ok(_) => {}, .err(_) => { return 8; } };
    io.println_i64(11) match { .ok(_) => {}, .err(_) => { return 8; } };
    return 0;
}
