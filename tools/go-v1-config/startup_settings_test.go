package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/node"
)

// TestWriteStartupSettings writes what `znnd` makes of its other flags and of the config file, or
// the error it stops with. It is no test: run.sh copies it into cmd/znnd because
// buildConfigFromArgs is not exported.
func TestWriteStartupSettings(t *testing.T) {
	check := func(err error) {
		if err != nil {
			t.Fatal(err)
		}
	}
	type settingsCase struct {
		File  *string  `json:"file"`
		Args  []string `json:"args"`
		Error string   `json:"error,omitempty"`
		Is    string   `json:"is,omitempty"`
	}
	file := func(text string) *string { return &text }
	var files []*string
	files = append(files, nil, file(`{}`),
		file(`{"Name":"","LogLevel":"","PlasmaProfile":"","Net":{"ListenHost":""},"RPC":{"HTTPHost":"","WSHost":""}}`),
		file(`{"Name":"n","LogLevel":"warn","PlasmaProfile":"flat","Net":{"ListenHost":"h"},"RPC":{"HTTPHost":"i","WSHost":"j"}}`),
	)
	args := [][]string{
		{}, {"--name="}, {"--name=x"}, {"--name= "}, {"--loglevel="}, {"--loglevel=debug"}, {"--host="}, {"--host=x"},
		{"--http-addr="}, {"--http-addr=x"}, {"--ws-addr="}, {"--ws-addr=x"}, {"--plasma-profile="}, {"--plasma-profile=high"},
		{"--name=", "--loglevel=", "--host=", "--http-addr=", "--ws-addr=", "--plasma-profile="},
		{"--http=false"}, {"--ws=false"}, {"--port=0"}, {"--http-port=0"}, {"--ws-port=0"}, {"--max-peers=0"},
	}
	var cases []settingsCase
	for _, file := range files {
		for _, args := range args {
			cases = append(cases, settingsCase{File: file, Args: args})
		}
	}
	// A setting nobody can start with, from the flags, the file, or a file whose setting a flag replaces.
	good := []string{
		"--port=1", "--http-port=2", "--ws-port=3", "--max-peers=4", "--max-pending-peers=5", "--plasma-profile=high",
		"--name=x",
	}
	for _, bad := range [][]string{
		{"--port=-1"}, {"--port=65536"}, {"--http-port=-1"}, {"--http-port=65536"}, {"--ws-port=-1"}, {"--ws-port=65536"},
		{"--max-peers=-1"}, {"--max-pending-peers=-1"}, {"--plasma-profile=fast"}, {"--plasma-profile=fast", "--port=-1"},
	} {
		cases = append(cases, settingsCase{Args: bad}, settingsCase{File: file(`{"Net":{"P2PBackend":"tcp"}}`), Args: bad},
			settingsCase{File: file(`{"RPC":{"HTTPPort":8000}}`), Args: bad})
	}
	for _, bad := range []string{
		`{"Net":{"ListenPort":-1}}`, `{"RPC":{"HTTPPort":65536}}`, `{"RPC":{"WSPort":-1}}`, `{"Net":{"MaxPeers":-1}}`,
		`{"Net":{"MaxPendingPeers":-1}}`, `{"Net":{"MinPeers":-1}}`, `{"PlasmaProfile":"fast"}`, `{"SharedCacheBytes":-1}`,
		`{"Net":{"P2PBackend":"tcp"}}`, `{"Name":5}`, `{} {}`, ``, `[]`,
	} {
		cases = append(cases, settingsCase{File: file(bad), Args: []string{}}, settingsCase{File: file(bad), Args: good})
	}

	for i := range cases {
		c := &cases[i]
		dir := t.TempDir()
		if c.File != nil {
			check(os.WriteFile(filepath.Join(dir, node.DefaultConfigFilename), []byte(*c.File), 0o600))
		}
		cfg, _, _, err := buildConfigFromArgs(append([]string{"--data=" + dir}, c.Args...), io.Discard)
		if err != nil {
			c.Error = err.Error()
			continue
		}
		server := cfg.RPC.ToServerConfig()
		c.Is = fmt.Sprintf("%s|%s|%s|%s|%s|%s|%t|%t|%d|%d|%d|%d|%d", cfg.Name, cfg.LogLevel, cfg.PlasmaProfile,
			cfg.Net.ListenHost, server.HTTPHost, server.WSHost, server.EnableHTTP, server.EnableWS,
			cfg.Net.ListenPort, server.HTTPPort, server.WSPort, cfg.Net.MaxPeers, cfg.Net.MaxPendingPeers)
	}
	raw, err := json.MarshalIndent(map[string]any{"commit": os.Getenv("GO_ZENON_V1_COMMIT"), "cases": cases}, "", " ")
	check(err)
	check(os.WriteFile(os.Getenv("STARTUP_SETTINGS_OUT"), append(raw, '\n'), 0o644))
}
