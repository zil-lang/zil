use std::time::Instant;

fn current_os_threads() -> i64 {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return -1;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            if let Ok(n) = rest.trim().parse::<i64>() {
                return n;
            }
        }
    }
    -1
}

#[tokio::main]
async fn main() {
    let total_msgs: i64 = 1_000_000;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<i64>(256);
    let t0 = Instant::now();

    let tp = tokio::spawn(async move {
        for i in 0..total_msgs {
            tx.send(i).await.unwrap();
        }
        total_msgs
    });
    let tc = tokio::spawn(async move {
        let mut sum: i64 = 0;
        for _ in 0..total_msgs {
            sum += rx.recv().await.unwrap();
        }
        sum
    });

    let max_threads = current_os_threads();
    let sent = tp.await.unwrap();
    assert_eq!(sent, total_msgs);
    let checksum = tc.await.unwrap();
    let elapsed_ns = t0.elapsed().as_nanos() as i64;
    println!("RESULT checksum={checksum} elapsed_ns={elapsed_ns} max_threads={max_threads}");
}
