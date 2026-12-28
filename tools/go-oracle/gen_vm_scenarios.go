package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"fmt"
	"math"
	"math/big"
	"sort"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/codec/abi"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/crypto"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/pow"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/htlc"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/pillar"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/ptlc"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/sentinel"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/stake"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/token"
	"github.com/0x3639/go-zenon-v1/internal/vm/supervisor"
	"github.com/0x3639/go-zenon-v1/internal/vm/verifier"
	"github.com/0x3639/go-zenon-v1/internal/vm/vmerr"
)

type VMScenariosVectors struct {
	Meta         VectorMeta           `json:"meta"`
	Scenarios    []VMScenarioVector   `json:"scenarios"`
	PillarEpochs []PillarEpochsVector `json:"pillar_epochs"`
}

type VMScenarioSetup struct {
	Genesis            string                 `json:"genesis"`
	ChainIdentifier    uint64                 `json:"chain_identifier"`
	EpochDurationSecs  int64                  `json:"epoch_duration_secs"`
	ConstantsOverrides map[string]interface{} `json:"constants_overrides,omitempty"`
}

type VMScenarioVector struct {
	Name        string          `json:"name"`
	Description string          `json:"description"`
	Setup       VMScenarioSetup `json:"setup"`
	Steps       []VMTraceStep   `json:"steps"`
}

type FrontierMomentumSnap struct {
	Height          uint64 `json:"height"`
	Hash            string `json:"hash"`
	Version         uint64 `json:"version"`
	TimestampUnix   uint64 `json:"timestamp_unix"`
	NextFusionPrice uint64 `json:"next_fusion_price"`
	NextWorkPrice   uint64 `json:"next_work_price"`
}

type AccountSnap struct {
	Address      string             `json:"address"`
	Height       uint64             `json:"height"`
	FrontierHash string             `json:"frontier_hash"`
	Balances     []TokenBalancePair `json:"balances"`
}

type DescendantBlockSnap struct {
	Hash          string `json:"hash"`
	Height        uint64 `json:"height"`
	Address       string `json:"address"`
	ToAddress     string `json:"to_address"`
	TokenStandard string `json:"token_standard"`
	AmountDec     string `json:"amount_dec"`
	DataHex       string `json:"data_hex"`
}

type ContractReceiveSnap struct {
	Hash                 string                `json:"hash"`
	Height               uint64                `json:"height"`
	Address              string                `json:"address"`
	FromBlockHash        string                `json:"from_block_hash"`
	MomentumAcknowledged HashHeightField       `json:"momentum_acknowledged"`
	DataHex              string                `json:"data_hex"`
	StatusCode           uint64                `json:"status_code"` // 1=success, 2=fail
	ChangesHash          string                `json:"changes_hash"`
	ContractError        *string               `json:"contract_error,omitempty"`
	DescendantBlocks     []DescendantBlockSnap `json:"descendant_blocks"`
}

type SubmittedBlockSnap struct {
	BlockType            uint64          `json:"block_type"`
	Hash                 string          `json:"hash"`
	PreviousHash         string          `json:"previous_hash"`
	Height               uint64          `json:"height"`
	MomentumAcknowledged HashHeightField `json:"momentum_acknowledged"`
	Address              string          `json:"address"`
	ToAddress            string          `json:"to_address"`
	TokenStandard        string          `json:"token_standard"`
	AmountDec            string          `json:"amount_dec"`
	FromBlockHash        string          `json:"from_block_hash"`
	DataHex              string          `json:"data_hex"`
	FusedPlasma          uint64          `json:"fused_plasma"`
	Difficulty           uint64          `json:"difficulty"`
	NonceHex             string          `json:"nonce_hex"`
	BasePlasma           uint64          `json:"base_plasma"`
	TotalPlasma          uint64          `json:"total_plasma"`
	ChangesHash          string          `json:"changes_hash"`
	ProtoHex             string          `json:"proto_hex"`
}

type VMTraceStep struct {
	StepIndex       int                    `json:"step_index"`
	Action          string                 `json:"action"`
	Description     string                 `json:"description"`
	SubmittedBlock  *SubmittedBlockSnap    `json:"submitted_block,omitempty"`
	SendError       *string                `json:"send_error,omitempty"`
	ContractReceive *ContractReceiveSnap   `json:"contract_receive,omitempty"`
	Frontier        FrontierMomentumSnap   `json:"frontier_momentum"`
	TrackedAccounts []AccountSnap          `json:"tracked_accounts,omitempty"`
	Details         map[string]interface{} `json:"details,omitempty"`
}

func pack(contract abi.ABI, method string, args ...any) []byte {
	return must(contract.PackMethod(method, args...))
}

// reject submits a block that must be refused with want and returns v1's exact error.
func (z *mockChain) reject(b *nom.AccountBlock, want error) error {
	_, err := z.submit(b)
	if !errors.Is(err, want) {
		panic(fmt.Sprintf("expected rejection with %v, got %v", want, err))
	}
	return err
}

func (z *mockChain) rejectSend(b *nom.AccountBlock, want error) error {
	b.BlockType = nom.BlockTypeUserSend
	return z.reject(b, want)
}

// withFrontierContext runs read with the VM context contract code sees at the frontier.
func withFrontierContext[T any](z *mockChain, contract types.Address, read func(ctx abi_common.VmContext) T) T {
	return withFrontierStore(z, func(ms *chain.MomentumStore) T {
		ctx := supervisor.NewAccountVmContext(supervisor.AccountVmContextConfig{
			Address: contract, MomentumStore: ms, Params: z.params, EpochStats: z.consensus,
		})
		defer ctx.Release()
		return read(ctx)
	})
}

// The structs below are the parts of v1's RPC answers that go into the vectors.

type plasmaSnap struct {
	CurrentPlasma uint64 `json:"currentPlasma"`
	MaxPlasma     uint64 `json:"maxPlasma"`
	QsrAmount     string `json:"qsrAmount"`
}

func (z *mockChain) plasma(addr types.Address) (out plasmaSnap) {
	z.rpc(&out, "embedded.plasma.get", addr.String())
	return out
}

type tokenSnap struct {
	TotalSupply string `json:"totalSupply"`
	MaxSupply   string `json:"maxSupply"`
}

func (z *mockChain) token(zts types.ZenonTokenStandard) (out tokenSnap) {
	z.rpc(&out, "embedded.token.getByZts", zts.String())
	return out
}

type delegationSnap struct {
	Name   string `json:"name"`
	Weight string `json:"weight"`
}

// delegatedPillar returns nil when addr does not delegate.
func (z *mockChain) delegatedPillar(addr types.Address) (out *delegationSnap) {
	z.rpc(&out, "embedded.pillar.getDelegatedPillar", addr.String())
	return out
}

type bridgeInfoSnap struct {
	CompressedTssECDSAPubKey   string `json:"compressedTssECDSAPubKey"`
	DecompressedTssECDSAPubKey string `json:"decompressedTssECDSAPubKey"`
	AllowKeyGen                bool   `json:"allowKeyGen"`
	TssNonce                   uint64 `json:"tssNonce"`
}

func (z *mockChain) bridgeInfo() (out bridgeInfoSnap) {
	z.rpc(&out, "embedded.bridge.getBridgeInfo")
	return out
}

type rewardSnap struct{ Znn, Qsr *big.Int }

func (z *mockChain) uncollectedReward(contract string, addr types.Address) rewardSnap {
	var out struct {
		Znn string `json:"znnAmount"`
		Qsr string `json:"qsrAmount"`
	}
	z.rpc(&out, "embedded."+contract+".getUncollectedReward", addr.String())
	return rewardSnap{mustBig(out.Znn), mustBig(out.Qsr)}
}

func mustBig(decimal string) *big.Int {
	v, ok := new(big.Int).SetString(decimal, 10)
	if !ok {
		panic("invalid decimal " + decimal)
	}
	return v
}

func (z *mockChain) rpcString(method string, params ...any) (out string) {
	z.rpc(&out, method, params...)
	return out
}

func snapFrontier(z *mockChain) FrontierMomentumSnap {
	m := z.frontier()
	return FrontierMomentumSnap{
		Height:          m.Height,
		Hash:            m.Hash.String(),
		Version:         m.Version,
		TimestampUnix:   m.TimestampUnix,
		NextFusionPrice: m.NextFusionPrice,
		NextWorkPrice:   m.NextWorkPrice,
	}
}

func snapAccounts(z *mockChain, addrs ...types.Address) []AccountSnap {
	out := make([]AccountSnap, 0, len(addrs))
	for _, a := range addrs {
		out = append(out, withFrontierAccount(z, a, func(as *chain.AccountStore) AccountSnap {
			frontier := must(as.Identifier())
			bals := []TokenBalancePair{}
			for zts, amt := range must(as.GetBalanceMap()) {
				if !amt.IsZero() {
					bals = append(bals, TokenBalancePair{TokenStandard: zts.String(), AmountDec: amt.String()})
				}
			}
			sort.Slice(bals, func(i, j int) bool { return bals[i].TokenStandard < bals[j].TokenStandard })
			return AccountSnap{
				Address:      a.String(),
				Height:       frontier.Height,
				FrontierHash: frontier.Hash.String(),
				Balances:     bals,
			}
		}))
	}
	return out
}

func snapBlock(b *nom.AccountBlock) *SubmittedBlockSnap {
	if b == nil {
		return nil
	}
	return &SubmittedBlockSnap{
		BlockType:            b.BlockType,
		Hash:                 b.Hash.String(),
		PreviousHash:         b.PreviousHash.String(),
		Height:               b.Height,
		MomentumAcknowledged: HashHeightField{Hash: b.MomentumAcknowledged.Hash.String(), Height: b.MomentumAcknowledged.Height},
		Address:              b.Address.String(),
		ToAddress:            b.ToAddress.String(),
		TokenStandard:        b.TokenStandard.String(),
		AmountDec:            b.Amount.String(),
		FromBlockHash:        b.FromBlockHash.String(),
		DataHex:              toHex(b.Data),
		FusedPlasma:          b.FusedPlasma,
		Difficulty:           b.Difficulty,
		NonceHex:             toHex(b.Nonce.Data[:]),
		BasePlasma:           b.BasePlasma,
		TotalPlasma:          b.TotalPlasma,
		ChangesHash:          b.ChangesHash.String(),
		ProtoHex:             toHex(must(b.SerializeProto())),
	}
}

// snapContractReceive returns the confirmed contract receive of sendHash, or nil. A receive
// whose method failed must have failed with expectedContractErr.
func snapContractReceive(z *mockChain, sendHash types.Hash, expectedContractErr error) *ContractReceiveSnap {
	recv := z.blockWhichReceives(sendHash)
	if recv == nil {
		return nil
	}
	var status uint64
	if len(recv.Data) == 8 {
		status = binary.BigEndian.Uint64(recv.Data)
	}
	var contractErr error
	if status == 2 {
		contractErr = z.contractError(recv)
	}
	if !errors.Is(contractErr, expectedContractErr) {
		panic(fmt.Sprintf("receive of %s: expected contract error %v, got %v", sendHash, expectedContractErr, contractErr))
	}
	desc := make([]DescendantBlockSnap, len(recv.DescendantBlocks))
	for i, d := range recv.DescendantBlocks {
		desc[i] = DescendantBlockSnap{
			Hash:          d.Hash.String(),
			Height:        d.Height,
			Address:       d.Address.String(),
			ToAddress:     d.ToAddress.String(),
			TokenStandard: d.TokenStandard.String(),
			AmountDec:     d.Amount.String(),
			DataHex:       toHex(d.Data),
		}
	}
	return &ContractReceiveSnap{
		Hash:                 recv.Hash.String(),
		Height:               recv.Height,
		Address:              recv.Address.String(),
		FromBlockHash:        recv.FromBlockHash.String(),
		MomentumAcknowledged: HashHeightField{Hash: recv.MomentumAcknowledged.Hash.String(), Height: recv.MomentumAcknowledged.Height},
		DataHex:              toHex(recv.Data),
		StatusCode:           status,
		ChangesHash:          recv.ChangesHash.String(),
		ContractError:        errStr(contractErr),
		DescendantBlocks:     desc,
	}
}

// =====================================================================
// Scenario 1: Basic ZNN Transfer & Receive
// =====================================================================
func scenarioBasicTransfer(z *mockChain) VMScenarioVector {
	tracked := []types.Address{User1.Address, User2.Address}
	sc := VMScenarioVector{
		Name:        "basic_transfer_and_receive",
		Description: "User1 sends 100 ZNN to User2, momentum confirms, User2 receives and balances/heights advance.",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	sendBlk := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     User2.Address,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(100 * Zexp),
		Data:          []byte("payment-1"),
	})
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "send",
		Description:     "User1 sends 100 ZNN to User2 and momentum confirms",
		SubmittedBlock:  snapBlock(sendBlk),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	recvBlk := z.receive(sendBlk)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "receive",
		Description:     "User2 receives 100 ZNN from User1 and momentum confirms",
		SubmittedBlock:  snapBlock(recvBlk),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	return sc
}

// =====================================================================
// Scenario 2: Failed Contract Call Refund (User->Contract)
// =====================================================================
func scenarioFailedContractRefund(z *mockChain) VMScenarioVector {
	tracked := []types.Address{Pillar4.Address, types.PillarContract}
	sc := VMScenarioVector{
		Name:        "failed_contract_call_refund",
		Description: "Pillar4 sends 15,000 ZNN to Pillar.Register without depositing QSR; ContractReceive fails (status=2) with ErrNotEnoughDepositedQsr and emits ContractSend refunding 15,000 ZNN.",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	sendBlk := z.send(&nom.AccountBlock{
		Address:       Pillar4.Address,
		ToAddress:     types.PillarContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().PillarRegisterZnnAmount,
		Data:          pack(pillar.ABI(), "Register", Pillar4Name, Pillar4.Address, Pillar4.Address, uint8(0), uint8(100)),
	})
	z.insertMomentums(2)
	cr := snapContractReceive(z, sendBlk.Hash, vmerr.ErrNotEnoughDepositedQsr)
	if cr == nil || cr.StatusCode != 2 || len(cr.DescendantBlocks) != 1 {
		panic(fmt.Sprintf("expected failed ContractReceive with 1 refund descendant, got %+v", cr))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "contract_call_failed_refund",
		Description:     "Pillar.Register without QSR deposit fails in ReceiveBlock and emits 15,000 ZNN refund ContractSend",
		SubmittedBlock:  snapBlock(sendBlk),
		ContractReceive: cr,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	recvs := z.receiveAll(Pillar4.Address)
	z.insertMomentum()
	if len(recvs) != 1 {
		panic(fmt.Sprintf("expected 1 refund receive, got %d", len(recvs)))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "receive_refund",
		Description:     "Pillar4 receives refunded 15,000 ZNN restoring genesis balance of 16,000 ZNN",
		SubmittedBlock:  snapBlock(recvs[0]),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	return sc
}

// =====================================================================
// Scenario 3: Plasma Fuse, Early Cancel Failure, and Expired Cancel
// =====================================================================
func scenarioPlasmaFuseCancel(z *mockChain) VMScenarioVector {
	tracked := []types.Address{User1.Address, User6.Address, types.PlasmaContract}
	sc := VMScenarioVector{
		Name:        "plasma_fuse_and_cancel",
		Description: "User1 fuses 50 QSR for User6, User6 gains 105,000 plasma, early CancelFuse fails, after FuseExpiration (10) CancelFuse refunds 50 QSR to User1.",
		Setup: VMScenarioSetup{
			Genesis:            "mock",
			ChainIdentifier:    100,
			EpochDurationSecs:  int64(z.params.Config().EpochDurationSec),
			ConstantsOverrides: map[string]interface{}{"FuseExpiration": uint64(10)},
		},
	}

	// Step 0: Fuse 50 QSR for User6
	fuseSend := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        common.FromUint64(50 * Zexp),
		Data:          pack(plasma.ABI(), "Fuse", User6.Address),
	})
	z.insertMomentums(2)
	u6Plasma := z.plasma(User6.Address)
	fuseId := fuseSend.Hash
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "plasma_fuse",
		Description:     "User1 fuses 50 QSR for User6",
		SubmittedBlock:  snapBlock(fuseSend),
		ContractReceive: snapContractReceive(z, fuseSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"fusion_id":            fuseId.String(),
			"user6_current_plasma": u6Plasma.CurrentPlasma,
			"user6_max_plasma":     u6Plasma.MaxPlasma,
			"user6_qsr_amount":     u6Plasma.QsrAmount,
		},
	})

	// Step 1: Attempt early cancel before FuseExpiration
	earlyCancel := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.PlasmaContract,
		Data:      pack(plasma.ABI(), "CancelFuse", fuseId),
	})
	z.insertMomentums(2)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "plasma_cancel_early_fail",
		Description:     "Early CancelFuse before expiration fails (status=2)",
		SubmittedBlock:  snapBlock(earlyCancel),
		ContractReceive: snapContractReceive(z, earlyCancel.Hash, vmerr.ErrRevokeNotDue),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 2: Advance past FuseExpiration and cancel
	z.insertMomentums(12)
	cancelSend := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.PlasmaContract,
		Data:      pack(plasma.ABI(), "CancelFuse", fuseId),
	})
	z.insertMomentums(2)
	u6After := z.plasma(User6.Address)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "plasma_cancel_expired_ok",
		Description:     "CancelFuse after FuseExpiration succeeds and emits 50 QSR refund to User1",
		SubmittedBlock:  snapBlock(cancelSend),
		ContractReceive: snapContractReceive(z, cancelSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"user6_current_plasma": u6After.CurrentPlasma,
			"user6_max_plasma":     u6After.MaxPlasma,
			"user6_qsr_amount":     u6After.QsrAmount,
		},
	})

	// Step 3: User1 receives refunded 50 QSR
	recvs := z.receiveAll(User1.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       3,
		Action:          "receive_refund",
		Description:     "User1 receives refunded 50 QSR",
		SubmittedBlock:  snapBlock(recvs[0]),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	return sc
}

// =====================================================================
// Scenario 4: Token Issue, Mint, and Burn
// =====================================================================
func scenarioTokenIssueMintBurn(z *mockChain) VMScenarioVector {
	tracked := []types.Address{User1.Address, User2.Address, types.TokenContract}
	sc := VMScenarioVector{
		Name:        "token_issue_mint_burn",
		Description: "User1 issues a mintable/burnable ZTS token (supply 100,000 / max 1,000,000), mints 50,000 to User2, User2 burns 20,000.",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	// Step 0: IssueToken
	issueSend := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.TokenContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().TokenIssueFeeZnn,
		Data: pack(token.ABI(), "IssueToken",
			"OracleToken", "OTK", "oracle.zenon.network",
			big.NewInt(100000), big.NewInt(1000000), uint8(2),
			true, true, false,
		),
	})
	z.insertMomentums(2)
	zts := types.NewZenonTokenStandard(issueSend.Hash[:])
	tokInfo := z.token(zts)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "token_issue",
		Description:     "User1 issues OracleToken (OTK) paying 1 ZNN fee; TokenContract emits initial 100,000 OTK to User1",
		SubmittedBlock:  snapBlock(issueSend),
		ContractReceive: snapContractReceive(z, issueSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"token_standard": zts.String(),
			"total_supply":   tokInfo.TotalSupply,
			"max_supply":     tokInfo.MaxSupply,
		},
	})

	// Step 1: User1 receives initial supply & mints 50,000 to User2
	z.receiveAll(User1.Address)
	z.insertMomentum()
	mintSend := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.TokenContract,
		Data:      pack(token.ABI(), "Mint", zts, big.NewInt(50000), User2.Address),
	})
	z.insertMomentums(2)
	tokAfterMint := z.token(zts)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "token_mint",
		Description:     "User1 mints 50,000 OTK to User2; totalSupply rises to 150,000",
		SubmittedBlock:  snapBlock(mintSend),
		ContractReceive: snapContractReceive(z, mintSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"token_standard": zts.String(),
			"total_supply":   tokAfterMint.TotalSupply,
		},
	})

	// Step 2: User2 receives 50,000 OTK and burns 20,000 OTK
	z.receiveAll(User2.Address)
	z.insertMomentum()
	burnSend := z.send(&nom.AccountBlock{
		Address:       User2.Address,
		ToAddress:     types.TokenContract,
		TokenStandard: zts,
		Amount:        common.FromUint64(20000),
		Data:          pack(token.ABI(), "Burn"),
	})
	z.insertMomentums(2)
	tokAfterBurn := z.token(zts)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "token_burn",
		Description:     "User2 burns 20,000 OTK; totalSupply drops to 130,000 and User2 holds 30,000 OTK",
		SubmittedBlock:  snapBlock(burnSend),
		ContractReceive: snapContractReceive(z, burnSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"token_standard": zts.String(),
			"total_supply":   tokAfterBurn.TotalSupply,
		},
	})

	return sc
}

// =====================================================================
// Scenario 5: Pillar DepositQsr, Register, Delegate, Undelegate, Revoke
// =====================================================================
func scenarioPillarLifecycle(z *mockChain) VMScenarioVector {
	tracked := []types.Address{Pillar4.Address, User4.Address, types.PillarContract}
	sc := VMScenarioVector{
		Name:        "pillar_register_delegate_revoke",
		Description: "Pillar4 deposits 150,000 QSR, registers TEST-pillar-wewe with 15,000 ZNN, User4 delegates to it, undelegates, early revoke fails (RevokeNotDue), and inside revoke window Pillar4 revokes and receives 15,000 ZNN back.",
		Setup: VMScenarioSetup{
			Genesis:           "mock",
			ChainIdentifier:   100,
			EpochDurationSecs: int64(z.params.Config().EpochDurationSec),
			ConstantsOverrides: map[string]interface{}{
				"PillarEpochLockTime":   int64(80),
				"PillarEpochRevokeTime": int64(60),
			},
		},
	}

	// Step 0: Deposit 150,000 QSR
	depSend := z.send(&nom.AccountBlock{
		Address:       Pillar4.Address,
		ToAddress:     types.PillarContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        z.params.Config().PillarRegisterQsrBaseAmount,
		Data:          pack(pillar.ABI(), "DepositQsr"),
	})
	z.insertMomentums(2)
	depQsr := z.rpcString("embedded.pillar.getDepositedQsr", Pillar4.Address.String())
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "pillar_deposit_qsr",
		Description:     "Pillar4 deposits 150,000 QSR into PillarContract",
		SubmittedBlock:  snapBlock(depSend),
		ContractReceive: snapContractReceive(z, depSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"deposited_qsr": depQsr},
	})

	// Step 1: Register Pillar4
	regSend := z.send(&nom.AccountBlock{
		Address:       Pillar4.Address,
		ToAddress:     types.PillarContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().PillarRegisterZnnAmount,
		Data:          pack(pillar.ABI(), "Register", Pillar4Name, Pillar4.Address, Pillar4.Address, uint8(10), uint8(90)),
	})
	z.insertMomentums(2)
	qsrCostAfter := z.rpcString("embedded.pillar.getQsrRegistrationCost")
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "pillar_register",
		Description:     "Pillar4 registers TEST-pillar-wewe with 15,000 ZNN (consumes 150,000 QSR; next QSR registration cost becomes 160,000 QSR)",
		SubmittedBlock:  snapBlock(regSend),
		ContractReceive: snapContractReceive(z, regSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"next_qsr_registration_cost": qsrCostAfter},
	})

	// Step 2: User4 delegates to Pillar4Name
	delSend := z.send(&nom.AccountBlock{
		Address:   User4.Address,
		ToAddress: types.PillarContract,
		Data:      pack(pillar.ABI(), "Delegate", Pillar4Name),
	})
	z.insertMomentums(2)
	delInfo := z.delegatedPillar(User4.Address)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "pillar_delegate",
		Description:     "User4 delegates to TEST-pillar-wewe",
		SubmittedBlock:  snapBlock(delSend),
		ContractReceive: snapContractReceive(z, delSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"delegated_pillar": delInfo.Name, "delegated_weight": delInfo.Weight},
	})

	// Step 3: User4 undelegates
	undelSend := z.send(&nom.AccountBlock{
		Address:   User4.Address,
		ToAddress: types.PillarContract,
		Data:      pack(pillar.ABI(), "Undelegate"),
	})
	z.insertMomentums(2)
	delAfter := z.delegatedPillar(User4.Address)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       3,
		Action:          "pillar_undelegate",
		Description:     "User4 undelegates from TEST-pillar-wewe",
		SubmittedBlock:  snapBlock(undelSend),
		ContractReceive: snapContractReceive(z, undelSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"delegated_pillar_is_nil": delAfter == nil},
	})

	// Step 4: Early revoke while still inside 80s lock window fails with RevokeNotDue
	earlyRevSend := z.send(&nom.AccountBlock{
		Address:   Pillar4.Address,
		ToAddress: types.PillarContract,
		Data:      pack(pillar.ABI(), "Revoke", Pillar4Name),
	})
	z.insertMomentums(2)
	earlyRevCR := snapContractReceive(z, earlyRevSend.Hash, vmerr.ErrRevokeNotDue)
	if earlyRevCR == nil || earlyRevCR.StatusCode != 2 {
		panic(fmt.Sprintf("expected early Pillar.Revoke failure, got %+v", earlyRevCR))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       4,
		Action:          "pillar_revoke_early_fail",
		Description:     "Early Pillar.Revoke inside lock window fails with RevokeNotDue (status=2)",
		SubmittedBlock:  snapBlock(earlyRevSend),
		ContractReceive: earlyRevCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 5: Advance into [80s, 140s) revoke window (reg at H=4 t+30 -> now at H=11 t+100 delta=70s -> +2 momentums -> confirm H=14 delta=100s) and Revoke
	z.insertMomentums(2)
	revSend := z.send(&nom.AccountBlock{
		Address:   Pillar4.Address,
		ToAddress: types.PillarContract,
		Data:      pack(pillar.ABI(), "Revoke", Pillar4Name),
	})
	z.insertMomentums(2)
	revCR := snapContractReceive(z, revSend.Hash, nil)
	if revCR == nil || revCR.StatusCode != 1 || len(revCR.DescendantBlocks) != 1 {
		panic(fmt.Sprintf("expected Pillar.Revoke success with 1 ZNN refund descendant, got %+v", revCR))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       5,
		Action:          "pillar_revoke",
		Description:     "Pillar4 revokes TEST-pillar-wewe during revoke window and receives 15,000 ZNN refund ContractSend",
		SubmittedBlock:  snapBlock(revSend),
		ContractReceive: revCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 6: Pillar4 receives 15,000 ZNN refund
	recvs := z.receiveAll(Pillar4.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       6,
		Action:          "receive_refund",
		Description:     "Pillar4 receives refunded 15,000 ZNN",
		SubmittedBlock:  snapBlock(recvs[0]),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	return sc
}

// =====================================================================
// Scenario 6: Spork Create, Unauthorized Rejection, and Activate
// =====================================================================
func scenarioSporkCreateActivate(z *mockChain) VMScenarioVector {
	tracked := []types.Address{Spork.Address, User1.Address, types.SporkContract}
	sc := VMScenarioVector{
		Name:        "spork_create_and_activate",
		Description: "Unauthorized User1 create fails, SporkAddress creates & activates DynamicPlasmaSpork, enforcement transitions from false at H=enf-1 to true at H=enf (v2 momentum).",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	// Step 0: Unauthorized User1 CreateSpork fails immediately at ValidateSendBlock with ErrPermissionDenied
	unauthorizedErr := z.rejectSend(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.SporkContract,
		Data:      pack(spork.ABI(), "CreateSpork", "unauth-spork", "should fail"),
	}, vmerr.ErrPermissionDenied)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "spork_create_unauthorized",
		Description:     "User1 attempts CreateSpork and is rejected at ValidateSendBlock with ErrPermissionDenied",
		SendError:       errStr(unauthorizedErr),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 1: SporkAddress creates spork
	createSend := z.send(&nom.AccountBlock{
		Address:   Spork.Address,
		ToAddress: types.SporkContract,
		Data:      pack(spork.ABI(), "CreateSpork", "dynamic-plasma", "Activates Dynamic Plasma v2"),
	})
	z.insertMomentums(2)
	sporkId := createSend.Hash
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "spork_create",
		Description:     "SporkAddress creates spork; sporkId equals CreateSpork send block hash",
		SubmittedBlock:  snapBlock(createSend),
		ContractReceive: snapContractReceive(z, createSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"spork_id": sporkId.String()},
	})

	// Step 2: SporkAddress activates spork
	actSend := z.send(&nom.AccountBlock{
		Address:   Spork.Address,
		ToAddress: types.SporkContract,
		Data:      pack(spork.ABI(), "ActivateSpork", sporkId),
	})
	z.requireSporkID("DynamicPlasmaSpork", sporkId)
	z.insertMomentums(2)
	enfHeight := z.sporkEnforcementHeight(sporkId)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "spork_activate",
		Description:     "SporkAddress activates spork; EnforcementHeight = confirmationHeight + SporkMinHeightDelay (6)",
		SubmittedBlock:  snapBlock(actSend),
		ContractReceive: snapContractReceive(z, actSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"spork_id":           sporkId.String(),
			"enforcement_height": enfHeight,
		},
	})

	// Step 3: Advance to enfHeight - 1 (not yet active, momentum v1)
	z.insertMomentumsTo(enfHeight - 1)
	activeBefore := z.isSporkActive(sporkId)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:   3,
		Action:      "advance_to_pre_enforcement",
		Description: "At height EnforcementHeight - 1, DynamicPlasmaSpork is NOT active and momentum is version 1",
		Frontier:    snapFrontier(z),
		Details:     map[string]interface{}{"is_dp_active": activeBefore},
	})

	// Step 4: Advance to enfHeight + 1 (active, momentum version 2 with floor prices 1000/1000!)
	z.insertMomentumsTo(enfHeight + 1)
	activeAfter := z.isSporkActive(sporkId)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:   4,
		Action:      "advance_past_enforcement",
		Description: "At height EnforcementHeight + 1, DynamicPlasmaSpork IS active and momentum switches to version 2 with floor prices 1000/1000",
		Frontier:    snapFrontier(z),
		Details:     map[string]interface{}{"is_dp_active": activeAfter},
	})

	return sc
}

// =====================================================================
// Scenario 7: HTLC Create, Unlock (SHA3), and Reclaim (SHA256)
// =====================================================================
func scenarioHtlcCreateUnlockReclaim(z *mockChain) VMScenarioVector {
	sporkId, enf := z.activateSpork("HtlcSpork", "spork-htlc", "activate spork for htlc")
	tracked := []types.Address{User1.Address, User2.Address, types.HtlcContract}
	sc := VMScenarioVector{
		Name:        "htlc_create_unlock_reclaim",
		Description: "Activates HtlcSpork; creates SHA3 HTLC (early reclaim & wrong preimage fail, valid preimage unlocks to User2) and SHA256 HTLC (expires and User1 reclaims).",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	preimageA := mustHex("b7845adcd41eec4e4fa1cc75a868014811b575942c6e4a72551bc01f63705634")
	wrongPreimage := mustHex("d70b59367334f9c6d4771059093ec11cb505d7b2b0e233cc8bde00fe7aec3cee")
	lockADigest := crypto.SHA3256(preimageA)
	lockA := lockADigest[:]

	// Step 0: Create SHA3 HTLC (10 ZNN)
	expA := int64(mockGenesisTimestamp + 400)
	createA := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.HtlcContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(10 * Zexp),
		Data: pack(htlc.ABI(), "Create",
			User2.Address, expA, uint8(htlc.HashTypeSHA3), uint8(32), lockA),
	})
	z.insertMomentums(2)
	htlcIdA := createA.Hash
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "htlc_create_sha3",
		Description:     "User1 locks 10 ZNN in SHA3 HTLC for User2",
		SubmittedBlock:  snapBlock(createA),
		ContractReceive: snapContractReceive(z, createA.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"htlc_spork_id":     sporkId.String(),
			"spork_enforcement": enf,
			"htlc_id":           htlcIdA.String(),
			"hash_lock_hex":     toHex(lockA),
			"expiration_time":   expA,
		},
	})

	// Step 1: Early reclaim fails
	earlyReclaim := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.HtlcContract,
		Data:      pack(htlc.ABI(), "Reclaim", htlcIdA),
	})
	z.insertMomentums(2)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "htlc_reclaim_early_fail",
		Description:     "User1 early Reclaim before expiration fails",
		SubmittedBlock:  snapBlock(earlyReclaim),
		ContractReceive: snapContractReceive(z, earlyReclaim.Hash, vmerr.ErrReclaimNotDue),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 2: Wrong preimage unlock fails
	badUnlock := z.send(&nom.AccountBlock{
		Address:   User2.Address,
		ToAddress: types.HtlcContract,
		Data:      pack(htlc.ABI(), "Unlock", htlcIdA, wrongPreimage),
	})
	z.insertMomentums(2)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "htlc_unlock_wrong_preimage_fail",
		Description:     "User2 Unlock with wrong preimage fails",
		SubmittedBlock:  snapBlock(badUnlock),
		ContractReceive: snapContractReceive(z, badUnlock.Hash, vmerr.ErrInvalidPreimage),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 3: Valid preimage unlock succeeds -> User2 receives 10 ZNN
	goodUnlock := z.send(&nom.AccountBlock{
		Address:   User2.Address,
		ToAddress: types.HtlcContract,
		Data:      pack(htlc.ABI(), "Unlock", htlcIdA, preimageA),
	})
	z.insertMomentums(2)
	unlockCR := snapContractReceive(z, goodUnlock.Hash, nil)
	z.receiveAll(User2.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       3,
		Action:          "htlc_unlock_success",
		Description:     "User2 unlocks SHA3 HTLC with valid preimage and receives 10 ZNN",
		SubmittedBlock:  snapBlock(goodUnlock),
		ContractReceive: unlockCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 4: Create SHA256 HTLC (5 ZNN), advance past expiration, User1 reclaims
	lockBDigest := sha256.Sum256(wrongPreimage)
	lockB := lockBDigest[:]
	frNow := snapFrontier(z)
	expB := int64(frNow.TimestampUnix) + 60
	createB := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.HtlcContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(5 * Zexp),
		Data: pack(htlc.ABI(), "Create",
			User2.Address, expB, uint8(htlc.HashTypeSHA256), uint8(32), lockB),
	})
	z.insertMomentums(2)
	htlcIdB := createB.Hash
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       4,
		Action:          "htlc_create_sha256",
		Description:     "User1 locks 5 ZNN in SHA256 HTLC for User2",
		SubmittedBlock:  snapBlock(createB),
		ContractReceive: snapContractReceive(z, createB.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"htlc_id": htlcIdB.String(), "expiration_time": expB},
	})

	z.insertMomentumsTo(mockHeightAt(expB) + 2)
	reclaimB := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.HtlcContract,
		Data:      pack(htlc.ABI(), "Reclaim", htlcIdB),
	})
	z.insertMomentums(2)
	recCR := snapContractReceive(z, reclaimB.Hash, nil)
	z.receiveAll(User1.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       5,
		Action:          "htlc_reclaim_expired_success",
		Description:     "After expiration, User1 reclaims 5 ZNN from SHA256 HTLC",
		SubmittedBlock:  snapBlock(reclaimB),
		ContractReceive: recCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	return sc
}

// =====================================================================
// Scenario 8: PTLC Create, Unlock (Ed25519 & BIP340 Schnorr), and Reclaim
// =====================================================================
func scenarioPtlcCreateUnlockReclaim(z *mockChain) VMScenarioVector {
	sporkId, enf := z.activateSpork("PtlcSpork", "spork-ptlc", "activate spork for ptlc")
	tracked := []types.Address{User1.Address, User2.Address, types.PtlcContract}
	sc := VMScenarioVector{
		Name:        "ptlc_create_unlock_reclaim",
		Description: "Activates PtlcSpork; tests Ed25519 PTLC unlock, deterministic BIP340 Schnorr PTLC unlock, and expired PTLC reclaim.",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	// Step 0 & 1: Ed25519 PTLC create + unlock
	expEd := int64(mockGenesisTimestamp + 500)
	createEd := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.PtlcContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(10 * Zexp),
		Data: pack(ptlc.ABI(), "Create",
			expEd, ptlc.PointTypeEd25519, []byte(User2.Public), types.ZeroAddress),
	})
	z.insertMomentums(2)
	ptlcEdId := createEd.Hash
	edUnlockMsg := ptlc.UnlockMessageHash(z.params.ChainIdentifier(), ptlc.PointTypeEd25519, ptlcEdId, User2.Address)
	edUnlockSig := mustSign(User2, edUnlockMsg[:])

	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "ptlc_create_ed25519",
		Description:     "User1 creates 10 ZNN Ed25519 PTLC locked to User2 pubkey",
		SubmittedBlock:  snapBlock(createEd),
		ContractReceive: snapContractReceive(z, createEd.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"ptlc_spork_id":      sporkId.String(),
			"spork_enforcement":  enf,
			"ptlc_id":            ptlcEdId.String(),
			"unlock_message_hex": toHex(edUnlockMsg[:]),
		},
	})

	unlockEd := z.send(&nom.AccountBlock{
		Address:   User2.Address,
		ToAddress: types.PtlcContract,
		Data:      pack(ptlc.ABI(), "Unlock", ptlcEdId, edUnlockSig),
	})
	z.insertMomentums(2)
	unlockEdCR := snapContractReceive(z, unlockEd.Hash, nil)
	z.receiveAll(User2.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "ptlc_unlock_ed25519",
		Description:     "User2 unlocks Ed25519 PTLC with valid signature and receives 10 ZNN",
		SubmittedBlock:  snapBlock(unlockEd),
		ContractReceive: unlockEdCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"signature_hex": toHex(edUnlockSig)},
	})

	// Step 2 & 3: BIP340 Schnorr PTLC create + deterministic unlock
	secpPrivBytes := mustHex("11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff")
	bipPub := must(crypto.BIP340Pubkey(secpPrivBytes))
	xOnlyPub := bipPub[:]
	expBip := int64(mockGenesisTimestamp + 600)
	createBip := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.PtlcContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(5 * Zexp),
		Data: pack(ptlc.ABI(), "Create",
			expBip, ptlc.PointTypeBIP340, xOnlyPub, types.ZeroAddress),
	})
	z.insertMomentums(2)
	ptlcBipId := createBip.Hash
	bipUnlockMsg := ptlc.UnlockMessageHash(z.params.ChainIdentifier(), ptlc.PointTypeBIP340, ptlcBipId, User2.Address)
	// Fixed 32-byte auxiliary nonce for 100% deterministic BIP340 Schnorr signature!
	var fixedAux [32]byte
	for i := range fixedAux {
		fixedAux[i] = byte(i + 1)
	}
	bipSig := must(crypto.SignBIP340(secpPrivBytes, bipUnlockMsg[:], fixedAux[:]))
	bipUnlockSig := bipSig[:]

	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "ptlc_create_bip340",
		Description:     "User1 creates 5 ZNN BIP340 Schnorr PTLC",
		SubmittedBlock:  snapBlock(createBip),
		ContractReceive: snapContractReceive(z, createBip.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"ptlc_id":            ptlcBipId.String(),
			"x_only_pubkey_hex":  toHex(xOnlyPub),
			"unlock_message_hex": toHex(bipUnlockMsg[:]),
		},
	})

	unlockBip := z.send(&nom.AccountBlock{
		Address:   User2.Address,
		ToAddress: types.PtlcContract,
		Data:      pack(ptlc.ABI(), "Unlock", ptlcBipId, bipUnlockSig),
	})
	z.insertMomentums(2)
	unlockBipCR := snapContractReceive(z, unlockBip.Hash, nil)
	z.receiveAll(User2.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       3,
		Action:          "ptlc_unlock_bip340",
		Description:     "User2 unlocks BIP340 PTLC with deterministic Schnorr signature and receives 5 ZNN",
		SubmittedBlock:  snapBlock(unlockBip),
		ContractReceive: unlockBipCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"schnorr_signature_hex": toHex(bipUnlockSig)},
	})

	// Step 4 & 5: PTLC create + expired reclaim
	frNow := snapFrontier(z)
	expRec := int64(frNow.TimestampUnix) + 60
	createRec := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.PtlcContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(3 * Zexp),
		Data: pack(ptlc.ABI(), "Create",
			expRec, ptlc.PointTypeEd25519, []byte(User2.Public), types.ZeroAddress),
	})
	z.insertMomentums(2)
	ptlcRecId := createRec.Hash
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       4,
		Action:          "ptlc_create_for_reclaim",
		Description:     "User1 creates 3 ZNN Ed25519 PTLC to test expired reclaim",
		SubmittedBlock:  snapBlock(createRec),
		ContractReceive: snapContractReceive(z, createRec.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details:         map[string]interface{}{"ptlc_id": ptlcRecId.String(), "expiration_time": expRec},
	})

	z.insertMomentumsTo(mockHeightAt(expRec) + 2)
	reclaimPtlc := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.PtlcContract,
		Data:      pack(ptlc.ABI(), "Reclaim", ptlcRecId),
	})
	z.insertMomentums(2)
	reclaimCR := snapContractReceive(z, reclaimPtlc.Hash, nil)
	z.receiveAll(User1.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       5,
		Action:          "ptlc_reclaim_expired",
		Description:     "After expiration, User1 reclaims 3 ZNN from PTLC",
		SubmittedBlock:  snapBlock(reclaimPtlc),
		ContractReceive: reclaimCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	return sc
}

// =====================================================================
// Scenario 9: Stake Cancel Pre-Spork vs Post-Spork
// =====================================================================
func scenarioStakeCancelPreVsPost(z *mockChain, postSpork bool) VMScenarioVector {
	name := "stake_cancel_twice_pre_spork"
	desc := "Pre-DynamicPlasmaSpork: second Cancel on an already-revoked Stake succeeds (status=1), refunds 0, and advances RevokeTime."
	if postSpork {
		name = "stake_cancel_twice_post_spork"
		desc = "Post-DynamicPlasmaSpork: second Cancel on an already-revoked Stake fails (status=2) with ErrStakeAlreadyRevoked and leaves RevokeTime unchanged."
	}

	if postSpork {
		z.activateSpork("DynamicPlasmaSpork", "dynamic-plasma", "Activates Dynamic Plasma")
	}

	tracked := []types.Address{User1.Address, types.StakeContract}
	sc := VMScenarioVector{
		Name:        name,
		Description: desc,
		Setup: VMScenarioSetup{
			Genesis:           "mock",
			ChainIdentifier:   100,
			EpochDurationSecs: int64(z.params.Config().EpochDurationSec),
			ConstantsOverrides: map[string]interface{}{
				"StakeTimeUnitSec":      int64(60),
				"StakeTimeMinSec":       int64(60),
				"StakeTimeMaxSec":       int64(720),
				"RewardTimeLimit":       int64(1),
				"UpdateMinNumMomentums": uint64(361),
			},
		},
	}

	readStake := func(id types.Hash) *stake.StakeInfo {
		return withFrontierContext(z, types.StakeContract, func(ctx abi_common.VmContext) *stake.StakeInfo {
			return must(stake.GetStakeInfo(ctx, User1.Address, id))
		})
	}

	// Step 0: Stake 10 ZNN
	stakeSend := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.StakeContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(10 * Zexp),
		Data:          pack(stake.ABI(), "Stake", z.params.Config().StakeTimeMinSec),
	})
	z.insertMomentums(2)
	stakeId := stakeSend.Hash
	st0 := readStake(stakeId)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "stake_create",
		Description:     "User1 stakes 10 ZNN for minimum duration (60s)",
		SubmittedBlock:  snapBlock(stakeSend),
		ContractReceive: snapContractReceive(z, stakeSend.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"stake_id":        stakeId.String(),
			"expiration_time": st0.ExpirationTime,
			"revoke_time":     st0.RevokeTime,
		},
	})

	// Step 1: Advance past expiration and 1st cancel
	z.insertMomentumsTo(mockHeightAt(st0.ExpirationTime) + 2)
	cancel1 := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.StakeContract,
		Data:      pack(stake.ABI(), "Cancel", stakeId),
	})
	z.insertMomentums(2)
	st1 := readStake(stakeId)
	cr1 := snapContractReceive(z, cancel1.Hash, nil)
	z.receiveAll(User1.Address)
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "stake_cancel_first",
		Description:     "First Cancel succeeds, refunds 10 ZNN, sets Amount=0 and RevokeTime>0",
		SubmittedBlock:  snapBlock(cancel1),
		ContractReceive: cr1,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"revoke_time": st1.RevokeTime,
			"amount_dec":  st1.Amount.String(),
		},
	})

	// Step 2: Advance 5 momentums and attempt 2nd cancel
	z.insertMomentums(5)
	cancel2 := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.StakeContract,
		Data:      pack(stake.ABI(), "Cancel", stakeId),
	})
	z.insertMomentums(2)
	st2 := readStake(stakeId)
	var expectErr error
	if postSpork {
		expectErr = vmerr.ErrStakeAlreadyRevoked
	}
	cr2 := snapContractReceive(z, cancel2.Hash, expectErr)
	if !postSpork && (cr2.StatusCode != 1 || st2.RevokeTime <= st1.RevokeTime) {
		panic(fmt.Sprintf("pre-spork second cancel unexpected: cr=%+v st1=%d st2=%d", cr2, st1.RevokeTime, st2.RevokeTime))
	}
	if postSpork && (cr2.StatusCode != 2 || st2.RevokeTime != st1.RevokeTime) {
		panic(fmt.Sprintf("post-spork second cancel unexpected: cr=%+v st1=%d st2=%d", cr2, st1.RevokeTime, st2.RevokeTime))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "stake_cancel_second",
		Description:     "Second Cancel demonstrates pre-spork RevokeTime bump vs post-spork ErrStakeAlreadyRevoked rejection",
		SubmittedBlock:  snapBlock(cancel2),
		ContractReceive: cr2,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"first_revoke_time":  st1.RevokeTime,
			"second_revoke_time": st2.RevokeTime,
			"revoke_time_moved":  st2.RevokeTime > st1.RevokeTime,
		},
	})

	return sc
}

// =====================================================================
// Scenario 10: PR #346 PoW Spork Gate (Admission vs In-Momentum)
// =====================================================================
func scenarioPowSporkGatePR346(z *mockChain) VMScenarioVector {
	z.insertMomentumsTo(5)
	preMom := z.frontier()

	buildHighDiffBlock := func(ma types.HashHeight, difficulty uint64, pred func(*nom.AccountBlock) bool) *nom.AccountBlock {
		b := &nom.AccountBlock{
			Version:              1,
			ChainIdentifier:      z.params.ChainIdentifier(),
			BlockType:            nom.BlockTypeUserSend,
			Address:              User6.Address,
			ToAddress:            User1.Address,
			TokenStandard:        types.ZeroTokenStandard,
			Height:               1,
			PreviousHash:         types.ZeroHash,
			MomentumAcknowledged: ma,
			Difficulty:           difficulty,
			FusedPlasma:          0,
		}
		found := false
		for i := uint64(0); i < 200000; i++ {
			binary.LittleEndian.PutUint64(b.Nonce.Data[:], i)
			if pred(b) {
				found = true
				break
			}
		}
		if !found {
			panic("failed to find nonce")
		}
		b.PublicKey = User6.Public
		b.Hash = b.ComputeHash()
		b.Signature = mustSign(User6, b.Hash[:])
		return b
	}

	sc := VMScenarioVector{
		Name:        "pow_spork_gate_pr346",
		Description: "PR #346: Before DynamicPlasmaSpork, difficulty >= 2^63 with legacy-valid nonce is rejected on admission but accepted in-momentum; after DynamicPlasmaSpork it is rejected everywhere, and pre-spork MA bypass fails with ErrABMAStale.",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	// Admission enforces the strict PoW rules, a block inside a momentum the legacy ones.
	verify := func(b *nom.AccountBlock, strictPoW bool) error {
		return withFrontierStore(z, func(ms *chain.MomentumStore) error {
			return verifier.VerifyAccountBlock(z.verifierContext(ms), b.Copy(), strictPoW)
		})
	}
	apply := func(b *nom.AccountBlock, strictPoW bool) (*chain.AccountBlockTransaction, error) {
		ms, release := z.momentums.GetFrontierMomentumStore()
		defer release()
		return z.supervisor.ApplyBlock(z.verifierContext(ms), b.Copy(), supervisor.ApplyOptions{
			StrictPoW: strictPoW, External: true,
		})
	}

	// Step 0: Pre-DP with difficulty = 2^63 and legacy-valid nonce
	blkPre := buildHighDiffBlock(preMom.Identifier(), 1<<63, pow.CheckPoWNonceLegacy)
	errAdmitPre := verify(blkPre, true)
	_, errApplyPre := apply(blkPre, true)
	errInMomPre := verify(blkPre, false)
	txInMomPre, errApplyInMomPre := apply(blkPre, false)
	if !errors.Is(errAdmitPre, vmerr.ErrABPoWInvalid) || errInMomPre != nil || errApplyInMomPre != nil {
		panic(fmt.Sprintf("PR #346 pre-DP unexpected: admit=%v inMom=%v applyInMom=%v", errAdmitPre, errInMomPre, errApplyInMomPre))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:      0,
		Action:         "pre_dp_high_diff_check",
		Description:    "Pre-DP difficulty=2^63 legacy-valid nonce: strict admission rejects ErrABPoWInvalid, in-momentum accepts with TotalPlasma=MaxPoWPlasmaForAccountBlock",
		SubmittedBlock: snapBlock(blkPre),
		Frontier:       snapFrontier(z),
		Details: map[string]interface{}{
			"verifier_account_block_err":       errStr(errAdmitPre),
			"supervisor_apply_block_err":       errStr(errApplyPre),
			"verifier_in_momentum_err":         errStr(errInMomPre),
			"supervisor_apply_in_momentum_err": errStr(errApplyInMomPre),
			"in_momentum_total_plasma":         txInMomPre.Block.TotalPlasma,
		},
	})

	// Step 1: Activate DynamicPlasmaSpork and test difficulty = 2^63 post-DP
	sporkId, enf := z.activateSpork("DynamicPlasmaSpork", "dynamic-plasma", "Activates Dynamic Plasma")
	postMom := z.frontier()
	blkPost := buildHighDiffBlock(postMom.Identifier(), 1<<63, pow.CheckPoWNonceLegacy)
	errAdmitPost := verify(blkPost, true)
	_, errApplyPost := apply(blkPost, true)
	errInMomPost := verify(blkPost, false)
	_, errApplyInMomPost := apply(blkPost, false)
	if !errors.Is(errAdmitPost, vmerr.ErrABPoWInvalid) || !errors.Is(errInMomPost, vmerr.ErrABPoWInvalid) {
		panic(fmt.Sprintf("PR #346 post-DP unexpected: admit=%v inMom=%v", errAdmitPost, errInMomPost))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:      1,
		Action:         "post_dp_high_diff_check",
		Description:    "Post-DP difficulty=2^63 legacy-valid nonce: rejected everywhere (admission AND in-momentum)",
		SubmittedBlock: snapBlock(blkPost),
		Frontier:       snapFrontier(z),
		Details: map[string]interface{}{
			"dp_spork_id":                      sporkId.String(),
			"dp_enforcement_height":            enf,
			"verifier_account_block_err":       errStr(errAdmitPost),
			"supervisor_apply_block_err":       errStr(errApplyPost),
			"verifier_in_momentum_err":         errStr(errInMomPost),
			"supervisor_apply_in_momentum_err": errStr(errApplyInMomPost),
		},
	})

	// Step 2: Post-DP bypass attempt pointing MA to pre-spork momentum
	blkBypass := buildHighDiffBlock(preMom.Identifier(), math.MaxUint64, pow.CheckPoWNonceLegacy)
	errAdmitBypass := verify(blkBypass, true)
	errInMomBypass := verify(blkBypass, false)
	if !errors.Is(errAdmitBypass, vmerr.ErrABPoWInvalid) || !errors.Is(errInMomBypass, vmerr.ErrABMAStale) {
		panic(fmt.Sprintf("PR #346 bypass unexpected: admit=%v inMom=%v", errAdmitBypass, errInMomBypass))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:      2,
		Action:         "post_dp_prespork_ma_bypass",
		Description:    "Post-DP block pointing MA at pre-spork momentum fails admission with ErrABPoWInvalid and in-momentum with ErrABMAStale",
		SubmittedBlock: snapBlock(blkBypass),
		Frontier:       snapFrontier(z),
		Details: map[string]interface{}{
			"verifier_account_block_err": errStr(errAdmitBypass),
			"verifier_in_momentum_err":   errStr(errInMomBypass),
		},
	})

	return sc
}

// =====================================================================
// Scenario 11: PR #347 Bridge ChangeTssECDSAPubKey Pre-Spork vs Post-Spork
// =====================================================================
type shortCoordKey struct {
	priv          []byte
	compressed    []byte
	compressedB64 string
	unpadded      []byte
	padded        []byte
}

// deriveShortCoordKey returns the first private key 1, 2, 3, ... whose public key has a
// leading zero byte in exactly the requested coordinates.
func deriveShortCoordKey(shortX, shortY bool) shortCoordKey {
	var priv [32]byte
	for i := uint32(1); i <= 100000; i++ {
		binary.BigEndian.PutUint32(priv[28:], i)
		compressed := must(crypto.ScalarBaseMultCompressed(priv))
		x, y, err := crypto.DecompressPubkeyCoords(compressed[:])
		mustNoErr(err)
		if (x[0] == 0) == shortX && (y[0] == 0) == shortY {
			padded := must(crypto.DecompressPubkey(compressed[:]))
			return shortCoordKey{
				priv:          priv[:],
				compressed:    compressed[:],
				compressedB64: base64.StdEncoding.EncodeToString(compressed[:]),
				unpadded:      must(crypto.DecompressPubkeyLegacyMinimal(compressed[:])),
				padded:        padded[:],
			}
		}
	}
	panic("failed to derive short coordinate key")
}

func signBridgeECDSA(msg types.Hash, priv []byte) string {
	sig := must(crypto.SignRecoverable(msg[:], priv))
	return base64.StdEncoding.EncodeToString(sig[:])
}

// configureBridge shortens the bridge delays and hands its administration to User5.
func configureBridge(cfg *common.ProtocolParamsConfig) {
	setEpochDuration(cfg, 3600)
	cfg.InitialBridgeAdministrator = User5.Address
	cfg.MinGuardians = 4
	cfg.DefaultAdministratorDelayMomentum = 5
	cfg.DefaultSoftDelayMomentum = 5
	cfg.DefaultUnhaltDurationMomentum = 5
}

func setupBridgeForPR347(z *mockChain) {
	z.activateSpork("BridgeAndLiquiditySpork", "spork-bridge", "activate bridge")
	// SetOrchestratorInfo
	z.send(&nom.AccountBlock{
		Address:   User5.Address,
		ToAddress: types.BridgeContract,
		Data:      pack(bridge.ABI(), "SetOrchestratorInfo", uint64(6), uint32(3), uint32(15), uint32(10)),
	})
	z.insertMomentums(2)

	// NominateGuardians (2-step time challenge)
	guardians := []types.Address{User1.Address, User2.Address, User3.Address, User4.Address, User5.Address}
	nomData := pack(bridge.ABI(), "NominateGuardians", guardians)
	z.send(&nom.AccountBlock{Address: User5.Address, ToAddress: types.BridgeContract, Data: nomData})
	z.insertMomentums(2)
	z.insertMomentums(int(z.params.Config().DefaultAdministratorDelayMomentum) + 2)
	z.send(&nom.AccountBlock{Address: User5.Address, ToAddress: types.BridgeContract, Data: nomData})
	z.insertMomentums(2)
}

func scenarioBridgeKeySporkGatePR347(z *mockChain, postSpork bool) VMScenarioVector {
	name := "bridge_change_tss_key_pre_spork_pr347"
	desc := "PR #347 Pre-DynamicPlasmaSpork: off-curve 33B pubkey accepted at send and rolled back in ReceiveBlock (status=2); short-X coordinate pubkey uses unpadded (<65B) encoding for TimeChallenge ParamsHash and stored DecompressedTssECDSAPubKey."
	if postSpork {
		name = "bridge_change_tss_key_post_spork_pr347"
		desc = "PR #347 Post-DynamicPlasmaSpork: off-curve 33B pubkey rejected at applySend; short-X admin rotation hashes & stores fixed 65B padded key; AllowKeyGen non-admin rotation to short-Y verifies signatures & stores fixed 65B padded key."
	}

	setupBridgeForPR347(z)
	if postSpork {
		z.activateSpork("DynamicPlasmaSpork", "dynamic-plasma", "Activates Dynamic Plasma")
	}

	offCurveZeroes := base64.StdEncoding.EncodeToString(make([]byte, 33))
	shortX := deriveShortCoordKey(true, false)
	shortY := deriveShortCoordKey(false, true)

	sc := VMScenarioVector{
		Name:        name,
		Description: desc,
		Setup: VMScenarioSetup{
			Genesis:           "mock",
			ChainIdentifier:   100,
			EpochDurationSecs: int64(z.params.Config().EpochDurationSec),
			ConstantsOverrides: map[string]interface{}{
				"InitialBridgeAdministrator":   User5.Address.String(),
				"MinGuardians":                 4,
				"MinAdministratorDelay":        uint64(5),
				"MinSoftDelay":                 uint64(5),
				"MinUnhaltDurationInMomentums": uint64(5),
			},
		},
	}

	changeTssBlock := func(sender types.Address, pubB64, oldSig, newSig string) *nom.AccountBlock {
		return &nom.AccountBlock{
			Address:   sender,
			ToAddress: types.BridgeContract,
			Data:      pack(bridge.ABI(), "ChangeTssECDSAPubKey", pubB64, oldSig, newSig),
		}
	}

	// Step 0: Off-curve 33-byte zeroes pubkey
	if !postSpork {
		sendOff := z.send(changeTssBlock(User5.Address, offCurveZeroes, "", ""))
		z.insertMomentums(2)
		crOff := snapContractReceive(z, sendOff.Hash, vmerr.ErrInvalidCompressedECDSAPubKey)
		if crOff == nil || crOff.StatusCode != 2 {
			panic("pre-DP off-curve expected status=2 ContractReceive")
		}
		sc.Steps = append(sc.Steps, VMTraceStep{
			StepIndex:       0,
			Action:          "bridge_offcurve_key_pre_dp",
			Description:     "Pre-DP off-curve 33B zeroes key admitted at send, rolled back at ReceiveBlock (status=2)",
			SubmittedBlock:  snapBlock(sendOff),
			ContractReceive: crOff,
			Frontier:        snapFrontier(z),
			Details:         map[string]interface{}{"off_curve_pub_b64": offCurveZeroes},
		})
	} else {
		offCurveErr := z.rejectSend(changeTssBlock(User5.Address, offCurveZeroes, "", ""), vmerr.ErrInvalidCompressedECDSAPubKey)
		sc.Steps = append(sc.Steps, VMTraceStep{
			StepIndex:   0,
			Action:      "bridge_offcurve_key_post_dp_rejected_at_send",
			Description: "Post-DP off-curve 33B zeroes key rejected immediately at applySend with ErrInvalidCompressedECDSAPubKey",
			SendError:   errStr(offCurveErr),
			Frontier:    snapFrontier(z),
			Details:     map[string]interface{}{"off_curve_pub_b64": offCurveZeroes},
		})
	}

	// Step 1: Admin TimeChallenge initiation for short-X key
	step1Send := z.send(changeTssBlock(User5.Address, shortX.compressedB64, "", ""))
	z.insertMomentums(2)
	var challenges struct {
		List []struct {
			MethodName string     `json:"MethodName"`
			ParamsHash types.Hash `json:"ParamsHash"`
		} `json:"list"`
	}
	z.rpc(&challenges, "embedded.bridge.getTimeChallengesInfo")
	var paramsHash types.Hash
	for _, tc := range challenges.List {
		if tc.MethodName == "ChangeTssECDSAPubKey" {
			paramsHash = tc.ParamsHash
		}
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "bridge_short_x_challenge_init",
		Description:     "Admin initiates ChangeTssECDSAPubKey TimeChallenge for short-X coordinate key",
		SubmittedBlock:  snapBlock(step1Send),
		ContractReceive: snapContractReceive(z, step1Send.Hash, nil),
		Frontier:        snapFrontier(z),
		Details: map[string]interface{}{
			"compressed_b64":        shortX.compressedB64,
			"unpadded_len":          len(shortX.unpadded),
			"padded_len":            len(shortX.padded),
			"challenge_params_hash": paramsHash.String(),
			"unpadded_hash":         types.NewHash(shortX.unpadded).String(),
			"padded_hash":           types.NewHash(shortX.padded).String(),
		},
	})

	// Step 2: Advance past SoftDelay and complete admin key rotation
	z.insertMomentums(int(z.params.Config().DefaultSoftDelayMomentum) + 2)
	step2Send := z.send(changeTssBlock(User5.Address, shortX.compressedB64, "", ""))
	z.insertMomentums(2)
	infoAfterAdmin := z.bridgeInfo()
	storedAdminBytes, err := base64.StdEncoding.DecodeString(infoAfterAdmin.DecompressedTssECDSAPubKey)
	if err != nil {
		panic(err)
	}
	if !postSpork && !bytes.Equal(storedAdminBytes, shortX.unpadded) {
		panic("pre-DP stored decompressed key should match unpadded")
	}
	if postSpork && !bytes.Equal(storedAdminBytes, shortX.padded) {
		panic("post-DP stored decompressed key should match 65-byte padded")
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "bridge_short_x_admin_complete",
		Description:     "Admin completes short-X TSS key rotation; stored DecompressedTssECDSAPubKey length is <65 pre-DP and ==65 post-DP",
		SubmittedBlock:  snapBlock(step2Send),
		ContractReceive: snapContractReceive(z, step2Send.Hash, nil),
		Frontier:        snapFrontier(z),
		Details: map[string]interface{}{
			"compressed_tss_b64":   infoAfterAdmin.CompressedTssECDSAPubKey,
			"decompressed_tss_b64": infoAfterAdmin.DecompressedTssECDSAPubKey,
			"decompressed_tss_len": len(storedAdminBytes),
			"decompressed_tss_hex": toHex(storedAdminBytes),
		},
	})

	// Step 3 (post-DP only): AllowKeyGen non-admin rotation from short-X -> short-Y using deterministic ECDSA signatures
	if postSpork {
		allowSend := z.send(&nom.AccountBlock{
			Address:   User5.Address,
			ToAddress: types.BridgeContract,
			Data:      pack(bridge.ABI(), "SetAllowKeyGen", true),
		})
		z.insertMomentums(2)
		infoBeforeRot := z.bridgeInfo()
		msg := must(bridge.ChangeTssMessageHash(z.params.ChainIdentifier(), infoBeforeRot.TssNonce, shortY.compressed))
		oldSig := signBridgeECDSA(msg, shortX.priv)
		newSig := signBridgeECDSA(msg, shortY.priv)

		rotSend := z.send(changeTssBlock(User1.Address, shortY.compressedB64, oldSig, newSig))
		z.insertMomentums(2)
		infoAfterRot := z.bridgeInfo()
		storedRotBytes, _ := base64.StdEncoding.DecodeString(infoAfterRot.DecompressedTssECDSAPubKey)
		if !bytes.Equal(storedRotBytes, shortY.padded) {
			panic("post-DP rotated key should be 65-byte padded short-Y")
		}
		sc.Steps = append(sc.Steps, VMTraceStep{
			StepIndex:       3,
			Action:          "bridge_allow_keygen_rotate_short_y",
			Description:     "After SetAllowKeyGen(true), User1 rotates TSS key from short-X to short-Y with ECDSA signatures; TssNonce increments and stored key is 65B padded",
			SubmittedBlock:  snapBlock(rotSend),
			ContractReceive: snapContractReceive(z, rotSend.Hash, nil),
			Frontier:        snapFrontier(z),
			Details: map[string]interface{}{
				"allow_keygen_send_hash": allowSend.Hash.String(),
				"rotation_message_hex":   toHex(msg[:]),
				"old_sig_b64":            oldSig,
				"new_sig_b64":            newSig,
				"new_compressed_b64":     infoAfterRot.CompressedTssECDSAPubKey,
				"new_decompressed_b64":   infoAfterRot.DecompressedTssECDSAPubKey,
				"new_decompressed_len":   len(storedRotBytes),
				"tss_nonce":              infoAfterRot.TssNonce,
				"allow_key_gen_after":    infoAfterRot.AllowKeyGen,
			},
		})
	}

	return sc
}

// =====================================================================
// Scenario 12: Dynamic Plasma Spork Rules (Receive Data & Trailing Bytes)
// =====================================================================
func scenarioDynamicPlasmaRules(z *mockChain) VMScenarioVector {
	tracked := []types.Address{User1.Address, User2.Address}
	sc := VMScenarioVector{
		Name:        "dynamic_plasma_spork_rules",
		Description: "Demonstrates user receive block with non-empty Data accepted pre-DP and rejected post-DP (ErrABDataMustBeEmpty), and embedded send with trailing byte rejected post-DP (ErrABDataTrailingBytes).",
		Setup:       VMScenarioSetup{Genesis: "mock", ChainIdentifier: 100, EpochDurationSecs: int64(z.params.Config().EpochDurationSec)},
	}

	// Step 0: Pre-DP user receive with non-empty Data SUCCEEDS
	send1 := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     User2.Address,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(5 * Zexp),
	})
	z.insertMomentum()
	recv1 := must(z.submit(receiveOf(send1, []byte("pre-dp-recv-data"))))
	z.insertMomentum()
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "pre_dp_receive_with_data_accepted",
		Description:     "Pre-DP: User2 receive with non-empty Data is accepted",
		SubmittedBlock:  snapBlock(recv1),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	// Step 1: Activate DynamicPlasmaSpork; post-DP user receive with non-empty Data REJECTED
	sporkId, enf := z.activateSpork("DynamicPlasmaSpork", "dynamic-plasma", "Activates Dynamic Plasma")
	send2 := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     User2.Address,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(5 * Zexp),
	})
	z.insertMomentum()
	receiveErr := z.reject(receiveOf(send2, []byte("post-dp-recv-data")), vmerr.ErrABDataMustBeEmpty)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:   1,
		Action:      "post_dp_receive_with_data_rejected",
		Description: "Post-DP: User2 receive with non-empty Data is rejected with ErrABDataMustBeEmpty",
		SendError:   errStr(receiveErr),
		Frontier:    snapFrontier(z),
		Details: map[string]interface{}{
			"dp_spork_id":           sporkId.String(),
			"dp_enforcement_height": enf,
			"send_block_hash":       send2.Hash.String(),
		},
	})

	// Step 2: Post-DP embedded send with trailing byte rejected with ErrABDataTrailingBytes
	fuseData := pack(plasma.ABI(), "Fuse", User1.Address)
	trailingFuse := append(append([]byte(nil), fuseData...), 0x00)
	trailingErr := z.rejectSend(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.PlasmaContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        common.FromUint64(10 * Zexp),
		Data:          trailingFuse,
	}, vmerr.ErrABDataTrailingBytes)
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:   2,
		Action:      "post_dp_embedded_trailing_bytes_rejected",
		Description: "Post-DP: Plasma.Fuse with 1 trailing 0x00 byte rejected with ErrABDataTrailingBytes",
		SendError:   errStr(trailingErr),
		Frontier:    snapFrontier(z),
		Details:     map[string]interface{}{"trailing_data_hex": toHex(trailingFuse)},
	})

	return sc
}

// =====================================================================
// Scenario 13: Embedded-to-Embedded Refund Recovery (Issue #271)
// =====================================================================
func scenarioEmbeddedRefundSpork(z *mockChain) VMScenarioVector {
	setupBridgeForPR347(z)
	// Install TSS key & EVM network & unburnable owned token pair
	tssPub := "AsAQx1M3LVXCuozDOqO5b9adj/PItYgwZFG/xTDBiZzT"
	tssData := pack(bridge.ABI(), "ChangeTssECDSAPubKey", tssPub, "", "")
	z.send(&nom.AccountBlock{Address: User5.Address, ToAddress: types.BridgeContract, Data: tssData})
	z.insertMomentums(2)
	z.insertMomentums(int(z.params.Config().DefaultSoftDelayMomentum) + 2)
	z.send(&nom.AccountBlock{Address: User5.Address, ToAddress: types.BridgeContract, Data: tssData})
	z.insertMomentums(2)

	const (
		netClass   = uint32(2)
		chainId    = uint32(123)
		wrapAmount = uint64(10000)
		feePct     = uint32(15)
	)
	z.send(&nom.AccountBlock{
		Address:   User5.Address,
		ToAddress: types.BridgeContract,
		Data:      pack(bridge.ABI(), "SetNetwork", netClass, chainId, "Ethereum", "0x323b5d4c32345ced77393b3530b1eed0f346429d", "{}"),
	})
	z.insertMomentums(2)

	// Issue unburnable token owned by User1
	issueUnburn := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.TokenContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().TokenIssueFeeZnn,
		Data: pack(token.ABI(), "IssueToken",
			"unburnable", "UNBURN", "", big.NewInt(100000), big.NewInt(1000000), uint8(1), true, false, false),
	})
	z.insertMomentums(2)
	zts := types.NewZenonTokenStandard(issueUnburn.Hash[:])
	z.receiveAll(User1.Address)
	z.insertMomentums(2)

	pairData := pack(bridge.ABI(), "SetTokenPair",
		netClass, chainId, zts, "0x5fbdb2315678afecb367f032d93f642f64180aa3",
		true, true, true, big.NewInt(100), feePct, uint32(20), "{}")
	z.send(&nom.AccountBlock{Address: User5.Address, ToAddress: types.BridgeContract, Data: pairData})
	z.insertMomentums(2)
	z.insertMomentums(int(z.params.Config().DefaultSoftDelayMomentum) + 2)
	z.send(&nom.AccountBlock{Address: User5.Address, ToAddress: types.BridgeContract, Data: pairData})
	z.insertMomentums(2)

	tracked := []types.Address{User1.Address, User2.Address, types.BridgeContract, types.TokenContract}
	sc := VMScenarioVector{
		Name:        "embedded_to_embedded_refund_spork_recovery",
		Description: "Issue #271: Wrapping an unburnable Owned token causes Bridge->Token Burn to fail; pre-EmbeddedRefundSpork the Token queue stalls (queued IssueToken never executes), then activating EmbeddedRefundSpork recovers the queue, refunds the Burn to Bridge as a data-less deposit, and executes the queued IssueToken.",
		Setup: VMScenarioSetup{
			Genesis:           "mock",
			ChainIdentifier:   100,
			EpochDurationSecs: int64(z.params.Config().EpochDurationSec),
			ConstantsOverrides: map[string]interface{}{
				"InitialBridgeAdministrator":   User5.Address.String(),
				"MinGuardians":                 4,
				"MinAdministratorDelay":        uint64(5),
				"MinSoftDelay":                 uint64(5),
				"MinUnhaltDurationInMomentums": uint64(5),
			},
		},
	}

	// Step 0: Wrap unburnable token -> Bridge emits Burn to TokenContract; queue an unrelated IssueToken behind it
	wrapSend := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.BridgeContract,
		TokenStandard: zts,
		Amount:        common.FromUint64(wrapAmount),
		Data:          pack(bridge.ABI(), "WrapToken", netClass, chainId, "0xb794f5ea0ba39494ce839613fffba74279579268"),
	})
	z.insertMomentums(2)
	wrapCR := snapContractReceive(z, wrapSend.Hash, nil)
	if wrapCR == nil || len(wrapCR.DescendantBlocks) != 1 {
		panic("expected Bridge WrapToken to emit Burn ContractSend")
	}
	burnHash := mustHash(wrapCR.DescendantBlocks[0].Hash)

	queuedIssue := z.send(&nom.AccountBlock{
		Address:       User2.Address,
		ToAddress:     types.TokenContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().TokenIssueFeeZnn,
		Data: pack(token.ABI(), "IssueToken",
			"queued", "QUEUED", "", big.NewInt(100), big.NewInt(100), uint8(1), false, true, false),
	})
	z.insertMomentums(4)

	burnRecvBefore := snapContractReceive(z, burnHash, nil)
	queuedRecvBefore := snapContractReceive(z, queuedIssue.Hash, nil)
	if burnRecvBefore != nil || queuedRecvBefore != nil {
		panic("pre-EmbeddedRefundSpork: Token queue should be stalled")
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "pre_refund_spork_queue_stalled",
		Description:     "Pre-EmbeddedRefundSpork: failed Bridge->Token Burn cannot be refunded, stalling TokenContract queue (both Burn and queued Issue remain unreceived)",
		SubmittedBlock:  snapBlock(wrapSend),
		ContractReceive: wrapCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"unburnable_zts":         zts.String(),
			"burn_send_hash":         burnHash.String(),
			"queued_issue_send_hash": queuedIssue.Hash.String(),
			"burn_received":          false,
			"queued_issue_received":  false,
		},
	})

	// Step 1: Activate EmbeddedRefundSpork -> TokenContract receives failed Burn (status=2, MA=enforcementHeight), refunds to Bridge, Bridge deposits refund, queued Issue succeeds!
	sporkId, enf := z.activateSpork("EmbeddedRefundSpork", "embedded-refund", "Refund failed contract-to-contract sends")
	z.insertMomentums(6)
	burnCR := snapContractReceive(z, burnHash, vmerr.ErrPermissionDenied)
	queuedCR := snapContractReceive(z, queuedIssue.Hash, nil)
	if burnCR == nil || burnCR.StatusCode != 2 || len(burnCR.DescendantBlocks) != 1 || queuedCR == nil || queuedCR.StatusCode != 1 {
		panic(fmt.Sprintf("post-EmbeddedRefundSpork recovery unexpected: burnCR=%+v queuedCR=%+v", burnCR, queuedCR))
	}
	refundHash := mustHash(burnCR.DescendantBlocks[0].Hash)
	bridgeDepositCR := snapContractReceive(z, refundHash, nil)
	if bridgeDepositCR == nil || bridgeDepositCR.StatusCode != 1 {
		panic(fmt.Sprintf("expected Bridge to receive data-less refund deposit, got %+v", bridgeDepositCR))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "post_refund_spork_recovered",
		Description:     "After EmbeddedRefundSpork activates, TokenContract receives failed Burn (status=2, MA=enforcementHeight), emits data-less refund to Bridge, Bridge accepts it as deposit, and queued IssueToken succeeds",
		ContractReceive: burnCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"refund_spork_id":           sporkId.String(),
			"refund_enforcement_height": enf,
			"burn_receive_ma_height":    burnCR.MomentumAcknowledged.Height,
			"refund_send_hash":          refundHash.String(),
			"bridge_deposit_recv_hash":  bridgeDepositCR.Hash,
			"queued_issue_recv_hash":    queuedCR.Hash,
			"queued_issue_status":       queuedCR.StatusCode,
		},
	})

	return sc
}

// =====================================================================
// Scenario 16: Multi-Epoch Reward Settlement (Pillar, Stake, Sentinel)
//   - CollectReward + Little-Endian History Keys & ChangesHash
//
// =====================================================================
func dumpStoragePrefixHex(z *mockChain, contract types.Address, prefix byte) []map[string]interface{} {
	return withFrontierAccount(z, contract, func(as *chain.AccountStore) []map[string]interface{} {
		it := must(as.NewStorageIter([]byte{prefix}))
		defer func() { mustNoErr(it.Close()) }()
		entries := []map[string]interface{}{}
		for ok := it.First(); ok; ok = it.Next() {
			k := append([]byte(nil), it.Key()...)
			v := append([]byte(nil), it.Value()...)
			entry := map[string]interface{}{"key_hex": toHex(k), "value_hex": toHex(v)}
			switch prefix {
			case abi_common.PrefixRewardDepositHistory:
				epoch := k[1+types.AddressSize:]
				entry["address"] = must(types.BytesToAddress(k[1 : 1+types.AddressSize])).String()
				entry["epoch"] = binary.LittleEndian.Uint64(epoch)
				entry["epoch_le_hex"] = toHex(epoch)
				var decoded abi_common.RewardDepositHistory
				mustNoErr(abi_common.CommonABI().UnpackVariable(&decoded, "rewardDepositHistory", v))
				entry["znn_dec"] = decoded.Znn.String()
				entry["qsr_dec"] = decoded.Qsr.String()
			case pillar.PrefixPillarEpochHistory:
				entry["epoch"] = binary.LittleEndian.Uint64(k[1:9])
				entry["epoch_le_hex"] = toHex(k[1:9])
				entry["pillar_name"] = string(k[9:])
				var decoded pillar.PillarEpochHistory
				mustNoErr(pillar.ABI().UnpackVariable(&decoded, "pillarEpochHistory", v))
				entry["give_block_pct"] = decoded.GiveBlockRewardPercentage
				entry["give_delegate_pct"] = decoded.GiveDelegateRewardPercentage
				entry["produced_block_num"] = decoded.ProducedBlockNum
				entry["expected_block_num"] = decoded.ExpectedBlockNum
				entry["weight_dec"] = decoded.Weight.String()
			}
			entries = append(entries, entry)
		}
		return entries
	})
}

func snapContractFrontierBlock(z *mockChain, contract types.Address) map[string]interface{} {
	fr := withFrontierAccount(z, contract, func(as *chain.AccountStore) *nom.AccountBlock { return must(as.Frontier()) })
	return map[string]interface{}{
		"address":      fr.Address.String(),
		"height":       fr.Height,
		"hash":         fr.Hash.String(),
		"changes_hash": fr.ChangesHash.String(),
		"ma_height":    fr.MomentumAcknowledged.Height,
		"data_hex":     toHex(fr.Data),
	}
}

func scenarioMultiEpochRewardsAndCollect(z *mockChain) VMScenarioVector {

	tracked := []types.Address{
		Pillar1.Address,
		Pillar4.Address,
		User1.Address,
		types.PillarContract,
		types.StakeContract,
		types.SentinelContract,
		types.TokenContract,
	}
	sc := VMScenarioVector{
		Name:        "multi_epoch_rewards_settlement_and_collect",
		Description: "Exercises 2-epoch (epoch 0 & 1) periodic Update reward settlement across Pillar, Stake, and Sentinel contracts (capturing exact little-endian RewardDepositHistory/PillarEpochHistory storage keys & Update ChangesHash/PatchHash), followed by CollectReward payouts (ZNN, QSR, and dual ZNN+QSR) and ErrNothingToWithdraw on repeat collect.",
		Setup: VMScenarioSetup{
			Genesis:           "mock",
			ChainIdentifier:   100,
			EpochDurationSecs: int64(z.params.Config().EpochDurationSec),
			ConstantsOverrides: map[string]interface{}{
				"RewardTimeLimit":       int64(1),
				"UpdateMinNumMomentums": uint64(361),
				"StakeTimeUnitSec":      int64(60),
				"StakeTimeMinSec":       int64(60),
				"StakeTimeMaxSec":       int64(720),
			},
		},
	}

	// Step 0: Setup User1 ZNN Stake (100 ZNN, 720s) + Pillar4 Sentinel (50k QSR deposit + 5k ZNN register)
	stakeSend := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.StakeContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(100 * Zexp),
		Data:          pack(stake.ABI(), "Stake", int64(720)),
	})
	depSend := z.send(&nom.AccountBlock{
		Address:       Pillar4.Address,
		ToAddress:     types.SentinelContract,
		TokenStandard: types.QsrTokenStandard,
		Amount:        z.params.Config().SentinelRegisterQsrAmount,
		Data:          pack(sentinel.ABI(), "DepositQsr"),
	})
	z.insertMomentums(2)

	regSentSend := z.send(&nom.AccountBlock{
		Address:       Pillar4.Address,
		ToAddress:     types.SentinelContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        z.params.Config().SentinelRegisterZnnAmount,
		Data:          pack(sentinel.ABI(), "Register"),
	})
	z.insertMomentums(2)

	stakeCR := snapContractReceive(z, stakeSend.Hash, nil)
	depCR := snapContractReceive(z, depSend.Hash, nil)
	regSentCR := snapContractReceive(z, regSentSend.Hash, nil)
	if stakeCR == nil || stakeCR.StatusCode != 1 || depCR == nil || depCR.StatusCode != 1 || regSentCR == nil || regSentCR.StatusCode != 1 {
		panic("failed to set up Stake and Sentinel before epoch 0")
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       0,
		Action:          "setup_stake_and_sentinel",
		Description:     "User1 stakes 100 ZNN (720s) and Pillar4 deposits 50,000 QSR & registers Sentinel (5,000 ZNN) early in epoch 0 (>90% uptime)",
		SubmittedBlock:  snapBlock(regSentSend),
		ContractReceive: regSentCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"stake_send_hash":        stakeSend.Hash.String(),
			"stake_recv_changes":     stakeCR.ChangesHash,
			"sentinel_dep_send_hash": depSend.Hash.String(),
			"sentinel_reg_changes":   regSentCR.ChangesHash,
		},
	})

	// Step 1: Advance past epoch 0 boundary (height 365) so Pillar, Stake, Sentinel auto-Update settles epoch 0
	z.insertMomentumsTo(365)
	p1RewardE0 := z.uncollectedReward("pillar", Pillar1.Address)
	u1PillarE0 := z.uncollectedReward("pillar", User1.Address)
	u1StakeE0 := z.uncollectedReward("stake", User1.Address)
	p4SentE0 := z.uncollectedReward("sentinel", Pillar4.Address)
	if p1RewardE0.Znn.Sign() <= 0 || u1StakeE0.Qsr.Sign() <= 0 || p4SentE0.Znn.Sign() <= 0 || p4SentE0.Qsr.Sign() <= 0 {
		panic(fmt.Sprintf("expected non-zero epoch 0 rewards: p1=%+v u1Stake=%+v p4Sent=%+v", p1RewardE0, u1StakeE0, p4SentE0))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       1,
		Action:          "epoch_0_settled",
		Description:     "Advanced to momentum height 365: automatic Update settles epoch 0 for Pillar, Stake, and Sentinel contracts",
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"pillar_update_frontier":   snapContractFrontierBlock(z, types.PillarContract),
			"stake_update_frontier":    snapContractFrontierBlock(z, types.StakeContract),
			"sentinel_update_frontier": snapContractFrontierBlock(z, types.SentinelContract),
			"uncollected_epoch0": map[string]interface{}{
				"pillar1_pillar_znn":   p1RewardE0.Znn.String(),
				"user1_pillar_znn":     u1PillarE0.Znn.String(),
				"user1_stake_qsr":      u1StakeE0.Qsr.String(),
				"pillar4_sentinel_znn": p4SentE0.Znn.String(),
				"pillar4_sentinel_qsr": p4SentE0.Qsr.String(),
			},
			"pillar_epoch_history_raw":            dumpStoragePrefixHex(z, types.PillarContract, pillar.PrefixPillarEpochHistory),
			"pillar_reward_deposit_history_raw":   dumpStoragePrefixHex(z, types.PillarContract, abi_common.PrefixRewardDepositHistory),
			"stake_reward_deposit_history_raw":    dumpStoragePrefixHex(z, types.StakeContract, abi_common.PrefixRewardDepositHistory),
			"sentinel_reward_deposit_history_raw": dumpStoragePrefixHex(z, types.SentinelContract, abi_common.PrefixRewardDepositHistory),
		},
	})

	// Step 2: Advance past epoch 1 boundary (height 726) so Pillar, Stake, Sentinel auto-Update settles epoch 1
	// Note: User1's 720s stake expired during epoch 0, while Pillar & Sentinel remain active in epoch 1;
	// let's also add a second stake by User1 in epoch 1 so Stake earns in BOTH epochs 0 and 1!
	stakeSendE1 := z.send(&nom.AccountBlock{
		Address:       User1.Address,
		ToAddress:     types.StakeContract,
		TokenStandard: types.ZnnTokenStandard,
		Amount:        common.FromUint64(200 * Zexp),
		Data:          pack(stake.ABI(), "Stake", int64(360)),
	})
	z.insertMomentums(2)
	if cr := snapContractReceive(z, stakeSendE1.Hash, nil); cr == nil || cr.StatusCode != 1 {
		panic("failed to stake in epoch 1")
	}

	z.insertMomentumsTo(726)
	p1RewardE1 := z.uncollectedReward("pillar", Pillar1.Address)
	u1PillarE1 := z.uncollectedReward("pillar", User1.Address)
	u1StakeE1 := z.uncollectedReward("stake", User1.Address)
	p4SentE1 := z.uncollectedReward("sentinel", Pillar4.Address)
	pillarEpochHist := dumpStoragePrefixHex(z, types.PillarContract, pillar.PrefixPillarEpochHistory)
	pillarRdh := dumpStoragePrefixHex(z, types.PillarContract, abi_common.PrefixRewardDepositHistory)
	stakeRdh := dumpStoragePrefixHex(z, types.StakeContract, abi_common.PrefixRewardDepositHistory)
	sentinelRdh := dumpStoragePrefixHex(z, types.SentinelContract, abi_common.PrefixRewardDepositHistory)
	if len(pillarEpochHist) < 6 || len(stakeRdh) < 2 || len(sentinelRdh) < 2 {
		panic(fmt.Sprintf("expected multi-epoch history entries: pillarHist=%d stakeRdh=%d sentinelRdh=%d", len(pillarEpochHist), len(stakeRdh), len(sentinelRdh)))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       2,
		Action:          "epoch_1_settled",
		Description:     "User1 adds a second 200 ZNN stake (360s) in epoch 1; advancing to height 726 settles epoch 1 across Pillar, Stake, and Sentinel (creating le_u64(1)=0100000000000000 history keys)",
		SubmittedBlock:  snapBlock(stakeSendE1),
		ContractReceive: snapContractReceive(z, stakeSendE1.Hash, nil),
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"pillar_update_frontier":   snapContractFrontierBlock(z, types.PillarContract),
			"stake_update_frontier":    snapContractFrontierBlock(z, types.StakeContract),
			"sentinel_update_frontier": snapContractFrontierBlock(z, types.SentinelContract),
			"uncollected_after_epoch1": map[string]interface{}{
				"pillar1_pillar_znn":   p1RewardE1.Znn.String(),
				"user1_pillar_znn":     u1PillarE1.Znn.String(),
				"user1_stake_qsr":      u1StakeE1.Qsr.String(),
				"pillar4_sentinel_znn": p4SentE1.Znn.String(),
				"pillar4_sentinel_qsr": p4SentE1.Qsr.String(),
			},
			"pillar_epoch_history_raw":            pillarEpochHist,
			"pillar_reward_deposit_history_raw":   pillarRdh,
			"stake_reward_deposit_history_raw":    stakeRdh,
			"sentinel_reward_deposit_history_raw": sentinelRdh,
		},
	})

	// Step 3: Pillar1 CollectReward on PillarContract -> Token.Mint(ZNN) -> Pillar1 receives
	colPillar := z.send(&nom.AccountBlock{
		Address:   Pillar1.Address,
		ToAddress: types.PillarContract,
		Data:      pack(pillar.ABI(), "CollectReward"),
	})
	z.insertMomentums(4)
	colPillarCR := snapContractReceive(z, colPillar.Hash, nil)
	if colPillarCR == nil || colPillarCR.StatusCode != 1 || len(colPillarCR.DescendantBlocks) != 1 {
		panic(fmt.Sprintf("expected Pillar1 CollectReward with 1 Mint descendant, got %+v", colPillarCR))
	}
	mintPillarCR := snapContractReceive(z, mustHash(colPillarCR.DescendantBlocks[0].Hash), nil)
	if mintPillarCR == nil || mintPillarCR.StatusCode != 1 || len(mintPillarCR.DescendantBlocks) != 1 {
		panic(fmt.Sprintf("expected Token.Mint receive for Pillar1 reward, got %+v", mintPillarCR))
	}
	p1Recvs := z.receiveAll(Pillar1.Address)
	z.insertMomentum()
	p1Rem := z.uncollectedReward("pillar", Pillar1.Address)
	if p1Rem.Znn.Sign() != 0 || p1Rem.Qsr.Sign() != 0 {
		panic(fmt.Sprintf("expected Pillar1 uncollected reward == 0 after collect, got %+v", p1Rem))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       3,
		Action:          "collect_pillar_reward",
		Description:     "Pillar1 calls Pillar.CollectReward; Pillar emits Token.Mint(ZNN), Token mints & sends ZNN, Pillar1 receives and deposit zeroes",
		SubmittedBlock:  snapBlock(colPillar),
		ContractReceive: colPillarCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"token_mint_receive":    mintPillarCR,
			"user_receive_count":    len(p1Recvs),
			"user_receive_hash":     p1Recvs[0].Hash.String(),
			"user_receive_changes":  p1Recvs[0].ChangesHash.String(),
			"remaining_uncollected": map[string]string{"znn": p1Rem.Znn.String(), "qsr": p1Rem.Qsr.String()},
		},
	})

	// Step 4: User1 CollectReward on StakeContract -> Token.Mint(QSR) -> User1 receives
	colStake := z.send(&nom.AccountBlock{
		Address:   User1.Address,
		ToAddress: types.StakeContract,
		Data:      pack(stake.ABI(), "CollectReward"),
	})
	z.insertMomentums(4)
	colStakeCR := snapContractReceive(z, colStake.Hash, nil)
	if colStakeCR == nil || colStakeCR.StatusCode != 1 || len(colStakeCR.DescendantBlocks) != 1 {
		panic(fmt.Sprintf("expected User1 Stake CollectReward with 1 Mint descendant, got %+v", colStakeCR))
	}
	mintStakeCR := snapContractReceive(z, mustHash(colStakeCR.DescendantBlocks[0].Hash), nil)
	if mintStakeCR == nil || mintStakeCR.StatusCode != 1 || len(mintStakeCR.DescendantBlocks) != 1 {
		panic(fmt.Sprintf("expected Token.Mint receive for Stake reward, got %+v", mintStakeCR))
	}
	u1Recvs := z.receiveAll(User1.Address)
	z.insertMomentum()
	u1StakeRem := z.uncollectedReward("stake", User1.Address)
	if u1StakeRem.Znn.Sign() != 0 || u1StakeRem.Qsr.Sign() != 0 {
		panic(fmt.Sprintf("expected User1 Stake uncollected reward == 0, got %+v", u1StakeRem))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       4,
		Action:          "collect_stake_reward",
		Description:     "User1 calls Stake.CollectReward; Stake emits Token.Mint(QSR), Token mints & sends QSR, User1 receives and deposit zeroes",
		SubmittedBlock:  snapBlock(colStake),
		ContractReceive: colStakeCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"token_mint_receive":    mintStakeCR,
			"user_receive_count":    len(u1Recvs),
			"user_receive_hash":     u1Recvs[0].Hash.String(),
			"user_receive_changes":  u1Recvs[0].ChangesHash.String(),
			"remaining_uncollected": map[string]string{"znn": u1StakeRem.Znn.String(), "qsr": u1StakeRem.Qsr.String()},
		},
	})

	// Step 5: Pillar4 CollectReward on SentinelContract -> 2 descendants: Token.Mint(ZNN) + Token.Mint(QSR) -> Pillar4 receives both
	colSent := z.send(&nom.AccountBlock{
		Address:   Pillar4.Address,
		ToAddress: types.SentinelContract,
		Data:      pack(sentinel.ABI(), "CollectReward"),
	})
	z.insertMomentums(6)
	colSentCR := snapContractReceive(z, colSent.Hash, nil)
	if colSentCR == nil || colSentCR.StatusCode != 1 || len(colSentCR.DescendantBlocks) != 2 {
		panic(fmt.Sprintf("expected Pillar4 Sentinel CollectReward with 2 Mint descendants (ZNN+QSR), got %+v", colSentCR))
	}
	mintSentZnnCR := snapContractReceive(z, mustHash(colSentCR.DescendantBlocks[0].Hash), nil)
	mintSentQsrCR := snapContractReceive(z, mustHash(colSentCR.DescendantBlocks[1].Hash), nil)
	if mintSentZnnCR == nil || mintSentZnnCR.StatusCode != 1 || mintSentQsrCR == nil || mintSentQsrCR.StatusCode != 1 {
		panic(fmt.Sprintf("expected both Sentinel Token.Mint receives to succeed: znn=%+v qsr=%+v", mintSentZnnCR, mintSentQsrCR))
	}
	p4Recvs := z.receiveAll(Pillar4.Address)
	z.insertMomentum()
	if len(p4Recvs) != 2 {
		panic(fmt.Sprintf("expected Pillar4 to receive 2 reward blocks (ZNN+QSR), got %d", len(p4Recvs)))
	}
	p4SentRem := z.uncollectedReward("sentinel", Pillar4.Address)
	if p4SentRem.Znn.Sign() != 0 || p4SentRem.Qsr.Sign() != 0 {
		panic(fmt.Sprintf("expected Pillar4 Sentinel uncollected reward == 0, got %+v", p4SentRem))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       5,
		Action:          "collect_sentinel_dual_reward",
		Description:     "Pillar4 calls Sentinel.CollectReward; Sentinel emits 2 Token.Mint descendants (ZNN then QSR), Token mints both, Pillar4 receives both and deposit zeroes",
		SubmittedBlock:  snapBlock(colSent),
		ContractReceive: colSentCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
		Details: map[string]interface{}{
			"token_mint_znn_receive": mintSentZnnCR,
			"token_mint_qsr_receive": mintSentQsrCR,
			"user_receive_hashes":    []string{p4Recvs[0].Hash.String(), p4Recvs[1].Hash.String()},
			"user_receive_changes":   []string{p4Recvs[0].ChangesHash.String(), p4Recvs[1].ChangesHash.String()},
			"remaining_uncollected":  map[string]string{"znn": p4SentRem.Znn.String(), "qsr": p4SentRem.Qsr.String()},
		},
	})

	// Step 6: Repeat CollectReward with 0 deposit fails with ErrNothingToWithdraw
	colSentAgain := z.send(&nom.AccountBlock{
		Address:   Pillar4.Address,
		ToAddress: types.SentinelContract,
		Data:      pack(sentinel.ABI(), "CollectReward"),
	})
	z.insertMomentums(2)
	colSentAgainCR := snapContractReceive(z, colSentAgain.Hash, vmerr.ErrNothingToWithdraw)
	if colSentAgainCR == nil || colSentAgainCR.StatusCode != 2 {
		panic(fmt.Sprintf("expected repeat CollectReward to fail with status=2, got %+v", colSentAgainCR))
	}
	sc.Steps = append(sc.Steps, VMTraceStep{
		StepIndex:       6,
		Action:          "collect_reward_empty_fail",
		Description:     "Second Sentinel.CollectReward after deposit is drained fails (status=2, ErrNothingToWithdraw)",
		SubmittedBlock:  snapBlock(colSentAgain),
		ContractReceive: colSentAgainCR,
		Frontier:        snapFrontier(z),
		TrackedAccounts: snapAccounts(z, tracked...),
	})

	return sc
}

func generateVMScenarios() *VMScenariosVectors {
	// v1 reads a grace period of 0 as "use the default", so 1 s is the shortest one. The
	// momentum that ends an epoch is then too early to settle it, and an Update due every
	// 361 momentums is confirmed by the next one.
	configureRewards := func(cfg *common.ProtocolParamsConfig) {
		setEpochDuration(cfg, 3600)
		cfg.EpochUpdateGracePeriodSec = 1
		cfg.UpdateMinMomentumHeightDiff = 361
		cfg.StakeTimeUnitSec = 60
		cfg.StakeTimeMinSec = 60
		cfg.StakeTimeMaxSec = 720
	}
	withPostSpork := func(scenario func(z *mockChain, postSpork bool) VMScenarioVector, postSpork bool) func(z *mockChain) VMScenarioVector {
		return func(z *mockChain) VMScenarioVector { return scenario(z, postSpork) }
	}
	table := []struct {
		configure func(cfg *common.ProtocolParamsConfig)
		run       func(z *mockChain) VMScenarioVector
	}{
		{nil, scenarioBasicTransfer},
		{nil, scenarioFailedContractRefund},
		{func(cfg *common.ProtocolParamsConfig) { cfg.FuseExpirationMomentums = 10 }, scenarioPlasmaFuseCancel},
		{nil, scenarioTokenIssueMintBurn},
		{func(cfg *common.ProtocolParamsConfig) {
			// An 80 s lock followed by a 60 s revoke window; v1 stores the whole cycle.
			cfg.PillarEpochLockTimeSec = 140
			cfg.PillarEpochRevokeTimeSec = 60
			cfg.PillarRevokeThresholdSec = 80
		}, scenarioPillarLifecycle},
		{nil, scenarioSporkCreateActivate},
		{nil, scenarioHtlcCreateUnlockReclaim},
		{nil, scenarioPtlcCreateUnlockReclaim},
		{configureRewards, withPostSpork(scenarioStakeCancelPreVsPost, false)},
		{configureRewards, withPostSpork(scenarioStakeCancelPreVsPost, true)},
		{nil, scenarioPowSporkGatePR346},
		{configureBridge, withPostSpork(scenarioBridgeKeySporkGatePR347, false)},
		{configureBridge, withPostSpork(scenarioBridgeKeySporkGatePR347, true)},
		{nil, scenarioDynamicPlasmaRules},
		{configureBridge, scenarioEmbeddedRefundSpork},
		{configureRewards, scenarioMultiEpochRewardsAndCollect},
	}
	out := &VMScenariosVectors{Meta: makeMeta("vm_scenarios"), PillarEpochs: generatePillarEpochs()}
	for _, entry := range table {
		out.Scenarios = append(out.Scenarios, runOnMockChain(entry.configure, entry.run))
	}
	return out
}
