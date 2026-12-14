package main

import (
	"fmt"
	"time"
)

func mixStep(state uint64, k uint64) uint64 {
	x := state ^ (k * 11400714819323198485)
	y := (x ^ (x >> 30)) * 13787848793156543929
	return y ^ (y >> 27)
}

func runChain(seed uint64, n uint64) uint64 {
	acc := seed
	for i := uint64(0); i < n; i++ {
		acc = mixStep(acc, i)
	}
	return acc
}

func main() {
	const calls uint64 = 50000000
	t0 := time.Now()
	seed := (uint64(t0.UnixNano()) & 0) + 14695981039346656037
	checksum := runChain(seed, calls)
	elapsed := time.Since(t0).Nanoseconds()
	fmt.Printf("RESULT checksum=%d elapsed_ns=%d max_threads=1\n", int64(checksum&0x7fffffffffffffff), elapsed)
}
