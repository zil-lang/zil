package main

import (
	"fmt"
	"net"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

func countOpenFDs() int {
	entries, err := os.ReadDir("/proc/self/fd")
	if err != nil {
		return -1
	}
	return len(entries)
}

func runWave(addr string, base, count int, okCnt, cancCnt *atomic.Int64) (int64, error) {
	var wg sync.WaitGroup
	var checksum atomic.Int64
	var failed atomic.Bool
	wg.Add(count)
	for i := 0; i < count; i++ {
		id := base + i
		go func() {
			defer wg.Done()
			fast := (id % 2) == 0
			c, err := net.Dial("tcp4", addr)
			if err != nil {
				failed.Store(true)
				return
			}
			defer c.Close()
			if tc, ok := c.(*net.TCPConn); ok {
				_ = tc.SetNoDelay(true)
			}
			tag := []byte("0")
			if fast {
				tag = []byte("1")
			}
			if _, err := c.Write(tag); err != nil {
				failed.Store(true)
				return
			}
			_ = c.SetReadDeadline(time.Now().Add(60 * time.Millisecond))
			var buf [4]byte
			n, err := c.Read(buf[:])
			if fast && err == nil && n == 2 && buf[0] == 'O' && buf[1] == 'K' {
				okCnt.Add(1)
				checksum.Add(int64(id) + 1)
				return
			}
			if !fast && err != nil {
				if ne, ok := err.(net.Error); ok && ne.Timeout() {
					cancCnt.Add(1)
					checksum.Add(int64(id)*3 + 7)
					return
				}
			}
			failed.Store(true)
		}()
	}
	wg.Wait()
	if failed.Load() {
		return -1, fmt.Errorf("wave failed")
	}
	return checksum.Load(), nil
}

func main() {
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		os.Exit(1)
	}
	addr := ln.Addr().String()

	var closedCnt, okCnt, cancCnt atomic.Int64
	var srvWG sync.WaitGroup
	var acceptWG sync.WaitGroup
	acceptWG.Add(1)
	go func() {
		defer acceptWG.Done()
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			srvWG.Add(1)
			go func(conn net.Conn) {
				defer srvWG.Done()
				defer func() {
					_ = conn.Close()
					closedCnt.Add(1)
				}()
				var req [4]byte
				n, err := conn.Read(req[:])
				if err == nil && n > 0 {
					if req[0] == '1' {
						_, _ = conn.Write([]byte("OK"))
					} else {
						var drain [4]byte
						_, _ = conn.Read(drain[:])
					}
				}
			}(c)
		}
	}()

	if _, err := runWave(addr, 0, 2, &okCnt, &cancCnt); err != nil {
		os.Exit(10)
	}
	for closedCnt.Load() < 2 {
		time.Sleep(time.Millisecond)
	}
	fdBefore := countOpenFDs()
	okCnt.Store(0)
	cancCnt.Store(0)
	closedCnt.Store(0)

	t0 := time.Now()
	c1, err1 := runWave(addr, 0, 250, &okCnt, &cancCnt)
	c2, err2 := runWave(addr, 250, 250, &okCnt, &cancCnt)
	c3, err3 := runWave(addr, 500, 250, &okCnt, &cancCnt)
	c4, err4 := runWave(addr, 750, 250, &okCnt, &cancCnt)
	tQ0 := time.Now()
	_ = ln.Close()
	acceptWG.Wait()
	srvWG.Wait()
	t1 := time.Now()
	if err1 != nil || err2 != nil || err3 != nil || err4 != nil {
		os.Exit(11)
	}
	fdAfter := countOpenFDs()
	fdDelta := fdAfter - (fdBefore - 1)
	if okCnt.Load() != 500 || cancCnt.Load() != 500 || closedCnt.Load() != 1000 {
		os.Exit(12)
	}
	if fdBefore < 0 || fdDelta != 0 {
		os.Exit(13)
	}
	fmt.Printf("OK ok=%d cancelled=%d checksum=%d total_ns=%d quiesce_ns=%d fd_delta=%d\n",
		okCnt.Load(), cancCnt.Load(), c1+c2+c3+c4, t1.Sub(t0).Nanoseconds(), t1.Sub(tQ0).Nanoseconds(), fdDelta)
}
