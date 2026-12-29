package rpc_test

import (
	"encoding/binary"
	"math"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/genesis"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/token"
)

func init() {
	vecResults["ledger"] = vecLedger
	vecResults["lost_account_block"] = func(t *testing.T) *vecScenario { return vecLedgerLoss(t, false) }
	vecResults["foreign_sends"] = vecForeignSends
}

// zenon-rs keeps momentums in a log, from which a patch cannot delete one. This scenario has its
// own file because it is not replayed through a node.
func TestWriteRPCLostMomentumVectors(t *testing.T) {
	vecWrite(t, "rpc_v1_lost_momentum.json", map[string]*vecScenario{"lost_momentum": vecLedgerLoss(t, true)})
}

func vecLedgerGenesis(t *testing.T, alice, bob, prod testKey) *genesis.GenesisResult {
	t.Helper()
	return vecLedgerGenesisFusing(t, alice, bob, prod, alice)
}

// vecLedgerGenesisFusing lets bob fuse for helped.
func vecLedgerGenesisFusing(t *testing.T, alice, bob, prod, helped testKey) *genesis.GenesisResult {
	t.Helper()
	const unit = 100_000_000
	params := common.AlphanetParams()
	spork := makeKey(40).addr
	pillarInfo := func(name string, producer testKey, stake byte, kind uint8) *genesis.PillarGenesisInfo {
		return &genesis.PillarGenesisInfo{
			Name: name, BlockProducingAddress: producer.addr,
			RewardWithdrawAddress: makeKey(stake + 1).addr, StakeAddress: makeKey(stake).addr,
			Amount: u256(genesis.PillarStakeAmount), RegistrationTime: params.Config().GenesisTimestampSec,
			GiveBlockRewardPercentage: 5, GiveDelegateRewardPercentage: 100, PillarType: kind,
		}
	}
	tokenInfo := func(zts types.ZenonTokenStandard, name, symbol, domain string, supply uint64) *genesis.TokenGenesisInfo {
		return &genesis.TokenGenesisInfo{
			Owner: types.TokenContract, TokenName: name, TokenSymbol: symbol, TokenDomain: domain,
			TotalSupply: u256(supply), MaxSupply: u256(supply * 2), Decimals: 8,
			IsMintable: true, IsBurnable: true, IsUtility: true, TokenStandard: zts,
		}
	}
	type balances = map[types.ZenonTokenStandard]common.Uint256
	cfg := &genesis.GenesisConfig{
		ChainIdentifier: params.ChainIdentifier(), ExtraData: "rpc vectors <&> \u2028",
		GenesisTimestampSec: params.Config().GenesisTimestampSec, SporkAddress: &spork,
		PillarConfig: &genesis.PillarGenesisConfig{
			Pillars: []*genesis.PillarGenesisInfo{
				pillarInfo("PillarOne", prod, 50, 1),
				pillarInfo("PillarTwo", makeKey(2), 52, 2),
				pillarInfo("PillarThree", makeKey(3), 50, 1), // same owner as PillarOne
			},
			Delegations: []*genesis.DelegationGenesisInfo{
				{Name: "PillarOne", Backer: alice.addr},
				{Name: "PillarThree", Backer: bob.addr},
				{Name: "PillarGone", Backer: makeKey(99).addr},
			},
			LegacyPillars: []*genesis.LegacyPillarGenesisInfo{{KeyIdHash: makeHash(31), PillarCount: 2}},
		},
		TokenConfig: &genesis.TokenGenesisConfig{Tokens: []*genesis.TokenGenesisInfo{
			tokenInfo(types.ZnnTokenStandard, "Zenon Coin", "ZNN", "zenon.network", 60_000*unit),
			tokenInfo(types.QsrTokenStandard, "Quasar Coin", "QSR", "zenon.network", 100_000*unit),
			tokenInfo(vecToken, "Custom <Token> & Co", "CUST", "example.com", 777),
		}},
		PlasmaConfig: &genesis.PlasmaGenesisConfig{Fusions: []*genesis.FusionGenesisInfo{
			{Owner: alice.addr, Id: makeHash(41), Amount: u256(1_000 * unit), ExpirationHeight: 3600, Beneficiary: alice.addr},
			{Owner: bob.addr, Id: makeHash(42), Amount: u256(500 * unit), ExpirationHeight: 2, Beneficiary: helped.addr},
			{Owner: bob.addr, Id: makeHash(43), Amount: u256(500 * unit), ExpirationHeight: 3600, Beneficiary: bob.addr},
		}},
		SwapConfig: &genesis.SwapGenesisConfig{Entries: []*genesis.SwapGenesisEntry{
			{KeyIdHash: makeHash(51), Znn: u256(100 * unit), Qsr: u256(200 * unit)},
		}},
		GenesisBlocks: []*genesis.GenesisBlockConfig{
			{Address: types.PillarContract, BalanceList: balances{types.ZnnTokenStandard: u256(3 * genesis.PillarStakeAmount)}},
			{Address: types.PlasmaContract, BalanceList: balances{types.QsrTokenStandard: u256(2_000 * unit)}},
			{Address: types.SwapContract, BalanceList: balances{types.ZnnTokenStandard: u256(0), types.QsrTokenStandard: u256(0)}},
			{Address: alice.addr, BalanceList: balances{
				types.ZnnTokenStandard: u256(10_000 * unit), types.QsrTokenStandard: u256(90_000 * unit), vecToken: u256(777)}},
			{Address: bob.addr, BalanceList: balances{
				types.ZnnTokenStandard: u256(5_000 * unit), types.QsrTokenStandard: u256(8_000 * unit)}},
		},
	}
	res, err := genesis.BuildGenesis(cfg)
	vecOK(t, err)
	return res
}

func vecLedger(t *testing.T) *vecScenario {
	alice, bob, carol, prod := makeKey(10), makeKey(11), makeKey(12), makeKey(1)
	gen := vecLedgerGenesis(t, alice, bob, prod)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())
	g := gen.Detailed.Momentum
	frontier := func(a types.Address) types.Hash {
		ms, rel := e.mp.GetFrontierMomentumStore()
		defer rel()
		id, err := ms.GetAccountStore(a).Identifier()
		vecOK(t, err)
		return id.Hash
	}

	// h2: alice sends ZNN with a payload and, to the pillar contract, QSR as a deposit.
	depositData, err := abi_common.CommonABI().PackMethod("DepositQsr")
	vecOK(t, err)
	withdrawData, err := abi_common.CommonABI().PackMethod("WithdrawQsr")
	vecOK(t, err)
	a2 := e.userBlock(alice, 2, frontier(alice.addr), g, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: bob.addr, Amount: u256(1000),
		TokenStandard: types.ZnnTokenStandard, Data: []byte("hello <znn>"), FusedPlasma: 30_000,
	})
	a3 := e.userBlock(alice, 3, a2.Hash, g, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: types.PillarContract, Amount: u256(5_000_000_000),
		TokenStandard: types.QsrTokenStandard, Data: depositData, FusedPlasma: 105_000,
	})
	m2 := e.commit(10, a2, a3)
	// h3: bob receives; the pillar contract receives the deposit; alice sends the custom token to
	// an account without blocks and an empty transfer to herself.
	b2 := e.userBlock(bob, 2, frontier(bob.addr), m2, nom.AccountBlock{
		BlockType: nom.BlockTypeUserReceive, FromBlockHash: a2.Hash, FusedPlasma: 21_000,
	})
	dep := e.contractReceive(types.PillarContract, a3.Hash, m2)
	a4 := e.userBlock(alice, 4, a3.Hash, m2, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: carol.addr, Amount: u256(77),
		TokenStandard: vecToken, FusedPlasma: 21_000,
	})
	a5 := e.userBlock(alice, 5, a4.Hash, m2, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: alice.addr, FusedPlasma: 21_000,
	})
	m3 := e.commit(10, b2, dep.Block, a4, a5)
	// h4: alice withdraws the deposit. h5: the contract's receive carries a descendant send.
	a6 := e.userBlock(alice, 6, a5.Hash, m3, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: types.PillarContract, Data: withdrawData, FusedPlasma: 105_000,
		TokenStandard: types.ZnnTokenStandard,
	})
	b3 := e.userBlock(bob, 3, b2.Hash, m3, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: alice.addr, Amount: u256(333),
		TokenStandard: types.QsrTokenStandard, FusedPlasma: 21_000,
	})
	m4 := e.commit(10, a6, b3)
	wd := e.contractReceive(types.PillarContract, a6.Hash, m4)
	if len(wd.Block.DescendantBlocks) != 1 {
		t.Fatalf("withdraw receive has %d descendants, want 1", len(wd.Block.DescendantBlocks))
	}
	refund := wd.Block.DescendantBlocks[0]
	m5 := e.commit(10, wd.Block)
	// h6: alice receives the contract's descendant send.
	a7 := e.userBlock(alice, 7, a6.Hash, m5, nom.AccountBlock{
		BlockType: nom.BlockTypeUserReceive, FromBlockHash: refund.Hash, FusedPlasma: 21_000,
	})
	m6 := e.commit(10, a7)
	for i := 0; i < 66; i++ { // two finished election ticks for weights and epoch statistics
		e.commit(10)
	}
	// Left in the pool: a receive and a send of alice, and two contract receives.
	a8 := e.userBlock(alice, 8, a7.Hash, m6, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: types.PillarContract, Amount: u256(1_000_000),
		TokenStandard: types.QsrTokenStandard, Data: depositData, FusedPlasma: 105_000,
	})
	burnData, err := token.ABI().PackMethod("Burn")
	vecOK(t, err)
	b4 := e.userBlock(bob, 4, b3.Hash, m6, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: types.TokenContract, Amount: u256(4),
		TokenStandard: types.ZnnTokenStandard, Data: burnData, FusedPlasma: 105_000,
	})
	last := e.commit(10, a8, b4)
	a9 := e.userBlock(alice, 9, a8.Hash, last, nom.AccountBlock{
		BlockType: nom.BlockTypeUserReceive, FromBlockHash: b3.Hash, FusedPlasma: 21_000,
	})
	e.pool(e.userTx(a9))
	a10 := e.userBlock(alice, 10, a9.Hash, last, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: bob.addr, Amount: u256(9),
		TokenStandard: types.ZnnTokenStandard, Data: []byte{0xff, 0x00}, Difficulty: 3, Nonce: nom.Nonce{Data: [nom.NonceSize]byte{1, 2, 3, 4, 5, 6, 7, 8}},
		FusedPlasma: 22_000,
	})
	e.pool(e.userTx(a10))
	e.pool(e.contractReceive(types.PillarContract, a8.Hash, last))
	e.pool(e.contractReceive(types.TokenContract, b4.Hash, last)) // changes ZNN's total supply

	A, B, C := alice.addr.String(), bob.addr.String(), carol.addr.String()
	P, none := types.PillarContract.String(), makeKey(98).addr.String()
	e.ok("ledger.string")
	for _, addr := range []string{A, B, C, P, none} {
		e.ok("ledger.getFrontierAccountBlock", addr)
		e.ok("ledger.getAccountInfoByAddress", addr)
		e.ok("ledger.getUnconfirmedBlocksByAddress", addr, 0, 10)
		e.ok("ledger.getUnreceivedBlocksByAddress", addr, 0, 50)
		e.ok("ledger.getAccountBlocksByPage", addr, 0, 1024)
		e.ok("ledger.getAccountBlocksByHeight", addr, 1, 1024)
	}
	for _, page := range [][2]int{{0, 0}, {0, 1}, {1, 1}, {0, 3}, {1, 3}, {2, 3}, {3, 3}, {9, 3}, {math.MaxUint32, 1024}} {
		e.ok("ledger.getUnconfirmedBlocksByAddress", A, page[0], page[1])
		e.ok("ledger.getAccountBlocksByPage", A, page[0], page[1])
		e.ok("ledger.getMomentumsByPage", page[0], page[1])
	}
	for _, page := range [][2]int{{0, 0}, {0, 1}, {1, 1}, {2, 1}, {1, 50}, {199, 50}} {
		e.ok("ledger.getUnreceivedBlocksByAddress", A, page[0], page[1])
		e.ok("ledger.getUnreceivedBlocksByAddress", B, page[0], page[1])
	}
	for _, r := range [][2]uint64{{1, 0}, {1, 1}, {2, 2}, {7, 2}, {8, 10}, {9, 1}, {10, 1}, {11, 1}, {math.MaxUint64, 1024}} {
		e.ok("ledger.getAccountBlocksByHeight", A, r[0], r[1])
		e.ok("ledger.getMomentumsByHeight", r[0], r[1])
		e.ok("ledger.getDetailedMomentumsByHeight", r[0], r[1])
	}
	e.ok("ledger.getDetailedMomentumsByHeight", 1, 8)
	e.ok("ledger.getDetailedMomentumsByHeight", 70, 1024)
	e.ok("ledger.getFrontierMomentum")
	for _, h := range []types.Hash{g.Hash, m5.Hash, makeHash(1)} {
		e.ok("ledger.getMomentumByHash", h.String())
	}
	for _, h := range []types.Hash{gen.Detailed.Momentum.Content[0].Hash, a2.Hash, a4.Hash, a5.Hash, b2.Hash, a7.Hash, a10.Hash, wd.Block.Hash, refund.Hash, makeHash(1)} {
		e.ok("ledger.getAccountBlockByHash", h.String())
	}
	for _, ts := range []int64{math.MinInt64, -1, 0, 1, int64(g.TimestampUnix), int64(g.TimestampUnix) + 1, int64(m3.TimestampUnix), int64(m3.TimestampUnix) + 1,
		int64(last.TimestampUnix) + 500, math.MaxInt64 - 62_135_596_800, math.MaxInt64 - 62_135_596_799, math.MaxInt64} {
		e.ok("ledger.getMomentumBeforeTime", ts)
	}

	// Pillar state with real election weights and production statistics.
	e.ok("embedded.pillar.getAll", 0, 10)
	e.ok("embedded.pillar.getAll", 1, 1)
	e.ok("embedded.pillar.getByOwner", makeKey(50).addr.String())
	e.ok("embedded.pillar.getByOwner", A)
	e.ok("embedded.pillar.getByName", "PillarTwo")
	e.ok("embedded.pillar.getByName", "nobody")
	e.ok("embedded.pillar.getDelegatedPillar", A)
	e.ok("embedded.pillar.getDelegatedPillar", makeKey(99).addr.String())
	e.ok("embedded.pillar.getDelegatedPillar", C)
	e.ok("embedded.pillar.getDepositedQsr", A)
	e.ok("embedded.pillar.getQsrRegistrationCost")
	e.ok("embedded.swap.getLegacyPillars")
	e.ok("embedded.swap.getAssets")
	e.ok("embedded.plasma.get", A)
	e.ok("embedded.plasma.get", none)
	e.ok("embedded.plasma.getEntriesByAddress", B, 0, 10)
	e.ok("embedded.token.getAll", 0, 10)
	return e.out
}

// vecLedgerLoss is a chain whose store has lost the third momentum or alice's third block.
func vecLedgerLoss(t *testing.T, momentum bool) *vecScenario {
	alice, bob, prod := makeKey(10), makeKey(11), makeKey(1)
	gen := vecLedgerGenesis(t, alice, bob, prod)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())

	ms, rel := e.mp.GetFrontierMomentumStore()
	first, err := ms.GetAccountStore(alice.addr).Identifier()
	rel()
	vecOK(t, err)
	last, prev := gen.Detailed.Momentum, first.Hash
	blocks := []types.Hash{prev}
	for h := uint64(2); h <= 5; h++ {
		b := e.userBlock(alice, h, prev, last, nom.AccountBlock{
			BlockType: nom.BlockTypeUserSend, ToAddress: bob.addr, Amount: u256(h),
			TokenStandard: types.ZnnTokenStandard, FusedPlasma: 21_000,
		})
		last, prev = e.commit(10, b), b.Hash
		blocks = append(blocks, prev)
	}
	var key []byte
	if !momentum {
		key = append([]byte{0x03}, alice.addr[:]...)
	}
	lost := storage.NewPatch()
	lost.Delete(binary.BigEndian.AppendUint64(append(key, chain.PrefixEntryByHeight), 3))
	e.commitRaw(&nom.Momentum{Version: 1}, lost)

	for height := 0; height <= 7; height++ {
		for _, count := range []int{0, 1, 2, 10} {
			if momentum {
				e.call("ledger.getMomentumsByHeight", height, count)
				e.call("ledger.getDetailedMomentumsByHeight", height, count)
			} else {
				e.call("ledger.getAccountBlocksByHeight", alice.addr, height, count)
			}
		}
	}
	for size := 0; size <= 7; size++ {
		for index := 0; index <= 4; index++ {
			if momentum {
				e.call("ledger.getMomentumsByPage", index, size)
			} else {
				e.call("ledger.getAccountBlocksByPage", alice.addr, index, size)
			}
		}
	}
	if !momentum {
		for _, hash := range blocks {
			e.call("ledger.getAccountBlockByHash", hash)
		}
	}
	return e.out
}

// vecForeignSends is a chain with contract receives whose second send names another address, height
// or type than it was made with. go-zenon-v1 takes them below the height of the contract-receive
// rules, and stores such a send where it says. The chain of the contract gets gaps, blocks above
// its newest one, and blocks in the place of older ones.
func vecForeignSends(t *testing.T) *vecScenario {
	alice, bob, prod := makeKey(10), makeKey(11), makeKey(1)
	gen := vecLedgerGenesis(t, alice, bob, prod)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())
	collect, err := abi_common.CommonABI().PackMethod("CollectReward")
	vecOK(t, err)
	identifier := func(a types.Address) types.HashHeight {
		ms, rel := e.mp.GetFrontierMomentumStore()
		defer rel()
		id, err := ms.GetAccountStore(a).Identifier()
		vecOK(t, err)
		return id
	}

	hashes := []types.Hash{identifier(alice.addr).Hash, identifier(bob.addr).Hash}
	// request lets alice collect new rewards: the receive of this block sends two mints.
	request := func() *nom.AccountBlock {
		key := abi_common.RewardDepositKey(alice.addr)
		value := vecSeed{t: t}.pack(abi_common.CommonABI().PackVariable("rewardDeposit", u256(7), u256(9)))
		rewards := storage.NewPatch()
		vecSeed{t, rewards}.put(types.PillarContract, key[:], value)
		acknowledged, last := e.commitRaw(&nom.Momentum{Version: 1}, rewards), identifier(alice.addr)
		b := e.userBlock(alice, last.Height+1, last.Hash, acknowledged, nom.AccountBlock{
			BlockType: nom.BlockTypeUserSend, ToAddress: types.PillarContract, Data: collect,
			TokenStandard: types.ZnnTokenStandard, FusedPlasma: 200_000,
		})
		hashes = append(hashes, b.Hash)
		return b
	}
	for test, change := range []func(receive, send *nom.AccountBlock){
		func(_, _ *nom.AccountBlock) {},
		func(_, _ *nom.AccountBlock) {},
		func(_, send *nom.AccountBlock) { send.Height += 9 }, // leaves a gap, and stays above
		func(_, send *nom.AccountBlock) { send.Height -= 4 }, // replaces a send
		func(_, send *nom.AccountBlock) { send.Height -= 2 }, // replaces a receive
		// No block is where this one says it is. It can't be received, and neither can the later ones.
		func(_, send *nom.AccountBlock) { send.Address = types.SporkContract },
		func(_, send *nom.AccountBlock) { send.Address, send.Height = types.TokenContract, 2 },
		func(_, send *nom.AccountBlock) { // replaces the first block
			send.Address, send.Height, send.PreviousHash = bob.addr, 1, types.ZeroHash
			send.BlockType = nom.BlockTypeUserSend
		},
		func(receive, send *nom.AccountBlock) {
			send.BlockType, send.FromBlockHash = nom.BlockTypeContractReceive, receive.FromBlockHash
			send.Amount, send.TokenStandard, send.ToAddress = u256(0), types.ZeroTokenStandard, types.ZeroAddress
		},
		func(_, send *nom.AccountBlock) { send.Height += 3 }, // the pool gets a block for this height
	} {
		asked := request()
		receive := e.contractReceive(types.PillarContract, asked.Hash, e.commit(10, asked)).Block
		if len(receive.DescendantBlocks) != 2 {
			t.Fatalf("the receive has %d sends, want 2", len(receive.DescendantBlocks))
		}
		change(receive, receive.DescendantBlocks[1])
		sent := e.commit(10, receive)
		hashes = append(hashes, receive.Hash)
		for i, send := range receive.DescendantBlocks {
			hashes = append(hashes, send.Hash)
			if test < 5 || test == 5 && i == 0 {
				mint := e.contractReceive(types.TokenContract, send.Hash, sent).Block
				e.commit(10, mint)
				hashes = append(hashes, mint.Hash, mint.DescendantBlocks[0].Hash)
			}
		}
	}
	pending := request()
	e.pool(e.contractReceive(types.PillarContract, pending.Hash, e.commit(10, pending)))

	for _, addr := range []types.Address{types.PillarContract, types.TokenContract, types.SporkContract, alice.addr, bob.addr} {
		e.ok("ledger.getFrontierAccountBlock", addr)
		e.ok("ledger.getAccountInfoByAddress", addr)
		e.ok("ledger.getUnconfirmedBlocksByAddress", addr, 0, 10)
		e.ok("ledger.getUnreceivedBlocksByAddress", addr, 0, 50)
	}
	for _, size := range []int{1, 2, 5, 1024} {
		for index := 0; index <= 40/size; index++ {
			e.ok("ledger.getAccountBlocksByPage", types.PillarContract, index, size)
		}
	}
	for from := 1; from <= 40; from++ {
		for _, count := range []int{1, 3} {
			e.ok("ledger.getAccountBlocksByHeight", types.PillarContract, from, count)
		}
	}
	e.ok("ledger.getAccountBlocksByHeight", types.PillarContract, 1, 1024)
	e.ok("ledger.getAccountBlocksByHeight", types.TokenContract, 1, 1024)
	for _, hash := range hashes {
		e.ok("ledger.getAccountBlockByHash", hash)
	}
	for height := uint64(1); height <= 50; height++ {
		e.call("ledger.getDetailedMomentumsByHeight", height, 1)
	}
	return e.out
}
