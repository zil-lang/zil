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
    let per_worker: i64 = 250_000;
    let (tx, rx) = async_channel::bounded::<i64>(256);
    let t0 = Instant::now();

    let mut producers = Vec::with_capacity(4);
    for p in 0..4 {
        let tx_c = tx.clone();
        let start = p * per_worker;
        producers.push(tokio::spawn(async move {
            for i in 0..per_worker {
                tx_c.send(start + i).await.unwrap();
            }
            per_worker
        }));
    }
    let mut consumers = Vec::with_capacity(4);
    for _ in 0..4 {
        let rx_c = rx.clone();
        consumers.push(tokio::spawn(async move {
            let mut sum: i64 = 0;
            for _ in 0..per_worker {
                sum += rx_c.recv().await.unwrap();
            }
            sum
        }));
    }

    let max_threads = current_os_threads();
    for p in producers {
        assert_eq!(p.await.unwrap(), per_worker);
    }
    let mut checksum: i64 = 0;
    for c in consumers {
        checksum += c.await.unwrap();
    }
    let elapsed_ns = t0.elapsed().as_nanos() as i64;
    println!("RESULT checksum={checksum} elapsed_ns={elapsed_ns} max_threads={max_threads}");
}
