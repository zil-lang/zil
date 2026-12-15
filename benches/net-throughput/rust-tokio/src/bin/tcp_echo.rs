use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpSocket;

#[tokio::main]
async fn main() {
    let sock = TcpSocket::new_v4().expect("socket");
    let _ = sock.set_reuseaddr(true);
    sock.bind("127.0.0.1:0".parse().unwrap()).expect("bind");
    let listener = sock.listen(4096).expect("listen");
    let port = listener.local_addr().expect("local_addr").port();
    println!("READY {port}");
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            break;
        };
        let _ = stream.set_nodelay(true);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stream.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
}
