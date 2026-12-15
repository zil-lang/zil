// High-concurrency non-blocking TCP Echo server (ZIL 0.9, colorless async std.net).
// Binds 127.0.0.1:0, prints "READY <port>\n", accepts connections concurrently
// via structured `go@conns`, echoes exact bytes until EOF, and closes cleanly.
import std.io
import std.net
import std.task

fn handle_echo(conn: net.TcpStream) {
    var stream = conn
    var buf: Vec<u8> = Vec.new()
    if !buf.reserve(4096i64) {
        let _ = stream.close()
        return
    }
    var k: i64 = 0i64
    while k < 4096i64 {
        buf.push(0u8)
        k += 1i64
    }
    loop {
        match stream.read(buf.as_mut_slice()) {
            .err(_) => { break },
            .ok(n) => {
                if n <= 0i64 { break }
                match stream.write_all(buf.as_slice()[0..n]^) {
                    .err(_) => { break },
                    .ok(_) => {}
                }
            }
        }
    }
    let _ = stream.close()
}

fn serve_loop(listener: net.TcpListener^) {
    conns: {
        loop {
            match listener.accept() {
                .err(_) => { break },
                .ok(stream) => {
                    let _ = go@conns handle_echo(stream)
                }
            }
        }
    }
}

fn main() -> i32 {
    match net.TcpListener.bind(net.localhost(), 0) {
        .err(_) => { return 1 },
        .ok(bound) => {
            var listener = bound
            var port: i32 = 0
            match listener.local_port() {
                .err(_) => { return 2 },
                .ok(p) => { port = p }
            }
            let _ = io.print("READY ")
            let _ = io.println_i64(i64(port))
            serve_loop(listener^)
            let _ = listener.close()
            return 0
        }
    }
}
