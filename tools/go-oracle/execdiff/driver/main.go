package main

import (
	"bufio"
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

	"github.com/0x3639/go-zenon-v1/internal/genesis"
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
	rust := rustCommand{bin: o.rsnode, dir: o.dir, limit: o.timeout, watch: watch}
	if o.mode == "replay" {
		if err := replay(o.dir, rust); err != nil {
			return verdict(err, "")
		}
		return 0
	}
	k := makeKeys()
	p := k.profile(o.profile)
	p.forCase(o.kcase)
	cfg := buildGenesis(k, p, o.heights)
	if o.kcase == emptyEntry {
		return verdict(emptyLegacyEntry(cfg, p, k, rust), "genesis with an empty legacy entry")
	}
	gj, err := genesis.MarshalGenesisJSON(cfg)
	must(err)
	must(os.WriteFile(filepath.Join(o.dir, "genesis.json"), gj, 0o644))
	mb, _ := json.Marshal(meta{o.profile, o.sporks, o.kcase})
	must(os.WriteFile(filepath.Join(o.dir, "meta.json"), mb, 0o644))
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
	f, err := os.Create(filepath.Join(o.dir, "chain.txt"))
	must(err)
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
	w.prod, w.imp = g, r
	if o.producer == "rust" {
		w.prod, w.imp = r, g
	}
	must(w.initChain(cfg))
	if o.vector != "" {
		w.vec, err = newVectorWriter(o.vector, chainFlags())
		must(err)
		w.gossip = true // a refused block in a vector is one that both nodes refuse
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
		case "known":
			if err := w.known(o.kcase); err != nil {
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
		extent += fmt.Sprintf(" verdicts=%d", w.st.Verdicts)
	}
	if w.forger != nil {
		extent += fmt.Sprintf(" forged=%d not-offered=%d", w.st.Forgeries, w.st.NotOffered)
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
