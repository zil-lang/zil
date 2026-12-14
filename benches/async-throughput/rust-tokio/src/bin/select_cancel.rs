use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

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

struct DropCounter(Arc<AtomicI64>);
impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

#[tokio::main]
async fn main() {
    let n_tasks: usize = 10_000;
    let t_start = Instant::now();
    let mut max_threads: i64 = 1;

    // Phase 1: 10,000-way fan-out select race (Notify vs 60s timer)
    let sig = Arc::new(Notify::new());
    let ready_sel = Arc::new(AtomicI64::new(0));
    let fire_ns = Arc::new(AtomicI64::new(0));
    let mut handles = Vec::with_capacity(n_tasks);
    for _ in 0..n_tasks {
        let s = sig.clone();
        let r = ready_sel.clone();
        let f = fire_ns.clone();
        handles.push(tokio::spawn(async move {
            let notified = s.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            r.fetch_add(1, Ordering::AcqRel);
            let won = tokio::select! {
                _ = &mut notified => 1i64,
                _ = tokio::time::sleep(Duration::from_secs(60)) => 0i64,
            };
            let now = t_start.elapsed().as_nanos() as i64;
            let base = f.load(Ordering::Acquire);
            if won != 1 {
                -1i64
            } else {
                now.saturating_sub(base)
            }
        }));
    }
    while ready_sel.load(Ordering::Acquire) < n_tasks as i64 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    max_threads = max_threads.max(current_os_threads());
    fire_ns.store(t_start.elapsed().as_nanos() as i64, Ordering::Release);
    sig.notify_waiters();

    let mut latencies = Vec::with_capacity(n_tasks);
    let mut sel_ok: i64 = 0;
    for h in handles {
        let lat = h.await.unwrap();
        if lat >= 0 {
            sel_ok += 1;
            latencies.push(lat);
        }
    }
    latencies.sort_unstable();
    let p50_ns = latencies[n_tasks / 2];
    let p99_ns = latencies[(n_tasks * 99) / 100];

    // Phase 2: 10,000 live waiting select tasks canceled & quiesced
    let never = Arc::new(Notify::new());
    let ready_can = Arc::new(AtomicI64::new(0));
    let cleaned = Arc::new(AtomicI64::new(0));
    let mut chandles = Vec::with_capacity(n_tasks);
    for _ in 0..n_tasks {
        let n = never.clone();
        let r = ready_can.clone();
        let c = cleaned.clone();
        chandles.push(tokio::spawn(async move {
            let _guard = DropCounter(c);
            let notified = n.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            r.fetch_add(1, Ordering::AcqRel);
            tokio::select! {
                _ = &mut notified => 1i64,
                _ = tokio::time::sleep(Duration::from_secs(60)) => 2i64,
            }
        }));
    }
    while ready_can.load(Ordering::Acquire) < n_tasks as i64 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    max_threads = max_threads.max(current_os_threads());
    let t_cancel = Instant::now();
    for h in &chandles {
        h.abort();
    }
    for h in chandles {
        let _ = h.await;
    }
    let quiesce_ns = t_cancel.elapsed().as_nanos() as i64;

    let cleaned_final = cleaned.load(Ordering::Acquire);
    let checksum = sel_ok * 100_000 + cleaned_final;
    let elapsed_ns = t_start.elapsed().as_nanos() as i64;
    println!(
        "RESULT checksum={checksum} elapsed_ns={elapsed_ns} p50_ns={p50_ns} p99_ns={p99_ns} quiesce_ns={quiesce_ns} max_threads={max_threads}"
    );
}
