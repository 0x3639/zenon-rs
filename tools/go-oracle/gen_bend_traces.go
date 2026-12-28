package main

import (
	"bytes"
	"encoding/binary"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/pillar"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/sentinel"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/stake"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
	"github.com/0x3639/go-zenon-v1/internal/vm/verifier"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

type BendPlasmaRewardsTraces struct {
	Meta             VectorMeta          `json:"meta"`
	BendVersionNote  string              `json:"bend_version_note"`
	PlasmaScenarios  []BendTraceScenario `json:"plasma_scenarios"`
	RewardsScenarios []BendTraceScenario `json:"rewards_scenarios"`
}

type BendTraceScenario struct {
	Rule                string                 `json:"rule"`
	Name                string                 `json:"name"`
	FaultHook           string                 `json:"fault_hook"`
	Description         string                 `json:"description"`
	Scaling             map[string]interface{} `json:"scaling"`
	BendState           string                 `json:"bend_initial_state"`
	BendActions         []string               `json:"bend_actions"`
	NodeLine            string                 `json:"node_line"`
	ModelLine           string                 `json:"model_line"`
	Matched             bool                   `json:"matched"`
	DirectChecks        []string               `json:"direct_checks"`
	FaultedNodeLine     string                 `json:"faulted_node_line,omitempty"`
	FaultedDirectChecks []string               `json:"faulted_direct_checks,omitempty"`
	FaultOverlayTarget  string                 `json:"fault_overlay_target,omitempty"`
}

// bendNat formats a non-negative integer <= 2^48-1 as a Bend Nat expression.
// Bend literals are bounded by 2^32-1 (4294967295n); larger values use Nat.mul/Nat.add.
func bendNat(v uint64) string {
	const limit = 1 << 32
	if v < limit {
		return strconv.FormatUint(v, 10) + "n"
	}
	const chunk = 1_000_000_000
	hi := v / chunk
	lo := v % chunk
	if hi >= limit {
		return fmt.Sprintf("Nat.add(Nat.mul(%s, %dn), %dn)", bendNat(hi), chunk, lo)
	}
	if lo == 0 {
		return fmt.Sprintf("Nat.mul(%dn, %dn)", hi, chunk)
	}
	return fmt.Sprintf("Nat.add(Nat.mul(%dn, %dn), %dn)", hi, chunk, lo)
}

func bendNatList(vs []uint64) string {
	parts := make([]string, len(vs))
	for i, v := range vs {
		parts[i] = bendNat(v)
	}
	return "[" + strings.Join(parts, ", ") + "]"
}

func bendBool(b bool) string {
	if b {
		return "True{}"
	}
	return "False{}"
}

func findBendBinary() string {
	if env := os.Getenv("BEND_BIN"); env != "" {
		return env
	}
	home, _ := os.UserHomeDir()
	cand := filepath.Join(home, ".bend", "bin", "bend")
	if _, err := os.Stat(cand); err == nil {
		return cand
	}
	if p, err := exec.LookPath("bend"); err == nil {
		return p
	}
	panic("bend binary not found (set BEND_BIN or install at ~/.bend/bin/bend)")
}

// bendDir is this repository's test/bend, set by -bend-dir. go-zenon-v1 ships models of its
// own; the traces check v1 against the models zenon-rs is verified with.
var bendDir string

func runBendProgram(tag, program string, wantLines int) []string {
	bendBin := findBendBinary()
	scratchDir := must(os.MkdirTemp("", "go-oracle-bend-*"))
	defer os.RemoveAll(scratchDir)
	models := must(filepath.Glob(filepath.Join(bendDir, "*", "*.bend")))
	if len(models) == 0 {
		panic(fmt.Sprintf("no Bend models in -bend-dir %q", bendDir))
	}
	for _, model := range models {
		target := filepath.Join(scratchDir, must(filepath.Rel(bendDir, model)))
		mustNoErr(os.MkdirAll(filepath.Dir(target), 0o755))
		mustNoErr(os.WriteFile(target, must(os.ReadFile(model)), 0o644))
	}
	mustNoErr(os.Mkdir(filepath.Join(scratchDir, "driver"), 0o755))
	progPath := filepath.Join(scratchDir, "driver", "driver.bend")
	mustNoErr(os.WriteFile(progPath, []byte(program), 0o644))

	cmd := exec.Command(bendBin, progPath)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		panic(fmt.Sprintf("bend %s failed: %v\nstdout:\n%s\nstderr:\n%s\nprogram:\n%s",
			tag, err, stdout.String(), stderr.String(), program))
	}

	rawLines := strings.Split(strings.TrimRight(stdout.String(), "\r\n"), "\n")
	lines := make([]string, 0, len(rawLines))
	for _, l := range rawLines {
		l = strings.TrimRight(l, "\r")
		if l != "" {
			lines = append(lines, l)
		}
	}
	if len(lines) != wantLines {
		panic(fmt.Sprintf("bend %s produced %d lines, want %d:\n%s", tag, len(lines), wantLines, stdout.String()))
	}
	return lines
}

// =====================================================================
// Suite 1: Plasma Differential Scenarios (plasma/trace.bend vs go-zenon-v1)
// =====================================================================
// Exact lossless scaling fitting Bend's 48-bit immediate Nat limit (2^48 - 1):
//   - 1 model plasma unit = 1050 real plasma (= 0.5 QSR fusion plasma)
//   - 1 QSR (10^8 base units -> 2100 real plasma) = 2 model units (fuse_unit = 2)
//   - 0.5 QSR (5*10^7 base units) = 1 model unit (exact non-multiple of fuse_unit = 2)
//   - AccountBlockBasePlasma (21000) = 20 model units (fuse_min = 20 = 10 QSR)
//   - 1 model difficulty unit = 1,575,000 real difficulty (= 1500 * 1050, so pow_rate = 1)
//   - PostDPMaxPoWPlasmaForAccountBlock = 200,000,000 (2e8 * 1000 * 1000 = 2e14 < 2^48 - 1)
//   - pow_space = floor(2^64 / 1,575,000) = 11,712,218,459,498
//   - half_space = floor(2^63 / 1,575,000) = 5,856,109,229,749
const (
	plasmaModelScale uint64 = 1050
	diffModelScale   uint64 = 1500 * plasmaModelScale // 1,575,000 (PoWDifficultyPerPlasma = 1500)
	plasmaPowSpace   uint64 = 11_712_218_459_498      // floor(2^64 / 1,575,000)
	plasmaHalfSpace  uint64 = 5_856_109_229_749       // floor(2^63 / 1,575,000)
)

// halfQsr is one model unit: 0.5 QSR buys 1050 plasma.
const halfQsr = Zexp / 2

func asUint64(v common.Uint256) uint64 {
	out, ok := v.Uint64()
	if !ok {
		panic(fmt.Sprintf("%s exceeds 64 bits", v))
	}
	return out
}

func qsrToModel(qsr common.Uint256) uint64 {
	units, rest, err := qsr.DivMod(common.FromUint64(halfQsr))
	mustNoErr(err)
	if !rest.IsZero() {
		panic(fmt.Sprintf("QSR amount %s not representable in 0.5-QSR plasma units", qsr))
	}
	return asUint64(units)
}

func modelToQsr(m uint64) common.Uint256 { return common.FromUint64(m * halfQsr) }

type plasmaParamsSpec struct {
	maxFusedAcc  uint64
	fuseExpiry   uint64
	maxBaseInMom uint64
	fusedTarget  uint64
	powTarget    uint64
	maxPct       uint64
	priceDenom   uint64
	sporkAdmin   uint64
	sporkDelay   uint64
}

// plasmaParams returns the default model parameters under the caps of before or after
// DynamicPlasmaSpork.
func (h *plasmaHarness) plasmaParams() plasmaParamsSpec {
	cfg := h.z.params.Config()
	return plasmaParamsSpec{
		maxFusedAcc:  cfg.PreDPMaxFusionPlasmaForAccount / plasmaModelScale, // 10_000
		fuseExpiry:   cfg.FuseExpirationMomentums,
		maxBaseInMom: cfg.DefaultMaxBasePlasmaInMomentum / plasmaModelScale,
		fusedTarget:  cfg.DefaultFusedPlasmaTarget / plasmaModelScale,
		powTarget:    cfg.DefaultPowPlasmaTarget / plasmaModelScale,
		maxPct:       uint64(cfg.DefaultMaxPriceChangePercent),
		priceDenom:   uint64(cfg.DefaultPriceChangeDenominator),
		sporkAdmin:   0,
		sporkDelay:   cfg.SporkEnforcementDelay,
	}
}

func (p plasmaParamsSpec) bend(cfg common.ProtocolParamsConfig) string {
	return fmt.Sprintf("P.Params{%s, %s, %s, 1n, 90n, 10000n, %s, %s, 20n, 2n, %s, %s, %s, %s, %s, %s, %s, %s}",
		bendNat(plasmaPowSpace),
		bendNat(plasmaHalfSpace),
		bendNat(cfg.PostDPMaxDifficultyForAccountBlock/diffModelScale),  // 200_000_000
		bendNat(cfg.PostDPMaxPoWPlasmaForAccountBlock/plasmaModelScale), // 200_000_000
		bendNat(p.maxFusedAcc),
		bendNat(p.fuseExpiry),
		bendNat(p.maxBaseInMom),
		bendNat(p.fusedTarget),
		bendNat(p.powTarget),
		bendNat(p.maxPct),
		bendNat(p.priceDenom),
		bendNat(p.sporkAdmin),
		bendNat(p.sporkDelay),
	)
}

type plasmaHarness struct {
	z        *mockChain
	accounts []*wallet.KeyPair // [0=Spork, 1=User6, 2=User7]
	fusions  []types.Hash
	marks    strings.Builder
	actions  []string
	checks   []string
	sporkId  types.Hash
}

func newPlasmaHarness(z *mockChain) *plasmaHarness {
	return &plasmaHarness{z: z, accounts: []*wallet.KeyPair{Spork, User6, User7}}
}

func (h *plasmaHarness) sporkEnforced() bool {
	return h.z.isSporkActive(h.z.params.Config().DynamicPlasmaSporkID)
}

func (h *plasmaHarness) qsrBalancesModel() []uint64 {
	out := make([]uint64, len(h.accounts))
	for i, kp := range h.accounts {
		out[i] = qsrToModel(h.z.balance(kp.Address, types.QsrTokenStandard))
	}
	return out
}

func (h *plasmaHarness) fusedModel() []uint64 {
	out := make([]uint64, len(h.accounts))
	for i, kp := range h.accounts {
		out[i] = qsrToModel(must(h.z.chainCache.GetBeneficiaryFusedQsr(kp.Address, h.z.frontier().Height)))
	}
	return out
}

func (h *plasmaHarness) usedModel() []uint64 {
	out := make([]uint64, len(h.accounts))
	for i, kp := range h.accounts {
		committed := must(h.z.chainCache.GetChainPlasma(kp.Address, h.z.frontier().Height))
		withUnconfirmed := withFrontierAccount(h.z, kp.Address, func(as *chain.AccountStore) common.Uint256 {
			return must(as.ChainPlasma())
		})
		used := asUint64(withUnconfirmed) - asUint64(committed)
		if used%plasmaModelScale != 0 {
			panic(fmt.Sprintf("used plasma %d of %s is not a multiple of %d", used, kp.Address, plasmaModelScale))
		}
		out[i] = used / plasmaModelScale
	}
	return out
}

// activeFusionsCount counts the fusions of this trace that are not cancelled.
func (h *plasmaHarness) activeFusionsCount() uint64 {
	var count uint64
	for _, kp := range h.accounts {
		var entries struct {
			List []struct {
				ID types.Hash `json:"id"`
			} `json:"list"`
		}
		h.z.rpc(&entries, "embedded.plasma.getEntriesByAddress", kp.Address.String(), 0, 50)
		for _, entry := range entries.List {
			for _, id := range h.fusions {
				if entry.ID == id {
					count++
				}
			}
		}
	}
	return count
}

func (h *plasmaHarness) pendingCount() uint64 {
	var count uint64
	for _, kp := range h.accounts {
		count += uint64(len(h.z.accounts.GetUncommittedAccountBlocksByAddress(kp.Address)))
	}
	return count
}

func (h *plasmaHarness) mark(accepted bool, actions ...string) bool {
	if accepted {
		h.marks.WriteByte('A')
	} else {
		h.marks.WriteByte('R')
	}
	h.actions = append(h.actions, actions...)
	return accepted
}

func (h *plasmaHarness) nodeLine() string {
	var b strings.Builder
	b.WriteString(h.marks.String())
	for _, v := range h.qsrBalancesModel() {
		fmt.Fprintf(&b, " %d", v)
	}
	b.WriteString(" fused")
	for _, v := range h.fusedModel() {
		fmt.Fprintf(&b, " %d", v)
	}
	b.WriteString(" used")
	for _, v := range h.usedModel() {
		fmt.Fprintf(&b, " %d", v)
	}
	spBit := 0
	if h.sporkEnforced() {
		spBit = 1
	}
	frontier := h.z.frontier()
	fp, wp := pow.ActivePrices(frontier.Version, frontier.NextFusionPrice, frontier.NextWorkPrice)
	fmt.Fprintf(&b, " fusions %d pending %d h %d spork %d prices %d %d",
		h.activeFusionsCount(), h.pendingCount(), frontier.Height, spBit, fp, wp)
	return b.String()
}

func (h *plasmaHarness) tick() {
	h.z.insertMomentum()
	h.actions = append(h.actions, "P.Tick{}")
}

// buildSignedPlainSend constructs a fully signed plain UserSend block (base=21000)
// with explicit FusedPlasma, Difficulty, and deterministic Nonce.
func (h *plasmaHarness) buildSignedPlainSend(fromIdx, toIdx int, fusedReal, diffReal uint64) *nom.AccountBlock {
	kp := h.accounts[fromIdx]
	previous := withFrontierAccount(h.z, kp.Address, func(as *chain.AccountStore) types.HashHeight {
		return must(as.Identifier())
	})
	ab := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      h.z.params.ChainIdentifier(),
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         previous.Hash,
		Height:               previous.Height + 1,
		MomentumAcknowledged: h.z.frontier().Identifier(),
		Address:              kp.Address,
		ToAddress:            h.accounts[toIdx].Address,
		TokenStandard:        types.ZnnTokenStandard,
		Data:                 []byte{},
		FusedPlasma:          fusedReal,
		Difficulty:           diffReal,
	}
	h.sign(fromIdx, ab)
	return ab
}

func (h *plasmaHarness) sign(fromIdx int, ab *nom.AccountBlock) {
	kp := h.accounts[fromIdx]
	ab.Hash = ab.ComputeHash()
	ab.PublicKey = kp.Public
	ab.Signature = mustSign(kp, ab.Hash[:])
}

func powDigest64(ab *nom.AccountBlock) uint64 {
	digest := pow.GetPoWDigest(ab.Nonce, pow.GetDataHash(ab.Address, ab.PreviousHash))
	return binary.LittleEndian.Uint64(digest[:8])
}

func mineNonceMeeting(ab *nom.AccountBlock, valid func(*nom.AccountBlock) bool) uint64 {
	for i := uint64(0); i < 50_000_000; i++ {
		binary.LittleEndian.PutUint64(ab.Nonce.Data[:], i)
		if valid(ab) {
			return powDigest64(ab)
		}
	}
	panic(fmt.Sprintf("failed to mine deterministic PoW nonce for diff=%d", ab.Difficulty))
}

// call sends a contract call and lets the contract receive it. The send reports false when it
// is refused at admission.
func (z *mockChain) call(b *nom.AccountBlock) (send *nom.AccountBlock, sent, succeeded bool) {
	b.BlockType = nom.BlockTypeUserSend
	send, err := z.submit(b)
	if err != nil {
		return nil, false, false
	}
	z.insertMomentums(2)
	receive := z.blockWhichReceives(send.Hash)
	return send, true, receive != nil && len(receive.Data) == 8 && binary.BigEndian.Uint64(receive.Data) == 1
}

func (h *plasmaHarness) doFuse(fromIdx, benIdx int, amountModel uint64) bool {
	action := fmt.Sprintf("P.Fuse{%dn, %dn, %s}", fromIdx, benIdx, bendNat(amountModel))
	send, sent, ok := h.z.call(&nom.AccountBlock{
		Address:       h.accounts[fromIdx].Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        modelToQsr(amountModel),
		Data:          pack(plasma.ABI(), "Fuse", h.accounts[benIdx].Address),
	})
	if !sent {
		return h.mark(false, action)
	}
	if ok {
		h.fusions = append(h.fusions, send.Hash)
	}
	return h.mark(ok, "P.Tick{}", action, "P.Tick{}")
}

func (h *plasmaHarness) doCancelFuse(fromIdx, fusionId int, stepIdx int) bool {
	kp := h.accounts[fromIdx]
	fHash := types.Hash(crypto.SHA3256([]byte(fmt.Sprintf("nonexistent-fusion-%d", fusionId))))
	if fusionId < len(h.fusions) {
		fHash = h.fusions[fusionId]
	}
	action := fmt.Sprintf("P.CancelFuse{%dn, %dn}", fromIdx, fusionId)
	_, sent, ok := h.z.call(&nom.AccountBlock{
		Address:       kp.Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.ZnnTokenStandard,
		Data:          pack(plasma.ABI(), "CancelFuse", fHash),
	})
	if !sent {
		return h.mark(false, action)
	}
	if !ok {
		return h.mark(false, "P.Tick{}", action, "P.Tick{}")
	}
	// Receive the refunded QSR and confirm it, so used[from] returns to 0.
	if refunds := h.z.receiveAll(kp.Address); len(refunds) != 1 {
		panic(fmt.Sprintf("expected 1 QSR refund block for cancel, got %d", len(refunds)))
	}
	h.z.insertMomentum()
	// Direct check matching node_faults.py regex for cancel-refuse-no-amplification
	h.checks = append(h.checks, fmt.Sprintf("step %d: beneficiary fused plasma after cancel = %v", stepIdx, h.fusedModel()))
	return h.mark(true, "P.Tick{}", action, "P.Tick{}", "P.Tick{}")
}

// PoW scaling and honest digest mapping (Medium alignment note):
//   - On-chain, PoW digests are 64-bit unsigned little-endian prefixes of
//     SHA3-256(nonce || GetDataHash(block)) compared against
//     target = 2^64 - floor(2^64 / diff) (unsigned) or legacy signed-int64 target
//     when diff >= 2^63 (target_legacy(2^63) = 2).
//   - In Bend, 1 model difficulty unit = diffModelScale = 1,575,000 real difficulty
//     (= PoWDifficultyPerPlasma * plasmaModelScale = 1500 * 1050, so pow_rate = 1),
//     and the target space scales proportionally:
//     plasmaPowSpace  = floor(2^64 / 1,575,000) = 11,712,218,459,498
//     plasmaHalfSpace = floor(2^63 / 1,575,000) =  5,856,109,229,749
//     max_diff_dp     = PostDPMaxDifficultyForAccountBlock / 1,575,000 = 200,000,000
//   - Every scenario passes the REAL scaled digest `powDigest64(ab) / diffModelScale`
//     derived from the actual block nonce (ZERO synthetic plasmaPowSpace or constant
//     substitutions):
//   - "valid_unsigned": mines a real nonce passing pow.CheckPoWNonce(ab); for
//     diff >= 2, d64 >= 2^64 - 2^64/diffReal implies d64/diffModelScale >=
//     plasmaPowSpace - 1 >= Pow.target(plasmaPowSpace, diffModel).
//   - "valid_legacy": mines a real nonce passing pow.CheckPoWNonceLegacy(ab) for
//     diff = 2^63 (legacy target = 2; Bend Pow.target_legacy(pow_space, half_space,
//     half_space) = 2), asserting real d64/diffModelScale >= 2.
//   - "bad_nonce": selects the first small deterministic nonce whose real hash
//     fails BOTH pow.CheckPoWNonce(ab) AND Bend's Pow.target(plasmaPowSpace, diffModel).
func (h *plasmaHarness) preparePoWDigest(fromIdx int, ab *nom.AccountBlock, diffModel uint64, nonceMode string) uint64 {
	if ab.Difficulty == 0 {
		return 0
	}
	switch nonceMode {
	case "valid_unsigned":
		d64 := mineNonceMeeting(ab, pow.CheckPoWNonce)
		h.sign(fromIdx, ab)
		return d64 / diffModelScale
	case "valid_legacy":
		digestModel := mineNonceMeeting(ab, pow.CheckPoWNonceLegacy) / diffModelScale
		h.sign(fromIdx, ab)
		if digestModel < 2 {
			panic(fmt.Sprintf("mined legacy nonce unexpectedly produced scaled digest %d < 2", digestModel))
		}
		return digestModel
	case "bad_nonce":
		bendTarget := plasmaPowSpace - plasmaPowSpace/diffModel
		d64 := mineNonceMeeting(ab, func(b *nom.AccountBlock) bool {
			return !pow.CheckPoWNonce(b) && powDigest64(b)/diffModelScale < bendTarget
		})
		h.sign(fromIdx, ab)
		return d64 / diffModelScale
	default:
		panic("unknown nonceMode: " + nonceMode)
	}
}

// buildTraceSend builds the block of a Submit or Confirm action and its Bend arguments.
func (h *plasmaHarness) buildTraceSend(fromIdx, toIdx int, fusedModel, diffModel, diffReal uint64, nonceMode string) (*nom.AccountBlock, string) {
	if diffReal == 0 {
		diffReal = diffModel * diffModelScale
	}
	ab := h.buildSignedPlainSend(fromIdx, toIdx, fusedModel*plasmaModelScale, diffReal)
	digestModel := h.preparePoWDigest(fromIdx, ab, diffModel, nonceMode)
	return ab, fmt.Sprintf("{%dn, 20n, %s, %s, %s}", fromIdx, bendNat(fusedModel), bendNat(diffModel), bendNat(digestModel))
}

// doSubmit tests pool admission: the block arrives from outside under the strict PoW rules.
// diffReal overrides the difficulty when it is no multiple of the model unit.
func (h *plasmaHarness) doSubmit(fromIdx, toIdx int, fusedModel, diffModel uint64, diffReal uint64, nonceMode string) bool {
	ab, args := h.buildTraceSend(fromIdx, toIdx, fusedModel, diffModel, diffReal, nonceMode)
	return h.mark(h.z.admit(ab) == nil, "P.Submit"+args)
}

// doConfirm tests a block as part of a momentum:
//   - Pre-spork: the block is applied with the legacy PoW rules (strictPoW=false).
//   - Post-spork: a candidate momentum holding the block and extending the frontier is
//     verified as well, so the ValidPrice and MaxBasePlasmaInMomentum checks run. Nothing is
//     stored, matching Bend's stateless Step.confirm.
func (h *plasmaHarness) doConfirm(fromIdx, toIdx int, fusedModel, diffModel uint64, diffReal uint64, nonceMode string) bool {
	ab, args := h.buildTraceSend(fromIdx, toIdx, fusedModel, diffModel, diffReal, nonceMode)
	return h.mark(h.confirm(ab) == nil, "P.Confirm"+args)
}

func (h *plasmaHarness) confirm(ab *nom.AccountBlock) error {
	ms, release := h.z.momentums.GetFrontierMomentumStore()
	defer release()
	ctx := h.z.verifierContext(ms)
	tx, err := h.z.supervisor.ApplyBlock(ctx, ab, supervisor.ApplyOptions{External: true})
	if err != nil || !h.sporkEnforced() {
		return err
	}
	fm := must(ms.FrontierHeader())
	fusionPrice, workPrice := pow.ActivePrices(fm.Version, fm.NextFusionPrice, fm.NextWorkPrice)
	var vars pow.PlasmaVariables
	h.z.rpc(&vars, "embedded.plasma.getVariables")
	usedFusion, usedWork := pow.ComputeBasePlasma(false, tx.Block.FusedPlasma, tx.Block.Difficulty, tx.Block.BasePlasma,
		fusionPrice, workPrice, true)
	return verifier.VerifyMomentum(ctx, &nom.DetailedMomentum{
		Momentum: &nom.Momentum{
			Version:         h.z.params.Config().MomentumVersionV2,
			ChainIdentifier: h.z.params.ChainIdentifier(),
			Height:          fm.Height + 1,
			PreviousHash:    fm.Hash,
			TimestampUnix:   fm.TimestampUnix + 10,
			Content:         []types.AccountHeader{tx.Block.Header()},
			NextFusionPrice: pow.NextResourcePrice(fusionPrice, usedFusion, vars.FusedPlasmaTarget, vars),
			NextWorkPrice:   pow.NextResourcePrice(workPrice, usedWork, vars.PowPlasmaTarget, vars),
		},
		AccountBlocks: []*nom.AccountBlock{tx.Block},
	}, fm.TimestampUnix+10)
}

func (h *plasmaHarness) doActivateSpork(callerIdx int) bool {
	action := fmt.Sprintf("P.ActivateSpork{%dn}", callerIdx)
	_, sent, ok := h.z.call(&nom.AccountBlock{
		Address:       h.accounts[callerIdx].Address,
		ToAddress:     types.SporkContract,
		TokenStandard: types.ZnnTokenStandard,
		Data:          pack(spork.ABI(), "ActivateSpork", h.sporkId),
	})
	if !sent {
		return h.mark(false, action)
	}
	return h.mark(ok, "P.Tick{}", action, "P.Tick{}")
}

func runPlasmaZeroPlasma(z *mockChain) BendTraceScenario {
	h := newPlasmaHarness(z)

	params := h.plasmaParams()
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{False{}, 0n}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.z.frontier().Height), params.bend(z.params.Config()))

	// 1. User6 (0 fused) submits zero-plasma send -> R
	h.doSubmit(1, 2, 0, 0, 0, "")
	// 2. User6 claims 21,000 fused plasma without fusion -> R
	h.doSubmit(1, 2, 20, 0, 0, "")
	// 3. Spork fuses 10 QSR (21,000 plasma = 20 model) for User6 -> A
	h.doFuse(0, 1, 20)
	// 4. User6 submits send with 21,000 fused plasma -> A (used[1]=20, pending=1)
	h.doSubmit(1, 2, 20, 0, 0, "")
	// 5. User6 submits second unconfirmed send exceeding 21,000 fused plasma -> R
	h.doSubmit(1, 2, 20, 0, 0, "")
	// 6. Tick confirms block 1 and releases used[1] -> 0
	h.tick()
	// 7. User6 submits another 21,000 fused send -> A
	h.doSubmit(1, 2, 20, 0, 0, "")
	// 8. Tick confirms
	h.tick()

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "zero-plasma",
		Description:  "Refuses zero-plasma & unbacked-fusion sends, accepts after 10 QSR fusion, enforces uncommitted used plasma until Tick releases it.",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

func runPlasmaCancelNoAmplification(z *mockChain) BendTraceScenario {
	h := newPlasmaHarness(z)

	params := h.plasmaParams()
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{False{}, 0n}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.z.frontier().Height), params.bend(z.params.Config()))

	// 1. Fuse 9 QSR (18 < 20 min) -> R
	h.doFuse(0, 1, 18)
	// 2. Fuse 10.5 QSR (21, non-multiple of fuse_unit 2) -> R
	h.doFuse(0, 1, 21)
	// 3. Fuse 50 QSR (105,000 plasma = 100 model) for User6 -> A (expiry = h_recv + 4 = 2 + 4 = 6)
	h.doFuse(0, 1, 100)
	// 4. Early CancelFuse at h=4 < 6 -> R
	h.doCancelFuse(0, 0, 3)
	// 5. Tick to h=6
	h.tick()
	// 6. Non-owner User6 attempts CancelFuse at h=7 >= 6 -> R (beneficiary retains 100)
	h.doCancelFuse(1, 0, 5)
	// 7. Owner Spork cancels fusion 0 at h=9 >= 6 -> A (User6 fused drops 100 -> 0)
	h.doCancelFuse(0, 0, 6)
	// 8. Repeat CancelFuse -> R
	h.doCancelFuse(0, 0, 7)
	// 9. User6 tries spending cancelled fusion plasma -> R (catches plasma-cancel-keeps-fused)
	h.doSubmit(1, 2, 20, 0, 0, "")

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "cancel-refuse-no-amplification",
		Description:  "Enforces Fuse min (10 QSR) & unit (1 QSR), early & non-owner CancelFuse refusals, owner cancel debiting beneficiary fused plasma to 0, repeat cancel refusal, and post-cancel Submit refusal.",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

func runPlasmaPostSporkPowCap(z *mockChain) BendTraceScenario {
	h := newPlasmaHarness(z)

	// Setup: Spork creates (but does NOT yet activate) the dynamic-plasma spork so ActivateSpork maps 1:1,
	// and fuses 10 QSR (21,000 plasma = 20 model) to User7 so hybrid fused+PoW Confirm tests real mined PoW.
	created := z.send(&nom.AccountBlock{
		Address:   Spork.Address,
		ToAddress: types.SporkContract,
		Data:      pack(spork.ABI(), "CreateSpork", "dynamic-plasma", "Enable Dynamic Plasma"),
	})
	z.requireSporkID("DynamicPlasmaSpork", created.Hash)
	z.send(&nom.AccountBlock{
		Address:       Spork.Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        common.FromUint64(10 * Zexp),
		Data:          pack(plasma.ABI(), "Fuse", User7.Address),
	})
	z.insertMomentums(2)
	h.sporkId = created.Hash

	params := h.plasmaParams()
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{False{}, 0n}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.z.frontier().Height), params.bend(z.params.Config()))

	// 1. Unauthorized caller (User6) tries ActivateSpork -> R
	h.doActivateSpork(1)
	// 2. Pre-spork strict pool Submit by User6 with diff = 2^63 (real mined legacy nonce) -> R (PR #346 strictPoW cap; catches plasma-post-spork-no-pow-cap)
	h.doSubmit(1, 2, 0, plasmaHalfSpace, uint64(1)<<63, "valid_legacy")
	// 3. Pre-spork in-momentum Confirm with diff = 2^63 (legacy signed-wrap target = 2, real mined nonce) -> A (PR #346 historical replay)
	h.doConfirm(2, 1, 0, plasmaHalfSpace, uint64(1)<<63, "valid_legacy")
	// 4. Authorized Spork activates DynamicPlasmaSpork -> A (enforces at h_act + 6)
	h.doActivateSpork(0)
	// 5. Before enforcement height (spork == 0): legacy diff = 2^63 Confirm STILL accepted -> A
	h.doConfirm(2, 1, 0, plasmaHalfSpace, uint64(1)<<63, "valid_legacy")
	// 6. Advance 6 ticks past enforcement height (spork flips 0 -> 1)
	for i := 0; i < 6; i++ {
		h.tick()
	}
	// 7. Post-spork Confirm with diff = 2^63 (real mined legacy nonce!) -> R (PR #346 rejects >= 2^63 post-spork; catches plasma-post-spork-no-pow-cap!)
	h.doConfirm(2, 1, 0, plasmaHalfSpace, uint64(1)<<63, "valid_legacy")
	maxDifficulty := z.params.Config().PostDPMaxDifficultyForAccountBlock
	// 8. Post-spork Confirm with diff = maxDifficulty + 1,575,000 (real unmined nonce) -> R
	h.doConfirm(2, 1, 0, maxDifficulty/diffModelScale+1, maxDifficulty+diffModelScale, "bad_nonce")
	// 9. Post-spork Confirm with valid hybrid fused=18 (18,900) + diff=2 (3,150,000 -> 2,100 PoW plasma) but bad nonce -> R
	h.doConfirm(2, 1, 18, 2, 0, "bad_nonce")
	// 10. Post-spork Confirm with valid hybrid fused=18 + diff=2 (3,150,000) and mined nonce -> A
	h.doConfirm(2, 1, 18, 2, 0, "valid_unsigned")
	// 11. Duplicate ActivateSpork after already active -> R
	h.doActivateSpork(0)

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "post-spork-pow-cap",
		Description:  "Tests unauthorized spork refusal, PR #346 strict pool cap vs pre-spork legacy 2^63 replay, spork activation + 6-momentum delay, post-spork 2^63 & MaxDifficulty rejection, bad vs valid nonce, and duplicate activation refusal.",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

// rampPastPending raises fusion_price 1000 -> 1500 -> 2250 while User6 has one 1.5x block
// pending. v1 refuses a block that is underpriced when it arrives, so a pending block can only
// become underpriced: ten 2x blocks of Spork fill the momentum it was priced for.
func (h *plasmaHarness) rampPastPending(confirmAt1500 func()) {
	h.doSubmit(2, 1, 20, 0, 0, "")
	h.tick()
	confirmAt1500()
	for range 10 {
		h.doSubmit(0, 2, 40, 0, 0, "")
	}
	h.doSubmit(1, 2, 30, 0, 0, "")
	h.tick()
}

func runPlasmaDpMultiplier(z *mockChain) BendTraceScenario {
	h, initState := setupPostDpHarness(z)

	// 1. User7's 1x block (20) ramps fp 1000 -> 1500. At fp=1500 a direct Confirm of an UNDERPRICED
	//    1x block (20 < 30) -> R (catches plasma-dp-price-skipped!). Then ten 2x blocks fill a momentum
	//    that ramps fp 1500 -> 2250 and leaves User6's 1.5x block (30) pending.
	h.rampPastPending(func() { h.doConfirm(2, 1, 20, 0, 0, "") })
	// 2. At fp=2250: User7 submits a 3x block (60 >= 45) -> A (used[2]=60, pending=2)
	h.doSubmit(2, 1, 60, 0, 0, "")
	// 3. Tick confirms User7's 3x block (used[2] -> 0), keeps User6's now underpriced block pending
	//    (used[1]=30, pending=1), ramps fp: 2250 -> 3375
	h.tick()

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "dp-multiplier",
		Description:  "Ramps Dynamic Plasma fusion_price via SetVariables (1000->1500->2250->3375), rejects an underpriced Confirm via the real momentum verifier, and keeps User6's block, priced for 1500 but crowded out of a full momentum, pending with used[1]=30 across a Tick at 2250 that confirms a 3x block.",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

// setupPostDpHarness activates DynamicPlasmaSpork, fuses 50 QSR (105,000 plasma = 100 model) to
// User6 & User7, and calls SetVariables(210000, 10500, 10500, 50, 1) so 1 send block
// (21000 = 2x target) ramps the price +50%/momentum.
func setupPostDpHarness(z *mockChain) (*plasmaHarness, string) {
	h := newPlasmaHarness(z)
	_, enf := z.activateSpork("DynamicPlasmaSpork", "dynamic-plasma", "Enable Dynamic Plasma")
	for _, ben := range []types.Address{User6.Address, User7.Address} {
		z.send(&nom.AccountBlock{
			Address:       Spork.Address,
			ToAddress:     types.PlasmaContract,
			TokenStandard: types.QsrTokenStandard,
			Amount:        common.FromUint64(50 * Zexp),
			Data:          pack(plasma.ABI(), "Fuse", ben),
		})
	}
	z.send(&nom.AccountBlock{
		Address:   Spork.Address,
		ToAddress: types.PlasmaContract,
		Data: pack(plasma.ABI(), "SetVariables",
			uint64(210_000), uint64(10_500), uint64(10_500), uint8(50), uint8(1)),
	})
	z.insertMomentums(4)
	if f := z.frontier(); f.NextFusionPrice != 1000 || f.NextWorkPrice != 1000 {
		panic(fmt.Sprintf("expected clean 1000/1000 prices at the start, got %d/%d", f.NextFusionPrice, f.NextWorkPrice))
	}

	params := h.plasmaParams()
	params.maxFusedAcc = z.params.Config().PostDPMaxFusionPlasmaForAccount / plasmaModelScale // 200_000_000
	params.maxBaseInMom = 210_000 / plasmaModelScale                                          // 200
	params.fusedTarget = 10_500 / plasmaModelScale                                            // 10
	params.powTarget = 10_500 / plasmaModelScale                                              // 10
	params.maxPct = 50
	params.priceDenom = 1
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{True{}, %s}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(z.frontier().Height), bendNat(enf), params.bend(z.params.Config()))
	return h, initState
}

// Blocker 2(a): Same-account skip parity (pillar/selector.go vs plasma.bend Select.blocks).
func runPlasmaSameAccountSkip(z *mockChain) BendTraceScenario {
	h, initState := setupPostDpHarness(z)

	// 1. Ramp fusion_price 1000 -> 1500 -> 2250 past User6's pending 1.5x block (height H, 30 < 45)
	h.rampPastPending(func() {})
	// 2. At fp=2250: SAME ACCOUNT User6 submits WELL-PRICED 3x block (height H+1, 60 >= 45) -> A (used[1]=90, pending=2)
	h.doSubmit(1, 2, 60, 0, 0, "")
	// 3. At fp=2250: OTHER ACCOUNT User7 submits WELL-PRICED 3x block (60) -> A (used[2]=60, pending=3)
	h.doSubmit(2, 1, 60, 0, 0, "")
	// 4. Tick: skips BOTH User6 blocks (preventing height gap: used[1]=90, pending=2), confirms User7 (used[2]->0, fp: 2250->3375)!
	h.tick()

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "same-account-skip",
		Description:  "Blocker 2(a): Under elevated fusion_price=2250, User6 has a now underpriced 1.5x block pending and submits a well-priced 3x block from the same account while User7 submits a well-priced 3x block; Tick skips BOTH User6 blocks (no height gap, used[1]=90, pending=2) and confirms User7 (used[2]=0, fp=3375).",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

// Blocker 2(b): Accepted post-spork Confirm followed by Tick (stateless Confirm parity).
func runPlasmaConfirmThenTick(z *mockChain) BendTraceScenario {
	h, initState := setupPostDpHarness(z)

	// 1. At fp=1000: accepted post-spork Confirm via verifier.Momentum -> A (stateless; no pending/used/price mutation)
	h.doConfirm(2, 1, 20, 0, 0, "")
	// 2. Tick immediately after accepted Confirm -> empty momentum keeps fp=1000 (not ramped to 1500!)
	h.tick()
	// 3. Submit 1x block by User6 + Tick -> confirms User6 and ramps fp: 1000 -> 1500
	h.doSubmit(1, 2, 20, 0, 0, "")
	h.tick()
	// 4. At fp=1500: accepted post-spork Confirm (2x >= 1.5x) via verifier.Momentum -> A
	h.doConfirm(2, 1, 40, 0, 0, "")
	// 5. Tick immediately after accepted Confirm -> empty momentum DECAYS fp: 1500 -> 1000 (proves Confirm did not accumulate mom_fused!)
	h.tick()

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "confirm-then-tick",
		Description:  "Blocker 2(b): Accepted post-spork Confirm validated via real verifier.Momentum followed immediately by Tick at both fp=1000 and fp=1500, proving stateless Confirm never mutates pending, used, or Tick's momentum pricing (fp decays 1500->1000).",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

// =====================================================================
// Suite 2: Rewards Differential Scenarios (rewards/trace.bend vs go-zenon-v1)
// =====================================================================
const znnModelUnit = 500 * Zexp // 500 ZNN = 50,000,000,000 base units

func znnToModel(znn common.Uint256) uint64 {
	units, rest, err := znn.DivMod(common.FromUint64(znnModelUnit))
	mustNoErr(err)
	if !rest.IsZero() {
		panic(fmt.Sprintf("ZNN balance %s not a multiple of 500 ZNN", znn))
	}
	return asUint64(units)
}

type rewardsHarness struct {
	z           *mockChain
	accounts    []*wallet.KeyPair
	pillarNames []string // entity id -> pillar name (for roles Pillar)
	payouts     []uint64 // cumulative collected reward deposits per account (ZNN for Pillar/Sentinel, QSR for Stake)
	curEpoch    uint64
	marks       strings.Builder
	actions     []string
	checks      []string
}

func newRewardsHarness(z *mockChain, accounts []*wallet.KeyPair) *rewardsHarness {
	return &rewardsHarness{
		z:           z,
		accounts:    accounts,
		pillarNames: []string{Pillar1Name, Pillar2Name, Pillar3Name},
		payouts:     make([]uint64, len(accounts)),
	}
}

func (r *rewardsHarness) znnModel() []uint64 {
	out := make([]uint64, len(r.accounts))
	for i, kp := range r.accounts {
		out[i] = znnToModel(r.z.balance(kp.Address, types.ZnnTokenStandard))
	}
	return out
}

func (r *rewardsHarness) totalDelegatedModel() uint64 {
	var total uint64
	znns := r.znnModel()
	for i, kp := range r.accounts {
		if del := r.z.delegatedPillar(kp.Address); del != nil && del.Name != "" {
			total += znns[i]
		}
	}
	return total
}

func (r *rewardsHarness) contractSettledEpochCount(contract types.Address) uint64 {
	return withFrontierContext(r.z, contract, func(ctx abi_common.VmContext) uint64 {
		// LastEpoch is -1 before any epoch settled -> count = LastEpoch + 1
		return uint64(must(abi_common.GetLastEpochUpdate(ctx)).LastEpoch + 1)
	})
}

// deposits returns the uncollected ZNN (QSR for the stake contract) of every account.
func (r *rewardsHarness) deposits(contract string) []uint64 {
	out := make([]uint64, len(r.accounts))
	for i, kp := range r.accounts {
		reward := r.z.uncollectedReward(contract, kp.Address)
		if contract == "stake" {
			out[i] = reward.Qsr.Uint64()
		} else {
			out[i] = reward.Znn.Uint64()
		}
	}
	return out
}

func (r *rewardsHarness) pillarDeps() []uint64   { return r.deposits("pillar") }
func (r *rewardsHarness) sentinelDeps() []uint64 { return r.deposits("sentinel") }
func (r *rewardsHarness) stakeDeps() []uint64    { return r.deposits("stake") }

func (r *rewardsHarness) nodeLine() string {
	var b strings.Builder
	b.WriteString(r.marks.String())
	for _, v := range r.znnModel() {
		fmt.Fprintf(&b, " %d", v)
	}
	fmt.Fprintf(&b, " del %d epochs %d %d %d %d",
		r.totalDelegatedModel(),
		r.curEpoch,
		r.contractSettledEpochCount(types.PillarContract),
		r.contractSettledEpochCount(types.SentinelContract),
		r.contractSettledEpochCount(types.StakeContract),
	)
	b.WriteString(" pdeps")
	for _, v := range r.pillarDeps() {
		fmt.Fprintf(&b, " %d", v)
	}
	b.WriteString(" sdeps")
	for _, v := range r.sentinelDeps() {
		fmt.Fprintf(&b, " %d", v)
	}
	b.WriteString(" stdeps")
	for _, v := range r.stakeDeps() {
		fmt.Fprintf(&b, " %d", v)
	}
	b.WriteString(" payouts")
	for _, v := range r.payouts {
		fmt.Fprintf(&b, " %d", v)
	}
	return b.String()
}

func (r *rewardsHarness) callContract(callerIdx int, contract types.Address, data []byte) bool {
	_, _, ok := r.z.call(&nom.AccountBlock{
		Address:       r.accounts[callerIdx].Address,
		ToAddress:     contract,
		TokenStandard: types.ZnnTokenStandard,
		Data:          data,
	})
	return ok
}

func (r *rewardsHarness) mark(accepted bool, action string) {
	if accepted {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, action)
}

func (r *rewardsHarness) doDelegate(backerIdx, pillarId int) {
	pName := fmt.Sprintf("nonexistent-pillar-%d", pillarId)
	if pillarId < len(r.pillarNames) {
		pName = r.pillarNames[pillarId]
	}
	ok := r.callContract(backerIdx, types.PillarContract, pack(pillar.ABI(), "Delegate", pName))
	r.mark(ok, fmt.Sprintf("R.Delegate{%dn, %dn}", backerIdx, pillarId))
}

func (r *rewardsHarness) doUndelegate(backerIdx int) {
	ok := r.callContract(backerIdx, types.PillarContract, pack(pillar.ABI(), "Undelegate"))
	r.mark(ok, fmt.Sprintf("R.Undelegate{%dn}", backerIdx))
}

func (r *rewardsHarness) doUpdatePillar(pillarId, callerIdx int, giveBlock, giveDel uint8) {
	pName := r.pillarNames[pillarId]
	// Keep existing producer & reward addresses
	var info struct {
		Producer types.Address `json:"producerAddress"`
		Withdraw types.Address `json:"withdrawAddress"`
	}
	r.z.rpc(&info, "embedded.pillar.getByName", pName)
	ok := r.callContract(callerIdx, types.PillarContract, pack(pillar.ABI(),
		"UpdatePillar", pName, info.Producer, info.Withdraw, giveBlock, giveDel))
	r.mark(ok, fmt.Sprintf("R.UpdatePillar{%dn, %dn, %dn, %dn}", pillarId, callerIdx, giveBlock, giveDel))
}

func (r *rewardsHarness) doRevokeSentinel(entityId, callerIdx int) {
	ok := r.callContract(callerIdx, types.SentinelContract, pack(sentinel.ABI(), "Revoke"))
	r.mark(ok, fmt.Sprintf("R.Revoke{%dn, %dn}", entityId, callerIdx))
}

// doAdvanceEpoch advances momentums cleanly past the end of r.curEpoch (360 momentums per 1-hour epoch).
func (r *rewardsHarness) doAdvanceEpoch() {
	r.curEpoch++
	r.z.insertMomentumsTo(r.curEpoch*360 + 2)
	r.mark(true, "R.AdvanceEpoch{}")
}

func (r *rewardsHarness) doSettlePillar(blockBudget, delBudget uint64) {
	ok := r.callContract(3, types.PillarContract, pack(pillar.ABI(), "Update"))
	r.mark(ok, fmt.Sprintf("R.SettlePillar{%s, %s}", bendNat(blockBudget), bendNat(delBudget)))
}

func (r *rewardsHarness) doSettleSentinel(budget uint64) {
	ok := r.callContract(3, types.SentinelContract, pack(sentinel.ABI(), "Update"))
	r.mark(ok, fmt.Sprintf("R.SettleSentinel{%s}", bendNat(budget)))
}

func (r *rewardsHarness) doSettleStake(budget uint64) {
	ok := r.callContract(3, types.StakeContract, pack(stake.ABI(), "Update"))
	r.mark(ok, fmt.Sprintf("R.SettleStake{%s}", bendNat(budget)))
}

func (r *rewardsHarness) doCollect(role string, accIdx int) {
	var contract types.Address
	var before uint64
	switch role {
	case "Pillar":
		contract = types.PillarContract
		before = r.pillarDeps()[accIdx]
	case "Sentinel":
		contract = types.SentinelContract
		before = r.sentinelDeps()[accIdx]
	case "Stake":
		contract = types.StakeContract
		before = r.stakeDeps()[accIdx]
	default:
		panic("unknown role " + role)
	}
	ok := r.callContract(accIdx, contract, pack(abi_common.CommonABI(), "CollectReward"))
	if ok {
		// Wait for Token.Mint descendant to confirm (do NOT auto-receive into user ZNN balance
		// so account ZNN delegation weights remain unchanged during the rewards trace — payouts tracks claimed rewards!)
		r.z.insertMomentums(2)
		r.payouts[accIdx] += before
	}
	r.mark(ok, fmt.Sprintf("R.Collect{R.%s{}, %dn}", role, accIdx))
}

func defaultMockDelsBend() string {
	return "[R.Delegation{0n, 0n}, R.Delegation{1n, 1n}, R.Delegation{2n, 2n}, R.Delegation{3n, 0n}, R.Delegation{4n, 0n}, R.Delegation{5n, 1n}, R.Delegation{6n, 2n}, R.Delegation{7n, 2n}]"
}

func mockPillarEntitiesBend(p0Prod, p0Exp uint64) string {
	return fmt.Sprintf("R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, %dn, %dn, 0n, 0n, 0n, 100n}, R.Entity{1n, R.Pillar{}, 1n, True{}, None{}, True{}, 120n, 120n, 0n, 0n, 0n, 100n}, R.Entity{2n, R.Pillar{}, 2n, True{}, None{}, True{}, 120n, 120n, 0n, 0n, 0n, 100n}",
		p0Prod, p0Exp)
}

func (r *rewardsHarness) pillarBudgetsForTotalBlocks(totalProduced, totalExpected uint64) (uint64, uint64) {
	delPerMom, prodPerMom := r.z.params.PillarRewardPerMomentum(0)
	return asUint64(prodPerMom) * totalProduced, asUint64(delPerMom) * totalExpected
}

func runRewardsDelegationConservation(z *mockChain) BendTraceScenario {
	accounts := []*wallet.KeyPair{Pillar1, Pillar2, Pillar3, User1, User2, User3, User4, User5}
	r := newRewardsHarness(z, accounts)

	// Epoch 0: Pillar1 produces 119/120 (M3.3!), Pillar2 120/120, Pillar3 120/120 (totalProduced=359, totalExpected=360)
	bb0, db0 := r.pillarBudgetsForTotalBlocks(359, 360)
	initState := fmt.Sprintf("R.State{%s, %s, Nil{}, [%s], Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, False{}, False{}, 50n}",
		bendNatList(r.znnModel()), defaultMockDelsBend(), mockPillarEntitiesBend(119, 120))

	// 1. Advance epoch 0 (snapshot locks User1->Pillar1 with full 25,000 ZNN = 50 units!)
	r.doAdvanceEpoch()
	// 2. User1 undelegates in epoch 1 (total_del drops 50 -> 26)
	r.doUndelegate(3)
	// 3. Second Undelegate by User1 -> R (ErrDataNonExistent — catches rewards-undelegate-keeps-del!)
	r.doUndelegate(3)
	// 4. SettlePillar for epoch 0 -> H1.2: pays User1 from epoch-0 snapshot EVEN AFTER Undelegate, with M3.3 119/120 scaling!
	r.doSettlePillar(bb0, db0)
	// 5. User1 delegates to Pillar2 (total_del returns to 50)
	r.doDelegate(3, 1)
	// 6. User1 tries delegating to nonexistent pillar 99 -> R
	r.doDelegate(3, 99)

	return BendTraceScenario{
		Rule:         "rewards",
		Name:         "delegation-conservation",
		Description:  "Closes epoch 0, undelegates User1 (testing repeat Undelegate refusal), settles epoch 0 via H1.2 snapshot with M3.3 119/120 scaling paying User1 even after undelegation, then re-delegates to Pillar2 and refuses unknown pillar.",
		Scaling:      map[string]interface{}{"znn_unit": znnModelUnit, "reward_unit": 1},
		BendState:    initState,
		BendActions:  r.actions,
		NodeLine:     r.nodeLine(),
		DirectChecks: r.checks,
	}
}

func runRewardsDoubleClaim(z *mockChain) BendTraceScenario {
	// Account 8 (Pillar4) is undelegated at genesis with 0 Pillar/Stake deposits, enabling empty Collect
	// refusal testing WITHOUT calling CollectReward during setup (so a process-wide rewards-double-claim
	// fault cannot perturb initial state!).
	accounts := []*wallet.KeyPair{Pillar1, Pillar2, Pillar3, User1, User2, User3, User4, User5, Pillar4}
	r := newRewardsHarness(z, accounts)

	// Setup: User1 stakes 500 ZNN (= 1 znnModelUnit, leaving User1 with 11,500 ZNN = 23 units) for 7200s (2 epochs),
	// then advance past epoch 0 and settle epoch 0 (NO CollectReward in setup!). Initial epoch-0 deposits are
	// captured directly into Bend's initial Deposits state so User1 starts epoch 1 with constant 23 ZNN across all 12 ticks.
	stakeSend := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.StakeContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(znnModelUnit),
		Data:          pack(stake.ABI(), "Stake", int64(7200)),
	})
	z.insertMomentums(2)
	if cr := snapContractReceive(z, stakeSend.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to create stake in double-claim setup")
	}
	z.insertMomentumsTo(362)
	r.callContract(3, types.PillarContract, pack(pillar.ABI(), "Update"))
	r.callContract(3, types.SentinelContract, pack(sentinel.ABI(), "Update"))
	r.callContract(3, types.StakeContract, pack(stake.ABI(), "Update"))
	r.curEpoch = 1

	bb, db := r.pillarBudgetsForTotalBlocks(360, 360)
	stakeBudget := asUint64(z.params.StakeQsrRewardForEpoch(1))
	entities := fmt.Sprintf("[%s, R.Entity{3n, R.Stake{}, 3n, True{}, None{}, True{}, 1n, 0n, 0n, 0n, 0n, 0n}]",
		mockPillarEntitiesBend(120, 120))
	initState := fmt.Sprintf("R.State{%s, %s, Nil{}, %s, Nil{}, 1n, 1n, 1n, 1n, R.Deposits{%s, Nil{}, %s}, Nil{}, 0n, False{}, False{}, 50n}",
		bendNatList(r.znnModel()), defaultMockDelsBend(), entities, bendNatList(r.pillarDeps()), bendNatList(r.stakeDeps()))

	// 1. Collect by undelegated Pillar4 (acc 8, 0 deposit) -> R (ErrNothingToWithdraw)
	r.doCollect("Pillar", 8)
	// 2. Advance epoch 1 (User1 held pure constant 23 units across all 12 ticks of epoch 1!)
	r.doAdvanceEpoch()
	// 3. Settle Pillar & Stake for epoch 1
	r.doSettlePillar(bb, db)
	r.doSettleStake(stakeBudget)
	// 4. User1 collects Pillar ZNN reward (ep0 + ep1) -> A (H1.3: Stake QSR deposit untouched!)
	r.doCollect("Pillar", 3)
	stAfterPillarCollect := r.stakeDeps()[3]
	r.checks = append(r.checks, fmt.Sprintf("step 4: Stake deposit preserved at %d after Pillar Collect", stAfterPillarCollect))
	// 5. User1 attempts second Pillar Collect -> R (catches rewards-double-claim!)
	r.doCollect("Pillar", 3)
	// 6. User1 collects Stake QSR reward (ep0 + ep1) -> A
	r.doCollect("Stake", 3)
	// 7. User1 attempts second Stake Collect -> R (catches rewards-double-claim on Stake too!)
	r.doCollect("Stake", 3)

	return BendTraceScenario{
		Rule:         "rewards",
		Name:         "double-claim",
		Description:  "Tests empty Collect refusal (without calling CollectReward in setup), settles Pillar & Stake for epoch 1, verifies H1.3 per-contract deposit isolation on Pillar Collect, and rejects repeat Collect on both Pillar and Stake.",
		Scaling:      map[string]interface{}{"znn_unit": znnModelUnit, "reward_unit": 1},
		BendState:    initState,
		BendActions:  r.actions,
		NodeLine:     r.nodeLine(),
		DirectChecks: r.checks,
	}
}

func runRewardsRevokedGetsZero(z *mockChain) BendTraceScenario {
	accounts := []*wallet.KeyPair{Pillar1, Pillar2, Pillar3, User1, User2, User3, User4, User5, Pillar4, Pillar5}
	r := newRewardsHarness(z, accounts)

	// Setup: Activate EpochRewardTermsSpork (M3.2) in epoch 0, deposit QSR for Pillar4 & Pillar5 Sentinels,
	// advance past epoch 0 and settle epoch 0 so trace starts cleanly at epoch 1 (120/120 for all 3 pillars).
	z.activateSpork("EpochRewardTermsSpork", "epoch-reward-terms", "Schedule Pillar split changes for next epoch")
	for _, kp := range []*wallet.KeyPair{Pillar4, Pillar5} {
		z.send(&nom.AccountBlock{
			Address:       kp.Address,
			ToAddress:     types.SentinelContract,
			TokenStandard: types.QsrTokenStandard,
			Amount:        z.params.Config().SentinelRegisterQsrAmount,
			Data:          pack(sentinel.ABI(), "DepositQsr"),
		})
	}
	z.insertMomentums(2)

	// Settle epoch 0 and collect Pillar/Stake/Sentinel epoch-0 baseline? No, simpler: leave epoch-0 deposits
	// settled & capture them as initial pdeps in Bend State!
	z.insertMomentumsTo(362)
	r.callContract(3, types.PillarContract, pack(pillar.ABI(), "Update"))
	r.callContract(3, types.SentinelContract, pack(sentinel.ABI(), "Update"))
	r.callContract(3, types.StakeContract, pack(stake.ABI(), "Update"))
	r.curEpoch = 1

	// Register Pillar4 Sentinel early in epoch 1 (confirmed at height 367 -> t = 1000003660, active_secs in ep 1 = 3540 -> 98.3% > 90%)
	reg4 := z.send(&nom.AccountBlock{
		Address:       Pillar4.Address,
		ToAddress:     types.SentinelContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().SentinelRegisterZnnAmount,
		Data:          pack(sentinel.ABI(), "Register"),
	})
	z.insertMomentums(2)
	if cr := snapContractReceive(z, reg4.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to register Pillar4 sentinel")
	}

	// Register Pillar5 Sentinel at EXACT 90.0% cutoff: epoch 1 is [1000003600, 1000007200].
	// Send at height 396 -> ReceiveBlock runs at height 397 (t = 1000000000 + 396*10 = 1000003960 = 1000003600 + 360).
	// active_secs = 1000007200 - 1000003960 = 3240 == 90.0% of 3600 -> FAILS strict >90% (M3.1)!
	z.insertMomentumsTo(396)
	reg5 := z.send(&nom.AccountBlock{
		Address:       Pillar5.Address,
		ToAddress:     types.SentinelContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().SentinelRegisterZnnAmount,
		Data:          pack(sentinel.ABI(), "Register"),
	})
	z.insertMomentums(2)
	if cr := snapContractReceive(z, reg5.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to register Pillar5 sentinel")
	}
	// Verify Pillar5's exact RegistrationTimestamp == 1000003960
	registeredAt := func(owner types.Address) int64 {
		var info struct {
			RegistrationTimestamp int64 `json:"registrationTimestamp"`
		}
		z.rpc(&info, "embedded.sentinel.getByOwner", owner.String())
		return info.RegistrationTimestamp
	}
	if at := registeredAt(Pillar5.Address); at != 1000003960 {
		panic(fmt.Sprintf("expected Pillar5 Sentinel regTs=1000003960, got %d", at))
	}

	// Advance to just before Pillar4's revoke window near the end of epoch 1:
	// Choose targetRev4Ts such that (targetRev4Ts - registration) % 80 == 40
	// and targetRev4Ts <= 1000007190 and (targetRev4Ts - registration) > 3240.
	rev4Delta := int64(3480) // 3480 % 80 == 40 (start of revoke window!) and 3480 > 3240 (>90%!)
	rev4Ts := registeredAt(Pillar4.Address) + rev4Delta
	rev4RecvHeight := mockHeightAt(rev4Ts)
	z.insertMomentumsTo(rev4RecvHeight - 1)

	bb, db := r.pillarBudgetsForTotalBlocks(360, 360)
	sentZnn, _ := z.params.SentinelRewardForEpoch(1)

	entities := fmt.Sprintf("[%s, R.Entity{3n, R.Sentinel{}, 8n, True{}, None{}, True{}, 1n, 0n, %dn, 3600n, 0n, 0n}, R.Entity{4n, R.Sentinel{}, 9n, True{}, None{}, True{}, 1n, 0n, 3240n, 3600n, 0n, 0n}]",
		mockPillarEntitiesBend(120, 120), rev4Delta)
	initState := fmt.Sprintf("R.State{%s, %s, Nil{}, %s, Nil{}, 1n, 1n, 1n, 1n, R.Deposits{%s, Nil{}, Nil{}}, Nil{}, 0n, False{}, True{}, 50n}",
		bendNatList(r.znnModel()), defaultMockDelsBend(), entities, bendNatList(r.pillarDeps()))

	// 1. Unauthorized caller (User1) tries to revoke Pillar4 Sentinel -> R
	// Note: on Sentinel, Revoke operates on msg.sender's own sentinel, so User1 (no sentinel) gets ErrDataNonExistent!
	r.doRevokeSentinel(3, 3)
	// 2. Pillar4 revokes its own Sentinel at rev4Ts (still in epoch 1, rev_ep=1, active_secs=3480 > 90% -> earns ep 1, 0 in ep 2+!)
	// Note: Revoke sends 5000 ZNN back to Pillar4, which stays UNRECEIVED so Pillar4's ZNN balance stays constant!
	r.doRevokeSentinel(3, 8)
	// 3. Pillar4 tries revoking again -> R (ErrAlreadyRevoked)
	r.doRevokeSentinel(3, 8)
	// 4. Advance epoch 1 -> closes epoch 1 (cur_epoch=2); revoke Pillar5 right at t=1000007200 (start of ep 2)
	//    Wait: doAdvanceEpoch goes to 722 (t=1000007210); (1000007210 - 1000003960)%80 = 3250%80 = 50 in [40,80)!
	r.doAdvanceEpoch()
	// 5. Revoke Pillar5 Sentinel at start of epoch 2 (so Pillar5 has 3240s==90.0% in ep 1 AND 10s<90% in ep 2 -> 0 in both!)
	r.doRevokeSentinel(4, 9)
	// 6. Unauthorized UpdatePillar by User1 -> R; invalid >100% UpdatePillar by Pillar1 -> R
	r.doUpdatePillar(0, 3, 0, 0)
	r.doUpdatePillar(0, 0, 101, 0)
	// 7. M3.2: Pillar1 updates split from (0, 100) -> (0, 0) during epoch 2 (EpochRewardTermsSpork schedules at EffectiveEpoch=3!)
	r.doUpdatePillar(0, 0, 0, 0)
	// 8. Settle epoch 1 Pillar (M3.2: STILL uses old 0/100 split!) & Sentinel (M3.1: Pillar4 >90% gets 78 ZNN, Pillar5 ==90% gets 0!)
	r.doSettlePillar(bb, db)
	r.doSettleSentinel(asUint64(sentZnn))
	// 9. Advance epochs 2 & 3 (cur_epoch: 2 -> 4)
	r.doAdvanceEpoch()
	r.doAdvanceEpoch()
	// 10. Settle epochs 2 & 3 Pillar (M3.2: ep 2 STILL uses 0/100; ep 3 uses NEW 0/0!)
	r.doSettlePillar(bb, db)
	// 11. Settle epochs 2 & 3 Sentinel -> revoked Pillar4 & Pillar5 earn ZERO! (catches rewards-revoked-earns!)
	r.doSettleSentinel(asUint64(sentZnn))

	return BendTraceScenario{
		Rule:         "rewards",
		Name:         "revoked-gets-zero",
		Description:  "Tests Sentinel revocation (earns in rev_ep=1 with >90% uptime, 0 in ep 2-3), M3.1 exact 90.0% (3240/3600s) Sentinel exclusion, unauthorized/repeat revoke & invalid >100% UpdatePillar refusal, and M3.2 EpochRewardTermsSpork protecting unsettled ep 1 & in-progress ep 2 before applying new 0/0 split in ep 3.",
		Scaling:      map[string]interface{}{"znn_unit": znnModelUnit, "reward_unit": 1},
		BendState:    initState,
		BendActions:  r.actions,
		NodeLine:     r.nodeLine(),
		DirectChecks: r.checks,
	}
}

func runRewardsEpochRatchet(z *mockChain) BendTraceScenario {
	accounts := []*wallet.KeyPair{Pillar1, Pillar2, Pillar3, User1, User2, User3, User4, User5}
	r := newRewardsHarness(z, accounts)

	// Setup (ALL inside epoch 0, ZERO Update calls in setup so a process-wide rewards-epoch-resettled
	// fault cannot fire during setup!):
	//   1. Activate DynamicPlasmaSpork (enabling MaxRewardEpochsPerCall=2 cap on Stake.Update).
	//   2. User1 stakes 500 ZNN (1 unit) for 36,000s (10 epochs) as sole staker, so StakeQsrRewardPerEpoch
	//      (10,000 QSR = 1,000,000,000,000) is constant and exact across all settled epochs 0..8.
	z.activateSpork("DynamicPlasmaSpork", "dynamic-plasma", "Enable Dynamic Plasma")
	stakeSend := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.StakeContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(znnModelUnit),
		Data:          pack(stake.ABI(), "Stake", int64(36000)),
	})
	z.insertMomentums(2)
	if cr := snapContractReceive(z, stakeSend.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to create stake in epoch-ratchet setup")
	}

	stakeBudget := asUint64(z.params.StakeQsrRewardForEpoch(0))
	entities := fmt.Sprintf("[%s, R.Entity{3n, R.Stake{}, 3n, True{}, None{}, True{}, 1n, 0n, 0n, 0n, 0n, 0n}]",
		mockPillarEntitiesBend(119, 120))
	initState := fmt.Sprintf("R.State{%s, %s, Nil{}, %s, Nil{}, 0n, 0n, 0n, 0n, R.Deposits{Nil{}, Nil{}, Nil{}}, Nil{}, 0n, True{}, False{}, 2n}",
		bendNatList(r.znnModel()), defaultMockDelsBend(), entities)

	// 1. SettleStake at cur_epoch=0, stake_ep=0 (due==0) -> H1.1 accepted as no-op (catches rewards-epoch-resettled!)
	r.doSettleStake(stakeBudget)
	r.checks = append(r.checks, fmt.Sprintf("step 0: stake_ep after due==0 settle = %d", r.contractSettledEpochCount(types.StakeContract)))
	// 2. Advance 3 full epochs (cur_epoch: 0 -> 3; due = 3 > max_ep_per_call = 2!)
	r.doAdvanceEpoch()
	r.doAdvanceEpoch()
	r.doAdvanceEpoch()
	// 3. First SettleStake -> settles EXACTLY 2 epochs (ep 0 & 1; stake_ep: 0 -> 2)
	r.doSettleStake(stakeBudget)
	r.checks = append(r.checks, fmt.Sprintf("step 4: stake_ep after capped settle (cap=2) = %d", r.contractSettledEpochCount(types.StakeContract)))
	// 4. Second SettleStake -> settles remaining 1 epoch (ep 2; stake_ep: 2 -> 3)
	r.doSettleStake(stakeBudget)
	r.checks = append(r.checks, fmt.Sprintf("step 5: stake_ep after draining remaining epoch = %d", r.contractSettledEpochCount(types.StakeContract)))
	// 5. Third SettleStake when due == 0 -> accepted as no-op (stake_ep stays 3, stdeps unchanged!)
	r.doSettleStake(stakeBudget)
	r.checks = append(r.checks, fmt.Sprintf("step 6: stake_ep after repeat due==0 settle = %d", r.contractSettledEpochCount(types.StakeContract)))

	return BendTraceScenario{
		Rule:         "rewards",
		Name:         "epoch-ratchet",
		Description:  "Starts cleanly at cur_epoch=0 (zero Update calls in setup), tests H1.1 no-op SettleStake when due==0 before and after settlement, and post-DynamicPlasmaSpork MaxRewardEpochsPerCall=2 cap draining 3 due epochs across two calls (2 then 1).",
		Scaling:      map[string]interface{}{"znn_unit": znnModelUnit, "reward_unit": 1, "max_ep_per_call": 2},
		BendState:    initState,
		BendActions:  r.actions,
		NodeLine:     r.nodeLine(),
		DirectChecks: r.checks,
	}
}

func verifyAndFillBendLines(rule string, scenarios []BendTraceScenario) {
	var src strings.Builder
	src.WriteString("import Base\n")
	if rule == "plasma" {
		src.WriteString("import ../plasma/plasma.bend as P\nimport ../plasma/trace.bend as T\n\n")
	} else {
		src.WriteString("import ../rewards/rewards.bend as R\nimport ../rewards/trace.bend as T\n\n")
	}
	for i, sc := range scenarios {
		if rule == "plasma" {
			fmt.Fprintf(&src, "def s%d() -> P.State:\n  %s\n\n", i, sc.BendState)
			fmt.Fprintf(&src, "def a%d() -> +List<P.Action>:\n  [%s]\n\n", i, strings.Join(sc.BendActions, ", "))
		} else {
			fmt.Fprintf(&src, "def s%d() -> R.State:\n  %s\n\n", i, sc.BendState)
			fmt.Fprintf(&src, "def a%d() -> +List<R.Action>:\n  [%s]\n\n", i, strings.Join(sc.BendActions, ", "))
		}
	}
	src.WriteString("def main() -> IO(Unit):\n  do IO<Unit>:\n")
	for i := range scenarios {
		fmt.Fprintf(&src, "    IO.print(T.Trace.run(a%d(), s%d()))\n", i, i)
	}

	modelLines := runBendProgram(rule, src.String(), len(scenarios))
	var mismatches []string
	for i := range scenarios {
		scenarios[i].ModelLine = modelLines[i]
		scenarios[i].Matched = scenarios[i].NodeLine == scenarios[i].ModelLine
		if scenarios[i].DirectChecks == nil {
			scenarios[i].DirectChecks = make([]string, 0)
		}
		if !scenarios[i].Matched {
			mismatches = append(mismatches, fmt.Sprintf("  %s/%s:\n    node:  %s\n    model: %s",
				rule, scenarios[i].Name, scenarios[i].NodeLine, scenarios[i].ModelLine))
		}
	}
	if len(mismatches) > 0 {
		panic("Bend-vs-go-zenon-v1 differential mismatch:\n" + strings.Join(mismatches, "\n"))
	}
}

// bendScenario is one trace with the protocol parameters it runs under.
type bendScenario struct {
	fault     string // the fault in bendFaultSpecs this trace catches, if any
	configure func(cfg *common.ProtocolParamsConfig)
	run       func(z *mockChain) BendTraceScenario
}

func configurePlasmaTrace(cfg *common.ProtocolParamsConfig) { cfg.FuseExpirationMomentums = 4 }

// configureRewardsTrace gives one-hour epochs that a contract settles as soon as v1 can: it
// reads a grace period of 0 as "use the default".
func configureRewardsTrace(more func(cfg *common.ProtocolParamsConfig)) func(cfg *common.ProtocolParamsConfig) {
	return func(cfg *common.ProtocolParamsConfig) {
		setEpochDuration(cfg, uint64(time.Hour/time.Second))
		cfg.EpochUpdateGracePeriodSec = 1
		cfg.UpdateMinMomentumHeightDiff = 1
		// v1 pays an epoch's emission over the momentums of that epoch, so the daily amount would
		// give 24 times the usual reward per momentum and overflow the 48-bit numbers of the model.
		for i, daily := range cfg.NetworkZnnRewardConfig {
			hourly, _, err := daily.DivMod(common.FromUint64(24))
			mustNoErr(err)
			cfg.NetworkZnnRewardConfig[i] = hourly
		}
		if more != nil {
			more(cfg)
		}
	}
}

var plasmaTraces = []bendScenario{
	{"plasma-zero-accepted", configurePlasmaTrace, runPlasmaZeroPlasma},
	{"plasma-cancel-keeps-fused", configurePlasmaTrace, runPlasmaCancelNoAmplification},
	{"plasma-post-spork-no-pow-cap", configurePlasmaTrace, runPlasmaPostSporkPowCap},
	{"plasma-dp-price-skipped", configurePlasmaTrace, runPlasmaDpMultiplier},
	{"", configurePlasmaTrace, runPlasmaSameAccountSkip},
	{"", configurePlasmaTrace, runPlasmaConfirmThenTick},
}

var rewardsTraces = []bendScenario{
	{"rewards-undelegate-keeps-del", configureRewardsTrace(nil), runRewardsDelegationConservation},
	{"rewards-double-claim", configureRewardsTrace(func(cfg *common.ProtocolParamsConfig) {
		cfg.StakeTimeUnitSec, cfg.StakeTimeMinSec, cfg.StakeTimeMaxSec = 600, 600, 7200
	}), runRewardsDoubleClaim},
	{"rewards-revoked-earns", configureRewardsTrace(func(cfg *common.ProtocolParamsConfig) {
		// 40 s locked, then 40 s revocable: both 3560%80==40 and 3240%80==40 hit the revoke window.
		cfg.SentinelLockTimeSec, cfg.SentinelRevokeThresholdSec = 80, 40
	}), runRewardsRevokedGetsZero},
	{"rewards-epoch-resettled", configureRewardsTrace(func(cfg *common.ProtocolParamsConfig) {
		cfg.MaxRewardEpochsPerCall = 2
		cfg.StakeTimeUnitSec, cfg.StakeTimeMinSec, cfg.StakeTimeMaxSec = 3600, 3600, 36000
	}), runRewardsEpochRatchet},
}

// runBendScenario runs one trace. Every Update is an action of the trace itself, so the
// producing pillars send none.
func runBendScenario(sc bendScenario) BendTraceScenario {
	return runOnMockChain(sc.configure, func(z *mockChain) BendTraceScenario {
		z.skipUpdates = true
		trace := sc.run(z)
		trace.FaultHook = sc.fault
		return trace
	})
}

func generateBendPlasmaRewardsTraces() *BendPlasmaRewardsTraces {
	var plasmaScenarios, rewardsScenarios []BendTraceScenario
	for _, sc := range plasmaTraces {
		plasmaScenarios = append(plasmaScenarios, runBendScenario(sc))
	}
	for _, sc := range rewardsTraces {
		rewardsScenarios = append(rewardsScenarios, runBendScenario(sc))
	}
	verifyAndFillBendLines("plasma", plasmaScenarios)
	verifyAndFillBendLines("rewards", rewardsScenarios)
	all := append(plasmaScenarios, rewardsScenarios...)
	populateFaultOverlayResults(all)

	return &BendPlasmaRewardsTraces{
		Meta:             makeMeta("bend_plasma_rewards_traces"),
		BendVersionNote:  "Verified line-for-line against Bend 2.0.40 (test/bend/{plasma,rewards}/trace.bend) and go-zenon-v1, with all 8 plasma/rewards faulted_node_line outputs observed by running go-zenon-v1 built with `go build -overlay`",
		PlasmaScenarios:  all[:len(plasmaScenarios)],
		RewardsScenarios: all[len(plasmaScenarios):],
	}
}
