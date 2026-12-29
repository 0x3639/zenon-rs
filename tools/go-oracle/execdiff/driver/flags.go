package main

import (
	"cmp"
	"errors"
	"flag"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"
)

// options are the flags of a run.
type options struct {
	mode, profile, producer, sporks, live, dir, rsnode, focus, kcase, forgeKinds, foreign, vector, rollbacks, limits string
	n, secs, dumpEvery, ops, pow, forge, rivals, rounds                                                              int
	seed                                                                                                             int64
	forgeEnd                                                                                                         uint64
	verbose, gossip, keep                                                                                            bool
	timeout                                                                                                          time.Duration

	heights map[byte]uint64 // read from sporks
	kinds   []forgery       // selected by forgeKinds

	foreignKinds []forgery   // selected by foreign
	depths       []uint64    // read from rollbacks
	pool         *poolLimits // read from limits
}

// emptyEntry is the known case that compares two genesis files and makes no chain.
const emptyEntry = "1.7"

// A flagRule says in which modes a flag has an effect and which values it can have there.
type flagRule struct {
	modes []string
	check func() error // for a flag that is given; nil if every value makes sense
}

// rules has the rule of every flag. A command line that would run something else than it says is
// refused: a flag in a mode that ignores it, a value that means nothing, and a flag without a rule.
func (o *options) rules() map[string]flagRule {
	const genesis, replay = "known -case " + emptyEntry, "replay"
	chain := []string{"empty", "scenario", "boundary", "random", "pow", "pool", "known"}
	start := append([]string{genesis}, chain...)
	batches := []string{"sync", "limits"}
	start = append(start, batches...)
	every := append([]string{replay}, start...)
	random, moves := []string{"random"}, []string{"random", "sync"}
	return map[string]flagRule{
		"mode": {every, func() error {
			if o.mode == "pool" && !o.gossip {
				return errors.New("needs -gossip")
			}
			return nil
		}},
		"dir":     {every, nil},
		"rsnode":  {every, nil},
		"timeout": {every, func() error { return atLeast(1, o.timeout) }},

		"case":    {[]string{"known", genesis}, nil}, // known refuses an unknown one
		"profile": {start, func() error { return oneOf(o.profile, "fast", "mainnet") }},
		"sporks": {start, func() error {
			_, err := parseSporks(o.sporks)
			return err
		}},

		"rounds": {[]string{"sync"}, func() error { return atLeast(1, o.rounds) }},
		"limits": {batches, func() error {
			l, err := parseLimits(o.limits)
			if err == nil && o.mode == "limits" && (l.account < 3 || l.accounts < 3 || l.total < l.account+3 || l.ttl < 4) {
				err = errors.New("-mode limits needs room for three blocks of an account, three accounts and three blocks of the others, and four momentums")
			}
			return err
		}},

		"producer": {chain, func() error { return oneOf(o.producer, "go", "rust") }},
		"gossip":   {chain, nil},
		"keep":     {chain, nil},
		"v":        {append(chain, batches...), nil},
		"seed": {append(chain, "sync"), func() error {
			if o.mode != "random" && o.mode != "sync" && o.forge == 0 && o.foreign == "" {
				return fmt.Errorf("-mode %s uses it only with -forge or -foreign", o.mode)
			}
			return nil
		}},
		"rollbacks": {chain, func() error {
			if o.forge != 0 {
				return errors.New("goes without -forge")
			}
			_, err := parseDepths(o.rollbacks)
			return err
		}},
		"live": {[]string{"scenario", "boundary", "random", "sync"}, func() error {
			if len(o.live) != 1 || !strings.Contains(sporkLetters, o.live) {
				return errors.New("no such spork")
			}
			if o.mode == "scenario" && o.live == "B" {
				return errors.New("-mode scenario sets up the bridge before; use -mode boundary")
			}
			heights, _ := parseSporks(o.sporks) // the rule of -sporks reports an error
			if _, ok := heights[o.live[0]]; ok {
				return errors.New("already active from the genesis")
			}
			return nil
		}},
		"vector": {chain, func() error {
			// Without -gossip a refused block in a vector is one that only Go has judged, and with -secs
			// the command in its header makes another chain.
			if o.vector == "" || !o.gossip || o.producer != "go" || o.profile != "fast" || o.live != "" || o.forge != 0 || o.secs != 0 {
				return errors.New("needs a path, -gossip, the Go producer, the fast profile, genesis sporks and no -forge or -secs")
			}
			return nil
		}},

		"forge": {chain, func() error {
			if o.producer != "go" {
				return errors.New("needs the Go producer")
			}
			return percentage(o.forge)
		}},
		"forge-end": {chain, func() error { return cmp.Or(o.needsForge(), atLeast(1, o.forgeEnd)) }},
		"forge-kinds": {chain, func() error {
			kinds, err := matching(o.forgeKinds)
			if err == nil && len(kinds) == 0 {
				err = errors.New("no forgery matches")
			}
			return cmp.Or(o.needsForge(), err)
		}},
		"foreign": {chain, func() error {
			if o.producer != "go" {
				return errors.New("needs the Go producer")
			}
			kinds, err := matching(o.foreign)
			if err == nil && len(kinds) == 0 {
				err = errors.New("no forgery matches")
			}
			for _, f := range kinds {
				if f.raw || f.unsealed || f.genuine() {
					err = cmp.Or(err, fmt.Errorf("%s does not change the blocks alone", f.name))
				}
			}
			return err
		}},

		"n": {[]string{"empty", "random", "sync"}, func() error {
			if o.mode == "sync" {
				return atLeast(3, o.n)
			}
			return atLeast(1, o.n)
		}},
		"secs":       {random, func() error { return atLeast(0, o.secs) }},
		"dump-every": {random, func() error { return atLeast(0, o.dumpEvery) }},
		"ops":        {moves, func() error { return atLeast(0, o.ops) }},
		"pow":        {moves, func() error { return percentage(o.pow) }},
		"rivals": {moves, func() error {
			if o.mode == "random" && !o.gossip {
				return errors.New("needs -gossip")
			}
			return percentage(o.rivals)
		}},
		"focus": {moves, func() error {
			if focusSets[o.focus] == "" {
				return errors.New("no such focus")
			}
			return nil
		}},
	}
}

func atLeast[T cmp.Ordered](least, value T) error {
	if value < least {
		return fmt.Errorf("must be at least %v", least)
	}
	return nil
}

func percentage(value int) error {
	if value < 0 || value > 100 {
		return errors.New("must be from 0 to 100")
	}
	return nil
}

func oneOf(value string, values ...string) error {
	if !slices.Contains(values, value) {
		return fmt.Errorf("must be %s", strings.Join(values, " or "))
	}
	return nil
}

func (o *options) needsForge() error {
	if o.forge == 0 {
		return errors.New("needs -forge")
	}
	return nil
}

// parseSporks reads "A2,D40": the letter of a spork and the height from which it is active.
func parseSporks(s string) (map[byte]uint64, error) {
	m := map[byte]uint64{}
	if s == "" || s == "none" {
		return m, nil
	}
	for _, x := range strings.Split(s, ",") {
		if x == "" || strings.IndexByte(sporkLetters, x[0]) < 0 {
			return nil, fmt.Errorf("no spork %q", x)
		}
		h, err := strconv.ParseUint(x[1:], 10, 64)
		if err != nil || h == 0 {
			return nil, fmt.Errorf("%q has no height from 1 on", x)
		}
		if _, twice := m[x[0]]; twice {
			return nil, fmt.Errorf("spork %c is given twice", x[0])
		}
		m[x[0]] = h
	}
	return m, nil
}

// parseLimits reads "5,6,20,12". 0 would mean the real limit to one node and none to the other.
func parseLimits(s string) (*poolLimits, error) {
	l := &poolLimits{}
	n, err := fmt.Sscanf(s, "%d,%d,%d,%d", &l.account, &l.accounts, &l.total, &l.ttl)
	if err != nil || n != 4 || fmt.Sprintf("%d,%d,%d,%d", l.account, l.accounts, l.total, l.ttl) != s || min(l.account, l.accounts, l.total, l.ttl) < 1 {
		return nil, errors.New("needs four numbers from 1 on")
	}
	return l, nil
}

// parseFlags reads the command line. Every flag is defined here and needs a rule above.
func parseFlags() (*options, error) {
	o := &options{}
	flag.Int64Var(&o.seed, "seed", 1, "generator seed")
	flag.StringVar(&o.mode, "mode", "random", "empty|scenario|boundary|random|sync|limits|pow|pool|known|replay")
	flag.StringVar(&o.profile, "profile", "fast", "fast|mainnet")
	flag.StringVar(&o.producer, "producer", "go", "go|rust")
	flag.StringVar(&o.sporks, "sporks", "", "genesis sporks, e.g. A2,B2,D40")
	flag.StringVar(&o.live, "live", "", "spork that contract calls activate while the chain runs; the genesis lists it as not activated")
	flag.IntVar(&o.n, "n", 200, "momentums")
	flag.IntVar(&o.rounds, "rounds", 20, "how many branches to make after the first -n momentums (sync mode)")
	flag.StringVar(&o.limits, "limits", "", "small account pools: blocks of an account, accounts, blocks in all, and momentums that a block may wait, e.g. 5,6,20,12")
	flag.IntVar(&o.secs, "secs", 0, "stop after this many seconds of wall time (random mode)")
	flag.StringVar(&o.dir, "dir", "", "output directory")
	flag.StringVar(&o.rsnode, "rsnode", "", "rsnode binary")
	flag.BoolVar(&o.verbose, "v", false, "print every call result")
	flag.BoolVar(&o.gossip, "gossip", false, "also submit user blocks to the importer and compare verdicts; offer refused ones again as from a peer")
	flag.IntVar(&o.dumpEvery, "dump-every", 0, "compare full state every N momentums")
	flag.IntVar(&o.ops, "ops", 4, "average random calls per momentum")
	flag.StringVar(&o.focus, "focus", "", "bridge|rewards|govern: weights for a few contracts (random and sync mode)")
	flag.StringVar(&o.kcase, "case", "", "known mode: which recorded difference to reproduce")
	flag.IntVar(&o.pow, "pow", 0, "percent of the random user blocks that pay with PoW or PoW and fused plasma")
	flag.IntVar(&o.rivals, "rivals", 0, "percent of the random user blocks that get a competing block of the same height, or one that was offered before (with -gossip)")
	flag.IntVar(&o.forge, "forge", 0, "percent of the momentums that are also offered in altered copies (Go producer)")
	flag.Uint64Var(&o.forgeEnd, "forge-end", 0, "height from which a forgery that Go accepts is offered to Rust and ends the run (default: random in the second half of a random or empty chain, never in a script)")
	flag.StringVar(&o.forgeKinds, "forge-kinds", "", "regular expression: only these forgeries (default all but unhashed-* and stale-*)")
	flag.StringVar(&o.foreign, "foreign", "", "regular expression: the Go producer makes these forgeries itself, where Go accepts them, and the chain goes on after them")
	flag.BoolVar(&o.keep, "keep", false, "keep the chain and the state dumps of a run that agrees")
	flag.StringVar(&o.vector, "vector", "", "also write the chain as a test vector <path>.json and <path>.chain (Go producer, with -gossip)")
	flag.StringVar(&o.rollbacks, "rollbacks", "", "at the end of the chain, roll both nodes back by each of these numbers of momentums, e.g. 1,100, and import them again")
	flag.DurationVar(&o.timeout, "timeout", 5*time.Minute, "how long a node may take for one answer")
	flag.Parse()
	if err := o.check(); err != nil {
		return nil, err
	}
	var err error
	if o.heights, err = parseSporks(o.sporks); err == nil {
		o.kinds, err = matching(o.forgeKinds)
	}
	if err == nil {
		o.foreignKinds, err = matching(o.foreign)
	}
	if err == nil && o.rollbacks != "" {
		o.depths, err = parseDepths(o.rollbacks)
	}
	if err == nil && o.limits != "" {
		o.pool, err = parseLimits(o.limits)
	}
	return o, err
}

// check applies the rules to the flags that are given.
func (o *options) check() error {
	rules := o.rules()
	mode := o.mode
	if mode == "known" && o.kcase == emptyEntry {
		mode += " -case " + emptyEntry
	}
	if !slices.Contains(rules["mode"].modes, mode) {
		return fmt.Errorf("unknown mode %q", o.mode)
	}
	if flag.NArg() > 0 {
		return fmt.Errorf("%q is no flag", flag.Arg(0))
	}
	var first error
	flag.VisitAll(func(f *flag.Flag) {
		if _, ok := rules[f.Name]; !ok {
			first = cmp.Or(first, fmt.Errorf("-%s has no rule in flags.go", f.Name))
		}
	})
	flag.Visit(func(f *flag.Flag) {
		rule := rules[f.Name]
		if !slices.Contains(rule.modes, mode) {
			first = cmp.Or(first, fmt.Errorf("-mode %s ignores -%s", mode, f.Name))
		} else if rule.check != nil {
			if err := rule.check(); err != nil {
				first = cmp.Or(first, fmt.Errorf("-%s %s: %w", f.Name, f.Value, err))
			}
		}
	})
	return first
}

// chainFlags returns the given flags that shape the chain. The driver makes the same chain from them.
func chainFlags() string {
	others := []string{"dir", "keep", "rollbacks", "rsnode", "timeout", "v", "vector"}
	var out []string
	flag.Visit(func(f *flag.Flag) {
		if slices.Contains(others, f.Name) {
			return
		}
		value := f.Value.String()
		if _, isSwitch := f.Value.(interface{ IsBoolFlag() bool }); !isSwitch {
			out = append(out, "-"+f.Name, value)
		} else if value == "true" {
			out = append(out, "-"+f.Name) // a word after a switch would be no value
		}
	})
	return strings.Join(out, " ")
}
