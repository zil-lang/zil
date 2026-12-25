// Windows x64 non-blocking event-driven Winsock2 TCP & UDP networking
// (`TcpListener`, `TcpStream`, `UdpSocket`).
// Colorless async: all sockets are switched to non-blocking mode via
// `ioctlsocket(FIONBIO, 1)` and park on the on-demand Winsock2 `WSAPoll`
// reactor (`async_io_wait`) on `WSAEWOULDBLOCK`/`WSAEINPROGRESS`, supporting
// `select` and `task.timeout_ms` cooperative cancellation.
// Each handle owns its paired `WSAStartup(0x0202)` reference and
// deterministically unregisters (`async_io_close`), closes (`closesocket`),
// and releases Winsock (`WSACleanup`) on `close()`, `Drop`, or cancellation.
import std.io;
import std.buffered_io;

struct SockAddrIn {
    sin_family: u16,
    sin_port_hi: u8,
    sin_port_lo: u8,
    addr0: u8,
    addr1: u8,
    addr2: u8,
    addr3: u8,
    sin_zero: u64,
}

// 416-byte 8-byte-aligned stack buffer for Win64 WSADATA (408 bytes), avoiding
// any heap allocation during WSAStartup acquisition.
struct WsaDataBuf {
    w0: u64, w1: u64, w2: u64, w3: u64, w4: u64, w5: u64, w6: u64, w7: u64,
    w8: u64, w9: u64, w10: u64, w11: u64, w12: u64, w13: u64, w14: u64, w15: u64,
    w16: u64, w17: u64, w18: u64, w19: u64, w20: u64, w21: u64, w22: u64, w23: u64,
    w24: u64, w25: u64, w26: u64, w27: u64, w28: u64, w29: u64, w30: u64, w31: u64,
    w32: u64, w33: u64, w34: u64, w35: u64, w36: u64, w37: u64, w38: u64, w39: u64,
    w40: u64, w41: u64, w42: u64, w43: u64, w44: u64, w45: u64, w46: u64, w47: u64,
    w48: u64, w49: u64, w50: u64, w51: u64,
}

extern "C" fn WSAStartup(version_requested: u16, wsa_data: WsaDataBuf~&) -> i32;
extern "C" fn WSACleanup() -> i32;
extern "C" fn WSAGetLastError() -> i32;
extern "C" fn socket(domain: i32, sock_type: i32, protocol: i32) -> i64;
extern "C" fn ioctlsocket(sock: i64, cmd: i32, argp: i32~&) -> i32;
extern "C" fn setsockopt(sock: i64, level: i32, optname: i32, optval: i32^&, optlen: i32) -> i32;
extern "C" fn getsockopt(sock: i64, level: i32, optname: i32, optval: i32~&, optlen: i32~&) -> i32;
extern "C" fn bind(sock: i64, addr: SockAddrIn^&, addrlen: i32) -> i32;
extern "C" fn listen(sock: i64, backlog: i32) -> i32;
extern "C" fn accept(sock: i64, addr: c_handle, addrlen: c_handle) -> i64;
extern "C" fn connect(sock: i64, addr: SockAddrIn^&, addrlen: i32) -> i32;
extern "C" fn getsockname(sock: i64, addr: SockAddrIn~&, addrlen: i32~&) -> i32;
extern "C" fn recv(sock: i64, buf: u8~&, len: i32, flags: i32) -> i32;
extern "C" fn send(sock: i64, buf: u8^&, len: i32, flags: i32) -> i32;
extern "C" fn recvfrom(sock: i64, buf: u8~&, len: i32, flags: i32, addr: SockAddrIn~&, addrlen: i32~&) -> i32;
extern "C" fn sendto(sock: i64, buf: u8^&, len: i32, flags: i32, addr: SockAddrIn^&, addrlen: i32) -> i32;
extern "C" fn shutdown(sock: i64, how: i32) -> i32;
extern "C" fn closesocket(sock: i64) -> i32;

pub struct Ipv4Addr {
    pub a: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
}

pub struct UdpRecv {
    pub len: i64,
    pub ip: Ipv4Addr,
    pub port: i32,
}

pub fn ipv4(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
    return Ipv4Addr { a: a, b: b, c: c, d: d };
}

pub fn localhost() -> Ipv4Addr {
    return Ipv4Addr { a: 127u8, b: 0u8, c: 0u8, d: 1u8 };
}

fn zero_wsa_data() -> WsaDataBuf {
    return WsaDataBuf {
        w0: 0u64, w1: 0u64, w2: 0u64, w3: 0u64, w4: 0u64, w5: 0u64, w6: 0u64, w7: 0u64,
        w8: 0u64, w9: 0u64, w10: 0u64, w11: 0u64, w12: 0u64, w13: 0u64, w14: 0u64, w15: 0u64,
        w16: 0u64, w17: 0u64, w18: 0u64, w19: 0u64, w20: 0u64, w21: 0u64, w22: 0u64, w23: 0u64,
        w24: 0u64, w25: 0u64, w26: 0u64, w27: 0u64, w28: 0u64, w29: 0u64, w30: 0u64, w31: 0u64,
        w32: 0u64, w33: 0u64, w34: 0u64, w35: 0u64, w36: 0u64, w37: 0u64, w38: 0u64, w39: 0u64,
        w40: 0u64, w41: 0u64, w42: 0u64, w43: 0u64, w44: 0u64, w45: 0u64, w46: 0u64, w47: 0u64,
        w48: 0u64, w49: 0u64, w50: 0u64, w51: 0u64,
    };
}

// Acquires one thread-safe Winsock 2.2 reference via WSAStartup(MAKEWORD(2,2)).
// Every successful call MUST be matched 1:1 by release_winsock() / WSACleanup().
fn acquire_winsock() -> ()!io.Error {
    var data = zero_wsa_data();
    var rc: i32 = -1;
    // MAKEWORD(2, 2) = 0x0202 (514)
    unsafe { rc = WSAStartup(514u16, data~); }
    if rc != 0 { return .err(io.Error.Open); }
    return ();
}

fn release_winsock() {
    unsafe { let _ = WSACleanup(); }
}

fn set_nonblocking_sock(sock: i64) -> bool {
    var nonblock: i32 = 1;
    var rc: i32 = -1;
    // FIONBIO = 0x8004667E (-2147195266)
    unsafe { rc = ioctlsocket(sock, -2147195266, nonblock~); }
    return rc == 0;
}

fn enable_tcp_nodelay(sock: i64) {
    let one: i32 = 1;
    // IPPROTO_TCP = 6, TCP_NODELAY = 1 on Winsock2
    unsafe { setsockopt(sock, 6, 1, one^, 4); }
}

fn make_sockaddr_in(addr: Ipv4Addr, port: i32) -> SockAddrIn {
    // AF_INET = 2 on Windows; port is big-endian network byte order.
    let hi = u8(port / 256);
    let lo = u8(port % 256);
    return SockAddrIn {
        sin_family: 2u16,
        sin_port_hi: hi,
        sin_port_lo: lo,
        addr0: addr.a,
        addr1: addr.b,
        addr2: addr.c,
        addr3: addr.d,
        sin_zero: 0u64,
    };
}

fn zero_sockaddr_in() -> SockAddrIn {
    return SockAddrIn {
        sin_family: 0u16,
        sin_port_hi: 0u8,
        sin_port_lo: 0u8,
        addr0: 0u8,
        addr1: 0u8,
        addr2: 0u8,
        addr3: 0u8,
        sin_zero: 0u64,
    };
}

fn empty_chunk() -> [u8; 256] {
    return [
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
    ];
}

pub struct TcpStream {
    sock: i64,
    wsa_active: bool,
}

impl Drop for TcpStream {
    fn drop(self: Self~) {
        if self.sock != -1 {
            let sock = self.sock;
            self.sock = -1;
            async_io_close(sock);
            unsafe { closesocket(sock); }
        }
        if self.wsa_active {
            self.wsa_active = false;
            release_winsock();
        }
    }
}

fn read_sock(sock: i64, buf: [u8]~) -> i64!io.Error {
    if sock == -1 {
        return .err(io.Error.Read);
    }
    let len = buf.len();
    if len == 0 {
        return 0;
    }
    var req = len;
    if req > 1073741824 {
        req = 1073741824;
    }
    var count: i32 = 0;
    loop {
        unsafe {
            count = recv(sock, buf[0]~, i32(req), 0);
        }
        if count < 0 {
            var err: i32 = 0;
            unsafe { err = WSAGetLastError(); }
            // WSAEINTR = 10004
            if err == 10004 {
                continue;
            }
            // WSAEWOULDBLOCK = 10035
            if err == 10035 {
                let ev = async_io_wait(sock, 1);
                if ev < 0 {
                    return .err(io.Error.Read);
                }
                continue;
            }
            return .err(io.Error.Read);
        }
        break;
    }
    let c64 = i64(count);
    if c64 > req {
        return .err(io.Error.InvalidResult);
    }
    return c64;
}

fn write_sock(sock: i64, data: [u8]^) -> i64!io.Error {
    if sock == -1 {
        return .err(io.Error.Write);
    }
    let len = data.len();
    if len == 0 {
        return 0;
    }
    var req = len;
    if req > 1073741824 {
        req = 1073741824;
    }
    var written: i32 = 0;
    loop {
        unsafe {
            written = send(sock, data[0]^, i32(req), 0);
        }
        if written < 0 {
            var err: i32 = 0;
            unsafe { err = WSAGetLastError(); }
            // WSAEINTR = 10004
            if err == 10004 {
                continue;
            }
            // WSAEWOULDBLOCK = 10035
            if err == 10035 {
                let ev = async_io_wait(sock, 2);
                if ev < 0 {
                    return .err(io.Error.Write);
                }
                continue;
            }
            return .err(io.Error.Write);
        }
        break;
    }
    if written == 0 {
        return .err(io.Error.NoProgress);
    }
    let w64 = i64(written);
    if w64 > req {
        return .err(io.Error.InvalidResult);
    }
    return w64;
}

impl TcpStream {
    pub fn connect(addr: Ipv4Addr, port: i32) -> TcpStream!io.Error {
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        acquire_winsock()!;
        var sock: i64 = -1;
        // AF_INET = 2, SOCK_STREAM = 1, protocol = 0
        unsafe { sock = socket(2, 1, 0); }
        if sock == -1 {
            release_winsock();
            return .err(io.Error.Open);
        }
        let stream = TcpStream { sock: sock, wsa_active: true };
        if !set_nonblocking_sock(sock) {
            return .err(io.Error.Open);
        }
        enable_tcp_nodelay(sock);
        let sa = make_sockaddr_in(addr, port);
        var status: i32 = -1;
        unsafe { status = connect(sock, sa^, 16); }
        if status != 0 {
            var err: i32 = 0;
            unsafe { err = WSAGetLastError(); }
            // WSAEWOULDBLOCK = 10035, WSAEINPROGRESS = 10036
            if err != 10035 && err != 10036 {
                return .err(io.Error.Open);
            }
            let ev = async_io_wait(sock, 2);
            if ev < 0 {
                return .err(io.Error.Open);
            }
            var so_err: i32 = 0;
            var so_len: i32 = 4;
            var grc: i32 = -1;
            // SOL_SOCKET = 65535, SO_ERROR = 4103
            unsafe { grc = getsockopt(sock, 65535, 4103, so_err~, so_len~); }
            if grc != 0 || so_err != 0 {
                return .err(io.Error.Open);
            }
        }
        return stream;
    }

    pub fn close(self: TcpStream~) -> ()!io.Error {
        var close_err = false;
        if self.sock != -1 {
            let sock = self.sock;
            self.sock = -1;
            async_io_close(sock);
            var status: i32 = -1;
            unsafe { status = closesocket(sock); }
            if status != 0 {
                close_err = true;
            }
        }
        if self.wsa_active {
            self.wsa_active = false;
            release_winsock();
        }
        if close_err {
            return .err(io.Error.Write);
        }
        return ();
    }

    pub fn read(self: TcpStream~, buf: [u8]~) -> i64!io.Error {
        return read_sock(self.sock, buf);
    }

    pub fn read_to_end(self: TcpStream~, byte_limit: i64) -> Vec<u8>!io.Error {
        let sock = self.sock;
        if sock == -1 {
            return .err(io.Error.Read);
        }
        if byte_limit < 0 {
            return .err(io.Error.Capacity);
        }
        var data: Vec<u8> = Vec.new();
        var chunk = empty_chunk();
        loop {
            let count = read_sock(sock, chunk[0..256]~)!;
            if count == 0 {
                break;
            }
            let length = data.len();
            if length > byte_limit - count {
                return .err(io.Error.Capacity);
            }
            let needed = length + count;
            let cap = data.capacity();
            if needed > cap {
                var next = cap;
                if next < 256 {
                    next = 256;
                }
                while next < needed {
                    if next > byte_limit / 2 {
                        next = byte_limit;
                        break;
                    }
                    next *= 2;
                }
                if next > byte_limit {
                    next = byte_limit;
                }
                if !data.reserve(next) {
                    return .err(io.Error.Allocation);
                }
            }
            var at: i64 = 0;
            while at < count {
                data.try_push(chunk[at]) match {
                    .ok(_) => {},
                    .err(_) => { return .err(io.Error.InvalidResult); }
                };
                at += 1;
            }
        }
        return data;
    }

    pub fn write(self: TcpStream~, data: [u8]^) -> i64!io.Error {
        return write_sock(self.sock, data);
    }

    pub fn write_all(self: TcpStream~, data: [u8]^) -> ()!io.Error {
        let sock = self.sock;
        if sock == -1 {
            return .err(io.Error.Write);
        }
        let total = data.len();
        var at: i64 = 0;
        while at < total {
            let written = write_sock(sock, data[at..total]^)!;
            at += written;
        }
        return ();
    }

    pub fn flush(self: TcpStream~) -> ()!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Write);
        }
        return ();
    }

    pub fn set_nodelay(self: TcpStream~, enabled: bool) -> ()!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Write);
        }
        var val: i32 = 0;
        if enabled {
            val = 1;
        }
        var rc: i32 = -1;
        unsafe { rc = setsockopt(self.sock, 6, 1, val^, 4); }
        if rc != 0 {
            return .err(io.Error.Write);
        }
        return ();
    }

    pub fn shutdown_write(self: TcpStream~) -> ()!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Write);
        }
        var status: i32 = -1;
        // SD_SEND = 1 on Winsock2
        unsafe { status = shutdown(self.sock, 1); }
        if status != 0 {
            return .err(io.Error.Write);
        }
        return ();
    }
}

pub struct TcpListener {
    sock: i64,
    wsa_active: bool,
}

impl Drop for TcpListener {
    fn drop(self: Self~) {
        if self.sock != -1 {
            let sock = self.sock;
            self.sock = -1;
            async_io_close(sock);
            unsafe { closesocket(sock); }
        }
        if self.wsa_active {
            self.wsa_active = false;
            release_winsock();
        }
    }
}

impl TcpListener {
    pub fn bind(addr: Ipv4Addr, port: i32) -> TcpListener!io.Error {
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        acquire_winsock()!;
        var sock: i64 = -1;
        // AF_INET = 2, SOCK_STREAM = 1, protocol = 0
        unsafe { sock = socket(2, 1, 0); }
        if sock == -1 {
            release_winsock();
            return .err(io.Error.Open);
        }
        let listener = TcpListener { sock: sock, wsa_active: true };
        if !set_nonblocking_sock(sock) {
            return .err(io.Error.Open);
        }
        let reuse: i32 = 1;
        var opt_status: i32 = -1;
        // SOL_SOCKET = 0xFFFF (65535), SO_REUSEADDR = 4 on Winsock2
        unsafe { opt_status = setsockopt(sock, 65535, 4, reuse^, 4); }
        if opt_status != 0 {
            return .err(io.Error.Open);
        }
        let sa = make_sockaddr_in(addr, port);
        var bind_status: i32 = -1;
        unsafe { bind_status = bind(sock, sa^, 16); }
        if bind_status != 0 {
            return .err(io.Error.Open);
        }
        var listen_status: i32 = -1;
        unsafe { listen_status = listen(sock, 4096); }
        if listen_status != 0 {
            return .err(io.Error.Open);
        }
        return listener;
    }

    pub fn local_port(self: TcpListener^) -> i32!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Read);
        }
        var sa = zero_sockaddr_in();
        var len: i32 = 16;
        var status: i32 = -1;
        unsafe { status = getsockname(self.sock, sa~, len~); }
        if status != 0 || len < 4 {
            return .err(io.Error.Read);
        }
        return i32(sa.sin_port_hi) * 256 + i32(sa.sin_port_lo);
    }

    pub fn accept(self: TcpListener^) -> TcpStream!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Open);
        }
        var client_sock: i64 = -1;
        loop {
            unsafe {
                client_sock = accept(self.sock, c_null(), c_null());
            }
            if client_sock == -1 {
                var err: i32 = 0;
                unsafe { err = WSAGetLastError(); }
                // WSAEINTR = 10004
                if err == 10004 {
                    continue;
                }
                // WSAEWOULDBLOCK = 10035
                if err == 10035 {
                    let ev = async_io_wait(self.sock, 1);
                    if ev < 0 {
                        return .err(io.Error.Open);
                    }
                    continue;
                }
                return .err(io.Error.Open);
            }
            break;
        }
        // Acquire an independent WSAStartup reference for the returned TcpStream so
        // closing the listener before the stream never drops the last Winsock ref.
        acquire_winsock() match {
            .ok(_) => {},
            .err(_) => {
                unsafe { closesocket(client_sock); }
                return .err(io.Error.Open);
            }
        };
        let stream = TcpStream { sock: client_sock, wsa_active: true };
        if !set_nonblocking_sock(client_sock) {
            return .err(io.Error.Open);
        }
        enable_tcp_nodelay(client_sock);
        return stream;
    }

    pub fn close(self: TcpListener~) -> ()!io.Error {
        var close_err = false;
        if self.sock != -1 {
            let sock = self.sock;
            self.sock = -1;
            async_io_close(sock);
            var status: i32 = -1;
            unsafe { status = closesocket(sock); }
            if status != 0 {
                close_err = true;
            }
        }
        if self.wsa_active {
            self.wsa_active = false;
            release_winsock();
        }
        if close_err {
            return .err(io.Error.Write);
        }
        return ();
    }
}

pub struct UdpSocket {
    sock: i64,
    wsa_active: bool,
}

impl Drop for UdpSocket {
    fn drop(self: Self~) {
        if self.sock != -1 {
            let sock = self.sock;
            self.sock = -1;
            async_io_close(sock);
            unsafe { closesocket(sock); }
        }
        if self.wsa_active {
            self.wsa_active = false;
            release_winsock();
        }
    }
}

impl UdpSocket {
    pub fn bind(addr: Ipv4Addr, port: i32) -> UdpSocket!io.Error {
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        acquire_winsock()!;
        var sock: i64 = -1;
        // AF_INET = 2, SOCK_DGRAM = 2, IPPROTO_UDP = 17
        unsafe { sock = socket(2, 2, 17); }
        if sock == -1 {
            release_winsock();
            return .err(io.Error.Open);
        }
        let udp = UdpSocket { sock: sock, wsa_active: true };
        if !set_nonblocking_sock(sock) {
            return .err(io.Error.Open);
        }
        let sa = make_sockaddr_in(addr, port);
        var bind_status: i32 = -1;
        unsafe { bind_status = bind(sock, sa^, 16); }
        if bind_status != 0 {
            return .err(io.Error.Open);
        }
        return udp;
    }

    pub fn local_port(self: UdpSocket^) -> i32!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Read);
        }
        var sa = zero_sockaddr_in();
        var len: i32 = 16;
        var status: i32 = -1;
        unsafe { status = getsockname(self.sock, sa~, len~); }
        if status != 0 || len < 4 {
            return .err(io.Error.Read);
        }
        return i32(sa.sin_port_hi) * 256 + i32(sa.sin_port_lo);
    }

    pub fn send_to(self: UdpSocket^, data: [u8]^, addr: Ipv4Addr, port: i32) -> i64!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Write);
        }
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        let len = data.len();
        if len == 0 {
            return 0;
        }
        var req = len;
        if req > 1073741824 {
            req = 1073741824;
        }
        let sa = make_sockaddr_in(addr, port);
        var written: i32 = 0;
        loop {
            unsafe {
                written = sendto(self.sock, data[0]^, i32(req), 0, sa^, 16);
            }
            if written < 0 {
                var err: i32 = 0;
                unsafe { err = WSAGetLastError(); }
                if err == 10004 {
                    continue;
                }
                if err == 10035 {
                    let ev = async_io_wait(self.sock, 2);
                    if ev < 0 {
                        return .err(io.Error.Write);
                    }
                    continue;
                }
                return .err(io.Error.Write);
            }
            break;
        }
        return i64(written);
    }

    pub fn recv_from(self: UdpSocket^, buf: [u8]~) -> UdpRecv!io.Error {
        if self.sock == -1 {
            return .err(io.Error.Read);
        }
        let len = buf.len();
        if len == 0 {
            return UdpRecv { len: 0, ip: ipv4(0u8, 0u8, 0u8, 0u8), port: 0 };
        }
        var req = len;
        if req > 1073741824 {
            req = 1073741824;
        }
        var sa = zero_sockaddr_in();
        var salen: i32 = 16;
        var count: i32 = 0;
        loop {
            salen = 16;
            unsafe {
                count = recvfrom(self.sock, buf[0]~, i32(req), 0, sa~, salen~);
            }
            if count < 0 {
                var err: i32 = 0;
                unsafe { err = WSAGetLastError(); }
                if err == 10004 {
                    continue;
                }
                if err == 10035 {
                    let ev = async_io_wait(self.sock, 1);
                    if ev < 0 {
                        return .err(io.Error.Read);
                    }
                    continue;
                }
                return .err(io.Error.Read);
            }
            break;
        }
        let peer_ip = ipv4(sa.addr0, sa.addr1, sa.addr2, sa.addr3);
        let peer_port = i32(sa.sin_port_hi) * 256 + i32(sa.sin_port_lo);
        return UdpRecv { len: i64(count), ip: peer_ip, port: peer_port };
    }

    pub fn close(self: UdpSocket~) -> ()!io.Error {
        var close_err = false;
        if self.sock != -1 {
            let sock = self.sock;
            self.sock = -1;
            async_io_close(sock);
            var status: i32 = -1;
            unsafe { status = closesocket(sock); }
            if status != 0 {
                close_err = true;
            }
        }
        if self.wsa_active {
            self.wsa_active = false;
            release_winsock();
        }
        if close_err {
            return .err(io.Error.Write);
        }
        return ();
    }
}

// Non-blocking buffered reader over `TcpStream` implementing
// `std.buffered_io.BufSource`. `fill` parks on the Winsock2 reactor when no
// buffered bytes remain; `consume` commits progress synchronously without I/O.
pub struct NetBufReader {
    stream: TcpStream,
    block: [u8; 256],
    begin: i64,
    end: i64,
    eof: bool,
}

pub fn buf_reader(stream: TcpStream) -> NetBufReader {
    return NetBufReader {
        stream: stream,
        block: empty_chunk(),
        begin: 0,
        end: 0,
        eof: false,
    };
}

impl NetBufReader {
    pub fn buffered(self: NetBufReader^) -> i64 with sync {
        return self.end - self.begin;
    }

    pub fn into_inner(self: NetBufReader) -> TcpStream with sync {
        return self.stream;
    }
}

impl buffered_io.BufSource for NetBufReader {
    fn fill<@a>(self: Self~a) -> [u8]^a!io.Error {
        if self.begin == self.end {
            if self.eof {
                return self.block[0..0]^;
            }
            let count = read_sock(self.stream.sock, self.block[0..256]~)!;
            self.begin = 0;
            self.end = count;
            if count == 0 {
                self.eof = true;
                return self.block[0..0]^;
            }
        }
        return self.block[self.begin..self.end]^;
    }

    fn consume(self: Self~, n: i64) with sync {
        var step = n;
        if step < 0 {
            step = 0;
        }
        let avail = self.end - self.begin;
        if step > avail {
            step = avail;
        }
        self.begin += step;
    }
}

