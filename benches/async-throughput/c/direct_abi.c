#include <stdint.h>
#include <stdio.h>
#include <time.h>

static inline uint64_t monotonic_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static inline uint64_t mix_step(uint64_t state, uint64_t k) {
    uint64_t x = state ^ (k * 11400714819323198485ULL);
    uint64_t y = (x ^ (x >> 30)) * 13787848793156543929ULL;
    return y ^ (y >> 27);
}

static uint64_t run_chain(uint64_t seed, uint64_t n) {
    uint64_t acc = seed;
    for (uint64_t i = 0; i < n; i++) {
        acc = mix_step(acc, i);
    }
    return acc;
}

int main(void) {
    const uint64_t calls = 50000000ULL;
    uint64_t t0 = monotonic_ns();
    volatile uint64_t seed = (t0 & 0ULL) + 14695981039346656037ULL;
    uint64_t checksum = run_chain(seed, calls);
    uint64_t elapsed_ns = monotonic_ns() - t0;
    printf("RESULT checksum=%lld elapsed_ns=%lld max_threads=1\n",
           (long long)(checksum & 0x7fffffffffffffffULL),
           (long long)elapsed_ns);
    return 0;
}
