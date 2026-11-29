package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

type overlayReplacement struct {
	Old string
	New string
}

type faultOverlaySpec struct {
	FaultName    string
	Rule         string
	ScenarioName string
	RelPath      string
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
		Rule:         "plasma",
		ScenarioName: "zero-plasma",
		RelPath:      "vm/vm.go",
		Description:  "Bypass block.TotalPlasma < block.BasePlasma check in vm.enoughPlasma",
		Edits: []overlayReplacement{
			{
				Old: "\tif block.TotalPlasma < block.BasePlasma {\n\t\treturn constants.ErrNotEnoughTotalPlasma\n\t}",
				New: "\tif false && block.TotalPlasma < block.BasePlasma {\n\t\treturn constants.ErrNotEnoughTotalPlasma\n\t}",
			},
		},
	},
	{
		FaultName:    "plasma-cancel-keeps-fused",
		Rule:         "plasma",
		ScenarioName: "cancel-refuse-no-amplification",
		RelPath:      "vm/embedded/implementation/plasma.go",
		Description:  "Skip debiting/saving beneficiary FusedAmount in CancelFuseMethod.ReceiveBlock",
		Edits: []overlayReplacement{
			{
				Old: "\tfused.Amount.Sub(fused.Amount, fusionInfo.Amount)\n\n\tplasmaLog.Debug(\"canceled fusion entry\", \"fusionInfo\", fusionInfo, \"beneficiary-remaining\", fused)\n\n\tif fused.Amount.Sign() == 0 {\n\t\tcommon.DealWithErr(fused.Delete(context.Storage()))\n\t} else {\n\t\tcommon.DealWithErr(fused.Save(context.Storage()))\n\t}",
				New: "\tplasmaLog.Debug(\"canceled fusion entry (fault: kept fused)\", \"fusionInfo\", fusionInfo, \"beneficiary-remaining\", fused)",
			},
		},
	},
	{
		FaultName:    "plasma-post-spork-no-pow-cap",
		Rule:         "plasma",
		ScenarioName: "post-spork-pow-cap",
		RelPath:      "verifier/account_block.go",
		Description:  "Drop strictPoW and post-DynamicPlasmaSpork MaxDifficultyForAccountBlock cap in verifier/account_block.go",
		Edits: []overlayReplacement{
			{
				Old: "\t\tif abv.strictPoW && abv.block.Difficulty > dp.MaxDifficultyForAccountBlock {\n\t\t\treturn ErrABPoWInvalid\n\t\t}",
				New: "\t\tif false && abv.strictPoW && abv.block.Difficulty > dp.MaxDifficultyForAccountBlock {\n\t\t\treturn ErrABPoWInvalid\n\t\t}",
			},
			{
				Old: "\tif abv.strictPoW {\n\t\treturn ErrABPoWInvalid\n\t}\n\tactive, err := abv.isDynamicPlasmaActiveAtMA()\n\tif err != nil {\n\t\treturn err\n\t}\n\tif active {\n\t\treturn ErrABPoWInvalid\n\t}",
				New: "\tif false && abv.strictPoW {\n\t\treturn ErrABPoWInvalid\n\t}\n\tactive, err := abv.isDynamicPlasmaActiveAtMA()\n\tif err != nil {\n\t\treturn err\n\t}\n\tif false && active {\n\t\treturn ErrABPoWInvalid\n\t}",
			},
		},
	},
	{
		FaultName:    "plasma-dp-price-skipped",
		Rule:         "plasma",
		ScenarioName: "dp-multiplier",
		RelPath:      "verifier/momentum.go",
		Description:  "Skip plasma.ValidPrice(&priced) check in verifier/momentum.go",
		Edits: []overlayReplacement{
			{
				Old: "\t\t\t\tif !plasma.ValidPrice(&priced) {\n\t\t\t\t\treturn ErrMBlockPriceTooSmall\n\t\t\t\t}",
				New: "\t\t\t\tif false && !plasma.ValidPrice(&priced) {\n\t\t\t\t\treturn ErrMBlockPriceTooSmall\n\t\t\t\t}",
			},
		},
	},
	{
		FaultName:    "rewards-double-claim",
		Rule:         "rewards",
		ScenarioName: "double-claim",
		RelPath:      "vm/embedded/implementation/common.go",
		Description:  "Skip deposit.Delete(context.Storage()) in CollectRewardMethod.ReceiveBlock",
		Edits: []overlayReplacement{
			{
				Old: "\tcommon.DealWithErr(deposit.Delete(context.Storage()))",
				New: "\t_ = deposit",
			},
		},
	},
	{
		FaultName:    "rewards-revoked-earns",
		Rule:         "rewards",
		ScenarioName: "revoked-gets-zero",
		RelPath:      "vm/embedded/implementation/sentinel.go",
		Description:  "Ignore info.RevokeTimestamp in getWeightedSentinel so revoked sentinels keep earning",
		Edits: []overlayReplacement{
			{
				Old: "\tif info.RevokeTimestamp != 0 {\n\t\tendTime = common.MinInt64(endTime, info.RevokeTimestamp)\n\t}",
				New: "\tif false && info.RevokeTimestamp != 0 {\n\t\tendTime = common.MinInt64(endTime, info.RevokeTimestamp)\n\t}",
			},
		},
	},
	{
		FaultName:    "rewards-undelegate-keeps-del",
		Rule:         "rewards",
		ScenarioName: "delegation-conservation",
		RelPath:      "vm/embedded/implementation/pillars.go",
		Description:  "Skip delegation.Delete(context.Storage()) in UndelegateMethod.ReceiveBlock",
		Edits: []overlayReplacement{
			{
				Old: "\t\tcommon.DealWithErr(delegation.Delete(context.Storage()))",
				New: "\t\t_ = delegation",
			},
		},
	},
	{
		FaultName:    "rewards-epoch-resettled",
		Rule:         "rewards",
		ScenarioName: "epoch-ratchet",
		RelPath:      "vm/embedded/implementation/common.go",
		Description:  "Bypass ErrEpochUpdateTooRecent in CanPerformEpochUpdate",
		Edits: []overlayReplacement{
			{
				Old: "\tif frontierMomentum.Timestamp.Unix() < currentEpochEndTime.Unix()+constants.RewardTimeLimit {\n\t\treturn constants.ErrEpochUpdateTooRecent\n\t}",
				New: "\tif false && frontierMomentum.Timestamp.Unix() < currentEpochEndTime.Unix()+constants.RewardTimeLimit {\n\t\treturn constants.ErrEpochUpdateTooRecent\n\t}",
			},
		},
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

// runSingleBendFaultScenario executes one named scenario in-process (invoked by
// a child `go run -overlay <overlay.json> . -fault-scenario <name>` process).
func runSingleBendFaultScenario(faultName string) faultRunResult {
	var sc BendTraceScenario
	switch faultName {
	case "plasma-zero-accepted":
		sc = runPlasmaZeroPlasma()
	case "plasma-cancel-keeps-fused":
		sc = runPlasmaCancelNoAmplification()
	case "plasma-post-spork-no-pow-cap":
		sc = runPlasmaPostSporkPowCap()
	case "plasma-dp-price-skipped":
		sc = runPlasmaDpMultiplier()
	case "rewards-double-claim":
		sc = runRewardsDoubleClaim()
	case "rewards-revoked-earns":
		sc = runRewardsRevokedGetsZero()
	case "rewards-undelegate-keeps-del":
		sc = runRewardsDelegationConservation()
	case "rewards-epoch-resettled":
		sc = runRewardsEpochRatchet()
	default:
		panic("unknown -fault-scenario: " + faultName)
	}
	checks := sc.DirectChecks
	if checks == nil {
		checks = []string{}
	}
	return faultRunResult{
		Fault:        faultName,
		Rule:         sc.Rule,
		Scenario:     sc.Name,
		NodeLine:     sc.NodeLine,
		DirectChecks: checks,
	}
}

func resolveGoZenonDir() string {
	dir := os.Getenv("GO_ZENON_DIR")
	if dir == "" {
		panic("GO_ZENON_DIR env var must be set (invoke via tools/go-oracle/run.sh)")
	}
	abs, err := filepath.Abs(dir)
	if err != nil {
		panic(fmt.Sprintf("resolve GO_ZENON_DIR: %v", err))
	}
	if _, err := os.Stat(filepath.Join(abs, "go.mod")); err != nil {
		panic(fmt.Sprintf("GO_ZENON_DIR (%s) missing go.mod: %v", abs, err))
	}
	return abs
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

// executeFaultOverlay patches a single temporary copy of spec.RelPath from the
// read-only GO_ZENON_DIR snapshot and invokes `go run -overlay` to observe the
// real go-zenon/dev faulted trace without ever modifying the snapshot.
func executeFaultOverlay(spec faultOverlaySpec) faultRunResult {
	goZenonDir := resolveGoZenonDir()
	goBin := resolveGoBin()

	origPath := filepath.Join(goZenonDir, filepath.FromSlash(spec.RelPath))
	origBytes, err := os.ReadFile(origPath)
	if err != nil {
		panic(fmt.Sprintf("fault %s: read %s: %v", spec.FaultName, origPath, err))
	}
	patched := string(origBytes)
	for i, ed := range spec.Edits {
		count := strings.Count(patched, ed.Old)
		if count != 1 {
			panic(fmt.Sprintf("fault %s edit %d in %s: expected 1 match, got %d",
				spec.FaultName, i, spec.RelPath, count))
		}
		patched = strings.Replace(patched, ed.Old, ed.New, 1)
	}

	tmpDir, err := os.MkdirTemp("", "go-oracle-overlay-"+spec.FaultName+"-*")
	if err != nil {
		panic(fmt.Sprintf("fault %s: mkdirtemp: %v", spec.FaultName, err))
	}
	defer os.RemoveAll(tmpDir)

	patchedPath := filepath.Join(tmpDir, filepath.Base(origPath))
	if err := os.WriteFile(patchedPath, []byte(patched), 0o644); err != nil {
		panic(fmt.Sprintf("fault %s: write patched file: %v", spec.FaultName, err))
	}

	overlayDoc := map[string]interface{}{
		"Replace": map[string]string{
			origPath: patchedPath,
		},
	}
	overlayBytes, err := json.MarshalIndent(overlayDoc, "", "  ")
	if err != nil {
		panic(err)
	}
	overlayPath := filepath.Join(tmpDir, "overlay.json")
	if err := os.WriteFile(overlayPath, overlayBytes, 0o644); err != nil {
		panic(err)
	}

	cmd := exec.Command(goBin, "run", "-overlay", overlayPath, ".", "-fault-scenario", spec.FaultName)
	cmd.Env = os.Environ()
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		panic(fmt.Sprintf("fault %s: go run -overlay failed: %v\nstdout:\n%s\nstderr:\n%s",
			spec.FaultName, err, stdout.String(), stderr.String()))
	}

	for _, line := range strings.Split(stdout.String(), "\n") {
		line = strings.TrimSpace(line)
		if strings.HasPrefix(line, faultResultMarker) {
			payload := strings.TrimPrefix(line, faultResultMarker)
			var res faultRunResult
			if err := json.Unmarshal([]byte(payload), &res); err != nil {
				panic(fmt.Sprintf("fault %s: decode result JSON: %v\nraw: %s", spec.FaultName, err, payload))
			}
			return res
		}
	}
	panic(fmt.Sprintf("fault %s: missing %s marker in stdout:\n%s\nstderr:\n%s",
		spec.FaultName, faultResultMarker, stdout.String(), stderr.String()))
}

func populateFaultOverlayResults(scenarios []BendTraceScenario) {
	for i := range scenarios {
		if scenarios[i].FaultHook == "" {
			continue
		}
		spec, ok := findFaultSpec(scenarios[i].FaultHook)
		if !ok {
			panic("no overlay spec registered for fault hook " + scenarios[i].FaultHook)
		}
		res := executeFaultOverlay(spec)
		if res.Scenario != scenarios[i].Name {
			panic(fmt.Sprintf("fault %s ran scenario %q, want %q", spec.FaultName, res.Scenario, scenarios[i].Name))
		}
		if res.NodeLine == scenarios[i].ModelLine {
			panic(fmt.Sprintf("fault %s (%s/%s) was NOT caught! faulted_node_line == model_line:\n  %s",
				spec.FaultName, scenarios[i].Rule, scenarios[i].Name, res.NodeLine))
		}
		scenarios[i].FaultedNodeLine = res.NodeLine
		if len(res.DirectChecks) > 0 {
			scenarios[i].FaultedDirectChecks = res.DirectChecks
		}
		scenarios[i].FaultOverlayTarget = spec.RelPath + ": " + spec.Description
	}
}
