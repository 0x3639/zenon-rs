package main

import (
	"context"
	"fmt"
	"math"
	"math/big"

	"github.com/zenon-network/go-zenon-v1/internal/genesis"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/pow"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

// fees is what a user block has to pay in the state it is signed for.
type fees struct {
	base       uint64 // base plasma of the block
	pF, pW     uint64 // prices of fused and of PoW plasma, 1000 each without DynamicPlasma
	oldF, oldW uint64 // those of the momentum before
	dp         bool
}

// late says whether b pays only the price before a rise, so that the pool takes it from a peer and not
// from RPC.
func (f fees) late(b *nom.AccountBlock) bool {
	enough := func(pF, pW uint64) bool { return pow.ValidPrice(b.FusedPlasma, b.Difficulty, f.base, pF, pW, true) }
	return f.dp && !enough(f.pF, f.pW) && enough(f.oldF, f.oldW)
}

// payment fills FusedPlasma, Difficulty and Nonce of a block whose address and previous hash are set.
type payment func(b *nom.AccountBlock, f fees)

// fusedFor returns the smallest fused plasma that makes a block with the given PoW plasma valid:
// fused + work >= base and, with DynamicPlasma,
// (fused*pW + work*pF) * 21000 >= floor(21000*pF/1000) * pW * base.
func (f fees) fusedFor(work uint64) uint64 {
	var fused uint64
	if work < f.base {
		fused = f.base - work
	}
	if !f.dp {
		return fused
	}
	n := func(x uint64) *big.Int { return new(big.Int).SetUint64(x) }
	unit := n(pow.AccountBlockBasePlasma)
	floor := new(big.Int).Div(new(big.Int).Mul(unit, n(f.pF)), n(pow.PriceScaleFactor))
	floor.Mul(floor, n(f.pW)).Mul(floor, n(f.base))
	paid := new(big.Int).Mul(n(work), n(f.pF))
	floor.Sub(floor, paid.Mul(paid, unit))
	if floor.Sign() <= 0 {
		return fused
	}
	perFused := unit.Mul(unit, n(f.pW))
	need := floor.Add(floor, perFused).Sub(floor, big.NewInt(1)).Div(floor, perFused).Uint64()
	return max(fused, need)
}

func mine(b *nom.AccountBlock, difficulty uint64) {
	nonce, err := pow.MinePoWNonce(context.Background(), b.Address, b.PreviousHash, difficulty)
	must(err)
	b.Difficulty, b.Nonce = difficulty, nonce
}

// mineOnce keeps the nonce: it does not cover the content of a block, so it also fits a second block
// with the same previous hash and at most the same difficulty.
func mineOnce(b *nom.AccountBlock, difficulty uint64) {
	if b.Difficulty, b.Nonce = difficulty, lastNonce; !pow.CheckPoWNonce(b) {
		mine(b, difficulty)
		lastNonce = b.Nonce
	}
}

var lastNonce nom.Nonce

// mixed pays with the given PoW plasma and the least fused plasma that is enough, plus extra.
func mixed(work uint64, extra int64) payment {
	return func(b *nom.AccountBlock, f fees) {
		mine(b, work*pow.PoWDifficultyPerPlasma)
		b.FusedPlasma = uint64(int64(f.fusedFor(work)) + extra)
	}
}

// atOldPrices pays for the momentum before the frontier.
func atOldPrices(pay payment) payment {
	return func(b *nom.AccountBlock, f fees) {
		f.pF, f.pW = f.oldF, f.oldW
		pay(b, f)
	}
}

// withDifficulty pays the full price with fused plasma and adds a PoW of the given difficulty.
func withDifficulty(difficulty uint64) payment {
	return func(b *nom.AccountBlock, f fees) {
		mine(b, difficulty)
		b.FusedPlasma = f.fusedFor(0)
	}
}

// powOnly pays everything with PoW; missing plasma makes it too cheap. 21000 plasma are 31.5 million
// hashes, about 7 s.
func powOnly(missing uint64) payment {
	return func(b *nom.AccountBlock, f fees) {
		work := f.base
		for f.fusedFor(work) > 0 {
			work += max(1, f.fusedFor(work)*f.pW/f.pF)
		}
		for work > f.base && f.fusedFor(work-1) == 0 {
			work--
		}
		mineOnce(b, work*pow.PoWDifficultyPerPlasma)
		b.Difficulty -= missing * pow.PoWDifficultyPerPlasma
	}
}

// badNonce pays enough, but with a nonce that does not reach the difficulty.
func badNonce(b *nom.AccountBlock, f fees) {
	mixed(100, 0)(b, f)
	for pow.CheckPoWNonce(b) {
		b.Nonce.Data[7]++
	}
}

// unmined claims a difficulty without any work. Above the admission limit only blocks inside a momentum
// may have it, and from 2^63 on the target without DynamicPlasma is so low that nonce 0..n reaches it.
func unmined(difficulty, fused uint64) payment {
	return func(b *nom.AccountBlock, f fees) {
		b.Difficulty, b.FusedPlasma = difficulty, fused
		for n := byte(0); difficulty >= 1<<63 && !pow.CheckPoWNonceLegacy(b); n++ {
			b.Nonce.Data[0] = n
		}
	}
}

// pay sets the plasma of a block. Without a chosen payment it is fused plasma, except that -pow lets
// the random mode choose others.
func (w *World) payFor(b *nom.AccountBlock, f fees) {
	pay := w.pay
	w.pay = nil
	if pay == nil && w.powShare > 0 && w.p(w.powShare) {
		pay = w.randomPayment(f)
	}
	if pay != nil {
		pay(b, f)
		return
	}
	b.FusedPlasma = f.base
	if f.pF > 1000 || f.dp {
		b.FusedPlasma = f.base*f.pF/1000 + 1 + uint64(w.rng.Intn(3000))
	}
}

func (w *World) randomPayment(f fees) payment {
	work := uint64(1 + w.rng.Intn(60))
	switch x := w.rng.Intn(100); {
	case f.pW > 1<<50:
		return nil // let the price fall: recorded difference 1.5 begins at 2^64
	case x < 40:
		return mixed(work, int64(w.rng.Intn(3000)))
	case x < 60:
		return mixed(work, 0)
	case x < 68:
		return mixed(work, -1)
	case x < 78:
		return mixed(uint64(60+w.rng.Intn(400)), 0)
	case x < 85:
		return withDifficulty(uint64(1 + w.rng.Intn(1499)))
	case x < 90:
		return badNonce
	case x < 94 || f.dp || w.prod != Backend(w.g) || w.gossip:
		return unmined(pow.PostDPMaxDifficultyForAccountBlock+uint64(w.rng.Intn(2)), f.base)
	default:
		w.unchecked = true
		return unmined([]uint64{math.MaxUint64, math.MaxUint64 - 1, 1 << 63, 1<<63 + uint64(w.rng.Int63())}[w.rng.Intn(4)], uint64(w.rng.Intn(2))*f.base)
	}
}

// setWorkPrice makes the PoW price react to a few blocks per momentum.
func (w *World) setWorkPrice(from *wallet.KeyPair, target uint64, percent, denominator uint8) {
	w.call(from, "plasma", "SetVariables", znn, zero, pow.DefaultMaxBasePlasmaInMomentum, pow.DefaultFusedPlasmaTarget, target, percent, denominator)
}

func (w *World) notePoW(b *nom.AccountBlock) {
	if b.Difficulty == 0 {
		return
	}
	if w.st.PoW == nil {
		w.st.PoW = map[string]int{}
	}
	kind := "mixed"
	switch {
	case b.Difficulty > pow.PostDPMaxDifficultyForAccountBlock:
		kind = "difficulty from 2^63"
	case b.FusedPlasma == 0:
		kind = "PoW only"
	case b.Difficulty < pow.PoWDifficultyPerPlasma:
		kind = "difficulty below one plasma"
	}
	w.st.PoW[kind]++
}

// send transfers one ZNN base unit with the given payment and records what must happen to it. With
// -gossip a block that is refused only because the price has risen is offered as from a peer, too.
func (s *scen) send(want string, from, to *wallet.KeyPair, data []byte, pay payment) {
	s.World.pay = pay
	ok := s.raw(from, to.Address, znn, u256(1), data, "transfer")
	if ok != (want == "ok" || s.gossip && s.late) {
		s.st.Unexpected = append(s.st.Unexpected, fmt.Sprintf("transfer at %d want=%q got=%v %s", s.height, want, ok, s.lastErr))
	}
}

// powPayments sends every kind of payment once, at the prices of the current state.
func (s *scen) powPayments() {
	u := s.k.Users
	dp := s.active('D')
	s.send("ok", u[0], u[1], nil, mixed(1, 0))
	s.send("refused", u[0], u[1], nil, mixed(1, -1))
	s.send("ok", u[0], u[1], nil, mixed(100, 0))
	s.send("refused", u[0], u[1], nil, mixed(100, -1))
	s.send("ok", u[1], u[2], []byte("data"), mixed(700, 0))
	s.send("ok", u[1], u[2], nil, mixed(30, 40_000))
	s.send("ok", u[2], u[3], nil, withDifficulty(1))
	s.send("ok", u[2], u[3], nil, withDifficulty(1499))
	s.send("refused", u[2], u[3], nil, badNonce)
	s.send("refused", u[2], u[3], nil, unmined(pow.PostDPMaxDifficultyForAccountBlock+1, 21_000))
	s.go_(1)
	s.send("refused", u[3], u[4], nil, powOnly(1))
	s.send("ok", u[3], u[4], nil, powOnly(0))
	s.World.pay = mixed(50, 0)
	s.x("ok", u[5], "stake", "Stake", znn, coins(10), int64(s.p_().StakeTimeUnitSec))
	s.World.pay = mixed(50, 0)
	s.x("ok", u[5], "plasma", "Fuse", qsr, coins(20), u[6].Address)
	s.go_(1)
	if s.prod == Backend(s.g) && !s.gossip && !dp {
		// Admission to the pool refuses these; a producer may still put them into a momentum.
		for i, d := range []uint64{math.MaxUint64, math.MaxUint64 - 1, 1 << 63, 1<<63 + 12345} {
			for _, data := range [][]byte{nil, make([]byte, 1080)} { // base plasma 21000 and 94440 of at most 94500
				s.send("refused", u[4+i%4], u[0], data, unmined(d, 0))
				s.unchecked = true
				s.send("ok", u[4+i%4], u[0], data, unmined(d, 0))
			}
			s.unchecked = true
			s.send("refused", u[4+i%4], u[0], make([]byte, 1081), unmined(d, 0))
		}
	}
	s.settle()
}

// powMode pays with PoW before and after DynamicPlasma and moves the PoW price up and down.
func (w *World) powMode() error {
	s := &scen{World: w}
	s.go_(3)
	s.powPayments()
	for s.fail == nil && s.height < 60 {
		s.go_(1)
	}
	if s.active('D') {
		s.powPayments()
		u := s.k.Users
		// target, percent, denominator; momentums with work; blocks in each of them
		for _, c := range [][5]uint64{{5, 50, 2, 14, 6}, {1, 100, 1, 20, 2}, {300, 10, 20, 12, 5}, {1, 1, 100, 6, 8}, {21_000, 100, 3, 3, 4}} {
			s.setWorkPrice(s.k.Spork, c[0], uint8(c[1]), uint8(c[2]))
			s.go_(2)
			for i := uint64(0); i < c[3] && s.fail == nil; i++ {
				for j := uint64(0); j < c[4]; j++ {
					s.send("ok", u[j%8], u[(j+1)%8], nil, mixed(1+7*j*i, 0))
				}
				s.send("refused", u[7], u[0], nil, mixed(1+i, -1))
				if s.gossip && c[0] == 5 && s.last.NextWorkPrice > s.before.NextWorkPrice {
					s.send("refused", s.k.Owner[0], u[0], nil, atOldPrices(mixed(400, -1)))
					s.send("refused", s.k.Owner[0], u[0], nil, atOldPrices(mixed(400, 0)))
				}
				s.go_(1)
				if c[0] == 5 && i == 0 { // the price has risen by a half
					s.send("refused", u[6], u[0], nil, powOnly(1))
					s.send("ok", u[6], u[0], nil, powOnly(0))
				}
			}
			s.go_(12) // no work: the price falls again
		}
		s.wantLate = true
	}
	s.settle()
	if s.fail != nil {
		return s.fail
	}
	s.report()
	return nil
}

// doublingWorkPrice is recorded difference 1.5: with the smallest target and the largest step two mixed
// blocks double the PoW price in every momentum. go-zenon-v1 keeps 2^64-1 when it passes 2^64.
func (w *World) doublingWorkPrice() error {
	s := &scen{World: w}
	s.go_(3)
	s.setWorkPrice(s.k.Spork, 1, 100, 1)
	s.go_(2)
	for i := 0; i < 60 && s.fail == nil; i++ {
		s.send("ok", s.k.Users[0], s.k.Users[1], nil, mixed(1, 0))
		s.send("ok", s.k.Users[1], s.k.Users[0], nil, mixed(1, 0))
		s.go_(1)
	}
	s.go_(3)
	if s.fail != nil {
		return s.fail
	}
	s.report()
	return nil
}

// wrappingDelay is recorded difference 1.8. The delay has to be close to 2^64, which only other
// protocol parameters than those of the network can give.
func (w *World) wrappingDelay() error {
	s := &scen{World: w}
	s.go_(3)
	for i := 0; i < 2 && s.fail == nil; i++ {
		s.x("", s.k.Admin, "liquidity", "SetAdditionalReward", znn, zero, coins(5), coins(50))
		s.go_(10)
	}
	return s.fail
}

// emptyLegacyEntry is recorded difference 1.7: no node starts from a genesis with a legacy entry of zero
// pillars, and the contract deletes an entry that reaches zero. Both nodes first start from the same
// genesis with the entry as it was, so the empty entry is the only reason to refuse the second one.
func emptyLegacyEntry(cfg *genesis.GenesisConfig, p *Profile, k *Keys, rust rustCommand) error {
	entry := cfg.PillarConfig.LegacyPillars[0]
	for _, count := range []uint8{entry.PillarCount, 0} {
		entry.PillarCount = count
		gj, err := genesis.MarshalGenesisJSON(cfg)
		must(err)
		g, goHash, goErr := NewGoNode(cfg, p.goParams(), p.goPool(), k.producers(), "")
		if goErr == nil {
			_ = g.Close()
		}
		r, rustHash, rustErr := rust.start(gj, p.rustParams(), k.producers())
		var closeErr error
		if rustErr == nil {
			closeErr = r.Close()
		}
		if failure := failureOf(goErr, rustErr, closeErr); failure != nil {
			return failure
		}
		fmt.Printf("legacy entry with %d pillars in the genesis: go=%v rust=%v\n", count, goErr, rustErr)
		if accepted := count > 0; (goErr == nil) != accepted || (rustErr == nil) != accepted || goHash != rustHash {
			return &Divergence{fmt.Sprintf("genesis with %d pillars in a legacy entry: go says %s %v, rust says %s %v", count, goHash, goErr, rustHash, rustErr)}
		}
	}
	return nil
}
