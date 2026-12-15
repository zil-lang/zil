use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpSocket;

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

#[tokio::main]
async fn main() {
    let sock = TcpSocket::new_v4().expect("socket");
    let _ = sock.set_reuseaddr(true);
    sock.bind("127.0.0.1:0".parse().unwrap()).expect("bind");
    let listener = sock.listen(4096).expect("listen");
    let port = listener.local_addr().expect("local_addr").port();
    println!("READY {port}");
    let ok_resp = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: keep-alive\r\n\r\npong";
    let bad_resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad";
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            break;
        };
        let _ = stream.set_nodelay(true);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let mut used = 0usize;
            loop {
                if used >= buf.len() {
                    break;
                }
                match stream.read(&mut buf[used..]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        used += n;
                        let mut keep_going = true;
                        while let Some(end) = find_header_end(&buf[..used]) {
                            if buf[..end].starts_with(b"GET /ping HTTP/1.1") {
                                if stream.write_all(ok_resp).await.is_err() {
                                    keep_going = false;
                                    break;
                                }
                            } else {
                                let _ = stream.write_all(bad_resp).await;
                                keep_going = false;
                                break;
                            }
                            let rem = used - end;
                            if rem > 0 {
                                buf.copy_within(end..used, 0);
                            }
                            used = rem;
                        }
                        if !keep_going {
                            break;
                        }
                    }
                }
            }
        });
    }
}
