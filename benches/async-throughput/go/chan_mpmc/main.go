package main

import (
	"fmt"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"
)

func currentOSThreads() int64 {
	data, err := os.ReadFile("/proc/self/status")
	if err != nil {
		return -1
	}
	for _, line := range strings.Split(string(data), "\n") {
		if strings.HasPrefix(line, "Threads:") {
			fields := strings.Fields(line)
			if len(fields) >= 2 {
				n, err := strconv.ParseInt(fields[1], 10, 64)
				if err == nil {
					return n
				}
			}
		}
	}
	return -1
}

func main() {
	const perWorker int64 = 250000
	ch := make(chan int64, 256)
	t0 := time.Now()
	var sums [4]int64
	var wg sync.WaitGroup
	wg.Add(8)

	for p := 0; p < 4; p++ {
		start := int64(p) * perWorker
		go func() {
			for i := int64(0); i < perWorker; i++ {
				ch <- start + i
			}
			wg.Done()
		}()
	}
	for c := 0; c < 4; c++ {
		idx := c
		go func() {
			var sum int64
			for i := int64(0); i < perWorker; i++ {
				sum += <-ch
			}
			sums[idx] = sum
			wg.Done()
		}()
	}

	maxThreads := currentOSThreads()
	wg.Wait()
	checksum := sums[0] + sums[1] + sums[2] + sums[3]
	elapsed := time.Since(t0).Nanoseconds()
	fmt.Printf("RESULT checksum=%d elapsed_ns=%d max_threads=%d\n", checksum, elapsed, maxThreads)
}
