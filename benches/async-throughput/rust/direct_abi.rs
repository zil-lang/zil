use std::time::Instant;

#[inline]
fn mix_step(state: u64, k: u64) -> u64 {
    let x = state ^ k.wrapping_mul(11_400_714_819_323_198_485u64);
    let y = (x ^ (x >> 30)).wrapping_mul(13_787_848_793_156_543_929u64);
    y ^ (y >> 27)
}

fn run_chain(seed: u64, n: u64) -> u64 {
    let mut acc = seed;
    let mut i = 0u64;
    while i < n {
        acc = mix_step(acc, i);
        i = i.wrapping_add(1);
    }
    acc
}

fn main() {
    let calls = 50_000_000u64;
    let t0 = Instant::now();
    let seed = ((t0.elapsed().as_nanos() as u64) & 0u64).wrapping_add(14_695_981_039_346_656_037u64);
    let checksum = run_chain(std::hint::black_box(seed), std::hint::black_box(calls));
    let elapsed_ns = t0.elapsed().as_nanos() as i64;
    println!(
        "RESULT checksum={} elapsed_ns={} max_threads=1",
        (checksum & 0x7fff_ffff_ffff_ffffu64) as i64,
        elapsed_ns
    );
}
