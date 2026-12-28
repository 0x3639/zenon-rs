package main

import (
	"fmt"
	"math/rand"

	"github.com/0x3639/go-zenon-v1/internal/nom"
	"github.com/0x3639/go-zenon-v1/internal/types"
	"github.com/0x3639/go-zenon-v1/internal/wallet"
)

// Competing user blocks (-rivals): a second block at the height of one that waits in the pools or is in a
// momentum already, signed by the same account. Both nodes get them in the same order and have to choose
// the same one. Now and then each gets another one first, as in a network, and then either a momentum
// decides, or each gets the one of the other node, after which both have to have the same.

type rivals struct {
	rng     *rand.Rand
	percent int                 // of the user blocks that get a competing one
	signed  []*nom.AccountBlock // the last ones, to offer them again
	apart   map[types.Address]apart
}

// apart is an account of which the nodes got different blocks.
type apart struct {
	height uint64               // of the first of these blocks
	blocks [2]*nom.AccountBlock // of the producer and of the other node
}

func (r *rivals) keep(b *nom.AccountBlock) {
	if r != nil {
		r.signed = append(r.signed, b)
		r.signed = r.signed[max(0, len(r.signed)-100):]
	}
}

// isApart says whether the nodes may have different blocks of the account.
func (r *rivals) isApart(addr types.Address) bool {
	if r == nil {
		return false
	}
	_, ok := r.apart[addr]
	return ok
}

// maybeCompete makes a block that competes with one of kp for some of the user blocks.
func (w *World) maybeCompete(kp *wallet.KeyPair) {
	r := w.rivals
	if r == nil || r.rng.Intn(100) >= r.percent || w.isProd[kp.Address] || r.isApart(kp.Address) || w.fail != nil {
		return
	}
	if len(r.signed) > 0 && r.rng.Intn(5) == 0 {
		b := r.signed[r.rng.Intn(len(r.signed))]
		if !r.isApart(b.Address) {
			w.rival("again", b)
		}
		return
	}
	// The last two blocks of the account in momentums, and then those that wait.
	var blocks []*nom.AccountBlock
	w.view(kp.Address, func(c *rctx) {
		last, err := c.as.Identifier()
		must(err)
		for h := max(2, last.Height) - 1; h <= last.Height; h++ {
			b, err := c.as.ByHeight(h)
			must(err)
			blocks = append(blocks, b)
		}
	})
	confirmed := len(blocks)
	blocks = append(blocks, w.g.ap.GetUncommittedAccountBlocksByAddress(kp.Address)...)
	switch i := 1 + r.rng.Intn(len(blocks)); {
	case i == len(blocks):
		if last := blocks[i-1].Identifier(); r.rng.Intn(2) == 0 {
			w.eachItsOwn(w.newRival(kp, last, nil), w.newRival(kp, last, nil))
		}
	case i < confirmed:
		w.rival("of a confirmed block", w.newRival(kp, blocks[i-1].Identifier(), blocks[i]))
	case r.rng.Intn(4) == 0:
		last := blocks[i-1].Identifier()
		w.eachItsOwn(w.newRival(kp, last, blocks[i]), w.newRival(kp, last, blocks[i]))
	default:
		w.rival("of a waiting block", w.newRival(kp, blocks[i-1].Identifier(), blocks[i]))
	}
}

// newRival signs a block after last. It is a changed copy of like or, without like, a transfer.
func (w *World) newRival(kp *wallet.KeyPair, last types.HashHeight, like *nom.AccountBlock) *nom.AccountBlock {
	r := w.rivals.rng
	b := &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, ToAddress: w.k.Users[r.Intn(len(w.k.Users))].Address, TokenStandard: znn, Amount: u256(uint64(r.Intn(1000)))}
	change := 0
	if like != nil && r.Intn(4) > 0 {
		change = 1 + r.Intn(5)
		b = like.Copy()
		b.BasePlasma, b.TotalPlasma, b.ChangesHash, b.DescendantBlocks = 0, 0, types.ZeroHash, nil
	}
	switch change {
	case 0:
		if like != nil && r.Intn(2) == 0 { // the same amount of plasma for another block
			b.FusedPlasma, b.Difficulty, b.Nonce = like.FusedPlasma, like.Difficulty, like.Nonce
		}
	case 1:
		b.MomentumAcknowledged = w.last.Identifier()
	case 2:
		b.MomentumAcknowledged = w.oldMomentum(r)
	case 3:
		b.FusedPlasma += uint64(r.Intn(3)) - 1
	case 4:
		b.FusedPlasma += uint64(r.Intn(5000))
	case 5: // it pays for itself
		b.FusedPlasma, b.Difficulty, b.Nonce = 0, 0, nom.Nonce{}
		if b.BlockType == nom.BlockTypeUserSend {
			b.Data = append(b.Data, byte(r.Intn(256)))
		}
	}
	w.sign(kp, last, b)
	return b
}

// rival offers b to both nodes and counts what they say.
func (w *World) rival(kind string, b *nom.AccountBlock) {
	err := w.admit(b, "a rival "+kind, true)
	if w.fail != nil {
		return
	}
	verdict := errText(err)
	if err == nil {
		// Both have it now, and the pool may have dropped others for it.
		if _, err := w.lastBlocks(true, b.Address); err != nil {
			w.fail = err
			return
		}
		w.sendOf[b.Hash] = b
	}
	w.rivals.keep(b)
	w.st.Rivals[kind+"|"+verdict]++
}

// eachItsOwn gives each node one of two blocks of the same height.
func (w *World) eachItsOwn(own, other *nom.AccountBlock) {
	r := w.rivals
	ownErr, otherErr := w.prod.Submit(own, fromRPC), w.imp.Submit(other, fromRPC)
	if failure := failureOf(ownErr, otherErr); failure != nil {
		w.fail = fmt.Errorf("%w, on user blocks %s and %s after momentum %d", failure, own.Hash, other.Hash, w.height)
		return
	}
	if ownErr != nil || otherErr != nil {
		// Then they can not have different ones, and what one node says of a block the other must say, too.
		w.sameVerdict(own, ownErr, w.imp.Submit(own, fromRPC))
		w.sameVerdict(other, w.prod.Submit(other, fromRPC), otherErr)
		w.st.Rivals["each its own|refused"]++
		return
	}
	for _, b := range []*nom.AccountBlock{own, other} {
		w.sendOf[b.Hash] = b
		r.keep(b)
	}
	r.apart[own.Address] = apart{own.Height, [2]*nom.AccountBlock{own, other}}
	if r.rng.Intn(2) == 0 {
		w.exchange(own.Address)
		w.st.Rivals["each its own|exchanged"]++
	} else {
		w.st.Rivals["each its own|left to a momentum"]++
	}
}

// sameVerdict makes different verdicts of the nodes on b the result of the run.
func (w *World) sameVerdict(b *nom.AccountBlock, own, other error) {
	if w.fail != nil {
		return
	}
	if failure := failureOf(own, other); failure != nil {
		w.fail = fmt.Errorf("%w, on user block %s after momentum %d", failure, b.Hash, w.height)
	} else if w.st.Verdicts++; (own == nil) != (other == nil) {
		w.fail = &Divergence{fmt.Sprintf("block %d of %s after momentum %d: %s says %v, %s says %v", b.Height, b.Address, w.height, w.prod.Name(), own, w.imp.Name(), other)}
	}
}

// exchange gives each node the block that the other got first, and its own again, which its pool may have
// dropped since. Which one a pool keeps does not depend on the order, so both have to have the same block
// then.
func (w *World) exchange(addr types.Address) {
	blocks := w.rivals.apart[addr].blocks
	delete(w.rivals.apart, addr)
	for _, own := range []int{1, 0} {
		b := [2]*nom.AccountBlock{blocks[own], blocks[1-own]}
		if failure := failureOf(w.prod.Submit(b[0], fromRPC), w.imp.Submit(b[1], fromRPC)); failure != nil {
			w.fail = fmt.Errorf("%w, while the nodes exchanged blocks of %s after momentum %d", failure, addr, w.height)
			return
		}
	}
	if _, err := w.lastBlocks(true, addr); err != nil {
		w.fail = fmt.Errorf("%w, after the first got block %s before %s and the other one after it", err, blocks[0].Hash, blocks[1].Hash)
	}
}

// decided ends the difference of the accounts for which a momentum has the block of one of the nodes.
func (w *World) decided() {
	for addr, a := range w.rivals.apart {
		w.view(addr, func(c *rctx) {
			last, err := c.as.Identifier()
			must(err)
			if last.Height >= a.height {
				delete(w.rivals.apart, addr)
			}
		})
	}
}

// settleRivals exchanges the blocks that no momentum has taken, so that the pools can be compared.
func (w *World) settleRivals() error {
	if w.rivals == nil {
		return nil
	}
	var addrs []types.Address
	for addr := range w.rivals.apart {
		addrs = append(addrs, addr)
	}
	sortAddrs(addrs)
	for _, addr := range addrs {
		w.exchange(addr)
	}
	return w.fail
}

func (s *Stats) rivals() int {
	n := 0
	for _, k := range s.Rivals {
		n += k
	}
	return n
}
