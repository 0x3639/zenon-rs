package main

import (
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"math/big"

	"github.com/zenon-network/go-zenon-v1/internal/chain"
	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/crypto"
	"github.com/zenon-network/go-zenon-v1/internal/genesis"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

const genesisTs = int64(1_700_000_400) // multiple of 300? alignment is relative to genesis, any value works

type Keys struct {
	Prod, ProdX, Owner, Users, Guards []*wallet.KeyPair
	Spork, Comm, Admin                *wallet.KeyPair
	Swap                              [][32]byte
	Tss                               [][32]byte
}

func kpOf(tag string) *wallet.KeyPair {
	seed := crypto.SHA3256([]byte("exec-diff:" + tag))
	pub, priv, err := crypto.Ed25519KeyPairFromSeed(seed[:])
	must(err)
	return &wallet.KeyPair{Public: pub, Private: priv, Address: types.PubKeyToAddress(pub)}
}

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func makeKeys() *Keys {
	k := &Keys{Spork: kpOf("spork"), Comm: kpOf("community"), Admin: kpOf("admin")}
	for i := 0; i < 4; i++ {
		k.Prod = append(k.Prod, kpOf(fmt.Sprint("prod", i)))
		k.Owner = append(k.Owner, kpOf(fmt.Sprint("owner", i)))
	}
	for i := 0; i < 8; i++ {
		k.ProdX = append(k.ProdX, kpOf(fmt.Sprint("prodx", i)))
		k.Users = append(k.Users, kpOf(fmt.Sprint("user", i)))
	}
	for i := 0; i < 6; i++ {
		k.Guards = append(k.Guards, kpOf(fmt.Sprint("guard", i)))
		k.Swap = append(k.Swap, grind("swap", i%3))
		if i >= 3 {
			k.Swap[i] = crypto.SHA3256([]byte(fmt.Sprint("swap", i)))
		}
	}
	for i := 6; i < 20; i++ {
		k.Swap = append(k.Swap, crypto.SHA3256([]byte(fmt.Sprint("swap", i))))
	}
	for i := 0; i < 3; i++ {
		k.Tss = append(k.Tss, grind("tss", i))
	}
	k.Tss = append(k.Tss, grind("tss-b", 0))
	return k
}

// grind returns a secp256k1 key: kind 1 has a public X with a leading zero byte, kind 2 such a Y.
func grind(tag string, kind int) [32]byte {
	for n := 0; ; n++ {
		s := crypto.SHA3256([]byte(fmt.Sprintf("%s-%d-%d", tag, kind, n)))
		p, err := crypto.ScalarBaseMult(s)
		must(err)
		if kind == 0 || kind == 1 && p[1] == 0 || kind == 2 && p[33] == 0 {
			return s
		}
	}
}

func cryptoSHA3(b []byte) types.Hash { return types.Hash(crypto.SHA3256(b)) }

func (k *Keys) funded() []*wallet.KeyPair {
	var a []*wallet.KeyPair
	a = append(a, k.Owner...)
	a = append(a, k.Users...)
	a = append(a, k.Guards...)
	return append(a, k.Spork, k.Comm, k.Admin)
}

func (k *Keys) producers() []*wallet.KeyPair {
	return append(append([]*wallet.KeyPair{}, k.Prod...), k.ProdX...)
}

// signSwap signs the swap text for sender; legacy selects the RegisterLegacy text.
func signSwap(priv [32]byte, sender types.Address, legacy bool) (pubStr, sigStr string, id types.Hash) {
	pub65, err := crypto.ScalarBaseMult(priv)
	must(err)
	pubStr = base64.StdEncoding.EncodeToString(pub65[:])
	pref := "ZNN swap retrieve assets "
	if legacy {
		pref = "ZNN swap retrieve legacy pillar "
	}
	const header = "Zenon secp256k1 signature:"
	body := pref + pubStr + " " + sender.String()
	pre := append([]byte{byte(len(header))}, header...)
	pre = append(pre, uint8(len(body)&0xff))
	pre = append(pre, body...)
	h1 := sha256.Sum256(pre)
	dg := sha256.Sum256(h1[:])
	rec, err := crypto.SignRecoverable(dg[:], priv[:])
	must(err)
	var ws [65]byte
	ws[0] = rec[64] + 31
	copy(ws[1:], rec[:64])
	c33, err := crypto.CompressPubkey(pub65[:])
	must(err)
	h160 := crypto.Hash160(c33[:])
	return pubStr, base64.StdEncoding.EncodeToString(ws[:]), types.Hash(sha256.Sum256(h160[:]))
}

func coins(n uint64) common.Uint256 { return common.FromUint64(n * 100_000_000) }
func u256(n uint64) common.Uint256  { return common.FromUint64(n) }
func big2(s string) common.Uint256 {
	b, ok := new(big.Int).SetString(s, 10)
	if !ok {
		panic(s)
	}
	v, err := common.FromBigInt(b)
	must2(err)
	return v
}
func must2(e any) {
	switch x := e.(type) {
	case error:
		if x != nil {
			panic(x)
		}
	case bool:
		if x {
			panic("overflow")
		}
	}
}

// SporkState: spork letter -> enforcement height (0 = not listed as activated in the genesis).
var sporkLetters = "AHPBLDRE" // Accelerator Htlc Ptlc Bridge Libp2p DynamicPlasma Refund EpochTerms

func sporkDef(p *common.ProtocolParams, letter byte) (types.Hash, string) {
	c := p.Config()
	switch letter {
	case 'A':
		return types.Hash(c.AcceleratorSporkID), "accelerator"
	case 'H':
		return types.Hash(c.HtlcSporkID), "htlc"
	case 'P':
		return types.Hash(c.PtlcSporkID), "ptlc"
	case 'B':
		return types.Hash(c.BridgeAndLiquiditySporkID), "bridge"
	case 'L':
		return types.Hash(c.Libp2pSporkID), "libp2p"
	case 'D':
		return types.Hash(c.DynamicPlasmaSporkID), "dynamic-plasma"
	case 'R':
		return types.Hash(c.EmbeddedRefundSporkID), "embedded-refund"
	case 'E':
		return types.Hash(c.EpochRewardTermsSporkID), "epoch-terms"
	}
	panic(letter)
}

type Profile struct {
	Name   string
	Cfg    common.ProtocolParamsConfig
	Chain  uint64
	Limits *poolLimits // of -limits, or nil for the real ones
}

// poolLimits are the limits of an account pool: waiting blocks of an account, accounts, blocks in all, and
// the momentums that the first block of an account may wait under dynamic plasma.
type poolLimits struct{ account, accounts, total, ttl int }

var realLimits = poolLimits{chain.MaxUncommittedBlocksPerAccount, chain.DefaultMaxUncommittedAccounts, chain.DefaultMaxUncommittedBlocksTotal, int(chain.DefaultUncommittedUserBlockTTL)}

func (p *Profile) limits() poolLimits {
	if p.Limits != nil {
		return *p.Limits
	}
	return realLimits
}

// goPool configures the pool of a Go node. Without -limits it is the one of a real node.
func (p *Profile) goPool() chain.AccountPoolConfig {
	if p.Limits == nil {
		return chain.AccountPoolConfig{}
	}
	l := p.Limits
	return chain.AccountPoolConfig{MaxUncommittedPerAccount: l.account, MaxUncommittedAccounts: l.accounts, MaxUncommittedBlocksTotal: l.total, UncommittedUserBlockTTL: l.ttl}
}

func (k *Keys) profile(name string) *Profile {
	c := common.AlphanetParams().Config()
	c.ChainIdentifier = 69
	c.GenesisTimestampSec = genesisTs
	c.SporkAddress = k.Spork.Address
	c.CommunitySporkAddress = k.Comm.Address
	c.InitialBridgeAdministrator = k.Admin.Address
	switch name {
	case "mainnet":
	case "fast":
		c.EpochDurationSec = 600
		c.TicksPerEpoch = 2
		c.MomentumsPerEpoch = 60
		c.UpdateMinMomentumHeightDiff = 6
		c.EpochUpdateGracePeriodSec = 60
		c.PillarEpochLockTimeSec = 3000
		c.PillarRevokeThresholdSec = 2100
		c.PillarEpochRevokeTimeSec = 900
		c.SentinelLockTimeSec = 2400
		c.SentinelRevokeThresholdSec = 1500
		c.StakeTimeUnitSec = 600
		c.StakeTimeMinSec = 600
		c.StakeTimeMaxSec = 7200
		c.FuseExpirationMomentums = 12
		c.AcceleratorDurationSec = 600 * 120
		c.AcceleratorProjectVotingPeriodSec = 2400
		c.DefaultAdministratorDelayMomentum = 14
		c.DefaultSoftDelayMomentum = 7
		c.DefaultUnhaltDurationMomentum = 6
		c.ReceiverMismatchEnforcementHeight = 30
		c.CommunitySporkWindows = [2]common.HeightWindow{{Start: 5, End: 60}, {Start: 90, End: 400}}
		c.ContractReceiveRulesEnforcementHeight = 75
	default:
		panic(name)
	}
	return &Profile{Name: name, Cfg: c, Chain: c.ChainIdentifier}
}

func (p *Profile) goParams() *common.ProtocolParams {
	x, err := common.NewProtocolParams(p.Cfg)
	must(err)
	return x
}

func (p *Profile) rustParams() map[string]any {
	c := p.Cfg
	h := func(a [20]byte) string { return hex.EncodeToString(a[:]) }
	params := map[string]any{
		"genesis_time": c.GenesisTimestampSec, "spork_address": h(c.SporkAddress),
		"community_spork_address": h(c.CommunitySporkAddress), "bridge_admin": h(c.InitialBridgeAdministrator),
		"comm_start": c.CommunitySporkWindows[0].Start, "comm_end": c.CommunitySporkWindows[0].End,
		"comm_renewal_start": c.CommunitySporkWindows[1].Start, "comm_renewal_end": c.CommunitySporkWindows[1].End,
		"spork_delay": c.SporkEnforcementDelay, "momentums_per_epoch": c.MomentumsPerEpoch,
		"update_min": c.UpdateMinMomentumHeightDiff, "reward_time_limit": c.EpochUpdateGracePeriodSec,
		"max_reward_epochs_per_call": c.MaxRewardEpochsPerCall, "accelerator_duration": c.AcceleratorDurationSec,
		"accelerator_voting": c.AcceleratorProjectVotingPeriodSec, "max_blocks_per_update": c.AcceleratorMaxBlocksPerUpdate,
		"pillar_lock": c.PillarRevokeThresholdSec, "pillar_revoke": c.PillarEpochLockTimeSec - c.PillarRevokeThresholdSec,
		"sentinel_lock": c.SentinelRevokeThresholdSec, "sentinel_revoke": c.SentinelLockTimeSec - c.SentinelRevokeThresholdSec,
		"stake_unit": c.StakeTimeUnitSec, "stake_min": c.StakeTimeMinSec, "stake_max": c.StakeTimeMaxSec,
		"fuse_expiration": c.FuseExpirationMomentums, "min_guardians": c.MinGuardians, "max_guardians": c.MaxGuardiansPostDP,
		"admin_delay": c.DefaultAdministratorDelayMomentum, "soft_delay": c.DefaultSoftDelayMomentum,
		"unhalt": c.DefaultUnhaltDurationMomentum, "epoch_duration": c.EpochDurationSec,
		"receiver_mismatch": c.ReceiverMismatchEnforcementHeight, "contract_receive_rules": c.ContractReceiveRulesEnforcementHeight,
	}
	if l := p.Limits; l != nil {
		params["pool_per_account"], params["pool_accounts"], params["pool_total"], params["pool_ttl"] = l.account, l.accounts, l.total, l.ttl
	}
	return params
}

func ztsOf(tag string) types.ZenonTokenStandard {
	h := crypto.SHA3256([]byte("exec-diff-zts:" + tag))
	return types.ZenonTokenStandard(h[:10])
}

var (
	ztsLP   = ztsOf("lp")   // user-owned, mintable, burnable
	ztsLP2  = ztsOf("lp2")  // fixed supply
	ztsWrap = ztsOf("wrap") // owned by the bridge contract
	ztsLiq  = ztsOf("liqo") // owned by the liquidity contract
)

func buildGenesis(k *Keys, p *Profile, sporks map[byte]uint64) *genesis.GenesisConfig {
	params := p.goParams()
	c := p.Cfg
	bal := map[types.Address]map[types.ZenonTokenStandard]common.Uint256{}
	add := func(a types.Address, z types.ZenonTokenStandard, v common.Uint256) {
		if bal[a] == nil {
			bal[a] = map[types.ZenonTokenStandard]common.Uint256{}
		}
		s, o := bal[a][z].Add(v)
		must2(o)
		bal[a][z] = s
	}
	var pill []*genesis.PillarGenesisInfo
	var dele []*genesis.DelegationGenesisInfo
	var fus []*genesis.FusionGenesisInfo
	fuse := func(a types.Address, n uint64) {
		id := types.Hash(crypto.SHA3256([]byte(fmt.Sprintf("fusion-%s-%d", a, len(fus)))))
		fus = append(fus, &genesis.FusionGenesisInfo{Owner: a, Id: id, Amount: coins(n), ExpirationHeight: 1, Beneficiary: a})
		add(types.PlasmaContract, types.QsrTokenStandard, coins(n))
	}
	for i := range k.Prod {
		name := fmt.Sprintf("pillar-%d", i+1)
		pill = append(pill, &genesis.PillarGenesisInfo{
			Name: name, BlockProducingAddress: k.Prod[i].Address, RewardWithdrawAddress: k.Owner[i].Address,
			StakeAddress: k.Owner[i].Address, Amount: c.PillarRegisterZnnAmount, RegistrationTime: genesisTs,
			GiveBlockRewardPercentage: uint8(10 * i), GiveDelegateRewardPercentage: uint8(100 - 25*i), PillarType: uint8(1 + i%2),
		})
		add(types.PillarContract, types.ZnnTokenStandard, c.PillarRegisterZnnAmount)
		dele = append(dele, &genesis.DelegationGenesisInfo{Name: name, Backer: k.Owner[i].Address})
		if i < 3 {
			dele = append(dele, &genesis.DelegationGenesisInfo{Name: name, Backer: k.Users[i].Address})
		}
	}
	for _, x := range k.producers() {
		fuse(x.Address, 5000)
	}
	for i, x := range k.funded() {
		fuse(x.Address, 5000)
		add(x.Address, types.ZnnTokenStandard, coins(uint64(200_000+1000*i)))
		add(x.Address, types.QsrTokenStandard, coins(uint64(2_000_000+1000*i)))
	}
	for i, x := range k.Users {
		add(x.Address, ztsLP, coins(uint64(10_000+i)))
		add(x.Address, ztsLP2, coins(uint64(5_000+i)))
		add(x.Address, ztsWrap, coins(uint64(1_000+i)))
		add(x.Address, ztsLiq, coins(uint64(500+i)))
	}
	add(types.LiquidityContract, types.ZnnTokenStandard, coins(20_000))
	add(types.LiquidityContract, types.QsrTokenStandard, coins(200_000))
	add(types.AcceleratorContract, types.ZnnTokenStandard, coins(30_000))
	add(types.AcceleratorContract, types.QsrTokenStandard, coins(300_000))
	add(types.BridgeContract, types.ZnnTokenStandard, coins(777))

	var leg []*genesis.LegacyPillarGenesisInfo
	var swaps []*genesis.SwapGenesisEntry
	for i := range k.Swap {
		_, _, id := signSwap(k.Swap[i], types.ZeroAddress, false)
		swaps = append(swaps, &genesis.SwapGenesisEntry{KeyIdHash: id, Znn: u256(uint64(10_000_000_000 + 700_000_013*i)), Qsr: u256(uint64(100_000_000_007*(i%3) + i))})
		if i < 4 {
			leg = append(leg, &genesis.LegacyPillarGenesisInfo{KeyIdHash: id, PillarCount: uint8(1 + i%2)})
		}
	}
	tot := map[types.ZenonTokenStandard]common.Uint256{}
	var blocks []*genesis.GenesisBlockConfig
	order := []types.Address{}
	for a := range bal {
		order = append(order, a)
	}
	sortAddrs(order)
	for _, a := range order {
		blocks = append(blocks, &genesis.GenesisBlockConfig{Address: a, BalanceList: bal[a]})
		for z, v := range bal[a] {
			s, _ := tot[z].Add(v)
			tot[z] = s
		}
	}
	tok := func(owner types.Address, n, sym string, z types.ZenonTokenStandard, max common.Uint256, mint, burn, util bool) *genesis.TokenGenesisInfo {
		return &genesis.TokenGenesisInfo{Owner: owner, TokenName: n, TokenSymbol: sym, TokenDomain: "zenon.network",
			TotalSupply: tot[z], MaxSupply: max, Decimals: 8, IsMintable: mint, IsBurnable: burn, IsUtility: util, TokenStandard: z}
	}
	bigMax := big2("9000000000000000000")
	var ss []*genesis.SporkGenesisInfo
	for i := range sporkLetters {
		l := sporkLetters[i]
		id, name := sporkDef(params, l)
		h, on := sporks[l]
		ss = append(ss, &genesis.SporkGenesisInfo{Id: id, Name: name, Description: name + " spork", Activated: on, EnforcementHeight: h})
	}
	sa := k.Spork.Address
	cfg := &genesis.GenesisConfig{
		ChainIdentifier: p.Chain, ExtraData: "exec-diff", GenesisTimestampSec: genesisTs, SporkAddress: &sa,
		PillarConfig: &genesis.PillarGenesisConfig{Pillars: pill, Delegations: dele, LegacyPillars: leg},
		TokenConfig: &genesis.TokenGenesisConfig{Tokens: []*genesis.TokenGenesisInfo{
			tok(types.TokenContract, "Zenon Coin", "ZNN", types.ZnnTokenStandard, bigMax, true, true, true),
			tok(types.TokenContract, "Quasar Coin", "QSR", types.QsrTokenStandard, bigMax, true, true, true),
			tok(k.Users[0].Address, "LpToken", "LP", ztsLP, bigMax, true, true, false),
			tok(k.Users[1].Address, "LpTokenB", "LPB", ztsLP2, tot[ztsLP2], false, false, true),
			tok(types.BridgeContract, "Wrapped", "WRP", ztsWrap, bigMax, true, true, false),
			tok(types.LiquidityContract, "LiqOwned", "LQO", ztsLiq, bigMax, true, true, false),
		}},
		PlasmaConfig:  &genesis.PlasmaGenesisConfig{Fusions: fus},
		SwapConfig:    &genesis.SwapGenesisConfig{Entries: swaps},
		SporkConfig:   &genesis.SporkGenesisConfig{Sporks: ss},
		GenesisBlocks: blocks,
	}
	must(genesis.CheckGenesis(cfg))
	return cfg
}
