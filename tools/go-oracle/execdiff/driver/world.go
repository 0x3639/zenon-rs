package main

import (
	"bufio"
	"bytes"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"math/rand"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/zenon-network/go-zenon-v1/internal/chain"
	"github.com/zenon-network/go-zenon-v1/internal/codec/abi"
	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/consensus/engine"
	"github.com/zenon-network/go-zenon-v1/internal/genesis"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/pow"
	"github.com/zenon-network/go-zenon-v1/internal/storage"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/accelerator"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/bridge"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/htlc"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/liquidity"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/pillar"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/plasma"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/ptlc"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/sentinel"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/spork"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/stake"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/swap"
	"github.com/zenon-network/go-zenon-v1/internal/vm/contracts/token"
	"github.com/zenon-network/go-zenon-v1/internal/vm/vmerr"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

func sortStrings(a []string) { sort.Strings(a) }

func sortAddrs(a []types.Address) {
	sort.Slice(a, func(i, j int) bool { return string(a[i][:]) < string(a[j][:]) })
}

type contractDef struct {
	name string
	addr types.Address
	abi  func() abi.ABI
}

var contracts = []contractDef{
	{"plasma", types.PlasmaContract, plasma.ABI}, {"pillar", types.PillarContract, pillar.ABI},
	{"token", types.TokenContract, token.ABI}, {"sentinel", types.SentinelContract, sentinel.ABI},
	{"swap", types.SwapContract, swap.ABI}, {"stake", types.StakeContract, stake.ABI},
	{"spork", types.SporkContract, spork.ABI}, {"liquidity", types.LiquidityContract, liquidity.ABI},
	{"accelerator", types.AcceleratorContract, accelerator.ABI}, {"htlc", types.HtlcContract, htlc.ABI},
	{"ptlc", types.PtlcContract, ptlc.ABI}, {"bridge", types.BridgeContract, bridge.ABI},
}

func contractOf(a types.Address) *contractDef {
	for i := range contracts {
		if contracts[i].addr == a {
			return &contracts[i]
		}
	}
	return nil
}

var selCache = map[string]string{}

func methodName(a types.Address, data []byte) string {
	c := contractOf(a)
	if c == nil {
		return "?"
	}
	if len(data) == 0 {
		return c.name + ".(empty)"
	}
	if len(data) < 4 {
		return c.name + ".(short)"
	}
	key := string(a[:]) + string(data[:4])
	if v, ok := selCache[key]; ok {
		return v
	}
	v := c.name + ".(unknown)"
	for n, m := range c.abi().Methods {
		id := m.Id()
		if string(id[:]) == string(data[:4]) {
			v = c.name + "." + n
		}
	}
	selCache[key] = v
	return v
}

type acct struct {
	kp   *wallet.KeyPair
	recv []types.Hash
}

type Stats struct {
	Seed       int64          `json:"seed"`
	Mode       string         `json:"mode"`
	Profile    string         `json:"profile"`
	Producer   string         `json:"producer"`
	Sporks     string         `json:"sporks"`
	Momentums  int            `json:"momentums"`
	Receives   int            `json:"receives"`
	Accepted   int            `json:"accepted"`
	Reverted   int            `json:"reverted"`
	Descend    int            `json:"descendants"`
	UserBlocks int            `json:"user_blocks"`
	Cov        map[string]int `json:"cov"`     // sporks|contract.method|ok/revert -> n
	Reasons    map[string]int `json:"reasons"` // contract.method|reason -> n
	SendRej    map[string]int `json:"send_rejects"`
	Dumps      int            `json:"dumps"`
	Rollbacks  int            `json:"rollbacks,omitempty"`
	StateKeys  int            `json:"state_keys"`
	Verdicts   int            `json:"gossip_verdicts"`
	PeerOffers int            `json:"peer_verdicts"` // of these blocks were refused from RPC and offered as from a peer
	PeerOnly   int            `json:"peer_only"`     // blocks that both nodes took only then
	Diverged   string         `json:"diverged,omitempty"`
	Expected   int            `json:"expected,omitempty"`
	Unexpected []string       `json:"unexpected,omitempty"`
	Epochs     uint64         `json:"epochs"`

	PoW            map[string]int `json:"pow,omitempty"` // admitted user blocks with a difficulty, by kind
	WorkPriceMoves int            `json:"work_price_moves,omitempty"`
	WorkPriceMax   uint64         `json:"work_price_max,omitempty"`

	Forgeries  int            `json:"forgeries,omitempty"`   // forged momentums that both nodes judged
	NotOffered int            `json:"not_offered,omitempty"` // forged momentums that Go accepts and Rust did not get
	EndedEarly string         `json:"ended_early,omitempty"` // the forgery that both nodes accepted
	Forged     map[string]int `json:"forged,omitempty"`      // forgery|verdict of Go|verdict of Rust -> n

	Foreign map[string]int `json:"foreign,omitempty"` // forgery -> momentums of the chain that have it

	Batches map[string]int `json:"batches,omitempty"` // kind|verdict|text of Go|text of Rust -> n
	Reorgs  int            `json:"reorgs,omitempty"`  // batches that replaced momentums
	Deepest int            `json:"deepest,omitempty"` // the most that one has replaced

	Rivals map[string]int `json:"rivals,omitempty"` // competing user blocks: kind|verdict of both nodes -> n
	Apart  map[string]int `json:"apart,omitempty"`  // what became of those left to a momentum -> n

	Extra map[string]string `json:"extra,omitempty"`
}

// foreign is the number of changes that the Go producer made to its own momentums.
func (s *Stats) foreign() int {
	n := 0
	for _, k := range s.Foreign {
		n += k
	}
	return n
}

type World struct {
	watch     *watchdog
	k         *Keys
	prof      *Profile
	later     []later
	liveSpork byte // the spork of -live, or 0
	underLive int  // momentums made while it was active
	params    *common.ProtocolParams
	g         *GoNode
	prod      Backend
	imp       Backend
	rng       *rand.Rand
	accts     map[types.Address]*acct
	now       uint64
	height    uint64
	last      *nom.Momentum
	before    *nom.Momentum // the one before last, nil at the genesis
	dir       string
	arch      *bufio.Writer
	archF     *os.File
	st        Stats
	verb      bool
	gossip    bool
	focus     string
	powShare  int     // percent of the random user blocks that pay with PoW
	pay       payment // for the next block; nil means the default
	late      bool    // the last block pays only the price before a rise
	wantLate  bool    // a run with -gossip has to compare such a block
	unchecked bool    // the next block skips the PoW limit of the pool (Go producer only)
	strict    bool
	raws      int
	htlcs     []*htlcRec
	ptlcs     []*ptlcRec
	wraps     []types.Hash
	unwraps   []unwrapRec
	fail      error
	lastSent  types.Hash
	vec       *vectorWriter
	sendOf    map[types.Hash]*nom.AccountBlock
	results   map[types.Hash]callResult
	said      [][2]error // of both nodes on the last user block, as from RPC and perhaps as from a peer
	lastErr   string
	dls       []deadline
	confAt    map[types.Hash]conf
	deadlines bool
	isProd    map[types.Address]bool
	forger    *forger
	rivals    *rivals
	branches  *branches // for the maker of -mode sync
}

// Divergence is returned when the two nodes disagree.
type Divergence struct{ msg string }

func (d *Divergence) Error() string { return d.msg }

func (w *World) initChain(cfg *genesis.GenesisConfig) error {
	w.accts = map[types.Address]*acct{}
	w.sendOf = map[types.Hash]*nom.AccountBlock{}
	w.results = map[types.Hash]callResult{}
	w.confAt = map[types.Hash]conf{}
	w.isProd = map[types.Address]bool{}
	for _, x := range w.k.producers() {
		w.isProd[x.Address] = true
	}
	for _, kp := range append(w.k.funded(), w.k.producers()...) {
		w.accts[kp.Address] = &acct{kp: kp}
	}
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	m, err := ms.Frontier()
	if err != nil {
		return err
	}
	w.last = m
	w.height = 1
	w.now = m.TimestampUnix
	return nil
}

// ---------------------------------------------------------------- read-only contract view on the Go node

type rctx struct {
	as *chain.AccountStore
	ms *chain.MomentumStore
	w  *World
}

func (c *rctx) GetAccountStore() *chain.AccountStore          { return c.as }
func (c *rctx) GetMomentumStore() *chain.MomentumStore        { return c.ms }
func (c *rctx) FrontierMomentum() *nom.Momentum               { return c.w.last }
func (c *rctx) GetBlock() *nom.AccountBlock                   { return nil }
func (c *rctx) Params() *common.ProtocolParams                { return c.w.params }
func (c *rctx) EpochStatsProvider() engine.EpochStatsProvider { return nil }
func (c *rctx) IsSporkActive(id types.Hash) bool              { return c.ms.IsSporkActive(id) }
func (c *rctx) SporkMask() uint8                              { return c.ms.SporkMask() }
func (c *rctx) GetStorage(key []byte) ([]byte, error) {
	v, ok, err := c.as.GetStorage(key)
	if err != nil || !ok {
		return nil, err
	}
	return v, nil
}
func (c *rctx) SetStorage(key, val []byte) error { panic("read only") }
func (c *rctx) DeleteStorage(key []byte) error   { panic("read only") }
func (c *rctx) NewStorageIter(prefix []byte) (storage.KVIterator, error) {
	return c.as.NewStorageIter(prefix)
}
func (c *rctx) Balance(z types.ZenonTokenStandard) (common.Uint256, error)    { return c.as.GetBalance(z) }
func (c *rctx) AddBalance(z types.ZenonTokenStandard, d common.Uint256) error { panic("ro") }
func (c *rctx) SubBalance(z types.ZenonTokenStandard, d common.Uint256) error { panic("ro") }
func (c *rctx) EmitContractSend(to types.Address, z types.ZenonTokenStandard, a common.Uint256, d []byte) *nom.AccountBlock {
	panic("ro")
}

// view runs fn with a read-only context on contract addr at the committed frontier.
func (w *World) view(addr types.Address, fn func(c *rctx)) {
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	fn(&rctx{as: ms.GetAccountStore(addr), ms: ms, w: w})
}

func (w *World) active(l byte) bool {
	id, _ := sporkDef(w.params, l)
	ms, rel := w.g.mp.GetFrontierMomentumStore()
	defer rel()
	fr := w.last
	if fr.Height <= 1 {
		return false
	}
	return ms.IsSporkActive(id)
}

func (w *World) sporkLabel() string {
	s := ""
	for i := range sporkLetters {
		if w.active(sporkLetters[i]) {
			s += string(sporkLetters[i])
		}
	}
	if s == "" {
		return "none"
	}
	return s
}

func (w *World) balance(a types.Address, z types.ZenonTokenStandard) common.Uint256 {
	var v common.Uint256
	w.view(a, func(c *rctx) { v, _ = c.Balance(z) })
	return v
}

// ---------------------------------------------------------------- sending

// sign completes b as the block after last.
func (w *World) sign(kp *wallet.KeyPair, last types.HashHeight, b *nom.AccountBlock) {
	b.Version = w.prof.Cfg.AccountBlockVersion
	b.ChainIdentifier = w.prof.Chain
	b.PreviousHash = last.Hash
	b.Height = last.Height + 1
	if b.MomentumAcknowledged == types.ZeroHashHeight {
		b.MomentumAcknowledged = w.last.Identifier()
		if w.branches != nil {
			b.MomentumAcknowledged = w.branches.olderMomentum(kp)
		}
	}
	b.Address = kp.Address
	b.PublicKey = append([]byte(nil), kp.Public...)
	w.late = false
	if b.FusedPlasma == 0 && b.Difficulty == 0 {
		mask := uint8(0)
		ms, rel := w.g.mp.GetFrontierMomentumStore()
		mask = ms.SporkMask()
		rel()
		base, err := pow.GetBasePlasmaForAccountBlock(b, mask)
		if err != nil {
			base = 21000 + 68*uint64(len(b.Data))
		}
		pF, pW := pow.ActivePrices(w.last.Version, w.last.NextFusionPrice, w.last.NextWorkPrice)
		f := fees{base: base, pF: pF, pW: pW, oldF: pF, oldW: pW, dp: w.active('D')}
		if m := w.before; m != nil {
			f.oldF, f.oldW = pow.ActivePrices(m.Version, m.NextFusionPrice, m.NextWorkPrice)
		}
		w.payFor(b, f)
		w.late = f.late(b)
	}
	b.Hash = b.ComputeHash()
	sg, err := kp.Sign(b.Hash[:])
	must(err)
	b.Signature = sg[:]
}

// submit signs and submits a block; a refusal is recorded and is not an error of the harness.
func (w *World) submit(from types.Address, b *nom.AccountBlock, label string) bool {
	if w.fail != nil {
		return false // the run is over
	}
	a := w.accts[from]
	if a == nil {
		panic("unknown sender " + from.String())
	}
	if w.rivals.isApart(from) {
		return false // the nodes do not have the same last block of it
	}
	gossip := w.gossip && !w.isProd[from] // the producing worker sends its own blocks from producer accounts
	// It is not always the last one that was sent: the pool may have dropped that, for example at a spork.
	last, err := w.lastBlocks(gossip, from)
	if err != nil {
		w.fail = err
		return false
	}
	w.sign(a.kp, last[0].HashHeight, b)
	if gossip {
		w.rivals.keep(b)
	}
	err = w.admit(b, label, gossip)
	w.unchecked = false
	if w.fail == nil && err != nil && strings.Contains(err.Error(), vmerr.ErrABPreviousMissing.Error()) {
		// All later blocks of the account would be refused, too.
		w.fail = fmt.Errorf("block %d of %s does not follow the last one that %s has: %w", b.Height, from, w.prod.Name(), err)
	}
	if w.fail != nil {
		raw, _ := b.EncodeRLP()
		w.st.Extra = map[string]string{"block": hex.EncodeToString(raw)}
		return false
	}
	w.lastErr = ""
	if err != nil {
		w.lastErr = err.Error()
		if w.vec != nil {
			must(w.vec.refusedBlock(w, b))
		}
		w.st.SendRej[label+"|"+trimErr(err.Error())]++
		if w.verb {
			fmt.Printf("  h%d send %s refused: %v\n", w.height, label, err)
		}
		return false
	}
	w.lastSent = b.Hash
	w.sendOf[b.Hash] = b
	if w.branches != nil {
		w.branches.madeBlock(b)
	}
	w.st.UserBlocks++
	w.notePoW(b)
	w.maybeCompete(a.kp)
	return true
}

// admit offers a signed block as from RPC and, if that is refused, as from a peer. With gossip both nodes
// get it.
func (w *World) admit(b *nom.AccountBlock, label string, gossip bool) error {
	w.said = nil
	err := w.offer(b, label, gossip, fromRPC)
	if gossip && err != nil && w.fail == nil {
		// A pool takes a block once, so the rule for peers can only be compared on what the other refuses.
		w.st.PeerOffers++
		w.wantLate = w.wantLate || w.late && strings.Contains(err.Error(), pow.ErrBlockPriceTooSmall.Error())
		if err = w.offer(b, label, gossip, fromPeer); err == nil && w.fail == nil {
			w.st.PeerOnly++
		}
	}
	return err
}

// offer gives a signed block to the producer and returns its verdict. With compare the other node gets
// it too and has to agree.
func (w *World) offer(b *nom.AccountBlock, label string, compare bool, from source) error {
	var err, other error
	if w.unchecked {
		err = w.g.SubmitUnchecked(b)
	} else {
		err = w.prod.Submit(b, from)
	}
	if compare && failureOf(err) == nil {
		other = w.imp.Submit(b, from)
	}
	w.said = append(w.said, [2]error{err, other})
	if failure := failureOf(err, other); failure != nil {
		w.fail = fmt.Errorf("%w, on user block %s (%s) after momentum %d", failure, b.Hash, label, w.height)
	} else if compare {
		w.st.Verdicts++
		if (err == nil) != (other == nil) {
			w.fail = &Divergence{fmt.Sprintf("send admission from %s differs at height %d for %s: %s says %v, %s says %v", from, w.height, label, w.prod.Name(), err, w.imp.Name(), other)}
		}
	}
	return err
}

// lastBlocks returns the last block that the producer has of each account, waiting ones included. With
// compare the pool of the other node has to have the same, and as many blocks of the account: one that
// keeps a block which is in a momentum has the same last one.
func (w *World) lastBlocks(compare bool, addrs ...types.Address) ([]lastBlock, error) {
	last, err := w.prod.LastBlocks(addrs)
	if err != nil || !compare {
		return last, err
	}
	other, err := w.imp.LastBlocks(addrs)
	if err != nil {
		return nil, err
	}
	for i, addr := range addrs {
		if a, b := last[i], other[i]; a != b {
			return nil, &Divergence{fmt.Sprintf("last block of %s differs after momentum %d: %s has %s, %s has %s", addr, w.height, w.prod.Name(), a, w.imp.Name(), b)}
		}
	}
	return last, nil
}

// comparePools compares the last block of every account whose blocks both nodes get, with -gossip. An
// account may never send again, so the comparison before a block is not enough.
func (w *World) comparePools() error {
	if !w.gossip {
		return nil
	}
	var addrs []types.Address
	for addr := range w.accts {
		if !w.isProd[addr] && !w.rivals.isApart(addr) {
			addrs = append(addrs, addr)
		}
	}
	if len(w.isProd) == 0 { // neither node makes blocks of the contracts
		for _, c := range contracts {
			addrs = append(addrs, c.addr)
		}
	}
	sortAddrs(addrs)
	_, err := w.lastBlocks(true, addrs...)
	return err
}

func trimErr(s string) string {
	if len(s) > 110 {
		s = s[:110]
	}
	return s
}

// call packs a contract call and submits it, returning the block hash when it was admitted.
func (w *World) call(from *wallet.KeyPair, c string, method string, zts types.ZenonTokenStandard, amount common.Uint256, args ...any) (types.Hash, bool) {
	var cd *contractDef
	for i := range contracts {
		if contracts[i].name == c {
			cd = &contracts[i]
		}
	}
	data, err := cd.abi().PackMethod(method, args...)
	if err != nil {
		panic(fmt.Sprintf("pack %s.%s: %v", c, method, err))
	}
	ok := w.submit(from.Address, &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, ToAddress: cd.addr, TokenStandard: zts, Amount: amount, Data: data}, c+"."+method)
	return w.lastSent, ok
}

func (w *World) raw(from *wallet.KeyPair, to types.Address, zts types.ZenonTokenStandard, amount common.Uint256, data []byte, label string) bool {
	return w.submit(from.Address, &nom.AccountBlock{BlockType: nom.BlockTypeUserSend, ToAddress: to, TokenStandard: zts, Amount: amount, Data: data}, label)
}

// receiveAll makes every controlled account receive up to n pending sends.
func (w *World) receiveAll(n int) {
	addrs := []types.Address{}
	for a := range w.accts {
		addrs = append(addrs, a)
	}
	sortAddrs(addrs)
	for _, ad := range addrs {
		a := w.accts[ad]
		for i := 0; i < n && len(a.recv) > 0; i++ {
			h := a.recv[0]
			a.recv = a.recv[1:]
			if !w.submit(ad, &nom.AccountBlock{BlockType: nom.BlockTypeUserReceive, FromBlockHash: h}, "receive") {
				break
			}
		}
	}
}

// ---------------------------------------------------------------- one momentum in lockstep

func (w *World) step(slots uint64) error {
	if w.fail != nil {
		return w.fail
	}
	if slots == 0 {
		slots = 1
	}
	w.watch.progress()
	// The momentum brings back what the pool of the importer has dropped too early.
	if err := w.comparePools(); err != nil {
		return err
	}
	t := w.now + 10*slots
	label := w.sporkLabel()
	pr, err := w.prod.Produce(t)
	if failure := failureOf(err); failure != nil {
		return fmt.Errorf("%w, while it made momentum %d (t=%d)", failure, w.height+1, t)
	}
	if err != nil {
		return &Divergence{fmt.Sprintf("producer %s failed at height %d t=%d: %v", w.prod.Name(), w.height+1, t, err)}
	}
	raw := pr.Raw
	if w.vec != nil {
		w.vec.record(recMomentum, raw)
	}
	arrived := false
	if w.forger != nil {
		if arrived, err = w.forgeMomentums(raw, t); err != nil {
			return err
		}
	}
	fmt.Fprintf(w.arch, "%d %x\n", t, raw)
	if arrived {
		// Rust has it already.
	} else if err := w.imp.Import(raw, t); err != nil {
		if failure := failureOf(err); failure != nil {
			return fmt.Errorf("%w, on momentum %d (t=%d)", failure, w.height+1, t)
		}
		return &Divergence{fmt.Sprintf("%s refused momentum %d (t=%d) made by %s: %v", w.imp.Name(), w.height+1, t, w.prod.Name(), err)}
	}
	if w.imp.Name() == "go" {
		pr.Reasons = hookTake()
	}
	dm, err := nom.DecodeDetailedMomentumRLP(raw)
	if err != nil {
		return err
	}
	if p := dm.Momentum.NextWorkPrice; p != w.last.NextWorkPrice && w.last.NextWorkPrice != 0 {
		w.st.WorkPriceMoves++
		w.st.WorkPriceMax = max(w.st.WorkPriceMax, p)
	}
	w.now, w.height, w.last, w.before = t, dm.Momentum.Height, dm.Momentum, w.last
	w.st.Momentums++
	if w.branches != nil {
		w.branches.madeMomentum(raw, dm)
	}
	if w.rivals != nil {
		if w.decided(); w.fail != nil {
			return w.fail
		}
	}
	if err := w.comparePools(); err != nil {
		return err
	}
	if w.liveSpork != 0 && strings.IndexByte(label, w.liveSpork) >= 0 {
		w.underLive++
	}
	var noteSend func(b *nom.AccountBlock)
	noteSend = func(b *nom.AccountBlock) {
		if b.IsSendBlock() {
			w.sendOf[b.Hash] = b
			w.confAt[b.Hash] = conf{w.height, w.now}
			if a := w.accts[b.ToAddress]; a != nil {
				a.recv = append(a.recv, b.Hash)
			}
		}
		for _, d := range b.DescendantBlocks {
			noteSend(d)
		}
	}
	var tracked []*nom.AccountBlock
	for _, b := range dm.AccountBlocks {
		if b.BlockType == nom.BlockTypeContractSend {
			continue // already seen as a descendant
		}
		noteSend(b)
		if b.BlockType != nom.BlockTypeContractReceive {
			continue
		}
		s := w.sendOf[b.FromBlockHash]
		mn := "?"
		if s != nil {
			mn = methodName(b.Address, s.Data)
			if types.IsEmbeddedAddress(s.Address) {
				mn += "<-contract"
			}
		}
		res := "ok"
		w.st.Receives++
		w.st.Descend += len(b.DescendantBlocks)
		if len(b.Data) == 8 && b.Data[7] == 2 {
			res = "revert"
			w.st.Reverted++
			r := pr.Reasons[b.FromBlockHash]
			w.results[b.FromBlockHash] = callResult{true, false, r}
			w.st.Reasons[mn+"|"+trimErr(r)]++
			if w.verb {
				fmt.Printf("  h%d %s reverted: %s\n", w.height, mn, r)
			}
		} else {
			w.st.Accepted++
			w.results[b.FromBlockHash] = callResult{done: true, ok: true}
			if s != nil {
				tracked = append(tracked, s)
			}
			if w.verb && !strings.HasSuffix(mn, ".Update") {
				fmt.Printf("  h%d %s ok (%d descendants)\n", w.height, mn, len(b.DescendantBlocks))
			}
		}
		w.st.Cov[label+"|"+mn+"|"+res]++
	}
	for _, s := range tracked {
		w.track(methodName(s.ToAddress, s.Data), s)
	}
	w.st.Epochs = (w.now - uint64(genesisTs)) / w.prof.Cfg.EpochDurationSec
	return w.fail
}

func (w *World) steps(n int, slots uint64) error {
	for i := 0; i < n; i++ {
		if err := w.step(slots); err != nil {
			return err
		}
	}
	return nil
}

// jump advances time by sec seconds with a single momentum, then one more slot.
func (w *World) jump(sec uint64) error { return w.step((sec + 9) / 10) }

// dumpCompare compares the whole committed state: first the two dumps byte for byte, then key by key
// to describe a difference.
func (w *World) dumpCompare() error {
	gp, rp := filepath.Join(w.dir, "state.go"), filepath.Join(w.dir, "state.rust")
	var n [2]int
	for i, d := range []struct {
		node Backend
		path string
	}{{w.g, gp}, {w.rust(), rp}} {
		if err := os.Remove(d.path); err != nil && !errors.Is(err, fs.ErrNotExist) {
			return err
		}
		var err error
		if n[i], err = d.node.Dump(d.path, w.last.Identifier()); err != nil {
			return fmt.Errorf("state dump of %s after momentum %d: %w", d.node.Name(), w.height, err)
		}
	}
	a, err := os.ReadFile(gp)
	if err != nil {
		return err
	}
	b, err := os.ReadFile(rp)
	if err != nil {
		return err
	}
	// A dump that is no list of the whole state says nothing, even if both nodes write the same one.
	goErr, rustErr := checkDump(a, n[0]), checkDump(b, n[1])
	if goErr != nil {
		return fmt.Errorf("state dump of go after momentum %d: %w", w.height, goErr)
	}
	if !bytes.Equal(a, b) || rustErr != nil {
		d := diffDumps(a, b)
		if rustErr != nil {
			d = append([]string{"dump of rust: " + rustErr.Error()}, d...)
		}
		return &Divergence{fmt.Sprintf("state differs at height %d (%d vs %d keys): %s", w.height, n[0], n[1], strings.Join(d, "; "))}
	}
	w.st.Dumps++
	w.st.StateKeys = n[0]
	return nil
}

// rust returns the node that is not w.g.
func (w *World) rust() Backend {
	if w.prod.Name() == "rust" {
		return w.prod
	}
	return w.imp
}

// checkDump verifies that dump has n > 0 lines "hexkey hexvalue" with strictly rising keys.
func checkDump(dump []byte, n int) error {
	last, lines := "", 0
	for line := range bytes.Lines(dump) {
		lines++
		key, value, found := strings.Cut(string(line), " ")
		value, ended := strings.CutSuffix(value, "\n")
		_, keyErr := hex.DecodeString(key)
		_, valueErr := hex.DecodeString(value)
		switch {
		case !found || !ended || key == "" || keyErr != nil || valueErr != nil:
			return fmt.Errorf("line %d is no key and value: %q", lines, trimErr(string(line)))
		case key <= last:
			return fmt.Errorf("line %d: key %s does not follow %s", lines, key, last)
		}
		last = key
	}
	if lines == 0 || lines != n {
		return fmt.Errorf("%d lines, but the node counted %d keys", lines, n)
	}
	return nil
}

func readDump(dump []byte) map[string]string {
	m := map[string]string{}
	for line := range bytes.Lines(dump) {
		k, v, _ := strings.Cut(strings.TrimSuffix(string(line), "\n"), " ")
		m[k] = v
	}
	return m
}

func diffDumps(a, b []byte) []string {
	g, r := readDump(a), readDump(b)
	var out []string
	keys := map[string]struct{}{}
	for k := range g {
		keys[k] = struct{}{}
	}
	for k := range r {
		keys[k] = struct{}{}
	}
	ks := make([]string, 0, len(keys))
	for k := range keys {
		ks = append(ks, k)
	}
	sort.Strings(ks)
	for _, k := range ks {
		gv, a := g[k]
		rv, b := r[k]
		if a && b && gv == rv {
			continue
		}
		if !a {
			gv = "<absent>"
		}
		if !b {
			rv = "<absent>"
		}
		out = append(out, fmt.Sprintf("%s go=%s rust=%s", k, trimErr(gv), trimErr(rv)))
		if len(out) >= 12 {
			out = append(out, "...")
			break
		}
	}
	return out
}

func (w *World) writeStats() {
	b, _ := json.MarshalIndent(w.st, "", " ")
	_ = os.WriteFile(filepath.Join(w.dir, "stats.json"), b, 0o644)
}
