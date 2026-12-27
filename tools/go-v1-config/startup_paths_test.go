package main

import (
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/node"
)

// TestWriteStartupPaths writes what `znnd` makes of its path flags and of the config file it finds.
// It is no test: run.sh copies it into cmd/znnd because buildConfigFromArgs is not exported.
//
// Every source is combined with every DataPath and WalletPath of the config file and with every
// extra flag. An outcome is "<DataPath>|<WalletPath>|<GenesisFile>|<Name>"; the name shows whether
// the config file was read.
func TestWriteStartupPaths(t *testing.T) {
	check := func(err error) {
		if err != nil {
			t.Fatal(err)
		}
	}
	root, err := filepath.EvalSymlinks(t.TempDir())
	check(err)
	t.Setenv("HOME", filepath.Join(root, "home"))
	// Only a has a config file. The links lead from one directory into the other, so that `link/..`
	// is a different directory for the system than it is by name.
	for _, dir := range []string{"a/sub", "b/sub"} {
		check(os.MkdirAll(filepath.Join(root, dir), 0o700))
	}
	check(os.Symlink("../b/sub", filepath.Join(root, "a/link")))
	check(os.Symlink("../a/sub", filepath.Join(root, "b/link")))

	const unset = "-"
	config := "--config=%DIR%/a/config.json"
	sources := [][]string{
		{"--data=%DIR%/a"}, {"--data=%DIR%//a/."}, {"--data=%DIR%/a/missing/.."}, {"--data=%DIR%/a/link/.."},
		{"--data=%DIR%/b"}, {"--data=%DIR%/b/link/.."},
		{config}, {config, "--data=%DIR%/a"}, {config, "--data=%DIR%/b/"}, {config, "--data=%DIR%/a/link/.."},
		{config, "--data=."}, {config, "--data=./d/"}, {config, "--data="},
	}
	dataPaths := []string{unset, "", ".", "..", "d", "./d//", "%DIR%/a", "%DIR%/a/", "%DIR%/b/link/.."}
	walletPaths := []string{
		unset, "", "wallet", "./wallet/", "d/wallet", "../wallet", "%DIR%/a/wallet", "%DIR%/a/./wallet", "%DIR%/keys/",
		"%DEFAULT%/wallet",
	}
	extras := [][]string{{}, {"--wallet="}, {"--wallet=w/"}, {"--genesis="}, {"--genesis=./g/"}}

	index := map[string]int{}
	var outcomes []string
	var cases []int
	for _, source := range sources {
		for _, dataPath := range dataPaths {
			for _, walletPath := range walletPaths {
				for _, extra := range extras {
					file := map[string]string{"Name": "read", "GenesisFile": "file/../genesis.json"}
					if dataPath != unset {
						file["DataPath"] = strings.ReplaceAll(dataPath, "%DIR%", root)
					}
					if walletPath != unset {
						file["WalletPath"] = strings.NewReplacer(
							"%DIR%", root, "%DEFAULT%", node.DefaultDataPath(),
						).Replace(walletPath)
					}
					raw, err := json.Marshal(file)
					check(err)
					check(os.WriteFile(filepath.Join(root, "a/config.json"), raw, 0o600))
					var args []string
					for _, arg := range append(append(args, source...), extra...) {
						args = append(args, strings.ReplaceAll(arg, "%DIR%", root))
					}
					cfg, _, _, err := buildConfigFromArgs(args, io.Discard)
					check(err)
					name := cfg.Name
					if name != "read" {
						name = unset
					}
					outcome := strings.Join([]string{cfg.DataPath, cfg.WalletPath, cfg.GenesisFile, name}, "|")
					outcome = strings.ReplaceAll(outcome, node.DefaultDataPath(), "%DEFAULT%")
					outcome = strings.ReplaceAll(outcome, root, "%DIR%")
					if _, ok := index[outcome]; !ok {
						index[outcome] = len(outcomes)
						outcomes = append(outcomes, outcome)
					}
					cases = append(cases, index[outcome])
				}
			}
		}
	}
	list, err := json.Marshal(cases)
	check(err)
	raw, err := json.MarshalIndent(map[string]any{
		"commit":       os.Getenv("GO_ZENON_V1_COMMIT"),
		"sources":      sources,
		"data_paths":   dataPaths,
		"wallet_paths": walletPaths,
		"extras":       extras,
		"outcomes":     outcomes,
		"cases":        strings.Trim(string(list), "[]"),
	}, "", " ")
	check(err)
	check(os.WriteFile(os.Getenv("STARTUP_PATHS_OUT"), append(raw, '\n'), 0o644))
}
