// Records what the programs of go-zenon-v1 print for the command lines below, and their exit codes.
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/node"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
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

func newDir() string {
	dir, err := os.MkdirTemp("", "cli")
	check(err)
	dir, err = filepath.EvalSymlinks(dir)
	check(err)
	return dir
}

// run executes the program in a new directory with the files, which <D> stands for.
func run(bin, program string, args []string, files []file) record {
	dir := newDir()
	defer os.RemoveAll(dir)
	return runIn(dir, bin, program, args, files)
}

func runIn(dir, bin, program string, args []string, files []file) record {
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

// chainHeight is the height of the chain that writeChain makes: further back than the chain cache can
// go.
const chainHeight = 110

// writeChain runs a pillar until it has made the momentums of a chain without any block, in the data
// directory dir. It returns the genesis.
func writeChain(dir string) string {
	const genesis = 1_700_000_000
	pillar := node.NewDeterministicKeyPair(0x71)
	config, err := node.BuildTestGenesis(991, genesis, []*wallet.KeyPair{pillar}, node.NewDeterministicKeyPair(0x72), nil, nil)
	check(err)
	text, err := node.MarshalGenesisJSON(config)
	check(err)
	clock := common.NewMockClock(time.Unix(genesis, 0))
	mock, err := node.NewMockNode(context.Background(), node.MockNodeOptions{
		DataPath: dir, GenesisConfig: config, ProducerKey: pillar, Clock: clock, DisableP2P: true,
	})
	check(err)
	for height := 2; height <= chainHeight; height++ {
		slot := int64(genesis + 10*(height-1))
		clock.Set(time.Unix(slot+1, 0))
		_, err := mock.ProduceSlotAt(context.Background(), uint64(slot))
		check(err)
	}
	check(mock.Stop())
	return string(text)
}

// rollbacks runs each list of command lines one after the other, with the chain in <D>/d. It leaves
// the chain in the directory chain.
func rollbacks(bin, chain string) map[string]any {
	genesis := writeChain(chain)
	config := []file{{Path: "c.json", Text: `{"DataPath": "<D>/d", "RPC": {"EnableHTTP": false, "EnableWS": false}}`}}
	runs := [][]record{}
	for _, lines := range [][]string{
		// The end-to-end part of TestRollbackSubcommandCLI.
		{
			"--config=<D>/c.json rollback --height 80 --dry-run",
			"--config=<D>/c.json rollback --height 110 --compact --dry-run",
			"--config=<D>/c.json rollback --height 80 --compact --dry-run",
			"--data=<D>/d rollback --blocks 30 --chunk-size 20 --compact",
			"rollback --data=<D>/d --height 80",
			"rollback --data=<D>/d --height 80 --compact",
			"rollback --data=<D>/d --height 80 --dry-run",
			"rollback --data=<D>/d --height 80 --rebuild-cache --dry-run",
		},
		// The chain cache goes back 100 momentums and no more.
		{"rollback --data=<D>/d --height 10"},
		{
			"rollback --config=<D>/c.json --height 9 --dry-run",
			"rollback --config=<D>/c.json --height 9 --dry-run --rebuild-cache",
			"rollback --config=<D>/c.json --height 9 --chunk-size 25",
			"rollback --config=<D>/c.json --height 9",
			"rollback --config=<D>/c.json --height 9 --rebuild-cache --compact --dry-run",
			"rollback --config=<D>/c.json --height 9 --rebuild-cache",
			"rollback --config=<D>/c.json --height 9 --rebuild-cache",
			"rollback --config=<D>/c.json --blocks 3",
		},
		{"--data=<D>/d rollback --blocks 101 --rebuild-cache --chunk-size 101"},
		// To the genesis, and not below it.
		{
			"--data=<D>/d rollback --blocks 110",
			"--data=<D>/d rollback --blocks 18446744073709551615",
			"--data=<D>/d rollback --height 111",
			"--data=<D>/d rollback --height 18446744073709551615 --dry-run",
			"--data=<D>/d rollback --blocks 109",
			"--data=<D>/d rollback --blocks 1",
			"--data=<D>/d rollback --height 2",
			"--data=<D>/d rollback --height 1",
			"--data=<D>/d rollback --height 1 --rebuild-cache",
		},
		// The directory of --data counts, not the one of the config file.
		{"--config=<D>/other.json rollback --data=<D>/d --height 110"},
		{"rollback --config=<D>/other.json --height 110"},
	} {
		dir := newDir()
		check(os.CopyFS(filepath.Join(dir, "d"), os.DirFS(chain)))
		files := append(config, file{Path: "other.json", Text: `{"DataPath": "<D>/other"}`})
		records := []record{}
		for _, line := range lines {
			records = append(records, runIn(dir, bin, "znnd", strings.Fields(line), files))
		}
		check(os.RemoveAll(dir))
		runs = append(runs, records)
	}
	return map[string]any{"genesis": genesis, "height": chainHeight, "runs": runs}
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
	rollbackUsage := run(bin, "znnd", []string{"rollback", "--help"}, nil).Stdout
	records := []record{}
	add := func(program string, files []file, args ...string) {
		r := run(bin, program, args, files)
		r.Stdout = strings.ReplaceAll(r.Stdout, usage, "<usage>")
		r.Stderr = strings.ReplaceAll(r.Stderr, usage, "<usage>")
		r.Stdout = strings.ReplaceAll(r.Stdout, rollbackUsage, "<rollback usage>")
		r.Stderr = strings.ReplaceAll(r.Stderr, rollbackUsage, "<rollback usage>")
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
		// The command lines of TestRollbackSubcommandCLI, and others that are wrong.
		{"rollback"}, {"rollback", "--height", "5", "--blocks", "2"}, {"rollback", "--height", "0"},
		{"rollback", "--blocks", "0"}, {"rollback", "--height", "1", "--chunk-size", "0"},
		{"rollback", "--height", "1", "--chunk-size", "999999"}, {"rollback", "10"},
		{"--data", "<D>/a", "rollback", "--data", "<D>/b", "--height", "1"},
		{"--config", "<D>/a.json", "rollback", "--config", "<D>/b.json", "--height", "1"},
		{"rollback", "--data", "", "--height", "1"}, {"--data", "", "rollback", "--height", "1"},
		{"rollback", "--data", " \t\u00a0", "--height", "1"}, {"rollback", "--config", "", "--height", "1"},
		{"--config", "", "rollback", "--height", "1"}, {"--pprof", "rollback", "--height", "1"},
		{"--data=", "rollback", "--config=", "--height=1"}, {"--http=false", "rollback", "--height", "1"},
		{"--help=false", "rollback", "--height", "1"}, {"-h=false", "rollback", "--height", "1"},
		{"-v=0", "rollback", "--height", "1"}, {"--version", "rollback"}, {"--help", "rollback"},
		{"rollback", "-h"}, {"rollback", "--help", "extra"}, {"rollback", "extra", "--help"},
		{"rollback", "--help=false"}, {"rollback", "-h=x"}, {"rollback", "help"}, {"help", "rollback"},
		{"h", "rollback", "extra"}, {"--loglevel=x", "help", "rollback"}, {"rollback", "--bogus"},
		{"rollback", "--height"}, {"rollback", "--height", "x"}, {"rollback", "--height", "-1"},
		{"rollback", "--height=", "--blocks=1"}, {"rollback", "--blocks", "18446744073709551616"},
		{"rollback", "--height=1", "--height=0"}, {"rollback", "--dry-run", "true", "--height=1"},
		{"rollback", "--height=1", "--compact=2"}, {"rollback", "--height=1", "--chunk-size=65537"},
		{"--loglevel=x", "rollback", "extra"}, {"--data=<D>/a", "rollback", "--data=<D>/b"},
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

	// A data directory without a chain, which stays as it is.
	for _, c := range []struct {
		files []file
		args  []string
	}{
		{nil, []string{"rollback", "--data=<D>/d", "--height=1"}},
		{nil, []string{"--data=<D>/d", "rollback", "--height=1", "--dry-run"}},
		{[]file{{Path: "d"}}, []string{"rollback", "--data=<D>/d", "--height=1"}},
		{config("{}"), []string{"rollback", "--data=<D>/d", "--height=0x1"}},
		{[]file{{Path: "d/nom"}}, []string{"rollback", "--data=<D>/d/../d/", "--blocks=0b1"}},
		{[]file{{Path: "d/nom/x"}}, []string{"rollback", "--data=<D>/d", "--height=1", "--chunk-size=65536"}},
		{[]file{{Path: "home/d/x"}}, []string{"rollback", "--data=~/d", "--height=1"}},
		{[]file{{Path: "home/c.json", Text: `{"DataPath": "~/x"}`}}, []string{"rollback", "--config=~/c.json", "--height=1"}},
		{nil, []string{"rollback", "--config=<D>/no-such.json", "--height=1"}},
		{nil, []string{"--config=<D>/no-such.json", "rollback", "--data=<D>/d", "--height=1"}},
		{config("{"), []string{"rollback", "--data=<D>/d", "--height=1"}},
		{config(`{"RPC": {"HTTPPort": -1}}`), []string{"--data=<D>/d", "rollback", "--height=1"}},
		{config(`{"LogLevel": "x", "DataPath": "<D>/e"}`), []string{"--config=<D>/d/config.json", "rollback", "--height=1"}},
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
		"commit":         os.Getenv("GO_ZENON_V1_COMMIT"),
		"usage":          usage,
		"rollback_usage": rollbackUsage,
		"records":        records,
		"rollbacks":      rollbacks(bin, os.Args[3]),
		"signals":        signals,
	}))
}
