package rpc_test

import (
	"math"
	"strings"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/token"
)

func init() {
	vecResults["fresh"] = vecFresh
	vecResults["dynamic_plasma"] = vecDynamicPlasma
	vecResults["budget"] = vecBudget
}

// vecFresh asks every method over a chain whose contracts have no storage at all.
func vecFresh(t *testing.T) *vecScenario {
	e := newVecEnv(t, nil, storage.NewPatch())
	defer e.close()
	a, h := makeKey(98).addr.String(), makeHash(1).String()
	e.ok("rpc.modules")
	e.ok("stats.networkInfo")
	e.ok("stats.syncInfo")
	e.ok("stats.processInfo")
	for _, m := range []string{
		"ledger.getFrontierMomentum", "embedded.pillar.getQsrRegistrationCost", "embedded.plasma.getVariables",
		"embedded.swap.getAssets", "embedded.swap.getLegacyPillars", "embedded.bridge.getBridgeInfo",
		"embedded.bridge.getSecurityInfo", "embedded.bridge.getOrchestratorInfo", "embedded.bridge.getTimeChallengesInfo",
		"embedded.liquidity.getLiquidityInfo", "embedded.liquidity.getSecurityInfo", "embedded.liquidity.getTimeChallengesInfo",
	} {
		e.ok(m)
	}
	for _, m := range []string{
		"ledger.getFrontierAccountBlock", "ledger.getAccountInfoByAddress", "embedded.pillar.getDepositedQsr",
		"embedded.pillar.getUncollectedReward", "embedded.pillar.getByOwner", "embedded.pillar.getDelegatedPillar",
		"embedded.plasma.get", "embedded.sentinel.getByOwner", "embedded.sentinel.getDepositedQsr",
		"embedded.sentinel.getUncollectedReward", "embedded.stake.getUncollectedReward",
		"embedded.liquidity.getUncollectedReward", "embedded.htlc.getProxyUnlockStatus",
	} {
		e.ok(m, a)
	}
	for _, m := range []string{
		"ledger.getUnconfirmedBlocksByAddress", "ledger.getUnreceivedBlocksByAddress", "ledger.getAccountBlocksByPage",
		"embedded.pillar.getFrontierRewardByPage", "embedded.plasma.getEntriesByAddress",
		"embedded.sentinel.getFrontierRewardByPage", "embedded.stake.getFrontierRewardByPage",
		"embedded.stake.getEntriesByAddress", "embedded.token.getByOwner",
		"embedded.liquidity.getLiquidityStakeEntriesByAddress", "embedded.liquidity.getFrontierRewardByPage",
		"embedded.bridge.getAllWrapTokenRequestsByToAddress", "embedded.bridge.getAllUnwrapTokenRequestsByToAddress",
		"embedded.pillar.getPillarEpochHistory",
	} {
		if m == "embedded.pillar.getPillarEpochHistory" {
			e.ok(m, "Alpha", 0, 10)
			continue
		}
		e.ok(m, a, 0, 10)
	}
	e.ok("ledger.getAccountBlocksByHeight", a, 1, 10)
	e.ok("embedded.pillar.getPillarsHistoryByEpoch", 0, 0, 10)
	e.ok("embedded.bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId", "", 2, 1, 0, 10)
	for _, m := range []string{
		"embedded.pillar.getAll", "embedded.sentinel.getAllActive", "embedded.token.getAll", "embedded.spork.getAll",
		"embedded.accelerator.getAll", "embedded.bridge.getAllNetworks", "embedded.bridge.getAllWrapTokenRequests",
		"embedded.bridge.getAllUnsignedWrapTokenRequests", "embedded.bridge.getAllUnwrapTokenRequests",
	} {
		e.ok(m, 0, 10)
	}
	for _, m := range []string{
		"ledger.getAccountBlockByHash", "ledger.getMomentumByHash", "embedded.swap.getAssetsByKeyIdHash",
		"embedded.accelerator.getProjectById", "embedded.accelerator.getPhaseById", "embedded.accelerator.getVoteBreakdown",
		"embedded.htlc.getById", "embedded.ptlc.getById", "embedded.ptlc.getReclaimLockById", "embedded.bridge.getWrapTokenRequestById",
	} {
		e.call(m, h)
	}
	e.call("embedded.bridge.getUnwrapTokenRequestByHashAndLog", h, 0)
	e.ok("embedded.accelerator.getPillarVotes", "Alpha", []string{h})
	e.ok("embedded.token.getByZts", vecToken.String())
	e.ok("embedded.bridge.getNetworkInfo", 0, 0)
	e.ok("embedded.bridge.getFeeTokenPair", vecToken.String())
	return e.out
}

// vecDynamicPlasma has the Dynamic Plasma spork enforced and version 2 momentums with prices.
func vecDynamicPlasma(t *testing.T) *vecScenario {
	s := vecSeed{t: t, p: storage.NewPatch()}
	poor, rich := makeKey(20), makeKey(21)
	k := spork.SporkInfoKey(types.DynamicPlasmaSpork)
	s.put(types.SporkContract, k[:], s.pack(spork.ABI().PackVariable("sporkInfo", types.DynamicPlasmaSpork, "DynamicPlasma", "dp", true, uint64(1))))
	pk := plasma.PlasmaVariablesKey()
	s.put(types.PlasmaContract, pk[:], s.pack(plasma.ABI().PackVariable("plasmaVariables", uint64(math.MaxUint64), uint64(2), uint64(3), uint8(4), uint8(255))))
	for i, a := range []testKey{poor, rich} {
		fk := plasma.FusedAmountKey(a.addr)
		s.put(types.PlasmaContract, fk[:], s.pack(plasma.ABI().PackVariable("fusedAmount", u256([]uint64{1_000_000_000, 9_000_000_000_000}[i]))))
	}
	e := newVecEnv(t, nil, s.p)
	defer e.close()
	e.commitRaw(&nom.Momentum{Version: 2, NextFusionPrice: 1500, NextWorkPrice: 2750, Data: []byte("<v2>")}, storage.NewPatch())
	e.ok("embedded.plasma.getVariables")
	e.ok("ledger.getFrontierMomentum")
	e.ok("ledger.getDetailedMomentumsByHeight", 1, 2)
	for _, a := range []testKey{poor, rich, makeKey(98)} {
		e.ok("embedded.plasma.get", a.addr.String())
		for _, p := range []map[string]any{
			{"address": a.addr.String(), "blockType": 2, "toAddress": rich.addr.String(), "data": ""},
			{"address": a.addr.String(), "blockType": 2, "toAddress": rich.addr.String(), "data": "AAECAwQFBgc="},
			{"address": a.addr.String(), "blockType": 2, "toAddress": types.PillarContract.String(), "data": ""},
			{"address": a.addr.String(), "blockType": 3},
		} {
			e.call("embedded.plasma.getRequiredPoWForAccountBlock", p)
		}
	}
	return e.out
}

// vecBudget has blocks whose token is huge in JSON, so detailed-momentum lists hit the 10 MB cap.
func vecBudget(t *testing.T) *vecScenario {
	s := vecSeed{t: t, p: storage.NewPatch()}
	rich := makeKey(20)
	k := token.TokenInfoKey(vecToken)
	s.put(types.TokenContract, k[:], s.pack(token.ABI().PackVariable("tokenInfo", types.TokenContract,
		strings.Repeat("<", 64<<10), "BIG", "example.com", u256(1), u256(1), uint8(0), false, false, false)))
	fk := plasma.FusedAmountKey(rich.addr)
	s.put(types.PlasmaContract, fk[:], s.pack(plasma.ABI().PackVariable("fusedAmount", u256(500_000_000_000))))
	bal := u256(1_000_000).ToBytes32()
	bkey := append([]byte{chain.PrefixMomentumAccountStore}, rich.addr[:]...)
	bkey = append(append(bkey, chain.PrefixAccountBalance), vecToken[:]...)
	s.p.Put(bkey, bal[:])
	e := newVecEnv(t, nil, s.p)
	defer e.close()
	m, prev, height := e.genesis, types.Hash{}, uint64(0)
	for _, n := range []int{8, 9, 7, 3, 26, 1} {
		blocks := make([]*nom.AccountBlock, n)
		for i := range blocks {
			height++
			blocks[i] = e.userBlock(rich, height, prev, m, nom.AccountBlock{
				BlockType: nom.BlockTypeUserSend, ToAddress: makeKey(21).addr, Amount: u256(height), TokenStandard: vecToken, FusedPlasma: 21_000,
			})
			prev = blocks[i].Hash
		}
		m = e.commit(10, blocks...)
	}
	for _, r := range [][2]int{{1, 1024}, {2, 2}, {2, 3}, {3, 2}, {4, 10}, {5, 1}, {5, 2}, {6, 1}, {6, 2}, {7, 5}} {
		e.call("ledger.getDetailedMomentumsByHeight", r[0], r[1])
	}
	return e.out
}
