// Heterogeneous HTTP route dispatch via `trait Handler` and `Box<dyn Handler>`.
import protocol;
import std.int;

pub trait Handler {
    fn handle(self: Self^, req: protocol.HttpRequest^) -> protocol.HttpResponse!protocol.ProtocolError;
}

fn push_byte_err(buf: Vec<u8>~, b: u8) -> ()!protocol.ProtocolError {
    let cur = buf.len();
    if cur >= buf.capacity() {
        var next: i64 = 16;
        if cur >= 16 { next = cur * 2; }
        if !buf.reserve(next) { return .err(protocol.ProtocolError.Allocation); }
    }
    buf.try_push(b) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(protocol.ProtocolError.Allocation); }
    };
}

pub struct HealthHandler {
    pub version: i32,
}

impl Handler for HealthHandler {
    fn handle(self: Self^, req: protocol.HttpRequest^) -> protocol.HttpResponse!protocol.ProtocolError {
        var out: Vec<u8> = Vec.new();
        let prefix = "ok:v";
        var i: i64 = 0;
        while i < prefix.len() {
            push_byte_err(out~, prefix[i])!;
            i += 1;
        }
        let dec = int.format_i32(self.version);
        var j: i64 = 0;
        while j < dec.len {
            push_byte_err(out~, dec.bytes[j])!;
            j += 1;
        }
        return protocol.make_response(200, "OK", out.as_slice());
    }
}

pub struct EchoHandler {
    prefix: Vec<u8>,
}

impl Handler for EchoHandler {
    fn handle(self: Self^, req: protocol.HttpRequest^) -> protocol.HttpResponse!protocol.ProtocolError {
        protocol.query_param(protocol.request_query(req), "msg")! match {
            Option.None() => {
                return protocol.make_response(400, "Bad Request", "missing msg");
            },
            Option.Some(msg_buf) => {
                let prefix = self.prefix.as_slice();
                let msg = msg_buf.as_slice();
                var out: Vec<u8> = Vec.new();
                if !out.reserve(prefix.len() + msg.len()) {
                    return .err(protocol.ProtocolError.Allocation);
                }
                var i: i64 = 0;
                while i < prefix.len() {
                    push_byte_err(out~, prefix[i])!;
                    i += 1;
                }
                var j: i64 = 0;
                while j < msg.len() {
                    push_byte_err(out~, msg[j])!;
                    j += 1;
                }
                return protocol.make_response(200, "OK", out.as_slice());
            }
        };
    }
}

pub struct UpperHandler {}

impl Handler for UpperHandler {
    fn handle(self: Self^, req: protocol.HttpRequest^) -> protocol.HttpResponse!protocol.ProtocolError {
        let src = protocol.request_body(req);
        var out: Vec<u8> = Vec.new();
        if !out.reserve(src.len()) {
            return .err(protocol.ProtocolError.Allocation);
        }
        var i: i64 = 0;
        while i < src.len() {
            var ch = src[i];
            if ch >= 97u8 && ch <= 122u8 {
                ch = ch - 32u8;
            }
            push_byte_err(out~, ch)!;
            i += 1;
        }
        return protocol.make_response(200, "OK", out.as_slice());
    }
}

pub struct NotFoundHandler {}

impl Handler for NotFoundHandler {
    fn handle(self: Self^, req: protocol.HttpRequest^) -> protocol.HttpResponse!protocol.ProtocolError {
        return protocol.make_response(404, "Not Found", "not found");
    }
}

fn make_echo_prefix() -> Vec<u8>!protocol.ProtocolError {
    let text = "echo:";
    var buf: Vec<u8> = Vec.new();
    if !buf.reserve(text.len()) { return .err(protocol.ProtocolError.Allocation); }
    var i: i64 = 0;
    while i < text.len() {
        push_byte_err(buf~, text[i])!;
        i += 1;
    }
    return buf;
}

fn select_handler(method: [u8]^, path: [u8]^) -> Box<dyn Handler>!protocol.ProtocolError {
    if protocol.bytes_eq(method, "GET") && protocol.bytes_eq(path, "/health") {
        box_new::<dyn Handler>(HealthHandler { version: 1 }) match {
            .ok(h) => { return h; },
            .err(_) => { return .err(protocol.ProtocolError.Allocation); }
        };
    }
    if protocol.bytes_eq(method, "GET") && protocol.bytes_eq(path, "/echo") {
        let prefix = make_echo_prefix()!;
        box_new::<dyn Handler>(EchoHandler { prefix: prefix }) match {
            .ok(h) => { return h; },
            .err(_) => { return .err(protocol.ProtocolError.Allocation); }
        };
    }
    if protocol.bytes_eq(method, "POST") && protocol.bytes_eq(path, "/upper") {
        box_new::<dyn Handler>(UpperHandler {}) match {
            .ok(h) => { return h; },
            .err(_) => { return .err(protocol.ProtocolError.Allocation); }
        };
    }
    box_new::<dyn Handler>(NotFoundHandler {}) match {
        .ok(h) => { return h; },
        .err(_) => { return .err(protocol.ProtocolError.Allocation); }
    };
}

pub fn dispatch(req: protocol.HttpRequest^) -> protocol.HttpResponse!protocol.ProtocolError {
    let handler = select_handler(protocol.request_method(req), protocol.request_path(req))!;
    return handler.handle(req);
}
