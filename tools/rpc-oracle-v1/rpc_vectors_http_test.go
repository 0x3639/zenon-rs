package rpc_test

import (
	"bufio"
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"syscall"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
)

// vecHTTPCase is one TCP connection to the HTTP server: what the client writes and every byte it
// reads back. Request is followed by Fill repeated FillCount times and Tail. The value of the Date
// header is masked. The compressed stream of a gzip reply depends on the compressor, so Response
// then stops after the head, with Content-Length masked, and GzipBody is what was compressed.
type vecHTTPCase struct {
	Name       string `json:"name"`
	Request    string `json:"request,omitempty"`
	RequestHex string `json:"request_hex,omitempty"`
	Fill       string `json:"fill,omitempty"`
	FillCount  int    `json:"fill_count,omitempty"`
	Tail       string `json:"tail,omitempty"`
	// Replies is the number of responses to read, 1 if zero.
	Replies int `json:"replies,omitempty"`
	// HalfClose makes the client shut down its sending side after the request.
	HalfClose bool `json:"half_close,omitempty"`
	// Busy holds the server's only request slot with another connection meanwhile.
	Busy bool `json:"busy,omitempty"`
	// ResponseHex replaces Response if that is not text.
	Response    string `json:"response,omitempty"`
	ResponseHex string `json:"response_hex,omitempty"`
	GzipBody    string `json:"gzip_body,omitempty"`
	KeptAlive   bool   `json:"kept_alive"`
}

type vecHTTPServer struct {
	VirtualHosts  []string      `json:"virtual_hosts"`
	Cors          []string      `json:"cors"`
	MaxConcurrent int           `json:"max_concurrent,omitempty"`
	Cases         []vecHTTPCase `json:"cases"`
}

type vecHTTPFile struct {
	Source  string                    `json:"source"`
	Chain   *vecScenario              `json:"chain"`
	Servers map[string]*vecHTTPServer `json:"servers"`
	// Stopped are requests that the server let in before it was stopped.
	Stopped []vecHTTPStopped `json:"stopped"`
	// Dates has the text of the Date header for some Unix times.
	Dates map[int64]string `json:"dates"`
	// Targets are request targets, and URLs in them, as net/http takes them apart.
	Targets []vecTarget `json:"targets"`
}

// vecHTTPStopped is the only connection to a server that is stopped between Head, which the client
// sends once more after the reply, and Body.
type vecHTTPStopped struct {
	Head     string `json:"head"`
	Body     string `json:"body"`
	Response string `json:"response"`
}

type vecTarget struct {
	Raw     string `json:"raw"`
	Refused bool   `json:"refused,omitempty"`
	Host    string `json:"host,omitempty"`
	Path    string `json:"path,omitempty"`
	Query   string `json:"query,omitempty"`
}

func vecTargets() []vecTarget {
	var out []vecTarget
	for _, raw := range []string{
		"/", "/?", "/?a=b&c", "/a%20b/c?d=%zz#e", "/%", "/%a", "/%g0", "/+", "//", "//a/b", "///", "*", "*/", "", "a", "a/b",
		"/?x=://127.0.0.1/", "/?u=http://a/b", "/a/http://evil/b", "x?y://evil/", "x#y://evil/", "1http://evil/", "://evil/",
		"ht_tp://evil/", ":", ":80", "localhost:80", "localhost:80?q", "http:", "http:a/b", "http:/a", "http:/", "http://", "http://?a",
		"HTTP://Evil.Example/", "svn+ssh.v-2://h:1?q://x", "http://localhost?u=http://evil/", "http://h/a?b?c",
		"http://localhost:8545@evil.example/", "http://user:pa%20ss@h:1/x", "http://user:pa%2ss@h:1/x", "http://a@b@c.example/",
		"http://localhost:8545@evil.example?q=1", "http://localhost#@evil.example/", "http://localhost:8545#/",
		"http://local<host@evil.example/", "http://a\"b@evil.example/", "http://@h/", "http://:p@h/", "http://h:/", "http://h:8x/",
		"http://h:-1/", "http://h:1:2/", "ws://h:1:2/", "ws://h:x:2/", "ws://h:1:x/", "http://h%41/", "http://h%25/", "http://h%c3%a9/",
		"http://é/", "http://h\\x/", "http://h^x/", "http://h|x/", "http://h`x/", "http://{h}/", "http://a!$&'()*+,;=-._~b/",
		"http://[::1]/", "http://[::1]:80/", "http://[::1]x/", "http://[::1]:x/", "http://[::1/", "http://::1]/", "http://a[::1]/", "http://[]/",
		"http://[1.2.3.4]/", "http://[::ffff:1.2.3.4]/", "http://[fe80::1%25en0]:1/", "http://[fe80::1%en0]/", "http://[fe80::1%25]/",
		"http://[fe80::1%25a%20b]/", "http://[fe80::1%25a%2fb]/", "http://[fe80::1%25a%25b]/", "http://[fe80::1%25%c3%a9]/", "http://[::g]/",
		"http://[1:2:3:4:5:6:7:8]/", "http://[1:2:3:4:5:6:7:8:9]/", "http://[::1.2.3.04]/", "http://h/%c3%a9", "http://h/é",
	} {
		c := vecTarget{Raw: raw}
		if u, err := url.ParseRequestURI(raw); err != nil {
			c.Refused = true
		} else {
			c.Host, c.Path, c.Query = u.Host, u.Path, u.RawQuery
		}
		out = append(out, c)
	}
	return out
}

type vecHTTP struct {
	t   *testing.T
	srv *rpc.HTTPServer
	out *vecHTTPServer
}

var (
	vecDate   = regexp.MustCompile(`(?m)^Date: [A-Z][a-z]{2}, \d\d [A-Z][a-z]{2} \d{4} \d\d:\d\d:\d\d GMT\r$`)
	vecLength = regexp.MustCompile(`(?m)^Content-Length: \d+\r$`)
)

const vecPost = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n"

func withLength(head, body string) string {
	return fmt.Sprintf("%sContent-Length: %d\r\n\r\n%s", head, len(body), body)
}

func vecChunked(head string, chunks ...string) string {
	var b strings.Builder
	b.WriteString(head + "Transfer-Encoding: chunked\r\n\r\n")
	for _, c := range chunks {
		fmt.Fprintf(&b, "%x\r\n%s\r\n", len(c), c)
	}
	return b.String() + "0\r\n\r\n"
}

func (h *vecHTTP) dial() *net.TCPConn {
	h.t.Helper()
	conn, err := net.Dial("tcp", h.srv.Addr())
	vecOK(h.t, err)
	vecOK(h.t, conn.SetDeadline(time.Now().Add(20*time.Second)))
	return conn.(*net.TCPConn)
}

func (h *vecHTTP) add(name, request string) { h.run(vecHTTPCase{Name: name, Request: request}) }

func (h *vecHTTP) run(c vecHTTPCase) {
	h.t.Helper()
	if c.Busy {
		holder := h.dial()
		_, err := holder.Write([]byte(vecPost + "Content-Length: 5\r\n\r\n"))
		vecOK(h.t, err)
		for h.srv.Gate().InFlight() == 0 {
			time.Sleep(time.Millisecond)
		}
		defer func() {
			_ = holder.Close()
			for h.srv.Gate().InFlight() != 0 {
				time.Sleep(time.Millisecond)
			}
		}()
	}
	conn := h.dial()
	defer conn.Close()
	written := make(chan struct{})
	go func() {
		defer close(written)
		// The server may answer and close before it has read everything.
		_, _ = io.WriteString(conn, c.Request)
		_, _ = io.WriteString(conn, strings.Repeat(c.Fill, c.FillCount)+c.Tail)
		if c.HalfClose {
			_ = conn.CloseWrite()
		}
	}()

	var raw bytes.Buffer
	in := bufio.NewReader(io.TeeReader(conn, &raw))
	method, _, _ := strings.Cut(strings.TrimLeft(c.Request, "\r\n"), " ")
	read := func(method string) (*http.Response, []byte) {
		for {
			resp, err := http.ReadResponse(in, &http.Request{Method: method})
			if err != nil {
				// No reply is an answer only if the server closed the connection.
				if !vecGone(err) && !errors.Is(err, io.ErrUnexpectedEOF) {
					h.t.Fatalf("%s: read response: %v", c.Name, err)
				}
				return nil, nil
			}
			body, err := io.ReadAll(resp.Body)
			// After some refusals the server closes with request bytes unread, which resets.
			if err != nil && !errors.Is(err, syscall.ECONNRESET) {
				h.t.Fatalf("%s: read response body: %v", c.Name, err)
			}
			if resp.StatusCode != http.StatusContinue {
				return resp, body
			}
		}
	}
	for range max(c.Replies, 1) {
		resp, body := read(method)
		switch {
		case resp == nil || resp.Header.Get("Content-Encoding") != "gzip":
		case method == http.MethodHead:
			post := &vecHTTP{t: h.t, srv: h.srv, out: &vecHTTPServer{}}
			post.add(c.Name, strings.Replace(c.Request, method, http.MethodPost, 1))
			c.GzipBody = post.out.Cases[0].GzipBody
		default:
			zr, err := gzip.NewReader(bytes.NewReader(body))
			vecOK(h.t, err)
			plain, err := io.ReadAll(zr)
			vecOK(h.t, err)
			c.GzipBody = string(plain)
		}
	}
	seen := raw.Bytes()[:raw.Len()-in.Buffered()]
	if len(seen) > vecMaxInlineResponse {
		h.t.Fatalf("%s: response of %d bytes", c.Name, len(seen))
	}
	if c.GzipBody != "" {
		head, _, _ := bytes.Cut(seen, []byte("\r\n\r\n"))
		seen = vecLength.ReplaceAll(append(head, "\r\n\r\n"...), []byte("Content-Length: <n>\r"))
	}
	c.Response = string(vecDate.ReplaceAll(seen, []byte("Date: <date>\r")))
	if !utf8.ValidString(c.Response) {
		c.ResponseHex, c.Response = vecHex([]byte(c.Response)), ""
	}
	<-written

	// A second request shows whether the server kept the connection.
	if !c.HalfClose {
		_, _ = io.WriteString(conn, "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
		probe, _ := read(http.MethodGet)
		c.KeptAlive = probe != nil && probe.StatusCode == http.StatusOK
	}
	if !utf8.ValidString(c.Request) {
		c.RequestHex, c.Request = vecHex([]byte(c.Request)), ""
	}
	h.out.Cases = append(h.out.Cases, c)
}

func vecHTTPServe(t *testing.T, e *vecEnv, out *vecHTTPServer, cases func(*vecHTTP)) *vecHTTPServer {
	t.Helper()
	cfg := rpc.DefaultConfig()
	cfg.HTTPPort = 0
	cfg.HTTPVirtualHosts = out.VirtualHosts
	cfg.HTTPCors = out.Cors
	cfg.MaxConcurrentHTTPRequest = out.MaxConcurrent
	srv := rpc.NewHTTPServer(cfg, e.dispatcher())
	vecOK(t, srv.Start(context.Background()))
	defer func() { vecOK(t, srv.Stop()) }()
	cases(&vecHTTP{t: t, srv: srv, out: out})
	return out
}

// vecHTTPStop records what becomes of a call whose body comes after the stop. That the server
// asks for it shows that the request was let in.
func vecHTTPStop(t *testing.T, e *vecEnv, body string) vecHTTPStopped {
	t.Helper()
	cfg := rpc.DefaultConfig()
	cfg.HTTPPort = 0
	cfg.HTTPCors = []string{"http://a.example"}
	srv := rpc.NewHTTPServer(cfg, e.dispatcher())
	vecOK(t, srv.Start(context.Background()))
	c := vecHTTPStopped{Body: body}
	c.Head = strings.TrimSuffix(withLength(vecPost+"Origin: http://a.example\r\nExpect: 100-continue\r\n", body), body)
	conn, err := net.Dial("tcp", srv.Addr())
	vecOK(t, err)
	defer conn.Close()
	vecOK(t, conn.SetDeadline(time.Now().Add(20*time.Second)))
	_, err = conn.Write([]byte(c.Head))
	vecOK(t, err)
	reader := bufio.NewReader(conn)
	for _, want := range []string{"HTTP/1.1 100 Continue\r\n", "\r\n"} {
		line, err := reader.ReadString('\n')
		vecOK(t, err)
		if line != want {
			t.Fatalf("%q instead of %q", line, want)
		}
	}
	stopped := make(chan error)
	go func() { stopped <- srv.Stop() }()
	// A stopped server has nothing to show for it before it is done.
	time.Sleep(200 * time.Millisecond)
	_, err = conn.Write([]byte(body + c.Head))
	vecOK(t, err)
	reply, err := io.ReadAll(reader)
	if err != nil && !vecGone(err) {
		t.Fatalf("read response: %v", err)
	}
	vecOK(t, <-stopped)
	c.Response = string(vecDate.ReplaceAll(reply, []byte("Date: <date>\r")))
	return c
}

func TestWriteRPCHTTPVectors(t *testing.T) {
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	e.out.Cases = []vecCase{}
	file := vecHTTPFile{Source: os.Getenv("RPC_VECTORS_SOURCE"), Chain: e.out, Servers: map[string]*vecHTTPServer{
		"default": vecHTTPServe(t, e, &vecHTTPServer{VirtualHosts: []string{"localhost"}, Cors: []string{}}, vecHTTPDefault),
		"listed": vecHTTPServe(t, e, &vecHTTPServer{
			VirtualHosts: []string{" Node.Example ", "other.example", "i.example", "k.example"},
			Cors:         []string{" https://App.example ", "http://b.example:81", "https://i.example", "https://k.example"},
		}, vecHTTPListed),
		"open": vecHTTPServe(t, e, &vecHTTPServer{VirtualHosts: []string{" * "}, Cors: []string{"http://b.example", " * "}}, vecHTTPOpen),
		"replaced": vecHTTPServe(t, e, &vecHTTPServer{
			VirtualHosts: []string{"localhost", "a\ufffd.example", "b\ufffd\ufffd\ufffd.example", "c\U00010000.example"},
			Cors:         []string{"https://a\ufffd.example", "https://b\ufffd\ufffd\ufffd.example", "https://c\U00010000.example", "\ufffd"},
		}, vecHTTPReplaced),
		"closed": vecHTTPServe(t, e, &vecHTTPServer{VirtualHosts: []string{}, Cors: []string{"null"}}, vecHTTPClosed),
		"single": vecHTTPServe(t, e, &vecHTTPServer{
			VirtualHosts: []string{"localhost"}, Cors: []string{"http://a.example"}, MaxConcurrent: 1,
		}, vecHTTPSingle),
	}}
	for _, body := range []string{vecModules, "[" + vecModules + "]", " ", "{", `{"jsonrpc":"2.0","id":1,"method":"a.b"}`, vecNotify} {
		file.Stopped = append(file.Stopped, vecHTTPStop(t, e, body))
	}
	file.Dates = map[int64]string{}
	for _, unix := range []int64{0, 86399, 951782400, 978307199, 1079999999, 1709210096, 1735689599, 1766700000, 4107542400, 253402300799} {
		file.Dates[unix] = time.Unix(unix, 0).UTC().Format(http.TimeFormat)
	}
	file.Targets = vecTargets()
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	vecOK(t, enc.Encode(file))
	vecOK(t, os.WriteFile(filepath.Join(dir, "rpc_v1_http.json"), buf.Bytes(), 0o644))
	for name, s := range file.Servers {
		t.Logf("rpc_v1_http.json %s: %d cases", name, len(s.Cases))
	}
}

const (
	vecModules = `{"jsonrpc":"2.0","id":1,"method":"rpc.modules"}`
	vecNotify  = `{"jsonrpc":"2.0","method":"rpc.modules"}`
)

// vecSized is a call whose answer has n bytes without its newline.
func vecSized(n int) string {
	const frame = `{"jsonrpc":"2.0","id":"","error":{"code":-32601,"message":"the method a.b does not exist/is not available"}}`
	return fmt.Sprintf(`{"jsonrpc":"2.0","id":"%s","method":"a.b"}`, strings.Repeat("i", n-len(frame)))
}

func vecHTTPDefault(h *vecHTTP) {
	host := "Host: localhost\r\n"
	js := "Content-Type: application/json\r\n"

	h.add("call", withLength(vecPost, vecModules))
	h.add("batch", withLength(vecPost, "["+vecModules+","+vecNotify+","+vecModules+"]"))
	for _, n := range []int{2046, 2047, 2048, 2049, 4096, 9000} {
		h.add(fmt.Sprintf("reply of %d bytes", n), withLength(vecPost, vecSized(n)))
	}
	h.add("chunked call", vecChunked(vecPost, vecModules[:10], vecModules[10:]))
	h.add("chunk extension and trailer", vecPost+"Transfer-Encoding: chunked\r\n\r\n2f;a=b\r\n"+vecModules+"\r\n0\r\nX: y\r\n\r\n")

	// Bodies without an answer.
	h.add("no body", vecPost+"\r\n")
	h.add("empty body", withLength(vecPost, ""))
	h.add("blank body", withLength(vecPost, " \r\n\t "))
	h.add("Unicode blanks", withLength(vecPost, "\u3000\u0085\u00a0"))
	h.add("empty chunked body", vecChunked(vecPost))
	h.add("notification", withLength(vecPost, vecNotify))
	h.add("batch of notifications", withLength(vecPost, "["+vecNotify+"]"))
	h.add("syntax error", withLength(vecPost, `{"a`))
	h.add("body that is not UTF-8", withLength(vecPost, "\xff"))

	// Methods.
	for _, m := range []string{"GET", "HEAD", "PATCH", "PUT", "DELETE", "TRACE", "OPTIONS", "FOO", "post"} {
		h.add(m+" without a body", m+" / HTTP/1.1\r\n"+host+"\r\n")
		h.add(m+" with a call", withLength(m+" / HTTP/1.1\r\n"+host+js, vecModules))
	}
	h.add("CONNECT authority", "CONNECT localhost:80 HTTP/1.1\r\n"+host+"\r\n")
	h.add("CONNECT path", "CONNECT / HTTP/1.1\r\n"+host+"\r\n")
	h.add("GET with an empty chunked body", vecChunked("GET / HTTP/1.1\r\n"+host+js))
	h.add("GET with an untyped chunked call", vecChunked("GET / HTTP/1.1\r\n"+host, vecModules))
	h.add("HEAD with a large answer", withLength("HEAD / HTTP/1.1\r\n"+host+js, vecSized(3000)))
	h.add("HEAD with a blank body", withLength("HEAD / HTTP/1.1\r\n"+host+js, " "))
	h.add("HEAD of another path", "HEAD /x HTTP/1.1\r\n"+host+"\r\n")

	// Paths.
	for _, p := range []string{
		"/?a=1", "/?", "/?%zz", "/x", "/x/", "//", "/./", "/%2F", "/%2f?a", "/%zz", "/#x", "?a=1", "x", "*",
		"http://localhost/", "http://localhost", "http://localhost/x", "http://evil.example/", "HTTP://localhost/",
		"http://user@localhost/", "http://[::1]:80/", "localhost:80", "/\x7f", "/\xff", "http:///", "//localhost/", ":", "/ x",
	} {
		h.add("GET "+p, "GET "+p+" HTTP/1.1\r\n"+host+"\r\n")
	}
	h.add("call to another path", withLength("POST /rpc HTTP/1.1\r\n"+host+js, vecModules))
	h.add("OPTIONS of another path", "OPTIONS /x HTTP/1.1\r\n"+host+"\r\n")
	h.add("OPTIONS of the server", "OPTIONS * HTTP/1.1\r\n"+host+"\r\n")
	for _, n := range []int{4096, 4097} {
		body := strings.Repeat("a", n)
		h.add(fmt.Sprintf("OPTIONS of the server with %d bytes", n), withLength("OPTIONS * HTTP/1.1\r\n"+host, body))
		h.add(fmt.Sprintf("OPTIONS of the server with %d chunked bytes", n), vecChunked("OPTIONS * HTTP/1.1\r\n"+host, body))
	}

	// Hosts.
	for _, v := range []string{
		"", "LocalHost", "localhost:8080", "localhost:", "localhost:x", "localhost.", "127.0.0.1", "127.0.0.1:99",
		"[::1]", "[::1]:80", "::1", "[::1", "[fe80::1%25en0]:1", "0127.0.0.1", "1.2.3", "evil.example", "evil.example:80", "localhost, evil",
		"a b", "[localhost]", "localhost:80:80", "\xff", "a/b", "::ffff:1.2.3.4", "[1.2.3.4]",
	} {
		h.add("host "+v, "GET / HTTP/1.1\r\nHost: "+v+"\r\n\r\n")
	}
	h.add("no host", "GET / HTTP/1.1\r\n\r\n")
	h.add("two hosts", "GET / HTTP/1.1\r\n"+host+host+"\r\n")
	h.add("host refused before the path", "GET /x HTTP/1.1\r\nHost: evil.example\r\n\r\n")
	h.add("host refused before the method", "PUT / HTTP/1.1\r\nHost: evil.example\r\n\r\n")
	h.add("call to another host", withLength("POST / HTTP/1.1\r\nHost: evil.example\r\n"+js, vecModules))

	// Content types.
	for _, v := range []string{
		"", " ", "text/plain", "application/json; charset=utf-8", "APPLICATION/JSON", "application/json-rpc",
		"application/jsonrequest", "application/JSONRequest;a=b", "application/json;", "application/json ;", "application/json; ",
		"application/json;;", "application/json; charset", "application/json; charset=", "application/json; =x",
		"application/json; a=b; a=b", "application/json; a=b; a=c", "application/json; a=b; A=c", `application/json; a="b;c"`,
		`application/json; a="b`, `application/json; a="b" c`, "application/json; a=b c", "application/json, text/plain",
		"application/json,application/json", "application / json", "application/ json", "application", "/json", "json",
		"application/json/x", "application/json; a*=utf-8''b", "application/json; a*0=x; a*1=y", "application/json; a*0=x; a*0=y",
		"application/json; a*=x; a*=y", "application/json; a*x=1", "text/json", "application/json\t;\ta=b", "application/json; a\xff=b",
		"application/json; a=\xff", "\u00a0application/json", "application/json\u00a0", "application/json; a = b", "application/json-rpc; charset=x;",
		`application/json; a="b\"c"`, `application/json; a=""`, "application/json; a=\"\r\n\"",
	} {
		h.add("content type "+v, withLength("POST / HTTP/1.1\r\n"+host+"Content-Type: "+v+"\r\n", vecModules))
	}
	// The lower case of the dotted capital I is a plain i.
	for _, v := range []string{"appl\u0130cation/json", "appl\u0131cation/json", "application/j\u017fon"} {
		h.add("content type "+v, withLength("POST / HTTP/1.1\r\n"+host+"Content-Type: "+v+"\r\n", vecModules))
	}
	// Bytes that are no characters are still told apart.
	for _, v := range []string{"\xff", "\xfe", "\ufffd", "\\\xff"} {
		v = "application/json; a=\"\xff\"; a=\"" + v + "\""
		h.add(fmt.Sprintf("content type %+q", v), withLength("POST / HTTP/1.1\r\n"+host+"Content-Type: "+v+"\r\n", vecModules))
	}
	h.add("no content type", withLength("POST / HTTP/1.1\r\n"+host, vecModules))
	h.add("first of two content types counts", withLength("POST / HTTP/1.1\r\n"+host+js+"Content-Type: text/plain\r\n", vecModules))
	h.add("second content type does not count", withLength("POST / HTTP/1.1\r\n"+host+"Content-Type: text/plain\r\n"+js, vecModules))
	h.add("content type before size", "POST / HTTP/1.1\r\n"+host+"Content-Length: 5242881\r\n\r\n")

	// Sizes. A body the handler does not want is still read, up to 256 KiB, to keep the connection.
	const limit = rpc.MaxHTTPBodySize
	pad := func(name, head string, count int, tail string) {
		h.run(vecHTTPCase{Name: name, Request: head, Fill: " ", FillCount: count, Tail: tail})
	}
	pad("largest body", fmt.Sprintf("%sContent-Length: %d\r\n\r\n", vecPost, limit), limit-len(vecModules), vecModules)
	pad("body one byte too large", fmt.Sprintf("%sContent-Length: %d\r\n\r\n", vecPost, limit+1), limit+1, "")
	h.add("declared body too large", fmt.Sprintf("%sContent-Length: %d\r\n\r\n", vecPost, limit+1))
	h.add("declared body far too large", vecPost+"Content-Length: 9223372036854775807\r\n\r\n")
	pad("largest chunked body", fmt.Sprintf("%sTransfer-Encoding: chunked\r\n\r\n%x\r\n", vecPost, limit), limit-len(vecModules), vecModules+"\r\n0\r\n\r\n")
	pad("chunked body one byte too large", fmt.Sprintf("%sTransfer-Encoding: chunked\r\n\r\n%x\r\n", vecPost, limit+1), limit+1, "\r\n0\r\n\r\n")
	pad("chunked body 256 KiB too large", fmt.Sprintf("%sTransfer-Encoding: chunked\r\n\r\n%x\r\n", vecPost, limit+1+256<<10), limit+1+256<<10, "\r\n0\r\n\r\n")
	pad("chunked body more than 256 KiB too large", fmt.Sprintf("%sTransfer-Encoding: chunked\r\n\r\n%x\r\n", vecPost, limit+2+256<<10), limit+2+256<<10, "\r\n0\r\n\r\n")
	for _, n := range []int{256<<10 - 1, 256 << 10, 256<<10 + 1} {
		pad(fmt.Sprintf("refused with %d bytes unread", n), fmt.Sprintf("POST /x HTTP/1.1\r\n%sContent-Length: %d\r\n\r\n", host, n), n, "")
		pad(fmt.Sprintf("refused with %d chunked bytes unread", n), fmt.Sprintf("POST /x HTTP/1.1\r\n%sTransfer-Encoding: chunked\r\n\r\n%x\r\n", host, n), n, "\r\n0\r\n\r\n")
	}

	// Broken bodies.
	chunked := vecPost + "Transfer-Encoding: chunked\r\n\r\n"
	h.add("bad chunk size", chunked+"zz\r\n")
	h.add("bad chunk end", chunked+"2\r\n{}xx0\r\n\r\n")
	h.add("bare LF after the chunk size", chunked+"2\n{}\r\n0\r\n\r\n")
	h.add("bad trailer", chunked+"2\r\n[]\r\n0\r\nno colon\r\n\r\n")
	// The line of a chunk size, the trailer, and what the chunks of a body cost beyond its data.
	for _, n := range []int{4095, 4096, 4097} {
		line := "2f;" + strings.Repeat("a", n-5)
		h.add(fmt.Sprintf("chunk line of %d bytes", n), chunked+line+"\r\n"+vecModules+"\r\n0\r\n\r\n")
	}
	for _, n := range []int{4096, 4097} {
		trailer := "X: " + strings.Repeat("a", n-7) + "\r\n\r\n"
		h.add(fmt.Sprintf("trailer of %d bytes", n), chunked+"2f\r\n"+vecModules+"\r\n0\r\n"+trailer)
	}
	for _, n := range []int{464, 465} {
		var b strings.Builder
		for i, length := range []int{4000, 4000, 4000, 4000, n} {
			fmt.Fprintf(&b, "1;%s\r\n%c\r\n", strings.Repeat("a", length-2), vecModules[i])
		}
		h.add(fmt.Sprintf("chunk extensions of %d bytes", 16000+n), fmt.Sprintf("%s%s%x\r\n%s\r\n0\r\n\r\n", chunked, b.String(), len(vecModules)-5, vecModules[5:]))
	}
	h.add("bad chunk of a refused request", "POST /x HTTP/1.1\r\n"+host+"Transfer-Encoding: chunked\r\n\r\nzz\r\n")
	for _, c := range [][2]string{
		{"body cut short", vecPost + "Content-Length: 100\r\n\r\n" + vecModules},
		{"no body where one is declared", vecPost + "Content-Length: 100\r\n\r\n"},
		{"chunk cut short", chunked + "ff\r\n" + vecModules},
		{"chunked body without its end", chunked + "2f\r\n" + vecModules + "\r\n"},
		{"body cut short of a refused request", "POST /x HTTP/1.1\r\n" + host + "Content-Length: 100\r\n\r\nabc"},
		{"head cut short", "GET / HTTP/1.1\r\nHost: loc"},
		{"request line cut short", "GET / HT"},
		{"nothing", ""},
		{"empty lines", "\r\n\r\n"},
	} {
		h.halfClosed(c[0], c[1])
	}
	h.halfClosed("blank answer to a client that stopped sending", withLength(vecPost, " "))

	// Transfer codings and lengths.
	for _, v := range []string{"gzip", "identity", "Chunked", "chunked, chunked", "gzip, chunked", "", " chunked "} {
		h.add("transfer coding "+v, vecPost+"Transfer-Encoding: "+v+"\r\n\r\n2f\r\n"+vecModules+"\r\n0\r\n\r\n")
	}
	h.add("two transfer codings", vecPost+"Transfer-Encoding: chunked\r\n"+"Transfer-Encoding: chunked\r\n\r\n2f\r\n"+vecModules+"\r\n0\r\n\r\n")
	h.add("transfer coding and length", vecPost+"Content-Length: 47\r\nTransfer-Encoding: chunked\r\n\r\n2f\r\n"+vecModules+"\r\n0\r\n\r\n")
	h.add("transfer coding and bad length", vecPost+"Content-Length: x\r\nTransfer-Encoding: chunked\r\n\r\n2f\r\n"+vecModules+"\r\n0\r\n\r\n")
	for _, v := range []string{"x", "-1", "+47", "047", "", "47, 47", "0x2f", "9223372036854775808", "18446744073709551616"} {
		h.add("content length "+v, vecPost+"Content-Length: "+v+"\r\n\r\n"+vecModules)
	}
	h.add("two equal lengths", vecPost+"Content-Length: 47\r\nContent-Length: 47\r\n\r\n"+vecModules)
	h.add("two different lengths", vecPost+"Content-Length: 47\r\nContent-Length: 48\r\n\r\n"+vecModules)

	// Expect.
	h.add("100-continue", withLength(vecPost+"Expect: 100-continue\r\n", vecModules))
	h.add("100-Continue in capitals", withLength(vecPost+"Expect: 100-CONTINUE\r\n", vecModules))
	h.add("100-continue chunked", vecChunked(vecPost+"Expect: 100-continue\r\n", vecModules))
	h.add("100-continue without a body", withLength(vecPost+"Expect: 100-continue\r\n", ""))
	h.add("100-continue on a refused request", withLength("POST /x HTTP/1.1\r\n"+host+"Expect: 100-continue\r\n", vecModules))
	h.add("100-continue on a refused type", withLength("POST / HTTP/1.1\r\n"+host+"Expect: 100-continue\r\n", vecModules))
	h.add("100-continue and too large", vecPost+"Expect: 100-continue\r\nContent-Length: 5242881\r\n\r\n")
	h.add("another expectation", withLength(vecPost+"Expect: a cookie\r\n", vecModules))
	h.add("empty expectation", withLength(vecPost+"Expect:\r\n", vecModules))
	h.add("100-continue in HTTP/1.0", withLength("POST / HTTP/1.0\r\n"+js+"Expect: 100-continue\r\n", vecModules))
	for _, value := range []string{"\xff", "\xff, 100-continue", "\xff100-continue", "x 100-continue\ty", "x;100-continue", "x\r\nExpect: 100-continue"} {
		h.add(fmt.Sprintf("Expect: %+q", value), withLength(vecPost+"Expect: "+value+"\r\n", vecModules))
	}

	// Versions and connections.
	for _, v := range []string{"HTTP/1.2", "HTTP/1.9", "HTTP/0.9", "HTTP/2.0", "HTTP/3.0", "HTTP/1", "HTTP/1.10", "http/1.1", "HTTPS/1.1", ""} {
		h.add("version "+v, withLength("POST / "+v+"\r\n"+host+js, vecModules))
	}
	h.add("HTTP/2 preface", "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
	h.add("HTTP/1.0", withLength("POST / HTTP/1.0\r\n"+js, vecModules))
	h.add("HTTP/1.0 kept", withLength("POST / HTTP/1.0\r\n"+js+"Connection: keep-alive\r\n", vecModules))
	h.add("HTTP/1.0 with a large answer", withLength("POST / HTTP/1.0\r\n"+js+"Connection: Keep-Alive\r\n", vecSized(3000)))
	h.add("HTTP/1.0 GET", "GET / HTTP/1.0\r\n\r\n")
	h.add("HTTP/1.0 GET kept", "GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n")
	h.add("HTTP/1.0 HEAD kept", "HEAD / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n")
	h.add("HTTP/1.0 OPTIONS kept", "OPTIONS / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n")
	h.add("HTTP/1.0 with a chunked body", vecChunked("POST / HTTP/1.0\r\n"+js, vecModules))
	h.add("HTTP/1.0 refused", withLength("POST /x HTTP/1.0\r\nConnection: keep-alive\r\n", vecModules))
	h.add("close", withLength(vecPost+"Connection: close\r\n", vecModules))
	h.add("close in a list", withLength(vecPost+"Connection: x, Close\r\n", vecModules))
	h.add("close with a large answer", withLength(vecPost+"Connection: close\r\n", vecSized(3000)))
	h.add("close on a refused request", "GET /x HTTP/1.1\r\n"+host+"Connection: close\r\n\r\n")
	h.add("keep-alive", withLength(vecPost+"Connection: keep-alive\r\n", vecModules))
	for _, value := range []string{"\xff, close", "\xff close", "close\xff", "x close\ty", "x;close", "x\r\nConnection: close", "x\r\nConnection: x close"} {
		h.add(fmt.Sprintf("Connection: %+q", value), withLength(vecPost+"Connection: "+value+"\r\n", vecModules))
	}
	for _, value := range []string{"\xff, keep-alive", "\xffkeep-alive", "x keep-alive", "x\r\nConnection: keep-alive", "keep-alive, close"} {
		h.add(fmt.Sprintf("HTTP/1.0 Connection: %+q", value), withLength("POST / HTTP/1.0\r\n"+js+"Connection: "+value+"\r\n", vecModules))
	}
	h.run(vecHTTPCase{Name: "two calls at once", Request: withLength(vecPost, vecModules) + withLength(vecPost, vecModules), Replies: 2})
	h.run(vecHTTPCase{Name: "empty line after a call", Request: withLength(vecPost, vecModules) + "\r\n" + withLength(vecPost, vecModules), Replies: 2})
	h.run(vecHTTPCase{Name: "empty line after a GET", Request: "GET / HTTP/1.1\r\n" + host + "\r\n\r\n" + withLength(vecPost, vecModules), Replies: 2})

	// Heads that cannot be read.
	for _, c := range [][2]string{
		{"no method", " / HTTP/1.1\r\n" + host},
		{"bad method", "GE(T / HTTP/1.1\r\n" + host},
		{"no target", "GET HTTP/1.1\r\n" + host},
		{"empty target", "GET  HTTP/1.1\r\n" + host},
		{"header without a colon", "GET / HTTP/1.1\r\n" + host + "abc\r\n"},
		{"header without a name", "GET / HTTP/1.1\r\n" + host + ": abc\r\n"},
		{"space before the colon", "GET / HTTP/1.1\r\n" + host + "A : b\r\n"},
		{"space in a header name", "GET / HTTP/1.1\r\n" + host + "A b: c\r\n"},
		{"continued header", "GET / HTTP/1.1\r\n" + host + "A: b\r\n c\r\n"},
		{"continued first header", "GET / HTTP/1.1\r\n A: b\r\n" + host},
		{"control byte in a value", "GET / HTTP/1.1\r\n" + host + "A: \x01\r\n"},
		{"tab in a value", "GET / HTTP/1.1\r\n" + host + "A: a\tb\r\n"},
		{"NUL in a value", "GET / HTTP/1.1\r\n" + host + "A: \x00\r\n"},
		{"name that is not UTF-8", "GET / HTTP/1.1\r\n" + host + "\xc3\xa9: b\r\n"},
		{"value that is not UTF-8", "GET / HTTP/1.1\r\n" + host + "A: \xff\r\n"},
		{"brackets in a header name", "GET / HTTP/1.1\r\n" + host + "A[]: b\r\n"},
		{"lines that end in LF only", "GET / HTTP/1.1\nHost: localhost\n"},
		{"CR inside a header", "GET / HTTP/1.1\r\n" + host + "A: b\rc\r\n"},
		{"lower case header names", "GET / HTTP/1.1\r\nhost: localhost\r\n"},
		{"space after the version", "GET / HTTP/1.1 \r\n" + host},
		{"space before the first line", " GET / HTTP/1.1\r\n" + host},
	} {
		h.add(c[0], c[1]+"\r\n")
	}
	pad("largest head", "GET / HTTP/1.1\r\n"+host+"A:", 1<<20+4096-len("GET / HTTP/1.1\r\n"+host+"A:"+"\r\n\r\n"), "\r\n\r\n")
	pad("head one byte too large", "GET / HTTP/1.1\r\n"+host+"A:", 1<<20+4096-len("GET / HTTP/1.1\r\n"+host+"A:"+"\r\n\r\n")+1, "\r\n\r\n")

	// Compression.
	for _, v := range []string{
		"gzip", "GZIP", "gzip;q=0", "deflate, gzip;q=0.5", " deflate ,\tgzip ; q=1", "xgzip", "gzip-x", "x-gzip", "*", "br", "", "identity;gzip", ",gzip,",
	} {
		h.add("accept encoding "+v, withLength(vecPost+"Accept-Encoding: "+v+"\r\n", vecModules))
	}
	gz := "Accept-Encoding: gzip\r\n"
	h.add("second accept encoding does not count", withLength(vecPost+"Accept-Encoding: br\r\n"+gz, vecModules))
	h.add("blank body is not compressed", withLength(vecPost+gz, " "))
	h.add("refusals are not compressed", "GET /x HTTP/1.1\r\n"+host+gz+"\r\n")
	h.add("compressed HEAD", withLength("HEAD / HTTP/1.1\r\n"+host+js+gz, vecModules))

	h.add("origin without a CORS list", withLength(vecPost+"Origin: http://a.example\r\n", vecModules))
	h.add("preflight without a CORS list", "OPTIONS / HTTP/1.1\r\n"+host+"Origin: http://a.example\r\nAccess-Control-Request-Method: POST\r\n\r\n")
}

func (h *vecHTTP) halfClosed(name, request string) {
	h.t.Helper()
	h.run(vecHTTPCase{Name: name, Request: request, HalfClose: true})
}

func vecHTTPListed(h *vecHTTP) {
	post := func(host, origin string) string {
		return withLength("POST / HTTP/1.1\r\nHost: "+host+"\r\nOrigin: "+origin+"\r\nContent-Type: application/json\r\n", vecModules)
	}
	for _, host := range []string{"node.example", "NODE.example:1", "other.example", "localhost", "127.0.0.1", "", "x.other.example"} {
		h.add("host "+host, post(host, "https://App.example"))
	}
	for _, origin := range []string{
		"https://App.example", "HTTPS://APP.EXAMPLE", "https://app.example:443", "http://b.example:81", "http://b.example", "null", "",
		"https://App.example http://b.example:81", "\u00a0https://App.example",
	} {
		h.add("origin "+origin, post("node.example", origin))
	}
	// A dotless i and a dotted capital I are no i, but the Kelvin sign is a k.
	for _, letter := range []string{"i", "I", "\u0131", "\u0130", "\u212a"} {
		h.add("origin with the letter "+letter, post("node.example", "https://"+letter+".example"))
		h.add("host with the letter "+letter, "GET http://"+url.PathEscape(letter)+".example/ HTTP/1.1\r\nHost: node.example\r\n\r\n")
	}
	host, origin := "Host: node.example\r\n", "Origin: https://App.example\r\n"
	h.add("two origins", "GET / HTTP/1.1\r\n"+host+origin+"Origin: x\r\n\r\n")
	h.add("no origin", "GET / HTTP/1.1\r\n"+host+"\r\n")
	h.add("empty GET", "GET / HTTP/1.1\r\n"+host+origin+"\r\n")
	h.add("preflight", "OPTIONS / HTTP/1.1\r\n"+host+origin+"Access-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: x-a\r\n\r\n")
	h.add("preflight for another method", "OPTIONS / HTTP/1.1\r\n"+host+origin+"Access-Control-Request-Method: DELETE\r\n\r\n")
	h.add("preflight from another origin", "OPTIONS / HTTP/1.1\r\n"+host+"Origin: http://evil.example\r\nAccess-Control-Request-Method: POST\r\n\r\n")
	h.add("refused host has no CORS headers", "GET / HTTP/1.1\r\nHost: evil.example\r\n"+origin+"\r\n")
	h.add("refused path has no CORS headers", "GET /x HTTP/1.1\r\n"+host+origin+"\r\n")
	h.add("refused method", "PUT / HTTP/1.1\r\n"+host+origin+"\r\n")
	h.add("refused type", withLength("POST / HTTP/1.1\r\n"+host+origin, vecModules))
	h.add("too large", "POST / HTTP/1.1\r\n"+host+origin+"Content-Type: application/json\r\nContent-Length: 5242881\r\n\r\n")
	h.add("blank body", withLength("POST / HTTP/1.1\r\n"+host+origin+"Content-Type: application/json\r\n", " "))
	h.add("compressed", withLength("POST / HTTP/1.1\r\n"+host+origin+"Content-Type: application/json\r\nAccept-Encoding: gzip\r\n", vecModules))
	h.add("bad chunk", "POST / HTTP/1.1\r\n"+host+origin+"Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n")
}

// vecHTTPReplaced has hosts and origins that are not UTF-8. In a comparison each of their bytes
// counts as one U+FFFD, which the configured ones have.
func vecHTTPReplaced(h *vecHTTP) {
	names := []string{
		"a\xff", "a\xe0\xa0", "a\xf0\x90\x80", "a%ff", "a%e0%a0", "a%f0%90%80", "a\ufffd", "a%ef%bf%bd", "a", "A\xff",
		"b\xff", "b\xe0\xa0", "b\xf0\x90\x80", "b%f0%90%80", "b\xf0%90\x80", "b\xed\xa0\x80", "b\xc0\xaf\x80", "b\xff\xfe\xfd",
		"c\U00010000", "c%f0%90%80%80", "c\xf0%90%80%80", "c\xf0\x90%80%80", "c\xf0%90%80",
	}
	for _, name := range names {
		h.add(fmt.Sprintf("host %q", name), "GET http://"+name+".example/ HTTP/1.1\r\nHost: localhost\r\n\r\n")
	}
	names = append(names, "b\ufffd\ufffd\ufffd", "d")
	for _, name := range names {
		h.add(fmt.Sprintf("origin %q", name), "GET / HTTP/1.1\r\nHost: localhost\r\nOrigin: https://"+name+".example\r\n\r\n")
	}
	for _, blanks := range [][2]string{
		{"\u00a0", "\u2003"}, {" \u3000\u0085", "\t\u2028 "}, {"\xa0", ""}, {"", "\xa0"}, {"\u00a0\xc2", ""}, {"", "\xc2 \u00a0"}, {"", "\xe2\x80"},
	} {
		h.add(fmt.Sprintf("origin between %q", blanks), "GET / HTTP/1.1\r\nHost: localhost\r\nOrigin: "+blanks[0]+"https://a\xff.example"+blanks[1]+"\r\n\r\n")
	}
	h.add("origin of one byte", "GET / HTTP/1.1\r\nHost: localhost\r\nOrigin: \xff\r\n\r\n")
	h.add("origin of two bytes", "GET / HTTP/1.1\r\nHost: localhost\r\nOrigin: \xe0\xa0\r\n\r\n")
	h.add("origin of an empty server", "GET / HTTP/1.1\r\nHost: localhost\r\nOrigin: \u00a0\r\n\r\n")
	h.add("host in CONNECT", "CONNECT a\xff.example:80 HTTP/1.1\r\nHost: localhost\r\n\r\n")
	h.add("host in CONNECT with one byte more", "CONNECT a\xe0\xa0.example:80 HTTP/1.1\r\nHost: localhost\r\n\r\n")
}

func vecHTTPOpen(h *vecHTTP) {
	for _, host := range []string{"evil.example", "a:b:c"} {
		h.add("host "+host, withLength("POST / HTTP/1.1\r\nHost: "+host+"\r\nOrigin: http://evil.example\r\nContent-Type: application/json\r\n", vecModules))
	}
	h.add("listed origin before the star", "GET / HTTP/1.1\r\nHost: x\r\nOrigin: http://b.example\r\n\r\n")
	h.add("no origin", "GET / HTTP/1.1\r\nHost: x\r\n\r\n")
	h.add("preflight", "OPTIONS / HTTP/1.1\r\nHost: x\r\nOrigin: http://evil.example\r\nAccess-Control-Request-Method: POST\r\n\r\n")
	h.add("compressed", withLength("POST / HTTP/1.1\r\nHost: x\r\nOrigin: y\r\nContent-Type: application/json\r\nAccept-Encoding: gzip\r\n", vecModules))
}

func vecHTTPClosed(h *vecHTTP) {
	for _, host := range []string{"localhost", "", "127.0.0.1", "[::1]:80"} {
		h.add("host "+host, "GET / HTTP/1.1\r\nHost: "+host+"\r\nOrigin: null\r\n\r\n")
	}
}

func vecHTTPSingle(h *vecHTTP) {
	busy := func(name, request string) { h.run(vecHTTPCase{Name: name, Request: request, Busy: true}) }
	host, origin := "Host: localhost\r\n", "Origin: http://a.example\r\n"
	h.add("free", withLength(vecPost, vecModules))
	busy("call", withLength(vecPost, vecModules))
	busy("call from a listed origin", withLength(vecPost+origin, vecModules))
	busy("compressed", withLength(vecPost+"Accept-Encoding: gzip\r\n", vecModules))
	busy("another content type", withLength("POST / HTTP/1.1\r\n"+host, vecModules))
	busy("too large", vecPost+"Content-Length: 5242881\r\n\r\n")
	busy("100-continue", withLength(vecPost+"Expect: 100-continue\r\n", vecModules))
	busy("HEAD", "HEAD / HTTP/1.1\r\n"+host+"\r\n")
	busy("empty GET", "GET / HTTP/1.1\r\n"+host+"\r\n")
	busy("GET with a call", withLength("GET / HTTP/1.1\r\n"+host, vecModules))
	busy("OPTIONS", "OPTIONS / HTTP/1.1\r\n"+host+"\r\n")
	busy("another path", "GET /x HTTP/1.1\r\n"+host+"\r\n")
	busy("another method", "PUT / HTTP/1.1\r\n"+host+"\r\n")
	busy("another host", withLength("POST / HTTP/1.1\r\nHost: evil.example\r\n", vecModules))
}
