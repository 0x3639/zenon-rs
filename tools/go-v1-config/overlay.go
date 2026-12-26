package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"strings"
	"unicode/utf8"

	"github.com/0x3639/go-zenon-v1/internal/node"
)

type overlayCase struct {
	JSON string `json:"json,omitempty"`
	// In place of the above for a file that is no valid UTF-8.
	Hex   string `json:"hex,omitempty"`
	Error string `json:"error,omitempty"`
	// Settings that are not the ones of the base config any more, by their path.
	Is map[string]any `json:"is,omitempty"`
}

// settings flattens cfg and the settings of its RPC servers.
func settings(cfg *node.Config) map[string]any {
	flat := map[string]any{}
	var walk func(path string, value any)
	walk = func(path string, value any) {
		section, ok := value.(map[string]any)
		if !ok {
			flat[path] = value
			return
		}
		for key, value := range section {
			walk(strings.TrimPrefix(path+"."+key, "."), value)
		}
	}
	server := cfg.RPC.ToServerConfig()
	raw, err := json.Marshal(map[string]any{
		"Config": cfg, "HTTPHost": server.HTTPHost, "WSHost": server.WSHost, "HTTPVirtualHosts": server.HTTPVirtualHosts,
	})
	if err != nil {
		panic(err)
	}
	var tree map[string]any
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	if err := dec.Decode(&tree); err != nil {
		panic(err)
	}
	walk("", tree)
	return flat
}

// overlays writes what OverlayConfigJSON makes of these files, on top of the default config with
// /base as the data directory.
func overlays() any {
	if err := os.Setenv("HOME", home); err != nil {
		panic(err)
	}
	baseConfig := func() *node.Config {
		cfg := node.DefaultConfig()
		cfg.DataPath, cfg.WalletPath = "/base", "/base/wallet"
		return cfg
	}
	base := settings(baseConfig())
	var cases []overlayCase
	for _, file := range overlayFiles() {
		c := overlayCase{JSON: file}
		if !utf8.ValidString(file) {
			c = overlayCase{Hex: hex.EncodeToString([]byte(file))}
		}
		cfg := baseConfig()
		if err := node.OverlayConfigJSON(cfg, []byte(file)); err != nil {
			c.Error = err.Error()
		} else {
			c.Is = map[string]any{}
			for path, value := range settings(cfg) {
				if old, ok := base[path]; !ok || !reflect.DeepEqual(old, value) {
					c.Is[path] = value
				}
			}
		}
		cases = append(cases, c)
	}
	return map[string]any{"commit": os.Getenv("GO_ZENON_V1_COMMIT"), "home": home, "base": base, "files": cases}
}

func overlayFiles() []string {
	nested := func(depth int) string {
		return `{"x":` + strings.Repeat("[", depth-1) + strings.Repeat("]", depth-1) + "}"
	}
	files := []string{
		// The checks before anything is decoded, and which of two problems is reported.
		"", " \n\t\r ", "\v\f", "\u00a0\u2003\u0085", "\xa0", "\u200b", "\x00",
		"{}", " {} \n", "\u00a0{}\u3000", "\v{}\f", "\ufeff{}", "{\u00a0}", "{}\x00", "{\v}",
		"{", "}", "{]", "[", "nul", "nullx", "{} {}", "{}x", "{},", "{}{", "[] {}", "null null", "5 5", "5x", "05", "-", "1.",
		`{"Name":}`, `{'Name':1}`, `{"Name":"a",}`, `{"Name":"a" "b"}`, `{"Name":"a`, `{Name:"a"}`, `{"Name":"\x"}`,
		"{\"Name\":\"a\nb\"}", `{"Name":01}`, `{"Name":+1}`, `{"Name":NaN}`, `{"Name":1.}`, `// {}`, `{"a":1}/**/`,
		"[]", "[1]", "null", "5", `"x"`, "true", "[{}]", "-0",
		nested(31), nested(32), nested(33), nested(33) + "x", nested(31) + "x",
		strings.Repeat("[", 32), strings.Repeat("[", 33), strings.Repeat("[", 33) + strings.Repeat("]", 33),
		strings.Repeat("[", 32) + "]x", `{"Name":5,"x":` + nested(32) + "}", `{"Name":}` + nested(33),

		// Keys.
		`{"name":"a","NAME":"b","nAmE":"c"}`, `{"Name":"a","name":"b"}`, `{"name":"a","Name":"b"}`, `{"Name ":"a","Nam":"b"}`,
		"{\"Net\":{\"\u017feeders\":[\"a\"]},\"Producer\":{\"\u212aeyFilePath\":\"/k\"}}", `{"\u004eame":"a"}`,
		`{"rpc":{"httpport":1,"HTTPPort":2},"RPC":{"wsport":3}}`, `{"Unknown":{"Name":5},"RPC":{"Name":5}}`,

		// Merging and null.
		`{"Name":null,"LogLevel":null,"RPC":null,"Net":null,"Producer":null,"SharedCacheBytes":null}`,
		`{"RPC":{"EnableHTTP":null,"HTTPHost":null,"HTTPPort":null},"Net":{"NATPortMap":null,"MaxPeers":null}}`,
		`{"Producer":{}}`, `{"Producer":{"Address":"a","Index":4294967295,"KeyFilePath":"k","Password":"p"}}`,
		`{"Producer":{"Address":"a","Password":"p"},"producer":{"Index":1,"Password":null}}`,
		`{"Producer":{"Address":"a"},"producer":null}`, `{"Producer":{"Address":"a"},"producer":null,"PRODUCER":{"Index":2}}`,
		`{"Net":{"PeerstoreDir":""}}`, `{"Net":{"PeerstoreDir":"p/"}}`, `{"Net":{"PeerstoreDir":"p","peerstoredir":null}}`,
		`{"Net":{"Seeders":null}}`, `{"Net":{"Seeders":[]}}`, `{"Net":{"Seeders":["a"]}}`, `{"Net":{"Seeders":["a",null]}}`,
		`{"Net":{"BootstrapPeers":[null,"b"]}}`, `{"Net":{"BootstrapPeers":["a","b"],"bootstrappeers":[null]}}`,
		// What a shorter list hides comes back in a longer one.
		`{"Net":{"BootstrapPeers":["a","b"],"bootstrappeers":["c"]},"net":{"BOOTSTRAPPEERS":["d",null]}}`,
		`{"Net":{"Seeders":["a"],"seeders":["b",null]}}`, `{"Net":{"Seeders":["a",5],"seeders":[null,null]}}`,
		`{"Net":{"BootstrapPeers":["a","b"],"bootstrappeers":null,"BOOTSTRAPPEERS":[null,null]}}`,
		`{"Net":{"BootstrapPeers":["a","b"],"bootstrappeers":[],"BOOTSTRAPPEERS":[null,null]}}`,
		`{"RPC":{"Endpoints":["ledger"],"HTTPCors":["*"],"WSOrigins":["*","b"]}}`,
		`{"RPC":{"HTTPVirtualHosts":null}}`, `{"RPC":{"HTTPVirtualHosts":[]}}`, `{"RPC":{"HTTPVirtualHosts":[null]}}`,
		`{"RPC":{"HTTPVirtualHosts":["a",null]}}`, `{"RPC":{"HTTPVirtualHosts":[],"httpvirtualhosts":[null]}}`,

		// Text.
		"{\"Name\":\"a\xffb\"}", `{"Name":"\ud800"}`, `{"Name":"\ud83d\ude00\u0000\/"}`, "{\"Na\xffme\":5}",

		// Paths; the data directory takes the default wallet directory along.
		`{"DataPath":"d//e/"}`, `{"DataPath":"~/d"}`, `{"DataPath":"d","WalletPath":"w/."}`, `{"DataPath":"d","WalletPath":""}`,
		`{"DataPath":"d","WalletPath":"/base/wallet"}`, `{"WalletPath":""}`, `{"DataPath":"/base/","GenesisFile":"~/g"}`,

		// Empty settings with a default.
		`{"Name":""}`, `{"Name":" "}`, `{"LogLevel":""}`, `{"LogLevel":" "}`, `{"LogLevel":"nonsense"}`, `{"LogLevel":"Trace"}`,
		`{"RPC":{"HTTPHost":"","WSHost":""}}`, `{"RPC":{"HTTPHost":" ","WSHost":"0.0.0.0"}}`,
		`{"RPC":{"HTTPHost":"","EnableHTTP":false,"EnableWS":false}}`, `{"Net":{"ListenHost":"","P2PBackend":""}}`,
	}

	// Every field with a value of every kind.
	sections := map[string]string{
		"":         "DataPath WalletPath GenesisFile Name LogLevel PlasmaProfile SharedCacheBytes HotCacheBytes Producer RPC Net",
		"Producer": "Address Index KeyFilePath Password",
		"RPC": "EnableHTTP EnableWS HTTPHost HTTPPort WSHost WSPort Endpoints HTTPVirtualHosts HTTPCors WSOrigins " +
			"MaxSubscriptionsPerConn MaxSubscriptions MaxWSConnectionsPerIP MaxConcurrentHTTPRequests MaxConcurrentWSRequests " +
			"MaxHTTPConnections MaxWSConnections",
		"Net": "ListenHost ListenPort P2PBackend MinPeers MinConnectedPeers MaxPeers MaxPendingPeers Seeders " +
			"BootstrapPeers NATPortMap PeerstoreDir",
	}
	in := func(section, field, value string) string {
		if section == "" {
			return fmt.Sprintf("{%q:%s}", field, value)
		}
		return fmt.Sprintf("{%q:{%q:%s}}", section, field, value)
	}
	for _, section := range []string{"", "Producer", "RPC", "Net"} {
		for _, field := range strings.Fields(sections[section]) {
			for _, value := range []string{`"x"`, "7", "1.5", "true", `["x",7]`, `{"x":7}`} {
				files = append(files, in(section, field, value))
			}
		}
	}
	for _, field := range [][2]string{
		{"", "SharedCacheBytes"}, {"", "HotCacheBytes"}, {"Producer", "Index"},
		{"RPC", "HTTPPort"}, {"RPC", "WSPort"}, {"RPC", "MaxSubscriptionsPerConn"}, {"RPC", "MaxSubscriptions"},
		{"RPC", "MaxConcurrentHTTPRequests"}, {"RPC", "MaxHTTPConnections"}, {"RPC", "MaxWSConnections"},
		{"Net", "ListenPort"}, {"Net", "MinPeers"}, {"Net", "MinConnectedPeers"}, {"Net", "MaxPeers"}, {"Net", "MaxPendingPeers"},
	} {
		for _, value := range []string{
			"0", "-0", "-1", "65535", "65536", "4294967296", "9223372036854775807", "9223372036854775808",
			"-9223372036854775809", "1e3", "1.0",
		} {
			files = append(files, in(field[0], field[1], value))
		}
	}

	// Names, whose case does not matter.
	for _, name := range []string{
		"auto", "legacy", "libp2p", " LibP2P\\t", "\u00a0AUTO\u2003", "L\u0130BP2P", "l\u0131bp2p", " ", "tcp", "auto,legacy",
		`a\"b`, "\u00e9\\u0007", "\u200bauto",
	} {
		files = append(files, in("Net", "P2PBackend", `"`+name+`"`))
	}
	for _, name := range []string{"default", " Flat ", "STRESS", "h\u0130gh", " ", "fast", `a\"b`} {
		files = append(files, in("", "PlasmaProfile", `"`+name+`"`))
	}

	// Which of several bad settings is reported: the one of `bad` that comes first in Validate.
	bad := [][2]string{
		{"Net", `"P2PBackend":"tcp"`}, {"Net", `"ListenPort":-1`}, {"RPC", `"HTTPPort":65536`}, {"RPC", `"WSPort":-1`},
		{"Net", `"MinConnectedPeers":-1`}, {"", `"HotCacheBytes":-1`}, {"", `"PlasmaProfile":"fast"`},
	}
	for i := range bad {
		file := map[string][]string{}
		for _, setting := range bad[i:] {
			file[setting[0]] = append(file[setting[0]], setting[1])
		}
		all := append(file[""], `"RPC":{`+strings.Join(file["RPC"], ",")+"}", `"Net":{`+strings.Join(file["Net"], ",")+"}")
		files = append(files, "{"+strings.Join(all, ",")+"}")
	}
	return append(files,
		// A value of the wrong type comes before all of that, and the first one counts.
		`{"PlasmaProfile":"fast","Net":{"ListenPort":-1,"MaxPeers":"x"},"Name":5}`,
		`{"Name":5,"Net":{"MaxPeers":"x"}}`, `{"RPC":{"Endpoints":["a",5,"b"]},"Name":5}`,
	)
}
