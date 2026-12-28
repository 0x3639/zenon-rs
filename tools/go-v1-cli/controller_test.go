package main

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/node"
)

// said is what the library printed itself, without the lines of the log, which start with a time.
func said(stderr, dir string) string {
	var out strings.Builder
	for _, line := range strings.SplitAfter(stderr, "\n") {
		time, rest, _ := strings.Cut(line, " ")
		if len(time) != len("2006-01-02T15:04:05.000000Z") || !strings.HasPrefix(rest, "level=") {
			out.WriteString(line)
		}
	}
	return strings.ReplaceAll(out.String(), dir, "<D>")
}

// TestWriteController records what libznn answers and prints for configurations that start no node.
func TestWriteController(t *testing.T) {
	type record struct {
		Config string `json:"config"`
		Code   int    `json:"code"`
		Stderr string `json:"stderr"`
	}
	newDir := func() string {
		dir, err := filepath.EvalSymlinks(t.TempDir())
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, "file"), nil, 0o600); err != nil {
			t.Fatal(err)
		}
		return dir
	}

	with := []record{}
	for _, config := range []string{
		"", " \n\u00a0", "{not-json", "[]", "null", `{"RPC": {"WSPort": -1}}`,
		`{"DataPath": "<D>/file"}`,
		`{"DataPath": "<D>/d", "PlasmaProfile": "x"}`,
		`{"DataPath": "<D>/d", "GenesisFile": "<D>/no-such.json"}`,
	} {
		dir := newDir()
		var stdout, stderr bytes.Buffer
		c := newController(&stdout, &stderr)
		code := c.RunWithConfigJSON(strings.ReplaceAll(config, "<D>", dir))
		c.Stop()
		if stdout.Len() != 0 {
			t.Fatalf("%s: %s", config, stdout.String())
		}
		with = append(with, record{config, code, said(stderr.String(), dir)})
	}

	// RunNode with this config.json in the default data directory, which <data> stands for.
	byDefault := []record{}
	for _, config := range []string{"{", `{"Net": {"P2PBackend": "x"}}`, `{"GenesisFile": "<D>/no-such.json"}`} {
		dir := newDir()
		t.Setenv("HOME", dir)
		data := node.DefaultDataPath()
		if err := os.MkdirAll(data, 0o700); err != nil {
			t.Fatal(err)
		}
		text := strings.ReplaceAll(config, "<D>", dir)
		if err := os.WriteFile(filepath.Join(data, "config.json"), []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
		var stdout, stderr bytes.Buffer
		code := newController(&stdout, &stderr).RunDefault()
		out := strings.ReplaceAll(stderr.String(), data, "<data>")
		byDefault = append(byDefault, record{config, code, said(out, dir)})
	}

	var out bytes.Buffer
	encoder := json.NewEncoder(&out)
	encoder.SetEscapeHTML(false)
	encoder.SetIndent("", " ")
	if err := encoder.Encode(map[string]any{
		"commit":               os.Getenv("GO_ZENON_V1_COMMIT"),
		"run_node_with_config": with,
		"run_node":             byDefault,
		"stopped":              StoppedBanner,
	}); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(os.Getenv("CONTROLLER_OUT"), out.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
}
