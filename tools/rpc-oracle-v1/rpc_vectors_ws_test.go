package rpc_test

import (
	"bufio"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"syscall"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
)

// vecWSFrame is one frame. What the client sends is masked with vecWSMask; its payload is Text or
// Hex, then Fill repeated FillCount times and Tail. Raw stands for bytes written as they are. What
// the server sends has a payload in Text, or in Hex if it is not UTF-8, or only its Len and Sha256.
type vecWSFrame struct {
	Op        byte   `json:"op,omitempty"`
	Text      string `json:"text,omitempty"`
	Hex       string `json:"hex,omitempty"`
	Fill      string `json:"fill,omitempty"`
	FillCount int    `json:"fill_count,omitempty"`
	Tail      string `json:"tail,omitempty"`
	// More leaves FIN out: the message goes on in the next frame.
	More   bool   `json:"more,omitempty"`
	Raw    string `json:"raw,omitempty"`
	Len    int    `json:"len,omitempty"`
	Sha256 string `json:"sha256,omitempty"`
}

// vecWSStep is what happens on connection Conn: the client sends frames, or the node commits its
// next momentum, or stops, and then these frames come back. Subscription ids are random, so they
// are written <sub1>, <sub2> and so on, in both directions.
type vecWSStep struct {
	Conn int          `json:"conn,omitempty"`
	Send []vecWSFrame `json:"send,omitempty"`
	// Started more calls of test.block run now, and Released of all that run end.
	Started  int `json:"started,omitempty"`
	Released int `json:"released,omitempty"`

	Commit  bool         `json:"commit,omitempty"`
	Stop    bool         `json:"stop,omitempty"`
	Receive []vecWSFrame `json:"receive,omitempty"`
	// Closed says that the server has then closed the connection.
	Closed bool `json:"closed,omitempty"`
}

// vecWSCase is a request for an upgrade, the bytes of the answer up to its end, or to the end of
// its head if the server upgrades, and what follows. Early is written together with the request.
// <hostname> in Request is the name of the machine. RequestHex replaces a request that is not text.
// Conns is the number of connections if not 1.
type vecWSCase struct {
	Name       string       `json:"name"`
	Request    string       `json:"request,omitempty"`
	RequestHex string       `json:"request_hex,omitempty"`
	Early      []vecWSFrame `json:"early,omitempty"`
	Response   string       `json:"response"`
	Conns      int          `json:"conns,omitempty"`
	Steps      []vecWSStep  `json:"steps,omitempty"`
}

// add takes the case into the vectors.
func (s *vecWSServer) add(c *vecWSCase) {
	if !utf8.ValidString(c.Request) {
		c.RequestHex, c.Request = vecHex([]byte(c.Request)), ""
	}
	s.Cases = append(s.Cases, c)
}

type vecWSServer struct {
	Origins []string `json:"origins"`
	// MaxPerConn and MaxGlobal bound the subscriptions, by default 64 and 4096.
	MaxPerConn int `json:"max_per_conn,omitempty"`
	MaxGlobal  int `json:"max_global,omitempty"`
	// MaxCalls bounds the calls that run at once on all connections together, by default 256. If
	// it is given, there is also a method test.block, whose calls run until they are let go.
	MaxCalls int `json:"max_calls,omitempty"`
	// Chain is committed up to and with momentum Committed before the first connection.
	Chain     *vecScenario `json:"chain"`
	Committed int          `json:"committed"`
	Cases     []*vecWSCase `json:"cases"`
}

// vecWSOriginRules has the numbers of the origins that a server with these WSOrigins admits.
type vecWSOriginRules struct {
	Rules   []string `json:"rules"`
	Allowed []int    `json:"allowed"`
}

// vecWSDial is a connection whose client sends nothing and stays, after those of the connections
// Leave have gone. Answer is what the server says to it before it ends the connection, unless it
// leaves it Open.
type vecWSDial struct {
	Leave  []int  `json:"leave,omitempty"`
	Answer string `json:"answer"`
	Open   bool   `json:"open"`
}

// vecWSPerIP is what the connections of one IP get, one after the other.
type vecWSPerIP struct {
	MaxConnections int          `json:"max_connections"`
	MaxPerIP       int          `json:"max_per_ip"`
	Dials          []*vecWSDial `json:"dials"`
}

type vecWSFile struct {
	Source      string                  `json:"source"`
	Servers     map[string]*vecWSServer `json:"servers"`
	PerIP       []*vecWSPerIP           `json:"per_ip"`
	Origins     []string                `json:"origins"`
	OriginRules []vecWSOriginRules      `json:"origin_rules"`
}

var (
	vecWSMask  = [4]byte{1, 2, 3, 4}
	vecWSSubID = regexp.MustCompile(`"(?:result|subscription)":"(0x[0-9a-f]{1,32})"`)
)

const (
	vecUpgradeHead = "GET / HTTP/1.1\r\nHost: localhost\r\n"
	vecUpgradeWS   = "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n"
	vecUpgrade     = vecUpgradeHead + vecUpgradeWS + "\r\n"
	vecWSEnd       = `{"jsonrpc":"2.0","id":"end","method":"a.b"}`
)

func text(s string) vecWSFrame { return vecWSFrame{Op: 1, Text: s} }

func vecModulesCall(id int) string {
	return fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":"rpc.modules"}`, id)
}

func rawFrame(b ...byte) vecWSFrame { return vecWSFrame{Raw: vecHex(b)} }

func (f vecWSFrame) more() vecWSFrame { f.More = true; return f }

func (f vecWSFrame) payload(t *testing.T) []byte {
	b, err := hex.DecodeString(f.Hex)
	vecOK(t, err)
	b = append(b, f.Text...)
	b = append(b, strings.Repeat(f.Fill, f.FillCount)...)
	return append(b, f.Tail...)
}

func vecWSHeader(first byte, n int) []byte {
	switch {
	case n < 126:
		return []byte{first, byte(n)}
	case n <= 0xffff:
		return binary.BigEndian.AppendUint16([]byte{first, 126}, uint16(n))
	default:
		return binary.BigEndian.AppendUint64([]byte{first, 127}, uint64(n))
	}
}

func (f vecWSFrame) encode(t *testing.T) []byte {
	if f.Raw != "" {
		b, err := hex.DecodeString(f.Raw)
		vecOK(t, err)
		return b
	}
	payload := f.payload(t)
	first := f.Op
	if !f.More {
		first |= 0x80
	}
	out := vecWSHeader(first, len(payload))
	out[1] |= 0x80
	out = append(out, vecWSMask[:]...)
	for i, b := range payload {
		out = append(out, b^vecWSMask[i&3])
	}
	return out
}

type vecWSConn struct {
	net.Conn
	in *bufio.Reader
}

type vecWS struct {
	t     *testing.T
	e     *vecEnv
	srv   *rpc.Server
	out   *vecWSServer
	c     *vecWSCase
	conns []*vecWSConn
	subs  []string
	// What the calls of test.block say when they begin, and wait for to end.
	started, release chan struct{}
}

func vecGone(err error) bool { return errors.Is(err, io.EOF) || errors.Is(err, syscall.ECONNRESET) }

func (w *vecWS) dial(request string, early []vecWSFrame) (*vecWSConn, string) {
	w.t.Helper()
	conn, err := net.Dial("tcp", w.srv.WSServer().Addr())
	vecOK(w.t, err)
	vecOK(w.t, conn.SetDeadline(time.Now().Add(20*time.Second)))
	host, err := os.Hostname()
	vecOK(w.t, err)
	raw := []byte(strings.ReplaceAll(request, "<hostname>", host))
	for _, f := range early {
		raw = append(raw, f.encode(w.t)...)
	}
	_, err = conn.Write(raw)
	vecOK(w.t, err)
	c := &vecWSConn{Conn: conn, in: bufio.NewReader(conn)}
	var head []byte
	for !bytes.HasSuffix(head, []byte("\r\n\r\n")) {
		line, err := c.in.ReadBytes('\n')
		head = append(head, line...)
		if err != nil {
			break
		}
	}
	if !bytes.HasPrefix(head, []byte("HTTP/1.1 101 ")) {
		body, err := io.ReadAll(c.in)
		if err != nil && !vecGone(err) {
			w.t.Fatalf("%s: the server keeps the connection: %v", w.c.Name, err)
		}
		head = append(head, body...)
		_ = conn.Close()
		c = nil
	}
	return c, string(vecDate.ReplaceAll(head, []byte("Date: <date>\r")))
}

// refuse records an answer that does not upgrade the connection.
func (w *vecWS) refuse(name, request string) {
	w.t.Helper()
	w.c = &vecWSCase{Name: name, Request: request}
	w.out.add(w.c)
	conn, response := w.dial(request, nil)
	if conn != nil {
		w.t.Fatalf("%s: upgraded", name)
	}
	w.c.Response = response
}

// talk records a conversation, which it ends by closing the connections that are still open.
func (w *vecWS) talk(c vecWSCase, steps func()) {
	w.t.Helper()
	if c.Request == "" {
		c.Request = vecUpgrade
	}
	request := c.Request
	w.c, w.conns, w.subs = &c, nil, nil
	w.out.add(w.c)
	for range max(c.Conns, 1) {
		conn, response := w.dial(request, c.Early)
		if conn == nil {
			w.t.Fatalf("%s: not upgraded: %s", c.Name, response)
		}
		defer conn.Close()
		w.conns, c.Response = append(w.conns, conn), response
	}
	if steps != nil {
		steps()
	}
	for i, conn := range w.conns {
		if conn == nil {
			continue
		}
		w.on(i, 1, text(vecWSEnd))
		last := c.Steps[len(c.Steps)-1].Receive
		if !strings.Contains(last[0].Text, `"id":"end"`) {
			w.t.Fatalf("%s: a frame nobody waited for: %+v", c.Name, last)
		}
		w.lastOn(i, vecWSFrame{Op: 8, Hex: "03e8"})
	}
}

func (w *vecWS) receive(conn *vecWSConn) (vecWSFrame, error) {
	w.t.Helper()
	head := make([]byte, 2, 10)
	if _, err := io.ReadFull(conn.in, head); err != nil {
		return vecWSFrame{}, err
	}
	n, more := uint64(head[1]), 0
	if n == 126 {
		more = 2
	} else if n == 127 {
		more = 8
	}
	ext := head[2 : 2+more]
	_, err := io.ReadFull(conn.in, ext)
	vecOK(w.t, err)
	if more == 2 {
		n = uint64(binary.BigEndian.Uint16(ext))
	} else if more == 8 {
		n = binary.BigEndian.Uint64(ext)
	}
	payload := make([]byte, n)
	_, err = io.ReadFull(conn.in, payload)
	vecOK(w.t, err)
	f := vecWSFrame{Op: head[0] & 0x0f}
	if !bytes.Equal(head[:2+more], vecWSHeader(0x80|f.Op, len(payload))) {
		w.t.Fatalf("%s: frame head %x", w.c.Name, head[:2+more])
	}
	for _, m := range vecWSSubID.FindAllSubmatch(payload, -1) {
		if id := string(m[1]); w.placeholder(id) == "" {
			w.subs = append(w.subs, id)
		}
	}
	for _, id := range w.subs {
		payload = bytes.ReplaceAll(payload, []byte(`"`+id+`"`), []byte(`"`+w.placeholder(id)+`"`))
	}
	switch {
	case len(payload) > 4096:
		sum := sha256.Sum256(payload)
		f.Len, f.Sha256 = len(payload), vecHex(sum[:])
	case f.Op == 1 && utf8.Valid(payload):
		f.Text = string(payload)
	default:
		f.Hex = vecHex(payload)
	}
	return f, nil
}

func (w *vecWS) placeholder(id string) string {
	for i, known := range w.subs {
		if known == id {
			return fmt.Sprintf("<sub%d>", i+1)
		}
	}
	return ""
}

func (w *vecWS) send(s *vecWSStep, frames []vecWSFrame) {
	var raw []byte
	for _, f := range frames {
		s.Send = append(s.Send, f)
		for i, id := range w.subs {
			f.Text = strings.ReplaceAll(f.Text, fmt.Sprintf("<sub%d>", i+1), id)
		}
		raw = append(raw, f.encode(w.t)...)
	}
	_, err := w.conns[s.Conn].Write(raw)
	vecOK(w.t, err)
}

// on sends frames on a connection and records the next want frames that come back.
func (w *vecWS) on(conn, want int, frames ...vecWSFrame) {
	w.t.Helper()
	s := vecWSStep{Conn: conn}
	w.send(&s, frames)
	w.wait(s, want)
}

func (w *vecWS) wait(s vecWSStep, want int) {
	w.t.Helper()
	for range want {
		f, err := w.receive(w.conns[s.Conn])
		if err != nil {
			w.t.Fatalf("%s: step %d: %v", w.c.Name, len(w.c.Steps), err)
		}
		s.Receive = append(s.Receive, f)
	}
	w.c.Steps = append(w.c.Steps, s)
}

func (w *vecWS) step(want int, frames ...vecWSFrame) { w.t.Helper(); w.on(0, want, frames...) }

// block sends calls of test.block, which are notifications if they have no id, and waits until they run.
func (w *vecWS) block(conn int, ids ...string) {
	w.t.Helper()
	s := vecWSStep{Conn: conn, Started: len(ids)}
	var frames []vecWSFrame
	for _, id := range ids {
		if id != "" {
			id = `"id":` + id + `,`
		}
		frames = append(frames, text(`{"jsonrpc":"2.0",`+id+`"method":"test.block"}`))
	}
	w.send(&s, frames)
	for range ids {
		select {
		case <-w.started:
		case <-time.After(20 * time.Second):
			w.t.Fatalf("%s: a call does not start", w.c.Name)
		}
	}
	w.wait(s, 0)
}

// letGo ends n calls of test.block and records the next want frames on a connection.
func (w *vecWS) letGo(conn, n, want int) {
	w.t.Helper()
	for range n {
		w.release <- struct{}{}
	}
	w.wait(vecWSStep{Conn: conn, Released: n}, want)
}

func (w *vecWS) call(conn int, method, params string) {
	w.t.Helper()
	id := len(w.c.Steps) + 1
	w.on(conn, 1, text(fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":"%s","params":%s}`, id, method, params)))
}

func (w *vecWS) subscribe(conn int, params string) {
	w.t.Helper()
	w.call(conn, "ledger.subscribe", params)
}

// lastOn sends frames after which the server closes the connection.
func (w *vecWS) lastOn(conn int, frames ...vecWSFrame) {
	w.t.Helper()
	s := vecWSStep{Conn: conn}
	w.send(&s, frames)
	w.untilClosed(s)
}

func (w *vecWS) untilClosed(s vecWSStep) {
	w.t.Helper()
	for {
		f, err := w.receive(w.conns[s.Conn])
		if err != nil {
			if !vecGone(err) {
				w.t.Fatalf("%s: the server keeps the connection: %v", w.c.Name, err)
			}
			break
		}
		s.Receive = append(s.Receive, f)
	}
	s.Closed = true
	w.conns[s.Conn] = nil
	w.c.Steps = append(w.c.Steps, s)
}

// closes records a conversation of one step, after which the server closes the connection.
func (w *vecWS) closes(name string, frames ...vecWSFrame) {
	w.t.Helper()
	w.talk(vecWSCase{Name: name}, func() { w.lastOn(0, frames...) })
}

// says records a conversation of one step with want frames in return.
func (w *vecWS) says(name string, want int, frames ...vecWSFrame) {
	w.t.Helper()
	w.talk(vecWSCase{Name: name}, func() { w.step(want, frames...) })
}

// commit commits a momentum and records the notifications each connection then gets.
func (w *vecWS) commit(want []int, blocks ...*nom.AccountBlock) *nom.Momentum {
	w.t.Helper()
	m := w.e.commit(10, blocks...)
	for conn, n := range want {
		w.wait(vecWSStep{Conn: conn, Commit: conn == 0}, n)
	}
	return m
}

// vecUnsayable is a result whose encoding panics, which is a panic outside of any handler.
type vecUnsayable struct{}

func (vecUnsayable) MarshalJSON() ([]byte, error) { panic("encoding") }

func vecWSServe(t *testing.T, e *vecEnv, out *vecWSServer, cases func(*vecWS)) *vecWSServer {
	t.Helper()
	if e == nil {
		e = newVecEnv(t, nil, storage.NewPatch())
		defer e.close()
	}
	e.out.Cases = []vecCase{}
	out.Chain, out.Committed = e.out, len(e.out.Momentums)
	cfg := rpc.DefaultConfig()
	cfg.EnableHTTP = false
	cfg.WSPort = 0
	cfg.WSOrigins = out.Origins
	cfg.MaxSubscriptionsPerConn = out.MaxPerConn
	cfg.MaxSubscriptions = out.MaxGlobal
	cfg.MaxConcurrentWSRequests = out.MaxCalls
	srv := rpc.NewServer(cfg, e.backend)
	w := &vecWS{t: t, e: e, srv: srv, out: out, started: make(chan struct{}), release: make(chan struct{})}
	if out.MaxCalls > 0 {
		srv.Dispatcher().RegisterModule("test")
		srv.Dispatcher().RegisterMethod("test.block", func(ctx context.Context, _ json.RawMessage) (any, error) {
			w.started <- struct{}{}
			select {
			case <-w.release:
				return "done", nil
			case <-ctx.Done():
				return nil, ctx.Err()
			}
		})
		srv.Dispatcher().RegisterMethod("test.panic", func(context.Context, json.RawMessage) (any, error) { panic("handler") })
		srv.Dispatcher().RegisterMethod("test.unsayable", func(context.Context, json.RawMessage) (any, error) { return vecUnsayable{}, nil })
	}
	vecOK(t, srv.Start(context.Background()))
	defer func() { vecOK(t, srv.Stop()) }()
	cases(w)
	return out
}

func TestWriteRPCWSVectors(t *testing.T) {
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	file := vecWSFile{Source: os.Getenv("RPC_VECTORS_SOURCE"), Servers: map[string]*vecWSServer{
		"upgrade": vecWSServe(t, nil, &vecWSServer{Origins: []string{}}, vecWSUpgrades),
		"listed": vecWSServe(t, nil, &vecWSServer{Origins: []string{"", "https://App.example/x?y", "bare.example:81"}}, func(w *vecWS) {
			w.origins("https://app.example:8443", "http://bare.example:81/")
			w.refuse("no origin that is listed", vecUpgradeHead+"Origin: http://localhost\r\n"+vecUpgradeWS+"\r\n")
			w.refuse("empty origin", vecUpgradeHead+"Origin:\r\n"+vecUpgradeWS+"\r\n")
		}),
		"open":     vecWSServe(t, nil, &vecWSServer{Origins: []string{"none", "*"}}, func(w *vecWS) { w.origins("https://evil.example", "", "\xff", " x ") }),
		"replaced": vecWSServe(t, nil, &vecWSServer{Origins: []string{"https://a\ufffd.example", "b\ufffd\ufffd.example:81", "https://c\U00010000.example"}}, vecWSReplaced),
		"frames":   vecWSServe(t, nil, &vecWSServer{Origins: []string{}}, vecWSFrames),
		"limits":   vecWSServe(t, nil, &vecWSServer{Origins: []string{}, MaxPerConn: 2, MaxGlobal: 3}, vecWSLimits),
		"events":   vecWSEvents(t),
		"overload": vecWSServe(t, nil, &vecWSServer{Origins: []string{}, MaxCalls: 1}, vecWSOverload),
		"busy":     vecWSServe(t, nil, &vecWSServer{Origins: []string{}, MaxCalls: rpc.DefaultMaxConcurrentWSRequests}, vecWSBusy),
		"panics":   vecWSServe(t, nil, &vecWSServer{Origins: []string{}, MaxCalls: 1}, vecWSPanics),
	}}
	file.PerIP = []*vecWSPerIP{
		// The third has nobody to tell it why: the second is still being told.
		vecWSDials(t, 8, 1, nil, nil, nil, []int{1}, []int{0, 3}, nil),
		// There has to be a slot for the answer and one more.
		vecWSDials(t, 4, 2, nil, nil, nil),
		vecWSDials(t, 5, 2, nil, nil, nil),
	}
	file.Origins, file.OriginRules = vecWSOrigins()
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	vecOK(t, enc.Encode(file))
	vecOK(t, os.WriteFile(filepath.Join(dir, "rpc_v1_ws.json"), buf.Bytes(), 0o644))
	for name, s := range file.Servers {
		t.Logf("rpc_v1_ws.json %s: %d cases", name, len(s.Cases))
	}
}

// vecWSDials makes a connection for each of leave, before which the clients of those connections go.
func vecWSDials(t *testing.T, maxConns, perIP int, leave ...[]int) *vecWSPerIP {
	t.Helper()
	cfg := rpc.DefaultConfig()
	cfg.EnableHTTP, cfg.WSPort = false, 0
	cfg.MaxWSConnections, cfg.MaxWSConnectionsPerIP = maxConns, perIP
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	srv := rpc.NewServer(cfg, e.backend)
	vecOK(t, srv.Start(context.Background()))
	defer func() { vecOK(t, srv.Stop()) }()
	out := &vecWSPerIP{MaxConnections: maxConns, MaxPerIP: perIP}
	var conns []net.Conn
	defer func() {
		for _, c := range conns {
			_ = c.Close()
		}
	}()
	for _, gone := range leave {
		for _, i := range gone {
			vecOK(t, conns[i].Close())
		}
		if gone != nil {
			time.Sleep(200 * time.Millisecond)
		}
		c, err := net.Dial("tcp", srv.WSServer().Addr())
		vecOK(t, err)
		conns = append(conns, c)
		vecOK(t, c.SetReadDeadline(time.Now().Add(500*time.Millisecond)))
		answer, err := io.ReadAll(c)
		open := errors.Is(err, os.ErrDeadlineExceeded)
		if !open && !vecGone(err) {
			vecOK(t, err)
		}
		out.Dials = append(out.Dials, &vecWSDial{Leave: gone, Answer: string(answer), Open: open})
	}
	return out
}

func (w *vecWS) origins(origins ...string) {
	w.t.Helper()
	for _, origin := range origins {
		w.talk(vecWSCase{Name: fmt.Sprintf("origin %q", origin), Request: vecUpgradeHead + "Origin: " + origin + "\r\n" + vecUpgradeWS + "\r\n"}, nil)
	}
}

// vecWSReplaced has origins that are not UTF-8. In a comparison each of their bytes counts as one
// U+FFFD, which the configured ones have.
func vecWSReplaced(w *vecWS) {
	w.origins("https://a\xff.example", "https://a%ff.example", "https://a\ufffd.example", "HTTPS://A\xff.example:8", "b\xe0\xa0.example:81", "B\xff\xfe.example:81/x\xff",
		"https://c\xf0%90%80%80.example", "https://c%f0%90%80%80.example", "https://a\xff.example/\xff?\xe0\xa0#\xff")
	for _, origin := range []string{
		"https://a\xe0\xa0.example", "https://a%e0%a0.example", "https://a\xf0\x90\x80.example", "b\xff.example:81", "b\xf0\x90\x80.example:81", "https://c\xf0%90%80.example",
		"\xc2https://a\xff.example", "https://a\xff.example\xa0", "https://a\xff.example\u00a0", "https://a\xff\x80.example",
	} {
		w.refuse(fmt.Sprintf("origin %q", origin), vecUpgradeHead+"Origin: "+origin+"\r\n"+vecUpgradeWS+"\r\n")
	}
}

func vecWSUpgrades(w *vecWS) {
	key := "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
	with := func(headers string) string { return vecUpgradeHead + headers + "\r\n" }
	// Requests for something else.
	for _, line := range []string{
		"GET / HTTP/1.1", "GET / HTTP/1.0", "HEAD / HTTP/1.1", "POST / HTTP/1.1", "OPTIONS / HTTP/1.1", "OPTIONS * HTTP/1.1",
		"BREW / HTTP/1.1", "CONNECT localhost:80 HTTP/1.1", "GET /ws HTTP/1.1", "POST /ws HTTP/1.1", "HEAD /ws HTTP/1.0", "GET // HTTP/1.1",
		"GET /?a=b HTTP/1.1", "GET http://other.example HTTP/1.1", "GET http://other.example/x HTTP/1.1", "GET /%2f HTTP/1.1", "GET / HTTP/2.0", "GET /% HTTP/1.1",
	} {
		w.refuse(line, line+"\r\nHost: localhost\r\n\r\n")
	}
	w.refuse("HTTP/2 preface", "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
	w.refuse("no host", "GET / HTTP/1.1\r\n"+vecUpgradeWS+"\r\n")
	w.refuse("upgrade on another path", "GET /ws HTTP/1.1\r\nHost: localhost\r\n"+vecUpgradeWS+"\r\n")
	w.refuse("upgrade by POST", "POST / HTTP/1.1\r\nHost: localhost\r\n"+vecUpgradeWS+"\r\n")
	w.refuse("keep-alive asked for", with("Connection: keep-alive\r\n"))
	w.refuse("HTTP/1.0 keep-alive asked for", "GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n")
	w.refuse("body that never comes", "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\n\r\n")
	w.refuse("body", "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\n\r\nhello")
	w.refuse("chunked body that does not end", "POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n")
	w.refuse("body announced", "POST / HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n")
	w.refuse("unknown expectation", vecUpgradeHead+"Expect: tea\r\n"+vecUpgradeWS+"\r\n")

	// Which headers make an upgrade.
	for _, h := range []string{
		"", "Upgrade: websocket\r\n", "Connection: close\r\nUpgrade: websocket\r\n", "Connection: Upgrade\r\n", "Connection: Upgrade\r\nUpgrade: h2c\r\n",
		"Connection: Upgrade\r\nUpgrade: websocket, h2c\r\n", "Connection: Upgrade\r\nUpgrade: h2c\r\nUpgrade: websocket\r\n",
		"Connection: keep-alive\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n", "Connection: Upgrades\r\nUpgrade: websocket\r\n",
	} {
		w.refuse(fmt.Sprintf("headers %q", h), with(h+"Sec-WebSocket-Version: 13\r\n"+key))
	}
	up := "Connection: Upgrade\r\nUpgrade: websocket\r\n"
	for _, h := range []string{"", "Sec-WebSocket-Version: 12\r\n", "Sec-WebSocket-Version: 13, 8\r\n", "Sec-WebSocket-Version: 8\r\nSec-WebSocket-Version: 13\r\n", "Sec-WebSocket-Version: 013\r\n"} {
		w.refuse(fmt.Sprintf("version %q", h), with(up+h+key))
	}
	for _, h := range []string{"", "Sec-WebSocket-Key:\r\n", "Sec-WebSocket-Key: \r\n" + key} {
		w.refuse(fmt.Sprintf("key %q", h), with(up+"Sec-WebSocket-Version: 13\r\n"+h))
	}
	for _, c := range [][2]string{
		{"connection with other tokens", "Connection: keep-alive ,\t uPGRADE\r\nUpgrade: WebSocket\r\nSec-WebSocket-Version: 13\r\n" + key},
		{"letter that folds to s", "Connection: Upgrade\r\nUpgrade: web\u017focKet\r\nSec-WebSocket-Version: 13\r\n" + key},
		{"first of each header", "Connection: Upgrade\r\nConnection: close\r\nUpgrade: websocket\r\nUpgrade: h2c\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Version: 8\r\nSec-WebSocket-Key: x\r\n" + key},
		{"key that is not base64", up + "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: <a key>\r\n"},
		{"extensions and protocols", up + "Sec-WebSocket-Version: 13\r\n" + key + "Sec-WebSocket-Extensions: permessage-deflate\r\nSec-WebSocket-Protocol: a, b\r\n"},
		{"connection to be closed", "Connection: close, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n" + key},
	} {
		w.talk(vecWSCase{Name: c[0], Request: with(c[1])}, nil)
	}
	// White space is that of Unicode, and what is not UTF-8 is none.
	version := "Sec-WebSocket-Version: 13\r\n"
	for _, h := range []string{"\xc2\xa0\xff\xc2\xa0", "\xff", "\xe0\xa0", "\u2003x\u3000", "\x85x\x85", "\xa0", "\xc2 \u00a0", "\u00a0 \xe2\x80", "k\u00e9y"} {
		w.talk(vecWSCase{Name: fmt.Sprintf("key %q", h), Request: with(up + version + "Sec-WebSocket-Key: " + h + "\r\n")}, nil)
	}
	for _, h := range []string{
		"Connection: \xff, Upgrade\r\nUpgrade: websocket\r\n" + version, "Connection: \xe0,\u00a0Upgrade\u3000\r\nUpgrade: \u2028websocket\u0085\r\n" + version,
		up + "Sec-WebSocket-Version: \u00a013\u00a0\r\n",
	} {
		w.talk(vecWSCase{Name: fmt.Sprintf("headers %q", h), Request: with(h + key)}, nil)
	}
	w.refuse("key of white space", with(up+version+"Sec-WebSocket-Key: \u00a0\u3000\r\n"))
	for _, h := range []string{
		"Connection: Upgrade\xff\r\nUpgrade: websocket\r\n" + version, "Connection: \xa0Upgrade\r\nUpgrade: websocket\r\n" + version,
		"Connection: Upgrade\r\nUpgrade: websocket\xff\r\n" + version, "Connection: Upgrade\r\nUpgrade: \x85websocket\r\n" + version,
		up + "Sec-WebSocket-Version: 13\xa0\r\n",
	} {
		w.refuse(fmt.Sprintf("headers %q", h), with(h+key))
	}
	w.talk(vecWSCase{Name: "HTTP/1.0", Request: "GET / HTTP/1.0\r\n" + vecUpgradeWS + "\r\n"}, nil)
	w.talk(vecWSCase{Name: "query", Request: "GET /?a=b HTTP/1.1\r\nHost: other.example\r\n" + vecUpgradeWS + "\r\n"}, nil)
	w.talk(vecWSCase{Name: "absolute target", Request: "GET http://other.example HTTP/1.1\r\nHost: localhost\r\n" + vecUpgradeWS + "\r\n"}, nil)
	w.talk(vecWSCase{Name: "frame right behind the request", Early: []vecWSFrame{text(vecModules)}}, func() { w.wait(vecWSStep{}, 1) })
	// The body of a request that is upgraded is read as frames.
	body := vecWSCase{Name: "body that is a frame", Early: []vecWSFrame{text(vecModules)}}
	body.Request = fmt.Sprintf("%sExpect: 100-continue\r\nContent-Length: %d\r\n%s\r\n", vecUpgradeHead, len(vecModules)+6, vecUpgradeWS)
	w.talk(body, func() { w.wait(vecWSStep{}, 1) })
	w.talk(vecWSCase{Name: "body that is no frame", Request: vecUpgradeHead + "Content-Length: 5\r\n" + vecUpgradeWS + "\r\nhello"}, func() { w.untilClosed(vecWSStep{}) })

	// Origins, and what is looked at first.
	w.origins("http://localhost", "http://localhost:3000", "http://<hostname>", "http://<hostname>:80", "")
	for _, origin := range []string{"https://localhost", "http://127.0.0.1", "http://evil.example", "null", "http://localhost/"} {
		w.refuse(fmt.Sprintf("origin %q", origin), vecUpgradeHead+"Origin: "+origin+"\r\n"+vecUpgradeWS+"\r\n")
	}
	w.refuse("origin before headers", with("Origin: http://evil.example\r\n"))
	w.refuse("method before origin", "PUT / HTTP/1.1\r\nHost: localhost\r\nOrigin: http://evil.example\r\n\r\n")
	w.refuse("path before method", "PUT /x HTTP/1.1\r\nHost: localhost\r\nOrigin: http://evil.example\r\n\r\n")
	w.refuse("first origin counts", with("Origin: http://evil.example\r\nOrigin: http://localhost\r\n"+vecUpgradeWS))
}

func vecWSFrames(w *vecWS) {
	call := func(id string) string { return `{"jsonrpc":"2.0","id":` + id + `,"method":"a.b"}` }
	w.says("call", 1, text(vecModules))
	w.says("call in a binary frame", 1, vecWSFrame{Op: 2, Text: vecModules})
	w.says("call and what follows it", 1, text(vecModules+` xxx`))
	w.says("blanks around a call", 1, text(" \t\r\n"+vecModules+"\r\n"))
	w.says("id that is not UTF-8", 1, vecWSFrame{Op: 1, Hex: vecHex([]byte("{\"id\":\"\xff\xc3(\",\"method\":\"a.b\"}"))})
	w.says("method that is not UTF-8", 1, vecWSFrame{Op: 1, Hex: vecHex([]byte("{\"id\":1,\"method\":\"\xff.b\"}"))})
	for _, n := range []int{125, 126, 127, 65535, 65536} {
		sized := vecSized(n)
		at := strings.Index(sized, "iii") + 1
		end := strings.LastIndex(sized, `","method"`)
		w.says(fmt.Sprintf("answer of %d bytes", n), 1, vecWSFrame{Op: 1, Text: sized[:at], Fill: "i", FillCount: end - at, Tail: sized[end:]})
	}
	for _, payload := range []string{`1`, `"x"`, `null`, `01`, `true`, `[]`, `[1]`, `{}`, `[{}]`, `{"id":1}`, `{"id":[],"method":"a.b"}`, `[` + call("1") + `,` + vecNotify + `,2,` + call("2") + `]`} {
		w.says("payload "+payload, 1, text(payload))
	}
	w.says("too many calls", 1, vecWSFrame{Op: 1, Text: "[1", Fill: ",1", FillCount: 1000, Tail: "]"})
	w.says("nested too deep", 1, vecWSFrame{Op: 1, Text: `{"id":1,"method":"a.b","params":`, Fill: "[", FillCount: 90, Tail: strings.Repeat("]", 90) + "}"})
	for _, payload := range []string{vecNotify, `[` + vecNotify + `,` + vecNotify + `]`, `{"id":1,"result":5}`, `{"method":"a.b"}`, `[{"id":1,"result":5}]`} {
		w.says("no answer to "+payload, 0, text(payload))
	}
	w.talk(vecWSCase{Name: "one call after the other"}, func() {
		for i := range 5 {
			w.step(1, text(call(fmt.Sprint(i))))
		}
	})

	for _, payload := range []string{"", " ", "\t\r\n ", "{", "[", `{"a":`, `{"a":1`, `[1,`, `"abc`, `"\`, `"\u12`, `tru`, `n`, `-`, `1.`, `1e`, `1e+`, `{"a"`, `{"a":1,`, `[[[]`} {
		w.closes(fmt.Sprintf("cut off %q", payload), text(payload))
	}
	for _, payload := range []string{"xxx", vecModules[:len(vecModules)-1] + ",}", "\ufeff" + vecModules, "[1,]", "]", "}", "{1}", `{"a" 1}`, `{"a":1 "b"}`, `[1 2]`, "trux", "nul ", "-x", "1.x",
		"\"\n\"", `"\x"`, `"\u12g"`, "'a'", "\x00", "+1", ".5", "é"} {
		w.closes(fmt.Sprintf("no JSON %q", payload), text(payload))
	}
	w.closes("no JSON and no UTF-8", vecWSFrame{Op: 1, Hex: "ff"})
	w.closes("nested beyond the parser", vecWSFrame{Op: 1, Fill: "[", FillCount: 10_001, Tail: strings.Repeat("]", 10_001)})
	w.closes("nested beyond the parser and cut off", vecWSFrame{Op: 1, Fill: "[", FillCount: 10_001})

	// Fragments and control frames.
	third := len(vecModules) / 3
	one, two, three := vecModules[:third], vecModules[third:2*third], vecModules[2*third:]
	w.says("fragments", 1, text(one).more(), vecWSFrame{Text: two, More: true}, vecWSFrame{Text: three})
	w.says("empty fragments", 1, text("").more(), vecWSFrame{Text: vecModules, More: true}, vecWSFrame{})
	w.says("binary fragments", 1, vecWSFrame{Op: 2, Text: one, More: true}, vecWSFrame{Text: two + three})
	w.says("ping between fragments", 2, text(one).more(), vecWSFrame{Op: 9, Text: "now"}, vecWSFrame{Op: 10}, vecWSFrame{Text: two + three})
	w.says("ping", 1, vecWSFrame{Op: 9, Text: "hello"})
	w.says("empty ping", 1, vecWSFrame{Op: 9})
	w.says("long ping", 1, vecWSFrame{Op: 9, Fill: "p", FillCount: 125})
	w.says("pongs", 0, vecWSFrame{Op: 10}, vecWSFrame{Op: 10, Text: "x"})
	w.says("unknown control frames", 0, vecWSFrame{Op: 11}, vecWSFrame{Op: 12, Text: "x"}, vecWSFrame{Op: 13}, vecWSFrame{Op: 14}, vecWSFrame{Op: 15})
	w.says("length with 2 bytes for less", 1, rawFrame(append([]byte{0x89, 0xfe, 0, 1, 0, 0, 0, 0}, 'x')...))
	w.says("length with 8 bytes for less", 1, rawFrame(append([]byte{0x89, 0xff, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0}, 'x')...))
	for _, op := range []byte{3, 4, 5, 6, 7} {
		w.closes(fmt.Sprintf("unknown data frame %d", op), vecWSFrame{Op: op, Text: "x"})
	}
	w.closes("goes on without a start", vecWSFrame{Text: "x"})
	w.closes("goes on after the end", text(vecNotify), vecWSFrame{Text: "x"})
	w.closes("text between fragments", text(one).more(), text(vecModules))
	w.closes("binary between fragments", text(one).more(), vecWSFrame{Op: 2, Text: "x", More: true})
	w.closes("not masked", rawFrame(0x81, 1, 'x'))
	w.closes("ping not masked", rawFrame(0x89, 0))
	for _, first := range []byte{0xc1, 0xa1, 0x91, 0xc9, 0x99, 0xf1} {
		w.closes(fmt.Sprintf("reserved bits %#x", first), rawFrame(first, 0x80, 0, 0, 0, 0))
	}
	w.closes("ping in parts", vecWSFrame{Op: 9, More: true})
	w.closes("ping of 126 bytes", vecWSFrame{Op: 9, Fill: "p", FillCount: 126})
	w.closes("length with the high bit", rawFrame(0x81, 0xff, 0x80, 0, 0, 0, 0, 0, 0, 1))
	w.closes("reserved bits before the mask", rawFrame(0xc1, 0))

	// The size of a message.
	const limit = rpc.MaxWSFrameSize
	w.says("largest message", 1, vecWSFrame{Op: 1, Fill: " ", FillCount: limit - len(vecModules), Tail: vecModules})
	w.closes("message too large", rawFrame(0x81, 0xff, 0, 0, 0, 0, 0, 0xf0, 0, 1))
	w.closes("message far too large", rawFrame(0x82, 0xff, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff))
	w.closes("fragments too large", vecWSFrame{Op: 1, Fill: " ", FillCount: limit / 2, More: true}, rawFrame(0x80, 0xff, 0, 0, 0, 0, 0, 0x78, 0, 1))
	w.closes("unknown data frame too large", rawFrame(0x83, 0xff, 0, 0, 0, 0, 0, 0xf0, 0, 1))
	w.says("largest message in fragments", 1, vecWSFrame{Op: 1, Fill: " ", FillCount: limit - len(vecModules), More: true}, vecWSFrame{Text: vecModules})

	// Closing.
	for _, payload := range []string{"", "03", "03e8", "03e9", "03e7", "0000", "03ed", "0bb8", "ffff", "03e8" + vecHex([]byte("bye")), "03e8ff"} {
		w.closes("close "+payload, vecWSFrame{Op: 8, Hex: payload})
	}
	w.closes("close of 126 bytes", vecWSFrame{Op: 8, Fill: "c", FillCount: 126})
	w.closes("close in parts", vecWSFrame{Op: 8, More: true})
	w.closes("close between fragments", text(one).more(), vecWSFrame{Op: 8})

	// Subscriptions, without anything to report.
	addr := makeKey(10).addr.String()
	w.talk(vecWSCase{Name: "arguments of subscribe"}, func() {
		for _, params := range []string{
			`[]`, `null`, `{}`, `[null]`, `[1]`, `["x"]`, `["x","y"]`, `["x","y","z"]`, `["Momentums"]`, `[""]`, `["<&>"]`, `["momentums",null]`, `["momentums",1]`,
			`["momentums","a","b"]`, `["allAccountBlocks","` + addr + `"]`, `["accountBlocksByAddress"]`, `["accountBlocksByAddress",null]`,
			`["accountBlocksByAddress",1]`, `["accountBlocksByAddress","z1"]`, `["accountBlocksByAddress",""]`, `["accountBlocksByAddress","` + addr + `",1]`,
			`["unreceivedAccountBlocksByAddress"]`, `["unreceivedAccountBlocksByAddress",{}]`, `["` + strings.Repeat("s", 200) + `"]`,
			`["momentums"]`, `["allAccountBlocks"]`, `["accountBlocksByAddress","` + addr + `"]`, `["unreceivedAccountBlocksByAddress","` + addr + `"]`, `["momentums"]`,
		} {
			w.subscribe(0, params)
		}
	})
	w.talk(vecWSCase{Name: "long and escaped arguments"}, func() {
		escaped := func(s string) string {
			var out strings.Builder
			for _, c := range []byte(s) {
				fmt.Fprintf(&out, `\u%04x`, c)
			}
			return out.String()
		}
		for _, params := range []string{
			`["` + escaped("momentums") + `"]`, `["` + escaped("momentums"+strings.Repeat("s", 200)) + `"]`, `["momentums` + strings.Repeat(" ", 1000) + `"]`,
			`["` + strings.Repeat("s", 128) + `"]`, `["` + strings.Repeat("s", 129) + `"]`,
			`["a` + strings.Repeat(`\ud83d\ude00`, 300) + `"]`, `["ab` + strings.Repeat("\U0001F600", 300) + `"]`, `["abc` + strings.Repeat(`\u20ac`, 300) + `"]`,
			`["` + strings.Repeat(`\ud83d`, 300) + `"]`, `["` + strings.Repeat(`\n`, 1000) + `"]`, `["a` + strings.Repeat(`\\`, 1000) + `",7,8]`, `["a` + strings.Repeat(`\\`, 1000) + `",7]`,
			`["accountBlocksByAddress","` + escaped(addr) + `"]`, `["accountBlocksByAddress","` + escaped(addr+strings.Repeat("q", 50)) + `"]`,
			`["accountBlocksByAddress","` + escaped(addr+strings.Repeat("q", 51)) + `"]`, `["accountBlocksByAddress","` + strings.Repeat(`\u20ac`, 30) + `"]`,
			`["unreceivedAccountBlocksByAddress","` + strings.Repeat(`\u20ac`, 200) + `"]`, `["unreceivedAccountBlocksByAddress","` + addr + strings.Repeat(" ", 1000) + `"]`,
		} {
			w.subscribe(0, params)
		}
		for _, id := range []string{strings.Repeat("0", 1000), escaped("0x" + strings.Repeat("1", 32)), escaped("0x" + strings.Repeat("1", 200)), "<sub1>" + strings.Repeat(`\u0000`, 200)} {
			w.call(0, "ledger.unsubscribe", `["`+id+`"]`)
			w.call(0, "ledger.unsubscribe", `["`+id+`",1]`)
		}
		for _, method := range []string{escaped("ledger.unsubscribe"), escaped("ledger.unsubscribe" + strings.Repeat("e", 200)), strings.Repeat("e", 1000) + ".unsubscribe", strings.Repeat(`\ud83d\ude00`, 300) + ".subscribe"} {
			w.call(0, method, `["<sub1>"]`)
		}
		w.step(1, text(`{"`+escaped("method")+`":"rpc.modules","`+escaped("id"+strings.Repeat("d", 200))+`":2,"`+escaped("id")+`":3}`))
	})
	w.talk(vecWSCase{Name: "arguments of unsubscribe", Conns: 2}, func() {
		w.subscribe(0, `["momentums"]`)
		for _, params := range []string{`[]`, `null`, `{}`, `[null]`, `[1]`, `["x"]`, `["0x0"]`, `["<sub1>","x"]`, `["<sub1> "]`} {
			w.call(0, "ledger.unsubscribe", params)
		}
		w.call(1, "ledger.unsubscribe", `["<sub1>"]`)
		w.call(0, "ledger.unsubscribe", `["<sub1>"]`)
		w.call(0, "ledger.unsubscribe", `["<sub1>"]`)
	})
	w.talk(vecWSCase{Name: "subscriptions in a batch"}, func() {
		sub := func(id int) string {
			return fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":"ledger.subscribe","params":["momentums"]}`, id)
		}
		w.step(1, text("["+sub(1)+","+sub(2)+`,{"id":3,"method":"ledger.unsubscribe","params":["0x1"]}]`))
		w.step(1, text(`[{"id":4,"method":"ledger.unsubscribe","params":["<sub2>"]},{"id":5,"method":"ledger.unsubscribe","params":["<sub1>"]},{"id":6,"method":"ledger.unsubscribe","params":["<sub1>"]}]`))
	})
	for _, method := range []string{"subscribe", "ledger.subscribed", "ledger.subscription", "ledger.Subscribe", "ledger_subscribe", "embedded.subscribe", "stats.subscribe", "rpc.unsubscribe"} {
		w.says("method "+method, 1, text(`{"jsonrpc":"2.0","id":1,"method":"`+method+`","params":["momentums"]}`))
	}

	w.talk(vecWSCase{Name: "server stops", Conns: 2}, func() {
		w.subscribe(1, `["momentums"]`)
		vecOK(w.t, w.srv.Stop())
		w.untilClosed(vecWSStep{Stop: true})
		w.untilClosed(vecWSStep{Conn: 1})
	})
}

func vecWSLimits(w *vecWS) {
	w.talk(vecWSCase{Name: "limits", Conns: 2}, func() {
		w.subscribe(0, `["momentums"]`)
		w.subscribe(0, `["momentums"]`)
		w.subscribe(0, `["momentums"]`) // per connection
		w.subscribe(0, `["x"]`)
		w.subscribe(1, `["allAccountBlocks"]`)
		w.subscribe(1, `["allAccountBlocks"]`) // global
		w.subscribe(0, `["momentums"]`)        // both
		w.call(0, "ledger.unsubscribe", `["<sub2>"]`)
		w.subscribe(1, `["momentums"]`)
		w.subscribe(0, `["momentums"]`)
		w.call(1, "ledger.unsubscribe", `["<sub3>"]`)
		w.step(1, text(`[{"id":1,"method":"ledger.subscribe","params":["momentums"]},{"id":2,"method":"ledger.subscribe","params":["momentums"]}]`))
	})
}

// vecWSOverload has what is answered while the only call that may run does. Each of these waits
// first, so they all come at once.
func vecWSOverload(w *vecWS) {
	call := func(id, method, params string) string {
		return fmt.Sprintf(`{"jsonrpc":"2.0","id":%s,"method":"%s","params":%s}`, id, method, params)
	}
	refused := [][]string{
		{vecModulesCall(1), vecModulesCall(2)},
		{call(`"a"`, "ledger.getAccountBlockByHash", `[1,2,3]`)},
		{call(`null`, "ledger.getFrontierMomentum", `{}`)},
		{call(`1`, "test.nothing", `[]`)},
		{call(`1`, "ledger.subscribe", `["momentums"]`)},
		{call(`1`, "ledger.subscribe", `["`+strings.Repeat("x", 300)+`"]`)},
		{call(`1`, "ledger.unsubscribe", `[]`)},
		{call(`{}`, "test.block", `[]`)},
		{`{"id":1}`},
		{`1`},
		{`[]`},
		{`[` + strings.Repeat(vecModules+`,`, 1000) + vecModules + `]`},
		{`[` + strings.Join([]string{
			vecModules, `{"method":"rpc.modules"}`, call(`2`, "a.b", `[]`), `{"method":"a.b"}`, `7`, `{"id":3}`, `{"id":4,"result":1}`,
			call(`[]`, "rpc.modules", `[]`), call(`5`, "ledger.subscribe", `["momentums"]`), call(`null`, "ledger.unsubscribe", `["0x1"]`),
		}, `,`) + `]`},
		{`{"method":"rpc.modules"}`, vecModules},
		{`[{"method":"rpc.modules"},{"method":"test.block"}]`, vecModules},
		{`{"id":4,"result":1}`, vecModules},
	}
	silent := 3
	w.talk(vecWSCase{Name: "one call too many", Conns: 1 + len(refused)}, func() {
		w.block(0, `"held"`)
		for i, payloads := range refused {
			var frames []vecWSFrame
			for _, p := range payloads {
				frames = append(frames, text(p))
			}
			w.on(1+i, 0, frames...)
		}
		for i, payloads := range refused {
			n := len(payloads)
			if i >= len(refused)-silent {
				n--
			}
			w.on(1+i, n)
		}
		w.letGo(0, 1, 1)
		w.block(1, `"next"`)
		w.letGo(1, 1, 1)
	})
	w.talk(vecWSCase{Name: "a waiting call gets the place that is given back", Conns: 2}, func() {
		w.block(0, `1`)
		w.on(1, 0, text(vecModulesCall(2)))
		w.letGo(1, 1, 1)
		w.on(0, 1)
	})
	w.talk(vecWSCase{Name: "a client that leaves gives its place back", Conns: 2}, func() {
		w.block(0, `1`)
		w.lastOn(0, vecWSFrame{Op: 8, Hex: "03e8"})
		w.on(1, 1, text(vecModulesCall(2)))
	})
}

// vecWSPanics has calls that panic, one after the other: only one may run, so what a panic keeps is
// missed by the next.
func vecWSPanics(w *vecWS) {
	const panics, unsayable = `"method":"test.panic"}`, `"method":"test.unsayable"}`
	for _, c := range []struct{ name, payload string }{
		{"a handler", `{"id":1,` + panics},
		{"a handler in a batch", `[` + vecModules + `,{"id":2,` + panics + `,{` + panics + `,` + vecModules + `]`},
		{"a result", `{"id":"x",` + unsayable},
		{"a result for id null", `{"id":null,` + unsayable},
		{"a result in a batch", `[` + vecModules + `,{"id":3,` + unsayable + `,{"method":"rpc.modules"},7,{"id":4,"result":1},{"id":5,"method":"a.b"},{"id":"y","method":"rpc.modules"}]`},
		{"a result that nobody asked for in a batch", `[{` + unsayable + `,` + vecModules + `]`},
	} {
		w.says("panic: "+c.name, 2, text(c.payload), text(vecModulesCall(9)))
	}
	w.says("panic: a handler that nobody asked", 1, text(`{`+panics), text(vecModulesCall(9)))
	w.says("panic: a result that nobody asked for", 1, text(`{`+unsayable), text(vecModulesCall(9)))
	w.talk(vecWSCase{Name: "panic: a subscription goes on although nobody is told of it"}, func() {
		w.step(1, text(`[{"id":1,"method":"ledger.subscribe","params":["momentums"]},{"id":2,`+unsayable+`]`))
		w.commit([]int{1})
	})
}

// vecWSBusy has a connection with as many calls as one may have.
func vecWSBusy(w *vecWS) {
	w.talk(vecWSCase{Name: "one call too many on a connection", Conns: 2}, func() {
		w.block(0, make([]string, rpc.MaxWSCallsPerConn)...)
		w.on(0, 1, text(vecModulesCall(1)))
		w.on(0, 1, text(`[`+vecModules+`,{"method":"test.block"}]`))
		w.on(1, 1, text(vecModulesCall(2)))
		w.letGo(0, 1, 0)
		w.on(0, 1, text(vecModulesCall(3)))
		w.letGo(0, rpc.MaxWSCallsPerConn-1, 0)
	})
}

func vecWSEvents(t *testing.T) *vecWSServer {
	alice, bob, carol, prod := makeKey(10), makeKey(11), makeKey(12), makeKey(1)
	gen := vecLedgerGenesis(t, alice, bob, prod)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())
	frontier := func(a types.Address) types.Hash {
		ms, rel := e.mp.GetFrontierMomentumStore()
		defer rel()
		id, err := ms.GetAccountStore(a).Identifier()
		vecOK(t, err)
		return id.Hash
	}
	deposit, err := abi_common.CommonABI().PackMethod("DepositQsr")
	vecOK(t, err)
	withdraw, err := abi_common.CommonABI().PackMethod("WithdrawQsr")
	vecOK(t, err)

	return vecWSServe(t, e, &vecWSServer{Origins: []string{}}, func(w *vecWS) {
		g := gen.Detailed.Momentum
		by := func(stream string, a types.Address) string { return fmt.Sprintf(`["%s","%s"]`, stream, a) }
		const own, unreceived = "accountBlocksByAddress", "unreceivedAccountBlocksByAddress"
		w.talk(vecWSCase{Name: "every stream", Conns: 4}, func() {
			w.subscribe(0, `["momentums"]`)
			w.subscribe(0, `["allAccountBlocks"]`)
			w.subscribe(0, by(own, alice.addr))
			w.subscribe(0, by(unreceived, bob.addr))
			w.subscribe(1, by(unreceived, alice.addr))
			w.subscribe(1, by(own, types.PillarContract))
			w.subscribe(2, by(unreceived, types.PillarContract))
			w.subscribe(2, by(own, carol.addr))
			w.subscribe(3, by(unreceived, types.ZeroAddress))
			w.subscribe(3, by(own, types.ZeroAddress))

			// Two sends of alice, one to bob and one to the pillar contract.
			a2 := e.userBlock(alice, 2, frontier(alice.addr), g, nom.AccountBlock{
				BlockType: nom.BlockTypeUserSend, ToAddress: bob.addr, Amount: u256(1000),
				TokenStandard: types.ZnnTokenStandard, FusedPlasma: 30_000,
			})
			a3 := e.userBlock(alice, 3, a2.Hash, g, nom.AccountBlock{
				BlockType: nom.BlockTypeUserSend, ToAddress: types.PillarContract, Amount: u256(5_000_000_000),
				TokenStandard: types.QsrTokenStandard, Data: deposit, FusedPlasma: 105_000,
			})
			m2 := w.commit([]int{4, 0, 1, 0}, a2, a3)
			// bob receives, the contract receives, alice sends to herself.
			b2 := e.userBlock(bob, 2, frontier(bob.addr), m2, nom.AccountBlock{
				BlockType: nom.BlockTypeUserReceive, FromBlockHash: a2.Hash, FusedPlasma: 21_000,
			})
			dep := e.contractReceive(types.PillarContract, a3.Hash, m2)
			a4 := e.userBlock(alice, 4, a3.Hash, m2, nom.AccountBlock{BlockType: nom.BlockTypeUserSend, ToAddress: alice.addr, FusedPlasma: 21_000})
			m3 := w.commit([]int{3, 2, 0, 0}, b2, dep.Block, a4)
			a5 := e.userBlock(alice, 5, a4.Hash, m3, nom.AccountBlock{
				BlockType: nom.BlockTypeUserSend, ToAddress: types.PillarContract, Data: withdraw, FusedPlasma: 105_000,
				TokenStandard: types.ZnnTokenStandard,
			})
			m4 := w.commit([]int{3, 0, 1, 0}, a5)
			// The contract's receive carries a send of its own to alice.
			w.commit([]int{2, 2, 0, 0}, e.contractReceive(types.PillarContract, a5.Hash, m4).Block)
			w.commit([]int{1, 0, 0, 0})
		})
		w.talk(vecWSCase{Name: "same stream more than once", Conns: 2}, func() {
			w.subscribe(0, `["momentums"]`)
			w.subscribe(1, `["momentums"]`)
			w.commit([]int{1, 1})
			w.call(0, "ledger.unsubscribe", `["<sub1>"]`)
			w.commit([]int{0, 1})
			w.subscribe(0, `["momentums"]`)
			w.commit([]int{1, 1})
		})
		w.talk(vecWSCase{Name: "subscribed by a notification"}, func() {
			w.step(1, text(`[{"jsonrpc":"2.0","method":"ledger.subscribe","params":["momentums"]},`+vecModules+`]`))
			w.commit([]int{1})
			w.call(0, "ledger.unsubscribe", `["<sub1>"]`)
			w.commit([]int{0})
		})
	})
}

func vecWSOrigins() ([]string, []vecWSOriginRules) {
	origins := []string{
		"", " ", "null", "*", "none", "localhost", "LocalHost", "localhost:80", "localhost:", "localhost:+80", "localhost:0", "localhost:65536", "localhost:x", "localhost/", "localhost/a?b#c", "localhost?q",
		"http://localhost", " http://localhost", "http://localhost ", "\thttp://localhost", "HTTP://LOCALHOST", "http://localhost:", "http://localhost:80", "http://localhost:0", "http://localhost:65535", "http://localhost:65536",
		"http://localhost:080", "http://localhost:+80", "http://localhost:x", "http://localhost:80:81", "http://localhost/", "http://localhost/a", "http://localhost?", "http://localhost?a", "http://localhost#", "http://localhost#a",
		"http://localhost/%", "http://localhost#%", "http://localhost/%zz", "http://local%68ost", "http://local host", "http://@localhost", "http://u@localhost", "http://u:p@localhost:80", "https://localhost", "https://localhost:80",
		"ws://localhost", "//localhost", "://localhost", "http:localhost", "http:/localhost", "http:///localhost", "1http://localhost", "h+t.t-p://localhost", "http://", "http://:80", "http://.", "http://localhost.",
		"http://127.0.0.1", "http://127.0.0.1:80", "http://127.1", "http://[::1]", "http://[::1]:80", "http://[::1]:", "http://[::1", "http://::1", "http://[fe80::1%25en0]", "http://[FE80::1%25EN0]", "http://[localhost]", "[::1]", "[::1]:80", "::1",
		"https://app.example", "https://App.Example:443", "https://app.example:8443", "http://app.example", "app.example", "App.Example", "https://app.example.", "https://xapp.example", "https://app.example/x?y=z", "https://app.example@evil.example", "https://evil.example/https://app.example",
		"http://é.example", "http://É.example", "É.example", "é.example", "http://xn--9ca.example", "http://a\x7fb", "http://a\x01b", "file://", "file:///a", "moz-extension://abc", "chrome-extension://AbC/", "https://a,b", "http://a http://b", "http://localhost\\a",
		"https://i.example", "https://\u0130.example", "https://\u0131.example", "https://\u212a.example", "http://localho\u017ft", "localho\u017ft",
		// A capital letter that Unicode 16 added and its lower case.
		"https://\u1c89.example", "https://\u1c8a.example",
	}
	rules := [][]string{
		nil, {""}, {"", ""}, {"*"}, {"", "*"}, {" * "}, {"none"}, {"NONE"}, {"none", "http://localhost"}, {"null"}, {"/"}, {"localhost"}, {"localhost/"}, {"localhost//"}, {"localhost/a"}, {"LocalHost"}, {"localhost:80"}, {"localhost:+80"}, {"localhost:"}, {"localhost:0"},
		{"http://localhost"}, {"HTTP://LocalHost/"}, {"http://localhost/%"}, {"http://localhost#%zz"}, {"http://localhost?%zz"}, {" http://localhost"}, {"http://localhost "}, {"http://localhost:80"}, {"http://localhost:080"}, {"http://localhost:"}, {"http://localhost:65536"}, {"http://u@localhost"},
		{"http://"}, {"http://:80"}, {"://localhost"}, {"//localhost"}, {"https://localhost"}, {"ws://localhost"}, {"h+t.t-p://localhost"}, {"http://localhost."}, {"http://*"}, {"*.example"}, {"https://*.example"}, {"http://local%68ost"},
		{"http://127.0.0.1"}, {"127.0.0.1"}, {"http://[::1]"}, {"http://[::1]:80"}, {"[::1]"}, {"::1"}, {"http://[fe80::1%25en0]"},
		{"https://app.example"}, {"https://App.Example/foo?x=1#y"}, {"app.example"}, {"App.Example"}, {"app.example:443"}, {"https://app.example:443"}, {"evil.example"}, {"é.example"}, {"É.example"}, {"http://É.example"}, {"moz-extension://abc"}, {"chrome-extension://abc"}, {"file://"},
		{"https://app.example", "localhost"}, {"localhost", " * ", "http://[::1]"},
		{"https://i.example"}, {"\u0131.example"}, {"https://\u212a.example"}, {"k.example"}, {"https://\u1c89.example"}, {"\u1c8a.example"}, {"localho\u017ft"},
	}
	out := make([]vecWSOriginRules, 0, len(rules))
	for _, r := range rules {
		o := vecWSOriginRules{Rules: append([]string{}, r...), Allowed: []int{}}
		for i, origin := range origins {
			if rpc.VecWSOriginAllowed(r, origin) {
				o.Allowed = append(o.Allowed, i)
			}
		}
		out = append(out, o)
	}
	return origins, out
}
