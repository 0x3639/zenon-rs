package main

import (
	"bufio"
	"cmp"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/zenon-network/go-zenon-v1/internal/genesis"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/types"
)

// reference is the go-zenon-v1 commit this driver was compiled with; build.sh sets it.
var reference = "unknown"

type meta struct {
	Profile, Sporks, Case string
}

// lastLine is locked by the first verdict: a run has only one, also when a signal comes at its end.
var lastLine sync.Mutex

// verdict prints the result of a run and returns its exit code: 0 the nodes agree, 3 they disagree,
// 2 the run says nothing. Only a Divergence is a difference between the nodes.
func verdict(err error, details string) int {
	lastLine.Lock()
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

func main() {
	signals := make(chan os.Signal, 1)
	for _, s := range []os.Signal{syscall.SIGINT, syscall.SIGTERM, syscall.SIGHUP} {
		if !signal.Ignored(s) {
			signal.Notify(signals, s)
		}
	}
	go func() {
		code := verdict(fmt.Errorf("stopped by a signal: %v", <-signals), "")
		stopRustNode()
		os.Exit(code)
	}()
	os.Exit(run())
}

func run() int {
	defer stopRustNode()
	o, err := parseFlags()
	if err != nil {
		return verdict(err, "")
	}
	must(os.MkdirAll(o.dir, 0o755))
	// Two runs would write the same dumps and share the scratch folder of the Rust node. The lock ends
	// with the process.
	folder, err := os.Open(o.dir)
	must(err)
	if err := syscall.Flock(int(folder.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		return verdict(fmt.Errorf("another run uses %s: %w", o.dir, err), "")
	}
	defer folder.Close()
	// Later than the limit of the Rust node, so that a hanging Rust node is reported as such.
	watch := newWatchdog(o.timeout + time.Minute)
	rust := rustCommand{bin: o.rsnode, dir: o.dir, limit: o.timeout, watch: watch, disk: o.rollbacks != ""}
	if rust.disk {
		defer os.RemoveAll(goData(o.dir)) // the Rust node removes it when it ends, but it may never start
	}
	if o.mode == "replay" {
		extent, err := replay(o.dir, rust)
		return verdict(err, extent)
	}
	k := makeKeys()
	p := k.profile(o.profile)
	p.forCase(o.kcase)
	p.Limits = o.pool
	cfg := buildGenesis(k, p, o.heights)
	if o.kcase == emptyEntry {
		return verdict(emptyLegacyEntry(cfg, p, k, rust), "genesis with an empty legacy entry")
	}
	gj, err := genesis.MarshalGenesisJSON(cfg)
	must(err)
	must(os.WriteFile(filepath.Join(o.dir, "genesis.json"), gj, 0o644))
	mb, _ := json.Marshal(meta{o.profile, o.sporks, o.kcase})
	must(os.WriteFile(filepath.Join(o.dir, "meta.json"), mb, 0o644))
	f, err := os.Create(filepath.Join(o.dir, "chain.txt"))
	must(err)
	g, r, err := startBoth(cfg, gj, p, k, rust)
	if err != nil {
		return verdict(err, "at the genesis")
	}
	w := &World{watch: watch, k: k, prof: p, params: p.goParams(), g: g, rng: rand.New(rand.NewSource(o.seed)), dir: o.dir, archF: f, arch: bufio.NewWriterSize(f, 1<<20), verb: o.verbose, gossip: o.gossip, focus: o.focus, powShare: o.pow}
	w.st = Stats{Seed: o.seed, Mode: o.mode, Profile: o.profile, Producer: o.producer, Sporks: o.sporks + "/" + o.live, Cov: map[string]int{}, Reasons: map[string]int{}, SendRej: map[string]int{}}
	if o.live != "" {
		w.liveSpork = o.live[0]
	}
	if o.forge > 0 {
		// Its own generator: a chain is the same with and without forgeries.
		fr := rand.New(rand.NewSource(o.seed ^ 0x666f726765))
		length := 0
		if o.mode == "random" || o.mode == "empty" {
			length = o.n
		}
		w.forger = newForger(fr, o.forge, o.kinds, length, o.forgeEnd)
		w.st.Forged = map[string]int{}
	}
	if o.foreign != "" {
		// For the same reason, but these change the chain.
		must(w.foreign(rand.New(rand.NewSource(o.seed^0x666f726569676e)), o.foreignKinds))
	}
	if o.rivals > 0 {
		w.rivals = &rivals{rng: rand.New(rand.NewSource(o.seed ^ 0x726976616c)), percent: o.rivals, apart: map[types.Address]apart{}}
		w.st.Rivals, w.st.Apart = map[string]int{}, map[string]int{}
	}
	w.prod, w.imp = g, r
	if o.producer == "rust" {
		w.prod, w.imp = r, g
	}
	must(w.initChain(cfg))
	var b *branches
	if o.mode == "sync" || o.mode == "limits" {
		if b, err = newBranches(w, cfg, o.seed, o.ops); err != nil {
			return verdict(err, "at the genesis of the maker")
		}
	}
	if o.vector != "" {
		w.vec = &vectorWriter{path: o.vector, command: chainFlags()}
	}
	t0 := time.Now()
	drive := func() error {
		if err := w.dumpCompare(); err != nil {
			return err
		}
		switch o.mode {
		case "empty":
			for i := 0; i < o.n; i++ {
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
		case "pool":
			if err := w.poolMode(); err != nil {
				return err
			}
		case "known":
			if err := w.known(o.kcase); err != nil {
				return err
			}
		case "sync":
			if err := b.syncMode(o.n, o.rounds); err != nil {
				return err
			}
		case "limits":
			if err := b.limitsMode(); err != nil {
				return err
			}
		case "random":
			if err := w.random(o.n, o.ops, o.dumpEvery, time.Duration(o.secs)*time.Second); err != nil {
				return err
			}
		default:
			return fmt.Errorf("-mode %s runs nothing", o.mode)
		}
		if w.fail != nil { // found while sending the last blocks
			return w.fail
		}
		if err := w.settleRivals(); err != nil {
			return err
		}
		if err := w.comparePools(); err != nil {
			return err
		}
		return cmp.Or(w.dumpCompare(), w.rollBack(o.depths))
	}
	err = drive()
	if b != nil {
		b.count()
	}
	if errors.Is(err, errForgeryAccepted) {
		err = nil // the state was compared just before
	}
	if err == nil {
		err = w.comparedAll()
	}
	err = cmp.Or(err, g.Close(), r.Close()) // r removes the data of both
	must(w.arch.Flush())
	if err != nil {
		w.st.Diverged = err.Error()
	}
	if w.vec != nil && err == nil {
		must(w.vec.finish(w, reference, gj, filepath.Join(o.dir, "state.go")))
	}
	if err == nil && !o.keep {
		for _, name := range []string{"chain.txt", "genesis.json", "meta.json", "state.go", "state.rust"} {
			must(os.Remove(filepath.Join(o.dir, name)))
		}
	}
	w.writeStats()
	extent := fmt.Sprintf("dumps=%d", w.st.Dumps)
	if w.gossip {
		extent += fmt.Sprintf(" verdicts=%d peer-only=%d", w.st.Verdicts, w.st.PeerOnly)
	}
	if w.forger != nil {
		extent += fmt.Sprintf(" forged=%d not-offered=%d", w.st.Forgeries, w.st.NotOffered)
	}
	if b != nil {
		extent += fmt.Sprintf(" batches=%d reorgs=%d deepest=%d", w.st.batches(), w.st.Reorgs, w.st.Deepest)
	}
	if o.foreign != "" {
		extent += fmt.Sprintf(" foreign=%d", w.st.foreign())
	}
	if w.rivals != nil {
		extent += fmt.Sprintf(" rivals=%d", w.st.rivals())
	}
	if o.rollbacks != "" {
		extent += fmt.Sprintf(" rollbacks=%d", w.st.Rollbacks)
	}
	if w.st.EndedEarly != "" {
		extent += " ENDED EARLY: both nodes accepted " + w.st.EndedEarly
	}
	return verdict(err, fmt.Sprintf("seed=%d prod=%s prof=%s sporks=%s momentums=%d receives=%d ok=%d rev=%d desc=%d users=%d epochs=%d keys=%d %.1fs %s", o.seed, o.producer, o.profile, w.st.Sporks, w.st.Momentums, w.st.Receives, w.st.Accepted, w.st.Reverted, w.st.Descend, w.st.UserBlocks, w.st.Epochs, w.st.StateKeys, time.Since(t0).Seconds(), extent))
}

// comparedAll makes sure that the run compared what its flags ask for.
func (w *World) comparedAll() error {
	switch {
	case w.st.Momentums == 0:
		return errors.New("the chain has no momentum")
	case w.liveSpork != 0 && w.underLive == 0:
		return fmt.Errorf("no momentum was made under spork %c, so -live tested nothing", w.liveSpork)
	case w.gossip && w.st.Verdicts == 0:
		return errors.New("-gossip compared no verdict")
	case w.gossip && w.wantLate && w.st.PeerOnly == 0:
		return errors.New("the PoW price has risen, but no node took a block that pays the price before it")
	case w.forger != nil && w.st.Forgeries == 0:
		return errors.New("-forge offered no momentum to both nodes")
	case w.rivals != nil && w.st.rivals() == 0:
		return errors.New("-rivals offered no competing block")
	case w.st.Mode == "sync" && w.st.Reorgs == 0:
		return errors.New("-mode sync replaced no momentum of the compared nodes")
	case w.st.Foreign != nil && w.st.foreign() == 0:
		return errors.New("-foreign changed no momentum")
	case w.powShare > 0 && len(w.st.PoW) == 0:
		return errors.New("-pow paid for no block")
	}
	return nil
}

// startBoth starts both nodes from a genesis that go accepts.
func startBoth(cfg *genesis.GenesisConfig, gj []byte, p *Profile, k *Keys, rust rustCommand) (*GoNode, *RustNode, error) {
	data := ""
	if rust.disk {
		data = goData(rust.dir)
		must(os.RemoveAll(data))
	}
	g, gh, err := NewGoNode(cfg, p.goParams(), p.goPool(), k.producers(), data)
	if err != nil {
		return nil, nil, err
	}
	r, rh, err := rust.start(gj, p.rustParams(), k.producers())
	if err == nil && gh != rh {
		err = errors.New("another genesis hash: " + rh.String() + " instead of " + gh.String())
	}
	if err != nil && failureOf(err) == nil {
		err = &Divergence{"go starts from the genesis, rust says " + err.Error()}
	}
	return g, r, err
}

// replay imports an archived chain into both nodes and compares the complete state after it. If the nodes
// differ, it prints an explanation of the momentum at which they do. It returns what it compared.
func replay(dir string, rust rustCommand) (string, error) {
	mb, err := os.ReadFile(filepath.Join(dir, "meta.json"))
	if err != nil {
		return "", err
	}
	var m meta
	if err := json.Unmarshal(mb, &m); err != nil {
		return "", fmt.Errorf("meta.json: %w", err)
	}
	chain, err := readChain(filepath.Join(dir, "chain.txt"))
	if err != nil {
		return "", err
	}
	k := makeKeys()
	p := k.profile(m.Profile)
	p.forCase(m.Case)
	sporks, err := parseSporks(m.Sporks)
	if err != nil {
		return "", fmt.Errorf("meta.json: %w", err)
	}
	cfg := buildGenesis(k, p, sporks)
	gj, err := genesis.MarshalGenesisJSON(cfg)
	must(err)
	g, r, err := startBoth(cfg, gj, p, k, rust)
	if err != nil {
		return "at the genesis", err
	}
	// The dumps of the run that made the chain stay as they are.
	w := &World{g: g, prod: g, imp: r, dir: r.scratch}
	last, err := w.replayChain(chain, 2)
	err = cmp.Or(err, r.Close(), g.Close())
	if err != nil && failureOf(err) == nil {
		// An explanation needs the state before the momentum and changes the pools, so it gets new nodes.
		if g, r, err := startBoth(cfg, gj, p, k, rust); err == nil {
			explain(chain[:last+1], g, r)
			_, _ = r.Close(), g.Close() // the result is known
		}
	}
	return fmt.Sprintf("replay of %d momentums dumps=%d", len(chain), w.st.Dumps), err
}

// archived is a momentum with the time at which the nodes got it.
type archived struct {
	time uint64
	raw  []byte
}

func readChain(path string) ([]archived, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var out []archived
	for line := range strings.Lines(string(b)) {
		ts, hx, _ := strings.Cut(strings.TrimSpace(line), " ")
		t, err1 := strconv.ParseUint(ts, 10, 64)
		raw, err2 := hex.DecodeString(hx)
		if err := cmp.Or(err1, err2); err != nil {
			return nil, fmt.Errorf("%s, line %d: %w", path, len(out)+1, err)
		}
		out = append(out, archived{t, raw})
	}
	if len(out) == 0 {
		return nil, errors.New("the run kept no momentum")
	}
	return out, nil
}

// replayChain imports chain, which begins with momentum first, into both nodes and compares their states
// after it. It also returns the index of the momentum it came to.
func (w *World) replayChain(chain []archived, first uint64) (int, error) {
	for i, m := range chain {
		height := first + uint64(i)
		goErr, rustErr := w.g.Import(m.raw, m.time), w.rust().Import(m.raw, m.time)
		if failure := failureOf(goErr, rustErr); failure != nil {
			return i, fmt.Errorf("%w, on momentum %d", failure, height)
		}
		if goErr != nil && rustErr != nil {
			return i, fmt.Errorf("both nodes refuse momentum %d: go says %v, rust says %v", height, goErr, rustErr)
		}
		if goErr != nil || rustErr != nil {
			return i, &Divergence{fmt.Sprintf("momentum %d: go says %v, rust says %v", height, goErr, rustErr)}
		}
	}
	last := len(chain) - 1
	dm, err := nom.DecodeDetailedMomentumRLP(chain[last].raw)
	must(err) // go has imported it
	w.last, w.height = dm.Momentum, dm.Momentum.Height
	return last, w.dumpCompare()
}

// explain prints what both nodes make of the blocks of the last momentum of chain.
func explain(chain []archived, g, r Backend) {
	last := len(chain) - 1
	for i, m := range chain[:last] {
		if err := cmp.Or(g.Import(m.raw, m.time), r.Import(m.raw, m.time)); err != nil {
			fmt.Printf("no explanation: momentum %d is refused now: %v\n", i+2, err)
			return
		}
	}
	ge, err1 := g.Explain(chain[last].raw)
	re, err2 := r.Explain(chain[last].raw)
	fmt.Println("explain momentum", last+2, "errors:", err1, err2)
	printExplain(ge, re)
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
		if err := w.randomStep(avgOps); err != nil {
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

// randomStep sends random blocks and makes a momentum.
func (w *World) randomStep(avgOps int) error {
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
		slots = (w.prof.Cfg.EpochDurationSec*uint64(1+w.rng.Intn(3)) + 90) / 10
	}
	if w.rng.Intn(100) < 30 {
		if x := w.timeDeadline(); x > 0 {
			slots = x
		}
	}
	return w.step(slots)
}
