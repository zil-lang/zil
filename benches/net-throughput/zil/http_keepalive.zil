// Concurrent HTTP/1.1 Keep-Alive short-response server (ZIL 0.10, colorless async std.net).
// Parses HTTP/1.1 request line + header terminator (\r\n\r\n) on persistent
// connections and responds with exact 200 OK Keep-Alive "pong" payload.
import std.io;
import std.net;
import std.task;

fn find_header_end(buf: [u8]^, len: i64) -> i64 {
    var i: i64 = 0i64;
    while i + 3i64 < len {
        if buf[i] == 13u8 && buf[i + 1i64] == 10u8 && buf[i + 2i64] == 13u8 && buf[i + 3i64] == 10u8 {
            return i + 4i64;
        }
        i += 1i64;
    }
    return -1i64;
}

fn starts_with_get_ping(buf: [u8]^, len: i64) -> bool {
    if len < 18i64 { return false; }
    // "GET /ping HTTP/1.1"
    if buf[0] != 71u8 || buf[1] != 69u8 || buf[2] != 84u8 || buf[3] != 32u8 { return false; }
    if buf[4] != 47u8 || buf[5] != 112u8 || buf[6] != 105u8 || buf[7] != 110u8 { return false; }
    if buf[8] != 103u8 || buf[9] != 32u8 || buf[10] != 72u8 || buf[11] != 84u8 { return false; }
    if buf[12] != 84u8 || buf[13] != 80u8 || buf[14] != 47u8 || buf[15] != 49u8 { return false; }
    return buf[16] == 46u8 && buf[17] == 49u8;
}

fn handle_http_conn(conn: net.TcpStream) {
    var stream = conn;
    var buf: Vec<u8> = Vec.new();
    if !buf.reserve(4096i64) {
        _ = stream.close();
        return;
    }
    var k: i64 = 0i64;
    while k < 4096i64 {
        buf.push(0u8);
        k += 1i64;
    }
    let ok_resp = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: keep-alive\r\n\r\npong";
    let bad_resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad";
    var used: i64 = 0i64;
    loop {
        if used >= 4096i64 { break; }
        stream.read(buf.as_mut_slice()[used..4096i64]~) match {
            .err(_) => { break; },
            .ok(n) => {
                if n <= 0i64 { break; }
                used += n;
                var keep_going = true;
                loop {
                    let end = find_header_end(buf.as_slice(), used);
                    if end < 0i64 { break; }
                    if starts_with_get_ping(buf.as_slice(), end) {
                        stream.write_all(ok_resp) match {
                            .err(_) => { keep_going = false; break; },
                            .ok(_) => {},
                        };
                    } else {
                        _ = stream.write_all(bad_resp);
                        keep_going = false;
                        break;
                    }
                    let rem = used - end;
                    if rem > 0i64 {
                        var j: i64 = 0i64;
                        while j < rem {
                            buf[j] = buf[end + j];
                            j += 1i64;
                        }
                    }
                    used = rem;
                }
                if !keep_going { break; }
            },
        };
    }
    _ = stream.close();
}

fn serve_loop(listener: net.TcpListener^) {
    conns: {
        loop {
            listener.accept() match {
                .err(_) => { break; },
                .ok(stream) => {
                    _ = go@conns handle_http_conn(stream);
                },
            };
        }
    }
}

fn main() -> i32 {
    net.TcpListener.bind(net.localhost(), 0) match {
        .err(_) => { return 1; },
        .ok(bound) => {
            var listener = bound;
            var port: i32 = 0;
            listener.local_port() match {
                .err(_) => { return 2; },
                .ok(p) => { port = p; },
            };
            _ = io.print("READY ");
            _ = io.println_i64(i64(port));
            serve_loop(listener^);
            _ = listener.close();
            return 0;
        },
    }
}
