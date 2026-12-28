package main

import (
	"github.com/0x3639/go-zenon-v1/internal/common"
	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/vm/contracts/pillar"
)

// PillarEpochsVector is a mock chain with epochs of one hour in which User1 leaves one pillar for
// another: the epochs that the pillar contract records, and what it then owes to each account.
type PillarEpochsVector struct {
	Name        string              `json:"name"`
	DelegateAt  uint64              `json:"delegate_at"`
	Until       uint64              `json:"until"`
	History     []PillarEpochRecord `json:"history"`
	Uncollected []PillarReward      `json:"uncollected"`
}

type PillarEpochRecord struct {
	Epoch    uint64 `json:"epoch"`
	Name     string `json:"name"`
	Produced int32  `json:"producedBlockNum"`
	Expected int32  `json:"expectedBlockNum"`
	Weight   string `json:"weight"`
}

type PillarReward struct {
	Address string `json:"address"`
	Znn     string `json:"znn"`
	Qsr     string `json:"qsr"`
}

func generatePillarEpochs() (out []PillarEpochsVector) {
	const momentumsInHour = 360
	configure := func(cfg *common.ProtocolParamsConfig) {
		setEpochDuration(cfg, 3600)
		cfg.EpochUpdateGracePeriodSec = 1
		cfg.UpdateMinMomentumHeightDiff = momentumsInHour
	}
	for _, c := range []PillarEpochsVector{
		{Name: "delegation_before_the_epoch", DelegateAt: 300, Until: 4*momentumsInHour + 1},
		{Name: "delegation_in_the_epoch", DelegateAt: 3 * momentumsInHour / 2, Until: 5 * momentumsInHour},
	} {
		out = append(out, runOnMockChain(configure, func(z *mockChain) PillarEpochsVector {
			v := c
			z.insertMomentumsTo(v.DelegateAt)
			z.send(&nom.AccountBlock{
				Address:       User1.Address,
				ToAddress:     types.PillarContract,
				TokenStandard: types.ZnnTokenStandard,
				Data:          pack(pillar.ABI(), "Delegate", Pillar2Name),
			})
			z.insertMomentumsTo(v.Until)

			for _, name := range []string{Pillar1Name, Pillar2Name, Pillar3Name} {
				var history struct{ List []PillarEpochRecord }
				z.rpc(&history, "embedded.pillar.getPillarEpochHistory", name, 0, 10)
				v.History = append(v.History, history.List...)
			}
			for _, addr := range []types.Address{
				Pillar1.Address, Pillar2.Address, Pillar3.Address,
				User1.Address, User2.Address, User3.Address, User4.Address, User5.Address,
			} {
				reward := z.uncollectedReward("pillar", addr)
				v.Uncollected = append(v.Uncollected, PillarReward{addr.String(), reward.Znn.String(), reward.Qsr.String()})
			}
			return v
		}))
	}
	return out
}
