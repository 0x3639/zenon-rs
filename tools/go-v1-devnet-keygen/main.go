// Records what the program devnet-keygen of go-zenon-v1 prints for the command lines below, its exit
// codes, and the files that it leaves behind.
package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"

	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

// before is something that is there before the program runs. Without a text it is a directory.
type before struct {
	Path string  `json:"path"`
	Text *string `json:"text,omitempty"`
	Mode uint32  `json:"mode,omitempty"`
	// The target of a symbolic link.
	Link string `json:"link,omitempty"`
}

type run struct {
	// Which rights new files do not get, if not those of everybody.
	Umask  string   `json:"umask,omitempty"`
	Args   []string `json:"args"`
	Code   int      `json:"code"`
	Stdout string   `json:"stdout"`
	Stderr string   `json:"stderr"`
}

type after struct {
	Path string `json:"path"`
	Mode uint32 `json:"mode"`
	// The number of its text, unless it is a directory.
	Text *int `json:"text,omitempty"`
}

type scenario struct {
	Name   string   `json:"name"`
	Before []before `json:"before,omitempty"`
	// One after the other in the same directory.
	Runs  []run   `json:"runs"`
	After []after `json:"after"`
}

var (
	program string
	// Every text once: most files are the same in most scenarios.
	texts   []string
	numbers = map[string]int{}
	entropy string
	// The number in the name of a temporary file, and what is random in a key file.
	temporary = regexp.MustCompile(`(/\.(?:tmp|keyfile|network-private-key)-(?:[a-z]+\.json-)?)\d+`)
	random    = regexp.MustCompile(`"(cipherData|nonce|salt)": "0x([0-9a-f]+)"`)
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

// keyFile leaves out what is another one in every key file, after a look at what it holds.
func keyFile(path, text string) string {
	kf, err := wallet.ReadKeyFile(path)
	check(err)
	ks, err := kf.Decrypt("devnet")
	check(err)
	defer ks.Zeroize()
	if got := hex.EncodeToString(ks.Entropy); entropy == "" {
		entropy = got
	} else if got != entropy {
		panic(got)
	}
	return random.ReplaceAllStringFunc(text, func(member string) string {
		parts := random.FindStringSubmatch(member)
		return strings.Replace(member, parts[2], "<"+strings.Repeat("x", len(parts[2]))+">", 1)
	})
}

func record(name string, there []before, lines ...[]string) scenario {
	made, err := os.MkdirTemp("", "keygen")
	check(err)
	defer os.RemoveAll(made)
	dir, err := filepath.EvalSymlinks(made)
	check(err)
	fill := func(text string) string { return strings.ReplaceAll(text, "<D>", dir) }
	for _, b := range there {
		path := filepath.Join(dir, b.Path)
		check(os.MkdirAll(filepath.Dir(path), 0o755))
		switch {
		case b.Link != "":
			check(os.Symlink(fill(b.Link), path))
			continue
		case b.Text != nil:
			check(os.WriteFile(path, []byte(*b.Text), 0o600))
		default:
			check(os.MkdirAll(path, 0o755))
		}
		if b.Mode != 0 {
			check(os.Chmod(path, os.FileMode(b.Mode)))
		}
	}
	s := scenario{Name: name, Before: there, After: []after{}}
	clean := func(text string) string {
		return temporary.ReplaceAllString(strings.ReplaceAll(text, dir, "<D>"), "${1}<n>")
	}
	for _, args := range lines {
		filled := make([]string, len(args))
		for i, arg := range args {
			filled[i] = fill(arg)
		}
		cmd, umask := exec.Command(program, filled...), ""
		if value, ok := strings.CutPrefix(strings.Join(args[:min(len(args), 1)], ""), "umask="); ok {
			umask, args, filled = value, args[1:], filled[1:]
			cmd = exec.Command("sh", append([]string{"-c", `umask "$0" && exec "$@"`, umask, program}, filled...)...)
		}
		cmd.Dir = dir
		var stdout, stderr bytes.Buffer
		cmd.Stdout, cmd.Stderr = &stdout, &stderr
		var exit *exec.ExitError
		if err := cmd.Run(); err != nil && !errors.As(err, &exit) {
			panic(err)
		}
		s.Runs = append(s.Runs, run{umask, args, cmd.ProcessState.ExitCode(), clean(stdout.String()), clean(stderr.String())})
	}
	check(filepath.WalkDir(dir, func(path string, entry fs.DirEntry, err error) error {
		check(err)
		if path == dir {
			return nil
		}
		info, err := entry.Info()
		check(err)
		short, err := filepath.Rel(dir, path)
		check(err)
		a := after{Path: short, Mode: uint32(info.Mode().Perm())}
		if entry.IsDir() || info.Mode().IsRegular() {
			// To be able to look into it and to remove it.
			check(os.Chmod(path, 0o700))
		}
		if info.Mode().IsRegular() {
			raw, err := os.ReadFile(path)
			check(err)
			text := string(raw)
			if entry.Name() == "devnet-wallet.json" && strings.Contains(text, "cipherData") {
				text = keyFile(path, text)
			}
			text = clean(text)
			number, ok := numbers[text]
			if !ok {
				number = len(texts)
				numbers[text] = number
				texts = append(texts, text)
			}
			a.Text = &number
		}
		s.After = append(s.After, a)
		return nil
	}))
	return s
}

func file(path, text string) before { return before{Path: path, Text: &text} }

func main() {
	program = os.Args[1]
	line := func(args ...string) []string { return args }
	out := line("-out", "o")
	scenarios := []scenario{
		// The devnets.
		record("no flags", nil, line()),
		record("relative", nil, out),
		record("absolute", nil, line("-out=<D>/o")),
		record("empty out", nil, line("-out", "")),
		record("dot", nil, line("-out", ".")),
		record("path to clean", nil, line("-out", "./a//b/../c/")),
		record("path to quote", nil, line("-out", "a b&<c>\"é\\")),
		record("flat", nil, append(out, "-plasma-profile", "flat")),
		record("stress", nil, append(out, "--plasma-profile=stress")),
		record("high", nil, append(out, "-plasma-profile", "high")),
		record("profile in capitals", nil, append(out, "-plasma-profile", " FLAT\t")),
		record("profile default in capitals", nil, append(out, "-plasma-profile", " Default ")),
		record("empty profile", nil, append(out, "-plasma-profile", "")),
		record("bind all", nil, append(out, "-bind-all-rpc")),
		record("bind all false", nil, append(out, "-bind-all-rpc=false")),
		record("timestamp", nil, append(out, "-timestamp", "1800000000")),
		record("timestamp in hex", nil, append(out, "-timestamp", "0x6B49D200")),
		record("timestamp 1", nil, append(out, "-timestamp", "1")),
		record("timestamp 0", nil, append(out, "-timestamp", "0")),
		record("timestamp below 0", nil, append(out, "-timestamp", "-5")),
		record("everything", nil, line("-force", "-bind-all-rpc", "-timestamp=1750000000", "-plasma-profile=high", "-out=x/y")),
		record("arguments", nil, append(out, "more", "-force", "-nosuch")),

		// What is there already.
		record("again", nil, out, out, append(out, "-force=false"), append(out, "-force")),
		record("again without write permission for new files", nil, out, append(line("umask=0200"), append(out, "-force")...)),
		record("again as another one", nil, out, append(out, "-force", "-plasma-profile", "flat", "-bind-all-rpc", "-timestamp", "1800000000")),
		record("genesis there", []before{file("o/genesis.json", "x")}, out),
		record("wallet there", []before{file("o/wallet/devnet-wallet.json", "x")}, out),
		record("config there", []before{file("o/nodes/pillar2/config.json", "x")}, out),
		record("last config there", []before{file("o/nodes/syncnode/config.json", "x")}, out),
		record("two there", []before{file("o/nodes/rpc/config.json", "x"), file("o/wallet/devnet-wallet.json", "x")}, out),
		record("directory for the genesis there", []before{{Path: "o/genesis.json"}}, out),
		record("only a network key there", []before{file("o/nodes/pillar/network-private-key", "x")}, out),
		record("other files there", []before{file("o/other", "x"), file("o/nodes/pillar/nom/data", "x")}, out),
		record("open modes there", []before{
			{Path: "o/wallet", Mode: 0o755},
			{Path: "o/nodes/pillar", Mode: 0o750},
			{Path: "o/genesis.json", Text: new(string), Mode: 0o666},
			{Path: "o/nodes/pillar/config.json", Text: new(string), Mode: 0o644},
			{Path: "o/nodes/pillar/network-private-key", Text: new(string), Mode: 0o644},
		}, append(out, "-force")),
		record("links to nothing there", []before{{Path: "o/genesis.json", Link: "<D>/nothing"}, {Path: "o/nodes/rpc/config.json", Link: "<D>/nothing"}}, out),
		record("link to a file there", []before{file("other", "x"), {Path: "o/genesis.json", Link: "<D>/other"}}, out, append(out, "-force")),
		record("link to a directory for the output", []before{{Path: "other"}, {Path: "o", Link: "<D>/other"}}, out),

		// What fails, and what is there then.
		record("unknown profile", nil, append(out, "-plasma-profile", "Fast\n")),
		record("unknown profile and a devnet there", nil, out, append(out, "-plasma-profile", "fast"), append(out, "-force", "-plasma-profile", "fast")),
		record("file for the output", []before{file("o", "x")}, out),
		record("file above the output", []before{file("a", "x")}, line("-out", "a/b")),
		record("file for the wallet", []before{file("o/wallet", "x")}, out),
		record("directory for the wallet file", []before{{Path: "o/wallet/devnet-wallet.json"}}, append(out, "-force")),
		record("directory for the genesis", []before{{Path: "o/genesis.json"}}, append(out, "-force")),
		record("file for the nodes", []before{file("o/nodes", "x")}, out),
		record("file for a node", []before{file("o/nodes/rpc", "x")}, out),
		record("directory for a network key", []before{{Path: "o/nodes/pillar/network-private-key"}}, out),
		record("directory for a config", []before{{Path: "o/nodes/rpc/config.json"}}, append(out, "-force")),
		record("output without write permission", []before{{Path: "o", Mode: 0o500}}, out),
		record("wallet without write permission", []before{{Path: "o/wallet", Mode: 0o500}}, out),
		record("only the wallet with write permission", []before{{Path: "o/wallet", Mode: 0o700}, {Path: "o", Mode: 0o500}}, out),
		record("node without write permission", []before{{Path: "o/nodes/pillar", Mode: 0o500}}, out),

		// -verify-genesis
		record("verify", nil, out, line("-verify-genesis", "o/genesis.json"), line("-verify-genesis=<D>/o/genesis.json", "-out", "p"),
			line("-force", "-timestamp=x", "-verify-genesis", "o/genesis.json")),
		record("verify flat", nil, append(out, "-plasma-profile=flat"), line("--verify-genesis", "o/genesis.json")),
		record("verify nothing", nil, line("-verify-genesis", ""), line("-verify-genesis", "genesis.json")),
		record("verify what is no genesis", []before{{Path: "dir"}, file("empty.json", ""), file("bad.json", `{"ChainIdentifier": 0}`), file("array.json", "[]"), file("cut.json", `{"ChainIdentifier": 6`)},
			line("-verify-genesis", "missing.json"), line("-verify-genesis", "dir"), line("-verify-genesis", "empty.json"),
			line("-verify-genesis", "bad.json"), line("-verify-genesis", "array.json"), line("-verify-genesis", "cut.json")),
		record("verify without permission", []before{{Path: "g.json", Text: new(string), Mode: 0o200}}, line("-verify-genesis", "g.json")),

		// The command line.
		record("command lines", nil,
			line("-h"), line("--help"), line("-help"), line("-h=x"), line("-out"), line("-out", "p", "-h"), line("-nosuch"), line("--nosuch=1"), line("---out", "p"),
			line("-=p"), line("-force=maybe"), line("-force="), line("-timestamp", "soon"), line("-timestamp="), line("-timestamp", "9223372036854775808"),
			line("-timestamp", "1.5"), line("-verify-genesis"), line("-plasma-profile"), line("-bind-all-rpc=2")),
	}
	enc := json.NewEncoder(os.Stdout)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", " ")
	check(enc.Encode(map[string]any{
		"commit": os.Getenv("GO_ZENON_V1_COMMIT"), "entropy": entropy, "scenarios": scenarios, "texts": texts,
	}))
}
