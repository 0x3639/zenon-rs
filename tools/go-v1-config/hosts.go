package main

import (
	"net"
	"os"
)

type addressCase struct {
	Address string `json:"address"`
	Host    string `json:"host,omitempty"`
	Port    string `json:"port,omitempty"`
	Error   string `json:"error,omitempty"`
}

type listenCase struct {
	Host string `json:"host"`
	// What go-zenon-v1 makes of it for all of its listeners, here with port 0.
	Joined string `json:"joined"`
	// The address of the listener. "::" also takes connections over IPv4.
	Bound string `json:"bound,omitempty"`
	Error string `json:"error,omitempty"`
}

// hosts writes how net.SplitHostPort reads addresses, and where a node with these hosts in its
// settings listens. The name localhost has to have an IPv4 and an IPv6 address.
func hosts() any {
	var addresses []addressCase
	for _, address := range []string{
		"", ":", ":1", "a", "a:", "a:1", "a:b", "a:1:2", "::1", "::1:2", "[", "]", "[]", "[]:", "[]:1", "[a", "[a:1",
		"[a]", "[a]:", "[a]:1", "[a]1", "[a]b:1", "[a]:1:2", "[::1]:2", "[::1]2", "[::1", "[[a]:1", "[[a]]:1", "[a]]:1",
		"[a]:1]", "[a]:[1", "a[:1", "a]:1", "a:[1", "a:]1", "]:1", "a[b]:1", "[a][b]:1", "[é]:1", "[fe80::1%25lo0]:1",
	} {
		host, port, err := net.SplitHostPort(address)
		c := addressCase{Address: address, Host: host, Port: port}
		if err != nil {
			c.Error = err.Error()
		}
		addresses = append(addresses, c)
	}

	var listeners []listenCase
	for _, host := range []string{
		"", "0.0.0.0", "::", "0:0::0", "::ffff:0.0.0.0", "127.0.0.1", "::1", "::ffff:127.0.0.1", "localhost",
		"[]", "[0.0.0.0]", "[127.0.0.1]", "[localhost]", "[::]", "[::1]", "[[]]", "[[::]]", "[[127.0.0.1]]", "[", "]",
		"[::", "::]", "[0.0.0.0", "0.0.0.0]", "[127.0.0.1]:1", "127[.0.0.1", "127].0.0.1",
	} {
		c := listenCase{Host: host, Joined: net.JoinHostPort(host, "0")}
		if ln, err := net.Listen("tcp", c.Joined); err != nil {
			c.Error = err.Error()
		} else {
			c.Bound = ln.Addr().(*net.TCPAddr).IP.String()
			_ = ln.Close()
		}
		listeners = append(listeners, c)
	}
	return map[string]any{"commit": os.Getenv("GO_ZENON_V1_COMMIT"), "addresses": addresses, "listeners": listeners}
}
