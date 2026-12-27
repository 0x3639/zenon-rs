// Records what the programs of go-zenon-v1 print for the command lines below, and their exit codes.
package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
)

type file struct {
	Path string `json:"path"`
	Text string `json:"text,omitempty"`
	Mode uint32 `json:"mode,omitempty"`
	// The target of a symbolic link.
	Link string `json:"link,omitempty"`
}

type record struct {
	Program string   `json:"program"`
	Args    []string `json:"args"`
	Files   []file   `json:"files,omitempty"`
	Code    int      `json:"code"`
	Stdout  string   `json:"stdout"`
	// Without the lines of the log, which start with a time.
	Stderr string `json:"stderr"`
}

// ended is how a running node of go-zenon-v1 ends after signals.
type ended struct {
	Signals []string `json:"signals"`
	Code    int      `json:"code"`
	Stdout  string   `json:"stdout"`
	Stderr  string   `json:"stderr"`
}

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func isLogLine(line string) bool {
	time, rest, _ := strings.Cut(line, " ")
	return len(time) == len("2006-01-02T15:04:05.000000Z") && strings.HasPrefix(rest, "level=")
}

func withoutLog(stderr string) string {
	var said strings.Builder
	for _, line := range strings.SplitAfter(stderr, "\n") {
		if !isLogLine(line) {
			said.WriteString(line)
		}
	}
	return said.String()
}

// signalled starts a node of the network in genesis.json, which talks to nobody, and sends the
// signals to it at once when it has started. Before that it is up to chance whether go-zenon-v1
// finishes the start or ends with the error "context canceled".
func signalled(bin, genesis string, names ...string) ended {
	dir, err := os.MkdirTemp("", "cli")
	check(err)
	defer os.RemoveAll(dir)
	config, err := json.Marshal(map[string]any{
		"DataPath":    filepath.Join(dir, "d"),
		"GenesisFile": genesis,
		"RPC":         map[string]any{"EnableHTTP": false, "EnableWS": false},
		"Net":         map[string]any{"ListenHost": "127.0.0.1", "ListenPort": 0, "Seeders": []string{}, "MinPeers": 0},
	})
	check(err)
	check(os.WriteFile(filepath.Join(dir, "config.json"), config, 0o600))

	cmd := exec.Command(filepath.Join(bin, "znnd"), "--config", filepath.Join(dir, "config.json"))
	var stdout bytes.Buffer
	cmd.Stdout = &stdout
	pipe, err := cmd.StderrPipe()
	check(err)
	check(cmd.Start())
	stderr := bufio.NewReader(pipe)
	var start strings.Builder
	for !strings.Contains(start.String(), "zenon node started") {
		line, err := stderr.ReadString('\n')
		check(err)
		start.WriteString(line)
	}
	for _, name := range names {
		signal := map[string]syscall.Signal{"INT": syscall.SIGINT, "TERM": syscall.SIGTERM}[name]
		check(cmd.Process.Signal(signal))
	}
	rest, err := io.ReadAll(stderr)
	check(err)
	var exit *exec.ExitError
	if err := cmd.Wait(); err != nil && !errors.As(err, &exit) {
		panic(err)
	}
	return ended{names, cmd.ProcessState.ExitCode(), stdout.String(), withoutLog(start.String() + string(rest))}
}

// run executes the program in a new directory with the files, which <D> stands for.
func run(bin, program string, args []string, files []file) record {
	dir, err := os.MkdirTemp("", "cli")
	check(err)
	defer os.RemoveAll(dir)
	dir, err = filepath.EvalSymlinks(dir)
	check(err)
	in := func(text string) string { return strings.ReplaceAll(text, "<D>", dir) }
	for _, f := range files {
		path := filepath.Join(dir, f.Path)
		check(os.MkdirAll(filepath.Dir(path), 0o700))
		if f.Link != "" {
			check(os.Symlink(in(f.Link), path))
			continue
		}
		mode := os.FileMode(0o600)
		if f.Mode != 0 {
			mode = os.FileMode(f.Mode)
		}
		check(os.WriteFile(path, []byte(in(f.Text)), mode))
		check(os.Chmod(path, mode))
	}

	argv := make([]string, len(args))
	for i, arg := range args {
		argv[i] = in(arg)
	}
	cmd := exec.Command(filepath.Join(bin, program), argv...)
	cmd.Dir = dir
	cmd.Env = append(os.Environ(), "HOME="+filepath.Join(dir, "home"))
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		var exit *exec.ExitError
		if !errors.As(err, &exit) {
			panic(err)
		}
	}
	out := func(text string) string { return strings.ReplaceAll(text, dir, "<D>") }
	return record{program, args, files, cmd.ProcessState.ExitCode(), out(stdout.String()), out(withoutLog(stderr.String()))}
}

const unknownSpork = `{"ChainIdentifier": 100, "ExtraData": "", "GenesisTimestampSec": 1000000000,
 "SporkAddress": "z1qqv2fnc3avjg39dcste4c5lag7l42xyykjf49w",
 "PillarConfig": {"Pillars": [], "Delegations": [], "LegacyEntries": []},
 "TokenConfig": {"Tokens": []}, "PlasmaConfig": {"Fusions": []}, "SwapConfig": {"Entries": []},
 "SporkConfig": {"Sporks": [{"id": "0101010101010101010101010101010101010101010101010101010101010101",
  "name": "s", "description": "", "activated": true, "enforcementHeight": 0}]},
 "GenesisBlocks": {"Blocks": []}}`

func main() {
	bin := os.Args[1]
	usage := run(bin, "znnd", []string{"--help"}, nil).Stdout
	records := []record{}
	add := func(program string, files []file, args ...string) {
		r := run(bin, program, args, files)
		r.Stdout = strings.ReplaceAll(r.Stdout, usage, "<usage>")
		r.Stderr = strings.ReplaceAll(r.Stderr, usage, "<usage>")
		records = append(records, r)
	}

	for _, args := range [][]string{
		// The options for help and version.
		{"--help"}, {"-help"}, {"-h"}, {"--h"}, {"--help=true"}, {"--help=x"},
		{"--help", "extra"}, {"-h", "version"}, {"--help", "--version"}, {"--help", "--bogus"},
		{"--version"}, {"-version"}, {"-v"}, {"--v"}, {"--version", "extra"}, {"-v=false", "--version"},
		{"--help=false", "-v"}, {"--data=/x", "--version"},
		// The commands.
		{"version"}, {"version", "extra"}, {"version", "-h"}, {"version", "--help"},
		{"version", "--bogus"}, {"version", "help"}, {"--", "version"}, {"--port", "0x10", "version"},
		{"license", "-h"}, {"license", "--help", "extra"}, {"license", "--bogus"}, {"license", "-h=x"},
		{"help"}, {"h"}, {"help", "version"}, {"h", "version"}, {"help", "license"}, {"help", "help"},
		{"help", "h"}, {"help", "version", "extra"}, {"help", "bogus"}, {"h", "bo'gus"},
		{"help", "-h"}, {"h", "--help"}, {"help", "--bogus"}, {"help", "--", "version"},
		{"bogus"}, {"bo\"gus\n"}, {""}, {"-"}, {"--pprof", "bogus"},
		// How options may be written.
		{"-pprof=false", "version"}, {"-http=1", "-ws=0", "version"}, {"--http=t", "--ws=f", "version"},
		{"--http=T", "--ws=F", "version"}, {"--http=TRUE", "--ws=FALSE", "version"},
		{"--http=True", "--ws=False", "version"}, {"--http", "false"}, {"--port", "010", "version"},
		{"--port", "0o17", "version"}, {"--port", "0b11", "version"}, {"--port", "1_000", "version"},
		{"--port", "1__0", "version"}, {"--max-peers", "3000000000", "version"},
		{"--max-pending-peers", "3000000000", "version"}, {"-data=/x", "-config=/x.json", "version"},
		// Options that cannot be read.
		{"--bogus"}, {"--bogus=1", "version"}, {"-=x"}, {"---data"}, {"--data"}, {"--port"},
		{"--port", "x"}, {"--port="}, {"--port", "9223372036854775808"}, {"--pprof.port", "-1", "version"},
		{"--pprof.port", "9223372036854775808"}, {"--http=yes"}, {"--ws=", "version"},
	} {
		add("znnd", nil, args...)
	}

	config := func(text string) []file { return []file{{Path: "d/config.json", Text: text}} }
	for _, c := range []struct {
		files []file
		args  []string
	}{
		{config(`{"RPC": {"HTTPPort": -1}}`), []string{"--data=<D>/d"}},
		{config(`{"GenesisFile": "no-such.json"}`), []string{"--data=<D>/d"}},
		{config(`{"PlasmaProfile": "x"}`), []string{"--data=<D>/d", "--genesis=no-such.json"}},
		{[]file{{Path: "genesis.json", Text: "{"}}, []string{"--data=<D>/d", "--genesis=<D>/genesis.json"}},
		{[]file{{Path: "genesis.json", Text: unknownSpork}}, []string{"--data=<D>/d", "--genesis=<D>/genesis.json"}},
	} {
		add("znnd", c.files, c.args...)
	}

	// Where the settings come from. The genesis file that does not exist ends every node.
	secret := `{"GenesisFile": "no-such.json", "Producer": {"KeyFilePath": "k", "Password": "secret"}}`
	const configPath = "d/config.json"
	for _, c := range []struct {
		files []file
		args  []string
	}{
		{nil, []string{"--data=<D>/d", "--genesis=no-such.json"}},
		{nil, []string{"--data=<D>/d", "--genesis=no-such.json", "--config="}},
		{nil, []string{"--config=<D>/no-such.json"}},
		{config("{}"), []string{"--config=<D>/no-such.json", "--data=<D>/d"}},
		{config("{}"), []string{"--config=<D>/d"}},
		{config("{}"), []string{"--config=<D>/d/config.json/x"}},
		{[]file{{Path: "home/c.json", Text: `{"GenesisFile": "a.json"}`}}, []string{"--config=~/c.json"}},
		// config.json is a directory, or below a file.
		{[]file{{Path: configPath + "/x"}}, []string{"--data=<D>/d", "--genesis=no-such.json"}},
		{[]file{{Path: "d"}}, []string{"--data=<D>/d", "--genesis=no-such.json"}},
		{[]file{{Path: configPath, Text: "{}", Mode: 0o200}}, []string{"--data=<D>/d", "--genesis=no-such.json"}},
		// It is a link: to nothing, to itself, and to a file.
		{[]file{{Path: configPath, Link: "<D>/gone.json"}}, []string{"--data=<D>/d", "--genesis=no-such.json"}},
		{[]file{{Path: configPath, Link: "<D>/gone.json"}}, []string{"--config=<D>/d/config.json"}},
		{[]file{{Path: configPath, Link: "<D>/d/config.json"}}, []string{"--data=<D>/d", "--genesis=no-such.json"}},
		{[]file{{Path: "c.json", Text: `{"GenesisFile": "a.json"}`}, {Path: configPath, Link: "<D>/c.json"}}, []string{"--data=<D>/d"}},
		// It cannot be read as settings.
		{config(""), []string{"--data=<D>/d"}},
		{config(" \n"), []string{"--config=<D>/d/config.json"}},
		{config("[]"), []string{"--data=<D>/d"}},
		{config("null"), []string{"--data=<D>/d"}},
		{config(`{"Name":`), []string{"--config=<D>/d/config.json"}},
		{config(`{"Name": 1}`), []string{"--data=<D>/d"}},
		{config(`{"RPC": {"HTTPPort": "1"}}`), []string{"--data=<D>/d"}},
		{config(`{"Name": "x"} x`), []string{"--data=<D>/d"}},
		{config(`{"Name": "x"} {}`), []string{"--data=<D>/d"}},
		// Who can read a password in it.
		{[]file{{Path: configPath, Text: secret, Mode: 0o600}}, []string{"--data=<D>/d"}},
		{[]file{{Path: configPath, Text: secret, Mode: 0o400}}, []string{"--data=<D>/d"}},
		{[]file{{Path: configPath, Text: secret, Mode: 0o644}}, []string{"--data=<D>/d"}},
		{[]file{{Path: configPath, Text: secret, Mode: 0o640}}, []string{"--config=<D>/d/config.json"}},
		{[]file{{Path: configPath, Text: secret, Mode: 0o601}}, []string{"--config=<D>/d/../d/config.json"}},
		{[]file{{Path: "home/c.json", Text: secret, Mode: 0o777}}, []string{"--config=~/c.json"}},
		{[]file{{Path: configPath, Text: secret, Mode: 0o644}}, []string{"--data=<D>/d", "--config="}},
		{[]file{{Path: configPath, Text: secret, Mode: 0o644}}, []string{"--data=<D>/d", "--ws-port=-1"}},
		{[]file{{Path: "c.json", Text: secret, Mode: 0o644}, {Path: configPath, Link: "<D>/c.json"}}, []string{"--data=<D>/d"}},
		{[]file{{Path: configPath, Text: strings.Replace(secret, "secret", "", 1), Mode: 0o644}}, []string{"--data=<D>/d"}},
		{[]file{{Path: configPath, Text: `{"GenesisFile": "no-such.json"}`, Mode: 0o644}}, []string{"--data=<D>/d"}},
	} {
		add("znnd", c.files, c.args...)
	}

	genesis := []file{{Path: "genesis.json", Text: "{"}}
	for _, args := range [][]string{
		{}, {"a", "b"}, {"no-such.json"}, {""}, {"<D>/genesis.json"}, {"--help"},
	} {
		add("genesishash", genesis, args...)
	}

	genesisFile := os.Args[2]
	signals := []ended{
		signalled(bin, genesisFile, "INT"),
		signalled(bin, genesisFile, "TERM"),
		signalled(bin, genesisFile, "INT", "TERM"),
	}

	encoder := json.NewEncoder(os.Stdout)
	encoder.SetEscapeHTML(false)
	encoder.SetIndent("", " ")
	check(encoder.Encode(map[string]any{
		"commit":  os.Getenv("GO_ZENON_V1_COMMIT"),
		"usage":   usage,
		"records": records,
		"signals": signals,
	}))
}
