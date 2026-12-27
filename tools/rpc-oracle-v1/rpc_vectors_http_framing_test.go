package rpc_test

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/rand/v2"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
)

// vecFraming is one TCP connection with several pipelined requests, some of them malformed. It
// shows where the server sees each request end: Send is written piece by piece. All texts hold one
// byte per character (Latin-1). Node is go-zenon-v1's own server. Echo is a net/http server that
// answers with what it understood of the request. Slow, in a few cases, is the same with a
// ReadTimeout of half a second, which the client waits for.
type vecFraming struct {
	Name string       `json:"name,omitempty"`
	Send []string     `json:"send"`
	Node vecExchange  `json:"node"`
	Echo vecExchange  `json:"echo"`
	Slow *vecExchange `json:"slow,omitempty"`
}

// vecExchange is what the client reads until the server closes or waits for more, and, if it waits,
// what it still reads after shutting down its own side.
type vecExchange struct {
	Reply string `json:"reply"`
	Open  bool   `json:"open"`
	Rest  string `json:"rest,omitempty"`
}

type vecFramingFile struct {
	Source string        `json:"source"`
	Chain  *vecScenario  `json:"chain"`
	Seed   uint64        `json:"seed"`
	Cases  []*vecFraming `json:"cases"`
}

func vecLatin1(b []byte) string {
	runes := make([]rune, len(b))
	for i, c := range b {
		runes[i] = rune(c)
	}
	return string(runes)
}

func vecBytes(latin1 string) []byte {
	var out []byte
	for _, r := range latin1 {
		out = append(out, byte(r))
	}
	return out
}

// vecEcho answers with the request as net/http hands it to a handler. It leaves the body of a
// request for /skip unread, and says for one to /wait whether it is cancelled within two seconds.
func vecEcho(w http.ResponseWriter, r *http.Request) {
	var b bytes.Buffer
	target := strings.Map(func(r rune) rune {
		if r < utf8.RuneSelf {
			return r
		}
		return '?'
	}, r.RequestURI)
	fmt.Fprintf(&b, "%s %s 1.1=%t host=%s", r.Method, target, r.ProtoAtLeast(1, 1), r.Host)
	names := make([]string, 0, len(r.Header))
	for name := range r.Header {
		names = append(names, name)
	}
	slices.Sort(names)
	for _, name := range names {
		for _, value := range r.Header[name] {
			fmt.Fprintf(&b, "|%s=%s", name, value)
		}
	}
	w.Header().Set("Content-Type", "text/plain")
	if r.Method == http.MethodConnect {
		// Success would start a tunnel.
		w.WriteHeader(http.StatusMethodNotAllowed)
		_, _ = w.Write(b.Bytes())
		return
	}
	if r.URL.Path == "/skip" {
		fmt.Fprintf(&b, "|length=%d", r.ContentLength)
	} else {
		body, err := io.ReadAll(r.Body)
		if err != nil {
			w.WriteHeader(http.StatusBadRequest)
			b.WriteString("|unreadable")
		} else {
			b.WriteString("|body=")
			b.Write(body)
		}
	}
	if r.URL.Path == "/wait" {
		select {
		case <-r.Context().Done():
			b.WriteString("|cancelled")
		case <-time.After(2 * time.Second):
			b.WriteString("|not cancelled")
		}
	}
	// The Rust transport writes a line end at the end of a long answer on its own, as the JSON-RPC
	// server does. An echoed one must not count as that.
	b.WriteString("|")
	_, _ = w.Write(b.Bytes())
}

// vecDial waits for a local port: a long recording can use all of them up.
func vecDial(addr string) (conn net.Conn, err error) {
	for range 60 {
		if conn, err = net.Dial("tcp", addr); !errors.Is(err, syscall.EADDRNOTAVAIL) {
			break
		}
		time.Sleep(time.Second)
	}
	return conn, err
}

// vecTalk plays send to addr. The server counts as waiting once it is silent for quiet.
func vecTalk(addr string, send []string, quiet time.Duration) (vecExchange, error) {
	dialed, err := vecDial(addr)
	if err != nil {
		return vecExchange{}, err
	}
	conn := dialed.(*net.TCPConn)
	defer conn.Close()
	sent := make(chan struct{})
	go func() {
		defer close(sent)
		for i, piece := range send {
			if i > 0 {
				time.Sleep(3 * time.Millisecond)
			}
			// The server may answer and close before it has read everything.
			_, _ = conn.Write(vecBytes(piece))
		}
	}()
	var out vecExchange
	var got bytes.Buffer
	read := func(limit time.Duration) (closed bool) {
		buf := make([]byte, 32<<10)
		for {
			_ = conn.SetReadDeadline(time.Now().Add(limit))
			n, err := conn.Read(buf)
			got.Write(buf[:n])
			if err != nil {
				timeout, ok := err.(net.Error)
				return !ok || !timeout.Timeout()
			}
		}
	}
	take := func() string {
		text := vecLatin1(vecDate.ReplaceAll(got.Bytes(), []byte("Date: <date>\r")))
		got.Reset()
		return text
	}
	out.Open = !read(quiet)
	<-sent
	out.Reply = take()
	if out.Open {
		_ = conn.CloseWrite()
		if !read(20 * time.Second) {
			return out, fmt.Errorf("the server keeps a connection that has ended")
		}
		out.Rest = take()
	}
	return out, nil
}

// vecSettled plays send until the server does the same twice, so that a pause of the machine is not
// taken for an answer.
func vecSettled(addr string, send []string, quiet time.Duration) (vecExchange, error) {
	last, err := vecTalk(addr, send, quiet)
	for range 5 {
		if err != nil {
			return last, err
		}
		again, err := vecTalk(addr, send, max(quiet, time.Second))
		if err != nil || again == last {
			return again, err
		}
		last = again
	}
	return last, fmt.Errorf("the server never does the same twice")
}

// vecWriter makes up the requests of a random connection.
type vecWriter struct {
	*rand.Rand
	// oddity is how often, in percent, a part of a request is unusual.
	oddity int
	id     int
}

func (w *vecWriter) chance(percent int) bool { return w.IntN(100) < percent }

func (w *vecWriter) pick(from ...string) string { return from[w.IntN(len(from))] }

// or gives the usual text or, sometimes, one of the others.
func (w *vecWriter) or(usual string, others ...string) string {
	if w.chance(w.oddity) {
		return w.pick(others...)
	}
	return usual
}

func (w *vecWriter) lineEnd() string {
	return w.or("\r\n", "\n", "\n", "\r\r\n", "\r", " \r\n", "\r\n\t\r\n", "\r\n  folded\r\n", "\n folded\n")
}

func (w *vecWriter) name(name string) string {
	return w.or(name, strings.ToLower(name), strings.ToUpper(name), name+" ", " "+name, strings.Replace(name, "-", " ", 1),
		strings.Replace(name, "-", "_", 1), name+"\t", name+"\xff")
}

func (w *vecWriter) chunked(body string) string {
	var b strings.Builder
	// The extensions of all chunks may cost too much together.
	costly := w.chance(2)
	for len(body) > 0 {
		n := 1 + w.IntN(len(body))
		if costly {
			n = min(len(body), 5+w.IntN(20))
		}
		data := body[:n]
		body = body[n:]
		size := strconv.FormatInt(int64(n), 16)
		size = w.or(size, strings.ToUpper(size), "000"+size, "0x"+size, "+"+size, " "+size, size+" ", size+"\t ", size+";a=b", size+" ;a",
			size+";a=\"\r\n\"", size+";a\rb", size+";\xff", strconv.FormatInt(int64(n+1), 16), strconv.FormatInt(int64(n-1), 16), "",
			"00000000000000000"+size, "4000000000000000", "8000000000000000", "ffffffffffffffff")
		if costly {
			size += ";" + strings.Repeat("a", w.pickInt(3800, 4000, 4080, 4090))
		}
		b.WriteString(size + w.or("\r\n", "\n", "\r", " \r\n", "\r\r\n", ""))
		b.WriteString(data + w.or("\r\n", "\n", "\r", "", "\r\n\r\n", "\n\n", " \r\n"))
	}
	last := w.or("0", "00", "0 ", "0;x=y", "", "-0", "0000000000000000", "00000000000000000", "0\t;")
	if costly {
		last += ";" + strings.Repeat("b", w.IntN(4090))
	}
	b.WriteString(last + w.or("\r\n", "\n", "\r", "", "\n\n"))
	if w.chance(25 + w.oddity) {
		for range w.IntN(3) {
			b.WriteString(w.pick("X-T: 1", "X-T:1", "Host: other", "Content-Length: 3", "Transfer-Encoding: chunked", "X T: 1", "X-T", ": 1", "",
				" X-T: 1", "X-T: \x00", "X-T: \xff", "X-T: "+strings.Repeat("t", w.pickInt(10, 2000, 4080, 4085, 4090))))
			b.WriteString(w.pick("\r\n", "\r\n", "\r\n", "\n", "\r\n more\r\n", "\r\r\n"))
		}
		b.WriteString(w.pick("\r\n", "\r\n", "\r\n", "\n", "", "\r\n\r\n", "\n\r\n", "\n\n", "\r"))
	} else {
		b.WriteString("\r\n")
	}
	return b.String()
}

func (w *vecWriter) pickInt(from ...int) int { return from[w.IntN(len(from))] }

func (w *vecWriter) request() string {
	w.id++
	method := w.or("POST", "GET", "GET", "HEAD", "PUT", "OPTIONS", "CONNECT", "PRI", "post", "", "PO\tST", "P\xd6ST", "\r\nPOST")
	target := w.or("/", "/skip", "/skip", "/skip", "*", "*", "/a?b=c", "http://other:1/x", "//", "x", "", "/%zz", "/\xfc", "/a b", "h:1")
	version := w.or("HTTP/1.1", "HTTP/1.0", "HTTP/1.0", "HTTP/1.0", "HTTP/2.0", "HTTP/1.2", "HTTP/1.10", "http/1.1", "", "HTTP/1.1 ", "HTTP/0.9", "HTTP/0.0", "HTTP/0.0")
	if w.chance(w.oddity / 2) {
		method, target = "OPTIONS", "*"
	}
	body := fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,"method":"a.b"}`, w.id)
	body += strings.Repeat(" ", w.pickInt(0, 0, 0, 1, 7, w.IntN(200)))
	if w.chance(2) {
		body += strings.Repeat(" ", 3900+w.IntN(500))
	}
	if w.chance(8) {
		body = ""
	}

	lines := []string{}
	add := func(name, value string) {
		lines = append(lines, w.name(name)+":"+w.or(" ", "", "  ", "\t", " \t ")+value)
	}
	if !w.chance(w.oddity / 2) {
		add("Host", w.or("localhost", "", "a b", "h\xe9", "localhost ", "localhost,localhost", "a/b", "[::1]:1"))
	}
	if w.chance(w.oddity / 2) {
		add("Host", "localhost")
	}
	add("Content-Type", w.or("application/json", "text/plain"))
	length := strconv.Itoa(len(body))
	sized, chunked := true, w.chance(55)
	if chunked {
		sized = w.chance(5 + w.oddity)
	} else if w.chance(5 + w.oddity) {
		sized = false
	}
	if sized {
		for range w.pickInt(1, 1, 1, 1, 1, 1, 1, 1, 1, 1+w.IntN(3)) {
			add("Content-Length", w.or(length, "+"+length, "0"+length, length+","+length, length+" ", "-1", "0x5", "99999999999999999999", "",
				length+"\xff", strconv.Itoa(len(body)+1), strconv.Itoa(max(0, len(body)-1)), "0", length+"\t", length+";"))
		}
	}
	if chunked {
		add("Transfer-Encoding", w.or("chunked", "Chunked", "CHUNKED ", "gzip, chunked", "identity", "chunked, chunked", "chunked;q=1", "", "chun\xeb",
			"chunked,", "xchunked"))
		if w.chance(w.oddity) {
			add("Transfer-Encoding", w.pick("chunked", "identity", ""))
		}
		if w.chance(5 + w.oddity) {
			add("Trailer", w.pick("X-T", "content-length", "X-T, Transfer-Encoding", "Trailer", "", " x-t ,\tContent-Length ,", "Host", "content length",
				"\xffTrailer", "trailer\xa0"))
		}
	}
	if w.chance(15 + w.oddity) {
		for range w.pickInt(1, 1, 1, 2) {
			add("Connection", w.pick("close", "close", "keep-alive", "Keep-Alive", "Close", "keep-alive, close", "close, x", "x close", "x\tclose y", "closed",
				"close\xff", "\xff, close", "close, \xff", "clo\u017fe", "keep-alive\xff", "\xff keep-alive", "", "x-close", "close;", "upgrade", "\u00a0close"))
		}
	}
	if w.chance(5 + w.oddity) {
		for range w.pickInt(1, 1, 1, 2) {
			add("Expect", w.pick("100-continue", "100-continue", "100-Continue", "x, 100-continue", "100-continue\xff", "\xff", "200-ok", "", "100-continue x"))
		}
	}
	for range w.IntN(3) {
		lines = append(lines, w.or("X-A: 1", "X-B: \xc3\xa9", "X-B: \x00", "X-B: \x7f", "X-C", ": x", "X-C:", "X-D:a:b", "X-\xe9: 1", "(: 1", "X-A:  2 "))
	}
	w.Shuffle(len(lines), func(i, j int) { lines[i], lines[j] = lines[j], lines[i] })

	var b strings.Builder
	b.WriteString(method + w.or(" ", "  ", "\t") + target + w.or(" ", "  ", "", "\t") + version + w.or("\r\n", "\n", "\r", "\r\r\n", "\r\n\r\n", " \r\n"))
	for _, line := range lines {
		b.WriteString(line + w.lineEnd())
	}
	b.WriteString(w.or("\r\n", "\n", "\r", "", "\r\r\n"))
	if chunked {
		b.WriteString(w.chunked(body))
	} else {
		b.WriteString(body)
	}
	b.WriteString(w.or("", "\r\n", "\n", "\r\n\r\n", "\n\n\n\n\n", "x", " "))
	return b.String()
}

// connection makes up some requests, breaks a few bytes and cuts the whole into pieces.
func (w *vecWriter) connection() []string {
	w.oddity = w.pickInt(0, 1, 2, 4, 10)
	var b strings.Builder
	for range 1 + w.IntN(4) {
		b.WriteString(w.request())
	}
	raw := []byte(b.String())
	if w.chance(25) {
		for range 1 + w.IntN(3) {
			at := w.IntN(len(raw))
			some := w.pick("\r", "\n", "\r\n", "\x00", " ", "\t", ":", ";", ",", "0", "\xff", "\n\n", "\r\n\r\n")
			switch w.IntN(4) {
			case 0:
				raw = slices.Delete(raw, at, min(len(raw), at+1+w.IntN(3)))
			case 1:
				raw = slices.Insert(raw, at, []byte(some)...)
			case 2:
				raw = slices.Replace(raw, at, at+1, []byte(some)...)
			default:
				end := min(len(raw), at+w.IntN(40))
				raw = slices.Insert(raw, at, bytes.Clone(raw[at:end])...)
			}
			if len(raw) == 0 {
				raw = []byte("\r\n")
			}
		}
	}
	if w.chance(5) {
		raw = raw[:1+w.IntN(len(raw))]
	}
	var cuts []int
	for range w.pickInt(0, 0, 1, 2, 3, 6) {
		at := w.IntN(len(raw))
		if next := bytes.IndexAny(raw[at:], "\r\n"); next >= 0 && w.chance(60) {
			at += next + 1
		}
		cuts = append(cuts, at)
	}
	slices.Sort(cuts)
	var send []string
	from := 0
	for _, at := range append(cuts, len(raw)) {
		if at > from {
			send = append(send, vecLatin1(raw[from:at]))
			from = at
		}
	}
	return send
}

// vecFramingPicked are the connections worth a name. Each ends with a request that shows whether
// the server found its beginning.
func vecFramingPicked() []*vecFraming {
	const (
		head = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n"
		call = `{"jsonrpc":"2.0","id":1,"method":"a.b"}`
		next = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 39\r\n\r\n" +
			`{"jsonrpc":"2.0","id":2,"method":"a.b"}`
	)
	data := fmt.Sprintf("%x\r\n%s\r\n", len(call), call)
	var out []*vecFraming
	add := func(name string, send ...string) {
		for i := range send {
			send[i] = vecLatin1([]byte(send[i]))
		}
		out = append(out, &vecFraming{Name: name, Send: send})
	}
	for _, c := range []struct{ name, end string }{
		{"no trailer", "0\r\n\r\n"},
		{"a trailer", "0\r\nX-T: 1\r\n\r\n"},
		{"an empty trailer that ends in LF", "0\r\n\n"},
		{"a trailer that ends in CRLF LF", "0\r\nX-T: 1\r\n\n"},
		{"a trailer that ends in LF LF", "0\r\nX-T: 1\n\n"},
		{"a trailer that ends in LF CRLF", "0\r\nX-T: 1\n\r\n"},
		{"a trailer with a request after LF CRLF", "0\r\nX-T: 1\n\r\nGET / HTTP/1.1\r\nHost: localhost\r\n\r\n"},
		{"a trailer with a request after CRLF LF", "0\r\nX-T: 1\r\n\nGET / HTTP/1.1\r\nHost: localhost\r\n\r\n"},
		{"a trailer line without a colon", "0\r\nX-T\r\n\r\n"},
		{"a continued trailer line", "0\r\nX-T: 1\r\n 2\r\n\r\n"},
		{"a trailer that begins with a blank", "0\r\n X-T: 1\r\n\r\n"},
		{"a trailer of 4096 bytes", "0\r\nX-T: " + strings.Repeat("t", 4096-9) + "\r\n\r\n"},
		{"a trailer of 4097 bytes", "0\r\nX-T: " + strings.Repeat("t", 4097-9) + "\r\n\r\n"},
		{"a last chunk that ends in LF", "0\n\r\n"},
		{"a last chunk with an extension", "0;a=\"b\"\r\n\r\n"},
		{"no end of the last chunk", "0\r\n"},
		{"an extra line end", "0\r\n\r\n\r\n"},
	} {
		add(c.name, head+data+c.end+next)
		add(c.name+", in two pieces", head+data+c.end, next)
	}
	add("an empty trailer that ends in LF and nothing after it", head+data+"0\r\n\n")
	// The four chunks leave 80 bytes of the 16 KiB that a body may cost on top of its data.
	costly := strings.Repeat("1;"+strings.Repeat("a", 4090)+"\r\nx\r\n", 4)
	last := "0;" + strings.Repeat("b", 100) + "\r\n"
	for _, c := range []struct{ name, end string }{
		{"no trailer", "\r\n"},
		{"a trailer", "X-T: 1\r\n\r\n"},
		{"an empty trailer that ends in LF", "\n"},
		{"a trailer that ends in LF CRLF", "X-T: 1\n\r\n"},
		{"a trailer that ends in LF LF", "X-T: 1\n\n"},
	} {
		add("a last chunk that costs too much, "+c.name, head+costly+last+c.end+next)
		add("a last chunk that costs too much, "+c.name+", in two pieces", head+costly+last+c.end, next)
	}
	add("a chunk that costs too much", head+costly+"1;"+strings.Repeat("b", 100)+"\r\nx\r\n0\r\n\r\n"+next)
	add("chunks that cost all they may", head+costly+"1;"+strings.Repeat("b", 94)+"\r\nx\r\n0\r\n\r\n"+next)
	add("chunks that cost one byte more", head+costly+"1;"+strings.Repeat("b", 95)+"\r\nx\r\n0\r\n\r\n"+next)
	add("a trailer that ends in LF LF and nothing after it", head+data+"0\r\nX-T: 1\n\n")
	for _, size := range []string{"3fffffffffffffff", "4000000000000000", "4000000000000009", "8000000000000000", "ffffffffffffffff"} {
		add("a chunk size of "+size, head+size+"\r\n"+call+"\r\n0\r\n\r\n"+next)
	}
	for _, name := range []string{"Transfer-Encoding", "content-length", "X-T, TRAILER", "X-T", "Host", "", ",", "content length"} {
		add("Trailer: "+name, strings.Replace(head, "Host:", "Trailer: "+name+"\r\nHost:", 1)+data+"0\r\n\r\n"+next)
	}
	add("Trailer: Content-Length without chunks", strings.Replace(next, "Host:", "Trailer: Content-Length\r\nHost:", 1)+next)
	add("Trailer: Content-Length and a coding that is not known",
		strings.NewReplacer("Host:", "Trailer: Content-Length\r\nHost:", "chunked", "gzip").Replace(head)+next)
	// Go reads the body of a request without a version as that of HTTP/1.1, before it refuses it.
	for _, version := range []string{"HTTP/0.0", "HTTP/0.1", "HTTP/0.9", "HTTP/1.0", "HTTP/2.0"} {
		old := func(request string) string { return strings.Replace(request, "HTTP/1.1", version, 1) + next }
		add(version, old(next))
		add(version+" without a host", old("GET / HTTP/1.1\r\n\r\n"))
		add(version+" in chunks", old(head+data+"0\r\n\r\n"))
		add(version+" with a coding that is not known", old("GET / HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n"))
		add(version+" with two codings", old("GET / HTTP/1.1\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n"))
		add(version+" with a wrong length", old("GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n"))
		add(version+" with a refused trailer", old("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\nTrailer: Content-Length\r\n\r\n0\r\n\r\n"))
		add(version+" with a refused trailer without chunks", old("POST / HTTP/1.1\r\nTrailer: Content-Length\r\n\r\n"))
	}
	add("an HTTP/2 preface", "PRI * HTTP/2.0\r\n\r\n"+next)
	add("an HTTP/2 preface with headers", "PRI * HTTP/2.0\r\nHost: localhost\r\n\r\n"+next)
	add("the rest of an HTTP/2 preface", "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
	options := "OPTIONS * HTTP/1.1\r\nHost: localhost\r\n"
	add("OPTIONS * that waits for 100 Continue", options+"Expect: 100-continue\r\nContent-Length: 4\r\n\r\nabcd"+next)
	add("OPTIONS * with half a body", options+"Content-Length: 4\r\n\r\nab")
	add("OPTIONS * with half a body, closing", options+"Connection: close\r\nContent-Length: 4\r\n\r\nab")
	add("OPTIONS * with half a body in HTTP/1.0", "OPTIONS * HTTP/1.0\r\nContent-Length: 4\r\n\r\nab")
	add("OPTIONS * with half a long body", options+"Content-Length: 5000\r\n\r\nab")
	add("OPTIONS * with most of a long body", options+"Content-Length: 5000\r\n\r\n"+strings.Repeat("a", 4097))
	add("OPTIONS * with half a chunked body", options+"Transfer-Encoding: chunked\r\n\r\n2\r\nab\r\n")
	add("OPTIONS * with a chunked body that is broken", options+"Transfer-Encoding: chunked\r\n\r\n2\r\nabc\r\n"+next)
	refused := strings.Replace(next, "/ ", "/x ", 1)
	add("a refused request with half a body", refused[:len(refused)-3])
	add("a refused request with half a body, closing", strings.Replace(refused[:len(refused)-3], "Host", "Connection: close\r\nHost", 1))
	add("a refused request with half a body in HTTP/1.0", strings.Replace(refused[:len(refused)-3], "HTTP/1.1", "HTTP/1.0", 1))
	add("a refused request with a body of 256 KiB", strings.Replace(refused, "39", "262144", 1))
	add("a refused request with a body of 256 KiB, closing", strings.NewReplacer("39", "262144", "Host", "Connection: x close\r\nHost").Replace(refused))
	add("a refused request with a body over 256 KiB, closing", strings.NewReplacer("39", "262145", "Host", "Connection: x close\r\nHost").Replace(refused))
	add("a request line without an end", "GET / HTTP/1.1")
	add("half a request line", "GET /")
	add("half a request line ending in CR", "GET / HTTP/1.1\r")
	add("a header line without an end", "GET / HTTP/1.1\r\nHost: localhost")
	add("half a header line", "GET / HTTP/1.1\r\nHo")
	add("a header line without a colon", "GET / HTTP/1.1\r\nHost\r\n")
	add("a header line that begins with a blank", "GET / HTTP/1.1\r\n Host: localhost\r\n")
	add("no end of the head", "GET / HTTP/1.1\r\nHost: localhost\r\n")
	add("only line ends", "\r\n\r\n\r\n")
	add("line ends between requests", next+"\r\n\r\n"+next+"\n\n\n\n"+next+"\n\n\n\n\n"+next)

	// A client that ends its side cancels its request, unless it has begun with the next one while
	// the first was served.
	wait := strings.Replace(next, "/ ", "/wait ", 1)
	add("the end during a request", wait)
	add("the end during a request that came with another", wait+next)
	add("the end during a request that came with a byte", wait+"x")
	add("the end during a request that a byte follows", wait, "x")
	add("the end during a request that another follows", wait, next)
	add("the end during a request that another follows in two pieces", wait, next[:9], next[9:])
	add("the end during the second request, which came with the first", next+wait)
	add("the end during the second request, which another follows", next+wait, next)
	add("the end during a request with chunks", strings.Replace(head, "/ ", "/wait ", 1)+data+"0\r\n\r\n")
	add("the end during a request with chunks that a byte follows", strings.Replace(head, "/ ", "/wait ", 1)+data+"0\r\n\r\n", "x")

	const big = "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n"
	skip := strings.Replace(big, "/", "/skip", 1)
	for _, c := range []struct{ name, send string }{
		{"nothing", ""},
		{"a whole request", next},
		{"three bytes of the next request", next + "POS"},
		{"half a request line", "GET /"},
		{"a request line without an end", "GET / HTTP/1.1"},
		{"half a header line", "GET / HTTP/1.1\r\nHo"},
		{"a header line without an end", "GET / HTTP/1.1\r\nHost: localhost"},
		{"a name that is not valid without an end", "GET / HTTP/1.1\r\nH(: localhost"},
		{"a name that is not valid", "GET / HTTP/1.1\r\nH(: localhost\r\n"},
		{"a header line that begins with a blank", "GET / HTTP/1.1\r\n Ho"},
		{"no end of the head", "GET / HTTP/1.1\r\nHost: localhost\r\n"},
		{"half a body", big + "\r\nabcd"},
		{"half a body that is not read", skip + "\r\nabcd"},
		{"half a body that is not read, closing", skip + "Connection: close\r\n\r\nabcd"},
		{"half a body and an expectation that fails", big + "Expect: x\r\n\r\nabcd"},
		{"a body that waits for 100 Continue and is not read", skip + "Expect: 100-continue\r\n\r\n"},
		{"half a chunk", head + "9\r\nabcd"},
		{"half a chunk size", head + "9"},
		{"half a trailer", head + data + "0\r\nX-T: 1\r\n"},
		{"an empty trailer that ends in LF", head + data + "0\r\n\n"},
		{"half a chunk that is not read, closing",
			strings.NewReplacer("/ ", "/skip ", "Host", "Connection: close\r\nHost").Replace(head) + "9\r\nabcd"},
	} {
		add("timeout: "+c.name, c.send)
		out[len(out)-1].Slow = &vecExchange{}
	}
	return out
}

func vecEnvInt(t *testing.T, name string, value uint64) uint64 {
	if text := os.Getenv(name); text != "" {
		n, err := strconv.ParseUint(text, 10, 64)
		vecOK(t, err)
		return n
	}
	return value
}

// TestWriteRPCHTTPFramingVectors records the named connections and RPC_VECTORS_FRAMING_CASES random
// ones, which depend on RPC_VECTORS_FRAMING_SEED only.
func TestWriteRPCHTTPFramingVectors(t *testing.T) {
	dir := os.Getenv("RPC_VECTORS_OUT")
	if dir == "" {
		t.Skip("RPC_VECTORS_OUT is not set")
	}
	seed := vecEnvInt(t, "RPC_VECTORS_FRAMING_SEED", 1)
	random := vecEnvInt(t, "RPC_VECTORS_FRAMING_CASES", 500)
	file := vecFramingFile{Source: os.Getenv("RPC_VECTORS_SOURCE"), Seed: seed, Cases: vecFramingPicked()}
	for i := range random {
		w := vecWriter{Rand: rand.New(rand.NewPCG(seed, i))}
		file.Cases = append(file.Cases, &vecFraming{Send: w.connection()})
	}

	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	e.out.Cases = []vecCase{}
	file.Chain = e.out
	cfg := rpc.DefaultConfig()
	cfg.HTTPPort = 0
	node := rpc.NewHTTPServer(cfg, e.dispatcher())
	vecOK(t, node.Start(context.Background()))
	defer func() { vecOK(t, node.Stop()) }()
	echo := func(timeout time.Duration) string {
		listener, err := net.Listen("tcp", "127.0.0.1:0")
		vecOK(t, err)
		srv := &http.Server{Handler: http.HandlerFunc(vecEcho), ReadTimeout: timeout}
		t.Cleanup(func() { _ = srv.Close() })
		go func() { _ = srv.Serve(listener) }()
		return listener.Addr().String()
	}
	patient, slow := echo(0), echo(500*time.Millisecond)

	var wg sync.WaitGroup
	slots := make(chan struct{}, 200)
	record := func(addr string, c *vecFraming, out *vecExchange, quiet time.Duration) {
		slots <- struct{}{}
		wg.Go(func() {
			defer func() { <-slots }()
			var err error
			if *out, err = vecSettled(addr, c.Send, quiet); err != nil {
				t.Errorf("%s %q: %v", c.Name, c.Send, err)
			}
		})
	}
	for _, c := range file.Cases {
		record(node.Addr(), c, &c.Node, 300*time.Millisecond)
		record(patient, c, &c.Echo, 300*time.Millisecond)
		if c.Slow != nil {
			record(slow, c, c.Slow, 2*time.Second)
		}
	}
	wg.Wait()

	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	vecOK(t, enc.Encode(file))
	vecOK(t, os.WriteFile(filepath.Join(dir, "rpc_v1_http_framing.json"), buf.Bytes(), 0o644))
	t.Logf("rpc_v1_http_framing.json: %d connections", len(file.Cases))
}
