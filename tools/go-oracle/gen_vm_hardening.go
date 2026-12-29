package main

import (
	"fmt"

	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/abi_common"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/vmerr"
)

// VMHardeningVectors holds the contract rules DynamicPlasmaSpork switches on. Every rule is
// recorded before and after the spork.
type VMHardeningVectors struct {
	Meta   VectorMeta     `json:"meta"`
	Chains []ReplayVector `json:"chains"`
	Calls  SeededCalls    `json:"calls"`
}

// ReplayVector is a list of actions on a fresh mock chain with everything they change. A test
// can replay it without knowing what the scenario is about.
type ReplayVector struct {
	Name        string          `json:"name"`
	Description string          `json:"description"`
	Setup       VMScenarioSetup `json:"setup"`
	Steps       []ReplayStep    `json:"steps"`
}

// ReplayStep has the fields that belong to its action:
//
//	send              submitted_block: accepted and pooled
//	reject            template, error: refused by the admission of a send
//	momentums         count, frontier_momentum: the next momentums, and the last of them
//	implement_spork   spork, spork_id: from here on the node implements the spork under this id
//	contract_receive  contract_receive: how the contract received an earlier send
//	accounts          accounts: heights and balances
type ReplayStep struct {
	Action          string                `json:"action"`
	Description     string                `json:"description,omitempty"`
	SubmittedBlock  *SubmittedBlockSnap   `json:"submitted_block,omitempty"`
	Template        *SendTemplate         `json:"template,omitempty"`
	Error           *string               `json:"error,omitempty"`
	Count           int                   `json:"count,omitempty"`
	Frontier        *FrontierMomentumSnap `json:"frontier_momentum,omitempty"`
	Spork           string                `json:"spork,omitempty"`
	SporkID         string                `json:"spork_id,omitempty"`
	ContractReceive *ContractReceiveSnap  `json:"contract_receive,omitempty"`
	Accounts        []AccountSnap         `json:"accounts,omitempty"`
}

// SendTemplate is what a wallet fills in for a send.
type SendTemplate struct {
	Address       string `json:"address"`
	ToAddress     string `json:"to_address"`
	TokenStandard string `json:"token_standard"`
	AmountDec     string `json:"amount_dec"`
	DataHex       string `json:"data_hex"`
}

// recorder runs actions on a mock chain and writes them down.
type recorder struct {
	*mockChain
	steps []ReplayStep
}

func (r *recorder) record(step ReplayStep) { r.steps = append(r.steps, step) }

func (r *recorder) send(description string, b *nom.AccountBlock) *nom.AccountBlock {
	sent := r.mockChain.send(b)
	r.record(ReplayStep{Action: "send", Description: description, SubmittedBlock: snapBlock(sent)})
	return sent
}

// refuse records a send the node must not admit.
func (r *recorder) refuse(description string, b *nom.AccountBlock, want error) {
	template := &SendTemplate{
		Address: b.Address.String(), ToAddress: b.ToAddress.String(),
		TokenStandard: b.TokenStandard.String(), AmountDec: b.Amount.String(), DataHex: toHex(b.Data),
	}
	err := r.rejectSend(b, want)
	r.record(ReplayStep{Action: "reject", Description: description, Template: template, Error: errStr(err)})
}

func (r *recorder) momentums(n int) {
	r.insertMomentums(n)
	frontier := snapFrontier(r.mockChain)
	r.record(ReplayStep{Action: "momentums", Count: n, Frontier: &frontier})
}

// received records how the contract received send, which must fail with want or succeed when
// want is nil.
func (r *recorder) received(send *nom.AccountBlock, want error) {
	receive := snapContractReceive(r.mockChain, send.Hash, want)
	if receive == nil || (receive.StatusCode == 1) != (want == nil) {
		panic(fmt.Sprintf("receive of %s: expected error %v, got %+v", send.Hash, want, receive))
	}
	r.record(ReplayStep{Action: "contract_receive", ContractReceive: receive})
}

func (r *recorder) accounts(addrs ...types.Address) {
	r.record(ReplayStep{Action: "accounts", Accounts: snapAccounts(r.mockChain, addrs...)})
}

// call sends a contract call without tokens, lets the contract receive it, and records the
// outcome.
func (r *recorder) call(description string, from types.Address, data []byte, want error) {
	sent := r.send(description, &nom.AccountBlock{Address: from, ToAddress: types.BridgeContract, Data: data})
	r.momentums(2)
	r.received(sent, want)
}

// challenged makes a call twice, with the delay of its time challenge in between.
func (r *recorder) challenged(description string, delay uint64, data []byte) {
	r.call(description+" (starts the time challenge)", User5.Address, data, nil)
	r.momentums(int(delay))
	r.call(description, User5.Address, data, nil)
}

// scheduleSpork creates and activates a spork and returns its enforcement height.
func (r *recorder) scheduleSpork(name string) uint64 {
	created := r.send("create "+name, &nom.AccountBlock{
		Address: Spork.Address, ToAddress: types.SporkContract,
		Data: pack(spork.ABI(), "CreateSpork", "spork-under-test", name),
	})
	r.requireSporkID(name, created.Hash)
	r.momentums(1)
	r.send("activate "+name, &nom.AccountBlock{
		Address: Spork.Address, ToAddress: types.SporkContract,
		Data: pack(spork.ABI(), "ActivateSpork", created.Hash),
	})
	r.momentums(1)
	r.record(ReplayStep{Action: "implement_spork", Spork: name, SporkID: created.Hash.String()})
	return r.sporkEnforcementHeight(created.Hash)
}

// momentumsTo inserts momentums up to height.
func (r *recorder) momentumsTo(height uint64) {
	r.momentums(int(height - r.frontier().Height))
}

func recordReplay(name, description string, configure func(cfg *common.ProtocolParamsConfig), overrides map[string]any, scenario func(r *recorder)) ReplayVector {
	return runOnMockChain(configure, func(z *mockChain) ReplayVector {
		r := &recorder{mockChain: z}
		scenario(r)
		return ReplayVector{
			Name: name, Description: description, Steps: r.steps,
			Setup: VMScenarioSetup{
				Genesis: "mock", ChainIdentifier: z.params.ChainIdentifier(),
				EpochDurationSecs:  int64(z.params.Config().EpochDurationSec),
				ConstantsOverrides: overrides,
			},
		}
	})
}

// =====================================================================
// Bridge
// =====================================================================

// The network the bridge scenarios use, and token addresses on it. The digits below are
// arbitrary; the scenarios need three different tokens.
const (
	evmChainID       = uint32(1)
	evmBridgeAddress = "0x1111111111111111111111111111111111111111"
	evmTokenA        = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	evmTokenB        = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
	evmTokenC        = "0xcccccccccccccccccccccccccccccccccccccccc"
	evmUser          = "0x2222222222222222222222222222222222222222"
	redeemDelay      = uint32(12)
)

func bridgeOverrides() map[string]any {
	return map[string]any{
		"InitialBridgeAdministrator":   User5.Address.String(),
		"MinGuardians":                 4,
		"MinAdministratorDelay":        uint64(5),
		"MinSoftDelay":                 uint64(5),
		"MinUnhaltDurationInMomentums": uint64(5),
	}
}

func tokenPairCall(zts types.ZenonTokenStandard, address string, redeemable bool) []byte {
	return pack(bridge.ABI(), "SetTokenPair", bridge.NetworkClassEVM, evmChainID, zts, address,
		true, redeemable, false, common.FromUint64(1), uint32(15), redeemDelay, "{}")
}

func (r *recorder) softDelay() uint64 { return r.params.Config().DefaultSoftDelayMomentum }

// setNetwork registers the EVM network with the pair ZNN <-> token A.
func (r *recorder) setNetwork() {
	r.call("register the network", User5.Address,
		pack(bridge.ABI(), "SetNetwork", bridge.NetworkClassEVM, evmChainID, "Ethereum", evmBridgeAddress, "{}"), nil)
	r.challenged("pair ZNN with token A", r.softDelay(), tokenPairCall(types.ZnnTokenStandard, evmTokenA, true))
}

// openBridge brings the bridge into the state in which it wraps and unwraps tokens, and returns
// the private key of its signers.
func (r *recorder) openBridge() []byte {
	r.call("set the orchestrator info", User5.Address,
		pack(bridge.ABI(), "SetOrchestratorInfo", uint64(6), uint32(3), uint32(15), uint32(10)), nil)
	guardians := []types.Address{User1.Address, User2.Address, User3.Address, User4.Address, User5.Address}
	r.challenged("nominate the guardians", r.params.Config().DefaultAdministratorDelayMomentum,
		pack(bridge.ABI(), "NominateGuardians", guardians))
	key := deriveShortCoordKey(false, false)
	r.challenged("set the key of the signers", r.softDelay(),
		pack(bridge.ABI(), "ChangeTssECDSAPubKey", key.compressedB64, "", ""))
	r.setNetwork()
	return key.priv
}

// unwrapRequest is a transfer to Zenon that the signers of the bridge approved.
type unwrapRequest struct {
	txHash types.Hash
	token  string
	amount common.Uint256
}

func newUnwrapRequest(label, token string, amount uint64) unwrapRequest {
	return unwrapRequest{types.NewHash([]byte(label)), token, common.FromUint64(amount * Zexp)}
}

// unwrapCall signs the request; suffix is appended to the signature.
func (u unwrapRequest) unwrapCall(key []byte, suffix string) []byte {
	message := must(bridge.UnwrapMessageHash(bridge.NetworkClassEVM, evmChainID, u.txHash, 0, User3.Address, u.token, u.amount))
	return pack(bridge.ABI(), "UnwrapToken", bridge.NetworkClassEVM, evmChainID, u.txHash, uint32(0), User3.Address,
		u.token, u.amount, signBridgeECDSA(message, key)+suffix)
}

func (u unwrapRequest) redeemCall() []byte {
	return pack(bridge.ABI(), "Redeem", u.txHash, uint32(0))
}

// replayRemoveTokenPair covers go-zenon-v1 #151. RemoveTokenPair with the zero token standard is
// admitted before the spork and fails when the contract receives it; the spork refuses the send.
// A send confirmed by the momentum that enforces the spork was still admitted, and fails with
// the error of the spork.
func replayRemoveTokenPair(r *recorder) {
	removeCall := func(zts types.ZenonTokenStandard) []byte {
		return pack(bridge.ABI(), "RemoveTokenPair", bridge.NetworkClassEVM, evmChainID, zts, evmTokenA)
	}
	removeBlock := func(from types.Address, zts types.ZenonTokenStandard) *nom.AccountBlock {
		return &nom.AccountBlock{Address: from, ToAddress: types.BridgeContract, Data: removeCall(zts)}
	}
	r.momentumsTo(r.scheduleSpork("BridgeAndLiquiditySpork") + 1)
	r.setNetwork()

	r.call("a user removes the zero token", User1.Address, removeCall(types.ZeroTokenStandard), vmerr.ErrPermissionDenied)
	r.call("the administrator removes the zero token", User5.Address, removeCall(types.ZeroTokenStandard), vmerr.ErrTokenNotFound)
	r.call("a user removes a pair", User1.Address, removeCall(types.ZnnTokenStandard), vmerr.ErrPermissionDenied)
	r.call("the administrator removes a pair", User5.Address, removeCall(types.ZnnTokenStandard), nil)
	r.challenged("pair ZNN with token A again", r.softDelay(), tokenPairCall(types.ZnnTokenStandard, evmTokenA, true))

	r.momentumsTo(r.scheduleSpork("DynamicPlasmaSpork") - 1)
	user := r.send("a user removes the zero token just before the spork", removeBlock(User1.Address, types.ZeroTokenStandard))
	administrator := r.send("the administrator removes the zero token just before the spork", removeBlock(User5.Address, types.ZeroTokenStandard))
	r.momentums(2)
	r.received(user, vmerr.ErrForbiddenParam)
	r.received(administrator, vmerr.ErrForbiddenParam)

	r.refuse("a user removes the zero token", removeBlock(User1.Address, types.ZeroTokenStandard), vmerr.ErrForbiddenParam)
	r.refuse("the administrator removes the zero token", removeBlock(User5.Address, types.ZeroTokenStandard), vmerr.ErrForbiddenParam)
	r.call("a user removes a pair", User1.Address, removeCall(types.ZnnTokenStandard), vmerr.ErrPermissionDenied)
	r.call("the administrator removes a pair", User5.Address, removeCall(types.ZnnTokenStandard), nil)
	r.accounts(User1.Address, User5.Address, types.BridgeContract)
}

// replaySignatureLength covers go-zenon-v1 #156. A signature with a line feed at its end is 89
// characters long and still decodes. It is accepted before the spork and refused after it, by the
// send and, for a send confirmed by the momentum that enforces the spork, by the contract.
func replaySignatureLength(r *recorder) {
	r.momentumsTo(r.scheduleSpork("BridgeAndLiquiditySpork") + 1)
	key := r.openBridge()

	wrap := func(amount uint64) types.Hash {
		sent := r.send("wrap ZNN", &nom.AccountBlock{
			Address: User1.Address, ToAddress: types.BridgeContract,
			TokenStandard: types.ZnnTokenStandard, Amount: common.FromUint64(amount * Zexp),
			Data: pack(bridge.ABI(), "WrapToken", bridge.NetworkClassEVM, evmChainID, evmUser),
		})
		r.momentums(2)
		r.received(sent, nil)
		return sent.Hash
	}
	// signWrap returns the UpdateWrapRequest call that delivers the signature of a wrap request.
	signWrap := func(id types.Hash, suffix string) []byte {
		message := withFrontierContext(r.mockChain, types.BridgeContract, func(ctx abi_common.VmContext) types.Hash {
			request := must(bridge.GetWrapTokenRequestById(ctx, id))
			return must(bridge.WrapMessageHash(must(bridge.GetNetworkInfo(ctx, request.NetworkClass, request.ChainId)), request))
		})
		return pack(bridge.ABI(), "UpdateWrapRequest", id, signBridgeECDSA(message, key)+suffix)
	}
	block := func(data []byte) *nom.AccountBlock {
		return &nom.AccountBlock{Address: User2.Address, ToAddress: types.BridgeContract, Data: data}
	}
	wrapped := wrap(100)

	r.call("sign a wrap request with 89 characters", User2.Address, signWrap(wrapped, "\n"), nil)
	r.call("sign a wrap request with 88 characters", User2.Address, signWrap(wrapped, ""), nil)
	r.call("unwrap with 89 characters", User2.Address, newUnwrapRequest("length-before", evmTokenA, 1).unwrapCall(key, "\n"), nil)

	r.momentumsTo(r.scheduleSpork("DynamicPlasmaSpork") - 1)
	update := r.send("sign a wrap request with 89 characters just before the spork", block(signWrap(wrapped, "\n")))
	unwrap := r.send("unwrap with 89 characters just before the spork", block(newUnwrapRequest("length-at", evmTokenA, 1).unwrapCall(key, "\n")))
	r.momentums(2)
	r.received(update, vmerr.ErrInvalidECDSASignature)
	r.received(unwrap, vmerr.ErrInvalidECDSASignature)

	after := newUnwrapRequest("length-after", evmTokenA, 1)
	r.refuse("sign a wrap request with 89 characters", block(signWrap(wrapped, "\n")), vmerr.ErrInvalidECDSASignature)
	r.refuse("unwrap with 89 characters", block(after.unwrapCall(key, "\n")), vmerr.ErrInvalidECDSASignature)
	r.call("sign a wrap request with 88 characters", User2.Address, signWrap(wrapped, ""), nil)
	r.call("unwrap with 88 characters", User2.Address, after.unwrapCall(key, ""), nil)
	r.accounts(User1.Address, User2.Address, types.BridgeContract)
}

// replayRedeem covers go-zenon-v1 #154 and #155. The token pairs change between UnwrapToken and
// Redeem. Before the spork Redeem pays with any pair that has the token standard or the token
// address of the request, redeemable or not; after it the pair must match both and be redeemable.
func replayRedeem(r *recorder) {
	r.momentumsTo(r.scheduleSpork("BridgeAndLiquiditySpork") + 1)
	key := r.openBridge()
	r.challenged("pair QSR with token B", r.softDelay(), tokenPairCall(types.QsrTokenStandard, evmTokenB, true))
	for _, zts := range []types.ZenonTokenStandard{types.ZnnTokenStandard, types.QsrTokenStandard} {
		sent := r.send("wrap tokens, which the bridge pays out later", &nom.AccountBlock{
			Address: User1.Address, ToAddress: types.BridgeContract,
			TokenStandard: zts, Amount: common.FromUint64(1000 * Zexp),
			Data: pack(bridge.ABI(), "WrapToken", bridge.NetworkClassEVM, evmChainID, evmUser),
		})
		r.momentums(2)
		r.received(sent, nil)
	}
	unwrap := func(u unwrapRequest) unwrapRequest {
		r.call("unwrap", User2.Address, u.unwrapCall(key, ""), nil)
		return u
	}
	redeem := func(description string, u unwrapRequest, want error) {
		r.call(description, User2.Address, u.redeemCall(), want)
	}

	// Requests with an amount of their own, so that a payout shows which one it belongs to.
	exactBefore := unwrap(newUnwrapRequest("exact-before", evmTokenA, 1))
	redeem("redeem before the delay ends", exactBefore, vmerr.ErrInvalidRedeemPeriod)
	closedBefore := unwrap(newUnwrapRequest("closed-before", evmTokenA, 2))
	closedAfter := unwrap(newUnwrapRequest("closed-after", evmTokenA, 3))
	movedBefore := unwrap(newUnwrapRequest("moved-before", evmTokenB, 4))
	movedAfter := unwrap(newUnwrapRequest("moved-after", evmTokenB, 5))
	r.momentums(int(redeemDelay))
	redeem("redeem with the pair of the request", exactBefore, nil)
	redeem("redeem twice", exactBefore, vmerr.ErrInvalidRedeemRequest)

	r.challenged("close the pair of ZNN for redeems", r.softDelay(), tokenPairCall(types.ZnnTokenStandard, evmTokenA, false))
	redeem("redeem with a pair that is not redeemable", closedBefore, nil)

	r.challenged("pair QSR with token C", r.softDelay(), tokenPairCall(types.QsrTokenStandard, evmTokenC, true))
	r.challenged("pair ZNN with token B, closed for redeems", r.softDelay(), tokenPairCall(types.ZnnTokenStandard, evmTokenB, false))
	redeem("redeem QSR with a pair of ZNN that has the token address", movedBefore, nil)
	r.accounts(User3.Address, types.BridgeContract)

	r.momentumsTo(r.scheduleSpork("DynamicPlasmaSpork") + 1)
	redeem("redeem QSR while only a pair of ZNN has the token address", movedAfter, vmerr.ErrTokenNotFound)
	redeem("redeem ZNN while its pair has another token address", closedAfter, vmerr.ErrTokenNotFound)
	r.challenged("pair ZNN with token A again, closed for redeems", r.softDelay(), tokenPairCall(types.ZnnTokenStandard, evmTokenA, false))
	redeem("redeem with a pair that is not redeemable", closedAfter, vmerr.ErrTokenNotRedeemable)
	r.challenged("open the pair of ZNN for redeems", r.softDelay(), tokenPairCall(types.ZnnTokenStandard, evmTokenA, true))
	redeem("redeem with the pair of the request", closedAfter, nil)
	r.challenged("pair QSR with token B again", r.softDelay(), tokenPairCall(types.QsrTokenStandard, evmTokenB, true))
	redeem("redeem with the pair of the request", movedAfter, nil)
	exactAfter := unwrap(newUnwrapRequest("exact-after", evmTokenB, 6))
	redeem("redeem before the delay ends", exactAfter, vmerr.ErrInvalidRedeemPeriod)
	r.accounts(User3.Address, types.BridgeContract)
}

func generateVMHardening() *VMHardeningVectors {
	return &VMHardeningVectors{
		Meta: makeMeta("vm_hardening"),
		Chains: []ReplayVector{
			recordReplay("remove_token_pair", "RemoveTokenPair with the zero token standard (go-zenon-v1 #151)",
				configureBridge, bridgeOverrides(), replayRemoveTokenPair),
			recordReplay("signature_length", "UnwrapToken and UpdateWrapRequest with a signature of 89 characters (go-zenon-v1 #156)",
				configureBridge, bridgeOverrides(), replaySignatureLength),
			recordReplay("redeem", "Redeem after the token pairs changed (go-zenon-v1 #154, #155)",
				configureBridge, bridgeOverrides(), replayRedeem),
		},
		Calls: recordSeededCalls(),
	}
}
