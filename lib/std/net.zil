// Linux x86_64 non-blocking event-driven TCP & UDP networking
// (`TcpListener`, `TcpStream`, `UdpSocket`).
// Colorless async: all sockets use `SOCK_NONBLOCK | SOCK_CLOEXEC` and park on
// the on-demand epoll I/O reactor (`async_io_wait`) on `EAGAIN`/`EINPROGRESS`,
// supporting `select` and `task.timeout_ms` cooperative cancellation.
// Each handle deterministically unregisters (`async_io_close`) and closes its
// fd on explicit `close()` or `Drop` (including cancellation paths).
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

extern "C" fn socket(domain: i32, sock_type: i32, protocol: i32) -> i32;
extern "C" fn setsockopt(fd: i32, level: i32, optname: i32, optval: i32^&, optlen: u32) -> i32;
extern "C" fn getsockopt(fd: i32, level: i32, optname: i32, optval: i32~&, optlen: u32~&) -> i32;
extern "C" fn bind(fd: i32, addr: SockAddrIn^&, addrlen: u32) -> i32;
extern "C" fn listen(fd: i32, backlog: i32) -> i32;
extern "C" fn accept4(fd: i32, addr: c_handle, addrlen: c_handle, flags: i32) -> i32;
extern "C" fn connect(fd: i32, addr: SockAddrIn^&, addrlen: u32) -> i32;
extern "C" fn getsockname(fd: i32, addr: SockAddrIn~&, addrlen: u32~&) -> i32;
extern "C" fn recv(fd: i32, buf: u8~&, len: usize, flags: i32) -> i64;
extern "C" fn send(fd: i32, buf: u8^&, len: usize, flags: i32) -> i64;
extern "C" fn recvfrom(fd: i32, buf: u8~&, len: usize, flags: i32, addr: SockAddrIn~&, addrlen: u32~&) -> i64;
extern "C" fn sendto(fd: i32, buf: u8^&, len: usize, flags: i32, addr: SockAddrIn^&, addrlen: u32) -> i64;
extern "C" fn shutdown(fd: i32, how: i32) -> i32;
extern "C" fn close(fd: i32) -> i32;
extern "C" fn zil_glibc_errno_exchange(next: i32) -> i32;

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

fn make_sockaddr_in(addr: Ipv4Addr, port: i32) -> SockAddrIn {
    // AF_INET = 2 on Linux x86_64; port is big-endian network byte order.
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

fn enable_tcp_nodelay(fd: i32) {
    let one: i32 = 1;
    // IPPROTO_TCP = 6, TCP_NODELAY = 1 on Linux x86_64
    unsafe { setsockopt(fd, 6, 1, one^, 4u32); }
}

pub struct TcpStream {
    fd: i32,
}

impl Drop for TcpStream {
    fn drop(self: Self~) {
        if self.fd >= 0 {
            let fd = self.fd;
            self.fd = -1;
            async_io_close(i64(fd));
            unsafe { close(fd); }
        }
    }
}

fn read_fd(fd: i32, buf: [u8]~) -> i64!io.Error {
    if fd < 0 {
        return .err(io.Error.Read);
    }
    let len = buf.len();
    if len == 0 {
        return 0;
    }
    var count: i64 = 0;
    loop {
        unsafe {
            count = recv(fd, buf[0]~, usize(len), 0);
        }
        if count < 0 {
            var err: i32 = 0;
            unsafe { err = zil_glibc_errno_exchange(0); }
            // EINTR = 4 on Linux x86_64
            if err == 4 {
                continue;
            }
            // EAGAIN / EWOULDBLOCK = 11 on Linux x86_64
            if err == 11 {
                let ev = async_io_wait(i64(fd), 1);
                if ev < 0 {
                    return .err(io.Error.Read);
                }
                continue;
            }
            return .err(io.Error.Read);
        }
        break;
    }
    if count > len {
        return .err(io.Error.InvalidResult);
    }
    return count;
}

fn write_fd(fd: i32, data: [u8]^) -> i64!io.Error {
    if fd < 0 {
        return .err(io.Error.Write);
    }
    let len = data.len();
    if len == 0 {
        return 0;
    }
    var written: i64 = 0;
    loop {
        unsafe {
            // MSG_NOSIGNAL = 0x4000 (16384) on Linux x86_64 prevents SIGPIPE.
            written = send(fd, data[0]^, usize(len), 16384);
        }
        if written < 0 {
            var err: i32 = 0;
            unsafe { err = zil_glibc_errno_exchange(0); }
            // EINTR = 4 on Linux x86_64
            if err == 4 {
                continue;
            }
            // EAGAIN / EWOULDBLOCK = 11 on Linux x86_64
            if err == 11 {
                let ev = async_io_wait(i64(fd), 2);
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
    if written > len {
        return .err(io.Error.InvalidResult);
    }
    return written;
}

impl TcpStream {
    pub fn connect(addr: Ipv4Addr, port: i32) -> TcpStream!io.Error {
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        var fd: i32 = -1;
        // AF_INET = 2, SOCK_STREAM(1) | SOCK_NONBLOCK(2048) | SOCK_CLOEXEC(524288) = 526337
        unsafe { fd = socket(2, 526337, 0); }
        if fd < 0 {
            return .err(io.Error.Open);
        }
        enable_tcp_nodelay(fd);
        // Wrap in TcpStream immediately so cancellation while suspended in
        // async_io_wait deterministically unregisters and closes the fd via Drop.
        let stream = TcpStream { fd: fd };
        let sa = make_sockaddr_in(addr, port);
        var status: i32 = -1;
        unsafe {
            status = connect(fd, sa^, 16u32);
        }
        if status < 0 {
            var err: i32 = 0;
            unsafe { err = zil_glibc_errno_exchange(0); }
            // EINPROGRESS = 115, EAGAIN = 11, EINTR = 4
            if err != 115 && err != 11 && err != 4 {
                return .err(io.Error.Open);
            }
            let ev = async_io_wait(i64(fd), 2);
            if ev < 0 {
                return .err(io.Error.Open);
            }
            var so_err: i32 = 0;
            var so_len: u32 = 4u32;
            var grc: i32 = -1;
            // SOL_SOCKET = 1, SO_ERROR = 4
            unsafe { grc = getsockopt(fd, 1, 4, so_err~, so_len~); }
            if grc < 0 || so_err != 0 {
                return .err(io.Error.Open);
            }
        }
        return stream;
    }

    pub fn close(self: TcpStream~) -> ()!io.Error {
        if self.fd < 0 {
            return ();
        }
        let fd = self.fd;
        self.fd = -1;
        async_io_close(i64(fd));
        var status: i32 = -1;
        unsafe { status = close(fd); }
        if status < 0 {
            return .err(io.Error.Write);
        }
        return ();
    }

    pub fn read(self: TcpStream~, buf: [u8]~) -> i64!io.Error {
        return read_fd(self.fd, buf);
    }

    pub fn read_to_end(self: TcpStream~, byte_limit: i64) -> Vec<u8>!io.Error {
        let fd = self.fd;
        if fd < 0 {
            return .err(io.Error.Read);
        }
        if byte_limit < 0 {
            return .err(io.Error.Capacity);
        }
        var data: Vec<u8> = Vec.new();
        var chunk = empty_chunk();
        loop {
            let count = read_fd(fd, chunk[0..256]~)!;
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
        return write_fd(self.fd, data);
    }

    pub fn write_all(self: TcpStream~, data: [u8]^) -> ()!io.Error {
        let fd = self.fd;
        if fd < 0 {
            return .err(io.Error.Write);
        }
        let total = data.len();
        var at: i64 = 0;
        while at < total {
            let written = write_fd(fd, data[at..total]^)!;
            at += written;
        }
        return ();
    }

    pub fn flush(self: TcpStream~) -> ()!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Write);
        }
        return ();
    }

    pub fn set_nodelay(self: TcpStream~, enabled: bool) -> ()!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Write);
        }
        var val: i32 = 0;
        if enabled {
            val = 1;
        }
        var rc: i32 = -1;
        unsafe { rc = setsockopt(self.fd, 6, 1, val^, 4u32); }
        if rc < 0 {
            return .err(io.Error.Write);
        }
        return ();
    }

    pub fn shutdown_write(self: TcpStream~) -> ()!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Write);
        }
        var status: i32 = -1;
        // SHUT_WR = 1 on Linux x86_64
        unsafe { status = shutdown(self.fd, 1); }
        if status < 0 {
            return .err(io.Error.Write);
        }
        return ();
    }
}

pub struct TcpListener {
    fd: i32,
}

impl Drop for TcpListener {
    fn drop(self: Self~) {
        if self.fd >= 0 {
            let fd = self.fd;
            self.fd = -1;
            async_io_close(i64(fd));
            unsafe { close(fd); }
        }
    }
}

impl TcpListener {
    pub fn bind(addr: Ipv4Addr, port: i32) -> TcpListener!io.Error {
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        var fd: i32 = -1;
        // AF_INET = 2, SOCK_STREAM(1) | SOCK_NONBLOCK(2048) | SOCK_CLOEXEC(524288) = 526337
        unsafe { fd = socket(2, 526337, 0); }
        if fd < 0 {
            return .err(io.Error.Open);
        }
        let reuse: i32 = 1;
        var opt_status: i32 = -1;
        // SOL_SOCKET = 1, SO_REUSEADDR = 2 on Linux x86_64
        unsafe { opt_status = setsockopt(fd, 1, 2, reuse^, 4u32); }
        if opt_status < 0 {
            unsafe { close(fd); }
            return .err(io.Error.Open);
        }
        let sa = make_sockaddr_in(addr, port);
        var bind_status: i32 = -1;
        unsafe { bind_status = bind(fd, sa^, 16u32); }
        if bind_status < 0 {
            unsafe { close(fd); }
            return .err(io.Error.Open);
        }
        var listen_status: i32 = -1;
        unsafe { listen_status = listen(fd, 4096); }
        if listen_status < 0 {
            unsafe { close(fd); }
            return .err(io.Error.Open);
        }
        return TcpListener { fd: fd };
    }

    pub fn local_port(self: TcpListener^) -> i32!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Read);
        }
        var sa = zero_sockaddr_in();
        var len: u32 = 16u32;
        var status: i32 = -1;
        unsafe { status = getsockname(self.fd, sa~, len~); }
        if status < 0 || len < 4u32 {
            return .err(io.Error.Read);
        }
        return i32(sa.sin_port_hi) * 256 + i32(sa.sin_port_lo);
    }

    pub fn accept(self: TcpListener^) -> TcpStream!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Open);
        }
        var client_fd: i32 = -1;
        loop {
            unsafe {
                // SOCK_NONBLOCK(2048) | SOCK_CLOEXEC(524288) = 526336
                client_fd = accept4(self.fd, c_null(), c_null(), 526336);
            }
            if client_fd < 0 {
                var err: i32 = 0;
                unsafe { err = zil_glibc_errno_exchange(0); }
                // EINTR = 4 on Linux x86_64
                if err == 4 {
                    continue;
                }
                // EAGAIN / EWOULDBLOCK = 11 on Linux x86_64
                if err == 11 {
                    let ev = async_io_wait(i64(self.fd), 1);
                    if ev < 0 {
                        return .err(io.Error.Open);
                    }
                    continue;
                }
                return .err(io.Error.Open);
            }
            break;
        }
        enable_tcp_nodelay(client_fd);
        return TcpStream { fd: client_fd };
    }

    pub fn close(self: TcpListener~) -> ()!io.Error {
        if self.fd < 0 {
            return ();
        }
        let fd = self.fd;
        self.fd = -1;
        async_io_close(i64(fd));
        var status: i32 = -1;
        unsafe { status = close(fd); }
        if status < 0 {
            return .err(io.Error.Write);
        }
        return ();
    }
}

pub struct UdpSocket {
    fd: i32,
}

impl Drop for UdpSocket {
    fn drop(self: Self~) {
        if self.fd >= 0 {
            let fd = self.fd;
            self.fd = -1;
            async_io_close(i64(fd));
            unsafe { close(fd); }
        }
    }
}

impl UdpSocket {
    pub fn bind(addr: Ipv4Addr, port: i32) -> UdpSocket!io.Error {
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        var fd: i32 = -1;
        // AF_INET = 2, SOCK_DGRAM(2) | SOCK_NONBLOCK(2048) | SOCK_CLOEXEC(524288) = 526338
        unsafe { fd = socket(2, 526338, 0); }
        if fd < 0 {
            return .err(io.Error.Open);
        }
        let sa = make_sockaddr_in(addr, port);
        var bind_status: i32 = -1;
        unsafe { bind_status = bind(fd, sa^, 16u32); }
        if bind_status < 0 {
            unsafe { close(fd); }
            return .err(io.Error.Open);
        }
        return UdpSocket { fd: fd };
    }

    pub fn local_port(self: UdpSocket^) -> i32!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Read);
        }
        var sa = zero_sockaddr_in();
        var len: u32 = 16u32;
        var status: i32 = -1;
        unsafe { status = getsockname(self.fd, sa~, len~); }
        if status < 0 || len < 4u32 {
            return .err(io.Error.Read);
        }
        return i32(sa.sin_port_hi) * 256 + i32(sa.sin_port_lo);
    }

    pub fn send_to(self: UdpSocket^, data: [u8]^, addr: Ipv4Addr, port: i32) -> i64!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Write);
        }
        if port < 0 || port > 65535 {
            return .err(io.Error.InvalidPath);
        }
        let len = data.len();
        if len == 0 {
            return 0;
        }
        let sa = make_sockaddr_in(addr, port);
        var written: i64 = 0;
        loop {
            unsafe {
                written = sendto(self.fd, data[0]^, usize(len), 16384, sa^, 16u32);
            }
            if written < 0 {
                var err: i32 = 0;
                unsafe { err = zil_glibc_errno_exchange(0); }
                if err == 4 {
                    continue;
                }
                if err == 11 {
                    let ev = async_io_wait(i64(self.fd), 2);
                    if ev < 0 {
                        return .err(io.Error.Write);
                    }
                    continue;
                }
                return .err(io.Error.Write);
            }
            break;
        }
        return written;
    }

    pub fn recv_from(self: UdpSocket^, buf: [u8]~) -> UdpRecv!io.Error {
        if self.fd < 0 {
            return .err(io.Error.Read);
        }
        let len = buf.len();
        if len == 0 {
            return UdpRecv { len: 0, ip: ipv4(0u8, 0u8, 0u8, 0u8), port: 0 };
        }
        var sa = zero_sockaddr_in();
        var salen: u32 = 16u32;
        var count: i64 = 0;
        loop {
            salen = 16u32;
            unsafe {
                count = recvfrom(self.fd, buf[0]~, usize(len), 0, sa~, salen~);
            }
            if count < 0 {
                var err: i32 = 0;
                unsafe { err = zil_glibc_errno_exchange(0); }
                if err == 4 {
                    continue;
                }
                if err == 11 {
                    let ev = async_io_wait(i64(self.fd), 1);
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
        return UdpRecv { len: count, ip: peer_ip, port: peer_port };
    }

    pub fn close(self: UdpSocket~) -> ()!io.Error {
        if self.fd < 0 {
            return ();
        }
        let fd = self.fd;
        self.fd = -1;
        async_io_close(i64(fd));
        var status: i32 = -1;
        unsafe { status = close(fd); }
        if status < 0 {
            return .err(io.Error.Write);
        }
        return ();
    }
}

// Non-blocking buffered reader over `TcpStream` implementing
// `std.buffered_io.BufSource`. `fill` parks on the epoll reactor when no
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
            let count = read_fd(self.stream.fd, self.block[0..256]~)!;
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

