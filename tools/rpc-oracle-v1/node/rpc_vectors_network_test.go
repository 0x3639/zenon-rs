package node

import (
	"bytes"
	"context"
	"encoding/json"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/rpc"
)

type vecPeerIP struct {
	Addr string `json:"addr"`
	IP   string `json:"ip"`
}

// TestWriteRPCNetworkInfoVectors records what a node says about its network: the reply of a node
// without a P2P server, and the "ip" it reports for a peer.
func TestWriteRPCNetworkInfoVectors(t *testing.T) {
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	var out struct {
		Source     string `json:"source"`
		Request    string `json:"request"`
		WithoutP2P string `json:"without_p2p"`
		// RemoteAddrs are the texts a peer's address may have, TCPAddrs the socket addresses of
		// connections.
		RemoteAddrs []vecPeerIP `json:"remote_addrs"`
		TCPAddrs    []vecPeerIP `json:"tcp_addrs"`
	}
	out.Source = os.Getenv("RPC_VECTORS_SOURCE")
	out.Request = `{"jsonrpc":"2.0","id":1,"method":"stats.networkInfo","params":[]}`
	backend := rpc.Backend{Network: &nodeNetworkProvider{node: &Node{}}}
	reply, ok := rpc.NewServer(rpc.DefaultConfig(), backend).Dispatcher().
		HandlePayload(context.Background(), []byte(out.Request))
	if !ok {
		t.Fatal("no reply")
	}
	out.WithoutP2P = string(reply)

	for _, addr := range []string{
		"", "203.0.113.5:35995", "203.0.113.5", "203.0.113.5:", ":35995", "[::1]:35995", "[::1]", "::1",
		"[fe80::1%en0]:35995", "seed.example.org:35995", "seed.example.org", "a:b:c", "[a]b:1", "a]:1",
		"/ip4/203.0.113.5/tcp/35995/p2p/12D3KooWExample", "/ip6/::1/tcp/35995",
		"/ip6zone/en0/ip6/fe80::1/tcp/35995", "/dns/a.example.org/tcp/1", "/dns4/b.example.org/tcp/1",
		"/dns6/c.example.org/tcp/1", "/dnsaddr/d.example.org", "/tcp/35995/ip4/203.0.113.5",
		"/tcp/ip4", "/ip4", "/ip4/", "/ip4//tcp", "/unix/run/p2p.sock", "/unix/run/p2p:1", "/",
		"ip4/203.0.113.5/tcp/35995", "x/ip4/203.0.113.5:1",
	} {
		out.RemoteAddrs = append(out.RemoteAddrs, vecPeerIP{addr, extractPeerIP(addr)})
	}
	for _, addr := range []string{
		"203.0.113.5:35995", "[::ffff:203.0.113.5]:35995", "[2001:db8:0:0:1:0:0:1]:35995",
		"[::203.0.113.5]:35995", "[::]:0", "[2001:DB8::A]:1",
	} {
		remote := net.TCPAddrFromAddrPort(netip.MustParseAddrPort(addr)).String()
		out.TCPAddrs = append(out.TCPAddrs, vecPeerIP{addr, extractPeerIP(remote)})
	}

	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	if err := enc.Encode(out); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "rpc_v1_network_info.json"), buf.Bytes(), 0o644); err != nil {
		t.Fatal(err)
	}
}
