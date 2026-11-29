package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"time"

	"github.com/inconshreveable/log15"
	"github.com/zenon-network/go-zenon/zenon/mock"
)

func main() {
	time.Local = time.UTC
	for _, lg := range mock.AllLoggers {
		lg.SetHandler(log15.LvlFilterHandler(log15.LvlError, log15.StderrHandler))
	}

	defaultOut := filepath.Join("..", "..", "testdata", "vectors")
	outDir := flag.String("out", defaultOut, "output directory for generated golden JSON test vectors")
	faultScenario := flag.String("fault-scenario", "", "internal: run a single Bend fault scenario and print JSON marker")
	verifyFaults := flag.Bool("verify-faults", false, "run Bend plasma/rewards scenarios with all 8 go run -overlay faults and print table")
	p2pHelper := flag.Bool("p2p-helper", false, "internal: run P2P oracle generator under -tags p2p_oracle_overlay and print JSON marker")
	flag.Parse()

	if *p2pHelper {
		if p2pHelperRunner == nil {
			fmt.Fprintf(os.Stderr, "-p2p-helper requires -tags p2p_oracle_overlay\n")
			os.Exit(1)
		}
		res := p2pHelperRunner()
		b, err := json.Marshal(res)
		if err != nil {
			fmt.Fprintf(os.Stderr, "marshal p2p result: %v\n", err)
			os.Exit(1)
		}
		fmt.Printf("%s%s\n", p2pResultMarker, string(b))
		return
	}

	if *faultScenario != "" {
		res := runSingleBendFaultScenario(*faultScenario)
		b, err := json.Marshal(res)
		if err != nil {
			fmt.Fprintf(os.Stderr, "marshal fault result: %v\n", err)
			os.Exit(1)
		}
		fmt.Printf("%s%s\n", faultResultMarker, string(b))
		return
	}

	if *verifyFaults {
		traces := generateBendPlasmaRewardsTraces()
		all := append(append([]BendTraceScenario{}, traces.PlasmaScenarios...), traces.RewardsScenarios...)
		fmt.Printf("go-oracle: verified %d Bend scenarios (%d with real go run -overlay faults):\n", len(all), len(bendFaultSpecs))
		for _, sc := range all {
			if sc.FaultHook == "" {
				fmt.Printf("  [clean] %s/%s: matched=%v\n    line:  %s\n", sc.Rule, sc.Name, sc.Matched, sc.NodeLine)
				continue
			}
			fmt.Printf("  [fault] %s (%s/%s) via %s\n    fault: %s\n    model: %s\n",
				sc.FaultHook, sc.Rule, sc.Name, sc.FaultOverlayTarget, sc.FaultedNodeLine, sc.ModelLine)
			if len(sc.FaultedDirectChecks) > 0 {
				fmt.Printf("    check: %v\n", sc.FaultedDirectChecks)
			}
		}
		return
	}

	absOut, err := filepath.Abs(*outDir)
	if err != nil {
		fmt.Fprintf(os.Stderr, "resolve output dir: %v\n", err)
		os.Exit(1)
	}

	generators := []struct {
		filename string
		run      func() interface{}
	}{
		{"crypto_types.json", func() interface{} { return generateCryptoTypes() }},
		{"patch_db.json", func() interface{} { return generatePatchDB() }},
		{"wallet.json", func() interface{} { return generateWallet() }},
		{"nom.json", func() interface{} { return generateNom() }},
		{"rlp.json", func() interface{} { return generateRLP() }},
		{"p2p.json", func() interface{} { return generateP2P() }},
		{"consensus.json", func() interface{} { return generateConsensus() }},
		{"chain.json", func() interface{} { return generateChain() }},
		{"abi.json", func() interface{} { return generateABI() }},
		{"pow_dp.json", func() interface{} { return generatePowDP() }},
		{"genesis.json", func() interface{} { return generateGenesis() }},
		{"vm_scenarios.json", func() interface{} { return generateVMScenarios() }},
		{"bend_plasma_rewards_traces.json", func() interface{} { return generateBendPlasmaRewardsTraces() }},
	}

	fmt.Printf("go-oracle: generating golden vectors for %s@%s into %s\n", upstreamRepo, upstreamCommit[:12], absOut)
	for _, g := range generators {
		start := time.Now()
		payload := g.run()
		n, err := writeVectorJSON(absOut, g.filename, payload)
		if err != nil {
			fmt.Fprintf(os.Stderr, "ERROR generating %s: %v\n", g.filename, err)
			os.Exit(1)
		}
		fmt.Printf("  [ok] %-20s %8d bytes  (%s)\n", g.filename, n, time.Since(start).Round(time.Millisecond))
	}
}
