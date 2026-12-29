package main

import (
	"fmt"

	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/liquidity"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/stake"
)

// deadline is a moment at which a contract rule flips: a timestamp or a momentum height.
// fn sends the call that is sensitive to it; the call is confirmed exactly at, just before or just after it.
type deadline struct {
	t, h uint64
	fn   func(w *World)
}

type conf struct{ h, t uint64 }

func (w *World) dlT(t uint64, fn func(w *World)) { w.dls = append(w.dls, deadline{t: t, fn: fn}) }
func (w *World) dlH(h uint64, fn func(w *World)) { w.dls = append(w.dls, deadline{h: h, fn: fn}) }

func (w *World) resend(b *nom.AccountBlock) func(w *World) {
	return func(w *World) {
		w.submit(b.Address, &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, ToAddress: b.ToAddress, TokenStandard: b.TokenStandard, Amount: b.Amount, Data: append([]byte(nil), b.Data...)}, methodName(b.ToAddress, b.Data))
	}
}

// track registers the deadlines that follow from a call the contract accepted.
func (w *World) track(mn string, s *nom.AccountBlock) {
	kp := w.keyFor(s.Address)
	if kp == nil || !w.deadlines {
		return
	}
	c, p := w.confAt[s.Hash], w.p_()
	id := s.Hash
	call := func(cn, m string, args ...any) func(w *World) {
		return func(w *World) { w.call(kp, cn, m, znn, zero, args...) }
	}
	switch mn {
	case "stake.Stake":
		var d int64
		if stake.ABI().UnpackMethod(&d, "Stake", s.Data) == nil {
			w.dlT(c.t+uint64(d), call("stake", "Cancel", id))
		}
	case "liquidity.LiquidityStake":
		var d int64
		if liquidity.ABI().UnpackMethod(&d, "LiquidityStake", s.Data) == nil {
			w.dlT(c.t+uint64(d), call("liquidity", "CancelLiquidityStake", id))
		}
	case "plasma.Fuse":
		w.dlH(c.h+p.FuseExpirationMomentums, call("plasma", "CancelFuse", id))
	case "sentinel.Register":
		for k := uint64(0); k < 3; k++ {
			w.dlT(c.t+k*uint64(p.SentinelLockTimeSec)+uint64(p.SentinelRevokeThresholdSec), call("sentinel", "Revoke"))
			w.dlT(c.t+(k+1)*uint64(p.SentinelLockTimeSec), call("sentinel", "Revoke"))
		}
	case "pillar.Register", "pillar.RegisterLegacy":
		_, act := w.pillarNames()
		for _, x := range act {
			if x.StakeAddress != s.Address {
				continue
			}
			for k := uint64(0); k < 3; k++ {
				w.dlT(uint64(x.RegistrationTime)+k*uint64(p.PillarEpochLockTimeSec)+uint64(p.PillarRevokeThresholdSec), call("pillar", "Revoke", x.Name))
				w.dlT(uint64(x.RegistrationTime)+(k+1)*uint64(p.PillarEpochLockTimeSec), call("pillar", "Revoke", x.Name))
			}
		}
	case "bridge.SetTokenPair", "bridge.ChangeTssECDSAPubKey", "liquidity.SetTokenTuple", "liquidity.SetAdditionalReward":
		w.dlH(c.h+p.DefaultSoftDelayMomentum, w.resend(s))
	case "bridge.NominateGuardians", "bridge.ChangeAdministrator", "liquidity.NominateGuardians", "liquidity.ChangeAdministrator":
		w.dlH(c.h+p.DefaultAdministratorDelayMomentum, w.resend(s))
	case "bridge.UnwrapToken":
		var u bridge.UnwrapTokenParam
		if bridge.ABI().UnpackMethod(&u, "UnwrapToken", s.Data) == nil {
			w.dlH(c.h+2, func(w *World) {
				w.call(w.user(), "bridge", "Redeem", znn, zero, u.TransactionHash, u.LogIndex)
			})
		}
	case "bridge.Unhalt":
		w.dlH(c.h+p.DefaultUnhaltDurationMomentum, func(w *World) {
			w.call(w.user(), "bridge", "WrapToken", znn, coins(2), uint32(2), uint32(1), evm("dest"))
			w.call(w.bridgeAdmin(), "bridge", "SetAllowKeyGen", znn, zero, true)
		})
	case "accelerator.CreateProject":
		w.dlT(c.t+uint64(p.AcceleratorProjectVotingPeriodSec), func(w *World) {
			w.call(w.user(), "accelerator", "Update", znn, zero)
		})
	}
}

// updatesNow sends every Update by hand.
func (w *World) updatesNow() {
	u := w.user()
	for _, c := range []string{"pillar", "sentinel", "stake", "liquidity", "accelerator"} {
		w.call(u, c, "Update", znn, zero)
	}
}

// staticDeadlines registers the rule changes known from the parameters.
func (w *World) staticDeadlines() {
	p := w.p_()
	comm := func(w *World) { w.call(w.k.Comm, "spork", "CreateSpork", znn, zero, "window-spork", "d") }
	for _, x := range p.CommunitySporkWindows {
		w.dlH(x.Start, comm)
		w.dlH(x.End, comm)
	}
	for e := uint64(1); e < 60; e++ {
		end := uint64(genesisTs) + e*p.EpochDurationSec
		w.dlT(end, func(w *World) { // stakes, delegations and terms that change exactly at an epoch end
			w.call(w.user(), "stake", "Stake", znn, coins(uint64(1+w.rng.Intn(50))), p.StakeTimeUnitSec*int64(1+w.rng.Intn(3)))
			w.call(w.user(), "liquidity", "LiquidityStake", ztsLP, coins(uint64(1+w.rng.Intn(50))), p.StakeTimeUnitSec)
			for i := 0; i < 3; i++ {
				opByName([]string{"delegate", "pupdate", "undelegate", "sregister"}[w.rng.Intn(4)]).fn(w)
			}
		})
		w.dlT(end+p.EpochDurationSec/10, func(w *World) { // 90% uptime exactly
			u := w.user()
			w.call(u, "sentinel", "DepositQsr", qsr, coins(50_000))
			w.call(u, "sentinel", "Register", znn, coins(5_000))
		})
		w.dlT(end+uint64(p.EpochUpdateGracePeriodSec), (*World).updatesNow)
	}
}

func opByName(n string) op {
	for _, o := range ops {
		if o.name == n {
			return o
		}
	}
	panic(fmt.Sprint("no op ", n))
}

// heightDeadlines fires the calls that will be confirmed within one momentum of a height deadline.
func (w *World) heightDeadlines() {
	next := w.height + 1
	var keep, due []deadline
	for _, d := range w.dls {
		switch {
		case d.h == 0 || next+1 < d.h:
			keep = append(keep, d)
		case next > d.h+1:
		default:
			due = append(due, d)
			keep = append(keep, d)
		}
	}
	w.dls = keep
	w.rng.Shuffle(len(due), func(i, j int) { due[i], due[j] = due[j], due[i] })
	for i, d := range due {
		if i < 8 && w.p(70) {
			d.fn(w)
		}
	}
}

// timeDeadline picks a coming time deadline, sends its call and returns the slots that lead to it (0: none).
func (w *World) timeDeadline() uint64 {
	var keep, cand []deadline
	for _, d := range w.dls {
		if d.h == 0 && d.t+10 <= w.now {
			continue
		}
		keep = append(keep, d)
		if d.h == 0 && d.t <= w.now+3*w.prof.Cfg.EpochDurationSec {
			cand = append(cand, d)
		}
	}
	w.dls = keep
	if len(cand) == 0 {
		return 0
	}
	d := cand[w.rng.Intn(len(cand))]
	t := d.t - d.t%10 + uint64(w.rng.Intn(4))*10 - 10 // before, at (twice as likely to be at or after)
	if w.rng.Intn(3) == 0 {
		t = d.t
	}
	if t <= w.now || (t-uint64(genesisTs))%10 != 0 {
		return 0
	}
	// whatever else is due at the same moment is sent too
	n := 0
	w.rng.Shuffle(len(cand), func(i, j int) { cand[i], cand[j] = cand[j], cand[i] })
	for _, x := range cand {
		if x.t >= t-10 && x.t <= t+10 && n < 12 {
			x.fn(w)
			n++
		}
	}
	return (t - w.now) / 10
}

var _ types.Hash
