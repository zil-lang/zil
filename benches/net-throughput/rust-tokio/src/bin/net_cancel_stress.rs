use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::Notify;

fn count_open_fds() -> i32 {
    std::fs::read_dir("/proc/self/fd")
        .map(|rd| rd.count() as i32)
        .unwrap_or(-1)
}

async fn run_wave(
    addr: String,
    base: i32,
    count: i32,
    ok_cnt: Arc<AtomicI64>,
    canc_cnt: Arc<AtomicI64>,
) -> Option<i64> {
    let mut handles = Vec::with_capacity(count as usize);
    for i in 0..count {
        let id = base + i;
        let addr = addr.clone();
        let ok_cnt = ok_cnt.clone();
        let canc_cnt = canc_cnt.clone();
        handles.push(tokio::spawn(async move {
            let fast = (id % 2) == 0;
            let Ok(mut stream) = TcpStream::connect(&addr).await else {
                return -1i64;
            };
            let _ = stream.set_nodelay(true);
            let tag: &[u8] = if fast { b"1" } else { b"0" };
            if stream.write_all(tag).await.is_err() {
                return -2i64;
            }
            let mut rbuf = [0u8; 4];
            let mut got_ok = false;
            let mut timed_out = false;
            tokio::select! {
                res = stream.read(&mut rbuf) => {
                    if let Ok(2) = res {
                        if rbuf[0] == b'O' && rbuf[1] == b'K' {
                            got_ok = true;
                        }
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(60)) => {
                    timed_out = true;
                }
            }
            drop(stream);
            if fast && got_ok {
                ok_cnt.fetch_add(1, Ordering::AcqRel);
                i64::from(id) + 1
            } else if !fast && timed_out {
                canc_cnt.fetch_add(1, Ordering::AcqRel);
                i64::from(id) * 3 + 7
            } else {
                -3i64
            }
        }));
    }
    let mut checksum = 0i64;
    for h in handles {
        let v = h.await.unwrap_or(-1);
        if v < 0 {
            return None;
        }
        checksum += v;
    }
    Some(checksum)
}

#[tokio::main]
async fn main() {
    let sock = TcpSocket::new_v4().expect("socket");
    let _ = sock.set_reuseaddr(true);
    sock.bind("127.0.0.1:0".parse().unwrap()).expect("bind");
    let listener = sock.listen(4096).expect("listen");
    let addr = listener.local_addr().expect("addr").to_string();
    let stop = Arc::new(Notify::new());
    let closed_cnt = Arc::new(AtomicI64::new(0));
    let ok_cnt = Arc::new(AtomicI64::new(0));
    let canc_cnt = Arc::new(AtomicI64::new(0));

    let stop_srv = stop.clone();
    let closed_srv = closed_cnt.clone();
    let srv_handle = tokio::spawn(async move {
        let mut conn_handles = Vec::new();
        loop {
            tokio::select! {
                res = listener.accept() => {
                    let Ok((mut stream, _)) = res else { break; };
                    let _ = stream.set_nodelay(true);
                    let closed_c = closed_srv.clone();
                    conn_handles.push(tokio::spawn(async move {
                        let mut req = [0u8; 4];
                        if let Ok(n) = stream.read(&mut req).await {
                            if n > 0 && req[0] == b'1' {
                                let _ = stream.write_all(b"OK").await;
                            } else if n > 0 {
                                let mut drain = [0u8; 4];
                                let _ = stream.read(&mut drain).await;
                            }
                        }
                        drop(stream);
                        closed_c.fetch_add(1, Ordering::AcqRel);
                    }));
                }
                _ = stop_srv.notified() => {
                    break;
                }
            }
        }
        for h in conn_handles {
            let _ = h.await;
        }
    });

    if run_wave(addr.clone(), 0, 2, ok_cnt.clone(), canc_cnt.clone())
        .await
        .is_none()
    {
        std::process::exit(10);
    }
    while closed_cnt.load(Ordering::Acquire) < 2 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let fd_before = count_open_fds();
    ok_cnt.store(0, Ordering::Release);
    canc_cnt.store(0, Ordering::Release);
    closed_cnt.store(0, Ordering::Release);

    let t0 = Instant::now();
    let Some(c1) = run_wave(addr.clone(), 0, 250, ok_cnt.clone(), canc_cnt.clone()).await else {
        std::process::exit(11);
    };
    let Some(c2) = run_wave(addr.clone(), 250, 250, ok_cnt.clone(), canc_cnt.clone()).await else {
        std::process::exit(11);
    };
    let Some(c3) = run_wave(addr.clone(), 500, 250, ok_cnt.clone(), canc_cnt.clone()).await else {
        std::process::exit(11);
    };
    let Some(c4) = run_wave(addr.clone(), 750, 250, ok_cnt.clone(), canc_cnt.clone()).await else {
        std::process::exit(11);
    };
    let t_q0 = Instant::now();
    stop.notify_waiters();
    let _ = srv_handle.await;
    let total_ns = t0.elapsed().as_nanos() as i64;
    let quiesce_ns = t_q0.elapsed().as_nanos() as i64;

    let fd_after = count_open_fds();
    let fd_delta = fd_after - (fd_before - 1);
    let ok_n = ok_cnt.load(Ordering::Acquire);
    let canc_n = canc_cnt.load(Ordering::Acquire);
    let closed_n = closed_cnt.load(Ordering::Acquire);
    if ok_n != 500 || canc_n != 500 || closed_n != 1000 {
        std::process::exit(12);
    }
    if fd_before < 0 || fd_delta != 0 {
        std::process::exit(13);
    }
    println!(
        "OK ok={ok_n} cancelled={canc_n} checksum={} total_ns={total_ns} quiesce_ns={quiesce_ns} fd_delta={fd_delta}",
        c1 + c2 + c3 + c4
    );
}
