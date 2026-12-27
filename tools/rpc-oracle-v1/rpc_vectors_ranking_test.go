package rpc_test

import (
	"testing"

	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/pillar"
)

func init() { vecResults["pillar_ranking"] = vecPillarRanking }

// vecPillarRanking asks for the ranking of the pillars again and again while the chain and the
// pool change.
func vecPillarRanking(t *testing.T) *vecScenario {
	alice, bob, owner, prod := makeKey(10), makeKey(11), makeKey(50), makeKey(1)
	gen := vecLedgerGenesisFusing(t, alice, bob, prod, owner)
	e := newVecEnv(t, gen.Detailed.Momentum, gen.MomentumPatch)
	defer e.close()
	e.out.SporkAddress = vecHex(makeKey(40).addr.Bytes())
	e.growing = true
	frontier := func(a types.Address) types.HashHeight {
		ms, rel := e.mp.GetFrontierMomentumStore()
		defer rel()
		id, err := ms.GetAccountStore(a).Identifier()
		vecOK(t, err)
		return id
	}
	ask := func() {
		e.ok("embedded.pillar.getAll", 0, 10)
		e.ok("embedded.pillar.getAll", 1, 2)
		e.ok("embedded.pillar.getByOwner", owner.addr.String())
		e.ok("embedded.pillar.getByName", "PillarThree")
	}
	ask()

	// Most of what backs PillarOne moves to a backer of PillarThree.
	first := frontier(alice.addr)
	send := e.userBlock(alice, first.Height+1, first.Hash, gen.Detailed.Momentum, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: bob.addr, Amount: u256(800_000_000_000),
		TokenStandard: types.ZnnTokenStandard, FusedPlasma: 21_000,
	})
	m := e.commit(10, send)
	ask()
	first = frontier(bob.addr)
	m = e.commit(10, e.userBlock(bob, first.Height+1, first.Hash, m, nom.AccountBlock{
		BlockType: nom.BlockTypeUserReceive, FromBlockHash: send.Hash, FusedPlasma: 21_000,
	}))
	ask()
	// The weights are those of the last finished election tick.
	for i := 0; i < 3; i++ {
		m = e.commit(300)
		ask()
	}

	// The terms of a pillar change with the contract's receive, first in the pool only.
	update, err := pillar.ABI().PackMethod("UpdatePillar", "PillarThree", makeKey(3).addr, bob.addr, uint8(20), uint8(30))
	vecOK(t, err)
	first = frontier(owner.addr)
	call := e.userBlock(owner, first.Height+1, first.Hash, m, nom.AccountBlock{
		BlockType: nom.BlockTypeUserSend, ToAddress: types.PillarContract, TokenStandard: types.ZnnTokenStandard,
		Data: update, FusedPlasma: 105_000,
	})
	m = e.commit(10, call)
	ask()
	receive := e.contractReceive(types.PillarContract, call.Hash, m)
	e.pool(receive)
	ask()
	e.commit(10, receive.Block)
	ask()

	// A new epoch starts with new statistics.
	e.commit(86_400)
	ask()
	return e.out
}
