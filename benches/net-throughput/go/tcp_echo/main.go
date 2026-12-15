package main

import (
	"fmt"
	"net"
	"os"
)

func handleEcho(conn net.Conn) {
	defer conn.Close()
	if tc, ok := conn.(*net.TCPConn); ok {
		_ = tc.SetNoDelay(true)
	}
	buf := make([]byte, 4096)
	for {
		n, err := conn.Read(buf)
		if n > 0 {
			written := 0
			for written < n {
				w, werr := conn.Write(buf[written:n])
				if werr != nil {
					return
				}
				written += w
			}
		}
		if err != nil {
			return
		}
	}
}

func main() {
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	defer ln.Close()
	port := ln.Addr().(*net.TCPAddr).Port
	fmt.Printf("READY %d\n", port)
	for {
		c, err := ln.Accept()
		if err != nil {
			return
		}
		go handleEcho(c)
	}
}
