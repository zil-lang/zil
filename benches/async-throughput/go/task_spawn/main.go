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

func worker(id int64) int64 {
	return (id*31 + 7) % 1000003
}

func main() {
	const totalTasks int64 = 100000
	const waveSize int64 = 10000
	t0 := time.Now()
	var checksum int64
	var maxThreads int64 = 1

	for base := int64(0); base < totalTasks; base += waveSize {
		results := make([]int64, waveSize)
		var wg sync.WaitGroup
		wg.Add(int(waveSize))
		for i := int64(0); i < waveSize; i++ {
			idx := i
			id := base + i
			go func() {
				results[idx] = worker(id)
				wg.Done()
			}()
		}
		if th := currentOSThreads(); th > maxThreads {
			maxThreads = th
		}
		wg.Wait()
		for _, v := range results {
			checksum += v
		}
	}

	elapsed := time.Since(t0).Nanoseconds()
	fmt.Printf("RESULT checksum=%d elapsed_ns=%d max_threads=%d\n", checksum, elapsed, maxThreads)
}
