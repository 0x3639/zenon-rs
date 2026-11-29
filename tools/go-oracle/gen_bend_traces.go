package main

import (
	"bytes"
	"encoding/binary"
	"errors"
	"fmt"
	"math/big"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	g "github.com/zenon-network/go-zenon/chain/genesis/mock"
	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/common"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/dp"
	"github.com/zenon-network/go-zenon/pow"
	"github.com/zenon-network/go-zenon/rpc/api"
	"github.com/zenon-network/go-zenon/rpc/api/embedded"
	"github.com/zenon-network/go-zenon/verifier"
	"github.com/zenon-network/go-zenon/vm"
	"github.com/zenon-network/go-zenon/vm/constants"
	"github.com/zenon-network/go-zenon/vm/embedded/definition"
	"github.com/zenon-network/go-zenon/wallet"
	"github.com/zenon-network/go-zenon/zenon/mock"
)

type BendPlasmaRewardsTraces struct {
	Meta             VectorMeta            `json:"meta"`
	BendVersionNote  string                `json:"bend_version_note"`
	PlasmaScenarios  []BendTraceScenario   `json:"plasma_scenarios"`
	RewardsScenarios []BendTraceScenario   `json:"rewards_scenarios"`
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

func runBendProgram(tag, program string, wantLines int) []string {
	bendBin := findBendBinary()
	bendDir, err := filepath.Abs(filepath.Join("..", "..", "test", "bend"))
	if err != nil {
		panic(err)
	}
	scratchDir, err := os.MkdirTemp(bendDir, ".oracle-h3-"+tag+"-*")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(scratchDir)

	progPath := filepath.Join(scratchDir, "driver.bend")
	if err := os.WriteFile(progPath, []byte(program), 0o644); err != nil {
		panic(err)
	}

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

// snapshotBendGlobals saves all mutable globals touched by plasma/rewards scenarios.
func snapshotBendGlobals() func() {
	restoreBase := snapshotGlobals()
	savedWUpdate := append([]types.Address(nil), types.EmbeddedWUpdate...)
	savedMaxEp := constants.MaxRewardEpochsPerCall
	savedMaxBase := definition.DefaultMaxBasePlasmaInMomentum
	savedFusedT := definition.DefaultFusedPlasmaTarget
	savedPowT := definition.DefaultPowPlasmaTarget
	savedMaxPct := definition.DefaultMaxPriceChangePercent
	savedDenom := definition.DefaultPriceChangeDenominator
	return func() {
		restoreBase()
		types.EmbeddedWUpdate = savedWUpdate
		constants.MaxRewardEpochsPerCall = savedMaxEp
		definition.DefaultMaxBasePlasmaInMomentum = savedMaxBase
		definition.DefaultFusedPlasmaTarget = savedFusedT
		definition.DefaultPowPlasmaTarget = savedPowT
		definition.DefaultMaxPriceChangePercent = savedMaxPct
		definition.DefaultPriceChangeDenominator = savedDenom
	}
}

// =====================================================================
// Suite 1: Plasma Differential Scenarios (plasma/trace.bend vs go-zenon)
// =====================================================================
// Exact lossless scaling fitting Bend's 48-bit immediate Nat limit (2^48 - 1):
//   - 1 model plasma unit = 1050 real plasma (= 0.5 QSR fusion plasma)
//   - 1 QSR (10^8 base units -> 2100 real plasma) = 2 model units (fuse_unit = 2)
//   - 0.5 QSR (5*10^7 base units) = 1 model unit (exact non-multiple of fuse_unit = 2)
//   - AccountBlockBasePlasma (21000) = 20 model units (fuse_min = 20 = 10 QSR)
//   - 1 model difficulty unit = 1,575,000 real difficulty (= 1500 * 1050, so pow_rate = 1)
//   - dp.MaxPoWPlasmaForAccountBlock = 200,000,000 (2e8 * 1000 * 1000 = 2e14 < 2^48 - 1)
//   - pow_space = floor(2^64 / 1,575,000) = 11,712,218,459,498
//   - half_space = floor(2^63 / 1,575,000) = 5,856,109,229,749
const (
	plasmaModelScale uint64 = 1050
	diffModelScale   uint64 = constants.PoWDifficultyPerPlasma * plasmaModelScale // 1,575,000
	plasmaPowSpace   uint64 = 11_712_218_459_498                                  // floor(2^64 / 1,575,000)
	plasmaHalfSpace  uint64 = 5_856_109_229_749                                   // floor(2^63 / 1,575,000)
)

func qsrBigToModel(qsr *big.Int) uint64 {
	// model = qsr * 2 / 100_000_000 (exact when qsr is a multiple of 0.5 QSR)
	num := new(big.Int).Mul(qsr, big.NewInt(2))
	den := big.NewInt(constants.CostPerFusionUnit)
	q, rem := new(big.Int).QuoRem(num, den, new(big.Int))
	if rem.Sign() != 0 {
		panic(fmt.Sprintf("QSR amount %s not representable in 0.5-QSR plasma units", qsr.String()))
	}
	return q.Uint64()
}

func modelToQsrBig(m uint64) *big.Int {
	// qsr = m * 50_000_000 (exact: 1 model unit = 0.5 QSR)
	return new(big.Int).Mul(new(big.Int).SetUint64(m), big.NewInt(constants.CostPerFusionUnit/2))
}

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

func (p plasmaParamsSpec) bend() string {
	return fmt.Sprintf("P.Params{%s, %s, %s, 1n, 90n, 10000n, %s, %s, 20n, 2n, %s, %s, %s, %s, %s, %s, %s, %s}",
		bendNat(plasmaPowSpace),
		bendNat(plasmaHalfSpace),
		bendNat(dp.MaxDifficultyForAccountBlock/diffModelScale), // 200_000_000
		bendNat(dp.MaxPoWPlasmaForAccountBlock/plasmaModelScale), // 200_000_000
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
	z        mock.MockZenon
	sup      *vm.Supervisor
	ver      verifier.Verifier
	ledger   *api.LedgerApi
	plasma   *embedded.PlasmaApi
	accounts []*wallet.KeyPair // [0=Spork, 1=User6, 2=User7]
	fusions  []types.Hash
	marks    strings.Builder
	actions  []string
	checks   []string
	sporkId  types.Hash
}

func newPlasmaHarness(name string, fuseExpiry uint64) *plasmaHarness {
	constants.FuseExpiration = fuseExpiry
	types.EmbeddedWUpdate = nil // keep momentum heights & base plasma pure
	ot := newOracleT("bend_plasma_" + name)
	z := mock.NewMockZenon(ot)
	return &plasmaHarness{
		z:        z,
		sup:      vm.NewSupervisor(z.Chain(), z.Consensus()),
		ver:      verifier.NewVerifier(z.Chain(), z.Consensus(), vm.CanonicalBasePlasma),
		ledger:   api.NewLedgerApi(z),
		plasma:   embedded.NewPlasmaApi(z),
		accounts: []*wallet.KeyPair{g.Spork, g.User6, g.User7},
	}
}

func (h *plasmaHarness) frontierHeight() uint64 {
	m, err := h.z.Chain().GetFrontierMomentumStore().GetFrontierMomentum()
	if err != nil {
		panic(err)
	}
	return m.Height
}

func (h *plasmaHarness) frontierPrices() (uint64, uint64) {
	m, err := h.z.Chain().GetFrontierMomentumStore().GetFrontierMomentum()
	if err != nil {
		panic(err)
	}
	if m.Version >= nom.DynamicPlasmaMomentumVersion {
		return m.NextFusionPrice, m.NextWorkPrice
	}
	return dp.MinResourcePrice, dp.MinResourcePrice
}

func (h *plasmaHarness) sporkEnforced() bool {
	active, err := h.z.Chain().GetFrontierMomentumStore().IsSporkActive(types.DynamicPlasmaSpork)
	if err != nil {
		panic(err)
	}
	return active
}

func (h *plasmaHarness) qsrBalancesModel() []uint64 {
	out := make([]uint64, len(h.accounts))
	for i, kp := range h.accounts {
		bal, err := h.z.Chain().GetFrontierAccountStore(kp.Address).GetBalance(types.QsrTokenStandard)
		if err != nil {
			panic(err)
		}
		out[i] = qsrBigToModel(bal)
	}
	return out
}

func (h *plasmaHarness) fusedModel() []uint64 {
	out := make([]uint64, len(h.accounts))
	for i, kp := range h.accounts {
		amt, err := h.z.Chain().GetFrontierCacheStore().GetStakeBeneficialAmount(kp.Address)
		if err != nil {
			panic(err)
		}
		out[i] = qsrBigToModel(amt)
	}
	return out
}

func (h *plasmaHarness) usedModel() []uint64 {
	out := make([]uint64, len(h.accounts))
	cache := h.z.Chain().GetFrontierCacheStore()
	for i, kp := range h.accounts {
		committed, err := cache.GetChainPlasma(kp.Address)
		if err != nil {
			panic(err)
		}
		uncommitted, err := h.z.Chain().GetFrontierAccountStore(kp.Address).GetChainPlasma()
		if err != nil {
			panic(err)
		}
		diff := new(big.Int).Sub(uncommitted, committed)
		if diff.Sign() < 0 {
			panic(fmt.Sprintf("negative used plasma for acc %d: %s", i, diff.String()))
		}
		if new(big.Int).Mod(diff, big.NewInt(int64(plasmaModelScale))).Sign() != 0 {
			panic(fmt.Sprintf("used plasma %s not multiple of %d", diff.String(), plasmaModelScale))
		}
		out[i] = diff.Uint64() / plasmaModelScale
	}
	return out
}

func (h *plasmaHarness) activeFusionsCount() uint64 {
	_, ctx, err := api.GetFrontierContext(h.z.Chain(), types.PlasmaContract)
	if err != nil {
		panic(err)
	}
	var count uint64
	for _, fHash := range h.fusions {
		// Check if still held by any tracked account
		for _, kp := range h.accounts {
			if _, err := definition.GetFusionInfo(ctx.Storage(), kp.Address, fHash); err == nil {
				count++
				break
			}
		}
	}
	return count
}

func (h *plasmaHarness) pendingCount() uint64 {
	var count uint64
	for _, kp := range h.accounts {
		count += uint64(len(h.z.Chain().GetUncommittedAccountBlocksByAddress(kp.Address)))
	}
	return count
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
	fp, wp := h.frontierPrices()
	fmt.Fprintf(&b, " fusions %d pending %d h %d spork %d prices %d %d",
		h.activeFusionsCount(), h.pendingCount(), h.frontierHeight(), spBit, fp, wp)
	return b.String()
}

func (h *plasmaHarness) tick() {
	h.z.InsertNewMomentum()
	h.actions = append(h.actions, "P.Tick{}")
}

func (h *plasmaHarness) settleContractSend(recvAddrs ...types.Address) {
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	for _, addr := range recvAddrs {
		unr, err := h.ledger.GetUnreceivedBlocksByAddress(addr, 0, 50)
		if err != nil {
			panic(err)
		}
		for _, blk := range unr.List {
			h.z.InsertReceiveBlock(blk.AccountBlock.Header(), nil, nil, mock.SkipVmChanges)
		}
	}
	// If any receive blocks were added to account pool, note: InsertReceiveBlock uses
	// fused plasma until confirmed; for Spork (acc 0) confirm only if requested or leave
	// ReceiveBlock to settle cleanly via one extra momentum if needed — wait:
	// let's confirm Spork's refund receive in the SAME 2-momentum window by receiving
	// right after momentum 1 (when ContractReceive + ContractSend are ALREADY in frontier
	// after momentum 2 -> wait: ContractSend isn't confirmed until momentum 2!).
	// Checking: if a refund arrived, we want used[0] == 0 too! So when refund exists,
	// we confirm it with one Tick AFTER CancelFuse, OR keep Refund receive inside settle!
}

// buildSignedPlainSend constructs a fully signed plain UserSend block (base=21000)
// with explicit FusedPlasma, Difficulty, and deterministic Nonce.
func (h *plasmaHarness) buildSignedPlainSend(fromIdx, toIdx int, fusedReal, diffReal uint64, nonce nom.Nonce) *nom.AccountBlock {
	kp := h.accounts[fromIdx]
	to := h.accounts[toIdx].Address
	frMom, err := h.z.Chain().GetFrontierMomentumStore().GetFrontierMomentum()
	if err != nil {
		panic(err)
	}
	st := h.z.Chain().GetFrontierAccountStore(kp.Address)
	fr, err := st.Frontier()
	if err != nil {
		panic(err)
	}
	prevHash := types.ZeroHash
	height := uint64(1)
	if fr != nil {
		prevHash = fr.Hash
		height = fr.Height + 1
	}
	ab := &nom.AccountBlock{
		Version:              1,
		ChainIdentifier:      h.z.Chain().ChainIdentifier(),
		BlockType:            nom.BlockTypeUserSend,
		PreviousHash:         prevHash,
		Height:               height,
		MomentumAcknowledged: frMom.Identifier(),
		Address:              kp.Address,
		ToAddress:            to,
		Amount:               big.NewInt(0),
		TokenStandard:        types.ZnnTokenStandard,
		Data:                 []byte{},
		FusedPlasma:          fusedReal,
		Difficulty:           diffReal,
		Nonce:                nonce,
	}
	ab.Hash = ab.ComputeHash()
	ab.PublicKey = kp.Public
	ab.Signature = kp.Sign(ab.Hash.Bytes())
	return ab
}

func powDigest64(ab *nom.AccountBlock) uint64 {
	dataHash := pow.GetAccountBlockHash(ab)
	h := types.NewHash(common.JoinBytes(ab.Nonce.Data[:], dataHash.Bytes()))
	return binary.LittleEndian.Uint64(h.Bytes()[:8])
}

func mineNonceMeeting(ab *nom.AccountBlock, legacy bool) (nom.Nonce, uint64) {
	dataHash := pow.GetAccountBlockHash(ab)
	for i := uint64(0); i < 50_000_000; i++ {
		var n nom.Nonce
		binary.LittleEndian.PutUint64(n.Data[:], i)
		ab.Nonce = n
		var ok bool
		if legacy {
			ok = pow.CheckPoWNonceLegacy(ab)
		} else {
			ok = pow.CheckPoWNonce(ab)
		}
		if ok {
			h := types.NewHash(common.JoinBytes(n.Data[:], dataHash.Bytes()))
			d64 := binary.LittleEndian.Uint64(h.Bytes()[:8])
			return n, d64
		}
	}
	panic(fmt.Sprintf("failed to mine deterministic PoW nonce for diff=%d legacy=%v", ab.Difficulty, legacy))
}

func (h *plasmaHarness) doFuse(fromIdx, benIdx int, amountModel uint64) bool {
	kp := h.accounts[fromIdx]
	ben := h.accounts[benIdx].Address
	qsrAmt := modelToQsrBig(amountModel)
	data := definition.ABIPlasma.PackMethodPanic(definition.FuseMethodName, ben)

	tx, err := h.sup.GenerateFromTemplate(&nom.AccountBlock{
		BlockType:     nom.BlockTypeUserSend,
		Address:       kp.Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        qsrAmt,
		Data:          data,
	}, kp.Signer)
	actionStr := fmt.Sprintf("P.Fuse{%dn, %dn, %s}", fromIdx, benIdx, bendNat(amountModel))
	if err != nil {
		h.marks.WriteByte('R')
		h.actions = append(h.actions, actionStr)
		return false
	}
	insert := h.z.Chain().AcquireInsert("bend-h3-fuse")
	err = h.z.Chain().AddAccountBlockTransaction(insert, tx)
	insert.Unlock()
	if err != nil {
		h.marks.WriteByte('R')
		h.actions = append(h.actions, actionStr)
		return false
	}

	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	cr := snapContractReceive(h.z, tx.Block.Hash, nil)
	ok := cr != nil && cr.StatusCode == 1
	if ok {
		h.fusions = append(h.fusions, tx.Block.Hash)
		h.marks.WriteByte('A')
	} else {
		h.marks.WriteByte('R')
	}
	h.actions = append(h.actions, "P.Tick{}", actionStr, "P.Tick{}")
	return ok
}

func (h *plasmaHarness) doCancelFuse(fromIdx, fusionId int, stepIdx int) bool {
	kp := h.accounts[fromIdx]
	fHash := types.NewHash([]byte(fmt.Sprintf("nonexistent-fusion-%d", fusionId)))
	if fusionId < len(h.fusions) {
		fHash = h.fusions[fusionId]
	}
	data := definition.ABIPlasma.PackMethodPanic(definition.CancelFuseMethodName, fHash)
	tx, err := h.sup.GenerateFromTemplate(&nom.AccountBlock{
		BlockType:     nom.BlockTypeUserSend,
		Address:       kp.Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        big.NewInt(0),
		Data:          data,
	}, kp.Signer)
	actionStr := fmt.Sprintf("P.CancelFuse{%dn, %dn}", fromIdx, fusionId)
	if err != nil {
		h.marks.WriteByte('R')
		h.actions = append(h.actions, actionStr)
		return false
	}
	insert := h.z.Chain().AcquireInsert("bend-h3-cancel")
	err = h.z.Chain().AddAccountBlockTransaction(insert, tx)
	insert.Unlock()
	if err != nil {
		h.marks.WriteByte('R')
		h.actions = append(h.actions, actionStr)
		return false
	}

	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	cr := snapContractReceive(h.z, tx.Block.Hash, nil)
	ok := cr != nil && cr.StatusCode == 1
	if ok {
		// Receive the refunded QSR and confirm it cleanly so used[from] returns to 0!
		unr, err := h.ledger.GetUnreceivedBlocksByAddress(kp.Address, 0, 10)
		if err != nil || len(unr.List) != 1 {
			panic(fmt.Sprintf("expected 1 QSR refund block for cancel, got %d err=%v", len(unr.List), err))
		}
		h.z.InsertReceiveBlock(unr.List[0].AccountBlock.Header(), nil, nil, mock.SkipVmChanges)
		h.z.InsertNewMomentum()
		h.marks.WriteByte('A')
		h.actions = append(h.actions, "P.Tick{}", actionStr, "P.Tick{}", "P.Tick{}")
		// Direct check matching node_faults.py regex for cancel-refuse-no-amplification
		h.checks = append(h.checks, fmt.Sprintf("step %d: beneficiary fused plasma after cancel = %v", stepIdx, h.fusedModel()))
	} else {
		h.marks.WriteByte('R')
		h.actions = append(h.actions, "P.Tick{}", actionStr, "P.Tick{}")
	}
	return ok
}

// PoW scaling and honest digest mapping (Medium alignment note):
//   - On-chain, PoW digests are 64-bit unsigned little-endian prefixes of
//     SHA3-256(nonce || GetAccountBlockHash(block)) compared against
//     target = 2^64 - floor(2^64 / diff) (unsigned) or legacy signed-int64 target
//     when diff >= 2^63 (target_legacy(2^63) = 2).
//   - In Bend, 1 model difficulty unit = diffModelScale = 1,575,000 real difficulty
//     (= PoWDifficultyPerPlasma * plasmaModelScale = 1500 * 1050, so pow_rate = 1),
//     and the target space scales proportionally:
//       plasmaPowSpace  = floor(2^64 / 1,575,000) = 11,712,218,459,498
//       plasmaHalfSpace = floor(2^63 / 1,575,000) =  5,856,109,229,749
//       max_diff_dp     = dp.MaxDifficultyForAccountBlock / 1,575,000 = 200,000,000
//   - Every scenario passes the REAL scaled digest `powDigest64(ab) / diffModelScale`
//     derived from the actual block nonce (ZERO synthetic plasmaPowSpace or constant
//     substitutions):
//     * "valid_unsigned": mines a real nonce passing pow.CheckPoWNonce(ab); for
//       diff >= 2, d64 >= 2^64 - 2^64/diffReal implies d64/diffModelScale >=
//       plasmaPowSpace - 1 >= Pow.target(plasmaPowSpace, diffModel).
//     * "valid_legacy": mines a real nonce passing pow.CheckPoWNonceLegacy(ab) for
//       diff = 2^63 (legacy target = 2; Bend Pow.target_legacy(pow_space, half_space,
//       half_space) = 2), asserting real d64/diffModelScale >= 2.
//     * "bad_nonce": selects the first small deterministic nonce whose real hash
//       fails BOTH pow.CheckPoWNonce(ab) AND Bend's Pow.target(plasmaPowSpace, diffModel).
func (h *plasmaHarness) preparePoWDigest(fromIdx int, ab *nom.AccountBlock, diffModel uint64, nonceMode string) uint64 {
	if ab.Difficulty == 0 {
		return 0
	}
	resign := func(n nom.Nonce) {
		ab.Nonce = n
		ab.Hash = ab.ComputeHash()
		ab.PublicKey = h.accounts[fromIdx].Public
		ab.Signature = h.accounts[fromIdx].Sign(ab.Hash.Bytes())
	}
	switch nonceMode {
	case "valid_unsigned":
		n, d64 := mineNonceMeeting(ab, false)
		resign(n)
		return d64 / diffModelScale
	case "valid_legacy":
		n, d64 := mineNonceMeeting(ab, true)
		resign(n)
		digestModel := d64 / diffModelScale
		if digestModel < 2 {
			panic(fmt.Sprintf("mined legacy nonce unexpectedly produced scaled digest %d < 2", digestModel))
		}
		return digestModel
	case "bad_nonce":
		bendTarget := plasmaPowSpace - plasmaPowSpace/diffModel
		for i := uint64(0); i < 10000; i++ {
			var n nom.Nonce
			binary.LittleEndian.PutUint64(n.Data[:], i)
			resign(n)
			if !pow.CheckPoWNonce(ab) {
				d64 := powDigest64(ab)
				digestModel := d64 / diffModelScale
				if digestModel < bendTarget {
					return digestModel
				}
			}
		}
		panic(fmt.Sprintf("failed to find deterministic bad_nonce for diff=%d", ab.Difficulty))
	default:
		panic("unknown nonceMode: " + nonceMode)
	}
}

// doSubmit tests pool admission (verifier.AccountBlock strictPoW=true + supervisor.ApplyBlock).
func (h *plasmaHarness) doSubmit(fromIdx, toIdx int, fusedModel, diffModel uint64, diffRealOverride uint64, nonceMode string) bool {
	fusedReal := fusedModel * plasmaModelScale
	diffReal := diffModel * diffModelScale
	if diffRealOverride != 0 {
		diffReal = diffRealOverride
	}
	ab := h.buildSignedPlainSend(fromIdx, toIdx, fusedReal, diffReal, nom.Nonce{})
	digestModel := h.preparePoWDigest(fromIdx, ab, diffModel, nonceMode)

	actionStr := fmt.Sprintf("P.Submit{%dn, 20n, %s, %s, %s}",
		fromIdx, bendNat(fusedModel), bendNat(diffModel), bendNat(digestModel))
	h.actions = append(h.actions, actionStr)

	// Step 1: verifier.AccountBlock (strictPoW=true, matching pool admission)
	if err := h.ver.AccountBlock(ab); err != nil {
		h.marks.WriteByte('R')
		return false
	}
	// Step 2: supervisor.ApplyBlock (enoughPlasma, AvailablePlasma, MaxPlasma)
	tx, err := h.sup.ApplyBlock(ab)
	if err != nil {
		h.marks.WriteByte('R')
		return false
	}
	insert := h.z.Chain().AcquireInsert("bend-h3-submit")
	err = h.z.Chain().AddAccountBlockTransaction(insert, tx)
	insert.Unlock()
	if err != nil {
		h.marks.WriteByte('R')
		return false
	}
	h.marks.WriteByte('A')
	return true
}

// doConfirm tests standalone in-momentum verification:
//   - Pre-spork: supervisor.ApplyBlockInMomentum (verifier.AccountBlockInMomentum strictPoW=false + vm.enoughPlasma)
//   - Post-spork: supervisor.ApplyBlockInMomentum followed by REAL verifier.Momentum(detailed)
//     against a stateless candidate DetailedMomentum extending the frontier momentum (so
//     verifier/momentum.go's dp.ValidPrice & MaxBasePlasmaInMomentum checks execute directly
//     without mutating chain state, matching Bend's stateless Step.confirm).
func (h *plasmaHarness) doConfirm(fromIdx, toIdx int, fusedModel, diffModel uint64, diffRealOverride uint64, nonceMode string) bool {
	fusedReal := fusedModel * plasmaModelScale
	diffReal := diffModel * diffModelScale
	if diffRealOverride != 0 {
		diffReal = diffRealOverride
	}
	ab := h.buildSignedPlainSend(fromIdx, toIdx, fusedReal, diffReal, nom.Nonce{})
	digestModel := h.preparePoWDigest(fromIdx, ab, diffModel, nonceMode)

	actionStr := fmt.Sprintf("P.Confirm{%dn, 20n, %s, %s, %s}",
		fromIdx, bendNat(fusedModel), bendNat(diffModel), bendNat(digestModel))
	h.actions = append(h.actions, actionStr)

	// Step 1: supervisor.ApplyBlockInMomentum (AccountBlockInMomentum strictPoW=false + enoughPlasma)
	tx, err := h.sup.ApplyBlockInMomentum(ab, h.frontierHeight()+1)
	if err != nil {
		h.marks.WriteByte('R')
		return false
	}
	// Step 2: Post-DynamicPlasmaSpork, verify a real candidate DetailedMomentum via verifier.Momentum
	// so verifier/momentum.go (plasma.ValidPrice, MaxBasePlasmaInMomentum, Next*Price) executes directly.
	if h.sporkEnforced() {
		ms := h.z.Chain().GetFrontierMomentumStore()
		fm, err := ms.GetFrontierMomentum()
		if err != nil {
			panic(err)
		}
		cfg, err := ms.GetPlasmaVariables()
		if err != nil {
			panic(err)
		}
		dpp := dp.NewDynamicPlasma(fm, cfg)
		bp := dpp.ComputeBasePlasma(tx.Block)
		hdr := tx.Block.Header()
		candMom := &nom.Momentum{
			Version:         nom.DynamicPlasmaMomentumVersion,
			ChainIdentifier: h.z.Chain().ChainIdentifier(),
			Height:          fm.Height + 1,
			PreviousHash:    fm.Hash,
			TimestampUnix:   fm.TimestampUnix + 10,
			Content:         nom.MomentumContent{&hdr},
			NextFusionPrice: dpp.NextFusionPrice(bp.Fusion),
			NextWorkPrice:   dpp.NextWorkPrice(bp.Pow),
		}
		candMom.EnsureCache()
		detailed := &nom.DetailedMomentum{
			Momentum:      candMom,
			AccountBlocks: []*nom.AccountBlock{tx.Block},
		}
		if err := h.ver.Momentum(detailed); err != nil {
			h.marks.WriteByte('R')
			return false
		}
	}
	h.marks.WriteByte('A')
	return true
}

func (h *plasmaHarness) doActivateSpork(callerIdx int) bool {
	kp := h.accounts[callerIdx]
	data := definition.ABISpork.PackMethodPanic(definition.SporkActivateMethodName, h.sporkId)
	actionStr := fmt.Sprintf("P.ActivateSpork{%dn}", callerIdx)
	tx, err := h.sup.GenerateFromTemplate(&nom.AccountBlock{
		BlockType:     nom.BlockTypeUserSend,
		Address:       kp.Address,
		ToAddress:     types.SporkContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        big.NewInt(0),
		Data:          data,
	}, kp.Signer)
	if err != nil {
		h.marks.WriteByte('R')
		h.actions = append(h.actions, actionStr)
		return false
	}
	insert := h.z.Chain().AcquireInsert("bend-h3-spork")
	err = h.z.Chain().AddAccountBlockTransaction(insert, tx)
	insert.Unlock()
	if err != nil {
		h.marks.WriteByte('R')
		h.actions = append(h.actions, actionStr)
		return false
	}
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	cr := snapContractReceive(h.z, tx.Block.Hash, nil)
	ok := cr != nil && cr.StatusCode == 1
	if ok {
		types.DynamicPlasmaSpork.SporkId = h.sporkId
		types.ImplementedSporksMap[h.sporkId] = true
		h.marks.WriteByte('A')
	} else {
		h.marks.WriteByte('R')
	}
	h.actions = append(h.actions, "P.Tick{}", actionStr, "P.Tick{}")
	return ok
}

func runPlasmaZeroPlasma() BendTraceScenario {
	defer snapshotBendGlobals()()
	h := newPlasmaHarness("zero-plasma", 4)
	defer h.z.StopPanic()

	params := plasmaParamsSpec{
		maxFusedAcc:  constants.MaxFusionPlasmaForAccount / plasmaModelScale, // 10_000
		fuseExpiry:   4,
		maxBaseInMom: definition.DefaultMaxBasePlasmaInMomentum / plasmaModelScale,
		fusedTarget:  definition.DefaultFusedPlasmaTarget / plasmaModelScale,
		powTarget:    definition.DefaultPowPlasmaTarget / plasmaModelScale,
		maxPct:       uint64(definition.DefaultMaxPriceChangePercent),
		priceDenom:   uint64(definition.DefaultPriceChangeDenominator),
		sporkAdmin:   0,
		sporkDelay:   constants.SporkMinHeightDelay,
	}
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{False{}, 0n}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.frontierHeight()), params.bend())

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
		FaultHook:    "plasma-zero-accepted",
		Description:  "Refuses zero-plasma & unbacked-fusion sends, accepts after 10 QSR fusion, enforces uncommitted used plasma until Tick releases it.",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

func runPlasmaCancelNoAmplification() BendTraceScenario {
	defer snapshotBendGlobals()()
	h := newPlasmaHarness("cancel-refuse-no-amplification", 4)
	defer h.z.StopPanic()

	params := plasmaParamsSpec{
		maxFusedAcc:  constants.MaxFusionPlasmaForAccount / plasmaModelScale, // 10_000
		fuseExpiry:   4,
		maxBaseInMom: definition.DefaultMaxBasePlasmaInMomentum / plasmaModelScale,
		fusedTarget:  definition.DefaultFusedPlasmaTarget / plasmaModelScale,
		powTarget:    definition.DefaultPowPlasmaTarget / plasmaModelScale,
		maxPct:       uint64(definition.DefaultMaxPriceChangePercent),
		priceDenom:   uint64(definition.DefaultPriceChangeDenominator),
		sporkAdmin:   0,
		sporkDelay:   constants.SporkMinHeightDelay,
	}
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{False{}, 0n}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.frontierHeight()), params.bend())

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
		FaultHook:    "plasma-cancel-keeps-fused",
		Description:  "Enforces Fuse min (10 QSR) & unit (1 QSR), early & non-owner CancelFuse refusals, owner cancel debiting beneficiary fused plasma to 0, repeat cancel refusal, and post-cancel Submit refusal.",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

func runPlasmaPostSporkPowCap() BendTraceScenario {
	defer snapshotBendGlobals()()
	h := newPlasmaHarness("post-spork-pow-cap", 4)
	defer h.z.StopPanic()

	// Setup: Spork creates (but does NOT yet activate) the dynamic-plasma spork so ActivateSpork maps 1:1,
	// and fuses 10 QSR (21,000 plasma = 20 model) to User7 so hybrid fused+PoW Confirm tests real mined PoW.
	createSend := h.z.InsertSendBlock(&nom.AccountBlock{
		Address:   g.Spork.Address,
		ToAddress: types.SporkContract,
		Data:      definition.ABISpork.PackMethodPanic(definition.SporkCreateMethodName, "dynamic-plasma", "Enable Dynamic Plasma"),
	}, nil, mock.SkipVmChanges)
	h.z.InsertSendBlock(&nom.AccountBlock{
		Address:       g.Spork.Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        big.NewInt(10 * g.Zexp),
		Data:          definition.ABIPlasma.PackMethodPanic(definition.FuseMethodName, g.User7.Address),
	}, nil, mock.SkipVmChanges)
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	h.sporkId = createSend.Hash

	params := plasmaParamsSpec{
		maxFusedAcc:  constants.MaxFusionPlasmaForAccount / plasmaModelScale, // 10_000
		fuseExpiry:   4,
		maxBaseInMom: definition.DefaultMaxBasePlasmaInMomentum / plasmaModelScale,
		fusedTarget:  definition.DefaultFusedPlasmaTarget / plasmaModelScale,
		powTarget:    definition.DefaultPowPlasmaTarget / plasmaModelScale,
		maxPct:       uint64(definition.DefaultMaxPriceChangePercent),
		priceDenom:   uint64(definition.DefaultPriceChangeDenominator),
		sporkAdmin:   0,
		sporkDelay:   constants.SporkMinHeightDelay,
	}
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{False{}, 0n}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.frontierHeight()), params.bend())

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
	// 8. Post-spork Confirm with diff = dp.MaxDifficultyForAccountBlock + 1,575,000 (real unmined nonce) -> R
	h.doConfirm(2, 1, 0, dp.MaxDifficultyForAccountBlock/diffModelScale+1, dp.MaxDifficultyForAccountBlock+diffModelScale, "bad_nonce")
	// 9. Post-spork Confirm with valid hybrid fused=18 (18,900) + diff=2 (3,150,000 -> 2,100 PoW plasma) but bad nonce -> R
	h.doConfirm(2, 1, 18, 2, 0, "bad_nonce")
	// 10. Post-spork Confirm with valid hybrid fused=18 + diff=2 (3,150,000) and mined nonce -> A
	h.doConfirm(2, 1, 18, 2, 0, "valid_unsigned")
	// 11. Duplicate ActivateSpork after already active -> R
	h.doActivateSpork(0)

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "post-spork-pow-cap",
		FaultHook:    "plasma-post-spork-no-pow-cap",
		Description:  "Tests unauthorized spork refusal, PR #346 strict pool cap vs pre-spork legacy 2^63 replay, spork activation + 6-momentum delay, post-spork 2^63 & MaxDifficulty rejection, bad vs valid nonce, and duplicate activation refusal.",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

func runPlasmaDpMultiplier() BendTraceScenario {
	defer snapshotBendGlobals()()
	h := newPlasmaHarness("dp-multiplier", 4)
	defer h.z.StopPanic()

	// Setup: Activate DynamicPlasmaSpork, fuse 50 QSR (105,000 plasma = 100 model) to User6 & User7,
	// and call SetVariables(210000, 10500, 10500, 50, 1) so 1 send block (21000 = 2x target) ramps price +50%/momentum.
	_, enf := activateSporkHelper(h.z, types.DynamicPlasmaSpork, "dynamic-plasma", "Enable Dynamic Plasma")
	for _, ben := range []types.Address{g.User6.Address, g.User7.Address} {
		h.z.InsertSendBlock(&nom.AccountBlock{
			Address:       g.Spork.Address,
			ToAddress:     types.PlasmaContract,
			TokenStandard: types.QsrTokenStandard,
			Amount:        big.NewInt(50 * g.Zexp),
			Data:          definition.ABIPlasma.PackMethodPanic(definition.FuseMethodName, ben),
		}, nil, mock.SkipVmChanges)
	}
	h.z.InsertSendBlock(&nom.AccountBlock{
		Address:   g.Spork.Address,
		ToAddress: types.PlasmaContract,
		Data: definition.ABIPlasma.PackMethodPanic(definition.SetVariablesMethodName,
			uint64(210_000), uint64(10_500), uint64(10_500), uint8(50), uint8(1)),
	}, nil, mock.SkipVmChanges)
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	fp0, wp0 := h.frontierPrices()
	if fp0 != 1000 || wp0 != 1000 {
		panic(fmt.Sprintf("expected clean 1000/1000 prices at dp-multiplier start, got %d/%d", fp0, wp0))
	}

	params := plasmaParamsSpec{
		maxFusedAcc:  dp.MaxFusionPlasmaForAccount / plasmaModelScale, // 200_000_000 post-spork
		fuseExpiry:   4,
		maxBaseInMom: 210_000 / plasmaModelScale, // 200
		fusedTarget:  10_500 / plasmaModelScale,  // 10
		powTarget:    10_500 / plasmaModelScale,  // 10
		maxPct:       50,
		priceDenom:   1,
		sporkAdmin:   0,
		sporkDelay:   constants.SporkMinHeightDelay,
	}
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{True{}, %s}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.frontierHeight()), bendNat(enf), params.bend())

	// 1. User7 submits 1x block (20) at fp=1000 -> A; Tick confirms it & ramps fp: 1000 -> 1500
	h.doSubmit(2, 1, 20, 0, 0, "")
	h.tick()
	// 2. User7 submits 2x block (40) at fp=1500 -> A; Tick confirms it & ramps fp: 1500 -> 2250
	h.doSubmit(2, 1, 40, 0, 0, "")
	h.tick()
	// 3. At fp=2250: User6 submits UNDERPRICED 1x block (20) -> Submit accepts into pool (used[1]=20, pending=1)
	h.doSubmit(1, 2, 20, 0, 0, "")
	// 4. Tick does NOT include User6's underpriced block! used[1] stays 20, pending stays 1 (H2!), fp decays 2250 -> 1125
	h.tick()
	// 5. At fp=1125: direct Confirm of underpriced 1x block (20) via real verifier.Momentum -> R (catches plasma-dp-price-skipped!)
	h.doConfirm(2, 1, 20, 0, 0, "")
	// 6. At fp=1125: User7 submits 2x block (40) -> A (used[2]=40, pending=2)
	h.doSubmit(2, 1, 40, 0, 0, "")
	// 7. Tick confirms User7's 2x block (used[2] -> 0), keeps User6's underpriced block pending (used[1]=20, pending=1), ramps fp: 1125 -> 1687
	h.tick()

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "dp-multiplier",
		FaultHook:    "plasma-dp-price-skipped",
		Description:  "Ramps Dynamic Plasma fusion_price via SetVariables (1000->1500->2250), proves H2 pool admission keeping used[1]=20 & pending=1 across Tick when underpriced (2250->1125), rejects underpriced Confirm via real verifier.Momentum, and confirms 2x block releasing used[2] while ramping price (1125->1687).",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

func setupPostDpHarness(name string) (*plasmaHarness, string) {
	h := newPlasmaHarness(name, 4)
	_, enf := activateSporkHelper(h.z, types.DynamicPlasmaSpork, "dynamic-plasma", "Enable Dynamic Plasma")
	for _, ben := range []types.Address{g.User6.Address, g.User7.Address} {
		h.z.InsertSendBlock(&nom.AccountBlock{
			Address:       g.Spork.Address,
			ToAddress:     types.PlasmaContract,
			TokenStandard: types.QsrTokenStandard,
			Amount:        big.NewInt(50 * g.Zexp),
			Data:          definition.ABIPlasma.PackMethodPanic(definition.FuseMethodName, ben),
		}, nil, mock.SkipVmChanges)
	}
	h.z.InsertSendBlock(&nom.AccountBlock{
		Address:   g.Spork.Address,
		ToAddress: types.PlasmaContract,
		Data: definition.ABIPlasma.PackMethodPanic(definition.SetVariablesMethodName,
			uint64(210_000), uint64(10_500), uint64(10_500), uint8(50), uint8(1)),
	}, nil, mock.SkipVmChanges)
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	h.z.InsertNewMomentum()
	fp0, wp0 := h.frontierPrices()
	if fp0 != 1000 || wp0 != 1000 {
		panic(fmt.Sprintf("expected clean 1000/1000 prices at %s start, got %d/%d", name, fp0, wp0))
	}

	params := plasmaParamsSpec{
		maxFusedAcc:  dp.MaxFusionPlasmaForAccount / plasmaModelScale,
		fuseExpiry:   4,
		maxBaseInMom: 210_000 / plasmaModelScale,
		fusedTarget:  10_500 / plasmaModelScale,
		powTarget:    10_500 / plasmaModelScale,
		maxPct:       50,
		priceDenom:   1,
		sporkAdmin:   0,
		sporkDelay:   constants.SporkMinHeightDelay,
	}
	initState := fmt.Sprintf("P.State{%s, %s, [0n, 0n, 0n], Nil{}, Nil{}, %s, 0n, P.Spork{True{}, %s}, P.Prices{1000n, 1000n, 1000n}, 0n, 0n, %s}",
		bendNatList(h.qsrBalancesModel()), bendNatList(h.fusedModel()), bendNat(h.frontierHeight()), bendNat(enf), params.bend())
	return h, initState
}

// Blocker 2(a): Same-account skip parity (pillar/content_selector.go:325-335 vs plasma.bend Select.blocks).
func runPlasmaSameAccountSkip() BendTraceScenario {
	defer snapshotBendGlobals()()
	h, initState := setupPostDpHarness("same-account-skip")
	defer h.z.StopPanic()

	// 1. Ramp fusion_price: 1000 -> 1500 -> 2250
	h.doSubmit(2, 1, 20, 0, 0, "")
	h.tick()
	h.doSubmit(2, 1, 40, 0, 0, "")
	h.tick()
	// 2. At fp=2250: User6 submits UNDERPRICED 1x block (height H, 20) -> A (used[1]=20, pending=1)
	h.doSubmit(1, 2, 20, 0, 0, "")
	// 3. At fp=2250: SAME ACCOUNT User6 submits WELL-PRICED 3x block (height H+1, 60 >= 45) -> A (used[1]=80, pending=2)
	h.doSubmit(1, 2, 60, 0, 0, "")
	// 4. At fp=2250: OTHER ACCOUNT User7 submits WELL-PRICED 3x block (60) -> A (used[2]=60, pending=3)
	h.doSubmit(2, 1, 60, 0, 0, "")
	// 5. Tick: skips BOTH User6 blocks (preventing height gap: used[1]=80, pending=2), confirms User7 (used[2]->0, fp: 2250->3375)!
	h.tick()

	return BendTraceScenario{
		Rule:         "plasma",
		Name:         "same-account-skip",
		FaultHook:    "",
		Description:  "Blocker 2(a): Under elevated fusion_price=2250, User6 submits an underpriced 1x block followed by a well-priced 3x block from the same account while User7 submits a well-priced 3x block; Tick skips BOTH User6 blocks (no height gap, used[1]=80, pending=2) and confirms User7 (used[2]=0, fp=3375).",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

// Blocker 2(b): Accepted post-spork Confirm followed by Tick (stateless Confirm parity).
func runPlasmaConfirmThenTick() BendTraceScenario {
	defer snapshotBendGlobals()()
	h, initState := setupPostDpHarness("confirm-then-tick")
	defer h.z.StopPanic()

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
		FaultHook:    "",
		Description:  "Blocker 2(b): Accepted post-spork Confirm validated via real verifier.Momentum followed immediately by Tick at both fp=1000 and fp=1500, proving stateless Confirm never mutates pending, used, or Tick's momentum pricing (fp decays 1500->1000).",
		Scaling:      map[string]interface{}{"plasma_scale": plasmaModelScale, "qsr_to_model": "qsr * 2 / 1e8", "diff_scale": diffModelScale},
		BendState:    initState,
		BendActions:  h.actions,
		NodeLine:     h.nodeLine(),
		DirectChecks: h.checks,
	}
}

// =====================================================================
// Suite 2: Rewards Differential Scenarios (rewards/trace.bend vs go-zenon)
// =====================================================================
const znnModelUnit int64 = 500 * g.Zexp // 500 ZNN = 50,000,000,000 base units

func znnBigToModel(znn *big.Int) uint64 {
	unit := big.NewInt(znnModelUnit)
	q, rem := new(big.Int).QuoRem(znn, unit, new(big.Int))
	if rem.Sign() != 0 {
		panic(fmt.Sprintf("ZNN balance %s not a multiple of 500 ZNN", znn.String()))
	}
	return q.Uint64()
}

type rewardsHarness struct {
	z           mock.MockZenon
	sup         *vm.Supervisor
	ledger      *api.LedgerApi
	pillarAPI   *embedded.PillarApi
	sentinelAPI *embedded.SentinelApi
	stakeAPI    *embedded.StakeApi
	accounts    []*wallet.KeyPair
	pillarNames []string // entity id -> pillar name (for roles Pillar)
	payouts     []uint64 // cumulative collected reward deposits per account (ZNN for Pillar/Sentinel, QSR for Stake)
	curEpoch    uint64
	marks       strings.Builder
	actions     []string
	checks      []string
}

func newRewardsHarness(name string, accounts []*wallet.KeyPair) *rewardsHarness {
	constants.RewardTimeLimit = 0
	constants.UpdateMinNumMomentums = 1
	types.EmbeddedWUpdate = nil // explicit per-contract Update calls
	ot := newOracleT("bend_rewards_" + name)
	z := mock.NewMockZenonWithCustomEpochDuration(ot, time.Hour)
	return &rewardsHarness{
		z:           z,
		sup:         vm.NewSupervisor(z.Chain(), z.Consensus()),
		ledger:      api.NewLedgerApi(z),
		pillarAPI:   embedded.NewPillarApi(z, true),
		sentinelAPI: embedded.NewSentinelApi(z),
		stakeAPI:    embedded.NewStakeApi(z),
		accounts:    accounts,
		pillarNames: []string{g.Pillar1Name, g.Pillar2Name, g.Pillar3Name},
		payouts:     make([]uint64, len(accounts)),
	}
}

func (r *rewardsHarness) znnModel() []uint64 {
	out := make([]uint64, len(r.accounts))
	for i, kp := range r.accounts {
		bal, err := r.z.Chain().GetFrontierAccountStore(kp.Address).GetBalance(types.ZnnTokenStandard)
		if err != nil {
			panic(err)
		}
		out[i] = znnBigToModel(bal)
	}
	return out
}

func (r *rewardsHarness) totalDelegatedModel() uint64 {
	var total uint64
	znns := r.znnModel()
	for i, kp := range r.accounts {
		del, err := r.pillarAPI.GetDelegatedPillar(kp.Address)
		if err != nil {
			panic(err)
		}
		if del != nil && del.Name != "" {
			total += znns[i]
		}
	}
	return total
}

func (r *rewardsHarness) contractSettledEpochCount(contract types.Address) uint64 {
	_, ctx, err := api.GetFrontierContext(r.z.Chain(), contract)
	if err != nil {
		panic(err)
	}
	le, err := definition.GetLastEpochUpdate(ctx.Storage())
	if err != nil {
		panic(err)
	}
	// LastEpoch is -1 before any epoch settled -> count = LastEpoch + 1
	return uint64(le.LastEpoch + 1)
}

func (r *rewardsHarness) pillarDeps() []uint64 {
	out := make([]uint64, len(r.accounts))
	for i, kp := range r.accounts {
		dep, err := r.pillarAPI.GetUncollectedReward(kp.Address)
		if err != nil {
			panic(err)
		}
		out[i] = dep.Znn.Uint64()
	}
	return out
}

func (r *rewardsHarness) sentinelDeps() []uint64 {
	out := make([]uint64, len(r.accounts))
	for i, kp := range r.accounts {
		dep, err := r.sentinelAPI.GetUncollectedReward(kp.Address)
		if err != nil {
			panic(err)
		}
		out[i] = dep.Znn.Uint64()
	}
	return out
}

func (r *rewardsHarness) stakeDeps() []uint64 {
	out := make([]uint64, len(r.accounts))
	for i, kp := range r.accounts {
		dep, err := r.stakeAPI.GetUncollectedReward(kp.Address)
		if err != nil {
			panic(err)
		}
		out[i] = dep.Qsr.Uint64()
	}
	return out
}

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
	kp := r.accounts[callerIdx]
	tx, err := r.sup.GenerateFromTemplate(&nom.AccountBlock{
		BlockType:     nom.BlockTypeUserSend,
		Address:       kp.Address,
		ToAddress:     contract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        big.NewInt(0),
		Data:          data,
	}, kp.Signer)
	if err != nil {
		return false
	}
	insert := r.z.Chain().AcquireInsert("bend-h3-rewards")
	err = r.z.Chain().AddAccountBlockTransaction(insert, tx)
	insert.Unlock()
	if err != nil {
		return false
	}
	r.z.InsertNewMomentum()
	r.z.InsertNewMomentum()
	cr := snapContractReceive(r.z, tx.Block.Hash, nil)
	return cr != nil && cr.StatusCode == 1
}

func (r *rewardsHarness) doDelegate(backerIdx, pillarId int) {
	pName := fmt.Sprintf("nonexistent-pillar-%d", pillarId)
	if pillarId < len(r.pillarNames) {
		pName = r.pillarNames[pillarId]
	}
	ok := r.callContract(backerIdx, types.PillarContract, definition.ABIPillars.PackMethodPanic(definition.DelegateMethodName, pName))
	if ok {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.Delegate{%dn, %dn}", backerIdx, pillarId))
}

func (r *rewardsHarness) doUndelegate(backerIdx int) {
	ok := r.callContract(backerIdx, types.PillarContract, definition.ABIPillars.PackMethodPanic(definition.UndelegateMethodName))
	if ok {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.Undelegate{%dn}", backerIdx))
}

func (r *rewardsHarness) doUpdatePillar(pillarId, callerIdx int, giveBlock, giveDel uint8) {
	pName := r.pillarNames[pillarId]
	// Keep existing producer & reward addresses
	pInfo, err := r.pillarAPI.GetByName(pName)
	if err != nil || pInfo == nil {
		panic(fmt.Sprintf("pillar %s not found: %v", pName, err))
	}
	ok := r.callContract(callerIdx, types.PillarContract, definition.ABIPillars.PackMethodPanic(
		definition.UpdatePillarMethodName, pName, pInfo.BlockProducingAddress, pInfo.RewardWithdrawAddress, giveBlock, giveDel))
	if ok {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.UpdatePillar{%dn, %dn, %dn, %dn}", pillarId, callerIdx, giveBlock, giveDel))
}

func (r *rewardsHarness) doRevokeSentinel(entityId, callerIdx int) {
	ok := r.callContract(callerIdx, types.SentinelContract, definition.ABISentinel.PackMethodPanic(definition.RevokeSentinelMethodName))
	if ok {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.Revoke{%dn, %dn}", entityId, callerIdx))
}

// doAdvanceEpoch advances momentums cleanly past the end of r.curEpoch (360 momentums per 1-hour epoch).
func (r *rewardsHarness) doAdvanceEpoch() {
	r.curEpoch++
	targetHeight := r.curEpoch*360 + 2
	r.z.InsertMomentumsTo(targetHeight)
	r.marks.WriteByte('A')
	r.actions = append(r.actions, "R.AdvanceEpoch{}")
}

func (r *rewardsHarness) doSettlePillar(blockBudget, delBudget uint64) {
	ok := r.callContract(3, types.PillarContract, definition.ABIPillars.PackMethodPanic(definition.UpdateMethodName))
	if ok {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.SettlePillar{%s, %s}", bendNat(blockBudget), bendNat(delBudget)))
}

func (r *rewardsHarness) doSettleSentinel(budget uint64) {
	ok := r.callContract(3, types.SentinelContract, definition.ABISentinel.PackMethodPanic(definition.UpdateMethodName))
	if ok {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.SettleSentinel{%s}", bendNat(budget)))
}

func (r *rewardsHarness) doSettleStake(budget uint64) {
	ok := r.callContract(3, types.StakeContract, definition.ABIStake.PackMethodPanic(definition.UpdateMethodName))
	if ok {
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.SettleStake{%s}", bendNat(budget)))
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
	ok := r.callContract(accIdx, contract, definition.ABICommon.PackMethodPanic(definition.CollectRewardMethodName))
	if ok {
		// Wait for Token.Mint descendant to confirm (do NOT auto-receive into user ZNN balance
		// so account ZNN delegation weights remain unchanged during the rewards trace — payouts tracks claimed rewards!)
		r.z.InsertNewMomentum()
		r.z.InsertNewMomentum()
		r.payouts[accIdx] += before
		r.marks.WriteByte('A')
	} else {
		r.marks.WriteByte('R')
	}
	r.actions = append(r.actions, fmt.Sprintf("R.Collect{R.%s{}, %dn}", role, accIdx))
}

func defaultMockDelsBend() string {
	return "[R.Delegation{0n, 0n}, R.Delegation{1n, 1n}, R.Delegation{2n, 2n}, R.Delegation{3n, 0n}, R.Delegation{4n, 0n}, R.Delegation{5n, 1n}, R.Delegation{6n, 2n}, R.Delegation{7n, 2n}]"
}

func mockPillarEntitiesBend(p0Prod, p0Exp uint64) string {
	return fmt.Sprintf("R.Entity{0n, R.Pillar{}, 0n, True{}, None{}, True{}, %dn, %dn, 0n, 0n, 0n, 100n}, R.Entity{1n, R.Pillar{}, 1n, True{}, None{}, True{}, 120n, 120n, 0n, 0n, 0n, 100n}, R.Entity{2n, R.Pillar{}, 2n, True{}, None{}, True{}, 120n, 120n, 0n, 0n, 0n, 100n}",
		p0Prod, p0Exp)
}

func pillarBudgetsForTotalBlocks(totalProduced, totalExpected uint64) (uint64, uint64) {
	delPerMom, prodPerMom := constants.PillarRewardPerMomentum(0)
	return prodPerMom.Uint64() * totalProduced, delPerMom.Uint64() * totalExpected
}

func runRewardsDelegationConservation() BendTraceScenario {
	defer snapshotBendGlobals()()
	accounts := []*wallet.KeyPair{g.Pillar1, g.Pillar2, g.Pillar3, g.User1, g.User2, g.User3, g.User4, g.User5}
	r := newRewardsHarness("delegation-conservation", accounts)
	defer r.z.StopPanic()

	// Epoch 0: Pillar1 produces 119/120 (M3.3!), Pillar2 120/120, Pillar3 120/120 (totalProduced=359, totalExpected=360)
	bb0, db0 := pillarBudgetsForTotalBlocks(359, 360)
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
		FaultHook:    "rewards-undelegate-keeps-del",
		Description:  "Closes epoch 0, undelegates User1 (testing repeat Undelegate refusal), settles epoch 0 via H1.2 snapshot with M3.3 119/120 scaling paying User1 even after undelegation, then re-delegates to Pillar2 and refuses unknown pillar.",
		Scaling:      map[string]interface{}{"znn_unit": znnModelUnit, "reward_unit": 1},
		BendState:    initState,
		BendActions:  r.actions,
		NodeLine:     r.nodeLine(),
		DirectChecks: r.checks,
	}
}

func runRewardsDoubleClaim() BendTraceScenario {
	defer snapshotBendGlobals()()
	constants.StakeTimeUnitSec = 600
	constants.StakeTimeMinSec = 600
	constants.StakeTimeMaxSec = 7200

	// Account 8 (Pillar4) is undelegated at genesis with 0 Pillar/Stake deposits, enabling empty Collect
	// refusal testing WITHOUT calling CollectReward during setup (so a process-wide rewards-double-claim
	// fault cannot perturb initial state!).
	accounts := []*wallet.KeyPair{g.Pillar1, g.Pillar2, g.Pillar3, g.User1, g.User2, g.User3, g.User4, g.User5, g.Pillar4}
	r := newRewardsHarness("double-claim", accounts)
	defer r.z.StopPanic()

	// Setup: User1 stakes 500 ZNN (= 1 znnModelUnit, leaving User1 with 11,500 ZNN = 23 units) for 7200s (2 epochs),
	// then advance past epoch 0 and settle epoch 0 (NO CollectReward in setup!). Initial epoch-0 deposits are
	// captured directly into Bend's initial Deposits state so User1 starts epoch 1 with constant 23 ZNN across all 12 ticks.
	stakeSend := r.z.InsertSendBlock(&nom.AccountBlock{
		Address:       g.User1.Address,
		ToAddress:     types.StakeContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        big.NewInt(znnModelUnit),
		Data:          definition.ABIStake.PackMethodPanic(definition.StakeMethodName, int64(7200)),
	}, nil, mock.SkipVmChanges)
	r.z.InsertNewMomentum()
	r.z.InsertNewMomentum()
	if cr := snapContractReceive(r.z, stakeSend.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to create stake in double-claim setup")
	}
	r.z.InsertMomentumsTo(362)
	r.callContract(3, types.PillarContract, definition.ABIPillars.PackMethodPanic(definition.UpdateMethodName))
	r.callContract(3, types.SentinelContract, definition.ABISentinel.PackMethodPanic(definition.UpdateMethodName))
	r.callContract(3, types.StakeContract, definition.ABIStake.PackMethodPanic(definition.UpdateMethodName))
	r.curEpoch = 1

	bb, db := pillarBudgetsForTotalBlocks(360, 360)
	stakeBudget := constants.StakeQsrRewardPerEpoch(1).Uint64()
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
		FaultHook:    "rewards-double-claim",
		Description:  "Tests empty Collect refusal (without calling CollectReward in setup), settles Pillar & Stake for epoch 1, verifies H1.3 per-contract deposit isolation on Pillar Collect, and rejects repeat Collect on both Pillar and Stake.",
		Scaling:      map[string]interface{}{"znn_unit": znnModelUnit, "reward_unit": 1},
		BendState:    initState,
		BendActions:  r.actions,
		NodeLine:     r.nodeLine(),
		DirectChecks: r.checks,
	}
}

func runRewardsRevokedGetsZero() BendTraceScenario {
	defer snapshotBendGlobals()()
	// Lock=40s, Revoke=40s (period 80s): both 3560%80==40 and 3240%80==40 hit revoke window!
	constants.SentinelLockTimeWindow = 40
	constants.SentinelRevokeTimeWindow = 40

	accounts := []*wallet.KeyPair{g.Pillar1, g.Pillar2, g.Pillar3, g.User1, g.User2, g.User3, g.User4, g.User5, g.Pillar4, g.Pillar5}
	r := newRewardsHarness("revoked-gets-zero", accounts)
	defer r.z.StopPanic()

	// Setup: Activate EpochRewardTermsSpork (M3.2) in epoch 0, deposit QSR for Pillar4 & Pillar5 Sentinels,
	// advance past epoch 0 and settle epoch 0 so trace starts cleanly at epoch 1 (120/120 for all 3 pillars).
	activateSporkHelper(r.z, types.EpochRewardTermsSpork, "epoch-reward-terms", "Schedule Pillar split changes for next epoch")
	for _, kp := range []*wallet.KeyPair{g.Pillar4, g.Pillar5} {
		r.z.InsertSendBlock(&nom.AccountBlock{
			Address:       kp.Address,
			ToAddress:     types.SentinelContract,
			TokenStandard: types.QsrTokenStandard,
			Amount:        new(big.Int).Set(constants.SentinelQsrDepositAmount),
			Data:          definition.ABISentinel.PackMethodPanic(definition.DepositQsrMethodName),
		}, nil, mock.SkipVmChanges)
	}
	r.z.InsertNewMomentum()
	r.z.InsertNewMomentum()

	// Settle epoch 0 and collect Pillar/Stake/Sentinel epoch-0 baseline? No, simpler: leave epoch-0 deposits
	// settled & capture them as initial pdeps in Bend State!
	r.z.InsertMomentumsTo(362)
	r.callContract(3, types.PillarContract, definition.ABIPillars.PackMethodPanic(definition.UpdateMethodName))
	r.callContract(3, types.SentinelContract, definition.ABISentinel.PackMethodPanic(definition.UpdateMethodName))
	r.callContract(3, types.StakeContract, definition.ABIStake.PackMethodPanic(definition.UpdateMethodName))
	r.curEpoch = 1

	// Register Pillar4 Sentinel early in epoch 1 (confirmed at height 367 -> t = 1000003660, active_secs in ep 1 = 3540 -> 98.3% > 90%)
	reg4 := r.z.InsertSendBlock(&nom.AccountBlock{
		Address:       g.Pillar4.Address,
		ToAddress:     types.SentinelContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        new(big.Int).Set(constants.SentinelZnnRegisterAmount),
		Data:          definition.ABISentinel.PackMethodPanic(definition.RegisterSentinelMethodName),
	}, nil, mock.SkipVmChanges)
	r.z.InsertNewMomentum()
	r.z.InsertNewMomentum()
	if cr := snapContractReceive(r.z, reg4.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to register Pillar4 sentinel")
	}

	// Register Pillar5 Sentinel at EXACT 90.0% cutoff: epoch 1 is [1000003600, 1000007200].
	// Send at height 396 -> ReceiveBlock runs at height 397 (t = 1000000000 + 396*10 = 1000003960 = 1000003600 + 360).
	// active_secs = 1000007200 - 1000003960 = 3240 == 90.0% of 3600 -> FAILS strict >90% (M3.1)!
	r.z.InsertMomentumsTo(396)
	reg5 := r.z.InsertSendBlock(&nom.AccountBlock{
		Address:       g.Pillar5.Address,
		ToAddress:     types.SentinelContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        new(big.Int).Set(constants.SentinelZnnRegisterAmount),
		Data:          definition.ABISentinel.PackMethodPanic(definition.RegisterSentinelMethodName),
	}, nil, mock.SkipVmChanges)
	r.z.InsertNewMomentum()
	r.z.InsertNewMomentum()
	if cr := snapContractReceive(r.z, reg5.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to register Pillar5 sentinel")
	}
	// Verify Pillar5's exact RegistrationTimestamp == 1000003960
	s5Info, err := r.sentinelAPI.GetByOwner(g.Pillar5.Address)
	if err != nil || s5Info == nil || s5Info.RegistrationTimestamp != 1000003960 {
		panic(fmt.Sprintf("expected Pillar5 Sentinel regTs=1000003960, got %+v err=%v", s5Info, err))
	}
	s4Info, err := r.sentinelAPI.GetByOwner(g.Pillar4.Address)
	if err != nil || s4Info == nil {
		panic(fmt.Sprintf("expected Pillar4 Sentinel info, got %+v err=%v", s4Info, err))
	}

	// Advance to just before Pillar4's revoke window near the end of epoch 1:
	// Choose targetRev4Ts such that (targetRev4Ts - s4Info.RegistrationTimestamp) % 80 == 40
	// and targetRev4Ts <= 1000007190 and (targetRev4Ts - s4Info.RegistrationTimestamp) > 3240.
	rev4Delta := int64(3480) // 3480 % 80 == 40 (start of revoke window!) and 3480 > 3240 (>90%!)
	rev4Ts := s4Info.RegistrationTimestamp + rev4Delta
	rev4RecvHeight := uint64((rev4Ts-mockGenesisTimestamp)/10) + 1
	r.z.InsertMomentumsTo(rev4RecvHeight - 1)

	bb, db := pillarBudgetsForTotalBlocks(360, 360)
	sentZnn, _ := constants.SentinelRewardForEpoch(1)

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
	// 8. Settle epoch 1 Pillar (M3.2: STILL uses old 0/100 split!) & Sentinel (M3.1: Pillar4 >90% gets 1872 ZNN, Pillar5 ==90% gets 0!)
	r.doSettlePillar(bb, db)
	r.doSettleSentinel(sentZnn.Uint64())
	// 9. Advance epochs 2 & 3 (cur_epoch: 2 -> 4)
	r.doAdvanceEpoch()
	r.doAdvanceEpoch()
	// 10. Settle epochs 2 & 3 Pillar (M3.2: ep 2 STILL uses 0/100; ep 3 uses NEW 0/0!)
	r.doSettlePillar(bb, db)
	// 11. Settle epochs 2 & 3 Sentinel -> revoked Pillar4 & Pillar5 earn ZERO! (catches rewards-revoked-earns!)
	r.doSettleSentinel(sentZnn.Uint64())

	return BendTraceScenario{
		Rule:         "rewards",
		Name:         "revoked-gets-zero",
		FaultHook:    "rewards-revoked-earns",
		Description:  "Tests Sentinel revocation (earns in rev_ep=1 with >90% uptime, 0 in ep 2-3), M3.1 exact 90.0% (3240/3600s) Sentinel exclusion, unauthorized/repeat revoke & invalid >100% UpdatePillar refusal, and M3.2 EpochRewardTermsSpork protecting unsettled ep 1 & in-progress ep 2 before applying new 0/0 split in ep 3.",
		Scaling:      map[string]interface{}{"znn_unit": znnModelUnit, "reward_unit": 1},
		BendState:    initState,
		BendActions:  r.actions,
		NodeLine:     r.nodeLine(),
		DirectChecks: r.checks,
	}
}

func runRewardsEpochRatchet() BendTraceScenario {
	defer snapshotBendGlobals()()
	constants.MaxRewardEpochsPerCall = 2
	constants.StakeTimeUnitSec = 3600
	constants.StakeTimeMinSec = 3600
	constants.StakeTimeMaxSec = 36000

	accounts := []*wallet.KeyPair{g.Pillar1, g.Pillar2, g.Pillar3, g.User1, g.User2, g.User3, g.User4, g.User5}
	r := newRewardsHarness("epoch-ratchet", accounts)
	defer r.z.StopPanic()

	// Setup (ALL inside epoch 0, ZERO Update calls in setup so a process-wide rewards-epoch-resettled
	// fault cannot fire during setup!):
	//   1. Activate DynamicPlasmaSpork (enabling MaxRewardEpochsPerCall=2 cap on Stake.Update).
	//   2. User1 stakes 500 ZNN (1 unit) for 36,000s (10 epochs) as sole staker, so StakeQsrRewardPerEpoch
	//      (10,000 QSR = 1,000,000,000,000) is constant and exact across all settled epochs 0..8.
	activateSporkHelper(r.z, types.DynamicPlasmaSpork, "dynamic-plasma", "Enable Dynamic Plasma")
	stakeSend := r.z.InsertSendBlock(&nom.AccountBlock{
		Address:       g.User1.Address,
		ToAddress:     types.StakeContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        big.NewInt(znnModelUnit),
		Data:          definition.ABIStake.PackMethodPanic(definition.StakeMethodName, int64(36000)),
	}, nil, mock.SkipVmChanges)
	r.z.InsertNewMomentum()
	r.z.InsertNewMomentum()
	if cr := snapContractReceive(r.z, stakeSend.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to create stake in epoch-ratchet setup")
	}

	stakeBudget := constants.StakeQsrRewardPerEpoch(0).Uint64()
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
		FaultHook:    "rewards-epoch-resettled",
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
		panic("Bend-vs-go-zenon differential mismatch:\n" + strings.Join(mismatches, "\n"))
	}
}

func generateBendPlasmaRewardsTraces() *BendPlasmaRewardsTraces {
	// Ensure no unreferenced error imports
	_ = errors.New

	plasmaScenarios := []BendTraceScenario{
		runPlasmaZeroPlasma(),
		runPlasmaCancelNoAmplification(),
		runPlasmaPostSporkPowCap(),
		runPlasmaDpMultiplier(),
		runPlasmaSameAccountSkip(),
		runPlasmaConfirmThenTick(),
	}
	verifyAndFillBendLines("plasma", plasmaScenarios)
	populateFaultOverlayResults(plasmaScenarios)

	rewardsScenarios := []BendTraceScenario{
		runRewardsDelegationConservation(),
		runRewardsDoubleClaim(),
		runRewardsRevokedGetsZero(),
		runRewardsEpochRatchet(),
	}
	verifyAndFillBendLines("rewards", rewardsScenarios)
	populateFaultOverlayResults(rewardsScenarios)

	return &BendPlasmaRewardsTraces{
		Meta:             makeMeta("bend_plasma_rewards_traces"),
		BendVersionNote:  "Verified line-for-line against Bend 2.0.40 (test/bend/{plasma,rewards}/trace.bend) and go-zenon/dev (zenon/mock), with all 8 plasma/rewards faulted_node_line outputs observed via real `go run -overlay` execution against the read-only go-zenon/dev snapshot",
		PlasmaScenarios:  plasmaScenarios,
		RewardsScenarios: rewardsScenarios,
	}
}
