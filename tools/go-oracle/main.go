package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

type generator struct {
	filename string
	run      func() any
}

// generators maps every vector file to the function that builds it. They share no mutable
// state, so they run side by side.
var generators = []generator{
	{"crypto_types.json", func() any { return generateCryptoTypes() }},
	{"patch_db.json", func() any { return generatePatchDB() }},
	{"wallet.json", func() any { return generateWallet() }},
	{"nom.json", func() any { return generateNom() }},
	{"rlp.json", func() any { return generateRLP() }},
	{"pow_dp.json", func() any { return generatePowDP() }},
	{"consensus.json", func() any { return generateConsensus() }},
	{"abi.json", func() any { return generateABI() }},
	{"genesis.json", func() any { return generateGenesis() }},
	{"chain.json", func() any { return generateChain() }},
}

// sequentialGenerators run after the others, one at a time, because they change process-wide state:
// p2p replaces crypto/rand.Reader for a moment and a mock chain sets the spork ids.
var sequentialGenerators = []generator{
	{"p2p.json", func() any { return generateP2P() }},
	{"vm_scenarios.json", func() any { return generateVMScenarios() }},
	{"vm_hardening.json", func() any { return generateVMHardening() }},
	{"bend_plasma_rewards_traces.json", func() any { return generateBendPlasmaRewardsTraces() }},
}

func main() {
	time.Local = time.UTC

	outDir := flag.String("out", "", "output directory for the generated JSON vectors (required)")
	only := flag.String("only", "", "comma-separated vector file names to generate (default: all)")
	fault := flag.String("fault-scenario", "", "run the Bend trace of this fault and print its result (for a build with the fault overlay)")
	flag.StringVar(&bendDir, "bend-dir", "", "zenon-rs test/bend directory with the Bend models (for bend_plasma_rewards_traces.json)")
	flag.Parse()

	if *fault != "" {
		fmt.Println(faultResultMarker + string(must(json.Marshal(runSingleBendFaultScenario(*fault)))))
		return
	}
	if *outDir == "" {
		fmt.Fprintln(os.Stderr, "go-oracle: -out is required")
		os.Exit(2)
	}
	absOut := must(filepath.Abs(*outDir))
	selected := map[string]bool{}
	for _, name := range strings.Split(*only, ",") {
		if name != "" {
			selected[name] = true
		}
	}

	fmt.Printf("go-oracle: generating golden vectors for %s@%s into %s\n", upstreamRepo, upstreamCommit[:12], absOut)
	generate := func(g generator) {
		if len(selected) > 0 && !selected[g.filename] {
			return
		}
		start := time.Now()
		n, err := writeVectorJSON(absOut, g.filename, g.run())
		if err != nil {
			fmt.Fprintf(os.Stderr, "ERROR generating %s: %v\n", g.filename, err)
			os.Exit(1)
		}
		fmt.Printf("  [ok] %-32s %8d bytes  (%s)\n", g.filename, n, time.Since(start).Round(time.Millisecond))
	}
	var wg sync.WaitGroup
	for _, g := range generators {
		wg.Add(1)
		go func() {
			defer wg.Done()
			generate(g)
		}()
	}
	wg.Wait()
	for _, g := range sequentialGenerators {
		generate(g)
	}
}
