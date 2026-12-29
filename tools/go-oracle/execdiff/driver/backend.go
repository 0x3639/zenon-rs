package main

import (
	"bufio"
	"bytes"
	"cmp"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"sync"
	"syscall"
	"time"

	"github.com/zenon-network/go-zenon-v1/internal/chain"
	"github.com/zenon-network/go-zenon-v1/internal/chain/cache"
	"github.com/zenon-network/go-zenon-v1/internal/common"
	"github.com/zenon-network/go-zenon-v1/internal/consensus/election"
	"github.com/zenon-network/go-zenon-v1/internal/consensus/engine"
	"github.com/zenon-network/go-zenon-v1/internal/consensus/points"
	"github.com/zenon-network/go-zenon-v1/internal/genesis"
	"github.com/zenon-network/go-zenon-v1/internal/nom"
	"github.com/zenon-network/go-zenon-v1/internal/pillar"
	"github.com/zenon-network/go-zenon-v1/internal/pow"
	"github.com/zenon-network/go-zenon-v1/internal/protocol"
	"github.com/zenon-network/go-zenon-v1/internal/protocol/pipeline"
	"github.com/zenon-network/go-zenon-v1/internal/storage"
	"github.com/zenon-network/go-zenon-v1/internal/storage/pebble"
	"github.com/zenon-network/go-zenon-v1/internal/types"
	"github.com/zenon-network/go-zenon-v1/internal/vm/supervisor"
	"github.com/zenon-network/go-zenon-v1/internal/vm/verifier"
	"github.com/zenon-network/go-zenon-v1/internal/vm/vmerr"
	"github.com/zenon-network/go-zenon-v1/internal/wallet"
)

// Produced is one momentum made by a producer plus the reasons its contract receives reverted.
type Produced struct {
	Raw     []byte
	Reasons map[types.Hash]string
}

// A source says where a user block comes from. The pool takes it for the prices of the frontier; from a
// peer, who may not have the frontier yet, also for those of the momentum before it.
type source string

const (
	fromRPC  source = "RPC"
	fromPeer source = "a peer"
)

// lastBlock is the last block of an account and how many of its blocks the pool holds.
type lastBlock struct {
	types.HashHeight
	waiting int
}

func (b lastBlock) String() string {
	return fmt.Sprintf("%d %s (%d waiting)", b.Height, b.Hash, b.waiting)
}

// Backend is one full node (chain, consensus, verifier, VM, pillar worker) driven in lockstep.
type Backend interface {
	Name() string
	Submit(blk *nom.AccountBlock, from source) error
	// LastBlocks returns the last block of each account, blocks that wait in the pool included.
	LastBlocks(addrs []types.Address) ([]lastBlock, error)
	Produce(t uint64) (*Produced, error)
	Import(raw []byte, now uint64) error
	Dump(path string, at types.HashHeight) (int, error)
	Explain(raw []byte) ([]explainRow, error)
	Close() error
}

type explainRow struct {
	Block    string          `json:"block"`
	Addr     string          `json:"addr"`
	Type     uint64          `json:"type"`
	Same     *bool           `json:"same,omitempty"`
	Cause    *string         `json:"cause,omitempty"`
	GenErr   string          `json:"gen_err,omitempty"`
	ApplyErr string          `json:"apply_err,omitempty"`
	PoolErr  string          `json:"pool_err,omitempty"`
	Gen      json.RawMessage `json:"gen,omitempty"`
	Patch    [][]*string     `json:"patch,omitempty"`
}

// ---------------------------------------------------------------- Go node

type GoNode struct {
	params *common.ProtocolParams
	clock  *common.MockClock
	nom    *storage.VersionedStore
	mp     *chain.MomentumPool
	ap     *chain.AccountPool
	sup    *supervisor.Supervisor
	mvm    *supervisor.MomentumVM
	cons   *engine.ConsensusSwitcher
	ps     *points.PointStore
	work   map[types.Address]*pillar.PillarWorker
	pipe   *pipeline.Pipeline
	reorg  *protocol.ReorgManager // for ImportBatch, which makes it
	cancel context.CancelFunc

	data   string // where the state is, or empty if it is in memory
	dbs    []*pebble.DB
	reopen func() (*GoNode, error)
}

// newEngine keeps the state in memory. With real delays chains get long, and the plain memory engine copies its whole key list per commit.
func newEngine(params *common.ProtocolParams) (storage.KVEngine, error) {
	if params.Config().EpochDurationSec != 86400 {
		return storage.NewMemEngine(), nil
	}
	db, err := pebble.OpenMemory(pebble.Config{})
	if err != nil {
		return nil, err
	}
	return pebble.AsKVEngine(db), nil
}

// NewGoNode starts a node whose state is in memory, or on disk in data if that is not empty. A chain that is
// there already goes on.
func NewGoNode(cfg *genesis.GenesisConfig, params *common.ProtocolParams, pool chain.AccountPoolConfig, keys []*wallet.KeyPair, data string) (*GoNode, types.Hash, error) {
	var zero types.Hash
	ctx, cancel := context.WithCancel(context.Background())
	hot := storage.NewHotStateCache(16 << 20)
	opts := storage.DefaultVersionedOptions()
	opts.FullDelete = true
	opts.StoreForwardPatches = true
	opts.HotCache = hot
	opts.KnownNewKey = storage.IsNomKnownNewKey
	fail := func(e error) (*GoNode, types.Hash, error) { cancel(); return nil, zero, &nodeFailure{"go", e} }
	refuse := func(e error) (*GoNode, types.Hash, error) { cancel(); return nil, zero, e }
	var dbs []*pebble.DB
	openEngine := func(name string, inMemory func() (storage.KVEngine, error)) (storage.KVEngine, error) {
		if data == "" {
			return inMemory()
		}
		db, err := pebble.Open(filepath.Join(data, name), pebble.Config{})
		if err != nil {
			return nil, err
		}
		dbs = append(dbs, db)
		return db.AsKVEngine(), nil
	}
	inMemory := func() (storage.KVEngine, error) { return newEngine(params) }
	nomEngine, err := openEngine("nom", inMemory)
	if err != nil {
		return fail(err)
	}
	ns, err := storage.NewVersionedStore(nomEngine, opts)
	if err != nil {
		return fail(err)
	}
	cacheEngine, err := openEngine("cache", func() (storage.KVEngine, error) { return storage.NewMemEngine(), nil })
	if err != nil {
		return fail(err)
	}
	cc, err := cache.NewChainCache(cacheEngine)
	if err != nil {
		return fail(err)
	}
	if err := genesis.CheckGenesis(cfg); err != nil {
		return refuse(err)
	}
	res, err := genesis.BuildGenesis(cfg)
	if err != nil {
		return refuse(err)
	}
	if err := genesis.BindGenesisSporkAddress(ns, genesis.EffectiveSporkAddress(cfg)); err != nil {
		return fail(err)
	}
	if ns.Height() == 0 {
		if err := ns.Add(1, res.GenesisHash, res.MomentumPatch); err != nil {
			return fail(err)
		}
	}
	sporkIdx := chain.NewSporkIndex(params)
	timeIdx := chain.NewTimestampIndex()
	deleg := chain.NewDelegationIndex()
	pool.Stable = ns
	ap := chain.NewAccountPoolWithConfig(pool)
	mp, err := chain.NewMomentumPool(chain.MomentumPoolConfig{
		NomStore: ns, ChainCache: cc, SporkIndex: sporkIdx, TimestampIndex: timeIdx,
		DelegationIndex: deleg, AccountPool: ap, Params: params,
	})
	if err != nil {
		return fail(err)
	}
	ticker := election.NewTickerFromParams(params)
	cdb, err := openEngine("consensus", inMemory)
	if err != nil {
		return fail(err)
	}
	es, err := election.NewElectionStore(cdb, election.DefaultLRUCap)
	if err != nil {
		return fail(err)
	}
	ps, err := points.NewPointStore(cdb, es, ticker, deleg, mp, election.DefaultLRUCap)
	if err != nil {
		return fail(err)
	}
	dpos, err := engine.NewLegacyDposV1(es, ps, ticker, deleg, deleg, mp)
	if err != nil {
		return fail(err)
	}
	cons, err := engine.NewConsensusSwitcher(dpos, types.ZeroHash, sporkIdx)
	if err != nil {
		return fail(err)
	}
	if err := cons.Start(ctx); err != nil {
		return fail(err)
	}
	sup := supervisor.NewSupervisor(supervisor.SupervisorConfig{
		Registry: supervisor.NewFullRegistry(params), Params: params, EpochStats: cons, ChainCache: cc,
	})
	mvm := supervisor.NewMomentumVM(sup)
	clock := common.NewMockClock(time.Unix(cfg.GenesisTimestampSec, 0))
	pipe, err := pipeline.New(pipeline.Config{
		MomentumPool: mp, NomStore: ns, HotCache: hot, MomentumVM: mvm, SealVerifier: cons,
		Params: params, Clock: clock,
	})
	if err != nil {
		return fail(err)
	}
	n := &GoNode{params: params, clock: clock, nom: ns, mp: mp, ap: ap, sup: sup, mvm: mvm, cons: cons,
		ps: ps, work: map[types.Address]*pillar.PillarWorker{}, pipe: pipe, cancel: cancel, data: data, dbs: dbs}
	n.reopen = func() (*GoNode, error) {
		again, _, err := NewGoNode(cfg, params, pool, keys, data)
		return again, err
	}
	if err := n.employ(keys, nil); err != nil {
		return fail(err)
	}
	return n, res.GenesisHash, nil
}

// employ makes the workers of the pillars. They build momentums with builder, or as always if it is nil.
func (n *GoNode) employ(keys []*wallet.KeyPair, builder pillar.MomentumBuilder) error {
	for _, k := range keys {
		w, err := pillar.NewPillarWorker(pillar.WorkerConfig{
			MomentumPool: n.mp, AccountPool: n.ap, MomentumVM: n.mvm, Supervisor: n.sup, ProducerKey: k,
			Params: n.params, EpochStats: n.cons, SealVerifier: n.cons, Clock: n.clock, Builder: builder,
		})
		if err != nil {
			return err
		}
		n.work[k.Address] = w
	}
	return nil
}

func (n *GoNode) Name() string { return "go" }

// Close also closes the databases of a node on disk, in the order of go-zenon-v1.
func (n *GoNode) Close() error {
	n.cancel()
	if n.data == "" {
		return nil
	}
	err := n.mp.Close()
	for _, db := range slices.Backward(n.dbs) {
		err = cmp.Or(err, db.Close())
	}
	return err
}

func (n *GoNode) apply(blk *nom.AccountBlock, strictPoW bool, from source) (*chain.AccountBlockTransaction, error) {
	ms, rel := n.mp.GetFrontierMomentumStore()
	if ms == nil {
		return nil, &nodeFailure{"go", errors.New("no frontier store")}
	}
	defer rel()
	fr, err := ms.Frontier()
	if err != nil {
		return nil, &nodeFailure{"go", err}
	}
	vctx := verifier.NewStoreContext(ms, n.mp, n.ap, n.params)
	tx, err := n.sup.ApplyBlock(vctx, blk, supervisor.ApplyOptions{
		StrictPoW:            strictPoW,
		ContractReceiveRules: vmerr.ContractReceiveRulesActiveWithParams(n.params, fr.Height+1),
		External:             true,
		MomentumStore:        ms,
		StoreLoader:          n.mp.GetMomentumStoreAt,
	})
	if err != nil {
		return nil, err
	}
	isDP := fr.Height > 1 && ms.IsSporkActive(types.DynamicPlasmaSpork)
	pF, pW := pow.ActivePrices(fr.Version, fr.NextFusionPrice, fr.NextWorkPrice)
	if from == fromRPC {
		return tx, n.ap.AddAccountBlockTransaction(tx, isDP, pF, pW)
	}
	// As admitAccountBlockWithPreverified in internal/protocol/manager.go.
	var grace chain.PriceGrace
	if isDP && !types.IsEmbeddedAddress(blk.Address) {
		if parentF, parentW, ok, err := ms.FrontierParentPrices(); err == nil && ok {
			grace.FusionPrice, grace.WorkPrice = parentF, parentW
		}
	}
	return tx, n.ap.AddAccountBlockTransactionWithGrace(tx, isDP, pF, pW, grace)
}

func (n *GoNode) Submit(blk *nom.AccountBlock, from source) error {
	cp := *blk
	cp.Data = append([]byte(nil), blk.Data...)
	_, err := n.apply(&cp, true, from)
	return err
}

func (n *GoNode) LastBlocks(addrs []types.Address) ([]lastBlock, error) {
	out := make([]lastBlock, len(addrs))
	for i, addr := range addrs {
		as, rel := n.ap.GetFrontierAccountStore(addr)
		last, err := as.Identifier()
		rel()
		if err != nil {
			return nil, &nodeFailure{"go", err}
		}
		out[i] = lastBlock{last, len(n.ap.GetUncommittedAccountBlocksByAddress(addr))}
	}
	return out, nil
}

// SubmitUnchecked adds a block to the pool under the PoW rules for blocks inside a momentum, as a
// producer can that does not limit the difficulty.
func (n *GoNode) SubmitUnchecked(blk *nom.AccountBlock) error {
	_, err := n.apply(blk, false, fromRPC)
	return err
}

// producerAt returns the pillar elected for time t in the chain that ends with the momentum of ms.
func (n *GoNode) producerAt(ms *chain.MomentumStore, t uint64) (types.Address, error) {
	tk := n.cons.EpochTicker()
	tick, err := tk.ToTick(t)
	if err != nil {
		return types.ZeroAddress, err
	}
	st := tk.TickStart(tick)
	idx := int((t - st) / tk.BlockTime)
	ed, proof, err := n.ps.ResolveElection(ms, tick)
	if err != nil {
		return types.ZeroAddress, err
	}
	if ed == nil || proof == nil || idx >= len(ed.Producers) {
		return types.ZeroAddress, errors.New("cannot resolve producer")
	}
	return ed.Producers[idx], nil
}

func (n *GoNode) Produce(t uint64) (*Produced, error) {
	ms, rel := n.mp.GetFrontierMomentumStore()
	if ms == nil {
		return nil, &nodeFailure{"go", errors.New("no frontier store")}
	}
	who, err := n.producerAt(ms, t)
	rel()
	if err != nil {
		return nil, fmt.Errorf("resolve producer: %w", err)
	}
	w := n.work[who]
	if w == nil {
		return nil, fmt.Errorf("no key for producer %s", who)
	}
	n.clock.SetUnix(int64(t))
	hookReset()
	start := time.Unix(int64(t), 0).UTC()
	res, err := w.ProduceSlot(context.Background(), pillar.SlotEvent{Producer: who, StartTime: start, EndTime: start.Add(10 * time.Second)})
	if err != nil {
		return nil, fmt.Errorf("produce: %w", err)
	}
	if res == nil || res.Detailed == nil {
		return nil, fmt.Errorf("nothing produced: %+v", res)
	}
	raw, err := res.Detailed.EncodeRLP()
	if err != nil {
		return nil, err
	}
	return &Produced{Raw: raw, Reasons: hookTake()}, nil
}

func (n *GoNode) Import(raw []byte, now uint64) error {
	dm, err := nom.DecodeDetailedMomentumRLP(raw)
	if err != nil {
		return fmt.Errorf("decode: %w", err)
	}
	back, err := dm.EncodeRLP()
	if err != nil {
		return err
	}
	if !bytes.Equal(back, raw) {
		return errors.New("wire re-encoding differs")
	}
	n.clock.SetUnix(int64(now))
	hookReset()
	r, err := n.pipe.ImportBatch(context.Background(), []*nom.DetailedMomentum{dm}, pipeline.ImportOptions{NowUnix: now})
	if err != nil {
		return err
	}
	fr, err := n.mp.Frontier()
	if err != nil {
		return &nodeFailure{"go", err}
	}
	if fr.Hash != dm.Momentum.Hash {
		return fmt.Errorf("import ok (%d) but frontier is %d %s", r.Imported, fr.Height, fr.Hash)
	}
	return nil
}

// Dump writes the state after momentum at, which may lie below the frontier.
func (n *GoNode) Dump(path string, at types.HashHeight) (int, error) {
	f, err := os.Create(path)
	if err != nil {
		return 0, err
	}
	defer f.Close()
	w := bufio.NewWriter(f)
	ms, rel, err := n.mp.GetMomentumStoreAt(at)
	if err != nil {
		return 0, err
	}
	defer rel()
	it, err := ms.KVReader().NewIter(nil, nil)
	if err != nil {
		return 0, err
	}
	defer it.Close()
	c := 0
	for ok := it.First(); ok; ok = it.Next() {
		fmt.Fprintf(w, "%x %x\n", it.Key(), it.Value())
		c++
	}
	if err := it.Error(); err != nil {
		return 0, err
	}
	return c, w.Flush()
}

func sp(s string) *string { return &s }

func (n *GoNode) Explain(raw []byte) ([]explainRow, error) {
	dm, err := nom.DecodeDetailedMomentumRLP(raw)
	if err != nil {
		return nil, err
	}
	var out []explainRow
	for _, b := range dm.AccountBlocks {
		if b.BlockType == nom.BlockTypeContractSend {
			continue
		}
		row := explainRow{Block: hex.EncodeToString(b.Hash[:]), Addr: b.Address.String(), Type: b.BlockType}
		if b.BlockType == nom.BlockTypeContractReceive {
			ms, rel := n.mp.GetFrontierMomentumStore()
			vctx := verifier.NewStoreContext(ms, n.mp, n.ap, n.params)
			tx, cause, ferr := n.sup.GenerateContractReceive(vctx, b.Address, b.FromBlockHash, types.ZeroHashHeight, n.mp.GetMomentumStoreAt)
			rel()
			if ferr != nil {
				row.GenErr = ferr.Error()
			} else {
				same := tx.Block.Hash == b.Hash
				row.Same = &same
				if cause != nil {
					row.Cause = sp(cause.Error())
				}
				var ds []map[string]string
				for _, d := range tx.Block.DescendantBlocks {
					ds = append(ds, map[string]string{"to": d.ToAddress.String(), "zts": d.TokenStandard.String(), "amount": d.Amount.String(), "data": hex.EncodeToString(d.Data)})
				}
				row.Gen, _ = json.Marshal(map[string]any{"hash": hex.EncodeToString(tx.Block.Hash[:]), "changes_hash": hex.EncodeToString(tx.Block.ChangesHash[:]), "data": hex.EncodeToString(tx.Block.Data), "descendants": ds})
				_ = tx.Changes.ForEach(func(k, v []byte, del bool) error {
					e := []*string{sp(hex.EncodeToString(k)), nil}
					if !del {
						e[1] = sp(hex.EncodeToString(v))
					}
					row.Patch = append(row.Patch, e)
					return nil
				})
			}
		}
		if _, err := n.apply(b, false, fromRPC); err != nil {
			row.ApplyErr = err.Error()
			out = append(out, row)
			break
		}
		out = append(out, row)
	}
	return out, nil
}

// ---------------------------------------------------------------- Rust child

// rustCommand says how to start a Rust node.
type rustCommand struct {
	bin, dir string
	limit    time.Duration // for one answer
	disk     bool          // both nodes have their state on disk
	watch    *watchdog
}

type RustNode struct {
	rustCommand
	cmd     *exec.Cmd
	in      io.WriteCloser
	pipe    *os.File
	out     *bufio.Reader
	exited  chan struct{} // closed when the process has ended
	dead    error         // set by the first failure; there are no answers after it
	scratch string        // the TMPDIR of the process, removed with it
}

type rsResp struct {
	OK      bool   `json:"ok"`
	Refused bool   `json:"refused"` // with OK false: a verdict of the node and not a failure
	Err     string `json:"err"`
	Genesis string `json:"genesis"`
	M       string `json:"m"`
	N       int    `json:"n"`
	// What a rollback did.
	Rollback string          `json:"rollback"`
	Reasons  [][]string      `json:"reasons"`
	Blocks   json.RawMessage `json:"blocks"`
	Last     []struct {
		Height  uint64 `json:"height"`
		Hash    string `json:"hash"`
		Waiting *int   `json:"waiting"`
	} `json:"last"`
	Batch    *batchVerdict `json:"batch"`
	Frontier *struct {
		Height uint64 `json:"height"`
		Hash   string `json:"hash"`
	} `json:"frontier"`
}

// rustNode is the Rust node that runs, or nil. stopRustNode needs it.
var rustNode struct {
	sync.Mutex
	*RustNode
}

// stopRustNode kills the Rust node and removes its folder. It is for every way out of the driver that
// does not close the node: a signal, the watchdog, a panic. No node can start after it.
func stopRustNode() {
	rustNode.Lock()
	if r := rustNode.RustNode; r != nil {
		r.kill()
		r.clean()
	}
}

// launch starts the process, in a process group of its own.
func (c rustCommand) launch() (*RustNode, error) {
	rustNode.Lock()
	defer rustNode.Unlock()
	scratch, err := filepath.Abs(filepath.Join(c.dir, "scratch"))
	must(err)
	must(os.RemoveAll(scratch))
	cmd := exec.Command(c.bin)
	cmd.Env = append(os.Environ(), "TMPDIR="+scratch)
	cmd.Stderr = os.Stderr
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	in, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	so, sw, err := os.Pipe()
	if err != nil {
		return nil, err
	}
	defer sw.Close()
	cmd.ExtraFiles = []*os.File{sw}
	must(os.MkdirAll(scratch, 0o755))
	if err := cmd.Start(); err != nil {
		so.Close()
		must(os.Remove(scratch))
		return nil, err
	}
	r := &RustNode{rustCommand: c, cmd: cmd, in: in, pipe: so, out: bufio.NewReaderSize(so, 1<<20), exited: make(chan struct{}), scratch: scratch}
	rustNode.RustNode = r
	go func() {
		_ = cmd.Wait() // the status is in cmd.ProcessState
		close(r.exited)
	}()
	return r, nil
}

func (c rustCommand) start(gjson []byte, rsParams map[string]any, keys []*wallet.KeyPair) (*RustNode, types.Hash, error) {
	var zero types.Hash
	r, err := c.launch()
	if err != nil {
		return nil, zero, &nodeFailure{"rust", err}
	}
	var ks []string
	for _, k := range keys {
		ks = append(ks, hex.EncodeToString(k.Private[:32]))
	}
	resp, err := r.do(map[string]any{"op": "init", "genesis": string(gjson), "params": rsParams, "keys": ks, "disk": c.disk})
	if err != nil {
		if failure := failureOf(err, r.Close()); failure != nil {
			err = failure
		}
		return nil, zero, err
	}
	b, err := hex.DecodeString(resp.Genesis)
	if err != nil || len(b) != 32 {
		return nil, zero, r.fail(fmt.Errorf("genesis hash %q", resp.Genesis))
	}
	return r, types.Hash(b), nil
}

// do sends one request and waits for the answer. A refusal is a plain error; everything that is not
// an answer of the node is a nodeFailure, and so is every later request.
func (r *RustNode) do(req map[string]any) (*rsResp, error) {
	if r.dead != nil {
		return nil, r.dead
	}
	r.watch.progress()
	b, err := json.Marshal(req)
	must(err)
	// Without its process neither the request nor the answer can block.
	hangs := time.AfterFunc(r.limit, r.kill)
	_, err = r.in.Write(append(b, '\n'))
	var line []byte
	if err == nil {
		line, err = r.out.ReadBytes('\n')
	}
	if !hangs.Stop() {
		return nil, r.fail(fmt.Errorf("no answer within %s", r.limit))
	}
	if err != nil {
		return nil, r.fail(fmt.Errorf("no answer: %w", err))
	}
	var resp rsResp
	if err := json.Unmarshal(line, &resp); err != nil {
		return nil, r.fail(fmt.Errorf("answer %q: %w", line, err))
	}
	switch {
	case resp.OK:
		return &resp, nil
	case resp.Refused:
		return nil, errors.New(resp.Err)
	}
	return nil, r.fail(errors.New(resp.Err))
}

// fail ends the process and makes err its failure.
func (r *RustNode) fail(err error) error {
	if r.dead == nil {
		r.dead = &nodeFailure{"rust", fmt.Errorf("%w (%s)", err, r.end())}
	}
	return r.dead
}

// kill ends the process and all it has started.
func (r *RustNode) kill() { _ = syscall.Kill(-r.cmd.Process.Pid, syscall.SIGKILL) }

// clean waits for the process and removes what it has left, and the data of the Go node.
func (r *RustNode) clean() {
	<-r.exited
	for _, dir := range []string{r.scratch, goData(r.dir)} {
		if err := os.RemoveAll(dir); err != nil {
			fmt.Fprintln(os.Stderr, err)
		}
	}
}

// end waits for the process, kills it if it does not end within the limit, and returns its exit status.
func (r *RustNode) end() string {
	_ = r.in.Close()
	select {
	case <-r.exited:
	case <-time.After(r.limit):
	}
	r.kill()
	r.clean()
	rustNode.Lock()
	rustNode.RustNode = nil
	rustNode.Unlock()
	_ = r.pipe.Close()
	return r.cmd.ProcessState.String()
}

func (r *RustNode) Name() string { return "rust" }

// Close ends the node. A node that does not shut down cleanly has failed.
func (r *RustNode) Close() error {
	if r.dead != nil {
		return r.dead
	}
	_, _ = r.in.Write([]byte("{\"op\":\"quit\"}\n"))
	status := r.end()
	r.dead = &nodeFailure{"rust", errors.New("already closed")}
	if !r.cmd.ProcessState.Success() {
		return &nodeFailure{"rust", fmt.Errorf("shutdown: %s", status)}
	}
	return nil
}
func (r *RustNode) Submit(blk *nom.AccountBlock, from source) error {
	raw, err := blk.EncodeRLP()
	if err != nil {
		return &nodeFailure{"rust", fmt.Errorf("it did not get the block: %w", err)}
	}
	_, err = r.do(map[string]any{"op": "submit", "block": hex.EncodeToString(raw), "peer": from == fromPeer})
	return err
}
func (r *RustNode) LastBlocks(addrs []types.Address) ([]lastBlock, error) {
	req := make([]string, len(addrs))
	for i, addr := range addrs {
		req[i] = hex.EncodeToString(addr[:])
	}
	resp, err := r.do(map[string]any{"op": "last_blocks", "addresses": req})
	if err != nil {
		return nil, err
	}
	if len(resp.Last) != len(addrs) {
		return nil, r.fail(fmt.Errorf("the last blocks of %d accounts instead of %d", len(resp.Last), len(addrs)))
	}
	out := make([]lastBlock, len(addrs))
	for i, last := range resp.Last {
		hash, err := hex.DecodeString(last.Hash)
		if err != nil || len(hash) != len(types.Hash{}) {
			return nil, r.fail(fmt.Errorf("block hash %q", last.Hash))
		}
		if last.Waiting == nil {
			return nil, r.fail(fmt.Errorf("no number of waiting blocks for %s", addrs[i]))
		}
		out[i] = lastBlock{types.HashHeight{Height: last.Height, Hash: types.Hash(hash)}, *last.Waiting}
	}
	return out, nil
}
func (r *RustNode) Produce(t uint64) (*Produced, error) {
	resp, err := r.do(map[string]any{"op": "produce", "t": t})
	if err != nil {
		return nil, err
	}
	raw, err := hex.DecodeString(resp.M)
	if err != nil {
		return nil, r.fail(err)
	}
	p := &Produced{Raw: raw, Reasons: map[types.Hash]string{}}
	for _, x := range resp.Reasons { // the hash of a send and the text
		var send types.Hash
		if len(x) != 2 || hex.DecodedLen(len(x[0])) != len(send) {
			return nil, r.fail(fmt.Errorf("reason %q", x))
		}
		if _, err := hex.Decode(send[:], []byte(x[0])); err != nil {
			return nil, r.fail(fmt.Errorf("reason %q: %w", x, err))
		}
		p.Reasons[send] = x[1]
	}
	return p, nil
}
func (r *RustNode) Import(raw []byte, now uint64) error {
	_, err := r.do(map[string]any{"op": "import", "m": hex.EncodeToString(raw), "t": now})
	return err
}

// Dump writes the state of the frontier, which is always the last momentum that both nodes have.
func (r *RustNode) Dump(path string, _ types.HashHeight) (int, error) {
	resp, err := r.do(map[string]any{"op": "dump", "path": path})
	if err != nil {
		return 0, err
	}
	return resp.N, nil
}
func (r *RustNode) Explain(raw []byte) ([]explainRow, error) {
	resp, err := r.do(map[string]any{"op": "explain", "m": hex.EncodeToString(raw)})
	if err != nil {
		return nil, err
	}
	var out []explainRow
	if err := json.Unmarshal(resp.Blocks, &out); err != nil {
		return nil, r.fail(err)
	}
	return out, nil
}
