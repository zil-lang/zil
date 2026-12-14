package main

import (
	"context"
	"fmt"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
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
	const nTasks = 10000
	tStart := time.Now()
	var maxThreads int64 = 1

	// Phase 1: 10,000-way fan-out select race (Signal close vs 60s timer)
	sig := make(chan struct{})
	var readySel atomic.Int64
	var fireTS atomic.Int64
	latencies := make([]int64, nTasks)
	var selOk atomic.Int64
	var wg sync.WaitGroup
	wg.Add(nTasks)
	for i := 0; i < nTasks; i++ {
		idx := i
		go func() {
			defer wg.Done()
			readySel.Add(1)
			timer := time.NewTimer(60 * time.Second)
			defer timer.Stop()
			select {
			case <-sig:
				now := time.Now().UnixNano()
				base := fireTS.Load()
				if now >= base {
					latencies[idx] = now - base
				}
				selOk.Add(1)
			case <-timer.C:
			}
		}()
	}
	for readySel.Load() < nTasks {
		time.Sleep(time.Millisecond)
	}
	if th := currentOSThreads(); th > maxThreads {
		maxThreads = th
	}
	fireTS.Store(time.Now().UnixNano())
	close(sig)
	wg.Wait()

	sort.Slice(latencies, func(i, j int) bool { return latencies[i] < latencies[j] })
	p50 := latencies[nTasks/2]
	p99 := latencies[(nTasks*99)/100]

	// Phase 2: 10,000 live waiting select goroutines canceled & quiesced
	never := make(chan struct{})
	ctx, cancel := context.WithCancel(context.Background())
	var readyCan atomic.Int64
	var cleaned atomic.Int64
	var cwg sync.WaitGroup
	cwg.Add(nTasks)
	for i := 0; i < nTasks; i++ {
		go func() {
			defer func() {
				cleaned.Add(1)
				cwg.Done()
			}()
			readyCan.Add(1)
			timer := time.NewTimer(60 * time.Second)
			defer timer.Stop()
			select {
			case <-never:
			case <-timer.C:
			case <-ctx.Done():
			}
		}()
	}
	for readyCan.Load() < nTasks {
		time.Sleep(time.Millisecond)
	}
	if th := currentOSThreads(); th > maxThreads {
		maxThreads = th
	}
	tCancel := time.Now()
	cancel()
	cwg.Wait()
	quiesceNs := time.Since(tCancel).Nanoseconds()

	checksum := selOk.Load()*100000 + cleaned.Load()
	elapsed := time.Since(tStart).Nanoseconds()
	fmt.Printf("RESULT checksum=%d elapsed_ns=%d p50_ns=%d p99_ns=%d quiesce_ns=%d max_threads=%d\n",
		checksum, elapsed, p50, p99, quiesceNs, maxThreads)
}
