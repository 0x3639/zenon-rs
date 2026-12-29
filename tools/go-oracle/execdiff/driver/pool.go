package main

import (
	"bytes"
	"cmp"
	"fmt"

	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/pow"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

// poolMode leaves blocks waiting in the pools: a peer sends them, and they pay only the PoW price before
// a rise. Both pools have to drop such a block when a spork comes into force, and when it has waited for
// 360 momentums. A momentum takes it when the price has fallen again.
func (w *World) poolMode() error {
	s := &scen{World: w}
	u := s.k.Users
	s.go_(3)
	// From now on PoW for one plasma in a momentum keeps the price, and for two it doubles the price.
	s.setWorkPrice(s.k.Spork, 1, 100, 1)
	s.go_(2)
	s.leaveWaiting(u[2])
	s.leaveWaiting(u[3])
	for s.fail == nil && s.height < 40 { // a spork has to come into force
		s.keepPrice(1)
	}
	s.mustHave(u[2], 1, 0)
	s.mustHave(u[3], 1, 0) // sends nothing any more
	s.send("ok", u[2], u[1], nil, powFor(1))
	s.go_(1)
	s.mustHave(u[2], 2, 0)

	// A block that pays as little and takes the place of the first one does not make the account younger.
	// One that pays the present price does, but a momentum would take it here; limitsMode has it.
	s.leaveWaiting(u[6])
	s.leaveWaiting(u[4])
	s.keepPrice(200)
	s.takeItsPlace(u[6])
	s.mustHave(u[6], 1, 1)
	s.keepPrice(156)
	s.mustHave(u[6], 1, 1)
	s.keepPrice(1)
	s.mustHave(u[6], 1, 0)
	s.keepPrice(1)
	s.mustHave(u[4], 1, 1)
	s.keepPrice(1)
	s.mustHave(u[4], 1, 0)

	s.leaveWaiting(u[5])
	s.go_(5) // no work, so the price falls
	s.mustHave(u[5], 2, 0)
	return s.fail
}

// powFor pays for n plasma of a block with PoW and for the rest with fused plasma.
func powFor(n uint64) payment {
	return func(b *nom.AccountBlock, f fees) { mixed(n*f.pW/pow.PriceScaleFactor, 0)(b, f) }
}

// keepPrice makes n momentums that leave the PoW price as it is.
func (s *scen) keepPrice(n int) {
	for i := 0; i < n && s.fail == nil; i++ {
		s.send("ok", s.k.Users[0], s.k.Users[1], nil, powFor(1))
		s.go_(1)
	}
}

// leaveWaiting doubles the PoW price, sends a block that pays the price before and makes a momentum.
func (s *scen) leaveWaiting(from *wallet.KeyPair) {
	s.send("ok", s.k.Users[0], s.k.Users[1], nil, powFor(2))
	s.go_(1)
	s.send("ok", from, s.k.Users[1], nil, atOldPrices(powFor(10)))
	s.keepPrice(1)
	s.mustHave(from, 1, 1)
}

// takeItsPlace replaces the last waiting block of an account by one that pays the same and has a smaller hash.
func (s *scen) takeItsPlace(from *wallet.KeyPair) {
	if s.fail != nil {
		return
	}
	waiting := s.g.ap.GetUncommittedAccountBlocksByAddress(from.Address)
	old := waiting[len(waiting)-1]
	b := old.Copy()
	b.BasePlasma, b.TotalPlasma, b.ChangesHash, b.DescendantBlocks = 0, 0, types.ZeroHash, nil
	for bytes.Compare(b.Hash[:], old.Hash[:]) >= 0 {
		b.Amount, _ = b.Amount.Add(u256(1))
		s.sign(from, types.HashHeight{Height: old.Height - 1, Hash: old.PreviousHash}, b)
	}
	if err := s.admit(b, "in place of another", true); err != nil || s.World.fail != nil {
		s.fail = cmp.Or(s.World.fail, fmt.Errorf("after momentum %d: %w", s.height, err))
	}
}

// mustHave ends the run if the script did not get an account where it wants it: with so many blocks in
// momentums and so many that wait in the pool.
func (s *scen) mustHave(kp *wallet.KeyPair, confirmed uint64, waiting int) {
	if s.fail != nil {
		return
	}
	last, err := s.lastBlocks(true, kp.Address)
	if err != nil {
		s.fail = err
		return
	}
	var c types.HashHeight
	s.view(kp.Address, func(ctx *rctx) { c, err = ctx.as.Identifier() })
	must(err)
	if c.Height != confirmed || last[0].waiting != waiting || last[0].Height != confirmed+uint64(waiting) {
		s.fail = fmt.Errorf("after momentum %d account %s has %d blocks and %d in the pool, and the last one is %d, not %d and %d", s.height, kp.Address, c.Height, last[0].waiting, last[0].Height, confirmed, waiting)
	}
}
