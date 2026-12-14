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

#[inline]
fn worker(id: i64) -> i64 {
    (id * 31 + 7) % 1_000_003
}

#[tokio::main]
async fn main() {
    let total_tasks: i64 = 100_000;
    let wave_size: i64 = 10_000;
    let t0 = Instant::now();
    let mut checksum: i64 = 0;
    let mut max_threads: i64 = 1;

    let mut base: i64 = 0;
    while base < total_tasks {
        let mut handles = Vec::with_capacity(wave_size as usize);
        for i in 0..wave_size {
            let id = base + i;
            handles.push(tokio::spawn(async move { worker(id) }));
        }
        let th = current_os_threads();
        if th > max_threads {
            max_threads = th;
        }
        for h in handles {
            checksum += h.await.unwrap();
        }
        base += wave_size;
    }

    let elapsed_ns = t0.elapsed().as_nanos() as i64;
    println!("RESULT checksum={checksum} elapsed_ns={elapsed_ns} max_threads={max_threads}");
}
