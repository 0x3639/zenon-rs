package main

import (
	"bufio"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"math"
	"math/rand"
	"slices"
	"strings"

	"github.com/zenon-network/go-zenon-v1/internal/chain"
	"github.com/zenon-network/go-zenon-v1/internal/genesis"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/pow"
	"github.com/zenon-network/go-zenon-v1/internal/protocol"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

// Batches and branches (-mode sync). A third node, the maker, makes the momentums: a Go node that only the
// driver talks to. It can go back and make another branch, and it decides which of the waiting blocks a
// momentum takes. The two nodes that are compared get user blocks and batches of these momentums, in
// orders that a network can cause, and make none themselves. After every batch they must have given the
// same verdict and have the same frontier, the same pools and the same complete state.

// link is a momentum that the maker or the compared nodes have had on their chain.
type link struct {
	*nom.DetailedMomentum
	raw []byte
}

// branches is the World of the two compared nodes.
type branches struct {
	*World
	maker  *World
	rng    *rand.Rand
	links  map[types.Hash]*link
	tips   []types.Hash        // ends of branches, to go back to
	blocks []*nom.AccountBlock // the last user blocks of the maker, on any branch
	bad    [][][]byte          // the last batches that were rejected
	ops    int
}

// newBranches starts the maker. w is the World of the two nodes that are compared; the maker has a
// generator of its own, so that it makes the same chain whatever they are offered.
func newBranches(w *World, cfg *genesis.GenesisConfig, seed int64, ops int) (*branches, error) {
	g, _, err := NewGoNode(cfg, w.prof.goParams(), chain.AccountPoolConfig{}, w.k.producers(), "")
	if err != nil {
		return nil, err
	}
	b := &branches{World: w, rng: rand.New(rand.NewSource(seed ^ 0x6272616e6368)), links: map[types.Hash]*link{}, ops: ops}
	b.maker = &World{
		watch: w.watch, k: w.k, prof: w.prof, params: w.params, liveSpork: w.liveSpork, g: g, prod: g, imp: nobody{},
		rng: rand.New(rand.NewSource(seed)), dir: w.dir, arch: bufio.NewWriter(io.Discard), focus: w.focus, powShare: w.powShare, branches: b,
		// It only makes copies on demand.
		forger: newForger(rand.New(rand.NewSource(seed^0x666f726765)), 0, nil, 0, 0),
		st:     Stats{Cov: map[string]int{}, Reasons: map[string]int{}, SendRej: map[string]int{}},
	}
	w.gossip, w.isProd = true, map[types.Address]bool{} // nobody but the maker has the blocks of the producers
	w.st.Batches = map[string]int{}
	err = b.maker.initChain(cfg)
	if err == nil {
		b.links[b.maker.last.Hash] = &link{&nom.DetailedMomentum{Momentum: b.maker.last}, nil} // no peer sends it
	}
	return b, err
}

// count adds what the maker did to the statistics of the run.
func (b *branches) count() {
	made := b.maker.st
	b.st.Momentums, b.st.Receives, b.st.Accepted, b.st.Reverted = made.Momentums, made.Receives, made.Accepted, made.Reverted
	b.st.Descend, b.st.Cov, b.st.Reasons, b.st.PoW = made.Descend, made.Cov, made.Reasons, made.PoW
	b.st.UserBlocks += made.UserBlocks
	b.st.Epochs = made.Epochs
}

// nobody stands in for the importing node of the maker.
type nobody struct{}

func (nobody) Name() string                           { return "nobody" }
func (nobody) Submit(*nom.AccountBlock, source) error { return nil }
func (nobody) LastBlocks(addrs []types.Address) ([]lastBlock, error) {
	return make([]lastBlock, len(addrs)), nil
}
func (nobody) Produce(uint64) (*Produced, error) { return nil, errors.New("nobody makes no momentum") }
func (nobody) Import([]byte, uint64) error       { return nil }
func (nobody) Dump(string, types.HashHeight) (int, error) {
	return 0, errors.New("nobody has no state")
}
func (nobody) Explain([]byte) ([]explainRow, error) { return nil, nil }
func (nobody) Close() error                         { return nil }

// madeMomentum and madeBlock keep what the maker has made.
func (b *branches) madeMomentum(raw []byte, dm *nom.DetailedMomentum) {
	b.links[dm.Momentum.Hash] = &link{dm, raw}
}

func (b *branches) madeBlock(block *nom.AccountBlock) {
	b.blocks = append(b.blocks, block)
	b.blocks = b.blocks[max(0, len(b.blocks)-200):]
}

// path returns the momentums above the last one that has(…) and ends with tip.
func (b *branches) path(tip types.Hash, has func(id types.HashHeight) bool) []*link {
	var out []*link
	for at := tip; ; {
		l := b.links[at]
		if l == nil || has(l.Momentum.Identifier()) {
			slices.Reverse(out)
			return out
		}
		out = append(out, l)
		at = l.Momentum.PreviousHash
	}
}

// canonical says whether a momentum is on the present chain of n.
func canonical(n *GoNode) func(id types.HashHeight) bool {
	return func(id types.HashHeight) bool {
		ms, rel := n.mp.GetFrontierMomentumStore()
		defer rel()
		ok, err := ms.IsCanonical(id)
		must(err)
		return ok
	}
}

// see makes the frontier of the Go node the one that new blocks are made for.
func (w *World) see() {
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	last, err := ms.Frontier()
	must(err)
	w.last, w.height, w.now, w.before = last, last.Height, last.TimestampUnix, nil
	if last.Height > 1 {
		w.before, err = ms.ByHeight(last.Height - 1)
		must(err)
	}
}

// goTo takes the maker to the momentum tip: back to the last one it has in common, and up again.
func (b *branches) goTo(tip types.Hash) error {
	m := b.maker
	up := b.path(tip, canonical(m.g))
	from := b.links[tip].Momentum.Height
	if len(up) > 0 {
		from = up[0].Momentum.Height - 1
	}
	if from < m.height {
		if err := m.g.mp.RollbackTo(from); err != nil {
			return &nodeFailure{"go", err}
		}
	}
	for _, l := range up {
		if err := m.g.Import(l.raw, l.Momentum.TimestampUnix); err != nil {
			return fmt.Errorf("the maker refuses momentum %d of a branch it has had: %w", l.Momentum.Height, err)
		}
	}
	m.see()
	// What was received on the other branch may not be received here.
	for addr, a := range m.accts {
		m.view(addr, func(c *rctx) {
			var err error
			a.recv, _, err = c.ms.GetAccountMailbox(addr).GetPendingHashes(0, 50)
			must(err)
		})
	}
	return nil
}

// grow lets the maker make n momentums. Some blocks acknowledge an older momentum, so that they can also
// get into another branch.
func (b *branches) grow(n int) error {
	for ; n > 0; n-- {
		if err := b.maker.randomStep(b.ops); err != nil {
			return err
		}
	}
	return nil
}

// olderMomentum is the momentum that a new block of kp acknowledges.
func (b *branches) olderMomentum(kp *wallet.KeyPair) types.HashHeight {
	m := b.maker
	if b.rng.Intn(2) == 0 {
		return m.last.Identifier()
	}
	as, rel := m.g.ap.GetFrontierAccountStore(kp.Address)
	defer rel()
	last, err := as.Frontier()
	must(err)
	least := uint64(1)
	if last != nil {
		least = max(least, last.MomentumAcknowledged.Height)
	}
	back := uint64(b.rng.Intn(35))
	if back >= m.height || m.height-back < least {
		return m.last.Identifier()
	}
	ms, relms := m.g.mp.GetFrontierMomentumStore()
	defer relms()
	old, err := ms.ByHeight(m.height - back)
	must(err)
	return old.Identifier()
}

// repeatBlocks gives the maker some user blocks of another branch again.
func (b *branches) repeatBlocks(from []*link) {
	for _, l := range from {
		for _, block := range l.AccountBlocks {
			if isUser(block) && b.rng.Intn(5) > 0 {
				_ = b.maker.g.Submit(block, fromRPC) // it may be one that is only valid in the other branch
			}
		}
	}
}

// fork makes a branch that leaves the chain of the compared nodes depth momentums below its end and
// becomes n momentums longer than it, or shorter if n is negative. If -live has a spork that is not active
// there yet, the branch may activate it.
func (b *branches) fork(depth, n int) error {
	m := b.maker
	// The first branch activates it, and later ones that begin below its height may.
	activate := m.liveSpork != 0 && (b.underLive == 0 || b.rng.Intn(3) == 0)
	if activate {
		depth = min(depth, int(protocol.MaxSideChainRollback))
	}
	depth = min(depth, int(b.height)-1)
	ours := b.path(b.last.Hash, func(id types.HashHeight) bool { return id.Height <= b.height-uint64(depth) })
	if err := b.goTo(ours[0].Momentum.PreviousHash); err != nil {
		return err
	}
	if activate && !m.active(m.liveSpork) {
		id, _ := sporkDef(m.params, m.liveSpork)
		m.call(m.k.Spork, "spork", "ActivateSpork", znn, zero, id)
		n = max(n, int(m.p_().SporkEnforcementDelay)+3-depth)
	}
	for i := 0; i < depth+n; i++ {
		b.repeatBlocks(ours[min(i, len(ours)):min(i+1, len(ours))])
		if err := b.grow(1); err != nil {
			return err
		}
	}
	return nil
}

// round makes a branch or a longer chain and offers it.
func (b *branches) round() error {
	r := b.rng
	var err error
	switch x := r.Intn(100); {
	case x < 50:
		depth := 1 + r.Intn(5)
		switch r.Intn(5) {
		case 0:
			depth = 1 + r.Intn(30)
		case 1:
			depth = 29 + r.Intn(4)
		}
		err = b.fork(depth, []int{-1, 0, 1, 1, 1, 2, 3 + r.Intn(5)}[r.Intn(7)])
	case x < 75:
		// Back to the end of an earlier branch, and on from there.
		tip := b.tips[len(b.tips)-1-r.Intn(min(len(b.tips), 4))]
		if err = b.goTo(tip); err == nil {
			err = b.grow(min(40, max(0, int(b.height)-int(b.maker.height)+r.Intn(4))))
		}
	default:
		if err = b.goTo(b.last.Hash); err == nil {
			err = b.grow(1 + r.Intn(20))
		}
	}
	if err != nil {
		return err
	}
	b.tips = append(b.tips, b.maker.last.Hash)
	return b.approach()
}

// approach offers the chain of the maker until the compared nodes have it or have refused all of it. A
// branch that leaves their chain has to come in one batch, longer than what it replaces.
func (b *branches) approach() error {
	tip := b.maker.last.Hash
	for tries := 0; b.last.Hash != tip; tries++ {
		up := b.path(tip, canonical(b.g))
		if err := b.gossip(up); err != nil {
			return err
		}
		if len(up) == 0 {
			return nil // the end of the branch is below theirs
		}
		beside := b.height + 1 - up[0].Momentum.Height // of their momentums the branch would replace so many
		wants := 40
		if beside > 0 {
			wants = 4
		}
		if beside >= uint64(len(up)) || beside > protocol.MaxSideChainRollback {
			wants = 1
		}
		if tries >= wants {
			return b.offer("whole", raws(up), 0)
		}
		if err := b.offerSome(up, int(beside)); err != nil {
			return err
		}
	}
	return nil
}

func raws(links []*link) [][]byte {
	out := make([][]byte, len(links))
	for i, l := range links {
		out[i] = l.raw
	}
	return out
}

// offerSome offers a batch that up makes possible: a part of it, one with too much or too little in it, or
// one with a bad momentum. The first of up follows a momentum that the compared nodes have, and beside of
// their momentums would have to go for it.
func (b *branches) offerSome(up []*link, beside int) error {
	r := b.rng
	size := 1 + r.Intn(len(up))
	switch x := r.Intn(4); {
	case beside > 0 && x > 0:
		size = len(up)
	case x < 2:
		size = min(size, 1<<r.Intn(8))
	}
	part := up[:size]
	// known are up to n of their momentums that end with the one named last.
	known := func(last types.Hash, n int) []*link {
		return b.path(last, func(id types.HashHeight) bool { n--; return n < 0 || id.Height == 1 })
	}
	switch x := r.Intn(100); {
	case x < 20:
		return b.offer("some", raws(part), 0)
	case x < 35:
		return b.offer("known and new", raws(append(known(up[0].Momentum.PreviousHash, 1+r.Intn(8)), part...)), 0)
	case x < 40 && len(up) > 1:
		return b.offer("without its beginning", raws(up[1+r.Intn(len(up)-1):]), 0)
	case x < 45 && size > 2:
		i := 1 + r.Intn(size-2)
		return b.offer("with a hole", raws(append(slices.Clone(part[:i]), part[i+1:]...)), 0)
	case x < 50 && b.height > 1:
		return b.offer("only known", raws(known(b.last.Hash, 1+r.Intn(8))), 0)
	case x < 57:
		return b.offer("too early", raws(part), uint64(1+r.Intn(30)))
	case x < 65 && len(b.bad) > 0:
		// Also with something in front of it, or without its end.
		batch := b.bad[r.Intn(len(b.bad))]
		if first, err := nom.DecodeDetailedMomentumRLP(batch[0]); err == nil && r.Intn(2) == 0 {
			batch = append(raws(known(first.Momentum.PreviousHash, 1+r.Intn(4))), batch...)
		}
		if r.Intn(3) == 0 {
			batch = batch[:1+r.Intn(len(batch))]
		}
		return b.offer("bad again", batch, 0)
	}
	// The first, a middle or the last one is bad, or one of the first two above their frontier.
	at := []int{0, size / 2, size - 1, r.Intn(size), min(beside, size-1), min(beside+1, size-1)}[r.Intn(6)]
	batch, kind := b.spoil(part, at)
	if batch == nil {
		return b.offer("some", raws(part), 0)
	}
	return b.offer("with "+kind, batch, 0)
}

// spoil returns the momentums with a forged one at place at, and what was done to it. Those behind it are
// sealed again, so that the batch is still a chain. It returns nil if a forgery does not apply.
func (b *branches) spoil(links []*link, at int) ([][]byte, string) {
	m := b.maker
	for try := 0; try < 20; try++ {
		kind := forgeries[b.rng.Intn(len(forgeries))]
		if kind.genuine() {
			continue
		}
		forged := m.forge(kind, links[at].raw, links[at].Momentum.TimestampUnix)
		if forged == nil {
			continue
		}
		batch := raws(links)
		batch[at] = forged
		dm, err := nom.DecodeDetailedMomentumRLP(forged)
		if err != nil {
			continue
		}
		for i := at + 1; i < len(links) && dm.Momentum.Hash != links[i].Momentum.PreviousHash; i++ {
			previous := dm.Momentum.Hash
			dm, err = nom.DecodeDetailedMomentumRLP(links[i].raw)
			must(err)
			dm.Momentum.PreviousHash = previous
			m.seal(dm.Momentum, m.producerKey(dm.Momentum))
			batch[i], err = dm.EncodeRLP()
			must(err)
		}
		return batch, kind.name
	}
	return nil, ""
}

// offer gives both nodes a batch and compares everything. Their clock is at the last momentum of it, or
// early seconds before.
func (b *branches) offer(kind string, batch [][]byte, early uint64) error {
	if err := b.settleRivals(); err != nil {
		return err
	}
	b.watch.progress()
	var last *nom.DetailedMomentum
	var hashes []types.HashHeight
	now := uint64(0)
	for _, raw := range batch {
		var err error
		last, err = nom.DecodeDetailedMomentumRLP(raw)
		must(err)
		hashes = append(hashes, last.Momentum.Identifier())
		now = max(now, last.Momentum.TimestampUnix) // a forged one may have none
	}
	now -= early
	was := b.last.Identifier()
	isOn := canonical(b.g)
	goSays, goHead, goErr := b.g.ImportBatch(batch, now)
	rustSays, rustHead, rustErr := b.rust().(syncNode).ImportBatch(batch, now)
	what := fmt.Sprintf("a batch of %d to momentum %d (%s) after momentum %d", len(batch), last.Momentum.Height, kind, was.Height)
	describe := func() {
		b.st.Extra = map[string]string{"now": fmt.Sprint(now)}
		for i, raw := range batch {
			b.st.Extra[fmt.Sprintf("batch %03d", i)] = hex.EncodeToString(raw)
		}
	}
	if failure := failureOf(goErr, rustErr); failure != nil {
		describe()
		return fmt.Errorf("%w, on %s", failure, what)
	}
	b.see()
	b.st.Batches[fmt.Sprintf("%s|%s|%s|%s", kind, goSays.Kind, reason(goSays.Text), reason(rustSays.Text))]++
	if b.verb {
		fmt.Printf("  %s: go says %s, rust says %s; now %d %s\n", what, goSays, rustSays, goHead.Height, goHead.Hash)
	}
	if goSays.compared() != rustSays.compared() || goHead != rustHead {
		describe()
		return &Divergence{fmt.Sprintf("%s: go says %s and is at %d %s, rust says %s and is at %d %s", what, goSays, goHead.Height, goHead.Hash, rustSays, rustHead.Height, rustHead.Hash)}
	}
	if gone := b.path(was.Hash, isOn); len(gone) > 0 {
		b.st.Reorgs++
		b.st.Deepest = max(b.st.Deepest, len(gone))
	}
	if goSays.Kind == batchRejected {
		b.bad = append(b.bad, batch)
		b.bad = b.bad[max(0, len(b.bad)-6):]
	}
	// A forged momentum can be valid. Then the maker has to know it, too.
	for i, raw := range batch {
		if b.links[hashes[i].Hash] == nil && isOn(hashes[i]) {
			dm, err := nom.DecodeDetailedMomentumRLP(raw)
			must(err)
			b.links[hashes[i].Hash] = &link{dm, raw}
		}
	}
	if b.liveSpork != 0 && b.active(b.liveSpork) {
		b.underLive++
	}
	if err := b.compare(); err != nil {
		describe()
		return fmt.Errorf("%w, after %s: %s", err, what, goSays.Kind)
	}
	return nil
}

// compare compares the pools and the complete state.
func (b *branches) compare() error {
	if err := b.comparePools(); err != nil {
		return err
	}
	return b.dumpCompare()
}

// gossipers is the number of users that the maker sends nothing from, so that their blocks stay valid while
// they wait.
const gossipers = 2

// gossip gives both nodes some user blocks: blocks of the momentums that are offered next, up, or of any
// branch, and new ones. Of these the maker gets none, the first ones or all, so that its momentums take only
// a part.
func (b *branches) gossip(up []*link) error {
	r := b.rng
	var made []*nom.AccountBlock
	switch x := r.Intn(4); {
	case x < 2:
		for _, l := range up[:min(len(up), 1+r.Intn(4))] {
			for _, block := range l.AccountBlocks {
				if isUser(block) && r.Intn(10) > 0 {
					made = append(made, block)
				}
			}
		}
	case x == 2 && len(b.blocks) > 0:
		at := r.Intn(len(b.blocks))
		made = b.blocks[at:min(len(b.blocks), at+1+r.Intn(12))]
	}
	for _, block := range made {
		b.st.SendRej["from a branch|"+trimErr(errText(b.admit(block, "from a branch", true)))]++
		if b.World.fail != nil {
			return b.World.fail
		}
	}
	senders, most := r.Intn(3), 6
	if l := b.prof.Limits; l != nil {
		senders, most = r.Intn(2*l.accounts), l.account+2
	}
	users := b.k.Users
	for ; senders > 0; senders-- {
		from := b.k.funded()[r.Intn(len(b.k.funded()))]
		if r.Intn(2) == 0 {
			from = users[len(users)-1-r.Intn(gossipers)]
		}
		n := 1 + r.Intn(most)
		confirm := []int{0, r.Intn(n + 1), n}[r.Intn(3)]
		for i := 0; i < n; i++ {
			if !b.raw(from, users[r.Intn(len(users))].Address, znn, u256(uint64(r.Intn(1000))), nil, "transfer") {
				break
			}
			if i < confirm {
				_ = b.maker.g.Submit(b.sendOf[b.lastSent], fromRPC) // it may be behind or on another branch
			}
			if b.prof.Limits != nil { // another account may have been thrown out
				if err := b.comparePools(); err != nil {
					return err
				}
			}
		}
	}
	return b.World.fail
}

// limitsMode fills the pools with the blocks of an account, lets a momentum take the first two, and leaves
// the rest waiting for as long as a block may. In the meantime a block of two other accounts is replaced.
// All blocks pay the present price; they wait because the maker does not get them.
func (b *branches) limitsMode() error {
	s, m, l := &scen{World: b.World}, b.maker, b.prof.limits()
	others := s.k.Users[len(s.k.Users)-3:]
	first, second, from, to := others[0], others[1], others[2], s.k.Users[0].Address
	// The fused plasma of an account pays for exactly 500 transfers. With some work in each of them it also
	// pays for the one that is too many, so that the pool has to refuse it.
	transfer := func(from *wallet.KeyPair, i int) bool {
		s.pay = mixed(pow.AccountBlockBasePlasma/uint64(realLimits.account)+1, 0)
		taken := s.raw(from, to, znn, u256(uint64(i)), nil, "transfer")
		s.fail = s.World.fail // the nodes may differ on a block that both have to refuse, too
		return taken
	}
	send := func(from *wallet.KeyPair, n int) []*nom.AccountBlock {
		var blocks []*nom.AccountBlock
		for i := 0; i < n && s.fail == nil; i++ {
			if transfer(from, i) {
				blocks = append(blocks, s.sendOf[s.lastSent])
			} else if s.fail == nil {
				s.fail = fmt.Errorf("after momentum %d block %d of %d: %q", s.height, i+1, n, s.lastErr)
			}
		}
		return blocks
	}
	oneTooMany := func() {
		if s.fail != nil {
			return
		}
		if transfer(from, l.account); s.fail != nil {
			return
		}
		full := func(err error) bool {
			return err != nil && strings.Contains(err.Error(), chain.ErrUncommittedPoolFull.Error())
		}
		for i, said := range s.said {
			text := fmt.Sprintf("one block too many for the pool, as from %s, after momentum %d: %s says %v, %s says %v", []source{fromRPC, fromPeer}[i], s.height, s.prod.Name(), said[0], s.imp.Name(), said[1])
			if a, b := full(said[0]), full(said[1]); a != b {
				s.fail = &Divergence{text}
				return
			} else if !a {
				s.fail = errors.New(text)
				return
			}
		}
	}
	momentums := func(n int) {
		for ; n > 0 && s.fail == nil; n -= 128 {
			if s.fail = m.steps(min(n, 128), 1); s.fail == nil {
				s.fail = b.offer("whole", raws(b.path(m.last.Hash, canonical(b.g))), 0)
			}
		}
	}
	momentums(5)
	blocks := send(from, l.account)
	oneTooMany()
	s.mustHave(from, 1, l.account) // the first block of an account is in the genesis
	momentums(3)
	s.mustHave(from, 1, l.account)
	for _, block := range blocks[:min(2, len(blocks))] {
		must(m.g.Submit(block, fromRPC))
	}
	momentums(1)
	s.mustHave(from, 3, l.account-2)
	send(from, 2)
	oneTooMany()
	// The time of the rest begins with the momentum that took the others. That of another account begins
	// again when its first waiting block is replaced, and not when it is the second one.
	send(first, 1)
	send(second, 2)
	later := l.ttl / 2
	momentums(later)
	s.takeItsPlace(first)
	s.takeItsPlace(second)
	momentums(l.ttl - later - 1)
	s.mustHave(from, 3, l.account)
	s.mustHave(second, 1, 2)
	momentums(1)
	s.mustHave(first, 1, 1)
	if !s.active('D') {
		s.mustHave(from, 3, l.account)
		s.mustHave(second, 1, 2)
		oneTooMany()
		return s.fail
	}
	s.mustHave(from, 3, 0)
	s.mustHave(second, 1, 0)
	send(from, 1)
	momentums(later - 1)
	s.mustHave(first, 1, 1)
	momentums(1)
	s.mustHave(first, 1, 0)
	return s.fail
}

// syncMode makes a chain of n momentums, offers it, and then makes rounds branches.
func (b *branches) syncMode(n, rounds int) error {
	if err := b.maker.random(n, b.ops, 0, 0); err != nil {
		return err
	}
	b.tips = append(b.tips, b.maker.last.Hash)
	for {
		if err := b.approach(); err != nil {
			return err
		}
		if rounds--; rounds < 0 {
			return b.distant()
		}
		if err := b.round(); err != nil {
			return fmt.Errorf("%w, with %d rounds to go", err, rounds)
		}
	}
}

// distant offers momentums with a timestamp that no clock will ever show, on the frontier and beside it.
// Whoever sends one chooses its timestamp. Only the pillar that is elected for this slot is excused, and
// both nodes have to know which one that is.
func (b *branches) distant() error {
	head := b.last
	parents := []types.HashHeight{head.Identifier()}
	if head.Height > 1 {
		parents = append(parents, head.Previous())
	}
	for _, parent := range parents {
		for _, time := range []uint64{math.MaxInt64, math.MaxInt64 + 10, math.MaxUint64 - 1} {
			slot := time - (time-uint64(genesisTs))%10
			for _, by := range b.k.producers() {
				m := &nom.Momentum{
					Version: head.Version, ChainIdentifier: head.ChainIdentifier, PreviousHash: parent.Hash, Height: parent.Height + 1,
					TimestampUnix: slot, PublicKey: by.Public[:],
				}
				b.seal(m, by)
				next := *m
				next.PreviousHash, next.Height, next.TimestampUnix = m.Hash, m.Height+1, slot+1
				b.seal(&next, by)
				var batch [][]byte
				for _, m := range []*nom.Momentum{m, &next} {
					raw, err := (&nom.DetailedMomentum{Momentum: m}).EncodeRLP()
					must(err)
					batch = append(batch, raw)
				}
				if err := b.offer("distant", batch, next.TimestampUnix-head.TimestampUnix); err != nil {
					return err
				}
			}
		}
	}
	return nil
}

func (s *Stats) batches() int {
	n := 0
	for _, k := range s.Batches {
		n += k
	}
	return n
}
