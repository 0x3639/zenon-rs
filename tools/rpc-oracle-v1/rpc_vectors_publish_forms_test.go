package rpc_test

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
)

func init() {
	vecResults["publish_forms"] = vecPublishForms
}

// vecNumbers writes b as a JSON array of numbers, which the RPC parser takes in place of base64.
func vecNumbers(b []byte) json.RawMessage {
	return json.RawMessage(strings.ReplaceAll(fmt.Sprint(b), " ", ","))
}

// vecPublishForms publishes blocks whose nonce, amount, data, public key and signature are written
// in forms that only the parser of ledger.publishRawTransaction accepts, or that it refuses: in the
// block itself, where an accepted form must lead to the same block, and in its descendants.
func vecPublishForms(t *testing.T) *vecScenario {
	alice, bob, prod := makeKey(10), makeKey(11), makeKey(1)
	gen := vecLedgerGenesis(t, alice, bob, prod)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())
	ms, rel := e.mp.GetFrontierMomentumStore()
	tip, err := ms.GetAccountStore(alice.addr).Identifier()
	vecOK(t, err)
	rel()
	ack := e.commit(10)

	raw := func(s string) json.RawMessage { return json.RawMessage(s) }
	next := func(amount uint64, data []byte) *nom.AccountBlock {
		b := nom.AccountBlock{BlockType: nom.BlockTypeUserSend, ToAddress: bob.addr, Amount: u256(amount), Data: data, FusedPlasma: 105_000}
		if amount > 0 {
			b.TokenStandard = types.ZnnTokenStandard
		}
		return e.userBlock(alice, tip.Height+1, tip.Hash, ack, b)
	}

	// Nothing here reaches the pool. A block whose nonce or amount is read as it is without that
	// form would, so these two get another hash.
	other := next(1000, []byte{0, 1, 2})
	// The verifier takes a block with descendants to follow on what the first of them follows on.
	first := fmt.Sprintf(`"version":1,"address":%q,"height":%d,"previousHash":%q`, alice.addr, other.Height, other.PreviousHash)
	forms := []struct {
		members []string
		values  []string
	}{
		{[]string{"nonce"}, []string{`""`, `"zz"`, `"0102"`, `"01020304050607zz"`, `"010203040506070809"`, `"0102030405060708"`, `null`, `7`, `[1,2,3,4,5,6,7,8]`}},
		{[]string{"data", "publicKey", "signature"}, []string{`[]`, `[0,1,3]`, `[null]`, `[256]`, `[-1]`, `[1.5]`, `["a"]`, `[[1]]`, `""`, `null`, `"!!"`, `7`}},
		{[]string{"amount"}, []string{`""`, `"abc"`, `"-1"`, `"-0"`, `"-abc"`, `"1.5"`, `"+1000"`, `null`, `1000`, `[1]`, `"` + strings.Repeat("9", 78) + `"`}},
	}
	for _, f := range forms {
		for _, member := range f.members {
			for _, value := range f.values {
				form := vecChange{member, raw(value)}
				if member == "nonce" || member == "amount" {
					e.publish(other, form, vecChange{"hash", makeHash(8).String()})
				} else {
					e.publish(other, form)
				}
				child := fmt.Sprintf(`{%s,%q:%s}`, first, member, value)
				e.publish(other, vecChange{"descendantBlocks", raw(`[` + child + `]`)})
				e.publish(other, vecChange{"descendantBlocks", raw(`[{` + first + `},{"version":1,"descendantBlocks":[` + child + `]}]`)})
			}
		}
	}

	// Each block is written in another accepted form, and the pool must hold the same block.
	accept := func(b *nom.AccountBlock, changes ...vecChange) {
		if resp := e.publish(b, changes...); !strings.Contains(resp, `"result":null`) {
			t.Fatalf("publish height %d with %v: %s", b.Height, changes, resp)
		}
		e.ok("ledger.getFrontierAccountBlock", alice.addr.String())
		tip = b.Identifier()
	}
	accept(next(1000, nil), vecChange{"nonce", ""})
	accept(next(1000, nil), vecChange{"nonce", "zz"})
	accept(next(1000, nil), vecChange{"nonce", "0102"})
	accept(next(1000, nil), vecChange{"nonce", raw(`null`)})
	accept(next(1000, nil), vecChange{"nonce", nil})
	accept(next(1000, nil), vecChange{"data", raw(`[]`)})
	accept(next(1000, nil), vecChange{"data", raw(`null`)})
	accept(next(1000, []byte{0, 1, 2}), vecChange{"data", raw(`[0,1,2]`)})
	accept(next(1000, []byte{0, 1, 0}), vecChange{"data", raw(`[null,1,null]`)})
	accept(next(1000, nil), vecChange{"amount", "+1000"})
	accept(next(1000, nil), vecChange{"publicKey", vecNumbers(alice.pub)})
	b := next(1000, nil)
	accept(b, vecChange{"signature", vecNumbers(b.Signature)})
	b = next(1000, []byte{255})
	accept(b, vecChange{"nonce", "zz"}, vecChange{"data", raw(`[255]`)}, vecChange{"publicKey", vecNumbers(b.PublicKey)}, vecChange{"signature", vecNumbers(b.Signature)})
	for _, amount := range []string{`""`, `"abc"`, `"-0"`, `"1.5"`, `null`} {
		accept(next(0, []byte{7}), vecChange{"amount", raw(amount)})
	}
	return e.out
}
