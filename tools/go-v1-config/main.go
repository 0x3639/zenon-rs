// Command gen-config-v1 writes the path vectors consumed by the config tests of crates/zenon-node.
//
// It has to live inside the go-zenon-v1 module because it imports internal packages; run.sh copies
// it into an exported tree and runs it there.
package main

import (
	"encoding/json"
	"os"

	"github.com/0x3639/go-zenon-v1/internal/node"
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
}

func main() {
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
				*cfg.Net.PeerstoreDir,
			})
		}
		return cases
	}

	empty := ""
	unset := &node.Config{DataPath: "d/", Producer: &node.ProducerConfig{}, Net: node.NetConfig{PeerstoreDir: &empty}}
	unset.Normalize()

	enc := json.NewEncoder(os.Stdout)
	enc.SetIndent("", " ")
	if err := enc.Encode(map[string]any{
		"commit":  os.Getenv("GO_ZENON_V1_COMMIT"),
		"home":    home,
		"paths":   run(home),
		"no_home": run(""),
		"unset": pathCase{
			"", node.ExpandPath(""), unset.DataPath, unset.WalletPath, unset.GenesisFile,
			unset.Producer.KeyFilePath, *unset.Net.PeerstoreDir,
		},
	}); err != nil {
		panic(err)
	}
}
