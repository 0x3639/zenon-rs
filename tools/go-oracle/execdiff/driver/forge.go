package main

import (
	"errors"
	"fmt"
	"math"
	"math/rand"
	"regexp"
	"slices"
	"strconv"
	"strings"

	"github.com/zenon-network/go-zenon-v1/internal/chain"
	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/vm/supervisor"
	"github.com/zenon-network/go-zenon-v1/internal/vm/vmerr"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

// Forged momentums (-forge): before the Rust node gets a momentum of the Go producer, it gets
// altered copies of it, sealed again with the key of the same pillar. The verdict of Go comes from
// the same ApplyMomentum call its import makes, on the parent state and without a commit. Both
// nodes must give the same verdict, and after a refusal the genuine momentum must still be good.

// errForgeryAccepted ends a run: both nodes accepted a forgery, so Rust is now on another chain.
var errForgeryAccepted = errors.New("both nodes accepted a forged momentum")

type forger struct {
	rng     *rand.Rand
	percent int
	kinds   []forgery
	end     uint64 // from this height the first forgery that Go accepts is offered and ends the run
}

// newForger makes a forger for a run of n momentums, or for a script, whose length is not known (n 0).
// An accepted forgery ends a run in its second half and never ends a script, unless end says so.
func newForger(rng *rand.Rand, percent int, kinds []forgery, n int, end uint64) *forger {
	if n > 0 {
		half := 1 + n/2 + rng.Intn(n-n/2) // at most n, the height before the last momentum
		if end == 0 {
			end = uint64(half)
		}
	} else if end == 0 {
		end = math.MaxUint64
	}
	return &forger{rng: rng, percent: percent, kinds: kinds, end: end}
}

type forgery struct {
	name string
	// fn alters dm and says whether it did.
	fn func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool
	// raw forgeries keep the ChangesHash and the prices as they are.
	raw bool
	// unsealed forgeries keep the hash and the signature of the momentum.
	unsealed bool
	// clock is the time both nodes have when they get the forgery, by default the one of the slot
	// of the genuine momentum.
	clock func(forged *nom.Momentum) uint64
}

// genuine marks a forgery that changes nothing but the time of arrival.
func (f forgery) genuine() bool { return f.fn == nil }

// before is the clock of a node that gets a momentum sec seconds before its timestamp.
func before(sec uint64) func(*nom.Momentum) uint64 {
	return func(m *nom.Momentum) uint64 { return m.TimestampUnix - sec }
}

// nextSlot moves dm to the next slot, sealed by the pillar elected there. The parent of dm decides the
// election; the frontier of the Go node is the genuine momentum already.
func nextSlot(w *World, _ *rand.Rand, dm *nom.DetailedMomentum) bool {
	dm.Momentum.TimestampUnix += 10
	parent, rel, err := w.g.mp.GetMomentumStoreAt(dm.Momentum.Previous())
	must(err)
	defer rel()
	elected, err := w.g.producerAt(parent, dm.Momentum.TimestampUnix)
	must(err)
	for _, k := range w.k.producers() {
		if k.Address == elected {
			dm.Momentum.PublicKey = k.Public
			return true
		}
	}
	return false // a pillar registered by the chain, whose key is not kept
}

func pick(r *rand.Rand, blocks []*nom.AccountBlock, ok func(b *nom.AccountBlock) bool) int {
	var idx []int
	for i, b := range blocks {
		if ok(b) {
			idx = append(idx, i)
		}
	}
	if len(idx) == 0 {
		return -1
	}
	return idx[r.Intn(len(idx))]
}

func anyBlock(*nom.AccountBlock) bool        { return true }
func isReceive(b *nom.AccountBlock) bool     { return b.BlockType == nom.BlockTypeContractReceive }
func isSend(b *nom.AccountBlock) bool        { return b.BlockType == nom.BlockTypeContractSend }
func hasSends(b *nom.AccountBlock) bool      { return isReceive(b) && len(b.DescendantBlocks) > 0 }
func hasManySends(b *nom.AccountBlock) bool  { return isReceive(b) && len(b.DescendantBlocks) > 1 }
func isUser(b *nom.AccountBlock) bool        { return !types.IsEmbeddedAddress(b.Address) }
func isUserSend(b *nom.AccountBlock) bool    { return b.BlockType == nom.BlockTypeUserSend }
func paysFused(b *nom.AccountBlock) bool     { return isUser(b) && b.FusedPlasma > 0 }
func remove(dm *nom.DetailedMomentum, i int) { dm.AccountBlocks = removed(dm.AccountBlocks, i) }

func powerOfTwo(n int) common.Uint256 {
	var b [32]byte
	b[31-n/8] = 1 << (n % 8)
	return common.FromBytes32(b)
}

func removed(b []*nom.AccountBlock, i int) []*nom.AccountBlock {
	return append(append([]*nom.AccountBlock(nil), b[:i]...), b[i+1:]...)
}

func insertAt(b []*nom.AccountBlock, i int, x *nom.AccountBlock) []*nom.AccountBlock {
	return append(append(append([]*nom.AccountBlock(nil), b[:i]...), x), b[i:]...)
}

// rehash gives block i a valid hash and signature and moves the later blocks of the account that
// follow it without a gap.
func (w *World) rehash(dm *nom.DetailedMomentum, i int) {
	b := dm.AccountBlocks[i]
	old := b.Hash
	b.Hash = b.ComputeHash()
	if a := w.accts[b.Address]; a != nil {
		sg, err := a.kp.Sign(b.Hash[:])
		must(err)
		b.Signature = sg[:]
	}
	for j := i + 1; j < len(dm.AccountBlocks); j++ {
		if n := dm.AccountBlocks[j]; n.Address == b.Address && n.PreviousHash == old {
			n.PreviousHash = b.Hash
			w.rehash(dm, j)
			return
		}
	}
}

func onBlock(ok func(*nom.AccountBlock) bool, fn func(r *rand.Rand, b *nom.AccountBlock)) func(*World, *rand.Rand, *nom.DetailedMomentum) bool {
	return func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, ok)
		if i < 0 {
			return false
		}
		fn(r, dm.AccountBlocks[i])
		w.rehash(dm, i)
		return true
	}
}

func onMomentum(fn func(r *rand.Rand, m *nom.Momentum)) func(*World, *rand.Rand, *nom.DetailedMomentum) bool {
	return func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool { fn(r, dm.Momentum); return true }
}

// onBody changes bytes that no hash covers.
func onBody(ok func(*nom.AccountBlock) bool, fn func(r *rand.Rand, b *nom.AccountBlock)) func(*World, *rand.Rand, *nom.DetailedMomentum) bool {
	return func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, ok)
		if i >= 0 {
			fn(r, dm.AccountBlocks[i])
		}
		return i >= 0
	}
}

func dropOne(ok func(*nom.AccountBlock) bool) func(*World, *rand.Rand, *nom.DetailedMomentum) bool {
	return func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, ok)
		if i >= 0 {
			remove(dm, i)
		}
		return i >= 0
	}
}

var forgeries = []forgery{
	// Which blocks, and in which order.
	{name: "drop-block", fn: dropOne(anyBlock)},
	{name: "drop-user", fn: dropOne(isUser)},
	{name: "drop-receive", fn: dropOne(isReceive)},
	{name: "drop-send", fn: dropOne(isSend)},
	{name: "drop-receive-and-sends", fn: func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, hasSends)
		if i < 0 {
			return false
		}
		gone := map[types.Hash]bool{dm.AccountBlocks[i].Hash: true}
		for _, d := range dm.AccountBlocks[i].DescendantBlocks {
			gone[d.Hash] = true
		}
		var keep []*nom.AccountBlock
		for _, b := range dm.AccountBlocks {
			if !gone[b.Hash] {
				keep = append(keep, b)
			}
		}
		dm.AccountBlocks = keep
		return true
	}},
	{name: "truncate", fn: func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		if len(dm.AccountBlocks) == 0 {
			return false
		}
		dm.AccountBlocks = dm.AccountBlocks[:r.Intn(len(dm.AccountBlocks))]
		return true
	}},
	{name: "swap", fn: func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		if len(dm.AccountBlocks) < 2 {
			return false
		}
		i := r.Intn(len(dm.AccountBlocks) - 1)
		j := i + 1 + r.Intn(len(dm.AccountBlocks)-1-i)
		dm.AccountBlocks[i], dm.AccountBlocks[j] = dm.AccountBlocks[j], dm.AccountBlocks[i]
		return true
	}},
	{name: "move-send", fn: func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, isSend)
		if i < 0 {
			return false
		}
		b := dm.AccountBlocks[i]
		rest := removed(dm.AccountBlocks, i)
		dm.AccountBlocks = insertAt(rest, r.Intn(len(rest)+1), b)
		return true
	}},
	{name: "repeat-block", fn: func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		if len(dm.AccountBlocks) == 0 {
			return false
		}
		b := dm.AccountBlocks[r.Intn(len(dm.AccountBlocks))]
		dm.AccountBlocks = insertAt(dm.AccountBlocks, r.Intn(len(dm.AccountBlocks)+1), b)
		return true
	}},
	{name: "repeat-send", fn: func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, isSend)
		if i < 0 {
			return false
		}
		dm.AccountBlocks = insertAt(dm.AccountBlocks, i, dm.AccountBlocks[i])
		return true
	}},

	// A contract receive that the contract does not make.
	{name: "receive-data", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) {
		b.Data = [][]byte{nil, {0, 0, 0, 0, 0, 0, 0, 1}, {0, 0, 0, 0, 0, 0, 0, 2}, {0, 0, 0, 0, 0, 0, 0, 3}, {1}}[r.Intn(5)]
	})},
	{name: "receive-changes-hash", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) { b.ChangesHash[r.Intn(32)] ^= 1 })},
	{name: "receive-from", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) { b.FromBlockHash[r.Intn(32)] ^= 1 })},
	{name: "receive-plasma", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) {
		if r.Intn(2) == 0 {
			b.FusedPlasma = 21000
		} else {
			b.Difficulty = 31500000
		}
	})},
	{name: "receive-amount", fn: onBlock(isReceive, func(_ *rand.Rand, b *nom.AccountBlock) { b.Amount = u256(1) })},
	{name: "receive-to", fn: onBlock(isReceive, func(_ *rand.Rand, b *nom.AccountBlock) { b.ToAddress = types.PlasmaContract })},
	{name: "receive-acknowledged", fn: func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		return onBlock(isReceive, func(_ *rand.Rand, b *nom.AccountBlock) { b.MomentumAcknowledged = w.last.Identifier() })(w, r, dm)
	}},
	{name: "receive-version", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) { b.Version = uint64(r.Intn(3)) })},
	{name: "receive-chain-id", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) { b.ChainIdentifier = uint64(r.Intn(2)) * 7 })},
	{name: "receive-height", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) { b.Height += uint64(r.Intn(3)) - 1 })},
	{name: "receive-type", fn: onBlock(isReceive, func(r *rand.Rand, b *nom.AccountBlock) { b.BlockType = uint64(r.Intn(7)) })},
	{name: "receive-signed", fn: onBody(isReceive, func(r *rand.Rand, b *nom.AccountBlock) {
		b.PublicKey, b.Signature = make([]byte, 32), make([]byte, 64)
	})},
	// Its sends. In a sealed forgery the listed copy follows the nested one half of the time.
	{name: "send-order", fn: onSends(hasManySends, func(r *rand.Rand, d []*nom.AccountBlock) []*nom.AccountBlock {
		d[0], d[len(d)-1] = d[len(d)-1], d[0]
		return d
	})},
	{name: "send-missing", fn: onSends(hasSends, func(r *rand.Rand, d []*nom.AccountBlock) []*nom.AccountBlock { return removed(d, r.Intn(len(d))) })},
	{name: "send-doubled", fn: onSends(hasSends, func(r *rand.Rand, d []*nom.AccountBlock) []*nom.AccountBlock { return append(d, d[r.Intn(len(d))]) })},
	{name: "send-amount", fn: onSends(hasSends, changeSend(func(_ *rand.Rand, b *nom.AccountBlock) { b.Amount = u256(1) }))},
	{name: "send-to", fn: onSends(hasSends, changeSend(func(_ *rand.Rand, b *nom.AccountBlock) { b.ToAddress = types.PillarContract }))},
	{name: "send-data", fn: onSends(hasSends, changeSend(func(_ *rand.Rand, b *nom.AccountBlock) { b.Data = append(b.Data, 0) }))},
	{name: "send-height", fn: onSends(hasSends, changeSend(func(r *rand.Rand, b *nom.AccountBlock) { b.Height = uint64(r.Intn(3)) * b.Height }))},
	{name: "send-previous", fn: onSends(hasSends, changeSend(func(r *rand.Rand, b *nom.AccountBlock) { b.PreviousHash[r.Intn(32)] ^= 1 }))},
	{name: "send-type", fn: onSends(hasSends, changeSend(func(r *rand.Rand, b *nom.AccountBlock) { b.BlockType = uint64(r.Intn(7)) }))},
	{name: "send-address", fn: onSends(hasSends, changeSend(func(_ *rand.Rand, b *nom.AccountBlock) { b.Address = types.SporkContract }))},
	{name: "send-changes-hash", fn: onSends(hasSends, changeSend(func(r *rand.Rand, b *nom.AccountBlock) { b.ChangesHash[r.Intn(32)] ^= 1 }))},
	{name: "send-nested", fn: onSends(hasManySends, func(_ *rand.Rand, d []*nom.AccountBlock) []*nom.AccountBlock {
		d[1].DescendantBlocks = []*nom.AccountBlock{d[0]}
		return d[1:]
	})},
	{name: "send-plasma", raw: true, unsealed: true, fn: onBody(hasSends, func(r *rand.Rand, b *nom.AccountBlock) {
		b.DescendantBlocks[r.Intn(len(b.DescendantBlocks))].BasePlasma = r.Uint64()
	})},

	// A user block its account did not make this way, signed again by the account.
	{name: "user-fused", fn: onBlock(paysFused, func(r *rand.Rand, b *nom.AccountBlock) { b.FusedPlasma += uint64(r.Intn(3)) - 1 })},
	{name: "user-no-plasma", fn: onBlock(isUser, func(_ *rand.Rand, b *nom.AccountBlock) { b.FusedPlasma, b.Difficulty = 0, 0 })},
	// Enough plasma for the block, but not at a raised price.
	{name: "user-cheap", fn: onBlock(paysFused, func(_ *rand.Rand, b *nom.AccountBlock) {
		if work := b.TotalPlasma - b.FusedPlasma; work < b.BasePlasma && b.TotalPlasma > b.BasePlasma {
			b.FusedPlasma = b.BasePlasma - work
		}
	})},
	{name: "user-much-plasma", fn: onBlock(isUser, func(r *rand.Rand, b *nom.AccountBlock) { b.FusedPlasma = 1 << (20 + r.Intn(44)) })},
	{name: "user-amount", fn: onBlock(isUserSend, func(r *rand.Rand, b *nom.AccountBlock) { b.Amount = powerOfTwo(r.Intn(256)) })},
	{name: "user-data", fn: onBlock(isUserSend, func(r *rand.Rand, b *nom.AccountBlock) { b.Data = make([]byte, r.Intn(1<<uint(r.Intn(16)))) })},
	{name: "user-acknowledged", fn: func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		old := w.oldMomentum(r)
		return onBlock(isUser, func(_ *rand.Rand, b *nom.AccountBlock) { b.MomentumAcknowledged = old })(w, r, dm)
	}},
	{name: "user-acknowledged-unknown", fn: onBlock(isUser, func(r *rand.Rand, b *nom.AccountBlock) { b.MomentumAcknowledged.Hash[r.Intn(32)] ^= 1 })},
	{name: "user-height", fn: onBlock(isUser, func(r *rand.Rand, b *nom.AccountBlock) { b.Height += uint64(r.Intn(3)) - 1 })},
	{name: "user-type", fn: onBlock(isUser, func(r *rand.Rand, b *nom.AccountBlock) { b.BlockType = uint64(r.Intn(7)) })},
	{name: "user-changes-hash", fn: onBlock(isUser, func(r *rand.Rand, b *nom.AccountBlock) { b.ChangesHash[r.Intn(32)] ^= 1 })},
	{name: "user-descendant", fn: func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		d := pick(r, dm.AccountBlocks, isSend)
		return d >= 0 && onBlock(isUser, func(_ *rand.Rand, b *nom.AccountBlock) {
			b.DescendantBlocks = []*nom.AccountBlock{dm.AccountBlocks[d]}
		})(w, r, dm)
	}},
	{name: "user-key", fn: func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		return onBlock(isUser, func(_ *rand.Rand, b *nom.AccountBlock) { b.PublicKey = w.k.producers()[0].Public })(w, r, dm)
	}},

	// The momentum itself, sealed again by its pillar.
	{name: "time-back", raw: true, fn: func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		dm.Momentum.TimestampUnix = w.now - uint64(r.Intn(2))*10
		return true
	}},
	{name: "time-between-slots", raw: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.TimestampUnix += uint64(1 + r.Intn(9)) })},
	// Not in the future, but late: the slot of another pillar or of another epoch.
	{name: "time-next-slot", raw: true, clock: before(0), fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.TimestampUnix += 10 * uint64(1+r.Intn(40)) })},
	// A momentum may be 10 seconds ahead of the clock of a node. These are valid but for their time.
	{name: "next-slot-10s", raw: true, clock: before(10), fn: nextSlot},
	{name: "next-slot-11s", raw: true, clock: before(11), fn: nextSlot},
	{name: "early-10s", clock: before(10)},
	{name: "early-11s", clock: before(11)},
	{name: "time-zero", raw: true, fn: onMomentum(func(_ *rand.Rand, m *nom.Momentum) { m.TimestampUnix = 0 })},
	{name: "version", raw: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.Version = uint64(r.Intn(4)) })},
	{name: "data", raw: true, fn: onMomentum(func(_ *rand.Rand, m *nom.Momentum) { m.Data = []byte{0} })},
	{name: "fusion-price", raw: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.NextFusionPrice += uint64(r.Intn(3)) - 1 })},
	{name: "work-price", raw: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.NextWorkPrice += uint64(r.Intn(3)) - 1 })},
	{name: "prices-zero", raw: true, fn: onMomentum(func(_ *rand.Rand, m *nom.Momentum) { m.NextFusionPrice, m.NextWorkPrice = 0, 0 })},
	{name: "changes-hash", raw: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.ChangesHash[r.Intn(32)] ^= 1 })},
	{name: "chain-id", raw: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.ChainIdentifier = uint64(r.Intn(2)) * 7 })},
	{name: "wrong-pillar", raw: true, fn: func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		ks := w.k.producers()
		dm.Momentum.PublicKey = ks[r.Intn(len(ks))].Public
		return true
	}},

	// Bytes that no hash covers: the hash of the momentum stays the genuine one.
	{name: "body-signature", raw: true, unsealed: true, fn: onBody(isUser, func(r *rand.Rand, b *nom.AccountBlock) { b.Signature[r.Intn(64)] ^= 1 })},
	{name: "body-no-signature", raw: true, unsealed: true, fn: onBody(isUser, func(_ *rand.Rand, b *nom.AccountBlock) { b.Signature = nil })},
	{name: "body-key", raw: true, unsealed: true, fn: onBody(isUser, func(r *rand.Rand, b *nom.AccountBlock) { b.PublicKey[r.Intn(32)] ^= 1 })},
	{name: "body-base-plasma", raw: true, unsealed: true, fn: onBody(anyBlock, func(r *rand.Rand, b *nom.AccountBlock) { b.BasePlasma = r.Uint64() >> uint(r.Intn(64)) })},
	{name: "body-total-plasma", raw: true, unsealed: true, fn: onBody(anyBlock, func(r *rand.Rand, b *nom.AccountBlock) { b.TotalPlasma = r.Uint64() >> uint(r.Intn(64)) })},
	{name: "body-amount", raw: true, unsealed: true, fn: onBody(anyBlock, func(_ *rand.Rand, b *nom.AccountBlock) { b.Amount = u256(3) })},
	{name: "body-order", raw: true, unsealed: true, fn: func(_ *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		n := len(dm.AccountBlocks)
		if n < 2 {
			return false
		}
		dm.AccountBlocks[0], dm.AccountBlocks[n-1] = dm.AccountBlocks[n-1], dm.AccountBlocks[0]
		return true
	}},
	{name: "body-missing", raw: true, unsealed: true, fn: dropOne(anyBlock)},
	{name: "seal", raw: true, unsealed: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.Signature[r.Intn(64)] ^= 1 })},
	{name: "no-seal", raw: true, unsealed: true, fn: onMomentum(func(_ *rand.Rand, m *nom.Momentum) { m.Signature = nil })},
	{name: "hash", raw: true, unsealed: true, fn: onMomentum(func(r *rand.Rand, m *nom.Momentum) { m.Hash[r.Intn(32)] ^= 1 })},
}

// foreignForgeries change bytes of a contract receive and its sends that the hash of the receive does not
// cover: it only commits to the hash that each send claims. Below the height of the contract receive rules
// go-zenon-v1 takes most of them, and they are part of the ChangesHash. -forge uses them only if -forge-kinds
// names them, because its chains depend on the length of the list it picks from.
var foreignForgeries = []forgery{
	{name: "unhashed-receive-plasma", fn: onBody(isReceive, somePlasma)},
	{name: "unhashed-send-plasma", fn: onSend(plain(somePlasma))},
	{name: "unhashed-send-key", fn: onSend(plain(func(r *rand.Rand, b *nom.AccountBlock) {
		b.PublicKey, b.Signature = make([]byte, 32*r.Intn(2)), make([]byte, 64)
	}))},
	{name: "unhashed-send-changes-hash", fn: onSend(plain(func(r *rand.Rand, b *nom.AccountBlock) { b.ChangesHash[r.Intn(32)] ^= 1 }))},
	{name: "stale-send-amount", fn: onSend(plain(staleAmount))},
	{name: "stale-send-token", fn: onSend(plain(staleToken))},
	{name: "stale-send-to", fn: onSend(staleTo)},
	{name: "stale-send-data", fn: onSend(plain(func(_ *rand.Rand, b *nom.AccountBlock) { b.Data = append(b.Data, 0) }))},
	{name: "stale-send-fused", fn: onSend(plain(func(r *rand.Rand, b *nom.AccountBlock) { b.FusedPlasma = r.Uint64() }))},
	{name: "stale-send-nonce", fn: onSend(plain(func(r *rand.Rand, b *nom.AccountBlock) { b.Nonce.Data[r.Intn(8)]++ }))},
	{name: "stale-send-previous", fn: onSend(plain(stalePrevious))},
	{name: "stale-send-height", fn: onSend(plain(staleHeight))},
	{name: "stale-send-address", fn: onSend(plain(staleAddress))},
	{name: "stale-send-receives", fn: onSend(staleReceive)},
	{name: "stale-send-user", fn: onSend(staleUser)},
	{name: "stale-send-nested", fn: onSend(plain(staleNested))},
	{name: "stale-send-height-of-receive", fn: onSend(func(_ *World, _ *rand.Rand, receive, b *nom.AccountBlock) { b.Height = receive.Height })},
	{name: "stale-send-height-greatest", fn: onSend(plain(func(_ *rand.Rand, b *nom.AccountBlock) { b.Height = math.MaxUint64 }))},
	{name: "stale-send-height-zero", fn: onSend(plain(func(_ *rand.Rand, b *nom.AccountBlock) { b.Height = 0 }))},
	{name: "stale-send-to-nobody", fn: onSend(plain(func(_ *rand.Rand, b *nom.AccountBlock) { b.ToAddress = types.ZeroAddress }))},
	{name: "stale-send-long-key", fn: onSend(plain(staleLongKey))},
	{name: "stale-send-work", fn: onSend(staleWork)},
	{name: "stale-send-user-receives", fn: onSend(staleUserReceive)},
	{name: "stale-send-receives-elsewhere", fn: onSend(staleReceiveElsewhere)},
	// The first send is the one that a receive follows its account with.
	{name: "stale-first-send-address", fn: onSendAt(func(*rand.Rand, int) int { return 0 }, func(w *World, r *rand.Rand, _, b *nom.AccountBlock) {
		if b.Address = someContract(r); r.Intn(2) == 0 {
			b.Address = w.k.Users[r.Intn(len(w.k.Users))].Address
		}
	})},
	// Several of them in the same send.
	{name: "stale-send-mixed", fn: onSend(func(w *World, r *rand.Rand, receive, b *nom.AccountBlock) {
		changes := []sendChange{
			plain(somePlasma), plain(staleAmount), plain(staleToken), staleTo, plain(stalePrevious),
			plain(staleHeight), plain(staleAddress), staleReceive, staleUser, plain(staleNested),
			plain(staleLongKey), staleWork, staleUserReceive, staleReceiveElsewhere,
		}
		for n := 2 + r.Intn(3); n > 0; n-- {
			changes[r.Intn(len(changes))](w, r, receive, b)
		}
	})},
}

// matching returns the forgeries whose name matches expr, or without expr all that -forge has by default.
func matching(expr string) ([]forgery, error) {
	re, err := regexp.Compile(expr)
	if err != nil {
		return nil, err
	}
	if expr == "" {
		return forgeries, nil
	}
	var out []forgery
	for _, f := range slices.Concat(forgeries, foreignForgeries) {
		if re.MatchString(f.name) {
			out = append(out, f)
		}
	}
	return out, nil
}

func changeSend(fn func(*rand.Rand, *nom.AccountBlock)) func(*rand.Rand, []*nom.AccountBlock) []*nom.AccountBlock {
	return func(r *rand.Rand, d []*nom.AccountBlock) []*nom.AccountBlock {
		b := d[r.Intn(len(d))]
		fn(r, b)
		b.Hash = b.ComputeHash()
		return d
	}
}

func somePlasma(r *rand.Rand, b *nom.AccountBlock) {
	plasma := []uint64{0, 1, 21000, r.Uint64()}
	b.BasePlasma, b.TotalPlasma = plasma[r.Intn(4)], plasma[1+r.Intn(3)]
}

func staleAmount(_ *rand.Rand, b *nom.AccountBlock) { b.Amount = u256(1) }

func staleToken(r *rand.Rand, b *nom.AccountBlock) {
	b.TokenStandard = []types.ZenonTokenStandard{types.ZnnTokenStandard, types.QsrTokenStandard, types.ZeroTokenStandard, {1}}[r.Intn(4)]
}

func staleTo(w *World, r *rand.Rand, _, b *nom.AccountBlock) {
	b.ToAddress = someContract(r)
	if r.Intn(2) == 0 {
		b.ToAddress = w.k.Users[r.Intn(len(w.k.Users))].Address
	}
}

func stalePrevious(r *rand.Rand, b *nom.AccountBlock) { b.PreviousHash[r.Intn(32)] ^= 1 }

// staleHeight puts a send elsewhere into the chain of its account: at the start, on a block that is there,
// which may be one of the same momentum, or on one that comes later.
func staleHeight(r *rand.Rand, b *nom.AccountBlock) {
	switch back := uint64(1 + r.Intn(4)); r.Intn(4) {
	case 0:
		b.Height, b.PreviousHash = 1, types.ZeroHash
	case 1:
		b.Height = 2 + uint64(r.Int63n(int64(min(b.Height, 1<<20)))) // it can be a changed one already
	case 2:
		if b.Height > back+1 {
			b.Height -= back
		}
	default:
		b.Height += uint64(1 + r.Intn(12))
	}
}

func staleAddress(r *rand.Rand, b *nom.AccountBlock) { b.Address = someContract(r) }

func someContract(r *rand.Rand) types.Address {
	return []types.Address{types.PillarContract, types.PlasmaContract, types.SporkContract, types.TokenContract}[r.Intn(4)]
}

// staleReceive makes b a second receive of the block that its own receive takes.
func staleReceive(_ *World, _ *rand.Rand, receive, b *nom.AccountBlock) {
	b.BlockType, b.FromBlockHash = nom.BlockTypeContractReceive, receive.FromBlockHash
	b.Amount, b.TokenStandard, b.ToAddress = u256(0), types.ZeroTokenStandard, types.ZeroAddress
}

// staleUser makes b the send of a user.
func staleUser(w *World, r *rand.Rand, _, b *nom.AccountBlock) {
	b.Address, b.BlockType = w.k.Users[r.Intn(len(w.k.Users))].Address, nom.BlockTypeUserSend
}

// staleUserReceive makes b the receive of a user, of a block that waits for them, or if there is none of
// the one that its own receive takes. go-zenon-v1 refuses that, because it is not sent to the user.
func staleUserReceive(w *World, r *rand.Rand, receive, b *nom.AccountBlock) {
	staleReceive(w, r, receive, b)
	b.Address, b.BlockType = w.k.Users[r.Intn(len(w.k.Users))].Address, nom.BlockTypeUserReceive
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	for _, i := range r.Perm(len(w.k.Users)) {
		user := w.k.Users[i].Address
		waiting, _, err := ms.GetAccountMailbox(user).GetPendingHashes(0, 1)
		must(err)
		if len(waiting) > 0 {
			b.Address, b.FromBlockHash = user, waiting[0]
			return
		}
	}
}

// staleReceiveElsewhere makes b a receive of another contract. go-zenon-v1 takes only one block there: the
// one that has the place in the queue of the other contract that receive takes in its own.
func staleReceiveElsewhere(w *World, r *rand.Rand, receive, b *nom.AccountBlock) {
	staleReceive(w, r, receive, b)
	b.Address = someContract(r)
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	place, err := ms.GetAccountStore(receive.Address).SequencerCursor()
	must(err)
	at := func(contract types.Address) *types.AccountHeader {
		sent, err := ms.GetAccountMailbox(contract).SequencerFront(place)
		must(err)
		return sent
	}
	for {
		if own := at(receive.Address); own == nil {
			return
		} else if own.Hash == receive.FromBlockHash {
			break
		}
		place++
	}
	contracts := types.EmbeddedContractsList()
	for _, i := range r.Perm(len(contracts)) {
		contract := contracts[i]
		sent := at(contract)
		if contract == receive.Address || sent == nil {
			continue
		}
		if height, ok, err := ms.GetBlockConfirmationHeight(sent.Hash); err == nil && ok && height == receive.MomentumAcknowledged.Height {
			b.Address, b.FromBlockHash = contract, sent.Hash
			return
		}
	}
}

// staleWork makes b the send of a user who has done the work for it.
func staleWork(w *World, r *rand.Rand, _, b *nom.AccountBlock) {
	b.Address, b.BlockType = w.k.Users[r.Intn(len(w.k.Users))].Address, nom.BlockTypeUserSend
	mine(b, uint64(1+r.Intn(1000)))
}

// staleLongKey gives b a key and a signature that are longer than any real ones.
func staleLongKey(r *rand.Rand, b *nom.AccountBlock) {
	b.PublicKey, b.Signature = make([]byte, 33+r.Intn(100)), make([]byte, 65+r.Intn(100))
	r.Read(b.PublicKey)
	r.Read(b.Signature)
}

// staleNested gives b a send of its own, half of the time one that follows another block than b.
func staleNested(r *rand.Rand, b *nom.AccountBlock) {
	nested := b.Copy()
	if r.Intn(2) == 0 {
		stalePrevious(r, nested)
	}
	b.DescendantBlocks = []*nom.AccountBlock{nested}
}

// sendChange changes the send b of receive.
type sendChange func(w *World, r *rand.Rand, receive, b *nom.AccountBlock)

func plain(fn func(*rand.Rand, *nom.AccountBlock)) sendChange {
	return func(_ *World, r *rand.Rand, _, b *nom.AccountBlock) { fn(r, b) }
}

// onSend changes one send of a contract receive, but not its hash. The copy that the momentum lists stays
// as it was, changes with it or is left out.
func onSend(change sendChange) func(*World, *rand.Rand, *nom.DetailedMomentum) bool {
	return onSendAt((*rand.Rand).Intn, change)
}

func onSendAt(which func(*rand.Rand, int) int, change sendChange) func(*World, *rand.Rand, *nom.DetailedMomentum) bool {
	return func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, hasSends)
		if i < 0 {
			return false
		}
		receive := dm.AccountBlocks[i]
		b := receive.DescendantBlocks[which(r, len(receive.DescendantBlocks))]
		listed := slices.IndexFunc(dm.AccountBlocks, func(x *nom.AccountBlock) bool { return isSend(x) && x.Hash == b.Hash })
		change(w, r, receive, b)
		if listed >= 0 {
			switch r.Intn(3) {
			case 0:
				dm.AccountBlocks[listed] = b
			case 1:
				remove(dm, listed)
			}
		}
		return true
	}
}

// onSends changes the sends nested in a contract receive. Half of the time the copies listed in
// the momentum change with them.
func onSends(ok func(*nom.AccountBlock) bool, fn func(*rand.Rand, []*nom.AccountBlock) []*nom.AccountBlock) func(*World, *rand.Rand, *nom.DetailedMomentum) bool {
	return func(w *World, r *rand.Rand, dm *nom.DetailedMomentum) bool {
		i := pick(r, dm.AccountBlocks, ok)
		if i < 0 {
			return false
		}
		b := dm.AccountBlocks[i]
		was := map[types.Hash]bool{}
		for _, d := range b.DescendantBlocks {
			was[d.Hash] = true
		}
		b.DescendantBlocks = fn(r, b.DescendantBlocks)
		if r.Intn(2) == 0 {
			var list []*nom.AccountBlock
			for _, x := range dm.AccountBlocks {
				if x == b {
					list = append(list, b.DescendantBlocks...)
				}
				if !isSend(x) || !was[x.Hash] {
					list = append(list, x)
				}
			}
			dm.AccountBlocks = list
		}
		for j, x := range dm.AccountBlocks {
			if x == b {
				w.rehash(dm, j)
				break
			}
		}
		return true
	}
}

// regular leaves out repeated blocks and the sends that no listed receive emits.
func regular(blocks []*nom.AccountBlock) []*nom.AccountBlock {
	emitted, seen := map[types.Hash]bool{}, map[types.Hash]bool{}
	for _, b := range blocks {
		for _, d := range b.DescendantBlocks {
			emitted[d.Hash] = true
		}
	}
	var out []*nom.AccountBlock
	for _, b := range blocks {
		if !seen[b.Hash] && (!isSend(b) || emitted[b.Hash]) {
			out = append(out, b)
		}
		seen[b.Hash] = true
	}
	return out
}

// oldMomentum returns an earlier momentum of the chain: any, one of the last few (which may lie
// before a spork activation) or one around the recency limit.
func (w *World) oldMomentum(r *rand.Rand) types.HashHeight {
	h := uint64(1 + r.Intn(int(w.height)))
	switch back := uint64(r.Intn(8)); r.Intn(3) {
	case 0:
		if back < w.height {
			h = w.height - back
		}
	case 1:
		if back += 355; back < w.height {
			h = w.height - back
		}
	}
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	m, err := ms.ByHeight(h)
	if err != nil || m == nil {
		return w.last.Identifier()
	}
	return m.Identifier()
}

var havePrice = regexp.MustCompile(`have (\d+), want \d+`)

// judge is Go's verdict at time now on a momentum that extends prev, without a commit.
func (n *GoNode) judge(dm *nom.DetailedMomentum, now uint64, opts supervisor.ApplyMomentumOptions) (*chain.MomentumTransaction, error) {
	ms, rel, err := n.mp.GetMomentumStoreAt(dm.Momentum.Previous())
	if err != nil { // no forgery changes the parent
		return nil, &nodeFailure{"go", err}
	}
	defer rel()
	opts.NowUnix = now
	opts.StoreLoader = n.mp.GetMomentumStoreAt
	return n.mvm.ApplyMomentum(ms, dm, opts)
}

func (w *World) seal(m *nom.Momentum, by *wallet.KeyPair) {
	m.Hash = m.ComputeHash()
	sg, err := by.Sign(m.Hash[:])
	must(err)
	m.Signature = sg[:]
}

func (w *World) producerKey(m *nom.Momentum) *wallet.KeyPair {
	for _, k := range w.k.producers() {
		if string(k.Public) == string(m.PublicKey) {
			return k
		}
	}
	panic("momentum of an unknown producer")
}

// forge makes one altered copy of raw. It returns nil if the forgery does not apply to raw.
func (w *World) forge(f forgery, raw []byte, slot uint64) []byte {
	if f.genuine() {
		return raw
	}
	dm, err := nom.DecodeDetailedMomentumRLP(raw)
	must(err)
	if !f.fn(w, w.forger.rng, dm) {
		return nil
	}
	m := dm.Momentum
	if !f.unsealed {
		m.Content = nom.NewMomentumContent(dm.AccountBlocks)
	}
	if !f.raw && w.forger.rng.Intn(4) > 0 {
		// The prices and the ChangesHash that Go wants for this content: a forgery with a plain
		// wrong hash is refused by every node and would hide a missing check. If Go does not
		// execute the content at all, take the hash of what is left without the strange blocks.
		for _, blocks := range [][]*nom.AccountBlock{dm.AccountBlocks, regular(dm.AccountBlocks)} {
			x := &nom.DetailedMomentum{Momentum: m.Copy(), AccountBlocks: blocks}
			x.Momentum.Content = nom.NewMomentumContent(blocks)
			if tx, err := w.g.judge(x, slot, supervisor.ApplyMomentumOptions{SkipHeaderVerify: true, BuildChangesHash: true}); err == nil {
				m.ChangesHash = tx.Detailed.Momentum.ChangesHash
				break
			}
		}
		for i := 0; i < 2; i++ {
			_, err := w.g.judge(dm, slot, supervisor.ApplyMomentumOptions{})
			if err == nil {
				break
			}
			have := havePrice.FindStringSubmatch(err.Error())
			if have == nil {
				break
			}
			price, _ := strconv.ParseUint(have[1], 10, 64)
			if errors.Is(err, vmerr.ErrMFusionPriceMismatch) {
				m.NextFusionPrice = price
			} else {
				m.NextWorkPrice = price
			}
		}
	}
	if !f.unsealed {
		w.seal(m, w.producerKey(m))
	}
	out, err := dm.EncodeRLP()
	if err != nil {
		return nil // no node can send it
	}
	if string(out) == string(raw) {
		return nil
	}
	return out
}

// forgeMomentums offers altered copies of raw, the momentum of the given slot, to both nodes. It says
// whether Rust took raw itself, which can arrive early.
func (w *World) forgeMomentums(raw []byte, slot uint64) (bool, error) {
	r := w.forger.rng
	if r.Intn(100) >= w.forger.percent {
		return false, nil
	}
	for n := 1 + r.Intn(4); n > 0; n-- {
		f := w.forger.kinds[r.Intn(len(w.forger.kinds))]
		forged := w.forge(f, raw, slot)
		if forged == nil {
			continue
		}
		now := slot
		dm, goErr := nom.DecodeDetailedMomentumRLP(forged)
		if goErr == nil {
			if f.clock != nil {
				now = f.clock(dm.Momentum)
			}
			_, goErr = w.g.judge(dm, now, supervisor.ApplyMomentumOptions{SealVerifier: w.g.cons})
		}
		ends := goErr == nil && !f.genuine()
		if ends && w.height < w.forger.end {
			w.st.Forged[f.name+"|accepted by go, not offered"]++
			w.st.NotOffered++
			continue
		}
		if ends {
			// Rust is about to leave the chain, so this is the last state that can be compared.
			if err := w.dumpCompare(); err != nil {
				return false, err
			}
		}
		rustErr := w.imp.Import(forged, now)
		if failure := failureOf(goErr, rustErr); failure != nil {
			w.st.Extra = map[string]string{"forged": fmt.Sprintf("%x", forged), "genuine": fmt.Sprintf("%x", raw)}
			return false, fmt.Errorf("%w, on a forged momentum %d (%s)", failure, w.height+1, f.name)
		}
		verdict := fmt.Sprintf("%s|%s|%s", f.name, errText(goErr), errText(rustErr))
		w.st.Forged[verdict]++
		w.st.Forgeries++
		if w.verb {
			fmt.Printf("  h%d forged %s\n", w.height+1, verdict)
		}
		if (goErr == nil) != (rustErr == nil) {
			w.st.Extra = map[string]string{"forged": fmt.Sprintf("%x", forged), "genuine": fmt.Sprintf("%x", raw)}
			return false, &Divergence{fmt.Sprintf("forged momentum %d (%s): go says %v, rust says %v", w.height+1, f.name, goErr, rustErr)}
		}
		if ends {
			w.st.EndedEarly = fmt.Sprintf("%s as momentum %d", f.name, w.height+1)
			return false, errForgeryAccepted
		}
		if goErr == nil {
			return true, nil
		}
	}
	return false, nil
}

var (
	variable    = regexp.MustCompile(`[0-9a-f]{12,}|z1[0-9a-z]{30,}|\d+`)
	rustWrapper = regexp.MustCompile(`^(uncommitted body error at|side-chain momentum) HashHeight \{[^}]*\}( rejected)?: `)
)

// errText is the reason of a refusal without its variable parts. "(body)" marks a refusal that is
// not a verdict on the hash of the momentum, because it may come from bytes no hash covers.
func errText(err error) string {
	if err == nil {
		return "accepted"
	}
	s := invariant(err.Error())
	if vmerr.IsBodyDeliveryError(err) || strings.HasPrefix(err.Error(), "uncommitted body error") {
		s = "(body) " + s
	}
	return s
}

// invariant is the text of a refusal without its variable parts.
func invariant(s string) string {
	s = variable.ReplaceAllString(rustWrapper.ReplaceAllString(s, ""), "#")
	return s[:min(200, len(s))]
}
