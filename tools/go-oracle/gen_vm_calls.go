package main

import (
	"crypto/sha256"
	"encoding/base64"
	"math"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/consensus/engine"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/pillar"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/token"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
	"github.com/0x3639/go-zenon-v1/internal/vm/vmerr"
)

// SeededCalls holds calls on contract states that no chain of blocks reaches. Chain is replayed
// first; it activates DynamicPlasmaSpork at its last momentum. Every call runs twice, on the
// state of the momentum before the last one and on the state of the last one.
type SeededCalls struct {
	Chain       ReplayVector `json:"chain"`
	SporkHeight uint64       `json:"spork_height"`
	Cases       []SeededCall `json:"cases"`
}

// SeededCall is the receive of one send. SeedHex is the batch of writes that brings the store of
// the contract from the state of the chain into the state of the case.
type SeededCall struct {
	Name        string            `json:"name"`
	Description string            `json:"description"`
	SeedHex     string            `json:"seed_hex"`
	SendHash    string            `json:"send_hash"`
	Send        SendTemplate      `json:"send"`
	Epoch       *EpochSnap        `json:"epoch,omitempty"`
	BeforeSpork SeededCallOutcome `json:"before_spork"`
	AfterSpork  SeededCallOutcome `json:"after_spork"`
}

// EpochSnap is what the consensus reports about an epoch. Stats is null when it has none.
type EpochSnap struct {
	Epoch uint64          `json:"epoch"`
	Stats *EpochStatsSnap `json:"stats"`
}

type EpochStatsSnap struct {
	TotalWeightDec string                `json:"total_weight_dec"`
	Pillars        []PillarEpochStatSnap `json:"pillars"`
}

type PillarEpochStatSnap struct {
	Name      string `json:"name"`
	Produced  uint32 `json:"produced"`
	Expected  uint32 `json:"expected"`
	WeightDec string `json:"weight_dec"`
}

// SeededCallOutcome has the class ok (with the writes and sends of the method), revert (the
// contract receives with status 2) or abort (there is no receive).
type SeededCallOutcome struct {
	Class       string           `json:"class"`
	Error       *string          `json:"error,omitempty"`
	ChangesHex  string           `json:"changes_hex,omitempty"`
	ChangesHash string           `json:"changes_hash,omitempty"`
	Sends       []DescendantSend `json:"sends,omitempty"`
}

type DescendantSend struct {
	ToAddress     string `json:"to_address"`
	TokenStandard string `json:"token_standard"`
	AmountDec     string `json:"amount_dec"`
	DataHex       string `json:"data_hex"`
}

type callSpec struct {
	name, description string
	send              nom.AccountBlock
	seed              func(ctx abi_common.VmContext)
	// stats replaces the consensus for calls that settle an epoch.
	stats *epochStats
}

// epochStats reports one epoch in place of the consensus. No pillar has a delegation record.
type epochStats struct {
	engine.EpochStatsProvider
	epoch uint64
	stats *engine.EpochStats
}

func (e *epochStats) EpochStats(_ *chain.MomentumStore, epoch uint64) (*engine.EpochStats, error) {
	if epoch != e.epoch {
		panic("only one epoch is due")
	}
	return e.stats, nil
}

func (e *epochStats) GetPillarDelegationsByEpoch(*chain.MomentumStore, uint64) (map[string]*engine.PillarDelegationDetail, error) {
	return nil, nil
}

func (e *epochStats) snap() *EpochSnap {
	out := &EpochSnap{Epoch: e.epoch}
	if e.stats != nil {
		out.Stats = &EpochStatsSnap{TotalWeightDec: e.stats.TotalWeight.String()}
		for _, p := range e.stats.Pillars {
			out.Stats.Pillars = append(out.Stats.Pillars, PillarEpochStatSnap{
				Name: p.Name, Produced: p.ProducedBlockNum, Expected: p.ExpectedBlockNum, WeightDec: p.Weight.String(),
			})
		}
	}
	return out
}

// runSeededCall seeds the state of the contract at height and lets it receive the send.
func (z *mockChain) runSeededCall(spec callSpec, height uint64) (seedHex string, out SeededCallOutcome) {
	id := withFrontierStore(z, func(ms *chain.MomentumStore) types.HashHeight { return must(ms.ByHeight(height)).Identifier() })
	ms, release, err := z.momentums.GetMomentumStoreAt(id)
	mustNoErr(err)
	defer release()
	config := supervisor.AccountVmContextConfig{
		Address: spec.send.ToAddress, MomentumStore: ms, Params: z.params,
		EpochStats: z.consensus, ChainCache: z.chainCache, StoreLoader: z.momentums.GetMomentumStoreAt,
	}
	if spec.stats != nil {
		spec.stats.EpochStatsProvider = z.consensus
		config.EpochStats = spec.stats
	}
	seeded := supervisor.NewAccountVmContext(config)
	defer seeded.Release()
	spec.seed(seeded)

	config.BaseAccountStore = seeded.GetAccountStore()
	ctx := supervisor.NewAccountVmContext(config)
	defer ctx.Release()
	method := must(z.supervisor.Registry().GetMethod(must(ctx.SporkMaskErr()), spec.send.ToAddress, spec.send.Data))
	sends, err := method.ReceiveBlock(ctx, &spec.send)
	seedHex = toHex(seeded.Changes().Dump())
	switch {
	case vmerr.IsInternalError(err):
		return seedHex, SeededCallOutcome{Class: "abort", Error: errStr(err)}
	case err != nil:
		return seedHex, SeededCallOutcome{Class: "revert", Error: errStr(err)}
	}
	out = SeededCallOutcome{Class: "ok", ChangesHex: toHex(ctx.Changes().Dump()), ChangesHash: ctx.ChangesHash().String()}
	for _, s := range sends {
		out.Sends = append(out.Sends, DescendantSend{
			ToAddress: s.ToAddress.String(), TokenStandard: s.TokenStandard.String(), AmountDec: s.Amount.String(), DataHex: toHex(s.Data),
		})
	}
	return seedHex, out
}

func (z *mockChain) seededCall(spec callSpec, sporkHeight uint64) SeededCall {
	spec.send.BlockType = nom.BlockTypeUserSend
	spec.send.Hash = types.NewHash([]byte(spec.name))
	seedHex, before := z.runSeededCall(spec, sporkHeight-1)
	seedAgain, after := z.runSeededCall(spec, sporkHeight)
	if seedHex != seedAgain {
		panic(spec.name + ": the seed depends on the momentum")
	}
	out := SeededCall{
		Name: spec.name, Description: spec.description, SeedHex: seedHex,
		SendHash: spec.send.Hash.String(),
		Send: SendTemplate{
			Address: spec.send.Address.String(), ToAddress: spec.send.ToAddress.String(),
			TokenStandard: spec.send.TokenStandard.String(), AmountDec: spec.send.Amount.String(), DataHex: toHex(spec.send.Data),
		},
		BeforeSpork: before, AfterSpork: after,
	}
	if spec.stats != nil {
		out.Epoch = spec.stats.snap()
	}
	return out
}

// signLegacyPillar signs the message that claims a pillar slot of the legacy network for owner.
func signLegacyPillar(priv [32]byte, owner types.Address) (publicKey, signature string, keyIDHash types.Hash) {
	const header, prefix = "Zenon secp256k1 signature:", "ZNN swap retrieve legacy pillar "
	public := must(crypto.ScalarBaseMult(priv))
	publicKey = base64.StdEncoding.EncodeToString(public[:])
	body := prefix + publicKey + " " + owner.String()
	message := append([]byte{byte(len(header))}, header...)
	message = append(append(message, byte(len(body))), body...)
	once := sha256.Sum256(message)
	digest := sha256.Sum256(once[:])
	recoverable := must(crypto.SignRecoverable(digest[:], priv[:]))
	signature = base64.StdEncoding.EncodeToString(append([]byte{recoverable[64] + 31}, recoverable[:64]...))
	return publicKey, signature, must(pillar.CheckSwapSignatureLegacyPillar(owner, publicKey, signature))
}

func seededCallSpecs(z *mockChain, sporkHeight uint64) []callSpec {
	one, ten := common.OneUint256(), common.FromUint64(10)
	call := func(from, to types.Address, data []byte) nom.AccountBlock {
		return nom.AccountBlock{Address: from, ToAddress: to, Data: data}
	}
	pay := func(from, to types.Address, zts types.ZenonTokenStandard, amount common.Uint256, data []byte) nom.AccountBlock {
		return nom.AccountBlock{Address: from, ToAddress: to, TokenStandard: zts, Amount: amount, Data: data}
	}

	// Pillar.Update with epoch 1 due and epoch 0 settled.
	const epoch = 1
	update := call(Pillar1.Address, types.PillarContract, abi_common.PackUpdate())
	due := func(ctx abi_common.VmContext) {
		mustNoErr(abi_common.SaveLastUpdate(ctx, 0))
		mustNoErr(abi_common.SaveLastEpochUpdate(ctx, epoch-1))
	}
	producing := &engine.EpochStats{
		Epoch: epoch, TotalWeight: common.FromUint64(1000),
		Pillars: map[string]*engine.PillarEpochStat{
			Pillar1Name: {Name: Pillar1Name, ProducedBlockNum: 9, ExpectedBlockNum: 10, Weight: common.FromUint64(1000)},
		},
	}

	burned := types.NewZenonTokenStandard([]byte("burned"))
	fusion := types.NewHash([]byte("fusion"))
	guardians := []types.Address{User1.Address, User2.Address, User3.Address, User4.Address, User5.Address}
	secure := func(ctx abi_common.VmContext) {
		mustNoErr(abi_common.SaveSecurityInfo(ctx, &abi_common.SecurityInfo{
			Guardians: guardians, GuardiansVotes: make([]types.Address, len(guardians)), AdministratorDelay: 10, SoftDelay: 10,
		}))
	}
	key := deriveShortCoordKey(false, false)
	future := newUnwrapRequest("registered in the future", evmTokenA, 1)

	var legacyKey [32]byte
	legacyKey[31] = 7
	legacyPublic, legacySignature, legacyID := signLegacyPillar(legacyKey, User1.Address)
	config := z.params.Config()

	return []callSpec{
		{
			name: "deposit_qsr_overflow", description: "DepositQsr of 1 on a deposit of 2^256-1 (go-zenon-v1 #160)",
			send: pay(User1.Address, types.PillarContract, types.QsrTokenStandard, one, abi_common.PackDepositQsr()),
			seed: func(ctx abi_common.VmContext) {
				mustNoErr(abi_common.SaveQsrDeposit(ctx, User1.Address, common.MaxUint256()))
			},
		},
		{
			name: "burn_more_than_the_supply", description: "Burn of 10 tokens with a total supply of 5 (go-zenon-v1 #160)",
			send: pay(User1.Address, types.TokenContract, burned, ten, abi_common.PackTokenBurn()),
			seed: func(ctx abi_common.VmContext) {
				mustNoErr(token.SaveTokenInfo(ctx, &token.TokenInfo{
					TokenStandard: burned, Owner: User1.Address, TokenName: "Burned", TokenSymbol: "BURN", TokenDomain: "zenon.network",
					TotalSupply: common.FromUint64(5), MaxSupply: common.FromUint64(100), IsMintable: true, IsBurnable: true,
				}))
				mustNoErr(ctx.AddBalance(burned, ten))
			},
		},
		{
			name: "cancel_more_than_is_fused", description: "CancelFuse of 10 with 5 fused for the beneficiary (go-zenon-v1 #160)",
			send: call(User1.Address, types.PlasmaContract, pack(plasma.ABI(), "CancelFuse", fusion)),
			seed: func(ctx abi_common.VmContext) {
				mustNoErr(plasma.SaveFusionInfo(ctx, &plasma.FusionInfo{
					Owner: User1.Address, Id: fusion, Amount: ten, ExpirationHeight: 1, Beneficiary: User9.Address,
				}))
				mustNoErr(plasma.SaveFusedAmount(ctx, User9.Address, common.FromUint64(5)))
			},
		},
		{
			name: "reward_overflow", description: "Pillar.Update rewards an address that has 2^256-1 to collect (go-zenon-v1 #160)",
			send: update, stats: &epochStats{epoch: epoch, stats: producing},
			seed: func(ctx abi_common.VmContext) {
				due(ctx)
				mustNoErr(abi_common.SaveRewardDeposit(ctx, &abi_common.RewardDeposit{Address: Pillar1.Address, Znn: common.MaxUint256()}))
			},
		},
		{
			name: "pillar_without_delegations", description: "Pillar.Update for a pillar that gives everything away and has no delegation record (go-zenon-v1 #165)",
			send: update, stats: &epochStats{epoch: epoch, stats: producing}, seed: due,
		},
		{
			name: "epoch_without_stats", description: "Pillar.Update when the consensus has no stats of the epoch (go-zenon-v1 #165)",
			send: update, stats: &epochStats{epoch: epoch}, seed: due,
		},
		{
			name: "register_legacy_without_slots", description: "RegisterLegacy with an entry of 0 pillars (go-zenon-v1 #161)",
			send: pay(User1.Address, types.PillarContract, types.ZnnTokenStandard, config.PillarRegisterZnnAmount,
				pack(pillar.ABI(), "RegisterLegacy", "legacy", User8.Address, User8.Address, uint8(0), uint8(100), legacyPublic, legacySignature)),
			seed: func(ctx abi_common.VmContext) {
				// SaveLegacyPillarEntry deletes an entry of 0.
				entry := pillar.LegacyPillarEntryKey(legacyID)
				mustNoErr(ctx.SetStorage(entry[:], must(pillar.ABI().PackVariable("LegacyPillarEntry", uint8(0)))))
				mustNoErr(abi_common.SaveQsrDeposit(ctx, User1.Address, config.PillarRegisterQsrBaseAmount))
			},
		},
		{
			name: "time_challenge_overflow", description: "ChangeAdministrator with a challenge that started at 2^64-6 and a delay of 10 (go-zenon-v1 #162)",
			send: call(User5.Address, types.BridgeContract, pack(bridge.ABI(), "ChangeAdministrator", User1.Address)),
			seed: func(ctx abi_common.VmContext) {
				secure(ctx)
				mustNoErr(abi_common.SaveTimeChallengeInfo(ctx, &abi_common.TimeChallengeInfo{
					MethodName: "ChangeAdministrator", ParamsHash: types.NewHash(User1.Address[:]), ChallengeStartHeight: math.MaxUint64 - 5,
				}))
			},
		},
		{
			name: "redeem_before_the_registration", description: "Redeem of a request that was registered at a later momentum (go-zenon-v1 #155)",
			send: call(User2.Address, types.BridgeContract, future.redeemCall()),
			seed: func(ctx abi_common.VmContext) {
				secure(ctx)
				mustNoErr(bridge.SaveBridgeInfo(ctx, &bridge.BridgeInfo{
					Administrator: User5.Address, CompressedTssECDSAPubKey: key.compressedB64,
					DecompressedTssECDSAPubKey: base64.StdEncoding.EncodeToString(key.padded), Metadata: "{}",
				}))
				mustNoErr(bridge.SaveOrchestratorInfo(ctx, &bridge.OrchestratorInfo{
					WindowSize: 6, KeyGenThreshold: 3, ConfirmationsToFinality: 15, EstimatedMomentumTime: 10,
				}))
				mustNoErr(bridge.SaveNetworkInfo(ctx, &bridge.NetworkInfo{
					NetworkClass: bridge.NetworkClassEVM, Id: evmChainID, Name: "Ethereum", ContractAddress: evmBridgeAddress, Metadata: "{}",
					TokenPairs: []bridge.TokenPair{{
						TokenStandard: types.ZnnTokenStandard, TokenAddress: evmTokenA, Bridgeable: true, Redeemable: true,
						MinAmount: one, RedeemDelay: redeemDelay, Metadata: "{}",
					}},
				}))
				mustNoErr(bridge.SaveUnwrapTokenRequest(ctx, &bridge.UnwrapTokenRequest{
					TransactionHash: future.txHash, RegistrationMomentumHeight: sporkHeight + 100,
					NetworkClass: bridge.NetworkClassEVM, ChainId: evmChainID, ToAddress: User3.Address,
					TokenAddress: evmTokenA, TokenStandard: types.ZnnTokenStandard, Amount: future.amount,
				}))
				mustNoErr(ctx.AddBalance(types.ZnnTokenStandard, future.amount))
			},
		},
	}
}

// recordSeededCalls uses epochs of 30 momentums, so that an epoch is due soon.
func recordSeededCalls() SeededCalls {
	const updateMinMomentums = 20
	configure := func(cfg *common.ProtocolParamsConfig) {
		configureBridge(cfg)
		setEpochDuration(cfg, 300)
		cfg.EpochUpdateGracePeriodSec = 1
		cfg.UpdateMinMomentumHeightDiff = updateMinMomentums
	}
	overrides := bridgeOverrides()
	overrides["RewardTimeLimit"] = int64(1)
	overrides["UpdateMinNumMomentums"] = uint64(updateMinMomentums)
	var out SeededCalls
	out.Chain = recordReplay("seeded_calls", "The chain below the seeded calls", configure, overrides, func(r *recorder) {
		out.Cases = nil
		r.momentumsTo(r.scheduleSpork("BridgeAndLiquiditySpork") + 1)
		r.momentumsTo(70)
		out.SporkHeight = r.scheduleSpork("DynamicPlasmaSpork")
		r.momentumsTo(out.SporkHeight)
		for _, spec := range seededCallSpecs(r.mockChain, out.SporkHeight) {
			out.Cases = append(out.Cases, r.seededCall(spec, out.SporkHeight))
		}
	})
	return out
}
