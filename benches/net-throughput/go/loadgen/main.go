package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

type result struct {
	Mode          string  `json:"mode"`
	Conns         int     `json:"conns"`
	ReqsPerConn   int     `json:"reqs_per_conn"`
	TotalReqs     int64   `json:"total_reqs"`
	TotalBytes    int64   `json:"total_bytes"`
	WallSec       float64 `json:"wall_sec"`
	QPS           float64 `json:"qps"`
	MBPerSec      float64 `json:"mb_per_sec"`
	P50Us         float64 `json:"p50_us"`
	P95Us         float64 `json:"p95_us"`
	P99Us         float64 `json:"p99_us"`
	Checksum      uint64  `json:"checksum"`
}

func fnv1aUpdate(h uint64, b []byte) uint64 {
	for _, c := range b {
		h ^= uint64(c)
		h *= 1099511628211
	}
	return h
}

func runEcho(addr string, conns, reqsPerConn, payloadBytes int) (result, error) {
	// Establish all concurrent connections first so the measured window reflects
	// steady-state concurrent throughput across all `conns` live connections.
	socks := make([]net.Conn, conns)
	for i := 0; i < conns; i++ {
		c, err := net.DialTimeout("tcp", addr, 10*time.Second)
		if err != nil {
			for j := 0; j < i; j++ {
				_ = socks[j].Close()
			}
			return result{}, fmt.Errorf("dial %d: %w", i, err)
		}
		if tc, ok := c.(*net.TCPConn); ok {
			_ = tc.SetNoDelay(true)
		}
		socks[i] = c
	}

	latBuckets := make([][]int64, conns)
	hashes := make([]uint64, conns)
	var errCnt atomic.Int64
	var firstErr atomic.Value

	startGate := make(chan struct{})
	var wg sync.WaitGroup
	wg.Add(conns)
	for i := 0; i < conns; i++ {
		idx := i
		conn := socks[i]
		latBuckets[idx] = make([]int64, 0, reqsPerConn)
		go func() {
			defer wg.Done()
			defer conn.Close()
			sendBuf := make([]byte, payloadBytes)
			recvBuf := make([]byte, payloadBytes)
			var h uint64 = 14695981039346656037
			<-startGate
			for r := 0; r < reqsPerConn; r++ {
				for k := 0; k < payloadBytes; k++ {
					sendBuf[k] = byte((idx*31 + r*17 + k) & 0xff)
				}
				t0 := time.Now()
				if _, err := conn.Write(sendBuf); err != nil {
					if errCnt.Add(1) == 1 {
						firstErr.Store(fmt.Errorf("conn %d req %d write: %w", idx, r, err))
					}
					return
				}
				if _, err := io.ReadFull(conn, recvBuf); err != nil {
					if errCnt.Add(1) == 1 {
						firstErr.Store(fmt.Errorf("conn %d req %d read: %w", idx, r, err))
					}
					return
				}
				latBuckets[idx] = append(latBuckets[idx], time.Since(t0).Microseconds())
				if !bytes.Equal(sendBuf, recvBuf) {
					if errCnt.Add(1) == 1 {
						firstErr.Store(fmt.Errorf("conn %d req %d byte mismatch", idx, r))
					}
					return
				}
				h = fnv1aUpdate(h, recvBuf)
			}
			hashes[idx] = h
		}()
	}

	tStart := time.Now()
	close(startGate)
	wg.Wait()
	wall := time.Since(tStart).Seconds()

	if errCnt.Load() > 0 {
		return result{}, firstErr.Load().(error)
	}

	var allLat []int64
	var checksum uint64
	for i := 0; i < conns; i++ {
		allLat = append(allLat, latBuckets[i]...)
		checksum ^= hashes[i] * uint64(i+1)
	}
	sort.Slice(allLat, func(i, j int) bool { return allLat[i] < allLat[j] })
	totalReqs := int64(conns) * int64(reqsPerConn)
	totalBytes := totalReqs * int64(payloadBytes) * 2 // bidirectional (tx + rx)
	return result{
		Mode:        "echo",
		Conns:       conns,
		ReqsPerConn: reqsPerConn,
		TotalReqs:   totalReqs,
		TotalBytes:  totalBytes,
		WallSec:     wall,
		QPS:         float64(totalReqs) / wall,
		MBPerSec:    float64(totalBytes) / (1024.0 * 1024.0) / wall,
		P50Us:       percentile(allLat, 0.50),
		P95Us:       percentile(allLat, 0.95),
		P99Us:       percentile(allLat, 0.99),
		Checksum:    checksum,
	}, nil
}

func readHTTPPingResponse(br *bufio.Reader, bodyBuf []byte) (int, error) {
	statusLine, err := br.ReadString('\n')
	if err != nil {
		return 0, err
	}
	if !strings.HasPrefix(statusLine, "HTTP/1.1 200") {
		return 0, fmt.Errorf("unexpected status line: %q", statusLine)
	}
	cl := -1
	for {
		line, err := br.ReadString('\n')
		if err != nil {
			return 0, err
		}
		if line == "\r\n" || line == "\n" {
			break
		}
		lower := strings.ToLower(line)
		if strings.HasPrefix(lower, "content-length:") {
			v := strings.TrimSpace(line[len("content-length:"):])
			n, err := strconv.Atoi(v)
			if err != nil {
				return 0, err
			}
			cl = n
		}
	}
	if cl != 4 {
		return 0, fmt.Errorf("unexpected content-length: %d", cl)
	}
	if _, err := io.ReadFull(br, bodyBuf[:4]); err != nil {
		return 0, err
	}
	if string(bodyBuf[:4]) != "pong" {
		return 0, fmt.Errorf("unexpected body: %q", string(bodyBuf[:4]))
	}
	return 4, nil
}

func runHTTPKeepAlive(addr string, conns, reqsPerConn int) (result, error) {
	socks := make([]net.Conn, conns)
	for i := 0; i < conns; i++ {
		c, err := net.DialTimeout("tcp", addr, 10*time.Second)
		if err != nil {
			for j := 0; j < i; j++ {
				_ = socks[j].Close()
			}
			return result{}, fmt.Errorf("dial %d: %w", i, err)
		}
		if tc, ok := c.(*net.TCPConn); ok {
			_ = tc.SetNoDelay(true)
		}
		socks[i] = c
	}

	reqBytes := []byte("GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n")
	latBuckets := make([][]int64, conns)
	hashes := make([]uint64, conns)
	var errCnt atomic.Int64
	var firstErr atomic.Value

	startGate := make(chan struct{})
	var wg sync.WaitGroup
	wg.Add(conns)
	for i := 0; i < conns; i++ {
		idx := i
		conn := socks[i]
		latBuckets[idx] = make([]int64, 0, reqsPerConn)
		go func() {
			defer wg.Done()
			defer conn.Close()
			br := bufio.NewReaderSize(conn, 4096)
			bodyBuf := make([]byte, 8)
			var h uint64 = 14695981039346656037
			<-startGate
			for r := 0; r < reqsPerConn; r++ {
				t0 := time.Now()
				if _, err := conn.Write(reqBytes); err != nil {
					if errCnt.Add(1) == 1 {
						firstErr.Store(fmt.Errorf("conn %d req %d write: %w", idx, r, err))
					}
					return
				}
				n, err := readHTTPPingResponse(br, bodyBuf)
				if err != nil {
					if errCnt.Add(1) == 1 {
						firstErr.Store(fmt.Errorf("conn %d req %d read: %w", idx, r, err))
					}
					return
				}
				latBuckets[idx] = append(latBuckets[idx], time.Since(t0).Microseconds())
				h = fnv1aUpdate(h, bodyBuf[:n])
			}
			hashes[idx] = h
		}()
	}

	tStart := time.Now()
	close(startGate)
	wg.Wait()
	wall := time.Since(tStart).Seconds()

	if errCnt.Load() > 0 {
		return result{}, firstErr.Load().(error)
	}

	var allLat []int64
	var checksum uint64
	for i := 0; i < conns; i++ {
		allLat = append(allLat, latBuckets[i]...)
		checksum ^= hashes[i] * uint64(i+1)
	}
	sort.Slice(allLat, func(i, j int) bool { return allLat[i] < allLat[j] })
	totalReqs := int64(conns) * int64(reqsPerConn)
	// Count canonical HTTP request + canonical response payload bytes.
	totalBytes := totalReqs * int64(len(reqBytes)+67)
	return result{
		Mode:        "http",
		Conns:       conns,
		ReqsPerConn: reqsPerConn,
		TotalReqs:   totalReqs,
		TotalBytes:  totalBytes,
		WallSec:     wall,
		QPS:         float64(totalReqs) / wall,
		MBPerSec:    float64(totalBytes) / (1024.0 * 1024.0) / wall,
		P50Us:       percentile(allLat, 0.50),
		P95Us:       percentile(allLat, 0.95),
		P99Us:       percentile(allLat, 0.99),
		Checksum:    checksum,
	}, nil
}

func percentile(sorted []int64, p float64) float64 {
	if len(sorted) == 0 {
		return 0
	}
	idx := int(float64(len(sorted)-1) * p)
	return float64(sorted[idx])
}

func main() {
	mode := flag.String("mode", "echo", "echo or http")
	addr := flag.String("addr", "", "127.0.0.1:PORT")
	conns := flag.Int("conns", 1000, "concurrent connections")
	reqs := flag.Int("reqs", 50, "requests per connection")
	payload := flag.Int("payload", 64, "echo payload bytes")
	flag.Parse()

	if *addr == "" {
		fmt.Fprintln(os.Stderr, "missing --addr")
		os.Exit(2)
	}
	var (
		res result
		err error
	)
	switch *mode {
	case "echo":
		res, err = runEcho(*addr, *conns, *reqs, *payload)
	case "http":
		res, err = runHTTPKeepAlive(*addr, *conns, *reqs)
	default:
		fmt.Fprintf(os.Stderr, "unknown mode: %s\n", *mode)
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	enc := json.NewEncoder(os.Stdout)
	_ = enc.Encode(res)
}
