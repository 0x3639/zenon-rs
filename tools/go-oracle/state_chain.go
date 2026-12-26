package main

import (
	"crypto/ed25519"

	"github.com/0x3639/go-zenon-v1/internal/chain"
	"github.com/0x3639/go-zenon-v1/internal/chain/cache"
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/storage"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/spork"
)

// stateChain is an in-memory v1 chain whose momentums carry hand-written state, for cases
// that need a precise frontier instead of a produced one.
type stateChain struct {
	nomStore   *storage.VersionedStore
	chainCache *cache.ChainCache
	accounts   *chain.AccountPool
	momentums  *chain.MomentumPool
	params     *common.ProtocolParams
}

func newStateChain(params *common.ProtocolParams) *stateChain {
	nomStore := must(storage.NewVersionedStore(storage.NewMemEngine(), storage.DefaultVersionedOptions()))
	chainCache := must(cache.NewChainCache(storage.NewMemEngine()))
	accounts := chain.NewAccountPool(nomStore)
	momentums := must(chain.NewMomentumPool(chain.MomentumPoolConfig{
		NomStore: nomStore, ChainCache: chainCache, AccountPool: accounts, Params: params,
	}))
	return &stateChain{nomStore, chainCache, accounts, momentums, params}
}

func (c *stateChain) close() {
	mustNoErr(c.momentums.Close())
	mustNoErr(c.chainCache.Close())
	mustNoErr(c.nomStore.Close())
}

// commit appends a momentum whose state changes are the ones mutate writes.
func (c *stateChain) commit(m *nom.Momentum, mutate func(ms *chain.MomentumStore)) *nom.Momentum {
	view := c.nomStore.AcquireView()
	defer view.Release()
	ms := chain.NewMomentumStoreOverlay(storage.NewFlatOverlay(view, nil, nil), nil, nil)
	if mutate != nil {
		mutate(ms)
	}
	changes := ms.MomentumChanges()
	m.ChainIdentifier = c.params.ChainIdentifier()
	m.Height = 1
	if prev, _ := c.momentums.Frontier(); prev != nil {
		m.PreviousHash, m.Height = prev.Hash, prev.Height+1
	}
	m.ChangesHash = changes.PatchHash()
	m.Hash = m.ComputeHash()
	priv := ed25519.NewKeyFromSeed(make([]byte, ed25519.SeedSize))
	m.PublicKey = priv.Public().(ed25519.PublicKey)
	m.Signature = ed25519.Sign(priv, m.Hash[:])
	mustNoErr(c.momentums.AddMomentumTransaction(&chain.MomentumTransaction{
		Detailed: &nom.DetailedMomentum{Momentum: m}, Changes: changes,
	}))
	return m
}

func seedBalance(ms *chain.MomentumStore, addr types.Address, zts types.ZenonTokenStandard, amount common.Uint256) {
	mustNoErr(ms.GetAccountStore(addr).SetBalance(zts, amount))
	if zts == types.ZnnTokenStandard {
		mustNoErr(ms.SetZnnBalance(addr, amount))
	}
}

func seedFusedQsr(ms *chain.MomentumStore, addr types.Address, amount common.Uint256) {
	key, value := plasma.FusedAmountKey(addr), amount.ToBytes32()
	mustNoErr(ms.GetAccountStore(types.PlasmaContract).SetStorage(key[:], value[:]))
}

// seedActiveSpork stores id as activated and enforced from height on.
func seedActiveSpork(ms *chain.MomentumStore, id types.Hash, height uint64) {
	raw := must(chain.SporkRecord{ID: id, Name: "spork", Activated: true, EnforcementHeight: height}.EncodeABI())
	key := spork.SporkInfoKey(id)
	mustNoErr(ms.GetAccountStore(types.SporkContract).SetStorage(key[:], raw))
}
