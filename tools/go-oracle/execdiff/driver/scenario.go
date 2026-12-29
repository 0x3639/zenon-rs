package main

import (
	"crypto/sha256"
	"encoding/base64"
	"fmt"
	"strings"

	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/vm/abi_common"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/accelerator"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/htlc"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/ptlc"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

// bootstrap sets up guardians, orchestrator, TSS key, a network, token pairs and token tuples.
// Calls into contracts that are not active yet are simply refused by the producer.
func (w *World) bootstrap() error {
	c := w.p_()
	ad := w.k.Admin
	g := w.guardAddrs(0)
	if err := w.steps(2, 1); err != nil { // genesis sporks are never active at height 1
		return err
	}
	both := func() {
		w.call(ad, "bridge", "NominateGuardians", znn, zero, g)
		w.call(ad, "liquidity", "NominateGuardians", znn, zero, g)
	}
	both()
	if err := w.steps(int(c.DefaultAdministratorDelayMomentum)+3, 1); err != nil {
		return err
	}
	both()
	w.call(ad, "bridge", "SetOrchestratorInfo", znn, zero, uint64(5), uint32(3), uint32(3), uint32(10))
	w.call(ad, "bridge", "SetNetwork", znn, zero, uint32(2), uint32(1), "Ethereum", evm("contract"), "{}")
	if err := w.steps(2, 1); err != nil {
		return err
	}
	type pr struct {
		z     types.ZenonTokenStandard
		owned bool
		fee   uint32
	}
	for i, x := range []pr{{znn, false, 100}, {ztsWrap, true, 0}, {qsr, false, 25}, {ztsLP, false, 1000}} {
		send := func() {
			w.call(ad, "bridge", "SetTokenPair", znn, zero, uint32(2), uint32(1), x.z, tokAddr(x.z), true, true, x.owned, u256(100), x.fee, uint32(2), "{}")
			if i == 0 {
				w.call(ad, "bridge", "ChangeTssECDSAPubKey", znn, zero, tssPub(w.k.Tss[0]), "", "")
				w.call(ad, "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP.String(), ztsLP2.String()}, []uint32{3000, 7000}, []uint32{5000, 5000}, []common.Uint256{u256(1000), coins(1)})
			}
			if i == 1 {
				w.call(ad, "liquidity", "SetAdditionalReward", znn, zero, coins(5), coins(50))
			}
		}
		send()
		if err := w.steps(int(c.DefaultSoftDelayMomentum)+2, 1); err != nil {
			return err
		}
		send()
	}
	return w.steps(2, 1)
}

// ---------------------------------------------------------------- deliberate scenario

type callResult struct {
	done, ok bool
	reason   string
}

type expectation struct {
	h     types.Hash
	name  string
	want  string // "ok", "refused" or a part of the revert reason
	admit bool
	err   string
}

type scen struct {
	*World
	exp  []expectation
	fail error
}

// x sends a call and records what must happen to it.
func (s *scen) x(want string, from *wallet.KeyPair, c, m string, z types.ZenonTokenStandard, a common.Uint256, args ...any) types.Hash {
	h, ok := s.call(from, c, m, z, a, args...)
	s.exp = append(s.exp, expectation{h, c + "." + m, want, ok, s.lastErr})
	return h
}

func (s *scen) go_(n int) {
	for i := 0; i < n && s.fail == nil; i++ {
		s.fail = s.step(1)
		s.receiveAll(50)
	}
}
func (s *scen) settle() { s.go_(3) }
func (s *scen) wait(sec uint64) {
	s.settle()
	if s.fail == nil {
		s.fail = s.jump(sec)
	}
	s.go_(1)
}

// toUpdates lets every pending epoch settle (Updates need a minimum height distance).
func (s *scen) toUpdates(n int) { s.go_(n * (int(s.p_().UpdateMinMomentumHeightDiff) + 2)) }

// twice sends a time-challenged call, waits for the delay and repeats it.
func (s *scen) twice(delay uint64, from *wallet.KeyPair, c, m string, args ...any) {
	hc := s.height + 1
	s.x("ok", from, c, m, znn, zero, args...)
	s.settle()
	s.x("time challenge not due", from, c, m, znn, zero, args...)
	for s.fail == nil && s.height+1 < hc+delay {
		s.go_(1)
	}
	s.x("time challenge not due", from, c, m, znn, zero, args...) // confirmed at start+delay
	s.go_(1)
	s.x("ok", from, c, m, znn, zero, args...) // confirmed at start+delay+1
	s.settle()
}

func (w *World) scenario() error {
	s := &scen{World: w}
	if err := w.bootstrap(); err != nil {
		return err
	}
	u, k := w.k.Users, w.k
	c := w.p_()
	admDelay, soft := c.DefaultAdministratorDelayMomentum, c.DefaultSoftDelayMomentum
	any1 := []func(){
		s.scPlasma, s.scToken, s.scStakes, s.scPillar, s.scSwap, s.scSpork, s.scHtlc, s.scPtlc,
	}
	for _, f := range any1 {
		f()
		if s.fail != nil {
			return s.fail
		}
	}
	s.scBridge(admDelay, soft)
	s.scLiquidity(admDelay, soft)
	s.scAccelerator()
	s.scExtra(admDelay, soft)
	if s.fail != nil {
		return s.fail
	}
	// rewards of the stakes, pillars and sentinels after a few epochs
	s.wait(c.EpochDurationSec*3 + 60)
	s.toUpdates(4)
	for _, x := range w.k.funded() {
		for _, cn := range []string{"pillar", "stake", "sentinel", "liquidity"} {
			w.call(x, cn, "CollectReward", znn, zero)
		}
	}
	s.settle()
	s.x("nothing to withdraw", u[0], "stake", "CollectReward", znn, zero)
	s.settle()
	s.scEmergency(admDelay)
	if s.fail != nil {
		return s.fail
	}
	// past the end of the accelerator: every accelerator call is refused by the contract
	// (with the real 20 years only the fast profile can get there: the Go memory store is quadratic in idle ticks)
	swaps := len(k.Swap)
	if w.prof.Name == "fast" {
		s.wait(uint64(c.AcceleratorDurationSec))
		s.x("accelerator", u[0], "accelerator", "CreateProject", znn, coins(1), "late", "desc", "www.zenon.network", coins(1), coins(1))
	} else {
		swaps = 8
	}
	s.toUpdates(2)
	for _, x := range w.k.funded() {
		for _, cn := range []string{"pillar", "stake", "sentinel", "liquidity"} {
			w.call(x, cn, "CollectReward", znn, zero)
		}
	}
	s.settle()
	// swap decay and the reward schedule over several hundred epochs
	for i := 6; i < swaps && s.fail == nil; i++ {
		pk, sg, _ := signSwap(k.Swap[i], u[i%8].Address, false)
		s.x("ok", u[i%8], "swap", "RetrieveAssets", znn, zero, pk, sg)
		s.settle()
		s.wait(c.EpochDurationSec*17 + 10)
	}
	s.toUpdates(3)
	for _, x := range w.k.funded() {
		for _, cn := range []string{"pillar", "stake", "sentinel", "liquidity"} {
			w.call(x, cn, "CollectReward", znn, zero)
		}
	}
	s.settle()
	s.scStall(soft)
	// a spork neither node implements: activated, chain stops right before it is enforced
	id := s.x("ok", k.Spork, "spork", "CreateSpork", znn, zero, "unknown-spork", "")
	s.settle()
	s.x("ok", k.Spork, "spork", "ActivateSpork", znn, zero, id)
	s.settle()
	s.x("already activated", k.Spork, "spork", "ActivateSpork", znn, zero, id)
	s.go_(2)
	if s.fail != nil {
		return s.fail
	}
	if err := w.dumpCompare(); err != nil {
		return err
	}
	s.report()
	return nil
}

func (s *scen) report() {
	bad := 0
	for _, e := range s.exp {
		r := s.results[e.h]
		got := "never received"
		switch {
		case !e.admit:
			got = "refused: " + e.err
		case r.done && r.ok:
			got = "ok"
		case r.done:
			got = "revert: " + r.reason
		}
		if e.want == "ok" && got == "ok" || e.want == "refused" && !e.admit || e.want != "ok" && e.want != "refused" && strings.Contains(got, e.want) {
			continue
		}
		bad++
		s.st.Unexpected = append(s.st.Unexpected, fmt.Sprintf("%s want=%q got=%q", e.name, e.want, got))
	}
	s.st.Expected = len(s.exp)
	fmt.Printf("scenario: %d deliberate calls, %d with another outcome than planned\n", len(s.exp), bad)
}

func (s *scen) scPlasma() {
	u := s.k.Users
	exp := s.p_().FuseExpirationMomentums
	id := s.x("ok", u[0], "plasma", "Fuse", qsr, coins(100), u[5].Address)
	id2 := s.x("ok", u[0], "plasma", "Fuse", qsr, coins(10), u[0].Address)
	s.x("refused", u[0], "plasma", "Fuse", znn, coins(10), u[0].Address)
	s.x("refused", u[0], "plasma", "Fuse", qsr, u256(999_999_999), u[0].Address)
	s.settle()
	s.x("active", u[0], "plasma", "CancelFuse", znn, zero, id)
	s.x("non existent", u[1], "plasma", "CancelFuse", znn, zero, id)
	s.x("ok", s.k.Spork, "plasma", "SetVariables", znn, zero, uint64(4_200_000), uint64(1_050_000), uint64(1_050_000), uint8(10), uint8(5))
	s.x("refused", u[1], "plasma", "SetVariables", znn, zero, uint64(4_200_000), uint64(1_050_000), uint64(1_050_000), uint8(10), uint8(5))
	s.x("refused", s.k.Spork, "plasma", "SetVariables", znn, zero, uint64(1), uint64(1_050_000), uint64(1_050_000), uint8(10), uint8(5))
	s.go_(int(exp) + 2)
	s.x("ok", u[0], "plasma", "CancelFuse", znn, zero, id)
	s.settle()
	s.x("non existent", u[0], "plasma", "CancelFuse", znn, zero, id)
	s.x("ok", u[0], "plasma", "CancelFuse", znn, zero, id2)
	s.settle()
}

func (s *scen) ztsOfIssue(h types.Hash) types.ZenonTokenStandard {
	d := sha3(h[:])
	return types.ZenonTokenStandard(d[:10])
}

func (s *scen) scToken() {
	u := s.k.Users
	t := func(name, sym string, sup, max common.Uint256, dec uint8, mint, burn, util bool, want string) types.Hash {
		return s.x(want, u[3], "token", "IssueToken", znn, coins(1), name, sym, "zenon.network", sup, max, dec, mint, burn, util)
	}
	a := t("Alpha", "ALPHA", coins(100), coins(1000), 8, true, false, true, "ok")
	b := t("Beta", "BETA", coins(5), coins(5), 0, false, true, false, "ok")
	n := t("NoBurnA", "NOB", coins(5), coins(5), 18, false, false, false, "ok")
	t("Zero", "ZERO", zero, coins(5), 8, true, true, false, "ok")
	t("bad name!", "BAD", coins(5), coins(5), 8, false, true, false, "refused")
	t("Gamma", "GAMMA", coins(5), coins(6), 8, false, true, false, "refused")
	t("Delta", "DELTA", zero, zero, 8, true, true, false, "refused")
	t("Eps", "EPS", coins(5), coins(5), 19, false, true, false, "refused")
	s.x("refused", u[3], "token", "IssueToken", znn, coins(2), "Eta", "ETA", "zenon.network", coins(1), coins(1), uint8(8), false, true, false)
	s.settle()
	za, zb, zn := s.ztsOfIssue(a), s.ztsOfIssue(b), s.ztsOfIssue(n)
	s.x("ok", u[3], "token", "Mint", znn, zero, za, coins(10), u[4].Address)
	s.x("address cannot", u[4], "token", "Mint", znn, zero, za, coins(10), u[4].Address)
	s.x("supply", u[3], "token", "Mint", znn, zero, za, coins(891), u[4].Address)
	s.x("address cannot", u[3], "token", "Mint", znn, zero, zb, coins(1), u[4].Address)
	s.x("non existent", u[3], "token", "Mint", znn, zero, ztsOf("nothing"), coins(1), u[4].Address)
	s.x("refused", u[3], "token", "Mint", znn, zero, za, zero, u[4].Address)
	s.x("method not found", u[3], "token", "Mint", znn, zero, za, coins(1), types.HtlcContract)
	s.x("address cannot", u[3], "token", "Mint", znn, zero, znn, coins(1), u[4].Address)
	s.settle()
	s.x("ok", u[3], "token", "Burn", za, coins(3))
	s.x("ok", u[3], "token", "Burn", zn, coins(1)) // owner may burn an unburnable token
	s.x("ok", u[4], "token", "Burn", znn, coins(1))
	s.settle()
	s.x("address cannot", u[4], "token", "Burn", za, coins(3)) // not burnable, not the owner
	s.x("ok", u[3], "token", "Burn", zb, coins(5))
	s.settle()
	s.x("address cannot", u[4], "token", "UpdateToken", znn, zero, za, u[4].Address, true, true)
	s.settle()
	s.x("ok", u[3], "token", "UpdateToken", znn, zero, za, u[4].Address, true, true)
	s.settle()
	s.x("address cannot", u[3], "token", "UpdateToken", znn, zero, za, u[4].Address, true, true)
	s.x("ok", u[4], "token", "UpdateToken", znn, zero, za, u[4].Address, false, true)
	s.settle()
	s.x("address cannot", u[4], "token", "Mint", znn, zero, za, coins(1), u[4].Address)
	s.x("forbidden", u[4], "token", "UpdateToken", znn, zero, za, u[4].Address, true, true)
	s.x("non existent", u[4], "token", "UpdateToken", znn, zero, ztsOf("nothing"), u[4].Address, true, true)
	s.settle()
}

func (s *scen) scStakes() {
	u, c := s.k.Users, s.p_()
	un := c.StakeTimeUnitSec
	id := s.x("ok", u[0], "stake", "Stake", znn, coins(100), un)
	id2 := s.x("ok", u[1], "stake", "Stake", znn, coins(1000), 12*un)
	s.x("ok", u[2], "stake", "Stake", znn, coins(1), 7*un)
	s.x("refused", u[2], "stake", "Stake", znn, coins(1), 13*un)
	s.x("refused", u[2], "stake", "Stake", znn, coins(1), un+1)
	s.x("refused", u[2], "stake", "Stake", qsr, coins(1), un)
	s.x("refused", u[2], "stake", "Stake", znn, u256(99_999_999), un)
	// sentinels
	s.x("ok", u[0], "sentinel", "DepositQsr", qsr, coins(20_000))
	s.x("not enough", u[3], "sentinel", "Register", znn, coins(5_000))
	s.settle()
	s.x("not enough", u[0], "sentinel", "Register", znn, coins(5_000))
	s.x("refused", u[0], "sentinel", "Register", znn, coins(4_999))
	s.x("ok", u[0], "sentinel", "DepositQsr", qsr, coins(31_000))
	s.settle()
	s.x("ok", u[0], "sentinel", "Register", znn, coins(5_000))
	s.settle()
	s.x("already registered", u[0], "sentinel", "Register", znn, coins(5_000))
	s.x("ok", u[0], "sentinel", "WithdrawQsr", znn, zero)
	s.settle()
	s.x("nothing to withdraw", u[0], "sentinel", "WithdrawQsr", znn, zero)
	s.x("still active", u[0], "sentinel", "Revoke", znn, zero)
	s.x("non existent", u[1], "sentinel", "Revoke", znn, zero)
	s.x("still active", u[0], "stake", "Cancel", znn, zero, id)
	s.settle()
	s.toUpdates(2)
	// walk through several epochs so that rewards accrue tick by tick
	for i := 0; i < 4; i++ {
		s.wait(c.EpochDurationSec)
		s.toUpdates(1)
	}
	s.wait(uint64(un))
	s.x("ok", u[0], "stake", "Cancel", znn, zero, id)
	s.settle()
	s.x("ok", u[0], "stake", "CollectReward", znn, zero)
	s.x("ok", u[0], "sentinel", "CollectReward", znn, zero)
	s.x("nothing to withdraw", u[4], "sentinel", "CollectReward", znn, zero)
	s.x("", u[0], "stake", "Cancel", znn, zero, id) // already revoked or already deleted
	s.settle()
	s.wait(uint64(c.SentinelRevokeThresholdSec))
	for i := 0; ; i++ { // until the revoke window is open, in steps that can not jump over it
		revoke := s.x("", u[0], "sentinel", "Revoke", znn, zero)
		s.settle()
		if s.fail == nil && i == 20 && !s.results[revoke].ok {
			s.fail = fmt.Errorf("the sentinel can not be revoked at momentum %d", s.height)
		}
		if s.fail != nil || s.results[revoke].ok {
			break
		}
		s.wait(uint64(c.SentinelLockTimeSec) / 20)
	}
	s.x("already revoked", u[0], "sentinel", "Revoke", znn, zero)
	s.x("already registered", u[0], "sentinel", "Register", znn, coins(5_000))
	s.settle()
	s.wait(uint64(un) * 12)
	s.x("ok", u[1], "stake", "Cancel", znn, zero, id2)
	s.settle()
}

func (s *scen) scPillar() {
	u, o, c := s.k.Users, s.k.Owner, s.p_()
	px := s.k.ProdX
	reg := func(want string, by *wallet.KeyPair, name string, prod *wallet.KeyPair, a, b uint8) {
		s.x(want, by, "pillar", "Register", znn, coins(15_000), name, prod.Address, by.Address, a, b)
	}
	s.x("ok", u[0], "pillar", "DepositQsr", qsr, coins(100_000))
	s.settle()
	reg("not enough", u[0], "poor", px[0], 0, 100)
	s.x("ok", u[0], "pillar", "DepositQsr", qsr, coins(120_000))
	s.settle()
	reg("ok", u[0], "np-a", px[0], 30, 70)
	reg("refused", u[0], "np-b", px[1], 101, 0)
	reg("refused", u[0], "bad name", px[1], 1, 0)
	s.x("refused", u[0], "pillar", "Register", qsr, coins(15_000), "np-c", px[1].Address, u[0].Address, uint8(0), uint8(0))
	s.settle()
	reg("not unique", u[1], "np-a", px[1], 0, 0)
	reg("not unique", u[1], "np-z", px[0], 0, 0)
	s.x("ok", u[0], "pillar", "WithdrawQsr", znn, zero)
	s.settle()
	s.x("nothing to withdraw", u[0], "pillar", "WithdrawQsr", znn, zero)
	// legacy pillars: entries 0 and 2 allow one registration, 1 and 3 two
	leg := func(want string, by *wallet.KeyPair, i int, name string, prod *wallet.KeyPair, signer types.Address, right bool) {
		pk, sg, _ := signSwap(s.k.Swap[i], signer, right)
		s.x(want, by, "pillar", "RegisterLegacy", znn, coins(15_000), name, prod.Address, by.Address, uint8(10), uint8(90), pk, sg)
	}
	for _, x := range []*wallet.KeyPair{u[1], u[2], u[3]} {
		s.x("ok", x, "pillar", "DepositQsr", qsr, coins(300_000))
	}
	s.settle()
	leg("ok", u[1], 0, "leg-a", px[1], u[1].Address, true)
	leg("ok", u[2], 1, "leg-b", px[2], u[2].Address, true)
	s.settle()
	leg("slots", u[1], 0, "leg-c", px[3], u[1].Address, true)
	leg("ok", u[2], 1, "leg-d", px[3], u[2].Address, true)
	leg("slots", u[1], 5, "leg-e", px[4], u[1].Address, true) // no legacy entry
	leg("signature", u[1], 2, "leg-f", px[4], u[2].Address, true)
	leg("signature", u[1], 2, "leg-g", px[4], u[1].Address, false)
	leg("not unique", u[1], 2, "leg-a", px[4], u[1].Address, true)
	s.settle()
	// update, delegation
	s.x("ok", u[0], "pillar", "UpdatePillar", znn, zero, "np-a", px[5].Address, u[6].Address, uint8(100), uint8(0))
	s.x("address cannot", u[1], "pillar", "UpdatePillar", znn, zero, "np-a", px[5].Address, u[6].Address, uint8(100), uint8(0))
	s.x("not unique", u[2], "pillar", "UpdatePillar", znn, zero, "leg-b", px[1].Address, u[6].Address, uint8(100), uint8(0))
	s.x("non existent", u[2], "pillar", "UpdatePillar", znn, zero, "nope", px[1].Address, u[6].Address, uint8(100), uint8(0))
	s.x("ok", u[6], "pillar", "Delegate", znn, zero, "np-a")
	s.x("ok", u[5], "pillar", "Delegate", znn, zero, "leg-a")
	s.x("non existent", u[5], "pillar", "Delegate", znn, zero, "nope")
	s.x("ok", u[0], "pillar", "Undelegate", znn, zero)
	s.x("non existent", u[7], "pillar", "Undelegate", znn, zero)
	s.settle()
	s.x("ok", u[6], "pillar", "Delegate", znn, zero, "pillar-2")
	s.settle()
	for i := 0; i < 3; i++ {
		s.wait(c.EpochDurationSec)
		s.toUpdates(1)
	}
	for _, x := range append(append([]*wallet.KeyPair{}, o...), u...) {
		s.call(x, "pillar", "CollectReward", znn, zero)
	}
	s.settle()
	s.x("nothing to withdraw", o[0], "pillar", "CollectReward", znn, zero)
	s.x("address cannot", u[1], "pillar", "Revoke", znn, zero, "pillar-1")
	s.x("non existent", u[1], "pillar", "Revoke", znn, zero, "nope")
	s.settle()
	for i := 0; i < 40; i++ { // until the revoke window of np-a is open
		s.x("", u[0], "pillar", "Revoke", znn, zero, "np-a")
		s.settle()
		if r := s.results[s.lastSent]; r.ok || s.fail != nil {
			break
		}
		s.wait(uint64(c.PillarEpochLockTimeSec) / 10)
	}
	s.x("not active", u[0], "pillar", "Revoke", znn, zero, "np-a")
	s.x("not active", u[6], "pillar", "Delegate", znn, zero, "np-a")
	s.x("not active", u[0], "pillar", "UpdatePillar", znn, zero, "np-a", px[6].Address, u[6].Address, uint8(100), uint8(0))
	reg("not unique", u[3], "np-a", px[6], 0, 0)
	reg("not unique", u[3], "np-q", px[5], 0, 0) // producing address of a revoked pillar
	s.settle()
	s.wait(c.EpochDurationSec)
	s.toUpdates(1)
}

func (s *scen) scSwap() {
	u, c := s.k.Users, s.p_()
	r := func(want string, by *wallet.KeyPair, i int, signer types.Address, right bool) {
		pk, sg, _ := signSwap(s.k.Swap[i], signer, !right)
		s.x(want, by, "swap", "RetrieveAssets", znn, zero, pk, sg)
	}
	r("ok", u[0], 0, u[0].Address, true)
	r("signature", u[0], 1, u[1].Address, true)
	r("signature", u[0], 1, u[0].Address, false)
	pk, sg, _ := signSwap(s.k.Swap[1], u[0].Address, false)
	s.x("refused", u[0], "swap", "RetrieveAssets", znn, coins(1), pk, sg)
	s.x("", u[0], "swap", "RetrieveAssets", znn, zero, pk, sg[:len(sg)-4])
	s.x("", u[0], "swap", "RetrieveAssets", znn, zero, pk[:40], sg)
	s.x("", u[0], "swap", "RetrieveAssets", znn, zero, "!!", sg)
	s.settle()
	r("non existent", u[0], 0, u[0].Address, true)
	s.settle()
	s.wait(c.EpochDurationSec * 2)
	r("ok", u[1], 4, u[1].Address, true)
	s.settle()
}

func (s *scen) scSpork() {
	k := s.k
	id := s.x("ok", k.Spork, "spork", "CreateSpork", znn, zero, "spork-one", strings.Repeat("d", 400))
	s.x("refused", k.Spork, "spork", "CreateSpork", znn, zero, "abc", "")
	s.x("refused", k.Spork, "spork", "CreateSpork", znn, zero, strings.Repeat("n", 41), "")
	s.x("refused", k.Users[0], "spork", "CreateSpork", znn, zero, "spork-two", "")
	s.x("", k.Comm, "spork", "CreateSpork", znn, zero, "community", "")
	s.x("", k.Comm, "spork", "ActivateSpork", znn, zero, types.Hash(sha3([]byte("x"))))
	s.x("non existent", k.Spork, "spork", "ActivateSpork", znn, zero, types.Hash(sha3([]byte("x"))))
	_ = id
	s.settle()
	s.activateLive()
}

// activateLive activates the spork of -live, which the genesis lists as not activated, by contract
// calls and goes on until it is in force.
func (s *scen) activateLive() {
	if s.liveSpork == 0 {
		return
	}
	l, _ := sporkDef(s.params, s.liveSpork)
	s.x("ok", s.k.Spork, "spork", "ActivateSpork", znn, zero, l)
	s.settle()
	s.x("already activated", s.k.Spork, "spork", "ActivateSpork", znn, zero, l)
	s.go_(int(s.p_().SporkEnforcementDelay) + 1)
}

func (s *scen) scHtlc() {
	u := s.k.Users
	pre := []byte("a preimage")
	l0, l1 := sha3(pre), sha256.Sum256(pre)
	now := func(d int64) int64 { return int64(s.now) + d }
	mk := func(want string, z types.ZenonTokenStandard, a common.Uint256, to types.Address, exp int64, ht, max uint8, lock []byte) types.Hash {
		return s.x(want, u[0], "htlc", "Create", z, a, to, exp, ht, max, lock)
	}
	a := mk("ok", znn, coins(5), u[1].Address, now(400), 0, 32, l0[:])
	b := mk("ok", ztsLP, u256(7), u[1].Address, now(400), 1, 32, l1[:])
	d := mk("ok", qsr, coins(5), u[2].Address, now(200), 0, 5, l0[:])
	e := mk("ok", qsr, coins(6), u[3].Address, now(400), 0, 32, l0[:])
	mk("expiration", qsr, coins(5), u[2].Address, now(5), 0, 32, l0[:])
	mk("refused", znn, zero, u[1].Address, now(100), 0, 32, l0[:])
	mk("refused", znn, coins(1), u[1].Address, now(100), 2, 32, l0[:])
	mk("refused", znn, coins(1), u[1].Address, now(100), 0, 32, l0[:31])
	s.settle()
	un := func(want string, by *wallet.KeyPair, id types.Hash, p []byte) {
		s.x(want, by, "htlc", "Unlock", znn, zero, id, p)
	}
	un("preimage", u[1], a, []byte("wrong"))
	un("", u[2], d, pre) // longer than the entry's key size
	un("ok", u[1], a, pre)
	un("ok", u[5], b, pre) // proxy unlock, allowed by default
	s.x("not expired", u[0], "htlc", "Reclaim", znn, zero, d)
	s.x("address cannot", u[1], "htlc", "Reclaim", znn, zero, d)
	s.x("ok", u[3], "htlc", "DenyProxyUnlock", znn, zero)
	s.settle()
	un("non existent", u[1], a, pre)
	un("address cannot", u[5], e, pre)
	s.settle()
	s.x("ok", u[3], "htlc", "AllowProxyUnlock", znn, zero)
	s.settle()
	un("ok", u[5], e, pre)
	s.wait(300)
	un("expired", u[2], d, pre)
	s.settle()
	s.x("ok", u[0], "htlc", "Reclaim", znn, zero, d)
	s.settle()
	s.x("non existent", u[0], "htlc", "Reclaim", znn, zero, d)
	s.settle()
	var info *htlc.HtlcInfo
	_ = info
}

func (s *scen) scPtlc() {
	u, chain := s.k.Users, s.p0().Chain
	key := func(t string) [32]byte { return sha3([]byte("ptlc" + t)) }
	exp := func(d int64) int64 { return int64(s.now) + d }
	s.x("refused", u[0], "ptlc", "CreateWithReclaimLock", qsr, coins(4), exp(300), uint8(0), pointLock(0, key("a")), u[1].Address, uint8(2), pointLock(2, key("b")))
	for typ := uint8(0); typ < 3; typ++ {
		k1, k2 := key(fmt.Sprint("a", typ)), key(fmt.Sprint("b", typ))
		rt := map[uint8]uint8{0: 1, 1: 0, 2: 1}[typ]
		lock, rl := pointLock(typ, k1), pointLock(rt, k2)
		c := func(want string, d int64, dest types.Address, z types.ZenonTokenStandard) types.Hash {
			return s.x(want, u[0], "ptlc", "Create", z, coins(3), exp(d), typ, lock, dest)
		}
		cr := func(want string, d int64, dest types.Address) types.Hash {
			return s.x(want, u[0], "ptlc", "CreateWithReclaimLock", qsr, coins(4), exp(d), typ, lock, dest, rt, rl)
		}
		a := c("ok", 500, u[1].Address, znn)
		b := c("ok", 500, u[1].Address, ztsLP2)
		d := c("ok", 150, u[1].Address, znn)
		r1 := cr("ok", 150, u[1].Address)
		r2 := cr("ok", 500, u[1].Address)
		c("expiration", 5, u[1].Address, znn)
		cr("expiration", 5, u[1].Address)
		c("", 500, types.ZeroAddress, znn)
		c("refused", 500, types.TokenContract, znn)
		s.settle()
		sig := func(id types.Hash, dest types.Address, k [32]byte) []byte {
			return witness(typ, k, ptlc.UnlockMessageHash(chain, typ, id, dest))
		}
		s.x("", u[1], "ptlc", "Unlock", znn, zero, a, sig(a, u[1].Address, key("bad")))
		s.x("", u[2], "ptlc", "Unlock", znn, zero, a, sig(a, u[2].Address, k1))
		s.x("ok", u[1], "ptlc", "Unlock", znn, zero, a, sig(a, u[1].Address, k1))
		s.x("ok", u[4], "ptlc", "ProxyUnlock", znn, zero, b, u[1].Address, sig(b, u[1].Address, k1))
		s.x("", u[4], "ptlc", "ProxyUnlock", znn, zero, r2, u[4].Address, sig(r2, u[4].Address, k1))
		s.x("not expired", u[0], "ptlc", "Reclaim", znn, zero, d)
		s.x("address cannot", u[1], "ptlc", "Reclaim", znn, zero, d)
		s.settle()
		s.x("ok", u[1], "ptlc", "Unlock", znn, zero, r2, sig(r2, u[1].Address, k1))
		s.x("non existent", u[1], "ptlc", "Unlock", znn, zero, a, sig(a, u[1].Address, k1))
		s.wait(200)
		s.x("expired", u[1], "ptlc", "Unlock", znn, zero, d, sig(d, u[1].Address, k1))
		s.x("reclaim signature", u[0], "ptlc", "Reclaim", znn, zero, r1)
		s.x("no reclaim lock", u[0], "ptlc", "ReclaimWithSignature", znn, zero, d, witness(rt, k2, sha3([]byte("m"))))
		s.settle()
		var info *ptlc.PtlcInfo
		s.view(types.PtlcContract, func(c *rctx) { info, _ = ptlc.GetPtlcInfo(c, r1) })
		if info == nil {
			info = &ptlc.PtlcInfo{Id: r1}
		}
		m := ptlc.ReclaimMessageHash(chain, rt, info)
		s.x("", u[0], "ptlc", "ReclaimWithSignature", znn, zero, r1, witness(rt, key("bad"), m))
		s.x("address cannot", u[3], "ptlc", "ReclaimWithSignature", znn, zero, r1, witness(rt, k2, m))
		s.x("ok", u[0], "ptlc", "ReclaimWithSignature", znn, zero, r1, witness(rt, k2, m))
		s.x("ok", u[0], "ptlc", "Reclaim", znn, zero, d)
		s.settle()
	}
}

func (s *scen) scBridge(adm, soft uint64) {
	u, k, ad, c := s.k.Users, s.k, s.k.Admin, s.p_()
	chain := s.p0().Chain
	n2, c1 := uint32(2), uint32(1)
	// wrap
	wr := func(want string, z types.ZenonTokenStandard, a common.Uint256, cid uint32) types.Hash {
		return s.x(want, u[0], "bridge", "WrapToken", z, a, n2, cid, "0x"+strings.ToUpper(evm("dest")[2:]))
	}
	w1 := wr("ok", znn, coins(50), 1)
	w2 := wr("ok", ztsWrap, coins(5), 1) // owned: burnt
	wr("ok", ztsLP, u256(12345), 1)
	wr("min amount", znn, u256(99), 1)
	wr("not found", ztsLP2, coins(1), 1)
	wr("unknown network", znn, coins(1), 7)
	wr("refused", znn, zero, 1)
	s.settle()
	sigOf := func(id types.Hash, key [32]byte) (sg string) {
		s.view(types.BridgeContract, func(cx *rctx) {
			req, err := bridge.GetWrapTokenRequestById(cx, id)
			if err != nil {
				return
			}
			net, err := bridge.GetNetworkInfo(cx, req.NetworkClass, req.ChainId)
			must(err)
			h, err := bridge.WrapMessageHash(net, req)
			must(err)
			sg = tssSign(key, h)
		})
		return
	}
	uw := func(want string, id types.Hash, sg string) {
		s.x(want, u[7], "bridge", "UpdateWrapRequest", znn, zero, id, sg)
	}
	uw("ok", w1, sigOf(w1, k.Tss[0]))
	uw("ok", w2, sigOf(w2, k.Tss[0]))
	uw("signature", w1, sigOf(w1, k.Tss[1]))
	uw("signature", w1, "")
	uw("signature", w1, "AAAA")
	uw("signature", w1, strings.Repeat("A", 88))
	uw("", w1, "%%%")
	uw("non existent", types.Hash(sha3([]byte("w"))), "AAAA")
	s.settle()
	// unwrap
	n := 0
	un := func(want string, z types.ZenonTokenStandard, a common.Uint256, to types.Address, up bool, key [32]byte, cid uint32) unwrapRec {
		n++
		tx := types.Hash(sha3([]byte(fmt.Sprint("tx", n))))
		ta := tokAddr(z)
		if up {
			ta = "0x" + strings.ToUpper(ta[2:])
		}
		h, err := bridge.UnwrapMessageHash(n2, cid, tx, uint32(n), to, ta, a)
		must(err)
		s.x(want, u[6], "bridge", "UnwrapToken", znn, zero, n2, cid, tx, uint32(n), to, ta, a, tssSign(key, h))
		return unwrapRec{tx, uint32(n)}
	}
	t0 := k.Tss[0]
	r1 := un("ok", znn, coins(7), u[1].Address, false, t0, 1)
	r2 := un("ok", ztsWrap, coins(7), u[1].Address, true, t0, 1)
	r3 := un("ok", znn, coins(1_000_000), u[1].Address, false, t0, 1)
	r4 := un("ok", znn, coins(3), u[1].Address, false, t0, 1)
	r5 := un("ok", ztsWrap, coins(7), types.HtlcContract, false, t0, 1)
	un("signature", znn, coins(7), u[1].Address, false, k.Tss[1], 1)
	un("not found", ztsLP2, coins(7), u[1].Address, false, t0, 1)
	un("unknown network", znn, coins(7), u[1].Address, false, t0, 9)
	un("refused", znn, zero, u[1].Address, false, t0, 1)
	s.go_(1)
	rd := func(want string, r unwrapRec) { s.x(want, u[7], "bridge", "Redeem", znn, zero, r.tx, r.idx) }
	rd("redeem", r1) // too early
	s.settle()
	n--
	s.go_(4)
	rd("ok", r1)
	rd("ok", r2)
	s.settle()
	rd("", r3) // larger than the bridge balance
	rd("", r5) // mint to a contract without that method
	rd("non existent", unwrapRec{types.Hash{1}, 1})
	s.x("address cannot", u[1], "bridge", "RevokeUnwrapRequest", znn, zero, r4.tx, r4.idx)
	s.x("ok", ad, "bridge", "RevokeUnwrapRequest", znn, zero, r4.tx, r4.idx)
	s.x("non existent", ad, "bridge", "RevokeUnwrapRequest", znn, zero, types.Hash{1}, uint32(1))
	s.settle()
	rd("invalid request", r1)
	rd("invalid request", r4)
	s.settle()
	// networks and pairs
	s.x("ok", ad, "bridge", "SetNetwork", znn, zero, n2, uint32(5), "Other-net", evm("c5"), `{"a":1}`)
	s.x("address cannot", u[1], "bridge", "SetNetwork", znn, zero, n2, uint32(5), "Other-net", evm("c5"), `{"a":1}`)
	s.x("refused", ad, "bridge", "SetNetwork", znn, zero, n2, uint32(5), "Other-net", evm("c5"), `{`)
	s.x("refused", ad, "bridge", "SetNetwork", znn, zero, uint32(0), uint32(5), "Other-net", evm("c5"), `{}`)
	s.settle()
	s.x("ok", ad, "bridge", "SetNetworkMetadata", znn, zero, n2, uint32(5), `{"b":[1,2,{"c":null}]}`)
	s.x("unknown network", ad, "bridge", "SetNetworkMetadata", znn, zero, n2, uint32(6), `{}`)
	s.x("address cannot", u[1], "bridge", "SetNetworkMetadata", znn, zero, n2, uint32(5), `{}`)
	s.x("ok", ad, "bridge", "SetBridgeMetadata", znn, zero, `{"z":1}`)
	s.x("address cannot", u[1], "bridge", "SetBridgeMetadata", znn, zero, `{"z":1}`)
	s.x("ok", ad, "bridge", "SetOrchestratorInfo", znn, zero, uint64(9), uint32(4), uint32(2), uint32(10))
	s.x("address cannot", u[1], "bridge", "SetOrchestratorInfo", znn, zero, uint64(9), uint32(4), uint32(2), uint32(10))
	s.settle()
	s.x("ok", ad, "bridge", "RemoveNetwork", znn, zero, n2, uint32(5))
	s.settle()
	s.x("unknown network", ad, "bridge", "RemoveNetwork", znn, zero, n2, uint32(5))
	s.x("address cannot", u[1], "bridge", "RemoveNetwork", znn, zero, n2, c1)
	pair := func(z types.ZenonTokenStandard, addr string, br, rdm, own bool, fee, delay uint32) []any {
		return []any{n2, c1, z, addr, br, rdm, own, u256(100), fee, delay, "{}"}
	}
	s.twice(soft, ad, "bridge", "SetTokenPair", pair(ztsLP2, "0x"+strings.ToUpper(tokAddr(ztsLP2)[2:]), false, false, false, 10_000, 3)...)
	s.x("address cannot", u[1], "bridge", "SetTokenPair", znn, zero, pair(ztsLP2, tokAddr(ztsLP2), true, true, false, 0, 3)...)
	s.x("refused", ad, "bridge", "SetTokenPair", znn, zero, pair(ztsLP2, tokAddr(ztsLP2), true, true, false, 10_001, 3)...)
	wr("not bridgeable", ztsLP2, coins(1), 1)
	un("not redeemable", ztsLP2, coins(1), u[1].Address, false, t0, 1)
	s.settle()
	// a pair that takes the whole amount as its fee, owned by the bridge
	s.twice(soft, ad, "bridge", "SetTokenPair", pair(ztsWrap, tokAddr(ztsWrap), true, true, true, 10_000, 1)...)
	wr("", ztsWrap, coins(1), 1)
	s.settle()
	s.x("ok", ad, "bridge", "RemoveTokenPair", znn, zero, n2, c1, ztsLP2, tokAddr(ztsLP2))
	s.settle()
	s.x("not found", ad, "bridge", "RemoveTokenPair", znn, zero, n2, c1, ztsLP2, tokAddr(ztsLP2))
	s.x("address cannot", u[1], "bridge", "RemoveTokenPair", znn, zero, n2, c1, ztsLP, tokAddr(ztsLP))
	s.settle()
	// halt by the administrator, halt by TSS signature, unhalt
	s.x("address cannot", u[1], "bridge", "SetAllowKeyGen", znn, zero, true)
	s.settle()
	s.x("ok", ad, "bridge", "Halt", znn, zero, "")
	s.settle()
	s.x("halted", ad, "bridge", "Halt", znn, zero, "")
	wr("halted", znn, coins(1), 1)
	s.x("address cannot", u[1], "bridge", "Unhalt", znn, zero)
	s.settle()
	s.x("ok", ad, "bridge", "Unhalt", znn, zero)
	s.settle()
	wr("halted", znn, coins(1), 1) // still inside the unhalt window
	s.x("not halted", ad, "bridge", "Unhalt", znn, zero)
	s.go_(int(c.DefaultUnhaltDurationMomentum) + 3)
	nonce := func() uint64 { _, bi := s.curTss(); return bi.TssNonce }
	h, err := bridge.HaltMessageHash(chain, s.nonceOr0(nonce))
	must(err)
	s.x("signature", u[1], "bridge", "Halt", znn, zero, tssSign(k.Tss[1], h))
	s.x("ok", u[1], "bridge", "Halt", znn, zero, tssSign(k.Tss[0], h))
	s.settle()
	s.x("ok", ad, "bridge", "Unhalt", znn, zero)
	s.go_(int(c.DefaultUnhaltDurationMomentum) + 4)
	// key generation by the TSS participants
	raw := func(i int) []byte { b, _ := base64.StdEncoding.DecodeString(tssPub(k.Tss[i])); return b }
	chg := func(want string, from, to int, signOld int) {
		mh, err := bridge.ChangeTssMessageHash(chain, s.nonceOr0(nonce), raw(to))
		must(err)
		s.x(want, u[2], "bridge", "ChangeTssECDSAPubKey", znn, zero, tssPub(k.Tss[to]), tssSign(k.Tss[signOld], mh), tssSign(k.Tss[to], mh))
	}
	chg("not allowed", 0, 3, 0)
	s.x("ok", ad, "bridge", "SetAllowKeyGen", znn, zero, true)
	s.settle()
	chg("signature", 0, 3, 2)
	chg("", 0, 1, 0) // new key with a leading zero coordinate: only valid once Dynamic Plasma is active
	chg("", 0, 2, 0)
	s.settle()
	_, bi := s.curTss()
	cur := 0
	for i := range k.Tss {
		if bi != nil && tssPub(k.Tss[i]) == bi.CompressedTssECDSAPubKey {
			cur = i
		}
	}
	s.x("ok", ad, "bridge", "SetAllowKeyGen", znn, zero, true)
	s.settle()
	chg("ok", cur, 3, cur)
	s.settle()
	bad := append([]byte{5}, raw(0)[1:]...)
	s.x("", ad, "bridge", "ChangeTssECDSAPubKey", znn, zero, base64.StdEncoding.EncodeToString(bad), "", "")
	s.x("refused", ad, "bridge", "ChangeTssECDSAPubKey", znn, zero, "AAAA", "", "")
	un("ok", znn, coins(2), u[1].Address, false, k.Tss[3], 1)
	for _, i := range []int{1, 2} { // unusable before Dynamic Plasma, usable after
		s.twice(soft, ad, "bridge", "ChangeTssECDSAPubKey", tssPub(k.Tss[i]), "", "")
		un("", znn, coins(2), u[1].Address, false, k.Tss[i], 1)
		s.settle()
	}
	s.twice(soft, ad, "bridge", "ChangeTssECDSAPubKey", tssPub(k.Tss[0]), "", "")
	un("ok", znn, coins(2), u[1].Address, false, k.Tss[0], 1)
	// security
	s.twice(adm, ad, "bridge", "ChangeAdministrator", u[2].Address)
	s.x("address cannot", ad, "bridge", "ChangeAdministrator", znn, zero, u[2].Address)
	s.x("refused", u[2], "bridge", "ChangeAdministrator", znn, zero, types.ZeroAddress)
	s.twice(adm, u[2], "bridge", "ChangeAdministrator", ad.Address)
	s.twice(adm, ad, "bridge", "NominateGuardians", s.guardAddrs(2))
	s.x("refused", ad, "bridge", "NominateGuardians", znn, zero, s.guardAddrs(0)[:4])
	s.x("address cannot", u[1], "bridge", "NominateGuardians", znn, zero, s.guardAddrs(0))
	dup := s.guardAddrs(0)
	dup[1] = dup[0]
	s.x("", ad, "bridge", "NominateGuardians", znn, zero, dup)
	s.x("not in emergency", k.Guards[0], "bridge", "ProposeAdministrator", znn, zero, u[2].Address)
	s.x("address cannot", u[1], "bridge", "Emergency", znn, zero)
	s.settle()
}

func (s *scen) nonceOr0(f func() uint64) (n uint64) {
	if _, bi := s.curTss(); bi == nil {
		return 0
	}
	return f()
}

func (s *scen) scLiquidity(adm, soft uint64) {
	u, k, ad, c := s.k.Users, s.k, s.k.Admin, s.p_()
	un := c.StakeTimeUnitSec
	s.x("ok", u[0], "liquidity", "Donate", ztsLP, coins(3))
	s.x("refused", u[0], "liquidity", "Donate", ztsLP, zero)
	s.x("ok", k.Spork, "liquidity", "Fund", znn, zero, coins(10), coins(20))
	s.x("", k.Spork, "liquidity", "Fund", znn, zero, coins(100_000_000), coins(20))
	s.x("refused", u[0], "liquidity", "Fund", znn, zero, coins(10), coins(20))
	s.x("ok", k.Spork, "liquidity", "BurnZnn", znn, zero, coins(11))
	s.x("", k.Spork, "liquidity", "BurnZnn", znn, zero, coins(100_000_000))
	s.x("refused", u[0], "liquidity", "BurnZnn", znn, zero, coins(11))
	s.settle()
	a := s.x("ok", u[0], "liquidity", "LiquidityStake", ztsLP, coins(10), un)
	b := s.x("ok", u[1], "liquidity", "LiquidityStake", ztsLP2, coins(20), 5*un)
	s.x("ok", u[2], "liquidity", "LiquidityStake", ztsLP, coins(30), 12*un)
	s.x("", u[2], "liquidity", "LiquidityStake", ztsLP2, u256(5), un)
	s.x("invalid token", u[2], "liquidity", "LiquidityStake", znn, coins(5), un)
	s.x("refused", u[2], "liquidity", "LiquidityStake", ztsLP, coins(5), un*13)
	s.settle()
	s.x("still active", u[0], "liquidity", "CancelLiquidityStake", znn, zero, a)
	s.x("non existent", u[1], "liquidity", "CancelLiquidityStake", znn, zero, a)
	for i := 0; i < 3; i++ {
		s.wait(c.EpochDurationSec)
		s.toUpdates(1)
	}
	s.x("ok", u[0], "liquidity", "CollectReward", znn, zero)
	s.x("nothing to withdraw", u[5], "liquidity", "CollectReward", znn, zero)
	s.x("ok", u[0], "liquidity", "CancelLiquidityStake", znn, zero, a)
	s.settle()
	s.x("", u[0], "liquidity", "CancelLiquidityStake", znn, zero, a)
	s.x("address cannot", u[0], "liquidity", "UnlockLiquidityStakeEntries", ztsLP2, zero)
	s.x("ok", ad, "liquidity", "UnlockLiquidityStakeEntries", ztsLP2, zero)
	s.settle()
	s.x("ok", u[1], "liquidity", "CancelLiquidityStake", znn, zero, b)
	s.settle()
	s.twice(soft, ad, "liquidity", "SetAdditionalReward", zero, coins(7))
	s.x("address cannot", u[0], "liquidity", "SetAdditionalReward", znn, zero, zero, coins(7))
	s.twice(soft, ad, "liquidity", "SetTokenTuple", []string{ztsLP2.String(), ztsWrap.String(), ztsLP.String()}, []uint32{1, 9998, 1}, []uint32{3333, 3333, 3334}, []common.Uint256{zero, u256(5), coins(1)})
	s.x("address cannot", u[0], "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP.String()}, []uint32{10000}, []uint32{10000}, []common.Uint256{coins(2)})
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP.String()}, []uint32{9999}, []uint32{10000}, []common.Uint256{coins(2)})
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, []string{"zts1bad"}, []uint32{10000}, []uint32{10000}, []common.Uint256{coins(2)})
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP.String()}, []uint32{10000, 1}, []uint32{10000}, []common.Uint256{coins(2)})
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, []string{ztsLP.String(), ztsLP.String()}, []uint32{5000, 5000}, []uint32{5000, 5000}, []common.Uint256{coins(2), coins(3)})
	s.settle()
	// duplicated tuple through the whole challenge, then rewards with it
	dup := []any{[]string{ztsLP.String(), ztsLP.String()}, []uint32{5000, 5000}, []uint32{5000, 5000}, []common.Uint256{coins(2), coins(3)}}
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, dup...)
	s.go_(int(soft) + 5)
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, dup...)
	s.settle()
	for i := 0; i < 2; i++ {
		s.wait(c.EpochDurationSec)
		s.toUpdates(1)
	}
	s.x("ok", ad, "liquidity", "SetIsHalted", znn, zero, true)
	s.x("address cannot", u[0], "liquidity", "SetIsHalted", znn, zero, true)
	s.settle()
	s.x("", u[2], "liquidity", "LiquidityStake", ztsLP, coins(30), 12*un)
	s.x("", u[2], "liquidity", "CollectReward", znn, zero)
	s.wait(c.EpochDurationSec)
	s.toUpdates(1)
	s.x("ok", ad, "liquidity", "SetIsHalted", znn, zero, false)
	s.settle()
	s.twice(adm, ad, "liquidity", "ChangeAdministrator", u[2].Address)
	s.x("address cannot", ad, "liquidity", "ChangeAdministrator", znn, zero, u[2].Address)
	s.twice(adm, u[2], "liquidity", "ChangeAdministrator", ad.Address)
	s.twice(adm, ad, "liquidity", "NominateGuardians", s.guardAddrs(2))
	s.x("address cannot", u[1], "liquidity", "NominateGuardians", znn, zero, s.guardAddrs(0))
	s.x("not in emergency", k.Guards[0], "liquidity", "ProposeAdministrator", znn, zero, u[2].Address)
	s.x("address cannot", u[1], "liquidity", "Emergency", znn, zero)
	s.settle()
}

// scEmergency hands both contracts to the guardians and lets them elect a new administrator.
func (s *scen) scEmergency(adm uint64) {
	u, k, ad := s.k.Users, s.k, s.k.Admin
	for _, c := range []string{"bridge", "liquidity"} {
		s.x("ok", ad, c, "Emergency", znn, zero)
		s.settle()
		s.x("", ad, c, "Emergency", znn, zero)
		s.x("guardian", u[1], c, "ProposeAdministrator", znn, zero, u[2].Address)
		s.x("refused", k.Guards[0], c, "ProposeAdministrator", znn, zero, types.ZeroAddress)
		s.x("ok", k.Guards[0], c, "ProposeAdministrator", znn, zero, u[3].Address)
		s.settle()
		s.x("ok", k.Guards[0], c, "ProposeAdministrator", znn, zero, u[2].Address)
		for i := 1; i < 4; i++ {
			s.x("ok", k.Guards[i], c, "ProposeAdministrator", znn, zero, u[2].Address)
			s.settle()
		}
		s.x("", k.Guards[4], c, "ProposeAdministrator", znn, zero, u[2].Address)
		s.settle()
	}
	s.x("ok", u[2], "bridge", "Unhalt", znn, zero)
	s.x("ok", u[2], "liquidity", "SetIsHalted", znn, zero, false)
	s.twice(s.p_().DefaultSoftDelayMomentum, u[2], "bridge", "ChangeTssECDSAPubKey", tssPub(k.Tss[2]), "", "")
	s.x("ok", u[0], "bridge", "WrapToken", znn, coins(4), uint32(2), uint32(1), evm("dest"))
	s.settle()
}

func (s *scen) scAccelerator() {
	u, o, c := s.k.Users, s.k.Owner, s.p_()
	proj := func(want string, by *wallet.KeyPair, name string, z, q common.Uint256) types.Hash {
		return s.x(want, by, "accelerator", "CreateProject", znn, coins(1), name, "desc", "www.zenon.network", z, q)
	}
	phase := func(want, m string, by *wallet.KeyPair, id types.Hash, z, q common.Uint256) types.Hash {
		return s.x(want, by, "accelerator", m, znn, zero, id, "phase", "desc", "www.zenon.network", z, q)
	}
	vote := func(id types.Hash, yes, no, abst int) {
		_, act := s.pillarNames()
		i := 0
		for _, p := range act {
			if i >= yes+no+abst {
				break
			}
			v := uint8(0)
			if i >= yes {
				v = 1
			}
			if i >= yes+no {
				v = 2
			}
			own, prod := s.keyFor(p.StakeAddress), s.keyFor(p.BlockProducingAddress)
			if own == nil {
				continue
			}
			i++
			if i%2 == 0 && prod != nil {
				s.x("ok", prod, "accelerator", "VoteByProdAddress", znn, zero, id, v)
			} else {
				s.x("ok", own, "accelerator", "VoteByName", znn, zero, id, p.Name, v)
			}
		}
	}
	s.x("ok", u[0], "accelerator", "Donate", znn, coins(5))
	s.x("ok", u[0], "accelerator", "Donate", ztsLP, coins(5))
	a := proj("ok", u[0], "proj-a", coins(100), coins(1000))
	b := proj("ok", u[1], "proj-b", coins(5000), coins(50_000))
	d := proj("ok", u[2], "proj-c", coins(1), zero)
	proj("refused", u[2], "proj-d", coins(5001), zero)
	s.x("refused", u[2], "accelerator", "CreateProject", znn, coins(2), "x", "desc", "www.zenon.network", coins(1), coins(1))
	s.x("refused", u[2], "accelerator", "CreateProject", znn, coins(1), "x", "desc", "not a url", coins(1), coins(1))
	s.settle()
	phase("address cannot", "AddPhase", u[0], a, coins(10), coins(100)) // still voting
	phase("non existent", "AddPhase", u[0], types.Hash{1}, coins(10), coins(100))
	s.x("", o[0], "accelerator", "VoteByName", znn, zero, a, "pillar-2", uint8(0))
	s.x("refused", o[0], "accelerator", "VoteByName", znn, zero, a, "pillar-1", uint8(9))
	s.x("", u[7], "accelerator", "VoteByProdAddress", znn, zero, a, uint8(0))
	s.x("non existent", o[0], "accelerator", "VoteByName", znn, zero, types.Hash{1}, "pillar-1", uint8(0))
	vote(a, 5, 1, 1)
	vote(b, 7, 0, 0)
	vote(d, 1, 5, 0)
	s.settle()
	s.toUpdates(2)
	phase("funds", "AddPhase", u[0], a, coins(101), coins(100))
	a1 := phase("ok", "AddPhase", u[0], a, coins(40), coins(1000))
	b1 := phase("ok", "AddPhase", u[1], b, coins(5000), coins(50_000))
	phase("address cannot", "AddPhase", u[1], a, coins(10), coins(100))
	s.settle()
	phase("address cannot", "AddPhase", u[0], a, coins(10), coins(100)) // previous phase open
	a1 = phase("ok", "UpdatePhase", u[0], a, coins(60), coins(1000))
	s.settle()
	phase("address cannot", "UpdatePhase", u[1], a, coins(10), coins(100))
	phase("funds", "UpdatePhase", u[0], a, coins(101), coins(100))
	s.settle()
	cur := func(id types.Hash) (r types.Hash) {
		s.view(types.AcceleratorContract, func(cx *rctx) {
			l, _ := accelerator.ListProjects(cx)
			for _, p := range l {
				if p.Id == id && len(p.PhaseIds) > 0 {
					r = p.PhaseIds[len(p.PhaseIds)-1]
				}
			}
		})
		return
	}
	_, _ = a1, b1
	vote(cur(a), 6, 1, 0)
	vote(cur(b), 6, 1, 0)
	s.settle()
	s.toUpdates(2)
	phase("address cannot", "UpdatePhase", u[0], a, coins(10), coins(100)) // already paid
	phase("ok", "AddPhase", u[0], a, coins(40), zero)
	s.settle()
	vote(cur(a), 6, 0, 0)
	s.settle()
	s.toUpdates(2)
	phase("address cannot", "AddPhase", u[0], a, u256(1), zero) // completed
	// a project with a winning vote but no Update before the voting period is over
	e := proj("ok", u[3], "proj-e", coins(10), coins(10))
	s.settle()
	s.wait(uint64(c.AcceleratorProjectVotingPeriodSec) - 50)
	vote(e, 7, 0, 0)
	s.wait(200)
	s.toUpdates(3)
	phase("", "AddPhase", u[3], e, coins(1), coins(1))
	s.settle()
}

func sha3(b []byte) [32]byte { return [32]byte(cryptoSHA3(b)) }

// scExtra covers corners that ordinary calls do not reach.
func (s *scen) scExtra(adm, soft uint64) {
	u, k, ad, c := s.k.Users, s.k, s.k.Admin, s.p_()
	n2, c1 := uint32(2), uint32(1)
	pair := func(cls, cid uint32, z types.ZenonTokenStandard, addr string, own bool) []any {
		return []any{cls, cid, z, addr, true, true, own, u256(100), uint32(0), uint32(1), "{}"}
	}
	_, bi := s.curTss()
	cur := 0
	for i := range k.Tss {
		if bi != nil && tssPub(k.Tss[i]) == bi.CompressedTssECDSAPubKey {
			cur = i
		}
	}
	// networks of class 1 (SHA3 digest) and 3 (no digest rule)
	for _, cls := range []uint32{1, 3} {
		s.x("ok", ad, "bridge", "SetNetwork", znn, zero, cls, c1, "Class-net", evm("cls"), "{}")
		s.settle()
		s.twice(soft, ad, "bridge", "SetTokenPair", pair(cls, c1, znn, tokAddr(znn), false)...)
		id := s.x("ok", u[0], "bridge", "WrapToken", znn, coins(3), cls, c1, evm("dest"))
		s.settle()
		sg := "AAAA"
		s.view(types.BridgeContract, func(cx *rctx) {
			req, err := bridge.GetWrapTokenRequestById(cx, id)
			if err != nil {
				return
			}
			net, _ := bridge.GetNetworkInfo(cx, cls, c1)
			if h, err := bridge.WrapMessageHash(net, req); err == nil {
				sg = tssSign(k.Tss[cur], h)
			}
		})
		s.x(map[uint32]string{1: "ok", 3: "network"}[cls], u[0], "bridge", "UpdateWrapRequest", znn, zero, id, sg)
		s.settle()
	}
	// pairs: another token on an address in use, then an address and a token of two different pairs
	s.twice(soft, ad, "bridge", "SetTokenPair", pair(n2, c1, ztsLiq, tokAddr(ztsLP), false)...)
	s.x("ok", ad, "bridge", "SetTokenPair", znn, zero, pair(n2, c1, ztsLiq, tokAddr(znn), false)...)
	s.go_(int(soft) + 3)
	s.x("forbidden", ad, "bridge", "SetTokenPair", znn, zero, pair(n2, c1, ztsLiq, tokAddr(znn), false)...)
	s.settle()
	if s.active('R') {
		s.scOwned(soft)
	}
	// HTLC and PTLC payouts to contracts
	pre := []byte("to contract")
	lock := sha3(pre)
	var hs []types.Hash
	for _, cd := range contracts {
		hs = append(hs, s.x("", u[0], "htlc", "Create", znn, coins(2), cd.addr, int64(s.now)+2000, uint8(0), uint8(32), lock[:]))
	}
	s.settle()
	for _, h := range hs {
		s.x("", u[4], "htlc", "Unlock", znn, zero, h, pre)
	}
	s.settle()
	key := [32]byte(sha3([]byte("mal")))
	for typ := uint8(0); typ < 3; typ++ {
		id := s.x("ok", u[0], "ptlc", "Create", znn, coins(3), int64(s.now)+2000, typ, pointLock(typ, key), u[1].Address)
		s.settle()
		good := witness(typ, key, ptlc.UnlockMessageHash(s.p0().Chain, typ, id, u[1].Address))
		for _, wt := range [][]byte{nil, good[:len(good)-1], append(append([]byte{}, good...), 0), make([]byte, len(good)), bytesFF(len(good)), good[:32]} {
			s.x("", u[1], "ptlc", "Unlock", znn, zero, id, wt)
			s.settle()
		}
		s.x("", u[1], "ptlc", "ProxyUnlock", znn, zero, id, types.ZeroAddress, good)
		s.x("", u[1], "ptlc", "Unlock", znn, zero, id, good)
		s.settle()
	}
	for typ := uint8(0); typ < 4; typ++ {
		for _, l := range [][]byte{nil, make([]byte, 31), make([]byte, 32), make([]byte, 33), bytesFF(32), bytesFF(33)} {
			s.x("", u[0], "ptlc", "Create", znn, coins(3), int64(s.now)+2000, typ, l, u[1].Address)
		}
	}
	s.settle()
	// token tuples whose uint32 percentage sums wrap around to 10000 (accepted before Dynamic Plasma)
	li := func(z []uint32, q []uint32) []any {
		return []any{[]string{ztsLP.String(), ztsLP2.String()}, z, q, []common.Uint256{u256(1), u256(1)}}
	}
	wrapT := li([]uint32{4294967295, 10001}, []uint32{5000, 5000})
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, wrapT...)
	s.go_(int(soft) + 4)
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, wrapT...)
	s.x("ok", u[0], "liquidity", "LiquidityStake", ztsLP, coins(10), c.StakeTimeUnitSec)
	s.x("ok", u[1], "liquidity", "LiquidityStake", ztsLP2, coins(10), c.StakeTimeUnitSec*2)
	s.settle()
	for i := 0; i < 2; i++ {
		s.wait(c.EpochDurationSec)
		s.toUpdates(1)
	}
	s.twice(soft, ad, "liquidity", "SetTokenTuple", li([]uint32{1, 9999}, []uint32{9999, 1})...)
	s.wait(c.EpochDurationSec)
	s.toUpdates(1)
	// empty tuple list
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, []string{}, []uint32{}, []uint32{}, []common.Uint256{})
	s.go_(int(soft) + 4)
	s.x("", ad, "liquidity", "SetTokenTuple", znn, zero, []string{}, []uint32{}, []uint32{}, []common.Uint256{})
	s.wait(c.EpochDurationSec)
	s.toUpdates(1)
	// more phases than one Accelerator.Update may pay
	var ids []types.Hash
	for i := 0; i < 24; i++ {
		ids = append(ids, s.x("ok", u[i%8], "accelerator", "CreateProject", znn, coins(1), fmt.Sprintf("bulk-%d", i), "d", "www.zenon.network", coins(uint64(1+i)), coins(uint64(i%3))))
	}
	s.settle()
	voteAll := func(l []types.Hash) {
		_, act := s.pillarNames()
		for _, id := range l {
			for _, p := range act {
				if own := s.keyFor(p.StakeAddress); own != nil {
					s.x("ok", own, "accelerator", "VoteByName", znn, zero, id, p.Name, uint8(0))
				}
			}
		}
	}
	voteAll(ids)
	s.settle()
	s.toUpdates(2)
	var ph []types.Hash
	for i, id := range ids {
		ph = append(ph, s.x("ok", u[i%8], "accelerator", "AddPhase", znn, zero, id, "ph", "d", "www.zenon.network", coins(uint64(1+i)), coins(uint64(i%3))))
	}
	s.settle()
	voteAll(ph)
	s.settle()
	s.toUpdates(4)
	// guardian lists: duplicates and one hundred entries
	dup := s.guardAddrs(0)
	dup[1] = dup[0]
	s.x("", ad, "liquidity", "NominateGuardians", znn, zero, dup)
	s.go_(int(adm) + 4)
	s.x("", ad, "liquidity", "NominateGuardians", znn, zero, dup)
	var many []types.Address
	many = append(many, s.guardAddrs(2)...)
	for i := 0; i < 94; i++ {
		h := sha3([]byte(fmt.Sprint("g", i)))
		a := types.Address(h[:20])
		a[0] = 0
		many = append(many, a)
	}
	s.x("", ad, "bridge", "NominateGuardians", znn, zero, many)
	s.go_(int(adm) + 4)
	s.x("", ad, "bridge", "NominateGuardians", znn, zero, many)
	s.settle()
	s.twice(adm, ad, "bridge", "NominateGuardians", s.guardAddrs(0))
	// calls that carry coins although the method takes none, and calls with trailing bytes
	for _, cd := range contracts {
		ms := cd.abi().Methods
		names := make([]string, 0, len(ms))
		for n := range ms {
			names = append(names, n)
		}
		sortStrings(names)
		for _, n := range names {
			id := ms[n].Id()
			if len(ms[n].Inputs) == 0 {
				s.raw(u[5], cd.addr, qsr, u256(1), id[:], cd.name+"."+n+"+coins")
				s.raw(u[5], cd.addr, znn, zero, append(append([]byte{}, id[:]...), 1, 2, 3), cd.name+"."+n+"+tail")
			}
		}
		s.raw(u[5], cd.addr, znn, u256(5), nil, cd.name+".empty")
		s.raw(u[5], cd.addr, znn, u256(5), []byte{1, 2, 3, 4}, cd.name+".unknown")
	}
	s.settle()
}

func bytesFF(n int) []byte {
	b := make([]byte, n)
	for i := range b {
		b[i] = 0xff
	}
	return b
}

// scOwned marks a token the bridge does not own as "owned", so that its burn or mint reverts in the token contract.
func (s *scen) scOwned(soft uint64) {
	u, k := s.k.Users, s.k
	ad := s.bridgeAdmin()
	n2, c1 := uint32(2), uint32(1)
	pair := func(cls, cid uint32, z types.ZenonTokenStandard, addr string, own bool) []any {
		return []any{cls, cid, z, addr, true, true, own, u256(100), uint32(0), uint32(1), "{}"}
	}
	_, bi := s.curTss()
	cur := 0
	for i := range k.Tss {
		if bi != nil && tssPub(k.Tss[i]) == bi.CompressedTssECDSAPubKey {
			cur = i
		}
	}
	unwrap := func(want string, z types.ZenonTokenStandard, addr string, a common.Uint256, to types.Address, tag string) unwrapRec {
		tx := types.Hash(sha3([]byte("x" + tag)))
		h, err := bridge.UnwrapMessageHash(n2, c1, tx, 7, to, addr, a)
		must(err)
		s.x(want, u[6], "bridge", "UnwrapToken", znn, zero, n2, c1, tx, uint32(7), to, addr, a, tssSign(k.Tss[cur], h))
		return unwrapRec{tx, 7}
	}
	redeem := func(want string, r unwrapRec) { s.x(want, u[7], "bridge", "Redeem", znn, zero, r.tx, r.idx) }
	// "owned" pair of a token the bridge does not own: Token.Burn and Token.Mint revert and refund the bridge
	s.twice(soft, ad, "bridge", "SetTokenPair", pair(n2, c1, ztsLP2, tokAddr(ztsLP2), true)...)
	s.x("ok", u[0], "bridge", "WrapToken", ztsLP2, coins(3), n2, c1, evm("dest"))
	r1 := unwrap("ok", ztsLP2, tokAddr(ztsLP2), coins(4), u[1].Address, "a")
	r2 := unwrap("ok", znn, tokAddr(znn), coins(4), types.StakeContract, "b")
	r3 := unwrap("ok", ztsWrap, tokAddr(ztsWrap), coins(4), types.BridgeContract, "c")
	r4 := unwrap("ok", znn, tokAddr(znn), coins(5), types.LiquidityContract, "d")
	r5 := unwrap("ok", ztsLP2, tokAddr(ztsLP2), coins(6), u[1].Address, "e")
	s.go_(6)
	for _, r := range []unwrapRec{r1, r2, r3, r4} {
		redeem("", r)
		s.settle()
	}
	// a registered request whose pair changes before it is redeemed
	s.twice(soft, ad, "bridge", "SetTokenPair", n2, c1, ztsLP2, evm("moved"), true, false, false, u256(100), uint32(0), uint32(1), "{}")
	redeem("", r5)
	s.settle()
	s.x("ok", ad, "bridge", "RemoveTokenPair", znn, zero, n2, c1, ztsLP2, evm("moved"))
	s.settle()
	redeem("not found", r5)
	s.settle()
}

// scStall lets a contract-to-contract refund fail before the embedded refund spork (the token contract stalls), runs
// on, and then activates that spork so that the stalled contract has to recover.
func (s *scen) scStall(soft uint64) {
	u, c := s.k.Users, s.p_()
	if s.active('R') || !s.active('B') {
		return
	}
	s.scOwned(soft)
	s.x("", u[3], "token", "IssueToken", znn, coins(1), "Late", "LATE", "zenon.network", coins(1), coins(1), uint8(0), false, true, false)
	s.call(u[4], "token", "Burn", znn, coins(1))
	s.wait(c.EpochDurationSec)
	s.toUpdates(2)
	for _, x := range s.k.funded() {
		s.call(x, "pillar", "CollectReward", znn, zero)
		s.call(x, "stake", "CollectReward", znn, zero)
	}
	s.settle()
	if s.fail == nil {
		s.fail = s.dumpCompare()
	}
	l, _ := sporkDef(s.params, 'R')
	s.x("", s.k.Spork, "spork", "ActivateSpork", znn, zero, l)
	s.go_(int(c.SporkEnforcementDelay) + 12)
	s.call(u[4], "token", "Burn", znn, coins(1))
	s.wait(c.EpochDurationSec)
	s.toUpdates(3)
}

// at sends fn's calls so that they are confirmed by a momentum with exactly timestamp t.
func (s *scen) at(t uint64, fn func()) {
	if s.fail != nil {
		return
	}
	if t <= s.now {
		s.fail = fmt.Errorf("harness: time %d is over (now %d)", t, s.now)
		return
	}
	if t-s.now > 10 {
		s.fail = s.step((t - s.now - 10) / 10)
	}
	fn()
	if s.fail == nil {
		s.fail = s.step((t - s.now) / 10)
	}
}

// boundary lands calls exactly on the moments at which a rule changes.
func (w *World) boundary() error {
	s := &scen{World: w}
	if w.liveSpork == 'B' { // the bootstrap sets up the contracts of this spork
		s.go_(2)
		s.activateLive()
	}
	if s.fail != nil {
		return s.fail
	}
	if err := w.bootstrap(); err != nil {
		return err
	}
	u, k, c := w.k.Users, w.k, w.p_()
	ep := c.EpochDurationSec
	un := uint64(c.StakeTimeUnitSec)
	at := func(e uint64) uint64 { return uint64(genesisTs) + e*ep }
	epoch := func() uint64 { return (s.now - uint64(genesisTs)) / ep }
	upd := func() { s.updatesNow() }
	// stakes: started and cancelled around epoch ends, settled exactly at the end of the grace period
	st := map[int]types.Hash{}
	e0 := epoch() + 2
	for i, d := range []int64{-10, 0, 10} {
		s.at(uint64(int64(at(e0))+d), func() {
			st[i] = s.x("ok", u[i], "stake", "Stake", znn, coins(uint64(10+i)), int64(un))
			st[3+i] = s.x("", u[i], "liquidity", "LiquidityStake", ztsLP, coins(uint64(10+i)), int64(un))
			s.call(u[i], "pillar", "Delegate", znn, zero, fmt.Sprintf("pillar-%d", 1+i))
			s.call(k.Owner[i], "pillar", "UpdatePillar", znn, zero, fmt.Sprintf("pillar-%d", 1+i), k.Prod[i].Address, k.Owner[i].Address, uint8(5+i), uint8(50+i))
		})
	}
	for i, d := range []uint64{50, 60, 70} { // sentinels with just above, exactly and just below 90% of the epoch
		s.at(at(e0)+d, func() {
			s.x("ok", u[4+i], "sentinel", "DepositQsr", qsr, coins(50_000))
			s.x("ok", u[4+i], "sentinel", "Register", znn, coins(5_000))
		})
	}
	if w.liveSpork != 'B' { // what is open now settles under the rules of the new spork
		s.activateLive()
	}
	for e := e0; e < e0+3; e++ {
		if t := at(e) + uint64(c.EpochUpdateGracePeriodSec); t > s.now+20 {
			for _, d := range []int64{-10, 0, 10} {
				s.at(uint64(int64(t)+d), upd)
			}
		}
		if e == e0 { // cancel one unit later: before, at and after the expiration
			for i, d := range []int64{-10, 0, 10} {
				exp := int64(at(e0)) + d + int64(un)
				for _, dd := range []int64{0} {
					_ = dd
					s.at(uint64(exp), func() {
						s.x("ok", u[i], "stake", "Cancel", znn, zero, st[i])
						s.x("", u[i], "liquidity", "CancelLiquidityStake", znn, zero, st[3+i])
						if i < 2 {
							s.x("still active", u[i+1], "stake", "Cancel", znn, zero, st[i+1])
						}
					})
				}
			}
		}
	}
	// accelerator: voting period ends exactly at an Update
	mk := func(n string) (id types.Hash, t uint64) {
		s.settle()
		id = s.x("", u[0], "accelerator", "CreateProject", znn, coins(1), n, "d", "www.zenon.network", coins(10), coins(1))
		s.settle()
		// vote right after an Update, so that the first tally that sees the votes is the one at the deadline
		lu := func() (h uint64) {
			s.view(types.AcceleratorContract, func(c *rctx) {
				if l, err := abi_common.GetLastUpdate(c); err == nil {
					h = l.Height
				}
			})
			return
		}
		h0 := lu()
		for i := 0; i < 30 && s.fail == nil && lu() == h0; i++ {
			s.go_(1)
		}
		_, act := s.pillarNames()
		for _, p := range act {
			if own := s.keyFor(p.StakeAddress); own != nil {
				s.call(own, "accelerator", "VoteByName", znn, zero, id, p.Name, uint8(0))
			}
		}
		for s.fail == nil && s.height+2 < lu()+c.UpdateMinMomentumHeightDiff {
			s.go_(1)
		}
		// the project was confirmed with the first momentum after the call
		return id, s.confAt[id].t + uint64(c.AcceleratorProjectVotingPeriodSec)
	}
	for i, d := range []int64{0, 10} {
		// the votes only count at the Update sent here: stop the regular ones by keeping the chain idle
		id, t := mk(fmt.Sprintf("edge-%d", i))
		if s.fail != nil {
			return s.fail
		}
		if id != (types.Hash{}) && s.confAt[id].t != 0 && t > s.now+40 {
			s.at(uint64(int64(t)+d), func() { s.call(u[0], "accelerator", "Update", znn, zero) })
			s.toUpdates(2)
			s.x("", u[0], "accelerator", "AddPhase", znn, zero, id, "p", "d", "www.zenon.network", coins(1), coins(1))
			s.settle()
		}
	}
	// more accepted phases than the accelerator can pay in one Update: the last ones wait for a donation
	voteAll := func(id types.Hash) {
		_, act := s.pillarNames()
		for _, p := range act {
			if own := s.keyFor(p.StakeAddress); own != nil {
				s.call(own, "accelerator", "VoteByName", znn, zero, id, p.Name, uint8(0))
			}
		}
	}
	var prj, phs []types.Hash
	for i := 0; i < 9; i++ {
		prj = append(prj, s.x("", u[i%8], "accelerator", "CreateProject", znn, coins(1), fmt.Sprintf("big-%d", i), "d", "www.zenon.network", coins(5000), coins(50_000)))
	}
	s.settle()
	for _, id := range prj {
		voteAll(id)
	}
	s.toUpdates(2)
	for i, id := range prj {
		phs = append(phs, s.x("", u[i%8], "accelerator", "AddPhase", znn, zero, id, "ph", "d", "www.zenon.network", coins(uint64(5000-i%2)), coins(50_000)))
	}
	s.settle()
	for _, id := range phs {
		voteAll(id)
	}
	s.toUpdates(3)
	s.x("", u[2], "accelerator", "Donate", znn, coins(5000))
	s.toUpdates(2)
	s.x("", u[2], "accelerator", "Donate", qsr, coins(60_000))
	s.toUpdates(2)
	s.call(k.Spork, "liquidity", "Fund", znn, zero, coins(50_000_000), coins(1))
	s.call(k.Spork, "liquidity", "Fund", znn, zero, coins(1), coins(500_000_000))
	s.call(k.Spork, "liquidity", "BurnZnn", znn, zero, coins(50_000_000))
	s.settle()
	// swap decay at the first and last epoch of its steps, with the accelerator ending in between
	i := 6
	end := uint64(genesisTs) + uint64(c.AcceleratorDurationSec)
	ended := false
	for _, e := range []uint64{89, 90, 118, 119, 148, 149, 179, 358, 359, 387, 388, 389, 390, 479} {
		if !ended && at(e) > end {
			ended = true
			for _, d := range []int64{-10, 0, 10} {
				if uint64(int64(end)+d) <= s.now {
					continue
				}
				s.at(uint64(int64(end)+d), func() {
					s.x("", u[1], "accelerator", "CreateProject", znn, coins(1), "last", "d", "www.zenon.network", coins(10), coins(1))
					s.call(u[1], "accelerator", "Update", znn, zero)
				})
			}
		}
		if i >= len(k.Swap) {
			break
		}
		pk, sg, _ := signSwap(k.Swap[i], u[i%8].Address, false)
		off := uint64(0)
		if i%2 == 1 {
			off = ep - 10 // last slot of the epoch
		}
		s.at(at(e)+off, func() { s.x("ok", u[i%8], "swap", "RetrieveAssets", znn, zero, pk, sg) })
		i++
	}
	s.toUpdates(6)
	for _, x := range w.k.funded() {
		for _, cn := range []string{"pillar", "stake", "sentinel", "liquidity"} {
			w.call(x, cn, "CollectReward", znn, zero)
		}
	}
	s.settle()
	if s.fail != nil {
		return s.fail
	}
	s.report()
	return nil
}
