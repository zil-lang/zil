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
	const totalMsgs int64 = 1000000
	ch := make(chan int64, 256)
	t0 := time.Now()
	var checksum int64
	var wg sync.WaitGroup
	wg.Add(2)

	go func() {
		for i := int64(0); i < totalMsgs; i++ {
			ch <- i
		}
		wg.Done()
	}()
	go func() {
		var sum int64
		for i := int64(0); i < totalMsgs; i++ {
			sum += <-ch
		}
		checksum = sum
		wg.Done()
	}()

	maxThreads := currentOSThreads()
	wg.Wait()
	elapsed := time.Since(t0).Nanoseconds()
	fmt.Printf("RESULT checksum=%d elapsed_ns=%d max_threads=%d\n", checksum, elapsed, maxThreads)
}
