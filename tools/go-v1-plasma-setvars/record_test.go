// Records what the program plasma-setvars of go-zenon-v1 does, for the tests of ours.
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"math/rand"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/types"
)

// The wallet that everybody knows, from the tests of the program.
const mnemonic = "abstract affair idle position alien fluid board ordinary exist afraid chapter wood wood guide sun walnut crew perfect place firm poverty model side million"

func check(err error) {
	if err != nil {
		panic(err)
	}
}

// ---------------------------------------------------------------------------------------------
// URLs and durations

// parsed is `!` and the reason, or what the program uses of the URL.
func parsed(raw string) string {
	u, err := url.Parse(raw)
	if err != nil {
		return "!" + errors.Unwrap(err).Error()
	}
	user := "-"
	if u.User != nil {
		pw, _ := u.User.Password()
		user = hex.EncodeToString([]byte(u.User.Username() + ":" + pw))
	}
	return strings.Join([]string{sanitizeURL(u), u.RequestURI(), u.Hostname(), u.Port(), user}, " ")
}

func clientError(raw string) string {
	_, err := newRPCClient(raw, time.Second)
	if err != nil {
		return err.Error()
	}
	return ""
}

// hostHeader is what an HTTP request to this URL says of the host, if there can be one.
func hostHeader(raw string) string {
	request, err := http.NewRequest(http.MethodPost, strings.TrimSpace(raw), nil)
	if err != nil || request.URL.Scheme != "http" {
		return ""
	}
	var written bytes.Buffer
	if request.Write(&written) != nil {
		return ""
	}
	return strings.Split(strings.Split(written.String(), "\r\n")[1], ": ")[1]
}

func urls() any {
	list := []string{
		"", " ", "*", "http", "http:", "http:/", "http://", "http:///", "http:///x", "http:x", "http:x:1", "http:/x", "http:?a", "http:#a",
		"//h", "//h:1/x", "/x", "/x:y", "x:y", "x/y:z", "h:1", "127.0.0.1:35997", "localhost:35997", "1http://h", "a+b-c.1://h", "ht_tp://h", ":", "://h",
		"http://h", "HTTP://H", "HtTpS://User@H:1", "https://h", "ws://h", "wss://h:1/x?y#z", "ftp://h", "unix:///s", "file:///x",
		"http://h?", "http://h/?", "http://h?a=b&c", "http://h/x?a?b", "http://h??", "http://h#", "http://h/#f", "http://h/?#", "http://h/#a#b", "http://h/#%zz", "http://h/#%41 b",
		"http://h:", "http://h:/", "http://h:0", "http://h:80", "http://h:080", "http://h:65535", "http://h:65536", "http://h:99999999999999999999", "http://h:-1", "http://h:+1", "http://h:x", "http://h:1x/", "http://h:1:2", "ws://h:1:2", "ws://h:x:2", "http://:1", "ws://:1/x",
		"http://127.0.0.1:35997", "http://127.0.0.1:35997/", " http://127.0.0.1:35997 ", "http://127.0.0.1:35997\n", "\thttp://h\r\n", "http://h /", "http://h/a b", "http:// h",
		"http://[::1]", "http://[::1]:1", "http://[::1]:1/x", "http://[::1]:", "http://[::1]x", "http://[::1", "http://::1", "ws://::1", "http://::1]", "http://a[::1]", "http://[::1]:x", "http://[fe80::1%25en0]:1/", "http://[fe80::1%25en0]", "http://[fe80::1%25en0]:/", "http://[fe80::1%25a%25b]:1/", "ws://[fe80::1%25en%200]:1/", "http://[]", "http://[]:1",
		"http://u@h", "http://u:p@h", "http://:p@h", "http://u:@h", "http://@h", "http://:@h", "http://u:p:q@h:1/x", "http://u@v@h", "http://u%40v:p%3aq@h", "http://u:p%zz@h", "http://u:p%@h", "http://u:p q@h", "http://u:p/q@h", "http://u:p?q@h", "http://u:p#q@h", "http://u:p[@h", "http://u:%ff@h", "http://alice:secret", "http://alice:s3cret/x@h", "http:alice:s3cret@h", "http:/alice:s3cret@h/x", "http://alice:s3cret?x@h", "http://alice:s3cret#x@h", "ws://alice:%s3cret@h", "ws://alice:secret@h:1/ws?k=v",
		// An "@" that ends no name and password.
		"ws://alice:s3cret:1234/x@h:1", "wss://alice:s3cret:1234?x@h", "ws://alice:1234#s3cret@h", "http://alice:1234/s3cret@h", "ws://alice:p@s3cret/x@h", "http://alice:p@s3cret:1?x@h", "alice:s3cret@h", "alice:s3cret/x@h:1", "alice:?s3cret@h", "http:?s3cret@h", "http:#s3cret@h", "http://#s3cret@h", "ftp://alice:s3cret/x@h",
		"http://bücher.example/straße?ö#ü", "http://h/%C3%BC", "http://h/%c3%bc", "http://h/%zz", "http://h/%4", "http://h/%", "http://h/%é", "http://h/a%2Fb", "http://h/a%2fb c", "http://h/!'()*[]", "http://h/;,=:@&$+", "http://h/^", "http://h/%41 ^", "http://h/../x/./y", "http://h//x",
	}
	type result struct {
		URL    string `json:"url"`
		Parsed string `json:"parsed"`
		Client string `json:"client,omitempty"`
		Host   string `json:"host,omitempty"`
	}
	var results []result
	for _, raw := range list {
		results = append(results, result{raw, parsed(raw), clientError(raw), hostHeader(raw)})
	}

	// One character at a time in each part of a URL, and as an escape.
	characters := map[string][]string{}
	for _, format := range []string{"http://h/%sx", "http://h%sx/", "http://u%s:%sx@h/", "http://h/#%sx", "http://h/?%sx", "http://[fe80::1%%25%s]/"} {
		n := strings.Count(strings.ReplaceAll(format, "%%", ""), "%s")
		for b := 0; b < 256; b++ {
			for _, c := range []string{string(rune(b)), fmt.Sprintf("%%%02x", b)} {
				raw := fmt.Sprintf(format, []any{c, c}[:n]...)
				characters[format] = append(characters[format], parsed(raw))
			}
		}
	}
	return map[string]any{"list": results, "characters": characters}
}

func durations() any {
	list := []string{
		"", "0", "+0", "-0", "-", "+", "1", "90", "90s", "1m30s", "1.5h", ".5s", "5.s", ".s", "1h2m3s4ms5us6ns", "1µs", "1μs", "1us", "-1s", "+1s", "--1s", "1 s", " 1s", "1s ", "1S", "1d", "1e3s", "0x1s", "1_0s", "1.2.3s", "0.000000001s", "0.0000000001s", "3.9999999999ns", "9223372036854775807ns", "9223372036854775808ns", "-9223372036854775808ns", "-9223372036854775809ns", "2562047h47m16.854775807s", "2562047h47m16.854775808s", "9999999999999h", "99999999999999999999ns", "0.99999999999999999999s", "0.1234567890123456789123h", "1.0000000000000000000000001m", "0s", "0h0m", "5m5m",
	}
	results := map[string]*int64{}
	for _, text := range list {
		d, err := time.ParseDuration(text)
		if err != nil {
			results[text] = nil
			continue
		}
		ns := int64(d)
		results[text] = &ns
	}
	return results
}

// ---------------------------------------------------------------------------------------------
// The bid

func bids() any {
	rng := rand.New(rand.NewSource(26))
	const max = math.MaxUint64
	capacity := pow.PostDPMaxPlasmaForAccountBlock
	bases := []uint64{0, 1, 20_999, 21_000, 52_500, 63_380, 94_500, 94_501, 100_000, 10_500_000, 10_500_001, capacity, capacity + 1, max}
	available := []uint64{0, 1, 21_000, 63_379, 63_380, 63_381, 126_760, 10_500_000, 183_275_000_000, 205_000_000_000, capacity - 1, capacity, capacity + 1, max}
	quotes := []uint64{0, 1, 63_380, 95_070_000, 126_760, 141_750_000, 141_750_001, capacity, pow.PostDPMaxDifficultyForAccountBlock, pow.PostDPMaxDifficultyForAccountBlock + 1, max}
	prices := []uint64{0, 1, 999, 1_000, 1_001, 1_100, 2_000, 1_000_000, 1_000_000_000, 4_000_000_000, 5_000_000_000, 3_313_348_059, max / 2, max}
	headrooms := []uint64{0, 1, 2, 3, 10, 1_000_000, max}
	pick := func(edges []uint64) uint64 {
		switch rng.Intn(6) {
		case 0: // Any size is as likely as any other.
			return rng.Uint64() >> rng.Intn(64)
		case 1: // Next to an edge.
			return edges[rng.Intn(len(edges))] + uint64(rng.Intn(5)) - 2
		default:
			return edges[rng.Intn(len(edges))]
		}
	}

	var lines []string
	outcomes := map[string]int{}
	add := func(base, avail, reqFused, reqDiff uint64, isDP bool, pF, pW, headroom uint64) {
		fused, diff, err := computeTxPlasmaAndDifficulty(base, avail, reqFused, reqDiff, isDP, pF, pW, headroom)
		result := fmt.Sprintf("%d %d", fused, diff)
		kind := fmt.Sprintf("dp=%v fused=%v pow=%v", isDP, fused > 0, diff > 0)
		if err != nil {
			result = err.Error()
			kind = regexp.MustCompile(`\d+`).ReplaceAllString(result, "#")
		}
		outcomes[kind]++
		// Most random numbers end in the same few refusals.
		if err != nil && outcomes[kind] > 150 {
			return
		}
		dp := 0
		if isDP {
			dp = 1
		}
		lines = append(lines, fmt.Sprintf("%d %d %d %d %d %d %d %d = %s", base, avail, reqFused, reqDiff, dp, pF, pW, headroom, result))
	}
	// Those of main_test.go.
	add(63_380, 0, 0, 0, true, 1_000, 4_000_000_000, 2)
	add(63_380, capacity, max, max, true, max, max, 2)
	add(63_380, capacity, 0, 0, true, 0, 1_000, 2)
	add(63_380, 180_000_000_000, 0, 0, true, 5_000_000_000, 1_000_000_000, 2)
	add(63_380, 205_000_000_000, max, max, true, 5_000_000_000, 1_000_000_000, 2)
	add(63_380, 210_000_000_000, max, max, true, 5_000_000_000, 1_000_000_000, 2)
	add(100_000, 0, 0, 0, false, 1_000, 1_000, 2)
	add(63_380, 0, 0, max, false, 1_000, 1_000, 2)
	for len(lines) < 2_500 {
		add(pick(bases), pick(available), pick(quotes), pick(quotes), rng.Intn(4) > 0, pick(prices), pick(prices), headrooms[rng.Intn(len(headrooms))])
	}
	return lines
}

// ---------------------------------------------------------------------------------------------
// Single calls, and what a server can answer

type call struct {
	Name string `json:"name"`
	// What the server sends for the first request, with <id>, <accept> and <long:N>, which is N times
	// the letter x. Bytes that are no text are escaped like in a Go string.
	Answer string `json:"answer"`
	// For ws: sent once the request has come.
	Frames string `json:"frames,omitempty"`
	// The server does not end the connection.
	Hold bool   `json:"hold,omitempty"`
	WS   bool   `json:"ws,omitempty"`
	URL  string `json:"url,omitempty"`
	Null bool   `json:"null,omitempty"`
	// In milliseconds, for the whole program and for one request.
	Deadline int64 `json:"deadline,omitempty"`
	Timeout  int64 `json:"timeout,omitempty"`

	Request string `json:"request"`
	Error   string `json:"error,omitempty"`
	Value   any    `json:"value,omitempty"`
}

func frame(b0 byte, payload string) string {
	n := len(payload)
	switch {
	case n < 126:
		return string([]byte{b0, byte(n)}) + payload
	case n < 65536:
		return string([]byte{b0, 126, byte(n >> 8), byte(n)}) + payload
	default:
		var length [8]byte
		binary.BigEndian.PutUint64(length[:], uint64(n))
		return string([]byte{b0, 127}) + string(length[:]) + payload
	}
}

func ok(body string) string {
	return fmt.Sprintf("HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s", len(strings.ReplaceAll(body, "<id>", "1")), body)
}

func calls() []call {
	const good = `{"jsonrpc":"2.0","id":<id>,"result":{"version":2,"height":7}}`
	// In a frame, which has the length of its text: the first request of a client has id 1.
	const first = `{"jsonrpc":"2.0","id":1,"result":{"version":2,"height":7}}`
	const upgrade = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: <accept>\r\n\r\n"
	plain := func(name, body string) call { return call{Name: name, Answer: ok(body)} }
	raw := func(name, answer string) call { return call{Name: name, Answer: answer} }
	ws := func(name, frames string) call { return call{Name: name, WS: true, Answer: upgrade, Frames: frames} }
	shake := func(name, answer string) call { return call{Name: name, WS: true, Answer: answer} }
	return []call{
		// The envelope and what is in it.
		plain("result", good),
		plain("keys_fold", `{"ID":<id>,"RESULT":{"Version":2,"HEIGHT":7,"other":[1,{}]}}`),
		plain("last_key_wins", `{"id":5,"id":<id>,"result":1,"result":{"height":1,"height":7}}`),
		plain("missing_id", `{"jsonrpc":"2.0","result":{"height":7}}`),
		plain("null_id", `{"id":null,"result":{"height":7}}`),
		plain("null_id_with_error", `{"id":null,"error":{"code":-32600,"message":"no"}}`),
		plain("other_id", `{"id":100,"result":{"height":7}}`),
		plain("next_id", `{"id":2,"result":{"height":7}}`),
		plain("other_id_with_error", `{"id":100,"error":{"code":-32000,"message":"boom"}}`),
		plain("text_id", `{"id":"<id>","result":{"height":7}}`),
		plain("float_id", `{"id":1.0,"result":{"height":7}}`),
		plain("array_id", `{"id": [1, 2] ,"result":{"height":7}}`),
		plain("error", `{"id":<id>,"error":{"code":-32601,"message":"the method x does not exist/is not available"}}`),
		plain("error_and_result", `{"id":<id>,"result":{"height":7},"error":{"code":1,"message":"both"}}`),
		plain("error_null", `{"id":<id>,"result":{"height":7},"error":null}`),
		plain("error_empty", `{"id":<id>,"error":{}}`),
		plain("error_text", `{"id":<id>,"error":"text"}`),
		plain("error_code_text", `{"id":<id>,"error":{"code":"x","message":"m"}}`),
		plain("error_code_big", `{"id":<id>,"error":{"code":9223372036854775808,"message":"m"}}`),
		plain("error_message_number", `{"id":<id>,"error":{"code":1,"message":5}}`),
		plain("no_result", `{"id":<id>}`),
		plain("null_result", `{"id":<id>,"result":null}`),
		{Name: "no_result_allowed", Null: true, Answer: ok(`{"id":<id>}`)},
		{Name: "null_result_allowed", Null: true, Answer: ok(`{"id":<id>,"result": null }`)},
		{Name: "error_with_null_allowed", Null: true, Answer: ok(`{"id":<id>,"result":null,"error":{"code":-32000,"message":"account not found"}}`)},
		plain("result_text", `{"id":<id>,"result":"text"}`),
		plain("result_array", `{"id":<id>,"result":[]}`),
		plain("result_version_text", `{"id":<id>,"result":{"version":"2","height":7}}`),
		plain("result_height_negative", `{"id":<id>,"result":{"height":-7}}`),
		plain("result_height_float", `{"id":<id>,"result":{"height":7.5}}`),
		plain("result_height_exponent", `{"id":<id>,"result":{"height":1e3}}`),
		plain("result_height_big", `{"id":<id>,"result":{"height":18446744073709551616}}`),
		plain("result_hash_number", `{"id":<id>,"result":{"hash":5}}`),
		plain("result_null_members", `{"id":<id>,"result":{"hash":null,"height":null,"version":3}}`),
		plain("batch", `[{"id":<id>,"result":{}}]`),
		plain("not_an_object", `7`),
		plain("null", `null`),
		plain("empty_body", ``),
		plain("spaces", " \r\n\t "),
		plain("page", "<html><body>502 Bad Gateway</body></html>"),
		plain("cut_off_in_a_literal", `{"id":<id>,"result":n`),
		plain("cut_off_in_a_number", `{"id":<id>,"result":-`),
		plain("cut_off_in_a_fraction", `{"id":<id>,"result":1.`),
		plain("cut_off_in_an_exponent", `{"id":<id>,"result":1e+`),
		plain("cut_off_after_a_number", `{"id":<id>,"result":1`),
		plain("cut_off_in_a_string", `{"id":<id>,"result":"a`),
		plain("cut_off_in_an_escape", `{"id":<id>,"result":"\`),
		plain("cut_off_in_a_code_point", `{"id":<id>,"result":"\u12`),
		plain("cut_off", `{"id":<id>,"result":{"height"`),
		plain("two_values", good+good),
		plain("trailing_comma", `{"id":<id>,}`),
		plain("long_page", "<<long:300>"),
		plain("umlaut_at_the_cut", "x<long:198>üyz"),
		plain("quotes_and_controls", "\"\\\x01\x7f\n\u00ad\u200b"),
		plain("not_utf8", "{\"id\":<id>,\"result\":{\"hash\":\"\xff\"}} \xfe"),
		plain("not_utf8_in_a_text", "{\"id\":<id>,\"result\":{\"hash\":\"a\xffb\"}}"),
		plain("deep", strings.Repeat("[", 10_001)),

		// HTTP.
		raw("status_401", "HTTP/1.1 401 Unauthorized\r\nContent-Length: 7\r\n\r\ndenied\n"),
		raw("status_500_with_error", "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 16\r\n\r\n{\"error\":\"boom\"}"),
		raw("status_503_long", "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 201\r\n\r\n<long:201>"),
		raw("status_503_just", "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 200\r\n\r\n<long:200>"),
		raw("status_204", "HTTP/1.1 204 No Content\r\n\r\n"),
		raw("status_201", "HTTP/1.1 201 Created\r\nContent-Length: 30\r\n\r\n{\"id\":1,\"result\":{\"height\":7}}"),
		raw("status_304", "HTTP/1.1 304 Not Modified\r\n\r\n"),
		raw("status_300_without_location", "HTTP/1.1 308 Permanent Redirect\r\nContent-Length: 2\r\n\r\nxx"),
		raw("status_without_text", "HTTP/1.1 418\r\nContent-Length: 0\r\n\r\n"),
		raw("continue_first", "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\n"+ok(good)),
		raw("until_the_end", "HTTP/1.1 200 OK\r\n\r\n"+strings.ReplaceAll(good, "<id>", "1")),
		raw("http_1_0", "HTTP/1.0 200 OK\r\n\r\n"+strings.ReplaceAll(good, "<id>", "1")),
		raw("bare_newlines", "HTTP/1.1 200 OK\nContent-Length: 30\n\n{\"id\":1,\"result\":{\"height\":7}}"),
		raw("chunked", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n{\"id\":1,\"result\"\r\nE;x=y\r\n:{\"height\":7}}\r\n0\r\n\r\n"),
		raw("chunked_with_trailer", "HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\nContent-Length: 5\r\n\r\n1e \r\n{\"id\":1,\"result\":{\"height\":7}}\r\n0\r\nX: y\r\n\r\n"),
		raw("chunked_cut_off", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n{\"id\":1"),
		raw("chunked_cut_off_after_a_chunk", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n"),
		raw("chunked_without_an_end", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n"),
		raw("chunked_bad_length", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nxyz\r\n{}\r\n0\r\n\r\n"),
		raw("chunked_empty_length", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\r\n{}\r\n0\r\n\r\n"),
		raw("chunked_long_length", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10000000000000000\r\n{}\r\n0\r\n\r\n"),
		raw("chunked_bad_end", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}xx0\r\n\r\n"),
		raw("chunked_bare_newline", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\n{}\r\n0\r\n\r\n"),
		raw("chunked_early_return", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\rx\r\n{}\r\n0\r\n\r\n"),
		raw("chunked_long_line", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;<long:5000>\r\n{}\r\n0\r\n\r\n"),
		raw("chunked_much_beside_the_data", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"+strings.Repeat("1;<long:4000>\r\n \r\n", 5)+"0\r\n\r\n"),
		raw("chunked_bad_trailer", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\nX\r\n\r\n"),
		raw("chunked_long_trailer", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\nX: <long:5000>\r\n\r\n"),
		raw("chunked_just_4_mib", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3ffffe\r\n{\"id\":1,\"result\":{\"hash\":\"<long:4194264>\",\"height\":7\r\n2\r\n}}\r\n0\r\n\r\n"),
		raw("chunked_more_than_4_mib", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3fffff\r\n{\"id\":1,\"result\":{\"hash\":\"<long:4194265>\",\"height\":7\r\n2\r\n}}\r\n0\r\n\r\n"),
		{Name: "chunked_4_mib_without_the_end_of_the_chunk", Hold: true, Answer: "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n400000\r\n{\"id\":1,\"result\":{\"hash\":\"<long:4194264>\",\"height\":7}}"},
		raw("chunked_length_with_blanks_and_tabs", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1e\t \t\r\n{\"id\":1,\"result\":{\"height\":7}}\r\n0\t\r\n\r\n"),
		raw("chunked_length_with_a_form_feed", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1e\f\r\n{\"id\":1,\"result\":{\"height\":7}}\r\n0\r\n\r\n"),
		raw("chunked_length_with_a_blank_before_an_extension", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1e ;x\r\n{\"id\":1,\"result\":{\"height\":7}}\r\n0\r\n\r\n"),
		// 100 bytes less than the headers may have, and then a trailer of more than that.
		raw("chunked_with_a_trailer_after_long_headers", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nX: <long:10485608>\r\n\r\n1e\r\n{\"id\":1,\"result\":{\"height\":7}}\r\n0\r\nX: <long:200>\r\n\r\n"),
		raw("chunked_in_an_old_answer", "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"),
		raw("other_encoding", "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n"),
		raw("two_encodings", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n"),
		raw("body_too_short", "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"id\":1"),
		raw("body_too_long", "HTTP/1.1 200 OK\r\nContent-Length: 30\r\n\r\n{\"id\":1,\"result\":{\"height\":7}}xxx"),
		raw("bad_length", "HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n"),
		raw("negative_length", "HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n"),
		raw("empty_length", "HTTP/1.1 200 OK\r\nContent-Length:\r\n\r\n"),
		raw("two_lengths", "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n"),
		raw("same_length_twice", "HTTP/1.1 200 OK\r\nContent-Length: 30\r\ncontent-length: 30\r\n\r\n{\"id\":1,\"result\":{\"height\":7}}"),
		raw("nothing", ""),
		raw("garbage", "garbage"),
		raw("garbage_with_a_space", "SSH-2.0-x y\r\n"),
		raw("cut_off_status", "HTTP/1.1 200"),
		raw("bad_status", "HTTP/1.1 20 OK\r\n\r\n"),
		raw("sign_in_the_status", "HTTP/1.1  +20  OK \r\nContent-Length: 0\r\n\r\n"),
		raw("text_for_a_status", "HTTP/1.1 abc OK\r\n\r\n"),
		raw("bad_version", "HTTP/x.1 200 OK\r\n\r\n"),
		raw("http_2", "HTTP/2.0 200 OK\r\nContent-Length: 30\r\n\r\n{\"id\":1,\"result\":{\"height\":7}}"),
		raw("cut_off_headers", "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n"),
		raw("header_without_colon", "HTTP/1.1 200 OK\r\nContent-Length\r\n\r\n"),
		raw("header_starts_with_a_space", "HTTP/1.1 200 OK\r\n Content-Length: 5\r\n\r\n"),
		raw("header_starts_with_a_space_and_is_long", "HTTP/1.1 200 OK\r\n <long:80>\r\n\r\n"),
		raw("header_with_a_bad_name", "HTTP/1.1 200 OK\r\nContent(Length: 5\r\n\r\n"),
		raw("header_without_a_name", "HTTP/1.1 200 OK\r\n: 5\r\n\r\n"),
		raw("header_with_a_bad_value", "HTTP/1.1 200 OK\r\nX: a\x01b\r\n\r\n"),
		raw("header_with_a_bad_value_and_a_long_name", "HTTP/1.1 200 OK\r\nconTent-LENGTH: \x01\r\n\r\n"),
		raw("header_with_a_bad_value_and_a_space_in_the_name", "HTTP/1.1 200 OK\r\nconTent LENGTH: \x01\r\n\r\n"),
		raw("header_on_two_lines", "HTTP/1.1 200 OK\r\nContent-Length:\r\n  30\r\n\r\n{\"id\":1,\"result\":{\"height\":7}}"),
		raw("header_with_a_space_before_the_colon", "HTTP/1.1 200 OK\r\nContent-Length : 30\r\n\r\n{\"id\":1,\"result\":{\"height\":7}}"),
		raw("long_headers", "HTTP/1.1 200 OK\r\nX: <long:10485760>\r\n\r\n"),
		raw("just_4_mib", "HTTP/1.1 200 OK\r\nContent-Length: 4194304\r\n\r\n{\"id\":1,\"result\":{\"hash\":\"<long:4194264>\",\"height\":7}}"),
		raw("more_than_4_mib", "HTTP/1.1 200 OK\r\nContent-Length: 4194305\r\n\r\n{\"id\":1,\"result\":{\"hash\":\"<long:4194265>\",\"height\":7}}"),
		{Name: "silent_until_the_deadline", Hold: true, Deadline: 200},
		{Name: "silent_until_the_timeout", Hold: true, Timeout: 200},
		{Name: "stops_in_the_headers_until_the_deadline", Hold: true, Deadline: 200, Answer: "HTTP/1.1 200 OK\r\nConte"},
		{Name: "stops_in_the_body_until_the_deadline", Hold: true, Deadline: 200, Answer: "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{"},
		{Name: "stops_in_the_body_until_the_timeout", Hold: true, Timeout: 200, Answer: "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{"},
		{Name: "nobody_there", URL: "http://<closed>/x?y=z#f"},
		{Name: "nobody_there_with_a_password", URL: "http://alice:s3cret@<closed>"},
		{Name: "password_goes_with_the_request", URL: "http://alice:s3%20cret@<address>/a%20b?c=d#e", Answer: ok(good)},
		{Name: "name_goes_with_the_request", URL: "http://alice@<address>", Answer: ok(good)},
		{Name: "space_before_the_url", URL: " http://<address>", Answer: ok(good)},
		{Name: "space_after_the_url", URL: "http://<address> ", Answer: ok(good)},
		{Name: "space_after_the_path", URL: "http://<address>/x ", Answer: ok(good)},
		{Name: "newline_after_the_url", URL: "http://bob:pw@<address>\n", Answer: ok(good)},
		{Name: "nobody_there_with_quotes_in_the_url", URL: "http://<closed>/?a=\"b\"\\\u00ad"},
		{Name: "space_before_a_url_with_quotes", URL: " http://<address>/?a=\"b\"\\"},
		{Name: "bracket_in_the_host", URL: "http://a]b"},
		{Name: "bracket_in_the_host_and_a_port", URL: "http://a]b:1/x"},
		{Name: "port_out_of_range", URL: "http://127.0.0.1:65536"},
		{Name: "port_far_out_of_range", URL: "http://127.0.0.1:99999999999999999999"},

		// WebSocket.
		ws("ws_text", frame(0x81, first)),
		ws("ws_binary", frame(0x82, first)),
		ws("ws_unknown_opcode", frame(0x83, first)),
		ws("ws_reserved_bits", frame(0xf1, first)),
		ws("ws_fragments", frame(0x01, first[:20])+frame(0x89, "ping")+frame(0x00, first[20:40])+frame(0x8a, "")+frame(0x80, first[40:])),
		ws("ws_unknown_control", frame(0x8b, "x")+frame(0x81, first)),
		ws("ws_continuation_first", frame(0x80, first)),
		ws("ws_masked", string([]byte{0x81, 0x80 | 5, 1, 2, 3, 4, 'x' ^ 1, 'y' ^ 2, 'z' ^ 3, 'v' ^ 4, 'w' ^ 1})),
		ws("ws_medium", frame(0x81, `{"id":1,"result":{"hash":"<long:300>"}}`)[:0]+string([]byte{0x81, 126, 1, 82})+`{"id":1,"result":{"hash":"<long:300>","height":7}}`),
		ws("ws_empty", frame(0x81, "")),
		ws("ws_close", frame(0x88, "\x03\xe8bye")),
		ws("ws_nothing", ""),
		ws("ws_cut_off_header", "\x81"),
		ws("ws_cut_off_length", "\x81\x7e\x01"),
		ws("ws_cut_off_long_length", "\x81\x7f\x00\x00"),
		ws("ws_cut_off_payload", "\x81\x05ab"),
		ws("ws_no_payload", "\x81\x05"),
		ws("ws_cut_off_mask", "\x81\x85\x01"),
		ws("ws_long_ping", "\x89\x7e\x00\x7e<long:126>"),
		ws("ws_too_large", "\x81\x7f\x00\x00\x00\x00\x00\x40\x00\x01"),
		ws("ws_far_too_large", "\x81\x7f\xff\xff\xff\xff\xff\xff\xff\xff"),
		ws("ws_too_large_together", "\x01\x7f\x00\x00\x00\x00\x00\x3f\xff\xff<long:4194303>\x80\x02xx"),
		ws("ws_just_4_mib", "\x01\x7f\x00\x00\x00\x00\x00\x3f\xff\xff<long:4194303>\x80\x01x"),
		ws("ws_error", frame(0x81, `{"id":1,"error":{"code":-32000,"message":"boom"}}`)),
		shake("ws_status_200", "HTTP/1.1 200 OK 101\r\nContent-Length: 0\r\n\r\n"),
		shake("ws_status_403", "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"),
		shake("ws_no_upgrade", "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: <accept>\r\n\r\n"),
		shake("ws_other_upgrade", "HTTP/1.1 101 Switching Protocols\r\nUpgrade: h2c\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: <accept>\r\n\r\n"),
		shake("ws_no_connection", "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: <accept>\r\n\r\n"),
		shake("ws_no_accept", "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"),
		shake("ws_wrong_accept", "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: wrong \r\n\r\n"),
		shake("ws_no_answer", ""),
		shake("ws_garbage", "garbage\r\n"),
		shake("ws_bad_header", "HTTP/1.1 101 Switching Protocols\r\nUpgrade\r\n\r\n"),
		{Name: "ws_tokens", WS: true, Answer: "HTTP/1.1 101\r\nupgrade: h2c, WebSocket\r\nconnection: keep-alive\r\nConnection: x ,\tUPGRADE\r\nsec-websocket-accept:   <accept>  \r\n\r\n", Frames: frame(0x81, first)},
		{Name: "ws_silent", WS: true, Hold: true, Deadline: 200},
		{Name: "ws_stops_in_the_status_until_the_deadline", WS: true, Hold: true, Deadline: 200, Answer: "HTTP/1.1"},
		{Name: "ws_stops_in_the_headers_until_the_deadline", WS: true, Hold: true, Deadline: 200, Answer: "HTTP/1.1 101 Switching Protocols\r\nConn"},
		{Name: "ws_silent_after_the_handshake", WS: true, Hold: true, Deadline: 200, Answer: upgrade},
		{Name: "ws_nobody_there", URL: "ws://alice:s3cret@<closed>/x"},
		{Name: "ws_password_goes_with_the_request", URL: "ws://alice:s3%20cret@<address>/a%20b?c=d#e", Answer: upgrade, Frames: frame(0x81, first)},
		{Name: "ws_name_goes_with_the_request", URL: "WS://alice@<address>", Answer: upgrade, Frames: frame(0x81, first)},
		{Name: "ws_bracket_in_the_host", URL: "ws://a]b"},
		{Name: "ws_two_colons_in_the_host", URL: "ws://a:1:2"},
		{Name: "ws_port_out_of_range", URL: "ws://127.0.0.1:65536"},
	}
}

var (
	long       = regexp.MustCompile(`<long:(\d+)>`)
	wsKey      = regexp.MustCompile(`Sec-WebSocket-Key: (\S+)`)
	requestID  = regexp.MustCompile(`"id":(\d+)`)
	bodyLength = regexp.MustCompile(`Content-Length: (\d+)`)
)

func fill(text, id, accept string) []byte {
	text = strings.NewReplacer("<id>", id, "<accept>", accept).Replace(text)
	return []byte(long.ReplaceAllStringFunc(text, func(m string) string {
		n, err := strconv.Atoi(long.FindStringSubmatch(m)[1])
		check(err)
		return strings.Repeat("x", n)
	}))
}

// readHead reads until the empty line.
func readHead(r *bufio.Reader) (string, error) {
	var head strings.Builder
	for {
		line, err := r.ReadString('\n')
		head.WriteString(line)
		if err != nil || line == "\r\n" {
			return head.String(), err
		}
	}
}

// readFrame reads a frame of the client.
func readFrame(r *bufio.Reader) (byte, []byte, error) {
	var h [2]byte
	if _, err := io.ReadFull(r, h[:]); err != nil {
		return 0, nil, err
	}
	if h[1]&0x80 == 0 {
		panic("not masked")
	}
	n := uint64(h[1] & 0x7f)
	if size := map[uint64]int{126: 2, 127: 8}[n]; size > 0 {
		var b [8]byte
		if _, err := io.ReadFull(r, b[8-size:]); err != nil {
			return 0, nil, err
		}
		n = binary.BigEndian.Uint64(b[:])
	}
	payload := make([]byte, 4+n)
	if _, err := io.ReadFull(r, payload); err != nil {
		return 0, nil, err
	}
	mask := payload[:4]
	payload = payload[4:]
	for i := range payload {
		payload[i] ^= mask[i&3]
	}
	return h[0], payload, nil
}

// closing ends the connection so that everything sent before arrives.
func closing(conn net.Conn) {
	_ = conn.(*net.TCPConn).CloseWrite()
	_, _ = io.Copy(io.Discard, conn)
	_ = conn.Close()
}

func record(c call) call {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	check(err)
	defer listener.Close()
	address := listener.Addr().String()
	gone, err := net.Listen("tcp", "127.0.0.1:0")
	check(err)
	closed := gone.Addr().String()
	check(gone.Close())

	request := make(chan string, 1)
	accept := make(chan string, 1)
	stop := make(chan struct{})
	go func() {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		r := bufio.NewReader(conn)
		head, err := readHead(r)
		if err != nil {
			request <- "!" + head
			return
		}
		got := head
		if key := wsKey.FindStringSubmatch(head); key != nil {
			got = strings.Replace(got, key[1], "<key>", 1)
			accept <- expectedWSAccept(key[1])
			_, _ = conn.Write(fill(c.Answer, "", expectedWSAccept(key[1])))
			if c.Answer == "" && !c.Hold {
				// It goes without a word.
			} else if b0, payload, err := readFrame(r); err == nil {
				got += fmt.Sprintf("<%02x>%s", b0, payload)
				id := requestID.FindStringSubmatch(string(payload))[1]
				_, _ = conn.Write(fill(c.Frames, id, ""))
			}
			// The pongs and the end.
			if c.Frames != "" && !c.Hold {
				_ = conn.(*net.TCPConn).CloseWrite()
				for {
					b0, payload, err := readFrame(r)
					if err != nil {
						break
					}
					got += fmt.Sprintf("<%02x>%s", b0, payload)
				}
			}
			request <- got
		} else {
			n, err := strconv.Atoi(bodyLength.FindStringSubmatch(head)[1])
			check(err)
			body := make([]byte, n)
			_, err = io.ReadFull(r, body)
			check(err)
			request <- got + string(body)
			_, _ = conn.Write(fill(c.Answer, requestID.FindStringSubmatch(string(body))[1], ""))
		}
		if c.Hold {
			<-stop
		}
		closing(conn)
	}()

	raw := c.URL
	if raw == "" {
		raw = map[bool]string{false: "http://<address>", true: "ws://<address>"}[c.WS]
	}
	raw = strings.NewReplacer("<address>", address, "<closed>", closed).Replace(raw)
	timeout := time.Minute
	if c.Timeout > 0 {
		timeout = time.Duration(c.Timeout) * time.Millisecond
	}
	client, err := newRPCClient(raw, timeout)
	check(err)
	// Otherwise Go keeps the connection.
	client.http.Transport = &http.Transport{DisableKeepAlives: false}
	defer client.http.CloseIdleConnections()
	ctx := context.Background()
	if c.Deadline > 0 {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, time.Duration(c.Deadline)*time.Millisecond)
		defer cancel()
	}
	var out frontierMomentumResp
	err = client.call(ctx, "a.method", []any{"param", 1}, &out, c.Null)
	client.http.CloseIdleConnections()
	close(stop)
	if err != nil {
		_, port, _ := net.SplitHostPort(address)
		text := strings.NewReplacer(address, "<address>", closed, "<closed>", ":"+port, ":<port>").Replace(err.Error())
		select {
		case want := <-accept:
			text = strings.ReplaceAll(text, want, "<accept>")
		default:
		}
		c.Error = regexp.MustCompile(`127\.0\.0\.1:\d+->`).ReplaceAllString(text, "<local>->")
	} else if len(out.Hash) > 1000 {
		c.Value = map[string]any{"hash": len(out.Hash), "height": out.Height}
	} else {
		c.Value = out
	}
	select {
	case got := <-request:
		c.Request = strings.ReplaceAll(got, address, "<address>")
	case <-time.After(time.Second):
	}
	// JSON has no bytes.
	for _, text := range []*string{&c.Answer, &c.Frames} {
		quoted := strconv.QuoteToASCII(*text)
		*text = quoted[1 : len(quoted)-1]
	}
	return c
}

// ---------------------------------------------------------------------------------------------
// The program with the script of a node

type scenario struct {
	Name string   `json:"name"`
	Args []string `json:"args"`
	// Which variables the environment has.
	Env   map[string]string `json:"env,omitempty"`
	Files map[string]string `json:"files,omitempty"`
	Mode  uint32            `json:"mode,omitempty"`
	// For each method one answer after the other, and the last one again and again. An answer is the
	// rest of the envelope, after the id.
	Node map[string][]string `json:"node,omitempty"`

	Code     int      `json:"code"`
	Stdout   string   `json:"stdout"`
	Stderr   string   `json:"stderr"`
	Requests []string `json:"requests,omitempty"`
}

const (
	frontier  = "ledger.getFrontierMomentum"
	account   = "ledger.getFrontierAccountBlock"
	block     = "ledger.getAccountBlockByHash"
	publish   = "ledger.publishRawTransaction"
	variables = "embedded.plasma.getVariables"
	quote     = "embedded.plasma.getRequiredPoWForAccountBlock"
)

func result(json string) string { return `"result":` + json }
func failure(message string) string {
	return fmt.Sprintf(`"error":{"code":-32000,"message":%q}`, message)
}

func momentum(chain, height, version, pF, pW uint64) string {
	hash := types.Hash{byte(height), 0xab}
	return result(fmt.Sprintf(`{"version":%d,"chainIdentifier":%d,"hash":"%s","height":%d,"nextFusionPrice":%d,"nextWorkPrice":%d}`, version, chain, hash, height, pF, pW))
}

func vars(profile string) string {
	v := Profiles[profile]
	return result(fmt.Sprintf(`{"MaxBasePlasmaInMomentum":%d,"FusedPlasmaTarget":%d,"PowPlasmaTarget":%d,"MaxPriceChangePercent":%d,"PriceChangeDenominator":%d}`,
		v.MaxBasePlasmaInMomentum, v.FusedPlasmaTarget, v.PowPlasmaTarget, v.MaxPriceChangePercent, v.PriceChangeDenominator))
}

func plasmaQuote(available, base, difficulty, fused uint64) string {
	return result(fmt.Sprintf(`{"availablePlasma":%d,"basePlasma":%d,"requiredDifficulty":%d,"requiredFusedPlasma":%d}`, available, base, difficulty, fused))
}

// node is a node with a devnet that has the default variables. The changes come in pairs of a method
// and its answers.
func node(changes ...any) map[string][]string {
	script := map[string][]string{
		frontier:  {momentum(69, 10, 2, 1000, 1000)},
		variables: {vars("default"), vars("stress")},
		account:   {result(fmt.Sprintf(`{"hash":"%s","height":4}`, types.Hash{0xcc}))},
		quote:     {plasmaQuote(1_000_000, 63_380, 0, 63_380)},
		publish:   {result("null")},
		block:     {result(`{"hash":"x","height":5,"confirmationDetail":{"numConfirmations":1}}`)},
	}
	for i := 0; i < len(changes); i += 2 {
		script[changes[i].(string)] = changes[i+1].([]string)
	}
	return script
}

func scenarios() []scenario {
	words := map[string]string{"WORDS": mnemonic}
	send := func(name string, script map[string][]string, args ...string) scenario {
		return scenario{Name: name, Env: words, Node: script, Args: append([]string{"-rpc", "<url>", "-mnemonic-env", "WORDS", "-index", "2"}, args...)}
	}
	get := func(name string, script map[string][]string, args ...string) scenario {
		return scenario{Name: name, Node: script, Args: append([]string{"-rpc", "<url>"}, args...)}
	}
	// With a key file, a password and a wallet that could be anything.
	key := func(name string, env, files map[string]string, args ...string) scenario {
		return scenario{Name: name, Env: env, Files: files, Node: node(), Args: append([]string{"-rpc", "<url>", "-dry-run"}, args...)}
	}
	files := func(pairs ...string) map[string]string {
		m := map[string]string{"key.json": "<good>"}
		for i := 0; i < len(pairs); i += 2 {
			m[pairs[i]] = pairs[i+1]
		}
		return m
	}
	password := map[string]string{"ZNN_KEYFILE_PASSWORD": "devnet"}
	flags := func(name string, args ...string) scenario { return scenario{Name: name, Args: args} }

	list := []scenario{
		// Without a node.
		flags("help", "-h"),
		flags("help_long", "--help"),
		flags("unknown_flag", "-nosuch"),
		flags("bad_syntax", "---x"),
		flags("missing_value", "-rpc"),
		flags("bad_bool", "-get=maybe"),
		flags("bad_uint64", "-max-base", "-1"),
		flags("big_uint64", "-max-base=18446744073709551616"),
		flags("bad_uint", "-index", "x"),
		flags("big_uint", "-index", "18446744073709551616"),
		flags("bad_duration", "-timeout", "90"),
		flags("positional", "-wait", "false", "-chain-id", "73404"),
		flags("positional_one", "x"),
		flags("positional_empty", "-get", "", "[a b]"),
		flags("index_above_uint32", "-index", "4294967296"),
		flags("index_above_uint32_before_the_url", "-rpc", "ftp://x", "-index", "4294967298"),
		flags("positional_before_the_index", "-index", "4294967298", "x"),
		flags("scheme", "-rpc", "ftp://alice:s3cret@x"),
		flags("no_scheme", "-rpc", "127.0.0.1:35997"),
		flags("empty_url", "-rpc", ""),
		flags("no_host", "-rpc", "http:///x?y"),
		flags("no_host_with_a_password", "-rpc", "http://alice:s3cret@"),
		flags("password_as_the_port", "-rpc", "http://alice:s3cret"),
		flags("last_flag_wins", "-rpc", "http://x", "-rpc=ftp://y", "-timeout=1h", "-index=4294967295", "-get"),

		// Only asking.
		get("get", node(), "-get"),
		get("get_on_mainnet", node(frontier, []string{momentum(1, 5_000_000, 1, 0, 0)}), "-get"),
		get("get_before_the_spork", node(frontier, []string{momentum(69, 10, 1, 7, 8)}), "-get"),
		get("get_with_prices", node(frontier, []string{momentum(69, 10, 3, 1234, 5678)}), "-get", "-dry-run", "-chain-id", "69"),
		get("get_ignores_the_target", node(), "-get", "-profile", "nosuch", "-max-pct", "0"),
		get("get_odd_variables", node(variables, []string{result(`{"MaxBasePlasmaInMomentum":18446744073709551615,"FusedPlasmaTarget":10499,"PowPlasmaTarget":31500,"MaxPriceChangePercent":255}`)}), "-get"),
		get("get_other_odd_variables", node(variables, []string{result(`{"MaxBasePlasmaInMomentum":73500,"FusedPlasmaTarget":52500,"PowPlasmaTarget":220499,"PriceChangeDenominator":0}`)}), "-get"),
		get("get_percent_too_big", node(variables, []string{result(`{"MaxPriceChangePercent":256}`)}), "-get"),
		get("get_wrong_chain", node(), "-get", "-chain-id", "73404"),
		get("get_no_momentum", node(frontier, []string{failure("node is starting")}), "-get"),
		get("get_null_momentum", node(frontier, []string{result("null")}), "-get"),
		get("get_no_variables", node(variables, []string{failure("no plasma")}), "-get"),
		get("get_zero_timeout", node(), "-get", "-timeout", "0"),
		get("get_negative_timeout", node(), "-get", "-timeout", "-5s"),
		get("get_deadline_is_over", node(), "-get", "-timeout", "1ns"),
		get("get_deadline_is_over_on_a_websocket", node(), "-get", "-timeout", "1ns", "-rpc", "<ws>"),
		get("get_password_in_the_url", node(), "-get", "-rpc", "http://alice:s3cret@<address>/"),
		get("get_error_with_a_password_in_the_url", node(frontier, []string{failure("no")}), "-get", "-rpc", "http://alice:s3cret@<address>/"),

		// The target.
		get("already_there", node(), "-profile", "default"),
		get("already_there_with_overrides", node(), "-profile", "flat", "-max-base", "4200000", "-fused-target", "1050000"),
		get("already_there_on_a_dry_run", node(), "-profile", "default", "-dry-run"),
		get("unknown_profile", node(), "-profile", "no\"such"),
		get("empty_profile", node(), "-profile", ""),
		get("odd_profile", node(), "-profile", " DEFAULT\t"),
		get("percent_zero", node(), "-max-pct", "0"),
		get("percent_101", node(), "-max-pct", "101"),
		get("percent_266", node(), "-max-pct", "266"),
		get("denominator_zero", node(), "-denom", "0"),
		get("denominator_101", node(), "-denom", "101"),
		get("percent_before_denominator", node(), "-denom", "0", "-max-pct", "0"),
		get("profile_before_percent", node(), "-profile", "x", "-max-pct", "0"),
		get("max_base_zero", node(), "-max-base", "0"),
		get("max_base_too_low", node(), "-max-base", "209999", "-fused-target", "1", "-pow-target", "1"),
		get("max_base_too_high", node(), "-max-base", "2100000001"),
		get("fused_zero", node(), "-fused-target", "0"),
		get("pow_zero", node(), "-pow-target", "0"),
		get("targets_above_max_base", node(), "-fused-target", "25000000", "-pow-target", "1050000"),
		get("no_key", node()),
		get("no_key_for_the_last_values", node(), "-max-base", "2100000000", "-fused-target", "2099999999", "-pow-target", "1", "-max-pct", "100", "-denom", "100"),

		// Mainnet.
		get("mainnet_refused", node(frontier, []string{momentum(1, 10, 2, 1000, 1000)}), "-profile", "flat"),
		get("mainnet_on_a_dry_run", node(frontier, []string{momentum(1, 10, 2, 1000, 1000)}), "-dry-run"),
		get("mainnet_with_another_chain", node(frontier, []string{momentum(1, 10, 2, 1000, 1000)}), "-chain-id", "69"),
		get("mainnet_named", node(frontier, []string{momentum(1, 10, 2, 1000, 1000)}), "-chain-id", "1"),
		send("mainnet_all_of_a_sudden", node(frontier, []string{momentum(69, 10, 2, 1000, 1000), momentum(1, 10, 2, 1000, 1000)})),
		send("other_chain_all_of_a_sudden", node(frontier, []string{momentum(69, 10, 2, 1000, 1000), momentum(70, 10, 2, 1000, 1000)}), "-chain-id", "69"),

		// Sending.
		send("send", node(), "-chain-id", "69"),
		send("send_without_waiting", node(), "-wait=false"),
		send("send_flat", node(variables, []string{vars("default"), vars("flat")}), "-profile", "flat"),
		send("send_first_block", node(account, []string{result("null")}), "-wait=false"),
		send("send_empty_frontier", node(account, []string{result(`{}`)}), "-wait=false"),
		send("send_dry_run", node(), "-dry-run"),
		send("send_headroom_0", node(), "-dry-run", "-plasma-headroom", "0"),
		send("send_headroom_5", node(), "-dry-run", "-plasma-headroom", "5"),
		send("send_all_plasma", node(), "-dry-run", "-plasma-headroom", "50"),
		send("send_default_base", node(quote, []string{plasmaQuote(1_000_000, 0, 0, 0)}), "-dry-run"),
		send("send_pow", node(quote, []string{plasmaQuote(0, 20, 0, 0)}), "-wait=false"),
		send("send_pow_and_fusion", node(quote, []string{plasmaQuote(10, 20, 20_000, 0)}), "-dry-run"),
		send("send_pow_before_the_spork", node(frontier, []string{momentum(69, 10, 1, 0, 0)}, quote, []string{plasmaQuote(3, 20, 0, 0)}), "-dry-run"),
		send("send_no_bid", node(frontier, []string{momentum(69, 10, 2, 0, 1000)}), "-dry-run"),
		send("send_no_bid_before_the_spork", node(frontier, []string{momentum(69, 10, 1, 0, 0)}, quote, []string{plasmaQuote(0, 200_000, 0, 0)}), "-dry-run"),
		send("send_pow_takes_too_long", node(quote, []string{plasmaQuote(0, 210_000_000_000, 0, 0)}), "-timeout", "2500ms"),
		send("send_refused", node(publish, []string{failure("account block has a worse price")})),
		send("send_no_frontier", node(account, []string{failure("busy")})),
		send("send_no_quote", node(quote, []string{failure("busy")})),
		send("send_null_quote", node(quote, []string{result("null")})),
		send("send_bad_account_hash", node(account, []string{result(`{"hash":"xyz","height":4}`)})),
		send("send_short_account_hash", node(account, []string{result(`{"hash":"abcd","height":4}`)})),
		send("send_bad_momentum_hash", node(frontier, []string{result(`{"version":2,"chainIdentifier":69,"hash":"zz","height":10,"nextFusionPrice":1000,"nextWorkPrice":1000}`)})),
		send("send_no_momentum_hash", node(frontier, []string{result(`{"version":2,"chainIdentifier":69,"height":10,"nextFusionPrice":1000,"nextWorkPrice":1000}`)})),
		send("send_lost_the_momentum", node(frontier, []string{momentum(69, 10, 2, 1000, 1000), failure("gone")})),
		send("send_lost_the_second_momentum", node(frontier, []string{momentum(69, 10, 2, 1000, 1000), momentum(69, 10, 2, 1000, 1000), failure("gone")})),
		send("send_quote_across_a_momentum", node(
			frontier, []string{momentum(69, 10, 2, 1000, 1000), momentum(69, 10, 2, 1000, 1000), momentum(69, 11, 2, 1000, 1000), momentum(69, 11, 2, 3000, 2000)},
			account, []string{result(`{"hash":"` + types.Hash{0xc1}.String() + `","height":4}`), result(`null`)},
			quote, []string{plasmaQuote(500, 400, 0, 0), plasmaQuote(1_000_000, 63_380, 0, 63_380)},
		), "-dry-run"),
		send("send_chain_never_stands_still", node(frontier, []string{
			momentum(69, 1, 2, 1000, 1000), momentum(69, 2, 2, 1000, 1000), momentum(69, 3, 2, 1000, 1000), momentum(69, 4, 2, 1000, 1000), momentum(69, 5, 2, 1000, 1000), momentum(69, 6, 2, 1000, 1000),
			momentum(69, 7, 2, 1000, 1000), momentum(69, 8, 2, 1000, 1000), momentum(69, 9, 2, 1000, 1000), momentum(69, 10, 2, 1000, 1000), momentum(69, 11, 2, 1000, 1000),
		})),
		send("wait_for_the_send", node(block, []string{result("null"), result(`{"confirmationDetail":null}`), result(`{"confirmationDetail": {}}`)})),
		send("wait_for_the_variables", node(variables, []string{vars("default"), vars("default"), vars("stress")})),
		send("wait_through_errors", node(block, []string{failure("busy"), result(`{"height":"x","confirmationDetail":{}}`), result(`{"confirmationDetail":{}}`)}, variables, []string{vars("default"), failure("busy"), vars("stress")})),
		send("wait_in_vain_for_the_send", node(block, []string{result(`{"confirmationDetail":null}`)}), "-timeout", "2500ms"),
		send("wait_in_vain_for_the_variables", node(variables, []string{vars("default")}), "-timeout", "2500ms"),

		// Keys.
		key("key_file", password, files(), "-keyfile", "<D>/key.json"),
		key("key_file_relative", password, files(), "-keyfile", "./key.json", "-index", "2"),
		key("key_file_and_password_file", nil, files("pw", "devnet\r\n\n"), "-keyfile", "<D>/key.json", "-password-file", "<D>/pw"),
		key("password_file_before_the_variable", map[string]string{"ZNN_KEYFILE_PASSWORD": "wrong"}, files("pw", "devnet"), "-keyfile", "<D>/key.json", "-password-file", "<D>/pw"),
		key("password_of_another_variable", map[string]string{"OTHER": "devnet\n"}, files(), "-keyfile", "<D>/key.json", "-password-env", "OTHER"),
		key("password_with_spaces", map[string]string{"ZNN_KEYFILE_PASSWORD": " devnet "}, files(), "-keyfile", "<D>/key.json"),
		key("password_missing", nil, files(), "-keyfile", "<D>/key.json"),
		key("password_empty", map[string]string{"ZNN_KEYFILE_PASSWORD": ""}, files(), "-keyfile", "<D>/key.json"),
		key("password_only_a_newline", map[string]string{"ZNN_KEYFILE_PASSWORD": "\n"}, files(), "-keyfile", "<D>/key.json"),
		key("password_from_nowhere", password, files(), "-keyfile", "<D>/key.json", "-password-env", ""),
		key("password_file_missing", password, files(), "-keyfile", "<D>/key.json", "-password-file", "<D>/nosuch"),
		key("password_file_empty", password, files("pw", ""), "-keyfile", "<D>/key.json", "-password-file", "<D>/pw"),
		key("password_file_is_a_directory", password, files(), "-keyfile", "<D>/key.json", "-password-file", "<D>"),
		key("password_empty_and_right", nil, map[string]string{"key.json": "<empty>", "pw": "\n"}, "-keyfile", "<D>/key.json", "-password-file", "<D>/pw"),
		key("password_not_utf8", nil, map[string]string{"key.json": "<latin>", "pw": "gr<fc><df>e"}, "-keyfile", "<D>/key.json", "-password-file", "<D>/pw"),
		key("password_before_the_key_file", nil, nil, "-keyfile", "<D>/key.json"),
		key("key_file_missing", password, nil, "-keyfile", "<D>/key.json"),
		key("key_file_is_a_directory", password, nil, "-keyfile", "<D>"),
		key("key_file_empty", password, map[string]string{"key.json": ""}, "-keyfile", "<D>/key.json"),
		key("key_file_damaged", password, map[string]string{"key.json": "{"}, "-keyfile", "<D>/key.json"),
		key("key_file_with_a_mistake", password, map[string]string{"key.json": "{\"version\":1,}"}, "-keyfile", "<D>/key.json"),
		key("key_file_of_another_kind", password, map[string]string{"key.json": "{}"}, "-keyfile", "<D>/key.json"),
		key("key_file_wrong_password", map[string]string{"ZNN_KEYFILE_PASSWORD": "wrong"}, files(), "-keyfile", "<D>/key.json"),
		key("key_file_index_above_the_limit", password, files(), "-keyfile", "<D>/key.json", "-index", "2147483648"),
		key("key_file_before_the_mnemonic", map[string]string{"ZNN_KEYFILE_PASSWORD": "devnet", "WORDS": "x"}, files(), "-keyfile", "<D>/key.json", "-mnemonic-env", "WORDS"),
		key("mnemonic_file", nil, map[string]string{"words": mnemonic + "\n"}, "-mnemonic-file", "<D>/words", "-index", "1"),
		key("mnemonic_file_before_the_variable", map[string]string{"WORDS": "x"}, map[string]string{"words": mnemonic}, "-mnemonic-file", "<D>/words", "-mnemonic-env", "WORDS"),
		key("mnemonic_file_missing", words, nil, "-mnemonic-file", "<D>/words", "-mnemonic-env", "WORDS"),
		key("mnemonic_file_empty", nil, map[string]string{"words": "\n"}, "-mnemonic-file", "<D>/words"),
		key("mnemonic_with_odd_spaces", map[string]string{"WORDS": " " + strings.ReplaceAll(mnemonic, " ", "  ") + "\t"}, nil, "-mnemonic-env", "WORDS"),
		key("mnemonic_in_capitals", map[string]string{"WORDS": strings.ToUpper(mnemonic)}, nil, "-mnemonic-env", "WORDS"),
		key("mnemonic_missing", nil, nil, "-mnemonic-env", "WORDS"),
		key("mnemonic_empty", map[string]string{"WORDS": ""}, nil, "-mnemonic-env", "WORDS"),
		key("mnemonic_of_two_words", map[string]string{"WORDS": "abandon ability"}, nil, "-mnemonic-env", "WORDS"),
		key("mnemonic_unknown_word", map[string]string{"WORDS": strings.Replace(mnemonic, "affair", "secretword", 1)}, nil, "-mnemonic-env", "WORDS"),
		key("mnemonic_wrong_checksum", map[string]string{"WORDS": strings.Replace(mnemonic, "affair", "abandon", 1)}, nil, "-mnemonic-env", "WORDS"),
		key("mnemonic_index_above_the_limit", words, nil, "-mnemonic-env", "WORDS", "-index", "4294967295"),
	}
	// Who may read a file with a secret makes no difference, unless the program itself may not.
	for _, mode := range []uint32{0o644, 0o666, 0o000} {
		r := key(fmt.Sprintf("files_of_mode_%o", mode), nil, files("pw", "devnet\n"), "-keyfile", "<D>/key.json", "-password-file", "<D>/pw")
		r.Mode = mode
		list = append(list, r)
		r = key(fmt.Sprintf("mnemonic_file_of_mode_%o", mode), nil, map[string]string{"words": mnemonic}, "-mnemonic-file", "<D>/words")
		r.Mode = mode
		list = append(list, r)
	}
	ws := send("send_over_a_websocket", node())
	ws.Args[1] = "<ws>"
	list = append(list, ws)
	ws = get("get_over_a_websocket", node(), "-get", "-rpc", "ws://alice:s3cret@<address>/")
	return append(list, ws)
}

// scripted answers requests by HTTP and over WebSockets.
func scripted(script map[string][]string, requests *[]string, mu *sync.Mutex) http.Handler {
	next := map[string]int{}
	answer := func(auth string, body []byte) []byte {
		var req struct {
			ID     uint64          `json:"id"`
			Method string          `json:"method"`
			Params json.RawMessage `json:"params"`
		}
		check(json.Unmarshal(body, &req))
		mu.Lock()
		defer mu.Unlock()
		*requests = append(*requests, strings.TrimSpace(fmt.Sprintf("%s %s %s", req.Method, req.Params, auth)))
		answers := script[req.Method]
		at := next[req.Method]
		if at < len(answers)-1 {
			next[req.Method]++
		}
		return []byte(fmt.Sprintf(`{"jsonrpc":"2.0","id":%d,%s}`, req.ID, answers[at]))
	}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		auth := r.Header.Get("Authorization")
		if key := r.Header.Get("Sec-WebSocket-Key"); key != "" {
			conn, rw, err := w.(http.Hijacker).Hijack()
			check(err)
			defer conn.Close()
			fmt.Fprintf(conn, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: %s\r\n\r\n", expectedWSAccept(key))
			for {
				b0, payload, err := readFrame(rw.Reader)
				if err != nil || b0 != 0x81 {
					return
				}
				_, _ = conn.Write([]byte(frame(0x81, string(answer(auth, payload)))))
			}
		}
		body, err := io.ReadAll(r.Body)
		check(err)
		_, _ = w.Write(answer(auth, body))
	})
}

func (r *scenario) record(program string) {
	dir, err := os.MkdirTemp("", "setvars")
	check(err)
	dir, err = filepath.EvalSymlinks(dir)
	check(err)
	defer os.RemoveAll(dir)
	for name, text := range r.Files {
		mode := os.FileMode(0o600)
		text = strings.NewReplacer("<fc>", "\xfc", "<df>", "\xdf",
			"<good>", keyFiles["good"], "<empty>", keyFiles["empty"], "<latin>", keyFiles["latin"]).Replace(text)
		check(os.WriteFile(filepath.Join(dir, name), []byte(text), 0o600))
		if r.Mode != 0 || strings.HasSuffix(r.Name, "_mode_0") {
			mode = os.FileMode(r.Mode)
		}
		check(os.Chmod(filepath.Join(dir, name), mode))
	}
	var mu sync.Mutex
	address := "-"
	if r.Node != nil {
		listener, err := net.Listen("tcp", "127.0.0.1:0")
		check(err)
		server := &http.Server{Handler: scripted(r.Node, &r.Requests, &mu)}
		go server.Serve(listener)
		defer server.Close()
		address = listener.Addr().String()
	}
	place := strings.NewReplacer("<url>", "http://"+address, "<ws>", "ws://"+address, "<address>", address, "<D>", dir)
	var args []string
	for _, arg := range r.Args {
		args = append(args, place.Replace(arg))
	}
	cmd := exec.Command(program, args...)
	cmd.Dir = dir
	cmd.Env = []string{"PATH=" + os.Getenv("PATH")}
	for name, value := range r.Env {
		cmd.Env = append(cmd.Env, name+"="+value)
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err = cmd.Run()
	var exit *exec.ExitError
	if errors.As(err, &exit) {
		r.Code = exit.ExitCode()
	} else {
		check(err)
	}
	back := strings.NewReplacer(address, "<address>", dir, "<D>")
	if address == "-" {
		back = strings.NewReplacer(dir, "<D>")
	}
	r.Stdout, r.Stderr = back.Replace(stdout.String()), back.Replace(stderr.String())
}

// Key files with the words above, written by the wallet of go-zenon-v1. They are the same in every
// recording: a new one would have another salt and another nonce.
var keyFiles = map[string]string{
	// The password is "devnet".
	"good": `{"Path":"","baseAddress":"z1qq9n7fpaqd8lpcljandzmx4xtku9w4ftwyg0mq","crypto":{"cipherName":"aes-256-gcm","kdf":"argon2.IDKey","cipherData":"0x49fcbf30f44c4f910bd45b2e98ca087299035010a8c7a13ae2e9329c7f2beb1f681babee84a6bf53c95232b8b31ac06b","nonce":"0x279ea503be24c0f103b415c8","argon2Params":{"salt":"0x8796ac9397a57423e7184419f3b98db3"}},"version":1,"timestamp":1700000000}`,
	// No password.
	"empty": `{"Path":"","baseAddress":"z1qq9n7fpaqd8lpcljandzmx4xtku9w4ftwyg0mq","crypto":{"cipherName":"aes-256-gcm","kdf":"argon2.IDKey","cipherData":"0x810e6a5b912093bed1d53198e013d5ce955caa85a9d27c6a0da41f641ba5f21bba30d5f0897d13183bcd4c88b10c5d0b","nonce":"0x010ccc613cb39f615b6c9681","argon2Params":{"salt":"0x5484a421ef7549a19980d79a6540fb28"}},"version":1,"timestamp":1700000000}`,
	// The password is "gr\xfc\xdfe", which is not UTF-8.
	"latin": `{"Path":"","baseAddress":"z1qq9n7fpaqd8lpcljandzmx4xtku9w4ftwyg0mq","crypto":{"cipherName":"aes-256-gcm","kdf":"argon2.IDKey","cipherData":"0x7fc47a0d500652424a43c74ed2f57f50d3de5de52d71e3a55d173282298401ff649b138f468ff379816e4966338fc3d6","nonce":"0xab21209d4fa0c80e138f00fb","argon2Params":{"salt":"0xb80b9afd65b78662e2e77aa3f754c1c2"}},"version":1,"timestamp":1700000000}`,
}

func TestRecord(t *testing.T) {
	program := os.Getenv("RECORD_PROGRAM")
	fixture := map[string]any{"key_files": keyFiles, "urls": urls(), "durations": durations(), "bids": bids()}

	var group sync.WaitGroup
	slots := make(chan struct{}, 8)
	parallel := func(work func()) {
		group.Add(1)
		slots <- struct{}{}
		go func() {
			defer func() { <-slots; group.Done() }()
			work()
		}()
	}
	recorded := calls()
	for i := range recorded {
		parallel(func() { recorded[i] = record(recorded[i]) })
	}
	list := scenarios()
	for i := range list {
		parallel(func() { list[i].record(program) })
	}
	group.Wait()
	fixture["calls"], fixture["runs"] = recorded, list

	out, err := os.Create(os.Getenv("RECORD_OUT"))
	check(err)
	enc := json.NewEncoder(out)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	check(enc.Encode(fixture))
	check(out.Close())
}
