package main

import (
	"bufio"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"maps"
	"math/rand"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/0x3639/go-zenon-v1/internal/genesis"
)

// parseSporks reads "A1,D40": letter plus enforcement height of a genesis-activated spork.
func parseSporks(s string) (map[byte]uint64, error) {
	m := map[byte]uint64{}
	if s == "" || s == "none" {
		return m, nil
	}
	for _, x := range strings.Split(s, ",") {
		if x == "" || strings.IndexByte(sporkLetters, x[0]) < 0 {
			return nil, fmt.Errorf("no spork %q in -sporks", x)
		}
		h, err := strconv.ParseUint(x[1:], 10, 64)
		if err != nil {
			return nil, fmt.Errorf("height of spork %q: %w", x, err)
		}
		if _, twice := m[x[0]]; twice {
			return nil, fmt.Errorf("spork %c is given twice", x[0])
		}
		m[x[0]] = h
	}
	return m, nil
}

// modeFlags names, for every mode, the flags that this mode reads and others ignore.
var modeFlags = map[string]string{
	"empty": "n", "scenario": "live", "boundary": "live", "random": "n secs dump-every ops focus pow live",
	"pow": "", "known": "case", "replay": "",
}

// checkFlags refuses a command line that would run something else than it says.
func checkFlags(mode string) error {
	own, ok := modeFlags[mode]
	if !ok {
		return fmt.Errorf("unknown mode %q", mode)
	}
	if flag.NArg() > 0 {
		return fmt.Errorf("%q is no flag", flag.Arg(0))
	}
	special := strings.Fields(strings.Join(slices.Collect(maps.Values(modeFlags)), " "))
	var err error
	flag.Visit(func(f *flag.Flag) {
		ignored := slices.Contains(special, f.Name) && !slices.Contains(strings.Fields(own), f.Name)
		if mode == "replay" { // everything else comes from the archived run
			ignored = !slices.Contains([]string{"mode", "dir", "rsnode", "timeout"}, f.Name)
		}
		if ignored {
			err = fmt.Errorf("-mode %s ignores -%s", mode, f.Name)
		}
	})
	return err
}

// reference is the go-zenon-v1 commit this driver was compiled with; build.sh sets it.
var reference = "unknown"

type meta struct {
	Profile, Sporks, Case string
}

// verdict prints the result of a run and returns its exit code: 0 the nodes agree, 3 they disagree,
// 2 the run says nothing. Only a Divergence is a difference between the nodes.
func verdict(err error, details string) int {
	var d *Divergence
	switch {
	case err == nil:
		fmt.Println("AGREE", details)
		return 0
	case errors.As(err, &d):
		fmt.Println("DIVERGED", err, details)
		return 3
	}
	fmt.Println("HARNESS ERROR", err, details)
	return 2
}

func main() { os.Exit(run()) }

func run() int {
	seed := flag.Int64("seed", 1, "generator seed")
	mode := flag.String("mode", "random", "empty|scenario|boundary|random|pow|known|replay")
	prof := flag.String("profile", "fast", "fast|mainnet")
	producer := flag.String("producer", "go", "go|rust")
	sporks := flag.String("sporks", "", "genesis sporks, e.g. A2,B2,D40")
	live := flag.String("live", "", "spork that contract calls activate while the chain runs; the genesis lists it as not activated")
	n := flag.Int("n", 200, "momentums")
	secs := flag.Int("secs", 0, "stop after this many seconds of wall time (random mode)")
	dir := flag.String("dir", "", "output directory")
	bin := flag.String("rsnode", "", "rsnode binary")
	verb := flag.Bool("v", false, "print every call result")
	gossip := flag.Bool("gossip", false, "also submit user blocks to the importer and compare verdicts")
	dumpEvery := flag.Int("dump-every", 0, "compare full state every N momentums")
	ops := flag.Int("ops", 4, "average random calls per momentum")
	focus := flag.String("focus", "", "bridge|rewards|govern: weights for a few contracts (random mode)")
	kcase := flag.String("case", "", "known mode: which recorded difference to reproduce")
	powShare := flag.Int("pow", 0, "percent of the random user blocks that pay with PoW or PoW and fused plasma")
	forge := flag.Int("forge", 0, "percent of the momentums that are also offered in altered copies (Go producer)")
	forgeEnd := flag.Uint64("forge-end", 0, "height from which a forgery that Go accepts is offered to Rust and ends the run (default: random in the second half of a random or empty chain, never in a script)")
	forgeKinds := flag.String("forge-kinds", "", "regular expression: only these forgeries (default all)")
	keep := flag.Bool("keep", false, "keep the chain and the state dumps of a run that agrees")
	vector := flag.String("vector", "", "also write the chain as a test vector <path>.json and <path>.chain (Go producer)")
	timeout := flag.Duration("timeout", 5*time.Minute, "how long a node may take for one answer")
	flag.Parse()
	genesisSporks, err := parseSporks(*sporks)
	if err == nil {
		err = checkFlags(*mode)
	}
	_, focusKnown := focusSets[*focus]
	switch {
	case err != nil:
	case *prof != "fast" && *prof != "mainnet":
		err = fmt.Errorf("unknown profile %q", *prof)
	case *producer != "go" && *producer != "rust":
		err = fmt.Errorf("unknown producer %q", *producer)
	case *vector != "" && (*producer != "go" || *prof != "fast" || *live != ""):
		err = errors.New("-vector needs the Go producer, the fast profile and genesis sporks")
	case *focus != "" && !focusKnown:
		err = fmt.Errorf("unknown focus %q", *focus)
	case *live != "" && (len(*live) != 1 || !strings.Contains(sporkLetters, *live)):
		err = fmt.Errorf("no spork %q for -live", *live)
	case *live != "" && genesisSporks[(*live)[0]] != 0:
		err = fmt.Errorf("spork %s is already active from the genesis", *live)
	case *timeout <= 0:
		err = fmt.Errorf("-timeout %s gives no time", *timeout)
	case *forge > 0 && *producer != "go":
		err = errors.New("-forge needs the Go producer")
	case *forge > 0 && len(matching(*forgeKinds)) == 0:
		err = fmt.Errorf("no forgery matches %q", *forgeKinds)
	case *forge == 0 && (*forgeKinds != "" || *forgeEnd != 0):
		err = errors.New("-forge-kinds and -forge-end need -forge")
	}
	if err != nil {
		return verdict(err, "")
	}
	must(os.MkdirAll(*dir, 0o755))
	// Two runs would write the same dumps and share the scratch folder of the Rust node. The lock ends
	// with the process.
	folder, err := os.Open(*dir)
	must(err)
	if err := syscall.Flock(int(folder.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		return verdict(fmt.Errorf("another run uses %s: %w", *dir, err), "")
	}
	defer folder.Close()
	// Later than the limit of the Rust node, so that a hanging Rust node is reported as such.
	watch := newWatchdog(*timeout + time.Minute)
	rust := rustCommand{bin: *bin, dir: *dir, limit: *timeout, watch: watch}
	if *mode == "replay" {
		if err := replay(*dir, rust); err != nil {
			return verdict(err, "")
		}
		return 0
	}
	k := makeKeys()
	p := k.profile(*prof)
	p.forCase(*kcase)
	cfg := buildGenesis(k, p, genesisSporks)
	if *kcase == "1.7" {
		return verdict(emptyLegacyEntry(cfg, p, k, rust), "genesis with an empty legacy entry")
	}
	gj, err := genesis.MarshalGenesisJSON(cfg)
	must(err)
	must(os.WriteFile(filepath.Join(*dir, "genesis.json"), gj, 0o644))
	mb, _ := json.Marshal(meta{*prof, *sporks, *kcase})
	must(os.WriteFile(filepath.Join(*dir, "meta.json"), mb, 0o644))
	g, gh, err := NewGoNode(cfg, p.goParams(), k.producers())
	must(err)
	r, rh, err := rust.start(gj, p.rustParams(), k.producers())
	if err == nil && gh != rh {
		err = errors.New("another genesis hash: " + rh.String())
	}
	if failure := failureOf(err); failure != nil {
		return verdict(failure, "at the genesis")
	} else if err != nil {
		return verdict(&Divergence{"go starts from the genesis, rust says " + err.Error()}, gh.String())
	}
	f, err := os.Create(filepath.Join(*dir, "chain.txt"))
	must(err)
	w := &World{watch: watch, k: k, prof: p, params: p.goParams(), g: g, rng: rand.New(rand.NewSource(*seed)), dir: *dir, archF: f, arch: bufio.NewWriterSize(f, 1<<20), verb: *verb, gossip: *gossip, focus: *focus, powShare: *powShare}
	w.st = Stats{Seed: *seed, Mode: *mode, Profile: *prof, Producer: *producer, Sporks: *sporks + "/" + *live, Cov: map[string]int{}, Reasons: map[string]int{}, SendRej: map[string]int{}}
	if *live != "" {
		w.liveSpork = (*live)[0]
	}
	if *forge > 0 {
		// Its own generator: a chain is the same with and without forgeries.
		fr := rand.New(rand.NewSource(*seed ^ 0x666f726765))
		length := 0
		if *mode == "random" || *mode == "empty" {
			length = *n
		}
		w.forger = newForger(fr, *forge, matching(*forgeKinds), length, *forgeEnd)
		w.st.Forged = map[string]int{}
	}
	w.prod, w.imp = g, r
	if *producer == "rust" {
		w.prod, w.imp = r, g
	}
	must(w.initChain(cfg))
	if *vector != "" {
		args := []string{"-mode", *mode, "-seed", strconv.FormatInt(*seed, 10), "-sporks", *sporks}
		if *mode == "random" {
			args = append(args, "-n", strconv.Itoa(*n), "-ops", strconv.Itoa(*ops))
		}
		w.vec, err = newVectorWriter(*vector, strings.Join(args, " "))
		must(err)
		w.gossip = true // a refused block in a vector is one that both nodes refuse
	}
	t0 := time.Now()
	drive := func() error {
		if err := w.dumpCompare(); err != nil {
			return err
		}
		switch *mode {
		case "empty":
			for i := 0; i < *n; i++ {
				if err := w.step(1); err != nil {
					return err
				}
			}
		case "scenario":
			if err := w.scenario(); err != nil {
				return err
			}
		case "boundary":
			if err := w.boundary(); err != nil {
				return err
			}
		case "pow":
			if err := w.powMode(); err != nil {
				return err
			}
		case "known":
			if err := w.known(*kcase); err != nil {
				return err
			}
		case "random":
			if err := w.random(*n, *ops, *dumpEvery, time.Duration(*secs)*time.Second); err != nil {
				return err
			}
		default:
			return fmt.Errorf("-mode %s runs nothing", *mode)
		}
		if w.fail != nil { // found while sending the last blocks
			return w.fail
		}
		return w.dumpCompare()
	}
	err = drive()
	if errors.Is(err, errForgeryAccepted) {
		err = nil // the state was compared just before
	}
	if err == nil {
		err = w.comparedAll()
	}
	if closeErr := r.Close(); err == nil {
		err = closeErr
	}
	must(w.arch.Flush())
	if err != nil {
		w.st.Diverged = err.Error()
	}
	if w.vec != nil && err == nil {
		must(w.vec.finish(w, reference, gj, filepath.Join(*dir, "state.go")))
	}
	if err == nil && !*keep {
		for _, name := range []string{"chain.txt", "genesis.json", "meta.json", "state.go", "state.rust"} {
			must(os.Remove(filepath.Join(*dir, name)))
		}
	}
	w.writeStats()
	extent := fmt.Sprintf("dumps=%d", w.st.Dumps)
	if w.gossip {
		extent += fmt.Sprintf(" verdicts=%d", w.st.Verdicts)
	}
	if w.forger != nil {
		extent += fmt.Sprintf(" forged=%d not-offered=%d", w.st.Forgeries, w.st.NotOffered)
	}
	if w.st.EndedEarly != "" {
		extent += " ENDED EARLY: both nodes accepted " + w.st.EndedEarly
	}
	return verdict(err, fmt.Sprintf("seed=%d prod=%s prof=%s sporks=%s momentums=%d receives=%d ok=%d rev=%d desc=%d users=%d epochs=%d keys=%d %.1fs %s", *seed, *producer, *prof, w.st.Sporks, w.st.Momentums, w.st.Receives, w.st.Accepted, w.st.Reverted, w.st.Descend, w.st.UserBlocks, w.st.Epochs, w.st.StateKeys, time.Since(t0).Seconds(), extent))
}

// comparedAll makes sure that the run compared what its flags ask for.
func (w *World) comparedAll() error {
	switch {
	case w.liveSpork != 0 && w.st.EndedEarly == "" && !w.active(w.liveSpork):
		return fmt.Errorf("spork %c was never activated, so -live tested nothing", w.liveSpork)
	case w.gossip && w.st.Verdicts == 0:
		return errors.New("-gossip compared no verdict")
	case w.forger != nil && w.st.Forgeries == 0:
		return errors.New("-forge offered no momentum to both nodes")
	case w.powShare > 0 && len(w.st.PoW) == 0:
		return errors.New("-pow paid for no block")
	}
	return nil
}

// replay imports an archived chain into both nodes; at the first refusal it explains the block on both sides.
func replay(dir string, rust rustCommand) error {
	mb, err := os.ReadFile(filepath.Join(dir, "meta.json"))
	must(err)
	var m meta
	must(json.Unmarshal(mb, &m))
	k := makeKeys()
	p := k.profile(m.Profile)
	p.forCase(m.Case)
	sporks, err := parseSporks(m.Sporks)
	must(err)
	cfg := buildGenesis(k, p, sporks)
	gj, err := genesis.MarshalGenesisJSON(cfg)
	must(err)
	g, _, err := NewGoNode(cfg, p.goParams(), k.producers())
	must(err)
	r, _, err := rust.start(gj, p.rustParams(), k.producers())
	if err != nil {
		return err
	}
	defer r.Close()
	f, err := os.Open(filepath.Join(dir, "chain.txt"))
	must(err)
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 1<<20), 1<<28)
	var lines []string
	for sc.Scan() {
		lines = append(lines, sc.Text())
	}
	if err := sc.Err(); err != nil {
		return err
	}
	for i, ln := range lines {
		ts, hx, _ := strings.Cut(ln, " ")
		t, err := strconv.ParseUint(ts, 10, 64)
		must(err)
		raw, err := hex.DecodeString(hx)
		must(err)
		if i < len(lines)-1 {
			e1, e2 := g.Import(raw, t), r.Import(raw, t)
			if e1 == nil && e2 == nil {
				continue
			}
			fmt.Printf("momentum %d: go=%v rust=%v\n", i+2, e1, e2)
		}
		ge, err1 := g.Explain(raw)
		re, err2 := r.Explain(raw)
		fmt.Println("explain momentum", i+2, "errors:", err1, err2)
		printExplain(ge, re)
		return failureOf(err1, err2)
	}
	return errors.New("the run kept no momentum")
}

func deref(s *string) string {
	if s == nil {
		return "<del>"
	}
	return *s
}

func printExplain(ge, re []explainRow) {
	n := len(ge)
	if len(re) > n {
		n = len(re)
	}
	for i := 0; i < n; i++ {
		var a, b explainRow
		if i < len(ge) {
			a = ge[i]
		}
		if i < len(re) {
			b = re[i]
		}
		if string(a.Gen) != "" && a.Same != nil && *a.Same && b.Same != nil && *b.Same && a.ApplyErr == b.ApplyErr {
			continue
		}
		if a.Gen == nil && b.Gen == nil && a.ApplyErr == "" && b.ApplyErr == "" && a.GenErr == b.GenErr {
			continue
		}
		fmt.Printf("block %s %s type %d\n", a.Addr, a.Block, a.Type)
		fmt.Printf("  go:   cause=%s generr=%q applyerr=%q gen=%s\n", causeOf(a), a.GenErr, a.ApplyErr, a.Gen)
		fmt.Printf("  rust: cause=%s generr=%q applyerr=%q gen=%s\n", causeOf(b), b.GenErr, b.ApplyErr, b.Gen)
		gm, rm := map[string]string{}, map[string]string{}
		for _, e := range a.Patch {
			gm[*e[0]] = deref(e[1])
		}
		for _, e := range b.Patch {
			rm[*e[0]] = deref(e[1])
		}
		for k, v := range gm {
			if rm[k] != v {
				fmt.Printf("  key %s\n    go   %s\n    rust %s\n", k, v, orAbsent(rm, k))
			}
		}
		for k, v := range rm {
			if _, ok := gm[k]; !ok {
				fmt.Printf("  key %s\n    go   <absent>\n    rust %s\n", k, v)
			}
		}
	}
}

func orAbsent(m map[string]string, k string) string {
	if v, ok := m[k]; ok {
		return v
	}
	return "<absent>"
}
func causeOf(r explainRow) string {
	if r.Cause == nil {
		return "none"
	}
	return strconv.Quote(*r.Cause)
}

func (w *World) random(n, avgOps, dumpEvery int, max time.Duration) error {
	t0 := time.Now()
	epoch := w.prof.Cfg.EpochDurationSec
	w.deadlines = w.prof.Name == "fast"
	if w.deadlines {
		w.staticDeadlines()
	}
	wantBoot := w.prof.Name == "fast" && w.rng.Intn(8) > 0
	for i := 0; i < n; i++ {
		if wantBoot && w.height > 1 && w.active('B') {
			wantBoot = false
			if err := w.bootstrap(); err != nil {
				return err
			}
		}
		if max > 0 && time.Since(t0) > max {
			break
		}
		w.runLater()
		w.heightDeadlines()
		for c := w.rng.Intn(2*avgOps + 1); c > 0; c-- {
			w.randomOp()
		}
		if w.rng.Intn(3) == 0 {
			w.receiveAll(1 + w.rng.Intn(4))
		}
		slots := uint64(1)
		switch x := w.rng.Intn(100); {
		case x < 12:
			slots = uint64(2 + w.rng.Intn(5))
		case x < 18:
			slots = uint64(10 + w.rng.Intn(50))
		case x < 20:
			slots = (epoch*uint64(1+w.rng.Intn(3)) + 90) / 10
		}
		if w.rng.Intn(100) < 30 {
			if x := w.timeDeadline(); x > 0 {
				slots = x
			}
		}
		if err := w.step(slots); err != nil {
			return err
		}
		if dumpEvery > 0 && i%dumpEvery == dumpEvery-1 {
			if err := w.dumpCompare(); err != nil {
				return err
			}
		}
	}
	return nil
}
