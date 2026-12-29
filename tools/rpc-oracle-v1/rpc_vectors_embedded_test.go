package rpc_test

import (
	"bytes"
	"fmt"
	"math"
	"strings"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/accelerator"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/htlc"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/liquidity"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/pillar"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/ptlc"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/sentinel"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/stake"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/swap"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/token"
)

func init() { vecResults["embedded"] = vecEmbedded }

func vecEmbedded(t *testing.T) *vecScenario {
	owner, prod, withdraw, backer, other := makeKey(20), makeKey(21), makeKey(22), makeKey(23), makeKey(24)
	s := vecSeed{t: t, p: storage.NewPatch()}
	genTs := common.AlphanetParams().Config().GenesisTimestampSec
	maxU256 := common.MaxUint256()
	junk := []byte{0xde, 0xad, 0xbe, 0xef}

	// Tokens; one is not decodable and is skipped by the listings.
	for _, tok := range []struct {
		zts                  types.ZenonTokenStandard
		owner                types.Address
		name, symbol, domain string
		total, max           common.Uint256
		flag                 bool
	}{
		{types.ZnnTokenStandard, types.TokenContract, "Zenon", "ZNN", "zenon.network", u256(10), u256(100), true},
		{types.QsrTokenStandard, types.TokenContract, "Quasar", "QSR", "zenon.network", u256(20), u256(200), true},
		{vecToken, owner.addr, vecNasty, "N", vecNasty, maxU256, maxU256, false},
	} {
		k := token.TokenInfoKey(tok.zts)
		s.put(types.TokenContract, k[:], s.pack(token.ABI().PackVariable("tokenInfo", tok.owner, tok.name, tok.symbol,
			tok.domain, tok.total, tok.max, uint8(18), tok.flag, !tok.flag, tok.flag)))
	}
	badTok := token.TokenInfoKey(types.ZenonTokenStandard{0x99})
	s.put(types.TokenContract, badTok[:], junk)

	// Pillars: two active ones tied on weight, one revoked, delegations, epoch and legacy records.
	for i, name := range []string{"Beta", "Alpha", "Revoked", vecNasty} {
		revoke := int64(0)
		if name == "Revoked" {
			revoke = genTs + 5
		}
		k := pillar.PillarInfoKey(name)
		s.put(types.PillarContract, k[:], s.pack(pillar.ABI().PackVariable("pillarInfo", name, makeKey(byte(60+i)).addr,
			withdraw.addr, owner.addr, u256(1_500_000_000_000), genTs-int64(i)*86_400*70, revoke, uint8(10+i), uint8(20+i), uint8(1+i%2))))
	}
	for _, d := range []struct {
		who  types.Address
		name string
	}{{backer.addr, "Alpha"}, {other.addr, "Revoked"}, {withdraw.addr, "Missing"}, {prod.addr, ""}} {
		k := pillar.DelegationInfoKey(d.who)
		s.put(types.PillarContract, k[:], s.pack(pillar.ABI().PackVariable("delegationInfo", d.name)))
	}
	znn := func(a types.Address, v common.Uint256) {
		b := v.ToBytes32()
		s.p.Put(append([]byte{chain.PrefixMomentumZnnBalance}, a[:]...), b[:])
		key := append([]byte{chain.PrefixMomentumAccountStore}, a[:]...)
		key = append(append(key, chain.PrefixAccountBalance), types.ZnnTokenStandard[:]...)
		s.p.Put(key, b[:])
	}
	znn(backer.addr, u256(123_456_789))
	znn(other.addr, u256(5))
	for _, name := range []string{"Alpha", "Beta", vecNasty} {
		s.put(types.PillarContract, pillar.PillarEpochHistoryKey(7, name), s.pack(pillar.ABI().PackVariable("pillarEpochHistory",
			uint8(10), uint8(20), int32(55), int32(60), maxU256)))
	}
	s.put(types.PillarContract, pillar.PillarEpochHistoryKey(3, "Alpha"), s.pack(pillar.ABI().PackVariable("pillarEpochHistory",
		uint8(1), uint8(2), int32(-1), int32(math.MaxInt32), u256(1_000_000))))
	for _, n := range []uint64{500, 499} {
		k := pillar.LegacyPillarEntryKey(makeHash(n))
		s.put(types.PillarContract, k[:], s.pack(pillar.ABI().PackVariable("LegacyPillarEntry", uint8(n-497))))
	}

	// Shared deposit and reward records.
	for i, c := range []types.Address{types.PillarContract, types.SentinelContract, types.StakeContract, types.LiquidityContract} {
		lk := abi_common.LastEpochUpdateKey()
		s.put(c, lk[:], s.pack(abi_common.CommonABI().PackVariable("lastEpochUpdate", int64(8+i))))
		qk := abi_common.QsrDepositKey(owner.addr)
		s.put(c, qk[:], s.pack(abi_common.CommonABI().PackVariable("qsrDeposit", maxU256)))
		rk := abi_common.RewardDepositKey(owner.addr)
		s.put(c, rk[:], s.pack(abi_common.CommonABI().PackVariable("rewardDeposit", u256(111), u256(222))))
		for _, epoch := range []uint64{0, 5, uint64(8 + i)} {
			hk := abi_common.RewardDepositHistoryKey(owner.addr, epoch)
			s.put(c, hk[:], s.pack(abi_common.CommonABI().PackVariable("rewardDepositHistory", u256(333+epoch), maxU256)))
		}
	}

	// Plasma: entries with equal expiration, ordered by beneficiary text, then id.
	for i := uint64(0); i < 6; i++ {
		k := plasma.FusionInfoKey(owner.addr, makeHash(700-i))
		s.put(types.PlasmaContract, k[:], s.pack(plasma.ABI().PackVariable("fusionInfo", u256(1_000_000_000+i), uint64(2+i/3), makeKey(byte(70+i%2)).addr)))
	}
	fk := plasma.FusedAmountKey(owner.addr)
	s.put(types.PlasmaContract, fk[:], s.pack(plasma.ABI().PackVariable("fusedAmount", u256(10_050_000_000))))
	bk := plasma.FusedAmountKey(backer.addr)
	s.put(types.PlasmaContract, bk[:], s.pack(plasma.ABI().PackVariable("fusedAmount", maxU256)))

	for i, k := range []testKey{owner, backer, other} {
		sk := sentinel.SentinelInfoKey(k.addr)
		revoke := int64(0)
		if i == 2 {
			revoke = genTs + 9
		}
		s.put(types.SentinelContract, sk[:], s.pack(sentinel.ABI().PackVariable("sentinelInfo", k.addr, genTs-int64(i)*86_400*28, revoke,
			u256(500_000_000_000), u256(5_000_000_000_000))))
	}
	for i := uint64(0); i < 5; i++ {
		k := stake.StakeInfoKey(owner.addr, makeHash(800-i))
		revoke := int64(0)
		if i == 4 {
			revoke = genTs + 9
		}
		s.put(types.StakeContract, k[:], s.pack(stake.ABI().PackVariable("stakeInfo", u256(500+i), u256(1000+i), genTs, revoke, genTs+int64(i/2)*86_400*30)))
	}
	for i, sp := range []struct {
		id        types.Hash
		name      string
		activated bool
		height    uint64
	}{{types.HtlcSpork, "Htlc", true, 1}, {types.AcceleratorSpork, "Accelerator", true, 1}, {types.PtlcSpork, "Ptlc", true, 1},
		{types.BridgeAndLiquiditySpork, vecNasty, true, 1}, {makeHash(77), "pending", false, 0}, {makeHash(78), "", false, math.MaxUint64}} {
		k := spork.SporkInfoKey(sp.id)
		s.put(types.SporkContract, k[:], s.pack(spork.ABI().PackVariable("sporkInfo", sp.id, sp.name, fmt.Sprintf("spork %d", i), sp.activated, sp.height)))
	}
	for i, n := range []uint64{503, 502, 501} {
		k := swap.SwapEntryKey(makeHash(n))
		s.put(types.SwapContract, k[:], s.pack(swap.ABI().PackVariable("swapEntry", u256(uint64(1000*i)), u256(uint64(2000+i)))))
	}
	badSwap := swap.SwapEntryKey(makeHash(504))
	s.put(types.SwapContract, badSwap[:], junk)

	// Accelerator: update-time ties, a phase that is missing, phases with and without votes.
	projects := []types.Hash{makeHash(903), makeHash(902), makeHash(901), makeHash(904)}
	phases := []types.Hash{makeHash(911), makeHash(912), makeHash(913)}
	for i, id := range projects {
		ids := []types.Hash{}
		name, desc := fmt.Sprintf("Project %d", i), "desc"
		if i == 0 {
			ids = []types.Hash{phases[0], makeHash(999), phases[1]}
			name, desc = vecNasty, vecNasty
		}
		k := accelerator.ProjectKey(id)
		s.put(types.AcceleratorContract, k[:], s.pack(accelerator.ABI().PackVariable("project", id, owner.addr, name, desc, "https://zenon.network/?a=1&b=<2>",
			u256(100), maxU256, genTs, genTs+int64(i/2)*10, uint8(i), ids)))
	}
	for i, id := range phases {
		k := accelerator.PhaseKey(id)
		s.put(types.AcceleratorContract, k[:], s.pack(accelerator.ABI().PackVariable("phase", id, projects[0], vecNasty, "phase", "https://p",
			u256(50), u256(60), genTs, int64(i), uint8(i))))
	}
	for _, v := range []struct {
		id   types.Hash
		name string
		vote uint8
	}{{projects[0], "Alpha", 0}, {projects[0], "Beta", 1}, {projects[0], vecNasty, 2}, {projects[0], "Gamma", 0}, {phases[0], "Alpha", 1}, {phases[0], "Beta", 7}} {
		k := abi_common.PillarVoteKey(v.id, v.name)
		s.put(types.AcceleratorContract, k[:], s.pack(abi_common.CommonABI().PackVariable("pillarVote", v.id, v.name, v.vote)))
	}

	// HTLC and PTLC entries, a reclaim lock and a disabled proxy unlock.
	for i, id := range []types.Hash{makeHash(1001), makeHash(1002)} {
		k := htlc.HtlcInfoKey(id)
		s.put(types.HtlcContract, k[:], s.pack(htlc.ABI().PackVariable("htlcInfo", owner.addr, backer.addr, types.ZnnTokenStandard, u256(777),
			genTs+3600, uint8(i), uint8(32), bytes.Repeat([]byte{0xfb}, 32*(1-i)))))
		pk := ptlc.PtlcInfoKey(id)
		s.put(types.PtlcContract, pk[:], s.pack(ptlc.ABI().PackVariable("ptlcInfo", owner.addr, types.QsrTokenStandard, maxU256,
			genTs+3600, uint8(i), bytes.Repeat([]byte{0x3e}, 32), backer.addr)))
		rk := ptlc.PtlcReclaimLockKey(id)
		s.put(types.PtlcContract, rk[:], s.pack(ptlc.ABI().PackVariable("ptlcReclaimLock", uint8(i), bytes.Repeat([]byte{0x7f}, 32+i))))
	}
	for i, k := range []testKey{owner, backer} {
		pk := htlc.HtlcProxyUnlockKey(k.addr)
		s.put(types.HtlcContract, pk[:], s.pack(htlc.ABI().PackVariable("htlcProxyUnlockInfo", i == 1)))
	}

	vecSeedBridge(s, owner, backer)

	// Liquidity: two token tuples, stake entries with ties and one revoked entry.
	tuple := func(zts string, a, b uint32) []byte {
		return s.pack(liquidity.ABI().PackVariable("tokenTuple", zts, a, b, u256(uint64(a))))
	}
	lk := liquidity.LiquidityInfoKey()
	s.put(types.LiquidityContract, lk[:], s.pack(liquidity.ABI().PackVariable("liquidityInfo", owner.addr, true, u256(5), maxU256,
		[][]byte{tuple(types.ZnnTokenStandard.String(), 6000, 1), tuple("<not a zts>", 4000, 9999)})))
	for i := uint64(0); i < 4; i++ {
		k := liquidity.LiquidityStakeEntryKey(owner.addr, makeHash(850-i))
		revoke := int64(0)
		if i == 3 {
			revoke = 1
		}
		s.put(types.LiquidityContract, k[:], s.pack(liquidity.ABI().PackVariable("liquidityStakeEntry", u256(600+i), vecToken, u256(1200+i), genTs, revoke, genTs+int64(i/2)*86_400)))
	}

	e := newVecEnv(t, nil, s.p)
	defer e.close()
	e.commit(149 * 86_400) // epoch 149: the swap decay applies
	e.commit(10)
	e.commit(10)

	O, X, none := owner.addr.String(), other.addr.String(), makeKey(98).addr.String()
	pages := [][2]int{{0, 1024}, {0, 1}, {1, 1}, {1, 2}, {0, 0}, {7, 3}, {math.MaxUint32, 1024}}
	paged := func(method string, args ...any) {
		for _, p := range pages {
			e.ok(method, append(append([]any{}, args...), p[0], p[1])...)
		}
	}
	for _, m := range []string{"pillar", "sentinel", "stake", "liquidity"} {
		if m == "pillar" || m == "sentinel" {
			e.ok("embedded."+m+".getDepositedQsr", O)
			e.ok("embedded."+m+".getDepositedQsr", none)
		}
		e.ok("embedded."+m+".getUncollectedReward", O)
		e.ok("embedded."+m+".getUncollectedReward", none)
		paged("embedded."+m+".getFrontierRewardByPage", O)
		e.ok("embedded."+m+".getFrontierRewardByPage", none, 0, 2)
	}
	e.ok("embedded.pillar.getQsrRegistrationCost")
	paged("embedded.pillar.getAll")
	e.ok("embedded.pillar.getByOwner", O)
	e.ok("embedded.pillar.getByOwner", none)
	for _, name := range []string{"Alpha", "Revoked", "alpha", ""} {
		e.ok("embedded.pillar.getByName", name)
		e.ok("embedded.pillar.checkNameAvailability", name)
	}
	for _, a := range []testKey{backer, other, withdraw, prod, owner} {
		e.ok("embedded.pillar.getDelegatedPillar", a.addr.String())
	}
	paged("embedded.pillar.getPillarEpochHistory", "Alpha")
	e.ok("embedded.pillar.getPillarEpochHistory", "<&>", 0, 2)
	paged("embedded.pillar.getPillarsHistoryByEpoch", 7)
	e.ok("embedded.pillar.getPillarsHistoryByEpoch", uint64(math.MaxUint64), 0, 2)

	e.ok("embedded.plasma.get", O)
	e.ok("embedded.plasma.get", backer.addr.String())
	e.ok("embedded.plasma.get", none)
	paged("embedded.plasma.getEntriesByAddress", O)
	e.ok("embedded.plasma.getEntriesByAddress", none, 0, 10)
	e.ok("embedded.plasma.getVariables")
	for _, p := range []map[string]any{
		{"address": O, "blockType": 2, "toAddress": X, "data": ""},
		{"address": none, "blockType": 2, "toAddress": X, "data": strings.Repeat("AAAA", 100)},
		{"address": none, "blockType": 3},
		{"address": O, "blockType": 2, "toAddress": types.PillarContract.String(), "data": ""},
		{"blockType": 3, "toAddress": nil},
	} {
		e.call("embedded.plasma.getRequiredPoWForAccountBlock", p)
	}

	for _, a := range []string{O, X, none} {
		e.ok("embedded.sentinel.getByOwner", a)
	}
	paged("embedded.sentinel.getAllActive")
	paged("embedded.stake.getEntriesByAddress", O)
	e.ok("embedded.stake.getEntriesByAddress", none, 0, 10)
	paged("embedded.token.getAll")
	paged("embedded.token.getByOwner", types.TokenContract.String())
	e.ok("embedded.token.getByOwner", O, 0, 10)
	e.ok("embedded.token.getByOwner", none, 0, 10)
	for _, z := range []types.ZenonTokenStandard{types.ZnnTokenStandard, vecToken, {9}} {
		e.ok("embedded.token.getByZts", z.String())
	}
	paged("embedded.spork.getAll")
	for _, n := range []uint64{503, 501, 9999} {
		e.ok("embedded.swap.getAssetsByKeyIdHash", makeHash(n).String())
	}
	e.ok("embedded.swap.getAssets")
	e.ok("embedded.swap.getLegacyPillars")

	paged("embedded.accelerator.getAll")
	for _, id := range append(append([]types.Hash{}, projects...), makeHash(9999)) {
		e.call("embedded.accelerator.getProjectById", id.String())
		e.ok("embedded.accelerator.getVoteBreakdown", id.String())
	}
	for _, id := range []types.Hash{phases[0], phases[2], makeHash(9999)} {
		e.call("embedded.accelerator.getPhaseById", id.String())
	}
	e.ok("embedded.accelerator.getPillarVotes", "Alpha", []string{projects[0].String(), makeHash(9999).String(), phases[0].String()})
	e.ok("embedded.accelerator.getPillarVotes", "nobody", []string{projects[0].String()})
	e.ok("embedded.accelerator.getPillarVotes", "Alpha", nil)

	for _, n := range []uint64{1001, 1002, 9999} {
		e.call("embedded.htlc.getById", makeHash(n).String())
		e.call("embedded.ptlc.getById", makeHash(n).String())
		e.call("embedded.ptlc.getReclaimLockById", makeHash(n).String())
	}
	for _, a := range []string{O, backer.addr.String(), none} {
		e.ok("embedded.htlc.getProxyUnlockStatus", a)
	}

	for _, m := range []string{"getBridgeInfo", "getSecurityInfo", "getOrchestratorInfo", "getTimeChallengesInfo"} {
		e.ok("embedded.bridge." + m)
	}
	for _, n := range [][2]uint32{{2, 1}, {2, 3}, {1, 1}, {99, 99}} {
		e.ok("embedded.bridge.getNetworkInfo", n[0], n[1])
	}
	paged("embedded.bridge.getAllNetworks")
	for i := 0; i < 14; i++ {
		e.ok("embedded.bridge.getWrapTokenRequestById", vecWrapID(i).String())
	}
	e.call("embedded.bridge.getWrapTokenRequestById", makeHash(9999).String())
	paged("embedded.bridge.getAllWrapTokenRequests")
	paged("embedded.bridge.getAllUnsignedWrapTokenRequests")
	for _, to := range []string{lup194AddrA, lup194AddrAUpper, lup194AddrB, lup194AddrSub, lup194AddrAbsent, ""} {
		e.ok("embedded.bridge.getAllWrapTokenRequestsByToAddress", to, 0, 3)
		e.ok("embedded.bridge.getAllWrapTokenRequestsByToAddress", to, 1, 2)
		e.ok("embedded.bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId", to, 2, 1, 0, 3)
		e.ok("embedded.bridge.getAllWrapTokenRequestsByToAddressNetworkClassAndChainId", to, 9, 9, 0, 3)
	}
	for i := 0; i < 10; i++ {
		e.call("embedded.bridge.getUnwrapTokenRequestByHashAndLog", vecUnwrapHash(i).String(), i%2)
	}
	e.call("embedded.bridge.getUnwrapTokenRequestByHashAndLog", makeHash(9999).String(), 0)
	paged("embedded.bridge.getAllUnwrapTokenRequests")
	for _, to := range []string{O, backer.addr.String(), none, "", "not an address"} {
		e.ok("embedded.bridge.getAllUnwrapTokenRequestsByToAddress", to, 0, 3)
		e.ok("embedded.bridge.getAllUnwrapTokenRequestsByToAddress", to, 1, 2)
	}
	for _, z := range []types.ZenonTokenStandard{types.ZnnTokenStandard, types.QsrTokenStandard} {
		e.ok("embedded.bridge.getFeeTokenPair", z.String())
	}

	e.ok("embedded.liquidity.getLiquidityInfo")
	e.ok("embedded.liquidity.getSecurityInfo")
	e.ok("embedded.liquidity.getTimeChallengesInfo")
	paged("embedded.liquidity.getLiquidityStakeEntriesByAddress", O)
	e.ok("embedded.liquidity.getLiquidityStakeEntriesByAddress", none, 0, 10)
	e.askEndedPages()
	return e.out
}

func vecWrapID(i int) types.Hash     { return types.NewHash([]byte("vec-wrap"), []byte{byte(i)}) }
func vecUnwrapHash(i int) types.Hash { return types.NewHash([]byte("vec-unwrap"), []byte{byte(i / 2)}) }

func vecSeedBridge(s vecSeed, owner, backer testKey) {
	ab := bridge.ABI()
	bk := bridge.BridgeInfoKey()
	s.put(types.BridgeContract, bk[:], s.pack(ab.PackVariable("bridgeInfo", owner.addr, "compressed+/=", "decompressed", true, false,
		uint64(7), uint64(5), uint64(math.MaxUint64), vecNasty)))
	ok := bridge.OrchestratorInfoKey()
	s.put(types.BridgeContract, ok[:], s.pack(ab.PackVariable("orchestratorInfo", uint64(1), uint32(2), uint32(6), uint32(4), uint64(5))))
	for _, c := range []types.Address{types.BridgeContract, types.LiquidityContract} {
		sk := abi_common.SecurityInfoKey()
		s.put(c, sk[:], s.pack(abi_common.CommonABI().PackVariable("securityInfo",
			[]types.Address{owner.addr, backer.addr}, []types.Address{{}, owner.addr}, uint64(20), uint64(10))))
	}
	for i, name := range []string{"ChangeAdministrator", "NominateGuardians", "SetTokenPair", "SetTokenTuple", "SetAdditionalReward", "Unrelated"} {
		k := abi_common.TimeChallengeKey(name)
		raw := s.pack(abi_common.CommonABI().PackVariable("timeChallengeInfo", name, makeHash(uint64(600+i)), uint64(100+i)))
		s.put(types.BridgeContract, k[:], raw)
		s.put(types.LiquidityContract, k[:], raw)
	}
	// A finished challenge (zero hash and height) is not listed.
	zero := abi_common.TimeChallengeKey("ChangeTssECDSAPubKey")
	s.put(types.BridgeContract, zero[:], s.pack(abi_common.CommonABI().PackVariable("timeChallengeInfo", "ChangeTssECDSAPubKey", types.Hash{}, uint64(0))))

	pair := func(zts types.ZenonTokenStandard, addr string, on bool, delay uint32) []byte {
		return s.pack(ab.PackVariable("tokenPair", zts, addr, on, on, on, u256(1), uint32(15), delay, `{"a":"<&>"}`))
	}
	tokA, tokB := "0x"+strings.Repeat("22", 20), "0x"+strings.Repeat("33", 20)
	for i, n := range [][2]uint32{{2, 1}, {2, 3}, {1, 1}} {
		pairs := [][]byte{}
		if i == 0 {
			pairs = [][]byte{pair(types.ZnnTokenStandard, tokA, true, 10), pair(vecToken, tokB, false, math.MaxUint32)}
		}
		k := bridge.NetworkInfoKey(n[0], n[1])
		s.put(types.BridgeContract, k[:], s.pack(ab.PackVariable("networkInfo", n[0], n[1], []string{"Ethereum", vecNasty, ""}[i], "0xBridge", vecNasty, pairs)))
	}

	toAddrs := []string{lup194AddrA, lup194AddrAUpper, lup194AddrB, lup194AddrSub, lup194AddrA, "", lup194AddrB}
	nets := [][2]uint32{{2, 1}, {2, 3}, {1, 1}}
	for i := 0; i < 14; i++ {
		height := []uint64{0, 1 << 62, math.MaxUint64, 3, 3, 4, 1, 2, 2, 5, 3, 3, 1, 2}[i]
		sig, zts := "", types.ZnnTokenStandard
		if i%4 == 0 {
			sig = "c2ln<" + fmt.Sprint(i)
		}
		if i%5 == 1 {
			zts = types.ZenonTokenStandard{0xee} // not in the registry
		}
		s.put(types.BridgeContract, bridge.WrapRequestKey(height, vecWrapID(i)), s.pack(ab.PackVariable("wrapRequest",
			nets[i%3][0], nets[i%3][1], toAddrs[i%7], zts, tokA, u256(uint64(1000+i)), u256(uint64(i)), sig, height)))
		rk := bridge.RequestPairKey(vecWrapID(i))
		s.put(types.BridgeContract, rk[:], s.pack(ab.PackVariable("requestPair", height)))
	}
	// Unwraps: height ties, two log indexes per transaction, a disabled pair, an unknown token
	// address, an unknown network and an unregistered token standard.
	for i := 0; i < 10; i++ {
		to, addr, class, zts := owner.addr, tokA, uint32(2), types.ZnnTokenStandard
		if i%3 == 1 {
			to = backer.addr
		}
		switch i {
		case 3:
			addr = tokB
		case 4:
			addr = "0xunknown"
		case 5:
			class = 77
		case 6:
			zts = types.ZenonTokenStandard{0xee}
		}
		k := bridge.UnwrapRequestKey(vecUnwrapHash(i), uint32(i%2))
		s.put(types.BridgeContract, k[:], s.pack(ab.PackVariable("unwrapRequest", uint64(i%4), class, uint32(1), to, addr, zts,
			u256(uint64(500+i)), "sig+/=", uint8(i%2), uint8(i%3))))
	}
	ftk := bridge.FeeTokenPairKey(types.ZnnTokenStandard)
	s.put(types.BridgeContract, ftk[:], s.pack(ab.PackVariable("feeTokenPair", u256(42))))
}
