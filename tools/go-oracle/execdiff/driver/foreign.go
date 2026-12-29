package main

import (
	"context"
	"math/rand"

	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/pillar"
	"github.com/zenon-network/go-zenon-v1/internal/vm/supervisor"
)

// foreignProducer makes momentums that go-zenon-v1 takes but does not make (-foreign): it changes those of
// the real builder with forgeries, and the Go node commits what is still valid. So the chain goes on after
// them, unlike after a forged momentum of -forge that both nodes accept.
type foreignProducer struct {
	pillar.MomentumBuilder
	w     *World
	rng   *rand.Rand
	kinds []forgery
}

// foreign lets the pillars of the Go node make momentums with these forgeries.
func (w *World) foreign(rng *rand.Rand, kinds []forgery) error {
	w.st.Foreign = map[string]int{}
	own := pillar.NewContentSelector(pillar.ContentSelectorConfig{
		MomentumPool: w.g.mp, AccountPool: w.g.ap, MomentumVM: w.g.mvm, Params: w.g.params,
		StoreLoader: w.g.mp.GetMomentumStoreAt, SealVerifier: w.g.cons,
	})
	return w.g.employ(w.k.producers(), &foreignProducer{own, w, rng, kinds})
}

func (p *foreignProducer) SelectAndBuildMomentum(ctx context.Context, req pillar.BuildRequest) (*pillar.BuildResult, error) {
	own, err := p.MomentumBuilder.SelectAndBuildMomentum(ctx, req)
	if err != nil {
		return nil, err
	}
	for n := p.rng.Intn(3 * len(p.kinds)); n > 0; n-- {
		kind := p.kinds[p.rng.Intn(len(p.kinds))]
		// The blocks belong to the pool, which must not change with them.
		dm := &nom.DetailedMomentum{Momentum: own.Tx.Detailed.Momentum.Copy()}
		for _, b := range own.Tx.Detailed.AccountBlocks {
			dm.AccountBlocks = append(dm.AccountBlocks, b.Copy())
		}
		if !kind.fn(p.w, p.rng, dm) {
			continue
		}
		dm.Momentum.Content = nom.NewMomentumContent(dm.AccountBlocks)
		tx, err := p.w.g.judge(dm, req.NowUnix, supervisor.ApplyMomentumOptions{BuildChangesHash: true, SkipHeaderVerify: true})
		if failure := failureOf(err); failure != nil {
			return nil, failure
		}
		if err != nil {
			continue
		}
		dm.Momentum.ChangesHash = tx.Detailed.Momentum.ChangesHash
		p.w.seal(dm.Momentum, req.ProducerKey)
		tx, err = p.w.g.judge(dm, req.NowUnix, supervisor.ApplyMomentumOptions{SealVerifier: p.w.g.cons})
		if failure := failureOf(err); failure != nil {
			return nil, failure
		}
		if err != nil {
			continue
		}
		own.Tx = tx
		p.w.st.Foreign[kind.name]++
	}
	return own, nil
}
