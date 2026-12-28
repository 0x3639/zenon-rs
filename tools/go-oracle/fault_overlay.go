package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
)

type overlayReplacement struct {
	Old string
	New string
}

type faultOverlaySpec struct {
	FaultName    string
	ScenarioName string
	RelPath      string // inside go-zenon-v1
	Description  string
	Edits        []overlayReplacement
}

type faultRunResult struct {
	Fault        string   `json:"fault"`
	Rule         string   `json:"rule"`
	Scenario     string   `json:"scenario"`
	NodeLine     string   `json:"node_line"`
	DirectChecks []string `json:"direct_checks"`
}

const faultResultMarker = "GO_ORACLE_FAULT_RESULT:"

var bendFaultSpecs = []faultOverlaySpec{
	{
		FaultName:    "plasma-zero-accepted",
		ScenarioName: "zero-plasma",
		RelPath:      "internal/vm/supervisor/vm.go",
		Description:  "Bypass the TotalPlasma < BasePlasma check in VM.EnoughPlasma",
		Edits: []overlayReplacement{{
			Old: "if totalPlasma < basePlasma {",
			New: "if false && totalPlasma < basePlasma {",
		}},
	},
	{
		FaultName:    "plasma-cancel-keeps-fused",
		ScenarioName: "cancel-refuse-no-amplification",
		RelPath:      "internal/vm/contracts/plasma/methods.go",
		Description:  "Skip debiting the beneficiary's fused amount in CancelFuseMethod.ReceiveBlock",
		Edits: []overlayReplacement{{
			Old: "\tif err := SaveFusedAmount(ctx, info.Beneficiary, nextFused); err != nil {",
			New: "\t_ = nextFused\n\tif err := error(nil); err != nil {",
		}},
	},
	{
		FaultName:    "plasma-post-spork-no-pow-cap",
		ScenarioName: "post-spork-pow-cap",
		RelPath:      "internal/vm/verifier/account_block.go",
		Description:  "Drop the strictPoW and post-DynamicPlasmaSpork difficulty cap in account-block verification",
		Edits: []overlayReplacement{
			{
				Old: "if v.strictPoW && block.Difficulty > v.params.Config().PostDPMaxDifficultyForAccountBlock {",
				New: "if false {",
			},
			{
				Old: "\tif v.strictPoW {\n\t\treturn vmerr.ErrABPoWInvalid\n\t}\n\tdpAtMA, err :=",
				New: "\tdpAtMA, err :=",
			},
			{
				Old: "\tif dpAtMA {\n\t\treturn vmerr.ErrABPoWInvalid\n",
				New: "\tif false && dpAtMA {\n\t\treturn vmerr.ErrABPoWInvalid\n",
			},
		},
	},
	{
		FaultName:    "plasma-dp-price-skipped",
		ScenarioName: "dp-multiplier",
		RelPath:      "internal/vm/verifier/momentum.go",
		Description:  "Skip the pow.ValidPrice check on the content of a momentum",
		Edits: []overlayReplacement{{
			Old: "if !pow.ValidPrice(blk.FusedPlasma, blk.Difficulty, canonicalBase, pF, pW, true) {",
			New: "if false {",
		}},
	},
	{
		FaultName:    "rewards-double-claim",
		ScenarioName: "double-claim",
		RelPath:      "internal/vm/abi_common/methods.go",
		Description:  "Skip DeleteRewardDeposit in CollectRewardMethod.ReceiveBlock",
		Edits: []overlayReplacement{{
			Old: "\tif err := DeleteRewardDeposit(ctx, sendBlock.Address); err != nil {",
			New: "\tif err := error(nil); err != nil {",
		}},
	},
	{
		FaultName:    "rewards-revoked-earns",
		ScenarioName: "revoked-gets-zero",
		RelPath:      "internal/vm/contracts/sentinel/storage.go",
		Description:  "Ignore RevokeTimestamp in IsEligibleForEpoch so revoked sentinels keep earning",
		Edits: []overlayReplacement{{
			Old: "if info.RevokeTimestamp != 0 && info.RevokeTimestamp < t {",
			New: "if false {",
		}},
	},
	{
		FaultName:    "rewards-undelegate-keeps-del",
		ScenarioName: "delegation-conservation",
		RelPath:      "internal/vm/contracts/pillar/methods.go",
		Description:  "Skip DeleteDelegationInfo in UndelegateMethod.ReceiveBlock",
		Edits: []overlayReplacement{{
			Old: "\tif err := DeleteDelegationInfo(ctx, sendBlock.Address); err != nil {",
			New: "\tif err := error(nil); err != nil {",
		}},
	},
	{
		FaultName:    "rewards-epoch-resettled",
		ScenarioName: "epoch-ratchet",
		RelPath:      "internal/vm/abi_common/methods.go",
		Description:  "Bypass ErrEpochUpdateTooRecent in CheckAndPerformUpdateEpochRecord",
		Edits: []overlayReplacement{{
			Old: "if !ticker.IsEpochDue(nextEpoch, grace, frontier.TimestampUnix) {",
			New: "if false && !ticker.IsEpochDue(nextEpoch, grace, frontier.TimestampUnix) {",
		}},
	},
}

func findFaultSpec(faultName string) (faultOverlaySpec, bool) {
	for _, s := range bendFaultSpecs {
		if s.FaultName == faultName {
			return s, true
		}
	}
	return faultOverlaySpec{}, false
}

// runSingleBendFaultScenario executes the trace of one fault in-process. The binary doing so
// is this generator, built from faulted v1 sources (see executeFaultOverlay).
func runSingleBendFaultScenario(faultName string) faultRunResult {
	for _, sc := range append(plasmaTraces, rewardsTraces...) {
		if sc.fault == faultName {
			trace := runBendScenario(sc)
			return faultRunResult{
				Fault:        faultName,
				Rule:         trace.Rule,
				Scenario:     trace.Name,
				NodeLine:     trace.NodeLine,
				DirectChecks: append([]string{}, trace.DirectChecks...),
			}
		}
	}
	panic("unknown -fault-scenario: " + faultName)
}

func resolveGoBin() string {
	if env := os.Getenv("GO_BIN"); env != "" {
		return env
	}
	if p, err := exec.LookPath("go"); err == nil {
		return p
	}
	if _, err := os.Stat("/opt/homebrew/bin/go"); err == nil {
		return "/opt/homebrew/bin/go"
	}
	panic("go binary not found (set GO_BIN or add go to PATH)")
}

// executeFaultOverlay builds this generator with one v1 source file replaced by a faulted copy
// and runs the trace of that fault. The working directory is the exported go-zenon-v1 module
// (see run.sh), whose files stay as they are.
func executeFaultOverlay(spec faultOverlaySpec) faultRunResult {
	origPath := must(filepath.Abs(filepath.FromSlash(spec.RelPath)))
	patched := string(must(os.ReadFile(origPath)))
	for i, ed := range spec.Edits {
		if count := strings.Count(patched, ed.Old); count != 1 {
			panic(fmt.Sprintf("fault %s edit %d in %s: expected 1 match, got %d", spec.FaultName, i, spec.RelPath, count))
		}
		patched = strings.Replace(patched, ed.Old, ed.New, 1)
	}

	tmpDir := must(os.MkdirTemp("", "go-oracle-overlay-"+spec.FaultName+"-*"))
	defer os.RemoveAll(tmpDir)
	patchedPath := filepath.Join(tmpDir, filepath.Base(origPath))
	mustNoErr(os.WriteFile(patchedPath, []byte(patched), 0o644))
	overlayPath := filepath.Join(tmpDir, "overlay.json")
	overlay := must(json.Marshal(map[string]any{"Replace": map[string]string{origPath: patchedPath}}))
	mustNoErr(os.WriteFile(overlayPath, overlay, 0o644))

	faulted := filepath.Join(tmpDir, "go-oracle")
	run := func(name string, args ...string) string {
		var stdout, stderr bytes.Buffer
		cmd := exec.Command(name, args...)
		cmd.Stdout, cmd.Stderr = &stdout, &stderr
		if err := cmd.Run(); err != nil {
			panic(fmt.Sprintf("fault %s: %s failed: %v\nstdout:\n%s\nstderr:\n%s", spec.FaultName, name, err, &stdout, &stderr))
		}
		return stdout.String()
	}
	run(resolveGoBin(), "build", "-p", "2", "-overlay", overlayPath, "-o", faulted, "./tools/go-oracle")
	out := run(faulted, "-fault-scenario", spec.FaultName)

	for _, line := range strings.Split(out, "\n") {
		if payload, ok := strings.CutPrefix(strings.TrimSpace(line), faultResultMarker); ok {
			var res faultRunResult
			mustNoErr(json.Unmarshal([]byte(payload), &res))
			return res
		}
	}
	panic(fmt.Sprintf("fault %s: missing %s marker in stdout:\n%s", spec.FaultName, faultResultMarker, out))
}

// populateFaultOverlayResults runs the fault of every scenario that names one, a few builds at
// a time.
func populateFaultOverlayResults(scenarios []BendTraceScenario) {
	var wg sync.WaitGroup
	slots := make(chan struct{}, 4)
	for i := range scenarios {
		sc := &scenarios[i]
		if sc.FaultHook == "" {
			continue
		}
		spec, ok := findFaultSpec(sc.FaultHook)
		if !ok {
			panic("no overlay spec registered for fault hook " + sc.FaultHook)
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			slots <- struct{}{}
			defer func() { <-slots }()
			res := executeFaultOverlay(spec)
			if res.Scenario != sc.Name {
				panic(fmt.Sprintf("fault %s ran scenario %q, want %q", spec.FaultName, res.Scenario, sc.Name))
			}
			if res.NodeLine == sc.ModelLine {
				panic(fmt.Sprintf("fault %s (%s/%s) was NOT caught! faulted_node_line == model_line:\n  %s",
					spec.FaultName, sc.Rule, sc.Name, res.NodeLine))
			}
			sc.FaultedNodeLine = res.NodeLine
			if len(res.DirectChecks) > 0 {
				sc.FaultedDirectChecks = res.DirectChecks
			}
			sc.FaultOverlayTarget = spec.RelPath + ": " + spec.Description
		}()
	}
	wg.Wait()
}
