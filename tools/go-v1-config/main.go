// Command gen-config-v1 writes the path vectors consumed by the config tests of crates/zenon-node,
// with the argument "keys" the network key files consumed by crates/zenon-p2p, with "overlay" the
// config files consumed by the config tests of crates/zenon-node, and with "hosts" the hosts to
// listen on consumed by crates/zenon-common, crates/zenon-node and crates/zenon-p2p.
//
// It has to live inside the go-zenon-v1 module because it imports internal packages; run.sh copies
// it into an exported tree and runs it there.
package main

import (
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"

	"github.com/0x3639/go-zenon-v1/internal/node"
	"github.com/0x3639/go-zenon-v1/internal/p2p"
)

const home = "/home//op"

type pathCase struct {
	Path        string `json:"path"`
	Expanded    string `json:"expanded"`
	DataPath    string `json:"data_path"`
	WalletPath  string `json:"wallet_path"`
	GenesisFile string `json:"genesis_file"`
	KeyFilePath string `json:"key_file_path"`
	Peerstore   string `json:"peerstore_dir"`
	// Directories of the two peer databases, below the peerstore directory above.
	NodeDB string `json:"node_db_dir"`
	PeerDB string `json:"peer_db_dir"`
	// The same with `path` as DataPath and nothing else configured.
	Defaults defaultPaths `json:"defaults"`
}

type defaultPaths struct {
	WalletPath string `json:"wallet_path"`
	NodeDB     string `json:"node_db_dir"`
	PeerDB     string `json:"peer_db_dir"`
	NetworkKey string `json:"network_key"`
}

func defaults(dataPath string) defaultPaths {
	cfg := &node.Config{DataPath: dataPath}
	cfg.Normalize()
	return defaultPaths{
		cfg.WalletPath, cfg.EffectivePeerstoreDir(), cfg.EffectiveLibp2pPeerstoreDir(),
		filepath.Join(cfg.DataPath, p2p.NetworkPrivateKeyFilename), // as in node.New
	}
}

// networkKeys writes what LoadPrivateKey makes of files with these bytes.
func networkKeys() any {
	dir, err := os.MkdirTemp("", "gen-config-v1")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(dir)
	key := strings.Repeat("aB", 32)
	var files []map[string]string
	for _, content := range []string{
		key, strings.ToLower(key), key + "\n", key + "\r\n", key + "\n\n\n", key + " ", " \t" + key + "\v\f\r\n",
		"\u00a0\u2003" + key + "\u0085\u3000", key + "\x85", "\u200b" + key, key + "\x00",
		// White space around something that is no valid UTF-8.
		"\v" + key[1:] + "\xff\v", "\u00a0" + key[1:] + "\xff\u3000", "\u0085" + key[1:] + "\xe3\u3000",
		"\u2028\x80" + key[1:] + "\u2029", " \xff" + key + "\u1680", key + "\v\xe2\x80", key + "\xa0", "\xc2" + key,
		"\ufeff" + key, "\x1c" + key + "\x1f", "\u180e" + key, key + "\ufffd",
		"", " \n", "abc", key[1:], key + "0", key + "x", "0x" + key, "0x" + key[2:], key[:62] + "zz", key[:62] + "a ",
		key[:62] + "a\x01", key[:62] + "a\xff", key[:62] + "\u00e9", key[:30] + " " + key[31:], key[:30] + "'" + key[31:],
		strings.Repeat("0", 64), strings.Repeat("f", 64), strings.Repeat("0", 63) + "1",
		"fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364140",
		"fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141",
	} {
		path := filepath.Join(dir, "key")
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			panic(err)
		}
		file := map[string]string{"content": hex.EncodeToString([]byte(content))}
		if key, err := p2p.LoadPrivateKey(path); err != nil {
			file["error"] = err.Error()
		} else {
			file["key"] = key.Hex()
		}
		files = append(files, file)
	}
	return map[string]any{"commit": os.Getenv("GO_ZENON_V1_COMMIT"), "files": files}
}

func main() {
	enc := json.NewEncoder(os.Stdout)
	enc.SetIndent("", " ")
	if len(os.Args) > 1 {
		if err := enc.Encode(map[string]func() any{"keys": networkKeys, "overlay": overlays, "hosts": hosts}[os.Args[1]]()); err != nil {
			panic(err)
		}
		return
	}

	run := func(home string) []pathCase {
		if err := os.Setenv("HOME", home); err != nil {
			panic(err)
		}
		var cases []pathCase
		for _, p := range []string{
			"~", "~/", "~//", `~\`, "~/a", "~//a/", `~\a`, `~\/a`, "~/..", "~/../b", "~/~", "~a", "~a/b", "~~/a",
			"./~/a", "a/~", " ~/a", "a", "a/", "./a//b/../c", "../a", ".", "/", "/a/../b/", "/~/a",
		} {
			peerstore := p
			cfg := &node.Config{
				DataPath: p, WalletPath: p, GenesisFile: p,
				Producer: &node.ProducerConfig{KeyFilePath: p},
				Net:      node.NetConfig{PeerstoreDir: &peerstore},
			}
			cfg.Normalize()
			cases = append(cases, pathCase{
				p, node.ExpandPath(p), cfg.DataPath, cfg.WalletPath, cfg.GenesisFile, cfg.Producer.KeyFilePath,
				*cfg.Net.PeerstoreDir, cfg.EffectivePeerstoreDir(), cfg.EffectiveLibp2pPeerstoreDir(), defaults(p),
			})
		}
		return cases
	}

	empty := ""
	unset := &node.Config{DataPath: "d/", Producer: &node.ProducerConfig{}, Net: node.NetConfig{PeerstoreDir: &empty}}
	unset.Normalize()

	if err := enc.Encode(map[string]any{
		"commit":  os.Getenv("GO_ZENON_V1_COMMIT"),
		"home":    home,
		"paths":   run(home),
		"no_home": run(""),
		"unset": pathCase{
			"", node.ExpandPath(""), unset.DataPath, unset.WalletPath, unset.GenesisFile,
			unset.Producer.KeyFilePath, *unset.Net.PeerstoreDir, unset.EffectivePeerstoreDir(),
			unset.EffectiveLibp2pPeerstoreDir(), defaults("d/"),
		},
	}); err != nil {
		panic(err)
	}
}
