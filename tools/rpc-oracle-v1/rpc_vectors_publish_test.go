package rpc_test

import (
	"bytes"
	"encoding/json"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/rpc"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/token"
)

func init() {
	vecResults["publish"] = vecPublish
	vecResults["publish_after_sporks"] = vecPublishAfterSporks
	vecResults["publish_pooled_token"] = vecPublishPooledToken
}

// vecChange sets the member key of a block to value; a nil value removes it.
type vecChange struct {
	key   string
	value any
}

// publish records the publication of b as a client sends it, with some members changed.
func (e *vecEnv) publish(b *nom.AccountBlock, changes ...vecChange) string {
	e.t.Helper()
	raw, err := json.Marshal(rpc.ToRPCAccountBlock(b, nil, e.params, false))
	vecOK(e.t, err)
	block := map[string]any{}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	vecOK(e.t, dec.Decode(&block))
	for _, name := range []string{"token", "confirmationDetail", "pairedAccountBlock"} {
		delete(block, name)
	}
	for _, c := range changes {
		if c.value == nil {
			delete(block, c.key)
		} else {
			block[c.key] = c.value
		}
	}
	e.call("ledger.publishRawTransaction", block)
	return e.out.Cases[len(e.out.Cases)-1].Response
}

func (e *vecEnv) publishOK(b *nom.AccountBlock) {
	e.t.Helper()
	if resp := e.publish(b); !bytes.Contains([]byte(resp), []byte(`"result":null`)) {
		e.t.Fatalf("publish height %d: %s", b.Height, resp)
	}
}

func vecPublish(t *testing.T) *vecScenario {
	alice, bob, prod := makeKey(10), makeKey(11), makeKey(1)
	gen := vecLedgerGenesis(t, alice, bob, prod)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())
	g := gen.Detailed.Momentum
	ms, rel := e.mp.GetFrontierMomentumStore()
	aliceTip, err := ms.GetAccountStore(alice.addr).Identifier()
	vecOK(t, err)
	bobTip, err := ms.GetAccountStore(bob.addr).Identifier()
	vecOK(t, err)
	rel()
	send := func(b nom.AccountBlock) nom.AccountBlock {
		b.BlockType, b.ToAddress = nom.BlockTypeUserSend, bob.addr
		if b.Amount.IsZero() {
			b.Amount = u256(1000)
		}
		if b.TokenStandard == types.ZeroTokenStandard {
			b.TokenStandard = types.ZnnTokenStandard
		}
		return b
	}
	a2 := e.userBlock(alice, 2, aliceTip.Hash, g, send(nom.AccountBlock{FusedPlasma: 21_000}))
	a3 := e.userBlock(alice, 3, a2.Hash, g, send(nom.AccountBlock{FusedPlasma: 21_000}))
	m2 := e.commit(10, a2, a3)
	m3 := e.commit(10)
	valid := e.userBlock(alice, 4, a3.Hash, m2, send(nom.AccountBlock{FusedPlasma: 21_000}))

	// No block.
	for _, params := range []string{``, `,"params":null`, `,"params":[]`, `,"params":[null]`, `,"params":[{},1]`, `,"params":[[]]`, `,"params":[7]`} {
		e.raw([]byte(`{"jsonrpc":"2.0","id":1,"method":"ledger.publishRawTransaction"` + params + `}`))
	}

	// The refusals that come before the verifier, each with everything after it wrong as well.
	wrong := []vecChange{
		{"chainIdentifier", 4242}, {"address", types.PlasmaContract.String()}, {"tokenStandard", types.ZenonTokenStandard{0xaa, 1}.String()},
		{"blockType", nom.BlockTypeContractSend}, {"version", 0}, {"amount", "-1"},
	}
	for i := range wrong {
		e.publish(valid, wrong[i:]...)
		e.publish(valid, wrong[i])
	}

	// One wrong member at a time, alone and together with a negative amount.
	none := types.ZeroHash.String()
	for _, c := range [][]vecChange{
		{{"version", 0}}, {{"version", 2}},
		{{"chainIdentifier", 0}},
		{{"blockType", 0}}, {{"blockType", nom.BlockTypeGenesisReceive}}, {{"blockType", nom.BlockTypeUserReceive}}, {{"blockType", nom.BlockTypeContractReceive}}, {{"blockType", 6}},
		{{"address", types.ZeroAddress.String()}}, {{"address", nil}}, {{"address", bob.addr.String()}}, {{"address", makeKey(98).addr.String()}},
		{{"toAddress", types.ZeroAddress.String()}}, {{"toAddress", types.PillarContract.String()}},
		{{"tokenStandard", types.ZeroTokenStandard.String()}}, {{"tokenStandard", nil}}, {{"tokenStandard", types.QsrTokenStandard.String()}},
		{{"height", 0}}, {{"height", 1}}, {{"height", 3}}, {{"height", 5}}, {{"height", uint64(1) << 63}},
		{{"previousHash", none}}, {{"previousHash", a2.Hash.String()}}, {{"previousHash", makeHash(5).String()}},
		{{"height", 1}, {"previousHash", none}}, {{"height", 3}, {"previousHash", a2.Hash.String()}}, {{"height", 9}, {"previousHash", makeHash(5).String()}},
		{{"momentumAcknowledged", nil}},
		{{"momentumAcknowledged", map[string]any{"hash": none, "height": 0}}},
		{{"momentumAcknowledged", map[string]any{"hash": m2.Hash.String(), "height": 1}}},
		{{"momentumAcknowledged", map[string]any{"hash": makeHash(6).String(), "height": 2}}},
		{{"momentumAcknowledged", map[string]any{"hash": makeHash(6).String(), "height": 99}}},
		{{"momentumAcknowledged", map[string]any{"hash": g.Hash.String(), "height": 1}}},
		{{"momentumAcknowledged", map[string]any{"hash": m3.Hash.String(), "height": 3}}},
		{{"fromBlockHash", a2.Hash.String()}},
		{{"fusedPlasma", 0}}, {{"fusedPlasma", 20_999}}, {{"fusedPlasma", 21_001}}, {{"fusedPlasma", uint64(1) << 63}},
		{{"difficulty", 1}}, {{"difficulty", 31_500_000}}, {{"difficulty", uint64(1) << 63}}, {{"nonce", "zz"}}, {{"nonce", "0102030405060708"}}, {{"nonce", ""}},
		{{"usedPlasma", 1}}, {{"basePlasma", 1}}, {{"totalPlasma", 1}},
		{{"changesHash", makeHash(7).String()}},
		{{"data", "AAEC"}}, {{"data", make([]byte, 16<<10)}}, {{"data", make([]byte, 16<<10+1)}},
		{{"hash", none}}, {{"hash", nil}}, {{"hash", makeHash(8).String()}},
		{{"publicKey", ""}}, {{"publicKey", nil}}, {{"publicKey", bob.pub}}, {{"publicKey", bob.pub[:31]}},
		{{"signature", ""}}, {{"signature", nil}}, {{"signature", make([]byte, 64)}}, {{"signature", make([]byte, 63)}},
		{{"descendantBlocks", []any{map[string]any{"version": 1}}}},
		{{"descendantBlocks", []any{map[string]any{"version": 1, "address": alice.addr.String(), "height": 4, "previousHash": a3.Hash.String()}}}},
		{{"descendantBlocks", []any{map[string]any{"version": 1, "address": alice.addr.String(), "height": 4, "previousHash": a3.Hash.String(), "hash": makeHash(9).String()}}}, {"height", 5}, {"previousHash", makeHash(9).String()}},
	} {
		e.publish(valid, c...)
		e.publish(valid, append(c, vecChange{"amount", "-1"})...)
	}
	for _, amount := range []string{"0", "-0", "x", "", "1.5", "10000000000000", "57896044618658097711785492504343953926634992332820282019728792003956564819967",
		"57896044618658097711785492504343953926634992332820282019728792003956564819968", "-57896044618658097711785492504343953926634992332820282019728792003956564819968"} {
		e.publish(valid, vecChange{"amount", amount})
	}

	// Receives.
	receive := func(k testKey, height uint64, prev, from types.Hash) *nom.AccountBlock {
		return e.userBlock(k, height, prev, m2, nom.AccountBlock{BlockType: nom.BlockTypeUserReceive, FromBlockHash: from, FusedPlasma: 21_000})
	}
	received := receive(bob, 2, bobTip.Hash, a2.Hash)
	e.publish(receive(bob, 2, bobTip.Hash, makeHash(5)))
	e.publish(receive(bob, 2, bobTip.Hash, types.ZeroHash))
	for _, c := range []vecChange{{"amount", "5"}, {"tokenStandard", types.ZnnTokenStandard.String()}, {"toAddress", bob.addr.String()}, {"data", "AAEC"}, {"amount", "-5"}} {
		e.publish(received, c)
	}

	// Valid blocks, repeated and competing ones.
	e.publish(e.userBlock(alice, 4, a3.Hash, m2, send(nom.AccountBlock{Amount: u256(20_000_000_000_000), FusedPlasma: 21_000})))
	e.publishOK(valid)
	e.publishOK(valid)
	e.ok("ledger.getFrontierAccountBlock", alice.addr.String())
	e.publish(e.userBlock(alice, 4, a3.Hash, m2, send(nom.AccountBlock{Amount: u256(7), FusedPlasma: 21_000, Data: []byte("costs more per byte")})))
	e.publish(e.userBlock(alice, 4, a3.Hash, m2, send(nom.AccountBlock{Amount: u256(8), FusedPlasma: 42_000})))
	e.publish(valid)
	e.publish(receive(alice, 4, a3.Hash, a2.Hash)) // the send was to bob
	e.publishOK(received)
	e.publish(receive(bob, 3, received.Hash, a2.Hash))
	e.publishOK(receive(bob, 3, received.Hash, a3.Hash))
	for _, k := range []testKey{alice, bob} {
		e.ok("ledger.getUnconfirmedBlocksByAddress", k.addr.String(), 0, 10)
		e.ok("ledger.getAccountInfoByAddress", k.addr.String())
	}
	return e.out
}

// vecPublishAfterSporks has Dynamic Plasma enforced at height 2, HTLC at 3 and the bridge at 5.
func vecPublishAfterSporks(t *testing.T) *vecScenario {
	s := vecSeed{t: t, p: storage.NewPatch()}
	alice := makeKey(20)
	for _, k := range []struct {
		id     types.Hash
		name   string
		height uint64
	}{{types.DynamicPlasmaSpork, "DynamicPlasma", 2}, {types.HtlcSpork, "Htlc", 3}, {types.BridgeAndLiquiditySpork, "Bridge", 5}} {
		key := spork.SporkInfoKey(k.id)
		s.put(types.SporkContract, key[:], s.pack(spork.ABI().PackVariable("sporkInfo", k.id, k.name, "", true, k.height)))
	}
	fk := plasma.FusedAmountKey(alice.addr)
	s.put(types.PlasmaContract, fk[:], s.pack(plasma.ABI().PackVariable("fusedAmount", u256(500_000_000_000))))
	e := newVecEnv(t, nil, s.p)
	defer e.close()
	momentums := []*nom.Momentum{e.genesis}
	for h := 2; h <= 6; h++ {
		momentums = append(momentums, e.commitRaw(&nom.Momentum{Version: 2, NextFusionPrice: 1000, NextWorkPrice: 1000}, storage.NewPatch()))
	}
	for _, m := range momentums {
		b := e.userBlock(alice, 1, types.ZeroHash, m, nom.AccountBlock{BlockType: nom.BlockTypeUserSend, ToAddress: makeKey(21).addr, FusedPlasma: 21_000})
		e.publish(b)
		e.publish(b, vecChange{"amount", "-1"})
	}
	return e.out
}

// vecPublishPooledToken sends a token while the block that issues it is not made yet, waits in the
// pool, and is committed.
func vecPublishPooledToken(t *testing.T) *vecScenario {
	alice, bob, prod := makeKey(10), makeKey(11), makeKey(1)
	gen := vecLedgerGenesis(t, alice, bob, prod)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.growing = true
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())
	ms, rel := e.mp.GetFrontierMomentumStore()
	aliceTip, err := ms.GetAccountStore(alice.addr).Identifier()
	vecOK(t, err)
	rel()
	issue, err := token.ABI().PackMethod("IssueToken", "Pooled", "POOL", "", u256(500), u256(1000), uint8(8), true, true, false)
	vecOK(t, err)
	a2 := e.userBlock(alice, 2, aliceTip.Hash, gen.Detailed.Momentum, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: types.TokenContract, Amount: u256(100_000_000),
		TokenStandard: types.ZnnTokenStandard, Data: issue, FusedPlasma: 105_000,
	})
	m2 := e.commit(10, a2)
	issued := e.contractReceive(types.TokenContract, a2.Hash, m2)
	mint := issued.Block.DescendantBlocks[0]
	send := func(height uint64, prev types.Hash, ack *nom.Momentum) *nom.AccountBlock {
		return e.userBlock(alice, height, prev, ack, nom.AccountBlock{
			BlockType: nom.BlockTypeUserSend, ToAddress: bob.addr, Amount: u256(5), TokenStandard: mint.TokenStandard, FusedPlasma: 21_000,
		})
	}
	ask := func(b *nom.AccountBlock) {
		e.publish(b)
		e.publish(b, vecChange{"tokenStandard", vecToken.String()})
		e.publish(b, vecChange{"tokenStandard", types.ZenonTokenStandard{0xaa, 1}.String()})
		e.ok("embedded.token.getByZts", mint.TokenStandard.String())
		e.ok("embedded.token.getAll", 0, 10)
		e.ok("ledger.getUnreceivedBlocksByAddress", alice.addr.String(), 0, 10)
	}
	ask(send(3, a2.Hash, m2))
	e.pool(issued)
	ask(send(3, a2.Hash, m2))
	m3 := e.commit(10, issued.Block)
	ask(send(3, a2.Hash, m3))
	a3 := e.userBlock(alice, 3, a2.Hash, m3, nom.AccountBlock{BlockType: nom.BlockTypeUserReceive, FromBlockHash: mint.Hash, FusedPlasma: 21_000})
	e.publishOK(a3)
	e.publishOK(send(4, a3.Hash, m3))
	return e.out
}
